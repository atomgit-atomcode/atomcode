//! A connection owns exactly one process generation. It never replays calls.
mod grants;
#[cfg(feature = "plugin")]
mod storage;
#[cfg(feature = "plugin")]
pub use storage::domain_storage;
#[cfg(feature = "plugin")]
mod policies;
pub use grants::NativeGrants;
#[cfg(feature = "plugin")]
pub use policies::PolicyHost;

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::{CancellationToken, DropGuard};

#[async_trait]
pub trait HostServices: Send + Sync + 'static {
    async fn invoke(&self, method: &str, params: Value, cancel: CancellationToken)
        -> Result<Value>;
}

type WireFrame = (Value, Option<OwnedSemaphorePermit>);

struct ShellProgress {
    id: String,
    cancel: CancellationToken,
    wire: mpsc::UnboundedSender<WireFrame>,
    slots: Arc<Semaphore>,
}
tokio::task_local! { static SHELL_PROGRESS: ShellProgress; }

#[derive(Clone, Copy)]
pub enum ShellStream {
    Stdout,
    Stderr,
}

/// Queue a host-released tail for the running shell request. A later snapshot
/// or the final receipt covers a sample skipped while the writer was busy.
/// The caller owns the policy decision for the bytes it passes here.
pub fn try_publish_shell_tail(stream: ShellStream, total_bytes: u64, bytes: &[u8]) -> bool {
    use base64::Engine;
    let (name, limit) = match stream {
        ShellStream::Stdout => ("stdout", 16 * 1024 * 1024),
        ShellStream::Stderr => ("stderr", 64_000),
    };
    if bytes.is_empty() || bytes.len() > limit || bytes.len() as u64 > total_bytes {
        return false;
    }
    SHELL_PROGRESS
        .try_with(|request| {
            if request.cancel.is_cancelled() {
                return false;
            }
            let Ok(slot) = request.slots.clone().try_acquire_owned() else {
                return false;
            };
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            let frame = json!({"jsonrpc":"2.0","method":"$/progress","params":{"id":request.id,
            "value":{"stream":name,"totalBytes":total_bytes,"base64":encoded}}});
            request.wire.send((frame, Some(slot))).is_ok()
        })
        .unwrap_or(false)
}

enum Operation {
    Call {
        id: u64,
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value>>,
    },
    Cancel(u64),
}

/// Drop of the last owning handle stops the connection and the child.
pub struct Connection {
    operations: mpsc::UnboundedSender<Operation>,
    sequence: AtomicU64,
    closed: CancellationToken,
    _stop: DropGuard,
}

impl Connection {
    /// The standalone-tool profile exposes no reverse host capabilities.
    pub fn standalone(command: Command) -> Result<Self> {
        struct Standalone;
        #[async_trait]
        impl HostServices for Standalone {
            async fn invoke(&self, method: &str, _: Value, _: CancellationToken) -> Result<Value> {
                bail!("unsupported reverse DSH method: {method}")
            }
        }
        Self::spawn(command, Arc::new(Standalone))
    }

    pub fn spawn(command: Command, services: Arc<dyn HostServices>) -> Result<Self> {
        Self::spawn_with_lease(command, services, None)
    }

