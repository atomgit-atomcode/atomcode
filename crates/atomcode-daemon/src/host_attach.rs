//! One window per session.
//!
//! A daemon serves many sessions at once — two terminals on two sessions is the
//! point of a shared daemon. One session belongs to one window, though: two
//! windows driving the same runtime would interleave their commands and answer
//! each other's approvals, and each would draw the other's turns as its own.
//!
//! So a window identifies itself (`client_id`, one per `--attach`), the
//! long-lived streams claim its session for that window, and a *different*
//! window asking for the same one is refused **by name** — not quietly folded
//! into the first, and not given a second runtime (two runtimes appending to one
//! log would break its sequence).
//!
//! Four properties matter as much as the refusal:
//!
//! - **Reconnecting is not refused.** The claim names its owner, so the same
//!   window opening a stream again takes it back rather than waiting for the
//!   old stream to be noticed as dead.
//! - **The claim does not outlive its socket.** The stream task also watches
//!   `Sender::closed`, so a window that vanished releases its session as soon
//!   as the connection drops — not only when the next event happens to flow.
//! - **A window's streams hold the session together.** A window opens an event
//!   stream *and* a notice stream, so each stream claims its own role and all of
//!   them keep the session. A reconnect replaces the stream of the same role —
//!   that one is told it has been superseded — and leaves the other alone: if
//!   the second stream displaced the first, the first would stop forwarding
//!   while its window was still watching.
//! - **A command holds the session while it runs.** The check that the caller
//!   owns the session and the dispatch itself happen under one claim: without
//!   that, a window whose stream died between the two would have its command
//!   land on a session another window had just taken over.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Which of a window's long-lived streams is claiming the session.
///
/// A window opens two: the one carrying the runtime's events and the one
/// carrying notices. They must both live — so they claim *by role*, and a
/// reconnect replaces only the stream of the same role. Without the role, the
/// second stream would displace the first and the first would stop forwarding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Stream {
    Events,
    Notices,
}

/// One holder of a session.
struct Holder {
    /// Set when a newer stream of the same window and role took over: the old
    /// stream must stop forwarding, or it would keep pushing this session's
    /// events to a window that has moved on.
    superseded: Arc<AtomicBool>,
}

/// The session one window is driving.
pub(crate) struct Claim {
    session: String,
    /// The stream this claim is for, or `None` for a short borrow.
    stream: Option<Stream>,
    /// This holder's own flag. Two claims of the same window share the session
    /// but not this flag: only a *stream* claim supersedes older ones.
    holder: Arc<Holder>,
}

impl Claim {
    /// Whether a newer stream of this window took over.
    ///
    /// The old stream must stop forwarding when this turns true: it would keep
    /// pushing this session's events to a screen that has moved on.
    pub(crate) fn is_superseded(&self) -> bool {
        self.holder.superseded.load(Ordering::SeqCst)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut claims = claimed().lock().unwrap_or_else(|e| e.into_inner());
        let Some(held) = claims.get_mut(&self.session) else {
            return;
        };
        // This holder is gone. The session stays claimed while anything else —
        // the window's other stream, or a command that borrowed it — still
        // holds it.
        match self.stream {
            Some(stream) => {
                // Only remove the entry if it is still *our* holder: a
                // reconnect may have replaced it, and the live stream's claim
                // must not be dropped by the dead one.
                if held
                    .streams
                    .get(&stream)
                    .is_some_and(|holder| Arc::ptr_eq(holder, &self.holder))
                {
                    held.streams.remove(&stream);
                }
            }
            None => held
                .borrows
                .retain(|holder| !Arc::ptr_eq(holder, &self.holder)),
        }
        if held.streams.is_empty() && held.borrows.is_empty() {
            claims.remove(&self.session);
        }
    }
}

struct Held {
    client: String,
    /// One holder per stream role of this window.
    streams: HashMap<Stream, Arc<Holder>>,
    /// Short holds taken by commands that are running.
    borrows: Vec<Arc<Holder>>,
}

fn claimed() -> &'static Mutex<HashMap<String, Held>> {
    static CLAIMS: OnceLock<Mutex<HashMap<String, Held>>> = OnceLock::new();
    CLAIMS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Take this session for `client`'s `stream`, or `None` when another window has
/// it.
///
/// The same `client` may claim it again at any time: that is what a reconnect
/// looks like from here. A reconnect replaces the holder **of the same role**
/// and tells it that it has been superseded: without that, a window whose first
/// stream is still open (a half-dead connection, a reconnect that did not close
/// the old one) would keep pushing this session's events to a screen that has
/// moved on.
///
/// The window's stream of the *other* role is left alone. It is still being
/// watched: displacing it would stop its forwarding while nothing had gone
/// wrong, and its later release would then leave a session that was still on
/// screen available to another window.
pub(crate) fn claim(session: &str, client: &str, stream: Stream) -> Option<Claim> {
    let mut claims = claimed().lock().unwrap_or_else(|e| e.into_inner());
    if !claims.contains_key(session) {
        claims.insert(
            session.to_string(),
            Held {
                client: client.to_string(),
                streams: HashMap::new(),
                borrows: Vec::new(),
            },
        );
    }
    let held = claims.get_mut(session).expect("just inserted");
    if held.client != client {
        return None;
    }
    let replaced = held.streams.insert(
        stream,
        Arc::new(Holder {
            superseded: Arc::new(AtomicBool::new(false)),
        }),
    );
    if let Some(replaced) = replaced {
        // The old stream of this role is done.
        replaced.superseded.store(true, Ordering::SeqCst);
    }
    let holder = Arc::clone(held.streams.get(&stream).expect("just inserted"));
    Some(Claim {
        session: session.to_string(),
        stream: Some(stream),
        holder,
    })
}

