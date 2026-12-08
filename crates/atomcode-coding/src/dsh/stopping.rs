//! A stop listener may steer the turn it is closing. Hold that turn until
//! CodingRuntime queues the approved steer or the request is refused.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Boundaries(Mutex<HashMap<Uuid, Entry>>);

struct Entry {
    session: String,
    cancel: CancellationToken,
    listener_returned: CancellationToken,
    admissions: mpsc::UnboundedSender<oneshot::Receiver<()>>,
}

pub(super) struct Boundary {
    pub id: Uuid,
    owner: Arc<Boundaries>,
    cancel: CancellationToken,
    listener_returned: CancellationToken,
    admissions: mpsc::UnboundedReceiver<oneshot::Receiver<()>>,
}

impl Boundaries {
    pub fn open(self: &Arc<Self>, session: &str, stop: &CancellationToken) -> Boundary {
        let id = Uuid::new_v4();
        let cancel = stop.child_token();
        let listener_returned = CancellationToken::new();
        let (send, admissions) = mpsc::unbounded_channel();
        self.0.lock().unwrap().insert(
            id,
            Entry {
                session: session.into(),
                cancel: cancel.clone(),
                listener_returned: listener_returned.clone(),
                admissions: send,
            },
        );
        Boundary {
            id,
            owner: self.clone(),
            cancel,
            listener_returned,
            admissions,
        }
    }

    pub fn register(
        &self,
        id: Uuid,
        session: &str,
    ) -> anyhow::Result<(oneshot::Sender<()>, CancellationToken, CancellationToken)> {
        let entries = self.0.lock().unwrap();
        let entry = entries
            .get(&id)
            .filter(|entry| entry.session == session && !entry.cancel.is_cancelled())
            .ok_or_else(|| anyhow::anyhow!("stale DSH stopping boundary"))?;
        let (queued, confirmation) = oneshot::channel();
        entry
            .admissions
            .send(confirmation)
            .map_err(|_| anyhow::anyhow!("DSH stopping boundary closed"))?;
        Ok((
            queued,
            entry.cancel.clone(),
            entry.listener_returned.clone(),
        ))
    }
}

impl Boundary {
    pub async fn wait(&mut self, count: u64) -> Result<(), ()> {
        self.listener_returned.cancel();
        for _ in 0..count {
            // The sidecar sent all reverse requests before it returned. Only
            // scheduling their Rust handlers is bounded; a person may take longer.
            let receipt =
                tokio::time::timeout(std::time::Duration::from_secs(2), self.admissions.recv())
                    .await
                    .map_err(|_| ())?
                    .ok_or(())?;
            let _ = receipt.await; // Sender drops on denial, error, or cancellation.
        }
        Ok(())
    }
}

impl Drop for Boundary {
    fn drop(&mut self) {
        self.owner.0.lock().unwrap().remove(&self.id);
        self.cancel.cancel();
    }
}
