//! Session persistence + cross-session recall (L1).
//!
//! Sessions live under `$ATOMCODE_HOME/sessions/<project_hash>/`. A session's one
//! authority is its event log (`docs/adr/0024`, [`events`]):
//! - `<id>.events` — the header, then every committed fact, appended as it
//!   happens and never rewritten. A resume replays it; the conversation a
//!   snapshot reader wants is projected from it; `recall` and `/worklog` fold
//!   their per-turn records out of it.
//! - `<id>.index` — fast-listing metadata (name / dirs / timestamps / turn_stats),
//!   beside `.ui`, `.rewind`, `.rewind.txn`, `.todos` and `.unread` sidecars.
//!
//! A session a released build kept as `<id>.snapshot` + `<id>.meta` + an
//! `<id>.jsonl` transcript is read as it is and converted the first time it is
//! opened; its files are moved aside, not deleted.
//!
//! What is not the log is driven by kernel seams: [`SnapshotHook`] keeps the
//! index's per-turn statistics and the rewind ledger at `turn_complete`; `recall`
//! and `list_sessions` are normal tools. WALL-CLOCK LIVES ONLY HERE — the kernel is
//! deliberately clock-free — so L1 stamps what it writes via [`now_ms`].

use std::time::{SystemTime, UNIX_EPOCH};

mod attention;
pub mod context;
// Moved to the crate root so a consumer can take the loader without the whole
// session subsystem. Re-exported here so `session::instructions::…` still resolves.
pub use crate::instructions;
pub mod events;
// Bounded display bootstrap; recognizes the todo tool, so it needs `tools`.
#[cfg(feature = "tools")]
pub mod history_seed;
pub mod manager;
pub mod presentation;
pub mod recall;
mod recovery;
pub mod reference;
pub mod rewind;
mod rewind_retention;
pub mod session_list;
pub mod snapshot;
pub mod status_reminder;
pub mod transcript;
mod usage_provider;
mod working_dirs;
pub mod worklog;
pub use attention::{InterruptedTurn, INTERRUPTED_OFFERED_FOR_MS};
pub use context::{is_vcs_note, SessionContextHook};
pub use events::SessionActivity;
pub use manager::{
    aggregate_session_cost, CatalogDiagnostic, CatalogDiagnosticKind, CatalogEntry,
    CatalogLocation, CatalogPresence, CatalogScan, DetachedUsageRecorder, ForkInfo, ImportInfo,
    ImportKind, LoadedSession, ModelCostSummary, ModelUsageStat, NativeSessionRepairOutcome,
    SessionCostReport, SessionLease, SessionManager, SessionMeta, SessionResult, SessionStoreError,
    StorageOwner, TokenBreakdown, TurnStat,
};
pub use presentation::{
    anchor_from_legacy_position, DisplayAnchor, LegacyTurnBoundary, PresentationEntry,
    PresentationFile, PresentationRole,
};
pub use recall::{KeywordIndex, RecallIndex, RecallRequest, RecallTool};
pub use rewind::{
    FileChangeSummary, RewindPoint, WorkspaceCheckpoint, WorkspaceCheckpointError,
    WorkspaceRestoreReceipt,
};
pub use session_list::ListSessionsTool;
pub use snapshot::{CodeRewindUnavailable, RewindTransactionReceipt, SnapshotHook};
pub use status_reminder::{date_note_due, is_date_note};
pub use transcript::{ToolRecord, TurnRecord, TurnTimestamp, UsageRecord};
pub use usage_provider::UsageRecordingProvider;
pub use working_dirs::WorkingDirs;
pub use worklog::{
    build_worklog_prompt, build_worklog_prompt_for, collect_day_turns, local_day_window_ms,
    resolve_worklog_date, WorklogTurn,
};

/// Current wall-clock as epoch MILLISECONDS, UTC. The single L1 time source the
/// persistence hooks stamp records with (the kernel stays clock-free).
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `f` of each item, in the items' order, several at a time.
///
/// For reads of many small files, where the wait is the disk's or a virus
/// scanner's and not the processor's: so never fewer than eight at a time, even
/// on a small machine. The caller works too, and alone if no thread can start.
pub fn side_by_side<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        while let Some((at, item)) = {
            let at = next.fetch_add(1, Ordering::Relaxed);
            items.get(at).map(|item| (at, item))
        } {
            done.push((at, f(item)));
        }
        done
    };
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    // A handful is done before the threads would have started.
    let helpers = (items.len() / 4).min(cores.clamp(8, 16) - 1);
    let mut done = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..helpers)
            .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        let mut done = work();
        for thread in threads {
            done.extend(
                thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
        }
        done
    });
    done.sort_unstable_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, result)| result).collect()
}