/// Hold this session for `client` while something runs, or `None` when the
/// session is not this window's.
///
/// Unlike [`claim`], this does not supersede the window's streams — it is a
/// short hold, not a new stream — and it does not create a claim out of
/// nothing: the window must already hold the session, which is what "open the
/// event stream first" means.
///
/// The guard keeps the session held for as long as it lives, so the check and
/// the action it guards cannot be separated by the session changing hands.
pub(crate) fn borrow(session: &str, client: &str) -> Option<Claim> {
    let mut claims = claimed().lock().unwrap_or_else(|e| e.into_inner());
    let held = claims.get_mut(session)?;
    if held.client != client {
        return None;
    }
    let holder = Arc::new(Holder {
        superseded: Arc::new(AtomicBool::new(false)),
    });
    held.borrows.push(Arc::clone(&holder));
    Some(Claim {
        session: session.to_string(),
        stream: None,
        holder,
    })
}

/// Whether this holder has been superseded by a newer stream of its window.
///
/// Test-only: the streams read the flag through [`Claim::is_superseded`], and a
/// second spelling of it would be dead code in every other build.
#[cfg(test)]
pub(crate) fn is_superseded(holder: &Holder) -> bool {
    holder.superseded.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_session_belongs_to_one_window() {
        let first =
            claim("session-a", "window-1", Stream::Events).expect("the first window takes it");
        assert!(
            claim("session-a", "window-2", Stream::Events).is_none(),
            "a second window on the same session is refused"
        );
        // A different session is a different window's business.
        let other =
            claim("session-b", "window-2", Stream::Events).expect("another session stays free");
        assert!(borrow("session-a", "window-1").is_some());
        assert!(borrow("session-a", "window-2").is_none());
        drop(first);
        assert!(
            claim("session-a", "window-2", Stream::Events).is_some(),
            "the session frees up when its window goes away"
        );
        drop(other);
    }

    /// A window opens two streams; both keep the session, and neither may stop
    /// the other.
    ///
    /// The two roles are what makes this true. Claiming by window alone had the
    /// notice stream mark the event stream superseded, so the event stream
    /// stopped forwarding while its window was still watching — and the shape
    /// of the table, not the order of two requests, decided that.
    #[test]
    fn a_windows_two_streams_each_hold_the_session() {
        let events =
            claim("session-d", "window-1", Stream::Events).expect("the event stream claims it");
        let notices =
            claim("session-d", "window-1", Stream::Notices).expect("the notice stream joins it");
        assert!(
            !is_superseded(&events.holder),
            "the other role must not stop the event stream"
        );
        assert!(
            !is_superseded(&notices.holder),
            "nor the event stream stop the notice stream"
        );
        drop(events);
        assert!(
            borrow("session-d", "window-1").is_some(),
            "the session is still this window's while its other stream lives"
        );
        assert!(
            claim("session-d", "window-2", Stream::Events).is_none(),
            "and no other window may take it meanwhile"
        );
        drop(notices);
        assert!(
            claim("session-d", "window-2", Stream::Events).is_some(),
            "the session frees up when the last of the window's streams lets go"
        );
    }

    /// A reconnect takes the session back, and the old stream is told to stop.
    ///
    /// Without the notice, the old stream kept pushing this session's events
    /// to a screen that had moved on, while another window could take a
    /// session that was still on the old screen.
    #[test]
    fn a_reconnect_supersedes_the_old_stream() {
        let first = claim("session-e", "window-1", Stream::Events).expect("first claim");
        let again =
            claim("session-e", "window-1", Stream::Events).expect("a reconnect is not refused");
        assert!(
            is_superseded(&first.holder),
            "the old stream is told that it has been replaced"
        );
        assert!(
            !is_superseded(&again.holder),
            "the new stream is the live one"
        );
        drop(first);
        assert!(
            borrow("session-e", "window-1").is_some(),
            "the old stream's late drop must not release the session"
        );
        drop(again);
        assert!(
            claim("session-e", "window-2", Stream::Events).is_some(),
            "the session frees up when the window is gone"
        );
    }

    /// A command holds the session while it runs.
    ///
    /// The check and the action it guards cannot be separated by the session
    /// changing hands: the borrow keeps it held.
    #[test]
    fn a_borrow_keeps_the_session_while_the_command_runs() {
        let stream = claim("session-f", "window-1", Stream::Events).expect("the stream claims it");
        let held = borrow("session-f", "window-1").expect("the window may drive it");
        // The window's stream died while the command was in flight.
        drop(stream);
        assert!(
            claim("session-f", "window-2", Stream::Events).is_none(),
            "another window must not take the session while the command runs"
        );
        drop(held);
        assert!(
            claim("session-f", "window-2", Stream::Events).is_some(),
            "and it may once the command is done"
        );
    }
}
