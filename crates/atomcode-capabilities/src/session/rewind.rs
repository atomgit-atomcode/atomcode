//! Per-project workspace checkpoints used by Rewind.
//!
//! The store is an independent Git directory. Every command receives an explicit
//! `--git-dir` and `--work-tree`, so capturing/restoring never touches the user's
//! branch, HEAD, index, or stash. The worktree must itself belong to a Git
//! repository: this keeps ignore semantics predictable and lets the UI fail
//! closed instead of pretending arbitrary filesystem side effects are reversible.

mod turn_sync;

use atomcode_i18n::product::{t as pt, Msg as PMsg};
use atomcode_kernel::message::SessionSnapshot;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub(super) const TURN_CAPTURE_TIMEOUT: Duration = Duration::from_secs(30);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(20);
const REAP_INTERVAL: Duration = Duration::from_millis(2);

/// A single budget shared by lock acquisition and all Git commands in a capture.
///
/// It is used up when the runtime closes, too: closing waits for the thread the
/// capture runs on, and nobody is left to use the result.
pub(super) struct CaptureBudget<'a> {
    cancel: &'a CancellationToken,
    closing: CancellationToken,
    deadline: Instant,
}

impl<'a> CaptureBudget<'a> {
    pub(super) fn new(cancel: &'a CancellationToken, timeout: Duration) -> Self {
        let closing = CancellationToken::new();
        // A runtime drops its tasks before it stops the timers and the I/O that
        // Git is awaited with, so this is said while a wait can still end by it.
        let ended = closing.clone();
        let on_close = closing.clone().drop_guard();
        tokio::spawn(async move {
            let _on_close = on_close;
            ended.cancelled().await;
        });
        Self {
            cancel,
            closing,
            deadline: Instant::now() + timeout,
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled() || self.closing.is_cancelled()
    }

    fn check(&self) -> Result<(), WorkspaceCheckpointError> {
        if self.is_cancelled() {
            Err(WorkspaceCheckpointError::CaptureCancelled)
        } else if Instant::now() >= self.deadline {
            Err(WorkspaceCheckpointError::CaptureTimedOut)
        } else {
            Ok(())
        }
    }

    fn wait_to_retry(&self) -> Result<(), WorkspaceCheckpointError> {
        self.check()?;
        std::thread::sleep(
            LOCK_RETRY_INTERVAL.min(self.deadline.saturating_duration_since(Instant::now())),
        );
        Ok(())
    }
}

impl Drop for CaptureBudget<'_> {
    fn drop(&mut self) {
        // Ends the task that waits for the runtime to close.
        self.closing.cancel();
    }
}

/// Metadata-only phase timing; slow phases remain visible at the default log level.
fn checkpoint_phase<T>(phase: &'static str, action: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let result = action();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let process_id = std::process::id();
    if elapsed_ms >= 1_000 {
        tracing::info!(
            phase,
            elapsed_ms,
            process_id,
            "workspace checkpoint phase finished"
        );
    } else {
        tracing::debug!(
            phase,
            elapsed_ms,
            process_id,
            "workspace checkpoint phase finished"
        );
    }
    result
}

fn nul_paths(output: &[u8]) -> Result<BTreeSet<String>, WorkspaceCheckpointError> {
    output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            let path = std::str::from_utf8(path).map_err(|_| {
                WorkspaceCheckpointError::InvalidPath("non-UTF-8 index path".into())
            })?;
            validate_relative_path(path)?;
            Ok(path.to_string())
        })
        .collect()
}

fn nul_input(paths: &[String]) -> Vec<u8> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    input
}

const STORE_VERSION: &str = "atomcode-rewind-v1";
/// Bumped to 2 in v5.0.5: `before_tree`/`after_tree` became optional (a
/// conversation-only point omits them), a shape an older binary's required-`String`
/// fields cannot deserialize. Writing version 2 makes such a binary reject the whole
/// ledger with a clear "unsupported version" instead of an opaque serde error. We
/// still accept any version in `1..=LEDGER_VERSION` so ledgers written by older
/// binaries remain readable after an upgrade.
pub(crate) const LEDGER_VERSION: u32 = 2;
pub(crate) const TRANSACTION_VERSION: u32 = 1;

