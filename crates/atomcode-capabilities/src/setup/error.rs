//! Public setup error type shared by setup callers.

use atomcode_i18n::product::{t as pt, Msg as PMsg};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SetupError {
    // ── Lock ──
    #[error("{}", pt(PMsg::CapSetupAlreadyRunning { pid: &.pid.to_string(), host: &.host, start_time: &.start_time }))]
    LockHeld {
        pid: u32,
        start_time: String,
        host: String,
    },

    #[error("{}", pt(PMsg::CapSetupLockIo { error: &.0.to_string() }))]
    LockIo(#[source] std::io::Error),

    // ── Catch-all wrapper ──
    #[error("{}", pt(PMsg::CapSetupUnexpectedIo { error: &.0.to_string() }))]
    Io(#[from] std::io::Error),

    #[error("{}", pt(PMsg::CapSetupUnexpected { error: &.0.to_string() }))]
    Other(#[from] anyhow::Error),
}

pub type SetupResult<T> = Result<T, SetupError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_lock_held_includes_pid_and_host() {
        let e = SetupError::LockHeld {
            pid: 1234,
            start_time: "2026-05-19T10:00:00Z".into(),
            host: "macbook".into(),
        };
        let s = format!("{e}");
        assert!(s.contains("1234"));
        assert!(s.contains("macbook"));
        assert!(s.contains("--force"));
    }
}
