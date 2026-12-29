//! `SnapshotHook` — persists the working-set snapshot + session metadata every turn.
//!
//! Hangs off `turn_complete` (fires on EVERY terminal), so the resumable `<id>.snapshot`
//! and the `<id>.meta` are refreshed however the turn ended — NOT only on success. This
//! is the L1-hook realization of B3a: no driver round-trip (`AgentCommand::Snapshot`) is
//! needed for the per-turn save path, because `turn_complete` already hands us the live
//! `Conversation`, and `SessionSnapshot::from_conversation` is public.
//!
//! Per-turn wall-clock `duration_ms` (and the `errored` flag) live HERE in L1 — the
//! kernel is clock-free — feeding the `turn_stats` a resume uses to re-render dividers.

use atomcode_i18n::product::{t as pt, Msg as PMsg};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use atomcode_kernel::checkpoint::{CompactionCheckpoint, CompactionCheckpointError};
use atomcode_kernel::event::StopReason;
use atomcode_kernel::hook::{LifecycleHooks, TurnCtx};
use atomcode_kernel::message::{Conversation, Message, SessionSnapshot};
use futures::future::{BoxFuture, Shared};
use futures::FutureExt;
use tokio_util::sync::CancellationToken;

use super::rewind::{
    CaptureBudget, FileChangeSummary, MissingRewindPoint, RewindLedger, RewindPoint,
    RewindTransactionJournal, WorkspaceCapturePin, WorkspaceRestorePlan, LEDGER_VERSION,
    TRANSACTION_VERSION, TURN_CAPTURE_TIMEOUT,
};
use super::{
    now_ms, ModelUsageStat, PresentationFile, SessionLease, SessionManager, SessionMeta,
    SessionStoreError, TokenBreakdown, TurnStat, WorkspaceCheckpoint, WorkspaceCheckpointError,
    WorkspaceRestoreReceipt,
};

/// Per-turn accumulation (reset each turn): duration, round/tool counts, and the final
/// model request's token/context figures.
#[derive(Default)]
struct TurnAccum {
    started_ms: i64,
    round_count: u32,
    tool_calls: u32,
    total_tokens: u32,
    used_tokens: u32,
    ctx_window: u32,
    tokens: TokenBreakdown,
}

/// One-shot signal from the persistence hook to its owning runtime. A normal
/// I/O failure whose rollback completed stays best-effort; an uncertain commit
/// means the on-disk aggregate can no longer be trusted and must fail-close.
#[derive(Clone, Default)]
pub struct SnapshotPersistenceStatus {
    uncertain_commit: Arc<Mutex<Option<String>>>,
    cost_warning: Arc<Mutex<Option<String>>>,
    auxiliary_warning: Arc<Mutex<Option<String>>>,
}

impl SnapshotPersistenceStatus {
    #[doc(hidden)]
    pub fn report_uncertain_commit(&self, message: impl Into<String>) {
        *self
            .uncertain_commit
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(message.into());
    }

    pub fn take_uncertain_commit(&self) -> Option<String> {
        self.uncertain_commit
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    pub fn report_cost_warning(&self, message: impl Into<String>) {
        *self
            .cost_warning
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(message.into());
    }

    pub fn take_cost_warning(&self) -> Option<String> {
        self.cost_warning
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    pub fn report_auxiliary_warning(&self, message: impl Into<String>) {
        *self
            .auxiliary_warning
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(message.into());
    }

    pub fn take_auxiliary_warning(&self) -> Option<String> {
        self.auxiliary_warning
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }
}

/// Saves `<id>.snapshot` (the compacted working set) + updates `<id>.meta` each turn.
pub struct SnapshotHook {
    mgr: Arc<SessionManager>,
    /// Where the Code Rewind store goes (`<user tree>/rewind/…`).
    dirs: crate::ProductDirs,
    session_id: String,
    working_dir: String,
    workspace_prefix: Option<std::path::PathBuf>,
    lease: Option<SessionLease>,
    accum: Mutex<TurnAccum>,
    persistence_status: SnapshotPersistenceStatus,
    attribution: Mutex<Option<ModelAttribution>>,
    rewind: Mutex<RewindState>,
}

type PendingCapture = Arc<Shared<BoxFuture<'static, Result<Option<String>, String>>>>;

#[derive(Default)]
struct RewindState {
    // Hand off this capture once, independently of rewind retention/GC.
    observation: Option<(u64, super::events::TurnFiles)>,
    checkpoint: Option<Arc<WorkspaceCheckpoint>>,
    unavailable: Option<CodeRewindUnavailable>,
    transaction_unavailable: Option<String>,
    pending: Option<PendingRewindPoint>,
    /// Retain the same job through finalization so parallel terminal listeners
    /// can still publish the baseline after the pending point is consumed.
    capture_job: Option<PendingCapture>,
    capture_cancel: CancellationToken,
    // Kept through finalization, including cancellation of a checkpoint waiter.
    capture_pin: Option<Arc<super::rewind::WorkspaceCapturePin>>,
    points: Vec<RewindPoint>,
    missing_workspaces: std::collections::BTreeMap<u64, Vec<String>>,
    reported_missing: std::collections::BTreeSet<(u64, String)>,
}

impl RewindState {
    fn project_point(&self, point: &RewindPoint) -> RewindPoint {
        let mut point = point.clone();
        if self.missing_workspaces.contains_key(&point.turn_id) {
            point.before_tree = None;
            point.after_tree = None;
        }
        point
    }

    fn note_missing(&mut self, missing: Vec<MissingRewindPoint>) {
        self.missing_workspaces.clear();
        for point in missing {
            for object in &point.objects {
                if self
                    .reported_missing
                    .insert((point.turn_id, object.clone()))
                {
                    // Old unavailable checkpoints are diagnostic information.
                    // Keep them quarantined and reject an explicit code restore,
                    // without interrupting ordinary conversation or resume.
                    tracing::warn!(turn_id = point.turn_id, object = %object, "rewind snapshot root is missing");
                }
            }
            self.missing_workspaces.insert(point.turn_id, point.objects);
        }
    }
}

struct PendingRewindPoint {
    prompt_number: usize,
    prompt_preview: String,
    before_tree: Option<String>,
    head: Arc<std::sync::OnceLock<String>>,
    capture: Option<PendingCapture>,
}

/// Why the workspace half of a rewind is not on offer.
///
/// **A kind, not a sentence.** The two cases are different things to be told:
/// one is a switch the person can throw, the other is a failure with a cause.
/// They were both flattened into an English string here, which left every front
/// end with a sentence it could only pass through — so a Chinese screen said
/// "代码回不去：Code Rewind (workspace file restore) is off by default…". The
/// words belong to whoever is talking to the person; this layer says which case
/// it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeRewindUnavailable {
    /// Turned off with `ATOMCODE_CODE_REWIND=0` (it is on by default).
    NotEnabled,
    /// On, but the checkpoint could not be set up — with the cause,
    /// which is a fact about this machine and travels as text.
    SetupFailed(String),
}

impl std::fmt::Display for CodeRewindUnavailable {
    /// For the places inside this crate that need *a* reason string: a
    /// checkpoint error, a log line. A front end matches on the kind instead.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotEnabled => f.write_str(&pt(PMsg::CapCodeRewindWorkspaceFileRestoreTurned)),
            Self::SetupFailed(why) => write!(
                f,
                "{}",
                pt(PMsg::CapCodeRewindUnavailableSetupFailed {
                    error: &why.to_string()
                })
            ),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RewindTransactionReceipt {
    session_id: String,
    workspace: Option<WorkspaceRestoreReceipt>,
    previous_points: Vec<RewindPoint>,
    retained_points: Vec<RewindPoint>,
    target_snapshot: Option<SessionSnapshot>,
}

impl RewindTransactionReceipt {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn restored_files(&self) -> &[String] {
        self.workspace
            .as_ref()
            .map(|receipt| receipt.restored_files.as_slice())
            .unwrap_or_default()
    }

    /// Whether this rewind takes the conversation back too, or only the files.
    pub fn takes_back_conversation(&self) -> bool {
        self.target_snapshot.is_some()
    }
}

#[derive(Clone)]
struct ModelAttribution {
    provider_id: String,
    model_id: String,
}

impl SnapshotHook {
    pub fn take_turn_files(&self, turn: u64) -> super::events::TurnFiles {
        let mut state = self.rewind.lock().unwrap_or_else(|e| e.into_inner());
        state
            .observation
            .take()
            .filter(|(id, _)| *id == turn)
            .map_or(super::events::TurnFiles::Unavailable, |(_, files)| files)
    }

    pub fn new(
        mgr: Arc<SessionManager>,
        session_id: impl Into<String>,
        working_dir: impl Into<String>,
        dirs: &crate::ProductDirs,
    ) -> Self {
        Self::new_with_context(mgr, session_id, working_dir, dirs, None)
    }

    /// Reuse the preparation's Git probe without retaining another state owner.
    pub fn new_with_context(
        mgr: Arc<SessionManager>,
        session_id: impl Into<String>,
        working_dir: impl Into<String>,
        dirs: &crate::ProductDirs,
        context: Option<&super::SessionContextHook>,
    ) -> Self {
        let session_id = session_id.into();
        let working_dir = working_dir.into();
        // Code Rewind is on unless ATOMCODE_CODE_REWIND turns it off: we
        // construct the bounded workspace checkpoint
        // whose store lives under <user tree>/rewind/<bucket>/<session_id> —
        // NOT inside the worktree or on a hard-coded C: path.
        let (checkpoint, unavailable) = if crate::session::rewind::code_rewind_enabled() {
            let checkpoint = match context {
                Some(context) => context
                    .worktree_root_for(std::path::Path::new(&working_dir))
                    .map_err(|message| WorkspaceCheckpointError::Unsupported(message.into()))
                    .and_then(|root| {
                        WorkspaceCheckpoint::for_session_root(root, &session_id, dirs)
                    }),
                None => WorkspaceCheckpoint::for_session(
                    std::path::Path::new(&working_dir),
                    &session_id,
                    dirs,
                ),
            };
            match checkpoint {
                Ok(cp) => {
                    // Each session has its own store; bound them all as one opens.
                    super::rewind_retention::sweep_in_background(dirs.clone(), session_id.clone());
                    (Some(Arc::new(cp)), None)
                }
                Err(e) => (
                    None,
                    Some(CodeRewindUnavailable::SetupFailed(e.to_string())),
                ),
            }
        } else {
            (None, Some(CodeRewindUnavailable::NotEnabled))
        };
        let points = mgr
            .load_rewind_ledger(&session_id)
            .map(|ledger| ledger.points)
            .unwrap_or_default();
        let persistence_status = SnapshotPersistenceStatus::default();
        let mut rewind = RewindState {
            checkpoint,
            unavailable,
            points,
            ..RewindState::default()
        };
        if let Some(checkpoint) = rewind.checkpoint.as_ref() {
            match checkpoint.missing_points(&rewind.points) {
                Ok(missing) => rewind.note_missing(missing),
                Err(error) => {
                    tracing::warn!(%error, "could not inspect rewind snapshot roots on open")
                }
            }
        }
        Self {
            mgr,
            dirs: dirs.clone(),
            session_id,
            // Rewind operates on the full repository. UI file links are scoped
            // to the directory from which the session was opened.
            workspace_prefix: rewind.checkpoint.as_ref().and_then(|cp| {
                std::fs::canonicalize(&working_dir)
                    .ok()?
                    .strip_prefix(cp.worktree())
                    .ok()
                    .map(std::path::Path::to_owned)
            }),
            working_dir,
            lease: None,
            accum: Mutex::new(TurnAccum::default()),
            persistence_status,
            attribution: Mutex::new(None),
            rewind: Mutex::new(rewind),
        }
    }

    pub fn with_lease(mut self, lease: SessionLease) -> Self {
        self.lease = Some(lease);
        self.recover_pending_rewind();
        self
    }

