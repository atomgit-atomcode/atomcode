//! `SessionManager` — the two-tier on-disk session store + its fast-listing metadata.
//!
//! Pure storage: no kernel coupling beyond serializing the kernel's `SessionSnapshot`.
//! The hooks (snapshot / transcript) and the recall tool call into this; the manager
//! itself does only file IO, so it is fully unit-testable with a temp root.

use atomcode_i18n::product::{t, Msg};
#[cfg(test)]
use std::collections::VecDeque;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(test)]
use std::sync::Barrier;
use std::sync::{Arc, Mutex, OnceLock};

use crate::ProductDirs;
use atomcode_kernel::message::{Message, Role, SessionSnapshot, SNAPSHOT_VERSION};
use atomcode_kernel::session::{LoggedEvent, RewindScope, SeqNo, SessionEvent};
use serde::{de::IgnoredAny, Deserialize, Serialize};

use super::presentation::{
    DisplayAnchor, PresentationEntry, PresentationFile, PresentationRole, MAX_PRESENTATION_BYTES,
};
use super::transcript::{TurnRecord, TurnTimestamp, RECORD_VERSION};

/// Fast-listing metadata for ONE session — read to populate a `/resume` picker WITHOUT
/// parsing the (large) snapshot / transcript files. Persisted as `<id>.meta`.
pub const META_VERSION: u32 = 1;

// These are persistence safety ceilings, not product quotas. They are deliberately
// above normal context-window payloads, but finite so a corrupted/untrusted session file
// cannot force an unbounded allocation before serde gets a chance to reject it.
pub const MAX_SESSION_ID_BYTES: usize = 128;
pub const MAX_META_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
/// Size budget for one todo state, preserving the pre-baseline limit.
pub const MAX_TODO_SIDECAR_BYTES: usize = 256 * 1024;
/// The cache can hold both the current state and a recovery baseline. Each
/// state is bounded separately; reads must allow both without unbounded input.
const MAX_TODO_SIDECAR_FILE_BYTES: usize = 2 * MAX_TODO_SIDECAR_BYTES + 64;
const MAX_REWIND_TRANSACTION_BYTES: usize = MAX_SNAPSHOT_BYTES + MAX_META_BYTES;
const INFLIGHT_SNAPSHOT_VERSION: u32 = 1;
/// How often [`SessionManager::acquire_lease`] retries contention before
/// calling the session in use. A [`SessionManager::lease_is_held`] probe holds
/// the lock for microseconds; a runtime holding the session holds it for
/// minutes, so the retries only ever outlast the former.
const LEASE_PROBE_RETRIES: u32 = 3;
const LEASE_PROBE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(5);

/// Serializable todo-list sidecar. Independent of the transcript so a compaction
/// that drains old turns (including the early todowrite plan call) does not erase
/// the todo state the model (`TodoHook` pre-request anchor) and the vscode panel
/// rely on (issue #1503). Rewinds rebuild this cache from standing log facts and
/// its recovery baseline; message count alone cannot detect staleness because
/// compaction also reduces the conversation size.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct TodoSidecar {
    /// Batch source pointers only; raw guidance remains in the event log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_seqs: Vec<u64>,
    #[serde(default)]
    pub todos: Vec<TodoSidecarItem>,
    /// Conversation message count at write time (informational, not a validity check).
    #[serde(default)]
    pub message_count: usize,
    /// Where the last todo call `todos` already reflects was made. A transcript
    /// that lost its plan to compaction still carries calls; a reader lays only
    /// the ones made after this point over `todos`, so none is applied twice (a
    /// replayed `add` would append its task again). `None` in a sidecar written
    /// before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through: Option<TodoCallPosition>,
    /// The list as it stood before the calls `todos` reflects since it: what an
    /// undo falls back to when the plan itself is no longer in the log (a
    /// converted or compacted session). An undo takes a suffix of turns, so
    /// recovering this one state and re-applying the standing calls is enough.
    /// `None` in a sidecar written before this existed, or one with no earlier
    /// state to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<TodoSidecarBaseline>,
}

/// A recoverable pre-increment state of a [`TodoSidecar`].
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct TodoSidecarBaseline {
    #[serde(default)]
    pub todos: Vec<TodoSidecarItem>,
    #[serde(default)]
    pub through: Option<TodoCallPosition>,
}

/// Where in a session a todo call was made: the kernel turn, the round within it,
/// and the call's index in that round's reply.
///
/// A position, not the call's id: ids are provider-minted and need not be unique
/// (Ollama numbers every reply's calls from `ollama_call_0`). Turn ids never go
/// back — a resumed session seeds its counter from every turn its log holds, the
/// taken-back ones included — so a call made later always sorts after.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct TodoCallPosition {
    pub turn: u64,
    pub round: u32,
    pub index: u32,
}

/// One todo row in the sidecar. `status` uses the canonical strings
/// `pending` / `in_progress` / `completed` (matches the vscode frontend).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct TodoSidecarItem {
    pub content: String,
    pub status: String,
}

pub const MAX_LEGACY_SESSION_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_JSONL_LINE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSONL_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_JSONL_LINES: usize = 1_000_000;
pub const MAX_SNAPSHOT_MESSAGES: usize = 100_000;
pub const MAX_META_TURN_STATS: usize = 100_000;
pub const MAX_STORED_STRING_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_IMAGE_BASE64_BYTES: usize = 32 * 1024 * 1024;
const MAX_RESUME_REPLAY_BYTES: usize = 4096;

pub type SessionResult<T> = Result<T, SessionStoreError>;

#[derive(Debug)]
pub enum SessionStoreError {
    InvalidId {
        id: String,
        reason: &'static str,
    },
    NotFound {
        path: PathBuf,
    },
    SessionInUse {
        id: String,
        path: PathBuf,
    },
    AmbiguousId {
        query: String,
        matches: Vec<CatalogLocation>,
    },
    LeaseMismatch {
        id: String,
        expected: PathBuf,
        actual: PathBuf,
    },
    OwnershipConflict {
        id: String,
        owner: StorageOwner,
        operation: &'static str,
    },
    TooLarge {
        kind: &'static str,
        limit: usize,
        actual: usize,
    },
    FutureSchema {
        kind: &'static str,
        found: u32,
        supported: u32,
    },
    Corrupt {
        kind: &'static str,
        message: String,
    },
    UnsafeFile {
        path: PathBuf,
        reason: &'static str,
    },
    Io {
        path: PathBuf,
        source: io::Error,
    },
    UncertainCommit {
        id: String,
        commit_error: String,
        rollback_errors: Vec<String>,
    },
}

impl SessionStoreError {
    pub fn is_uncertain_commit(&self) -> bool {
        matches!(self, Self::UncertainCommit { .. })
    }

    pub fn kind(&self) -> io::ErrorKind {
        match self {
            Self::InvalidId { .. } => io::ErrorKind::InvalidInput,
            Self::NotFound { .. } => io::ErrorKind::NotFound,
            Self::SessionInUse { .. } => io::ErrorKind::WouldBlock,
            Self::AmbiguousId { .. } | Self::LeaseMismatch { .. } => io::ErrorKind::InvalidInput,
            Self::OwnershipConflict { .. } => io::ErrorKind::PermissionDenied,
            Self::TooLarge { .. }
            | Self::FutureSchema { .. }
            | Self::Corrupt { .. }
            | Self::UnsafeFile { .. } => io::ErrorKind::InvalidData,
            Self::Io { source, .. } => source.kind(),
            Self::UncertainCommit { .. } => io::ErrorKind::Other,
        }
    }
}

impl fmt::Display for SessionStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId { id, reason } => write!(
                f,
                "{}",
                t(Msg::CapInvalidSessionId {
                    id: &format!("{:?}", id),
                    reason: &t(Msg::SessionStoreWords { words: reason })
                })
            ),
            Self::NotFound { path } => write!(
                f,
                "{}",
                t(Msg::CapSessionFileNotFound {
                    path: &path.display().to_string()
                })
            ),
            Self::SessionInUse { id, .. } => {
                write!(
                    f,
                    "{}",
                    t(Msg::RunSessionAlreadyUseAnotherRuntime {
                        id: &format!("{:?}", id)
                    })
                )
            }
            Self::AmbiguousId { query, matches } => write!(
                f,
                "{}",
                t(Msg::CapSessionQueryAmbiguousAcrossLocations {
                    query: &format!("{:?}", query),
                    matches: &matches.len().to_string()
                })
            ),
            Self::LeaseMismatch {
                id,
                expected,
                actual,
            } => write!(
                f,
                "{}",
                t(Msg::CapSessionLeaseBelongsExpected {
                    id: &format!("{:?}", id),
                    actual: &actual.display().to_string(),
                    expected: &expected.display().to_string()
                })
            ),
            Self::OwnershipConflict {
                id,
                owner,
                operation,
            } => write!(
                f,
                "{}",
                t(Msg::CapSessionOwnedNotAllowed {
                    id: &format!("{:?}", id),
                    owner: &format!("{:?}", owner),
                    operation: &operation.to_string()
                })
            ),
            Self::TooLarge {
                kind,
                limit,
                actual,
            } => {
                let over = actual.saturating_sub(*limit);
                // No "the {kind} is" phrasing: many kinds are plural
                // collections. The overflow sentinels report actual == limit,
                // where "(over by 0)" would contradict "over budget".
                if over > 0 {
                    // No unit: some kinds count bytes, others items or lines.
                    write!(
                        f,
                        "{}",
                        t(Msg::CapOverBudgetLimitGotOver {
                            kind: &t(Msg::SessionStoreWords { words: kind }),
                            limit: &limit.to_string(),
                            actual: &actual.to_string(),
                            over: &over.to_string()
                        })
                    )
                } else {
                    write!(
                        f,
                        "{}",
                        t(Msg::CapSizeExceedsAddressableRangeGot {
                            kind: &t(Msg::SessionStoreWords { words: kind }),
                            actual: &actual.to_string()
                        })
                    )
                }
            }
            Self::FutureSchema {
                kind,
                found,
                supported,
            } => {
                write!(
                    f,
                    "{}",
                    t(Msg::CapSchemaVSupportedV {
                        kind: &t(Msg::SessionStoreWords { words: kind }),
                        found: &found.to_string(),
                        supported: &supported.to_string()
                    })
                )
            }
            Self::Corrupt { kind, message } => write!(
                f,
                "{}",
                t(Msg::CapCorrupt {
                    kind: &t(Msg::SessionStoreWords { words: kind }),
                    message: &message.to_string()
                })
            ),
            Self::UnsafeFile { path, reason } => {
                write!(
                    f,
                    "{}",
                    t(Msg::CapUnsafeSessionFile {
                        path: &path.display().to_string(),
                        reason: &t(Msg::SessionStoreWords { words: reason })
                    })
                )
            }
            Self::Io { path, source } => {
                write!(f, "{}: {source}", path.display())?;
                // A bare "Permission denied" names neither the layer that refused
                // nor whose it is — and the fix is different for each.
                if source.kind() == io::ErrorKind::PermissionDenied {
                    if let Some(why) = denied_because(path) {
                        write!(f, " — {why}")?;
                    }
                }
                Ok(())
            }
            Self::UncertainCommit {
                id,
                commit_error,
                rollback_errors,
            } => write!(
                f,
                "{}",
                t(Msg::CapSessionCommitFailedRollbackIncomplete {
                    id: &format!("{:?}", id),
                    commit_error: &commit_error.to_string(),
                    rollback_errors: &rollback_errors.join("; ").to_string()
                })
            ),
        }
    }
}

impl std::error::Error for SessionStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<SessionStoreError> for io::Error {
    fn from(error: SessionStoreError) -> Self {
        io::Error::new(error.kind(), error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogLocation {
    pub id: String,
    pub project_bucket: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogPresence {
    LegacyOnly,
    NativeOnly,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    /// Root identity for an automatic busy-continue fork.
    pub fork_root_id: Option<String>,
    pub project_bucket: String,
    pub working_dir: PathBuf,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub message_count: usize,
    pub turn_count: usize,
    pub presence: CatalogPresence,
    /// Written by a build newer than this one: listed, not resumable here.
    pub needs_newer_version: bool,
    /// How the session was created. Legacy-only sessions read as `Manual`.
    pub origin: SessionOrigin,
    /// The index counts no message and no turn, but the event log records a
    /// prompt: a first turn cut off before it committed (#1851). The
    /// conversation is in the log; only the count, written when a turn
    /// commits, is missing.
    pub unindexed_conversation: bool,
}

/// A preview of a native event session and the delegated sessions it owns.
#[derive(Debug)]
pub struct SessionGcCandidate {
    root: PathBuf,
    members: Vec<GcMember>,
    delegated_root: bool,
    empty_only: bool,
    pub bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct GcMember {
    id: String,
    parent: Option<String>,
    updated_at: i64,
    log_bytes: u64,
    log_modified: Option<std::time::SystemTime>,
}

impl SessionGcCandidate {
    pub fn is_empty_session(&self) -> bool {
        self.empty_only
    }
}

impl CatalogEntry {
    /// Whether there is a conversation to go back to: the index counted one,
    /// or the log holds one the index never counted. Every list, switch and
    /// `--continue` asks this, not `message_count`, so a session whose first
    /// turn was cut off is found and opened like any other.
    pub fn has_conversation(&self) -> bool {
        self.message_count > 0 || self.unindexed_conversation
    }

    /// Whether the original workspace can still be offered for resume. A
    /// missing path (or a file replacing it) is unavailable; transient I/O and
    /// permission errors do not silently hide a person's history.
    ///
    /// Asks the file system every time. A listing of many sessions asks
    /// [`super::WorkingDirs`] instead.
    pub fn working_directory_available(&self) -> bool {
        directory_available(&self.working_dir)
    }

    /// Work done in the background for another conversation: found by id,
    /// but not offered in a picker or to `--continue`.
    pub fn delegated(&self) -> bool {
        self.origin == SessionOrigin::Delegated
    }
}

/// See [`CatalogEntry::working_directory_available`].
pub(super) fn directory_available(dir: &Path) -> bool {
    match fs::metadata(dir) {
        Ok(meta) => meta.is_dir(),
        Err(error) => !matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogDiagnosticKind {
    Io,
    InvalidId,
    UnsafeFile,
    TooLarge,
    FutureSchema,
    Corrupt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogDiagnostic {
    pub project_bucket: Option<String>,
    pub path: PathBuf,
    pub kind: CatalogDiagnosticKind,
    pub message: String,
}

#[derive(Debug, Default, Clone)]
pub struct CatalogScan {
    pub entries: Vec<CatalogEntry>,
    pub diagnostics: Vec<CatalogDiagnostic>,
}

impl CatalogScan {
    pub fn latest(&self) -> Option<&CatalogEntry> {
        self.entries.first()
    }

    pub fn search_name(&self, query: &str) -> Vec<&CatalogEntry> {
        let query = query.to_lowercase();
        self.entries
            .iter()
            .filter(|entry| entry.name.to_lowercase().contains(&query))
            .collect()
    }

    /// Resolve an exact id first, then a safe prefix. Directory order and timestamps
    /// never break ties: every multi-location match is explicitly ambiguous.
    pub fn find(&self, query: &str) -> SessionResult<Option<CatalogEntry>> {
        validate_session_query(query)?;
        let exact: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.id == query)
            .collect();
        if !exact.is_empty() {
            return unique_catalog_match(query, exact);
        }
        unique_catalog_match(
            query,
            self.entries
                .iter()
                .filter(|entry| entry.id.starts_with(query))
                .collect(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageOwner {
    Unconfirmed,
    Legacy,
    Native,
}

impl Default for StorageOwner {
    fn default() -> Self {
        Self::Unconfirmed
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportKind {
    Full,
    MetadataOnly,
    /// Variant a writer we do not know about produced (older recovery tools used
    /// e.g. `snapshot_only`). Without this the whole `.meta` fails to deserialize
    /// and the session disappears from the catalog instead of being listed.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportInfo {
    pub legacy_schema: String,
    /// Empty when the writer did not record a source digest — legacy recovery
    /// tools omitted it, and a required field would drop such sessions.
    #[serde(default)]
    pub source_sha256: String,
    pub importer_version: u32,
    pub kind: ImportKind,
}

/// Durable lineage for an automatic fork created because `--continue` found
/// its source session leased by another runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForkInfo {
    pub root_id: String,
    pub parent_id: String,
    pub forked_at_ms: i64,
    pub base_message_count: u32,
    pub base_turn_count: u32,
}

/// How a session was created. Stored in [`SessionMeta`] so that automated
/// task conversations can be marked in user-facing history pickers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionOrigin {
    /// Started by the user (TUI, webui, CLI). The default for all legacy
    /// sessions that predate this field (`#[serde(default)]`).
    #[default]
    Manual,
    /// Persistent conversation for a scheduled task. Listed with an automation
    /// marker in ordinary pickers and linked from the task's run history.
    Scheduled,
    /// Started in the background to do something for another conversation
    /// (a review, `/bg <task>`), whose result goes back to that conversation.
    /// Not one of the person's conversations: pickers and `--continue` leave it
    /// out ([`CatalogEntry::delegated`]), but it opens by id — its exit hint
    /// names it when it did not finish — and becomes `Manual` once a person
    /// takes it up. Unlike a team member's session it has no `parent`: it is a
    /// runtime of its own, and resumes on its own.
    Delegated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMeta {
    /// `.meta` SCHEMA VERSION — the forward-compat seam (`.snapshot` has
    /// `SNAPSHOT_VERSION`; this file format was missing one). New files write 1; a
    /// pre-version file reads as 0 (`serde(default)`). Evolution rule: additive
    /// fields stay at the same `v` (with their own `serde(default)`); a breaking
    /// change bumps it and the reader branches.
    #[serde(default)]
    pub v: u32,
    pub id: String,
    /// Display title — auto by default, set by a user `/rename` (then `user_renamed`).
    pub name: String,
    #[serde(default)]
    pub user_renamed: bool,
    /// True once the session titler has assigned `name`. Kept separate from
    /// `user_renamed` so a resumed session does not run the one-shot namer again.
    #[serde(default)]
    pub ai_named: bool,
    /// `name` came back after the runtime that asked for it had ended, so the
    /// log holds no `Titled` fact for it yet. The next open records one
    /// ([`SessionManager::name_late`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub name_unlogged: bool,
    /// Durable storage authority. Missing on pre-S2 metadata, which must be
    /// resolved under the session lease instead of guessed by readers.
    #[serde(default)]
    pub owner: StorageOwner,
    /// Provenance of a committed legacy cutover. Fresh native sessions leave it
    /// empty; it is deliberately independent from `owner`.
    #[serde(default)]
    pub import_info: Option<ImportInfo>,
    /// Automatic busy-continue fork provenance. This is deliberately separate
    /// from `import_info`, which only describes legacy-format cutover.
    #[serde(default)]
    pub fork_info: Option<ForkInfo>,
    pub working_dir: String,
    /// epoch MILLISECONDS, UTC.
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub turn_count: u32,
    #[serde(default)]
    pub message_count: u32,
    /// Per-turn stats so a resume can re-render the `✓ … tokens` dividers without
    /// replaying the model. (Kernel A4 could fold these into `SessionSnapshot`; until
    /// then they live here, where wall-clock `duration_ms` belongs anyway.)
    #[serde(default)]
    pub turn_stats: Vec<TurnStat>,
    /// Provider usage without a live turn position: calls outside the primary
    /// loop (subagents, review, LLM compaction) plus usage archived when
    /// undo/compaction removes the corresponding turn divider.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detached_model_usage: Vec<ModelUsageStat>,
    /// Legacy usage moved out of turn stats when undo/compaction removes the
    /// corresponding presentation turn. It remains billable but cannot be
    /// attributed to a provider/model written by older metadata.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub detached_unattributed_tokens: u64,
    /// How this session was created. Defaults to [`SessionOrigin::Manual`] so
    /// that sessions written before this field existed deserialize correctly.
    #[serde(default)]
    pub origin: SessionOrigin,
    /// The session-format version of the last build that wrote this session's
    /// log and index — what a catalog reads to tell that a session needs a newer
    /// build without opening its log (`docs/adr/0024` §16). Zero for a session
    /// stored as a snapshot.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub format_version: u32,
    /// The session this one was delegated from — a team member's lead, a task
    /// child's parent — by its session id. Such a session is kept under its
    /// parent: no catalog, picker or `--continue` offers it on its own, and it
    /// is found through [`SessionManager::children`] (`docs/adr/0024` §11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

impl SessionMeta {
    /// Fresh metadata for a new session — auto-named `session-<id>`, both timestamps
    /// `now_ms`, empty stats.
    pub fn new(id: impl Into<String>, working_dir: impl Into<String>, now_ms: i64) -> Self {
        let id = id.into();
        Self {
            v: META_VERSION,
            name: format!("session-{id}"),
            id,
            user_renamed: false,
            ai_named: false,
            name_unlogged: false,
            owner: StorageOwner::Unconfirmed,
            import_info: None,
            fork_info: None,
            working_dir: working_dir.into(),
            created_at: now_ms,
            updated_at: now_ms,
            turn_count: 0,
            message_count: 0,
            turn_stats: Vec::new(),
            detached_model_usage: Vec::new(),
            detached_unattributed_tokens: 0,
            origin: SessionOrigin::Manual,
            format_version: 0,
            parent: None,
        }
    }

    /// Whether a build older than the one that last wrote this session.
    pub fn needs_newer_version(&self) -> bool {
        self.format_version > atomcode_kernel::session::SESSION_FORMAT_VERSION
    }

    /// Remove turn stats selected by `predicate` while preserving their usage
    /// in the position-independent cost ledger.
    pub fn archive_turn_stats_where(
        &mut self,
        mut predicate: impl FnMut(&TurnStat) -> bool,
    ) -> Vec<TurnStat> {
        let mut retained = Vec::with_capacity(self.turn_stats.len());
        let mut archived = Vec::new();
        for turn in std::mem::take(&mut self.turn_stats) {
            if !predicate(&turn) {
                retained.push(turn);
                continue;
            }
            if turn.model_usage.is_empty() {
                self.detached_unattributed_tokens = self
                    .detached_unattributed_tokens
                    .saturating_add(u64::from(turn.total_tokens));
            } else {
                for usage in &turn.model_usage {
                    merge_model_usage(&mut self.detached_model_usage, usage.clone());
                }
            }
            archived.push(turn);
        }
        self.turn_stats = retained;
        archived
    }

    /// Reverse only the cost-ledger contribution made by
    /// [`archive_turn_stats_where`]. Concurrent detached usage remains intact.
    pub fn remove_archived_turn_usage(&mut self, archived: &[TurnStat]) {
        for turn in archived {
            if turn.model_usage.is_empty() {
                self.detached_unattributed_tokens = self
                    .detached_unattributed_tokens
                    .saturating_sub(u64::from(turn.total_tokens));
            } else {
                for usage in &turn.model_usage {
                    subtract_model_usage(&mut self.detached_model_usage, usage);
                }
            }
        }
    }

    /// Whether a stored title is an untouched/generated placeholder that may be
    /// replaced by a deterministic first-prompt fallback.
    pub fn name_needs_fallback(name: &str, session_id: &str) -> bool {
        let name = name.trim_start();
        let generated_session_name = name.strip_prefix("session-").is_some_and(|suffix| {
            suffix == session_id
                || (suffix.len() >= 10 && suffix.bytes().all(|byte| byte.is_ascii_digit()))
        });
        name == "default"
            || generated_session_name
            || crate::attachment_prompt::strip_leading_image_markers(name) != name
    }

    /// Replace an untouched placeholder with the first real user prompt.
    /// This is the durable fallback when optional AI title generation is
    /// disabled or fails; it deliberately leaves `ai_named` false so a later
    /// generated title may still refine the name.
    pub fn auto_name_from_messages(&mut self, messages: &[Message]) {
        if self.user_renamed || self.ai_named || !Self::name_needs_fallback(&self.name, &self.id) {
            return;
        }
        let Some(text) = messages
            .iter()
            .filter(|message| {
                message.role == Role::User
                    && !message.synthetic
                    && !crate::reminder::is_system_reminder(&message.text)
            })
            .find_map(|message| crate::attachment_prompt::prompt_for_name(&message.text))
        else {
            return;
        };
        let name: String = text
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .take(40)
            .collect();
        let name = name.trim();
        if !name.is_empty() {
            self.name = name.to_string();
        }
    }
}

/// Complete native session state for driver/API readers. Keeping the three
/// persisted artifacts together prevents consumers from inventing different
/// missing-file or ownership fallback rules.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedSession {
    pub meta: SessionMeta,
    pub snapshot: SessionSnapshot,
    pub presentation: PresentationFile,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NativeSessionRepairOutcome {
    Healthy(LoadedSession),
    RepairableMissingPresentation {
        meta: SessionMeta,
        snapshot: SessionSnapshot,
    },
    Repaired(LoadedSession),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct InflightSnapshot {
    version: u32,
    replay_safe: bool,
    pub(super) snapshot: SessionSnapshot,
}

/// A resume retracted an accepted-but-unanswered prompt and handed it to the
/// runtime; this marker says the replayed turn may not have landed yet.
///
/// The prompt itself stays in the event log (a rewind is a projection fact, not
/// a deletion). The marker only makes the *retraction* retryable: without it a
/// second death before the replay started would leave the prompt hidden from
/// the projection with nothing left to hand back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ResumeReplay {
    /// The `TurnStart` the resume rewind took back.
    pub to: SeqNo,
    /// The turn whose accepted prompt is waiting to be replayed.
    pub turn: u64,
    /// The exact `Rewound` this resume committed, once it has. Without it a
    /// user's own undo with the same `to` would be mistaken for ours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewound: Option<SeqNo>,
}

/// What [`SessionManager::prepare_resume_replay`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrepareResumeReplay {
    /// The marker/rewind is in place, or there was nothing to retract; the
    /// runtime may send the prompt.
    Prepared,
    /// The conversation moved on (the prompt was already replayed, or the
    /// marked turn is no longer unanswered); do not send it.
    Obsolete,
}

/// What a [`ResumeReplay`] marker means against the log that holds it.
enum PendingReplay {
    /// The rewind is in the log, no later turn exists, and the prompt is still
    /// there to hand back.
    StillWaiting(Box<Message>),
    /// A turn after the rewind exists: the replay was accepted (or the person
    /// moved on), so the marker has done its job.
    Started,
    /// The marker no longer matches the log (its rewind was rolled back, or the
    /// prompt is gone); the normal resume path decides what to do.
    Stale,
}

/// Whether a prompt found in the log is the one the runtime holds. The two are
/// built from the same `UserMessage` fact, so text and images decide it.
fn same_accepted_prompt(pending: &Message, logged: &Message) -> bool {
    pending.text == logged.text && pending.images == logged.images
}

fn pending_replay_prompt(events: &[LoggedEvent], replay: &ResumeReplay) -> PendingReplay {
    // The marker names positions in the log, and the log projects in file order;
    // a sequence number only names one. Walk that order here for the same reason
    // `unanswered_at` does, so the two cannot disagree about where the retracted
    // turn starts and ends when records are not numbered in file order.
    let Some(rewound_at) = events.iter().position(|logged| {
        replay.rewound == Some(logged.seq)
            && matches!(
                &logged.event,
                SessionEvent::Rewound { to, scope, .. }
                    if *to == replay.to && scope.takes_back_conversation()
            )
    }) else {
        return PendingReplay::Stale;
    };
    let after = &events[rewound_at + 1..];
    let Some((start, turn)) = super::events::turn_start_at(events, replay.to) else {
        return PendingReplay::Stale;
    };
    if turn != replay.turn || start >= rewound_at {
        return PendingReplay::Stale;
    }
    // A later user rewind that reaches this turn retires the prompt, even though
    // our own rewind is still in the log. The turn it reaches is the `TurnStart`
    // at its position in the log, not the smallest sequence: a later record may
    // carry a smaller number, and comparing numbers would call that rewind an
    // earlier one. A rewind whose turn is not in the log cannot be shown to spare
    // the prompt, so it retires it too.
    let later_rewinds: BTreeSet<SeqNo> = after
        .iter()
        .filter_map(|logged| match &logged.event {
            SessionEvent::Rewound { to, scope, .. } if scope.takes_back_conversation() => Some(*to),
            _ => None,
        })
        .collect();
    if !later_rewinds.is_empty() {
        // `turn_start_at` resolves a sequence to the first record that carries
        // it; looking each later rewind up from the front of the log would make
        // this quadratic on a log with many rewinds. Resolve them all in one
        // pass. A sequence whose first record is not a `TurnStart` still
        // resolves to none, exactly as `turn_start_at` does.
        let mut first_position: HashMap<SeqNo, usize> = HashMap::new();
        for (position, logged) in events.iter().enumerate() {
            if later_rewinds.contains(&logged.seq) {
                first_position.entry(logged.seq).or_insert(position);
            }
        }
        let turn_start = |seq: SeqNo| {
            first_position.get(&seq).and_then(|&position| {
                matches!(events[position].event, SessionEvent::TurnStart { .. }).then_some(position)
            })
        };
        if later_rewinds
            .iter()
            .any(|to| turn_start(*to).is_none_or(|position| position <= start))
        {
            return PendingReplay::Stale;
        }
    }
    // Wider than `unanswered_prompt` on purpose: the question here is not
    // whether the prompt still waits for an answer, but whether anything
    // happened after the retraction. Any later turn means the replay was
    // accepted or the person moved on, and the marker has done its job.
    if after
        .iter()
        .any(|logged| matches!(logged.event, SessionEvent::TurnStart { .. }))
    {
        return PendingReplay::Started;
    }
    let mut prompt = None;
    for logged in &events[start + 1..rewound_at] {
        let SessionEvent::UserMessage { turn, text, images } = &logged.event else {
            continue;
        };
        if *turn != replay.turn {
            continue;
        }
        if prompt.is_some() {
            return PendingReplay::Stale;
        }
        prompt = Some(if images.is_empty() {
            Message::user(text)
        } else {
            Message::user_with_images(text, images.clone())
        });
    }
    prompt.map_or(PendingReplay::Stale, |prompt| {
        PendingReplay::StillWaiting(Box::new(prompt))
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum NativeImportCommitOutcome {
    Committed(SessionMeta),
    Conflict {
        meta: SessionMeta,
        snapshot: Option<SessionSnapshot>,
        presentation: Option<PresentationFile>,
    },
}

/// Minimal, core-free view of a historical `<id>.json`. Unknown fields, including
/// the full conversation, are streamed past by serde instead of entering catalog memory.
#[derive(Clone, Deserialize)]
struct LegacyCatalogMeta {
    id: String,
    name: String,
    working_dir: PathBuf,
    created_at: u64,
    updated_at: u64,
    messages: Vec<IgnoredAny>,
    #[serde(default)]
    turn_stats: Vec<IgnoredAny>,
}

#[derive(Default)]
struct CatalogAggregate {
    native: Option<SessionMeta>,
    legacy: Option<LegacyCatalogMeta>,
    unindexed_conversation: bool,
}

/// One completed turn's stats — drives a resume-time `✓ … tokens` divider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnStat {
    /// Legacy mutable message-position anchor. Kept during the transition for old
    /// metadata/readers; native ownership and pruning decisions use `turn_id`.
    #[serde(default)]
    pub after_message: usize,
    /// Whether `after_message` belongs to the authoritative native snapshot's
    /// coordinate space. Metadata-only legacy imports retain accounting data but
    /// set this false because their offsets came from a different message history.
    #[serde(default = "default_true")]
    pub position_valid: bool,
    /// Stable kernel turn identity. `0` means an old meta that predates S1d and must
    /// be converted by the compatibility importer before native cutover.
    #[serde(default)]
    pub turn_id: u64,
    /// LLM round-trips within this completed user turn. Named `round_count` to avoid
    /// confusing it with [`SessionMeta::turn_count`] (completed user turns).
    #[serde(default)]
    pub round_count: u32,
    pub tool_call_count: u32,
    pub duration_ms: u64,
    /// Prompt + completion tokens from the final model request in this turn — the
    /// same value the live turn divider displays.
    pub total_tokens: u32,
    #[serde(default)]
    pub errored: bool,
    /// Prompt/context occupancy reported by the final model request.
    #[serde(default)]
    pub used_tokens: u32,
    /// Model context-window size paired with `used_tokens`.
    #[serde(default)]
    pub ctx_window: u32,
    /// Per-model usage produced during this turn. Empty for metadata written
    /// before model attribution was introduced; readers must keep that legacy
    /// total under "unattributed" rather than assigning it to the active model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_usage: Vec<ModelUsageStat>,
}

fn default_true() -> bool {
    true
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenBreakdown {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cached_input: u64,
}

impl TokenBreakdown {
    pub fn total(self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cached_input)
    }

    fn add_assign(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cached_input = self.cached_input.saturating_add(other.cached_input);
    }

    fn sub_assign(&mut self, other: Self) {
        self.input = self.input.saturating_sub(other.input);
        self.output = self.output.saturating_sub(other.output);
        self.cached_input = self.cached_input.saturating_sub(other.cached_input);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelUsageStat {
    pub provider_id: String,
    pub model_id: String,
    pub tokens: TokenBreakdown,
}

/// Session-scoped writer for model calls that run outside the primary agent
/// lifecycle hooks. It uses the metadata lock for cross-task/process safety and
/// deliberately does not mutate turn/message counters.
#[derive(Clone)]
pub struct DetachedUsageRecorder {
    manager: Arc<SessionManager>,
    session_id: String,
    provider_id: String,
    model_id: String,
    persistence_status: Option<super::snapshot::SnapshotPersistenceStatus>,
}

impl DetachedUsageRecorder {
    pub fn new(
        manager: Arc<SessionManager>,
        session_id: impl Into<String>,
        provider_id: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Self {
        Self {
            manager,
            session_id: session_id.into(),
            provider_id: provider_id.into(),
            model_id: model_id.into(),
            persistence_status: None,
        }
    }

    pub fn with_persistence_status(
        mut self,
        status: super::snapshot::SnapshotPersistenceStatus,
    ) -> Self {
        self.persistence_status = Some(status);
        self
    }

    pub fn record(&self, tokens: TokenBreakdown) -> SessionResult<()> {
        if tokens.total() == 0 {
            return Ok(());
        }
        let result = self.manager.update_meta(&self.session_id, |meta| {
            merge_model_usage(
                &mut meta.detached_model_usage,
                ModelUsageStat {
                    provider_id: self.provider_id.clone(),
                    model_id: self.model_id.clone(),
                    tokens,
                },
            );
        });
        if let Err(error) = &result {
            if let Some(status) = &self.persistence_status {
                status.report_cost_warning(
                    t(Msg::CapModelUsageNotPersistedCostIncomplete {
                        error: &error.to_string(),
                    })
                    .into_owned(),
                );
            }
        }
        result
    }
}

fn merge_model_usage(records: &mut Vec<ModelUsageStat>, usage: ModelUsageStat) {
    if let Some(existing) = records.iter_mut().find(|existing| {
        existing.provider_id == usage.provider_id && existing.model_id == usage.model_id
    }) {
        existing.tokens.add_assign(usage.tokens);
    } else {
        records.push(usage);
    }
}

fn subtract_model_usage(records: &mut Vec<ModelUsageStat>, usage: &ModelUsageStat) {
    if let Some(existing) = records.iter_mut().find(|existing| {
        existing.provider_id == usage.provider_id && existing.model_id == usage.model_id
    }) {
        existing.tokens.sub_assign(usage.tokens);
    }
    records.retain(|record| record.tokens.total() > 0);
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelCostSummary {
    pub provider_id: String,
    pub model_id: String,
    pub tokens: TokenBreakdown,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionCostReport {
    pub models: Vec<ModelCostSummary>,
    pub unattributed_tokens: u64,
    pub total_tokens: u64,
}

pub fn aggregate_session_cost(meta: &SessionMeta) -> SessionCostReport {
    use std::collections::BTreeMap;

    let mut grouped: BTreeMap<(String, String), TokenBreakdown> = BTreeMap::new();
    let mut unattributed_tokens = meta.detached_unattributed_tokens;

    let mut add_usage = |usage: &ModelUsageStat| {
        let entry = grouped
            .entry((usage.provider_id.clone(), usage.model_id.clone()))
            .or_default();
        entry.add_assign(usage.tokens);
    };

    for turn in &meta.turn_stats {
        if turn.model_usage.is_empty() {
            unattributed_tokens = unattributed_tokens.saturating_add(u64::from(turn.total_tokens));
            continue;
        }
        for usage in &turn.model_usage {
            add_usage(usage);
        }
    }
    for usage in &meta.detached_model_usage {
        add_usage(usage);
    }

    let models: Vec<_> = grouped
        .into_iter()
        .map(|((provider_id, model_id), tokens)| ModelCostSummary {
            provider_id,
            model_id,
            tokens,
        })
        .collect();
    let attributed_total = models.iter().fold(0_u64, |total, model| {
        total.saturating_add(model.tokens.total())
    });
    let total_tokens = attributed_total.saturating_add(unattributed_tokens);
    SessionCostReport {
        models,
        unattributed_tokens,
        total_tokens,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MetaFingerprint {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    modified: (i64, i64),
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(unix)]
    mode: u32,
    #[cfg(unix)]
    owner: (u32, u32),
    #[cfg(unix)]
    len: u64,
}

impl MetaFingerprint {
    #[cfg(unix)]
    fn from_metadata(metadata: &fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;

        Some(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            mode: metadata.mode(),
            owner: (metadata.uid(), metadata.gid()),
            len: metadata.len(),
        })
    }

    #[cfg(not(unix))]
    fn from_metadata(_metadata: &fs::Metadata) -> Option<Self> {
        // Portable metadata cannot distinguish equal-size replacements or
        // access control changes. Reopen and parse these files on each scan.
        None
    }
}

/// One parsed catalog [`SessionMeta`] plus the identity of the file it came from.
struct CachedMeta {
    fingerprint: MetaFingerprint,
    meta: SessionMeta,
}

/// The per-project session store at `$ATOMCODE_HOME/sessions/<project_hash>/`.
pub struct SessionManager {
    root: PathBuf,
    /// Parsed `.meta` / `.index` files, keyed by path. See [`CachedMeta`].
    meta_cache: Mutex<HashMap<PathBuf, CachedMeta>>,
    #[cfg(test)]
    meta_read_pause: Mutex<Option<Arc<MetaReadPause>>>,
    /// Pauses list-time reads right after the bytes are parsed, before the
    /// parse is cached. Test-only; exercises a rename between read and insert.
    #[cfg(test)]
    meta_scan_pause: Mutex<Option<Arc<MetaReadPause>>>,
    #[cfg(test)]
    log_read_pause: Mutex<Option<Arc<MetaReadPause>>>,
    #[cfg(test)]
    commit_write_faults: Mutex<VecDeque<CommitWriteFault>>,
    #[cfg(test)]
    commit_write_log: Mutex<Vec<CommitArtifact>>,
    /// Counts list-time meta reads that missed the cache. Test-only.
    #[cfg(test)]
    meta_scan_reads: AtomicUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitArtifact {
    Snapshot,
    Presentation,
    Meta,
}

struct CommitReplacement {
    artifact: CommitArtifact,
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Vec<u8>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitFaultTiming {
    BeforeReplace,
    AfterReplace,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CommitWriteFault {
    artifact: CommitArtifact,
    timing: CommitFaultTiming,
}

/// A cloneable RAII claim on one active session. The OS releases the advisory
/// lock when the last clone closes, including after process termination.
#[derive(Clone)]
pub struct SessionLease {
    inner: Arc<SessionLeaseInner>,
}

impl SessionLease {
    pub fn id(&self) -> &str {
        &self.inner.id
    }
}

impl fmt::Debug for SessionLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionLease")
            .field("id", &self.inner.id)
            .field("path", &self.inner.path)
            .finish_non_exhaustive()
    }
}

/// How an acquired lease keeps other runtimes out.
///
/// `flock` is the natural choice: the kernel drops it when the process dies, so
/// a crash leaves nothing to clean up. Android's shared storage (FUSE) does not
/// implement it and answers `ENOSYS` — and because the Android host pins the
/// session root to the shared workspace, that made *every* session creation
/// fail outright the moment all-files access was granted.
///
/// The directory fallback keeps the same guarantee using a primitive every
/// filesystem has: `mkdir` is atomic, and the owner pid written inside lets a
/// later runtime take over a lock whose owner is gone.
enum LeaseLock {
    Flock(File),
    Dir(PathBuf),
}

struct SessionLeaseInner {
    id: String,
    path: PathBuf,
    lock: LeaseLock,
    deleted: AtomicBool,
}

impl Drop for SessionLeaseInner {
    fn drop(&mut self) {
        // No clone can still use this lease. Unlink before unlocking, so
        // another owner can never have its lock file removed by this drop.
        if *self.deleted.get_mut() {
            remove_session_lock(&self.path);
        }
        match &self.lock {
            LeaseLock::Flock(file) => {
                let _ = fs2::FileExt::unlock(file);
            }
            LeaseLock::Dir(dir) => {
                release_lock_dir(dir);
            }
        }
    }
}

#[cfg(test)]
pub(crate) struct MetaReadPause {
    entered: Barrier,
    resume: Barrier,
}

#[cfg(test)]
impl MetaReadPause {
    pub(crate) fn wait_until_read(&self) {
        self.entered.wait();
    }

    pub(crate) fn resume(&self) {
        self.resume.wait();
    }
}

impl SessionManager {
    /// The one directory under [`sessions_root`](Self::sessions_root) that is
    /// not a project bucket: the coding runtime's event journal, kept beside
    /// the native store and apart from its files so neither writer ever reads
    /// the other's as its own. The catalog passes over it.
    ///
    /// Named here, and used by the runtime that writes it, so the directory and
    /// the scanner that must not mistake it for a bucket cannot disagree.
    pub const JOURNAL_DIR: &'static str = "harness";

    /// Whether `path` is an event-journal file rather than one of this store's.
    ///
    /// Journals were not always kept under [`Self::JOURNAL_DIR`]: the coding
    /// runtime before 2026-09-16, and the harness launchers (`harness`, `atui`),
    /// wrote `<id>.jsonl` straight into project buckets. Hundreds of those are on
    /// disk, and a reader of native files — `recall`, the catalog — must pass over
    /// them rather than call its own file corrupt. Recognised by the first record,
    /// which no native file shares: a journal header (`{"header":…}`), or, in
    /// journals older than headers, a sequenced event (`{"seq":…,"event":…}`).
    /// Not a regular file, or unreadable, is `false`: the caller's own checks
    /// report those.
    pub fn is_journal_file(path: &Path) -> bool {
        let Ok(file) = open_read_file(path) else {
            return false;
        };
        let mut first = Vec::new();
        if BufReader::new(file)
            .take(MAX_JSONL_LINE_BYTES as u64)
            .read_until(b'\n', &mut first)
            .is_err()
        {
            return false;
        }
        let Ok(serde_json::Value::Object(record)) = serde_json::from_slice(&first) else {
            return false;
        };
        !record.contains_key("turn_id")
            && (record.contains_key("header")
                || (record.contains_key("event") && record.contains_key("seq")))
    }

    /// Where session history lives: `<user tree>/sessions`, or the root the host
    /// pinned on its [`ProductDirs`].
    ///
    /// This used to read a process-global pinned by whichever host started first,
    /// so one Android host could move the sessions root of every runtime in the
    /// process. It is host-supplied data now, like the rest of the tree.
    pub fn sessions_root(dirs: &ProductDirs) -> PathBuf {
        dirs.sessions_root()
    }

    /// Copy the pre-v4.16 macOS session tree into the canonical sessions root.
    /// An initialized canonical root is never modified.
    pub fn migrate_from_legacy(dirs: &ProductDirs) -> SessionResult<usize> {
        #[cfg(target_os = "macos")]
        {
            let Some(legacy_root) =
                dirs::data_local_dir().map(|path| path.join("atomcode").join("sessions"))
            else {
                return Ok(0);
            };
            migrate_sessions_from(&legacy_root, &Self::sessions_root(dirs))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = dirs;
            Ok(0)
        }
    }

    /// The store for `working_dir`'s project — `<user tree>/sessions/<project_hash>`,
    /// the SAME bucket production uses (so old `<id>.json` and new `<id>.snapshot`
    /// sessions of the same project land together).
    pub fn for_project(working_dir: &Path, dirs: &ProductDirs) -> Self {
        let root = Self::sessions_root(dirs).join(Self::project_hash(working_dir, dirs));
        Self {
            root,
            meta_cache: Mutex::new(HashMap::new()),
            #[cfg(test)]
            meta_read_pause: Mutex::new(None),
            #[cfg(test)]
            meta_scan_pause: Mutex::new(None),
            #[cfg(test)]
            log_read_pause: Mutex::new(None),
            #[cfg(test)]
            commit_write_faults: Mutex::new(VecDeque::new()),
            #[cfg(test)]
            commit_write_log: Mutex::new(Vec::new()),
            #[cfg(test)]
            meta_scan_reads: AtomicUsize::new(0),
        }
    }

    /// Point the store at an explicit directory (tests / custom layouts).
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            meta_cache: Mutex::new(HashMap::new()),
            #[cfg(test)]
            meta_read_pause: Mutex::new(None),
            #[cfg(test)]
            meta_scan_pause: Mutex::new(None),
            #[cfg(test)]
            log_read_pause: Mutex::new(None),
            #[cfg(test)]
            commit_write_faults: Mutex::new(VecDeque::new()),
            #[cfg(test)]
            commit_write_log: Mutex::new(Vec::new()),
            #[cfg(test)]
            meta_scan_reads: AtomicUsize::new(0),
        }
    }

    /// The store's root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The bucket a project's sessions live in.
    ///
    /// Prefers the persistent marker written by [`Self::ensure_project_marker`]
    /// (`<project dir>/local/id`), falling back to the path hash for a
    /// project that has no marker yet — the pre-marker default. The marker is
    /// what survives a folder RENAME: it travels with the folder and holds the
    /// bucket the sessions are actually in, whereas the path hash changes with
    /// the path and would orphan them. A marker whose content is not a valid
    /// bucket id is ignored. (Project-scoped MCP trust keys on the path via its
    /// own `mcp::registry::project_trust_key`, deliberately NOT this — a renamed
    /// folder re-confirming trust is the safer boundary.)
    pub fn project_hash(working_dir: &Path, dirs: &ProductDirs) -> String {
        if let Ok(content) = fs::read_to_string(Self::project_marker_path(working_dir, dirs)) {
            let id = content.trim();
            if valid_project_bucket(id) {
                return id.to_string();
            }
        }
        atomcode_config::util::stable_project_hash(working_dir)
    }

    /// The pin file: `<project dir>/local/id`. In the already git-ignored
    /// machine-local dir (see `memory::MemoryStore::local`), so it never reaches
    /// version control and moves with the folder on a rename.
    fn project_marker_path(working_dir: &Path, dirs: &ProductDirs) -> PathBuf {
        dirs.project(working_dir).join("local").join("id")
    }

    /// Pin this project to a stable session bucket, so a later folder rename
    /// still finds its sessions. Called when a session STARTS in `working_dir`.
    ///
    /// No-op if a marker is already there. Otherwise freezes the CURRENT path
    /// hash into the marker: for a project that already has a path-hash bucket
    /// this simply records where its sessions already are (adoption, zero data
    /// movement); for a brand-new project it is the same bucket a session would
    /// use anyway — only now frozen, so a rename cannot move it. Best-effort: a
    /// write failure leaves the plain path-hash behaviour unchanged rather than
    /// erroring a session start.
    pub fn ensure_project_marker(working_dir: &Path, dirs: &ProductDirs) {
        Self::write_project_marker(
            working_dir,
            dirs,
            &atomcode_config::util::stable_project_hash(working_dir),
            false,
        );
    }

    /// Pin this project to an EXISTING session bucket — the one a session it is
    /// resuming actually lives in — rather than to its own path hash.
    ///
    /// This is the folder-RENAME repair on the resume side: a renamed folder's
    /// sessions still live under the OLD path's bucket, so a resume here would
    /// look in this folder's (empty) bucket and miss them. Pinning the folder to
    /// the resumed session's bucket makes that resume load AND makes later
    /// resumes and fresh sessions here land in the same place. Unlike
    /// [`Self::ensure_project_marker`], which freezes the current path hash, this
    /// freezes a GIVEN bucket. No-op if `bucket` is not a valid bucket id, or if
    /// the folder already carries a DELIBERATE identity — a marker naming some
    /// bucket other than its own path hash (an earlier pin, or a rename that kept
    /// its marker): that is never hijacked.
    ///
    /// A marker holding the folder's OWN path hash is replaced. That is the one
    /// [`Self::ensure_project_marker`] freezes at every fresh start — including
    /// the start in a just-renamed folder, before the person has had a chance to
    /// `/resume` anything. Treating it as an identity made the rename repair dead
    /// on arrival: the pin found a marker and did nothing, and the resume looked
    /// in the empty new bucket. Whether this folder owns real sessions under that
    /// bucket is the caller's check (`bucket_to_pin_on_resume` refuses to repin a
    /// folder that does). Best-effort, like `ensure_project_marker`.
    pub fn pin_project_bucket(working_dir: &Path, dirs: &ProductDirs, bucket: &str) {
        if !valid_project_bucket(bucket) {
            return;
        }
        let own = atomcode_config::util::stable_project_hash(working_dir);
        let current = fs::read_to_string(Self::project_marker_path(working_dir, dirs))
            .ok()
            .map(|content| content.trim().to_string())
            .filter(|id| valid_project_bucket(id));
        // No marker, or one `project_hash` ignores anyway (junk), or the
        // startup-frozen own hash: write. Any other valid bucket: keep it.
        if current.is_none_or(|id| id == own) {
            Self::write_project_marker(working_dir, dirs, bucket, true);
        }
    }

    /// Write the pin marker `<project dir>/local/id` = `bucket`.
    /// Without `replace`, a no-op if one is already there. Also drops a
    /// `.gitignore` sentinel so the marker never reaches version control.
    /// Best-effort: a write failure leaves the plain path-hash behaviour
    /// unchanged rather than erroring the caller.
    fn write_project_marker(working_dir: &Path, dirs: &ProductDirs, bucket: &str, replace: bool) {
        let marker = Self::project_marker_path(working_dir, dirs);
        if marker.exists() && !replace {
            return;
        }
        let Some(dir) = marker.parent() else {
            return;
        };
        if fs::create_dir_all(dir).is_err() {
            return;
        }
        // Keep the marker out of version control, like the local memory store —
        // never clobbering a `.gitignore` already there.
        let gitignore = dir.join(".gitignore");
        if !gitignore.exists() {
            let _ = fs::write(&gitignore, "*\n");
        }
        let _ = fs::write(&marker, format!("{bucket}\n"));
    }

    pub fn snapshot_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.path_for(id, "snapshot")
    }
    /// Directory under which per-session tool-output artifacts are stored.
    /// Sibling of the snapshot: `<root>/<id>.artifacts/`.
    pub fn artifacts_dir(&self, id: &str) -> SessionResult<PathBuf> {
        self.path_for(id, "artifacts")
    }
    /// An event session's metadata is its index (`<id>.index`); a snapshot
    /// session's is `<id>.meta`. See [`super::events`].
    pub fn meta_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.format_path(id, "index", "meta")
    }
    /// Unsent user input is private to the lease holder. Never replay it as
    /// conversation history or copy it to a fork.
    pub fn read_queued_inputs<T: serde::de::DeserializeOwned>(
        &self,
        lease: &SessionLease,
    ) -> SessionResult<Option<T>> {
        self.validate_active_lease(lease)?;
        let path = self.path_for(lease.id(), "queue")?;
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_at(&path, e)),
            Ok(_) => {}
        }
        let bytes = read_regular_file_bounded(&path, "queued inputs", MAX_SNAPSHOT_BYTES)?;
        deserialize(&bytes, "queued inputs").map(Some)
    }

    pub fn write_queued_inputs<T: Serialize>(
        &self,
        lease: &SessionLease,
        value: &T,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        let bytes = serialize_bounded(value, "queued inputs", MAX_SNAPSHOT_BYTES)?;
        atomic_write(&self.path_for(lease.id(), "queue")?, &bytes)
    }

    /// Non-conversation controller data. Only the lease owner may write it;
    /// the event log remains the authority for conversation and tool results.
    pub fn write_controller_checkpoint<T: Serialize>(
        &self,
        lease: &SessionLease,
        value: &T,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        if !self.is_event_session(lease.id()) {
            return Err(SessionStoreError::Corrupt {
                kind: "controller checkpoint",
                message: "controller checkpoints require a native event session".into(),
            });
        }
        let bytes = serialize_bounded(value, "controller checkpoint", 128 * 1024)?;
        atomic_write(&self.path_for(lease.id(), "controller")?, &bytes)
    }

    pub fn read_controller_checkpoint<T: serde::de::DeserializeOwned>(
        &self,
        lease: &SessionLease,
    ) -> SessionResult<Option<T>> {
        self.validate_active_lease(lease)?;
        if !self.is_event_session(lease.id()) {
            return Err(SessionStoreError::Corrupt {
                kind: "controller checkpoint",
                message: "controller checkpoints require a native event session".into(),
            });
        }
        let path = self.path_for(lease.id(), "controller")?;
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_at(&path, error)),
        }
        let bytes = read_regular_file_bounded(&path, "controller checkpoint", 128 * 1024)?;
        deserialize(&bytes, "controller checkpoint").map(Some)
    }

    /// UI-only originals, one bounded file per committed user-event sequence.
    /// The active session lease is the sole writer. Never read during resume.
    pub fn read_display_images(
        &self,
        id: &str,
        seq: u64,
    ) -> SessionResult<Option<super::presentation::DisplayImages>> {
        let dir = self.path_for(id, "display-images")?;
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_at(&dir, e)),
            Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                return Err(SessionStoreError::Corrupt {
                    kind: "display images",
                    message: "attachment directory is not a regular directory".into(),
                })
            }
            Ok(_) => {}
        }
        let path = dir.join(format!("{seq}.image"));
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_at(&path, e)),
            Ok(_) => {}
        }
        let bytes = read_regular_file_bounded(&path, "display images", MAX_SNAPSHOT_BYTES)?;
        deserialize(&bytes, "display images").map(Some)
    }

    pub fn write_display_images(
        &self,
        lease: &SessionLease,
        seq: u64,
        text: &str,
        images: Vec<atomcode_kernel::message::ImageContent>,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        let dir = self.path_for(lease.id(), "display-images")?;
        match fs::symlink_metadata(&dir) {
            Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                return Err(SessionStoreError::Corrupt {
                    kind: "display images",
                    message: "attachment directory is not a regular directory".into(),
                })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && images.is_empty() => return Ok(()),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_at(&dir, e)),
            _ => {}
        }
        let path = dir.join(format!("{seq}.image"));
        if images.is_empty() {
            return match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(io_at(&path, e)),
            };
        }
        fs::create_dir_all(&dir).map_err(|e| io_at(&dir, e))?;
        let value = super::presentation::DisplayImages::new(text, images);
        let bytes = serialize_bounded(&value, "display images", MAX_SNAPSHOT_BYTES)?;
        atomic_write(&path, &bytes)
    }

    /// The pictures one tool call produced, kept beside the log.
    ///
    /// The log records the FACT (a tool produced pictures) and the count; the
    /// bytes live here, one bounded file per committed sequence. A screenshot
    /// is hundreds of kilobytes of base64 — keeping it in the log put tens of
    /// megabytes in every session that looked at a few dozen pictures, and the
    /// same bytes again in every copy of the log a process held.
    ///
    /// Read back when the conversation is projected: unlike a user's picture
    /// (display-only, the model sees a caption) a tool's picture IS shown to
    /// the model, so the projection needs the bytes again.
    ///
    /// The active session lease is the sole writer.
    pub fn write_tool_images(
        &self,
        lease: &SessionLease,
        seq: u64,
        images: Vec<atomcode_kernel::message::ImageContent>,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        let dir = self.path_for(lease.id(), "tool-images")?;
        match fs::symlink_metadata(&dir) {
            Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                return Err(SessionStoreError::Corrupt {
                    kind: "tool images",
                    message: "tool attachment directory is not a regular directory".into(),
                })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && images.is_empty() => return Ok(()),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_at(&dir, e)),
            _ => {}
        }
        let path = dir.join(format!("{seq}.image"));
        if images.is_empty() {
            return match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(io_at(&path, e)),
            };
        }
        fs::create_dir_all(&dir).map_err(|e| io_at(&dir, e))?;
        let value = super::presentation::ToolImages::new(images);
        let bytes = serialize_bounded(&value, "tool images", MAX_SNAPSHOT_BYTES)?;
        atomic_write(&path, &bytes)
    }

    /// The pictures one committed tool result carried, if any.
    ///
    /// `None` when nothing is kept beside the log at that sequence. Which logs
    /// keep pictures here is decided by their header, not by this file being
    /// there: a v16 log moves a tool result's pictures beside it and records
    /// `image_count` on the line; a log whose header is 15 or older keeps them
    /// inline, in the fact itself, and never asks. A line that records a count
    /// and finds `None` (or a count that does not match) has lost its pictures;
    /// the reader keeps the fact and says so in its text rather than refusing
    /// the session (`read_event_log_bounded`).
    pub fn read_tool_images(
        &self,
        id: &str,
        seq: u64,
    ) -> SessionResult<Option<super::presentation::ToolImages>> {
        let dir = self.path_for(id, "tool-images")?;
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_at(&dir, e)),
            Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                return Err(SessionStoreError::Corrupt {
                    kind: "tool images",
                    message: "tool attachment directory is not a regular directory".into(),
                })
            }
            Ok(_) => {}
        }
        let path = dir.join(format!("{seq}.image"));
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_at(&path, e)),
            Ok(_) => {}
        }
        let bytes = read_regular_file_bounded(&path, "tool images", MAX_SNAPSHOT_BYTES)?;
        deserialize(&bytes, "tool images").map(Some)
    }

    /// Drop the pictures kept beside the log for facts at or after `seq`.
    ///
    /// Used when the log is cut back to `seq` (a rollback): the pictures belong
    /// to the facts that were just removed, and leaving them behind would leave
    /// bytes no fact accounts for — and the next append at those sequence
    /// numbers would read them back.
    ///
    /// Best-effort, like the todo sidecar's rebuild beside it: the log
    /// rollback has already landed, and a sidecar that could not be cleaned is a
    /// cache problem, not a reason to report the rollback as failed.
    pub(crate) fn drop_tool_images_after(&self, id: &str, seq: u64) {
        let Ok(dir) = self.path_for(id, "tool-images") else {
            return;
        };
        if !fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
            return;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(number) = name.strip_suffix(".image") else {
                continue;
            };
            let Ok(number) = number.parse::<u64>() else {
                continue;
            };
            if number >= seq {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Todo-list sidecar path: `<root>/<id>.todos.json` (sibling of meta/snapshot),
    /// `<id>.todos` for an event session.
    pub fn todo_sidecar_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.format_path(id, "todos", "todos.json")
    }
    /// The event-session name of a file when `id` is an event session, the
    /// snapshot-session name otherwise.
    fn format_path(&self, id: &str, events: &str, snapshot: &str) -> SessionResult<PathBuf> {
        if self.is_event_session(id) {
            self.path_for(id, events)
        } else {
            self.path_for(id, snapshot)
        }
    }
    /// Write the todo-list sidecar atomically. Best-effort by callers: a failure
    /// only means the todo panel/anchor may fall back to transcript derivation.
    pub fn write_todo_sidecar(
        &self,
        id: &str,
        todos: &[TodoSidecarItem],
        message_count: usize,
        through: Option<TodoCallPosition>,
    ) -> SessionResult<()> {
        self.write_todo_sidecar_with_sources(id, todos, message_count, through, &[])
    }

    pub fn write_todo_sidecar_with_sources(
        &self,
        id: &str,
        todos: &[TodoSidecarItem],
        message_count: usize,
        through: Option<TodoCallPosition>,
        source_seqs: &[u64],
    ) -> SessionResult<()> {
        // Keep the state before this write's calls so an undo that takes one
        // back can rebuild the list even when the plan itself is no longer in
        // the log. An older baseline is already the furthest recoverable point.
        // A smaller message_count is not evidence that the conversation was
        // taken back: compaction shrinks the projection too, and the list it
        // shrank around is still the state before this write. When an undo
        // does shrink it, the rebuild has already rewritten this sidecar (and
        // cleared any baseline whose plan the undo took back) before the next
        // hook write, so what this read sees is the standing list either way.
        let baseline = match self.read_todo_sidecar(id) {
            Ok(Some(previous)) => previous.baseline.or(Some(TodoSidecarBaseline {
                todos: previous.todos,
                through: previous.through,
            })),
            _ => None,
        };
        self.write_todo_sidecar_full(id, todos, message_count, through, source_seqs, baseline)
    }

    /// The writer with the baseline chosen by the caller: an undo rebuild keeps
    /// the state it recovered from (so a later undo can reach it again) and
    /// clears it only when the plan it described was taken back.
    pub(super) fn write_todo_sidecar_full(
        &self,
        id: &str,
        todos: &[TodoSidecarItem],
        message_count: usize,
        through: Option<TodoCallPosition>,
        source_seqs: &[u64],
        baseline: Option<TodoSidecarBaseline>,
    ) -> SessionResult<()> {
        if source_seqs.len() > 4 || source_seqs.contains(&0) {
            return Err(SessionStoreError::Corrupt {
                kind: "todo sidecar",
                message: "invalid source references".into(),
            });
        }
        // Adding recovery data must not halve the accepted size of a current
        // plan, nor allow either state to grow beyond its original budget.
        let mut sidecar = TodoSidecar {
            source_seqs: source_seqs.to_vec(),
            todos: todos.to_vec(),
            message_count,
            through,
            baseline: None,
        };
        let current = serialize_bounded(&sidecar, "todo sidecar", MAX_TODO_SIDECAR_BYTES)?;
        let bytes = if let Some(baseline) = baseline {
            serialize_bounded(&baseline, "todo baseline", MAX_TODO_SIDECAR_BYTES)?;
            sidecar.baseline = Some(baseline);
            serialize_bounded(&sidecar, "todo sidecar", MAX_TODO_SIDECAR_FILE_BYTES)?
        } else {
            current
        };
        atomic_write(&self.todo_sidecar_path(id)?, &bytes)
    }
    /// Read the todo-list sidecar. The sidecar is written at `turn_complete` and,
    /// mid-turn, whenever the list reflects a todo call it does not yet (so a
    /// compaction later in the same turn cannot drain a plan the sidecar never
    /// saw). Message count is intentionally NOT used as a staleness
    /// check here: a compaction ALSO shrinks the transcript (121 → 24 messages)
    /// and must NOT invalidate the todo list — that is exactly the scenario this
    /// sidecar exists for (issue #1503). `Ok(None)` when absent.
    pub fn read_todo_sidecar(&self, id: &str) -> SessionResult<Option<TodoSidecar>> {
        let path = self.todo_sidecar_path(id)?;
        if !path.exists() {
            return Ok(None);
        }
        let bytes = read_regular_file_bounded(&path, "todo sidecar", MAX_TODO_SIDECAR_FILE_BYTES)?;
        let sidecar: TodoSidecar = deserialize(&bytes, "todo sidecar")?;
        Ok(Some(sidecar))
    }

    fn resume_replay_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.path_for(id, "replay")
    }

    pub(crate) fn write_resume_replay(&self, id: &str, replay: &ResumeReplay) -> SessionResult<()> {
        let bytes = serialize_bounded(replay, "resume replay", MAX_RESUME_REPLAY_BYTES)?;
        atomic_write(&self.resume_replay_path(id)?, &bytes)
    }

    pub(crate) fn read_resume_replay(&self, id: &str) -> SessionResult<Option<ResumeReplay>> {
        let path = self.resume_replay_path(id)?;
        if !path.exists() {
            return Ok(None);
        }
        let bytes = read_regular_file_bounded(&path, "resume replay", MAX_RESUME_REPLAY_BYTES)?;
        deserialize(&bytes, "resume replay").map(Some)
    }

    pub(crate) fn clear_resume_replay(&self, id: &str) -> SessionResult<()> {
        let path = self.resume_replay_path(id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io_at(&path, error)),
        }
    }

    /// Carry a source session's todo sidecar into a fork.
    ///
    /// The sidecar may be the only copy of a plan compaction took out of the
    /// transcript. Its `through` is a position in the **source** log; when it
    /// points past the fork's last turn the sidecar was written after the
    /// aggregate this fork copied, so the items travel without a position rather
    /// than anchoring the panel to a call the fork does not have.
    #[cfg(feature = "tools")]
    pub(super) fn carry_todo_sidecar(&self, source_id: &str, destination_id: &str, last_turn: u64) {
        let sidecar = match self.read_todo_sidecar(source_id) {
            Ok(Some(sidecar)) => sidecar,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(
                    %error,
                    source = source_id,
                    "could not read the source todo sidecar for a fork"
                );
                return;
            }
        };
        let through = match sidecar.through {
            Some(through) if through.turn > last_turn => {
                tracing::warn!(
                    source = source_id,
                    through = through.turn,
                    last_turn,
                    "source todo sidecar points past the fork's turns; carrying its items without a position"
                );
                None
            }
            other => other,
        };
        // The plan's original-guidance pointers travel with the items; a fork is
        // a copy of the same conversation, so they still name its user messages.
        // The recoverable baseline travels too, with the same position rule as
        // `through`: past the fork's last turn it keeps its items, not its anchor.
        let sources: &[u64] =
            if sidecar.source_seqs.len() <= 4 && sidecar.source_seqs.iter().all(|seq| *seq > 0) {
                &sidecar.source_seqs
            } else {
                &[]
            };
        let baseline = sidecar.baseline.map(|mut baseline| {
            if baseline.through.is_some_and(|at| at.turn > last_turn) {
                baseline.through = None;
            }
            baseline
        });
        if let Err(error) = self.write_todo_sidecar_full(
            destination_id,
            &sidecar.todos,
            sidecar.message_count,
            through,
            sources,
            baseline,
        ) {
            tracing::warn!(
                %error,
                source = source_id,
                destination = destination_id,
                "could not carry the todo sidecar into the fork"
            );
        }
    }
    fn meta_lock_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.path_for(id, "meta.lock")
    }
    fn lease_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.path_for(id, "lease")
    }
    /// The transcript a session a released build kept — or, for an event
    /// session, its event log, which replaced the transcript (`docs/adr/0024` §14).
    pub fn jsonl_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.format_path(id, "events", "jsonl")
    }

    /// UI-only replay data. This file is intentionally separate from the runtime
    /// snapshot so display-only entries can never enter provider context.
    pub fn presentation_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.format_path(id, "ui", "ui.json")
    }

    fn rewind_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.format_path(id, "rewind", "rewind.json")
    }

    fn rewind_transaction_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.format_path(id, "rewind.txn", "rewind.txn.json")
    }

    pub(crate) fn load_rewind_ledger(
        &self,
        id: &str,
    ) -> SessionResult<super::rewind::RewindLedger> {
        let path = self.rewind_path(id)?;
        match read_regular_file_bounded(&path, "rewind ledger", MAX_META_BYTES) {
            Ok(bytes) => {
                let ledger: super::rewind::RewindLedger =
                    serde_json::from_slice(&bytes).map_err(|source| {
                        SessionStoreError::Corrupt {
                            kind: "rewind ledger",
                            message: format!("{}: {source}", path.display()),
                        }
                    })?;
                ledger
                    .validate()
                    .map_err(|message| SessionStoreError::Corrupt {
                        kind: "rewind ledger",
                        message: format!("{}: {message}", path.display()),
                    })?;
                Ok(ledger)
            }
            Err(SessionStoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(super::rewind::RewindLedger {
                    version: super::rewind::LEDGER_VERSION,
                    points: Vec::new(),
                })
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn save_rewind_ledger(
        &self,
        id: &str,
        ledger: &super::rewind::RewindLedger,
    ) -> SessionResult<()> {
        let bytes = serialize_bounded(ledger, "rewind ledger", MAX_META_BYTES)?;
        atomic_write(&self.rewind_path(id)?, &bytes)
    }

    pub(crate) fn save_rewind_ledger_with_lease(
        &self,
        lease: &SessionLease,
        ledger: &super::rewind::RewindLedger,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        self.save_rewind_ledger(lease.id(), ledger)
    }

    pub(crate) fn load_rewind_transaction(
        &self,
        id: &str,
    ) -> SessionResult<Option<super::rewind::RewindTransactionJournal>> {
        let path = self.rewind_transaction_path(id)?;
        match read_regular_file_bounded(&path, "rewind transaction", MAX_REWIND_TRANSACTION_BYTES) {
            Ok(bytes) => {
                let journal: super::rewind::RewindTransactionJournal =
                    serde_json::from_slice(&bytes).map_err(|source| {
                        SessionStoreError::Corrupt {
                            kind: "rewind transaction",
                            message: format!("{}: {source}", path.display()),
                        }
                    })?;
                journal
                    .validate()
                    .map_err(|message| SessionStoreError::Corrupt {
                        kind: "rewind transaction",
                        message: format!("{}: {message}", path.display()),
                    })?;
                Ok(Some(journal))
            }
            Err(SessionStoreError::NotFound { .. }) => Ok(None),
            Err(SessionStoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn save_rewind_transaction_with_lease(
        &self,
        lease: &SessionLease,
        journal: &super::rewind::RewindTransactionJournal,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        journal
            .validate()
            .map_err(|message| SessionStoreError::Corrupt {
                kind: "rewind transaction",
                message,
            })?;
        let bytes = serialize_bounded(journal, "rewind transaction", MAX_REWIND_TRANSACTION_BYTES)?;
        atomic_write(&self.rewind_transaction_path(lease.id())?, &bytes)
    }

    pub(crate) fn clear_rewind_transaction_with_lease(
        &self,
        lease: &SessionLease,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        let path = self.rewind_transaction_path(lease.id())?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io_at(&path, error)),
        }
    }

    pub fn legacy_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.path_for(id, "json")
    }

    /// Separate recovery checkpoint written after a user prompt is accepted.
    /// It is never part of the authoritative native aggregate.
    fn inflight_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.path_for(id, "snapshot.inflight")
    }

    /// Save an inflight checkpoint. The independent file does not take the meta
    /// lock; callers must only write states that are safe to replay.
    pub(crate) fn save_inflight_snapshot(
        &self,
        id: &str,
        snap: &SessionSnapshot,
        replay_safe: bool,
    ) -> SessionResult<()> {
        // An event session's log has the prompt already.
        if self.is_event_session(id) {
            return Ok(());
        }
        validate_snapshot(snap)?;
        let checkpoint = InflightSnapshot {
            version: INFLIGHT_SNAPSHOT_VERSION,
            replay_safe,
            snapshot: snap.clone(),
        };
        let bytes = serialize_bounded(&checkpoint, "inflight snapshot", MAX_SNAPSHOT_BYTES)?;
        // No meta lock — the inflight file is independent of the canonical
        // snapshot/meta/presentation aggregate. Catalog readers may use only its
        // validated existence as a visibility signal; its contents never replace
        // canonical metadata in a list projection.
        atomic_write(&self.inflight_path(id)?, &bytes)
    }

    pub(crate) fn save_inflight_snapshot_with_lease(
        &self,
        lease: &SessionLease,
        snap: &SessionSnapshot,
        replay_safe: bool,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        self.save_inflight_snapshot(lease.id(), snap, replay_safe)
    }

    /// Load the auxiliary checkpoint without changing canonical load semantics.
    pub(crate) fn load_inflight_snapshot(
        &self,
        id: &str,
    ) -> SessionResult<Option<InflightSnapshot>> {
        let path = self.inflight_path(id)?;
        match read_regular_file_bounded(&path, "inflight snapshot", MAX_SNAPSHOT_BYTES) {
            Ok(bytes) => {
                let checkpoint: InflightSnapshot = deserialize(&bytes, "inflight snapshot")?;
                if checkpoint.version != INFLIGHT_SNAPSHOT_VERSION {
                    return Err(SessionStoreError::Corrupt {
                        kind: "inflight snapshot",
                        message: t(Msg::CapUnsupportedVersionExpected {
                            version: &checkpoint.version.to_string(),
                            inflight_snapshot_version: &INFLIGHT_SNAPSHOT_VERSION.to_string(),
                        })
                        .into_owned(),
                    });
                }
                validate_snapshot(&checkpoint.snapshot)?;
                Ok(Some(checkpoint))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Remove the inflight snapshot file. Called on a clean `turn_complete` so
    /// the next resume doesn't see a stale inflight from a turn that finished
    /// normally. Best-effort: a missing file is not an error.
    pub(crate) fn clear_inflight_snapshot(&self, id: &str) {
        if let Ok(path) = self.inflight_path(id) {
            let _ = fs::remove_file(path);
        }
    }

    pub(crate) fn mark_inflight_not_replayable(&self, id: &str) -> SessionResult<()> {
        if self.is_event_session(id) {
            return Ok(());
        }
        let Some(mut checkpoint) = self.load_inflight_snapshot(id)? else {
            return Ok(());
        };
        if checkpoint.replay_safe {
            checkpoint.replay_safe = false;
            let bytes = serialize_bounded(&checkpoint, "inflight snapshot", MAX_SNAPSHOT_BYTES)?;
            atomic_write(&self.inflight_path(id)?, &bytes)?;
        }
        Ok(())
    }

    /// Whether `id` has a well-formed inflight checkpoint.
    ///
    /// This is a read-only driver/catalog projection seam. It does not imply the
    /// checkpoint is replay-safe: once model processing starts, the checkpoint
    /// remains useful evidence that a zero-count session has accepted work even
    /// though automatic replay may be disabled.
    pub fn has_valid_inflight_snapshot(&self, id: &str) -> bool {
        matches!(self.load_inflight_snapshot(id), Ok(Some(_)))
    }

    /// Test-only raw existence check used by cleanup/failure-path assertions.
    #[cfg(test)]
    pub(crate) fn has_inflight_snapshot(&self, id: &str) -> bool {
        self.inflight_path(id).map(|p| p.exists()).unwrap_or(false)
    }

    /// Load a native session for runtime resume and recover one accepted user
    /// prompt when a prior process died before reaching `turn_complete`.
    ///
    /// Recovery requires the active runtime lease and only accepts an inflight
    /// snapshot that is exactly the canonical message prefix plus one final user
    /// message. This rejects stale checkpoints and incomplete assistant/tool
    /// rounds. General readers continue to use [`Self::load_native_session`] and
    /// always receive the committed native aggregate.
    pub fn load_native_session_for_resume(
        &self,
        lease: &SessionLease,
    ) -> SessionResult<(LoadedSession, Option<Message>)> {
        self.load_native_session_for_resume_noting(lease, &mut Vec::new())
    }

    /// [`Self::load_native_session_for_resume`], saying in `notes` what the
    /// person should be told about the resume — an in-flight prompt that could
    /// not be read and was dropped. The host shows them; nothing here writes to
    /// stderr, which a full-screen front end may be holding.
    pub fn load_native_session_for_resume_noting(
        &self,
        lease: &SessionLease,
        notes: &mut Vec<String>,
    ) -> SessionResult<(LoadedSession, Option<Message>)> {
        self.validate_active_lease(lease)?;
        if self.is_event_session(lease.id()) {
            let (loaded, pending, _) = self.resume_event_session(lease, notes)?;
            return Ok((loaded, pending));
        }
        let mut loaded = self.load_native_session(lease.id())?;
        let inflight = match self.load_inflight_snapshot(lease.id()) {
            Ok(Some(checkpoint)) => checkpoint,
            Ok(None) => return Ok((loaded, None)),
            Err(error) => {
                notes.push(
                    t(Msg::CapPromptSessionAnsweringWhenStoppedRead {
                        id: &lease.id().to_string(),
                        error: &error.to_string(),
                    })
                    .into_owned(),
                );
                self.clear_inflight_snapshot(lease.id());
                return Ok((loaded, None));
            }
        };
        let canonical_len = loaded.snapshot.messages.len();
        let recoverable = inflight.snapshot.messages.len() == canonical_len.saturating_add(1)
            && inflight.snapshot.messages[..canonical_len] == loaded.snapshot.messages
            && inflight
                .snapshot
                .messages
                .last()
                .is_some_and(super::events::is_resumable_prompt);
        if recoverable {
            if inflight.replay_safe {
                Ok((loaded, inflight.snapshot.messages.last().cloned()))
            } else {
                loaded.snapshot = inflight.snapshot;
                Ok((loaded, None))
            }
        } else {
            // A stale or unsafe auxiliary checkpoint must not shadow committed
            // state on future resumes.
            self.clear_inflight_snapshot(lease.id());
            // This can also be a stale checkpoint from a completed turn;
            // its presence cannot prove a crash or loss of committed history.
            notes.push(
                t(Msg::CapStaleUnsafeCheckpointSessionReplayedCommitted {
                    id: &lease.id().to_string(),
                })
                .into_owned(),
            );
            Ok((loaded, None))
        }
    }

    /// Resume an event session: continue a replay a previous resume retracted but
    /// did not finish, otherwise retract a newly found accepted-but-unanswered
    /// prompt and hand it back.
    ///
    /// The prompt is never deleted: the rewind only changes the projection, and
    /// the marker written before it makes that retraction retryable. A death
    /// between the marker and the rewind leaves the prompt visible; a death
    /// between the rewind and the replay hands the same prompt back on the next
    /// resume.
    pub(super) fn resume_event_session(
        &self,
        lease: &SessionLease,
        notes: &mut Vec<String>,
    ) -> SessionResult<(LoadedSession, Option<Message>, super::events::OpenedLog)> {
        let id = lease.id();
        // Measured before the read: a log that grows during it is then longer than
        // recorded, and whoever is offered these facts reads it again.
        let bytes = self.event_log_len(id)?;
        let (mut loaded, mut events) = self.load_event_session_with_events(id, usize::MAX)?;
        let inherited = self.read_event_header(id)?.inherited;
        let own_events = &events[inherited.min(events.len())..];

        match self.read_resume_replay(id) {
            Ok(Some(replay)) => match pending_replay_prompt(own_events, &replay) {
                PendingReplay::StillWaiting(prompt) => {
                    let log = super::events::OpenedLog::new(events, bytes);
                    return Ok((loaded, Some(*prompt), log));
                }
                PendingReplay::Started | PendingReplay::Stale => {
                    let _ = self.clear_resume_replay(id);
                }
            },
            Ok(None) => {}
            Err(error) => {
                // The log cannot say whose rewind this is. A resume's own
                // retraction and the person's undo write the same `Rewound`,
                // and an unreadable marker names neither; handing a prompt back
                // on the strength of a rewind alone would replay what the person
                // withdrew. So nothing is replayed from it, and the log below
                // decides instead.
                //
                // The marker stays. It may be unreadable only for this read (a
                // sharing violation, a partial write that later completes), and
                // the retraction it names may already be committed: removing it
                // would throw away the only record that could hand that prompt
                // back. `prepare_resume_replay` treats an unreadable marker the
                // same way — it decides from the log and replaces the marker with
                // one it can use when it retracts — so leaving it here is what
                // keeps that replacement possible. Naming the rewind's author
                // would take a new fact or a field on `Rewound` — a log format
                // change of its own.
                notes.push(
                    t(Msg::CapPendingReplaySessionReadRetractionAny {
                        id: &id.to_string(),
                        error: &error.to_string(),
                    })
                    .into_owned(),
                );
            }
        }

        // A retired marker does not end the resume: what the log holds now is
        // the authority. A prompt the person withdrew is followed there by its
        // own `Rewound`, and `unanswered_prompt` hands back only a turn no
        // rewind follows, so this finds a later prompt still waiting — never
        // the withdrawn one.
        // A stopped prompt is handed back below. When no prompt is waiting,
        // the run may still have died mid-turn: the last `TurnStart` never
        // followed by its `TurnEnd` is a process that stopped with rounds of
        // activity unfinished. Say so on resume — silence reads the locked
        // sending state as a provider outage.
        let Some((to, turn, prompt)) = super::events::unanswered_prompt(own_events) else {
            if let Some(turn) = super::events::unterminated_turn(own_events) {
                notes.push(
                    t(Msg::CapPreviousRunSessionStoppedMidTurn {
                        id: &id.to_string(),
                        turn: &turn.to_string(),
                    })
                    .into_owned(),
                );
            }
            return Ok((loaded, None, super::events::OpenedLog::new(events, bytes)));
        };
        // Loading does not retract: the prompt stays visible until the runtime is
        // actually about to send it (`prepare_resume_replay`). Record the exact
        // target so prepare retracts what was handed back, not whatever the log
        // says later.
        let replay = ResumeReplay {
            to,
            turn,
            rewound: None,
        };
        if let Err(error) = self.write_resume_replay(id, &replay) {
            notes.push(
                t(Msg::CapPromptSessionAcceptedBeforeTurnAnswered {
                    id: &id.to_string(),
                    error: &error.to_string(),
                })
                .into_owned(),
            );
        }
        // The returned snapshot is the pending view, not the log: the prompt is
        // handed back separately and will start a new turn. Leaving it in the
        // seeded conversation too would show the model the same prompt twice.
        let next = events
            .iter()
            .map(|logged| logged.seq)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        events.push(LoggedEvent {
            seq: next,
            at: 0,
            event: SessionEvent::Rewound {
                turn,
                to,
                scope: RewindScope::Conversation,
            },
        });
        loaded.snapshot = super::events::snapshot_of(&events);
        // The rewind above is only this view's; the log does not hold it.
        events.pop();
        let log = super::events::OpenedLog::new(events, bytes);
        Ok((loaded, Some(prompt), log))
    }

    /// The runtime is about to replay the prompt `resume_event_session` handed back:
    /// write the retry marker, then retract the unanswered turn.
    ///
    /// `pending` is the prompt the runtime holds. When the marker cannot name a
    /// retraction (never written, or unreadable), the log decides — but only a
    /// still-visible copy of `pending` may be retracted, so a conversation that
    /// moved on is never rewound on the replay's behalf.
    ///
    /// Idempotent while the marker's rewind is in the log, so a failed send can be
    /// retried. A transient failure is reported and leaves the retryable state in
    /// place — the prompt visible before a rewind, the marker after one. [`PrepareResumeReplay::Obsolete`]
    /// means the conversation moved on and the runtime must not send it.
    pub fn prepare_resume_replay(
        &self,
        lease: &SessionLease,
        pending: &Message,
    ) -> SessionResult<PrepareResumeReplay> {
        self.validate_active_lease(lease)?;
        let id = lease.id();
        if !self.is_event_session(id) {
            // A snapshot session has no log to retract. Its prompt came from
            // the in-flight checkpoint and simply starts a new turn.
            return Ok(PrepareResumeReplay::Prepared);
        }
        let events = self.load_events(id)?;
        let inherited = self.read_event_header(id)?.inherited;
        let own_events = &events[inherited.min(events.len())..];
        let replay = match self.read_resume_replay(id) {
            Ok(Some(replay)) => Some(replay),
            Ok(None) => None,
            Err(error) => {
                // A retry aid that cannot be read must not strand the prompt:
                // this attempt decides from the log, and any marker it writes
                // replaces the unreadable one with a marker this build can use.
                tracing::warn!(
                    session = id,
                    %error,
                    "resume replay marker could not be read; deciding from the log"
                );
                None
            }
        };
        let target = if let Some(replay) = replay {
            match pending_replay_prompt(own_events, &replay) {
                PendingReplay::StillWaiting(logged) if same_accepted_prompt(pending, &logged) => {
                    return Ok(PrepareResumeReplay::Prepared);
                }
                PendingReplay::Started => {
                    // The rewind is in the log and a later turn exists: the
                    // replay started, or the person moved on. Retracting anything
                    // else here would undo work that is still theirs.
                    let _ = self.clear_resume_replay(id);
                    return Ok(PrepareResumeReplay::Obsolete);
                }
                PendingReplay::StillWaiting(_) => {
                    // The marker's rewind is committed for a prompt this
                    // runtime does not hold. Keep the marker — it is the only
                    // record of that retracted prompt — and do not send this
                    // copy beside it; the next resume hands the log's prompt
                    // back and replays that.
                    return Ok(PrepareResumeReplay::Obsolete);
                }
                // The marker has no retraction this prompt can use yet. Retract
                // its exact target, not a freshly chosen last turn, and only
                // while that target still holds the prompt being replayed.
                PendingReplay::Stale => {
                    // The marker names a `TurnStart` at `to`. A truncated and
                    // rewritten log can reuse that sequence for another turn;
                    // retracting it there would take back the new turn instead.
                    if super::events::turn_started_at(own_events, replay.to) != Some(replay.turn) {
                        let _ = self.clear_resume_replay(id);
                        return Ok(PrepareResumeReplay::Obsolete);
                    }
                    let Some(visible) =
                        super::events::unanswered_at(own_events, replay.to, replay.turn)
                    else {
                        let _ = self.clear_resume_replay(id);
                        return Ok(PrepareResumeReplay::Obsolete);
                    };
                    if !same_accepted_prompt(pending, &visible) {
                        let _ = self.clear_resume_replay(id);
                        return Ok(PrepareResumeReplay::Obsolete);
                    }
                    replay
                }
            }
        } else {
            // No usable marker (its write failed at load, or it could not be
            // read): fall back to the last unanswered turn, which must still be
            // this prompt. With no such turn the replay was answered or the
            // conversation moved on; sending it would show the prompt again
            // without retracting anything.
            let Some((to, turn, visible)) = super::events::unanswered_prompt(own_events) else {
                return Ok(PrepareResumeReplay::Obsolete);
            };
            if !same_accepted_prompt(pending, &visible) {
                return Ok(PrepareResumeReplay::Obsolete);
            }
            ResumeReplay {
                to,
                turn,
                rewound: None,
            }
        };
        // The marker must name the exact `Rewound` this prepare is about to
        // append, so the sequence is allocated under the log's write lock. A
        // user undo with the same `to` takes a different sequence and must not
        // be mistaken for it. The log read above is the floor: an allocation is
        // never a sequence this prepare has already seen in the log.
        let floor = events.iter().map(|logged| logged.seq).max().unwrap_or(0);
        let mut marked = false;
        let appended = self.append_event_allocating(
            lease,
            floor,
            |seq| {
                Ok(LoggedEvent {
                    seq,
                    at: u64::try_from(super::now_ms()).unwrap_or(0),
                    event: SessionEvent::Rewound {
                        turn: target.turn,
                        to: target.to,
                        scope: RewindScope::Conversation,
                    },
                })
            },
            |seq| {
                self.write_resume_replay(
                    id,
                    &ResumeReplay {
                        to: target.to,
                        turn: target.turn,
                        rewound: Some(seq),
                    },
                )?;
                marked = true;
                Ok(())
            },
        );
        match appended {
            Ok(()) => Ok(PrepareResumeReplay::Prepared),
            Err(error) => {
                // A failed append is not proof the rewind is absent: a write
                // that failed after the bytes reached the file has already
                // retracted the turn, and clearing the marker then would lose
                // the prompt for good — no marker hands it back, and the rewind
                // hides it from `unanswered_prompt`. Clear only a marker the
                // log provably does not need; one naming an absent rewind is
                // `Stale` on the next resume and is dealt with there.
                if marked && self.resume_retraction_is_absent(id, target.to, target.turn) {
                    let _ = self.clear_resume_replay(id);
                }
                Err(error)
            }
        }
    }

    /// Whether the log can be read and does not hold the retraction a failed
    /// append was asked to write. A read that fails proves nothing and answers
    /// `false`, so the marker survives an uncertain commit.
    fn resume_retraction_is_absent(&self, id: &str, to: SeqNo, turn: u64) -> bool {
        match self.load_events(id) {
            Ok(events) => !events.iter().any(|logged| {
                matches!(
                    &logged.event,
                    SessionEvent::Rewound { to: found, turn: found_turn, scope }
                        if *found == to && *found_turn == turn && scope.takes_back_conversation()
                )
            }),
            Err(_) => false,
        }
    }

    /// Read a historical core session under the same no-follow and size bounds as
    /// catalog discovery. Parsing stays in the daemon compatibility layer.
    pub fn read_legacy_bytes(&self, id: &str) -> SessionResult<Vec<u8>> {
        read_regular_file_bounded(
            &self.legacy_path(id)?,
            "legacy session",
            MAX_LEGACY_SESSION_BYTES,
        )
    }

    pub(super) fn path_for(&self, id: &str, extension: &str) -> SessionResult<PathBuf> {
        validate_storage_id(id)?;
        Ok(self.root.join(format!("{id}.{extension}")))
    }

    /// Try to become the sole active runtime for `id`. Contention is reported
    /// as [`SessionStoreError::SessionInUse`] without waiting for the holder;
    /// only a [`lease_is_held`](Self::lease_is_held) probe, which holds the
    /// lock for an instant, is waited out.
    pub fn acquire_lease(&self, id: &str) -> SessionResult<SessionLease> {
        validate_storage_id(id)?;
        fs::create_dir_all(&self.root).map_err(|error| io_at(&self.root, error))?;
        let path = self.lease_path(id)?;
        reject_existing_non_regular(&path)?;
        let file = open_session_lock_file(id, &path)?;
        // Both halves matter here. The probe loop is upstream's: a lease held
        // for an instant (a reader probing it) must not read as "in use".
        // The directory fallback is this branch's: Android's shared storage
        // (FUSE) refuses advisory locks altogether and answers ENOSYS, which
        // used to fail every session creation outright.
        let mut probes_waited_out = 0;
        let lock = loop {
            match fs2::FileExt::try_lock_exclusive(&file) {
                Ok(()) => {
                    verify_session_lock(id, &path, &file)?;
                    break LeaseLock::Flock(file);
                }
                Err(error)
                    if is_file_lock_contention(&error)
                        && probes_waited_out < LEASE_PROBE_RETRIES =>
                {
                    probes_waited_out += 1;
                    std::thread::sleep(LEASE_PROBE_RETRY_DELAY);
                }
                Err(error) if is_file_lock_contention(&error) => {
                    return Err(SessionStoreError::SessionInUse {
                        id: id.to_string(),
                        path,
                    })
                }
                // A filesystem that refuses advisory locks altogether (Android
                // FUSE answers ENOSYS): use the atomic directory instead of
                // failing the session outright.
                Err(error) if lock_unsupported(&error) => {
                    break LeaseLock::Dir(take_lock_dir(id, &path)?)
                }
                Err(error) => return Err(io_at(&path, error)),
            }
        };
        Ok(SessionLease {
            inner: Arc::new(SessionLeaseInner {
                id: id.to_string(),
                path,
                lock,
                deleted: AtomicBool::new(false),
            }),
        })
    }

    /// Whether some runtime — in this process or another — holds `id`'s lease
    /// right now, i.e. has the session open.
    ///
    /// Read-only: a session never leased has no lease file and none is created.
    /// The probe takes a shared lock and drops it at once; an
    /// [`acquire_lease`](Self::acquire_lease) racing it retries past that
    /// instant instead of reporting the session in use.
    pub fn lease_is_held(&self, id: &str) -> SessionResult<bool> {
        let path = self.lease_path(id)?;
        let file = match open_read_file(&path) {
            Ok(file) => file,
            Err(SessionStoreError::NotFound { .. }) => return Ok(false),
            Err(error) => return Err(error),
        };
        match fs2::FileExt::try_lock_shared(&file) {
            Ok(()) => {
                let _ = fs2::FileExt::unlock(&file);
                Ok(false)
            }
            Err(error) if is_file_lock_contention(&error) => Ok(true),
            // No locks here: whoever holds it made the directory [`take_lock_dir`] does.
            Err(error) if lock_unsupported(&error) => {
                let dir = path.with_extension("lease.d");
                Ok(dir.exists() && lock_dir_owner_alive(&dir))
            }
            Err(error) => Err(io_at(&path, error)),
        }
    }

    /// Persist the working-set snapshot (atomic). Overwrites every turn.
    ///
    /// An event session's content is its log: there is no snapshot to write,
    /// and this does nothing.
    pub fn save_snapshot(&self, id: &str, snap: &SessionSnapshot) -> SessionResult<()> {
        if self.is_event_session(id) {
            return Ok(());
        }
        validate_snapshot(snap)?;
        let bytes = serialize_bounded(snap, "snapshot", MAX_SNAPSHOT_BYTES)?;
        self.with_meta_lock(id, || {
            self.ensure_native_writable(id, "save snapshot")?;
            atomic_write(&self.snapshot_path(id)?, &bytes)
        })
    }

    pub fn load_snapshot(&self, id: &str) -> SessionResult<SessionSnapshot> {
        self.load_snapshot_bounded(id, usize::MAX)
    }

    fn load_snapshot_bounded(&self, id: &str, limit: usize) -> SessionResult<SessionSnapshot> {
        if self.is_event_session(id) {
            return self.project_snapshot_bounded(id, limit);
        }
        let bytes = read_regular_file_bounded(
            &self.snapshot_path(id)?,
            "snapshot",
            limit.min(MAX_SNAPSHOT_BYTES),
        )?;
        let snapshot: SessionSnapshot = deserialize(&bytes, "snapshot")?;
        validate_snapshot(&snapshot)?;
        Ok(snapshot)
    }

    pub fn write_meta(&self, meta: &SessionMeta) -> SessionResult<()> {
        self.with_meta_lock(&meta.id, || {
            match self.read_meta(&meta.id) {
                Ok(existing) if existing.owner != meta.owner => {
                    return Err(SessionStoreError::OwnershipConflict {
                        id: meta.id.clone(),
                        owner: existing.owner,
                        operation: "change storage owner outside importer commit",
                    });
                }
                Ok(existing) if existing.owner == StorageOwner::Legacy => {
                    return Err(SessionStoreError::OwnershipConflict {
                        id: meta.id.clone(),
                        owner: existing.owner,
                        operation: "write native metadata",
                    });
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            self.write_meta_unlocked(meta)
        })
    }

    fn write_meta_unlocked(&self, meta: &SessionMeta) -> SessionResult<()> {
        let mut kept;
        let meta = if self.is_event_session(&meta.id) {
            kept = meta.clone();
            kept.format_version = kept
                .format_version
                .max(self.read_meta(&meta.id)?.format_version);
            &kept
        } else {
            meta
        };
        validate_meta(meta)?;
        let bytes = serialize_pretty_bounded(meta, "session meta", MAX_META_BYTES)?;
        let path = self.meta_path(&meta.id)?;
        let result = atomic_write(&path, &bytes);
        self.invalidate_meta_cache_path(&path);
        result
    }

    /// Atomically mutate an existing meta across threads and processes. The advisory
    /// lock covers the whole read-modify-write sequence; `write_meta` alone only
    /// serializes complete replacements and must not be used with a stale prior read.
    pub fn update_meta<T>(
        &self,
        id: &str,
        update: impl FnOnce(&mut SessionMeta) -> T,
    ) -> SessionResult<T> {
        self.with_meta_lock(id, || {
            let mut meta = self.read_meta(id)?;
            if meta.owner == StorageOwner::Legacy {
                return Err(SessionStoreError::OwnershipConflict {
                    id: id.to_string(),
                    owner: StorageOwner::Legacy,
                    operation: "update native metadata",
                });
            }
            let original_owner = meta.owner.clone();
            let result = update(&mut meta);
            ensure_meta_id(id, &meta)?;
            if meta.owner != original_owner {
                return Err(SessionStoreError::OwnershipConflict {
                    id: id.to_string(),
                    owner: meta.owner,
                    operation: "change storage owner through metadata update",
                });
            }
            self.write_meta_unlocked(&meta)?;
            Ok(result)
        })
    }

    pub(crate) fn update_meta_or_insert(
        &self,
        id: &str,
        new_meta: SessionMeta,
        update: impl FnOnce(&mut SessionMeta),
    ) -> SessionResult<()> {
        self.with_meta_lock(id, || {
            let mut meta = match self.read_meta(id) {
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => new_meta,
                Err(error) => return Err(error),
            };
            if meta.owner == StorageOwner::Legacy {
                return Err(SessionStoreError::OwnershipConflict {
                    id: id.to_string(),
                    owner: StorageOwner::Legacy,
                    operation: "update native metadata",
                });
            }
            update(&mut meta);
            ensure_meta_id(id, &meta)?;
            self.write_meta_unlocked(&meta)
        })
    }

    pub(super) fn with_meta_lock<T>(
        &self,
        id: &str,
        operation: impl FnOnce() -> SessionResult<T>,
    ) -> SessionResult<T> {
        validate_storage_id(id)?;
        fs::create_dir_all(&self.root).map_err(|e| io_at(&self.root, e))?;
        let lock_path = self.meta_lock_path(id)?;
        reject_existing_non_regular(&lock_path)?;
        let lock = open_session_lock_file(id, &lock_path)?;
        let _held =
            lock_session_file(&lock, &lock_path, META_LOCK_WAIT_TIMEOUT).map_err(|error| {
                if is_file_lock_contention(&error) {
                    SessionStoreError::SessionInUse {
                        id: id.to_string(),
                        path: lock_path.clone(),
                    }
                } else {
                    io_at(&lock_path, error)
                }
            })?;
        if matches!(_held, SessionLock::Flock) {
            verify_session_lock(id, &lock_path, &lock)?;
        }
        operation()
    }

    /// Atomic write of one artifact, reporting whether a failure already replaced
    /// the target (rename done) — see [`AtomicWriteFailure::mutated`]. Test fault
    /// injection is modelled on the same boundary: `BeforeReplace` leaves the
    /// target untouched, `AfterReplace` fires once the real rename has committed.
    fn commit_atomic_write_tracked(
        &self,
        artifact: CommitArtifact,
        path: &Path,
        bytes: &[u8],
    ) -> Result<(), AtomicWriteFailure> {
        #[cfg(test)]
        {
            self.commit_write_log.lock().unwrap().push(artifact);
            if self.take_commit_write_fault(artifact, CommitFaultTiming::BeforeReplace) {
                return Err(AtomicWriteFailure {
                    error: io_at(
                        path,
                        io::Error::other("injected commit failure before replacement"),
                    ),
                    mutated: false,
                });
            }
        }
        // A meta replacement must drop the cached parse even when a fault after
        // the rename makes this commit report failure: the bytes on disk are the
        // new ones until the rollback (which invalidates again).
        if artifact == CommitArtifact::Meta {
            self.invalidate_meta_cache_path(path);
        }
        atomic_write_tracked(path, bytes)?;
        // A concurrent list can re-cache the pre-rename bytes between the
        // invalidation above and the rename. Drop that again now that the new
        // bytes are on disk.
        if artifact == CommitArtifact::Meta {
            self.invalidate_meta_cache_path(path);
        }
        #[cfg(test)]
        if self.take_commit_write_fault(artifact, CommitFaultTiming::AfterReplace) {
            return Err(AtomicWriteFailure {
                error: io_at(
                    path,
                    io::Error::other("injected commit failure after replacement"),
                ),
                mutated: true,
            });
        }
        Ok(())
    }

    fn commit_atomic_write(
        &self,
        artifact: CommitArtifact,
        path: &Path,
        bytes: &[u8],
    ) -> SessionResult<()> {
        self.commit_atomic_write_tracked(artifact, path, bytes)
            .map_err(|failure| failure.error)
    }

    fn commit_replacements_with_rollback(
        &self,
        id: &str,
        replacements: &[CommitReplacement],
    ) -> SessionResult<()> {
        // Only replacements whose `rename` actually completed are "installed" on
        // disk and owe a rollback. A write that fails BEFORE its rename (e.g. no
        // disk space to write the tmp) leaves its target untouched, so it must
        // NOT be rolled back — rolling back an untouched target is what turned a
        // recoverable disk-full into a false "persistence uncertain" fatal stop.
        let mut installed = Vec::with_capacity(replacements.len());
        for (index, replacement) in replacements.iter().enumerate() {
            match self.commit_atomic_write_tracked(
                replacement.artifact,
                &replacement.path,
                &replacement.after,
            ) {
                Ok(()) => installed.push(index),
                Err(failure) => {
                    // A failure after the rename still left new bytes on the
                    // target, so it too must be unwound.
                    if failure.mutated {
                        installed.push(index);
                    }
                    let commit_error = failure.error;
                    // Nothing was actually replaced on disk (the common disk-full
                    // case: the first write failed before its rename). The last
                    // committed state is fully intact — surface a plain,
                    // recoverable error, NOT an UncertainCommit, so the runtime
                    // keeps the good snapshot instead of fatal-stopping.
                    if installed.is_empty() {
                        return Err(commit_error);
                    }
                    let mut rollback_errors = Vec::new();
                    // Restore the catalog-visible metadata commit point first, then
                    // unwind sidecars in reverse publication order.
                    for installed_index in installed.into_iter().rev() {
                        let installed_replacement = &replacements[installed_index];
                        let rollback = match installed_replacement.before.as_deref() {
                            Some(before) => self.commit_atomic_write(
                                installed_replacement.artifact,
                                &installed_replacement.path,
                                before,
                            ),
                            None => self.commit_atomic_remove(
                                installed_replacement.artifact,
                                &installed_replacement.path,
                            ),
                        };
                        if let Err(rollback_error) = rollback {
                            rollback_errors.push(format!(
                                "{}: {rollback_error}",
                                installed_replacement.path.display()
                            ));
                        }
                    }
                    if rollback_errors.is_empty() {
                        return Err(commit_error);
                    }
                    return Err(SessionStoreError::UncertainCommit {
                        id: id.to_string(),
                        commit_error: commit_error.to_string(),
                        rollback_errors,
                    });
                }
            }
        }
        Ok(())
    }

    fn commit_atomic_remove(&self, artifact: CommitArtifact, path: &Path) -> SessionResult<()> {
        #[cfg(test)]
        {
            self.commit_write_log.lock().unwrap().push(artifact);
            if self.take_commit_write_fault(artifact, CommitFaultTiming::BeforeReplace) {
                return Err(io_at(
                    path,
                    io::Error::other("injected commit failure before removal"),
                ));
            }
        }
        if artifact == CommitArtifact::Meta {
            self.invalidate_meta_cache_path(path);
        }
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(io_at(path, error)),
        }
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| io_at(parent, error))?;
        }
        #[cfg(test)]
        if self.take_commit_write_fault(artifact, CommitFaultTiming::AfterReplace) {
            return Err(io_at(
                path,
                io::Error::other("injected commit failure after removal"),
            ));
        }
        Ok(())
    }

    fn read_snapshot_artifact(&self, id: &str) -> SessionResult<(SessionSnapshot, Vec<u8>)> {
        let bytes =
            read_regular_file_bounded(&self.snapshot_path(id)?, "snapshot", MAX_SNAPSHOT_BYTES)?;
        let snapshot: SessionSnapshot = deserialize(&bytes, "snapshot")?;
        validate_snapshot(&snapshot)?;
        Ok((snapshot, bytes))
    }

    fn read_optional_snapshot_artifact(
        &self,
        id: &str,
    ) -> SessionResult<Option<(SessionSnapshot, Vec<u8>)>> {
        match self.read_snapshot_artifact(id) {
            Ok(artifact) => Ok(Some(artifact)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn read_presentation_artifact(&self, id: &str) -> SessionResult<(PresentationFile, Vec<u8>)> {
        let bytes = read_regular_file_bounded(
            &self.presentation_path(id)?,
            "presentation",
            MAX_PRESENTATION_BYTES,
        )?;
        let presentation: PresentationFile = deserialize(&bytes, "presentation")?;
        presentation.validate()?;
        Ok((presentation, bytes))
    }

    fn read_optional_presentation_artifact(
        &self,
        id: &str,
    ) -> SessionResult<Option<(PresentationFile, Vec<u8>)>> {
        match self.read_presentation_artifact(id) {
            Ok(artifact) => Ok(Some(artifact)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn read_meta_artifact(&self, id: &str) -> SessionResult<(SessionMeta, Vec<u8>)> {
        let bytes =
            read_regular_file_bounded(&self.meta_path(id)?, "session meta", MAX_META_BYTES)?;
        let meta: SessionMeta = deserialize(&bytes, "session meta")?;
        if meta.v > META_VERSION {
            return Err(SessionStoreError::FutureSchema {
                kind: "session meta",
                found: meta.v,
                supported: META_VERSION,
            });
        }
        validate_meta(&meta)?;
        ensure_meta_id(id, &meta)?;
        #[cfg(test)]
        if let Some(pause) = self.meta_read_pause.lock().unwrap().take() {
            pause.entered.wait();
            pause.resume.wait();
        }
        Ok((meta, bytes))
    }

    fn read_optional_meta_artifact(
        &self,
        id: &str,
    ) -> SessionResult<Option<(SessionMeta, Vec<u8>)>> {
        match self.read_meta_artifact(id) {
            Ok(artifact) => Ok(Some(artifact)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    #[cfg(test)]
    fn take_commit_write_fault(&self, artifact: CommitArtifact, timing: CommitFaultTiming) -> bool {
        let mut faults = self.commit_write_faults.lock().unwrap();
        if faults
            .front()
            .is_some_and(|fault| fault.artifact == artifact && fault.timing == timing)
        {
            faults.pop_front();
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    fn fail_commit_write(&self, artifact: CommitArtifact, timing: CommitFaultTiming) {
        self.commit_write_faults
            .lock()
            .unwrap()
            .push_back(CommitWriteFault { artifact, timing });
    }

    #[cfg(test)]
    fn take_commit_write_log(&self) -> Vec<CommitArtifact> {
        std::mem::take(&mut *self.commit_write_log.lock().unwrap())
    }

    pub fn read_meta(&self, id: &str) -> SessionResult<SessionMeta> {
        let bytes =
            read_regular_file_bounded(&self.meta_path(id)?, "session meta", MAX_META_BYTES)?;
        let meta: SessionMeta = deserialize(&bytes, "session meta")?;
        // The forward-compat seam, READER-ENFORCED (same rule as the kernel's
        // SNAPSHOT_VERSION check): a file from a future breaking schema may still
        // deserialize under this layout — refuse rather than silently misinterpret.
        if meta.v > META_VERSION {
            return Err(SessionStoreError::FutureSchema {
                kind: "session meta",
                found: meta.v,
                supported: META_VERSION,
            });
        }
        validate_meta(&meta)?;
        if meta.id != id {
            return Err(SessionStoreError::Corrupt {
                kind: "session meta",
                message: t(Msg::CapFileIdNotMatchStoredId {
                    id: &format!("{:?}", id),
                    other: &format!("{:?}", meta.id),
                })
                .into_owned(),
            });
        }
        #[cfg(test)]
        if let Some(pause) = self.meta_read_pause.lock().unwrap().take() {
            pause.entered.wait();
            pause.resume.wait();
        }
        Ok(meta)
    }

    pub fn write_presentation(
        &self,
        id: &str,
        presentation: &PresentationFile,
    ) -> SessionResult<()> {
        self.with_meta_lock(id, || {
            self.ensure_native_writable(id, "write presentation")?;
            self.write_presentation_unlocked(id, presentation)
        })
    }

    fn write_presentation_unlocked(
        &self,
        id: &str,
        presentation: &PresentationFile,
    ) -> SessionResult<()> {
        presentation.validate()?;
        let bytes = serialize_pretty_bounded(presentation, "presentation", MAX_PRESENTATION_BYTES)?;
        atomic_write(&self.presentation_path(id)?, &bytes)
    }

    pub fn read_presentation(&self, id: &str) -> SessionResult<PresentationFile> {
        self.read_presentation_bounded(id, usize::MAX)
    }

    fn read_presentation_bounded(&self, id: &str, limit: usize) -> SessionResult<PresentationFile> {
        let bytes = read_regular_file_bounded(
            &self.presentation_path(id)?,
            "presentation",
            limit.min(MAX_PRESENTATION_BYTES),
        )?;
        let presentation: PresentationFile = deserialize(&bytes, "presentation")?;
        presentation.validate()?;
        Ok(presentation)
    }

    /// Load the complete authoritative native state. A legacy/unconfirmed owner or
    /// any missing artifact is an explicit error; callers must cut over through the
    /// importer instead of manufacturing defaults.
    pub fn load_native_session(&self, id: &str) -> SessionResult<LoadedSession> {
        self.load_native_session_bounded(id, usize::MAX)
    }

    /// [`Self::load_native_session`] with the log it was folded from, for a reader that
    /// needs more of it than the conversation. `None`: a session kept as a snapshot.
    pub fn load_native_session_with_events(
        &self,
        id: &str,
    ) -> SessionResult<(LoadedSession, Option<Vec<LoggedEvent>>)> {
        if self.is_event_session(id) {
            let (loaded, events) = self.load_event_session_with_events(id, usize::MAX)?;
            return Ok((loaded, Some(events)));
        }
        Ok((self.load_native_session(id)?, None))
    }

    /// The same strict native aggregate, with a caller-specific per-content-file
    /// ceiling enforced on the open reader (including growth during a read).
    /// Metadata retains its existing independent MAX_META_BYTES bound.
    pub fn load_native_session_bounded(
        &self,
        id: &str,
        limit: usize,
    ) -> SessionResult<LoadedSession> {
        if self.is_event_session(id) {
            return Ok(self.load_event_session_with_events(id, limit)?.0);
        }
        self.with_meta_lock(id, || self.load_native_session_unlocked_bounded(id, limit))
    }

    fn load_native_session_unlocked(&self, id: &str) -> SessionResult<LoadedSession> {
        self.load_native_session_unlocked_bounded(id, usize::MAX)
    }

    fn load_native_session_unlocked_bounded(
        &self,
        id: &str,
        limit: usize,
    ) -> SessionResult<LoadedSession> {
        let meta = self.read_native_meta(id)?;
        let snapshot = self.load_snapshot_bounded(id, limit)?;
        let presentation = match self.read_presentation_bounded(id, limit) {
            // An event session has display-only entries only if something added
            // them.
            Err(error) if self.is_event_session(id) && error.kind() == io::ErrorKind::NotFound => {
                PresentationFile::default()
            }
            other => other?,
        };
        Ok(LoadedSession {
            meta,
            snapshot,
            presentation,
        })
    }

    fn read_native_meta(&self, id: &str) -> SessionResult<SessionMeta> {
        let meta = self.read_meta(id)?;
        if meta.needs_newer_version() {
            return Err(SessionStoreError::FutureSchema {
                kind: "session events",
                found: meta.format_version,
                supported: atomcode_kernel::session::SESSION_FORMAT_VERSION,
            });
        }
        if meta.owner != StorageOwner::Native {
            return Err(SessionStoreError::OwnershipConflict {
                id: id.to_string(),
                owner: meta.owner,
                operation: "load native session",
            });
        }
        Ok(meta)
    }

    /// An event session's strict aggregate and the facts its projection was made
    /// from, in one log read. Resume both decides whether a prompt is pending and
    /// returns the projected conversation; reading the same log twice is not free.
    ///
    /// The log is read without the metadata lock, which a rename, a usage record
    /// and the end of a turn all wait for. What sits beside it is read under the
    /// lock before and after: the same both times, no change to the session was
    /// committed in between, and the parts belong together as if read at once.
    fn load_event_session_with_events(
        &self,
        id: &str,
        limit: usize,
    ) -> SessionResult<(LoadedSession, Vec<LoggedEvent>)> {
        let beside = || {
            let meta = self.read_native_meta(id)?;
            let presentation = match self.read_presentation_bounded(id, limit) {
                // An event session has display-only entries only if something
                // added them.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    PresentationFile::default()
                }
                other => other?,
            };
            Ok((meta, presentation))
        };
        let read = |meta, presentation| {
            let (_, events) = self.read_event_log_bounded(id, limit)?;
            Ok((
                LoadedSession {
                    meta,
                    snapshot: super::events::snapshot_of(&events),
                    presentation,
                },
                events,
            ))
        };
        for _ in 0..UNLOCKED_LOG_READS {
            let (meta, presentation) = self.with_meta_lock(id, beside)?;
            // A read that fails may have met a rollback cutting the log: the
            // one under the lock says.
            let Ok(loaded) = read(meta, presentation) else {
                break;
            };
            #[cfg(test)]
            self.pause_after_log_read();
            let (meta, presentation) = self.with_meta_lock(id, beside)?;
            if loaded.0.meta == meta && loaded.0.presentation == presentation {
                return Ok(loaded);
            }
        }
        self.with_meta_lock(id, || {
            let (meta, presentation) = beside()?;
            read(meta, presentation)
        })
    }

    /// Inspect or explicitly repair the one safe incomplete-native state: valid
    /// native metadata and snapshot with an absent presentation sidecar.
    ///
    /// Existing presentation bytes are never replaced. The caller must hold the
    /// active session lease so a runtime cannot publish a concurrent aggregate.
    pub fn repair_missing_presentation(
        &self,
        lease: &SessionLease,
        apply: bool,
    ) -> SessionResult<NativeSessionRepairOutcome> {
        self.validate_active_lease(lease)?;
        // Nothing of an event session's is missing without its presentation.
        if self.is_event_session(lease.id()) {
            return self
                .load_native_session(lease.id())
                .map(NativeSessionRepairOutcome::Healthy);
        }
        self.with_meta_lock(lease.id(), || {
            let id = lease.id();
            let meta = self.read_meta(id)?;
            if meta.owner != StorageOwner::Native {
                return Err(SessionStoreError::OwnershipConflict {
                    id: id.to_string(),
                    owner: meta.owner,
                    operation: "repair missing presentation",
                });
            }
            let snapshot = self.load_snapshot(id)?;
            let presentation_path = self.presentation_path(id)?;
            match self.read_presentation(id) {
                Ok(presentation) => Ok(NativeSessionRepairOutcome::Healthy(LoadedSession {
                    meta,
                    snapshot,
                    presentation,
                })),
                Err(SessionStoreError::NotFound { path }) if path == presentation_path => {
                    if !apply {
                        return Ok(NativeSessionRepairOutcome::RepairableMissingPresentation {
                            meta,
                            snapshot,
                        });
                    }
                    self.write_presentation_unlocked(id, &PresentationFile::default())?;
                    self.load_native_session_unlocked(id)
                        .map(NativeSessionRepairOutcome::Repaired)
                }
                Err(error) => Err(error),
            }
        })
    }

    /// Clone one complete committed native aggregate under a new identity.
    ///
    /// The source may be owned by another active runtime: readers take the
    /// short-lived metadata lock and observe one committed aggregate, while the
    /// source runtime keeps its independent lifetime lease. The destination is
    /// published under a new exclusive lease and returned to the caller for
    /// direct transfer into its runtime.
    pub fn fork_native_session(
        &self,
        source_id: &str,
        destination_id: &str,
        now_ms: i64,
    ) -> SessionResult<(LoadedSession, SessionLease)> {
        self.copy_native_session(source_id, destination_id, now_ms, false)
    }

    /// Explicitly branch the committed state of a session held elsewhere.
    /// Unlike `branch_native_session`, this never modifies the source: its
    /// runtime retains ownership. The destination is independent of automatic
    /// busy-fork collapse and garbage collection.
    pub fn branch_committed_session(
        &self,
        source_id: &str,
        destination_id: &str,
        now_ms: i64,
    ) -> SessionResult<(LoadedSession, SessionLease)> {
        self.copy_native_session(source_id, destination_id, now_ms, true)
    }

    /// Explicit user branch: retain provenance in the event header, but keep an
    /// independent catalog identity instead of automatic busy-fork collapse/GC.
    pub fn branch_native_session(
        &self,
        source: &SessionLease,
        destination_id: &str,
        now_ms: i64,
    ) -> SessionResult<(LoadedSession, SessionLease)> {
        self.validate_lease(source)?;
        let copied = self.copy_native_session(source.id(), destination_id, now_ms, true)?;
        // An intentional branch also keeps its chosen return point. Otherwise
        // an unused automatic busy-session fork could still be collapsed/reaped.
        if let Err(error) = self.update_meta(source.id(), |meta| meta.fork_info = None) {
            self.delete(&copied.1)?;
            return Err(error);
        }
        Ok(copied)
    }

    fn copy_native_session(
        &self,
        source_id: &str,
        destination_id: &str,
        now_ms: i64,
        explicit: bool,
    ) -> SessionResult<(LoadedSession, SessionLease)> {
        let source = self.load_native_session(source_id)?;
        if !explicit {
            self.reap_abandoned_forks(&source);
        }
        let destination_lease = self.acquire_lease(destination_id)?;
        let source_name_was_placeholder =
            SessionMeta::name_needs_fallback(&source.meta.name, source_id);
        let root_id = source
            .meta
            .fork_info
            .as_ref()
            .map(|fork| fork.root_id.clone())
            .unwrap_or_else(|| source_id.to_string());
        let mut meta = source.meta.clone();
        meta.id = destination_id.to_string();
        meta.name = if source_name_was_placeholder {
            format!("session-{destination_id}")
        } else {
            source.meta.name.clone()
        };
        meta.created_at = now_ms;
        meta.updated_at = now_ms;
        // The parent's to record. A copy is named by its own prompts.
        meta.name_unlogged = false;
        meta.owner = StorageOwner::Native;
        meta.import_info = None;
        meta.fork_info = Some(ForkInfo {
            root_id,
            parent_id: source_id.to_string(),
            forked_at_ms: now_ms,
            base_message_count: source.meta.message_count,
            base_turn_count: source.meta.turn_count,
        });
        if explicit {
            meta.fork_info = None;
            meta.origin = SessionOrigin::Manual;
            meta.name = format!("{} (fork)", source.meta.name);
        }
        if self.is_event_session(source_id) {
            self.fork_event_session(
                source_id,
                &destination_lease,
                &meta,
                &source.presentation,
                now_ms,
            )?;
            let forked = match self.load_native_session(destination_id) {
                Ok(forked) => forked,
                Err(error) => {
                    self.delete(&destination_lease)?;
                    return Err(error);
                }
            };
            return Ok((forked, destination_lease));
        }
        let forked = LoadedSession {
            meta,
            snapshot: source.snapshot,
            presentation: source.presentation,
        };
        self.commit_native_import(
            &destination_lease,
            Some(&forked.snapshot),
            Some(&forked.presentation),
            &forked.meta,
        )?;
        #[cfg(feature = "tools")]
        {
            // `through.turn` is a turn id, and `meta.turn_count` counts finished
            // turns: an undone or stat-less turn leaves a gap between the two. The
            // snapshot's high-water mark, or the highest id its messages carry, is
            // the id the fork reaches; a snapshot from before either field is
            // bounded by its finished-turn count, as it always was.
            let last_turn = forked
                .snapshot
                .turn_counter
                .max(
                    forked
                        .snapshot
                        .messages
                        .iter()
                        .filter_map(|message| message.meta.as_ref().map(|meta| meta.turn_id))
                        .max()
                        .unwrap_or(0),
                )
                .max(u64::from(forked.meta.turn_count));
            self.carry_todo_sidecar(source_id, destination_id, last_turn);
        }
        Ok((forked, destination_lease))
    }

    /// Best-effort GC for automatic forks that were created but never used.
    fn reap_abandoned_forks(&self, source: &LoadedSession) {
        let root_id = source
            .meta
            .fork_info
            .as_ref()
            .map(|fork| fork.root_id.as_str())
            .unwrap_or(source.meta.id.as_str());
        for candidate in self.list() {
            if candidate.id == source.meta.id || candidate.id == root_id {
                continue;
            }
            let Some(lineage) = candidate.fork_info.as_ref() else {
                continue;
            };
            if lineage.root_id != root_id
                || candidate.message_count != lineage.base_message_count
                || candidate.turn_count != lineage.base_turn_count
                || candidate.updated_at != lineage.forked_at_ms
            {
                continue;
            }
            let Ok(lease) = self.acquire_lease(&candidate.id) else {
                continue;
            };
            let Ok(loaded) = self.load_native_session(&candidate.id) else {
                continue;
            };
            let Some(confirmed) = loaded.meta.fork_info.as_ref() else {
                continue;
            };
            if confirmed != lineage
                || loaded.meta.message_count != confirmed.base_message_count
                || loaded.meta.turn_count != confirmed.base_turn_count
                || loaded.meta.updated_at != confirmed.forked_at_ms
                || !self.nothing_of_its_own(&candidate.id)
            {
                continue;
            }
            let _ = self.delete(&lease);
        }
    }

    /// Whether nobody said anything in a fork: its log has no turn but its parent's.
    fn nothing_of_its_own(&self, id: &str) -> bool {
        if self.is_event_session(id) {
            let (Ok(header), Ok(events)) = (self.read_event_header(id), self.load_events(id))
            else {
                return false;
            };
            return !events.iter().skip(header.inherited).any(|logged| {
                matches!(
                    logged.event,
                    atomcode_kernel::session::SessionEvent::TurnStart { .. }
                )
            });
        }
        let Ok(path) = self.jsonl_path(id) else {
            return false;
        };
        match fs::symlink_metadata(path) {
            Ok(metadata) => metadata.file_type().is_file() && metadata.len() == 0,
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        }
    }

    /// Publish a prepared legacy import under the caller's active session lease.
    /// Every payload is validated/serialized before the first target changes and
    /// `meta(owner=native)` is always the final reader-visible commit point.
    /// `None` preserves an already-valid native artifact selected by the importer.
    pub fn commit_native_import(
        &self,
        lease: &SessionLease,
        snapshot: Option<&SessionSnapshot>,
        presentation: Option<&PresentationFile>,
        meta: &SessionMeta,
    ) -> SessionResult<()> {
        self.validate_lease(lease)?;
        if meta.id != lease.id() {
            return Err(SessionStoreError::Corrupt {
                kind: "session import",
                message: t(Msg::CapLeaseIdMatchImportedMetaId {
                    id: &format!("{:?}", lease.id()),
                    other: &format!("{:?}", meta.id),
                })
                .into_owned(),
            });
        }
        if meta.owner != StorageOwner::Native {
            return Err(SessionStoreError::Corrupt {
                kind: "session import",
                message: "commit point requires owner=native".into(),
            });
        }

        let snapshot_bytes = snapshot
            .map(|snapshot| {
                validate_snapshot(snapshot)?;
                serialize_bounded(snapshot, "snapshot", MAX_SNAPSHOT_BYTES)
            })
            .transpose()?;
        let presentation_bytes = presentation
            .map(|presentation| {
                presentation.validate()?;
                serialize_pretty_bounded(presentation, "presentation", MAX_PRESENTATION_BYTES)
            })
            .transpose()?;
        validate_meta(meta)?;
        let meta_bytes = serialize_pretty_bounded(meta, "session meta", MAX_META_BYTES)?;

        self.with_meta_lock(lease.id(), || {
            self.cleanup_import_staging(lease.id())?;
            let current_meta = self.read_optional_meta_artifact(lease.id())?;
            match current_meta.as_ref().map(|(meta, _)| meta) {
                None => {
                    if snapshot.is_none() || presentation.is_none() {
                        return Err(SessionStoreError::Corrupt {
                            kind: "session import",
                            message: "a new native aggregate requires snapshot and presentation"
                                .into(),
                        });
                    }
                }
                Some(existing) if existing.owner == StorageOwner::Legacy => {}
                Some(existing) if existing.owner == StorageOwner::Native && existing == meta => {}
                Some(existing) => {
                    return Err(SessionStoreError::OwnershipConflict {
                        id: lease.id().to_string(),
                        owner: existing.owner.clone(),
                        operation: "replace import metadata without expected-state CAS",
                    });
                }
            }
            let replacing_legacy_sidecars = current_meta
                .as_ref()
                .is_some_and(|(meta, _)| meta.owner == StorageOwner::Legacy);
            let (current_snapshot, invalid_snapshot_preimage) =
                match self.read_optional_snapshot_artifact(lease.id()) {
                    Err(SessionStoreError::Corrupt { .. })
                        if replacing_legacy_sidecars && snapshot.is_some() =>
                    {
                        (
                            None,
                            Some(read_regular_file_bounded(
                                &self.snapshot_path(lease.id())?,
                                "snapshot",
                                MAX_SNAPSHOT_BYTES,
                            )?),
                        )
                    }
                    result => (result?, None),
                };
            let (current_presentation, invalid_presentation_preimage) =
                match self.read_optional_presentation_artifact(lease.id()) {
                    Err(SessionStoreError::Corrupt { .. })
                        if replacing_legacy_sidecars && presentation.is_some() =>
                    {
                        (
                            None,
                            Some(read_regular_file_bounded(
                                &self.presentation_path(lease.id())?,
                                "presentation",
                                MAX_PRESENTATION_BYTES,
                            )?),
                        )
                    }
                    result => (result?, None),
                };
            if current_meta
                .as_ref()
                .is_some_and(|(existing, _)| existing.owner == StorageOwner::Native)
                && (snapshot.is_some_and(|snapshot| {
                    current_snapshot.as_ref().map(|(current, _)| current) != Some(snapshot)
                }) || presentation.is_some_and(|presentation| {
                    current_presentation.as_ref().map(|(current, _)| current) != Some(presentation)
                }))
            {
                return Err(SessionStoreError::OwnershipConflict {
                    id: lease.id().to_string(),
                    owner: StorageOwner::Native,
                    operation: "replace native sidecars without expected-state CAS",
                });
            }
            self.publish_native_import_locked(
                lease.id(),
                current_meta,
                current_snapshot,
                current_presentation,
                invalid_snapshot_preimage,
                invalid_presentation_preimage,
                snapshot,
                snapshot_bytes.as_deref(),
                presentation,
                presentation_bytes.as_deref(),
                meta,
                &meta_bytes,
            )
        })
    }

    /// Publish an import only if all existing native artifacts still match the
    /// state observed by the importer. `None` in the expected sidecars means the
    /// file was absent, not "ignore this artifact". A conflict performs no writes
    /// and returns the complete fresh state so the caller can recompute safely.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_native_import_if_unchanged(
        &self,
        lease: &SessionLease,
        expected_meta: &SessionMeta,
        expected_snapshot: Option<&SessionSnapshot>,
        expected_presentation: Option<&PresentationFile>,
        snapshot: Option<&SessionSnapshot>,
        presentation: Option<&PresentationFile>,
        meta: &SessionMeta,
    ) -> SessionResult<NativeImportCommitOutcome> {
        self.validate_lease(lease)?;
        ensure_meta_id(lease.id(), expected_meta)?;
        ensure_meta_id(lease.id(), meta)?;
        if meta.owner != StorageOwner::Native {
            return Err(SessionStoreError::Corrupt {
                kind: "session import",
                message: "commit point requires owner=native".into(),
            });
        }
        if expected_meta.owner != StorageOwner::Unconfirmed {
            return Err(SessionStoreError::OwnershipConflict {
                id: lease.id().to_string(),
                owner: expected_meta.owner.clone(),
                operation: "commit native import through unconfirmed-state CAS",
            });
        }
        validate_meta(expected_meta)?;
        validate_meta(meta)?;
        if let Some(snapshot) = expected_snapshot {
            validate_snapshot(snapshot)?;
        }
        if let Some(presentation) = expected_presentation {
            presentation.validate()?;
        }
        let snapshot_bytes = snapshot
            .map(|snapshot| {
                validate_snapshot(snapshot)?;
                serialize_bounded(snapshot, "snapshot", MAX_SNAPSHOT_BYTES)
            })
            .transpose()?;
        let presentation_bytes = presentation
            .map(|presentation| {
                presentation.validate()?;
                serialize_pretty_bounded(presentation, "presentation", MAX_PRESENTATION_BYTES)
            })
            .transpose()?;
        let meta_bytes = serialize_pretty_bounded(meta, "session meta", MAX_META_BYTES)?;

        self.with_meta_lock(lease.id(), || {
            self.cleanup_import_staging(lease.id())?;
            let Some(current_meta) = self.read_optional_meta_artifact(lease.id())? else {
                return Err(SessionStoreError::NotFound {
                    path: self.meta_path(lease.id())?,
                });
            };
            let current_snapshot = self.read_optional_snapshot_artifact(lease.id())?;
            let current_presentation = self.read_optional_presentation_artifact(lease.id())?;
            if current_meta.0 != *expected_meta
                || current_snapshot.as_ref().map(|(snapshot, _)| snapshot) != expected_snapshot
                || current_presentation
                    .as_ref()
                    .map(|(presentation, _)| presentation)
                    != expected_presentation
            {
                return Ok(NativeImportCommitOutcome::Conflict {
                    meta: current_meta.0,
                    snapshot: current_snapshot.map(|(snapshot, _)| snapshot),
                    presentation: current_presentation.map(|(presentation, _)| presentation),
                });
            }
            self.publish_native_import_locked(
                lease.id(),
                Some(current_meta),
                current_snapshot,
                current_presentation,
                None,
                None,
                snapshot,
                snapshot_bytes.as_deref(),
                presentation,
                presentation_bytes.as_deref(),
                meta,
                &meta_bytes,
            )?;
            Ok(NativeImportCommitOutcome::Committed(meta.clone()))
        })
    }

    /// Replace a previously committed empty metadata-only import when every
    /// native artifact still exactly matches the state inspected by the
    /// compatibility importer. This is intentionally narrower than a general
    /// native overwrite: only an empty aggregate with metadata-only provenance
    /// may be replaced by a populated full import of the same legacy source.
    #[allow(clippy::too_many_arguments)]
    pub fn recover_empty_metadata_only_import_if_unchanged(
        &self,
        lease: &SessionLease,
        expected_meta: &SessionMeta,
        expected_snapshot: &SessionSnapshot,
        expected_presentation: &PresentationFile,
        snapshot: &SessionSnapshot,
        presentation: &PresentationFile,
        meta: &SessionMeta,
    ) -> SessionResult<NativeImportCommitOutcome> {
        self.validate_lease(lease)?;
        ensure_meta_id(lease.id(), expected_meta)?;
        ensure_meta_id(lease.id(), meta)?;
        let expected_import = expected_meta.import_info.as_ref();
        let replacement_import = meta.import_info.as_ref();
        let valid_recovery = expected_meta.owner == StorageOwner::Native
            && expected_meta.message_count == 0
            && expected_snapshot.messages.is_empty()
            && expected_presentation.entries.is_empty()
            && expected_import.is_some_and(|info| info.kind == ImportKind::MetadataOnly)
            && meta.owner == StorageOwner::Native
            && !snapshot.messages.is_empty()
            && replacement_import.is_some_and(|info| {
                info.kind == ImportKind::Full
                    && expected_import.is_some_and(|expected| {
                        expected.source_sha256 == info.source_sha256
                            && expected.legacy_schema == info.legacy_schema
                    })
            });
        if !valid_recovery {
            return Err(SessionStoreError::Corrupt {
                kind: "session import recovery",
                message: "recovery requires an empty metadata-only native aggregate and a \
                          populated full import of the same legacy source"
                    .into(),
            });
        }
        validate_meta(expected_meta)?;
        validate_snapshot(expected_snapshot)?;
        expected_presentation.validate()?;
        validate_meta(meta)?;
        validate_snapshot(snapshot)?;
        presentation.validate()?;
        let snapshot_bytes = serialize_bounded(snapshot, "snapshot", MAX_SNAPSHOT_BYTES)?;
        let presentation_bytes =
            serialize_pretty_bounded(presentation, "presentation", MAX_PRESENTATION_BYTES)?;
        let meta_bytes = serialize_pretty_bounded(meta, "session meta", MAX_META_BYTES)?;

        self.with_meta_lock(lease.id(), || {
            self.cleanup_import_staging(lease.id())?;
            let Some(current_meta) = self.read_optional_meta_artifact(lease.id())? else {
                return Err(SessionStoreError::NotFound {
                    path: self.meta_path(lease.id())?,
                });
            };
            let current_snapshot = self.read_optional_snapshot_artifact(lease.id())?;
            let current_presentation = self.read_optional_presentation_artifact(lease.id())?;
            if current_meta.0 != *expected_meta
                || current_snapshot.as_ref().map(|(value, _)| value) != Some(expected_snapshot)
                || current_presentation.as_ref().map(|(value, _)| value)
                    != Some(expected_presentation)
            {
                return Ok(NativeImportCommitOutcome::Conflict {
                    meta: current_meta.0,
                    snapshot: current_snapshot.map(|(value, _)| value),
                    presentation: current_presentation.map(|(value, _)| value),
                });
            }
            self.publish_native_import_locked(
                lease.id(),
                Some(current_meta),
                current_snapshot,
                current_presentation,
                None,
                None,
                Some(snapshot),
                Some(&snapshot_bytes),
                Some(presentation),
                Some(&presentation_bytes),
                meta,
                &meta_bytes,
            )?;
            Ok(NativeImportCommitOutcome::Committed(meta.clone()))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_native_import_locked(
        &self,
        id: &str,
        current_meta: Option<(SessionMeta, Vec<u8>)>,
        current_snapshot: Option<(SessionSnapshot, Vec<u8>)>,
        current_presentation: Option<(PresentationFile, Vec<u8>)>,
        invalid_snapshot_preimage: Option<Vec<u8>>,
        invalid_presentation_preimage: Option<Vec<u8>>,
        snapshot: Option<&SessionSnapshot>,
        snapshot_bytes: Option<&[u8]>,
        presentation: Option<&PresentationFile>,
        presentation_bytes: Option<&[u8]>,
        meta: &SessionMeta,
        meta_bytes: &[u8],
    ) -> SessionResult<()> {
        let final_snapshot = snapshot
            .or_else(|| current_snapshot.as_ref().map(|(snapshot, _)| snapshot))
            .ok_or_else(|| SessionStoreError::NotFound {
                path: self.snapshot_path(id).expect("validated session id"),
            })?;
        validate_snapshot(final_snapshot)?;
        let final_presentation = presentation
            .or_else(|| {
                current_presentation
                    .as_ref()
                    .map(|(presentation, _)| presentation)
            })
            .ok_or_else(|| SessionStoreError::NotFound {
                path: self.presentation_path(id).expect("validated session id"),
            })?;
        final_presentation.validate()?;

        let mut replacements = Vec::with_capacity(3);
        if let Some(snapshot) = snapshot {
            if current_snapshot.as_ref().map(|(current, _)| current) != Some(snapshot) {
                replacements.push(CommitReplacement {
                    artifact: CommitArtifact::Snapshot,
                    path: self.snapshot_path(id)?,
                    before: current_snapshot
                        .as_ref()
                        .map(|(_, bytes)| bytes.clone())
                        .or_else(|| invalid_snapshot_preimage.clone()),
                    after: snapshot_bytes
                        .expect("serialized supplied snapshot")
                        .to_vec(),
                });
            }
        }
        if let Some(presentation) = presentation {
            if current_presentation.as_ref().map(|(current, _)| current) != Some(presentation) {
                replacements.push(CommitReplacement {
                    artifact: CommitArtifact::Presentation,
                    path: self.presentation_path(id)?,
                    before: current_presentation
                        .as_ref()
                        .map(|(_, bytes)| bytes.clone())
                        .or_else(|| invalid_presentation_preimage.clone()),
                    after: presentation_bytes
                        .expect("serialized supplied presentation")
                        .to_vec(),
                });
            }
        }
        if current_meta.as_ref().map(|(current, _)| current) != Some(meta) {
            replacements.push(CommitReplacement {
                artifact: CommitArtifact::Meta,
                path: self.meta_path(id)?,
                before: current_meta.as_ref().map(|(_, bytes)| bytes.clone()),
                after: meta_bytes.to_vec(),
            });
        }
        self.commit_replacements_with_rollback(id, &replacements)
    }

    /// Publish the durable intent for a full legacy cutover before replacing any
    /// snapshot or presentation sidecar. A subsequent importer run can therefore
    /// distinguish an interrupted cutover from an owner-native session whose
    /// historical metadata is missing.
    pub fn begin_legacy_import(
        &self,
        lease: &SessionLease,
        intent_meta: &SessionMeta,
    ) -> SessionResult<()> {
        self.validate_lease(lease)?;
        ensure_meta_id(lease.id(), intent_meta)?;
        if intent_meta.owner != StorageOwner::Legacy {
            return Err(SessionStoreError::Corrupt {
                kind: "session import",
                message: "legacy import intent requires owner=legacy".into(),
            });
        }
        if intent_meta.import_info.is_some() {
            return Err(SessionStoreError::Corrupt {
                kind: "session import",
                message: "legacy import intent must not claim completed import provenance".into(),
            });
        }
        validate_meta(intent_meta)?;
        let meta_bytes = serialize_pretty_bounded(intent_meta, "session meta", MAX_META_BYTES)?;

        self.with_meta_lock(lease.id(), || {
            match self.read_meta(lease.id()) {
                Ok(existing) if existing.owner == StorageOwner::Native => {
                    return Err(SessionStoreError::OwnershipConflict {
                        id: lease.id().to_string(),
                        owner: StorageOwner::Native,
                        operation: "begin legacy import",
                    });
                }
                Ok(existing) if existing.owner == StorageOwner::Unconfirmed => {
                    return Err(SessionStoreError::OwnershipConflict {
                        id: lease.id().to_string(),
                        owner: StorageOwner::Unconfirmed,
                        operation: "begin legacy import without expected-state CAS",
                    });
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let path = self.meta_path(lease.id())?;
            let result = atomic_write(&path, &meta_bytes);
            self.invalidate_meta_cache_path(&path);
            result
        })
    }

    /// Publish a legacy import intent only if the complete pre-cutover aggregate
    /// still matches the state observed by the importer. `None` is an exact
    /// expectation that the artifact is absent. A conflict performs no writes.
    #[allow(clippy::too_many_arguments)]
    pub fn begin_legacy_import_if_unchanged(
        &self,
        lease: &SessionLease,
        expected_meta: Option<&SessionMeta>,
        expected_snapshot: Option<&SessionSnapshot>,
        expected_presentation: Option<&PresentationFile>,
        intent_meta: &SessionMeta,
    ) -> SessionResult<bool> {
        self.validate_lease(lease)?;
        ensure_meta_id(lease.id(), intent_meta)?;
        if let Some(expected_meta) = expected_meta {
            ensure_meta_id(lease.id(), expected_meta)?;
            validate_meta(expected_meta)?;
            if expected_meta.owner != StorageOwner::Unconfirmed {
                return Err(SessionStoreError::OwnershipConflict {
                    id: lease.id().to_string(),
                    owner: expected_meta.owner.clone(),
                    operation: "begin legacy import with expected-state CAS",
                });
            }
        }
        if let Some(expected_snapshot) = expected_snapshot {
            validate_snapshot(expected_snapshot)?;
        }
        if let Some(expected_presentation) = expected_presentation {
            expected_presentation.validate()?;
        }
        if intent_meta.owner != StorageOwner::Legacy || intent_meta.import_info.is_some() {
            return Err(SessionStoreError::Corrupt {
                kind: "session import",
                message: "legacy import intent must use owner=legacy without completed provenance"
                    .into(),
            });
        }
        validate_meta(intent_meta)?;
        let intent_bytes = serialize_pretty_bounded(intent_meta, "session meta", MAX_META_BYTES)?;

        self.with_meta_lock(lease.id(), || {
            let current_meta = self.read_optional_meta_artifact(lease.id())?;
            let current_snapshot = self.read_optional_snapshot_artifact(lease.id())?;
            let current_presentation = self.read_optional_presentation_artifact(lease.id())?;
            if current_meta.as_ref().map(|(meta, _)| meta) != expected_meta
                || current_snapshot.as_ref().map(|(snapshot, _)| snapshot) != expected_snapshot
                || current_presentation
                    .as_ref()
                    .map(|(presentation, _)| presentation)
                    != expected_presentation
            {
                return Ok(false);
            }
            self.commit_atomic_write(
                CommitArtifact::Meta,
                &self.meta_path(lease.id())?,
                &intent_bytes,
            )?;
            Ok(true)
        })
    }

    /// Commit a prepared owner-native metadata repair only if metadata, snapshot,
    /// and presentation still match the state on which the repair was based. The
    /// sidecars are CAS evidence only and are never rewritten by this operation.
    pub fn commit_native_sidecar_repair_if_unchanged(
        &self,
        lease: &SessionLease,
        expected_meta: &SessionMeta,
        expected_snapshot: &SessionSnapshot,
        expected_presentation: &PresentationFile,
        repaired_meta: &SessionMeta,
    ) -> SessionResult<bool> {
        self.validate_lease(lease)?;
        ensure_meta_id(lease.id(), expected_meta)?;
        ensure_meta_id(lease.id(), repaired_meta)?;
        if expected_meta.owner != StorageOwner::Native
            || repaired_meta.owner != StorageOwner::Native
        {
            return Err(SessionStoreError::Corrupt {
                kind: "session sidecar repair",
                message: "sidecar repair requires owner=native metadata".into(),
            });
        }
        validate_meta(expected_meta)?;
        validate_meta(repaired_meta)?;
        validate_snapshot(expected_snapshot)?;
        expected_presentation.validate()?;
        let repaired_meta_bytes =
            serialize_pretty_bounded(repaired_meta, "session meta", MAX_META_BYTES)?;

        self.with_meta_lock(lease.id(), || {
            let current_meta = self.read_meta(lease.id())?;
            if current_meta.owner != StorageOwner::Native {
                return Err(SessionStoreError::OwnershipConflict {
                    id: lease.id().to_string(),
                    owner: current_meta.owner,
                    operation: "commit native sidecar repair",
                });
            }
            let current_snapshot = self.load_snapshot(lease.id())?;
            let current_presentation = self.read_presentation(lease.id())?;
            if &current_meta != expected_meta
                || &current_snapshot != expected_snapshot
                || &current_presentation != expected_presentation
            {
                return Ok(false);
            }
            if &current_meta != repaired_meta {
                let path = self.meta_path(lease.id())?;
                atomic_write(&path, &repaired_meta_bytes)?;
                self.invalidate_meta_cache_path(&path);
            }
            Ok(true)
        })
    }

    /// Update the index after a live event session settles a turn. The runtime
    /// has already committed the turn's facts under this lease. Replay validates
    /// the body when opening a session; a stats update only needs its header and
    /// the latest index, and does not replace any other artifact.
    pub(super) fn commit_event_turn_metadata(
        &self,
        lease: &SessionLease,
        update: impl FnOnce(&mut SessionMeta),
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        let id = lease.id();
        self.with_meta_lock(id, || {
            let (mut meta, before) = self.read_meta_artifact(id)?;
            if meta.owner != StorageOwner::Native {
                return Err(SessionStoreError::OwnershipConflict {
                    id: id.to_owned(),
                    owner: meta.owner,
                    operation: "commit event turn metadata",
                });
            }
            if meta.needs_newer_version() {
                return Err(SessionStoreError::FutureSchema {
                    kind: "session events",
                    found: meta.format_version,
                    supported: atomcode_kernel::session::SESSION_FORMAT_VERSION,
                });
            }
            let path = self.events_path(id)?;
            ensure_size("session events", regular_file_len(&path)?, MAX_JSONL_BYTES)?;
            let header = self.read_event_header(id)?;
            if !super::events::matches_storage_id(&header, id) {
                return Err(SessionStoreError::Corrupt {
                    kind: "session events",
                    message: t(Msg::CapHeaderBelongsDifferentSession {
                        path: &path.display().to_string(),
                    })
                    .into_owned(),
                });
            }
            let version = meta
                .format_version
                .max(header.version)
                .max(super::events::INLINE_TOOL_IMAGE_VERSION);
            update(&mut meta);
            meta.format_version = meta.format_version.max(version);
            ensure_meta_id(id, &meta)?;
            if meta.owner != StorageOwner::Native {
                return Err(SessionStoreError::OwnershipConflict {
                    id: id.to_owned(),
                    owner: meta.owner,
                    operation: "commit event turn metadata",
                });
            }
            validate_meta(&meta)?;
            let after = serialize_pretty_bounded(&meta, "session meta", MAX_META_BYTES)?;
            self.commit_replacements_with_rollback(
                id,
                &[CommitReplacement {
                    artifact: CommitArtifact::Meta,
                    path: self.meta_path(id)?,
                    before: Some(before),
                    after,
                }],
            )
        })
    }

    /// Commit an owner-native runtime mutation under the active session lease.
    /// The snapshot is prepared before locking; metadata and presentation are then
    /// loaded and mutated under their shared cross-process lock so a stale caller
    /// cannot overwrite a concurrent rename or presentation append. All three
    /// payloads are validated and serialized before the first replacement;
    /// metadata is written last and is the catalog-visible commit point.
    ///
    /// An event session's content is its log, so `snapshot` is not written for
    /// one, and `mutate` changes only what sits beside it. A change that reads or
    /// adds to the log is [`Self::commit_event_change`]'s.
    pub fn commit_native_runtime_mutation<T>(
        &self,
        lease: &SessionLease,
        snapshot: &SessionSnapshot,
        mutate: impl FnOnce(
            &SessionSnapshot,
            &mut SessionMeta,
            &mut PresentationFile,
        ) -> SessionResult<T>,
    ) -> SessionResult<T> {
        self.validate_lease(lease)?;
        if self.is_event_session(lease.id()) {
            return self.commit_event_change(
                lease,
                |log| Ok((log.snapshot.clone(), Vec::new())),
                |current, meta, presentation| mutate(&current, meta, presentation),
            );
        }
        validate_snapshot(snapshot)?;
        let snapshot_bytes = serialize_bounded(snapshot, "snapshot", MAX_SNAPSHOT_BYTES)?;

        self.with_meta_lock(lease.id(), || {
            let (current_snapshot, original_snapshot_bytes) =
                self.read_snapshot_artifact(lease.id())?;
            let (mut meta, original_meta_bytes) = self.read_meta_artifact(lease.id())?;
            if meta.owner != StorageOwner::Native {
                return Err(SessionStoreError::OwnershipConflict {
                    id: lease.id().to_string(),
                    owner: meta.owner,
                    operation: "commit native runtime mutation",
                });
            }
            let (mut presentation, original_presentation_bytes) =
                self.read_presentation_artifact(lease.id())?;
            let original_meta = meta.clone();
            let original_presentation = presentation.clone();
            let result = mutate(&current_snapshot, &mut meta, &mut presentation)?;
            ensure_meta_id(lease.id(), &meta)?;
            if meta.owner != StorageOwner::Native {
                return Err(SessionStoreError::OwnershipConflict {
                    id: lease.id().to_string(),
                    owner: meta.owner,
                    operation: "commit native runtime mutation",
                });
            }
            validate_meta(&meta)?;
            presentation.validate()?;
            let presentation_bytes =
                serialize_pretty_bounded(&presentation, "presentation", MAX_PRESENTATION_BYTES)?;
            let meta_bytes = serialize_pretty_bounded(&meta, "session meta", MAX_META_BYTES)?;
            let mut replacements = Vec::with_capacity(3);
            if current_snapshot != *snapshot {
                replacements.push(CommitReplacement {
                    artifact: CommitArtifact::Snapshot,
                    path: self.snapshot_path(lease.id())?,
                    before: Some(original_snapshot_bytes),
                    after: snapshot_bytes,
                });
            }
            if original_presentation != presentation {
                replacements.push(CommitReplacement {
                    artifact: CommitArtifact::Presentation,
                    path: self.presentation_path(lease.id())?,
                    before: Some(original_presentation_bytes),
                    after: presentation_bytes,
                });
            }
            if original_meta != meta {
                replacements.push(CommitReplacement {
                    artifact: CommitArtifact::Meta,
                    path: self.meta_path(lease.id())?,
                    before: Some(original_meta_bytes),
                    after: meta_bytes,
                });
            }
            self.commit_replacements_with_rollback(lease.id(), &replacements)?;
            Ok(result)
        })
    }

    /// Change an event session under its lease: append to its log, and bring what
    /// sits beside it along, as one commit.
    ///
    /// `plan` works out the facts to append, and whatever `apply` needs, from the
    /// log as it stands. Both that and reading the log are done before the
    /// metadata lock is taken, for they take as long as the log is large and a
    /// rename, a usage record and the end of a turn wait for the lock. If the log
    /// is no longer the one read once the lock is held, `plan` is asked again, so
    /// it must not have effects of its own. `apply` runs once, before the facts
    /// are appended.
    pub fn commit_event_change<P, T>(
        &self,
        lease: &SessionLease,
        mut plan: impl FnMut(&super::events::StoredLog) -> SessionResult<(P, Vec<LoggedEvent>)>,
        apply: impl FnOnce(P, &mut SessionMeta, &mut PresentationFile) -> SessionResult<T>,
    ) -> SessionResult<T> {
        self.validate_active_lease(lease)?;
        let id = lease.id();
        let mut apply = Some(apply);
        let mut commit = |log: super::events::StoredLog, planned: P, change: &[LoggedEvent]| {
            let apply = apply.take().expect("a change is committed once");
            self.commit_event_change_unlocked(lease, log.version, planned, change, apply)
        };
        for _ in 0..UNLOCKED_LOG_READS {
            let log = self.read_stored_log(id)?;
            let (planned, change) = plan(&log)?;
            #[cfg(test)]
            self.pause_after_log_read();
            let done = self.with_meta_lock(id, || {
                if self.events_mark(id)? != log.mark {
                    return Ok(None);
                }
                commit(log, planned, &change).map(Some)
            })?;
            if let Some(done) = done {
                self.project_appended(id, &change);
                return Ok(done);
            }
        }
        let (done, change) = self.with_meta_lock(id, || {
            let log = self.read_stored_log(id)?;
            let (planned, change) = plan(&log)?;
            Ok((commit(log, planned, &change)?, change))
        })?;
        self.project_appended(id, &change);
        Ok(done)
    }

    fn commit_event_change_unlocked<P, T>(
        &self,
        lease: &SessionLease,
        log_version: u32,
        planned: P,
        change: &[LoggedEvent],
        apply: impl FnOnce(P, &mut SessionMeta, &mut PresentationFile) -> SessionResult<T>,
    ) -> SessionResult<T> {
        let id = lease.id();
        let (mut meta, original_meta_bytes) = self.read_meta_artifact(id)?;
        let foreign = |meta: &SessionMeta| SessionStoreError::OwnershipConflict {
            id: id.to_string(),
            owner: meta.owner.clone(),
            operation: "commit event session change",
        };
        if meta.owner != StorageOwner::Native {
            return Err(foreign(&meta));
        }
        let (mut presentation, original_presentation_bytes) =
            match self.read_optional_presentation_artifact(id)? {
                Some((presentation, bytes)) => (presentation, Some(bytes)),
                None => (PresentationFile::default(), None),
            };
        let original_meta = meta.clone();
        let original_presentation = presentation.clone();
        let result = apply(planned, &mut meta, &mut presentation)?;
        // Current event kinds can require v15 even in a log whose original
        // header is older. Only v16 headers enable sidecars.
        meta.format_version = meta
            .format_version
            .max(original_meta.format_version)
            .max(log_version)
            .max(super::events::INLINE_TOOL_IMAGE_VERSION);
        let extension = super::events::holds_extension(change);
        if extension {
            meta.format_version = meta
                .format_version
                .max(atomcode_kernel::session::EXTENSION_FACT_FORMAT_VERSION);
        }
        ensure_meta_id(id, &meta)?;
        if meta.owner != StorageOwner::Native {
            return Err(foreign(&meta));
        }
        validate_meta(&meta)?;
        presentation.validate()?;
        let presentation_bytes =
            serialize_pretty_bounded(&presentation, "presentation", MAX_PRESENTATION_BYTES)?;
        let meta_bytes = serialize_pretty_bounded(&meta, "session meta", MAX_META_BYTES)?;
        let facts = self.encode_facts(lease, change)?;
        let mut original_meta_bytes = original_meta_bytes;
        if !facts.is_empty() {
            self.append_encoded(id, &facts, extension)?;
            if extension {
                // The append may have raised the version the index names. Those
                // facts are in the log now: a rollback keeps it raised.
                original_meta_bytes = self.read_meta_artifact(id)?.1;
            }
        }
        let mut replacements = Vec::with_capacity(2);
        if original_presentation != presentation {
            replacements.push(CommitReplacement {
                artifact: CommitArtifact::Presentation,
                path: self.presentation_path(id)?,
                before: original_presentation_bytes,
                after: presentation_bytes,
            });
        }
        if original_meta != meta {
            replacements.push(CommitReplacement {
                artifact: CommitArtifact::Meta,
                path: self.meta_path(id)?,
                before: Some(original_meta_bytes),
                after: meta_bytes,
            });
        }
        self.commit_replacements_with_rollback(id, &replacements)?;
        Ok(result)
    }

    fn validate_lease(&self, lease: &SessionLease) -> SessionResult<()> {
        let expected = self.lease_path(lease.id())?;
        if lease.inner.path == expected && !lease.inner.deleted.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err(SessionStoreError::LeaseMismatch {
                id: lease.id().to_string(),
                expected,
                actual: lease.inner.path.clone(),
            })
        }
    }

    /// Verify that a lease was acquired for this exact project bucket/session.
    /// Drivers use this before transferring an importer-held guard into a runtime.
    pub fn validate_active_lease(&self, lease: &SessionLease) -> SessionResult<()> {
        self.validate_lease(lease)
    }

    fn cleanup_import_staging(&self, id: &str) -> SessionResult<()> {
        let prefixes = [
            format!(".{id}.snapshot."),
            format!(".{id}.meta."),
            format!(".{id}.ui.json."),
        ];
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(io_at(&self.root, error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| io_at(&self.root, error))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.ends_with(".tmp") || !prefixes.iter().any(|prefix| name.starts_with(prefix)) {
                continue;
            }
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).map_err(|error| io_at(&path, error))?;
            if !metadata.file_type().is_file() {
                return Err(SessionStoreError::UnsafeFile {
                    path,
                    reason: "import staging residue is not a regular file",
                });
            }
            fs::remove_file(&path).map_err(|error| io_at(&path, error))?;
        }
        Ok(())
    }

    pub fn append_presentation(&self, id: &str, entry: PresentationEntry) -> SessionResult<()> {
        self.with_meta_lock(id, || {
            self.ensure_native_writable(id, "append presentation")?;
            let mut presentation = match self.read_presentation(id) {
                Ok(presentation) => presentation,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    PresentationFile::default()
                }
                Err(error) => return Err(error),
            };
            presentation.entries.push(entry);
            self.write_presentation_unlocked(id, &presentation)
        })
    }

    /// Append catalog/UI messages at the latest valid native turn boundary. Meta
    /// lookup, anchor selection and presentation read-modify-write are one locked
    /// operation so a concurrent importer repair cannot invalidate the anchor or
    /// overwrite the appended entries.
    pub fn append_presentation_at_latest_valid_turn(
        &self,
        id: &str,
        messages: &[(PresentationRole, String)],
    ) -> SessionResult<usize> {
        self.with_meta_lock(id, || {
            let meta = self.read_meta(id)?;
            if meta.owner != StorageOwner::Native {
                return Err(SessionStoreError::OwnershipConflict {
                    id: id.to_string(),
                    owner: meta.owner,
                    operation: "append native presentation",
                });
            }
            let anchor = meta
                .turn_stats
                .iter()
                .rev()
                .find(|stat| stat.position_valid && stat.turn_id != 0)
                .map(|stat| DisplayAnchor::AfterTurn {
                    turn_id: stat.turn_id,
                })
                .unwrap_or(DisplayAnchor::AtStart);
            let mut presentation = self.read_presentation(id)?;
            presentation
                .entries
                .extend(messages.iter().map(|(role, text)| PresentationEntry {
                    anchor,
                    role: *role,
                    text: text.clone(),
                }));
            self.write_presentation_unlocked(id, &presentation)?;
            (meta.message_count as usize)
                .checked_add(presentation.entries.len())
                .ok_or(SessionStoreError::TooLarge {
                    kind: "catalog message count",
                    limit: usize::MAX,
                    actual: usize::MAX,
                })
        })
    }

    pub fn prune_presentation(
        &self,
        id: &str,
        surviving_turn_ids: &BTreeSet<u64>,
    ) -> SessionResult<usize> {
        self.with_meta_lock(id, || {
            self.ensure_native_writable(id, "prune presentation")?;
            let mut presentation = self.read_presentation(id)?;
            let removed = presentation.retain_turns(surviving_turn_ids);
            if removed != 0 {
                self.write_presentation_unlocked(id, &presentation)?;
            }
            Ok(removed)
        })
    }

    /// Drop native turn stats whose stable turn no longer survives. Legacy stats
    /// (`turn_id == 0`) stay untouched until the compatibility importer can map them.
    pub fn prune_turn_stats(
        &self,
        id: &str,
        surviving_turn_ids: &BTreeSet<u64>,
    ) -> SessionResult<usize> {
        self.with_meta_lock(id, || {
            let mut meta = self.read_meta(id)?;
            if meta.owner == StorageOwner::Legacy {
                return Err(SessionStoreError::OwnershipConflict {
                    id: id.to_string(),
                    owner: StorageOwner::Legacy,
                    operation: "prune native turn stats",
                });
            }
            let before = meta.turn_stats.len();
            meta.turn_stats
                .retain(|stat| stat.turn_id == 0 || surviving_turn_ids.contains(&stat.turn_id));
            let removed = before - meta.turn_stats.len();
            if removed != 0 {
                self.write_meta_unlocked(&meta)?;
            }
            Ok(removed)
        })
    }

    /// Stop once after a log was read outside the metadata lock.
    #[cfg(test)]
    fn pause_after_log_read(&self) {
        let pause = self.log_read_pause.lock().unwrap().take();
        if let Some(pause) = pause {
            pause.entered.wait();
            pause.resume.wait();
        }
    }

    #[cfg(test)]
    pub(crate) fn pause_next_log_read(&self) -> Arc<MetaReadPause> {
        let pause = Arc::new(MetaReadPause {
            entered: Barrier::new(2),
            resume: Barrier::new(2),
        });
        *self.log_read_pause.lock().unwrap() = Some(pause.clone());
        pause
    }

    #[cfg(test)]
    pub(crate) fn pause_next_meta_read(&self) -> Arc<MetaReadPause> {
        let pause = Arc::new(MetaReadPause {
            entered: Barrier::new(2),
            resume: Barrier::new(2),
        });
        *self.meta_read_pause.lock().unwrap() = Some(pause.clone());
        pause
    }

    #[cfg(test)]
    pub(crate) fn pause_next_meta_scan(&self) -> Arc<MetaReadPause> {
        let pause = Arc::new(MetaReadPause {
            entered: Barrier::new(2),
            resume: Barrier::new(2),
        });
        *self.meta_scan_pause.lock().unwrap() = Some(pause.clone());
        pause
    }

    /// Scan every project bucket below an explicit sessions root. Missing roots are
    /// an empty catalog; malformed individual entries become diagnostics.
    pub fn scan_catalog(sessions_root: &Path) -> CatalogScan {
        scan_catalog_cached(sessions_root)
    }

    /// Scan ONLY one project bucket under `sessions_root` (no cross-bucket walk).
    /// The `-c`/resume fast path uses this to avoid walking every project on a
    /// large history; see [`scan_catalog_single_bucket`]. Not cached (a single
    /// bucket is already cheap, and it must not collide with the full-root cache).
    pub fn scan_catalog_bucket(sessions_root: &Path, bucket: &str) -> CatalogScan {
        scan_catalog_single_bucket(sessions_root, bucket)
    }

    /// Collapse automatic fork aggregates into one newest logical conversation
    /// row per project. Exact-ID loading and the raw catalog remain unchanged.
    pub fn collapse_fork_lineages(entries: &mut Vec<CatalogEntry>) {
        entries.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.project_bucket.cmp(&b.project_bucket))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut seen = BTreeSet::new();
        entries.retain(|entry| {
            let logical_id = entry.fork_root_id.as_deref().unwrap_or(&entry.id);
            seen.insert((entry.project_bucket.clone(), logical_id.to_string()))
        });
    }

    pub fn scan_all(dirs: &ProductDirs) -> CatalogScan {
        Self::scan_catalog(&Self::sessions_root(dirs))
    }

    /// List all sessions in this project bucket, NEWEST FIRST. Reads ONLY `*.meta`
    /// (never the big snapshot / transcript files); a malformed meta is skipped, not
    /// fatal. Production's `<id>.json` files are ignored (different extension).
    ///
    /// A delegated agent's session is not one of them: see [`Self::children`].
    pub fn list(&self) -> Vec<SessionMeta> {
        self.every_meta()
            .into_iter()
            .filter(|meta| meta.parent.is_none())
            .collect()
    }

    /// The sessions delegated from `parent` (a session id), newest first.
    pub fn children(&self, parent: &str) -> Vec<SessionMeta> {
        self.every_meta()
            .into_iter()
            .filter(|meta| meta.parent.as_deref() == Some(parent))
            .collect()
    }

    fn every_meta(&self) -> Vec<SessionMeta> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir(&self.root) else {
            return out;
        };

        // Phase 1: stat each candidate and take cache hits. The cache lock is
        // held only for map access, never across a file read.
        let mut candidates = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("meta" | "index")
            ) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.file_type().is_file() || metadata.len() > MAX_META_BYTES as u64 {
                continue;
            }
            candidates.push((path, MetaFingerprint::from_metadata(&metadata)));
        }

        let mut misses = Vec::new();
        {
            let mut cache = self
                .meta_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            for (path, fingerprint) in &candidates {
                let hit = fingerprint.and_then(|fingerprint| {
                    cache
                        .get(path)
                        .filter(|cached| cached.fingerprint == fingerprint)
                });
                match hit {
                    Some(cached) => out.push(cached.meta.clone()),
                    None => {
                        cache.remove(path);
                        misses.push(path);
                    }
                }
            }
            // Files that disappeared since the last list must not keep their
            // parse (and must not keep memory) forever.
            let live: std::collections::HashSet<&Path> =
                candidates.iter().map(|(path, _)| path.as_path()).collect();
            cache.retain(|path, _| live.contains(path.as_path()));
        }

        // Phase 2: read misses outside the cache lock. The identity comes from
        // the opened file so a rename cannot associate its bytes with another file.
        let mut inserts = Vec::new();
        for path in misses {
            #[cfg(test)]
            self.meta_scan_reads.fetch_add(1, Ordering::Relaxed);
            let Some((meta, fingerprint)) = read_listed_meta(path) else {
                continue;
            };
            #[cfg(test)]
            if let Some(pause) = self.meta_scan_pause.lock().unwrap().take() {
                pause.entered.wait();
                pause.resume.wait();
            }
            if let Some(fingerprint) = fingerprint {
                inserts.push((
                    path.clone(),
                    CachedMeta {
                        fingerprint,
                        meta: meta.clone(),
                    },
                ));
            }
            out.push(meta);
        }
        if !inserts.is_empty() {
            let mut cache = self
                .meta_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            for (path, cached) in inserts {
                cache.insert(path, cached);
            }
        }

        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        out
    }

    /// Drop the cached parse for `path`, so the next list re-reads it.
    pub(super) fn invalidate_meta_cache_path(&self, path: &Path) {
        self.meta_cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(path);
    }

    /// Drop both files a session id can be stored as (`.meta` and `.index`).
    fn invalidate_meta_cache_for_id(&self, id: &str) {
        if let Ok(path) = self.path_for(id, "meta") {
            self.invalidate_meta_cache_path(&path);
        }
        if let Ok(path) = self.path_for(id, "index") {
            self.invalidate_meta_cache_path(&path);
        }
    }

    #[cfg(all(test, unix))]
    fn meta_scan_read_count(&self) -> usize {
        self.meta_scan_reads.load(Ordering::Relaxed)
    }

    /// Sessions for normal pickers: includes automation conversations, excludes
    /// background work done for another conversation. Use `list()` for the full
    /// set (e.g. a scheduled-tasks view).
    pub fn list_visible(&self) -> Vec<SessionMeta> {
        self.list()
            .into_iter()
            .filter(|m| m.origin != SessionOrigin::Delegated)
            .collect()
    }

    /// A person resumed `id`. Background work done for another conversation
    /// becomes theirs from here on, offered in pickers like any other; any
    /// other session is left as it is (and its index untouched).
    pub fn take_up(&self, id: &str) -> SessionResult<()> {
        if self.read_meta(id)?.origin != SessionOrigin::Delegated {
            return Ok(());
        }
        self.update_meta(id, |meta| {
            if meta.origin == SessionOrigin::Delegated {
                meta.origin = SessionOrigin::Manual;
            }
        })
    }

    /// The most-recently-updated session, if any.
    pub fn latest(&self) -> Option<SessionMeta> {
        self.list().into_iter().next()
    }

    /// Rename a session (sets `name` + `user_renamed`). Errors if no meta exists.
    pub fn rename(&self, id: &str, name: &str) -> SessionResult<()> {
        self.update_meta(id, |meta| {
            meta.name = name.to_string();
            meta.user_renamed = true;
            meta.name_unlogged = false;
        })
    }

    /// Keep a generated name that came back after its session's runtime ended.
    ///
    /// Only the index is written: the log belongs to whoever holds the lease,
    /// and taking it here would make the session look open while the person goes
    /// on with it. The next open, which holds the lease, records the name in the
    /// log. A name the person gave, or one already generated, stands. Returns
    /// whether the name was taken.
    pub fn name_late(&self, id: &str, name: &str) -> SessionResult<bool> {
        let name = name.trim();
        let taken = |meta: &SessionMeta| meta.user_renamed || meta.ai_named;
        if name.is_empty() || taken(&self.read_meta(id)?) {
            return Ok(false);
        }
        self.update_meta(id, |meta| {
            if taken(meta) {
                return false;
            }
            meta.name = name.to_string();
            meta.ai_named = true;
            meta.name_unlogged = true;
            true
        })
    }

    /// Remove native data plus the corresponding historical core JSON. The caller
    /// must hold this bucket's active-session lease. Deletion retires the
    /// lease, but keeps its lock until the last clone is dropped.
    pub fn delete(&self, lease: &SessionLease) -> SessionResult<()> {
        let id = lease.id();
        if lease.inner.deleted.load(Ordering::Acquire) && lease.inner.path == self.lease_path(id)? {
            return Ok(());
        }
        self.validate_lease(lease)?;
        // What was delegated from it goes first: nothing would ever offer those
        // sessions again once it is gone. One another runtime holds is left.
        let session_id = if self.is_event_session(id) {
            self.read_event_header(id)
                .map_or_else(|_| id.to_string(), |header| header.id)
        } else {
            id.to_string()
        };
        for child in self.children(&session_id) {
            if let Ok(child_lease) = self.acquire_lease(&child.id) {
                self.delete(&child_lease)?;
            }
        }
        self.delete_migrated_copies(id)?;
        self.delete_session_files(lease)?;
        if let Some(rewind) = super::rewind_retention::rewind_root_for(&self.root) {
            super::rewind_retention::remove_session_stores(&rewind, id);
        }
        Ok(())
    }

    /// Take back a copy made for a switch that was refused, so that no conversation is
    /// left behind that the person never saw. Nothing is deleted while anyone else has
    /// the lease: a switch that failed late has the session open.
    pub fn discard_copy(lease: &SessionLease) -> SessionResult<bool> {
        let Some(root) = lease.inner.path.parent() else {
            return Ok(false);
        };
        if Arc::strong_count(&lease.inner) != 1 {
            return Ok(false);
        }
        Self::with_root(root).delete(lease).map(|()| true)
    }

    fn delete_file_targets(&self, id: &str) -> SessionResult<[PathBuf; 20]> {
        Ok([
            // Include snapshot-era sidecars in both GC inspection and deletion.
            self.path_for(id, "images.json")?,
            self.path_for(id, "todos.json")?,
            self.path_for(id, "snapshot")?,
            self.inflight_path(id)?,
            self.path_for(id, "rewind.json")?,
            self.path_for(id, "rewind.txn.json")?,
            self.path_for(id, "meta")?,
            self.path_for(id, "jsonl")?,
            self.path_for(id, "ui.json")?,
            self.legacy_path(id)?,
            // An event session's files. The index goes last: it is the commit
            // point, and a delete that stopped half way leaves a session the
            // catalog still shows rather than sidecars nothing owns.
            self.path_for(id, "events")?,
            self.path_for(id, "ui")?,
            self.path_for(id, "rewind")?,
            self.path_for(id, "rewind.txn")?,
            self.path_for(id, "todos")?,
            self.path_for(id, "replay")?,
            self.path_for(id, "controller")?,
            self.path_for(id, "queue")?,
            self.path_for(id, "unread")?,
            self.path_for(id, "index")?,
        ])
    }

    fn delete_session_files(&self, lease: &SessionLease) -> SessionResult<()> {
        let id = lease.id();
        self.validate_lease(lease)?;
        self.with_meta_lock(id, || {
            self.delete_contents(id)?;
            lease.inner.deleted.store(true, Ordering::Release);
            remove_session_lock(&self.meta_lock_path(id)?);
            Ok(())
        })
    }

    /// The copies kept from before the conversion to the event format hold the whole
    /// conversation, and half a gigabyte of it at most: gone with the session a person
    /// deletes. A collection of old sessions ([`Self::apply_gc`]) leaves them. Removed
    /// before the session is, so that one that cannot be leaves it still listed.
    fn delete_migrated_copies(&self, id: &str) -> SessionResult<()> {
        for extension in super::events::SNAPSHOT_FILES {
            let path = self.path_for(id, &format!("{extension}.migrated"))?;
            validate_delete_target(&path)?;
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_at(&path, e)),
            }
        }
        Ok(())
    }

    fn delete_contents(&self, id: &str) -> SessionResult<()> {
        let targets = self.delete_file_targets(id)?;
        for path in &targets {
            validate_delete_target(path)?;
        }
        // A failed delete may leave the meta in place; invalidating first makes
        // the next list re-read it instead of trusting a cached parse.
        self.invalidate_meta_cache_for_id(id);
        for p in targets {
            match fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_at(&p, e)),
            }
        }
        let images = self.path_for(id, "display-images")?;
        match fs::remove_dir_all(&images) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_at(&images, e)),
        }
        let tool_images = self.path_for(id, "tool-images")?;
        match fs::remove_dir_all(&tool_images) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_at(&tool_images, e)),
        }
        if let Ok(dir) = self.artifacts_dir(id) {
            let _ = fs::remove_dir_all(&dir); // best-effort; absent dir is fine
        }
        Ok(())
    }

    fn gc_children(metas: &[SessionMeta]) -> BTreeMap<String, Vec<String>> {
        let mut children = BTreeMap::<_, Vec<_>>::new();
        for meta in metas {
            if let Some(parent) = &meta.parent {
                children
                    .entry(parent.clone())
                    .or_default()
                    .push(meta.id.clone());
            }
        }
        for ids in children.values_mut() {
            ids.sort_unstable();
        }
        children
    }

    // Read only the index and log headers while walking the tree. The header
    // keeps the original agent ID, which can differ from its storage ID.
    fn gc_tree(
        &self,
        id: &str,
        children: &BTreeMap<String, Vec<String>>,
        allow_delegated_root: bool,
    ) -> SessionResult<Option<Vec<GcMember>>> {
        let mut ids = vec![id.to_owned()];
        let mut seen = BTreeSet::from([id.to_owned()]);
        let mut members = Vec::new();
        let mut index = 0;
        while let Some(id) = ids.get(index) {
            if !self.is_event_session(id) {
                return Ok(None);
            }
            let meta = self.read_meta(id)?;
            if meta.owner != StorageOwner::Native || meta.needs_newer_version() {
                return Ok(None);
            }
            if index == 0
                && !allow_delegated_root
                && (meta.parent.is_some() || meta.origin != SessionOrigin::Manual)
            {
                return Ok(None);
            }
            let legacy = self.legacy_path(id)?;
            match fs::symlink_metadata(&legacy) {
                Ok(_) => return Ok(None),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(io_at(&legacy, error)),
            }
            let path = self.events_path(id)?;
            let metadata = fs::symlink_metadata(&path).map_err(|error| io_at(&path, error))?;
            let header = self.read_event_header(id)?;
            // Hidden children historically use Manual, just like visible
            // sessions. Only an index parent confirmed by the journal denotes
            // delegation. Forks also have a journal parent.
            if allow_delegated_root
                && (meta.parent.is_none()
                    || meta.parent != header.parent
                    || meta.origin == SessionOrigin::Scheduled
                    || meta.fork_info.is_some()
                    || header.inherited != 0
                    || header.member.is_some())
            {
                // A retained lead may still restore a team member. Collect
                // those logs only together with their lead.
                return Ok(None);
            }
            members.push(GcMember {
                id: id.clone(),
                parent: meta.parent,
                updated_at: meta.updated_at,
                log_bytes: metadata.len(),
                log_modified: metadata.modified().ok(),
            });
            for child in children.get(&header.id).into_iter().flatten() {
                if !seen.insert(child.clone()) {
                    return Ok(None);
                }
                ids.push(child.clone());
            }
            index += 1;
        }
        Ok(Some(members))
    }

    /// Include projects with only hidden logs. They produce no catalog entries.
    pub fn gc_buckets(root: &Path) -> Vec<PathBuf> {
        fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry.file_name().to_str().is_some_and(valid_project_bucket)
                    && entry.file_type().is_ok_and(|kind| kind.is_dir())
            })
            .map(|entry| entry.path())
            .collect()
    }

    /// A parent plan already owns all its descendants. Only schedule
    /// independent tasks if their lead was kept or could not be collected.
    pub fn preview_gc_with_delegated(
        &self,
        sessions: &[(String, i64)],
        cutoff: std::time::SystemTime,
    ) -> Vec<SessionResult<Option<SessionGcCandidate>>> {
        self.preview_history_gc(sessions, &[], cutoff)
    }

    /// Empty catalog entries bypass the recent-conversation quota, so they
    /// require a stronger proof than ordinary age-based history cleanup.
    pub fn preview_history_gc(
        &self,
        sessions: &[(String, i64)],
        empty: &[(String, i64)],
        cutoff: std::time::SystemTime,
    ) -> Vec<SessionResult<Option<SessionGcCandidate>>> {
        // Build the index once even when the bucket has many historical tasks.
        let metas = self.every_meta();
        let children = Self::gc_children(&metas);
        let mut plans: Vec<_> = sessions
            .iter()
            .map(|(id, updated_at)| self.preview_gc_tree(id, *updated_at, cutoff, &children, false))
            .collect();
        let empty_ids: BTreeSet<_> = empty.iter().map(|(id, _)| id.as_str()).collect();
        for (id, updated_at) in empty {
            plans.push((|| {
                if children.contains_key(id) || !self.pristine_session(id)? {
                    return Ok(None);
                }
                let mut plan = self.preview_gc_tree(id, *updated_at, cutoff, &children, false)?;
                if let Some(candidate) = &mut plan {
                    candidate.empty_only = true;
                }
                Ok(plan)
            })());
        }
        let covered: BTreeSet<_> = plans
            .iter()
            .filter_map(|p| p.as_ref().ok()?.as_ref())
            .flat_map(|p| p.members.iter().map(|m| m.id.clone()))
            .collect();
        let delegated: BTreeSet<_> = metas
            .iter()
            .filter(|m| m.parent.is_some())
            .map(|m| m.id.as_str())
            .collect();
        for meta in &metas {
            let Some(parent) = &meta.parent else { continue };
            if empty_ids.contains(parent.as_str())
                || covered.contains(&meta.id)
                || delegated.contains(super::events::storage_id(parent).as_str())
                || (parent.contains('/') && delegated.contains(parent.replace('/', "~").as_str()))
            {
                continue;
            }
            plans.push(self.preview_gc_tree(&meta.id, meta.updated_at, cutoff, &children, true));
        }
        plans
    }

    /// Preview one project's candidates with a shared child index and without
    /// creating lease files. Results follow input order. A `None` result means
    /// the session tree is busy or no longer eligible.
    pub fn preview_gc(
        &self,
        sessions: &[(String, i64)],
        cutoff: std::time::SystemTime,
    ) -> Vec<SessionResult<Option<SessionGcCandidate>>> {
        let children = Self::gc_children(&self.every_meta());
        sessions
            .iter()
            .map(|(id, updated_at)| self.preview_gc_tree(id, *updated_at, cutoff, &children, false))
            .collect()
    }

    /// Preview hidden task sessions whose own tree is idle and untouched
    /// since `cutoff`. Team members stay with their lead. These children never
    /// appear in the catalog, so a catalog-driven cleanup cannot see them.
    /// Only roots whose parent is not itself delegated in this bucket are
    /// returned; a nested child comes with its root's tree.
    pub fn preview_delegated_gc(
        &self,
        cutoff: std::time::SystemTime,
    ) -> Vec<SessionResult<Option<SessionGcCandidate>>> {
        self.preview_gc_with_delegated(&[], cutoff)
    }

    fn preview_gc_tree(
        &self,
        id: &str,
        updated_at: i64,
        cutoff: std::time::SystemTime,
        children: &BTreeMap<String, Vec<String>>,
        allow_delegated_root: bool,
    ) -> SessionResult<Option<SessionGcCandidate>> {
        if self.lease_is_held(id)? {
            return Ok(None);
        }
        let Some(members) = self.gc_tree(id, children, allow_delegated_root)? else {
            return Ok(None);
        };
        let cutoff_ms = cutoff
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |age| i64::try_from(age.as_millis()).unwrap_or(i64::MAX));
        if members[0].updated_at != updated_at
            || members.iter().any(|member| {
                member.updated_at >= cutoff_ms
                    || member.log_modified.is_none_or(|time| time > cutoff)
            })
        {
            return Ok(None);
        }
        let mut bytes = 0u64;
        for member in &members {
            if self.lease_is_held(&member.id)? {
                return Ok(None);
            }
            bytes = bytes.saturating_add(self.gc_size(&member.id)?);
        }
        Ok(Some(SessionGcCandidate {
            root: self.root.clone(),
            delegated_root: allow_delegated_root,
            empty_only: false,
            members,
            bytes,
        }))
    }

    // A zero counter can also mean an interrupted first turn. Accept only a
    // complete, untouched header and no user state outside the log. Recheck
    // under the lease at apply, including sidecars not tracked by GcMember.
    fn pristine_session(&self, id: &str) -> SessionResult<bool> {
        if !self.is_event_session(id) {
            return Ok(false);
        }
        let meta = self.read_meta(id)?;
        if meta.message_count != 0
            || meta.turn_count != 0
            || meta.user_renamed
            || meta.ai_named
            || meta.import_info.is_some()
            || meta.fork_info.is_some()
            || meta.parent.is_some()
            || !meta.turn_stats.is_empty()
            || !meta.detached_model_usage.is_empty()
            || meta.detached_unattributed_tokens != 0
            || meta.name != format!("session-{id}")
        {
            return Ok(false);
        }
        let header = self.read_event_header(id)?;
        if header.id != id
            || header.parent.is_some()
            || header.inherited != 0
            || header.member.is_some()
            || header.label.is_some()
        {
            return Ok(false);
        }
        let events = self.events_path(id)?;
        let index = self.index_path(id)?;
        let expected = super::events::header_line(&header)?;
        let (mut file, stat) = open_read_file_with_metadata(&events)?;
        if stat.len() != expected.len() as u64 {
            return Ok(false);
        }
        let mut actual = vec![0; expected.len()];
        file.read_exact(&mut actual)
            .map_err(|error| io_at(&events, error))?;
        if actual != expected {
            return Ok(false);
        }
        for path in self.gc_targets(id)? {
            if path != events && path != index {
                match fs::symlink_metadata(&path) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(io_at(&path, error)),
                    Ok(_) => return Ok(false),
                }
            }
        }
        Ok(true)
    }

    fn gc_targets(&self, id: &str) -> SessionResult<impl Iterator<Item = PathBuf>> {
        Ok(self.delete_file_targets(id)?.into_iter().chain([
            self.path_for(id, "display-images")?,
            self.path_for(id, "tool-images")?,
            self.artifacts_dir(id)?,
        ]))
    }

    fn gc_size(&self, id: &str) -> SessionResult<u64> {
        Ok(self
            .gc_targets(id)?
            .map(directory_bytes)
            .fold(0, u64::saturating_add))
    }

    /// Apply an exact preview. Hold every lease before deleting anything so
    /// a busy descendant cannot be left behind by bulk cleanup.
    pub fn apply_gc(&self, candidate: &SessionGcCandidate) -> SessionResult<Option<u64>> {
        if self.root != candidate.root
            || !fs::symlink_metadata(&self.root).is_ok_and(|meta| meta.is_dir())
        {
            return Ok(None);
        }
        let mut leases = Vec::with_capacity(candidate.members.len());
        for member in &candidate.members {
            // A previous cleanup may have removed the tree since preview.
            // Opening a lease first would recreate the very file we reclaimed.
            if !self.is_event_session(&member.id) {
                return Ok(None);
            }
            match self.acquire_lease(&member.id) {
                Ok(lease) => leases.push(lease),
                Err(
                    SessionStoreError::SessionInUse { .. } | SessionStoreError::NotFound { .. },
                ) => {
                    return Ok(None);
                }
                Err(error) => return Err(error),
            }
        }
        let id = leases[0].id();
        if candidate.empty_only && (leases.len() != 1 || !self.pristine_session(id)?) {
            return Ok(None);
        }
        if self
            .gc_tree(
                id,
                &Self::gc_children(&self.every_meta()),
                candidate.delegated_root,
            )?
            .as_ref()
            != Some(&candidate.members)
        {
            return Ok(None);
        }
        for lease in &leases {
            for path in self.delete_file_targets(lease.id())? {
                validate_delete_target(&path)?;
            }
        }
        let mut removed = 0u64;
        for lease in leases.iter().rev() {
            let before = self.gc_size(lease.id())?;
            // Rewind repositories are keyed by worktree bucket and session ID,
            // which are insufficient to prove ownership from this session lease.
            // Their separate retention sweep handles them.
            self.delete_session_files(lease)?;
            removed = removed.saturating_add(before.saturating_sub(self.gc_size(lease.id())?));
        }
        Ok(Some(removed))
    }

    /// Best-effort logical file bytes under the product's session directory.
    pub fn history_bytes(sessions_root: &Path) -> u64 {
        directory_bytes(sessions_root.to_path_buf())
    }

    /// Load only `(turn_id, timestamp_ms)` from this session's bounded transcript.
    /// Message bodies are streamed past instead of retained, so opening a large WebUI
    /// history does not duplicate the full append-only transcript in memory. A missing
    /// transcript is valid for imported or older sessions.
    pub fn load_transcript_timestamps(
        &self,
        id: &str,
    ) -> SessionResult<BTreeMap<u64, TurnTimestamp>> {
        #[derive(Deserialize)]
        struct TimestampRecord {
            #[serde(default)]
            v: u32,
            turn_id: u64,
            #[serde(default)]
            started_at: Option<i64>,
            ts: i64,
        }

        if self.is_event_session(id) {
            return self.event_turn_timestamps(id);
        }
        let path = self.jsonl_path(id)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(error) => return Err(io_at(&path, error)),
        }

        let mut timestamps = BTreeMap::new();
        for_each_jsonl_line(&path, |line| {
            let record: TimestampRecord =
                serde_json::from_slice(line).map_err(|error| SessionStoreError::Corrupt {
                    kind: "transcript record",
                    message: format!("{}: {error}", path.display()),
                })?;
            if record.v > RECORD_VERSION {
                return Err(SessionStoreError::FutureSchema {
                    kind: "transcript record",
                    found: record.v,
                    supported: RECORD_VERSION,
                });
            }
            timestamps.insert(
                record.turn_id,
                TurnTimestamp {
                    started_at: record.started_at,
                    completed_at: Some(record.ts),
                },
            );
            Ok(())
        })?;
        Ok(timestamps)
    }

    /// Load the FULL per-turn history from the event log, or the transcript of
    /// an older session — the same ground truth the `recall` tool reads. Unlike the runtime
    /// snapshot, this is UNAFFECTED by compaction, so a UI can show the complete
    /// session trajectory (including turns compaction dropped from the snapshot).
    /// A missing file is an empty transcript (the session may not have completed a
    /// turn yet); memory is bounded by the same `MAX_JSONL_*` caps recall uses.
    pub fn load_transcript_records(&self, id: &str) -> SessionResult<Vec<TurnRecord>> {
        if self.is_event_session(id) {
            return Ok(super::events::turn_records(id, &self.load_events(id)?));
        }
        let path = self.jsonl_path(id)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io_at(&path, error)),
        }
        // `for_each_jsonl_line` already gates the file at `MAX_JSONL_BYTES` before reading,
        // so no separate byte pre-check is needed. The per-line count cap below is the one
        // guard we add over the sibling `load_transcript_timestamps`: we accumulate a `Vec`
        // of full records (it only builds a turn-keyed map), so bound the record count too.
        let mut out = Vec::new();
        for_each_jsonl_line(&path, |line| {
            if out.len() >= MAX_JSONL_LINES {
                return Err(SessionStoreError::TooLarge {
                    kind: "session transcript lines",
                    limit: MAX_JSONL_LINES,
                    actual: out.len() + 1,
                });
            }
            let record: TurnRecord =
                serde_json::from_slice(line).map_err(|error| SessionStoreError::Corrupt {
                    kind: "transcript record",
                    message: format!("{}: {error}", path.display()),
                })?;
            if record.v > RECORD_VERSION {
                return Err(SessionStoreError::FutureSchema {
                    kind: "transcript record",
                    found: record.v,
                    supported: RECORD_VERSION,
                });
            }
            out.push(record);
            Ok(())
        })?;
        Ok(out)
    }

    fn ensure_native_writable(&self, id: &str, operation: &'static str) -> SessionResult<()> {
        match self.read_meta(id) {
            Ok(meta) if meta.owner == StorageOwner::Legacy => {
                Err(SessionStoreError::OwnershipConflict {
                    id: id.to_string(),
                    owner: StorageOwner::Legacy,
                    operation,
                })
            }
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            // A corrupt historical meta cannot prove `owner=legacy`. Snapshot/
            // sidecar writes remain non-authoritative staging while the bad meta
            // stays in place; metadata mutation itself still fails closed.
            Err(SessionStoreError::Corrupt { .. }) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// One cached whole-root scan, keyed by `sessions_root`. `sig` is the cheap
/// directory fingerprint (see `catalog_signature`); when it matches, the scan
/// hasn't changed on disk and we can hand back the cached copy instead of
/// re-reading + re-parsing every `*.meta`. The scan is shared behind an `Arc`
/// so a hit clones the (small) `CatalogScan` once rather than the map value.
struct CachedCatalog {
    sig: u64,
    scan: Arc<CatalogScan>,
}

fn catalog_cache() -> &'static Mutex<HashMap<PathBuf, CachedCatalog>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedCatalog>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop the whole-root scan cache. Tests that mutate files under a root and
/// re-scan within the same second (below mtime resolution, same file size)
/// call this so the stale-detection edge case can't flake the assertion.
#[cfg(test)]
pub(crate) fn clear_catalog_cache() {
    catalog_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

/// Cheap fingerprint of everything under `sessions_root` that could change the
/// catalog: for every file in every bucket, fold `(bucket, filename, mtime,
/// len)` into an order-independent accumulator. It `stat`s but never OPENS or
/// PARSES a file — that's the whole point (the full scan reads + JSON-parses
/// every `*.meta`). Any add / remove / rename / in-place rewrite (which bumps
/// mtime and/or len) changes the fingerprint, so the cache self-invalidates on
/// a change made by ANY process — no explicit invalidation wiring to forget.
fn catalog_signature(sessions_root: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut acc: u64 = 0;
    let Ok(buckets) = fs::read_dir(sessions_root) else {
        return 0;
    };
    for bucket in buckets.flatten() {
        if !bucket.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let bucket_name = bucket.file_name();
        let Ok(files) = fs::read_dir(bucket.path()) else {
            continue;
        };
        for file in files.flatten() {
            let Ok(md) = file.metadata() else {
                continue;
            };
            if !md.is_file() {
                continue;
            }
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bucket_name.hash(&mut h);
            file.file_name().hash(&mut h);
            mtime.hash(&mut h);
            md.len().hash(&mut h);
            // Commutative fold: read_dir order is not stable across calls, so
            // the combine step must not depend on iteration order.
            acc = acc.wrapping_add(h.finish());
        }
    }
    acc
}

/// Cache wrapper around [`scan_catalog_root`]. On a fingerprint hit, returns a
/// clone of the cached scan (skips reading + parsing every `*.meta`); on a
/// miss, does the real scan and stores it. Kept out of the daemon serialize
/// layer so every catalog consumer (TUI `/resume`, `/sessions`, search) shares
/// one cache. Callers are unchanged — this is a transparent speedup.
///
/// NOTE: a hit still pays the `catalog_signature` walk (O(N `stat`s), NOT O(1))
/// — it saves the read + JSON-parse of every `*.meta`, not the directory walk.
/// Index-level (single-read) speed would need a persisted recency index.
fn scan_catalog_cached(sessions_root: &Path) -> CatalogScan {
    let sig = catalog_signature(sessions_root);
    {
        let cache = catalog_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = cache.get(sessions_root) {
            if cached.sig == sig {
                return (*cached.scan).clone();
            }
        }
    }
    // Miss: the lock is intentionally NOT held across the (slow) scan.
    let (scan, uncertain) = scan_catalog_root_checked(sessions_root);
    // A log read failed just now: the next scan must read it again, and the
    // file it could not read may not change to say so.
    if uncertain {
        return scan;
    }
    let arc = Arc::new(scan.clone());
    catalog_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            sessions_root.to_path_buf(),
            CachedCatalog { sig, scan: arc },
        );
    scan
}

#[path = "catalog_files.rs"]
mod catalog_files;
pub use catalog_files::ConversationPrint;

/// Max worker threads for a parallel catalog scan — bounded like omp's session
/// lister so a huge history can't spawn hundreds of threads. Falls back to 1 when
/// the platform won't report parallelism.
fn catalog_scan_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16)
}

/// One worker's slice of a catalog scan. Session keys are bucket-scoped, so per-worker
/// partials merge without collision; the driver folds them and applies the single
/// deterministic sort, making the parallel result identical to a serial scan.
#[derive(Default)]
struct BucketPartial {
    /// The files this bucket's sessions are read from, not read yet.
    sources: Vec<catalog_files::Source>,
    sessions: BTreeMap<(String, String), CatalogAggregate>,
    native_meta_ids: BTreeSet<(String, String)>,
    native_sidecars: BTreeMap<(String, String), PathBuf>,
    diagnostics: Vec<CatalogDiagnostic>,
    /// A log could not be read just now (its writer held it, a read failed),
    /// so an answer in this scan is a guess that must not be cached.
    uncertain: bool,
}

/// List one project bucket's session files into `out`. What is in them is read
/// afterwards, by [`catalog_files::read`], for all buckets together: a history
/// that sits in one bucket is read as wide as one spread over many.
fn scan_bucket_into(bucket: &str, bucket_path: &Path, out: &mut BucketPartial) {
    let files = match fs::read_dir(bucket_path) {
        Ok(entries) => entries,
        Err(error) => {
            out.diagnostics.push(io_catalog_diagnostic(
                Some(bucket.to_string()),
                bucket_path.to_path_buf(),
                error,
            ));
            return;
        }
    };
    let mut prints = HashMap::new();
    let mut found: Vec<(String, bool, PathBuf)> = Vec::new();
    for file_result in files {
        let file_entry = match file_result {
            Ok(entry) => entry,
            Err(error) => {
                out.diagnostics.push(io_catalog_diagnostic(
                    Some(bucket.to_string()),
                    bucket_path.to_path_buf(),
                    error,
                ));
                continue;
            }
        };
        let path = file_entry.path();
        let name = match file_entry.file_name().into_string() {
            Ok(name) => name,
            Err(_) => {
                out.diagnostics.push(CatalogDiagnostic {
                    project_bucket: Some(bucket.to_string()),
                    path,
                    kind: CatalogDiagnosticKind::InvalidId,
                    message: "session filename is not valid UTF-8".into(),
                });
                continue;
            }
        };
        let direct_sidecar_id = name
            .strip_suffix(".snapshot")
            .or_else(|| name.strip_suffix(".jsonl"))
            .or_else(|| name.strip_suffix(".rewind.txn.json"))
            .or_else(|| name.strip_suffix(".rewind.json"))
            // An event session's content and sidecars.
            .or_else(|| name.strip_suffix(".events"))
            .or_else(|| name.strip_suffix(".rewind.txn"))
            .or_else(|| name.strip_suffix(".rewind"))
            .or_else(|| name.strip_suffix(".ui"))
            .or_else(|| name.strip_suffix(".todos"))
            .or_else(|| name.strip_suffix(".queue"))
            .or_else(|| name.strip_suffix(".unread"))
            .or_else(|| name.strip_suffix(".replay"));
        if let Some(id) = direct_sidecar_id {
            match file_entry.file_type() {
                Ok(file_type) if file_type.is_file() => {}
                Ok(_) => {
                    out.diagnostics.push(CatalogDiagnostic {
                        project_bucket: Some(bucket.to_string()),
                        path,
                        kind: CatalogDiagnosticKind::UnsafeFile,
                        message: "native session sidecar is not a regular file".into(),
                    });
                    continue;
                }
                Err(error) => {
                    out.diagnostics.push(io_catalog_diagnostic(
                        Some(bucket.to_string()),
                        path,
                        error,
                    ));
                    continue;
                }
            }
            if let Err(error) = validate_storage_id(id) {
                out.diagnostics.push(catalog_diagnostic_from_error(
                    Some(bucket.to_string()),
                    path,
                    error,
                ));
                continue;
            }
            out.native_sidecars
                .entry((bucket.to_string(), id.to_string()))
                .or_insert(path);
            continue;
        }
        let source = if let Some(id) = name
            .strip_suffix(".meta")
            .or_else(|| name.strip_suffix(".index"))
        {
            Some((id, false))
        } else if name.ends_with(".images.json") || name.ends_with(".todos.json") {
            // Per-session sidecars (image payloads / todo lists), NOT catalog
            // sources. Skip by NAME so we never read + JSON-parse them: an images
            // sidecar can be hundreds of KB, and previously every one was fully
            // parsed as a legacy session, rejected, and logged — once per file,
            // per bucket. On a large history that dominated `-c`/resume startup.
            None
        } else if let Some(id) = name.strip_suffix(".json") {
            if let Some(presentation_id) = name.strip_suffix(".ui.json") {
                let has_native_companion = ["meta", "snapshot", "jsonl", "index", "events"]
                    .iter()
                    .any(|extension| {
                        bucket_path
                            .join(format!("{presentation_id}.{extension}"))
                            .symlink_metadata()
                            .is_ok()
                    });
                if has_native_companion {
                    None
                } else {
                    Some((id, true))
                }
            } else {
                Some((id, true))
            }
        } else {
            None
        };
        let Some((id, legacy)) = source else {
            continue;
        };
        match file_entry.file_type() {
            Ok(file_type) if file_type.is_file() => {}
            Ok(_) => {
                out.diagnostics.push(CatalogDiagnostic {
                    project_bucket: Some(bucket.to_string()),
                    path,
                    kind: CatalogDiagnosticKind::UnsafeFile,
                    message: "catalog source is not a regular file".into(),
                });
                continue;
            }
            Err(error) => {
                out.diagnostics
                    .push(io_catalog_diagnostic(Some(bucket.to_string()), path, error));
                continue;
            }
        }
        if let Err(error) = validate_storage_id(id) {
            out.diagnostics.push(catalog_diagnostic_from_error(
                Some(bucket.to_string()),
                path,
                error,
            ));
            continue;
        }

        if let Some(print) = file_entry
            .metadata()
            .ok()
            .and_then(|metadata| catalog_files::Print::of(&metadata))
        {
            prints.insert(path.clone(), print);
        }
        if !legacy {
            out.native_meta_ids
                .insert((bucket.to_string(), id.to_string()));
        }
        found.push((id.to_string(), legacy, path));
    }
    for (id, legacy, listed) in found {
        // An index, where there is one, is what `read_meta` reads.
        let index = bucket_path.join(format!("{id}.index"));
        let file = if !legacy && prints.contains_key(&index) {
            index
        } else {
            listed.clone()
        };
        out.sources.push(catalog_files::Source {
            print: prints.get(&file).copied(),
            bucket: bucket.to_string(),
            id,
            legacy,
            file,
            listed,
        });
    }
}

#[cfg(test)]
pub(super) fn scan_catalog_root(sessions_root: &Path) -> CatalogScan {
    scan_catalog_root_checked(sessions_root).0
}

/// Scan every bucket under `sessions_root`, and say whether any answer in the
/// scan is uncertain (see [`BucketPartial::uncertain`]) and so must not be
/// cached.
fn scan_catalog_root_checked(sessions_root: &Path) -> (CatalogScan, bool) {
    let mut scan = CatalogScan::default();
    // Phase 1 (serial, cheap): enumerate valid bucket directories. Bucket-level
    // validation diagnostics are produced here; the expensive per-file read + JSON
    // parse (phase 2) is what gets parallelised.
    let mut valid_buckets: Vec<(String, PathBuf)> = Vec::new();
    let buckets = match fs::read_dir(sessions_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return (scan, false),
        Err(error) => {
            scan.diagnostics.push(io_catalog_diagnostic(
                None,
                sessions_root.to_path_buf(),
                error,
            ));
            return (scan, false);
        }
    };

    for bucket_result in buckets {
        let bucket_entry = match bucket_result {
            Ok(entry) => entry,
            Err(error) => {
                scan.diagnostics.push(io_catalog_diagnostic(
                    None,
                    sessions_root.to_path_buf(),
                    error,
                ));
                continue;
            }
        };
        let bucket_path = bucket_entry.path();
        let bucket = match bucket_entry.file_name().into_string() {
            Ok(bucket) if valid_project_bucket(&bucket) => bucket,
            // Another writer's directory, put here on purpose: not a bucket,
            // and not a problem to report.
            Ok(bucket) if bucket == SessionManager::JOURNAL_DIR => continue,
            Ok(bucket) => {
                scan.diagnostics.push(CatalogDiagnostic {
                    project_bucket: Some(bucket),
                    path: bucket_path,
                    kind: CatalogDiagnosticKind::InvalidId,
                    message: "project bucket must be exactly 16 ASCII hex characters".into(),
                });
                continue;
            }
            Err(_) => {
                scan.diagnostics.push(CatalogDiagnostic {
                    project_bucket: None,
                    path: bucket_path,
                    kind: CatalogDiagnosticKind::InvalidId,
                    message: "project bucket name is not valid UTF-8".into(),
                });
                continue;
            }
        };
        match bucket_entry.file_type() {
            Ok(file_type) if file_type.is_dir() => {}
            Ok(_) => {
                scan.diagnostics.push(CatalogDiagnostic {
                    project_bucket: Some(bucket),
                    path: bucket_path,
                    kind: CatalogDiagnosticKind::UnsafeFile,
                    message: "project bucket is not a directory".into(),
                });
                continue;
            }
            Err(error) => {
                scan.diagnostics
                    .push(io_catalog_diagnostic(Some(bucket), bucket_path, error));
                continue;
            }
        }

        valid_buckets.push((bucket, bucket_path));
    }

    // Phase 2 (parallel): list each bucket independently. Work is pulled by
    // index so uneven bucket sizes still balance across workers. Pure reads with no
    // shared mutable state → the type system rules out data races; 0–1 buckets (every
    // existing single-project test) skip threads entirely.
    let mut partials: Vec<BucketPartial> = if valid_buckets.len() <= 1 {
        valid_buckets
            .iter()
            .map(|(bucket, bucket_path)| {
                let mut partial = BucketPartial::default();
                scan_bucket_into(bucket, bucket_path, &mut partial);
                partial
            })
            .collect()
    } else {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let worker_count = catalog_scan_threads().min(valid_buckets.len());
        let valid_buckets = &valid_buckets;
        let next = &next;
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..worker_count)
                .map(|_| {
                    scope.spawn(move || {
                        let mut partial = BucketPartial::default();
                        loop {
                            let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some((bucket, bucket_path)) = valid_buckets.get(idx) else {
                                break;
                            };
                            scan_bucket_into(bucket, bucket_path, &mut partial);
                        }
                        partial
                    })
                })
                .collect();
            handles
                .into_iter()
                // Re-raise a worker panic instead of swallowing it: `unwrap_or_default`
                // would substitute an empty partial and silently drop every bucket that
                // worker had already scanned, returning a truncated catalog that looks
                // complete. Propagating matches the old serial scan (a panic aborts).
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|p| std::panic::resume_unwind(p))
                })
                .collect()
        })
    };

    let read = catalog_files::read(sessions_root, &mut partials);
    partials.push(read);
    finalize_catalog_scan(partials, scan)
}

/// Scan ONLY one project bucket under `sessions_root` (no cross-bucket walk).
/// The `-c`/resume fast path uses this: nearly every session lives in the bucket
/// that hashes from its working dir, so scanning that single bucket avoids walking
/// all projects (hundreds of buckets / thousands of files on a large history).
/// A missing/non-dir bucket returns an empty scan (no diagnostics) — the caller
/// falls back to the full cross-project scan when nothing matches there.
fn scan_catalog_single_bucket(sessions_root: &Path, bucket: &str) -> CatalogScan {
    let scan = CatalogScan::default();
    if !valid_project_bucket(bucket) {
        return scan;
    }
    let bucket_path = sessions_root.join(bucket);
    match fs::symlink_metadata(&bucket_path) {
        Ok(meta) if meta.is_dir() => {}
        _ => return scan,
    }
    let mut partial = BucketPartial::default();
    scan_bucket_into(bucket, &bucket_path, &mut partial);
    let mut partials = vec![partial];
    let read = catalog_files::read(&bucket_path, &mut partials);
    partials.push(read);
    finalize_catalog_scan(partials, scan).0
}

/// Phase 3 of a catalog scan: fold per-bucket partials into sorted entries and
/// diagnostics. Session keys are bucket-scoped and each bucket is scanned by
/// exactly one worker, so a given key appears in at most one partial —
/// `or_insert`/field-set never actually conflict; the combine is defensive. The
/// single deterministic sort fixes ordering. Shared by the full-root and
/// single-bucket scanners so both produce identical `CatalogEntry` shapes.
fn finalize_catalog_scan(
    partials: Vec<BucketPartial>,
    mut scan: CatalogScan,
) -> (CatalogScan, bool) {
    let uncertain = partials.iter().any(|partial| partial.uncertain);
    let mut sessions: BTreeMap<(String, String), CatalogAggregate> = BTreeMap::new();
    let mut native_meta_ids: BTreeSet<(String, String)> = BTreeSet::new();
    let mut native_sidecars: BTreeMap<(String, String), PathBuf> = BTreeMap::new();
    for partial in partials {
        for (key, sources) in partial.sessions {
            let slot = sessions.entry(key).or_default();
            if let Some(native) = sources.native {
                slot.native = Some(native);
                slot.unindexed_conversation = sources.unindexed_conversation;
            }
            if let Some(legacy) = sources.legacy {
                slot.legacy = Some(legacy);
            }
        }
        native_meta_ids.extend(partial.native_meta_ids);
        for (key, path) in partial.native_sidecars {
            native_sidecars.entry(key).or_insert(path);
        }
        scan.diagnostics.extend(partial.diagnostics);
    }

    for (key, path) in native_sidecars {
        // A journal written into the bucket is not half of a native session.
        // Read only for orphans, so a healthy bucket costs no extra IO.
        if !native_meta_ids.contains(&key)
            && !(path.extension().is_some_and(|ext| ext == "jsonl")
                && SessionManager::is_journal_file(&path))
        {
            scan.diagnostics.push(CatalogDiagnostic {
                project_bucket: Some(key.0),
                path,
                kind: CatalogDiagnosticKind::Corrupt,
                message: t(Msg::CapNativeSessionSidecarsNoMetadata {
                    key: &format!("{:?}", key.1),
                })
                .into_owned(),
            });
        }
    }

    scan.entries = sessions
        .into_iter()
        .filter_map(|((project_bucket, id), sources)| catalog_entry(project_bucket, id, sources))
        .collect();
    scan.entries.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.project_bucket.cmp(&b.project_bucket))
    });
    scan.diagnostics.sort_by(|a, b| a.path.cmp(&b.path));
    (scan, uncertain)
}

fn directory_bytes(path: PathBuf) -> u64 {
    let mut pending = vec![path];
    let mut bytes = 0u64;
    while let Some(path) = pending.pop() {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_file() {
            bytes = bytes.saturating_add(meta.len());
        } else if meta.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            }
        }
    }
    bytes
}

fn valid_project_bucket(bucket: &str) -> bool {
    bucket.len() == 16 && bucket.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(any(target_os = "macos", test))]
fn migrate_sessions_from(legacy_root: &Path, target_root: &Path) -> SessionResult<usize> {
    if !legacy_root.exists() {
        return Ok(0);
    }
    if target_root.exists() {
        let mut entries = fs::read_dir(target_root).map_err(|error| io_at(target_root, error))?;
        if entries.next().is_some() {
            return Ok(0);
        }
    }

    let mut copies = Vec::new();
    for bucket_entry in fs::read_dir(legacy_root).map_err(|error| io_at(legacy_root, error))? {
        let bucket_entry = bucket_entry.map_err(|error| io_at(legacy_root, error))?;
        let bucket_path = bucket_entry.path();
        let file_type = bucket_entry
            .file_type()
            .map_err(|error| io_at(&bucket_path, error))?;
        if !file_type.is_dir() {
            continue;
        }
        let bucket = bucket_entry.file_name().to_string_lossy().into_owned();
        if !valid_project_bucket(&bucket) {
            return Err(SessionStoreError::UnsafeFile {
                path: bucket_path,
                reason: "legacy session bucket is not a 16-character hex id",
            });
        }
        for file_entry in fs::read_dir(&bucket_path).map_err(|error| io_at(&bucket_path, error))? {
            let file_entry = file_entry.map_err(|error| io_at(&bucket_path, error))?;
            let source = file_entry.path();
            if !file_entry
                .file_type()
                .map_err(|error| io_at(&source, error))?
                .is_file()
            {
                return Err(SessionStoreError::UnsafeFile {
                    path: source,
                    reason: "legacy session artifact is not a regular file",
                });
            }
            copies.push((
                source,
                target_root.join(&bucket).join(file_entry.file_name()),
            ));
        }
    }

    for (source, target) in &copies {
        let parent = target.parent().expect("session target always has a bucket");
        fs::create_dir_all(parent).map_err(|error| io_at(parent, error))?;
        let mut input = File::open(source).map_err(|error| io_at(source, error))?;
        let mut output = OpenOptions::new();
        output.create_new(true).write(true);
        set_private_create_mode(&mut output);
        let mut output = output.open(target).map_err(|error| io_at(target, error))?;
        ensure_private_file_permissions(target, &output)?;
        io::copy(&mut input, &mut output).map_err(|error| io_at(target, error))?;
        output.sync_all().map_err(|error| io_at(target, error))?;
    }
    Ok(copies.len())
}

fn read_legacy_catalog_meta(path: &Path, expected_id: &str) -> SessionResult<LegacyCatalogMeta> {
    let bytes = read_regular_file_bounded(path, "legacy session", MAX_LEGACY_SESSION_BYTES)?;
    let meta: LegacyCatalogMeta = deserialize(&bytes, "legacy session")?;
    validate_session_id(&meta.id)?;
    validate_string("legacy session name", &meta.name, MAX_STORED_STRING_BYTES)?;
    validate_string(
        "legacy working directory",
        &meta.working_dir.to_string_lossy(),
        MAX_STORED_STRING_BYTES,
    )?;
    if meta.id != expected_id {
        return Err(SessionStoreError::Corrupt {
            kind: "legacy session",
            message: t(Msg::CapFileIdNotMatchStoredId2 {
                expected_id: &format!("{:?}", expected_id),
                id: &format!("{:?}", meta.id),
            })
            .into_owned(),
        });
    }
    checked_legacy_millis(meta.created_at)?;
    checked_legacy_millis(meta.updated_at)?;
    Ok(meta)
}

fn checked_legacy_millis(seconds: u64) -> SessionResult<i64> {
    seconds
        .checked_mul(1_000)
        .and_then(|millis| i64::try_from(millis).ok())
        .ok_or_else(|| SessionStoreError::Corrupt {
            kind: "legacy session",
            message: t(Msg::CapTimestampSecondsNotFitEpochMilliseconds {
                seconds: &seconds.to_string(),
            })
            .into_owned(),
        })
}

fn catalog_entry(
    project_bucket: String,
    id: String,
    sources: CatalogAggregate,
) -> Option<CatalogEntry> {
    match (sources.native, sources.legacy) {
        // Kept under the session it was delegated from, not listed beside it.
        (Some(native), _) if native.parent.is_some() => None,
        (Some(native), legacy) => Some(CatalogEntry {
            needs_newer_version: native.needs_newer_version(),
            id,
            fork_root_id: native.fork_info.as_ref().map(|fork| fork.root_id.clone()),
            name: native.name,
            project_bucket,
            working_dir: PathBuf::from(native.working_dir),
            created_at_ms: native.created_at,
            updated_at_ms: native.updated_at,
            message_count: native.message_count as usize,
            turn_count: native.turn_count as usize,
            presence: if legacy.is_some() {
                CatalogPresence::Both
            } else {
                CatalogPresence::NativeOnly
            },
            origin: native.origin,
            unindexed_conversation: sources.unindexed_conversation,
        }),
        (None, Some(legacy)) => Some(CatalogEntry {
            id,
            name: legacy.name,
            fork_root_id: None,
            project_bucket,
            working_dir: legacy.working_dir,
            created_at_ms: checked_legacy_millis(legacy.created_at).ok()?,
            updated_at_ms: checked_legacy_millis(legacy.updated_at).ok()?,
            message_count: legacy.messages.len(),
            turn_count: legacy.turn_stats.len(),
            presence: CatalogPresence::LegacyOnly,
            needs_newer_version: false,
            origin: SessionOrigin::Manual,
            unindexed_conversation: false,
        }),
        (None, None) => None,
    }
}

fn unique_catalog_match(
    query: &str,
    matches: Vec<&CatalogEntry>,
) -> SessionResult<Option<CatalogEntry>> {
    match matches.as_slice() {
        [] => Ok(None),
        [entry] => Ok(Some((*entry).clone())),
        _ => Err(SessionStoreError::AmbiguousId {
            query: query.to_string(),
            matches: matches
                .into_iter()
                .map(|entry| CatalogLocation {
                    id: entry.id.clone(),
                    project_bucket: entry.project_bucket.clone(),
                })
                .collect(),
        }),
    }
}

fn catalog_diagnostic_from_error(
    project_bucket: Option<String>,
    path: PathBuf,
    error: SessionStoreError,
) -> CatalogDiagnostic {
    let kind = match &error {
        SessionStoreError::InvalidId { .. } => CatalogDiagnosticKind::InvalidId,
        SessionStoreError::TooLarge { .. } => CatalogDiagnosticKind::TooLarge,
        SessionStoreError::FutureSchema { .. } => CatalogDiagnosticKind::FutureSchema,
        SessionStoreError::Corrupt { .. } => CatalogDiagnosticKind::Corrupt,
        SessionStoreError::UnsafeFile { .. } => CatalogDiagnosticKind::UnsafeFile,
        SessionStoreError::NotFound { .. }
        | SessionStoreError::SessionInUse { .. }
        | SessionStoreError::AmbiguousId { .. }
        | SessionStoreError::LeaseMismatch { .. }
        | SessionStoreError::OwnershipConflict { .. }
        | SessionStoreError::Io { .. }
        | SessionStoreError::UncertainCommit { .. } => CatalogDiagnosticKind::Io,
    };
    CatalogDiagnostic {
        project_bucket,
        path,
        kind,
        message: error.to_string(),
    }
}

fn io_catalog_diagnostic(
    project_bucket: Option<String>,
    path: PathBuf,
    error: io::Error,
) -> CatalogDiagnostic {
    CatalogDiagnostic {
        project_bucket,
        path,
        kind: CatalogDiagnosticKind::Io,
        message: error.to_string(),
    }
}

// A waiter can open the old file before deletion and acquire its lock
// after unlink. Never give that waiter access to a replacement session.
fn verify_session_lock(id: &str, path: &Path, file: &File) -> SessionResult<()> {
    let opened = file
        .try_clone()
        .and_then(same_file::Handle::from_file)
        .map_err(|e| io_at(path, e))?;
    match same_file::Handle::from_path(path) {
        Ok(current) if opened == current => Ok(()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io_at(path, e)),
        _ => Err(SessionStoreError::SessionInUse {
            id: id.into(),
            path: path.into(),
        }),
    }
}

fn remove_session_lock(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != io::ErrorKind::NotFound {
            tracing::debug!(path = %path.display(), %error, "could not remove a session lock file");
        }
    }
}

fn validate_delete_target(path: &Path) -> SessionResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(SessionStoreError::UnsafeFile {
            path: path.to_path_buf(),
            reason: "delete target is not a regular file",
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_at(path, error)),
    }
}

fn validate_session_query(query: &str) -> SessionResult<()> {
    if query.is_empty() {
        return Err(invalid_id(query, "query must not be empty"));
    }
    if query.len() > MAX_SESSION_ID_BYTES {
        return Err(invalid_id(query, "query exceeds the maximum byte length"));
    }
    if matches!(query, "." | "..")
        || query.starts_with('/')
        || query.starts_with('\\')
        || query.contains('/')
        || query.contains('\\')
        || query
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return Err(invalid_id(
            query,
            "query contains a path separator or filesystem-reserved character",
        ));
    }
    Ok(())
}

// A trailing dot is reserved for a member stem. Its nonzero slash mask
// must fit the number of tildes and have a unique lowercase hex spelling.
fn validate_storage_id(id: &str) -> SessionResult<()> {
    let Some((flat, mask)) = id.strip_suffix('.').and_then(|s| s.rsplit_once('.')) else {
        return validate_session_id(id);
    };
    validate_session_id(flat)?;
    if let Ok(bits) = u128::from_str_radix(mask, 16) {
        let width = (u128::BITS - bits.leading_zeros()) as usize;
        if bits != 0 && width <= flat.matches('~').count() && format!("{bits:x}") == mask {
            return Ok(());
        }
    }
    Err(invalid_id(id, "invalid member separator mask"))
}

pub(super) fn validate_session_id(id: &str) -> SessionResult<()> {
    if id.is_empty() {
        return Err(invalid_id(id, "must not be empty"));
    }
    if id.len() > MAX_SESSION_ID_BYTES {
        return Err(invalid_id(id, "exceeds the maximum byte length"));
    }
    if matches!(id, "." | "..") {
        return Err(invalid_id(id, "dot path components are not allowed"));
    }
    if id.starts_with('/') || id.starts_with('\\') || id.contains('/') || id.contains('\\') {
        return Err(invalid_id(
            id,
            "path separators and absolute paths are not allowed",
        ));
    }
    if id
        .chars()
        .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return Err(invalid_id(
            id,
            "contains a control or filesystem-reserved character",
        ));
    }
    if id.ends_with(['.', ' ']) {
        return Err(invalid_id(id, "must not end with a dot or space"));
    }
    let stem = id.split('.').next().unwrap_or(id).to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .is_some_and(is_windows_device_number)
        || stem
            .strip_prefix("LPT")
            .is_some_and(is_windows_device_number);
    if reserved {
        return Err(invalid_id(id, "is a reserved Windows device name"));
    }
    Ok(())
}

fn invalid_id(id: &str, reason: &'static str) -> SessionStoreError {
    let mut shown: String = id.chars().take(MAX_SESSION_ID_BYTES).collect();
    if shown.len() < id.len() {
        shown.push('…');
    }
    SessionStoreError::InvalidId { id: shown, reason }
}

fn is_windows_device_number(suffix: &str) -> bool {
    matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
}

pub(super) fn validate_meta(meta: &SessionMeta) -> SessionResult<()> {
    if meta.parent.is_some() {
        validate_storage_id(&meta.id)?;
    } else {
        validate_session_id(&meta.id)?;
    }
    validate_string("session name", &meta.name, MAX_STORED_STRING_BYTES)?;
    validate_string(
        "working directory",
        &meta.working_dir,
        MAX_STORED_STRING_BYTES,
    )?;
    if let Some(import) = &meta.import_info {
        if meta.owner != StorageOwner::Native {
            return Err(SessionStoreError::Corrupt {
                kind: "session meta",
                message: "import_info requires owner=native".into(),
            });
        }
        validate_string(
            "legacy schema",
            &import.legacy_schema,
            MAX_STORED_STRING_BYTES,
        )?;
        if import.importer_version == 0 {
            return Err(SessionStoreError::Corrupt {
                kind: "session meta",
                message: "importer_version must be non-zero".into(),
            });
        }
        // An empty digest means "source unknown" — legacy writers omitted it.
        // Anything non-empty still has to look like a digest.
        if !import.source_sha256.is_empty()
            && (import.source_sha256.len() != 64
                || !import
                    .source_sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err(SessionStoreError::Corrupt {
                kind: "session meta",
                message: "source_sha256 must be 64 hexadecimal characters".into(),
            });
        }
    }
    if let Some(fork) = &meta.fork_info {
        if meta.owner != StorageOwner::Native {
            return Err(SessionStoreError::Corrupt {
                kind: "session meta",
                message: "fork_info requires owner=native".into(),
            });
        }
        validate_session_id(&fork.root_id)?;
        validate_session_id(&fork.parent_id)?;
        if fork.root_id == meta.id || fork.parent_id == meta.id {
            return Err(SessionStoreError::Corrupt {
                kind: "session meta",
                message: "fork lineage cannot reference the fork itself".into(),
            });
        }
        if fork.forked_at_ms < 0 {
            return Err(SessionStoreError::Corrupt {
                kind: "session meta",
                message: "forked_at_ms must be non-negative".into(),
            });
        }
    }
    if meta.turn_stats.len() > MAX_META_TURN_STATS {
        return Err(SessionStoreError::TooLarge {
            kind: "meta turn stats",
            limit: MAX_META_TURN_STATS,
            actual: meta.turn_stats.len(),
        });
    }
    Ok(())
}

fn ensure_meta_id(expected: &str, meta: &SessionMeta) -> SessionResult<()> {
    if meta.id == expected {
        Ok(())
    } else {
        Err(SessionStoreError::Corrupt {
            kind: "session meta",
            message: t(Msg::CapMutationChangedSessionId {
                expected: &format!("{:?}", expected),
                id: &format!("{:?}", meta.id),
            })
            .into_owned(),
        })
    }
}

fn validate_snapshot(snapshot: &SessionSnapshot) -> SessionResult<()> {
    if snapshot.version > SNAPSHOT_VERSION {
        return Err(SessionStoreError::FutureSchema {
            kind: "snapshot",
            found: snapshot.version,
            supported: SNAPSHOT_VERSION,
        });
    }
    if snapshot.messages.len() > MAX_SNAPSHOT_MESSAGES {
        return Err(SessionStoreError::TooLarge {
            kind: "snapshot messages",
            limit: MAX_SNAPSHOT_MESSAGES,
            actual: snapshot.messages.len(),
        });
    }
    for message in &snapshot.messages {
        validate_string("message text", &message.text, MAX_STORED_STRING_BYTES)?;
        if let Some(id) = &message.tool_call_id {
            validate_string("tool call id", id, MAX_STORED_STRING_BYTES)?;
        }
        if let Some(reasoning) = &message.reasoning {
            validate_string("message reasoning", reasoning, MAX_STORED_STRING_BYTES)?;
        }
        for call in &message.tool_calls {
            validate_string("tool call id", &call.id, MAX_STORED_STRING_BYTES)?;
            validate_string("tool name", &call.name, MAX_STORED_STRING_BYTES)?;
            validate_string("tool arguments", &call.arguments, MAX_STORED_STRING_BYTES)?;
        }
        for image in &message.images {
            validate_string(
                "image media type",
                &image.media_type,
                MAX_STORED_STRING_BYTES,
            )?;
            validate_string("image base64", &image.data, MAX_IMAGE_BASE64_BYTES)?;
        }
        for block in &message.reasoning_blocks {
            validate_string("reasoning block text", &block.text, MAX_STORED_STRING_BYTES)?;
            if let Some(opaque) = &block.opaque {
                validate_string("reasoning opaque payload", opaque, MAX_STORED_STRING_BYTES)?;
            }
            if let Some(provider) = &block.provider {
                validate_string("reasoning provider", provider, MAX_STORED_STRING_BYTES)?;
            }
        }
    }
    Ok(())
}

fn validate_string(kind: &'static str, value: &str, limit: usize) -> SessionResult<()> {
    if value.len() > limit {
        return Err(SessionStoreError::TooLarge {
            kind,
            limit,
            actual: value.len(),
        });
    }
    Ok(())
}

fn serialize_bounded<T: Serialize>(
    value: &T,
    kind: &'static str,
    limit: usize,
) -> SessionResult<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(|e| SessionStoreError::Corrupt {
        kind,
        message: e.to_string(),
    })?;
    ensure_size(kind, bytes.len(), limit)?;
    Ok(bytes)
}

pub(super) fn serialize_pretty_bounded<T: Serialize>(
    value: &T,
    kind: &'static str,
    limit: usize,
) -> SessionResult<Vec<u8>> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| SessionStoreError::Corrupt {
        kind,
        message: e.to_string(),
    })?;
    ensure_size(kind, bytes.len(), limit)?;
    Ok(bytes)
}

pub(super) fn deserialize<T: for<'de> Deserialize<'de>>(
    bytes: &[u8],
    kind: &'static str,
) -> SessionResult<T> {
    serde_json::from_slice(bytes).map_err(|e| SessionStoreError::Corrupt {
        kind,
        message: e.to_string(),
    })
}

fn ensure_size(kind: &'static str, actual: usize, limit: usize) -> SessionResult<()> {
    if actual > limit {
        Err(SessionStoreError::TooLarge {
            kind,
            limit,
            actual,
        })
    } else {
        Ok(())
    }
}

/// Parse one `*.meta` / `*.index` file for the catalog.
///
/// Invalid, future-schema, and id-mismatched files return `None`. `every_meta`
/// has always skipped them rather than failing the whole list.
fn read_listed_meta(path: &Path) -> Option<(SessionMeta, Option<MetaFingerprint>)> {
    let (file, metadata) = open_read_file_with_metadata(path).ok()?;
    let size = usize::try_from(metadata.len()).ok()?;
    ensure_size("session meta", size, MAX_META_BYTES).ok()?;
    let fingerprint = MetaFingerprint::from_metadata(&metadata);
    let bytes = read_opened_file_bounded(&file, path, "session meta", size, MAX_META_BYTES).ok()?;
    // An in-place edit during the read may still produce parseable bytes. Let
    // the next scan read them again when the file has settled.
    let fingerprint = fingerprint.filter(|before| {
        file.metadata()
            .ok()
            .and_then(|after| MetaFingerprint::from_metadata(&after))
            .as_ref()
            == Some(before)
    });
    let meta: SessionMeta = deserialize(&bytes, "session meta").ok()?;
    let file_id = path.file_stem().and_then(|stem| stem.to_str());
    (meta.v <= META_VERSION && validate_meta(&meta).is_ok() && file_id == Some(meta.id.as_str()))
        .then_some((meta, fingerprint))
}

pub(crate) fn regular_file_len(path: &Path) -> SessionResult<usize> {
    let metadata = fs::symlink_metadata(path).map_err(|e| io_at(path, e))?;
    if !metadata.file_type().is_file() {
        return Err(SessionStoreError::UnsafeFile {
            path: path.to_path_buf(),
            reason: "expected a regular file; symlinks and special files are rejected",
        });
    }
    usize::try_from(metadata.len()).map_err(|_| SessionStoreError::TooLarge {
        kind: "session file",
        limit: usize::MAX,
        actual: usize::MAX,
    })
}

fn reject_existing_non_regular(path: &Path) -> SessionResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(SessionStoreError::UnsafeFile {
            path: path.to_path_buf(),
            reason: "expected a regular file; symlinks and special files are rejected",
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_at(path, error)),
    }
}

pub(super) fn open_read_file(path: &Path) -> SessionResult<File> {
    open_read_file_with_metadata(path).map(|(file, _)| file)
}

fn open_read_file_with_metadata(path: &Path) -> SessionResult<(File, fs::Metadata)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A path replaced with a FIFO must not block before the type check.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    no_follow(&mut options);
    let file = options.open(path).map_err(|e| io_at(path, e))?;
    let metadata = opened_regular_metadata(path, &file)?;
    Ok((file, metadata))
}

pub(super) fn open_append_file(path: &Path) -> SessionResult<File> {
    let mut options = OpenOptions::new();
    #[cfg(not(windows))]
    {
        // Unix: `append(true)` is `O_APPEND`, which appends **atomically** — every
        // write lands at the end even if another writer moved the file. The
        // kernel does the positioning, so it cannot be got wrong.
        options.create(true).append(true).read(true);
    }
    #[cfg(windows)]
    {
        // Windows cannot do both at once. `append(true)` grants only
        // FILE_APPEND_DATA, which cannot truncate (so a torn tail could not be
        // cut off) and is not enough for LockFileEx (so the lock failed with
        // ERROR_ACCESS_DENIED); overriding `access_mode` to add GENERIC_READ and
        // GENERIC_WRITE — as this used to — silently dropped FILE_APPEND_DATA
        // again, and every write landed at the **start** of the file instead of
        // the end. Measured on Windows: with the override the log became
        // "BBBB\n" where it should have been "AAAA\nBBBB".
        //
        // So on Windows the handle is opened for plain read+write and the
        // position is the handle's business: it is **parked at the end**, which
        // is where FILE_APPEND_DATA would have put every write anyway. The
        // caller can still seek elsewhere — the callers that cut a tail off do
        // exactly that — and the handle keeps the two rights it needs:
        // truncating (`set_len`) and locking.
        options.create(true).write(true).read(true);
    }
    set_private_create_mode(&mut options);
    no_follow(&mut options);
    // Only the Windows branch below needs `mut` (it seeks); on unix the handle
    // is used immutably, so a `mut` here would be an unused_mut warning there.
    let file = options.open(path).map_err(|e| io_at(path, e))?;
    ensure_opened_regular(path, &file)?;
    ensure_private_file_permissions(path, &file)?;
    // Windows: `access_mode` above replaces the `FILE_APPEND_DATA` that
    // `append(true)` maps to, so the handle's cursor starts at 0 and a plain
    // write overwrites the head of the log instead of appending. Seek to the
    // end so the name and the semantics agree on every caller — including
    // test constructors of torn tails. (Writes that need a different position
    // seek first, and Unix `O_APPEND` ignores the cursor for writes anyway.)
    #[cfg(windows)]
    {
        use std::io::{Seek, SeekFrom};

        (&file)
            .seek(SeekFrom::End(0))
            .map_err(|error| io_at(path, error))?;
    }
    Ok(file)
}

const TRANSIENT_FILE_ACCESS_RETRY_DELAYS_MS: [u64; 3] = [10, 30, 60];
pub(super) const META_LOCK_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// How often a log is read outside the metadata lock, and found changed, before
/// it is read under it.
const UNLOCKED_LOG_READS: usize = 3;
const META_LOCK_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(25);

fn is_file_lock_contention(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock
        // Windows reports sharing/lock violations as raw OS errors instead of
        // consistently mapping them to WouldBlock (ERROR_SHARING_VIOLATION=32,
        // ERROR_LOCK_VIOLATION=33).
        || cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
}

/// Keep writers out of a file while it is read, where the filesystem has locks: one
/// that has none is read all the same.
pub(super) fn lock_for_reading(file: &File) -> io::Result<()> {
    match fs2::FileExt::try_lock_shared(file) {
        Err(error) if lock_unsupported(&error) => Ok(()),
        locked => locked,
    }
}

/// Whether the filesystem refused advisory locks outright, as opposed to
/// another process holding one.
///
/// Android's shared storage is FUSE and answers `ENOSYS` (38) to `flock`;
/// some network filesystems answer `EOPNOTSUPP` (95). Both mean "this
/// filesystem has no advisory locks", not "someone else owns the session".
fn lock_unsupported(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Unsupported
        || matches!(error.raw_os_error(), Some(38) | Some(95))
}

/// Take over a lock directory whose owner is gone, without two takers racing.
///
/// Deleting the stale directory directly is the obvious implementation and it is
/// wrong: two runtimes can both decide the owner is dead, and the second
/// `remove_dir_all` then deletes the directory the first has just re-created — so
/// both walk away believing they hold the session. (Measured by a reviewer:
/// "first owner still alive, second acquire succeeded".)
///
/// Takeover is therefore serialized by a marker file created with `create_new`, and
/// the owner is re-checked *after* winning it. By then the directory can only be
/// the stale one or a live owner's, so a re-check is enough to decide.
///
/// Returns `true` when the directory was stale and has been removed, meaning the
/// caller may retry `create_dir`.
fn take_over_stale_lock_dir(dir: &Path) -> bool {
    let Some(marker) = StaleClaim::take(dir) else {
        // Another runtime is taking over right now; let the caller retry.
        return false;
    };
    let stale = !lock_dir_owner_alive(dir);
    if stale {
        let _ = fs::remove_dir_all(dir);
    }
    drop(marker);
    stale
}

/// The marker that serializes takeovers, and removes itself on every exit path —
/// including a panic, so a failed takeover cannot wedge the session forever.
struct StaleClaim(PathBuf);

impl StaleClaim {
    /// `None` means someone else holds the claim (or holds a claim whose owner is
    /// gone and could not be cleared).
    fn take(dir: &Path) -> Option<Self> {
        let mut marker = dir.as_os_str().to_os_string();
        marker.push(".takeover");
        let path = PathBuf::from(marker);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                let _ = std::io::Write::write_all(&mut file, owner_record().as_bytes());
                Some(Self(path))
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // A taker that crashed leaves the marker behind. Clear it only when
                // its owner is gone; otherwise it is a live takeover to wait on.
                // Same identity as the lock itself: a recycled pid must not keep a
                // dead taker's marker alive forever.
                let recorded = fs::read_to_string(&path).unwrap_or_default();
                if !recorded.trim().is_empty() && !owner_record_alive(&recorded) {
                    let _ = fs::remove_file(&path);
                    return Self::take(dir);
                }
                None
            }
            Err(_) => None,
        }
    }
}

impl Drop for StaleClaim {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Take the directory-shaped lease lock, taking over one whose owner is gone.
fn take_lock_dir(id: &str, lease: &Path) -> SessionResult<PathBuf> {
    let dir = lease.with_extension("lease.d");
    match create_lock_dir(&dir) {
        Ok(()) => Ok(dir),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if lock_dir_owner_alive(&dir) {
                return Err(SessionStoreError::SessionInUse {
                    id: id.to_string(),
                    path: lease.to_path_buf(),
                });
            }
            // The owner died without releasing (hard kill, or a crash that
            // skipped `Drop`). Take over through the serialized path so a second
            // taker cannot delete the lock this one is about to create.
            if !take_over_stale_lock_dir(&dir) {
                return Err(SessionStoreError::SessionInUse {
                    id: id.to_string(),
                    path: lease.to_path_buf(),
                });
            }
            match create_lock_dir(&dir) {
                Ok(()) => Ok(dir),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // Another runtime won the re-create race: it owns the lease.
                    Err(SessionStoreError::SessionInUse {
                        id: id.to_string(),
                        path: lease.to_path_buf(),
                    })
                }
                Err(error) => Err(io_at(&dir, error)),
            }
        }
        Err(error) => Err(io_at(&dir, error)),
    }
}

fn create_lock_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir(dir)?;
    // Written after the directory exists: an owner file that lags the lock is
    // read as "owner unknown", which is treated as held, never as free.
    let _ = fs::write(dir.join("owner"), owner_record());
    Ok(())
}

/// What this process writes into a lock directory's `owner` file.
///
/// The pid **plus the instant that pid started**. A bare pid is not an identity:
/// Android reuses numbers quickly, so a lock left by a killed instance reads as
/// "alive" the moment the number comes back — and since the directory lock is
/// the *only* lock on Android, that session can never be opened again. The start
/// time turns the pair into an identity that a recycled pid cannot fake.
fn owner_record() -> String {
    match pid_start_time(std::process::id()) {
        Some(started) => format!("{} {}", std::process::id(), started),
        // No way to read it here (macOS, Windows): the record degrades to what
        // it used to be, and `owner_record_alive` treats that as "cannot tell".
        None => std::process::id().to_string(),
    }
}

/// Whether the owner recorded in `text` is still that same live process.
///
/// "Cannot tell" always answers **alive**: stealing a lock from a running
/// runtime corrupts a session, while refusing to take over a leftover only
/// costs the person a retry.
fn owner_record_alive(text: &str) -> bool {
    let mut parts = text.split_whitespace();
    let Some(pid) = parts.next().and_then(|pid| pid.parse::<u32>().ok()) else {
        return true;
    };
    if !pid_alive(pid) {
        return false;
    }
    match parts.next().and_then(|started| started.parse::<u64>().ok()) {
        Some(recorded) if recorded != 0 => match pid_start_time(pid) {
            Some(actual) => actual == recorded,
            None => true,
        },
        _ => true,
    }
}

/// Remove a lock directory this process owns — and only one it owns.
///
/// `Drop` used to remove the directory unconditionally. After a takeover that
/// directory belongs to whoever took over, so the old owner would delete the new
/// owner's lock and two runtimes would hold the same artifact. An unreadable
/// owner file is treated as "not ours": a leftover lock is recovered by the
/// takeover path, a wrongly deleted one is not.
fn release_lock_dir(dir: &Path) {
    let Ok(recorded) = fs::read_to_string(dir.join("owner")) else {
        return;
    };
    if recorded.trim() != owner_record() {
        return;
    }
    let _ = fs::remove_dir_all(dir);
}

/// When `pid` started, in clock ticks since boot — `/proc/<pid>/stat` field 22.
///
/// Used only as an identity for pid-reuse detection, so any stable, comparable
/// value will do; the parsing stops at the last `)` because the command name in
/// field 2 may itself contain spaces and parentheses.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn pid_start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(')')?.1;
    // Field 3 is the first one after the command name, so field 22 is index 19.
    rest.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn pid_start_time(_pid: u32) -> Option<u64> {
    None
}

/// Whether the owner recorded in the lock directory is still running.
///
/// Unknown owner (missing or unparsable) counts as held: "I cannot tell" must
/// never be turned into "steal it".
fn lock_dir_owner_alive(dir: &Path) -> bool {
    let Ok(text) = fs::read_to_string(dir.join("owner")) else {
        return true;
    };
    owner_record_alive(&text)
}

#[cfg(target_os = "linux")]
fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// macOS has no `/proc`. `kill(pid, 0)` only probes for the process: `0` means it
/// exists, `EPERM` means it exists but belongs to someone else — both alive.
/// Anything else (`ESRCH`) means gone. Reading `/proc` here (the previous
/// behaviour) answered "gone" for every pid, which turned a *live* owner's lock
/// into a stealable one.
#[cfg(target_os = "macos")]
fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 delivers nothing; it is a pure existence probe.
    if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Android has a `/proc`, but an app may only read the processes of its own
/// uid — a *live* owner from another uid answers "gone" there, and reading it
/// would turn that owner's lock into a stealable one. The signal probe does
/// not have that blind spot: `0` means it exists, `EPERM` means it exists but
/// belongs to someone else (still alive), and only `ESRCH` means gone.
///
/// This matters on Android because the directory lock is the **only** lock
/// path there: shared storage is FUSE and answers `ENOSYS` to `flock`. With
/// the probe answering "alive" for everything, a session killed by the system
/// could never be taken over again — the lease directory would outlive every
/// restart.
#[cfg(target_os = "android")]
fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 delivers nothing; it is a pure existence probe.
    if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "macos", target_os = "android"))
))]
fn pid_alive(_pid: u32) -> bool {
    // No `/proc` and no cheap probe: treat the owner as alive. Stealing a lock from
    // a running runtime corrupts a session; refusing to take over one leftovers
    // only makes the user retry.
    true
}

#[cfg(not(unix))]
fn pid_alive(_pid: u32) -> bool {
    // Only reached on a filesystem without advisory locks; other platforms take
    // the `flock` path, which the kernel releases on its own.
    true
}

/// A held exclusive lock over one session artifact.
///
/// The `Flock` case is released by the caller's `File` going out of scope, so
/// the guard itself has nothing to do. `Dir` exists for filesystems that have no
/// advisory locks at all — Android's shared storage is FUSE and answers ENOSYS
/// to `flock`, which used to make every session write fail on the device.
pub(crate) enum SessionLock {
    Flock,
    Dir(PathBuf),
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        if let SessionLock::Dir(dir) = self {
            release_lock_dir(dir);
        }
    }
}

/// Take the artifact lock, waiting up to `timeout` for a holder to finish.
///
/// Falls back to an atomic directory when the filesystem refuses advisory locks
/// outright. A directory whose owner is gone is taken over, so a killed process
/// cannot wedge a session forever.
pub(crate) fn lock_session_file(
    file: &File,
    path: &Path,
    timeout: std::time::Duration,
) -> io::Result<SessionLock> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match fs2::FileExt::try_lock_exclusive(file) {
            Ok(()) => return Ok(SessionLock::Flock),
            Err(error) if lock_unsupported(&error) => return lock_session_dir(path, deadline),
            Err(error) if is_file_lock_contention(&error) => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err(error);
                }
                std::thread::sleep(
                    META_LOCK_RETRY_DELAY.min(deadline.saturating_duration_since(now)),
                );
            }
            Err(error) => return Err(error),
        }
    }
}

fn lock_session_dir(path: &Path, deadline: std::time::Instant) -> io::Result<SessionLock> {
    let mut dir = path.as_os_str().to_os_string();
    dir.push(".d");
    let dir = PathBuf::from(dir);
    loop {
        match fs::create_dir(&dir) {
            Ok(()) => {
                let _ = fs::write(dir.join("owner"), owner_record());
                return Ok(SessionLock::Dir(dir));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if take_over_stale_lock_dir(&dir) {
                    // Owner died without releasing: the artifact is free now.
                    continue;
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "session lock is held by another runtime",
                    ));
                }
                std::thread::sleep(
                    META_LOCK_RETRY_DELAY.min(deadline.saturating_duration_since(now)),
                );
            }
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn retry_transient_file_access<T>(
    mut operation: impl FnMut() -> SessionResult<T>,
) -> SessionResult<T> {
    for delay_ms in TRANSIENT_FILE_ACCESS_RETRY_DELAYS_MS {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            Err(error) => return Err(error),
        }
    }
    operation()
}

fn open_lock_file(path: &Path) -> SessionResult<File> {
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    set_private_create_mode(&mut options);
    no_follow(&mut options);
    let file = options.open(path).map_err(|e| io_at(path, e))?;
    ensure_opened_regular(path, &file)?;
    ensure_private_file_permissions(path, &file)?;
    Ok(file)
}

fn open_session_lock_file(id: &str, path: &Path) -> SessionResult<File> {
    open_lock_file(path).map_err(|error| match error {
        SessionStoreError::Io { source, .. } if is_file_lock_contention(&source) => {
            SessionStoreError::SessionInUse {
                id: id.to_string(),
                path: path.to_path_buf(),
            }
        }
        error => error,
    })
}

fn set_private_create_mode(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = options;
}

fn ensure_private_file_permissions(path: &Path, file: &File) -> SessionResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = file
            .metadata()
            .map_err(|error| io_at(path, error))?
            .permissions()
            .mode()
            & 0o777;
        if mode != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|error| io_at(path, error))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        let _ = file;
    }
    Ok(())
}

fn ensure_opened_regular(path: &Path, file: &File) -> SessionResult<()> {
    opened_regular_metadata(path, file).map(|_| ())
}

fn opened_regular_metadata(path: &Path, file: &File) -> SessionResult<fs::Metadata> {
    let metadata = file.metadata().map_err(|e| io_at(path, e))?;
    if metadata.file_type().is_file() {
        Ok(metadata)
    } else {
        Err(SessionStoreError::UnsafeFile {
            path: path.to_path_buf(),
            reason: "opened object is not a regular file",
        })
    }
}

fn no_follow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open the link/reparse point itself so the
        // post-open regular-file check can reject it instead of following it.
        options.custom_flags(0x0020_0000);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = options;
}

pub(super) fn read_regular_file_bounded(
    path: &Path,
    kind: &'static str,
    limit: usize,
) -> SessionResult<Vec<u8>> {
    let size = regular_file_len(path)?;
    ensure_size(kind, size, limit)?;
    let file = open_read_file(path)?;
    read_opened_file_bounded(&file, path, kind, size, limit)
}

fn read_opened_file_bounded(
    file: &File,
    path: &Path,
    kind: &'static str,
    size: usize,
    limit: usize,
) -> SessionResult<Vec<u8>> {
    let take_limit = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    let mut bytes = Vec::with_capacity(size.min(limit));
    file.take(take_limit)
        .read_to_end(&mut bytes)
        .map_err(|e| io_at(path, e))?;
    ensure_size(kind, bytes.len(), limit)?;
    Ok(bytes)
}

pub(crate) fn for_each_jsonl_line(
    path: &Path,
    visit: impl FnMut(&[u8]) -> SessionResult<()>,
) -> SessionResult<(usize, usize)> {
    for_each_jsonl_line_limited(path, MAX_JSONL_BYTES, false, visit)
}

pub(super) fn for_each_jsonl_line_limited(
    path: &Path,
    limit: usize,
    event_log: bool,
    mut visit: impl FnMut(&[u8]) -> SessionResult<()>,
) -> SessionResult<(usize, usize)> {
    let limit = limit.min(MAX_JSONL_BYTES);
    let kind = if event_log {
        "session scan"
    } else {
        "transcript"
    };
    let size = regular_file_len(path)?;
    ensure_size(kind, size, limit)?;
    let file = open_read_file(path)?;
    if event_log {
        retry_transient_file_access(|| lock_for_reading(&file).map_err(|e| io_at(path, e)))?;
    }
    let size =
        usize::try_from(file.metadata().map_err(|e| io_at(path, e))?.len()).unwrap_or(usize::MAX);
    ensure_size(kind, size, limit)?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut total = 0usize;
    let mut lines = 0usize;
    loop {
        line.clear();
        let read = reader
            .by_ref()
            .take((MAX_JSONL_LINE_BYTES as u64).saturating_add(1))
            .read_until(b'\n', &mut line)
            .map_err(|e| io_at(path, e))?;
        if read == 0 {
            break;
        }
        ensure_size("transcript line", line.len(), MAX_JSONL_LINE_BYTES)?;
        total = total
            .checked_add(line.len())
            .ok_or(SessionStoreError::TooLarge {
                kind: "transcript",
                limit: MAX_JSONL_BYTES,
                actual: usize::MAX,
            })?;
        ensure_size(kind, total, limit)?;
        lines += 1;
        if lines > MAX_JSONL_LINES {
            return Err(SessionStoreError::TooLarge {
                kind: "transcript lines",
                limit: MAX_JSONL_LINES,
                actual: lines,
            });
        }
        if line.last() == Some(&b'\n') {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
        } else if event_log {
            // The writer commits a fact with its newline. The fragment still
            // counts against the read budgets, but must not reach the parser.
            break;
        }
        visit(&line)?;
    }
    Ok((total, lines))
}

/// Which layer of `path` refused, and what to do about it — read off the file
/// system when the refusal is reported. `None` when there is nothing it can
/// honestly say.
///
/// The layer is the nearest one that exists: a directory that could not be
/// created was refused by its parent. The climb stops at a layer that exists
/// but cannot be looked at — that one is the refusal, and climbing past it
/// would name a layer that had nothing to do with it.
#[cfg(unix)]
fn denied_because(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let (at, meta) = path.ancestors().find_map(|at| match fs::metadata(at) {
        Ok(meta) => Some(Some((at, meta))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => Some(None),
    })??;
    // SAFETY: getters with no arguments and no failure mode.
    let (me, group) = unsafe { (libc::geteuid(), libc::getegid()) };
    let layer = Layer {
        at,
        dir: meta.is_dir(),
        owner: meta.uid(),
        mode: meta.mode(),
    };
    denied_text(&layer, me, group, dirs::home_dir().as_deref())
}

#[cfg(not(unix))]
fn denied_because(_path: &Path) -> Option<String> {
    None
}

/// What was read off the layer that refused.
#[cfg(any(unix, test))]
#[derive(Clone, Copy, Debug)]
struct Layer<'a> {
    at: &'a Path,
    dir: bool,
    owner: u32,
    mode: u32,
}

/// What [`denied_because`] says, as a pure function of what it read.
///
/// Two problems behind one errno that it can tell apart: a layer someone else
/// owns (the usual one — a run as root, then one as yourself, under the same
/// `HOME`) and your own layer with its write bit off. Anything else — your
/// own layer with the bits fine (an ACL, SELinux, an immutable flag), or a
/// refusal to root — it cannot see, and says nothing rather than guess.
///
/// `sudo chown -R` is offered only for a layer strictly inside `home`. The
/// nearest existing layer can be far above the data — `/root` itself, when the
/// data directory was never made — and that command on it would hand somebody
/// else's whole home away.
#[cfg(any(unix, test))]
fn denied_text(layer: &Layer<'_>, me: u32, group: u32, home: Option<&Path>) -> Option<String> {
    let at = layer.at.display();
    // Root is refused by none of the things this can see.
    if me == 0 {
        return None;
    }
    if layer.owner != me {
        let inside_home = home.is_some_and(|home| layer.at != home && layer.at.starts_with(home));
        return Some(if inside_home {
            t(Msg::CapBelongsUidUidRunsTakeBack {
                at: &at.to_string(),
                owner: &layer.owner.to_string(),
                me: &me.to_string(),
                group: &group.to_string(),
            })
            .into_owned()
        } else {
            t(Msg::CapBelongsUidNotUidRuns {
                at: &at.to_string(),
                owner: &layer.owner.to_string(),
                me: &me.to_string(),
            })
            .into_owned()
        });
    }
    if layer.mode & 0o200 != 0 {
        return None;
    }
    let bits = if layer.dir { "u+rwx" } else { "u+w" };
    Some(
        t(Msg::CapNotWritableModeFixChmod {
            at: &at.to_string(),
            mode: &format!("{:o}", layer.mode & 0o7777),
            bits: &bits.to_string(),
        })
        .into_owned(),
    )
}

pub(super) fn io_at(path: &Path, source: io::Error) -> SessionStoreError {
    if source.kind() == io::ErrorKind::NotFound {
        SessionStoreError::NotFound {
            path: path.to_path_buf(),
        }
    } else {
        SessionStoreError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// An atomic-write failure, tagged with whether the target was already replaced.
///
/// `mutated == true` means the `rename` completed — new (possibly not yet
/// dir-synced) bytes are in place, so the write owes a rollback. `mutated ==
/// false` means the target is UNTOUCHED (the failure happened before the rename,
/// e.g. no disk space to write the tmp), so the last committed bytes are intact
/// and no rollback is owed. This is what keeps a disk-full commit from
/// escalating into a false "persistence uncertain" fatal stop.
struct AtomicWriteFailure {
    error: SessionStoreError,
    mutated: bool,
}

/// Write `bytes` to `path` atomically: write a sibling `*.tmp` then `rename` over the
/// target, then sync the parent directory on Unix so the new directory entry survives
/// power loss. A crash mid-write never leaves a half-written (corrupt) session file.
/// The tmp's extension (`…tmp`) is ignored by [`SessionManager::list`]'s `*.meta`
/// filter, so a leftover tmp from a crash never appears as a session.
pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> SessionResult<()> {
    atomic_write_tracked(path, bytes).map_err(|failure| failure.error)
}

/// [`atomic_write`], additionally reporting via [`AtomicWriteFailure::mutated`]
/// whether a failure occurred AFTER the target was replaced (rename done) or
/// before (target untouched).
fn atomic_write_tracked(path: &Path, bytes: &[u8]) -> Result<(), AtomicWriteFailure> {
    let untouched = |error| AtomicWriteFailure {
        error,
        mutated: false,
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| untouched(io_at(parent, e)))?;
    reject_existing_non_regular(path).map_err(untouched)?;
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session");
    let tmp = path.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        sequence
    ));
    let mut renamed = false;
    let result = (|| {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        set_private_create_mode(&mut options);
        let mut file = options.open(&tmp).map_err(|e| io_at(&tmp, e))?;
        ensure_private_file_permissions(&tmp, &file)?;
        file.write_all(bytes).map_err(|e| io_at(&tmp, e))?;
        file.sync_all().map_err(|e| io_at(&tmp, e))?;
        fs::rename(&tmp, path).map_err(|e| io_at(path, e))?;
        // Past this point the target already holds the new bytes.
        renamed = true;
        #[cfg(unix)]
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|e| io_at(parent, e))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|error| AtomicWriteFailure {
        error,
        mutated: renamed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sessions_root_follows_the_dirs_the_host_handed_out() {
        // 桌面默认是 <user tree>/sessions；宿主钉了别处就完全照它来（Android 把会话
        // 放进共享工作目录，好让外部 daemon 与 App 读同一份历史）。这是**这一份**
        // 产品目录的性质，不是进程级全局：同进程里另一个 runtime 的目录不受影响。
        let user = Path::new("/data/user/0/com.atomcode.app/files/atomcode");
        let desktop = ProductDirs::new(user, ".atomcode");
        assert_eq!(
            SessionManager::sessions_root(&desktop),
            PathBuf::from("/data/user/0/com.atomcode.app/files/atomcode/sessions")
        );

        let android = ProductDirs::new(user, ".atomcode").with_sessions_root(Some(PathBuf::from(
            "/storage/emulated/0/AtomCode/.sessions",
        )));
        assert_eq!(
            SessionManager::sessions_root(&android),
            PathBuf::from("/storage/emulated/0/AtomCode/.sessions")
        );
        // The desktop dirs are untouched by the Android host's choice.
        assert_eq!(
            SessionManager::sessions_root(&desktop),
            PathBuf::from("/data/user/0/com.atomcode.app/files/atomcode/sessions")
        );
    }

    use super::super::presentation::{
        DisplayAnchor, PresentationEntry, PresentationFile, PresentationRole,
        MAX_PRESENTATION_BYTES, PRESENTATION_VERSION,
    };
    use crate::product_dirs::test_dirs;
    use atomcode_kernel::message::Message;
    use std::collections::BTreeSet;

    #[test]
    fn catalog_workspace_availability_is_live_and_does_not_reject_temp_directories() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("tmp-workspace");
        fs::create_dir(&workspace).unwrap();
        let manager =
            SessionManager::with_root(root.path().join("sessions").join("0123456789abcdef"));
        manager
            .write_meta(&SessionMeta::new("history", workspace.to_string_lossy(), 1))
            .unwrap();
        let entry = SessionManager::scan_catalog(&root.path().join("sessions"))
            .entries
            .pop()
            .unwrap();
        assert!(entry.working_directory_available());
        fs::remove_dir(&workspace).unwrap();
        assert!(!entry.working_directory_available());
        fs::write(&workspace, "a file replaced the directory").unwrap();
        assert!(!entry.working_directory_available());
        fs::remove_file(&workspace).unwrap();
        fs::create_dir(&workspace).unwrap();
        assert!(entry.working_directory_available());
    }

    fn snap(texts: &[&str]) -> SessionSnapshot {
        SessionSnapshot::new(texts.iter().map(|t| Message::user(*t)).collect())
    }

    fn meta_with_import(import_json: &str) -> String {
        format!(
            r#"{{"id":"s-1","name":"n","working_dir":"/tmp","owner":"native",
                 "created_at":1,"updated_at":1,"message_count":0,
                 "import_info":{import_json}}}"#
        )
    }

    #[test]
    fn unknown_import_kind_is_accepted() {
        // Older recovery tools wrote `snapshot_only`; rejecting the whole `.meta`
        // made the session vanish from the catalog instead of being listed.
        let json = meta_with_import(
            r#"{"legacy_schema":"v1","source_sha256":"","importer_version":1,"kind":"snapshot_only"}"#,
        );
        let meta: SessionMeta = serde_json::from_str(&json).expect("unknown kind must deserialize");
        let import = meta.import_info.expect("import_info present");
        assert_eq!(import.kind, ImportKind::Unknown);
        assert_eq!(import.source_sha256, "");
    }

    #[test]
    fn missing_source_sha256_is_accepted() {
        let json = meta_with_import(r#"{"legacy_schema":"v1","importer_version":1,"kind":"full"}"#);
        let meta: SessionMeta = serde_json::from_str(&json).expect("missing sha must deserialize");
        let import = meta.import_info.expect("import_info present");
        assert_eq!(import.kind, ImportKind::Full);
        assert_eq!(import.source_sha256, "");
    }

    #[test]
    fn empty_sha_is_valid_but_a_bad_non_empty_one_is_not() {
        let json = meta_with_import(
            r#"{"legacy_schema":"v1","source_sha256":"","importer_version":1,"kind":"metadata_only"}"#,
        );
        let meta: SessionMeta = serde_json::from_str(&json).unwrap();
        assert!(
            validate_meta(&meta).is_ok(),
            "empty sha means source unknown"
        );

        let json = meta_with_import(
            r#"{"legacy_schema":"v1","source_sha256":"not-a-digest","importer_version":1,"kind":"full"}"#,
        );
        let meta: SessionMeta = serde_json::from_str(&json).unwrap();
        assert!(
            validate_meta(&meta).is_err(),
            "a non-empty sha must still look like a digest"
        );
    }

    /// The whole way a person meets it: the session is listed, opens with its
    /// conversation, and is still there after the index is written again.
    #[test]
    fn sessions_written_by_old_recovery_tools_are_listed_and_resumed() {
        for (kind, digest) in [
            ("snapshot_only", None),
            ("snapshot_only", Some("ab".repeat(32))),
            ("full", None),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mgr = SessionManager::with_root(root.path().join("0123456789abcdef"));
            let lease = mgr.acquire_lease("s1").unwrap();
            let mut meta = SessionMeta::new("s1", "/p", 1);
            meta.owner = StorageOwner::Native;
            meta.message_count = 1;
            meta.import_info = Some(ImportInfo {
                legacy_schema: "core-session-json".into(),
                source_sha256: "ab".repeat(32),
                importer_version: 1,
                kind: ImportKind::Full,
            });
            let snapshot = snap(&["kept"]);
            mgr.commit_native_import(
                &lease,
                Some(&snapshot),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();

            let path = mgr.meta_path("s1").unwrap();
            let mut raw: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let import = raw["import_info"].as_object_mut().unwrap();
            import.insert("kind".into(), kind.into());
            match digest {
                Some(digest) => import.insert("source_sha256".into(), digest.into()),
                None => import.remove("source_sha256"),
            };
            std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();

            let listed = || {
                let scan = scan_catalog_root(root.path());
                assert!(scan.diagnostics.is_empty(), "{:?}", scan.diagnostics);
                scan.entries.len()
            };
            assert_eq!(listed(), 1, "{kind}");
            let (resumed, _) = mgr.load_native_session_for_resume(&lease).unwrap();
            assert_eq!(resumed.snapshot, snapshot, "{kind}");
            mgr.write_meta(&mgr.read_meta("s1").unwrap()).unwrap();
            assert_eq!(listed(), 1, "{kind} after a rewrite");
        }
    }

    fn native_artifact_bytes(mgr: &SessionManager, id: &str) -> [Vec<u8>; 3] {
        [
            std::fs::read(mgr.snapshot_path(id).unwrap()).unwrap(),
            std::fs::read(mgr.presentation_path(id).unwrap()).unwrap(),
            std::fs::read(mgr.meta_path(id).unwrap()).unwrap(),
        ]
    }

    #[test]
    fn fallback_name_uses_text_after_image_marker_in_first_user_message() {
        let mut meta = SessionMeta::new("image-session", "/project", 1);

        meta.auto_name_from_messages(&[Message::user("[Image #1]识别图片内容")]);

        assert_eq!(meta.name, "识别图片内容");
    }

    #[test]
    fn fallback_name_skips_injected_system_reminder() {
        let mut meta = SessionMeta::new("reminder-session", "/project", 1);

        meta.auto_name_from_messages(&[
            Message::user(crate::reminder::system_reminder(
                "我就在任务1上！继续任务2！",
            )),
            Message::user("修复登录错误"),
        ]);

        assert_eq!(meta.name, "修复登录错误");
    }

    #[test]
    fn fallback_name_preserves_real_bracketed_first_user_message() {
        let mut meta = SessionMeta::new("bracket-session", "/project", 1);

        meta.auto_name_from_messages(&[
            Message::user("[workspace] 修复登录"),
            Message::user("好的"),
        ]);

        assert_eq!(meta.name, "[workspace] 修复登录");
    }

    #[test]
    fn fallback_name_does_not_replace_meaningful_session_prefixed_name() {
        let mut meta = SessionMeta::new("id", "/project", 1);
        meta.name = "session-notes".into();

        meta.auto_name_from_messages(&[Message::user("不应覆盖")]);

        assert_eq!(meta.name, "session-notes");
    }

    /// project_hash must match production's `hash_path` BYTE-FOR-BYTE: hash the
    /// normalized path as a `PathBuf` via the std `DefaultHasher`, `{:016x}`. This is
    /// the regression guard that keeps the new stack on production's session bucket
    /// (a `&str` hash, or a different formatter, would orphan every legacy session).
    #[test]
    fn project_hash_matches_production_hash_path_scheme() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let p = Path::new("/Users/theo/Documents/workspace/atomcode");
        // The production normalization, spelled out here rather than called: the claim is
        // that the *scheme* does not drift, so it must not borrow the code under test.
        // Windows folds case, and both hosts fold separators to `/`.
        let mut normalized = p.to_string_lossy().replace('\\', "/");
        if normalized.len() > 1 && normalized.ends_with('/') {
            normalized.pop();
        }
        #[cfg(windows)]
        let normalized = normalized.to_lowercase();
        let mut expected = DefaultHasher::new();
        PathBuf::from(normalized).hash(&mut expected);
        assert_eq!(
            SessionManager::project_hash(p, &test_dirs()),
            format!("{:016x}", expected.finish())
        );
    }

    /// 写不进会话目录时,报错说出是哪一层、归谁、怎么改回来。
    ///
    /// 现场(2026-10-09,AidLux 上的 Debian 13):uid 1000 的用户 `HOME=/root`,
    /// `sessions/` 早先被 root 建过。报错只有三遍 `Permission denied`,人不知道
    /// 是哪个目录、归谁,也就无从下手。
    #[test]
    fn a_directory_owned_by_someone_else_says_whose_it_is_and_how_to_take_it_back() {
        let home = Path::new("/root");
        let layer = Layer {
            at: Path::new("/root/.x/sessions"),
            dir: true,
            owner: 0,
            mode: 0o755,
        };
        let said = denied_text(&layer, 1000, 60000, Some(home)).unwrap();
        assert!(
            said.contains("uid 0") && said.contains("uid 1000"),
            "{said}"
        );
        assert!(
            said.contains("sudo chown -R 1000:60000 /root/.x/sessions"),
            "{said}"
        );
    }

    /// 拒绝的那一层是主目录本身或在主目录之外(数据目录还没建出来,最近的一层
    /// 就是 `/root`):只说归谁,不给命令——`chown -R /root` 会把别人的整个主目录
    /// 交出去(评审指出)。
    #[test]
    fn no_command_is_offered_for_a_directory_that_is_not_inside_the_home() {
        let home = Path::new("/root");
        for at in ["/root", "/", "/data/elsewhere"] {
            let layer = Layer {
                at: Path::new(at),
                dir: true,
                owner: 0,
                mode: 0o700,
            };
            let said = denied_text(&layer, 1000, 60000, Some(home)).unwrap();
            assert!(said.contains("uid 0"), "{said}");
            assert!(!said.contains("chown"), "{at}: {said}");
        }
    }

    /// 自己的东西:只有权限位真缺了写才这么说,目录给 `u+rwx`、文件给 `u+w`
    /// (不把数据文件变成可执行)。权限位是好的就说不出原因(ACL、SELinux、
    /// 不可变属性),那就什么也不补;root 被拒也一样。
    #[test]
    fn ones_own_layer_is_called_unwritable_only_when_its_mode_says_so() {
        let home = Path::new("/home/u");
        let dir = Layer {
            at: Path::new("/home/u/.x/sessions"),
            dir: true,
            owner: 1000,
            mode: 0o40500,
        };
        let said = denied_text(&dir, 1000, 1000, Some(home)).unwrap();
        assert!(said.contains("chmod u+rwx /home/u/.x/sessions"), "{said}");
        assert!(said.contains("mode 500"), "{said}");

        let file = Layer {
            at: Path::new("/home/u/.x/sessions/a.events"),
            dir: false,
            owner: 1000,
            mode: 0o100444,
        };
        let said = denied_text(&file, 1000, 1000, Some(home)).unwrap();
        assert!(said.contains("chmod u+w "), "{said}");

        let fine = Layer {
            mode: 0o40700,
            ..dir
        };
        assert_eq!(denied_text(&fine, 1000, 1000, Some(home)), None);
        let as_root = Layer { owner: 1000, ..dir };
        assert_eq!(denied_text(&as_root, 0, 0, Some(home)), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_that_refuses_a_write_is_named_in_the_error() {
        use std::os::unix::fs::PermissionsExt;
        // Root writes through any mode, so there is nothing to refuse.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        std::fs::set_permissions(&sessions, fs::Permissions::from_mode(0o500)).unwrap();
        let bucket = sessions.join("47acaa0a9d16febb");
        let error = fs::create_dir_all(&bucket).unwrap_err();
        let said = io_at(&bucket, error).to_string();
        std::fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            said.contains(&format!("{} is not writable", sessions.display())),
            "names the layer that refused, not only the path asked for: {said}"
        );
    }

    #[test]
    fn project_hash_is_stable_and_normalizes_trailing_slash() {
        let a = SessionManager::project_hash(Path::new("/work/proj"), &test_dirs());
        let b = SessionManager::project_hash(Path::new("/work/proj/"), &test_dirs());
        assert_eq!(a, b, "a trailing slash must not change the bucket");
        assert_eq!(a.len(), 16, "16 hex chars");
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn legacy_root_migration_copies_regular_bucket_files_without_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let target = dir.path().join("target");
        let bucket = "0123456789abcdef";
        std::fs::create_dir_all(legacy.join(bucket)).unwrap();
        std::fs::write(legacy.join(bucket).join("session.json"), b"legacy").unwrap();

        assert_eq!(migrate_sessions_from(&legacy, &target).unwrap(), 1);
        assert_eq!(
            std::fs::read(target.join(bucket).join("session.json")).unwrap(),
            b"legacy"
        );

        std::fs::write(legacy.join(bucket).join("session.json"), b"changed").unwrap();
        assert_eq!(migrate_sessions_from(&legacy, &target).unwrap(), 0);
        assert_eq!(
            std::fs::read(target.join(bucket).join("session.json")).unwrap(),
            b"legacy",
            "an initialized canonical root must never be overwritten"
        );
    }

    #[test]
    fn legacy_root_migration_rejects_untrusted_bucket_names() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let target = dir.path().join("target");
        std::fs::create_dir_all(legacy.join("not-a-bucket")).unwrap();
        std::fs::write(legacy.join("not-a-bucket").join("session.json"), b"legacy").unwrap();

        assert!(matches!(
            migrate_sessions_from(&legacy, &target),
            Err(SessionStoreError::UnsafeFile { .. })
        ));
        assert!(!target.join("not-a-bucket").exists());
    }

    #[test]
    fn snapshot_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let s = snap(&["hello", "world"]);
        mgr.save_snapshot("s1", &s).unwrap();
        let loaded = mgr.load_snapshot("s1").unwrap();
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.messages[0].text, "hello");
    }

    #[test]
    fn transcript_timestamps_load_without_message_bodies_and_missing_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        assert!(mgr
            .load_transcript_timestamps("missing")
            .unwrap()
            .is_empty());

        let line = serde_json::json!({
            "v": 1,
            "started_at": 1_700_000_000_000_i64,
            "ts": 1_700_000_000_123_i64,
            "iso": "2023-11-14T22:13:20.123Z",
            "session_id": "s1",
            "turn_id": 7,
            "undone": false,
            "user": "question",
            "assistant": "answer",
            "tools": [],
            "usage": { "prompt": 1, "completion": 2, "cached": 0 }
        });
        let mut bytes = serde_json::to_vec(&line).unwrap();
        bytes.push(b'\n');
        std::fs::write(mgr.jsonl_path("s1").unwrap(), &bytes).unwrap();

        let legacy_line = serde_json::json!({
            "v": 1,
            "ts": 1_700_000_001_123_i64,
            "iso": "2023-11-14T22:13:21.123Z",
            "session_id": "s1",
            "turn_id": 8,
            "undone": false,
            "user": "legacy question",
            "assistant": "legacy answer",
            "tools": [],
            "usage": { "prompt": 1, "completion": 2, "cached": 0 }
        });
        let mut legacy_bytes = serde_json::to_vec(&legacy_line).unwrap();
        legacy_bytes.push(b'\n');
        let mut transcript = std::fs::read(mgr.jsonl_path("s1").unwrap()).unwrap();
        transcript.extend_from_slice(&legacy_bytes);
        std::fs::write(mgr.jsonl_path("s1").unwrap(), transcript).unwrap();

        let timestamps = mgr.load_transcript_timestamps("s1").unwrap();
        assert_eq!(timestamps.len(), 2);
        assert_eq!(timestamps[&7].started_at, Some(1_700_000_000_000));
        assert_eq!(timestamps[&7].completed_at, Some(1_700_000_000_123));
        assert_eq!(timestamps[&8].started_at, None);
        assert_eq!(timestamps[&8].completed_at, Some(1_700_000_001_123));
    }

    #[test]
    fn transcript_records_load_full_bodies_and_missing_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        // Missing transcript → empty, not an error.
        assert!(mgr.load_transcript_records("missing").unwrap().is_empty());

        let mut lines: Vec<String> = Vec::new();
        for turn in 1..=3u64 {
            let line = serde_json::json!({
                "v": 1,
                "ts": 1_700_000_000_000_i64 + turn as i64,
                "iso": "2023-11-14T22:13:20.000Z",
                "session_id": "s1",
                "turn_id": turn,
                "undone": false,
                "user": format!("question {turn}"),
                "assistant": format!("answer {turn}"),
                "tools": [],
                "usage": { "prompt": 1, "completion": 2, "cached": 0 }
            });
            lines.push(serde_json::to_string(&line).unwrap());
        }
        // Written straight to the file rather than through a writer: the one
        // that used to be here went with `TranscriptHook` (513e7567, the move
        // to the event log), and this test kept calling it — so the whole
        // crate's tests stopped compiling, quietly, for as long as nobody ran
        // them. What is still live is the *reader*, which the daemon's
        // transcript endpoint serves (`atomcode-daemon/src/lib.rs:2303`), and
        // the reader is what this is about.
        std::fs::write(mgr.jsonl_path("s1").unwrap(), lines.join("\n") + "\n").unwrap();

        // The FULL trajectory comes back — every turn with its raw bodies, including
        // the early turns a snapshot compaction would have dropped. This is the read
        // the daemon transcript endpoint serves to the UI.
        let records = mgr.load_transcript_records("s1").unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].turn_id, 1);
        assert_eq!(records[0].user, "question 1");
        assert_eq!(records[0].assistant, "answer 1");
        assert_eq!(records[2].user, "question 3");

        mgr.write_meta(&SessionMeta::new("s1", "/work", 1)).unwrap();
        assert_eq!(
            mgr.first_prompt_preview("s1").unwrap().as_deref(),
            Some("question 1")
        );
    }

    fn presentation_entry(anchor: DisplayAnchor, text: &str) -> PresentationEntry {
        PresentationEntry {
            anchor,
            role: PresentationRole::Assistant,
            text: text.into(),
        }
    }

    #[test]
    fn presentation_round_trips_without_changing_runtime_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let snapshot = snap(&["provider context"]);
        mgr.save_snapshot("s1", &snapshot).unwrap();
        let snapshot_bytes = std::fs::read(mgr.snapshot_path("s1").unwrap()).unwrap();
        let presentation = PresentationFile {
            v: PRESENTATION_VERSION,
            entries: vec![presentation_entry(
                DisplayAnchor::AfterTurn { turn_id: 1 },
                "display only",
            )],
        };

        mgr.write_presentation("s1", &presentation).unwrap();

        assert_eq!(mgr.read_presentation("s1").unwrap(), presentation);
        assert_eq!(mgr.load_snapshot("s1").unwrap(), snapshot);
        assert_eq!(
            std::fs::read(mgr.snapshot_path("s1").unwrap()).unwrap(),
            snapshot_bytes,
            "presentation writes must not mutate provider/runtime context"
        );
        assert!(mgr.presentation_path("s1").unwrap().ends_with("s1.ui.json"));
    }

    #[test]
    fn presentation_append_and_prune_use_stable_turn_ids() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        mgr.append_presentation("s1", presentation_entry(DisplayAnchor::AtStart, "start"))
            .unwrap();
        mgr.append_presentation(
            "s1",
            presentation_entry(DisplayAnchor::AfterTurn { turn_id: 1 }, "gone"),
        )
        .unwrap();
        mgr.append_presentation(
            "s1",
            presentation_entry(DisplayAnchor::AfterTurn { turn_id: 2 }, "keep"),
        )
        .unwrap();

        assert_eq!(
            mgr.prune_presentation("s1", &BTreeSet::from([2])).unwrap(),
            1
        );
        let file = mgr.read_presentation("s1").unwrap();
        assert_eq!(file.entries.len(), 2);
        assert_eq!(file.entries[0].anchor, DisplayAnchor::AtStart);
        assert_eq!(
            file.entries[1].anchor,
            DisplayAnchor::AfterTurn { turn_id: 2 }
        );
    }

    #[test]
    fn presentation_reader_rejects_future_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let future = serde_json::json!({ "v": PRESENTATION_VERSION + 1, "entries": [] });
        std::fs::write(
            dir.path().join("future.ui.json"),
            serde_json::to_vec(&future).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            mgr.read_presentation("future"),
            Err(SessionStoreError::FutureSchema {
                kind: "presentation",
                ..
            })
        ));

        let file = std::fs::File::create(dir.path().join("large.ui.json")).unwrap();
        file.set_len((MAX_PRESENTATION_BYTES + 1) as u64).unwrap();
        assert!(matches!(
            mgr.read_presentation("large"),
            Err(SessionStoreError::TooLarge {
                kind: "presentation",
                limit: MAX_PRESENTATION_BYTES,
                ..
            })
        ));
    }

    #[test]
    fn turn_stat_pruning_uses_turn_id_and_preserves_unconverted_legacy_stats() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        let stat = |turn_id, after_message| TurnStat {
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
        meta.turn_stats = vec![stat(0, 1), stat(1, 2), stat(2, 3)];
        mgr.write_meta(&meta).unwrap();

        assert_eq!(mgr.prune_turn_stats("s1", &BTreeSet::from([2])).unwrap(), 1);
        let ids: Vec<_> = mgr
            .read_meta("s1")
            .unwrap()
            .turn_stats
            .into_iter()
            .map(|stat| stat.turn_id)
            .collect();
        assert_eq!(ids, vec![0, 2]);
    }

    #[test]
    fn rejects_invalid_session_ids_before_file_access() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let snapshot = snap(&["x"]);

        for id in ["", ".", "..", "../escape", "a/b", r"a\b", "/absolute"] {
            assert!(
                matches!(
                    mgr.save_snapshot(id, &snapshot),
                    Err(SessionStoreError::InvalidId { .. })
                ),
                "unsafe session id must be rejected: {id:?}"
            );
        }
        assert!(
            mgr.save_snapshot("legacy-session_01", &snapshot).is_ok(),
            "safe historical non-UUID ids remain supported"
        );
    }

    #[test]
    fn rejects_future_snapshot_schema_in_the_store_reader() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut snapshot = snap(&["future"]);
        snapshot.version = atomcode_kernel::message::SNAPSHOT_VERSION + 1;
        std::fs::write(
            dir.path().join("future.snapshot"),
            serde_json::to_vec(&snapshot).unwrap(),
        )
        .unwrap();

        assert!(matches!(
            mgr.load_snapshot("future"),
            Err(SessionStoreError::FutureSchema {
                kind: "snapshot",
                ..
            })
        ));
    }

    #[test]
    fn size_guard_accepts_boundary_and_rejects_boundary_plus_one() {
        assert!(ensure_size("fixture", 8, 8).is_ok());
        assert!(matches!(
            ensure_size("fixture", 9, 8),
            Err(SessionStoreError::TooLarge {
                kind: "fixture",
                limit: 8,
                actual: 9
            })
        ));
    }

    #[test]
    fn too_large_display_says_what_over_by_how_much() {
        assert_eq!(
            SessionStoreError::TooLarge {
                kind: "reference projection",
                limit: 8_388_608,
                actual: 8_388_630,
            }
            .to_string(),
            "reference projection over budget: limit 8388608, got 8388630 (over by 22)"
        );
        // Plural kinds must not read as a singular subject–verb pair.
        assert_eq!(
            SessionStoreError::TooLarge {
                kind: "session events",
                limit: 8_388_608,
                actual: 8_388_630,
            }
            .to_string(),
            "session events over budget: limit 8388608, got 8388630 (over by 22)"
        );
        // The overflow sentinels report actual == limit: "over by 0" would
        // contradict "over budget".
        assert_eq!(
            SessionStoreError::TooLarge {
                kind: "session file",
                limit: usize::MAX,
                actual: usize::MAX,
            }
            .to_string(),
            format!(
                "session file size exceeds the addressable range: got {}",
                usize::MAX
            )
        );
    }

    #[test]
    fn rejects_oversized_snapshot_before_deserialization() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let path = dir.path().join("large.snapshot");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len((MAX_SNAPSHOT_BYTES + 1) as u64).unwrap();

        assert!(matches!(
            mgr.load_snapshot("large"),
            Err(SessionStoreError::TooLarge {
                kind: "snapshot",
                limit: MAX_SNAPSHOT_BYTES,
                actual
            }) if actual == MAX_SNAPSHOT_BYTES + 1
        ));
    }

    #[test]
    fn transient_file_access_is_retried_before_transcript_write() {
        let path = Path::new("transient.jsonl");
        let mut attempts = 0;

        let result = retry_transient_file_access(|| {
            attempts += 1;
            if attempts == 1 {
                Err(io_at(
                    path,
                    io::Error::new(io::ErrorKind::PermissionDenied, "temporarily busy"),
                ))
            } else {
                Ok("opened")
            }
        });

        assert_eq!(result.unwrap(), "opened");
        assert_eq!(attempts, 2);
    }

    #[test]
    fn permanent_file_access_error_is_not_retried() {
        let path = Path::new("broken.jsonl");
        let mut attempts = 0;

        let result = retry_transient_file_access(|| {
            attempts += 1;
            Err::<(), _>(io_at(
                path,
                io::Error::new(io::ErrorKind::InvalidData, "broken"),
            ))
        });

        assert!(matches!(result, Err(SessionStoreError::Io { .. })));
        assert_eq!(attempts, 1);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_snapshot_reads() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let target = dir.path().join("target.json");
        std::fs::write(&target, serde_json::to_vec(&snap(&["secret"])).unwrap()).unwrap();
        symlink(&target, dir.path().join("linked.snapshot")).unwrap();

        assert!(matches!(
            mgr.load_snapshot("linked"),
            Err(SessionStoreError::UnsafeFile { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_does_not_follow_predictable_tmp_symlink() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"keep-me").unwrap();
        symlink(&victim, dir.path().join("s1.snapshot.tmp")).unwrap();

        mgr.save_snapshot("s1", &snap(&["x"])).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep-me");
    }

    #[test]
    fn meta_round_trips_and_list_is_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        mgr.write_meta(&SessionMeta::new("old", "/p", 1_000))
            .unwrap();
        mgr.write_meta(&SessionMeta::new("new", "/p", 2_000))
            .unwrap();

        let read = mgr.read_meta("old").unwrap();
        assert_eq!(read.id, "old");
        assert_eq!(read.created_at, 1_000);

        let list = mgr.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "new", "newest updated_at first");
        assert_eq!(mgr.latest().unwrap().id, "new");
    }

    #[test]
    fn legacy_meta_rewrites_with_s1a_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let legacy = serde_json::json!({
            "v": 1,
            "id": "legacy",
            "name": "Legacy",
            "user_renamed": false,
            "working_dir": "/p",
            "created_at": 1,
            "updated_at": 2,
            "turn_count": 1,
            "message_count": 2,
            "turn_stats": [{
                "after_message": 2,
                "tool_call_count": 1,
                "duration_ms": 10,
                "total_tokens": 7,
                "errored": false
            }]
        });
        std::fs::write(
            mgr.meta_path("legacy").unwrap(),
            serde_json::to_vec_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let meta = mgr.read_meta("legacy").unwrap();
        mgr.write_meta(&meta).unwrap();
        let rewritten: serde_json::Value =
            serde_json::from_slice(&std::fs::read(mgr.meta_path("legacy").unwrap()).unwrap())
                .unwrap();

        assert_eq!(rewritten["ai_named"], false);
        assert_eq!(rewritten["turn_stats"][0]["round_count"], 0);
        assert_eq!(rewritten["turn_stats"][0]["position_valid"], true);
        assert_eq!(rewritten["turn_stats"][0]["used_tokens"], 0);
        assert_eq!(rewritten["turn_stats"][0]["ctx_window"], 0);
        assert_eq!(meta.turn_stats[0].turn_id, 0);
        assert_eq!(rewritten["turn_stats"][0]["turn_id"], 0);
        assert_eq!(meta.owner, StorageOwner::Unconfirmed);
        assert!(meta.import_info.is_none());
        assert!(meta.fork_info.is_none());
        assert_eq!(rewritten["owner"], "unconfirmed");
        assert!(rewritten["import_info"].is_null());
        assert!(rewritten["fork_info"].is_null());
    }

    #[test]
    fn import_metadata_round_trips_separately_from_owner() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("legacy", "/p", 1);
        meta.owner = StorageOwner::Native;
        meta.import_info = Some(ImportInfo {
            legacy_schema: "core-session-json".into(),
            source_sha256: "ab".repeat(32),
            importer_version: 1,
            kind: ImportKind::Full,
        });

        mgr.write_meta(&meta).unwrap();
        assert_eq!(mgr.read_meta("legacy").unwrap(), meta);
    }

    #[test]
    fn native_import_commit_validates_all_payloads_and_commits_meta_last() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let snapshot = snap(&["kept"]);
        let presentation = PresentationFile::default();
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        meta.import_info = Some(ImportInfo {
            legacy_schema: "core-session-json".into(),
            source_sha256: "ab".repeat(32),
            importer_version: 1,
            kind: ImportKind::Full,
        });
        let stale = dir.path().join(".s1.snapshot.999.1.tmp");
        std::fs::write(&stale, b"stale").unwrap();

        mgr.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta)
            .unwrap();

        assert_eq!(mgr.load_snapshot("s1").unwrap(), snapshot);
        assert_eq!(mgr.read_presentation("s1").unwrap(), presentation);
        assert_eq!(mgr.read_meta("s1").unwrap(), meta);
        assert!(!stale.exists());
    }

    #[test]
    fn missing_presentation_repair_is_explicit_and_reloads_a_strict_aggregate() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let snapshot = snap(&["kept"]);
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&snapshot),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();

        std::fs::remove_file(mgr.presentation_path("s1").unwrap()).unwrap();
        assert!(matches!(
            mgr.repair_missing_presentation(&lease, false).unwrap(),
            NativeSessionRepairOutcome::RepairableMissingPresentation { .. }
        ));
        assert!(!mgr.presentation_path("s1").unwrap().exists());

        let repaired = mgr.repair_missing_presentation(&lease, true).unwrap();
        assert!(matches!(repaired, NativeSessionRepairOutcome::Repaired(_)));
        assert_eq!(mgr.load_native_session("s1").unwrap().snapshot, snapshot);
        assert_eq!(
            mgr.read_presentation("s1").unwrap(),
            PresentationFile::default()
        );
        assert!(matches!(
            mgr.repair_missing_presentation(&lease, true).unwrap(),
            NativeSessionRepairOutcome::Healthy(_)
        ));
    }

    #[test]
    fn missing_presentation_repair_never_overwrites_corrupt_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let snapshot = snap(&["kept"]);
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&snapshot),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        let path = mgr.presentation_path("s1").unwrap();
        std::fs::write(&path, b"corrupt presentation").unwrap();

        assert!(matches!(
            mgr.repair_missing_presentation(&lease, true),
            Err(SessionStoreError::Corrupt {
                kind: "presentation",
                ..
            })
        ));
        assert_eq!(std::fs::read(path).unwrap(), b"corrupt presentation");
    }

    #[test]
    fn loaded_native_session_requires_native_owner_and_complete_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let snapshot = snap(&["kept"]);
        let presentation = PresentationFile::default();
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;

        mgr.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta)
            .unwrap();
        let loaded = mgr.load_native_session("s1").unwrap();
        assert_eq!(loaded.meta, meta);
        assert_eq!(loaded.snapshot, snapshot);
        assert_eq!(loaded.presentation, presentation);

        std::fs::remove_file(mgr.presentation_path("s1").unwrap()).unwrap();
        assert!(matches!(
            mgr.load_native_session("s1"),
            Err(SessionStoreError::NotFound { .. })
        ));

        let mut unconfirmed = SessionMeta::new("pending", "/p", 1);
        unconfirmed.owner = StorageOwner::Unconfirmed;
        mgr.write_meta(&unconfirmed).unwrap();
        assert!(matches!(
            mgr.load_native_session("pending"),
            Err(SessionStoreError::OwnershipConflict {
                owner: StorageOwner::Unconfirmed,
                ..
            })
        ));
    }

    #[test]
    fn fork_native_session_clones_committed_aggregate_while_source_is_leased() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let source_lease = mgr.acquire_lease("source").unwrap();
        let snapshot = snap(&["first", "second"]);
        let presentation = PresentationFile {
            v: PRESENTATION_VERSION,
            entries: vec![presentation_entry(DisplayAnchor::AtStart, "first")],
        };
        let mut source_meta = SessionMeta::new("source", "/project", 10);
        source_meta.owner = StorageOwner::Native;
        source_meta.name = "working session".into();
        source_meta.user_renamed = true;
        source_meta.turn_count = 2;
        source_meta.message_count = 2;
        source_meta.import_info = Some(ImportInfo {
            legacy_schema: "legacy".into(),
            source_sha256: "ab".repeat(32),
            importer_version: 1,
            kind: ImportKind::Full,
        });
        mgr.commit_native_import(
            &source_lease,
            Some(&snapshot),
            Some(&presentation),
            &source_meta,
        )
        .unwrap();
        #[cfg(feature = "tools")]
        let todo_through = TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        };
        #[cfg(feature = "tools")]
        mgr.write_todo_sidecar(
            "source",
            &[TodoSidecarItem {
                content: "a".into(),
                status: "in_progress".into(),
            }],
            2,
            Some(todo_through),
        )
        .unwrap();

        let (forked, fork_lease) = mgr
            .fork_native_session("source", "destination", 20)
            .unwrap();

        assert_eq!(fork_lease.id(), "destination");
        assert_eq!(forked.snapshot, snapshot);
        assert_eq!(forked.presentation, presentation);
        assert_eq!(forked.meta.id, "destination");
        assert_eq!(forked.meta.name, "working session");
        assert_eq!(forked.meta.working_dir, "/project");
        assert_eq!(forked.meta.created_at, 20);
        assert_eq!(forked.meta.updated_at, 20);
        assert_eq!(forked.meta.turn_count, 2);
        assert_eq!(forked.meta.message_count, 2);
        assert_eq!(forked.meta.import_info, None);
        assert_eq!(
            forked.meta.fork_info,
            Some(ForkInfo {
                root_id: "source".into(),
                parent_id: "source".into(),
                forked_at_ms: 20,
                base_message_count: 2,
                base_turn_count: 2,
            })
        );
        #[cfg(feature = "tools")]
        {
            let sidecar = mgr
                .read_todo_sidecar("destination")
                .unwrap()
                .expect("the fork carries the plan");
            assert_eq!(sidecar.todos.len(), 1);
            assert_eq!(sidecar.todos[0].content, "a");
            assert_eq!(sidecar.todos[0].status, "in_progress");
            assert_eq!(sidecar.through, Some(todo_through));
        }
        assert_eq!(mgr.load_native_session("source").unwrap().meta, source_meta);
        assert!(matches!(
            mgr.acquire_lease("source"),
            Err(SessionStoreError::SessionInUse { .. })
        ));
        assert!(matches!(
            mgr.acquire_lease("destination"),
            Err(SessionStoreError::SessionInUse { .. })
        ));
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_fork_bounds_the_sidecar_by_the_highest_turn_id_not_the_turn_count() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("source").unwrap();
        let mut snapshot = snap(&["first"]);
        // Turn ids are minted even by a turn that leaves no statistic behind: the
        // finished count is 1 while the id high-water mark is 5.
        snapshot.turn_counter = 5;
        let mut meta = SessionMeta::new("source", "/project", 10);
        meta.owner = StorageOwner::Native;
        meta.turn_count = 1;
        meta.message_count = 1;
        mgr.commit_native_import(
            &lease,
            Some(&snapshot),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        let through = TodoCallPosition {
            turn: 3,
            round: 1,
            index: 0,
        };
        mgr.write_todo_sidecar(
            "source",
            &[TodoSidecarItem {
                content: "a".into(),
                status: "in_progress".into(),
            }],
            1,
            Some(through),
        )
        .unwrap();

        let _ = mgr
            .fork_native_session("source", "destination", 20)
            .unwrap();

        let sidecar = mgr
            .read_todo_sidecar("destination")
            .unwrap()
            .expect("the fork carries the plan");
        assert_eq!(
            sidecar.through,
            Some(through),
            "a through inside the fork's turn ids is kept, not clamped by the count"
        );
    }

    #[test]
    fn a_shrunk_projection_keeps_the_older_baseline_over_the_stale_list() {
        let item = |status: &str| TodoSidecarItem {
            content: "task".into(),
            status: status.into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(dir.path());
        // A normal next write keeps the previous list as the recoverable state.
        manager
            .write_todo_sidecar("s", &[item("pending")], 4, None)
            .unwrap();
        manager
            .write_todo_sidecar("s", &[item("completed")], 6, None)
            .unwrap();
        let sidecar = manager.read_todo_sidecar("s").unwrap().unwrap();
        assert_eq!(
            sidecar
                .baseline
                .as_ref()
                .map(|b| b.todos[0].status.as_str()),
            Some("pending"),
            "the state before this write is recoverable"
        );

        // The projection shrank since the last write (as a compaction or an
        // undo would shrink it). The older baseline is still the furthest
        // recoverable point; the stale completed list does not displace it.
        // The new list is deliberately distinct from the older baseline, so a
        // baseline taken from this write cannot pass.
        manager
            .write_todo_sidecar("s", &[item("in_progress")], 4, None)
            .unwrap();
        let sidecar = manager.read_todo_sidecar("s").unwrap().unwrap();
        assert_eq!(sidecar.todos[0].status, "in_progress");
        assert_eq!(
            sidecar
                .baseline
                .as_ref()
                .map(|b| b.todos[0].status.as_str()),
            Some("pending"),
            "the stale completed list is not kept, the older baseline is"
        );
    }

    #[test]
    fn a_shrunk_conversation_without_a_baseline_keeps_the_state_before_the_write() {
        let item = |status: &str| TodoSidecarItem {
            content: "task".into(),
            status: status.into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(dir.path());
        // The first write has no older baseline. A compaction then shrinks the
        // projection before the next write; that shrink is not evidence the
        // list was taken back, so the state before the write is still the only
        // state an undo can fall back to and must be kept.
        manager
            .write_todo_sidecar("s", &[item("pending")], 8, None)
            .unwrap();
        manager
            .write_todo_sidecar("s", &[item("completed")], 3, None)
            .unwrap();
        let sidecar = manager.read_todo_sidecar("s").unwrap().unwrap();
        assert_eq!(sidecar.todos[0].status, "completed");
        assert_eq!(
            sidecar
                .baseline
                .as_ref()
                .map(|b| b.todos[0].status.as_str()),
            Some("pending"),
            "the state before the shrunk write is the recoverable floor"
        );
    }

    #[test]
    fn fork_native_session_does_not_publish_destination_when_source_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());

        assert!(matches!(
            mgr.fork_native_session("missing", "destination", 20),
            Err(SessionStoreError::NotFound { .. })
        ));
        assert!(!mgr.meta_path("destination").unwrap().exists());
        assert!(!mgr.snapshot_path("destination").unwrap().exists());
        assert!(!mgr.presentation_path("destination").unwrap().exists());
    }

    #[test]
    fn fork_native_session_refuses_to_replace_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let source_lease = mgr.acquire_lease("source").unwrap();
        let snapshot = snap(&["source"]);
        let presentation = PresentationFile::default();
        let mut source_meta = SessionMeta::new("source", "/project", 10);
        source_meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &source_lease,
            Some(&snapshot),
            Some(&presentation),
            &source_meta,
        )
        .unwrap();
        let destination_lease = mgr.acquire_lease("destination").unwrap();
        let destination_snapshot = snap(&["destination"]);
        let mut destination_meta = SessionMeta::new("destination", "/project", 11);
        destination_meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &destination_lease,
            Some(&destination_snapshot),
            Some(&presentation),
            &destination_meta,
        )
        .unwrap();
        drop(destination_lease);

        assert!(matches!(
            mgr.fork_native_session("source", "destination", 20),
            Err(SessionStoreError::OwnershipConflict { .. })
        ));
        assert_eq!(
            mgr.load_native_session("destination").unwrap().snapshot,
            destination_snapshot
        );
    }

    #[test]
    fn fork_native_session_reaps_only_unused_unleased_forks_in_the_same_lineage() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let source_lease = mgr.acquire_lease("source").unwrap();
        let snapshot = snap(&["source"]);
        let presentation = PresentationFile::default();
        let mut source_meta = SessionMeta::new("source", "/project", 10);
        source_meta.owner = StorageOwner::Native;
        source_meta.message_count = 1;
        mgr.commit_native_import(
            &source_lease,
            Some(&snapshot),
            Some(&presentation),
            &source_meta,
        )
        .unwrap();

        for (id, transcript) in [("unused", false), ("used", true)] {
            let lease = mgr.acquire_lease(id).unwrap();
            let mut meta = SessionMeta::new(id, "/project", 15);
            meta.owner = StorageOwner::Native;
            meta.message_count = 1;
            meta.fork_info = Some(ForkInfo {
                root_id: "source".into(),
                parent_id: "source".into(),
                forked_at_ms: 15,
                base_message_count: 1,
                base_turn_count: 0,
            });
            mgr.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta)
                .unwrap();
            if transcript {
                std::fs::write(mgr.jsonl_path(id).unwrap(), b"{\"turn\":1}\n").unwrap();
            }
            drop(lease);
        }

        let (_forked, _lease) = mgr
            .fork_native_session("source", "destination", 20)
            .unwrap();

        assert!(!mgr.meta_path("unused").unwrap().exists());
        assert!(!mgr.snapshot_path("unused").unwrap().exists());
        assert!(!mgr.lease_path("unused").unwrap().exists());
        assert!(!mgr.meta_lock_path("unused").unwrap().exists());
        assert!(mgr.meta_path("used").unwrap().exists());
    }

    #[test]
    fn catalog_collapse_keeps_newest_fork_but_raw_catalog_keeps_every_aggregate() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        let mgr = SessionManager::with_root(&bucket);
        for (id, updated_at, fork_root_id) in [
            ("root", 10, None),
            ("fork-a", 20, Some("root")),
            ("fork-b", 30, Some("root")),
        ] {
            let mut meta = SessionMeta::new(id, "/project", updated_at);
            meta.owner = StorageOwner::Native;
            meta.message_count = 1;
            meta.fork_info = fork_root_id.map(|root_id| ForkInfo {
                root_id: root_id.into(),
                parent_id: "root".into(),
                forked_at_ms: updated_at,
                base_message_count: 1,
                base_turn_count: 0,
            });
            let lease = mgr.acquire_lease(id).unwrap();
            mgr.commit_native_import(
                &lease,
                Some(&snap(&[id])),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();
        }

        let raw = SessionManager::scan_catalog(root.path());
        assert_eq!(raw.entries.len(), 3);
        let mut visible = raw.entries.clone();
        SessionManager::collapse_fork_lineages(&mut visible);
        assert_eq!(
            visible
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["fork-b"]
        );
        assert!(mgr.load_native_session("fork-a").is_ok());
    }

    #[test]
    fn native_import_invalid_sidecar_does_not_publish_snapshot_or_meta() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let invalid = PresentationFile {
            v: PRESENTATION_VERSION,
            entries: vec![presentation_entry(
                DisplayAnchor::AfterTurn { turn_id: 0 },
                "invalid",
            )],
        };
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;

        assert!(mgr
            .commit_native_import(&lease, Some(&snap(&["new"])), Some(&invalid), &meta)
            .is_err());
        assert!(!mgr.snapshot_path("s1").unwrap().exists());
        assert!(!mgr.meta_path("s1").unwrap().exists());
    }

    #[test]
    fn native_import_never_publishes_an_incomplete_aggregate() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut legacy = SessionMeta::new("s1", "/p", 1);
        legacy.owner = StorageOwner::Legacy;
        mgr.write_meta(&legacy).unwrap();
        std::fs::write(mgr.snapshot_path("s1").unwrap(), b"not a snapshot").unwrap();
        std::fs::write(
            mgr.presentation_path("s1").unwrap(),
            serde_json::to_vec(&PresentationFile::default()).unwrap(),
        )
        .unwrap();
        let mut native = legacy.clone();
        native.owner = StorageOwner::Native;

        assert!(mgr
            .commit_native_import(&lease, None, None, &native)
            .is_err());
        assert_eq!(mgr.read_meta("s1").unwrap(), legacy);

        let fresh_lease = mgr.acquire_lease("fresh").unwrap();
        let mut fresh = SessionMeta::new("fresh", "/p", 1);
        fresh.owner = StorageOwner::Native;
        assert!(matches!(
            mgr.commit_native_import(&fresh_lease, None, None, &fresh),
            Err(SessionStoreError::Corrupt {
                kind: "session import",
                ..
            })
        ));
        assert!(!mgr.meta_path("fresh").unwrap().exists());
    }

    #[test]
    fn unconfirmed_import_requires_full_expected_state_cas() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let expected_meta = SessionMeta::new("s1", "/p", 1);
        let expected_snapshot = snap(&["native"]);
        let expected_presentation = PresentationFile::default();
        mgr.write_meta(&expected_meta).unwrap();
        mgr.save_snapshot("s1", &expected_snapshot).unwrap();
        mgr.write_presentation("s1", &expected_presentation)
            .unwrap();
        let mut native = expected_meta.clone();
        native.owner = StorageOwner::Native;

        assert!(matches!(
            mgr.commit_native_import(&lease, None, None, &native),
            Err(SessionStoreError::OwnershipConflict {
                owner: StorageOwner::Unconfirmed,
                ..
            })
        ));
        let outcome = mgr
            .commit_native_import_if_unchanged(
                &lease,
                &expected_meta,
                Some(&expected_snapshot),
                Some(&expected_presentation),
                None,
                None,
                &native,
            )
            .unwrap();

        assert_eq!(
            outcome,
            NativeImportCommitOutcome::Committed(native.clone())
        );
        assert_eq!(mgr.load_native_session("s1").unwrap().meta, native);
    }

    #[test]
    fn native_import_cas_conflict_returns_fresh_complete_state_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let expected_meta = SessionMeta::new("s1", "/p", 1);
        let expected_snapshot = snap(&["before"]);
        let expected_presentation = PresentationFile::default();
        mgr.write_meta(&expected_meta).unwrap();
        mgr.save_snapshot("s1", &expected_snapshot).unwrap();
        mgr.write_presentation("s1", &expected_presentation)
            .unwrap();
        let mut concurrent_meta = expected_meta.clone();
        concurrent_meta.name = "concurrent rename".into();
        concurrent_meta.user_renamed = true;
        mgr.write_meta(&concurrent_meta).unwrap();
        let concurrent_snapshot = snap(&["concurrent"]);
        mgr.save_snapshot("s1", &concurrent_snapshot).unwrap();
        let mut concurrent_presentation = expected_presentation.clone();
        concurrent_presentation.entries.push(presentation_entry(
            DisplayAnchor::AtStart,
            "concurrent append",
        ));
        mgr.write_presentation("s1", &concurrent_presentation)
            .unwrap();
        let before = native_artifact_bytes(&mgr, "s1");
        let mut desired_meta = expected_meta.clone();
        desired_meta.owner = StorageOwner::Native;

        let outcome = mgr
            .commit_native_import_if_unchanged(
                &lease,
                &expected_meta,
                Some(&expected_snapshot),
                Some(&expected_presentation),
                None,
                None,
                &desired_meta,
            )
            .unwrap();

        assert_eq!(
            outcome,
            NativeImportCommitOutcome::Conflict {
                meta: concurrent_meta,
                snapshot: Some(concurrent_snapshot),
                presentation: Some(concurrent_presentation),
            }
        );
        assert_eq!(native_artifact_bytes(&mgr, "s1"), before);
    }

    #[test]
    fn empty_metadata_only_recovery_cas_preserves_concurrent_native_state() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let expected_snapshot = SessionSnapshot::new(Vec::new());
        let expected_presentation = PresentationFile::default();
        let mut expected_meta = SessionMeta::new("s1", "/p", 1);
        expected_meta.owner = StorageOwner::Native;
        expected_meta.import_info = Some(ImportInfo {
            legacy_schema: "legacy".into(),
            source_sha256: "a".repeat(64),
            importer_version: 1,
            kind: ImportKind::MetadataOnly,
        });
        mgr.commit_native_import(
            &lease,
            Some(&expected_snapshot),
            Some(&expected_presentation),
            &expected_meta,
        )
        .unwrap();
        let concurrent_snapshot = snap(&["concurrent"]);
        mgr.save_snapshot("s1", &concurrent_snapshot).unwrap();
        let before = native_artifact_bytes(&mgr, "s1");
        let desired_snapshot = snap(&["legacy"]);
        let mut desired_meta = expected_meta.clone();
        desired_meta.message_count = 1;
        desired_meta.import_info.as_mut().unwrap().kind = ImportKind::Full;

        let outcome = mgr
            .recover_empty_metadata_only_import_if_unchanged(
                &lease,
                &expected_meta,
                &expected_snapshot,
                &expected_presentation,
                &desired_snapshot,
                &expected_presentation,
                &desired_meta,
            )
            .unwrap();

        assert!(matches!(
            outcome,
            NativeImportCommitOutcome::Conflict {
                snapshot: Some(snapshot),
                ..
            } if snapshot == concurrent_snapshot
        ));
        assert_eq!(native_artifact_bytes(&mgr, "s1"), before);
    }

    #[test]
    fn native_import_cas_treats_absent_sidecars_as_exact_expectations() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let expected_meta = SessionMeta::new("s1", "/p", 1);
        let expected_snapshot = snap(&["before"]);
        mgr.write_meta(&expected_meta).unwrap();
        mgr.save_snapshot("s1", &expected_snapshot).unwrap();
        let concurrent_presentation = PresentationFile::default();
        mgr.write_presentation("s1", &concurrent_presentation)
            .unwrap();
        let mut desired_meta = expected_meta.clone();
        desired_meta.owner = StorageOwner::Native;

        let outcome = mgr
            .commit_native_import_if_unchanged(
                &lease,
                &expected_meta,
                Some(&expected_snapshot),
                None,
                None,
                Some(&concurrent_presentation),
                &desired_meta,
            )
            .unwrap();

        assert_eq!(
            outcome,
            NativeImportCommitOutcome::Conflict {
                meta: expected_meta.clone(),
                snapshot: Some(expected_snapshot.clone()),
                presentation: Some(concurrent_presentation.clone()),
            }
        );
        assert_eq!(mgr.read_meta("s1").unwrap(), expected_meta);

        std::fs::remove_file(mgr.snapshot_path("s1").unwrap()).unwrap();
        let outcome = mgr
            .commit_native_import_if_unchanged(
                &lease,
                &expected_meta,
                Some(&expected_snapshot),
                Some(&concurrent_presentation),
                Some(&expected_snapshot),
                None,
                &desired_meta,
            )
            .unwrap();
        assert!(matches!(
            outcome,
            NativeImportCommitOutcome::Conflict { snapshot: None, .. }
        ));
        assert_eq!(mgr.read_meta("s1").unwrap(), expected_meta);
        assert!(!mgr.snapshot_path("s1").unwrap().exists());
    }

    #[test]
    fn native_import_cas_rolls_back_all_preimages_after_meta_replacement_error() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let expected_meta = SessionMeta::new("s1", "/p", 1);
        let expected_snapshot = snap(&["before"]);
        let expected_presentation = PresentationFile::default();
        mgr.write_meta(&expected_meta).unwrap();
        mgr.save_snapshot("s1", &expected_snapshot).unwrap();
        mgr.write_presentation("s1", &expected_presentation)
            .unwrap();
        let before = native_artifact_bytes(&mgr, "s1");
        let mut desired_meta = expected_meta.clone();
        desired_meta.owner = StorageOwner::Native;
        let desired_snapshot = snap(&["after"]);
        mgr.fail_commit_write(CommitArtifact::Meta, CommitFaultTiming::AfterReplace);

        let error = mgr
            .commit_native_import_if_unchanged(
                &lease,
                &expected_meta,
                Some(&expected_snapshot),
                Some(&expected_presentation),
                Some(&desired_snapshot),
                None,
                &desired_meta,
            )
            .unwrap_err();

        assert!(matches!(error, SessionStoreError::Io { .. }));
        assert_eq!(native_artifact_bytes(&mgr, "s1"), before);
    }

    #[test]
    fn legacy_import_rollback_restores_corrupt_sidecar_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut legacy = SessionMeta::new("s1", "/p", 1);
        legacy.owner = StorageOwner::Legacy;
        mgr.write_meta(&legacy).unwrap();
        let corrupt_snapshot = b"corrupt snapshot";
        let corrupt_presentation = b"corrupt presentation";
        std::fs::write(mgr.snapshot_path("s1").unwrap(), corrupt_snapshot).unwrap();
        std::fs::write(mgr.presentation_path("s1").unwrap(), corrupt_presentation).unwrap();
        let mut native = legacy.clone();
        native.owner = StorageOwner::Native;
        mgr.fail_commit_write(CommitArtifact::Meta, CommitFaultTiming::AfterReplace);

        let error = mgr
            .commit_native_import(
                &lease,
                Some(&snap(&["replacement"])),
                Some(&PresentationFile::default()),
                &native,
            )
            .unwrap_err();

        assert!(matches!(error, SessionStoreError::Io { .. }));
        assert_eq!(
            std::fs::read(mgr.snapshot_path("s1").unwrap()).unwrap(),
            corrupt_snapshot
        );
        assert_eq!(
            std::fs::read(mgr.presentation_path("s1").unwrap()).unwrap(),
            corrupt_presentation
        );
        assert_eq!(mgr.read_meta("s1").unwrap(), legacy);
    }

    #[test]
    fn native_import_idempotency_never_replaces_different_native_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        let original_snapshot = snap(&["original"]);
        let original_presentation = PresentationFile::default();
        mgr.commit_native_import(
            &lease,
            Some(&original_snapshot),
            Some(&original_presentation),
            &meta,
        )
        .unwrap();
        let before = native_artifact_bytes(&mgr, "s1");
        let replacement_presentation = PresentationFile {
            v: PRESENTATION_VERSION,
            entries: vec![presentation_entry(DisplayAnchor::AtStart, "replacement")],
        };

        let error = mgr
            .commit_native_import(
                &lease,
                Some(&snap(&["replacement"])),
                Some(&replacement_presentation),
                &meta,
            )
            .unwrap_err();

        assert!(matches!(error, SessionStoreError::OwnershipConflict { .. }));
        assert_eq!(native_artifact_bytes(&mgr, "s1"), before);
    }

    #[test]
    fn owner_legacy_rejects_normal_native_writers_but_import_commit_can_cut_over() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut legacy = SessionMeta::new("s1", "/p", 1);
        legacy.owner = StorageOwner::Legacy;
        mgr.write_meta(&legacy).unwrap();

        assert!(matches!(
            mgr.save_snapshot("s1", &snap(&["blocked"])),
            Err(SessionStoreError::OwnershipConflict { .. })
        ));
        assert!(matches!(
            mgr.write_presentation("s1", &PresentationFile::default()),
            Err(SessionStoreError::OwnershipConflict { .. })
        ));
        assert!(matches!(
            mgr.rename("s1", "blocked"),
            Err(SessionStoreError::OwnershipConflict { .. })
        ));
        assert!(!mgr.snapshot_path("s1").unwrap().exists());
        assert_eq!(mgr.read_meta("s1").unwrap().name, legacy.name);

        let lease = mgr.acquire_lease("s1").unwrap();
        let mut native = legacy;
        native.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&snap(&["committed"])),
            Some(&PresentationFile::default()),
            &native,
        )
        .unwrap();
        assert_eq!(mgr.read_meta("s1").unwrap().owner, StorageOwner::Native);
    }

    #[test]
    fn rename_preserves_ai_named_from_native_meta() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let native = serde_json::json!({
            "v": 1,
            "id": "named",
            "name": "AI title",
            "user_renamed": false,
            "ai_named": true,
            "owner": "native",
            "working_dir": "/p",
            "created_at": 1,
            "updated_at": 2,
            "turn_count": 1,
            "message_count": 2,
            "turn_stats": []
        });
        std::fs::write(
            mgr.meta_path("named").unwrap(),
            serde_json::to_vec_pretty(&native).unwrap(),
        )
        .unwrap();

        mgr.rename("named", "User title").unwrap();
        let rewritten: serde_json::Value =
            serde_json::from_slice(&std::fs::read(mgr.meta_path("named").unwrap()).unwrap())
                .unwrap();

        assert_eq!(rewritten["name"], "User title");
        assert_eq!(rewritten["user_renamed"], true);
        assert_eq!(rewritten["ai_named"], true);
    }

    #[test]
    fn list_ignores_non_meta_files_incl_production_json() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        mgr.write_meta(&SessionMeta::new("s1", "/p", 1)).unwrap();
        // A production-style `<id>.json` + a snapshot/jsonl must NOT be listed.
        std::fs::write(dir.path().join("legacy.json"), b"{\"id\":\"legacy\"}").unwrap();
        mgr.save_snapshot("s1", &snap(&["x"])).unwrap();
        std::fs::write(mgr.jsonl_path("s1").unwrap(), b"{}\n").unwrap();

        let ids: Vec<_> = mgr.list().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, vec!["s1"], "only *.meta is a session; got {ids:?}");
    }

    /// The list reuses a cached parse while the file identity is unchanged.
    /// `meta_scan_read_count` is the direct measure: a second list must not
    /// touch the file again.
    #[cfg(unix)]
    #[test]
    fn list_reuses_a_cached_meta_until_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.write_meta(&meta).unwrap();

        assert_eq!(mgr.list().len(), 1);
        let reads = mgr.meta_scan_read_count();
        assert_eq!(mgr.list().len(), 1);
        assert_eq!(
            mgr.meta_scan_read_count(),
            reads,
            "an unchanged meta must come from the cache"
        );

        mgr.rename("s1", "a rewritten title").unwrap();
        let listed = mgr.list();
        assert_eq!(listed[0].name, "a rewritten title");
        assert!(
            mgr.meta_scan_read_count() > reads,
            "a rewrite must drop the cached parse"
        );
    }

    /// A warm list over a large bucket must not re-read a single meta.
    #[cfg(unix)]
    #[test]
    fn list_reuses_every_cached_parse_for_a_large_bucket() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        for n in 0..100 {
            let mut meta = SessionMeta::new(format!("s{n}"), "/p", n);
            meta.owner = StorageOwner::Native;
            mgr.write_meta(&meta).unwrap();
        }

        assert_eq!(mgr.list().len(), 100);
        let reads = mgr.meta_scan_read_count();
        assert_eq!(reads, 100);
        assert_eq!(mgr.list().len(), 100);
        assert_eq!(
            mgr.meta_scan_read_count(),
            reads,
            "a warm list reads no meta"
        );
    }

    /// A meta written by another `SessionManager` (or another process) is seen
    /// on the next list because the cache key includes the file identity.
    #[test]
    fn list_sees_a_meta_written_by_another_manager() {
        let dir = tempfile::tempdir().unwrap();
        let reader = SessionManager::with_root(dir.path());
        let writer = SessionManager::with_root(dir.path());

        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        writer.write_meta(&meta).unwrap();
        let first = reader.list();
        assert_eq!(first.len(), 1);
        assert!(first[0].parent.is_none());

        // A same-parent rewrite with a different name length must be re-read.
        meta.name = "a title with a different length".into();
        writer.write_meta(&meta).unwrap();
        let second = reader.list();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].name, "a title with a different length");
        assert!(second[0].parent.is_none());

        // Now the session becomes delegated. `list()` excludes children, so a
        // cached `parent: None` would make it wrongly reappear there.
        meta.parent = Some("lead".into());
        writer.write_meta(&meta).unwrap();
        assert!(
            reader.list().is_empty(),
            "a cached parent must not survive the rewrite"
        );
        assert_eq!(
            reader
                .children("lead")
                .into_iter()
                .map(|meta| meta.id)
                .collect::<Vec<_>>(),
            vec!["s1"],
        );
        assert!(
            reader.children("stale").is_empty(),
            "no cached entry may claim the old parent"
        );
    }

    #[cfg(unix)]
    #[test]
    fn children_sees_an_equal_length_replacement_with_unchanged_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let reader = SessionManager::with_root(dir.path());
        let writer = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.parent = Some("lead-a".into());
        writer.write_meta(&meta).unwrap();
        let path = writer.meta_path("s1").unwrap();
        let before = fs::metadata(&path).unwrap();
        assert_eq!(reader.children("lead-a").len(), 1);

        meta.parent = Some("lead-b".into());
        writer.write_meta(&meta).unwrap();
        File::open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(before.modified().unwrap()))
            .unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
        assert!(reader.children("lead-a").is_empty());
        assert_eq!(reader.children("lead-b").len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn list_rechecks_read_access_after_meta_permissions_change() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(dir.path());
        manager
            .write_meta(&SessionMeta::new("s1", "/p", 1))
            .unwrap();
        assert_eq!(manager.list().len(), 1);
        let reads = manager.meta_scan_read_count();
        let path = manager.meta_path("s1").unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        // A privileged test runner can still open a file with mode 000.
        let readable = open_read_file(&path).is_ok();
        assert_eq!(manager.list().len(), usize::from(readable));
        assert_eq!(manager.meta_scan_read_count(), reads + 1);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(manager.list().len(), 1);
    }

    /// A rename that lands between the read and the cache insert must not be
    /// cached under the new file identity. The old entry would keep serving the
    /// pre-rename `parent: None` until the file is rewritten again.
    #[test]
    fn a_rename_between_the_read_and_the_insert_does_not_poison_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let reader = Arc::new(SessionManager::with_root(dir.path()));
        let writer = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        meta.name = "old".into();
        writer.write_meta(&meta).unwrap();

        let pause = reader.pause_next_meta_scan();
        let reader_thread = {
            let reader = Arc::clone(&reader);
            std::thread::spawn(move || reader.list())
        };
        // The reader has parsed the old bytes but has not cached them yet.
        pause.wait_until_read();

        let mut updated = meta.clone();
        updated.name = "a much longer new name".into();
        updated.parent = Some("lead".into());
        writer.write_meta(&updated).unwrap();
        pause.resume();

        let first_seen = reader_thread.join().unwrap();
        assert_eq!(first_seen.len(), 1, "the first list read the old bytes");

        assert!(
            reader.list().is_empty(),
            "the delegated session must not come back through a stale cache"
        );
        let children = reader.children("lead");
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].name, "a much longer new name");
    }

    #[test]
    fn list_drops_a_session_deleted_through_another_manager() {
        let dir = tempfile::tempdir().unwrap();
        let reader = SessionManager::with_root(dir.path());
        let owner = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        owner.write_meta(&meta).unwrap();
        assert_eq!(reader.list().len(), 1);

        let lease = owner.acquire_lease("s1").unwrap();
        owner.delete(&lease).unwrap();
        assert!(reader.list().is_empty());
    }

    /// A reader must never serve a parse older than one it already observed
    /// while another manager atomically replaces the file.
    #[test]
    fn concurrent_meta_writes_and_lists_never_go_backwards() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let reader = Arc::new(SessionManager::with_root(dir.path()));
        let writer = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        meta.name = "name-0".into();
        writer.write_meta(&meta).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let writer_stop = Arc::clone(&stop);
        let writer_thread = std::thread::spawn(move || {
            let mut n = 1u32;
            while !writer_stop.load(Ordering::Relaxed) {
                writer
                    .update_meta("s1", |meta| {
                        meta.name = format!("name-{n}");
                    })
                    .unwrap();
                n = n.saturating_add(1);
            }
        });

        let mut last = 0u32;
        for _ in 0..100 {
            let listed = reader.list();
            assert_eq!(listed.len(), 1);
            let seen: u32 = listed[0]
                .name
                .strip_prefix("name-")
                .expect("writer names every update")
                .parse()
                .expect("writer names carry a counter");
            assert!(seen >= last, "list went backwards: {seen} < {last}");
            last = seen;
        }

        stop.store(true, Ordering::Relaxed);
        writer_thread.join().unwrap();
    }

    #[test]
    fn rename_sets_name_and_flag() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.write_meta(&meta).unwrap();
        mgr.rename("s1", "My Session").unwrap();
        let m = mgr.read_meta("s1").unwrap();
        assert_eq!(m.name, "My Session");
        assert!(m.user_renamed);
    }

    fn write_legacy_catalog_session(
        bucket: &Path,
        id: &str,
        working_dir: &str,
        updated_at_secs: u64,
    ) {
        std::fs::create_dir_all(bucket).unwrap();
        let session = serde_json::json!({
            "id": id,
            "name": format!("legacy-{id}"),
            "working_dir": working_dir,
            "created_at": 1,
            "updated_at": updated_at_secs,
            "messages": []
        });
        std::fs::write(
            bucket.join(format!("{id}.json")),
            serde_json::to_vec(&session).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn catalog_signature_is_stable_and_changes_on_mutation() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        let mgr = SessionManager::with_root(&bucket);
        mgr.write_meta(&SessionMeta::new("a", "/p", 1_000)).unwrap();

        let sig1 = catalog_signature(root.path());
        // Same on-disk state → identical fingerprint (this is what makes a hit).
        assert_eq!(sig1, catalog_signature(root.path()));

        // Adding a session changes the fingerprint.
        mgr.write_meta(&SessionMeta::new("b", "/p", 2_000)).unwrap();
        let sig2 = catalog_signature(root.path());
        assert_ne!(sig1, sig2, "adding a .meta must change the fingerprint");

        // Removing it changes the fingerprint again.
        std::fs::remove_file(bucket.join("b.meta")).unwrap();
        let sig3 = catalog_signature(root.path());
        assert_ne!(sig2, sig3, "removing a .meta must change the fingerprint");
    }

    #[test]
    fn scan_catalog_cache_hit_returns_same_and_self_invalidates() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        let mgr = SessionManager::with_root(&bucket);
        clear_catalog_cache();
        mgr.write_meta(&SessionMeta::new("a", "/p", 1_000)).unwrap();

        // First scan populates the cache; the second (no change) takes the
        // cache-hit path and must return the same entries.
        let first = SessionManager::scan_catalog(root.path());
        let second = SessionManager::scan_catalog(root.path());
        assert_eq!(first.entries.len(), 1);
        assert_eq!(
            first
                .entries
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>(),
            second
                .entries
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>(),
        );

        // Adding a session changes the fingerprint → the next scan reflects it
        // WITHOUT any explicit cache clear (the signature self-invalidates).
        mgr.write_meta(&SessionMeta::new("b", "/p", 2_000)).unwrap();
        let third = SessionManager::scan_catalog(root.path());
        assert_eq!(third.entries.len(), 2, "rescan must see the added session");
        assert!(third.entries.iter().any(|e| e.id == "b"));
    }

    #[test]
    fn the_journal_directory_is_passed_over_and_a_stray_one_is_still_reported() {
        // The runtime writes its journal to `<sessions>/harness/<bucket>/`. Every
        // session-list refresh used to report that directory as a malformed
        // bucket; a directory that really is stray must still be reported, or
        // this would be silencing the scanner rather than teaching it.
        let root = tempfile::tempdir().unwrap();
        let journal = root
            .path()
            .join(SessionManager::JOURNAL_DIR)
            .join("0123456789abcdef");
        std::fs::create_dir_all(&journal).unwrap();
        std::fs::write(journal.join("s.jsonl"), "{\"header\":{}}\n").unwrap();
        let stray = root.path().join("not-a-bucket");
        std::fs::create_dir_all(&stray).unwrap();

        let scan = scan_catalog_root(root.path());
        assert!(scan.entries.is_empty(), "a journal is not a session");
        let reported: Vec<_> = scan.diagnostics.iter().map(|d| d.path.clone()).collect();
        assert_eq!(reported, vec![stray]);
    }

    #[test]
    fn a_journal_file_inside_a_bucket_is_not_an_orphaned_sidecar() {
        // Launchers wrote their journals straight into project buckets for months;
        // each one was reported as half a native session on every list refresh. A
        // transcript with no metadata is still reported — that one really is.
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        std::fs::create_dir_all(&bucket).unwrap();
        std::fs::write(
            bucket.join("1789296604064-38002.jsonl"),
            "{\"header\":{\"id\":\"1789296604064-38002\",\"version\":1}}\n",
        )
        .unwrap();
        std::fs::write(
            bucket.join("1789000000000-1.jsonl"),
            "{\"seq\":1,\"event\":{\"kind\":\"turn_start\",\"turn\":1}}\n",
        )
        .unwrap();
        let orphan = bucket.join("5b0e0b8e-0000-4000-8000-000000000000.jsonl");
        std::fs::write(&orphan, "{\"v\":1,\"ts\":1,\"turn_id\":1}\n").unwrap();

        let scan = scan_catalog_root(root.path());
        let reported: Vec<_> = scan.diagnostics.iter().map(|d| d.path.clone()).collect();
        assert_eq!(reported, vec![orphan]);
    }

    /// Not a correctness gate — a manual throughput check. Run with:
    /// `cargo test -p atomcode-capabilities --features session --lib
    ///  bench_catalog_scan_serial_vs_parallel -- --ignored --nocapture`
    #[test]
    #[ignore = "manual benchmark; prints timings"]
    fn bench_catalog_scan_serial_vs_parallel() {
        use std::time::Instant;
        let root = tempfile::tempdir().unwrap();
        // ~40 projects × ~80 legacy sessions each, padded to a realistic size, so
        // the parse cost (the real bottleneck) dominates like it does on real disks.
        let pad = "x".repeat(28_000);
        let mut files = 0usize;
        for b in 0..40u64 {
            let bucket = format!("{b:016x}");
            let bpath = root.path().join(&bucket);
            std::fs::create_dir_all(&bpath).unwrap();
            for s in 0..80u64 {
                let id = format!("s{s}");
                let session = serde_json::json!({
                    "id": id, "name": format!("legacy-{id}"), "working_dir": format!("/p/{b}"),
                    "created_at": 1, "updated_at": s + 1,
                    "messages": (0..40).map(|m| serde_json::json!({"role":"user","content":pad,"m":m})).collect::<Vec<_>>(),
                });
                std::fs::write(
                    bpath.join(format!("{id}.json")),
                    serde_json::to_vec(&session).unwrap(),
                )
                .unwrap();
                files += 1;
            }
        }

        // Serial baseline: scan every bucket on one thread.
        clear_catalog_cache();
        let t0 = Instant::now();
        let mut serial = BucketPartial::default();
        for entry in std::fs::read_dir(root.path()).unwrap().flatten() {
            let name = entry.file_name().into_string().unwrap();
            scan_bucket_into(&name, &entry.path(), &mut serial);
        }
        let serial_ms = t0.elapsed().as_millis();

        // Parallel: the real scan path.
        clear_catalog_cache();
        let t1 = Instant::now();
        let parallel = scan_catalog_root(root.path());
        let parallel_ms = t1.elapsed().as_millis();

        eprintln!(
            "catalog scan bench: {files} files · serial {serial_ms}ms · parallel {parallel_ms}ms · {:.1}x · threads={}",
            serial_ms as f64 / parallel_ms.max(1) as f64,
            catalog_scan_threads(),
        );
        assert_eq!(parallel.entries.len(), serial.sessions.len());
    }

    #[test]
    fn parallel_catalog_scan_is_deterministic_and_complete_across_buckets() {
        let root = tempfile::tempdir().unwrap();
        // >1 bucket exercises the multi-threaded path; uneven per-bucket counts
        // give workers unequal load so a merge-order bug would surface.
        let buckets = [
            "0000000000000001",
            "0000000000000002",
            "0000000000000003",
            "0000000000000004",
            "0000000000000005",
        ];
        let mut expected = 0usize;
        for (bi, bucket) in buckets.iter().enumerate() {
            let bpath = root.path().join(bucket);
            let mgr = SessionManager::with_root(&bpath);
            let count = (bi + 1) * 3;
            for s in 0..count {
                let id = format!("{bucket}-s{s}");
                if s % 2 == 0 {
                    let mut meta = SessionMeta::new(id.as_str(), format!("/p/{bucket}"), 1_000);
                    meta.updated_at = (bi as i64 * 100 + s as i64 + 1) * 1_000;
                    mgr.write_meta(&meta).unwrap();
                } else {
                    write_legacy_catalog_session(
                        &bpath,
                        &id,
                        &format!("/p/{bucket}"),
                        s as u64 + 1,
                    );
                }
                expected += 1;
            }
        }
        // A session with BOTH a native `.meta` and a legacy `.json` in one bucket
        // pins that cross-file merge still happens on the parallel path.
        let b0 = root.path().join(buckets[0]);
        let mgr0 = SessionManager::with_root(&b0);
        let mut both = SessionMeta::new("0000000000000001-both", "/p/both", 5_000);
        both.updated_at = 9_000_000;
        mgr0.write_meta(&both).unwrap();
        write_legacy_catalog_session(&b0, "0000000000000001-both", "/p/both", 5);
        expected += 1;

        clear_catalog_cache();
        let first = SessionManager::scan_catalog(root.path());

        // Determinism: repeated cold scans (cache cleared) must be byte-identical.
        for _ in 0..5 {
            clear_catalog_cache();
            let again = SessionManager::scan_catalog(root.path());
            let key = |s: &CatalogScan| {
                s.entries
                    .iter()
                    .map(|e| (e.project_bucket.clone(), e.id.clone(), e.updated_at_ms))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                key(&first),
                key(&again),
                "parallel scan order must be stable"
            );
            assert_eq!(first.diagnostics.len(), again.diagnostics.len());
        }

        // Completeness: every bucket represented, none dropped by the parallel walk.
        assert_eq!(first.entries.len(), expected);
        for bucket in buckets {
            assert!(
                first.entries.iter().any(|e| e.project_bucket == bucket),
                "bucket {bucket} missing from parallel scan"
            );
        }

        // The both-sources session merged to `Both` on the parallel path.
        let both_entry = first
            .entries
            .iter()
            .find(|e| e.id == "0000000000000001-both")
            .expect("both-sources session present");
        assert_eq!(both_entry.presence, CatalogPresence::Both);

        // The single global sort still holds after the per-worker merge.
        let mut sorted = first.entries.clone();
        sorted.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.id.cmp(&b.id))
                .then_with(|| a.project_bucket.cmp(&b.project_bucket))
        });
        assert_eq!(
            first
                .entries
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>(),
            sorted.iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
            "entries must be in the deterministic global order"
        );
    }

    #[test]
    fn catalog_scan_merges_physical_sources_and_keeps_diagnostics() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        let mgr = SessionManager::with_root(&bucket);
        let mut both = SessionMeta::new("both", "/native", 2_000);
        both.name = "native-both".into();
        both.updated_at = 4_000;
        mgr.write_meta(&both).unwrap();
        write_legacy_catalog_session(&bucket, "both", "/legacy", 3);
        write_legacy_catalog_session(&bucket, "legacy", "/legacy-only", 2);
        mgr.write_meta(&SessionMeta::new("native", "/native-only", 1_000))
            .unwrap();
        std::fs::write(bucket.join("broken.meta"), b"{").unwrap();
        std::fs::write(
            bucket.join("broken-legacy.json"),
            br#"{"id":"broken-legacy","name":"broken","working_dir":"/p","created_at":1,"updated_at":1,"messages":"not-an-array"}"#,
        )
        .unwrap();
        std::fs::write(
            bucket.join("future.meta"),
            br#"{"v":999,"id":"future","name":"future","working_dir":"/p","created_at":1,"updated_at":1}"#,
        )
        .unwrap();

        let scan = SessionManager::scan_catalog(root.path());

        assert_eq!(scan.entries.len(), 3);
        let both = scan
            .entries
            .iter()
            .find(|entry| entry.id == "both")
            .unwrap();
        assert_eq!(both.presence, CatalogPresence::Both);
        assert_eq!(both.project_bucket, "0123456789abcdef");
        assert_eq!(both.working_dir, PathBuf::from("/native"));
        assert_eq!(both.updated_at_ms, 4_000);
        assert_eq!(
            scan.entries
                .iter()
                .find(|entry| entry.id == "legacy")
                .unwrap()
                .presence,
            CatalogPresence::LegacyOnly
        );
        assert_eq!(
            scan.entries
                .iter()
                .find(|entry| entry.id == "native")
                .unwrap()
                .presence,
            CatalogPresence::NativeOnly
        );
        assert_eq!(scan.diagnostics.len(), 3);
        assert!(scan
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.path.ends_with("broken.meta")));
        assert!(scan
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == CatalogDiagnosticKind::FutureSchema));
        assert!(scan
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.path.ends_with("broken-legacy.json")));
        assert_eq!(scan.latest().unwrap().id, "both");
        assert_eq!(scan.search_name("LEGACY").len(), 1);
        assert_eq!(scan.search_name("LEGACY")[0].id, "legacy");
    }

    #[test]
    fn catalog_treats_rewind_json_files_as_native_sidecars_not_legacy_sessions() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        let manager = SessionManager::with_root(&bucket);
        let id = "rewind-catalog";
        manager
            .write_meta(&SessionMeta::new(id, "/project", 1))
            .unwrap();
        manager
            .save_rewind_ledger(
                id,
                &super::super::rewind::RewindLedger {
                    version: super::super::rewind::LEDGER_VERSION,
                    points: Vec::new(),
                },
            )
            .unwrap();
        let lease = manager.acquire_lease(id).unwrap();
        manager
            .save_rewind_transaction_with_lease(
                &lease,
                &super::super::rewind::RewindTransactionJournal {
                    version: super::super::rewind::TRANSACTION_VERSION,
                    previous_points: Vec::new(),
                    retained_points: Vec::new(),
                    recovery_tree: None,
                    restored_files: Vec::new(),
                    target_snapshot: None,
                    committed: false,
                },
            )
            .unwrap();

        let scan = SessionManager::scan_catalog(root.path());

        assert_eq!(scan.entries.len(), 1);
        assert_eq!(scan.entries[0].id, id);
        assert!(
            scan.diagnostics.is_empty(),
            "rewind sidecars must not be parsed as legacy session JSON: {:?}",
            scan.diagnostics
        );
    }

    #[test]
    fn catalog_skips_images_and_todos_sidecars_without_parsing_them() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        let manager = SessionManager::with_root(&bucket);
        let id = "sidecar-skip";
        manager
            .write_meta(&SessionMeta::new(id, "/project", 1))
            .unwrap();
        // Per-session sidecars that are NOT valid session JSON (no `id` field);
        // the images payload is large enough that parsing it would be wasteful.
        // Before the fix these were read + JSON-parsed as legacy sessions, then
        // rejected + logged once per file, per bucket — a big `-c`/resume cost.
        std::fs::write(
            bucket.join(format!("{id}.images.json")),
            format!("{{\"data\":\"{}\"}}", "x".repeat(200_000)),
        )
        .unwrap();
        std::fs::write(bucket.join(format!("{id}.todos.json")), "{\"items\":[]}").unwrap();

        let scan = SessionManager::scan_catalog(root.path());

        assert_eq!(scan.entries.len(), 1, "only the real session is cataloged");
        assert_eq!(scan.entries[0].id, id);
        assert!(
            scan.diagnostics.is_empty(),
            "images/todos sidecars must be skipped by name, not parsed + rejected: {:?}",
            scan.diagnostics
        );
    }

    #[test]
    fn scan_catalog_bucket_reads_only_the_target_bucket() {
        let root = tempfile::tempdir().unwrap();
        let target = "1111111111111111";
        let other = "2222222222222222";
        write_legacy_catalog_session(&root.path().join(target), "mine", "/mine", 1);
        write_legacy_catalog_session(&root.path().join(other), "theirs", "/theirs", 2);

        // Single-bucket scan sees ONLY the target bucket's session.
        let scan = SessionManager::scan_catalog_bucket(root.path(), target);
        assert_eq!(scan.entries.len(), 1);
        assert_eq!(scan.entries[0].id, "mine");

        // Full-root scan still sees both — the fast path is a subset, not a change.
        let full = SessionManager::scan_catalog(root.path());
        assert_eq!(full.entries.len(), 2);

        // Missing / invalid buckets are empty and quiet (caller falls back).
        assert!(
            SessionManager::scan_catalog_bucket(root.path(), "3333333333333333")
                .entries
                .is_empty()
        );
        assert!(
            SessionManager::scan_catalog_bucket(root.path(), "not-a-bucket")
                .entries
                .is_empty()
        );
    }

    #[test]
    fn catalog_lookup_rejects_exact_and_prefix_ambiguity_across_buckets() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("1111111111111111");
        let second = root.path().join("2222222222222222");
        write_legacy_catalog_session(&first, "abc-one", "/one", 1);
        write_legacy_catalog_session(&second, "abc-two", "/two", 2);
        write_legacy_catalog_session(&first, "same", "/one", 1);
        write_legacy_catalog_session(&second, "same", "/two", 2);
        let scan = SessionManager::scan_catalog(root.path());

        assert!(matches!(
            scan.find("abc"),
            Err(SessionStoreError::AmbiguousId { ref matches, .. }) if matches.len() == 2
        ));
        assert!(matches!(
            scan.find("same"),
            Err(SessionStoreError::AmbiguousId { ref matches, .. }) if matches.len() == 2
        ));
        assert_eq!(
            scan.find("abc-one").unwrap().unwrap().working_dir,
            PathBuf::from("/one")
        );
        assert!(scan.find("missing").unwrap().is_none());
        assert!(matches!(
            scan.find("../escape"),
            Err(SessionStoreError::InvalidId { .. })
        ));
    }

    /// A backup directory left inside a bucket by hand (`bak_dual_fix_…`, a
    /// copy of the bucket's own sessions) is not a second location: the
    /// catalog reads a bucket's files, not what is under it, so the id stays
    /// unique and the webui does not answer 409. Pinned because a report
    /// against 5.2.0 blamed exactly this for an `AmbiguousId`.
    #[test]
    fn a_backup_directory_inside_a_bucket_is_not_a_second_location() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("1111111111111111");
        write_legacy_catalog_session(&bucket, "same", "/one", 1);
        write_legacy_catalog_session(
            &bucket.join("bak_dual_fix_20260725_155917"),
            "same",
            "/one",
            1,
        );
        let scan = SessionManager::scan_catalog(root.path());
        assert_eq!(scan.entries.len(), 1, "{:?}", scan.entries);
        assert_eq!(
            scan.find("same").unwrap().unwrap().project_bucket,
            "1111111111111111"
        );
    }

    #[test]
    fn catalog_reports_orphan_native_sidecars_but_ignores_persistent_locks() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        let mgr = SessionManager::with_root(&bucket);
        mgr.save_snapshot("orphan", &snap(&["x"])).unwrap();
        // A resume marker is a native sidecar like any other: without its index
        // it is an orphan, not an unknown file.
        std::fs::write(bucket.join("orphan-replay.replay"), b"{}").unwrap();
        let lock_only = mgr.acquire_lease("deleted").unwrap();
        drop(lock_only);

        let scan = SessionManager::scan_catalog(root.path());

        assert!(scan.entries.is_empty());
        assert_eq!(scan.diagnostics.len(), 2);
        assert!(scan
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.path.ends_with("orphan.snapshot")));
        assert!(scan
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.path.ends_with("orphan-replay.replay")));
        assert!(scan
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.kind == CatalogDiagnosticKind::Corrupt));
    }

    #[test]
    fn an_uncertain_retraction_keeps_the_replay_marker() {
        let root = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(root.path().join("0123456789abcdef"));
        let lease = mgr.acquire_lease("replay").unwrap();
        let mut meta = SessionMeta::new("replay", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.create_event_session(
            &lease,
            &atomcode_kernel::session::SessionHeader::new("replay"),
            &meta,
        )
        .unwrap();
        let logged = |seq: u64, event: SessionEvent| LoggedEvent { seq, at: 0, event };
        mgr.append_events(
            &lease,
            &[
                logged(1, SessionEvent::TurnStart { turn: 1 }),
                logged(
                    2,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "hello".into(),
                        images: vec![],
                    },
                ),
            ],
        )
        .unwrap();
        assert!(mgr.resume_retraction_is_absent("replay", 1, 1));

        mgr.append_events(
            &lease,
            &[logged(
                3,
                SessionEvent::Rewound {
                    turn: 1,
                    to: 1,
                    scope: RewindScope::Conversation,
                },
            )],
        )
        .unwrap();
        assert!(!mgr.resume_retraction_is_absent("replay", 1, 1));
        assert!(mgr.resume_retraction_is_absent("replay", 1, 2));

        // A log that cannot be read proves nothing about the retraction, so the
        // marker has to survive instead of being cleared on the failed append.
        std::fs::write(mgr.events_path("replay").unwrap(), b"not a record\n").unwrap();
        assert!(!mgr.resume_retraction_is_absent("replay", 1, 1));
    }

    #[test]
    fn a_marker_and_a_retraction_meet_in_file_order() {
        let root = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(root.path().join("0123456789abcdef"));
        let lease = mgr.acquire_lease("replay").unwrap();
        let mut meta = SessionMeta::new("replay", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.create_event_session(
            &lease,
            &atomcode_kernel::session::SessionHeader::new("replay"),
            &meta,
        )
        .unwrap();
        let logged = |seq: u64, event: SessionEvent| LoggedEvent { seq, at: 0, event };
        // The retraction was appended with a sequence below the turn it retracts,
        // as an allocation from that log's own tail can be. File order still puts
        // it after the prompt, and that is what the marker decides against.
        mgr.append_events(
            &lease,
            &[
                logged(5, SessionEvent::TurnStart { turn: 1 }),
                logged(
                    6,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "hello".into(),
                        images: vec![],
                    },
                ),
                logged(
                    2,
                    SessionEvent::Rewound {
                        turn: 1,
                        to: 5,
                        scope: RewindScope::Conversation,
                    },
                ),
            ],
        )
        .unwrap();

        let marker = ResumeReplay {
            to: 5,
            turn: 1,
            rewound: Some(2),
        };
        match pending_replay_prompt(&mgr.load_events("replay").unwrap(), &marker) {
            PendingReplay::StillWaiting(prompt) => assert_eq!(prompt.text, "hello"),
            _ => panic!("the retraction written after the prompt still leaves it waiting"),
        }
    }

    #[test]
    fn a_later_rewind_is_read_by_position_not_by_its_number() {
        let root = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(root.path().join("0123456789abcdef"));
        let lease = mgr.acquire_lease("replay").unwrap();
        let mut meta = SessionMeta::new("replay", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.create_event_session(
            &lease,
            &atomcode_kernel::session::SessionHeader::new("replay"),
            &meta,
        )
        .unwrap();
        let logged = |seq: u64, event: SessionEvent| LoggedEvent { seq, at: 0, event };
        // The later rewind names turn 2, whose `TurnStart` sits after the
        // prompt's and only carries a smaller number. It does not reach the
        // retracted prompt, whatever the numbers say.
        mgr.append_events(
            &lease,
            &[
                logged(100, SessionEvent::TurnStart { turn: 1 }),
                logged(
                    101,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "hello".into(),
                        images: vec![],
                    },
                ),
                logged(50, SessionEvent::TurnStart { turn: 2 }),
                logged(
                    102,
                    SessionEvent::Rewound {
                        turn: 1,
                        to: 100,
                        scope: RewindScope::Conversation,
                    },
                ),
                logged(
                    103,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 50,
                        scope: RewindScope::Conversation,
                    },
                ),
            ],
        )
        .unwrap();

        let marker = ResumeReplay {
            to: 100,
            turn: 1,
            rewound: Some(102),
        };
        match pending_replay_prompt(&mgr.load_events("replay").unwrap(), &marker) {
            PendingReplay::StillWaiting(prompt) => assert_eq!(prompt.text, "hello"),
            _ => panic!("a rewind to a later turn does not retire the prompt"),
        }
    }

    #[test]
    fn an_unreadable_marker_does_not_replay_the_rewind_it_cannot_own() {
        let root = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(root.path().join("0123456789abcdef"));
        let lease = mgr.acquire_lease("replay").unwrap();
        let mut meta = SessionMeta::new("replay", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.create_event_session(
            &lease,
            &atomcode_kernel::session::SessionHeader::new("replay"),
            &meta,
        )
        .unwrap();
        let logged = |seq: u64, event: SessionEvent| LoggedEvent { seq, at: 0, event };
        // A committed rewind hides one unanswered prompt, but the log cannot say
        // whether the resume wrote it or the person undid the turn themselves.
        mgr.append_events(
            &lease,
            &[
                logged(1, SessionEvent::TurnStart { turn: 1 }),
                logged(
                    2,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "hello".into(),
                        images: vec![],
                    },
                ),
                logged(
                    3,
                    SessionEvent::Rewound {
                        turn: 1,
                        to: 1,
                        scope: RewindScope::Conversation,
                    },
                ),
            ],
        )
        .unwrap();
        std::fs::write(
            mgr.resume_replay_path("replay").unwrap(),
            b"\xffnot a marker",
        )
        .unwrap();

        let mut notes = Vec::new();
        let (_loaded, pending) = mgr
            .load_native_session_for_resume_noting(&lease, &mut notes)
            .unwrap();
        assert!(pending.is_none(), "an unwritten prompt is not handed back");
        assert!(
            notes
                .iter()
                .any(|note| note.contains("will not be replayed")),
            "{notes:?}"
        );
        // The marker may name a retraction that is already committed, and it can
        // be unreadable for one resume only. Removing it would throw away the
        // only record that could hand that prompt back.
        assert_eq!(
            std::fs::read(mgr.resume_replay_path("replay").unwrap()).unwrap(),
            b"\xffnot a marker"
        );
        assert!(
            mgr.read_resume_replay("replay").is_err(),
            "still unreadable, and still kept"
        );
        assert!(matches!(
            mgr.prepare_resume_replay(&lease, &Message::user("hello")),
            Ok(PrepareResumeReplay::Obsolete)
        ));
    }

    #[test]
    fn an_unreadable_marker_does_not_resurrect_an_answered_turn() {
        let root = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(root.path().join("0123456789abcdef"));
        let lease = mgr.acquire_lease("replay").unwrap();
        let mut meta = SessionMeta::new("replay", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.create_event_session(
            &lease,
            &atomcode_kernel::session::SessionHeader::new("replay"),
            &meta,
        )
        .unwrap();
        let logged = |seq: u64, event: SessionEvent| LoggedEvent { seq, at: 0, event };
        // The rewind hides a turn the model answered; its prompt was not left
        // waiting, so nothing may hand it back.
        mgr.append_events(
            &lease,
            &[
                logged(1, SessionEvent::TurnStart { turn: 1 }),
                logged(
                    2,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "hello".into(),
                        images: vec![],
                    },
                ),
                logged(
                    3,
                    SessionEvent::TurnEnd {
                        turn: 1,
                        stop: atomcode_kernel::event::StopReason::Stopped,
                        error: None,
                    },
                ),
                logged(
                    4,
                    SessionEvent::Rewound {
                        turn: 1,
                        to: 1,
                        scope: RewindScope::Conversation,
                    },
                ),
            ],
        )
        .unwrap();
        std::fs::write(
            mgr.resume_replay_path("replay").unwrap(),
            b"\xffnot a marker",
        )
        .unwrap();

        let mut notes = Vec::new();
        let (_loaded, pending) = mgr
            .load_native_session_for_resume_noting(&lease, &mut notes)
            .unwrap();
        assert!(pending.is_none());
        assert!(
            notes
                .iter()
                .any(|note| note.contains("will not be replayed")),
            "{notes:?}"
        );
        assert_eq!(
            std::fs::read(mgr.resume_replay_path("replay").unwrap()).unwrap(),
            b"\xffnot a marker"
        );
    }

    #[test]
    fn logical_delete_requires_the_same_bucket_lease_and_removes_lock_files() {
        let root = tempfile::tempdir().unwrap();
        let bucket_a = root.path().join("aaaaaaaaaaaaaaaa");
        let bucket_b = root.path().join("bbbbbbbbbbbbbbbb");
        let mgr_a = SessionManager::with_root(&bucket_a);
        let mgr_b = SessionManager::with_root(&bucket_b);
        mgr_b.write_meta(&SessionMeta::new("s1", "/p", 1)).unwrap();
        mgr_b.save_snapshot("s1", &snap(&["x"])).unwrap();
        std::fs::write(mgr_b.jsonl_path("s1").unwrap(), b"{}\n").unwrap();
        mgr_b
            .write_presentation("s1", &PresentationFile::default())
            .unwrap();
        write_legacy_catalog_session(&bucket_b, "s1", "/p", 1);
        let wrong_bucket_lease = mgr_a.acquire_lease("s1").unwrap();

        assert!(matches!(
            mgr_b.delete(&wrong_bucket_lease),
            Err(SessionStoreError::LeaseMismatch { ref id, .. }) if id == "s1"
        ));
        assert!(mgr_b.snapshot_path("s1").unwrap().exists());

        let lease = mgr_b.acquire_lease("s1").unwrap();
        mgr_b.delete(&lease).unwrap();
        assert!(!mgr_b.meta_path("s1").unwrap().exists());
        assert!(!mgr_b.snapshot_path("s1").unwrap().exists());
        assert!(!mgr_b.jsonl_path("s1").unwrap().exists());
        assert!(!mgr_b.presentation_path("s1").unwrap().exists());
        assert!(!bucket_b.join("s1.json").exists());
        assert!(!bucket_b.join("s1.meta.lock").exists());
        let last = lease.clone();
        mgr_b.delete(&lease).unwrap();
        drop(lease);
        assert!(mgr_b.validate_active_lease(&last).is_err());
        assert!(matches!(
            mgr_b.acquire_lease("s1"),
            Err(SessionStoreError::SessionInUse { .. })
        ));
        drop(last);
        assert!(!bucket_b.join("s1.lease").exists());
        let scan = SessionManager::scan_catalog(root.path());
        assert!(scan.entries.is_empty());
        assert!(scan.diagnostics.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn logical_delete_validates_every_target_before_removing_anything() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        mgr.save_snapshot("s1", &snap(&["keep"])).unwrap();
        let outside = dir.path().join("outside");
        std::fs::write(&outside, b"outside").unwrap();
        symlink(&outside, dir.path().join("s1.json")).unwrap();
        let lease = mgr.acquire_lease("s1").unwrap();

        assert!(matches!(
            mgr.delete(&lease),
            Err(SessionStoreError::UnsafeFile { .. })
        ));
        assert!(mgr.snapshot_path("s1").unwrap().exists());
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
    }

    #[test]
    fn display_images_are_leased_bounded_sidecars_and_deleted_with_the_session() {
        let root = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(root.path());
        let lease = manager.acquire_lease("pictures").unwrap();
        let images = vec![atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: "eA==".into(),
        }];
        manager
            .write_display_images(&lease, 7, "caption", images.clone())
            .unwrap();
        let saved = manager.read_display_images("pictures", 7).unwrap().unwrap();
        assert!(saved.matches("caption"));
        assert!(!saved.matches("other caption"));
        assert_eq!(saved.images, images);
        assert!(manager
            .read_display_images("pictures", 8)
            .unwrap()
            .is_none());
        manager
            .write_display_images(&lease, 7, "new fact reusing sequence", vec![])
            .unwrap();
        assert!(manager
            .read_display_images("pictures", 7)
            .unwrap()
            .is_none());
        manager
            .write_display_images(&lease, 9, "caption", images)
            .unwrap();
        manager.delete(&lease).unwrap();
        assert!(!root.path().join("pictures.display-images").exists());
    }

    #[test]
    fn delete_removes_all_session_files_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        mgr.write_meta(&SessionMeta::new("s1", "/p", 1)).unwrap();
        mgr.save_snapshot("s1", &snap(&["x"])).unwrap();
        std::fs::write(mgr.jsonl_path("s1").unwrap(), b"{}\n").unwrap();
        mgr.write_presentation("s1", &PresentationFile::default())
            .unwrap();

        let lease = mgr.acquire_lease("s1").unwrap();
        mgr.save_rewind_transaction_with_lease(
            &lease,
            &super::super::rewind::RewindTransactionJournal {
                version: super::super::rewind::TRANSACTION_VERSION,
                previous_points: Vec::new(),
                retained_points: Vec::new(),
                recovery_tree: None,
                restored_files: Vec::new(),
                target_snapshot: None,
                committed: false,
            },
        )
        .unwrap();
        mgr.delete(&lease).unwrap();
        assert!(!mgr.meta_path("s1").unwrap().exists());
        assert!(!mgr.snapshot_path("s1").unwrap().exists());
        assert!(!mgr.jsonl_path("s1").unwrap().exists());
        assert!(!mgr.presentation_path("s1").unwrap().exists());
        assert!(!mgr.rewind_transaction_path("s1").unwrap().exists());
        // Idempotent: deleting again is fine.
        mgr.delete(&lease).unwrap();
    }

    #[test]
    fn gc_plans_each_child_once_and_reapplying_does_not_recreate_locks() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        for (id, parent) in [
            ("lead", None),
            ("sub-one", Some("lead")),
            ("sub-two", Some("sub-one")),
        ] {
            let lease = mgr.acquire_lease(id).unwrap();
            let mut meta = SessionMeta::new(id, "/workspace", 1);
            meta.owner = StorageOwner::Native;
            meta.parent = parent.map(str::to_owned);
            let mut header = atomcode_kernel::session::SessionHeader::new(id);
            header.parent = meta.parent.clone();
            mgr.create_event_session(&lease, &header, &meta).unwrap();
        }
        let cutoff = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
        let child = mgr
            .preview_delegated_gc(cutoff)
            .pop()
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(child.members.len(), 2);
        let mut plans = mgr.preview_gc_with_delegated(&[("lead".into(), 1)], cutoff);
        assert_eq!(plans.len(), 1);
        let tree = plans.pop().unwrap().unwrap().unwrap();
        assert_eq!(tree.members.len(), 3);
        assert!(mgr.apply_gc(&tree).unwrap().is_some());
        assert!(mgr.apply_gc(&child).unwrap().is_none());
        assert!(!mgr.lease_path("sub-one").unwrap().exists());
    }

    #[test]
    fn delegated_gc_preserves_members_forks_and_standalone_background_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        for id in ["member", "fork", "background", "mismatch"] {
            let lease = mgr.acquire_lease(id).unwrap();
            let mut meta = SessionMeta::new(id, "/workspace", 1);
            meta.owner = StorageOwner::Native;
            let mut header = atomcode_kernel::session::SessionHeader::new(id);
            match id {
                "fork" => {
                    header.parent = Some("lead".into());
                    header.inherited = 1;
                }
                "member" => {
                    header.parent = Some("lead".into());
                    meta.parent = header.parent.clone();
                    header.member = Some(
                        serde_json::from_value(serde_json::json!({
                            "name":"worker","role":"scout","task":"inspect"
                        }))
                        .unwrap(),
                    );
                }
                "mismatch" => meta.parent = Some("lead".into()),
                _ => meta.origin = SessionOrigin::Delegated,
            }
            mgr.create_event_session(&lease, &header, &meta).unwrap();
        }
        let cutoff = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
        assert!(mgr
            .preview_delegated_gc(cutoff)
            .into_iter()
            .all(|p| p.unwrap().is_none()));
    }

    #[cfg(unix)]
    #[test]
    fn a_waiter_that_opened_a_retired_lock_cannot_own_its_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("reuse").unwrap();
        let path = mgr.lease_path("reuse").unwrap();
        let waiter = open_session_lock_file("reuse", &path).unwrap();
        mgr.delete(&lease).unwrap();
        assert!(mgr.acquire_lease("reuse").is_err());
        drop(lease);
        let replacement = mgr.acquire_lease("reuse").unwrap();
        fs2::FileExt::try_lock_exclusive(&waiter).unwrap();
        assert!(verify_session_lock("reuse", &path, &waiter).is_err());
        assert!(mgr.validate_active_lease(&replacement).is_ok());
    }

    #[test]
    fn delegated_gc_reclaims_an_old_child_and_spares_its_parent_and_a_busy_sibling() {
        use std::fs::{File, FileTimes};
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let now = SystemTime::now();
        let old = now - Duration::from_secs(31 * 24 * 60 * 60);
        let old_ms = i64::try_from(old.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap();
        let create = |id: &str, header_id: &str, parent: Option<&str>, updated_at: i64| {
            let lease = mgr.acquire_lease(id).unwrap();
            let mut meta = SessionMeta::new(id, "/workspace", updated_at);
            meta.owner = StorageOwner::Native;
            meta.parent = parent.map(str::to_string);
            // Store::keep records the parent but leaves origin at Manual.
            let mut header = atomcode_kernel::session::SessionHeader::new(header_id);
            header.parent = parent.map(str::to_string);
            mgr.create_event_session(&lease, &header, &meta).unwrap();
            File::options()
                .write(true)
                .open(mgr.events_path(id).unwrap())
                .unwrap()
                .set_times(FileTimes::new().set_modified(old))
                .unwrap();
            lease
        };
        let lead = create("lead", "lead", None, old_ms);
        drop(create(
            "lead~scout.1.",
            "lead/scout",
            Some("lead"),
            old_ms - 1,
        ));
        let busy = create("lead~busy.1.", "lead/busy", Some("lead"), old_ms - 2);

        let cutoff = now - Duration::from_secs(30 * 24 * 60 * 60);
        let preview = mgr.preview_delegated_gc(cutoff);
        let candidates: Vec<_> = preview
            .into_iter()
            .filter_map(Result::ok)
            .flatten()
            .collect();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].members[0].id, "lead~scout.1.");

        let removed = mgr.apply_gc(&candidates[0]).unwrap();
        assert!(removed.is_some());
        assert!(!mgr.is_event_session("lead~scout.1."));
        assert!(!mgr.root().join("lead~scout.1..lease").exists());
        assert!(!mgr.root().join("lead~scout.1..meta.lock").exists());
        assert!(mgr.is_event_session("lead"));
        assert!(mgr.is_event_session("lead~busy.1."));
        assert!(mgr.is_event_session(&lead.id()));
        drop(busy);
        drop(lead);
    }

    #[test]
    fn native_runtime_mutation_commits_snapshot_presentation_then_meta_under_lease() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut original_meta = SessionMeta::new("s1", "/p", 1);
        original_meta.owner = StorageOwner::Native;
        original_meta.message_count = 2;
        mgr.write_meta(&original_meta).unwrap();
        mgr.save_snapshot("s1", &snap(&["before", "removed"]))
            .unwrap();
        mgr.write_presentation(
            "s1",
            &PresentationFile {
                v: super::super::presentation::PRESENTATION_VERSION,
                entries: vec![],
            },
        )
        .unwrap();
        let lease = mgr.acquire_lease("s1").unwrap();
        let next_snapshot = snap(&["after"]);
        let mut next_meta = original_meta;
        next_meta.message_count = 1;
        let next_presentation = PresentationFile::default();

        let receipt = mgr
            .commit_native_runtime_mutation(&lease, &next_snapshot, |_, meta, presentation| {
                *meta = next_meta.clone();
                *presentation = next_presentation.clone();
                Ok("committed")
            })
            .unwrap();

        assert_eq!(receipt, "committed");
        assert_eq!(mgr.load_snapshot("s1").unwrap(), next_snapshot);
        assert_eq!(mgr.read_presentation("s1").unwrap(), next_presentation);
        assert_eq!(mgr.read_meta("s1").unwrap(), next_meta);
    }

    #[test]
    fn invalid_runtime_mutation_writes_none_of_the_three_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        let before_snapshot = snap(&["before"]);
        let before_presentation = PresentationFile::default();
        let lease = mgr.acquire_lease("s1").unwrap();
        mgr.commit_native_import(
            &lease,
            Some(&before_snapshot),
            Some(&before_presentation),
            &meta,
        )
        .unwrap();

        let result = mgr.commit_native_runtime_mutation(
            &lease,
            &snap(&["must not be published"]),
            |_, meta, presentation| {
                meta.id = "different-session".into();
                presentation.entries.push(PresentationEntry {
                    anchor: DisplayAnchor::AtStart,
                    role: PresentationRole::Assistant,
                    text: "must not be published".into(),
                });
                Ok(())
            },
        );

        assert!(matches!(
            result,
            Err(SessionStoreError::Corrupt {
                kind: "session meta",
                ..
            })
        ));
        assert_eq!(mgr.load_snapshot("s1").unwrap(), before_snapshot);
        assert_eq!(mgr.read_presentation("s1").unwrap(), before_presentation);
        assert_eq!(mgr.read_meta("s1").unwrap(), meta);
    }

    #[test]
    fn runtime_mutation_rejects_incomplete_native_aggregate_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        let before_snapshot = snap(&["before"]);
        mgr.write_meta(&meta).unwrap();
        mgr.save_snapshot("s1", &before_snapshot).unwrap();
        let lease = mgr.acquire_lease("s1").unwrap();

        let result = mgr.commit_native_runtime_mutation(
            &lease,
            &snap(&["must not be published"]),
            |_, meta, _presentation| {
                meta.updated_at = 2;
                Ok(())
            },
        );

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(mgr.load_snapshot("s1").unwrap(), before_snapshot);
        assert_eq!(mgr.read_meta("s1").unwrap(), meta);
        assert!(!mgr.presentation_path("s1").unwrap().exists());
    }

    #[test]
    fn runtime_mutation_rolls_back_all_preimages_after_presentation_replacement_error() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut meta = SessionMeta::new("s1", "/before", 1);
        meta.owner = StorageOwner::Native;
        let snapshot = snap(&["before"]);
        let presentation = PresentationFile::default();
        mgr.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta)
            .unwrap();
        let before = native_artifact_bytes(&mgr, "s1");
        mgr.fail_commit_write(
            CommitArtifact::Presentation,
            CommitFaultTiming::AfterReplace,
        );

        let error = mgr
            .commit_native_runtime_mutation(&lease, &snap(&["after"]), |_, meta, presentation| {
                meta.working_dir = "/after".into();
                presentation
                    .entries
                    .push(presentation_entry(DisplayAnchor::AtStart, "after"));
                Ok(())
            })
            .unwrap_err();

        assert!(matches!(error, SessionStoreError::Io { .. }));
        assert_eq!(native_artifact_bytes(&mgr, "s1"), before);
    }

    #[test]
    fn runtime_mutation_rolls_back_all_preimages_after_meta_replacement_error() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut meta = SessionMeta::new("s1", "/before", 1);
        meta.owner = StorageOwner::Native;
        let snapshot = snap(&["before"]);
        let presentation = PresentationFile::default();
        mgr.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta)
            .unwrap();
        mgr.take_commit_write_log();
        let before = native_artifact_bytes(&mgr, "s1");
        mgr.fail_commit_write(CommitArtifact::Meta, CommitFaultTiming::AfterReplace);

        let error = mgr
            .commit_native_runtime_mutation(&lease, &snap(&["after"]), |_, meta, presentation| {
                meta.working_dir = "/after".into();
                presentation
                    .entries
                    .push(presentation_entry(DisplayAnchor::AtStart, "after"));
                Ok(())
            })
            .unwrap_err();

        assert!(matches!(error, SessionStoreError::Io { .. }));
        assert_eq!(native_artifact_bytes(&mgr, "s1"), before);
        assert_eq!(
            mgr.take_commit_write_log(),
            vec![
                CommitArtifact::Snapshot,
                CommitArtifact::Presentation,
                CommitArtifact::Meta,
                CommitArtifact::Meta,
                CommitArtifact::Presentation,
                CommitArtifact::Snapshot,
            ]
        );
    }

    #[test]
    fn runtime_mutation_reports_uncertain_commit_when_rollback_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut meta = SessionMeta::new("s1", "/before", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&snap(&["before"])),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        mgr.fail_commit_write(
            CommitArtifact::Presentation,
            CommitFaultTiming::AfterReplace,
        );
        mgr.fail_commit_write(
            CommitArtifact::Presentation,
            CommitFaultTiming::BeforeReplace,
        );

        let error = mgr
            .commit_native_runtime_mutation(&lease, &snap(&["after"]), |_, meta, presentation| {
                meta.working_dir = "/after".into();
                presentation
                    .entries
                    .push(presentation_entry(DisplayAnchor::AtStart, "after"));
                Ok(())
            })
            .unwrap_err();

        assert!(matches!(
            error,
            SessionStoreError::UncertainCommit {
                ref rollback_errors,
                ..
            } if !rollback_errors.is_empty()
        ));
    }

    #[test]
    fn commit_fail_before_any_install_stays_recoverable_not_uncertain() {
        // Disk-full reproduction: the first artifact write fails BEFORE its
        // rename (target untouched), and a rollback of it would ALSO fail (a
        // second same-timing fault). The old code rolled back the untouched
        // target and, when that rollback failed, escalated to a fatal
        // UncertainCommit even though the last committed snapshot was fully
        // intact. Now nothing is "installed", so no rollback runs and the error
        // stays a plain, recoverable one.
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut meta = SessionMeta::new("s1", "/before", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&snap(&["before"])),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        let snapshot_before = std::fs::read(mgr.snapshot_path("s1").unwrap()).unwrap();

        // Snapshot is committed first. Fail its commit write before the rename,
        // and queue a second identical fault that WOULD break a rollback if one
        // were (wrongly) attempted.
        mgr.fail_commit_write(CommitArtifact::Snapshot, CommitFaultTiming::BeforeReplace);
        mgr.fail_commit_write(CommitArtifact::Snapshot, CommitFaultTiming::BeforeReplace);

        let error = mgr
            .commit_native_runtime_mutation(&lease, &snap(&["after"]), |_, meta, _| {
                meta.working_dir = "/after".into();
                Ok(())
            })
            .unwrap_err();

        assert!(
            !error.is_uncertain_commit(),
            "a commit that replaced nothing on disk must stay recoverable, got: {error}"
        );
        // The last good snapshot on disk retains its committed bytes.
        assert_eq!(
            std::fs::read(mgr.snapshot_path("s1").unwrap()).unwrap(),
            snapshot_before,
            "the untouched snapshot must keep its committed bytes"
        );
    }

    #[test]
    fn runtime_mutation_does_not_rewrite_unchanged_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut meta = SessionMeta::new("s1", "/before", 1);
        meta.owner = StorageOwner::Native;
        let snapshot = snap(&["same"]);
        mgr.commit_native_import(
            &lease,
            Some(&snapshot),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        mgr.take_commit_write_log();

        mgr.commit_native_runtime_mutation(&lease, &snapshot, |_, meta, _presentation| {
            meta.updated_at = 2;
            Ok(())
        })
        .unwrap();

        assert_eq!(mgr.take_commit_write_log(), vec![CommitArtifact::Meta]);
    }

    #[test]
    fn snapshot_write_and_native_aggregate_load_wait_for_meta_lock() {
        use std::sync::mpsc::{self, RecvTimeoutError};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(SessionManager::with_root(dir.path()));
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&snap(&["before"])),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();

        let (lock_entered_tx, lock_entered_rx) = mpsc::channel();
        let (release_lock_tx, release_lock_rx) = mpsc::channel();
        let lock_mgr = Arc::clone(&mgr);
        let lock_thread = std::thread::spawn(move || {
            lock_mgr
                .with_meta_lock("s1", || {
                    lock_entered_tx.send(()).unwrap();
                    release_lock_rx.recv().unwrap();
                    Ok(())
                })
                .unwrap();
        });
        lock_entered_rx.recv().unwrap();

        let (save_started_tx, save_started_rx) = mpsc::channel();
        let (save_done_tx, save_done_rx) = mpsc::channel();
        let save_mgr = Arc::clone(&mgr);
        let save_thread = std::thread::spawn(move || {
            save_started_tx.send(()).unwrap();
            let result = save_mgr.save_snapshot("s1", &snap(&["after"]));
            save_done_tx.send(result).unwrap();
        });
        save_started_rx.recv().unwrap();
        assert!(matches!(
            save_done_rx.recv_timeout(Duration::from_millis(50)),
            Err(RecvTimeoutError::Timeout)
        ));

        let (load_started_tx, load_started_rx) = mpsc::channel();
        let (load_done_tx, load_done_rx) = mpsc::channel();
        let load_mgr = Arc::clone(&mgr);
        let load_thread = std::thread::spawn(move || {
            load_started_tx.send(()).unwrap();
            let result = load_mgr.load_native_session("s1");
            load_done_tx.send(result).unwrap();
        });
        load_started_rx.recv().unwrap();
        assert!(matches!(
            load_done_rx.recv_timeout(Duration::from_millis(50)),
            Err(RecvTimeoutError::Timeout)
        ));

        release_lock_tx.send(()).unwrap();
        lock_thread.join().unwrap();
        save_done_rx.recv().unwrap().unwrap();
        load_done_rx.recv().unwrap().unwrap();
        save_thread.join().unwrap();
        load_thread.join().unwrap();
    }

    #[test]
    fn bounded_meta_lock_wait_returns_contention() {
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.meta.lock");
        let held = super::open_lock_file(&path).unwrap();
        fs2::FileExt::try_lock_exclusive(&held).unwrap();
        let contender = super::open_lock_file(&path).unwrap();

        let started = Instant::now();
        let error = super::lock_session_file(&contender, &path, Duration::from_millis(40))
            .map(|_| ())
            .expect_err("contended lock must stop at its deadline");
        assert!(super::is_file_lock_contention(&error));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn update_meta_returns_fresh_state_decision_without_overwriting_user_rename() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.write_meta(&meta).unwrap();
        mgr.rename("s1", "User title").unwrap();

        let renamed = mgr
            .update_meta("s1", |meta| {
                if meta.user_renamed || meta.ai_named {
                    false
                } else {
                    meta.name = "AI title".into();
                    meta.ai_named = true;
                    true
                }
            })
            .unwrap();

        assert!(!renamed);
        let meta = mgr.read_meta("s1").unwrap();
        assert_eq!(meta.name, "User title");
        assert!(meta.user_renamed);
        assert!(!meta.ai_named);
    }

    #[test]
    fn update_meta_cannot_change_storage_owner() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.write_meta(&meta).unwrap();

        assert!(matches!(
            mgr.update_meta("s1", |meta| meta.owner = StorageOwner::Legacy),
            Err(SessionStoreError::OwnershipConflict {
                owner: StorageOwner::Legacy,
                ..
            })
        ));
        assert_eq!(mgr.read_meta("s1").unwrap(), meta);
    }

    #[test]
    fn stale_sidecar_repair_does_not_overwrite_concurrent_native_updates() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        let snapshot = snap(&["native"]);
        let presentation = PresentationFile::default();
        let lease = mgr.acquire_lease("s1").unwrap();
        mgr.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta)
            .unwrap();
        let expected_meta = mgr.read_meta("s1").unwrap();
        let expected_presentation = mgr.read_presentation("s1").unwrap();
        let mut repaired_meta = expected_meta.clone();
        repaired_meta.updated_at = 2;

        mgr.rename("s1", "user rename").unwrap();
        mgr.append_presentation_at_latest_valid_turn(
            "s1",
            &[(PresentationRole::User, "concurrent append".into())],
        )
        .unwrap();

        let committed = mgr
            .commit_native_sidecar_repair_if_unchanged(
                &lease,
                &expected_meta,
                &snapshot,
                &expected_presentation,
                &repaired_meta,
            )
            .unwrap();

        assert!(!committed);
        assert_eq!(mgr.read_meta("s1").unwrap().name, "user rename");
        assert_eq!(
            mgr.read_presentation("s1").unwrap().entries[0].text,
            "concurrent append"
        );
    }

    #[test]
    fn stale_sidecar_repair_does_not_commit_after_snapshot_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        let original_snapshot = snap(&["original"]);
        let presentation = PresentationFile::default();
        let lease = mgr.acquire_lease("s1").unwrap();
        mgr.commit_native_import(&lease, Some(&original_snapshot), Some(&presentation), &meta)
            .unwrap();
        let mut repaired_meta = meta.clone();
        repaired_meta.updated_at = 2;

        mgr.save_snapshot("s1", &snap(&["concurrent"])).unwrap();

        let committed = mgr
            .commit_native_sidecar_repair_if_unchanged(
                &lease,
                &meta,
                &original_snapshot,
                &presentation,
                &repaired_meta,
            )
            .unwrap();

        assert!(!committed);
        assert_eq!(mgr.read_meta("s1").unwrap(), meta);
    }

    #[test]
    fn native_sidecar_repair_writes_only_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        let presentation = PresentationFile {
            v: PRESENTATION_VERSION,
            entries: vec![presentation_entry(DisplayAnchor::AtStart, "keep")],
        };
        let snapshot = snap(&["native"]);
        mgr.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta)
            .unwrap();
        let presentation_bytes = std::fs::read(mgr.presentation_path("s1").unwrap()).unwrap();
        let mut repaired_meta = meta.clone();
        repaired_meta.updated_at = 2;

        assert!(mgr
            .commit_native_sidecar_repair_if_unchanged(
                &lease,
                &meta,
                &snapshot,
                &presentation,
                &repaired_meta,
            )
            .unwrap());

        assert_eq!(mgr.read_meta("s1").unwrap(), repaired_meta);
        assert_eq!(
            std::fs::read(mgr.presentation_path("s1").unwrap()).unwrap(),
            presentation_bytes
        );
    }

    #[test]
    fn legacy_import_intent_is_durable_before_sidecar_publication() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut intent = SessionMeta::new("s1", "/legacy", 1);
        intent.owner = StorageOwner::Legacy;
        let mut invalid_intent = intent.clone();
        invalid_intent.import_info = Some(ImportInfo {
            legacy_schema: "legacy".into(),
            source_sha256: "0".repeat(64),
            importer_version: 1,
            kind: ImportKind::Full,
        });

        assert!(matches!(
            mgr.begin_legacy_import(&lease, &invalid_intent),
            Err(SessionStoreError::Corrupt {
                kind: "session import",
                ..
            })
        ));
        assert!(!mgr.meta_path("s1").unwrap().exists());

        mgr.begin_legacy_import(&lease, &intent).unwrap();

        assert_eq!(mgr.read_meta("s1").unwrap(), intent);
        assert!(!mgr.snapshot_path("s1").unwrap().exists());
        assert!(!mgr.presentation_path("s1").unwrap().exists());
    }

    #[test]
    fn legacy_import_intent_refuses_to_replace_native_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut native = SessionMeta::new("s1", "/native", 1);
        native.owner = StorageOwner::Native;
        mgr.write_meta(&native).unwrap();
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut intent = SessionMeta::new("s1", "/legacy", 2);
        intent.owner = StorageOwner::Legacy;

        assert!(matches!(
            mgr.begin_legacy_import(&lease, &intent),
            Err(SessionStoreError::OwnershipConflict {
                owner: StorageOwner::Native,
                ..
            })
        ));
        assert_eq!(mgr.read_meta("s1").unwrap(), native);
    }

    #[test]
    fn legacy_import_intent_cas_refuses_to_downgrade_native_aggregate() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let snapshot = snap(&["native"]);
        let presentation = PresentationFile::default();
        let mut native = SessionMeta::new("s1", "/native", 1);
        native.owner = StorageOwner::Native;
        mgr.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &native)
            .unwrap();
        let original_meta = std::fs::read(mgr.meta_path("s1").unwrap()).unwrap();
        let original_snapshot = std::fs::read(mgr.snapshot_path("s1").unwrap()).unwrap();
        let original_presentation = std::fs::read(mgr.presentation_path("s1").unwrap()).unwrap();
        let mut intent = native.clone();
        intent.owner = StorageOwner::Legacy;

        assert!(matches!(
            mgr.begin_legacy_import_if_unchanged(
                &lease,
                Some(&native),
                Some(&snapshot),
                Some(&presentation),
                &intent,
            ),
            Err(SessionStoreError::OwnershipConflict {
                owner: StorageOwner::Native,
                ..
            })
        ));
        assert_eq!(
            std::fs::read(mgr.meta_path("s1").unwrap()).unwrap(),
            original_meta
        );
        assert_eq!(
            std::fs::read(mgr.snapshot_path("s1").unwrap()).unwrap(),
            original_snapshot
        );
        assert_eq!(
            std::fs::read(mgr.presentation_path("s1").unwrap()).unwrap(),
            original_presentation
        );
    }

    #[test]
    fn legacy_import_intent_refuses_unconfirmed_without_expected_state_cas() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let original = SessionMeta::new("s1", "/native", 1);
        mgr.write_meta(&original).unwrap();
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut intent = original.clone();
        intent.owner = StorageOwner::Legacy;

        mgr.rename("s1", "concurrent rename").unwrap();

        assert!(matches!(
            mgr.begin_legacy_import(&lease, &intent),
            Err(SessionStoreError::OwnershipConflict {
                owner: StorageOwner::Unconfirmed,
                ..
            })
        ));
        assert_eq!(mgr.read_meta("s1").unwrap().name, "concurrent rename");
    }

    #[test]
    fn legacy_import_intent_cas_preserves_concurrent_unconfirmed_state() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let original = SessionMeta::new("s1", "/native", 1);
        mgr.write_meta(&original).unwrap();
        let lease = mgr.acquire_lease("s1").unwrap();
        let mut stale_intent = original.clone();
        stale_intent.owner = StorageOwner::Legacy;

        mgr.rename("s1", "concurrent rename").unwrap();

        assert!(!mgr
            .begin_legacy_import_if_unchanged(&lease, Some(&original), None, None, &stale_intent,)
            .unwrap());
        let renamed = mgr.read_meta("s1").unwrap();
        assert_eq!(renamed.name, "concurrent rename");
        let mut fresh_intent = renamed.clone();
        fresh_intent.owner = StorageOwner::Legacy;
        assert!(mgr
            .begin_legacy_import_if_unchanged(&lease, Some(&renamed), None, None, &fresh_intent,)
            .unwrap());
        assert_eq!(mgr.read_meta("s1").unwrap(), fresh_intent);
    }

    #[test]
    fn catalog_presentation_append_selects_latest_valid_turn_under_lock() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        meta.message_count = 3;
        meta.turn_stats = vec![
            TurnStat {
                after_message: 2,
                position_valid: true,
                turn_id: 7,
                round_count: 1,
                tool_call_count: 0,
                duration_ms: 1,
                total_tokens: 1,
                errored: false,
                used_tokens: 1,
                ctx_window: 10,
                model_usage: Vec::new(),
            },
            TurnStat {
                after_message: 99,
                position_valid: false,
                turn_id: 8,
                round_count: 1,
                tool_call_count: 0,
                duration_ms: 1,
                total_tokens: 1,
                errored: false,
                used_tokens: 1,
                ctx_window: 10,
                model_usage: Vec::new(),
            },
        ];
        mgr.write_meta(&meta).unwrap();
        mgr.write_presentation("s1", &PresentationFile::default())
            .unwrap();

        let count = mgr
            .append_presentation_at_latest_valid_turn(
                "s1",
                &[(PresentationRole::Assistant, "note".into())],
            )
            .unwrap();

        assert_eq!(count, 4);
        assert_eq!(
            mgr.read_presentation("s1").unwrap().entries[0].anchor,
            DisplayAnchor::AfterTurn { turn_id: 7 }
        );
    }

    #[test]
    fn catalog_presentation_append_rejects_missing_native_presentation() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.owner = StorageOwner::Native;
        mgr.write_meta(&meta).unwrap();

        let error = mgr
            .append_presentation_at_latest_valid_turn(
                "s1",
                &[(PresentationRole::Assistant, "note".into())],
            )
            .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!mgr.presentation_path("s1").unwrap().exists());
    }

    #[test]
    fn active_lease_rejects_second_owner_until_last_clone_drops() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("s1").unwrap();
        let lease_clone = lease.clone();

        assert!(matches!(
            mgr.acquire_lease("s1"),
            Err(SessionStoreError::SessionInUse { ref id, .. }) if id == "s1"
        ));
        drop(lease);
        assert!(matches!(
            mgr.acquire_lease("s1"),
            Err(SessionStoreError::SessionInUse { .. })
        ));

        drop(lease_clone);
        mgr.acquire_lease("s1").unwrap();
    }

    #[test]
    fn the_directory_lock_rejects_a_live_owner_and_takes_over_a_dead_one() {
        // The path filesystems without advisory locks take (Android FUSE):
        // exclusive create for mutual exclusion, the owner pid to tell a
        // crashed runtime's leftover from a running one.
        let dir = tempfile::tempdir().unwrap();
        let lease = dir.path().join("s1.lease");
        let lock = take_lock_dir("s1", &lease).expect("the first owner takes the lock");
        assert!(lock.is_dir(), "the fallback lock is a directory");
        assert!(matches!(
            take_lock_dir("s1", &lease),
            Err(SessionStoreError::SessionInUse { ref id, .. }) if id == "s1"
        ));

        // A live owner keeps it.
        fs::write(lock.join("owner"), std::process::id().to_string()).unwrap();
        assert!(matches!(
            take_lock_dir("s1", &lease),
            Err(SessionStoreError::SessionInUse { .. })
        ));

        // Use a positive pid: u32::MAX casts to -1 (all processes) on macOS.
        // A pid that is gone does not: the session is free again. Only a
        // platform that can ask (unix: `/proc`) can tell a dead owner from a
        // live one; elsewhere `pid_alive` answers "alive" on purpose, because
        // the filesystems those platforms run on support `flock` and never take
        // this path at all. Asserting it there would test a road the platform
        // does not drive on.
        #[cfg(unix)]
        {
            fs::write(lock.join("owner"), i32::MAX.to_string()).unwrap();
            let taken = take_lock_dir("s1", &lease).expect("a dead owner's lock is taken over");
            assert!(taken.is_dir());
            let _ = fs::remove_dir_all(&taken);
        }
    }

    #[test]
    fn a_takeover_in_flight_stops_the_second_taker_from_deleting_the_new_lock() {
        // The bug being pinned: both takers see a dead owner, and the slower one's
        // `remove_dir_all` deletes the directory the faster one has just created —
        // so both believe they hold the session.
        let dir = tempfile::tempdir().unwrap();
        let lease = dir.path().join("s1.lease");
        let lock = take_lock_dir("s1", &lease).expect("the first owner takes the lock");

        let mut marker = lock.as_os_str().to_os_string();
        marker.push(".takeover");
        let marker = PathBuf::from(marker);

        // A takeover is in flight (its claim belongs to this live process), so a
        // second taker must decline rather than delete the directory under it.
        fs::write(&marker, std::process::id().to_string()).unwrap();
        assert!(!take_over_stale_lock_dir(&lock));
        assert!(lock.is_dir(), "the in-flight recipient's lock is untouched");
        fs::remove_file(&marker).unwrap();

        // The claim's owner died: the marker is reclaimed and the takeover proceeds.
        #[cfg(unix)]
        {
            fs::write(&marker, i32::MAX.to_string()).unwrap();
            fs::write(lock.join("owner"), i32::MAX.to_string()).unwrap();
            assert!(take_over_stale_lock_dir(&lock));
            assert!(!lock.exists(), "the stale lock is gone");
            assert!(!marker.exists(), "the reclaimed marker is cleaned up");
        }
    }

    #[test]
    fn delete_requires_the_active_session_lease() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        mgr.save_snapshot("s1", &snap(&["keep"])).unwrap();
        let lease = mgr.acquire_lease("s1").unwrap();

        assert!(matches!(
            mgr.acquire_lease("s1"),
            Err(SessionStoreError::SessionInUse { ref id, .. }) if id == "s1"
        ));
        assert!(mgr.snapshot_path("s1").unwrap().exists());

        mgr.delete(&lease).unwrap();
        assert!(!mgr.snapshot_path("s1").unwrap().exists());
    }

    #[test]
    fn gc_requires_an_unchanged_session_tree_with_every_member_idle() {
        use atomcode_kernel::session::{LoggedEvent, SessionEvent, SessionHeader};

        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        for (id, header_id, parent) in [
            ("lead", "lead", None),
            ("lead~scout.1.", "lead/scout", Some("lead".to_owned())),
        ] {
            let lease = mgr.acquire_lease(id).unwrap();
            let mut meta = SessionMeta::new(id, "/workspace", 1);
            meta.owner = StorageOwner::Native;
            meta.parent = parent;
            let mut header = SessionHeader::new(header_id);
            header.parent = meta.parent.clone();
            mgr.create_event_session(&lease, &header, &meta).unwrap();
        }
        let cutoff = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        let preview = || {
            mgr.preview_gc(&[("lead".to_owned(), 1)], cutoff)
                .remove(0)
                .unwrap()
        };
        let candidate = preview().unwrap();
        assert!(candidate.bytes > 0);
        assert!(mgr.is_event_session("lead"));
        let child = mgr.acquire_lease("lead~scout.1.").unwrap();
        assert!(preview().is_none());
        assert!(mgr.apply_gc(&candidate).unwrap().is_none());
        // A valid append after the preview invalidates the plan even if the
        // index has not recorded another turn yet.
        mgr.append_events(
            &child,
            &[LoggedEvent {
                seq: 1,
                at: 1,
                event: SessionEvent::Stopped { turn: 0 },
            }],
        )
        .unwrap();
        drop(child);
        assert!(mgr.apply_gc(&candidate).unwrap().is_none());
        assert!(mgr.is_event_session("lead"));
        assert!(mgr.is_event_session("lead~scout.1."));
        let candidate = preview().unwrap();
        assert_eq!(mgr.apply_gc(&candidate).unwrap(), Some(candidate.bytes));
        assert!(!mgr.is_event_session("lead"));
        assert!(!mgr.is_event_session("lead~scout.1."));
    }

    #[test]
    fn gc_preserves_duplicate_ids_rewind_stores_and_migration_backups() {
        use atomcode_kernel::session::SessionHeader;

        let user = tempfile::tempdir().unwrap();
        let sessions =
            SessionManager::sessions_root(&crate::ProductDirs::new(user.path(), ".atomcode"));
        let first = SessionManager::with_root(sessions.join("0123456789abcdef"));
        let second = SessionManager::with_root(sessions.join("fedcba9876543210"));
        let create = |manager: &SessionManager| {
            let lease = manager.acquire_lease("same-id").unwrap();
            let mut meta = SessionMeta::new("same-id", "/workspace", 1);
            meta.owner = StorageOwner::Native;
            manager
                .create_event_session(&lease, &SessionHeader::new("same-id"), &meta)
                .unwrap();
            lease
        };
        drop(create(&first));
        let active = create(&second);
        let rewind = user
            .path()
            .join("rewind")
            .join("fedcba9876543210")
            .join("same-id");
        fs::create_dir_all(&rewind).unwrap();
        let marker = rewind.join("atomcode-rewind-version");
        fs::write(&marker, "atomcode-rewind-v1").unwrap();
        let migrated = first.root().join("same-id.snapshot.migrated");
        fs::write(&migrated, "original backup").unwrap();

        let cutoff = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        let candidate = first
            .preview_gc(&[("same-id".into(), 1)], cutoff)
            .remove(0)
            .unwrap()
            .unwrap();
        assert_eq!(first.apply_gc(&candidate).unwrap(), Some(candidate.bytes));
        assert!(!first.is_event_session("same-id"));
        assert!(second.is_event_session(active.id()));
        assert!(marker.is_file());
        assert_eq!(fs::read_to_string(migrated).unwrap(), "original backup");
    }

    #[test]
    fn gc_preview_reads_only_the_event_header_of_large_logs() {
        use atomcode_kernel::session::SessionHeader;

        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(dir.path());
        let lease = manager.acquire_lease("large").unwrap();
        let mut meta = SessionMeta::new("large", "/workspace", 1);
        meta.owner = StorageOwner::Native;
        manager
            .create_event_session(&lease, &SessionHeader::new("large"), &meta)
            .unwrap();
        drop(lease);
        let bytes = MAX_JSONL_BYTES + 1;
        fs::OpenOptions::new()
            .write(true)
            .open(manager.events_path("large").unwrap())
            .unwrap()
            .set_len(bytes as u64)
            .unwrap();

        let cutoff = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        let mut candidates = manager.preview_gc(&[("large".into(), 1)], cutoff);
        assert!(candidates.remove(0).unwrap().unwrap().bytes > bytes as u64);
        assert!(matches!(
            manager.load_events("large"),
            Err(SessionStoreError::TooLarge { .. })
        ));
    }

    #[test]
    fn delete_removes_artifacts_dir() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        mgr.save_snapshot("s1", &snap(&["keep"])).unwrap();
        let lease = mgr.acquire_lease("s1").unwrap();
        let art = mgr.artifacts_dir("s1").unwrap();
        std::fs::create_dir_all(&art).unwrap();
        std::fs::write(art.join("deadbeefdeadbeef"), b"x").unwrap();
        assert!(art.exists());
        mgr.delete(&lease).unwrap();
        assert!(!art.exists(), "artifacts dir removed with the session");
    }

    #[test]
    fn delete_removes_the_sessions_rewind_store_in_any_bucket() {
        let user = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(user.path().to_path_buf(), ".atomcode");
        let mgr = SessionManager::with_root(SessionManager::sessions_root(&dirs).join("cwd"));
        mgr.save_snapshot("s1", &snap(&["keep"])).unwrap();
        // A session started in a subdirectory keeps its store under the
        // worktree root's bucket, not its own.
        let store = |id: &str| {
            let dir = user.path().join("rewind").join("worktree-root").join(id);
            std::fs::create_dir_all(dir.join("objects")).unwrap();
            std::fs::write(dir.join("atomcode-rewind-version"), "atomcode-rewind-v1").unwrap();
            dir
        };
        let own = store("s1");
        let other = store("s2");
        let lease = mgr.acquire_lease("s1").unwrap();
        mgr.delete(&lease).unwrap();
        assert!(!own.exists(), "the deleted session's store goes with it");
        assert!(other.exists(), "another session's store stays");
    }

    #[cfg(unix)]
    #[test]
    fn active_lease_rejects_a_symlink_lock_file() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let target = dir.path().join("target");
        std::fs::write(&target, b"do not follow").unwrap();
        symlink(&target, mgr.lease_path("s1").unwrap()).unwrap();

        assert!(matches!(
            mgr.acquire_lease("s1"),
            Err(SessionStoreError::UnsafeFile { .. })
        ));
        assert_eq!(std::fs::read(&target).unwrap(), b"do not follow");
    }

    #[test]
    fn atomic_write_leaves_no_tmp_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        mgr.save_snapshot("s1", &snap(&["x"])).unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no .tmp must survive a successful write"
        );
    }

    #[cfg(unix)]
    #[test]
    fn session_writers_create_and_repair_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        fn mode(path: &Path) -> u32 {
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        }

        let dir = tempfile::tempdir().unwrap();

        let atomic_path = dir.path().join("private.snapshot");
        atomic_write(&atomic_path, b"first").unwrap();
        assert_eq!(mode(&atomic_path), 0o600);
        std::fs::set_permissions(&atomic_path, fs::Permissions::from_mode(0o644)).unwrap();
        atomic_write(&atomic_path, b"second").unwrap();
        assert_eq!(
            mode(&atomic_path),
            0o600,
            "atomic replacement must tighten an existing session artifact"
        );

        let transcript_path = dir.path().join("private.jsonl");
        drop(open_append_file(&transcript_path).unwrap());
        assert_eq!(mode(&transcript_path), 0o600);
        std::fs::set_permissions(&transcript_path, fs::Permissions::from_mode(0o644)).unwrap();
        drop(open_append_file(&transcript_path).unwrap());
        assert_eq!(
            mode(&transcript_path),
            0o600,
            "opening an existing transcript for append must tighten it before writing"
        );

        let lock_path = dir.path().join("private.lease");
        drop(open_lock_file(&lock_path).unwrap());
        assert_eq!(mode(&lock_path), 0o600);
        std::fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();
        drop(open_lock_file(&lock_path).unwrap());
        assert_eq!(
            mode(&lock_path),
            0o600,
            "opening an existing session lock must tighten it before use"
        );
    }

    #[test]
    fn session_tokens_group_by_provider_and_model_without_relabeling_legacy_usage() {
        let mut meta = SessionMeta::new("cost", "/project", 1);
        let stat = |turn_id, usage: Vec<ModelUsageStat>, legacy_total| TurnStat {
            after_message: turn_id as usize * 2,
            position_valid: true,
            turn_id,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 1,
            total_tokens: legacy_total,
            errored: false,
            used_tokens: 0,
            ctx_window: 0,
            model_usage: usage,
        };
        meta.turn_stats.push(stat(
            1,
            vec![ModelUsageStat {
                provider_id: "provider-a".into(),
                model_id: "same-name".into(),
                tokens: TokenBreakdown {
                    input: 100,
                    output: 20,
                    cached_input: 50,
                },
            }],
            170,
        ));
        meta.turn_stats.push(stat(
            2,
            vec![ModelUsageStat {
                provider_id: "provider-b".into(),
                model_id: "same-name".into(),
                tokens: TokenBreakdown {
                    input: 10,
                    output: 0,
                    cached_input: 0,
                },
            }],
            10,
        ));
        meta.turn_stats.push(stat(3, Vec::new(), 40));

        let report = aggregate_session_cost(&meta);
        assert_eq!(report.models.len(), 2);
        assert_eq!(report.models[0].provider_id, "provider-a");
        assert_eq!(report.models[0].tokens.total(), 170);
        assert_eq!(report.models[1].provider_id, "provider-b");
        assert_eq!(report.models[1].tokens.total(), 10);
        assert_eq!(report.unattributed_tokens, 40);
        assert_eq!(report.total_tokens, 220);
    }

    #[test]
    fn legacy_model_usage_pricing_is_ignored_and_not_rewritten() {
        let source = r#"{
            "provider_id": "provider-a",
            "model_id": "model-a",
            "tokens": {"input": 10, "output": 2, "cached_input": 3},
            "pricing": {
                "input_per_million": 1.0,
                "output_per_million": 2.0,
                "cached_input_per_million": 0.5
            }
        }"#;

        let usage: ModelUsageStat = serde_json::from_str(source).unwrap();
        assert_eq!(usage.tokens.total(), 15);
        let rendered = serde_json::to_string(&usage).unwrap();
        assert!(!rendered.contains("pricing"));
        assert!(!rendered.contains("per_million"));
    }

    #[test]
    fn detached_model_usage_is_aggregated_without_changing_turn_count() {
        let mut meta = SessionMeta::new("s1", "/p", 1);
        meta.detached_model_usage.push(ModelUsageStat {
            provider_id: "fast".into(),
            model_id: "fast-model".into(),
            tokens: TokenBreakdown {
                input: 10,
                output: 2,
                cached_input: 3,
            },
        });

        let report = aggregate_session_cost(&meta);
        assert_eq!(meta.turn_count, 0);
        assert_eq!(report.total_tokens, 15);
        assert_eq!(report.models.len(), 1);
        assert_eq!(report.models[0].provider_id, "fast");
        assert_eq!(report.models[0].tokens.total(), 15);
    }

    #[test]
    fn archiving_turn_stats_preserves_attributed_and_legacy_tokens() {
        let mut meta = SessionMeta::new("archive", "/p", 1);
        meta.turn_stats.push(TurnStat {
            after_message: 2,
            position_valid: true,
            turn_id: 1,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 1,
            total_tokens: 12,
            errored: false,
            used_tokens: 0,
            ctx_window: 0,
            model_usage: vec![ModelUsageStat {
                provider_id: "p".into(),
                model_id: "m".into(),
                tokens: TokenBreakdown {
                    input: 10,
                    output: 2,
                    cached_input: 0,
                },
            }],
        });
        meta.turn_stats.push(TurnStat {
            after_message: 4,
            position_valid: true,
            turn_id: 2,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 1,
            total_tokens: 7,
            errored: false,
            used_tokens: 0,
            ctx_window: 0,
            model_usage: Vec::new(),
        });

        let archived = meta.archive_turn_stats_where(|_| true);

        assert_eq!(archived.len(), 2);
        assert!(meta.turn_stats.is_empty());
        assert_eq!(meta.detached_unattributed_tokens, 7);
        let report = aggregate_session_cost(&meta);
        assert_eq!(report.models[0].tokens.total(), 12);
        assert_eq!(report.unattributed_tokens, 7);
        assert_eq!(report.total_tokens, 19);

        merge_model_usage(
            &mut meta.detached_model_usage,
            ModelUsageStat {
                provider_id: "p".into(),
                model_id: "m".into(),
                tokens: TokenBreakdown {
                    input: 1,
                    output: 0,
                    cached_input: 0,
                },
            },
        );
        meta.detached_unattributed_tokens += 3;
        meta.remove_archived_turn_usage(&archived);
        let concurrent_only = aggregate_session_cost(&meta);
        assert_eq!(concurrent_only.models[0].tokens.total(), 1);
        assert_eq!(concurrent_only.unattributed_tokens, 3);
        assert_eq!(concurrent_only.total_tokens, 4);
    }

    #[test]
    fn resume_recovers_only_one_user_message_beyond_canonical() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let id = "recover-user-prompt";
        let lease = mgr.acquire_lease(id).unwrap();
        let canonical = snap(&["completed"]);
        let mut meta = SessionMeta::new(id, "/project", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&canonical),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        let inflight = snap(&["completed", "accepted before crash"]);
        mgr.save_inflight_snapshot(id, &inflight, true).unwrap();

        assert_eq!(
            mgr.load_native_session(id).unwrap().snapshot,
            canonical,
            "general native loads remain canonical"
        );
        assert_eq!(
            mgr.load_native_session_for_resume(&lease).unwrap(),
            (
                LoadedSession {
                    meta: mgr.read_meta(id).unwrap(),
                    snapshot: canonical,
                    presentation: PresentationFile::default(),
                },
                inflight.messages.last().cloned(),
            ),
            "the leased resume boundary returns canonical history plus a prompt to replay"
        );
    }

    #[test]
    fn resume_rejects_inflight_assistant_state() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let id = "reject-unsafe-inflight";
        let lease = mgr.acquire_lease(id).unwrap();
        let canonical = snap(&["completed"]);
        let mut meta = SessionMeta::new(id, "/project", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&canonical),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        let unsafe_inflight = SessionSnapshot::new(vec![
            Message::user("completed"),
            Message::assistant("tool round not committed", Vec::new()),
        ]);
        mgr.save_inflight_snapshot(id, &unsafe_inflight, true)
            .unwrap();

        assert_eq!(
            mgr.load_native_session_for_resume(&lease).unwrap(),
            (
                LoadedSession {
                    meta: mgr.read_meta(id).unwrap(),
                    snapshot: canonical,
                    presentation: PresentationFile::default(),
                },
                None,
            )
        );
        assert!(
            !mgr.has_inflight_snapshot(id),
            "unsafe checkpoints are cleared so they cannot shadow later resumes"
        );
    }

    #[test]
    fn stale_or_unsafe_checkpoints_do_not_claim_a_mid_turn_death() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let lease = mgr.acquire_lease("checkpoint-note").unwrap();
        let canonical = snap(&["committed"]);
        let mut meta = SessionMeta::new(lease.id(), "/project", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&canonical),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        for checkpoint in [
            canonical.clone(),
            SessionSnapshot::new(vec![
                Message::user("committed"),
                Message::assistant("uncommitted work", vec![]),
            ]),
        ] {
            mgr.save_inflight_snapshot(lease.id(), &checkpoint, true)
                .unwrap();
            let mut notes = Vec::new();
            let (loaded, pending) = mgr
                .load_native_session_for_resume_noting(&lease, &mut notes)
                .unwrap();
            assert_eq!(loaded.snapshot, canonical);
            assert!(pending.is_none());
            assert!(!mgr.has_inflight_snapshot(lease.id()));
            assert_eq!(notes.len(), 1);
            assert!(notes[0].contains("was not replayed"));
            assert!(!notes[0].contains("stopped mid-turn"));
            let mut again = Vec::new();
            mgr.load_native_session_for_resume_noting(&lease, &mut again)
                .unwrap();
            assert!(
                again.is_empty(),
                "do not repeat a cleared checkpoint notice"
            );
        }
    }

    #[test]
    fn resume_does_not_replay_after_model_processing_started() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let id = "recover-without-replay";
        let lease = mgr.acquire_lease(id).unwrap();
        let canonical = snap(&["completed"]);
        let mut meta = SessionMeta::new(id, "/project", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&canonical),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        let inflight = snap(&["completed", "possibly executed"]);
        mgr.save_inflight_snapshot_with_lease(&lease, &inflight, true)
            .unwrap();
        mgr.mark_inflight_not_replayable(id).unwrap();

        let (loaded, pending) = mgr.load_native_session_for_resume(&lease).unwrap();

        assert_eq!(loaded.snapshot, inflight);
        assert_eq!(pending, None);
    }

    #[test]
    fn a_project_marker_keeps_the_bucket_stable_across_a_folder_rename() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("proj");
        std::fs::create_dir_all(&old).unwrap();

        // No marker yet: the bucket is the plain path hash (unchanged behaviour).
        assert_eq!(
            SessionManager::project_hash(&old, &test_dirs()),
            atomcode_config::util::stable_project_hash(&old),
        );

        // Starting a session pins the project — the marker freezes the CURRENT
        // path hash, so the resolved bucket does not change.
        SessionManager::ensure_project_marker(&old, &test_dirs());
        let frozen = SessionManager::project_hash(&old, &test_dirs());
        assert_eq!(frozen, atomcode_config::util::stable_project_hash(&old));

        // Rename the folder (the marker travels inside it).
        let renamed = tmp.path().join("proj-renamed");
        std::fs::rename(&old, &renamed).unwrap();

        // The bucket is STILL the old hash — the sessions are found — even though
        // the new path hashes to something else.
        assert_eq!(
            SessionManager::project_hash(&renamed, &test_dirs()),
            frozen,
            "rename keeps the frozen bucket"
        );
        assert_ne!(
            frozen,
            atomcode_config::util::stable_project_hash(&renamed),
            "and it differs from the renamed path's own hash"
        );

        // A junk marker is ignored (falls back to the path hash).
        let junk = tmp.path().join("junk");
        std::fs::create_dir_all(junk.join(".ours").join("local")).unwrap();
        std::fs::write(junk.join(".ours").join("local").join("id"), "not-a-bucket").unwrap();
        assert_eq!(
            SessionManager::project_hash(&junk, &test_dirs()),
            atomcode_config::util::stable_project_hash(&junk),
        );
    }

    #[test]
    fn pinning_to_a_bucket_survives_the_rename_that_lost_it() {
        let tmp = tempfile::tempdir().unwrap();
        // The renamed folder: unmarked, so its bucket is its own (empty) path
        // hash — this is exactly why a resume here misses the old sessions.
        let renamed = tmp.path().join("proj-renamed");
        std::fs::create_dir_all(&renamed).unwrap();
        assert_eq!(
            SessionManager::project_hash(&renamed, &test_dirs()),
            atomcode_config::util::stable_project_hash(&renamed),
        );

        // Resuming a session whose files live under some other bucket pins the
        // folder to THAT bucket, so this and future resumes resolve to it.
        let session_bucket = "00112233445566ff".to_string();
        SessionManager::pin_project_bucket(&renamed, &test_dirs(), &session_bucket);
        assert_eq!(
            SessionManager::project_hash(&renamed, &test_dirs()),
            session_bucket
        );

        // Pinning never hijacks a folder that already has a marker.
        SessionManager::pin_project_bucket(&renamed, &test_dirs(), "ffffffffffffffff");
        assert_eq!(
            SessionManager::project_hash(&renamed, &test_dirs()),
            session_bucket,
            "a second pin does not overwrite the first"
        );

        // A junk bucket is refused outright, leaving the path-hash default.
        let fresh = tmp.path().join("fresh");
        std::fs::create_dir_all(&fresh).unwrap();
        SessionManager::pin_project_bucket(&fresh, &test_dirs(), "not-a-bucket");
        assert_eq!(
            SessionManager::project_hash(&fresh, &test_dirs()),
            atomcode_config::util::stable_project_hash(&fresh),
            "an invalid bucket writes no marker"
        );
    }

    /// The rename repair must survive the fresh start that comes first: opening
    /// the renamed folder freezes its OWN path hash into a marker before the
    /// person ever types `/resume`. That marker is not an identity to protect.
    #[test]
    fn a_marker_frozen_at_startup_does_not_block_the_rename_repair() {
        let tmp = tempfile::tempdir().unwrap();
        let renamed = tmp.path().join("proj-renamed");
        std::fs::create_dir_all(&renamed).unwrap();

        // The TUI starts here: a fresh session freezes the path hash.
        SessionManager::ensure_project_marker(&renamed, &test_dirs());
        assert_eq!(
            SessionManager::project_hash(&renamed, &test_dirs()),
            atomcode_config::util::stable_project_hash(&renamed),
        );

        // `/resume` of a session under the old bucket repins the folder to it.
        let session_bucket = "00112233445566ff";
        SessionManager::pin_project_bucket(&renamed, &test_dirs(), session_bucket);
        assert_eq!(
            SessionManager::project_hash(&renamed, &test_dirs()),
            session_bucket
        );

        // …and that deliberate pin is then what a later pin must not overwrite.
        SessionManager::pin_project_bucket(&renamed, &test_dirs(), "ffffffffffffffff");
        assert_eq!(
            SessionManager::project_hash(&renamed, &test_dirs()),
            session_bucket
        );
    }

    #[test]
    fn delete_removes_the_inflight_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let id = "delete-inflight";
        let lease = mgr.acquire_lease(id).unwrap();
        let snapshot = snap(&["accepted"]);
        let mut meta = SessionMeta::new(id, "/project", 1);
        meta.owner = StorageOwner::Native;
        mgr.commit_native_import(
            &lease,
            Some(&snapshot),
            Some(&PresentationFile::default()),
            &meta,
        )
        .unwrap();
        mgr.save_inflight_snapshot_with_lease(&lease, &snapshot, true)
            .unwrap();

        mgr.delete(&lease).unwrap();

        assert!(!mgr.has_inflight_snapshot(id));
    }

    #[test]
    fn artifacts_dir_is_sibling_of_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_root(dir.path());
        let snap = mgr.snapshot_path("abc").unwrap();
        let art = mgr.artifacts_dir("abc").unwrap();
        assert_eq!(art, snap.with_extension("artifacts"));
    }

    #[test]
    fn session_origin_defaults_manual_and_roundtrips() {
        let mut m = SessionMeta::new("s1", "/tmp/p", 0);
        assert_eq!(m.origin, SessionOrigin::Manual); // default
        m.origin = SessionOrigin::Scheduled;
        let json = serde_json::to_string(&m).unwrap();
        let back: SessionMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(back.origin, SessionOrigin::Scheduled);
        // old meta without the field → Manual
        let old = r#"{"id":"x","name":"n","working_dir":"/w","created_at":0,"updated_at":0}"#;
        let parsed: SessionMeta = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.origin, SessionOrigin::Manual);
    }

    /// Background work done for another conversation is cataloged — it opens
    /// by id — but says so, and is not among the sessions offered.
    #[test]
    fn a_delegated_session_is_cataloged_but_not_offered() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        let manager = SessionManager::with_root(&bucket);
        manager
            .write_meta(&SessionMeta::new("mine", "/project", 1))
            .unwrap();
        let mut review = SessionMeta::new("review", "/project", 2);
        review.origin = SessionOrigin::Delegated;
        manager.write_meta(&review).unwrap();

        let scan = SessionManager::scan_catalog(root.path());
        let delegated = |id: &str| {
            scan.entries
                .iter()
                .find(|entry| entry.id == id)
                .map(CatalogEntry::delegated)
        };
        assert_eq!(delegated("review"), Some(true));
        assert_eq!(delegated("mine"), Some(false));

        let mut scheduled = SessionMeta::new("hourly", "/project", 3);
        scheduled.origin = SessionOrigin::Scheduled;
        manager.write_meta(&scheduled).unwrap();
        let offered: Vec<String> = manager.list_visible().into_iter().map(|m| m.id).collect();
        assert!(offered.contains(&"mine".to_string()));
        assert!(offered.contains(&"hourly".to_string()));
        assert!(!offered.contains(&"review".to_string()));
    }
}
