//! A reverse call can wake exactly one already-authorized native continuation.
//! The tool, arguments and agent context remain borrowed by its calling task.
use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Connection, HostServices};

struct Resume {
    cancel: CancellationToken,
    reply: oneshot::Sender<Value>,
}

#[derive(Default)]
pub struct NativeGrants {
    waiting: Mutex<HashMap<String, oneshot::Sender<Resume>>>,
}

struct Lease<'a> {
    id: String,
    grants: &'a NativeGrants,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.grants.waiting.lock().unwrap().remove(&self.id);
    }
}

impl NativeGrants {
    /// The caller supplies a closure bound to the approved call and tool instance.
    /// Drop before consumption revokes the grant, including on cancellation.
    pub async fn dispatch<F, T>(&self, rpc: &Connection, prepared: &str, run: F) -> Result<Value>
    where
        F: FnOnce(CancellationToken) -> T,
        T: Future<Output = Value>,
    {
        let lease = Lease {
            id: Uuid::new_v4().to_string(),
            grants: self,
        };
        let (wake, resumed) = oneshot::channel();
        self.waiting.lock().unwrap().insert(lease.id.clone(), wake);
        let request = rpc.request(
            "tool/dispatch",
            json!({"preparedId":prepared, "grantId":lease.id}),
        );
        tokio::pin!(request);
        // Only the bridge phases have this deadline. A native body may
        // legitimately take longer than the sidecar's response budget.
        let bridge_timeout = Duration::from_secs(10);
        let resume = tokio::select! {
            biased;
            result = &mut request => {
                result?;
                bail!("DSH wrapper finished without invoking the native tool");
            },
            _ = tokio::time::sleep(bridge_timeout) => bail!("DSH wrapper timed out before native execution"),
            resume = resumed => resume.context("DSH execution grant revoked")?,
        };
        // Once started, wait for the actual body to settle before reporting any
        // transport failure. Never repeat it on a replacement connection.
        ensure!(
            !resume.cancel.is_cancelled() && !rpc.closed().is_cancelled(),
            "DSH execution grant cancelled before dispatch"
        );
        let result = run(resume.cancel).await;
        let _ = resume.reply.send(result);
        tokio::time::timeout(bridge_timeout, request)
            .await
            .context("DSH result processing timed out after native execution; result withheld")?
            .context("DSH result unconfirmed after native execution")
    }
}

#[async_trait]
impl HostServices for NativeGrants {
    async fn invoke(
        &self,
        method: &str,
        params: Value,
        cancel: CancellationToken,
    ) -> Result<Value> {
        ensure!(
            method == "tool/runNative",
            "unsupported reverse DSH method: {method}"
        );
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Grant {
            grant_id: String,
        }
        let grant: Grant = serde_json::from_value(params)?;
        ensure!(!cancel.is_cancelled(), "DSH reverse request cancelled");
        let wake = self
            .waiting
            .lock()
            .unwrap()
            .remove(&grant.grant_id)
            .ok_or_else(|| anyhow!("unknown or consumed DSH execution grant"))?;
        let (reply, result) = oneshot::channel();
        wake.send(Resume { cancel, reply })
            .map_err(|_| anyhow!("DSH execution grant revoked"))?;
        Ok(result.await.context("DSH native call no longer active")?)
    }
}
