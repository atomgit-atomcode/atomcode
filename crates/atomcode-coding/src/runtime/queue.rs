//! Messages a person queued during a turn, to run after it (issue #1909).
//!
//! A message typed during a turn is a steer by default: it goes to the agent's
//! inbox and folds into the running turn at the next round boundary. A
//! *queued* message does not go to the agent at all while the turn runs. It
//! waits here, and the runtime starts it as a turn of its own after the
//! running one ends **normally**, one per turn, in the order it was queued.
//!
//! The queue is runtime state rather than any front end's, because more than one
//! front end can watch the same runtime (a TUI and several WebUI tabs). Each of
//! them draws [`CodingRuntimeEvent::QueueChanged`], which always carries the
//! whole list.
//!
//! The session's private `.queue` checkpoint holds outstanding inputs from
//! before acknowledgement until the kernel takes them or they are removed
//! or withdrawn. On reopening, every remaining item is a draft, including
//! submissions interrupted in transit. Drafts cannot advance automatically
//! and do not appear in the conversation log.
//!
//! Every queued message carries its driver's receipt, so it is answered the way
//! any other send is:
//!
//! - started or steered later → whatever the turn answers (`Accepted`, or
//!   `Rejected` if a stop withdraws it from the inbox);
//! - withdrawn here, because the turn ended in a stop or an error or the agent
//!   went away → `Rejected { error: NotRunning }`, exactly like a steer a stop
//!   withdrew. Front ends then hand the words back to the composer. A queued
//!   message was written assuming the turn before it would finish, so it is
//!   never run after a turn that did not;
//! - kept, because the runtime itself is going (`InputQueue::keep`) → no
//!   receipt answer. Whoever would take the words back is going too, so they
//!   stay in the checkpoint as the drafts the next opening finds;
//! - removed by the person → no receipt answer. It never reached an agent, and
//!   a `Rejected` would tell front ends to hand the text back. It just leaves
//!   the list.

use super::*;
use atomcode_config::i18n::{t, Msg};

/// One queued message, as front ends draw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedPreview {
    /// A driver receipt while queued, a fresh action ID after recovery.
    pub receipt: atomcode_kernel::event::CommandId,
    pub text: String,
    /// How many pictures ride with it. The bytes stay in the runtime.
    pub images: usize,
    /// A draft recovered after interruption. Only an explicit send can run it.
    pub recovered: bool,
}

/// What the person can do to one queued message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuedAction {
    /// 引导: hand it to the running turn now, without stopping it. Exactly a
    /// steer. If the turn has already ended, it starts the next turn instead.
    Steer,
    /// Take it off the queue without sending it anywhere.
    Remove,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(super) struct QueuedInput {
    #[serde(skip)]
    pub(super) recovered: bool,
    pub receipt: atomcode_kernel::event::CommandId,
    pub input: UserInput,
}

/// The waiting messages, plus the two facts that decide when the next one goes.
#[derive(Default)]
pub(super) struct InputQueue {
    store: Option<QueueStore>,
    blocked: Option<String>,
    items: VecDeque<QueuedInput>,
    /// A message was handed to the owner loop as a submit, and that submit has
    /// not been processed yet. Until it has, the turn it opens is not visible
    /// as `active_turn`, and a second message must not go after it.
    dispatching: Option<atomcode_kernel::event::CommandId>,
    /// How the last foreground turn ended, when one has ended since the last
    /// dispatch.
    last_outcome: Option<StopReason>,
    /// Sent on out of the queue and not yet answered (`Accepted` /
    /// `Rejected`). A refusal of one of these is a hand-back that no list has
    /// closed yet: a steer a stop withdrew from the inbox, say.
    forwarded: std::collections::HashSet<atomcode_kernel::event::CommandId>,
    /// One of `forwarded` was refused: the next list is owed.
    owes_list: bool,
}