    pub fn spawn_with_lease(
        mut command: Command,
        services: Arc<dyn HostServices>,
        profile_lease: Option<std::fs::File>,
    ) -> Result<Self> {
        crate::process_utils::suppress_console_window(&mut command);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().context("start DSH sidecar")?;
        #[cfg(windows)]
        let job = crate::process_utils::assign_child_to_kill_on_close_job(&child);
        let pid = child.id();
        tracing::debug!(?pid, "started DSH sidecar");
        let mut stdin = child.stdin.take().context("DSH stdin unavailable")?;
        let stdout = child.stdout.take().context("DSH stdout unavailable")?;
        let (wire, mut writes) = mpsc::unbounded_channel::<WireFrame>();
        let progress_slots = Arc::new(Semaphore::new(2));
        let (operations, mut events) = mpsc::unbounded_channel();
        let closed = CancellationToken::new();
        let stop = CancellationToken::new();
        let client = Self {
            operations,
            sequence: 1.into(),
            closed: closed.clone(),
            _stop: stop.clone().drop_guard(),
        };

        tokio::spawn(async move {
            let mut writer = tokio::spawn(async move {
                while let Some((frame, _slot)) = writes.recv().await {
                    let mut bytes = serde_json::to_vec(&frame)?;
                    bytes.push(b'\n');
                    stdin.write_all(&bytes).await?;
                }
                std::io::Result::Ok(())
            });
            let mut lines = BufReader::new(stdout).lines();
            let mut pending = HashMap::new();
            let mut incoming: HashMap<String, CancellationToken> = HashMap::new();
            let mut callbacks = JoinSet::new();
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = closed.cancelled() => break,
                    _ = &mut writer => break,
                    op = events.recv() => match op {
                        Some(Operation::Call { id, method, params, reply }) => {
                            pending.insert(id, reply);
                            if wire.send((json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),None)).is_err() { break }
                        }
                        Some(Operation::Cancel(id)) => {
                            if pending.remove(&id).is_some() {
                                let _ = wire.send((json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":id}}),None));
                            }
                        }
                        None => break,
                    },
                    line = lines.next_line() => {
                        let Ok(Some(line)) = line else { break };
                        let Ok(msg) = serde_json::from_str::<Value>(&line) else { break };
                        if msg["jsonrpc"] != "2.0" { break }
                        if let Some(method) = msg["method"].as_str() {
                            if method == "$/cancelRequest" {
                                if let Some(token) = msg["params"]["id"].as_str().and_then(|id| incoming.get(id)) { token.cancel(); }
                                continue
                            }
                            let Some(id) = msg["id"].as_str().map(str::to_owned) else { break };
                            let cancel = stop.child_token();
                            if incoming.insert(id.clone(), cancel.clone()).is_some() { break }
                            let service = services.clone();
                            let method = method.to_owned();
                            let params = msg["params"].clone();
                            let progress = (method == "shell/run").then(|| ShellProgress {
                                id: id.clone(), cancel: cancel.clone(), wire: wire.clone(), slots: progress_slots.clone(),
                            });
                            callbacks.spawn(async move {
                                let invoke = service.invoke(&method, params, cancel);
                                let result = match progress {
                                    Some(progress) => SHELL_PROGRESS.scope(progress, invoke).await,
                                    None => invoke.await,
                                };
                                (id, result, method == "shell/run")
                            });
                        } else if let Some(id) = msg["id"].as_u64() {
                            if let Some(reply) = pending.remove(&id) {
                                let result = match (msg.get("result"),msg.get("error")) {
                                    (Some(value),None) => Ok(value.clone()),
                                    (None,Some(error)) => Err(anyhow!("DSH request failed: {error}")),
                                    _ => Err(anyhow!("invalid DSH response")),
                                };
                                let _ = reply.send(result);
                            }
                        } else { break }
                    }
                    result = callbacks.join_next(), if !callbacks.is_empty() => {
                        let Some(Ok((id, result, confirms_stop))) = result else { break };
                        let cancelled = incoming.remove(&id).is_some_and(|token| token.is_cancelled());
                        let frame = if cancelled && !confirms_stop {
                            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32800,"message":"cancelled"}})
                        } else { match result {
                            Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                            Err(error) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":error.to_string()}}),
                        }};
                        if wire.send((frame,None)).is_err() { break }
                    }
                }
            }
            tracing::debug!(?pid, pending = pending.len(), "closing DSH connection");
            stop.cancel();
            closed.cancel();
            drop(events);
            drop(pending);
            callbacks.abort_all();
            writer.abort();
            #[cfg(unix)]
            if let Some(pid) = pid {
                // The unreaped child still owns this process group ID.
                unsafe {
                    libc::killpg(pid as i32, libc::SIGKILL);
                }
            }
            #[cfg(windows)]
            crate::process_utils::kill_windows_tree(&job, pid);
            let _ = child.kill().await;
            while callbacks.join_next().await.is_some() {}
            drop(profile_lease);
        });
        Ok(client)
    }

    pub fn disconnect(&self) {
        self.closed.cancel();
    }

    pub fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        if self.closed.is_cancelled() {
            bail!("DSH sidecar disconnected")
        }
        let id = self.sequence.fetch_add(1, Ordering::Relaxed);
        let (reply, response) = oneshot::channel();
        self.operations
            .send(Operation::Call {
                id,
                method: method.into(),
                params,
                reply,
            })
            .map_err(|_| anyhow!("DSH sidecar disconnected"))?;
        // Dropping a request future cancels its remote subtree, including when
        // its caller loses a select! race against a tool cancellation token.
        struct Pending<'a>(&'a mpsc::UnboundedSender<Operation>, u64);
        impl Drop for Pending<'_> {
            fn drop(&mut self) {
                let _ = self.0.send(Operation::Cancel(self.1));
            }
        }
        let _pending = Pending(&self.operations, id);
        response.await.context("DSH sidecar disconnected")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Notify;

    #[derive(Default)]
    struct WaitingHost {
        started: Notify,
        cancelled: Notify,
        release_b: Notify,
    }

    #[async_trait]
    impl HostServices for WaitingHost {
        async fn invoke(
            &self,
            method: &str,
            params: Value,
            cancel: CancellationToken,
        ) -> Result<Value> {
            anyhow::ensure!(method == "host/wait");
            self.started.notify_one();
            if params == "B" {
                tokio::select! {
                    _ = self.release_b.notified() => return Ok(params),
                    _ = cancel.cancelled() => bail!("B was cancelled with A"),
                }
            }
            cancel.cancelled().await;
            self.cancelled.notify_one();
            bail!("cancelled")
        }
    }

    #[tokio::test]
    async fn a_slow_shell_progress_writer_skips_samples_until_a_write_finishes() {
        let (wire, mut writes) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let progress = ShellProgress {
            id: "js-1".into(),
            cancel: cancel.clone(),
            wire,
            slots: Arc::new(Semaphore::new(2)),
        };
        SHELL_PROGRESS
            .scope(progress, async {
                let publish = |offset| try_publish_shell_tail(ShellStream::Stdout, offset, b"x");
                assert!(publish(1));
                let in_flight = writes.recv().await.unwrap();
                assert!(publish(2));
                assert!(!publish(3));
                drop(in_flight);
                assert!(publish(4));
                cancel.cancel();
                drop(writes.recv().await.unwrap());
                assert!(!publish(5));
                assert_eq!(
                    writes.recv().await.unwrap().0["params"]["value"]["totalBytes"],
                    4
                );
                assert!(writes.try_recv().is_err());
            })
            .await;
    }

    #[tokio::test]
    async fn shell_progress_reaches_its_request_before_the_native_receipt() {
        #[derive(Default)]
        struct StreamingHost([Notify; 2]);
        #[async_trait]
        impl HostServices for StreamingHost {
            async fn invoke(
                &self,
                method: &str,
                params: Value,
                _: CancellationToken,
            ) -> Result<Value> {
                let (index, bytes, stream) = match params.as_str() {
                    Some("A") => (0, b"A", ShellStream::Stdout),
                    Some("B") => (1, b"B", ShellStream::Stderr),
                    _ => bail!("unexpected request"),
                };
                match method {
                    "shell/run" => {
                        anyhow::ensure!(try_publish_shell_tail(stream, 1, bytes));
                        self.0[index].notified().await;
                    }
                    "host/observed" => {
                        anyhow::ensure!(!try_publish_shell_tail(stream, 1, bytes));
                        self.0[index].notify_one();
                    }
                    _ => bail!("unexpected method"),
                }
                Ok(params)
            }
        }
        let mut command = Command::new("node");
        command.arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../integrations/dsh/fixtures/transport.mjs"
        ));
        let connection = Connection::spawn(command, Arc::new(StreamingHost::default())).unwrap();
        let actual = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            connection.request("stream-pair", Value::Null),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            actual,
            json!([
                {"label":"A","seen":[{"stream":"stdout","base64":"QQ==","totalBytes":1}],"result":"A"},
                {"label":"B","seen":[{"stream":"stderr","base64":"Qg==","totalBytes":1}],"result":"B"}
            ])
        );
    }

    #[tokio::test]
    async fn a_native_grant_resumes_only_the_bound_call_once() {
        let host = Arc::new(NativeGrants::default());
        let mut command = Command::new("node");
        command.arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../integrations/dsh/fixtures/transport.mjs"
        ));
        let rpc = Connection::spawn(command, host.clone()).unwrap();
        let approved = json!({"session":"session-A","call":"read-A","args":{"path":"approved"}});
        let result = host
            .dispatch(&rpc, "fixture-preparation", |_| async { approved.clone() })
            .await
            .unwrap();
        assert_eq!(result, approved);
        let early = host
            .dispatch(&rpc, "skip-native", |_| async {
                panic!("native body was never requested")
            })
            .await
            .unwrap_err();
        assert!(early.to_string().contains("without invoking"));
    }

    #[tokio::test]
    #[ignore = "requires pinned DSH bundle in DSH_P0_DIST and Node 24"]
    async fn pinned_pipeline_dispatches_a_host_grant() {
        let dir = std::path::PathBuf::from(std::env::var_os("DSH_P0_DIST").unwrap());
        let grants = Arc::new(NativeGrants::default());
        let mut cmd = Command::new("node");
        cmd.arg(dir.join("lib/main.mjs"));
        let rpc = Connection::spawn(cmd, grants.clone()).unwrap();
        rpc.request("initialize", json!({"bridgeProtocol":1}))
            .await
            .unwrap();
        let set = rpc.request("tools/resolve", json!({})).await.unwrap();
        let pre = rpc
            .request(
                "hook/toolPreExecute",
                json!({
                    "toolSetId":set["toolSetId"], "name":"fixture_read", "callId":"read-1",
                    "arguments":{"path":"approved"}
                }),
            )
            .await
            .unwrap();
        assert_eq!(pre["decision"]["kind"], "allow");
        let prepared = pre["preparedId"].as_str().unwrap();
        let actual = grants
            .dispatch(&rpc, prepared, |_| async {
                json!({"isError":false,"content":[{"type":"text","text":"native result"}]})
            })
            .await
            .unwrap();
        assert_eq!(
            actual,
            json!({"callId":"read-1","result":{"isError":false,
            "content":[{"type":"text","text":"native result"}]}})
        );
        assert!(grants
            .dispatch(&rpc, prepared, |_| async {
                panic!("a consumed preparation must never run a second body")
            })
            .await
            .is_err());
    }

    #[tokio::test]
    async fn nested_cancel_and_disconnect_have_distinct_scopes() {
        let host = Arc::new(WaitingHost::default());
        let mut command = Command::new("node");
        command.arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../integrations/dsh/fixtures/transport.mjs"
        ));
        let connection = Arc::new(Connection::spawn(command, host.clone()).unwrap());
        let nested = |connection: Arc<Connection>| {
            tokio::spawn(async move { connection.request("nested", Value::Null).await })
        };
        #[cfg(unix)]
        assert_eq!(
            connection
                .request("stderr-is-null", Value::Null)
                .await
                .unwrap(),
            json!(true)
        );
        let a = nested(connection.clone());
        host.started.notified().await;
        let b = tokio::spawn({
            let connection = connection.clone();
            async move { connection.request("nested", json!("B")).await }
        });
        host.started.notified().await;
        a.abort();
        assert!(a.await.unwrap_err().is_cancelled());
        host.cancelled.notified().await;
        host.release_b.notify_one();
        assert_eq!(b.await.unwrap().unwrap(), json!("B"));
        assert_eq!(
            connection.request("echo", json!(123)).await.unwrap(),
            json!(123)
        );

        let pending = nested(connection.clone());
        host.started.notified().await;
        assert!(connection.request("exit", Value::Null).await.is_err());
        assert!(pending.await.unwrap().is_err());
        connection.closed().cancelled().await;
        assert!(connection.request("echo", Value::Null).await.is_err());
    }
}
