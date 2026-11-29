//! One window per session.
//!
//! A daemon serves many sessions at once — two terminals on two sessions is the
//! point of a shared daemon. One session belongs to one window, though: two
//! windows driving the same runtime would interleave their commands and answer
//! each other's approvals, and each would draw the other's turns as its own.
//!
//! So a window identifies itself (`client_id`, one per `--attach`), the
//! long-lived event stream claims its session for that window, and a *different*
//! window asking for the same one is refused **by name** — not quietly folded
//! into the first, and not given a second runtime (two runtimes appending to one
//! log would break its sequence).
//!
//! Two properties matter as much as the refusal:
//!
//! - **Reconnecting is not refused.** The claim names its owner, so the same
//!   window opening the stream again takes it back rather than waiting for the
//!   old stream to be noticed as dead.
//! - **The claim does not outlive its socket.** The stream task also watches
//!   [`Sender::closed`], so a window that vanished releases its session as soon
//!   as the connection drops — not only when the next event happens to flow.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// The session one window is driving.
pub(crate) struct Claim {
    session: String,
    /// Which claim this is, not just who made it: a window that reconnected
    /// holds the session under a newer claim, and the old stream's late drop
    /// must not release it.
    generation: u64,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut claims = claimed().lock().unwrap_or_else(|e| e.into_inner());
        if claims
            .get(&self.session)
            .is_some_and(|held| held.generation == self.generation)
        {
            claims.remove(&self.session);
        }
    }
}

struct Held {
    client: String,
    generation: u64,
}

fn claimed() -> &'static Mutex<HashMap<String, Held>> {
    static CLAIMS: OnceLock<Mutex<HashMap<String, Held>>> = OnceLock::new();
    CLAIMS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Take this session for `client`, or `None` when another window has it.
///
/// The same `client` may claim it again at any time: that is what a reconnect
/// looks like from here, and it replaces the older claim rather than being
/// refused by it.
pub(crate) fn claim(session: &str, client: &str) -> Option<Claim> {
    let mut claims = claimed().lock().unwrap_or_else(|e| e.into_inner());
    if claims
        .get(session)
        .is_some_and(|held| held.client != client)
    {
        return None;
    }
    let generation = next_generation();
    claims.insert(
        session.to_string(),
        Held {
            client: client.to_string(),
            generation,
        },
    );
    Some(Claim {
        session: session.to_string(),
        generation,
    })
}

/// Whether `client` is the window that holds this session.
///
/// A command is only answered for the window that owns the session's stream: a
/// window that lost the race for it must not approve someone else's request.
pub(crate) fn held_by(session: &str, client: &str) -> bool {
    claimed()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session)
        .is_some_and(|held| held.client == client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_session_belongs_to_one_window() {
        let first = claim("session-a", "window-1").expect("the first window takes it");
        assert!(
            claim("session-a", "window-2").is_none(),
            "a second window on the same session is refused"
        );
        // A different session is a different window's business.
        let other = claim("session-b", "window-2").expect("another session stays free");
        assert!(held_by("session-a", "window-1"));
        assert!(!held_by("session-a", "window-2"));
        drop(first);
        assert!(
            claim("session-a", "window-2").is_some(),
            "the session frees up when its window goes away"
        );
        drop(other);
    }

    #[test]
    fn the_same_window_takes_its_session_back_after_a_reconnect() {
        let first = claim("session-c", "window-1").expect("first claim");
        let again = claim("session-c", "window-1").expect("a reconnect is not refused");
        drop(first);
        assert!(
            held_by("session-c", "window-1"),
            "the old stream's late drop must not release the new claim"
        );
        drop(again);
        assert!(!held_by("session-c", "window-1"));
    }
}
