//! Watch leases belong to one shadow journal. Every released invalidation
//! passes the current read_file policy for the same name and native world.
use super::*;
use atomcode_capabilities::world::{FileSystem, FileWatch, ReviewedPath};
use atomcode_harness::agent::Agent;
use atomcode_harness::seams::FsSvc;
use std::path::Path;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct Watches {
    live: Mutex<HashMap<uuid::Uuid, Arc<Lease>>>,
    retired: CancellationToken,
}

struct Lease {
    closed: CancellationToken,
    watcher: tokio::sync::Mutex<Option<Box<dyn FileWatch>>>,
    fs: Arc<dyn FileSystem>,
    read: Value,
}

impl Watches {
    pub fn retire(&self) {
        self.retired.cancel();
        for (_, lease) in self.live.lock().unwrap().drain() {
            lease.closed.cancel();
        }
    }

    pub async fn request(
        &self,
        method: &str,
        params: &Value,
        agent: &Agent,
        cwd: &Path,
        operations: &filesystem::Operations,
        cancel: CancellationToken,
    ) -> anyhow::Result<Value> {
        let id: uuid::Uuid = serde_json::from_value(params["watchId"].clone())?;
        if method == "fs/watchClose" {
            let lease = self.live.lock().unwrap().remove(&id);
            if let Some(lease) = lease {
                lease.closed.cancel();
                lease.watcher.lock().await.take();
            }
            return Ok(Value::Null);
        }
        let opening = method == "fs/watchOpen";
        let lease = if opening {
            let fs = agent
                .ctx()
                .service::<FsSvc>()
                .ok_or_else(|| anyhow::anyhow!("filesystem unavailable"))?;
            let lease = Arc::new(Lease {
                closed: CancellationToken::new(),
                watcher: Default::default(),
                fs,
                read: json!({"path":params["path"],"targetKey":params["targetKey"],"parentCall":params["parentCall"],"read":{"kind":"watch"}}),
            });
            let mut watches = self.live.lock().unwrap();
            anyhow::ensure!(
                !self.retired.is_cancelled(),
                "filesystem subscriptions retired"
            );
            anyhow::ensure!(watches.len() < 256, "too many DSH filesystem subscriptions");
            anyhow::ensure!(!watches.contains_key(&id), "duplicate watch id");
            watches.insert(id, lease.clone());
            lease
        } else {
            self.live
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("filesystem watch ended"))?
        };
        let run = async {
            let mut handle = lease.watcher.lock().await;
            if !opening {
                let watcher = handle
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("watch is not ready"))?;
                if let Err(e) = watcher.changed().await {
                    return Ok(
                        json!({"error":e.message,"code":atomcode_capabilities::tools::read::byte_request::filesystem_error_code(e.kind)}),
                    );
                }
            }
            let active_world = || {
                agent
                    .ctx()
                    .service::<FsSvc>()
                    .is_some_and(|world| Arc::ptr_eq(&world, &lease.fs))
            };
            anyhow::ensure!(active_world(), "filesystem world replaced");
            let approved = filesystem::request(
                agent,
                cwd,
                "fs/read",
                &lease.read,
                operations,
                cancel.child_token(),
            )
            .await?;
            if approved["base64"].as_str().is_none() {
                return Ok(approved);
            }
            anyhow::ensure!(active_world(), "filesystem world replaced");
            if opening {
                let path = cwd.join(
                    lease.read["path"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("missing watch path"))?,
                );
                let canonical = Path::new(
                    lease.read["targetKey"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("missing watch target"))?,
                );
                match lease
                    .fs
                    .watch(ReviewedPath {
                        path: &path,
                        canonical,
                    })
                    .await
                {
                    Ok(watcher) => *handle = Some(watcher),
                    Err(e) => {
                        return Ok(
                            json!({"error":e.message,"code":atomcode_capabilities::tools::read::byte_request::filesystem_error_code(e.kind)}),
                        )
                    }
                }
            }
            Ok(json!({}))
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(anyhow::anyhow!("filesystem watch cancelled")),
            _ = lease.closed.cancelled() => Err(anyhow::anyhow!("filesystem watch closed")),
            result = run => result,
        };
        if result.as_ref().map_or(true, |r| r.get("error").is_some()) {
            let mut watches = self.live.lock().unwrap();
            if watches
                .get(&id)
                .is_some_and(|current| Arc::ptr_eq(current, &lease))
            {
                watches.remove(&id);
            }
            lease.closed.cancel();
        }
        result
    }
}

// Background invalidations have no model step to lend them a selection.
// Keep the authorization scoped to this one nested operation, also on cancellation.
#[derive(Default)]
pub(super) struct ReadSelection(OnceLock<(Arc<Connection>, u64)>);
tokio::task_local! { pub(super) static READ_SELECTION: Arc<ReadSelection>; }

impl Drop for ReadSelection {
    fn drop(&mut self) {
        if let Some((rpc, id)) = self.0.take() {
            tokio::spawn(async move {
                if !matches!(
                    tokio::time::timeout(
                        Duration::from_secs(2),
                        rpc.request("tools/release", json!({"toolSetId":id}))
                    )
                    .await,
                    Ok(Ok(_))
                ) {
                    rpc.disconnect();
                }
            });
        }
    }
}

pub(super) async fn selection(runtime: &Runtime, session: &str) -> Result<Option<u64>, String> {
    let Ok(owner) = READ_SELECTION.try_with(Arc::clone) else {
        return Ok(None);
    };
    let llm = atomcode_harness::agent::current()
        .and_then(|ctx| ctx.service::<LlmSvc>())
        .ok_or("missing model for filesystem listener")?;
    let session = session.to_owned();
    let provider = runtime.provider.clone();
    let rpc = runtime.rpc.clone();
    // Resolve through to a known id even if the observer is closed mid-request.
    // The last owner releases that id; an unconfirmed allocation retires the peer.
    tokio::spawn(async move {
        let selection = tokio::time::timeout(
            Duration::from_secs(2),
            Runtime::resolve(&rpc, llm.model_name(), &provider, Some(&session)),
        )
        .await
        .map_err(|_| {
            rpc.disconnect();
            "DSH filesystem listener tool resolution timed out"
        })??;
        let id = selection.tool_set_id;
        owner
            .0
            .set((rpc, id))
            .map_err(|_| "filesystem listener selection already assigned")?;
        Ok(Some(id))
    })
    .await
    .map_err(|e| e.to_string())?
}