    pub fn with_model_attribution(
        mut self,
        provider_id: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Self {
        self.attribution = Mutex::new(Some(ModelAttribution {
            provider_id: provider_id.into(),
            model_id: model_id.into(),
        }));
        self
    }

    /// Atomically replace the attribution used by subsequent turns. The coding
    /// runtime calls this only after a replacement agent has assembled
    /// successfully and the previous generation has stopped.
    pub fn set_model_attribution(
        &self,
        provider_id: impl Into<String>,
        model_id: impl Into<String>,
    ) {
        *self
            .attribution
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(ModelAttribution {
            provider_id: provider_id.into(),
            model_id: model_id.into(),
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TurnAccum> {
        self.accum.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn persistence_status(&self) -> SnapshotPersistenceStatus {
        self.persistence_status.clone()
    }

    pub fn rewind_points(&self) -> Vec<RewindPoint> {
        let rewind = self
            .rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rewind
            .points
            .iter()
            .map(|point| rewind.project_point(point))
            .collect()
    }

    /// What this session has changed in the workspace, so far.
    ///
    /// From the tree as it stood before the session's first prompt to the tree
    /// as it stands now — not turn by turn. "What did it do to my code" is a
    /// question about the whole session; the per-turn view is what rewind
    /// points are for.
    ///
    /// `Err` is why it cannot be answered (no workspace checkpointing, or git
    /// refused); `Ok(empty)` is a session that has changed nothing, which is a
    /// different thing and must read differently on screen.
    ///
    /// Git reads the whole work tree for this: not a call to make where something
    /// else is waiting.
    pub fn changes(&self) -> Result<Vec<FileChangeSummary>, String> {
        let (checkpoint, first) = self.diff_ends()?;
        let (_pin, now) = Self::tree_now(&checkpoint)?;
        checkpoint.diff(&first, &now).map_err(|e| e.to_string())
    }

    /// The unified diff of one changed file, over the same two ends.
    pub fn file_diff(&self, path: &str) -> Result<String, String> {
        let (checkpoint, first) = self.diff_ends()?;
        let (_pin, now) = Self::tree_now(&checkpoint)?;
        checkpoint
            .diff_text(&first, &now, path)
            .map_err(|e| e.to_string())
    }

    /// The work tree as it stands, kept for as long as the pin is. It gets the time a
    /// turn's own capture gets, so that a git that hangs ends as an answer.
    fn tree_now(
        checkpoint: &Arc<WorkspaceCheckpoint>,
    ) -> Result<(Arc<WorkspaceCapturePin>, String), String> {
        let pin = checkpoint.capture_pin();
        let nobody_stops_it = CancellationToken::new();
        let budget = CaptureBudget::new(&nobody_stops_it, TURN_CAPTURE_TIMEOUT);
        let now = pin
            .capture_with_budget(Some(&budget))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                atomcode_config::i18n::t(atomcode_config::i18n::Msg::SnapshotUnavailableNow)
                    .into_owned()
            })?;
        Ok((pin, now))
    }

    /// Join the owned capture without consuming its handle. A canceled waiter
    /// leaves it available to the tool barrier or turn completion.
    pub async fn wait_for_checkpoint(&self) -> Option<String> {
        let capture = {
            let rewind = self
                .rewind
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match rewind.pending.as_ref() {
                Some(pending) => match &pending.capture {
                    Some(capture) => capture.clone(),
                    None => return pending.before_tree.clone(),
                },
                None => rewind.capture_job.clone()?,
            }
        };
        let result = (*capture).clone().await;
        let captured = result.clone().ok().flatten();
        let mut rewind = self
            .rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(pending) = rewind.pending.as_mut() else {
            return captured;
        };
        // A late result must never populate another turn's pending point.
        if !pending
            .capture
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &capture))
        {
            return (pending.capture.is_none() && pending.before_tree == captured)
                .then_some(captured)
                .flatten();
        }
        pending.capture = None;
        pending.before_tree = result.ok().flatten();
        let before_tree = pending.before_tree.clone();
        drop(rewind);
        // Code rewind is optional. Its capture job logs failures; do not turn
        // an unavailable baseline into a conversation persistence warning.
        before_tree
    }

    /// The checkpoint and the tree this session started from.
    fn diff_ends(&self) -> Result<(Arc<WorkspaceCheckpoint>, String), String> {
        let state = self
            .rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(reason) = &state.unavailable {
            return Err(reason.to_string());
        }
        let checkpoint = state.checkpoint.clone().ok_or_else(|| {
            atomcode_config::i18n::t(atomcode_config::i18n::Msg::SnapshotNone).into_owned()
        })?;
        // The oldest point that has one: the earliest state this session ever
        // saw. A point with no tree is a conversation-only one and says nothing
        // about files.
        if let Some(first) = state
            .points
            .iter()
            .find(|point| point.before_tree.is_some())
        {
            if state.missing_workspaces.contains_key(&first.turn_id) {
                return Err(pt(PMsg::CapWorkspaceBaselineTurnMissing {
                    turn_id: &first.turn_id.to_string(),
                })
                .into_owned());
            }
        }
        let first = state
            .points
            .iter()
            .find_map(|point| point.before_tree.clone())
            .or_else(|| state.pending.as_ref().and_then(|p| p.before_tree.clone()))
            .ok_or_else(|| {
                atomcode_config::i18n::t(atomcode_config::i18n::Msg::SnapshotUntouched).into_owned()
            })?;
        Ok((checkpoint, first))
    }

    pub fn code_rewind_unavailable(&self) -> Option<CodeRewindUnavailable> {
        self.rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .unavailable
            .clone()
    }

    /// A failed durable-transaction recovery disables every Rewind scope, not
    /// merely code restoration. Continuing could overwrite the journal needed
    /// to recover the conversation/worktree pair.
    pub fn rewind_transaction_unavailable(&self) -> Option<String> {
        self.rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .transaction_unavailable
            .clone()
    }

    pub fn restore_workspace(
        &self,
        point: &RewindPoint,
    ) -> Result<WorkspaceRestoreReceipt, WorkspaceCheckpointError> {
        let rewind = self
            .rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if rewind.missing_workspaces.contains_key(&point.turn_id) {
            return Err(WorkspaceCheckpointError::Unsupported(
                pt(PMsg::CapCodeRewindTurnUnavailableWorkspaceSnapshot {
                    turn_id: &point.turn_id.to_string(),
                })
                .into_owned(),
            ));
        }
        let checkpoint = rewind.checkpoint.as_ref().ok_or_else(|| {
            WorkspaceCheckpointError::Unsupported(
                rewind
                    .unavailable
                    .as_ref()
                    .map(CodeRewindUnavailable::to_string)
                    .unwrap_or_else(|| pt(PMsg::CapCodeRewindUnavailable).into()),
            )
        })?;
        let before_tree = point.before_tree.as_deref().ok_or_else(|| {
            WorkspaceCheckpointError::Unsupported(pt(PMsg::CapRewindPointNoCodeSnapshot).into())
        })?;
        let expected_current = latest_tree(&rewind.points).ok_or_else(|| {
            WorkspaceCheckpointError::Unsupported(pt(PMsg::CapRewindPointNoCodeSnapshot).into())
        })?;
        checkpoint.restore(before_tree, expected_current)
    }

    pub fn compensate_workspace(
        &self,
        receipt: &WorkspaceRestoreReceipt,
    ) -> Result<(), WorkspaceCheckpointError> {
        let rewind = self
            .rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let checkpoint = rewind.checkpoint.as_ref().ok_or_else(|| {
            WorkspaceCheckpointError::Unsupported(pt(PMsg::CapCodeRewindUnavailable).into())
        })?;
        checkpoint.compensate(&receipt.recovery_tree, &receipt.restored_files)
    }

    /// Start a durable Rewind transaction. Recovery state is persisted before
    /// either the worktree or point ledger is changed.
    ///
    /// Restoring code also takes back what was changed by hand between the turns. Those
    /// files are the answer, and nothing changes, unless `agreed` is the `seen` of the very
    /// list that would be the answer now ([`WorkspaceCheckpointError::OtherEdits`]).
    /// `revision` is the conversation revision validated by the owner of this transaction.
    pub fn begin_rewind(
        &self,
        point: &RewindPoint,
        revision: u64,
        restore_code: bool,
        agreed: Option<&str>,
        target_snapshot: Option<SessionSnapshot>,
    ) -> Result<RewindTransactionReceipt, WorkspaceCheckpointError> {
        let mut rewind = self
            .rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(reason) = rewind.transaction_unavailable.as_ref() {
            return Err(WorkspaceCheckpointError::Persistence(reason.clone()));
        }
        if !restore_code && agreed.is_some() {
            return Err(WorkspaceCheckpointError::RewindConfirmationExpired);
        }
        let previous = rewind.points.clone();
        if !previous
            .iter()
            .any(|candidate| candidate == point || rewind.project_point(candidate) == *point)
        {
            return Err(WorkspaceCheckpointError::Persistence(
                pt(PMsg::CapRewindPointNoLongerAvailable {
                    turn_id: &point.turn_id.to_string(),
                })
                .into_owned(),
            ));
        }
        let workspace_plan = if restore_code {
            if rewind.missing_workspaces.contains_key(&point.turn_id) {
                return Err(WorkspaceCheckpointError::Unsupported(
                    pt(PMsg::CapCodeRewindTurnUnavailableWorkspaceSnapshot {
                        turn_id: &point.turn_id.to_string(),
                    })
                    .into_owned(),
                ));
            }

            let checkpoint = rewind.checkpoint.as_ref().ok_or_else(|| {
                WorkspaceCheckpointError::Unsupported(
                    rewind
                        .unavailable
                        .as_ref()
                        .map(CodeRewindUnavailable::to_string)
                        .unwrap_or_else(|| pt(PMsg::CapCodeRewindUnavailable).into()),
                )
            })?;
            let before_tree = point.before_tree.as_deref().ok_or_else(|| {
                WorkspaceCheckpointError::Unsupported(pt(PMsg::CapRewindPointNoCodeSnapshot).into())
            })?;
            let expected_current = latest_tree(&previous).ok_or_else(|| {
                WorkspaceCheckpointError::Unsupported(pt(PMsg::CapRewindPointNoCodeSnapshot).into())
            })?;
            let plan = checkpoint.prepare_restore(before_tree, expected_current)?;
            // As projected: a turn whose snapshots are gone cannot be compared.
            let turns: Vec<_> = previous
                .iter()
                .filter(|other| other.turn_id >= point.turn_id)
                .map(|other| rewind.project_point(other))
                .collect();
            let allowed = checkpoint
                .changed_outside_turns(before_tree, expected_current, &turns, &plan.files)
                .and_then(|files| {
                    // Only an initial request can proceed without a question. A reply
                    // to a question that has disappeared must not start a new operation.
                    if files.is_empty() {
                        return if agreed.is_none() {
                            Ok(())
                        } else {
                            Err(WorkspaceCheckpointError::RewindConfirmationExpired)
                        };
                    }
                    let seen = RewindPreview {
                        session: &self.session_id,
                        revision,
                        turn: point.turn_id,
                        latest_turn: previous.last().expect("validated rewind point").turn_id,
                        conversation: target_snapshot.is_some(),
                        target: before_tree,
                        current: expected_current,
                    }
                    .identifier(&files);
                    if agreed == Some(seen.as_str()) {
                        return Ok(());
                    }
                    Err(WorkspaceCheckpointError::OtherEdits { files, seen })
                });
            if let Err(refused) = allowed {
                let _ = checkpoint.unpin_recovery_ref();
                return Err(refused);
            }
            Some(plan)
        } else {
            None
        };
        let retained = previous
            .iter()
            .filter(|candidate| candidate.turn_id < point.turn_id)
            .cloned()
            .collect::<Vec<_>>();
        let journal = RewindTransactionJournal {
            version: TRANSACTION_VERSION,
            previous_points: previous.clone(),
            retained_points: retained.clone(),
            recovery_tree: workspace_plan
                .as_ref()
                .map(|plan| plan.recovery_tree.clone()),
            restored_files: workspace_plan
                .as_ref()
                .map(|plan| plan.files.clone())
                .unwrap_or_default(),
            target_snapshot: target_snapshot.clone(),
            committed: false,
        };
        self.save_rewind_transaction(&journal)?;
        let workspace = match self.apply_workspace_plan(&rewind, workspace_plan.as_ref()) {
            Ok(receipt) => receipt,
            Err(error) => {
                if let Err(clear) = self.clear_rewind_transaction() {
                    return Err(WorkspaceCheckpointError::Compensation {
                        operation: error.to_string(),
                        compensation: pt(PMsg::CapNotClearRecoveryJournal {
                            clear: &clear.to_string(),
                        })
                        .into_owned(),
                    });
                }
                // prepare_restore pinned refs/atomcode/recovery/current; unpin it
                // best-effort so the ref does not strand a dead object on disk.
                if let Some(cp) = rewind.checkpoint.as_ref() {
                    let _ = cp.unpin_recovery_ref();
                }
                return Err(error);
            }
        };
        if let Err(error) = self.replace_rewind_points_locked(&mut rewind, retained) {
            let compensation = workspace
                .as_ref()
                .map(|receipt| {
                    rewind
                        .checkpoint
                        .as_ref()
                        .ok_or_else(|| {
                            WorkspaceCheckpointError::Unsupported(
                                pt(PMsg::CapCodeRewindCompensationLostCheckpoint).into(),
                            )
                        })?
                        .compensate(&receipt.recovery_tree, &receipt.restored_files)
                })
                .transpose();
            if let Err(compensation) = compensation {
                // Unpin best-effort before returning the double-failure error.
                if let Some(cp) = rewind.checkpoint.as_ref() {
                    let _ = cp.unpin_recovery_ref();
                }
                return Err(WorkspaceCheckpointError::Compensation {
                    operation: error.to_string(),
                    compensation: compensation.to_string(),
                });
            }
            if let Err(clear) = self.clear_rewind_transaction() {
                // Unpin best-effort before returning the clear-failure error.
                if let Some(cp) = rewind.checkpoint.as_ref() {
                    let _ = cp.unpin_recovery_ref();
                }
                return Err(WorkspaceCheckpointError::Compensation {
                    operation: error.to_string(),
                    compensation: pt(PMsg::CapNotClearRecoveryJournal {
                        clear: &clear.to_string(),
                    })
                    .into_owned(),
                });
            }
            // Unpin best-effort: transaction is being unwound cleanly.
            if let Some(cp) = rewind.checkpoint.as_ref() {
                let _ = cp.unpin_recovery_ref();
            }
            return Err(error);
        }
        Ok(RewindTransactionReceipt {
            session_id: self.session_id.clone(),
            workspace,
            previous_points: previous,
            retained_points: journal.retained_points,
            target_snapshot,
        })
    }

    pub fn commit_rewind(
        &self,
        receipt: RewindTransactionReceipt,
    ) -> Result<(), WorkspaceCheckpointError> {
        self.validate_rewind_receipt(&receipt)?;
        let journal = RewindTransactionJournal {
            version: TRANSACTION_VERSION,
            previous_points: receipt.previous_points,
            retained_points: receipt.retained_points,
            recovery_tree: receipt
                .workspace
                .as_ref()
                .map(|workspace| workspace.recovery_tree.clone()),
            restored_files: receipt
                .workspace
                .as_ref()
                .map(|workspace| workspace.restored_files.clone())
                .unwrap_or_default(),
            target_snapshot: receipt.target_snapshot,
            committed: true,
        };
        self.save_rewind_transaction(&journal)?;
        // Drop the temporary recovery ref that prepare_restore pinned: the
        // transaction is committed so gc can reclaim the object if needed.
        {
            let mut rewind = self
                .rewind
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(checkpoint) = rewind.checkpoint.as_ref() {
                let _ = checkpoint.unpin_recovery_ref();
            }
            self.collect_rewind_references(&mut rewind);
        }
        self.clear_rewind_transaction()
    }

    pub fn compensate_rewind(
        &self,
        receipt: RewindTransactionReceipt,
    ) -> Result<(), WorkspaceCheckpointError> {
        self.validate_rewind_receipt(&receipt)?;
        let mut rewind = self
            .rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.replace_rewind_points_locked(&mut rewind, receipt.previous_points)?;
        if let Some(workspace) = receipt.workspace.as_ref() {
            let checkpoint = rewind.checkpoint.as_ref().ok_or_else(|| {
                WorkspaceCheckpointError::Unsupported(
                    pt(PMsg::CapRewindCompensationLostWorkspaceCheckpoint).into(),
                )
            })?;
            checkpoint.compensate(&workspace.recovery_tree, &workspace.restored_files)?;
            // Drop the temporary recovery ref: workspace is restored so the object
            // is no longer needed for crash recovery.
            let _ = checkpoint.unpin_recovery_ref();
        }
        self.clear_rewind_transaction()
    }

    /// Resolve an abandoned handle-side transaction from durable state. If the
    /// canonical conversation already equals the target, the operation crossed
    /// its commit point and must be finalized; otherwise restore its preimage.
    pub fn recover_rewind(
        &self,
        receipt: RewindTransactionReceipt,
    ) -> Result<(), WorkspaceCheckpointError> {
        self.validate_rewind_receipt(&receipt)?;
        let conversation_committed = receipt.target_snapshot.as_ref().is_some_and(|target| {
            self.mgr
                .load_snapshot(&self.session_id)
                .is_ok_and(|snapshot| snapshot == *target)
        });
        if conversation_committed {
            self.commit_rewind(receipt)
        } else {
            self.compensate_rewind(receipt)
        }
    }

    fn validate_rewind_receipt(
        &self,
        receipt: &RewindTransactionReceipt,
    ) -> Result<(), WorkspaceCheckpointError> {
        if receipt.session_id == self.session_id {
            Ok(())
        } else {
            Err(WorkspaceCheckpointError::Persistence(
                pt(PMsg::CapRewindReceiptBelongsSessionNot {
                    session_id: &receipt.session_id.to_string(),
                    session_id2: &self.session_id.to_string(),
                })
                .into_owned(),
            ))
        }
    }

    /// Preserve both sides until the ledger is durable. Deleting old refs can
    /// trigger eager GC, which must never destroy the rollback ledger's objects.
    fn transition_points(previous: &[RewindPoint], next: &[RewindPoint]) -> Vec<RewindPoint> {
        previous
            .iter()
            .chain(next)
            .map(|point| (point.turn_id, point.clone()))
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_values()
            .collect()
    }

    fn collect_rewind_references(&self, rewind: &mut RewindState) {
        if let Some(checkpoint) = rewind.checkpoint.as_ref() {
            match checkpoint.retain_points_report(&rewind.points) {
                Ok(missing) => rewind.note_missing(missing),
                // The ledger already committed. Keeping extra references is safe;
                // do not report a failed rewind or roll back a successful commit.
                Err(error) => {
                    tracing::warn!(%error, "rewind ledger committed but reference cleanup failed")
                }
            }
        }
    }

    // A refused size check has not written anything. Retry only that case;
    // the caller restores both old points and pins on any persistence failure.
    fn save_completed_ledger(&self, ledger: &mut RewindLedger) -> super::SessionResult<()> {
        let save = |ledger: &RewindLedger| match &self.lease {
            Some(lease) => self.mgr.save_rewind_ledger_with_lease(lease, ledger),
            None => self.mgr.save_rewind_ledger(&self.session_id, ledger),
        };
        match save(ledger) {
            Err(SessionStoreError::TooLarge {
                kind: "rewind ledger",
                limit,
                ..
            }) => {
                ledger
                    .fit_file_details(limit)
                    .map_err(|error| SessionStoreError::Corrupt {
                        kind: "rewind ledger",
                        message: error.to_string(),
                    })?;
                save(ledger)
            }
            result => result,
        }
    }

    fn replace_rewind_points_locked(
        &self,
        rewind: &mut RewindState,
        points: Vec<RewindPoint>,
    ) -> Result<(), WorkspaceCheckpointError> {
        let previous = rewind.points.clone();
        if let Some(checkpoint) = rewind.checkpoint.as_ref() {
            let protected = Self::transition_points(&previous, &points);
            let missing = checkpoint.retain_points_report(&protected)?;
            rewind.note_missing(missing);
        }
        let ledger = RewindLedger {
            version: LEDGER_VERSION,
            points: points.clone(),
        };
        let saved = match &self.lease {
            Some(lease) => self.mgr.save_rewind_ledger_with_lease(lease, &ledger),
            None => self.mgr.save_rewind_ledger(&self.session_id, &ledger),
        };
        if let Err(error) = saved {
            if let Some(checkpoint) = rewind.checkpoint.as_ref() {
                match checkpoint.retain_points_report(&previous) {
                    Ok(missing) => rewind.note_missing(missing),
                    Err(compensation) => {
                        return Err(WorkspaceCheckpointError::Compensation {
                            operation: error.to_string(),
                            compensation: compensation.to_string(),
                        })
                    }
                }
            }
            return Err(WorkspaceCheckpointError::Persistence(error.to_string()));
        }
        rewind.points = points;
        // A rewind may still be awaiting conversation commit/rebuild. Keep its
        // preimage pinned until commit_rewind or the next completed turn.
        Ok(())
    }

    fn apply_workspace_plan(
        &self,
        rewind: &RewindState,
        plan: Option<&WorkspaceRestorePlan>,
    ) -> Result<Option<WorkspaceRestoreReceipt>, WorkspaceCheckpointError> {
        let Some(plan) = plan else {
            return Ok(None);
        };
        let checkpoint = rewind.checkpoint.as_ref().ok_or_else(|| {
            WorkspaceCheckpointError::Unsupported(
                pt(PMsg::CapCodeRewindLostWorkspaceCheckpoint).into(),
            )
        })?;
        checkpoint.apply_prepared_restore(plan).map(Some)
    }

    fn save_rewind_transaction(
        &self,
        journal: &RewindTransactionJournal,
    ) -> Result<(), WorkspaceCheckpointError> {
        let lease = self.lease.as_ref().ok_or_else(|| {
            WorkspaceCheckpointError::Persistence(
                "rewind transaction requires an active session lease".into(),
            )
        })?;
        self.mgr
            .save_rewind_transaction_with_lease(lease, journal)
            .map_err(|error| WorkspaceCheckpointError::Persistence(error.to_string()))
    }

    fn clear_rewind_transaction(&self) -> Result<(), WorkspaceCheckpointError> {
        let lease = self.lease.as_ref().ok_or_else(|| {
            WorkspaceCheckpointError::Persistence(
                "rewind transaction requires an active session lease".into(),
            )
        })?;
        self.mgr
            .clear_rewind_transaction_with_lease(lease)
            .map_err(|error| WorkspaceCheckpointError::Persistence(error.to_string()))
    }

    fn recover_pending_rewind(&self) {
        let journal = match self.mgr.load_rewind_transaction(&self.session_id) {
            Ok(Some(journal)) => journal,
            Ok(None) => return,
            Err(error) => {
                self.mark_rewind_unavailable(
                    pt(PMsg::CapPendingRewindTransactionUnreadable {
                        error: &error.to_string(),
                    })
                    .into_owned(),
                );
                return;
            }
        };
        let result = (|| {
            let mut rewind = self
                .rewind
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let conversation_committed = journal.target_snapshot.as_ref().is_some_and(|target| {
                self.mgr
                    .load_snapshot(&self.session_id)
                    .is_ok_and(|snapshot| snapshot == *target)
            });
            if journal.committed || conversation_committed {
                self.replace_rewind_points_locked(&mut rewind, journal.retained_points)?;
                // Transaction was committed — drop the recovery pin so gc can
                // reclaim the object.
                if let Some(checkpoint) = rewind.checkpoint.as_ref() {
                    let _ = checkpoint.unpin_recovery_ref();
                }
            } else {
                self.replace_rewind_points_locked(&mut rewind, journal.previous_points)?;
                if let Some(tree) = journal.recovery_tree.as_deref() {
                    // Code Rewind is opt-in (default off), but an interrupted
                    // prior transaction may have already changed files. Open its
                    // existing store only long enough to compensate; never retain
                    // it for future turn capture.
                    if let Some(checkpoint) = rewind.checkpoint.as_ref() {
                        checkpoint.compensate(tree, &journal.restored_files)?;
                        let _ = checkpoint.unpin_recovery_ref();
                    } else {
                        let checkpoint = WorkspaceCheckpoint::for_session_recovery(
                            std::path::Path::new(&self.working_dir),
                            &self.session_id,
                            &self.dirs,
                        )?;
                        checkpoint.compensate(tree, &journal.restored_files)?;
                        let _ = checkpoint.unpin_recovery_ref();
                    }
                }
            }
            self.clear_rewind_transaction()
        })();
        if let Err(error) = result {
            self.mark_rewind_unavailable(
                pt(PMsg::CapPendingRewindRecoveryFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            );
        }
    }

    fn mark_rewind_unavailable(&self, reason: String) {
        self.rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .transaction_unavailable = Some(reason);
    }

    fn record_persistence_error(&self, error: &SessionStoreError) {
        if error.is_uncertain_commit() {
            self.persistence_status
                .report_uncertain_commit(error.to_string());
        }
    }

    /// Surface a RECOVERABLE persistence failure (the last committed state is
    /// intact but THIS turn was not saved). Unlike an uncertain commit — which
    /// fail-stops loudly — a recoverable failure keeps the runtime running, so
    /// without this the unsaved turn would be lost silently on the next
    /// restart/resume. The wording stays cause-agnostic: `{error}` already
    /// carries the specifics (e.g. "磁盘空间不足"/no space, permission denied).
    fn warn_turn_not_persisted(&self, error: &SessionStoreError) {
        self.persistence_status.report_auxiliary_warning(
            pt(PMsg::CapTurnSavedLastSavedStateIntact {
                error: &error.to_string(),
            })
            .into_owned(),
        );
    }

    fn compaction_error(&self, error: SessionStoreError) -> CompactionCheckpointError {
        self.record_persistence_error(&error);
        CompactionCheckpointError::new(error.to_string())
    }
}

/// The intended operation as well as the workspace state. A chat-only turn can
/// advance the conversation without changing either Git tree.
struct RewindPreview<'a> {
    session: &'a str,
    revision: u64,
    turn: u64,
    latest_turn: u64,
    conversation: bool,
    target: &'a str,
    current: &'a str,
}

impl RewindPreview<'_> {
    fn identifier(&self, files: &[String]) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(self.revision.to_le_bytes());
        hash.update(self.turn.to_le_bytes());
        hash.update(self.latest_turn.to_le_bytes());
        hash.update([u8::from(self.conversation)]);
        for part in [self.session, self.target, self.current]
            .into_iter()
            .chain(files.iter().map(String::as_str))
        {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part);
        }
        format!("{:x}", hash.finalize())
    }
}

