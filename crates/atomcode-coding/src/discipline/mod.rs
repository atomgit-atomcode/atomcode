//! Coding-specific *discipline*: the behaviours that make this a CODING agent
//! rather than a generic tool-runner.
//!
//! The opening request may carry a project check as context. Separately, the
//! `verify-cadence` row in [`crate::on_harness`] asks [`unverified_edit`] and
//! sends [`NUDGE`] when an edit still needs verification.

pub(crate) mod project_check;
mod verify;

pub use verify::{unverified_edit, NudgedEdit, NUDGE};

pub(crate) use verify::{background_exit_code, started_job};