/// Whether Code Rewind (workspace snapshots, so `/rewind` can put files back)
/// is on. **On by default**: the store is bounded now — objects shared with the
/// real repository, large files and build/dependency dirs skipped, a 2 GiB free
/// disk floor and a 500 MiB budget with eager gc (`docs/superpowers/plans/
/// 2026-08-28-bounded-code-rewind.md`) — so the disk-exhaustion reason it was
/// switched off for in v5.0.5 no longer holds. `ATOMCODE_CODE_REWIND` set to
/// `0`, `false`, `off` or `no` turns it off; any other value, or none, leaves it on.
pub fn code_rewind_enabled() -> bool {
    !matches!(
        std::env::var("ATOMCODE_CODE_REWIND").ok().as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// Minimum free disk space (bytes) required before attempting a rewind capture
/// (or a rewind restore, which also writes a recovery tree). 2 GiB — a 2 MB
/// floor would only trip once the disk is already full, re-enabling the exact
/// disk-exhaustion incident this circuit breaker exists to prevent.
const DISK_FLOOR_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB

/// Maximum size (bytes) of an individual file that will be included in a rewind snapshot.
const MAX_SNAPSHOT_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// Maximum total size (bytes) of the rewind shadow Git store before eager gc is triggered.
const STORE_BUDGET_BYTES: u64 = 500 * 1024 * 1024;

fn available_disk_bytes(path: &Path) -> Option<u64> {
    fs2::available_space(path).ok()
}

fn disk_floor_ok(available: Option<u64>, floor: u64) -> bool {
    matches!(available, Some(a) if a >= floor)
}

pub(crate) fn dir_size_bytes(path: &Path) -> u64 {
    dir_size_with_budget(path, None).expect("unbounded directory walk cannot be cancelled")
}

fn dir_size_with_budget(
    path: &Path,
    limit: Option<&CaptureBudget<'_>>,
) -> Result<u64, WorkspaceCheckpointError> {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Some(limit) = limit {
            limit.check()?;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            if let Some(limit) = limit {
                limit.check()?;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if let Ok(md) = entry.metadata() {
                total = total.saturating_add(md.len());
            }
        }
    }
    Ok(total)
}

#[cfg(test)]
mod guard_tests {
    use super::*;
    #[test]
    fn disk_floor_unknown_is_treated_as_below_floor() {
        assert!(!disk_floor_ok(None, 2_000)); // unknown → skip (fail-safe)
        assert!(!disk_floor_ok(Some(1_999), 2_000)); // below floor → skip
        assert!(disk_floor_ok(Some(2_000), 2_000)); // exactly floor → ok
        assert!(disk_floor_ok(Some(9_999), 2_000));
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RewindLedger {
    pub version: u32,
    pub points: Vec<RewindPoint>,
}

impl RewindLedger {
    /// Only called after an oversized write was refused. Reserve all points
    /// with their totals, then spend the remaining bytes on whole file lists,
    /// newest first. An oversized new turn need not displace older details.
    pub(super) fn fit_file_details(&mut self, limit: usize) -> serde_json::Result<()> {
        let mut details = Vec::new();
        for (i, point) in self.points.iter_mut().enumerate() {
            if point.files.is_empty() {
                continue;
            }
            let totals = RewindTotals::from_files(&point.files);
            details.push((i, std::mem::take(&mut point.files)));
            point.file_totals = Some(totals);
        }
        let mut bytes = serde_json::to_vec(self)?.len();
        for (i, files) in details.into_iter().rev() {
            let point = &mut self.points[i];
            let compact_size = serde_json::to_vec(point)?.len();
            let totals = point.file_totals.take();
            point.files = files;
            let full_size = serde_json::to_vec(point)?.len();
            let expanded = bytes - compact_size + full_size;
            if expanded <= limit || full_size <= compact_size {
                bytes = expanded;
            } else {
                point.files = Vec::new();
                point.file_totals = totals;
            }
        }
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        // Accept any version up to ours so an upgraded binary still reads older
        // ledgers; only an unknown-newer (or zero) version is rejected.
        if self.version == 0 || self.version > LEDGER_VERSION {
            return Err(pt(PMsg::CapUnsupportedVersionMaximum {
                version: &self.version.to_string(),
                ledger_version: &LEDGER_VERSION.to_string(),
            })
            .into_owned());
        }
        if self.points.len() > 100 {
            return Err(pt(PMsg::CapMoreRewindPoints).into());
        }
        let mut previous_turn = 0;
        for point in &self.points {
            if let Some(totals) = &point.file_totals {
                if totals.count == 0 || totals.binary > totals.count || !point.files.is_empty() {
                    return Err(pt(PMsg::CapInvalidRewindFileTotals).into());
                }
            }
            match (&point.before_tree, &point.after_tree) {
                (Some(before), Some(after)) => {
                    validate_object_id(before).map_err(|error| error.to_string())?;
                    validate_object_id(after).map_err(|error| error.to_string())?;
                }
                (None, None) => {}
                _ => return Err(pt(PMsg::CapRewindPointOneWorkspaceTree).into()),
            }
            if point.turn_id == 0 || point.turn_id <= previous_turn {
                return Err(pt(PMsg::CapRewindTurnIdsNotStrictlyIncreasing).into());
            }
            previous_turn = point.turn_id;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChangeSummary {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
}

/// Present in place of per-file details only when the ledger needs room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindTotals {
    pub count: usize,
    pub additions: u64,
    pub deletions: u64,
    pub binary: usize,
}

impl RewindTotals {
    pub(super) fn from_files(files: &[FileChangeSummary]) -> Self {
        let mut totals = Self {
            count: files.len(),
            additions: 0,
            deletions: 0,
            binary: 0,
        };
        for file in files {
            totals.additions = totals.additions.saturating_add(file.additions);
            totals.deletions = totals.deletions.saturating_add(file.deletions);
            totals.binary += usize::from(file.binary);
        }
        totals
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindPoint {
    pub turn_id: u64,
    pub prompt_number: usize,
    pub prompt_preview: String,
    /// Workspace trees are optional so conversation-only Rewind points do not
    /// require a filesystem snapshot. Older ledgers deserialize their string
    /// values as `Some`, while v5.0.5 writes `None` for both fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_tree: Option<String>,
    pub files: Vec<FileChangeSummary>,
    /// Optional v2 extension. A missing field keeps the legacy meaning of files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_totals: Option<RewindTotals>,
}

#[derive(Debug)]
pub enum WorkspaceCheckpointError {
    CaptureCancelled,
    CaptureTimedOut,
    Unsupported(String),
    /// Free disk is below the safety floor, so a rewind restore — which must
    /// write a recovery tree before touching the worktree — is refused rather
    /// than risking a half-restored worktree from a mid-restore disk-full.
    InsufficientDisk(String),
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Git {
        operation: &'static str,
        stderr: String,
    },
    InvalidPath(String),
    Conflicts(Vec<String>),
    /// An earlier confirmation no longer has a matching question.
    RewindConfirmationExpired,
    /// Files a rewind would take back that may hold changes no turn it passes is known to
    /// have made: by hand, or by something still running between two turns. Nothing was
    /// touched yet; the person decides, and `seen` stands for exactly this list.
    OtherEdits {
        files: Vec<String>,
        seen: String,
    },
    Persistence(String),
    Compensation {
        operation: String,
        compensation: String,
    },
}

impl fmt::Display for WorkspaceCheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CaptureCancelled => f.write_str(&pt(PMsg::CapWorkspaceCheckpointCancelled)),
            Self::CaptureTimedOut => f.write_str(&pt(PMsg::CapWorkspaceCheckpointTimedOut)),
            Self::Unsupported(reason) => write!(f, "{reason}"),
            Self::InsufficientDisk(reason) => write!(f, "{reason}"),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Git { operation, stderr } => write!(
                f,
                "{}",
                pt(PMsg::CapFailed {
                    operation: &operation.to_string(),
                    stderr: &stderr.to_string()
                })
            ),
            Self::InvalidPath(path) => write!(
                f,
                "{}",
                pt(PMsg::CapUnsafeWorkspaceCheckpointPath {
                    path: &path.to_string()
                })
            ),
            Self::Persistence(message) => write!(
                f,
                "{}",
                pt(PMsg::CapRewindLedgerPersistenceFailed {
                    message: &message.to_string()
                })
            ),
            Self::Compensation {
                operation,
                compensation,
            } => write!(
                f,
                "{}",
                pt(PMsg::CapRewindCompensationFailed {
                    operation: &operation.to_string(),
                    compensation: &compensation.to_string()
                })
            ),
            Self::Conflicts(paths) => {
                write!(
                    f,
                    "{}",
                    pt(PMsg::CapWorkspaceChangedAfterCheckpoint {
                        paths: &paths.join(", ").to_string()
                    })
                )
            }
            Self::RewindConfirmationExpired => {
                f.write_str(&pt(PMsg::RunRewindConfirmationExpiredRequestNewPreview))
            }
            Self::OtherEdits { files, .. } => write!(
                f,
                "{}",
                pt(PMsg::RunTheseFilesHoldChangesMadeTurn {
                    files: &files.join(", ").to_string()
                })
            ),
        }
    }
}

impl std::error::Error for WorkspaceCheckpointError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRestoreReceipt {
    /// Tree captured immediately before restore. It can compensate a later
    /// conversation-persistence failure.
    pub recovery_tree: String,
    pub restored_files: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct WorkspaceRestorePlan {
    target_tree: String,
    pub recovery_tree: String,
    pub files: Vec<String>,
}

/// Missing root objects, retaining the original IDs for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MissingRewindPoint {
    pub turn_id: u64,
    pub objects: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RewindTransactionJournal {
    pub version: u32,
    pub previous_points: Vec<RewindPoint>,
    pub retained_points: Vec<RewindPoint>,
    pub recovery_tree: Option<String>,
    pub restored_files: Vec<String>,
    pub target_snapshot: Option<SessionSnapshot>,
    pub committed: bool,
}

impl RewindTransactionJournal {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.version != TRANSACTION_VERSION {
            return Err(pt(PMsg::CapUnsupportedVersionMaximum2 {
                version: &self.version.to_string(),
                transaction_version: &TRANSACTION_VERSION.to_string(),
            })
            .into_owned());
        }
        RewindLedger {
            version: LEDGER_VERSION,
            points: self.previous_points.clone(),
        }
        .validate()?;
        RewindLedger {
            version: LEDGER_VERSION,
            points: self.retained_points.clone(),
        }
        .validate()?;
        if !self.previous_points.starts_with(&self.retained_points) {
            return Err(pt(PMsg::CapRetainedRewindPointsPrefixPreviousPoints).into());
        }
        if let Some(tree) = self.recovery_tree.as_deref() {
            validate_object_id(tree).map_err(|error| error.to_string())?;
        } else if !self.restored_files.is_empty() {
            return Err(pt(PMsg::CapRestoredFilesRequireRecoveryTree).into());
        }
        for path in &self.restored_files {
            validate_relative_path(path).map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

pub struct WorkspaceCheckpoint {
    worktree: PathBuf,
    git_dir: PathBuf,
    lock: Mutex<()>,
    process_lock: fs::File,
    /// Why captures have stopped while this store is open: it is over its budget and
    /// collecting did not help or did not finish. Trying again every turn would hold
    /// each one up for the whole time limit.
    full: AtomicBool,
    /// Said once per open store; see [`WorkspaceCheckpoint::take_skip_notice`].
    skip_notice: Mutex<Option<CaptureSkipped>>,
    skip_told: AtomicBool,
}

/// Why a turn has no code to rewind to, for the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaptureSkipped {
    /// The store is full, and stays so for this session.
    StoreFull,
    /// This many new bytes in one turn's snapshot, more than a whole store may hold.
    TooMuchNew(u64),
}

impl fmt::Display for CaptureSkipped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const MIB: u64 = 1024 * 1024;
        let chinese =
            atomcode_config::i18n::current_locale() == atomcode_config::locale::Locale::ZhCn;
        let limit = STORE_BUDGET_BYTES / MIB;
        match self {
            Self::StoreFull if chinese => write!(
                f,
                "本会话的代码快照已达到 {limit} MB 上限，之后 `/rewind` 只恢复对话，不恢复代码"
            ),
            Self::StoreFull => write!(
                f,
                "{}",
                pt(PMsg::CapCodeSnapshotsSessionReachedTheirMb {
                    limit: &limit.to_string()
                })
            ),
            Self::TooMuchNew(bytes) if chinese => write!(
                f,
                "项目里有 {} MB 未提交到 Git 的文件，超过单次代码快照的 {limit} MB 上限，\
                 `/rewind` 只恢复对话；把生成的文件和数据写进 `.gitignore` 后会自动恢复代码快照",
                bytes / MIB
            ),
            Self::TooMuchNew(bytes) => write!(
                f,
                "{}",
                pt(PMsg::CapProjectMbFilesGitOverMb {
                    mib: &(bytes / MIB).to_string(),
                    limit: &limit.to_string()
                })
            ),
        }
    }
}

/// Owns a temporary reachability root until the consumer has finished using it.
/// A crash can leave a conservative pin behind; never guess that another process'
/// live capture is abandoned. Such pins remain subject to the store size budget.
pub(super) struct WorkspaceCapturePin {
    checkpoint: std::sync::Arc<WorkspaceCheckpoint>,
    reference: String,
    published: AtomicBool,
}

impl WorkspaceCapturePin {
    pub(super) fn capture_with_budget(
        &self,
        budget: Option<&CaptureBudget<'_>>,
    ) -> Result<Option<String>, WorkspaceCheckpointError> {
        self.checkpoint.capture_bounded_inner(
            DISK_FLOOR_BYTES,
            STORE_BUDGET_BYTES,
            Some(self),
            budget,
        )
    }
}

impl Drop for WorkspaceCapturePin {
    fn drop(&mut self) {
        if !self.published.load(Ordering::Acquire) {
            return;
        }
        let _guard = self.checkpoint.guard();
        if let Err(error) = self.checkpoint.with_process_lock(|| {
            self.checkpoint
                .run_owned(["update-ref".into(), "-d".into(), self.reference.clone()])
                .map(|_| ())
        }) {
            tracing::warn!(%error, "could not release temporary rewind capture reference");
        }
    }
}

impl WorkspaceCheckpoint {
    /// The store lives under `<user tree>/rewind/<bucket>/<session_id>` — not
    /// inside the worktree.
    pub fn for_session(
        worktree: &Path,
        session_id: &str,
        dirs: &crate::ProductDirs,
    ) -> Result<Self, WorkspaceCheckpointError> {
        let requested =
            fs::canonicalize(worktree).map_err(|source| WorkspaceCheckpointError::Io {
                path: worktree.to_path_buf(),
                source,
            })?;
        let worktree = git_worktree_root(&requested)?;
        Self::for_session_root(&worktree, session_id, dirs)
    }

    /// The root has already been discovered by the preparation's context hook.
    pub(crate) fn for_session_root(
        worktree: &Path,
        session_id: &str,
        dirs: &crate::ProductDirs,
    ) -> Result<Self, WorkspaceCheckpointError> {
        let bucket = super::SessionManager::project_hash(worktree, dirs);
        let safe_session = session_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'));
        if !safe_session {
            return Err(WorkspaceCheckpointError::InvalidPath(session_id.into()));
        }
        let git_dir = dirs.user().join("rewind").join(bucket).join(session_id);
        Self::with_store_root(worktree.to_path_buf(), git_dir)
    }

    /// Open an already-existing v1 store only for crash recovery. This never
    /// initializes a Git directory or publishes new checkpoint objects; the
    /// opt-in flag gate for ordinary turns is unaffected.
    pub(crate) fn for_session_recovery(
        worktree: &Path,
        session_id: &str,
        dirs: &crate::ProductDirs,
    ) -> Result<Self, WorkspaceCheckpointError> {
        let requested =
            fs::canonicalize(worktree).map_err(|source| WorkspaceCheckpointError::Io {
                path: worktree.to_path_buf(),
                source,
            })?;
        let worktree = git_worktree_root(&requested)?;
        let safe_session = session_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'));
        if !safe_session {
            return Err(WorkspaceCheckpointError::InvalidPath(session_id.into()));
        }
        let git_dir = dirs
            .user()
            .join("rewind")
            .join(super::SessionManager::project_hash(&worktree, dirs))
            .join(session_id);
        let regular_file = |path: &Path| {
            fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
        };
        let regular_dir = |path: &Path| {
            fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
        };
        if !regular_dir(&git_dir)
            || !regular_file(&git_dir.join("HEAD"))
            || !regular_dir(&git_dir.join("objects"))
        {
            return Err(WorkspaceCheckpointError::Unsupported(
                pt(PMsg::CapLegacyRewindStoreUnavailable {
                    git_dir: &git_dir.display().to_string(),
                })
                .into_owned(),
            ));
        }
        let marker = git_dir.join("atomcode-rewind-version");
        if !regular_file(&marker) {
            return Err(WorkspaceCheckpointError::Unsupported(
                pt(PMsg::CapLegacyRewindStoreMarkerUnsafe {
                    marker: &marker.display().to_string(),
                })
                .into_owned(),
            ));
        }
        let version =
            fs::read_to_string(&marker).map_err(|source| WorkspaceCheckpointError::Io {
                path: marker,
                source,
            })?;
        if version != STORE_VERSION {
            return Err(WorkspaceCheckpointError::Unsupported(
                pt(PMsg::CapUnsupportedLegacyRewindStoreVersion {
                    version: &format!("{:?}", version),
                })
                .into_owned(),
            ));
        }
        let process_lock_path = git_dir.join("operation.lock");
        match fs::symlink_metadata(&process_lock_path) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => {
                return Err(WorkspaceCheckpointError::Unsupported(
                    pt(PMsg::CapLegacyRewindOperationLockUnsafe {
                        process_lock_path: &process_lock_path.display().to_string(),
                    })
                    .into_owned(),
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(WorkspaceCheckpointError::Io {
                    path: process_lock_path,
                    source,
                })
            }
        }
        let process_lock = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&process_lock_path)
            .map_err(|source| WorkspaceCheckpointError::Io {
                path: process_lock_path,
                source,
            })?;
        Ok(Self {
            worktree,
            git_dir,
            lock: Mutex::new(()),
            process_lock,
            full: AtomicBool::new(false),
            skip_notice: Mutex::new(None),
            skip_told: AtomicBool::new(false),
        })
    }

    pub fn with_store(
        worktree: impl Into<PathBuf>,
        git_dir: impl Into<PathBuf>,
    ) -> Result<Self, WorkspaceCheckpointError> {
        let worktree =
            fs::canonicalize(worktree.into()).map_err(|source| WorkspaceCheckpointError::Io {
                path: PathBuf::from("workspace"),
                source,
            })?;
        ensure_git_worktree(&worktree)?;
        Self::with_store_root(worktree, git_dir.into())
    }

    fn with_store_root(
        worktree: PathBuf,
        git_dir: PathBuf,
    ) -> Result<Self, WorkspaceCheckpointError> {
        if git_dir.starts_with(&worktree) {
            return Err(WorkspaceCheckpointError::InvalidPath(
                git_dir.display().to_string(),
            ));
        }
        fs::create_dir_all(&git_dir).map_err(|source| WorkspaceCheckpointError::Io {
            path: git_dir.clone(),
            source,
        })?;
        let process_lock_path = git_dir.join("operation.lock");
        let process_lock = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&process_lock_path)
            .map_err(|source| WorkspaceCheckpointError::Io {
                path: process_lock_path,
                source,
            })?;
        let checkpoint = Self {
            worktree,
            git_dir,
            lock: Mutex::new(()),
            process_lock,
            full: AtomicBool::new(false),
            skip_notice: Mutex::new(None),
            skip_told: AtomicBool::new(false),
        };
        checkpoint.with_process_lock(|| checkpoint.initialize())?;
        Ok(checkpoint)
    }

    pub fn worktree(&self) -> &Path {
        &self.worktree
    }

    /// Refuse a rewind restore when free disk is below the safety floor.
    ///
    /// Every restore path (`restore`, `prepare_restore`, `apply_prepared_restore`)
    /// writes a recovery tree via `capture_locked` before mutating the worktree.
    /// On a critically-low disk that write can exhaust the disk mid-restore and
    /// leave a half-restored worktree. Guarding all three entries with this check
    /// turns an unsafe restore into a clean `Err` instead.
    fn ensure_restore_disk_floor(&self) -> Result<(), WorkspaceCheckpointError> {
        self.ensure_restore_disk_floor_bounded(DISK_FLOOR_BYTES)
    }

    /// Floor-parameterized core of [`ensure_restore_disk_floor`](Self::ensure_restore_disk_floor);
    /// lets tests force the guard with an unsatisfiable floor without a real
    /// low-disk simulation.
    fn ensure_restore_disk_floor_bounded(
        &self,
        floor: u64,
    ) -> Result<(), WorkspaceCheckpointError> {
        if disk_floor_ok(available_disk_bytes(&self.git_dir), floor) {
            Ok(())
        } else {
            Err(WorkspaceCheckpointError::InsufficientDisk(
                pt(PMsg::CapInsufficientFreeDiskSafeRewindNeed).into(),
            ))
        }
    }

    pub(super) fn capture_pin(self: &std::sync::Arc<Self>) -> std::sync::Arc<WorkspaceCapturePin> {
        static NEXT_PIN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT_PIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::sync::Arc::new(WorkspaceCapturePin {
            checkpoint: self.clone(),
            published: AtomicBool::new(false),
            reference: format!(
                "refs/atomcode/capture/{}-{at}-{sequence}",
                std::process::id()
            ),
        })
    }

    pub fn capture(&self) -> Result<Option<String>, WorkspaceCheckpointError> {
        self.capture_bounded(DISK_FLOOR_BYTES, STORE_BUDGET_BYTES)
    }

    /// Capture the working tree into the shadow store, bounded by two guards.
    ///
    /// Invariant A (disk floor): if free space is below `floor` (or unknown),
    /// the capture is skipped (`Ok(None)`) — never write when the disk is
    /// critically low.
    ///
    /// Invariant B (size budget): when the store exceeds `budget`,
    /// `gc --prune=now` reclaims unreferenced objects; if the store is still
    /// over budget after that, the capture is skipped (`Ok(None)`). The store is
    /// therefore bounded at ~budget, but old rewind points are NOT auto-evicted:
    /// LRU eviction of retained points is a follow-up feature (it requires
    /// coordinating with the caller-owned ledger so an evicted point's tree is
    /// not left referenced by a stale ledger entry).
    pub(crate) fn capture_bounded(
        &self,
        floor: u64,
        budget: u64,
    ) -> Result<Option<String>, WorkspaceCheckpointError> {
        self.capture_bounded_inner(floor, budget, None, None)
    }

    fn capture_bounded_inner(
        &self,
        floor: u64,
        budget: u64,
        pin: Option<&WorkspaceCapturePin>,
        limit: Option<&CaptureBudget<'_>>,
    ) -> Result<Option<String>, WorkspaceCheckpointError> {
        // Invariant A: physical disk floor. Unknown free space → skip.
        // This check is read-only and safe to perform outside the lock.
        if let Some(limit) = limit {
            limit.check()?;
        }
        let available = checkpoint_phase("disk_floor", || available_disk_bytes(&self.git_dir));
        if !disk_floor_ok(available, floor) {
            tracing::warn!(
                available_bytes = ?available,
                required_bytes = floor,
                "code rewind capture skipped: free disk space is below the floor or unknown"
            );
            return Ok(None);
        }
        // Invariant B: store must not exceed budget. The size check AND any gc
        // that evicts loose objects MUST run inside the process lock, at parity
        // with retain_points — an unlocked gc could prune loose objects written
        // by a concurrent capture_locked that has not yet pinned them with a ref.
        let _guard = checkpoint_phase("thread_lock", || self.guard_with_budget(limit))?;
        let process_lock_started = std::time::Instant::now();
        let tree = self.with_process_lock_budget(limit, || {
            let lock_ms = process_lock_started.elapsed().as_millis() as u64;
            if lock_ms >= 1_000 {
                tracing::info!(
                    phase = "process_lock",
                    elapsed_ms = lock_ms,
                    process_id = std::process::id(),
                    "workspace checkpoint phase finished"
                );
            }
            if self.full.load(Ordering::Acquire) {
                return Ok(None);
            }
            // Before measuring: what a stopped Git left behind would count towards the
            // budget, start another collection and be left behind again.
            self.sweep_interrupted_writes();
            let store_bytes =
                checkpoint_phase("store_size", || dir_size_with_budget(&self.git_dir, limit))?;
            if store_bytes > budget {
                let collected = checkpoint_phase("gc", || {
                    self.run_git(["gc", "--prune=now", "--quiet"], None, limit)
                });
                if collected.is_err() {
                    self.sweep_interrupted_writes();
                }
                // A person's stop says nothing about the store: the next turn tries.
                if matches!(collected, Err(WorkspaceCheckpointError::CaptureTimedOut)) {
                    self.stop_capturing(CaptureSkipped::StoreFull);
                    return Ok(None);
                }
                if checkpoint_phase("store_size_after_gc", || {
                    dir_size_with_budget(&self.git_dir, limit)
                })? > budget
                {
                    self.stop_capturing(CaptureSkipped::StoreFull);
                    return Ok(None);
                }
            }
            let Some(tree) = self.capture_locked_with_budget(limit, Some(budget))? else {
                return Ok(None);
            };
            if let Some(pin) = pin {
                self.run_git(["update-ref", &pin.reference, &tree], None, limit)?;
                pin.published.store(true, Ordering::Release);
            }
            Ok(Some(tree))
        })?;
        Ok(tree)
    }

    fn stop_capturing(&self, why: CaptureSkipped) {
        tracing::warn!(
            git_dir = %self.git_dir.display(),
            ?why,
            "code rewind capture skipped"
        );
        if why == CaptureSkipped::StoreFull {
            self.full.store(true, Ordering::Release);
        }
        *self
            .skip_notice
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(why);
    }

    /// Why captures are being skipped, the first time it is asked after one was.
    pub(super) fn take_skip_notice(&self) -> Option<CaptureSkipped> {
        let why = self
            .skip_notice
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()?;
        (!self.skip_told.swap(true, Ordering::AcqRel)).then_some(why)
    }

    /// Remove what a stopped Git command left half-written. A pack being written by
    /// `gc` is a `tmp_pack_*` file as large as the store itself, and Git only cleans
    /// it up in a later `gc` that finishes. The caller holds the store's lock, so no
    /// Git of ours is writing here.
    fn sweep_interrupted_writes(&self) {
        let objects = self.git_dir.join("objects");
        let mut removed = 0u64;
        let mut sweep = |dir: &Path| {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !(name.starts_with("tmp_") || name.starts_with(".tmp-")) {
                    continue;
                }
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if metadata.is_file() && fs::remove_file(entry.path()).is_ok() {
                    removed = removed.saturating_add(metadata.len());
                }
            }
        };
        sweep(&objects);
        sweep(&objects.join("pack"));
        for first in 0..=u8::MAX {
            sweep(&objects.join(format!("{first:02x}")));
        }
        let _ = fs::remove_file(self.git_dir.join("gc.pid"));
        if removed > 0 {
            tracing::info!(
                git_dir = %self.git_dir.display(),
                removed_bytes = removed,
                "removed what an interrupted git left in the rewind store"
            );
        }
    }

    /// Returns the total number of bytes consumed by the shadow Git store on disk.
    ///
    /// This is a best-effort recursive directory walk; it does not hold the
    /// process lock, so the value is a snapshot that may be slightly stale when
    /// gc is running concurrently.
    pub fn store_size_bytes(&self) -> u64 {
        dir_size_bytes(&self.git_dir)
    }

    /// Delete every `refs/atomcode/*` rewind-point ref and run `gc --prune=now`,
    /// leaving the shadow store empty of retained points.
    ///
    /// This is a user-initiated "clear all" operation. Like [`retain_points`], it
    /// EXCLUDES `refs/atomcode/recovery/*`: a concurrent restore transaction pins
    /// its recovery tree there, and pruning it mid-restore would break crash
    /// recovery (worst case: a half-restored worktree with no way back). Recovery
    /// refs self-clean via the transaction end paths (commit/compensate/recover).
    pub fn purge(&self) -> Result<(), WorkspaceCheckpointError> {
        let _guard = self.guard();
        self.with_process_lock(|| {
            let existing = self.run(["for-each-ref", "--format=%(refname)", "refs/atomcode/"])?;
            let mut transaction = String::new();
            for reference in String::from_utf8_lossy(&existing.stdout).lines() {
                if reference.is_empty() {
                    continue;
                }
                // Never delete an in-flight recovery ref (see retain_points).
                if reference.starts_with("refs/atomcode/recovery/")
                    || reference.starts_with("refs/atomcode/capture/")
                {
                    continue;
                }
                transaction.push_str(&format!("delete {reference}\n"));
            }
            if !transaction.is_empty() {
                self.run_with_input(["update-ref", "--stdin"], transaction.as_bytes())?;
            }
            let _ = self.gc_prune_now();
            Ok(())
        })
    }

    fn gc_prune_now(&self) -> Result<(), WorkspaceCheckpointError> {
        // Best-effort: reclaim unreferenced objects immediately (not on a timer).
        if self.run(["gc", "--prune=now", "--quiet"]).is_ok() {
            // Points were dropped and their objects are gone: there may be room again.
            self.full.store(false, Ordering::Release);
        }
        Ok(())
    }

    pub fn diff(
        &self,
        before: &str,
        after: &str,
    ) -> Result<Vec<FileChangeSummary>, WorkspaceCheckpointError> {
        self.diff_with_budget(before, after, None)
    }

    pub(super) fn diff_with_budget(
        &self,
        before: &str,
        after: &str,
        limit: Option<&CaptureBudget<'_>>,
    ) -> Result<Vec<FileChangeSummary>, WorkspaceCheckpointError> {
        let _guard = self.guard_with_budget(limit)?;
        self.with_process_lock_budget(limit, || self.diff_locked(before, after, limit))
    }

    /// The unified diff of one file between two trees.
    ///
    /// The text rather than a summary, for a front end showing what actually
    /// changed. `path` is validated as a relative path inside the worktree for
    /// the same reason [`Self::diff`] validates the ones it reports: a path
    /// with `..` in it would reach outside the tree this checkpoint owns.
    ///
    /// Bounded by git's own `--stat`-less output — a file whose diff is
    /// enormous is the caller's problem to window, not this layer's to
    /// truncate, because a truncated diff that does not say it was truncated is
    /// a lie about the workspace.
    pub fn diff_text(
        &self,
        before: &str,
        after: &str,
        path: &str,
    ) -> Result<String, WorkspaceCheckpointError> {
        validate_object_id(before)?;
        validate_object_id(after)?;
        validate_relative_path(path)?;
        let _guard = self.guard();
        self.with_process_lock(|| {
            let output = self.run_owned([
                "diff".into(),
                "--no-renames".into(),
                "--no-color".into(),
                before.into(),
                after.into(),
                "--".into(),
                path.into(),
            ])?;
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        })
    }

    /// Restore only files changed between `before` and `after`.
    ///
    /// The current state of each affected file must still match `after`; this
    /// prevents an old Rewind point from overwriting later user edits.
    pub fn restore(
        &self,
        before: &str,
        after: &str,
    ) -> Result<WorkspaceRestoreReceipt, WorkspaceCheckpointError> {
        self.ensure_restore_disk_floor()?;
        let _guard = self.guard();
        self.with_process_lock(|| {
            self.validate_tree_closure_locked(before)?;
            self.validate_tree_closure_locked(after)?;
            let recovery_tree = self.capture_locked()?;
            let files = self.files_to_restore_locked(before, after, &recovery_tree)?;
            let restored_files = self.restore_or_put_back_locked(before, &recovery_tree, &files)?;
            Ok(WorkspaceRestoreReceipt {
                recovery_tree,
                restored_files,
            })
        })
    }

    /// Capture and validate a restore without changing the worktree. The caller
    /// can durably persist the returned recovery tree before applying it.
    ///
    /// The recovery tree is immediately pinned at `refs/atomcode/recovery/current`
    /// so that a `git gc --prune=now` running concurrently (e.g. from `retain_points`
    /// evicting later-turn refs) cannot reclaim it before the transaction commits or
    /// compensates. Call [`unpin_recovery_ref`](Self::unpin_recovery_ref) when the
    /// transaction is finalised.
    pub(crate) fn prepare_restore(
        &self,
        before: &str,
        after: &str,
    ) -> Result<WorkspaceRestorePlan, WorkspaceCheckpointError> {
        self.ensure_restore_disk_floor()?;
        let _guard = self.guard();
        self.with_process_lock(|| {
            self.validate_tree_closure_locked(before)?;
            self.validate_tree_closure_locked(after)?;
            let recovery_tree = self.capture_locked()?;
            // Reject conflicts before publishing a recovery ref. The process lock
            // still excludes GC until both the plan and its pin are ready.
            let files = self.files_to_restore_locked(before, after, &recovery_tree)?;
            // Pin the loose recovery tree with a ref so that any gc that runs between
            // now and the transaction's commit/compensate cannot prune the object.
            // retain_points excludes refs/atomcode/recovery/* from its deletion sweep.
            self.run_with_input(
                ["update-ref", "--stdin"],
                format!("update refs/atomcode/recovery/current {recovery_tree}\n").as_bytes(),
            )?;
            Ok(WorkspaceRestorePlan {
                target_tree: before.to_string(),
                recovery_tree,
                files,
            })
        })
    }

    /// Path to the shadow Git store managed by this checkpoint.
    ///
    /// Exposed for tests that need to inspect git refs without going through
    /// the `WorkspaceCheckpoint` API.
    #[cfg(test)]
    pub(crate) fn git_dir_path(&self) -> &Path {
        &self.git_dir
    }

    /// Drop the temporary recovery ref created by [`prepare_restore`](Self::prepare_restore).
    ///
    /// Call this when the durable transaction is committed or compensated so
    /// subsequent gc runs can reclaim the (now unnecessary) recovery object.
    pub(crate) fn unpin_recovery_ref(&self) -> Result<(), WorkspaceCheckpointError> {
        let _guard = self.guard();
        self.with_process_lock(|| {
            // Enumerate all recovery refs and delete them; best-effort.
            let existing = self.run([
                "for-each-ref",
                "--format=%(refname)",
                "refs/atomcode/recovery/",
            ])?;
            let mut transaction = String::new();
            for reference in String::from_utf8_lossy(&existing.stdout).lines() {
                if !reference.is_empty() {
                    transaction.push_str(&format!("delete {reference}\n"));
                }
            }
            if !transaction.is_empty() {
                self.run_with_input(["update-ref", "--stdin"], transaction.as_bytes())?;
            }
            Ok(())
        })
    }

    /// Apply a prepared restore only if affected files still match the recovery
    /// tree captured by [`prepare_restore`](Self::prepare_restore).
    pub(crate) fn apply_prepared_restore(
        &self,
        plan: &WorkspaceRestorePlan,
    ) -> Result<WorkspaceRestoreReceipt, WorkspaceCheckpointError> {
        self.ensure_restore_disk_floor()?;
        let _guard = self.guard();
        self.with_process_lock(|| {
            self.validate_tree_closure_locked(&plan.target_tree)?;
            self.validate_tree_closure_locked(&plan.recovery_tree)?;
            let current = self.capture_locked()?;
            let conflicts = self.conflicts_locked(&plan.recovery_tree, &current, &plan.files)?;
            if !conflicts.is_empty() {
                return Err(WorkspaceCheckpointError::Conflicts(conflicts));
            }
            let restored_files = self.restore_or_put_back_locked(
                &plan.target_tree,
                &plan.recovery_tree,
                &plan.files,
            )?;
            Ok(WorkspaceRestoreReceipt {
                recovery_tree: plan.recovery_tree.clone(),
                restored_files,
            })
        })
    }

    /// Restore a recovery tree captured by [`restore`](Self::restore).
    pub fn compensate(
        &self,
        recovery_tree: &str,
        files: &[String],
    ) -> Result<(), WorkspaceCheckpointError> {
        let _guard = self.guard();
        self.with_process_lock(|| {
            self.restore_files_locked(recovery_tree, files, false)
                .map(drop)
        })
    }

    /// Inspect roots without changing references, used when reopening a ledger.
    pub(super) fn missing_points(
        &self,
        points: &[RewindPoint],
    ) -> Result<Vec<MissingRewindPoint>, WorkspaceCheckpointError> {
        let _guard = self.guard();
        self.with_process_lock(|| self.missing_points_locked(points))
    }

    fn missing_points_locked(
        &self,
        points: &[RewindPoint],
    ) -> Result<Vec<MissingRewindPoint>, WorkspaceCheckpointError> {
        let mut roots = BTreeSet::new();
        for point in points {
            if let (Some(before), Some(after)) = (&point.before_tree, &point.after_tree) {
                for tree in [before, after] {
                    validate_object_id(tree)?;
                    roots.insert(tree.as_str());
                }
            }
        }
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let input = roots
            .iter()
            .map(|tree| format!("{tree}\n"))
            .collect::<String>();
        let output = self.run_with_input(
            ["cat-file", "--batch-check=%(objectname) %(objecttype)"],
            input.as_bytes(),
        )?;
        // cat-file may report a corrupt loose object as "missing" while still
        // exiting zero. Its diagnostic is not proof of ordinary object absence.
        if !output.stderr.is_empty() {
            return Err(WorkspaceCheckpointError::Git {
                operation: "inspect rewind roots",
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        let output = String::from_utf8_lossy(&output.stdout);
        let rows = output.lines().collect::<Vec<_>>();
        if rows.len() != roots.len() {
            return Err(WorkspaceCheckpointError::Git {
                operation: "inspect rewind roots",
                stderr: "unexpected cat-file response count".into(),
            });
        }
        let mut missing = BTreeSet::new();
        for (tree, row) in roots.iter().zip(rows) {
            if row == format!("{tree} missing") {
                missing.insert(*tree);
            } else if row != format!("{tree} tree") {
                return Err(WorkspaceCheckpointError::Git {
                    operation: "inspect rewind roots",
                    stderr: format!("unexpected cat-file response: {row}"),
                });
            }
        }
        Ok(points
            .iter()
            .filter_map(|point| {
                let objects = [&point.before_tree, &point.after_tree]
                    .into_iter()
                    .filter_map(|tree| tree.as_ref())
                    .filter(|tree| missing.contains(tree.as_str()))
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>();
                (!objects.is_empty()).then_some(MissingRewindPoint {
                    turn_id: point.turn_id,
                    objects,
                })
            })
            .collect())
    }

    pub fn retain_points(&self, points: &[RewindPoint]) -> Result<(), WorkspaceCheckpointError> {
        self.retain_points_inner(points, false).map(|_| ())
    }

    /// Pin available roots without letting an absent old root abort the whole batch.
    /// Existing point records are not rewritten; callers own their availability projection.
    pub(super) fn retain_points_report(
        &self,
        points: &[RewindPoint],
    ) -> Result<Vec<MissingRewindPoint>, WorkspaceCheckpointError> {
        self.retain_points_inner(points, true)
    }

    fn retain_points_inner(
        &self,
        points: &[RewindPoint],
        allow_missing: bool,
    ) -> Result<Vec<MissingRewindPoint>, WorkspaceCheckpointError> {
        let _guard = self.guard();
        self.with_process_lock(|| {
            let report = self.missing_points_locked(points)?;
            // The public all-or-error API stays strict. Only the hook's report
            // API can quarantine roots, because it also updates availability.
            if !allow_missing && !report.is_empty() {
                return Err(WorkspaceCheckpointError::Git {
                    operation: "retain rewind roots",
                    stderr: pt(PMsg::CapWorkspaceSnapshotObjectsMissingTurn {
                        turn_id: &report[0].turn_id.to_string(),
                    })
                    .into_owned(),
                });
            }
            let missing = report
                .iter()
                .flat_map(|point| point.objects.iter())
                .collect::<BTreeSet<_>>();
            let mut wanted = BTreeSet::new();
            let mut updates = Vec::new();
            for point in points {
                let (Some(before_tree), Some(after_tree)) = (&point.before_tree, &point.after_tree)
                else {
                    continue;
                };
                validate_object_id(before_tree)?;
                validate_object_id(after_tree)?;
                let before_ref = format!("refs/atomcode/turn-{}/before", point.turn_id);
                let after_ref = format!("refs/atomcode/turn-{}/after", point.turn_id);
                // Keep an available half even when its partner is missing. It may
                // be shared by another point and remains useful diagnostic evidence.
                for (reference, tree) in [(before_ref, before_tree), (after_ref, after_tree)] {
                    if !missing.contains(tree) {
                        updates.push(format!("update {reference} {tree}\n"));
                        wanted.insert(reference);
                    }
                }
            }
            let existing = self.run(["for-each-ref", "--format=%(refname)", "refs/atomcode/"])?;
            let mut had_deletions = false;
            for reference in String::from_utf8_lossy(&existing.stdout).lines() {
                if reference.is_empty() || wanted.contains(reference) {
                    continue;
                }
                // Never delete the in-flight recovery ref: it pins the loose recovery
                // tree written by prepare_restore between journal-save and commit/compensate.
                // Pruning it would break crash recovery on the dangerous path where
                // had_deletions is true (restoring an older turn drops later-turn refs).
                if reference.starts_with("refs/atomcode/recovery/")
                    || reference.starts_with("refs/atomcode/capture/")
                {
                    continue;
                }
                updates.push(format!("delete {reference}\n"));
                had_deletions = true;
            }
            let mut transaction = String::new();
            for update in updates {
                transaction.push_str(&update);
            }
            self.run_with_input(["update-ref", "--stdin"], transaction.as_bytes())?;
            // Only run gc when we actually deleted refs; a gc that runs while a
            // caller holds a loose recovery-tree object (not yet pinned by any ref)
            // would prune it before crash-recovery can use it.
            if had_deletions {
                let _ = self.gc_prune_now();
            }
            Ok(report)
        })
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn guard_with_budget(
        &self,
        limit: Option<&CaptureBudget<'_>>,
    ) -> Result<MutexGuard<'_, ()>, WorkspaceCheckpointError> {
        let Some(limit) = limit else {
            return Ok(self.guard());
        };
        loop {
            limit.check()?;
            match self.lock.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(error)) => return Ok(error.into_inner()),
                Err(TryLockError::WouldBlock) => limit.wait_to_retry()?,
            }
        }
    }

    fn with_process_lock<T>(
        &self,
        operation: impl FnOnce() -> Result<T, WorkspaceCheckpointError>,
    ) -> Result<T, WorkspaceCheckpointError> {
        self.with_process_lock_budget(None, operation)
    }

    fn with_process_lock_budget<T>(
        &self,
        limit: Option<&CaptureBudget<'_>>,
        operation: impl FnOnce() -> Result<T, WorkspaceCheckpointError>,
    ) -> Result<T, WorkspaceCheckpointError> {
        let lock_error = |source| WorkspaceCheckpointError::Io {
            path: self.git_dir.join("operation.lock"),
            source,
        };
        if let Some(limit) = limit {
            loop {
                limit.check()?;
                match FileExt::try_lock_exclusive(&self.process_lock) {
                    Ok(()) => break,
                    Err(error)
                        if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() =>
                    {
                        limit.wait_to_retry()?;
                    }
                    Err(error) => return Err(lock_error(error)),
                }
            }
        } else {
            self.process_lock.lock_exclusive().map_err(lock_error)?;
        }
        let result = operation();
        let unlock =
            FileExt::unlock(&self.process_lock).map_err(|source| WorkspaceCheckpointError::Io {
                path: self.git_dir.join("operation.lock"),
                source,
            });
        match (result, unlock) {
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
            (Ok(value), Ok(())) => Ok(value),
        }
    }

    fn initialize(&self) -> Result<(), WorkspaceCheckpointError> {
        fs::create_dir_all(&self.git_dir).map_err(|source| WorkspaceCheckpointError::Io {
            path: self.git_dir.clone(),
            source,
        })?;
        if !self.git_dir.join("HEAD").exists() {
            let output = git_command()
                .arg("init")
                .arg("--bare")
                .arg("--quiet")
                .arg(&self.git_dir)
                .output()
                .map_err(|source| WorkspaceCheckpointError::Io {
                    path: self.git_dir.clone(),
                    source,
                })?;
            checked(output, "initialize rewind store")?;
            // Preserve git init's generated fields. Git uses the last value for
            // these scalar settings, so this also overrides platform defaults.
            let config = self.git_dir.join("config");
            fs::OpenOptions::new()
                .append(true)
                .open(&config)
                .and_then(|mut file| {
                    file.write_all(
                        b"\n[core]\n\tautocrlf = false\n\tfilemode = true\n\tsymlinks = true\n",
                    )
                })
                .map_err(|source| WorkspaceCheckpointError::Io {
                    path: config,
                    source,
                })?;
        }
        self.follow_line_endings()?;
        self.write_alternates()?;
        let marker = self.git_dir.join("atomcode-rewind-version");
        if !marker.exists() {
            fs::write(&marker, STORE_VERSION).map_err(|source| WorkspaceCheckpointError::Io {
                path: marker,
                source,
            })?;
        }
        Ok(())
    }

    /// Convert line endings the way the person's repository does. The index this store
    /// starts from names what that repository converted: read without conversion, a file
    /// with CRLF differed from it in every line once it was edited, and was given back
    /// with LF.
    fn follow_line_endings(&self) -> Result<(), WorkspaceCheckpointError> {
        let output = git_command()
            .arg("-C")
            .arg(&self.worktree)
            .args(["config", "--get-regexp", r"^core\.(autocrlf|eol)$"])
            .output()
            .map_err(|source| WorkspaceCheckpointError::Io {
                path: self.worktree.clone(),
                source,
            })?;
        let (mut autocrlf, mut eol) = ("false".to_owned(), "native".to_owned());
        // The last one counts, as in Git; without a value it means "true".
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, "true"));
            let kept = value.chars().all(|c| c.is_ascii_alphanumeric());
            match key {
                "core.autocrlf" if kept => autocrlf = value.to_owned(),
                "core.eol" if kept => eol = value.to_owned(),
                _ => {}
            }
        }
        let path = self.git_dir.join("config");
        let io = |source| WorkspaceCheckpointError::Io {
            path: path.clone(),
            source,
        };
        let config = fs::read_to_string(&path).map_err(io)?;
        let set = |key: &str| {
            config
                .lines()
                .filter_map(|line| line.trim().strip_prefix(key)?.trim().strip_prefix('='))
                .next_back()
                .map(str::trim)
        };
        if set("autocrlf") == Some(&autocrlf) && set("eol").unwrap_or("native") == eol {
            return Ok(());
        }
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut file| write!(file, "\n[core]\n\tautocrlf = {autocrlf}\n\teol = {eol}\n"))
            .map_err(io)
    }

    /// Where the person's repository keeps `name` (`objects`, `index`). In a linked
    /// worktree or a submodule `.git` is a file naming a directory elsewhere, and
    /// without this every tracked file was copied into the store of every session.
    fn repository_path(&self, name: &str) -> Option<PathBuf> {
        let git = self.worktree.join(".git");
        if git.is_dir() {
            return Some(git.join(name));
        }
        if !git.is_file() {
            return None;
        }
        let output = git_command()
            .arg("-C")
            .arg(&self.worktree)
            .args(["rev-parse", "--git-path", name])
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let path = String::from_utf8(output.stdout).ok()?;
        let path = path.trim_end_matches(['\n', '\r']);
        // Relative to where it was asked, when it is not absolute.
        (!path.is_empty()).then(|| self.worktree.join(path))
    }

    fn write_alternates(&self) -> Result<(), WorkspaceCheckpointError> {
        // Point the shadow store at the real repo's object database so capture
        // stores only NEW blobs instead of duplicating the entire working tree.
        // Skip silently for non-git worktrees (no baseline to share).
        let Some(objects) = self.repository_path("objects") else {
            return Ok(());
        };
        let objects = match fs::canonicalize(&objects) {
            Ok(p) => p,
            Err(_) => return Ok(()), // real objects missing → do NOT full-copy silently; just no share
        };
        let info = self.git_dir.join("objects").join("info");
        fs::create_dir_all(&info).map_err(|source| WorkspaceCheckpointError::Io {
            path: info.clone(),
            source,
        })?;
        let alternates = info.join("alternates");
        let line = format!("{}\n", git_alternate_path(&objects));
        fs::write(&alternates, line).map_err(|source| WorkspaceCheckpointError::Io {
            path: alternates,
            source,
        })?;
        Ok(())
    }

    /// Seed only ordinary indexes. The copied index is a disposable stat cache,
    /// never a published checkpoint; capture reconciles filters before write-tree.
    fn seed_index(
        &self,
        limit: Option<&CaptureBudget<'_>>,
    ) -> Result<(), WorkspaceCheckpointError> {
        let target = self.git_dir.join("index");
        if target.exists() {
            return Ok(());
        }
        let Some(source) = self.repository_path("index") else {
            return Ok(());
        };
        if !fs::symlink_metadata(&source).is_ok_and(|metadata| metadata.file_type().is_file()) {
            return Ok(());
        }
        let query = |args: &[&str]| {
            let mut command = git_command();
            command.arg("-C").arg(&self.worktree).args(args);
            self.git_output(command, None, limit)
                .ok()
                .filter(|output| output.status.success())
        };
        let Some(shared) = query(&["rev-parse", "--shared-index-path"]) else {
            return Ok(());
        };
        if !shared.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        let Some(unmerged) = query(&["ls-files", "--unmerged", "-z"]) else {
            return Ok(());
        };
        if !unmerged.stdout.is_empty() {
            return Ok(());
        }
        if query(&["config", "--bool", "core.sparseCheckout"])
            .is_some_and(|output| String::from_utf8_lossy(&output.stdout).trim() == "true")
        {
            return Ok(());
        }
        // A filter of the repository's own (git-crypt) does not run in this store: what
        // the index names is encrypted, and would be written over the file like that.
        if query(&["config", "--local", "--get-regexp", r"^filter\."])
            .is_some_and(|output| !output.stdout.is_empty())
        {
            return Ok(());
        }
        // Source assume-unchanged/skip-worktree flags could hide local edits.
        // Keep such repositories on the existing full capture path.
        let Some(flags) = query(&["ls-files", "-v", "-z"]) else {
            return Ok(());
        };
        if flags
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .any(|entry| entry.first() != Some(&b'H'))
        {
            return Ok(());
        }
        // Open the source once: Git publishes indexes by rename, so this reads
        // one version even if another process stages files concurrently.
        let temporary = self.git_dir.join("index.seed");
        let seeded = (|| -> std::io::Result<()> {
            let mut reader = fs::File::open(&source)?;
            let metadata = reader.metadata()?;
            let modified = metadata.modified()?;
            let mut writer = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            std::io::copy(&mut reader, &mut writer)?;
            writer.set_times(fs::FileTimes::new().set_modified(modified))?;
            drop(writer);
            Ok(())
        })();
        if seeded.is_err() {
            let _ = fs::remove_file(&temporary);
            tracing::debug!(
                phase = "seed_index",
                "workspace index seed unavailable; using full capture"
            );
            return Ok(());
        }
        // Validate that Git can read the copied index in the shadow repository.
        let mut command = git_command();
        command
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.worktree)
            .env("GIT_INDEX_FILE", &temporary)
            .args(["ls-files", "-v", "-z"]);
        let valid = self.git_output(command, None, limit).is_ok_and(|output| {
            output.status.success()
                && output
                    .stdout
                    .split(|byte| *byte == 0)
                    .filter(|entry| !entry.is_empty())
                    .all(|entry| entry.first() == Some(&b'H'))
        });
        if valid && fs::rename(&temporary, &target).is_ok() {
            tracing::info!(
                phase = "seed_index",
                process_id = std::process::id(),
                "workspace checkpoint seeded from repository index"
            );
        } else {
            let _ = fs::remove_file(&temporary);
            tracing::debug!(
                phase = "seed_index",
                "workspace index seed rejected; using full capture"
            );
        }
        Ok(())
    }

    fn capture_locked(&self) -> Result<String, WorkspaceCheckpointError> {
        Ok(self
            .capture_locked_with_budget(None, None)?
            .expect("a capture without a size limit is not skipped"))
    }

    /// `max_new`: skip (`None`) a capture that would write more new content than this.
    /// The store's budget is otherwise looked at only before a capture, and one that
    /// takes in a directory of images or data can write a gigabyte. All of it or none:
    /// leaving files out would make them look created or deleted by the turn.
    fn capture_locked_with_budget(
        &self,
        limit: Option<&CaptureBudget<'_>>,
        max_new: Option<u64>,
    ) -> Result<Option<String>, WorkspaceCheckpointError> {
        checkpoint_phase("seed_index", || self.seed_index(limit))?;
        let tracked = checkpoint_phase("list_tracked", || {
            self.list_user_files(["ls-files", "--cached", "-z"], limit)
        })?;
        let untracked = checkpoint_phase("list_untracked", || {
            self.list_user_files(["ls-files", "--others", "--exclude-standard", "-z"], limit)
        })?;
        let filter_started = std::time::Instant::now();
        let tracked_count = tracked.len();
        let untracked_count = untracked.len();
        let mut paths = Vec::new();
        let mut unshared = BTreeSet::new();
        // Tracked files: keep ALL of them (minus sensitive paths). Their blobs
        // are shared with the real repo via alternates, so retaining them costs
        // ~no disk; excluding a committed dist/ or build/ file would silently
        // lose restore fidelity for it. The dir/size filter is for UNTRACKED
        // files only, where a large build artifact would actually bloat the store.
        for path in tracked {
            validate_relative_path(&path)?;
            if !is_sensitive_path(&path) {
                paths.push(path);
            }
        }
        for path in untracked {
            if let Some(limit) = limit {
                limit.check()?;
            }
            validate_relative_path(&path)?;
            if !is_sensitive_path(&path) {
                if is_excluded_dir(&path) {
                    continue;
                }
                let abs = self.worktree.join(&path);
                if std::fs::metadata(&abs).map(|m| m.len()).unwrap_or(0) > MAX_SNAPSHOT_FILE_BYTES {
                    continue;
                }
                unshared.insert(path.clone());
                paths.push(path);
            }
        }
        tracing::debug!(
            phase = "filter_paths",
            elapsed_ms = filter_started.elapsed().as_millis() as u64,
            process_id = std::process::id(),
            tracked_count,
            untracked_count,
            selected_count = paths.len(),
            "workspace checkpoint file counts"
        );
        // Keep Git's stat cache across captures. Listing changes against the
        // shadow index preserves Git's racily-clean checks; hand-written mtime
        // caches would miss same-size edits within the timestamp granularity.
        let indexed = checkpoint_phase("list_indexed", || {
            self.run_git(["ls-files", "--cached", "-z"], None, limit)
        })?;
        let indexed = nul_paths(&indexed.stdout)?;
        let changed = checkpoint_phase("list_changed", || {
            self.run_git(
                ["diff-files", "--no-ext-diff", "--name-only", "-z"],
                None,
                limit,
            )
        })?;
        let changed = nul_paths(&changed.stdout)?;
        let selected: BTreeSet<_> = paths.into_iter().collect();
        let removed: Vec<_> = indexed.difference(&selected).cloned().collect();
        let updated: Vec<_> = selected
            .iter()
            .filter(|path| !indexed.contains(*path) || changed.contains(*path))
            .cloned()
            .collect();
        tracing::debug!(
            phase = "index_changes",
            process_id = std::process::id(),
            updated_count = updated.len(),
            removed_count = removed.len(),
            "workspace checkpoint index changes"
        );
        if let Some(max_new) = max_new {
            // An unmodified tracked file is in the repository's own object store,
            // when that is shared.
            let shares = self.git_dir.join("objects/info/alternates").is_file();
            let mut new_bytes = 0u64;
            for path in updated
                .iter()
                .filter(|path| !shares || unshared.contains(*path) || changed.contains(*path))
            {
                if let Some(limit) = limit {
                    limit.check()?;
                }
                new_bytes = new_bytes.saturating_add(
                    fs::symlink_metadata(self.worktree.join(path)).map_or(0, |m| m.len()),
                );
            }
            if new_bytes > max_new {
                self.stop_capturing(CaptureSkipped::TooMuchNew(new_bytes));
                return Ok(None);
            }
        }
        if !removed.is_empty() {
            checkpoint_phase("remove_index_paths", || {
                self.run_index_update(
                    ["update-index", "--force-remove", "-z", "--stdin"],
                    &nul_input(&removed),
                    limit,
                )
            })?;
        }
        if !updated.is_empty() {
            checkpoint_phase("update_index", || {
                self.run_index_update(
                    ["update-index", "--add", "--remove", "-z", "--stdin"],
                    &nul_input(&updated),
                    limit,
                )
            })?;
        }
        let output = checkpoint_phase("write_tree", || {
            self.run_index_update(["write-tree"], &[], limit)
        })?;
        let tree = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if tree.is_empty() {
            return Err(WorkspaceCheckpointError::Git {
                operation: "write rewind tree",
                stderr: "git returned an empty tree id".into(),
            });
        }
        Ok(Some(tree))
    }

    fn diff_locked(
        &self,
        before: &str,
        after: &str,
        limit: Option<&CaptureBudget<'_>>,
    ) -> Result<Vec<FileChangeSummary>, WorkspaceCheckpointError> {
        validate_object_id(before)?;
        validate_object_id(after)?;
        let output = self.run_git(
            [
                "diff",
                "--numstat",
                "-z",
                "--no-renames",
                before,
                after,
                "--",
                ".",
            ],
            None,
            limit,
        )?;
        let mut summaries = Vec::new();
        for line in String::from_utf8_lossy(&output.stdout).split_terminator('\0') {
            let mut fields = line.splitn(3, '\t');
            let additions = fields.next().unwrap_or_default();
            let deletions = fields.next().unwrap_or_default();
            let path = fields.next().unwrap_or_default();
            if path.is_empty() {
                continue;
            }
            validate_relative_path(path)?;
            let binary = additions == "-" || deletions == "-";
            summaries.push(FileChangeSummary {
                path: path.to_string(),
                additions: additions.parse().unwrap_or(0),
                deletions: deletions.parse().unwrap_or(0),
                binary,
            });
        }
        Ok(summaries)
    }

    fn changed_files_locked(
        &self,
        before: &str,
        after: &str,
    ) -> Result<Vec<String>, WorkspaceCheckpointError> {
        validate_object_id(before)?;
        validate_object_id(after)?;
        let output = self.run_owned([
            "diff".into(),
            "--name-only".into(),
            "-z".into(),
            "--no-renames".into(),
            before.into(),
            after.into(),
            "--".into(),
            ".".into(),
        ])?;
        let mut files = Vec::new();
        for raw in output.stdout.split(|byte| *byte == 0) {
            if raw.is_empty() {
                continue;
            }
            let path = String::from_utf8_lossy(raw).to_string();
            validate_relative_path(&path)?;
            files.push(path);
        }
        Ok(files)
    }

    fn conflicts_locked(
        &self,
        expected_after: &str,
        current: &str,
        files: &[String],
    ) -> Result<Vec<String>, WorkspaceCheckpointError> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        // Compared here rather than named to Git: thousands of paths do not fit on a
        // command line.
        let files: BTreeSet<_> = files.iter().collect();
        let mut changed = self.changed_files_locked(expected_after, current)?;
        changed.retain(|path| files.contains(path));
        Ok(changed)
    }

    /// Which of `files` changed on the way from `target` to `current` other than in one of
    /// `turns`. Whatever lies between the snapshots of two turns is such a change, and so is
    /// all a turn without snapshots did: nobody can tell it from the person's.
    pub(super) fn changed_outside_turns(
        &self,
        target: &str,
        current: &str,
        turns: &[RewindPoint],
        files: &[String],
    ) -> Result<Vec<String>, WorkspaceCheckpointError> {
        let known = turns
            .iter()
            .filter_map(|turn| Some((turn.before_tree.as_deref()?, turn.after_tree.as_deref()?)));
        let _guard = self.guard();
        self.with_process_lock(|| {
            let mut found = BTreeSet::new();
            let mut at = target;
            for (before, after) in known.chain([(current, current)]) {
                if at != before {
                    match self.conflicts_locked(at, before, files) {
                        Ok(changed) => found.extend(changed),
                        // A snapshot that cannot be read says nothing about any of them.
                        Err(_) => return Ok(files.to_vec()),
                    }
                }
                at = after;
            }
            Ok(found.into_iter().collect())
        })
    }

    /// The files that differ between the two trees, less those a turn only hid: a file
    /// that a new ignore rule covers is missing from `after` and still on disk, where the
    /// person goes on using it.
    fn files_to_restore_locked(
        &self,
        before: &str,
        after: &str,
        current: &str,
    ) -> Result<Vec<String>, WorkspaceCheckpointError> {
        let mut files = self.changed_files_locked(before, after)?;
        let mut conflicts = self.conflicts_locked(after, current, &files)?;
        let wanted = self.tree_files_locked(before)?;
        let captured = self.tree_files_locked(current)?;
        let unseen: Vec<String> = files
            .iter()
            .filter(|file| wanted.contains(*file) && !captured.contains(*file))
            .filter(|file| self.has_file(file))
            .cloned()
            .collect();
        if unseen.is_empty() {
            return conflicts
                .is_empty()
                .then_some(files)
                .ok_or(WorkspaceCheckpointError::Conflicts(conflicts));
        }
        // A disk that ignores case has a file renamed from `Foo` to `foo` under both names.
        let captured: BTreeSet<_> = captured.iter().map(|file| file.to_lowercase()).collect();
        let ignored = self.ignored_files(&unseen)?;
        // Not ignored and still not captured (it grew too large): nobody can say whether
        // it was edited since, and it could not be put back either.
        conflicts.extend(
            unseen
                .into_iter()
                .filter(|file| !ignored.contains(file) && !captured.contains(&file.to_lowercase())),
        );
        if !conflicts.is_empty() {
            return Err(WorkspaceCheckpointError::Conflicts(conflicts));
        }
        files.retain(|file| !ignored.contains(file));
        Ok(files)
    }

    fn tree_files_locked(&self, tree: &str) -> Result<BTreeSet<String>, WorkspaceCheckpointError> {
        validate_object_id(tree)?;
        let output = self.run(["ls-tree", "-r", "--name-only", "-z", tree])?;
        nul_paths(&output.stdout)
    }

    /// Whether a file is there under its own name, and not one that a link leads to.
    fn has_file(&self, file: &str) -> bool {
        let behind_link = Path::new(file).ancestors().skip(1).any(|parent| {
            !parent.as_os_str().is_empty() && self.worktree.join(parent).is_symlink()
        });
        !behind_link
            && fs::symlink_metadata(self.worktree.join(file)).is_ok_and(|found| !found.is_dir())
    }

    /// Which of `files` the repository's ignore rules cover as they are on disk now.
    fn ignored_files(
        &self,
        files: &[String],
    ) -> Result<BTreeSet<String>, WorkspaceCheckpointError> {
        if files.is_empty() {
            return Ok(BTreeSet::new());
        }
        let mut command = git_command();
        command
            .arg("-C")
            .arg(&self.worktree)
            .args(["check-ignore", "--no-index", "-z", "--stdin"]);
        let output = self.feed(command, &nul_input(files))?;
        // 1: none of them is.
        if output.status.code() == Some(1) {
            return Ok(BTreeSet::new());
        }
        nul_paths(&checked(output, "check ignored files")?.stdout)
    }

    /// Validate all descendant trees and blob availability before any file write.
    /// Gitlinks refer to another repository and deliberately are not traversed.
    /// This checks readability/availability, not a full cryptographic fsck.
    fn validate_tree_closure_locked(&self, tree: &str) -> Result<(), WorkspaceCheckpointError> {
        validate_object_id(tree)?;
        let listing = self.run_owned([
            "ls-tree".into(),
            "-r".into(),
            "-t".into(),
            "-z".into(),
            tree.into(),
        ])?;
        let mut objects = std::collections::BTreeMap::new();
        objects.insert(tree.to_string(), "tree".to_string());
        for entry in listing
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            let header = entry
                .split(|byte| *byte == b'\t')
                .next()
                .unwrap_or_default();
            let header = String::from_utf8_lossy(header);
            let fields = header.split_whitespace().collect::<Vec<_>>();
            if fields.len() != 3 || !matches!(fields[1], "tree" | "blob" | "commit") {
                return Err(WorkspaceCheckpointError::Git {
                    operation: "validate rewind objects",
                    stderr: "unexpected tree entry".into(),
                });
            }
            if fields[1] != "commit" {
                objects.insert(fields[2].to_string(), fields[1].to_string());
            }
        }
        let input = objects
            .keys()
            .map(|id| format!("{id}\n"))
            .collect::<String>();
        let output = self.run_with_input(
            ["cat-file", "--batch-check=%(objectname) %(objecttype)"],
            input.as_bytes(),
        )?;
        let expected = objects
            .iter()
            .map(|(id, kind)| format!("{id} {kind}\n"))
            .collect::<String>();
        if output.stdout != expected.as_bytes() || !output.stderr.is_empty() {
            return Err(WorkspaceCheckpointError::Git {
                operation: "validate rewind objects",
                stderr: pt(PMsg::CapSnapshotContainsMissingUnreadableObjectsWorkspace {
                    tree: &tree.to_string(),
                })
                .into_owned(),
            });
        }
        Ok(())
    }

    /// Restore `files` to `tree`, or all of them to `current` when that fails. Returns
    /// the files that were restored.
    fn restore_or_put_back_locked(
        &self,
        tree: &str,
        current: &str,
        files: &[String],
    ) -> Result<Vec<String>, WorkspaceCheckpointError> {
        match self.restore_files_locked(tree, files, true) {
            Ok(kept) => Ok(files
                .iter()
                .filter(|file| !kept.contains(*file))
                .cloned()
                .collect()),
            Err(error) => match self.restore_files_locked(current, files, false) {
                Ok(_) => Err(error),
                Err(compensation) => Err(WorkspaceCheckpointError::Compensation {
                    operation: error.to_string(),
                    compensation: compensation.to_string(),
                }),
            },
        }
    }

    /// Put `files` back as `tree` has them, and remove those it does not have.
    ///
    /// `keep_unseen`: leave and return a file that a capture under the restored ignore
    /// rules passes over. That `tree` does not have it says nothing of whether it was
    /// there: a turn that takes `data/` out of `.gitignore` seems to have created all
    /// that is in it, and removing that is not undoing the turn.
    fn restore_files_locked(
        &self,
        tree: &str,
        files: &[String],
        keep_unseen: bool,
    ) -> Result<BTreeSet<String>, WorkspaceCheckpointError> {
        self.validate_tree_closure_locked(tree)?;
        for file in files {
            validate_relative_path(file)?;
        }
        let wanted = self.tree_files_locked(tree)?;
        let (rules, others): (Vec<_>, Vec<_>) = files
            .iter()
            .cloned()
            .partition(|file| file.rsplit('/').next() == Some(".gitignore"));
        let mut kept = BTreeSet::new();
        // The rules first, since the others are judged by them.
        for (files, keep_unseen) in [(rules, false), (others, keep_unseen)] {
            let (write, mut remove): (Vec<_>, Vec<_>) =
                files.into_iter().partition(|file| wanted.contains(file));
            // What is behind a link, or a folder by now, is not the file that was meant.
            remove.retain(|file| self.has_file(file));
            if keep_unseen {
                kept = self.ignored_files(&remove)?;
                kept.extend(remove.iter().filter(|file| is_excluded_dir(file)).cloned());
                remove.retain(|file| !kept.contains(file));
            }
            // Removed before anything is written: a folder may have to make way for a file
            // or a link of its name.
            for file in remove {
                let path = self.worktree.join(file);
                match fs::remove_file(&path) {
                    Err(source) if source.kind() != std::io::ErrorKind::NotFound => {
                        return Err(WorkspaceCheckpointError::Io { path, source });
                    }
                    _ => {}
                }
            }
            self.checkout_locked(tree, &write)?;
        }
        Ok(kept)
    }

    fn checkout_locked(
        &self,
        tree: &str,
        files: &[String],
    ) -> Result<(), WorkspaceCheckpointError> {
        // Windows allows 32,767 characters on a command line.
        const MAX_PATH_BYTES: usize = 16 * 1024;
        let mut rest = files;
        while !rest.is_empty() {
            let mut bytes = 0;
            let fits = rest.iter().take_while(|file| {
                bytes += file.len() + 1;
                bytes <= MAX_PATH_BYTES
            });
            let (now, later) = rest.split_at(fits.count().max(1));
            for file in now {
                let path = self.worktree.join(file);
                if fs::symlink_metadata(&path).is_ok_and(|found| found.is_dir()) {
                    // Git would clear the folder, and with it what no capture has.
                    remove_empty_folders(&path)
                        .map_err(|source| WorkspaceCheckpointError::Io { path, source })?;
                }
            }
            let mut command = git_command();
            command
                // `[id].tsx` is a name here, and not a pattern that `i.tsx` matches too.
                .env("GIT_LITERAL_PATHSPECS", "1")
                .arg("--git-dir")
                .arg(&self.git_dir)
                .arg("--work-tree")
                .arg(&self.worktree)
                .args(["checkout", tree, "--"])
                .args(now)
                .current_dir(&self.worktree);
            checked(
                self.git_output(command, None, None)?,
                "restore workspace files",
            )?;
            rest = later;
        }
        Ok(())
    }

    fn run<const N: usize>(&self, args: [&str; N]) -> Result<Output, WorkspaceCheckpointError> {
        self.run_owned(args.into_iter().map(str::to_string))
    }

    fn run_owned(
        &self,
        args: impl IntoIterator<Item = String>,
    ) -> Result<Output, WorkspaceCheckpointError> {
        let output = git_command()
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.worktree)
            .args(args)
            .current_dir(&self.worktree)
            .output()
            .map_err(|source| WorkspaceCheckpointError::Io {
                path: self.worktree.clone(),
                source,
            })?;
        checked(output, "workspace checkpoint git command")
    }

    fn run_with_input<const N: usize>(
        &self,
        args: [&str; N],
        input: &[u8],
    ) -> Result<Output, WorkspaceCheckpointError> {
        let mut command = git_command();
        command
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.worktree)
            .args(args)
            .current_dir(&self.worktree);
        checked(
            self.feed(command, input)?,
            "workspace checkpoint git command",
        )
    }

    fn feed(&self, mut command: Command, input: &[u8]) -> Result<Output, WorkspaceCheckpointError> {
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|source| WorkspaceCheckpointError::Io {
                path: self.worktree.clone(),
                source,
            })?;
        let mut stdin = child.stdin.take().expect("piped git stdin");
        // Batch inspection has output for every input line. Drain stdout/stderr
        // while feeding stdin, including on Windows' small anonymous pipes.
        std::thread::scope(|scope| {
            let writer = match std::thread::Builder::new()
                .name("rewind-git-input".into())
                .spawn_scoped(scope, move || stdin.write_all(input))
            {
                Ok(writer) => writer,
                Err(source) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(WorkspaceCheckpointError::Io {
                        path: self.worktree.clone(),
                        source,
                    });
                }
            };
            let output = child.wait_with_output();
            let written = writer.join().map_err(|_| WorkspaceCheckpointError::Git {
                operation: "workspace checkpoint git input",
                stderr: "Git input worker panicked".into(),
            })?;
            let output = output.map_err(|source| WorkspaceCheckpointError::Io {
                path: self.worktree.clone(),
                source,
            })?;
            // Preserve Git's actual error instead of replacing it with BrokenPipe.
            if output.status.success() {
                written.map_err(|source| WorkspaceCheckpointError::Io {
                    path: self.worktree.clone(),
                    source,
                })?;
            }
            Ok(output)
        })
    }

    fn run_index_update<const N: usize>(
        &self,
        args: [&str; N],
        input: &[u8],
        limit: Option<&CaptureBudget<'_>>,
    ) -> Result<Output, WorkspaceCheckpointError> {
        let input = (!input.is_empty()).then_some(input);
        let result = self.run_git(args, input, limit);
        if matches!(
            result,
            Err(WorkspaceCheckpointError::CaptureCancelled
                | WorkspaceCheckpointError::CaptureTimedOut)
        ) {
            // The operation lock is still held and Git has exited. A killed
            // update can leave its disposable shadow index lock behind.
            let path = self.git_dir.join("index.lock");
            if let Err(error) = fs::remove_file(&path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(%error, "could not clear interrupted shadow index lock");
                }
            }
        }
        result
    }

    fn run_git<const N: usize>(
        &self,
        args: [&str; N],
        input: Option<&[u8]>,
        limit: Option<&CaptureBudget<'_>>,
    ) -> Result<Output, WorkspaceCheckpointError> {
        if limit.is_none() {
            return match input {
                Some(input) => self.run_with_input(args, input),
                None => self.run(args),
            };
        }
        let mut command = git_command();
        command
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.worktree)
            .args(args)
            .current_dir(&self.worktree);
        checked(
            self.git_output(command, input, limit)?,
            "workspace checkpoint git command",
        )
    }

    fn git_output(
        &self,
        mut command: Command,
        input: Option<&[u8]>,
        limit: Option<&CaptureBudget<'_>>,
    ) -> Result<Output, WorkspaceCheckpointError> {
        let io = |source| WorkspaceCheckpointError::Io {
            path: self.worktree.clone(),
            source,
        };
        let Some(limit) = limit else {
            debug_assert!(input.is_none());
            return command.output().map_err(io);
        };
        limit.check()?;
        // A bounded capture runs on the blocking pool so it can keep the store
        // lock until Git and its I/O have been cancelled and the child reaped.
        tokio::runtime::Handle::current().block_on(async {
            use std::process::Stdio;
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let mut command = tokio::process::Command::from(command);
            command
                .kill_on_drop(true)
                .stdin(if input.is_some() {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(unix)]
            command.process_group(0);
            #[cfg(windows)]
            let (mut child, job) =
                crate::process_utils::spawn_batch_in_job(&mut command).map_err(io)?;
            #[cfg(not(windows))]
            let mut child = command.spawn().map_err(io)?;
            let stdin = child.stdin.take();
            let mut stdout = child.stdout.take().expect("piped Git stdout");
            let mut stderr = child.stderr.take().expect("piped Git stderr");
            let status = tokio::select! {
                biased;
                status = async {
                    let write = async {
                        let result = match (stdin, input) {
                            (Some(mut stdin), Some(input)) => stdin.write_all(input).await,
                            _ => Ok(()),
                        };
                        Ok(result)
                    };
                    let mut out = Vec::new();
                    let mut err = Vec::new();
                    let (written, _, _) = tokio::try_join!(
                        write, stdout.read_to_end(&mut out), stderr.read_to_end(&mut err)
                    )?;
                    // Keep the process ID reserved until the pipes close. A
                    // filter can still hold a pipe after Git itself exits.
                    let status = child.wait().await?;
                    // Preserve Git's diagnostic on failure and require complete
                    // input before accepting a successful shadow-index update.
                    if status.success() {
                        written?;
                    }
                    Ok(Output { status, stdout: out, stderr: err })
                } => status.map_err(io),
                _ = limit.cancel.cancelled() => Err(WorkspaceCheckpointError::CaptureCancelled),
                _ = limit.closing.cancelled() => Err(WorkspaceCheckpointError::CaptureCancelled),
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(limit.deadline)) =>
                    Err(WorkspaceCheckpointError::CaptureTimedOut),
            };
            if status.is_err() {
                #[cfg(windows)]
                let terminated_tree = job.terminate();
                // The child was spawned as the leader of this process group.
                #[cfg(unix)]
                let terminated_tree = child.id().is_some_and(|pid| unsafe {
                    libc::kill(-(pid as libc::pid_t), libc::SIGKILL) == 0
                });
                #[cfg(not(any(unix, windows)))]
                let terminated_tree = false;
                if !terminated_tree {
                    child.start_kill().map_err(io)?;
                }
                // Ask until it is gone; do not await it. Where the runtime learns
                // of an exit from SIGCHLD (macOS), a runtime that is closing no
                // longer says so, and closing waits for this very thread.
                while child.try_wait().map_err(io)?.is_none() {
                    std::thread::sleep(REAP_INTERVAL);
                }
                // A closing runtime also fails the pipes. That is the same end.
                if limit.is_cancelled() {
                    return Err(WorkspaceCheckpointError::CaptureCancelled);
                }
            }
            status
        })
    }

    fn list_user_files<const N: usize>(
        &self,
        args: [&str; N],
        limit: Option<&CaptureBudget<'_>>,
    ) -> Result<Vec<String>, WorkspaceCheckpointError> {
        let mut command = git_command();
        command.arg("-C").arg(&self.worktree).args(args);
        let output = self.git_output(command, None, limit)?;
        let output = checked(output, "list workspace files")?;
        Ok(output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|raw| !raw.is_empty())
            .map(|raw| String::from_utf8_lossy(raw).to_string())
            .collect())
    }
}