/// What the owner loop should do with the queue now that it is idle.
#[derive(Debug, PartialEq)]
pub(super) enum NextQueued {
    Nothing,
    /// Start this one as a turn.
    Dispatch(QueuedInput),
    /// The turn before ended abnormally: hand all of these back.
    Withdraw(Vec<QueuedInput>),
}

struct QueueStore {
    manager: Arc<atomcode_capabilities::session::SessionManager>,
    lease: atomcode_capabilities::session::SessionLease,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Checkpoint<T> {
    version: u32,
    session_id: String,
    items: T,
}

impl InputQueue {
    pub fn bind(&mut self, binding: Option<&crate::SessionBinding>) -> Result<(), String> {
        let Some(binding) = binding else {
            *self = Self::default();
            return Ok(());
        };
        let store = QueueStore {
            manager: binding.manager.clone(),
            lease: binding.lease.clone(),
        };
        if self.store.as_ref().is_some_and(|old| {
            old.lease.id() == store.lease.id() && old.manager.root() == store.manager.root()
        }) {
            self.store = Some(store);
            return Ok(());
        }
        *self = Self {
            store: Some(store),
            ..Self::default()
        };
        if let Err(error) = self.load() {
            // Leave unreadable or future data untouched. Ordinary turns still work.
            self.blocked = Some(error.clone());
            return Err(error);
        }
        Ok(())
    }

    fn load(&mut self) -> Result<(), String> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let value: Option<Checkpoint<VecDeque<QueuedInput>>> = store
            .manager
            .read_queued_inputs(&store.lease)
            .map_err(|e| e.to_string())?;
        let Some(mut saved) = value else {
            return Ok(());
        };
        let mut seen = std::collections::HashSet::new();
        if saved.version != 1
            || saved.session_id != store.lease.id()
            || saved
                .items
                .iter()
                .any(|i| i.receipt.is_empty() || !seen.insert(&i.receipt))
        {
            return Err(t(Msg::RunInvalidQueueCheckpoint).into());
        }
        // Driver counters restart at zero. A fresh action id also prevents
        // clicks from an old tab acting on a different runtime's queue.
        for item in &mut saved.items {
            item.recovered = true;
            item.receipt = format!("draft-{}", uuid::Uuid::new_v4());
        }
        self.items = saved.items;
        Ok(())
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(error) = &self.blocked {
            return Err(error.clone());
        }
        let Some(store) = &self.store else {
            return Ok(());
        };
        store
            .manager
            .write_queued_inputs(
                &store.lease,
                &Checkpoint {
                    version: 1,
                    session_id: store.lease.id().into(),
                    items: &self.items,
                },
            )
            .map_err(|e| e.to_string())
    }

    fn waiting(&self) -> impl Iterator<Item = &QueuedInput> {
        self.items
            .iter()
            .filter(|item| !self.forwarded.contains(&item.receipt))
    }

    pub fn idle(&self) -> bool {
        self.dispatching.is_none() && !self.waiting().any(|i| !i.recovered)
    }

    pub fn validate_receipt(&self, receipt: &str) -> Result<(), String> {
        if receipt.is_empty()
            || self.items.iter().any(|i| i.receipt == receipt)
            || self.forwarded.contains(receipt)
        {
            return Err(t(Msg::RunInvalidDuplicateQueueReceipt).into());
        }
        Ok(())
    }

    pub fn push(&mut self, receipt: String, input: UserInput) -> Result<(), String> {
        self.validate_receipt(&receipt)?;
        self.items.push_back(QueuedInput {
            receipt,
            input,
            recovered: false,
        });
        if let Err(error) = self.save() {
            self.items.pop_back();
            return Err(error);
        }
        Ok(())
    }

    pub fn find(&self, receipt: &str) -> Option<&QueuedInput> {
        self.waiting().find(|item| item.receipt == receipt)
    }

    pub fn remove(&mut self, receipt: &str) -> Result<(), String> {
        let Some(at) = self.items.iter().position(|item| item.receipt == receipt) else {
            return Ok(());
        };
        let item = self.items.remove(at).unwrap();
        if let Err(error) = self.save() {
            self.items.insert(at, item);
            return Err(error);
        }
        Ok(())
    }

