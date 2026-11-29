//! One remote window per session.
//!
//! A daemon serves many sessions at once — two terminals on two sessions is the
//! point of a shared daemon. One session belongs to one window, though: two
//! windows driving the same runtime would interleave their commands and answer
//! each other's approvals, and each would draw the other's turns as its own.
//!
//! So the long-lived stream that carries a window's events claims its session;
//! a second window asking for the same one is refused **by name**, not quietly
//! given a second runtime (two runtimes appending to one log would break its
//! sequence) and not silently folded into the first.
//!
//! The claim is released when the stream ends, which is what happens when the
//! window goes away.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// The session one window is driving.
pub(crate) struct Claim(String);

impl Drop for Claim {
    fn drop(&mut self) {
        let claims = claimed();
        let mut claims = claims.lock().unwrap_or_else(|e| e.into_inner());
        claims.remove(&self.0);
    }
}

fn claimed() -> &'static Mutex<HashSet<String>> {
    static CLAIMS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    CLAIMS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Take this session for one window, or `None` when another window already has
/// it.
pub(crate) fn claim(session: &str) -> Option<Claim> {
    let claims = claimed();
    let mut claims = claims.lock().unwrap_or_else(|e| e.into_inner());
    if claims.contains(session) {
        return None;
    }
    claims.insert(session.to_string());
    Some(Claim(session.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_session_belongs_to_one_window() {
        let first = claim("session-a").expect("the first window takes it");
        assert!(
            claim("session-a").is_none(),
            "a second window on the same session is refused"
        );
        // A different session is a different window's business.
        let other = claim("session-b").expect("another session stays free");
        drop(first);
        assert!(
            claim("session-a").is_some(),
            "the session frees up when its window goes away"
        );
        drop(other);
    }
}