/// The newest state of the files on record. A turn that was stopped, or whose capture was
/// skipped, has none; the files the turns before it changed are still to be restored.
fn latest_tree(points: &[RewindPoint]) -> Option<&str> {
    points
        .iter()
        .rev()
        .find_map(|point| point.after_tree.as_deref())
}

fn reindex_compacted_sidecars(
    before: &SessionSnapshot,
    after: &SessionSnapshot,
    meta: &mut SessionMeta,
    presentation: &mut PresentationFile,
) {
    if before.messages.len() != after.messages.len() {
        let prefix = before
            .messages
            .iter()
            .zip(&after.messages)
            .take_while(|(left, right)| left == right)
            .count();
        let suffix = before.messages[prefix..]
            .iter()
            .rev()
            .zip(after.messages[prefix..].iter().rev())
            .take_while(|(left, right)| left == right)
            .count();
        let old_end = before.messages.len().saturating_sub(suffix);
        let new_end = after.messages.len().saturating_sub(suffix);
        let _ = meta.archive_turn_stats_where(|stat| {
            stat.position_valid && stat.after_message > prefix && stat.after_message < old_end
        });
        for stat in &mut meta.turn_stats {
            if !stat.position_valid {
                continue;
            }
            if stat.after_message >= old_end {
                stat.after_message = new_end + stat.after_message.saturating_sub(old_end);
            }
        }
    }
    let surviving_turn_ids: std::collections::BTreeSet<_> = meta
        .turn_stats
        .iter()
        .filter_map(|stat| (stat.position_valid && stat.turn_id != 0).then_some(stat.turn_id))
        .collect();
    presentation.retain_turns(&surviving_turn_ids);
    meta.message_count = u32::try_from(after.messages.len()).unwrap_or(u32::MAX);
    meta.turn_count = u32::try_from(meta.turn_stats.len()).unwrap_or(u32::MAX);
    meta.updated_at = now_ms();
}

impl SnapshotHook {
    /// How many of `messages` the session keeps, which is what its index
    /// counts: a log does not hold the system prompt, a snapshot does.
    fn stored_count(&self, messages: &[Message]) -> u32 {
        let events = self
            .lease
            .as_ref()
            .is_some_and(|lease| self.mgr.is_event_session(lease.id()));
        let count = if events {
            super::events::without_system_prompt(messages).len()
        } else {
            messages.len()
        };
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    fn save_compaction(&self, snapshot: &SessionSnapshot) -> Result<(), SessionStoreError> {
        if let Some(lease) = &self.lease {
            return self.mgr.commit_native_runtime_mutation(
                lease,
                snapshot,
                |current_snapshot, meta, presentation| {
                    reindex_compacted_sidecars(current_snapshot, snapshot, meta, presentation);
                    meta.message_count = self.stored_count(&snapshot.messages);
                    Ok(())
                },
            );
        }
        self.mgr.save_snapshot(&self.session_id, snapshot)
    }

    /// Save a compaction the way [`CompactionCheckpoint::save`] does, for a
    /// caller that has nobody to hand the error to: an uncertain commit
    /// fail-stops as always, and a recoverable failure becomes a warning the
    /// driver shows at the turn's end instead of a line on stderr.
    pub fn save_compaction_or_warn(&self, snapshot: &SessionSnapshot) {
        if let Err(error) = self.save_compaction(snapshot) {
            self.record_persistence_error(&error);
            if !error.is_uncertain_commit() {
                self.persistence_status.report_auxiliary_warning(
                    pt(PMsg::CapCompactionSavedLastSavedStateIntact {
                        error: &error.to_string(),
                    })
                    .into_owned(),
                );
            }
        }
    }
}

impl CompactionCheckpoint for SnapshotHook {
    fn save(&self, snapshot: &SessionSnapshot) -> Result<(), CompactionCheckpointError> {
        let leased = self.lease.is_some();
        self.save_compaction(snapshot).map_err(|error| {
            if leased {
                self.compaction_error(error)
            } else {
                CompactionCheckpointError::new(error.to_string())
            }
        })
    }
}

#[async_trait]
impl LifecycleHooks for SnapshotHook {
    fn checkpoint_taken(&self) -> Option<String> {
        self.rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending
            .as_ref()
            .and_then(|pending| pending.before_tree.clone())
    }

    /// Mark the turn's wall-clock start (for `duration_ms`) and reset per-turn counters.
    async fn user_prompt_submit(&self, _text: &mut String) -> Result<(), String> {
        let mut a = self.lock();
        *a = TurnAccum {
            started_ms: now_ms(),
            ..Default::default()
        };
        Ok(())
    }

    /// Save the accepted user prompt after it has entered the conversation.
    ///
    /// Model responses are intentionally excluded: this hook runs before
    /// requested tools execute, so persisting them could restore dangling tool
    /// calls without their results.
    async fn turn_start(&self, convo: &mut Conversation) {
        self.turn_start_with_cancel(convo, &CancellationToken::new())
            .await;
    }

    async fn turn_start_with_cancel(&self, convo: &mut Conversation, cancel: &CancellationToken) {
        // Drain any prior job before replacing its pending point.
        self.wait_for_checkpoint().await;
        let prompt_number = convo
            .messages
            .iter()
            .filter(|message| {
                message.role == atomcode_kernel::message::Role::User && !message.synthetic
            })
            .count();
        let prompt_preview = convo
            .messages
            .iter()
            .rev()
            .find(|message| {
                message.role == atomcode_kernel::message::Role::User && !message.synthetic
            })
            .map(|message| message.text.chars().take(120).collect())
            .unwrap_or_default();
        let (checkpoint, previous_pin) = {
            let mut rewind = self
                .rewind
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            (rewind.checkpoint.clone(), rewind.capture_pin.take())
        };
        let capture_pin = checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.capture_pin());
        let head = Arc::new(std::sync::OnceLock::new());
        let capture = capture_pin.clone().map(|pin| {
            let head = head.clone();
            let repo = checkpoint.clone();
            let cancel = cancel.clone();
            let span = tracing::Span::current();
            let job = tokio::task::spawn_blocking(move || {
                // Release the previous pin before the new capture takes the
                // same store lock, without blocking the async runtime.
                drop(previous_pin);
                let started = std::time::Instant::now();
                let budget = CaptureBudget::new(&cancel, TURN_CAPTURE_TIMEOUT);
                let result = match pin.capture_with_budget(Some(&budget)) {
                    Err(WorkspaceCheckpointError::CaptureCancelled) => Ok(None),
                    result => result.map_err(|error| error.to_string()),
                };
                if matches!(result, Ok(Some(_))) {
                    if let Some(id) = repo.and_then(|repo| repo.turn_head(&budget)) {
                        let _ = head.set(id);
                    }
                }
                let elapsed_ms = started.elapsed().as_millis() as u64;
                span.in_scope(|| {
                    if let Err(error) = &result {
                        tracing::warn!(
                            phase = "workspace_capture",
                            error = %error,
                            elapsed_ms,
                            "workspace checkpoint failed"
                        );
                    } else if elapsed_ms >= 1000 {
                        tracing::info!(
                            phase = "workspace_capture",
                            elapsed_ms,
                            captured = result.as_ref().is_ok_and(Option::is_some),
                            "slow workspace checkpoint"
                        );
                    } else {
                        tracing::debug!(
                            phase = "workspace_capture",
                            elapsed_ms,
                            "workspace checkpoint finished"
                        );
                    }
                });
                result
            });
            Arc::new(
                async move {
                    job.await.map_err(|error| {
                        tracing::warn!(phase = "workspace_capture", error = %error, "workspace checkpoint task failed");
                        error.to_string()
                    })?
                }
                    .boxed()
                    .shared(),
            )
        });
        {
            let mut rewind = self
                .rewind
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            rewind.capture_pin = capture_pin;
            rewind.capture_job = capture.clone();
            rewind.capture_cancel = cancel.clone();
            rewind.pending = Some(PendingRewindPoint {
                prompt_number,
                prompt_preview,
                before_tree: None,
                head,
                capture,
            });
        }
        let snapshot = SessionSnapshot::from_conversation(convo);
        let result = match &self.lease {
            Some(lease) => self
                .mgr
                .save_inflight_snapshot_with_lease(lease, &snapshot, true),
            None => self
                .mgr
                .save_inflight_snapshot(&self.session_id, &snapshot, true),
        };
        if let Err(error) = result {
            // What a crash would have recovered is not kept this turn; said to
            // the person at the turn's end (the driver renders it), not on a
            // stderr a full-screen front end is holding.
            self.persistence_status.report_auxiliary_warning(
                pt(PMsg::CapTurnSPromptCheckpointedCrashNow {
                    error: &error.to_string(),
                })
                .into_owned(),
            );
        }
    }

    /// Count this model round and retain the final request's usage/context figures.
    async fn on_model_response(&self, response: &mut Message) {
        // Deltas already reached the UI; local tools and turn completion have not.
        self.wait_for_checkpoint().await;
        let mut a = self.lock();
        a.round_count = a.round_count.saturating_add(1);
        a.tool_calls = a
            .tool_calls
            .saturating_add(response.tool_calls.len() as u32);
        if let Some(meta) = &response.meta {
            // Match the live runtime projection: the turn divider shows prompt +
            // completion from the FINAL request, while context restore needs the
            // distinct used/window pair. Do not conflate these three values.
            a.total_tokens = meta.tokens.prompt.saturating_add(meta.tokens.completion);
            a.used_tokens = meta.used_tokens;
            a.ctx_window = meta.ctx_window;
            // Provider prompt usage includes cached input for the adapters we
            // support. Store mutually-exclusive buckets so token aggregation
            // never counts cached input twice.
            a.tokens.input = a.tokens.input.saturating_add(u64::from(
                meta.tokens.prompt.saturating_sub(meta.tokens.cached),
            ));
            a.tokens.output = a
                .tokens
                .output
                .saturating_add(u64::from(meta.tokens.completion));
            a.tokens.cached_input = a
                .tokens
                .cached_input
                .saturating_add(u64::from(meta.tokens.cached));
        }
        drop(a);
        if let Err(error) = self.mgr.mark_inflight_not_replayable(&self.session_id) {
            self.persistence_status.report_auxiliary_warning(
                pt(PMsg::CapTurnSCheckpointUpdatedResumeAfter {
                    error: &error.to_string(),
                })
                .into_owned(),
            );
        }
    }