    pub fn take_all(&mut self) -> Vec<QueuedInput> {
        let mut withdrawn = Vec::new();
        let mut kept = VecDeque::new();
        for item in self.items.drain(..) {
            if item.recovered || self.forwarded.contains(&item.receipt) {
                kept.push_back(item);
            } else {
                withdrawn.push(item);
            }
        }
        self.items = kept;
        withdrawn
    }

    pub fn previews(&self) -> Vec<QueuedPreview> {
        self.waiting()
            .map(|item| QueuedPreview {
                receipt: item.receipt.clone(),
                text: item.input.text.clone(),
                images: item.input.images.len(),
                recovered: item.recovered,
            })
            .collect()
    }

    /// A foreground turn ended.
    pub fn turn_finished(&mut self, reason: StopReason) {
        self.last_outcome = Some(reason);
    }

    /// A submit reached the owner loop. If it is the one the queue sent, the
    /// next message may follow once the turn it opened ends.
    pub fn arrived(&mut self, receipt: Option<&str>) {
        if receipt.is_some() && self.dispatching.as_deref() == receipt {
            self.dispatching = None;
        }
    }

    /// The submit for a message the queue sent was refused before it arrived.
    pub fn dispatch_failed(&mut self, receipt: &str) {
        if self.dispatching.as_deref() == Some(receipt) {
            self.dispatching = None;
        }
    }

    /// Mark `receipt` as sent by the queue, for a message taken out of order
    /// (引导 when the turn had already ended).
    pub fn dispatching(&mut self, receipt: atomcode_kernel::event::CommandId) {
        self.dispatching = Some(receipt);
    }

    /// `receipt` left the queue as an ordinary submit.
    pub fn forwarded(&mut self, receipt: atomcode_kernel::event::CommandId) {
        self.forwarded.insert(receipt);
    }

    /// `receipt` was answered: taken, or (`refused`) handed back.
    /// Keep forwarded items until the kernel claims them. Return true to
    /// re-display a refused draft, which has no composer to go back to.
    pub fn answered(&mut self, receipt: &str, refused: bool) -> Result<bool, String> {
        if !self.forwarded.remove(receipt) {
            return Ok(false);
        }
        let Some(at) = self.items.iter().position(|i| i.receipt == receipt) else {
            return Ok(false);
        };
        if refused && self.items[at].recovered {
            return Ok(true);
        }
        self.owes_list |= refused;
        self.items.remove(at);
        self.save()?;
        Ok(false)
    }

    /// The runtime is going, and with it whoever would take the words back:
    /// what has not reached a turn becomes a draft where it stands, which
    /// neither a stop nor a shutdown touches. A message already on its way out
    /// is one too, until a turn takes it. Says whether anything changed.
    ///
    /// Without a checkpoint there is no next opening to find a draft, so the
    /// queue is left to be handed back.
    pub fn keep(&mut self) -> bool {
        if self.store.is_none() || self.blocked.is_some() {
            return false;
        }
        let mut changed = false;
        for item in &mut self.items {
            changed |= !std::mem::replace(&mut item.recovered, true);
        }
        changed
    }

    pub fn unmark_forwarded(&mut self, receipt: &str) {
        self.forwarded.remove(receipt);
    }

    /// Whether a hand-back is still waiting for the list that closes it.
    pub fn take_owed_list(&mut self) -> bool {
        std::mem::take(&mut self.owes_list)
    }

