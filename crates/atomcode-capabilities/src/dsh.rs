//! A connection owns exactly one process generation. It never replays calls.
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::{CancellationToken, DropGuard};

#[async_trait]
pub trait HostServices: Send + Sync + 'static {
    async fn invoke(&self, method: &str, params: Value, cancel: CancellationToken)
        -> Result<Value>;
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

    pub fn spawn(mut command: Command, services: Arc<dyn HostServices>) -> Result<Self> {
        crate::process_utils::suppress_console_window(&mut command);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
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
        let (wire, mut writes) = mpsc::unbounded_channel::<Value>();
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
                while let Some(frame) = writes.recv().await {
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
                    _ = &mut writer => break,
                    op = events.recv() => match op {
                        Some(Operation::Call { id, method, params, reply }) => {
                            pending.insert(id, reply);
                            if wire.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).is_err() { break }
                        }
                        Some(Operation::Cancel(id)) => {
                            if pending.remove(&id).is_some() {
                                let _ = wire.send(json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":id}}));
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
                            callbacks.spawn(async move {
                                let result = service.invoke(&method, params, cancel).await;
                                (id, result)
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
                        let Some(Ok((id, result))) = result else { break };
                        let cancelled = incoming.remove(&id).is_some_and(|token| token.is_cancelled());
                        let frame = if cancelled {
                            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32800,"message":"cancelled"}})
                        } else { match result {
                            Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                            Err(error) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":error.to_string()}}),
                        }};
                        if wire.send(frame).is_err() { break }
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
        });
        Ok(client)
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