fn git_command() -> Command {
    let mut command = Command::new("git");
    crate::process_utils::suppress_console_window_sync(&mut command);
    command
}

fn checked(output: Output, operation: &'static str) -> Result<Output, WorkspaceCheckpointError> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(WorkspaceCheckpointError::Git {
            operation,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        })
    }
}

fn ensure_git_worktree(path: &Path) -> Result<(), WorkspaceCheckpointError> {
    let output = git_command()
        .args(["-C"])
        .arg(path)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map_err(|source| WorkspaceCheckpointError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if !output.status.success() || String::from_utf8_lossy(&output.stdout).trim() != "true" {
        return Err(WorkspaceCheckpointError::Unsupported(
            pt(PMsg::CapCodeRewindRequiresGitWorktree).into(),
        ));
    }
    Ok(())
}

fn git_worktree_root(path: &Path) -> Result<PathBuf, WorkspaceCheckpointError> {
    ensure_git_worktree(path)?;
    let output = git_command()
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|source| WorkspaceCheckpointError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    let output = checked(output, "resolve Git worktree")?;
    let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
    fs::canonicalize(&root).map_err(|source| WorkspaceCheckpointError::Io {
        path: PathBuf::from(root),
        source,
    })
}

/// Render a canonicalized objects path for `objects/info/alternates`.
///
/// On Windows `fs::canonicalize` yields a `\\?\C:\...` verbatim path (and
/// `\\?\UNC\server\share\...` for UNC paths) that git rejects when reading an
/// alternates file. Strip that verbatim prefix and normalize backslashes to
/// forward slashes so git can resolve the alternate. On non-Windows the input
/// has neither a `\\?\` prefix nor backslashes, so this is a no-op.
fn git_alternate_path(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        // \\?\UNC\server\share\… → \\server\share\…
        format!(r"\\{unc}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    stripped.replace('\\', "/")
}

/// Remove `dir` when there is nothing but empty folders in it.
fn remove_empty_folders(dir: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_empty_folders(&entry.path())?;
        }
    }
    fs::remove_dir(dir)
}

