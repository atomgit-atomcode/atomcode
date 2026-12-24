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
//! - removed by the person → no receipt answer. It never reached an agent, and
//!   a `Rejected` would tell front ends to hand the text back. It just leaves
//!   the list.

use super::*;

/// One queued message, as front ends draw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedPreview {
    /// The receipt the driver queued it under, used to act on it.
    pub receipt: atomcode_kernel::event::CommandId,
    pub text: String,
    /// How many pictures ride with it. The bytes stay in the runtime.
    pub images: usize,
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

#[derive(Clone, Debug)]
pub(super) struct QueuedInput {
    pub receipt: atomcode_kernel::event::CommandId,
    pub input: UserInput,
}

/// The waiting messages, plus the two facts that decide when the next one goes.
#[derive(Debug, Default)]
pub(super) struct InputQueue {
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

impl PartialEq for QueuedInput {
    fn eq(&self, other: &Self) -> bool {
        self.receipt == other.receipt && self.input == other.input
    }
}

impl InputQueue {
    pub fn idle(&self) -> bool {
        self.items.is_empty() && self.dispatching.is_none()
    }

    pub fn push(&mut self, receipt: atomcode_kernel::event::CommandId, input: UserInput) {
        self.items.push_back(QueuedInput { receipt, input });
    }

    pub fn take(&mut self, receipt: &str) -> Option<QueuedInput> {
        let at = self.items.iter().position(|item| item.receipt == receipt)?;
        self.items.remove(at)
    }

    pub fn take_all(&mut self) -> Vec<QueuedInput> {
        self.items.drain(..).collect()
    }

    pub fn previews(&self) -> Vec<QueuedPreview> {
        self.items
            .iter()
            .map(|item| QueuedPreview {
                receipt: item.receipt.clone(),
                text: item.input.text.clone(),
                images: item.input.images.len(),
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
    pub fn answered(&mut self, receipt: &str, refused: bool) {
        if self.forwarded.remove(receipt) && refused {
            self.owes_list = true;
        }
    }

    /// Whether a hand-back is still waiting for the list that closes it.
    pub fn take_owed_list(&mut self) -> bool {
        std::mem::take(&mut self.owes_list)
    }

    /// Called only when the runtime has no turn, held or running. The
    /// next message goes only after a turn that ended by itself.
    pub fn next(&mut self) -> NextQueued {
        if self.dispatching.is_some() || self.items.is_empty() {
            return NextQueued::Nothing;
        }
        match self.last_outcome.take() {
            // `None`: no turn has ended since the last dispatch. A submit sent
            // by the queue was refused before it opened a turn. That refusal has
            // already been answered (`dispatch_failed`), and the rest of the
            // queue is still owed its turn.
            Some(StopReason::Stopped) | None => {
                let item = self.items.pop_front().expect("checked non-empty");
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
            queue.push(format!("q-{at}"), UserInput::from(*text));
        }
        queue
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
        assert_eq!(queue.take("q-1").map(|i| i.input.text), Some("b".into()));
        assert_eq!(queue.take("q-1"), None, "already gone");
        let texts: Vec<_> = queue.previews().into_iter().map(|p| p.text).collect();
        assert_eq!(texts, ["a", "c"]);
    }
}