    /// Called only when the runtime has no turn, held or running. The
    /// next message goes only after a turn that ended by itself.
    pub fn next(&mut self) -> NextQueued {
        if self.dispatching.is_some() {
            return NextQueued::Nothing;
        }
        let Some(item) = self.waiting().find(|i| !i.recovered).cloned() else {
            return NextQueued::Nothing;
        };
        match self.last_outcome.take() {
            // `None`: no turn has ended since the last dispatch. A submit sent
            // by the queue was refused before it opened a turn. That refusal has
            // already been answered (`dispatch_failed`), and the rest of the
            // queue is still owed its turn.
            Some(StopReason::Stopped) | None => {
                self.forwarded(item.receipt.clone());
                self.dispatching = Some(item.receipt.clone());
                NextQueued::Dispatch(item)
            }
            Some(_) => NextQueued::Withdraw(self.take_all()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(texts: &[&str]) -> InputQueue {
        let mut queue = InputQueue::default();
        for (at, text) in texts.iter().enumerate() {
            queue
                .push(format!("q-{at}"), UserInput::from(*text))
                .unwrap();
        }
        queue
    }

    fn binding(root: &std::path::Path, id: &str) -> crate::SessionBinding {
        let manager = Arc::new(atomcode_capabilities::session::SessionManager::with_root(
            root,
        ));
        let lease = manager.acquire_lease(id).unwrap();
        crate::SessionBinding::test_binding(id, manager, lease, None)
    }

    #[test]
    fn drafts_are_session_local_and_survive_failed_delivery_and_normal_withdrawal() {
        let root = tempfile::tempdir().unwrap();
        let a = binding(root.path(), "a");
        let b = binding(root.path(), "b");
        let mut queue = InputQueue::default();
        let input = UserInput {
            text: "带图".into(),
            images: vec![ImageContent {
                media_type: "image/png".into(),
                data: "AQID".into(),
            }],
        };
        queue.bind(Some(&a)).unwrap();
        queue.push("tui-1".into(), input.clone()).unwrap();
        queue.bind(Some(&b)).unwrap();
        assert!(queue.previews().is_empty());
        queue.bind(Some(&a)).unwrap();
        assert_eq!(queue.next(), NextQueued::Nothing);
        let draft = queue.previews().pop().unwrap();
        assert!(draft.recovered);
        assert_eq!(draft.images, 1);
        assert_eq!(queue.find(&draft.receipt).unwrap().input, input);
        queue.forwarded(draft.receipt.clone());
        assert!(queue.answered(&draft.receipt, true).unwrap());
        queue.push("tui-1".into(), UserInput::from("new")).unwrap();
        queue.turn_finished(StopReason::Cancelled);
        assert!(
            matches!(queue.next(), NextQueued::Withdraw(items) if items.len()==1 && items[0].input.text=="new")
        );
        queue.save().unwrap();
        assert_eq!(queue.previews(), vec![draft]);
        drop(queue);
        a.manager.delete(&a.lease).unwrap();
        assert!(!root.path().join("a.queue").exists());
    }

    /// Leaving is not a stop: nothing is handed back, and nothing is lost,
    /// whether it was still waiting or already on its way to a turn.
    #[test]
    fn a_kept_queue_outlives_the_stop_and_the_shutdown_that_follow() {
        let root = tempfile::tempdir().unwrap();
        let a = binding(root.path(), "a");
        let mut queue = InputQueue::default();
        queue.bind(Some(&a)).unwrap();
        for (receipt, text) in [("q-0", "taken"), ("q-1", "in flight"), ("q-2", "waiting")] {
            queue.push(receipt.into(), UserInput::from(text)).unwrap();
        }
        queue.forwarded("q-0".into());
        queue.forwarded("q-1".into());

        assert!(queue.keep());
        assert!(!queue.keep(), "said once");
        queue.turn_finished(StopReason::Cancelled);
        assert_eq!(queue.next(), NextQueued::Nothing, "a stop takes no draft");
        assert!(!queue.answered("q-0", false).unwrap(), "a turn took it");
        assert!(queue.answered("q-1", true).unwrap(), "refused, so kept");
        assert!(queue.take_all().is_empty());
        queue.save().unwrap();
        drop(queue);

        let mut reopened = InputQueue::default();
        reopened.bind(Some(&a)).unwrap();
        let texts: Vec<_> = reopened.previews().into_iter().map(|p| p.text).collect();
        assert_eq!(texts, ["in flight", "waiting"]);
    }

    #[test]
    fn a_queue_with_nowhere_to_be_kept_is_still_handed_back() {
        let mut queue = queue(&["a"]);
        assert!(!queue.keep());
        queue.turn_finished(StopReason::Cancelled);
        assert!(matches!(queue.next(), NextQueued::Withdraw(items) if items.len() == 1));
    }

    #[test]
    fn unavailable_or_unknown_queue_never_acknowledges_or_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let binding = binding(root.path(), "a");
        let mut queue = InputQueue::default();
        queue.bind(Some(&binding)).unwrap();
        let path = root.path().join("a.queue");
        std::fs::create_dir(&path).unwrap();
        assert!(queue
            .push("one".into(), UserInput::from("unsaved"))
            .is_err());
        assert!(queue.previews().is_empty());
        std::fs::remove_dir(&path).unwrap();
        for data in [
            r#"{"version":2,"session_id":"a","items":[]}"#,
            r#"{"version":1,"session_id":"b","items":[]}"#,
            "{",
        ] {
            std::fs::write(&path, data).unwrap();
            let mut queue = InputQueue::default();
            assert!(queue.bind(Some(&binding)).is_err());
            assert!(queue
                .push("two".into(), UserInput::from("also unsaved"))
                .is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), data);
        }
    }

    fn dispatched(next: NextQueued) -> String {
        match next {
            NextQueued::Dispatch(item) => item.input.text,
            other => panic!("expected a dispatch, got {other:?}"),
        }
    }

    #[test]
    fn one_message_goes_per_finished_turn_in_order() {
        let mut queue = queue(&["first", "second"]);
        queue.turn_finished(StopReason::Stopped);
        assert_eq!(dispatched(queue.next()), "first");
        // Its turn has not been seen to open yet, and then not to end.
        assert_eq!(queue.next(), NextQueued::Nothing);
        queue.arrived(Some("q-0"));
        assert_eq!(
            queue.next(),
            NextQueued::Dispatch(QueuedInput {
                receipt: "q-1".into(),
                recovered: false,
                input: UserInput::from("second"),
            }),
            "after the first submit arrived the loop only calls next() again \
             once idle, which means the first turn ended"
        );
    }

    #[test]
    fn a_turn_that_did_not_finish_by_itself_hands_everything_back() {
        for reason in [
            StopReason::Cancelled,
            StopReason::ProviderError,
            StopReason::MaxRounds,
        ] {
            let mut queue = queue(&["a", "b"]);
            queue.turn_finished(reason);
            match queue.next() {
                NextQueued::Withdraw(items) => {
                    let texts: Vec<_> = items.iter().map(|i| i.input.text.as_str()).collect();
                    assert_eq!(texts, ["a", "b"], "{reason:?}");
                }
                other => panic!("{reason:?}: expected a withdrawal, got {other:?}"),
            }
            assert!(queue.idle());
        }
    }

    #[test]
    fn only_the_queue_s_own_submit_clears_the_wait() {
        let mut queue = queue(&["a", "b"]);
        assert_eq!(dispatched(queue.next()), "a");
        queue.arrived(Some("someone-else"));
        queue.arrived(None);
        assert_eq!(queue.next(), NextQueued::Nothing);
        queue.dispatch_failed("q-0");
        assert_eq!(dispatched(queue.next()), "b");
    }

    #[test]
    fn taking_one_out_keeps_the_rest_in_order() {
        let mut queue = queue(&["a", "b", "c"]);
        assert_eq!(
            queue.find("q-1").map(|i| i.input.text.clone()),
            Some("b".into())
        );
        queue.remove("q-1").unwrap();
        assert_eq!(queue.find("q-1"), None, "already gone");
        let texts: Vec<_> = queue.previews().into_iter().map(|p| p.text).collect();
        assert_eq!(texts, ["a", "c"]);
    }
}