    /// The turn TERMINATED: persist the working-set snapshot, then read-modify-write the
    /// session meta (bump turn/message counts, append this turn's stat, stamp updated_at).
    /// Both are best-effort — an IO failure must never panic or break the turn.
    async fn turn_complete(&self, convo: &Conversation, reason: &StopReason, ctx: &TurnCtx) {
        self.wait_for_checkpoint().await;
        let (pending, checkpoint, cancel) = {
            let mut rewind = self
                .rewind
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            (
                rewind.pending.take(),
                rewind.checkpoint.clone(),
                rewind.capture_cancel.clone(),
            )
        };
        let turn_id = ctx.turn_id;
        // The after-tree must stay pinned until retention and ledger persistence
        // finish, including error paths. The baseline pin lives in RewindState.
        if let Some(why) = checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.take_skip_notice())
        {
            self.persistence_status
                .report_auxiliary_warning(why.to_string());
        }
        let after_pin = checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.capture_pin());
        let mut imported = std::collections::BTreeSet::new();
        let completed_rewind = match pending {
            Some(pending) => {
                let workspace = match (pending.before_tree, checkpoint) {
                    (Some(before_tree), Some(checkpoint)) if !cancel.is_cancelled() => {
                        let pin = after_pin.clone().expect("checkpoint has a capture pin");
                        let cancel = cancel.clone();
                        tokio::task::spawn_blocking(move || {
                            let budget = CaptureBudget::new(&cancel, TURN_CAPTURE_TIMEOUT);
                            let after_tree = pin.capture_with_budget(Some(&budget))?;
                            let Some(after_tree) = after_tree else {
                                return Ok(None);
                            };
                            let files = checkpoint.diff_with_budget(&before_tree, &after_tree, Some(&budget))?;
                            let synced = pending.head.get().filter(|_| !files.is_empty()).and_then(|id| {
                                checkpoint.imported_paths(id, &before_tree, &after_tree, &budget)
                            });
                            Ok::<_, WorkspaceCheckpointError>(Some((before_tree, after_tree, files, synced)))
                        })
                        .await
                        .unwrap_or_else(|error| {
                            tracing::warn!(phase = "workspace_capture_after", error = %error, "workspace checkpoint task failed");
                            Ok(None)
                        })
                        .unwrap_or_else(|error| {
                            if !matches!(error, WorkspaceCheckpointError::CaptureCancelled) {
                                tracing::warn!(phase = "workspace_capture_after", error = %error, "workspace checkpoint failed");
                            }
                            None
                        })
                    }
                    _ => None,
                };
                let (before_tree, after_tree, files) = workspace
                    .map(|(before, after, files, synced)| {
                        imported = synced.unwrap_or_default();
                        (Some(before), Some(after), files)
                    })
                    .unwrap_or_else(|| (None, None, Vec::new()));
                Some(RewindPoint {
                    turn_id,
                    prompt_number: pending.prompt_number,
                    prompt_preview: pending.prompt_preview,
                    before_tree,
                    after_tree,
                    file_totals: None,
                    files,
                })
            }
            None => None,
        };
        let observation = match (&completed_rewind, &self.workspace_prefix) {
            (Some(point), Some(prefix))
                if point.after_tree.is_some() && point.before_tree.is_some() =>
            {
                let files = point
                    .files
                    .iter()
                    .filter(|file| !imported.contains(&file.path))
                    .filter_map(|file| {
                        let path = std::path::Path::new(&file.path).strip_prefix(prefix).ok()?;
                        Some(super::FileChangeSummary {
                            path: path.to_str()?.to_owned(),
                            ..file.clone()
                        })
                    })
                    .collect();
                super::events::TurnFiles::Measured { files }
            }
            _ => super::events::TurnFiles::Unavailable,
        };
        self.rewind
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observation = Some((turn_id, observation));
        let now = now_ms();
        let (
            duration_ms,
            round_count,
            tool_call_count,
            total_tokens,
            used_tokens,
            ctx_window,
            tokens,
        ) = {
            let a = self.lock();
            (
                (now - a.started_ms).max(0) as u64,
                a.round_count,
                a.tool_calls,
                a.total_tokens,
                a.used_tokens,
                a.ctx_window,
                a.tokens,
            )
        };
        let attribution = self
            .attribution
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let model_usage = attribution
            .as_ref()
            .filter(|_| tokens.total() > 0)
            .map(|attribution| {
                vec![ModelUsageStat {
                    provider_id: attribution.provider_id.clone(),
                    model_id: attribution.model_id.clone(),
                    tokens,
                }]
            })
            .unwrap_or_default();

        let msg_count = convo.messages.len();
        let stored_count = self.stored_count(&convo.messages);
        let update_meta = |meta: &mut SessionMeta| {
            meta.auto_name_from_messages(&convo.messages);
            meta.updated_at = now;
            meta.turn_count = meta.turn_count.saturating_add(1);
            meta.message_count = stored_count;
            // Only legacy position-only stats can be judged by message count.
            // Native stats have stable turn ids and are reindexed exclusively by
            // the explicit compaction/undo seams.
            let _ = meta.archive_turn_stats_where(|stat| {
                stat.turn_id == 0 && stat.position_valid && stat.after_message > msg_count
            });
            meta.turn_stats.push(TurnStat {
                after_message: msg_count,
                position_valid: true,
                turn_id: ctx.turn_id,
                round_count,
                tool_call_count,
                duration_ms,
                total_tokens,
                errored: *reason != StopReason::Stopped,
                used_tokens,
                ctx_window,
                model_usage,
            });
        };
        let result = match &self.lease {
            Some(lease) if self.mgr.is_event_session(lease.id()) => {
                self.mgr.commit_event_turn_metadata(lease, update_meta)
            }
            lease => {
                let mut snap = SessionSnapshot::from_conversation(convo);
                // A turn with no stored assistant message still advances the
                // counters used when restoring a snapshot-format session.
                snap.turn_counter = snap.turn_counter.max(ctx.turn_id);
                snap.request_counter = snap.request_counter.max(ctx.request_id);
                if let Some(lease) = lease {
                    self.mgr.commit_native_runtime_mutation(
                        lease,
                        &snap,
                        |_current_snapshot, meta, _presentation| {
                            update_meta(meta);
                            Ok(())
                        },
                    )
                } else {
                    if let Err(error) = self.mgr.save_snapshot(&self.session_id, &snap) {
                        // Saving the snapshot is a single atomic write and cannot
                        // produce an UncertainCommit from an aggregate rollback.
                        self.warn_turn_not_persisted(&error);
                        return;
                    }
                    let fresh = SessionMeta::new(&self.session_id, &self.working_dir, now);
                    self.mgr
                        .update_meta_or_insert(&self.session_id, fresh, update_meta)
                }
            }
        };
        if let Err(error) = result {
            self.record_persistence_error(&error);
            // An uncertain commit already fail-stops loudly; only a recoverable
            // failure needs a user-visible warning so the unsaved turn isn't lost
            // silently.
            if !error.is_uncertain_commit() {
                self.warn_turn_not_persisted(&error);
            }
            // Preserve the accepted-prompt checkpoint until a later successful
            // aggregate commit supersedes it.
            return;
        }
        if let Some(mut point) = completed_rewind {
            // Cancellation may arrive after the capture returned or while the
            // conversation was being saved. Skip Git retention in that case.
            if cancel.is_cancelled() {
                point.before_tree = None;
                point.after_tree = None;
                point.files.clear();
            }
            let has_workspace = point.before_tree.is_some() && point.after_tree.is_some();
            let mut rewind = self
                .rewind
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let previous_points = rewind.points.clone();
            rewind.points.push(point);
            const MAX_REWIND_POINTS: usize = 100;
            if rewind.points.len() > MAX_REWIND_POINTS {
                let excess = rewind.points.len() - MAX_REWIND_POINTS;
                rewind.points.drain(..excess);
            }
            let mut roots_retained = true;
            if let Some(checkpoint) = rewind.checkpoint.as_ref().filter(|_| has_workspace) {
                let protected = Self::transition_points(&previous_points, &rewind.points);
                match checkpoint.retain_points_report(&protected) {
                    Ok(missing) => rewind.note_missing(missing),
                    Err(error) => {
                        tracing::warn!(
                            session_id = %self.session_id,
                            turn_id,
                            %error,
                            "could not retain workspace checkpoint; keeping conversation-only rewind"
                        );
                        // The conversation is already durable. Never advertise
                        // trees whose refs could not be retained after the pins drop.
                        if let Some(point) = rewind.points.last_mut() {
                            point.before_tree = None;
                            point.after_tree = None;
                            point.files.clear();
                        }
                        roots_retained = false;
                    }
                }
            }
            let mut ledger = RewindLedger {
                version: LEDGER_VERSION,
                points: std::mem::take(&mut rewind.points),
            };
            let saved = self.save_completed_ledger(&mut ledger);
            rewind.points = ledger.points;
            if let Err(error) = saved {
                if let Some(checkpoint) = rewind.checkpoint.as_ref().filter(|_| has_workspace) {
                    if let Ok(missing) = checkpoint.retain_points_report(&previous_points) {
                        rewind.note_missing(missing);
                    }
                }
                rewind.points = previous_points;
                // A degraded old point must not mask a failed new-ledger write.
                self.persistence_status.report_auxiliary_warning(
                    pt(PMsg::CapTurnSRewindPointSavedRewind {
                        error: &error.to_string(),
                    })
                    .into_owned(),
                );
            } else if has_workspace && roots_retained {
                self.collect_rewind_references(&mut rewind);
            }
        }
        self.mgr.clear_inflight_snapshot(&self.session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product_dirs::test_dirs;
    use crate::session::StorageOwner;
    use atomcode_kernel::message::{Message, MessageMeta};
    use atomcode_kernel::stream::TokenUsage;

    fn hook(id: &str) -> (SnapshotHook, Arc<SessionManager>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(SessionManager::with_root(dir.path()));
        (
            SnapshotHook::new(mgr.clone(), id, "/proj", &test_dirs()),
            mgr,
            dir,
        )
    }

    fn workspace_hook(
        id: &str,
    ) -> (
        SnapshotHook,
        Arc<SessionManager>,
        tempfile::TempDir,
        std::path::PathBuf,
        crate::ProductDirs,
    ) {
        let root = tempfile::tempdir().unwrap();
        let worktree = root.path().join("work");
        std::fs::create_dir(&worktree).unwrap();
        let worktree = std::fs::canonicalize(worktree).unwrap();
        git(&worktree, &["init", "--quiet"]);
        std::fs::write(worktree.join("tracked.txt"), "committed\n").unwrap();
        git(&worktree, &["add", "tracked.txt"]);
        git(
            &worktree,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "initial",
            ],
        );
        std::fs::write(worktree.join("tracked.txt"), "first baseline\n").unwrap();
        let dirs = crate::ProductDirs::new(root.path().join("product"), ".test-product");
        let manager = Arc::new(SessionManager::with_root(root.path().join("sessions")));
        let hook = SnapshotHook::new(manager.clone(), id, worktree.to_str().unwrap(), &dirs);
        // Own fixture capabilities, independent of other tests toggling the product switch.
        {
            let mut state = hook.rewind.lock().unwrap();
            state.checkpoint = Some(Arc::new(
                WorkspaceCheckpoint::for_session(&worktree, id, &dirs).unwrap(),
            ));
            state.unavailable = None;
        }
        (hook, manager, root, worktree, dirs)
    }

    async fn finish_workspace_turn(hook: &SnapshotHook, worktree: &std::path::Path, n: usize) {
        let mut conversation = convo_with(n);
        let event_bytes = hook
            .lease
            .as_ref()
            .filter(|_| hook.mgr.is_event_session(&hook.session_id))
            .map(|lease| {
                hook.mgr
                    .append_conversation_change(lease, &conversation.messages, n as u64 * 1_000)
                    .unwrap();
                std::fs::read(hook.mgr.events_path(&hook.session_id).unwrap()).unwrap()
            });
        hook.turn_start(&mut conversation).await;
        assert!(hook.wait_for_checkpoint().await.is_some());
        std::fs::write(worktree.join("tracked.txt"), format!("after {n}\n")).unwrap();
        hook.turn_complete(
            &conversation,
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: n as u64,
                ..TurnCtx::default()
            },
        )
        .await;
        if let Some(before) = event_bytes {
            assert_eq!(
                std::fs::read(hook.mgr.events_path(&hook.session_id).unwrap()).unwrap(),
                before,
                "checkpoint retention must not rewrite or append conversation facts"
            );
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn turn_files_exclude_rebased_updates_but_rewind_keeps_them() {
        let (hook, _manager, _root, work, _) = workspace_hook("turn-rebase");
        git(&work, &["config", "user.name", "Test"]);
        git(&work, &["config", "user.email", "test@example.invalid"]);
        git(&work, &["config", "commit.gpgsign", "false"]);
        git(&work, &["checkout", "-qb", "upstream"]);
        std::fs::write(work.join("remote"), "other work\n").unwrap();
        git(&work, &["add", "remote"]);
        git(&work, &["commit", "-qm", "upstream"]);
        git(&work, &["checkout", "-qb", "local", "HEAD^"]);
        // The previous turn had already written tracked.txt.
        let mut conversation = convo_with(1);
        hook.turn_start(&mut conversation).await;
        hook.wait_for_checkpoint().await.unwrap();
        git(&work, &["commit", "-qam", "docs"]);
        git(&work, &["rebase", "upstream"]);
        std::fs::write(work.join("generated"), "rebuilt\n").unwrap();
        git(&work, &["add", "generated"]);
        git(&work, &["commit", "--amend", "--no-edit", "-q"]);
        hook.turn_complete(
            &conversation,
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: 1,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(hook.rewind_points()[0].files.len(), 2);
        let super::super::events::TurnFiles::Measured { files } = hook.take_turn_files(1) else {
            panic!("expected a measured turn")
        };
        assert_eq!(
            files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            ["generated"]
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn turn_files_keep_local_edits_across_pull_and_merge() {
        for integrate in [
            &["pull", "--ff-only", ".", "upstream"][..],
            &["merge", "--no-ff", "--no-edit", "upstream"][..],
        ] {
            let (hook, _manager, _root, work, _) = workspace_hook("turn-merge");
            git(&work, &["config", "user.name", "Test"]);
            git(&work, &["config", "user.email", "test@example.invalid"]);
            git(&work, &["config", "commit.gpgsign", "false"]);
            git(&work, &["checkout", "-qb", "upstream"]);
            std::fs::write(work.join("remote"), "other work\n").unwrap();
            std::fs::write(work.join("shared"), "imported\n").unwrap();
            git(&work, &["add", "remote", "shared"]);
            git(&work, &["commit", "-qm", "upstream"]);
            git(&work, &["checkout", "-qb", "local", "HEAD^"]);
            let mut conversation = convo_with(1);
            hook.turn_start(&mut conversation).await;
            hook.wait_for_checkpoint().await.unwrap();
            git(&work, integrate);
            std::fs::write(work.join("shared"), "local version\n").unwrap();
            std::fs::write(work.join("tracked.txt"), "local commit\n").unwrap();
            git(&work, &["commit", "-qam", "local"]);
            hook.turn_complete(
                &conversation,
                &StopReason::Stopped,
                &TurnCtx {
                    turn_id: 1,
                    ..Default::default()
                },
            )
            .await;
            let super::super::events::TurnFiles::Measured { files } = hook.take_turn_files(1)
            else {
                panic!("expected a measured turn")
            };
            assert_eq!(
                files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
                ["shared", "tracked.txt"],
                "{integrate:?}"
            );
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn an_inflight_baseline_survives_gc_and_its_pin_is_released_with_the_hook() {
        let (hook, _manager, _root, worktree, _dirs) = workspace_hook("active-baseline");
        let mut conversation = convo_with(1);
        hook.turn_start(&mut conversation).await;
        let before = hook.wait_for_checkpoint().await.unwrap();
        let checkpoint = hook.rewind.lock().unwrap().checkpoint.clone().unwrap();
        let shadow_git = checkpoint.git_dir_path().to_path_buf();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("--git-dir")
                .arg(&shadow_git)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        assert!(!git(&[
            "for-each-ref",
            "--format=%(refname)",
            "refs/atomcode/capture/"
        ])
        .is_empty());
        git(&["gc", "--prune=now", "--quiet"]);
        git(&["cat-file", "-e", &before]);
        std::fs::write(worktree.join("tracked.txt"), "completed").unwrap();
        hook.turn_complete(
            &conversation,
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: 1,
                ..TurnCtx::default()
            },
        )
        .await;
        assert_eq!(
            hook.rewind_points()[0].before_tree.as_deref(),
            Some(before.as_str())
        );
        drop(hook);
        assert!(git(&[
            "for-each-ref",
            "--format=%(refname)",
            "refs/atomcode/capture/"
        ])
        .is_empty());
        git(&["gc", "--prune=now", "--quiet"]);
        git(&["cat-file", "-e", &before]);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn missing_old_checkpoint_is_quarantined_without_blocking_later_turns() {
        let id = "missing-old-root";
        let (hook, manager, _root, worktree, dirs) = workspace_hook(id);
        let lease = manager.acquire_lease(id).unwrap();
        let mut meta = SessionMeta::new(id, worktree.to_str().unwrap(), now_ms());
        meta.owner = StorageOwner::Native;
        manager
            .create_event_session(
                &lease,
                &atomcode_kernel::session::SessionHeader::new(id),
                &meta,
            )
            .unwrap();
        let hook = hook.with_lease(lease);
        finish_workspace_turn(&hook, &worktree, 1).await;
        let old = manager.load_rewind_ledger(id).unwrap().points[0].clone();
        let tree = old.before_tree.as_ref().unwrap();
        let store = dirs
            .user()
            .join("rewind")
            .join(SessionManager::project_hash(&worktree, &dirs))
            .join(id);
        std::fs::remove_file(store.join("objects").join(&tree[..2]).join(&tree[2..])).unwrap();
        finish_workspace_turn(&hook, &worktree, 2).await;
        assert!(
            hook.persistence_status.take_auxiliary_warning().is_none(),
            "missing historical checkpoints must not interrupt the conversation"
        );
        let points = hook.rewind_points();
        assert_eq!(points.len(), 2);
        assert!(points[0].before_tree.is_none() && points[0].after_tree.is_none());
        assert!(points[1].before_tree.is_some() && points[1].after_tree.is_some());
        assert_eq!(
            manager.load_rewind_ledger(id).unwrap().points[0],
            old,
            "persist original IDs for diagnostics"
        );
        assert!(hook
            .restore_workspace(&old)
            .unwrap_err()
            .to_string()
            .contains("missing"));
        assert!(hook
            .begin_rewind(&old, 0, true, None, None)
            .unwrap_err()
            .to_string()
            .contains("missing"));
        assert_eq!(
            std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
            "after 2\n"
        );
        finish_workspace_turn(&hook, &worktree, 3).await;
        assert!(
            hook.persistence_status.take_auxiliary_warning().is_none(),
            "same bad root is not announced every turn"
        );
        assert_eq!(manager.load_rewind_ledger(id).unwrap().points.len(), 3);
        drop(hook);
        let reopened = SnapshotHook::new(manager.clone(), id, worktree.to_str().unwrap(), &dirs)
            .with_lease(manager.acquire_lease(id).unwrap());
        assert!(
            reopened.rewind_points()[0].before_tree.is_none(),
            "resume rechecks roots without rewriting history"
        );
        assert!(
            reopened
                .persistence_status
                .take_auxiliary_warning()
                .is_none(),
            "resume must not announce unavailable historical checkpoints"
        );
        finish_workspace_turn(&reopened, &worktree, 4).await;
        assert!(reopened
            .persistence_status
            .take_auxiliary_warning()
            .is_none());
        assert_eq!(manager.load_rewind_ledger(id).unwrap().points.len(), 4);
        // The UI's conversation-only projection remains a valid transaction target.
        let projected = reopened.rewind_points()[0].clone();
        let receipt = reopened
            .begin_rewind(&projected, 0, false, None, None)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
            "after 4\n"
        );
        reopened.commit_rewind(receipt).unwrap();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn failed_workspace_retention_keeps_the_completed_turn_as_conversation_only() {
        let id = "failed-workspace-retention";
        let (hook, manager, _root, worktree, _dirs) = workspace_hook(id);
        let lease = manager.acquire_lease(id).unwrap();
        let mut meta = SessionMeta::new(id, worktree.to_str().unwrap(), now_ms());
        meta.owner = StorageOwner::Native;
        manager
            .create_event_session(
                &lease,
                &atomcode_kernel::session::SessionHeader::new(id),
                &meta,
            )
            .unwrap();
        let hook = hook.with_lease(lease);
        finish_workspace_turn(&hook, &worktree, 1).await;
        let old = hook.rewind_points().remove(0);
        let checkpoint = hook.rewind.lock().unwrap().checkpoint.clone().unwrap();
        let blocked_ref = checkpoint
            .git_dir_path()
            .join("refs/atomcode/turn-2/before.lock");
        std::fs::create_dir_all(blocked_ref.parent().unwrap()).unwrap();
        std::fs::write(&blocked_ref, "").unwrap();

        finish_workspace_turn(&hook, &worktree, 2).await;

        let points = hook.rewind_points();
        assert_eq!(points.len(), 2);
        assert_eq!(points[0], old);
        assert_eq!(points[1].turn_id, 2);
        assert!(points[1].before_tree.is_none() && points[1].after_tree.is_none());
        assert!(points[1].files.is_empty());
        assert!(
            matches!(hook.take_turn_files(2), super::super::events::TurnFiles::Measured {files} if files.len()==1 && files[0].path=="tracked.txt")
        );
        assert_eq!(manager.load_rewind_ledger(id).unwrap().points, points);
        assert!(!manager.has_inflight_snapshot(id));
        assert!(hook.persistence_status.take_auxiliary_warning().is_none());
        assert!(hook
            .begin_rewind(&points[1], 0, true, None, None)
            .unwrap_err()
            .to_string()
            .contains("no code snapshot"));

        std::fs::remove_file(blocked_ref).unwrap();
        finish_workspace_turn(&hook, &worktree, 3).await;
        assert!(hook.rewind_points()[2].before_tree.is_some());
        let receipt = hook.begin_rewind(&points[1], 0, false, None, None).unwrap();
        hook.commit_rewind(receipt).unwrap();
        assert_eq!(
            std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
            "after 3\n"
        );
    }

    /// The question a rewind of code came back with, taken apart.
    fn question(refused: WorkspaceCheckpointError) -> (Vec<String>, String) {
        match refused {
            WorkspaceCheckpointError::OtherEdits { files, seen } => (files, seen),
            other => panic!("not a question: {other:?}"),
        }
    }

    /// What the person changed between two turns is named before it goes back with them,
    /// and nothing moves until they agree. Going back only past what turns did asks nothing.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn a_rewind_names_the_edits_made_between_turns() {
        let id = "edits-between-turns";
        let (hook, manager, _root, worktree, _dirs) = workspace_hook(id);
        finish_workspace_turn(&hook, &worktree, 1).await;
        std::fs::write(worktree.join("notes.txt"), "mine\n").unwrap();
        finish_workspace_turn(&hook, &worktree, 2).await;
        let hook = hook.with_lease(manager.acquire_lease(id).unwrap());
        let points = hook.rewind_points();
        let read = |name: &str| std::fs::read_to_string(worktree.join(name)).unwrap_or_default();

        let (files, seen) = question(
            hook.begin_rewind(&points[0], 0, true, None, None)
                .unwrap_err(),
        );
        assert_eq!(files, ["notes.txt"]);
        assert_eq!(read("tracked.txt"), "after 2\n");
        assert_eq!(read("notes.txt"), "mine\n");
        assert_eq!(hook.rewind_points(), points, "every turn is still there");

        let receipt = hook.begin_rewind(&points[1], 0, true, None, None).unwrap();
        hook.compensate_rewind(receipt).unwrap();
        assert_eq!(read("notes.txt"), "mine\n");

        let receipt = hook
            .begin_rewind(&points[0], 0, true, Some(&seen), None)
            .unwrap();
        hook.commit_rewind(receipt).unwrap();
        assert!(
            !worktree.join("notes.txt").exists(),
            "agreed to, so it went back too"
        );
    }

    /// Agreeing to lose one list is not agreeing to lose the next one: a file more, or the
    /// same files with other content, and the question is asked again.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn an_agreement_holds_only_for_the_files_it_was_given_for() {
        let id = "stale-agreement";
        let (hook, manager, _root, worktree, _dirs) = workspace_hook(id);
        let lease = manager.acquire_lease(id).unwrap();
        let mut meta = SessionMeta::new(id, worktree.to_str().unwrap(), now_ms());
        meta.owner = StorageOwner::Native;
        manager
            .create_event_session(
                &lease,
                &atomcode_kernel::session::SessionHeader::new(id),
                &meta,
            )
            .unwrap();
        let hook = hook.with_lease(lease);
        finish_workspace_turn(&hook, &worktree, 1).await;
        std::fs::write(worktree.join("notes.txt"), "mine\n").unwrap();
        finish_workspace_turn(&hook, &worktree, 2).await;
        let first = hook.rewind_points().remove(0);
        let begin = |agreed: Option<&str>| hook.begin_rewind(&first, 0, true, agreed, None);
        let (_, seen) = question(begin(None).unwrap_err());

        std::fs::write(worktree.join("later.txt"), "mine too\n").unwrap();
        finish_workspace_turn(&hook, &worktree, 3).await;
        let (files, newer) = question(begin(Some(&seen)).unwrap_err());
        assert_eq!(files, ["later.txt", "notes.txt"]);
        assert!(worktree.join("later.txt").exists());

        std::fs::write(worktree.join("notes.txt"), "mine, rewritten\n").unwrap();
        finish_workspace_turn(&hook, &worktree, 4).await;
        let (files, newest) = question(begin(Some(&newer)).unwrap_err());
        assert_eq!(files, ["later.txt", "notes.txt"]);
        assert!(worktree.join("notes.txt").exists());

        hook.commit_rewind(begin(Some(&newest)).unwrap()).unwrap();
        assert!(!worktree.join("later.txt").exists() && !worktree.join("notes.txt").exists());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn an_old_confirmation_cannot_become_a_fresh_rewind_when_the_list_empties() {
        let id = "expired-agreement";
        let (hook, manager, _root, work, _dirs) = workspace_hook(id);
        finish_workspace_turn(&hook, &work, 1).await;
        std::fs::write(work.join("notes.txt"), "mine").unwrap();
        finish_workspace_turn(&hook, &work, 2).await;
        let first = hook.rewind_points().remove(0);
        let (_, seen) = question(hook.begin_rewind(&first, 2, true, None, None).unwrap_err());
        let (_, renewed) = question(
            hook.begin_rewind(&first, 3, true, Some(&seen), None)
                .unwrap_err(),
        );
        assert_ne!(seen, renewed, "even identical trees belong to a revision");

        std::fs::remove_file(work.join("notes.txt")).unwrap();
        finish_workspace_turn(&hook, &work, 3).await;
        let hook = hook.with_lease(manager.acquire_lease(id).unwrap());
        let points = hook.rewind_points();
        assert!(matches!(
            hook.begin_rewind(&first, 3, true, Some(&renewed), None),
            Err(WorkspaceCheckpointError::RewindConfirmationExpired)
        ));
        assert_eq!(hook.rewind_points(), points);
        assert_eq!(
            std::fs::read_to_string(work.join("tracked.txt")).unwrap(),
            "after 3\n"
        );
        assert!(manager.load_rewind_transaction(id).unwrap().is_none());
        let receipt = hook.begin_rewind(&first, 3, true, None, None).unwrap();
        hook.commit_rewind(receipt).unwrap();
        assert_eq!(
            std::fs::read_to_string(work.join("tracked.txt")).unwrap(),
            "first baseline\n"
        );
    }

    /// A turn on the way whose snapshot is gone, the last one or one in between: what it did
    /// cannot be told from what the person did, so all of it is asked about.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn a_missing_snapshot_on_the_way_back_is_asked_about() {
        for in_between in [false, true] {
            let id = "missing-on-the-way";
            let (hook, manager, _root, worktree, dirs) = workspace_hook(id);
            finish_workspace_turn(&hook, &worktree, 1).await;
            std::fs::write(worktree.join("notes.txt"), "mine\n").unwrap();
            finish_workspace_turn(&hook, &worktree, 2).await;
            if in_between {
                finish_workspace_turn(&hook, &worktree, 3).await;
            }
            let lost = hook.rewind_points()[1].before_tree.clone().unwrap();
            let store = hook.rewind.lock().unwrap().checkpoint.clone().unwrap();
            let object = store
                .git_dir_path()
                .join("objects")
                .join(&lost[..2])
                .join(&lost[2..]);
            std::fs::remove_file(object).unwrap();

            // Lost while the session is open.
            let hook = hook.with_lease(manager.acquire_lease(id).unwrap());
            let first = hook.rewind_points().remove(0);
            let (files, _) = question(hook.begin_rewind(&first, 0, true, None, None).unwrap_err());
            assert_eq!(files, ["notes.txt", "tracked.txt"], "{in_between}");
            drop(hook);

            // Found lost when it is opened again.
            let hook = SnapshotHook::new(manager.clone(), id, worktree.to_str().unwrap(), &dirs)
                .with_lease(manager.acquire_lease(id).unwrap());
            let points = hook.rewind_points();
            assert!(points[1].before_tree.is_none(), "the loss was noticed");
            let (files, seen) = question(
                hook.begin_rewind(&points[0], 0, true, None, None)
                    .unwrap_err(),
            );
            assert_eq!(files, ["notes.txt", "tracked.txt"], "{in_between}");
            assert!(worktree.join("notes.txt").exists());

            let receipt = hook
                .begin_rewind(&points[0], 0, true, Some(&seen), None)
                .unwrap();
            hook.commit_rewind(receipt).unwrap();
            assert!(!worktree.join("notes.txt").exists());
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn an_uncommitted_rewind_keeps_previous_objects_for_compensation() {
        let id = "pending-rewind-roots";
        let (hook, manager, _root, worktree, _dirs) = workspace_hook(id);
        finish_workspace_turn(&hook, &worktree, 1).await;
        finish_workspace_turn(&hook, &worktree, 2).await;
        let hook = hook.with_lease(manager.acquire_lease(id).unwrap());
        let original = hook.rewind_points();
        let checkpoint = hook.rewind.lock().unwrap().checkpoint.clone().unwrap();
        let receipt = hook
            .begin_rewind(&original[0], 0, true, None, None)
            .unwrap();
        git(checkpoint.git_dir_path(), &["gc", "--prune=now", "--quiet"]);
        checkpoint
            .diff(
                original[0].before_tree.as_deref().unwrap(),
                original[0].after_tree.as_deref().unwrap(),
            )
            .expect("pending rewind must preserve its previous checkpoint objects");
        hook.compensate_rewind(receipt).unwrap();
        assert_eq!(hook.rewind_points(), original);
        assert_eq!(
            std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
            "after 2\n"
        );
    }

    fn build_outputs(count: usize) -> Vec<FileChangeSummary> {
        (0..count)
            .map(|i| FileChangeSummary {
                path: format!("target/debug/incremental/测试/{i:06}-sample.o"),
                additions: u64::from(i % 2 == 0),
                deletions: 0,
                binary: i % 2 != 0,
            })
            .collect()
    }

    #[test]
    fn oversized_single_turn_keeps_older_details_and_round_trips() {
        let id = "huge-turn";
        let (hook, manager, _root) = hook(id);
        let mut old = rewind_point(1, 1);
        old.files = build_outputs(3);
        let mut large = rewind_point(2, 2);
        large.files = build_outputs(75000);
        let mut ledger = RewindLedger {
            version: LEDGER_VERSION,
            points: vec![old.clone(), large],
        };
        assert!(matches!(
            manager.save_rewind_ledger(id, &ledger),
            Err(SessionStoreError::TooLarge { .. })
        ));
        hook.save_completed_ledger(&mut ledger).unwrap();
        assert_eq!(manager.load_rewind_ledger(id).unwrap(), ledger);
        assert_eq!(ledger.points[0], old);
        assert!(ledger.points[1].files.is_empty());
        let totals = ledger.points[1].file_totals.unwrap();
        assert_eq!(
            (totals.count, totals.binary, totals.additions),
            (75000, 37500, 37500)
        );
        assert_eq!(ledger.points[1].before_tree, old.before_tree);
        assert_eq!(ledger.points[1].after_tree, old.after_tree);
        ledger.points[1].files = build_outputs(1);
        assert!(ledger.validate().is_err());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn cumulative_ledger_keeps_newest_details_and_restores_from_summarized_trees() {
        let id = "cumulative-rewind";
        let (hook, manager, _root, worktree, dirs) = workspace_hook(id);
        let lease = manager.acquire_lease(id).unwrap();
        let mut meta = SessionMeta::new(id, worktree.to_str().unwrap(), now_ms());
        meta.owner = StorageOwner::Native;
        manager
            .create_event_session(
                &lease,
                &atomcode_kernel::session::SessionHeader::new(id),
                &meta,
            )
            .unwrap();
        let hook = hook.with_lease(lease);
        finish_workspace_turn(&hook, &worktree, 1).await;
        finish_workspace_turn(&hook, &worktree, 2).await;
        // Inflate only display rows; both workspace trees are real.
        {
            let mut state = hook.rewind.lock().unwrap();
            for point in &mut state.points {
                point.files = build_outputs(25000);
            }
        }
        finish_workspace_turn(&hook, &worktree, 3).await;
        assert_eq!(hook.persistence_status.take_auxiliary_warning(), None);
        let points = hook.rewind_points();
        assert_eq!(manager.load_rewind_ledger(id).unwrap().points, points);
        assert_eq!(points.len(), 3);
        assert_eq!(points[0].file_totals.unwrap().count, 25000);
        assert_eq!(points[1].files.len(), 25000);
        assert_eq!(points[2].files[0].path, "tracked.txt");
        drop(hook);
        let hook = SnapshotHook::new(manager.clone(), id, worktree.to_str().unwrap(), &dirs)
            .with_lease(manager.acquire_lease(id).unwrap());
        assert_eq!(hook.rewind_points(), points);
        let receipt = hook.begin_rewind(&points[0], 0, true, None, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
            "first baseline\n"
        );
        hook.compensate_rewind(receipt).unwrap();
        assert_eq!(
            std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
            "after 3\n"
        );
        assert_eq!(manager.load_rewind_ledger(id).unwrap().points, points);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn failed_full_ledger_save_keeps_evicted_points_and_does_not_publish_a_new_point() {
        let id = "failed-ledger-save";
        let (hook, manager, _root, worktree, _dirs) = workspace_hook(id);
        finish_workspace_turn(&hook, &worktree, 1).await;
        finish_workspace_turn(&hook, &worktree, 2).await;
        // Reach the 100-point retention boundary without running 100 turns.
        // Only turn 1 refers to its unique initial baseline; losing that root
        // proves that failed ledger persistence destroyed the rollback state.
        let mut original = manager.load_rewind_ledger(id).unwrap();
        for turn in 3..=100 {
            let mut point = original.points[1].clone();
            point.turn_id = turn;
            point.prompt_number = turn as usize;
            original.points.push(point);
        }
        manager.save_rewind_ledger(id, &original).unwrap();
        let checkpoint = {
            let mut state = hook.rewind.lock().unwrap();
            state.points = original.points.clone();
            state.checkpoint.clone().unwrap()
        };
        checkpoint.retain_points(&original.points).unwrap();
        let path = std::fs::read_dir(manager.root())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name().unwrap().to_str().unwrap().starts_with(id)
                    && path
                        .file_name()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .contains(".rewind")
            })
            .unwrap();
        let backup = path.with_extension("saved-ledger");
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();
        finish_workspace_turn(&hook, &worktree, 101).await;
        assert_eq!(hook.rewind_points(), original.points);
        let first = &original.points[0];
        checkpoint
            .diff(
                first.before_tree.as_deref().unwrap(),
                first.after_tree.as_deref().unwrap(),
            )
            .expect("failed ledger save must leave the evicted point's objects readable");
        assert!(hook
            .persistence_status
            .take_auxiliary_warning()
            .unwrap()
            .contains("could not be saved"));
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        assert_eq!(manager.load_rewind_ledger(id).unwrap(), original);
        assert!(
            manager.load_snapshot(id).is_ok(),
            "conversation persistence still succeeds"
        );
    }

    fn pending_capture(hook: &SnapshotHook, capture: PendingCapture) {
        let mut rewind = hook.rewind.lock().unwrap();
        rewind.capture_job = Some(capture.clone());
        rewind.pending = Some(PendingRewindPoint {
            prompt_number: 1,
            prompt_preview: "hi".into(),
            before_tree: None,
            head: Default::default(),
            capture: Some(capture),
        });
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn cancelling_a_capture_waiter_keeps_the_baseline_for_other_waiters() {
        let (hook, _manager, _dir) = hook("shared-capture");
        let hook = Arc::new(hook);
        let (send, receive) = tokio::sync::oneshot::channel::<String>();
        pending_capture(
            &hook,
            Arc::new(
                async move { Ok(Some(receive.await.unwrap())) }
                    .boxed()
                    .shared(),
            ),
        );
        let first = {
            let hook = hook.clone();
            tokio::spawn(async move { hook.wait_for_checkpoint().await })
        };
        tokio::task::yield_now().await;
        assert!(!first.is_finished());
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let a = {
            let hook = hook.clone();
            tokio::spawn(async move { hook.wait_for_checkpoint().await })
        };
        let b = {
            let hook = hook.clone();
            tokio::spawn(async move { hook.wait_for_checkpoint().await })
        };
        tokio::task::yield_now().await;
        assert!(!a.is_finished() && !b.is_finished());
        send.send("baseline".into()).unwrap();
        assert_eq!(a.await.unwrap().as_deref(), Some("baseline"));
        assert_eq!(b.await.unwrap().as_deref(), Some("baseline"));
        assert_eq!(hook.checkpoint_taken().as_deref(), Some("baseline"));
        // A parallel terminal listener can still obtain the same baseline.
        hook.rewind.lock().unwrap().pending.take();
        assert_eq!(
            hook.wait_for_checkpoint().await.as_deref(),
            Some("baseline")
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_late_capture_does_not_fill_a_replacement_pending_point() {
        let (hook, _manager, _dir) = hook("replacement-capture");
        let hook = Arc::new(hook);
        let (send, receive) = tokio::sync::oneshot::channel::<String>();
        pending_capture(
            &hook,
            Arc::new(
                async move { Ok(Some(receive.await.unwrap())) }
                    .boxed()
                    .shared(),
            ),
        );
        let old = {
            let hook = hook.clone();
            tokio::spawn(async move { hook.wait_for_checkpoint().await })
        };
        tokio::task::yield_now().await;
        let replacement = Arc::new(
            async { Ok(Some("replacement".to_string())) }
                .boxed()
                .shared(),
        );
        pending_capture(&hook, replacement);
        send.send("old".into()).unwrap();
        assert_eq!(old.await.unwrap(), None);
        assert_eq!(hook.checkpoint_taken(), None);
        assert_eq!(
            hook.wait_for_checkpoint().await.as_deref(),
            Some("replacement")
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn model_response_waits_for_the_baseline_before_tools_can_run() {
        let (hook, _manager, _dir) = hook("response-barrier");
        let hook = Arc::new(hook);
        let (send, receive) = tokio::sync::oneshot::channel::<String>();
        pending_capture(
            &hook,
            Arc::new(
                async move { Ok(Some(receive.await.unwrap())) }
                    .boxed()
                    .shared(),
            ),
        );
        let response = {
            let hook = hook.clone();
            tokio::spawn(async move {
                let mut response = Message::assistant("already streamed", Vec::new());
                hook.on_model_response(&mut response).await;
                response
            })
        };
        tokio::task::yield_now().await;
        assert!(
            !response.is_finished(),
            "a tool batch cannot follow before the baseline"
        );
        send.send("before-tools".into()).unwrap();
        assert_eq!(response.await.unwrap().text, "already streamed");
        assert_eq!(hook.checkpoint_taken().as_deref(), Some("before-tools"));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[serial_test::serial(atomcode_code_rewind_env)]
    async fn failed_capture_keeps_the_prompt_without_interrupting_the_conversation() {
        for outcome in [Err("failed".to_string()), Ok(None)] {
            let (hook, manager, _root, _worktree, _dirs) = workspace_hook("failed-capture");
            let mut conversation = convo_with(1);
            hook.turn_start(&mut conversation).await;
            pending_capture(&hook, Arc::new(async move { outcome }.boxed().shared()));
            assert_eq!(hook.wait_for_checkpoint().await, None);
            assert_eq!(hook.checkpoint_taken(), None);
            assert!(hook.persistence_status.take_auxiliary_warning().is_none());
            assert_eq!(hook.wait_for_checkpoint().await, None);
            assert!(hook.persistence_status.take_auxiliary_warning().is_none());
            assert!(manager.has_inflight_snapshot("failed-capture"));
            hook.turn_complete(&conversation, &StopReason::Stopped, &TurnCtx::default())
                .await;
            let points = hook.rewind_points();
            assert_eq!(points.len(), 1);
            assert!(points[0].before_tree.is_none() && points[0].after_tree.is_none());
            assert!(hook.restore_workspace(&points[0]).is_err());
            assert!(manager.load_snapshot("failed-capture").is_ok());
            assert!(hook.persistence_status.take_auxiliary_warning().is_none());
        }
    }

    fn convo_with(n_user: usize) -> Conversation {
        let mut c = Conversation::new();
        for i in 0..n_user {
            c.push(Message::user(format!("m{i}")));
        }
        c
    }

    fn rewind_point(turn_id: u64, prompt_number: usize) -> RewindPoint {
        RewindPoint {
            turn_id,
            prompt_number,
            prompt_preview: format!("prompt {prompt_number}"),
            before_tree: Some("a".repeat(40)),
            after_tree: Some("b".repeat(40)),
            file_totals: None,
            files: Vec::new(),
        }
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn pending_rewind_is_rolled_back_when_conversation_was_not_committed() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::with_root(dir.path()));
        let id = "rewind-crash-rollback";
        let points = vec![rewind_point(1, 1), rewind_point(2, 2)];
        manager
            .save_rewind_ledger(
                id,
                &RewindLedger {
                    version: LEDGER_VERSION,
                    points: points.clone(),
                },
            )
            .unwrap();
        let original = SessionSnapshot::from_conversation(&convo_with(2));
        manager.save_snapshot(id, &original).unwrap();

        let lease = manager.acquire_lease(id).unwrap();
        let hook = SnapshotHook::new(manager.clone(), id, "/not-a-git-worktree", &test_dirs())
            .with_lease(lease);
        let target = SessionSnapshot::from_conversation(&convo_with(0));
        let _receipt = hook
            .begin_rewind(&points[0], 0, false, None, Some(target))
            .unwrap();
        assert!(hook.rewind_points().is_empty());
        drop(hook); // Simulate process death before conversation persistence.

        let lease = manager.acquire_lease(id).unwrap();
        let recovered = SnapshotHook::new(manager.clone(), id, "/not-a-git-worktree", &test_dirs())
            .with_lease(lease);
        assert_eq!(recovered.rewind_points(), points);
        assert!(manager.load_rewind_transaction(id).unwrap().is_none());
    }

    #[test]
    fn pending_rewind_is_committed_when_canonical_conversation_matches_target() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::with_root(dir.path()));
        let id = "rewind-crash-commit";
        let points = vec![rewind_point(1, 1), rewind_point(2, 2)];
        manager
            .save_rewind_ledger(
                id,
                &RewindLedger {
                    version: LEDGER_VERSION,
                    points: points.clone(),
                },
            )
            .unwrap();
        manager
            .save_snapshot(id, &SessionSnapshot::from_conversation(&convo_with(2)))
            .unwrap();

        let lease = manager.acquire_lease(id).unwrap();
        let hook = SnapshotHook::new(manager.clone(), id, "/not-a-git-worktree", &test_dirs())
            .with_lease(lease);
        let target = SessionSnapshot::from_conversation(&convo_with(0));
        let _receipt = hook
            .begin_rewind(&points[0], 0, false, None, Some(target.clone()))
            .unwrap();
        manager.save_snapshot(id, &target).unwrap();
        drop(hook); // Simulate death after conversation commit, before finalization.

        let lease = manager.acquire_lease(id).unwrap();
        let recovered = SnapshotHook::new(manager.clone(), id, "/not-a-git-worktree", &test_dirs())
            .with_lease(lease);
        assert!(recovered.rewind_points().is_empty());
        assert!(manager.load_rewind_transaction(id).unwrap().is_none());
    }

    #[test]
    #[serial_test::serial(atomcode_code_rewind_env)]
    fn pending_code_rewind_restores_workspace_after_interrupted_transaction() {
        // Turn Code Rewind off so the recovered hook reports unavailable.
        let prev = std::env::var("ATOMCODE_CODE_REWIND").ok();
        std::env::set_var("ATOMCODE_CODE_REWIND", "0");
        let worktree = tempfile::tempdir().unwrap();
        git(worktree.path(), &["init", "--quiet"]);
        std::fs::write(worktree.path().join("tracked.txt"), "before\n").unwrap();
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
        let checkpoint = Arc::new(
            WorkspaceCheckpoint::for_session(worktree.path(), "rewind-code-crash", &test_dirs())
                .unwrap(),
        );
        let before = checkpoint.capture().unwrap().unwrap();
        std::fs::write(worktree.path().join("tracked.txt"), "after\n").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        let point = RewindPoint {
            before_tree: Some(before),
            after_tree: Some(after),
            files: vec![super::super::FileChangeSummary {
                path: "tracked.txt".into(),
                additions: 1,
                deletions: 1,
                binary: false,
            }],
            ..rewind_point(1, 1)
        };

        let session_store = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::with_root(session_store.path()));
        manager
            .save_rewind_ledger(
                "rewind-code-crash",
                &RewindLedger {
                    version: LEDGER_VERSION,
                    points: vec![point.clone()],
                },
            )
            .unwrap();
        let lease = manager.acquire_lease("rewind-code-crash").unwrap();
        let hook = SnapshotHook::new(
            manager.clone(),
            "rewind-code-crash",
            worktree.path().to_string_lossy(),
            &test_dirs(),
        );
        hook.rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .checkpoint = Some(checkpoint);
        let hook = hook.with_lease(lease);
        let _receipt = hook.begin_rewind(&point, 0, true, None, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(worktree.path().join("tracked.txt")).unwrap(),
            "before\n"
        );
        drop(hook);

        let lease = manager.acquire_lease("rewind-code-crash").unwrap();
        let recovered = SnapshotHook::new(
            manager.clone(),
            "rewind-code-crash",
            worktree.path().to_string_lossy(),
            &test_dirs(),
        )
        .with_lease(lease);

        assert_eq!(
            std::fs::read_to_string(worktree.path().join("tracked.txt")).unwrap(),
            "after\n"
        );
        assert_eq!(recovered.rewind_points(), vec![point]);
        assert!(recovered
            .code_rewind_unavailable()
            // The KIND, not a substring of its wording. This used to match on
            // "off by default" because the reason was a string; now it is an
            // enum, which is what a caller was always meant to branch on —
            // and a judgement that reads the prose goes red the day somebody
            // rewords it, which is not a defect.
            .is_some_and(|reason| matches!(reason, CodeRewindUnavailable::NotEnabled)));
        assert!(recovered
            .rewind
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .checkpoint
            .is_none());
        match prev {
            Some(v) => std::env::set_var("ATOMCODE_CODE_REWIND", v),
            None => std::env::remove_var("ATOMCODE_CODE_REWIND"),
        }
    }

    fn setup_worktree(name: &str) -> (tempfile::TempDir, Arc<WorkspaceCheckpoint>) {
        let worktree = tempfile::tempdir().unwrap();
        git(worktree.path(), &["init", "--quiet"]);
        std::fs::write(worktree.path().join("f.txt"), "before\n").unwrap();
        git(worktree.path(), &["add", "f.txt"]);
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
        let cp = Arc::new(
            WorkspaceCheckpoint::for_session(worktree.path(), name, &test_dirs()).unwrap(),
        );
        (worktree, cp)
    }

    fn hook_with_points(
        name: &str,
        manager: &Arc<SessionManager>,
        worktree: &std::path::Path,
        cp: Arc<WorkspaceCheckpoint>,
        points: &[RewindPoint],
    ) -> SnapshotHook {
        manager
            .save_rewind_ledger(
                name,
                &RewindLedger {
                    version: LEDGER_VERSION,
                    points: points.to_vec(),
                },
            )
            .unwrap();
        let lease = manager.acquire_lease(name).unwrap();
        let hook = SnapshotHook::new(
            manager.clone(),
            name,
            worktree.to_string_lossy().as_ref(),
            &test_dirs(),
        );
        {
            let mut rewind = hook.rewind.lock().unwrap_or_else(|e| e.into_inner());
            rewind.checkpoint = Some(cp);
            // Looked up in the hook's own store, which is not the one just put in.
            rewind.missing_workspaces.clear();
        }
        hook.with_lease(lease)
    }

    /// A stopped turn has no workspace on record, but those before it do.
    #[test]
    fn a_rewind_past_a_stopped_turn_restores_every_turn_before_it() {
        let (worktree, cp) = setup_worktree("past-a-stopped-turn");
        let write = |name: &str, text: &str| {
            std::fs::write(worktree.path().join(name), text).unwrap();
            cp.capture().unwrap()
        };
        let start = cp.capture().unwrap();
        let first = write("f.txt", "first turn\n");
        let second = write("second.txt", "second turn\n");
        let point = |turn, before: &Option<String>, after: &Option<String>| RewindPoint {
            before_tree: before.clone(),
            after_tree: after.clone(),
            ..rewind_point(turn, turn as usize)
        };
        let points = [
            point(1, &start, &first),
            point(2, &first, &second),
            point(3, &None, &None),
        ];
        let store = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::with_root(store.path()));
        let hook = hook_with_points("stopped", &manager, worktree.path(), cp.clone(), &points);
        let receipt = hook.begin_rewind(&points[0], 0, true, None, None).unwrap();
        hook.commit_rewind(receipt).unwrap();
        let text = std::fs::read_to_string(worktree.path().join("f.txt")).unwrap();
        assert_eq!(text, "before\n");
        assert!(!worktree.path().join("second.txt").exists());
    }

    /// Assert that the recovery ref (`refs/atomcode/recovery/current`) is pinned
    /// by `prepare_restore` and released on every normal transaction-end path
    /// (`commit_rewind`, `compensate_rewind`).
    ///
    /// Failure-arm unpin (the new fix): the two arms of `begin_rewind` that
    /// return an error AFTER `prepare_restore` has already pinned the ref
    /// (`apply_workspace_plan` failure and `replace_rewind_points_locked` failure)
    /// are not exercised here because there is no injection point between
    /// `prepare_restore` (which runs inside `begin_rewind`) and the two failure
    /// arms — the only observable failure conditions require corrupting the store
    /// mid-call, which is not safe in a unit test.  The fix is guarded by code
    /// inspection and by the fact that the same `unpin_recovery_ref` call-site
    /// pattern is used everywhere.  The common-path assertions below provide a
    /// smoke-test that the ref lifecycle is correct end-to-end.
    #[test]
    fn recovery_ref_is_released_after_commit_and_compensate_rewind() {
        // ── helpers ──────────────────────────────────────────────────────────
        fn ref_exists(git_dir: &std::path::Path, refname: &str) -> bool {
            std::process::Command::new("git")
                .arg("--git-dir")
                .arg(git_dir)
                .args(["for-each-ref", "--format=%(refname)", refname])
                .output()
                .map(|o| !o.stdout.is_empty())
                .unwrap_or(false)
        }

        // ── Part 1: commit_rewind releases the recovery ref ──────────────────
        {
            let (worktree, cp) = setup_worktree("ref-lifecycle-commit");
            let git_dir = cp.git_dir_path().to_path_buf();
            let before = cp.capture().unwrap().unwrap();
            std::fs::write(worktree.path().join("f.txt"), "after\n").unwrap();
            let after = cp.capture().unwrap().unwrap();
            let file_change = super::super::FileChangeSummary {
                path: "f.txt".into(),
                additions: 1,
                deletions: 1,
                binary: false,
            };
            let point = RewindPoint {
                before_tree: Some(before),
                after_tree: Some(after),
                files: vec![file_change],
                ..rewind_point(1, 1)
            };
            let session_store = tempfile::tempdir().unwrap();
            let manager = Arc::new(SessionManager::with_root(session_store.path()));
            let hook = hook_with_points(
                "ref-lifecycle-commit",
                &manager,
                worktree.path(),
                cp,
                &[point.clone()],
            );

            let receipt = hook.begin_rewind(&point, 0, true, None, None).unwrap();
            // After begin_rewind the ref must be pinned.
            assert!(
                ref_exists(&git_dir, "refs/atomcode/recovery/current"),
                "recovery ref must be present after prepare_restore"
            );
            hook.commit_rewind(receipt).unwrap();
            // After commit_rewind the ref must be gone.
            assert!(
                !ref_exists(&git_dir, "refs/atomcode/recovery/current"),
                "recovery ref must be absent after commit_rewind"
            );
        }

        // ── Part 2: compensate_rewind releases the recovery ref ───────────────
        {
            let (worktree, cp) = setup_worktree("ref-lifecycle-compensate");
            let git_dir = cp.git_dir_path().to_path_buf();
            let before = cp.capture().unwrap().unwrap();
            std::fs::write(worktree.path().join("f.txt"), "after\n").unwrap();
            let after = cp.capture().unwrap().unwrap();
            let file_change = super::super::FileChangeSummary {
                path: "f.txt".into(),
                additions: 1,
                deletions: 1,
                binary: false,
            };
            let point = RewindPoint {
                before_tree: Some(before),
                after_tree: Some(after),
                files: vec![file_change],
                ..rewind_point(1, 1)
            };
            let session_store = tempfile::tempdir().unwrap();
            let manager = Arc::new(SessionManager::with_root(session_store.path()));
            let hook = hook_with_points(
                "ref-lifecycle-compensate",
                &manager,
                worktree.path(),
                cp,
                &[point.clone()],
            );

            let receipt = hook.begin_rewind(&point, 0, true, None, None).unwrap();
            assert!(
                ref_exists(&git_dir, "refs/atomcode/recovery/current"),
                "recovery ref must be present after prepare_restore"
            );
            hook.compensate_rewind(receipt).unwrap();
            assert!(
                !ref_exists(&git_dir, "refs/atomcode/recovery/current"),
                "recovery ref must be absent after compensate_rewind"
            );
        }
    }

    #[test]
    fn compaction_checkpoint_is_immediately_resumable() {
        let (hook, manager, _dir) = hook("compact-now");
        let snapshot = SessionSnapshot::from_conversation(&convo_with(2));

        CompactionCheckpoint::save(&hook, &snapshot).expect("checkpoint save");

        assert_eq!(manager.load_snapshot("compact-now").unwrap(), snapshot);
    }

    /// A log does not hold the system prompt, and its index does not count it.
    #[tokio::test]
    async fn an_event_session_does_not_count_the_system_prompt() {
        let (_, manager, _dir) = hook("counted");
        let lease = manager.acquire_lease("counted").unwrap();
        let mut meta = SessionMeta::new("counted", "/p", 1);
        meta.owner = StorageOwner::Native;
        manager
            .create_event_session(
                &lease,
                &atomcode_kernel::session::SessionHeader::new("counted"),
                &meta,
            )
            .unwrap();
        let held = vec![Message::user("go"), Message::assistant("ok", vec![])];
        manager
            .append_conversation_change(&lease, &held, 1)
            .unwrap();
        let hook =
            SnapshotHook::new(manager.clone(), "counted", "/p", &test_dirs()).with_lease(lease);
        let mut sent = vec![Message::system("You are a coding agent")];
        sent.extend(held);
        let mut convo = Conversation::new();
        convo.messages = sent;
        let snapshot = SessionSnapshot::from_conversation(&convo);

        hook.turn_complete(
            &convo,
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: 1,
                ..TurnCtx::default()
            },
        )
        .await;
        assert_eq!(manager.read_meta("counted").unwrap().message_count, 2);

        hook.save_compaction(&snapshot).unwrap();
        assert_eq!(manager.read_meta("counted").unwrap().message_count, 2);
    }

    #[test]
    fn leased_compaction_checkpoint_reindexes_meta_and_presentation() {
        use crate::session::{DisplayAnchor, PresentationEntry, PresentationRole};

        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::with_root(dir.path()));
        let id = "compact-sidecars";
        let before = SessionSnapshot::new(vec![
            Message::user("u1"),
            Message::assistant("a1", Vec::new()),
            Message::user("u2"),
            Message::assistant("a2", Vec::new()),
            Message::user("u3"),
            Message::assistant("a3", Vec::new()),
        ]);
        manager.save_snapshot(id, &before).unwrap();
        let stat = |after_message, turn_id| TurnStat {
            after_message,
            position_valid: true,
            turn_id,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 1,
            total_tokens: 1,
            errored: false,
            used_tokens: 1,
            ctx_window: 10,
            model_usage: Vec::new(),
        };
        let mut meta = SessionMeta::new(id, "/p", 1);
        meta.owner = StorageOwner::Native;
        meta.turn_stats = vec![stat(2, 1), stat(4, 2), stat(6, 3)];
        meta.turn_count = 3;
        meta.message_count = 6;
        manager.write_meta(&meta).unwrap();
        manager
            .write_presentation(
                id,
                &PresentationFile {
                    v: crate::session::presentation::PRESENTATION_VERSION,
                    entries: vec![
                        PresentationEntry {
                            anchor: DisplayAnchor::AfterTurn { turn_id: 1 },
                            role: PresentationRole::Assistant,
                            text: "drop".into(),
                        },
                        PresentationEntry {
                            anchor: DisplayAnchor::AfterTurn { turn_id: 2 },
                            role: PresentationRole::Assistant,
                            text: "keep".into(),
                        },
                    ],
                },
            )
            .unwrap();
        let lease = manager.acquire_lease(id).unwrap();
        let hook = SnapshotHook::new(manager.clone(), id, "/p", &test_dirs()).with_lease(lease);
        let after = SessionSnapshot::new(vec![
            Message::user("summary"),
            Message::user("u3"),
            Message::assistant("a3", Vec::new()),
        ]);

        CompactionCheckpoint::save(&hook, &after).unwrap();

        let meta = manager.read_meta(id).unwrap();
        assert_eq!(meta.turn_stats.len(), 2);
        assert_eq!(meta.turn_stats[0].after_message, 1);
        assert_eq!(meta.turn_stats[1].after_message, 3);
        assert_eq!(meta.detached_unattributed_tokens, 1);
        let presentation = manager.read_presentation(id).unwrap();
        assert_eq!(presentation.entries.len(), 1);
        assert_eq!(presentation.entries[0].text, "keep");
    }

    #[test]
    fn leased_compaction_reindexes_from_the_snapshot_read_under_the_manager_lock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::with_root(dir.path()));
        let id = "compact-current-snapshot";
        let before = SessionSnapshot::new(vec![
            Message::user("u1"),
            Message::assistant("a1", Vec::new()),
            Message::user("u2"),
            Message::assistant("a2", Vec::new()),
        ]);
        let concurrent = SessionSnapshot::new(vec![
            Message::user("u1"),
            Message::assistant("a1", Vec::new()),
            Message::user("u2"),
            Message::assistant("a2", Vec::new()),
            Message::user("u3"),
            Message::assistant("a3", Vec::new()),
        ]);
        let compacted = SessionSnapshot::new(vec![
            Message::user("summary"),
            Message::user("u3"),
            Message::assistant("a3", Vec::new()),
        ]);
        let stat = |after_message, turn_id| TurnStat {
            after_message,
            position_valid: true,
            turn_id,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 1,
            total_tokens: 1,
            errored: false,
            used_tokens: 1,
            ctx_window: 10,
            model_usage: Vec::new(),
        };
        let mut meta = SessionMeta::new(id, "/p", 1);
        meta.owner = StorageOwner::Native;
        meta.message_count = 4;
        meta.turn_count = 3;
        meta.turn_stats = vec![stat(2, 1), stat(4, 2), stat(6, 3)];
        let lease = manager.acquire_lease(id).unwrap();
        manager
            .commit_native_import(
                &lease,
                Some(&before),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();

        // Hold the metadata lock after the concurrent writer has read the old
        // aggregate. The compaction can read the old snapshot outside the lock,
        // but must reindex from the writer's committed snapshot once it acquires
        // the lock itself.
        let pause = manager.pause_next_meta_read();
        let writer_manager = manager.clone();
        let writer_lease = lease.clone();
        let writer = std::thread::spawn(move || {
            writer_manager.commit_native_runtime_mutation(
                &writer_lease,
                &concurrent,
                |_current_snapshot, _meta, _presentation| Ok(()),
            )
        });
        pause.wait_until_read();

        let hook = SnapshotHook::new(manager.clone(), id, "/p", &test_dirs()).with_lease(lease);
        let (done_tx, done_rx) = mpsc::channel();
        let compact = std::thread::spawn(move || {
            let result = CompactionCheckpoint::save(&hook, &compacted);
            let _ = done_tx.send(result);
        });
        assert!(
            done_rx.recv_timeout(Duration::from_secs(1)).is_err(),
            "compaction must wait for the concurrent native mutation"
        );
        pause.resume();
        writer.join().unwrap().unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        compact.join().unwrap();

        let stats = manager.read_meta(id).unwrap().turn_stats;
        assert_eq!(stats.len(), 2);
        assert_eq!((stats[0].turn_id, stats[0].after_message), (2, 1));
        assert_eq!((stats[1].turn_id, stats[1].after_message), (3, 3));
    }

    #[test]
    fn uncertain_compaction_commit_is_reported_once() {
        let (hook, _manager, _dir) = hook("uncertain-turn");
        let error = hook.compaction_error(crate::session::SessionStoreError::UncertainCommit {
            id: "uncertain-turn".into(),
            commit_error: "meta replacement failed".into(),
            rollback_errors: vec!["snapshot rollback failed".into()],
        });

        let status = hook.persistence_status();
        assert!(error.to_string().contains("rollback was incomplete"));
        assert!(status
            .take_uncertain_commit()
            .is_some_and(|message| message.contains("rollback was incomplete")));
        assert_eq!(status.take_uncertain_commit(), None);
    }

    fn resp(tool_calls: usize, used: u32) -> Message {
        resp_with_usage(tool_calls, used, 5, used, 0)
    }

    fn resp_with_usage(
        tool_calls: usize,
        prompt: u32,
        completion: u32,
        used: u32,
        ctx_window: u32,
    ) -> Message {
        let calls = (0..tool_calls)
            .map(|i| atomcode_kernel::tool::ToolCall {
                id: format!("c{i}"),
                name: "bash".into(),
                arguments: "{}".into(),
            })
            .collect();
        let mut m = Message::assistant("ok", calls);
        m.meta = Some(MessageMeta {
            used_tokens: used,
            ctx_window,
            tokens: TokenUsage {
                prompt,
                completion,
                cached: 0,
            },
            ..Default::default()
        });
        m
    }

    #[tokio::test]
    async fn saves_loadable_snapshot_and_meta_on_turn_complete() {
        let (h, mgr, _d) = hook("s1");
        h.user_prompt_submit(&mut "go".to_string()).await.unwrap();
        h.on_model_response(&mut resp(2, 1234)).await;
        let convo = convo_with(3);
        h.turn_complete(
            &convo,
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: 7,
                ..TurnCtx::default()
            },
        )
        .await;

        // Snapshot is loadable and holds the conversation.
        let snap = mgr.load_snapshot("s1").unwrap();
        assert_eq!(snap.messages.len(), 3);

        // Meta records the turn + its stat.
        let meta = mgr.read_meta("s1").unwrap();
        assert_eq!(meta.turn_count, 1);
        assert_eq!(meta.message_count, 3);
        assert_eq!(meta.turn_stats.len(), 1);
        let st = &meta.turn_stats[0];
        assert_eq!(st.tool_call_count, 2);
        assert_eq!(st.total_tokens, 1239);
        assert_eq!(st.round_count, 1);
        assert_eq!(st.used_tokens, 1234);
        assert_eq!(st.ctx_window, 0);
        assert_eq!(st.after_message, 3);
        assert_eq!(st.turn_id, 7);
        assert!(!st.errored);
    }

    #[tokio::test]
    async fn turn_complete_auto_names_default_meta_from_first_real_user_message() {
        let (h, mgr, _d) = hook("auto-name");
        let mut convo = Conversation::new();
        convo.push(Message::synthetic_user("[System meta] ignore"));
        convo.push(Message::user("修复恢复会话名称\n补测试"));
        convo.push(Message::assistant("done", Vec::new()));

        h.turn_complete(&convo, &StopReason::Stopped, &TurnCtx::default())
            .await;

        let meta = mgr.read_meta("auto-name").unwrap();
        assert_eq!(meta.name, "修复恢复会话名称");
        assert!(!meta.user_renamed);
        assert!(!meta.ai_named);
    }

    #[tokio::test]
    async fn records_round_count_and_distinct_token_semantics() {
        let (base, mgr, _d) = hook("s1a-stats");
        let h = base.with_model_attribution("provider-a", "model-a");
        h.user_prompt_submit(&mut "go".to_string()).await.unwrap();
        h.on_model_response(&mut resp_with_usage(1, 100, 10, 800, 1_000))
            .await;
        h.on_model_response(&mut resp_with_usage(2, 200, 20, 900, 1_000))
            .await;
        h.turn_complete(&convo_with(3), &StopReason::Stopped, &TurnCtx::default())
            .await;

        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(mgr.meta_path("s1a-stats").unwrap()).unwrap())
                .unwrap();
        let stat = &raw["turn_stats"][0];
        assert_eq!(stat["round_count"], 2);
        assert_eq!(stat["tool_call_count"], 3);
        assert_eq!(stat["total_tokens"], 220);
        assert_eq!(stat["used_tokens"], 900);
        assert_eq!(stat["ctx_window"], 1_000);
        assert_eq!(stat["model_usage"][0]["provider_id"], "provider-a");
        assert_eq!(stat["model_usage"][0]["model_id"], "model-a");
        assert_eq!(stat["model_usage"][0]["tokens"]["input"], 300);
        assert_eq!(stat["model_usage"][0]["tokens"]["output"], 30);
    }

    #[tokio::test]
    async fn model_attribution_can_switch_between_completed_turns() {
        let (base, mgr, _d) = hook("s1a-model-switch");
        let h = base.with_model_attribution("provider-a", "model-a");

        h.user_prompt_submit(&mut "first".to_string())
            .await
            .unwrap();
        h.on_model_response(&mut resp(0, 1)).await;
        h.turn_complete(
            &convo_with(1),
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: 1,
                ..TurnCtx::default()
            },
        )
        .await;

        h.set_model_attribution("provider-b", "model-b");
        h.user_prompt_submit(&mut "second".to_string())
            .await
            .unwrap();
        h.on_model_response(&mut resp(0, 2)).await;
        h.turn_complete(
            &convo_with(2),
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: 2,
                ..TurnCtx::default()
            },
        )
        .await;

        let report =
            crate::session::aggregate_session_cost(&mgr.read_meta("s1a-model-switch").unwrap());
        assert_eq!(report.models.len(), 2);
        assert_eq!(report.models[0].provider_id, "provider-a");
        assert_eq!(report.models[0].model_id, "model-a");
        assert_eq!(report.models[1].provider_id, "provider-b");
        assert_eq!(report.models[1].model_id, "model-b");
    }

    #[tokio::test]
    async fn stamps_live_turn_ids_even_when_turn_stored_no_meta() {
        let (h, mgr, _d) = hook("s1");
        h.user_prompt_submit(&mut "go".to_string()).await.unwrap();
        // The turn died before ANY assistant message was stored — the convo carries
        // no metas, so derive_counters alone would say 0. The live TurnCtx is
        // authoritative: a resume must seed PAST this turn.
        let ctx = TurnCtx {
            turn_id: 7,
            request_id: 12,
            ..Default::default()
        };
        h.turn_complete(&convo_with(1), &StopReason::ProviderError, &ctx)
            .await;
        let snap = mgr.load_snapshot("s1").unwrap();
        assert_eq!(
            snap.turn_counter, 7,
            "ctx.turn_id stamps the high-water mark"
        );
        assert_eq!(snap.request_counter, 12, "ctx.request_id too");
    }

    #[tokio::test]
    async fn marks_errored_for_non_stopped_terminal() {
        let (h, mgr, _d) = hook("s1");
        h.user_prompt_submit(&mut "go".to_string()).await.unwrap();
        h.on_model_response(&mut resp(0, 10)).await;
        h.turn_complete(
            &convo_with(2),
            &StopReason::ProviderError,
            &TurnCtx::default(),
        )
        .await;
        let meta = mgr.read_meta("s1").unwrap();
        assert!(
            meta.turn_stats[0].errored,
            "a ProviderError terminal is errored"
        );
    }

    #[tokio::test]
    async fn accumulates_turn_stats_across_turns() {
        let (h, mgr, _d) = hook("s1");
        for t in 1..=3u32 {
            h.user_prompt_submit(&mut "go".to_string()).await.unwrap();
            h.on_model_response(&mut resp(1, 100 * t)).await;
            h.turn_complete(
                &convo_with(t as usize),
                &StopReason::Stopped,
                &TurnCtx::default(),
            )
            .await;
        }
        let meta = mgr.read_meta("s1").unwrap();
        assert_eq!(meta.turn_count, 3);
        assert_eq!(meta.turn_stats.len(), 3);
        assert_eq!(meta.turn_stats[2].total_tokens, 305);
    }

    #[tokio::test]
    async fn corrupt_meta_read_does_not_clobber_existing_file() {
        let (h, mgr, _d) = hook("s1");
        // Turn 1 writes a good meta.
        h.user_prompt_submit(&mut "go".to_string()).await.unwrap();
        h.on_model_response(&mut resp(0, 1)).await;
        h.turn_complete(&convo_with(1), &StopReason::Stopped, &TurnCtx::default())
            .await;
        // Corrupt the meta on disk → read_meta now returns InvalidData (NOT NotFound).
        std::fs::write(mgr.meta_path("s1").unwrap(), b"not valid json {{{").unwrap();
        // Turn 2 must NOT overwrite the file with a fresh (reset) meta.
        h.user_prompt_submit(&mut "more".to_string()).await.unwrap();
        h.on_model_response(&mut resp(0, 1)).await;
        h.turn_complete(&convo_with(2), &StopReason::Stopped, &TurnCtx::default())
            .await;
        let raw = std::fs::read_to_string(mgr.meta_path("s1").unwrap()).unwrap();
        assert_eq!(
            raw, "not valid json {{{",
            "a non-NotFound read error must not clobber the meta"
        );
        // The snapshot still saved fine — resume is unaffected by the meta read failure.
        assert_eq!(mgr.load_snapshot("s1").unwrap().messages.len(), 2);
    }

    #[tokio::test]
    async fn snapshot_shrink_reindexes_and_keeps_unconverted_usage_stats() {
        let (h, mgr, _d) = hook("s1");
        // Turn 1: a 5-message snapshot → stat at after_message=5.
        h.user_prompt_submit(&mut "go".to_string()).await.unwrap();
        h.on_model_response(&mut resp(0, 1)).await;
        h.turn_complete(&convo_with(5), &StopReason::Stopped, &TurnCtx::default())
            .await;
        // Turn 2: a compaction shrank the snapshot to 2 messages.
        h.user_prompt_submit(&mut "more".to_string()).await.unwrap();
        h.on_model_response(&mut resp(0, 1)).await;
        h.turn_complete(&convo_with(2), &StopReason::Stopped, &TurnCtx::default())
            .await;
        let meta = mgr.read_meta("s1").unwrap();
        assert_eq!(meta.turn_stats.len(), 1, "only the in-range stat remains");
        assert_eq!(meta.detached_unattributed_tokens, 6);
    }

    #[tokio::test]
    async fn shrinking_snapshot_does_not_prune_native_stable_turn_stats_by_position() {
        let (h, mgr, _d) = hook("s1");
        h.user_prompt_submit(&mut "go".to_string()).await.unwrap();
        h.on_model_response(&mut resp(0, 1)).await;
        h.turn_complete(
            &convo_with(5),
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: 1,
                ..TurnCtx::default()
            },
        )
        .await;

        h.user_prompt_submit(&mut "more".to_string()).await.unwrap();
        h.on_model_response(&mut resp(0, 1)).await;
        h.turn_complete(
            &convo_with(2),
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: 2,
                ..TurnCtx::default()
            },
        )
        .await;

        let stats = mgr.read_meta("s1").unwrap().turn_stats;
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].turn_id, 1);
        assert_eq!(stats[0].after_message, 5);
        assert!(stats[0].position_valid);
        assert_eq!(stats[1].turn_id, 2);
    }

    #[tokio::test]
    async fn preserves_user_rename_across_turns() {
        let (h, mgr, _d) = hook("s1");
        // First turn creates the meta.
        h.user_prompt_submit(&mut "go".to_string()).await.unwrap();
        h.on_model_response(&mut resp(0, 1)).await;
        h.turn_complete(&convo_with(1), &StopReason::Stopped, &TurnCtx::default())
            .await;
        // User renames; a later turn must NOT clobber it.
        mgr.rename("s1", "My Work").unwrap();
        h.user_prompt_submit(&mut "more".to_string()).await.unwrap();
        h.on_model_response(&mut resp(0, 1)).await;
        h.turn_complete(&convo_with(2), &StopReason::Stopped, &TurnCtx::default())
            .await;
        let meta = mgr.read_meta("s1").unwrap();
        assert_eq!(meta.name, "My Work");
        assert!(meta.user_renamed);
        assert_eq!(meta.turn_count, 2);
    }

    #[tokio::test]
    async fn leased_turn_complete_preserves_prior_rename_and_presentation_append() {
        turn_complete_preserves_prior_rename_and_presentation_append(false).await;
    }

    #[tokio::test]
    async fn event_turn_complete_updates_only_the_index() {
        turn_complete_preserves_prior_rename_and_presentation_append(true).await;
    }

    async fn turn_complete_preserves_prior_rename_and_presentation_append(event_log: bool) {
        use crate::session::{DisplayAnchor, PresentationEntry, PresentationRole};

        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(SessionManager::with_root(dir.path()));
        let id = "leased-prior-sidecars";
        let mut meta = SessionMeta::new(id, "/proj", 1);
        meta.owner = StorageOwner::Native;
        let lease = mgr.acquire_lease(id).unwrap();
        mgr.commit_native_import(
            &lease,
            Some(&SessionSnapshot::from_conversation(&convo_with(1))),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        let events = event_log.then(|| {
            mgr.open_as_events(&lease).unwrap();
            let path = mgr.events_path(id).unwrap();
            let before = std::fs::read(&path).unwrap();
            (path, before)
        });
        let hook = SnapshotHook::new(mgr.clone(), id, "/proj", &test_dirs()).with_lease(lease);

        mgr.rename(id, "User title").unwrap();
        mgr.append_presentation(
            id,
            PresentationEntry {
                anchor: DisplayAnchor::AtStart,
                role: PresentationRole::Assistant,
                text: "prior append".into(),
            },
        )
        .unwrap();
        hook.turn_complete(&convo_with(2), &StopReason::Stopped, &TurnCtx::default())
            .await;

        let meta = mgr.read_meta(id).unwrap();
        assert_eq!(meta.name, "User title");
        assert!(meta.user_renamed);
        assert_eq!(meta.turn_count, 1);
        let presentation = mgr.read_presentation(id).unwrap();
        assert_eq!(presentation.entries.len(), 1);
        assert_eq!(presentation.entries[0].text, "prior append");
        if let Some((path, before)) = events {
            assert_eq!(std::fs::read(path).unwrap(), before);
            assert!(!mgr.snapshot_path(id).unwrap().exists());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_rename_and_turn_complete_preserve_both_updates() {
        use crate::session::{DisplayAnchor, PresentationEntry, PresentationRole};
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(SessionManager::with_root(dir.path()));
        let id = "concurrent-meta";
        let mut meta = SessionMeta::new(id, "/proj", 1);
        meta.owner = StorageOwner::Native;
        let lease = mgr.acquire_lease(id).unwrap();
        mgr.commit_native_import(
            &lease,
            Some(&SessionSnapshot::from_conversation(&convo_with(1))),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        let hook = SnapshotHook::new(mgr.clone(), id, "/proj", &test_dirs()).with_lease(lease);
        hook.user_prompt_submit(&mut "go".to_string())
            .await
            .unwrap();

        // Pause turn-complete after its fresh locked read. Both sidecar RMWs must
        // wait, then apply to the committed turn instead of being overwritten by it.
        let pause = mgr.pause_next_meta_read();
        let turn = tokio::spawn(async move {
            hook.turn_complete(&convo_with(2), &StopReason::Stopped, &TurnCtx::default())
                .await;
        });
        pause.wait_until_read();

        let rename_mgr = mgr.clone();
        let (renamed_tx, renamed_rx) = mpsc::channel();
        let rename = std::thread::spawn(move || {
            let result = rename_mgr.rename(id, "User title");
            let _ = renamed_tx.send(());
            result
        });
        let append_mgr = mgr.clone();
        let (appended_tx, appended_rx) = mpsc::channel();
        let append = std::thread::spawn(move || {
            let result = append_mgr.append_presentation(
                id,
                PresentationEntry {
                    anchor: DisplayAnchor::AtStart,
                    role: PresentationRole::Assistant,
                    text: "concurrent append".into(),
                },
            );
            let _ = appended_tx.send(());
            result
        });
        let rename_waited = renamed_rx.recv_timeout(Duration::from_secs(1)).is_err();
        let append_waited = appended_rx.recv_timeout(Duration::from_secs(1)).is_err();
        pause.resume();

        turn.await.unwrap();
        rename.join().unwrap().unwrap();
        append.join().unwrap().unwrap();
        assert!(
            rename_waited,
            "rename must wait for the turn meta update lock"
        );
        assert!(
            append_waited,
            "presentation append must wait for the turn sidecar update lock"
        );
        let meta = mgr.read_meta(id).unwrap();
        assert_eq!(meta.name, "User title");
        assert!(meta.user_renamed);
        assert_eq!(meta.turn_count, 1);
        assert_eq!(meta.turn_stats.len(), 1);
        let presentation = mgr.read_presentation(id).unwrap();
        assert_eq!(presentation.entries.len(), 1);
        assert_eq!(presentation.entries[0].text, "concurrent append");
    }

    #[tokio::test]
    async fn turn_start_checkpoints_the_accepted_user_prompt() {
        let (hook, manager, _dir) = hook("inflight-prompt");
        let mut conversation = convo_with(2);

        hook.turn_start(&mut conversation).await;

        assert_eq!(
            manager
                .load_inflight_snapshot("inflight-prompt")
                .unwrap()
                .unwrap()
                .snapshot,
            SessionSnapshot::from_conversation(&conversation)
        );
    }

    #[tokio::test]
    async fn successful_turn_commit_clears_the_inflight_prompt() {
        let (hook, manager, _dir) = hook("inflight-clear");
        let mut conversation = convo_with(1);
        hook.turn_start(&mut conversation).await;

        hook.turn_complete(&conversation, &StopReason::Stopped, &TurnCtx::default())
            .await;

        assert!(!manager.has_inflight_snapshot("inflight-clear"));
        assert_eq!(
            manager.load_snapshot("inflight-clear").unwrap(),
            SessionSnapshot::from_conversation(&conversation)
        );
    }

    #[tokio::test]
    async fn conversation_rewind_point_does_not_require_a_workspace_snapshot() {
        let (hook, manager, _dir) = hook("conversation-rewind");
        let mut conversation = convo_with(1);
        hook.turn_start(&mut conversation).await;

        hook.turn_complete(
            &conversation,
            &StopReason::Stopped,
            &TurnCtx {
                turn_id: 1,
                request_id: 1,
                ..TurnCtx::default()
            },
        )
        .await;

        let points = hook.rewind_points();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].prompt_number, 1);
        assert_eq!(points[0].prompt_preview, "m0");
        assert!(points[0].before_tree.is_none());
        assert!(points[0].after_tree.is_none());
        assert!(points[0].files.is_empty());
        // No workspace to snapshot here — this directory is no Git worktree,
        // and Code Rewind may also be turned off by a test beside this one —
        // and the conversation point is kept all the same.
        assert!(hook.code_rewind_unavailable().is_some());
        assert_eq!(
            manager
                .load_rewind_ledger("conversation-rewind")
                .unwrap()
                .points,
            points
        );
    }

    #[tokio::test]
    async fn failed_unleased_snapshot_save_preserves_the_inflight_prompt() {
        let (hook, manager, _dir) = hook("inflight-save-failure");
        let mut conversation = convo_with(1);
        hook.turn_start(&mut conversation).await;
        std::fs::create_dir(manager.snapshot_path("inflight-save-failure").unwrap()).unwrap();

        hook.turn_complete(&conversation, &StopReason::Stopped, &TurnCtx::default())
            .await;

        assert!(
            manager.has_inflight_snapshot("inflight-save-failure"),
            "the recovery checkpoint must survive a failed canonical save"
        );
    }

    /// Build a SnapshotHook over a real git worktree so the Code Rewind
    /// opt-in path (which calls `WorkspaceCheckpoint::for_session`) succeeds.
    fn make_test_hook_with_worktree(
        id: &str,
    ) -> (
        SnapshotHook,
        Arc<SessionManager>,
        tempfile::TempDir,
        tempfile::TempDir,
    ) {
        let worktree = tempfile::tempdir().unwrap();
        git(worktree.path(), &["init", "--quiet"]);
        // A bare init has no commits; for_session only needs a valid git dir.
        let store_dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(SessionManager::with_root(store_dir.path()));
        let hook = SnapshotHook::new(
            mgr.clone(),
            id,
            worktree.path().to_string_lossy(),
            &test_dirs(),
        );
        (hook, mgr, worktree, store_dir)
    }

    #[test]
    #[serial_test::serial(atomcode_code_rewind_env)]
    fn snapshot_hook_turns_code_rewind_off_when_asked() {
        let prev = std::env::var("ATOMCODE_CODE_REWIND").ok();
        std::env::set_var("ATOMCODE_CODE_REWIND", "0");
        let (hook, _mgr, _worktree, _store) = make_test_hook_with_worktree("hook-turned-off");
        assert_eq!(
            hook.code_rewind_unavailable(),
            Some(CodeRewindUnavailable::NotEnabled),
            "Code Rewind must be off when ATOMCODE_CODE_REWIND=0"
        );
        match prev {
            Some(v) => std::env::set_var("ATOMCODE_CODE_REWIND", v),
            None => std::env::remove_var("ATOMCODE_CODE_REWIND"),
        }
    }

    #[test]
    #[serial_test::serial(atomcode_code_rewind_env)]
    fn snapshot_hook_has_code_rewind_by_default_when_the_bounded_store_builds() {
        let prev = std::env::var("ATOMCODE_CODE_REWIND").ok();
        std::env::remove_var("ATOMCODE_CODE_REWIND");
        let (hook, _mgr, _worktree, _store) = make_test_hook_with_worktree("hook-default-on");
        assert!(
            hook.code_rewind_unavailable().is_none(),
            "Code Rewind must be available by default in a valid worktree"
        );
        match prev {
            Some(v) => std::env::set_var("ATOMCODE_CODE_REWIND", v),
            None => std::env::remove_var("ATOMCODE_CODE_REWIND"),
        }
    }

    #[test]
    fn disabled_reason_does_not_pin_a_stale_version() {
        // The wording moved from a constant onto the enum's `Display`; what
        // the judgement is for did not. A reason that names the release it was
        // written in goes stale the moment the next one ships, and it is read
        // by a person deciding whether to turn it back on.
        assert!(
            !CodeRewindUnavailable::NotEnabled
                .to_string()
                .contains("v5.0.5"),
            "the disabled reason must not pin a version"
        );
    }
}