fn is_excluded_dir(rel: &str) -> bool {
    const EXCLUDED: &[&str] = &[
        "node_modules",
        "target",
        "dist",
        "build",
        ".venv",
        "__pycache__",
        ".next",
        ".cache",
    ];
    rel.split('/').any(|c| EXCLUDED.contains(&c))
}

fn is_sensitive_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    name == ".env"
        || name.starts_with(".env.")
        || matches!(
            name,
            "credentials.json" | "service-account.json" | "id_rsa" | "id_ed25519"
        )
        || [".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn validate_object_id(id: &str) -> Result<(), WorkspaceCheckpointError> {
    if (4..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(WorkspaceCheckpointError::InvalidPath(id.to_string()))
    }
}

fn validate_relative_path(path: &str) -> Result<(), WorkspaceCheckpointError> {
    let path_obj = Path::new(path);
    if path.is_empty()
        || path_obj.is_absolute()
        || path_obj
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(WorkspaceCheckpointError::InvalidPath(path.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn git(dir: &Path, args: &[&str]) {
        let output = git_command()
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn fixture() -> (tempfile::TempDir, tempfile::TempDir, WorkspaceCheckpoint) {
        let worktree = tempfile::tempdir().unwrap();
        git(worktree.path(), &["init", "--quiet"]);
        fs::write(worktree.path().join("tracked.txt"), "one\n").unwrap();
        git(worktree.path(), &["add", "tracked.txt"]);
        git(
            worktree.path(),
            &[
                "-c",
                "user.name=AtomCode",
                "-c",
                "user.email=atomcode@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "initial",
            ],
        );
        let store = tempfile::tempdir().unwrap();
        let checkpoint =
            WorkspaceCheckpoint::with_store(worktree.path(), store.path().join("git")).unwrap();
        (worktree, store, checkpoint)
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn cancelling_a_git_index_update_releases_the_checkpoint_store() {
        assert_interrupted_capture_releases_store(true).await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn timing_out_a_git_index_update_releases_the_checkpoint_store() {
        assert_interrupted_capture_releases_store(false).await;
    }

    async fn assert_interrupted_capture_releases_store(cancelled: bool) {
        let (worktree, _store, checkpoint) = fixture();
        let checkpoint = std::sync::Arc::new(checkpoint);
        let cancel = CancellationToken::new();
        let ready = worktree.path().join("slow-filter-started");
        fs::write(
            worktree.path().join(".gitattributes"),
            "tracked.txt filter=slow\n",
        )
        .unwrap();
        fs::write(worktree.path().join("tracked.txt"), "changed content\n").unwrap();
        checkpoint
            .run([
                "config",
                "filter.slow.clean",
                ": >slow-filter-started; exec sleep 60",
            ])
            .unwrap();

        let capture = {
            let checkpoint = checkpoint.clone();
            let cancel = cancel.clone();
            tokio::task::spawn_blocking(move || {
                let budget = CaptureBudget::new(&cancel, TURN_CAPTURE_TIMEOUT);
                checkpoint.capture_pin().capture_with_budget(Some(&budget))
            })
        };
        let filter_started = tokio::task::spawn_blocking(move || {
            let until = Instant::now() + Duration::from_secs(5);
            while !ready.exists() && Instant::now() < until {
                std::thread::sleep(LOCK_RETRY_INTERVAL);
            }
            ready.exists()
        })
        .await
        .unwrap();
        if !filter_started {
            cancel.cancel();
            let result = capture.await.unwrap();
            panic!("Git never started the slow filter: {result:?}");
        }
        assert!(checkpoint.git_dir.join("index.lock").exists());
        if cancelled {
            cancel.cancel();
            assert!(matches!(
                capture.await.unwrap(),
                Err(WorkspaceCheckpointError::CaptureCancelled)
            ));
        } else {
            tokio::time::advance(TURN_CAPTURE_TIMEOUT + Duration::from_secs(1)).await;
            assert!(matches!(
                capture.await.unwrap(),
                Err(WorkspaceCheckpointError::CaptureTimedOut)
            ));
        }
        assert!(!checkpoint.git_dir.join("index.lock").exists());
        let guard = checkpoint
            .lock
            .try_lock()
            .expect("checkpoint released its thread lock");
        FileExt::try_lock_exclusive(&checkpoint.process_lock)
            .expect("checkpoint released its process lock");
        FileExt::unlock(&checkpoint.process_lock).unwrap();
        drop(guard);
        checkpoint
            .run(["config", "--unset", "filter.slow.clean"])
            .unwrap();
        assert!(
            checkpoint.capture().unwrap().is_some(),
            "a later capture still works"
        );
    }

    /// The program closes while Git is still reading the files. Closing waits for
    /// the capture, so the capture must not wait for anything the runtime does.
    #[test]
    fn closing_the_runtime_ends_a_capture_that_is_running() {
        let (worktree, _store, checkpoint) = fixture();
        let checkpoint = std::sync::Arc::new(checkpoint);
        let ready = worktree.path().join("slow-filter-started");
        fs::write(
            worktree.path().join(".gitattributes"),
            "tracked.txt filter=slow\n",
        )
        .unwrap();
        fs::write(worktree.path().join("tracked.txt"), "changed content\n").unwrap();
        checkpoint
            .run([
                "config",
                "filter.slow.clean",
                "echo >slow-filter-started; exec sleep 60",
            ])
            .unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (ended, outcome) = std::sync::mpsc::channel();
        runtime.spawn_blocking({
            let checkpoint = checkpoint.clone();
            move || {
                let cancel = CancellationToken::new();
                let budget = CaptureBudget::new(&cancel, TURN_CAPTURE_TIMEOUT);
                let _ = ended.send(checkpoint.capture_pin().capture_with_budget(Some(&budget)));
            }
        });
        let until = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            assert!(Instant::now() < until, "Git never started the slow filter");
            std::thread::sleep(LOCK_RETRY_INTERVAL);
        }
        let (closed, close) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(runtime);
            let _ = closed.send(());
        });
        close
            .recv_timeout(Duration::from_secs(10))
            .expect("closing the runtime waited for the capture");
        assert!(matches!(
            outcome.try_recv().unwrap(),
            Err(WorkspaceCheckpointError::CaptureCancelled)
        ));
        assert!(!checkpoint.git_dir.join("index.lock").exists());
    }

    #[test]
    fn capture_pins_survive_other_handles_retention_and_purge_until_released() {
        let (worktree, store, checkpoint) = fixture();
        let checkpoint = std::sync::Arc::new(checkpoint);
        let pin = checkpoint.capture_pin();
        fs::write(
            worktree.path().join("only-in-capture.txt"),
            "unpinned previously",
        )
        .unwrap();
        let tree = pin.capture_with_budget(None).unwrap().unwrap();
        let other =
            WorkspaceCheckpoint::with_store(worktree.path(), store.path().join("git")).unwrap();
        other.retain_points(&[]).unwrap();
        other.purge().unwrap();
        other.gc_prune_now().unwrap();
        other.validate_tree_closure_locked(&tree).unwrap();
        drop(pin);
        other.gc_prune_now().unwrap();
        assert!(other
            .run([
                "for-each-ref",
                "--format=%(refname)",
                "refs/atomcode/capture/"
            ])
            .unwrap()
            .stdout
            .is_empty());
        // Git may keep recently packed unreachable objects; releasing the root,
        // rather than immediate physical deletion, is the ownership contract.
    }

    #[test]
    fn released_capture_is_kept_by_its_durable_turn_reference() {
        let (worktree, _store, checkpoint) = fixture();
        let checkpoint = std::sync::Arc::new(checkpoint);
        let pin = checkpoint.capture_pin();
        fs::write(worktree.path().join("new.txt"), "new object").unwrap();
        let tree = pin.capture_with_budget(None).unwrap().unwrap();
        let point = RewindPoint {
            turn_id: 1,
            prompt_number: 1,
            prompt_preview: String::new(),
            before_tree: Some(tree.clone()),
            after_tree: Some(tree.clone()),
            file_totals: None,
            files: vec![],
        };
        checkpoint.retain_points(&[point]).unwrap();
        drop(pin);
        checkpoint.gc_prune_now().unwrap();
        checkpoint.validate_tree_closure_locked(&tree).unwrap();
        assert!(checkpoint
            .run([
                "for-each-ref",
                "--format=%(refname)",
                "refs/atomcode/capture/"
            ])
            .unwrap()
            .stdout
            .is_empty());
    }

    fn remove_loose_object(checkpoint: &WorkspaceCheckpoint, id: &str) {
        fs::remove_file(
            checkpoint
                .git_dir
                .join("objects")
                .join(&id[..2])
                .join(&id[2..]),
        )
        .unwrap();
    }

    #[test]
    fn missing_descendants_refuse_restore_before_changing_any_file() {
        for missing_tree in [false, true] {
            let (worktree, _store, checkpoint) = fixture();
            fs::create_dir(worktree.path().join("nested")).unwrap();
            fs::write(worktree.path().join("a.txt"), "old first").unwrap();
            fs::write(worktree.path().join("nested/z.txt"), "old last").unwrap();
            let before = checkpoint.capture().unwrap().unwrap();
            let spec = if missing_tree {
                format!("{before}:nested")
            } else {
                format!("{before}:nested/z.txt")
            };
            let id = String::from_utf8(checkpoint.run(["rev-parse", &spec]).unwrap().stdout)
                .unwrap()
                .trim()
                .to_string();
            fs::write(worktree.path().join("a.txt"), "new first").unwrap();
            fs::write(worktree.path().join("nested/z.txt"), "new last").unwrap();
            let after = checkpoint.capture().unwrap().unwrap();
            let plan = checkpoint.prepare_restore(&before, &after).unwrap();
            remove_loose_object(&checkpoint, &id);
            assert!(checkpoint.restore(&before, &after).is_err());
            assert!(checkpoint.prepare_restore(&before, &after).is_err());
            assert!(checkpoint.apply_prepared_restore(&plan).is_err());
            assert_eq!(
                fs::read_to_string(worktree.path().join("a.txt")).unwrap(),
                "new first"
            );
            assert_eq!(
                fs::read_to_string(worktree.path().join("nested/z.txt")).unwrap(),
                "new last"
            );
        }
    }

    #[test]
    fn generated_rewind_config_preserves_bare_and_sets_workspace_semantics() {
        let (_worktree, _store, checkpoint) = fixture();
        for (key, expected) in [
            ("core.bare", "true"),
            ("core.autocrlf", "false"),
            ("core.filemode", "true"),
            ("core.symlinks", "true"),
        ] {
            let output = checkpoint.run(["config", "--get", key]).unwrap();
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
        }
    }

    #[test]
    fn ledger_accepts_conversation_only_points_and_legacy_tree_strings() {
        let conversation_only = RewindLedger {
            version: LEDGER_VERSION,
            points: vec![RewindPoint {
                turn_id: 1,
                prompt_number: 1,
                prompt_preview: "prompt".into(),
                before_tree: None,
                after_tree: None,
                file_totals: None,
                files: Vec::new(),
            }],
        };
        conversation_only.validate().unwrap();
        let encoded = serde_json::to_value(&conversation_only).unwrap();
        assert!(encoded["points"][0].get("before_tree").is_none());

        let legacy: RewindLedger = serde_json::from_value(serde_json::json!({
            "version": LEDGER_VERSION,
            "points": [{
                "turn_id": 1,
                "prompt_number": 1,
                "prompt_preview": "legacy",
                "before_tree": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "after_tree": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "files": []
            }]
        }))
        .unwrap();
        legacy.validate().unwrap();
        assert!(legacy.points[0].before_tree.is_some());
        assert!(legacy.points[0].after_tree.is_some());
    }

    #[test]
    fn ledger_version_bump_preserves_backward_read_and_rejects_future() {
        // The optional-tree wire change (String -> Option, skip_if_none) can produce a
        // point an older binary's required-String field cannot deserialize. v5.0.5 bumps
        // the ledger version so an older binary rejects new ledgers with a clear
        // "unsupported version" instead of an opaque serde error.
        assert_eq!(LEDGER_VERSION, 2);

        // A ledger written by an older binary (v1, required string trees) must still load.
        let v1: RewindLedger = serde_json::from_value(serde_json::json!({
            "version": 1,
            "points": [{
                "turn_id": 1,
                "prompt_number": 1,
                "prompt_preview": "legacy",
                "before_tree": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "after_tree": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "files": []
            }]
        }))
        .unwrap();
        v1.validate()
            .expect("a v1 ledger must remain readable after the bump");

        // The current version validates; a future version is rejected.
        RewindLedger {
            version: LEDGER_VERSION,
            points: vec![],
        }
        .validate()
        .unwrap();
        assert!(RewindLedger {
            version: LEDGER_VERSION + 1,
            points: vec![]
        }
        .validate()
        .is_err());
        assert!(RewindLedger {
            version: 0,
            points: vec![]
        }
        .validate()
        .is_err());
    }

    #[test]
    fn recovery_open_never_initializes_an_absent_store() {
        let worktree = tempfile::tempdir().unwrap();
        git(worktree.path(), &["init", "--quiet"]);
        let root = fs::canonicalize(worktree.path()).unwrap();
        let home = tempfile::tempdir().unwrap();
        let dirs = crate::ProductDirs::new(home.path(), ".ours");
        let store = dirs
            .user()
            .join("rewind")
            .join(super::super::SessionManager::project_hash(&root, &dirs))
            .join("absent-recovery-store");
        assert!(!store.exists());

        let error = match WorkspaceCheckpoint::for_session_recovery(
            worktree.path(),
            "absent-recovery-store",
            &dirs,
        ) {
            Ok(_) => panic!("recovery must not initialize an absent store"),
            Err(error) => error,
        };

        assert!(matches!(error, WorkspaceCheckpointError::Unsupported(_)));
        assert!(!store.exists());
    }

    #[test]
    fn captures_diff_and_restores_tracked_and_untracked_files() {
        let (worktree, _store, checkpoint) = fixture();
        let before = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join("tracked.txt"), "one\ntwo\n").unwrap();
        fs::write(worktree.path().join("new.txt"), "new\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();

        let diff = checkpoint.diff(&before, &after).unwrap();
        assert_eq!(diff.len(), 2);
        assert!(diff.iter().any(|file| file.path == "tracked.txt"));
        assert!(diff.iter().any(|file| file.path == "new.txt"));

        let receipt = checkpoint.restore(&before, &after).unwrap();
        assert_eq!(
            fs::read_to_string(worktree.path().join("tracked.txt")).unwrap(),
            "one\n"
        );
        assert!(!worktree.path().join("new.txt").exists());

        checkpoint
            .compensate(&receipt.recovery_tree, &receipt.restored_files)
            .unwrap();
        assert_eq!(
            fs::read_to_string(worktree.path().join("tracked.txt")).unwrap(),
            "one\ntwo\n"
        );
        assert_eq!(
            fs::read_to_string(worktree.path().join("new.txt")).unwrap(),
            "new\n"
        );
    }

    fn read(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(name)).unwrap_or_else(|error| format!("{name}: {error}"))
    }

    /// Which files a capture sees follows the ignore rules, and a turn can change those.
    /// Neither a file that came into sight that way nor one that went out of it is the
    /// turn's.
    #[test]
    fn a_restore_leaves_files_alone_that_a_changed_ignore_rule_showed_or_hid() {
        let (worktree, _store, checkpoint) = fixture();
        let dir = worktree.path();
        fs::create_dir_all(dir.join("data")).unwrap();
        fs::create_dir_all(dir.join("dist")).unwrap();
        fs::write(dir.join(".gitignore"), "data/\n").unwrap();
        fs::write(dir.join("data/mine.txt"), "mine\n").unwrap();
        fs::write(dir.join("dist/mine.js"), "mine\n").unwrap();
        fs::write(dir.join("notes.db"), "one\n").unwrap();
        let before = checkpoint.capture().unwrap().unwrap();
        fs::write(dir.join(".gitignore"), "*.db\n").unwrap();
        fs::write(dir.join("new.txt"), "the turn's\n").unwrap();
        git(dir, &["add", "dist/mine.js"]);
        let after = checkpoint.capture().unwrap().unwrap();
        fs::write(dir.join("notes.db"), "one\ntwo\n").unwrap();

        let receipt = checkpoint.restore(&before, &after).unwrap();
        assert_eq!(receipt.restored_files, [".gitignore", "new.txt"]);
        assert_eq!(read(dir, ".gitignore"), "data/\n");
        assert!(!dir.join("new.txt").exists());
        assert_eq!(read(dir, "data/mine.txt"), "mine\n");
        assert_eq!(read(dir, "dist/mine.js"), "mine\n");
        assert_eq!(read(dir, "notes.db"), "one\ntwo\n");

        checkpoint
            .compensate(&receipt.recovery_tree, &receipt.restored_files)
            .unwrap();
        assert_eq!(read(dir, ".gitignore"), "*.db\n");
        assert_eq!(read(dir, "new.txt"), "the turn's\n");
        assert_eq!(read(dir, "notes.db"), "one\ntwo\n");
    }

    /// No capture has a file that grew past the limit, so nothing could bring it back.
    #[test]
    fn a_restore_refuses_a_file_that_is_too_large_to_capture_by_now() {
        let (worktree, _store, checkpoint) = fixture();
        let path = worktree.path().join("table.csv");
        fs::write(&path, "one\n").unwrap();
        let before = checkpoint.capture().unwrap().unwrap();
        let large = "x".repeat(MAX_SNAPSHOT_FILE_BYTES as usize + 1);
        fs::write(&path, &large).unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        let error = checkpoint.restore(&before, &after).unwrap_err();
        assert!(
            matches!(&error, WorkspaceCheckpointError::Conflicts(files) if files == &["table.csv"]),
            "{error}"
        );
        assert!(read(worktree.path(), "table.csv") == large);
        // Out of the way, it is restored like any other.
        fs::remove_file(&path).unwrap();
        checkpoint.restore(&before, &after).unwrap();
        assert_eq!(read(worktree.path(), "table.csv"), "one\n");
    }

    #[test]
    fn a_restore_tells_a_name_with_brackets_from_a_pattern_and_takes_many_files() {
        let (worktree, _store, checkpoint) = fixture();
        let dir = worktree.path();
        fs::create_dir_all(dir.join("pages")).unwrap();
        let name = |n: usize| format!("pages/{n:03}-{}.txt", "long".repeat(12));
        for n in 0..400 {
            fs::write(dir.join(name(n)), "one\n").unwrap();
        }
        fs::write(dir.join("pages/[id].tsx"), "one\n").unwrap();
        fs::write(dir.join("pages/i.tsx"), "one\n").unwrap();
        let before = checkpoint.capture().unwrap().unwrap();
        for n in 0..400 {
            fs::write(dir.join(name(n)), "two\n").unwrap();
        }
        fs::write(dir.join("pages/[id].tsx"), "two\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        fs::write(dir.join("pages/i.tsx"), "mine\n").unwrap();
        let receipt = checkpoint.restore(&before, &after).unwrap();
        assert_eq!(receipt.restored_files.len(), 401);
        assert!((0..400).all(|n| read(dir, &name(n)) == "one\n"));
        assert_eq!(read(dir, "pages/[id].tsx"), "one\n");
        assert_eq!(read(dir, "pages/i.tsx"), "mine\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_restore_swaps_folders_back_for_files_and_links_without_reaching_through_them() {
        let (worktree, _store, checkpoint) = fixture();
        let dir = worktree.path();
        fs::create_dir_all(dir.join("shared")).unwrap();
        fs::write(dir.join("shared/f.txt"), "shared\n").unwrap();
        std::os::unix::fs::symlink("shared", dir.join("link")).unwrap();
        fs::write(dir.join("tool"), "a file\n").unwrap();
        let before = checkpoint.capture().unwrap().unwrap();
        fs::remove_file(dir.join("link")).unwrap();
        fs::create_dir(dir.join("link")).unwrap();
        fs::write(dir.join("link/f.txt"), "copied\n").unwrap();
        fs::remove_file(dir.join("tool")).unwrap();
        fs::create_dir_all(dir.join("tool/empty")).unwrap();
        fs::write(dir.join("tool/main"), "a folder\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();

        let receipt = checkpoint.restore(&before, &after).unwrap();
        assert!(dir.join("link").is_symlink());
        assert_eq!(read(dir, "shared/f.txt"), "shared\n");
        assert_eq!(read(dir, "tool"), "a file\n");
        checkpoint
            .compensate(&receipt.recovery_tree, &receipt.restored_files)
            .unwrap();
        assert!(!dir.join("link").is_symlink());
        assert_eq!(read(dir, "link/f.txt"), "copied\n");
        assert_eq!(read(dir, "shared/f.txt"), "shared\n");
        assert_eq!(read(dir, "tool/main"), "a folder\n");
    }

    /// Git for Windows converts line endings by default.
    #[test]
    fn a_repository_that_converts_line_endings_gets_them_back() {
        let (worktree, store, _) = fixture();
        let dir = worktree.path();
        git(dir, &["config", "core.autocrlf", "true"]);
        fs::remove_file(dir.join("tracked.txt")).unwrap();
        git(dir, &["checkout", "--", "tracked.txt"]);
        assert_eq!(read(dir, "tracked.txt"), "one\r\n");
        // Also when the store was made before the repository was set to that.
        for name in ["new", "old"] {
            let open = || WorkspaceCheckpoint::with_store(dir, store.path().join(name)).unwrap();
            if name == "old" {
                git(dir, &["config", "core.autocrlf", "false"]);
                open();
                git(dir, &["config", "core.autocrlf", "true"]);
            }
            let checkpoint = open();
            let before = checkpoint.capture().unwrap().unwrap();
            fs::write(dir.join("tracked.txt"), "one\r\ntwo\r\n").unwrap();
            let after = checkpoint.capture().unwrap().unwrap();
            let changed = checkpoint.diff(&before, &after).unwrap();
            assert_eq!(
                (changed[0].additions, changed[0].deletions),
                (1, 0),
                "{name}"
            );
            checkpoint.restore(&before, &after).unwrap();
            assert_eq!(read(dir, "tracked.txt"), "one\r\n", "{name}");
        }
    }

    /// What such a repository stores is encrypted, and must not end up in the files.
    #[test]
    fn a_repository_with_a_filter_of_its_own_gets_the_files_back_as_they_were() {
        let (worktree, _store, checkpoint) = fixture();
        let dir = worktree.path();
        git(dir, &["config", "filter.crypt.clean", "tr a-z n-za-m"]);
        git(dir, &["config", "filter.crypt.smudge", "tr a-z n-za-m"]);
        fs::write(dir.join(".gitattributes"), "*.txt filter=crypt\n").unwrap();
        fs::write(dir.join("secret.txt"), "hello\n").unwrap();
        git(dir, &["add", "."]);
        let before = checkpoint.capture().unwrap().unwrap();
        fs::write(dir.join("secret.txt"), "changed\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        checkpoint.restore(&before, &after).unwrap();
        assert_eq!(read(dir, "secret.txt"), "hello\n");
    }

    #[test]
    fn seeded_capture_reconciles_staged_and_unstaged_changes_and_filters() {
        let (worktree, _store, checkpoint) = fixture();
        fs::write(worktree.path().join("tracked.txt"), "staged\n").unwrap();
        fs::write(worktree.path().join(".env"), "secret\n").unwrap();
        git(worktree.path(), &["add", "tracked.txt", ".env"]);
        let user_index = fs::read(worktree.path().join(".git/index")).unwrap();
        fs::write(worktree.path().join("tracked.txt"), "working\n").unwrap();
        let tree = checkpoint.capture().unwrap().unwrap();
        assert_eq!(
            checkpoint
                .run(["show", &format!("{tree}:tracked.txt")])
                .unwrap()
                .stdout,
            b"working\n"
        );
        assert_eq!(
            checkpoint
                .run(["ls-tree", "--name-only", &tree])
                .unwrap()
                .stdout,
            b"tracked.txt\n"
        );
        assert_eq!(
            fs::read(worktree.path().join(".git/index")).unwrap(),
            user_index
        );
    }

    #[test]
    fn seed_preserves_index_timestamp_and_split_indexes_use_full_capture() {
        let (worktree, _store, checkpoint) = fixture();
        checkpoint.seed_index(None).unwrap();
        assert_eq!(
            fs::metadata(checkpoint.git_dir.join("index"))
                .unwrap()
                .modified()
                .unwrap(),
            fs::metadata(worktree.path().join(".git/index"))
                .unwrap()
                .modified()
                .unwrap()
        );
        let (_, store, _) = fixture();
        git(worktree.path(), &["update-index", "--split-index"]);
        let split =
            WorkspaceCheckpoint::with_store(worktree.path(), store.path().join("split")).unwrap();
        split.seed_index(None).unwrap();
        assert!(!split.git_dir.join("index").exists());
        let tree = split.capture().unwrap().unwrap();
        assert_eq!(
            split
                .run(["show", &format!("{tree}:tracked.txt")])
                .unwrap()
                .stdout,
            b"one\n"
        );
    }

    #[test]
    fn incremental_capture_tracks_same_size_edits_deletions_and_recreation() {
        let (worktree, _store, checkpoint) = fixture();
        let user_index = fs::read(worktree.path().join(".git/index")).unwrap();
        let before = checkpoint.capture().unwrap().unwrap();
        assert_eq!(checkpoint.capture().unwrap().unwrap(), before);
        fs::write(worktree.path().join("tracked.txt"), "two\n").unwrap();
        let edited = checkpoint.capture().unwrap().unwrap();
        assert_ne!(edited, before);
        fs::remove_file(worktree.path().join("tracked.txt")).unwrap();
        let deleted = checkpoint.capture().unwrap().unwrap();
        assert_ne!(deleted, edited);
        assert!(checkpoint
            .run(["ls-tree", "--name-only", &deleted])
            .unwrap()
            .stdout
            .is_empty());
        fs::write(worktree.path().join("tracked.txt"), "one\n").unwrap();
        assert_eq!(checkpoint.capture().unwrap().unwrap(), before);
        assert_eq!(
            fs::read(worktree.path().join(".git/index")).unwrap(),
            user_index
        );
    }

    #[test]
    fn incremental_capture_removes_paths_newly_ignored_and_adds_them_back() {
        let (worktree, _store, checkpoint) = fixture();
        fs::write(worktree.path().join("untracked.txt"), "keep\n").unwrap();
        let before = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join(".gitignore"), "untracked.txt\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        let diff = checkpoint.diff(&before, &after).unwrap();
        assert!(diff
            .iter()
            .any(|entry| entry.path == "untracked.txt" && entry.deletions == 1));
        fs::remove_file(worktree.path().join(".gitignore")).unwrap();
        assert_eq!(checkpoint.capture().unwrap().unwrap(), before);
    }

    #[test]
    fn ignored_files_are_not_tracked() {
        let (worktree, _store, checkpoint) = fixture();
        fs::write(worktree.path().join(".gitignore"), "secret.txt\n").unwrap();
        let before = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join("secret.txt"), "secret\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        assert!(checkpoint.diff(&before, &after).unwrap().is_empty());
    }

    #[test]
    fn tracked_files_in_excluded_dirs_are_retained() {
        // A repo that COMMITS a file under an excluded dir (e.g. dist/) must not
        // lose restore fidelity for it: the dir filter applies to UNTRACKED files
        // only. Untracked files under the same dir are still excluded.
        let (worktree, _store, checkpoint) = fixture();
        fs::create_dir_all(worktree.path().join("dist")).unwrap();
        fs::write(worktree.path().join("dist/committed.js"), "v1\n").unwrap();
        git(worktree.path(), &["add", "dist/committed.js"]);
        git(
            worktree.path(),
            &[
                "-c",
                "user.name=AtomCode",
                "-c",
                "user.email=atomcode@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "commit dist",
            ],
        );
        let before = checkpoint.capture().unwrap().unwrap();
        // Edit the tracked dist file and drop an UNTRACKED artifact next to it.
        fs::write(worktree.path().join("dist/committed.js"), "v2\n").unwrap();
        fs::write(worktree.path().join("dist/artifact.js"), "junk\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();

        let diff = checkpoint.diff(&before, &after).unwrap();
        // The tracked file's change is captured; the untracked artifact is not.
        assert!(
            diff.iter().any(|f| f.path == "dist/committed.js"),
            "tracked dist file must be captured: {diff:?}"
        );
        assert!(
            !diff.iter().any(|f| f.path == "dist/artifact.js"),
            "untracked dist artifact must stay excluded: {diff:?}"
        );

        // Restoring the before→after range reverts the tracked file to its
        // `before` content (v1), proving the excluded-dir tracked file was
        // actually captured and is restorable — not silently dropped.
        checkpoint.restore(&before, &after).unwrap();
        assert_eq!(
            fs::read_to_string(worktree.path().join("dist/committed.js")).unwrap(),
            "v1\n"
        );
    }

    #[test]
    fn sensitive_files_are_not_persisted_even_when_unignored() {
        let (worktree, _store, checkpoint) = fixture();
        let before = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join(".env"), "TOKEN=secret\n").unwrap();
        fs::write(worktree.path().join("id_rsa"), "private\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn later_user_edit_fails_closed() {
        let (worktree, _store, checkpoint) = fixture();
        let before = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join("tracked.txt"), "agent\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join("tracked.txt"), "user\n").unwrap();

        assert!(matches!(
            checkpoint.prepare_restore(&before, &after),
            Err(WorkspaceCheckpointError::Conflicts(_))
        ));
        let refs = checkpoint
            .run(["for-each-ref", "refs/atomcode/recovery/"])
            .unwrap();
        assert!(
            refs.stdout.is_empty(),
            "a refused plan must not pin a recovery tree"
        );
        let error = checkpoint.restore(&before, &after).unwrap_err();
        assert!(matches!(
            error,
            WorkspaceCheckpointError::Conflicts(paths)
                if paths == vec!["tracked.txt".to_string()]
        ));
        assert_eq!(
            fs::read_to_string(worktree.path().join("tracked.txt")).unwrap(),
            "user\n"
        );
    }

    #[test]
    fn restores_the_cumulative_range_to_an_older_turn() {
        let (worktree, _store, checkpoint) = fixture();
        let before_first = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join("tracked.txt"), "first turn\n").unwrap();
        let _after_first = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join("second.txt"), "second turn\n").unwrap();
        let after_latest = checkpoint.capture().unwrap().unwrap();

        checkpoint.restore(&before_first, &after_latest).unwrap();
        assert_eq!(
            fs::read_to_string(worktree.path().join("tracked.txt")).unwrap(),
            "one\n"
        );
        assert!(!worktree.path().join("second.txt").exists());
    }

    #[test]
    fn a_missing_old_root_does_not_block_new_points_or_prune_available_roots() {
        let (worktree, _store, checkpoint) = fixture();
        fs::write(worktree.path().join("tracked.txt"), "old before\n").unwrap();
        let old_before = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join("tracked.txt"), "old after\n").unwrap();
        let old_after = checkpoint.capture().unwrap().unwrap();
        let old = RewindPoint {
            turn_id: 786,
            prompt_number: 1,
            prompt_preview: "old".into(),
            before_tree: Some(old_before.clone()),
            after_tree: Some(old_after.clone()),
            file_totals: None,
            files: Vec::new(),
        };
        checkpoint
            .retain_points(std::slice::from_ref(&old))
            .unwrap();
        fs::remove_file(
            checkpoint
                .git_dir
                .join("objects")
                .join(&old_before[..2])
                .join(&old_before[2..]),
        )
        .unwrap();
        fs::write(worktree.path().join("tracked.txt"), "new after\n").unwrap();
        let new_after = checkpoint.capture().unwrap().unwrap();
        let new = RewindPoint {
            turn_id: 787,
            prompt_number: 2,
            prompt_preview: "new".into(),
            before_tree: Some(old_after.clone()),
            after_tree: Some(new_after.clone()),
            file_totals: None,
            files: Vec::new(),
        };
        let points = vec![old, new];
        assert!(
            checkpoint.retain_points(&points).is_err(),
            "the public strict API cannot claim full retention"
        );
        let report = checkpoint.retain_points_report(&points).unwrap();
        assert_eq!(
            report,
            vec![MissingRewindPoint {
                turn_id: 786,
                objects: vec![old_before.clone()]
            }]
        );
        assert_eq!(
            points[0].before_tree.as_deref(),
            Some(old_before.as_str()),
            "original diagnostic IDs survive"
        );
        checkpoint.run(["gc", "--prune=now", "--quiet"]).unwrap();
        assert!(!checkpoint.diff(&old_after, &new_after).unwrap().is_empty());
        assert_eq!(checkpoint.missing_points(&points).unwrap(), report);
        assert_eq!(
            String::from_utf8_lossy(
                &checkpoint
                    .run(["rev-parse", "refs/atomcode/turn-787/after"])
                    .unwrap()
                    .stdout
            )
            .trim(),
            new_after
        );
    }

    #[test]
    fn a_full_ledger_is_inspected_in_one_bounded_batch() {
        let (_worktree, _store, checkpoint) = fixture();
        let points = (1..=100)
            .map(|turn| RewindPoint {
                turn_id: turn,
                prompt_number: turn as usize,
                prompt_preview: String::new(),
                before_tree: Some(format!("{:040x}", turn * 2)),
                after_tree: Some(format!("{:040x}", turn * 2 + 1)),
                file_totals: None,
                files: Vec::new(),
            })
            .collect::<Vec<_>>();
        let missing = checkpoint.missing_points(&points).unwrap();
        assert_eq!(missing.len(), 100);
        assert!(missing.iter().all(|point| point.objects.len() == 2));
        assert_eq!(missing[0].turn_id, 1);
        assert_eq!(missing[99].turn_id, 100);
    }

    #[test]
    fn corrupt_objects_are_errors_not_silently_quarantined_as_missing() {
        let (worktree, _store, checkpoint) = fixture();
        fs::write(worktree.path().join("tracked.txt"), "unique corrupt root\n").unwrap();
        let tree = checkpoint.capture().unwrap().unwrap();
        let point = RewindPoint {
            turn_id: 1,
            prompt_number: 1,
            prompt_preview: "old".into(),
            before_tree: Some(tree.clone()),
            after_tree: Some(tree.clone()),
            file_totals: None,
            files: Vec::new(),
        };
        checkpoint
            .retain_points(std::slice::from_ref(&point))
            .unwrap();
        let object_path = checkpoint
            .git_dir
            .join("objects")
            .join(&tree[..2])
            .join(&tree[2..]);
        // Git loose objects are read-only; replace only this temporary fixture object.
        fs::remove_file(&object_path).unwrap();
        fs::write(&object_path, b"not a Git object").unwrap();
        assert!(checkpoint.retain_points_report(&[point]).is_err());
        assert!(
            checkpoint
                .git_dir
                .join("refs/atomcode/turn-1/before")
                .exists(),
            "failed inspection cannot delete refs"
        );
    }

    #[test]
    fn retained_points_survive_git_gc() {
        let (worktree, _store, checkpoint) = fixture();
        let before = checkpoint.capture().unwrap().unwrap();
        fs::write(worktree.path().join("tracked.txt"), "after\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        let point = RewindPoint {
            turn_id: 1,
            prompt_number: 1,
            prompt_preview: "change".into(),
            before_tree: Some(before.clone()),
            after_tree: Some(after.clone()),
            file_totals: None,
            files: checkpoint.diff(&before, &after).unwrap(),
        };
        checkpoint.retain_points(&[point]).unwrap();
        let output = git_command()
            .arg("--git-dir")
            .arg(&checkpoint.git_dir)
            .args(["gc", "--prune=now", "--quiet"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(!checkpoint.diff(&before, &after).unwrap().is_empty());
    }

    #[test]
    fn rejects_non_git_directory() {
        let worktree = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let result = WorkspaceCheckpoint::with_store(worktree.path(), store.path().join("git"));
        assert!(matches!(
            result,
            Err(WorkspaceCheckpointError::Unsupported(_))
        ));
    }

    #[test]
    fn code_rewind_is_on_by_default_and_off_when_turned_off() {
        let prev = std::env::var("ATOMCODE_CODE_REWIND").ok();
        std::env::remove_var("ATOMCODE_CODE_REWIND");
        assert!(
            crate::session::rewind::code_rewind_enabled(),
            "on by default"
        );
        for off in ["0", "false", "off", "no"] {
            std::env::set_var("ATOMCODE_CODE_REWIND", off);
            assert!(!crate::session::rewind::code_rewind_enabled(), "{off}");
        }
        std::env::set_var("ATOMCODE_CODE_REWIND", "1");
        assert!(crate::session::rewind::code_rewind_enabled());
        match prev {
            Some(v) => std::env::set_var("ATOMCODE_CODE_REWIND", v),
            None => std::env::remove_var("ATOMCODE_CODE_REWIND"),
        }
    }
}

#[cfg(test)]
mod alternates_tests {
    use super::*;

    fn run_git(dir: &Path, args: &[&str]) {
        let output = git_command()
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn initialize_writes_alternates_to_real_objects_dir() {
        let work_tmp = tempfile::tempdir().unwrap();
        let work = work_tmp.path();
        run_git(work, &["init", "--quiet"]);
        fs::write(work.join("a.txt"), b"hi").unwrap();
        run_git(work, &["add", "."]);
        let store_tmp = tempfile::tempdir().unwrap();
        let store = store_tmp.path().join("git");
        let cp = WorkspaceCheckpoint::with_store(work, &store).unwrap();
        let alt = store.join("objects/info/alternates");
        let contents = fs::read_to_string(&alt).unwrap();
        let real_objects = fs::canonicalize(work.join(".git/objects")).unwrap();
        // The writer spells the path the way git reads it — verbatim prefix stripped,
        // separators folded — so the expectation uses the same spelling. `canonicalize`
        // alone hands back a `\\?\…` path on Windows, which the file never contains.
        assert!(
            contents
                .trim()
                .ends_with(&git_alternate_path(&real_objects)),
            "alternates points at real objects: {contents}",
        );
        drop(cp);
    }

    #[test]
    fn git_alternate_path_strips_windows_verbatim_prefix() {
        // A \\?\ verbatim prefix (Windows canonicalize output) must be stripped
        // and backslashes normalized so git can read the alternates file.
        assert_eq!(
            git_alternate_path(Path::new(r"\\?\C:\repo\.git\objects")),
            "C:/repo/.git/objects"
        );
        // \\?\UNC\server\share\… → \\server\share\… (forward-slashed).
        assert_eq!(
            git_alternate_path(Path::new(r"\\?\UNC\server\share\repo\objects")),
            "//server/share/repo/objects"
        );
        // A plain POSIX path is unchanged (no prefix, no backslashes).
        assert_eq!(
            git_alternate_path(Path::new("/home/user/repo/.git/objects")),
            "/home/user/repo/.git/objects"
        );
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;
    #[test]
    fn excludes_common_build_and_dep_dirs() {
        assert!(is_excluded_dir("node_modules/react/index.js"));
        assert!(is_excluded_dir("crate/target/debug/foo"));
        assert!(is_excluded_dir(".venv/lib/x"));
        assert!(!is_excluded_dir("src/main.rs"));
        assert!(!is_excluded_dir("targeted/thing.rs")); // must match a full component, not substring
    }
}

#[cfg(test)]
mod bounded_capture_tests {
    use super::tests::git;
    use super::*;

    /// Build a minimal git worktree + separate store directory; return both as
    /// `PathBuf`s kept alive by the returned `TempDir`.
    fn temp_git_workspace() -> (PathBuf, PathBuf, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("worktree");
        let store = tmp.path().join("store").join("git");
        fs::create_dir_all(&work).unwrap();
        let git = |args: &[&str]| {
            let out = git_command()
                .arg("-C")
                .arg(&work)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "--quiet"]);
        fs::write(work.join("hello.txt"), "hello\n").unwrap();
        git(&["add", "hello.txt"]);
        git(&[
            "-c",
            "user.name=AtomCode",
            "-c",
            "user.email=atomcode@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "initial",
        ]);
        (work, store, tmp)
    }

    #[test]
    fn capture_skips_when_disk_below_floor() {
        let (work, store, _tmp) = temp_git_workspace();
        let cp = WorkspaceCheckpoint::with_store(&work, &store).unwrap();
        // An absurd floor forces the disk check to fail → Ok(None).
        assert!(
            cp.capture_bounded(u64::MAX, 0).unwrap().is_none(),
            "floor=u64::MAX forces skip"
        );
    }

    #[test]
    fn capture_writes_a_tree_when_within_limits() {
        let (work, store, _tmp) = temp_git_workspace();
        let cp = WorkspaceCheckpoint::with_store(&work, &store).unwrap();
        // floor=0 (always passes), budget=u64::MAX (never over) → Ok(Some(_)).
        let tree = cp.capture_bounded(0, u64::MAX).unwrap();
        assert!(tree.is_some(), "expected a tree id, got None");
    }

    /// Regression test for Finding 1: eager gc in retain_points must NOT prune
    /// the loose recovery tree written by prepare_restore.
    ///
    /// The dangerous path:
    ///   prepare_restore → capture_locked (loose recovery tree, no ref yet)
    ///   → retain_points(&retained) deletes later-turn refs → had_deletions=true
    ///   → gc --prune=now → recovery tree pruned (BUG: crash recovery broken)
    ///
    /// The fix: prepare_restore pins refs/atomcode/recovery/current; retain_points
    /// excludes refs/atomcode/recovery/* from its deletion sweep.
    #[test]
    fn recovery_tree_survives_retain_points_gc() {
        let (work, store, _tmp) = temp_git_workspace();
        let cp = WorkspaceCheckpoint::with_store(&work, &store).unwrap();

        // Capture state before any agent edits.
        let before = cp.capture_bounded(0, u64::MAX).unwrap().expect("before");

        // Simulate an agent edit.
        fs::write(work.join("hello.txt"), "after\n").unwrap();
        let after = cp.capture_bounded(0, u64::MAX).unwrap().expect("after");

        // Create two rewind points in the shadow store so retain_points has refs to delete.
        let point1 = RewindPoint {
            turn_id: 1,
            prompt_number: 1,
            prompt_preview: "turn 1".into(),
            before_tree: Some(before.clone()),
            after_tree: Some(after.clone()),
            file_totals: None,
            files: vec![],
        };
        let point2 = RewindPoint {
            turn_id: 2,
            prompt_number: 2,
            prompt_preview: "turn 2".into(),
            before_tree: Some(after.clone()),
            after_tree: Some(before.clone()),
            file_totals: None,
            files: vec![],
        };
        // Pin both points with refs so the objects are referenced.
        cp.retain_points(&[point1.clone(), point2.clone()]).unwrap();

        // prepare_restore captures a recovery tree and pins it at
        // refs/atomcode/recovery/current (the fix under test).
        let plan = cp.prepare_restore(&before, &after).unwrap();
        let recovery_tree = plan.recovery_tree.clone();

        // Now simulate begin_rewind calling retain_points(&retained) for the
        // earlier subset only — this DELETES point2's refs (had_deletions=true)
        // and triggers gc --prune=now.  Under the old bug the recovery tree
        // (loose, no ref) would be pruned here.
        cp.retain_points(&[point1.clone()]).unwrap();

        // Assert: the recovery tree is still reachable in the shadow store.
        let cat_file = git_command()
            .arg("--git-dir")
            .arg(&cp.git_dir)
            .args(["cat-file", "-e", &recovery_tree])
            .output()
            .expect("git cat-file");
        assert!(
            cat_file.status.success(),
            "recovery tree {recovery_tree} was pruned by retain_points gc — Finding 1 regression"
        );

        // Assert: compensate can still restore from the recovery tree.
        // The recovery_tree was captured while hello.txt = "after\n" (the
        // current state at the time prepare_restore ran), so compensating
        // from it must produce "after\n" (not "hello\n").
        let files = vec!["hello.txt".to_string()];
        cp.compensate(&recovery_tree, &files)
            .expect("compensate must succeed when recovery tree survives gc");
        assert_eq!(
            fs::read_to_string(work.join("hello.txt")).unwrap(),
            "after\n",
            "compensate restored wrong content"
        );

        // Cleanup: drop the recovery pin (mirrors commit/compensate_rewind).
        cp.unpin_recovery_ref().unwrap();
    }

    #[test]
    fn restore_disk_floor_guard_refuses_when_below_floor_and_passes_otherwise() {
        let (work, store, _tmp) = temp_git_workspace();
        let cp = WorkspaceCheckpoint::with_store(&work, &store).unwrap();
        // Below floor → InsufficientDisk, and the message is the safe-rewind text.
        let err = cp
            .ensure_restore_disk_floor_bounded(u64::MAX)
            .expect_err("an unsatisfiable floor must refuse the restore");
        assert!(matches!(err, WorkspaceCheckpointError::InsufficientDisk(_)));
        assert!(err.to_string().contains("insufficient free disk"));
        // A zero floor always passes (disk has ≥0 free).
        cp.ensure_restore_disk_floor_bounded(0)
            .expect("a zero floor must pass");
    }

    #[test]
    fn restore_refuses_when_disk_below_real_floor() {
        // End-to-end: with the real (2 GiB) guard active but a store on a disk
        // that reports less than the floor free, restore must abort with
        // InsufficientDisk before writing any recovery tree. We can't force the
        // real available_space, so this asserts the guard is wired: on a normal
        // CI disk (≥2 GiB free) restore does NOT spuriously refuse.
        let (work, store, _tmp) = temp_git_workspace();
        let cp = WorkspaceCheckpoint::with_store(&work, &store).unwrap();
        let before = cp.capture_bounded(0, u64::MAX).unwrap().expect("before");
        fs::write(work.join("hello.txt"), "after\n").unwrap();
        let after = cp.capture_bounded(0, u64::MAX).unwrap().expect("after");
        // Guard passes on a real disk → restore proceeds (no InsufficientDisk).
        let result = cp.restore(&before, &after);
        assert!(
            !matches!(result, Err(WorkspaceCheckpointError::InsufficientDisk(_))),
            "restore must not refuse on a disk with ample free space"
        );
    }

    #[test]
    fn purge_empties_the_store_refs() {
        let (work, store, _tmp) = temp_git_workspace();
        let cp = WorkspaceCheckpoint::with_store(&work, &store).unwrap();
        let tree = cp.capture_bounded(0, u64::MAX).unwrap().unwrap();
        let point = RewindPoint {
            turn_id: 1,
            prompt_number: 1,
            prompt_preview: "initial".into(),
            before_tree: Some(tree.clone()),
            after_tree: Some(tree.clone()),
            file_totals: None,
            files: vec![],
        };
        cp.retain_points(&[point]).unwrap();

        // Verify at least one ref exists before purge.
        let before = git_command()
            .arg("--git-dir")
            .arg(cp.git_dir_path())
            .args(["for-each-ref", "--format=%(refname)", "refs/atomcode/"])
            .output()
            .expect("git for-each-ref before purge");
        assert!(
            !before.stdout.is_empty(),
            "expected refs to exist before purge"
        );

        cp.purge().unwrap();

        // After purge, no refs/atomcode/ refs must remain.
        let after = git_command()
            .arg("--git-dir")
            .arg(cp.git_dir_path())
            .args(["for-each-ref", "--format=%(refname)", "refs/atomcode/"])
            .output()
            .expect("git for-each-ref after purge");
        assert!(
            after.stdout.is_empty(),
            "all rewind refs deleted after purge"
        );
    }

    /// A repository with one committed 1 MiB file no compression makes smaller.
    fn repository_with_a_large_file(dir: &Path) {
        git(dir, &["init", "--quiet"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("large.bin"), noise(1, 1024 * 1024)).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "--quiet", "-m", "one"]);
    }

    fn noise(mut state: u64, bytes: usize) -> Vec<u8> {
        std::iter::repeat_with(|| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) as u8
        })
        .take(bytes)
        .collect()
    }

    /// A pack a killed `gc` was writing is as large as the store. Counted, it put the
    /// store over its budget again, which started the next `gc`, which was killed: each
    /// turn left one more, until the disk was full.
    #[test]
    fn what_a_stopped_gc_left_behind_is_removed_before_the_store_is_measured() {
        let repo = tempfile::tempdir().unwrap();
        repository_with_a_large_file(repo.path());
        let store = tempfile::tempdir().unwrap();
        let checkpoint =
            WorkspaceCheckpoint::with_store_root(repo.path().to_path_buf(), store.path().join("s"))
                .unwrap();
        let objects = checkpoint.git_dir.join("objects");
        fs::create_dir_all(objects.join("ab")).unwrap();
        let left = [
            objects.join("pack/tmp_pack_x1"),
            objects.join("pack/.tmp-12-pack-34.pack"),
            objects.join("ab/tmp_obj_x2"),
            checkpoint.git_dir.join("gc.pid"),
        ];
        for path in &left {
            fs::write(path, vec![0; 2 * 1024 * 1024]).unwrap();
        }
        let tree = checkpoint.capture_bounded(0, 1024 * 1024).unwrap();
        assert!(tree.is_some(), "leftovers were counted as the store");
        for path in &left {
            assert!(!path.exists(), "{}", path.display());
        }
        assert_eq!(checkpoint.take_skip_notice(), None);
    }

    /// Full means full: the collection is not repeated every turn, and the person is
    /// told once. Dropping points makes room and captures go on.
    #[test]
    fn a_store_over_its_budget_stops_capturing_until_points_are_dropped() {
        let repo = tempfile::tempdir().unwrap();
        repository_with_a_large_file(repo.path());
        let store = tempfile::tempdir().unwrap();
        let checkpoint =
            WorkspaceCheckpoint::with_store_root(repo.path().to_path_buf(), store.path().join("s"))
                .unwrap();
        assert_eq!(checkpoint.capture_bounded(0, 1).unwrap(), None);
        assert_eq!(
            checkpoint.take_skip_notice(),
            Some(CaptureSkipped::StoreFull)
        );
        // Even with room enough now, it is not measured again.
        assert_eq!(checkpoint.capture_bounded(0, u64::MAX).unwrap(), None);
        assert_eq!(checkpoint.take_skip_notice(), None);
        checkpoint.purge().unwrap();
        assert!(checkpoint.capture_bounded(0, u64::MAX).unwrap().is_some());
    }

    /// Untracked data over the budget is not taken in: neither all of it, nor a part,
    /// which would show the rest as deleted. What Git already has costs nothing.
    #[test]
    fn a_snapshot_with_too_much_new_data_is_skipped_as_a_whole() {
        let repo = tempfile::tempdir().unwrap();
        repository_with_a_large_file(repo.path());
        let store = tempfile::tempdir().unwrap();
        let checkpoint =
            WorkspaceCheckpoint::with_store_root(repo.path().to_path_buf(), store.path().join("s"))
                .unwrap();
        let budget = 1024 * 1024;
        fs::create_dir(repo.path().join("data")).unwrap();
        for index in 0..4 {
            let path = repo.path().join(format!("data/{index}.bin"));
            fs::write(path, noise(index + 2, 400 * 1024)).unwrap();
        }
        let before = checkpoint.store_size_bytes();
        assert_eq!(checkpoint.capture_bounded(0, budget).unwrap(), None);
        assert_eq!(
            checkpoint.take_skip_notice(),
            Some(CaptureSkipped::TooMuchNew(4 * 400 * 1024))
        );
        assert!(checkpoint.store_size_bytes() < before + 100 * 1024);
        fs::write(repo.path().join(".gitignore"), "data/\n").unwrap();
        assert!(checkpoint.capture_bounded(0, budget).unwrap().is_some());

        // A change to a large tracked file is new content as well.
        fs::write(repo.path().join("large.bin"), noise(9, 1500 * 1024)).unwrap();
        assert_eq!(checkpoint.capture_bounded(0, budget).unwrap(), None);
        fs::write(repo.path().join("large.bin"), "small").unwrap();
        assert!(checkpoint.capture_bounded(0, budget).unwrap().is_some());
    }

    /// `.git` is a file in a linked worktree and in a submodule. Their tracked files
    /// were copied into the store of every session.
    #[test]
    fn a_worktree_whose_git_directory_is_elsewhere_shares_its_objects() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        fs::create_dir(&repo).unwrap();
        repository_with_a_large_file(&repo);
        let linked = root.path().join("linked");
        git(
            &repo,
            &["worktree", "add", "--quiet", linked.to_str().unwrap()],
        );
        let separate = root.path().join("separate");
        git(
            root.path(),
            &[
                "clone",
                "--quiet",
                "--separate-git-dir",
                root.path().join("elsewhere").to_str().unwrap(),
                repo.to_str().unwrap(),
                separate.to_str().unwrap(),
            ],
        );
        for (index, worktree) in [linked, separate].into_iter().enumerate() {
            assert!(worktree.join(".git").is_file());
            let checkpoint = WorkspaceCheckpoint::with_store_root(
                worktree.clone(),
                root.path().join(format!("store-{index}")),
            )
            .unwrap();
            let before = checkpoint.capture_bounded(0, 900 * 1024).unwrap().unwrap();
            assert!(
                checkpoint.store_size_bytes() < 512 * 1024,
                "{}: {} bytes",
                worktree.display(),
                checkpoint.store_size_bytes()
            );
            fs::write(worktree.join("large.bin"), "changed").unwrap();
            let after = checkpoint.capture_bounded(0, u64::MAX).unwrap().unwrap();
            let files = checkpoint.diff(&before, &after).unwrap();
            assert_eq!(files.len(), 1);
            let shown = checkpoint
                .run(["cat-file", "-s", &format!("{before}:large.bin")])
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&shown.stdout).trim(), "1048576");
        }
    }
}
