//! What a stored session asks of a person who is not looking at it: a turn that
//! ended unseen, and a turn that was cut off when its process went away.
//!
//! Neither is conversation. The unread mark is a file beside the log, there or
//! not, so a session from before it existed reads as seen. The cut-off turn is
//! not kept at all: the log says it by itself, a turn without an end that no
//! runtime holds.
use std::fs;
use std::io;

use atomcode_kernel::event::StopReason;
use atomcode_kernel::session::{LoggedEvent, SessionEvent};

use super::events::SessionActivity;
use super::manager::{io_at, SessionLease, SessionManager, SessionOrigin, SessionResult};

/// How far back a cut-off turn is still offered. Older ones are history: a
/// person who upgrades is not asked about every window they closed last year.
pub const INTERRUPTED_OFFERED_FOR_MS: u64 = 7 * 24 * 60 * 60 * 1_000;

/// A turn whose process went away before it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterruptedTurn {
    /// When the log was last written, Unix milliseconds.
    pub at: u64,
    /// The prompt was accepted and nothing was done with it: opening the
    /// session hands the prompt back instead of reporting a half-done turn.
    pub unanswered: bool,
}

impl SessionManager {
    /// Whether a turn of `id` ended and nobody has looked at it since. A mark
    /// that cannot be read is no mark: it is a hint, never a reason to fail.
    pub fn is_unread(&self, id: &str) -> bool {
        self.path_for(id, "unread")
            .is_ok_and(|path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()))
    }

    /// Put the unread mark on `id`, or take it off. Needs no lease: a page that
    /// looks at a session is not the runtime that holds it, and the last word
    /// wins. Only a session that exists is marked, so nothing is left behind a
    /// deleted one.
    pub fn set_unread(&self, id: &str, unread: bool) -> SessionResult<()> {
        let path = self.path_for(id, "unread")?;
        if unread {
            if !self.is_event_session(id) || self.is_unread(id) {
                return Ok(());
            }
            // Empty and lost at worst with the power: no reason to wait for the
            // disk while a finished turn is being told to the pages.
            return match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                    Err(io_at(&path, error))
                }
                _ => Ok(()),
            };
        }
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(io_at(&path, error)),
            _ => Ok(()),
        }
    }

    /// The turn of `id` that never ended, or `None` when the last one did, or
    /// when a runtime still holds the session and may be working on it.
    ///
    /// The end of the log is read first, and the whole of it only for a session
    /// that looks cut off, so asking this of a long list stays cheap.
    pub fn interrupted_turn(&self, id: &str) -> SessionResult<Option<InterruptedTurn>> {
        if !self.is_event_session(id) || self.lease_is_held(id)? {
            return Ok(None);
        }
        if !matches!(
            self.activity_from_log_tail(id)?,
            Some(SessionActivity::Running | SessionActivity::Waiting)
        ) {
            return Ok(None);
        }
        let events = self.load_events(id)?;
        // A copy of a conversation that was running carries the unfinished turn
        // of the original. That one is not this session's to go on with.
        let inherited = self.read_event_header(id)?.inherited.min(events.len());
        let own = &events[inherited..];
        if super::events::unterminated_turn(own).is_none() {
            return Ok(None);
        }
        Ok(own.last().map(|last| InterruptedTurn {
            at: last.at,
            unanswered: super::events::unanswered_prompt(own).is_some(),
        }))
    }

    /// The sessions of this project a person can still go on with after their
    /// last turn was cut off. An unattended run is not one: its schedule runs
    /// it again.
    pub fn recently_interrupted(&self, now_ms: u64) -> Vec<String> {
        let since = now_ms.saturating_sub(INTERRUPTED_OFFERED_FOR_MS);
        self.list()
            .into_iter()
            .filter(|meta| {
                u64::try_from(meta.updated_at).unwrap_or(0) >= since
                    && !matches!(
                        meta.origin,
                        SessionOrigin::Scheduled | SessionOrigin::Delegated
                    )
            })
            .filter(|meta| matches!(self.interrupted_turn(&meta.id), Ok(Some(_))))
            .map(|meta| meta.id)
            .collect()
    }

    /// Give the cut-off turn its end without going on with it. What it had done
    /// is kept the way opening the session keeps it; a prompt nothing was done
    /// with ends as cancelled, so opening the session does not send it again.
    pub fn close_interrupted_turn(&self, lease: &SessionLease) -> SessionResult<()> {
        if self.recover_interrupted_turn(lease)?.is_some() {
            return Ok(());
        }
        let events = self.load_events(lease.id())?;
        let inherited = self.read_event_header(lease.id())?.inherited;
        let own = &events[inherited.min(events.len())..];
        let (Some(turn), Some(last)) = (super::events::unterminated_turn(own), own.last()) else {
            return Ok(());
        };
        self.append_events(
            lease,
            &[LoggedEvent {
                seq: last.seq + 1,
                at: super::now_ms().max(0) as u64,
                event: SessionEvent::TurnEnd {
                    turn,
                    stop: StopReason::Cancelled,
                    error: None,
                },
            }],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::manager::{SessionMeta, StorageOwner};
    use atomcode_kernel::session::SessionHeader;

    fn log(events: Vec<SessionEvent>) -> Vec<LoggedEvent> {
        events
            .into_iter()
            .enumerate()
            .map(|(i, event)| LoggedEvent {
                seq: i as u64 + 1,
                at: 1_000 + i as u64,
                event,
            })
            .collect()
    }

    fn prompt() -> Vec<SessionEvent> {
        vec![
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::UserMessage {
                turn: 1,
                text: "fix the build".into(),
                images: vec![],
            },
        ]
    }

    fn working() -> Vec<SessionEvent> {
        let mut events = prompt();
        events.push(SessionEvent::ReplyCheckpoint {
            turn: 1,
            round: 1,
            text: "looking".into(),
            reasoning: String::new(),
            reset: true,
            provider_call: false,
        });
        events
    }

    fn session(
        inherited: usize,
        events: Vec<SessionEvent>,
    ) -> (tempfile::TempDir, SessionManager, SessionLease) {
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(dir.path().join("0123456789abcdef"));
        let lease = manager.acquire_lease("one").unwrap();
        let mut meta = SessionMeta::new("one", "/work", 10);
        meta.owner = StorageOwner::Native;
        let mut header = SessionHeader::new("one");
        header.inherited = inherited;
        manager
            .create_event_session(&lease, &header, &meta)
            .unwrap();
        manager.append_events(&lease, &log(events)).unwrap();
        (dir, manager, lease)
    }

    #[test]
    fn a_session_is_unread_until_it_is_looked_at_and_the_mark_goes_with_it() {
        let (_dir, manager, lease) = session(0, prompt());
        assert!(!manager.is_unread("one"), "no mark reads as seen");
        manager.set_unread("one", true).unwrap();
        manager.set_unread("one", true).unwrap();
        assert!(manager.is_unread("one"));
        manager.set_unread("one", false).unwrap();
        manager.set_unread("one", false).unwrap();
        assert!(!manager.is_unread("one"));

        manager.set_unread("one", true).unwrap();
        manager.delete(&lease).unwrap();
        assert!(!manager.is_unread("one"));
        manager.set_unread("one", true).unwrap();
        assert!(!manager.is_unread("one"), "nothing marks a deleted session");
    }

    #[test]
    fn a_turn_is_interrupted_only_once_its_runtime_is_gone() {
        let (_dir, manager, lease) = session(0, working());
        assert_eq!(manager.interrupted_turn("one").unwrap(), None);
        drop(lease);
        assert_eq!(
            manager.interrupted_turn("one").unwrap(),
            Some(InterruptedTurn {
                at: 1_002,
                unanswered: false
            })
        );
        // Opening it records the end; it is not offered a second time.
        let lease = manager.acquire_lease("one").unwrap();
        manager.recover_interrupted_turn(&lease).unwrap().unwrap();
        drop(lease);
        assert_eq!(manager.interrupted_turn("one").unwrap(), None);
    }

    #[test]
    fn a_prompt_nothing_was_done_with_is_told_apart() {
        let (_dir, manager, lease) = session(0, prompt());
        drop(lease);
        assert!(manager.interrupted_turn("one").unwrap().unwrap().unanswered);
    }

    #[test]
    fn only_recent_work_a_person_started_is_offered() {
        const DAY: i64 = 24 * 60 * 60 * 1_000;
        const NOW: i64 = 1_800_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(dir.path());
        for (id, updated, origin) in [
            ("recent", NOW - DAY, SessionOrigin::Manual),
            ("old", NOW - 30 * DAY, SessionOrigin::Manual),
            ("scheduled", NOW - DAY, SessionOrigin::Scheduled),
            ("delegated", NOW - DAY, SessionOrigin::Delegated),
        ] {
            let lease = manager.acquire_lease(id).unwrap();
            let mut meta = SessionMeta::new(id, "/work", updated);
            meta.owner = StorageOwner::Native;
            meta.origin = origin;
            // Cut off in its first turn: the index does not count it yet.
            assert_eq!(meta.message_count, 0);
            manager
                .create_event_session(&lease, &SessionHeader::new(id), &meta)
                .unwrap();
            manager.append_events(&lease, &log(working())).unwrap();
        }
        assert_eq!(manager.recently_interrupted(NOW as u64), ["recent"]);
    }

    #[test]
    fn a_turn_a_person_does_not_go_on_with_is_not_offered_again() {
        for events in [working(), prompt()] {
            let unanswered = events.len() == 2;
            let (_dir, manager, lease) = session(0, events);
            drop(lease);
            assert!(manager.interrupted_turn("one").unwrap().is_some());
            let lease = manager.acquire_lease("one").unwrap();
            manager.close_interrupted_turn(&lease).unwrap();
            let closed = manager.load_events("one").unwrap();
            manager.close_interrupted_turn(&lease).unwrap();
            assert_eq!(manager.load_events("one").unwrap(), closed);
            drop(lease);
            assert_eq!(manager.interrupted_turn("one").unwrap(), None);
            // The words stay in the conversation, and are not sent again.
            assert!(manager
                .project_snapshot("one")
                .unwrap()
                .messages
                .iter()
                .any(|message| message.text == "fix the build"));
            assert!(super::super::events::unanswered_prompt(&closed).is_none());
            assert_eq!(
                matches!(
                    closed.last().unwrap().event,
                    SessionEvent::TurnEnd {
                        stop: StopReason::Cancelled,
                        ..
                    }
                ),
                unanswered
            );
        }
    }

    #[test]
    fn a_finished_turn_and_an_inherited_one_are_not_interrupted() {
        let mut events = working();
        events.push(SessionEvent::TurnEnd {
            turn: 1,
            stop: StopReason::Stopped,
            error: None,
        });
        let (_dir, manager, lease) = session(0, events);
        drop(lease);
        assert_eq!(manager.interrupted_turn("one").unwrap(), None);

        let (_dir, manager, lease) = session(3, working());
        drop(lease);
        assert_eq!(manager.interrupted_turn("one").unwrap(), None);
    }
}
