//! A display receipt lives only as long as the model's tool batch. Its producer
//! sees the final result after both the single-call and batch waterfalls.
use crate::session::{SeqNo, SessionEvent};
use atomcode_kernel::tool::{ToolCall, ToolResult};
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;

pub struct Presentation {
    pub namespace: String,
    pub fact_id: String,
    pub tool: String,
    pub publisher: Option<serde_json::Value>,
    pub data: serde_json::Value,
}

type Receipt = Box<dyn FnOnce(&ToolResult) -> Option<Presentation> + Send>;
enum Slot {
    Vacant,
    Claimed,
    Staged(Receipt),
    Ambiguous,
}

#[derive(Default)]
pub(crate) struct Batch(HashMap<String, Slot>);
tokio::task_local! { static RECEIPTS: RefCell<Batch>; }

impl Batch {
    pub(crate) fn new(calls: &[ToolCall]) -> Self {
        let mut batch = Self::default();
        for call in calls {
            batch
                .0
                .entry(call.id.clone())
                .and_modify(|s| *s = Slot::Ambiguous)
                .or_insert(Slot::Vacant);
        }
        batch
    }

    pub(crate) async fn run<T>(self, run: impl Future<Output = T>) -> (T, Self) {
        RECEIPTS
            .scope(RefCell::new(self), async {
                let result = run.await;
                (result, RECEIPTS.with(|state| state.take()))
            })
            .await
    }

    /// A scheduler may replace the batch, including duplicating a result ID.
    pub(crate) fn check_pairing(&mut self, results: &[ToolResult]) {
        if results.len() <= 1 || !self.0.values().any(|s| matches!(s, Slot::Staged(_))) {
            return;
        }
        let mut seen = std::collections::HashSet::new();
        for result in results {
            if !seen.insert(&result.call_id) {
                self.0.remove(&result.call_id);
            }
        }
    }

    pub(crate) fn finish(
        &mut self,
        result: &ToolResult,
        session: &str,
        turn: u64,
        seq: SeqNo,
    ) -> Option<SessionEvent> {
        match self.0.remove(&result.call_id)? {
            Slot::Staged(receipt) if !result.is_error => {
                let presentation = receipt(result)?;
                Some(SessionEvent::ExtensionFact {
                    turn,
                    ns: presentation.namespace,
                    fact_id: presentation.fact_id,
                    agent: session.to_owned(),
                    origin: serde_json::json!({"resultSeq":seq, "callId":result.call_id, "tool":presentation.tool, "publisher":presentation.publisher}),
                    event_type: "tool/result.meta".into(),
                    data: presentation.data,
                })
            }
            _ => None,
        }
    }
}

/// A sidecar can omit its UI projection entirely for nested or ambiguous calls.
pub fn begin(id: &str) -> bool {
    RECEIPTS
        .try_with(|state| {
            let mut state = state.borrow_mut();
            let Some(slot) = state.0.get_mut(id) else {
                return false;
            };
            if matches!(slot, Slot::Vacant) {
                *slot = Slot::Claimed;
                true
            } else {
                *slot = Slot::Ambiguous;
                false
            }
        })
        .unwrap_or(false)
}

/// Register the producer's check for a particular call. A missing batch,
/// duplicated ID or second producer cannot publish a receipt.
pub fn stage(id: &str, check: impl FnOnce(&ToolResult) -> Option<Presentation> + Send + 'static) {
    let _ = RECEIPTS.try_with(|state| {
        if let Some(slot) = state.borrow_mut().0.get_mut(id) {
            *slot = match slot {
                Slot::Claimed => Slot::Staged(Box::new(check)),
                _ => Slot::Ambiguous,
            };
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn receipts_are_local_to_one_batch_and_one_unambiguous_success() {
        let calls = ["a", "b", "b", "c", "d", "e"].map(|id| ToolCall {
            id: id.into(),
            name: "probe".into(),
            arguments: "{}".into(),
        });
        let (_, mut receipts) = Batch::new(&calls)
            .run(async {
                for id in ["a", "b", "c", "c", "d", "e", "unknown"] {
                    if !begin(id) {
                        continue;
                    }
                    stage(id, |_| {
                        Some(Presentation {
                            namespace: "probe".into(),
                            fact_id: "opaque".into(),
                            tool: "probe".into(),
                            publisher: None,
                            data: serde_json::Value::Null,
                        })
                    });
                }
            })
            .await;
        receipts.check_pairing(&["a", "e", "e"].map(|id| ToolResult {
            call_id: id.into(),
            ..Default::default()
        }));
        for (id, failed, expected) in [
            ("e", false, false),
            ("b", false, false),
            ("c", false, false),
            ("unknown", false, false),
            ("d", true, false),
            ("a", false, true),
            ("a", false, false),
        ] {
            let result = ToolResult {
                call_id: id.into(),
                is_error: failed,
                ..Default::default()
            };
            assert_eq!(
                receipts.finish(&result, "session", 1, 71).is_some(),
                expected
            );
        }
    }
}
