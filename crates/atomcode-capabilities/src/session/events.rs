//! Sessions whose content is their event log (`docs/adr/0024`).
//!
//! The store keeps everything it had — project buckets, the catalog, leases,
//! rename, delete, fork, the metadata index, ownership checks — and swaps what a
//! session *is* from a snapshot rewritten every turn to the harness's facts,
//! appended as they are committed. A snapshot is still what several readers
//! want, so reading one projects it from the log.
//!
//! Every file of an event session is named so that a build from before this
//! format finds nothing it recognises (`docs/adr/0024` §16): the log is
//! `<id>.events`, the metadata `<id>.index`, and the sidecars drop the `.json`
//! and `.jsonl` suffixes an older scan claims. Rolling back to such a build
//! loses sight of these sessions; it never reads half of one and writes a
//! diverging history over it.
//!
//! `<id>.events` is JSON lines: a `{"header": …}` line written when the session
//! is created, then one `{"seq", "at", "event"}` record per committed fact.
//! Streamed chunks are never written — the complete message follows them
//! (`docs/adr/0024` §7) — so the numbering on disk has gaps.

use atomcode_i18n::product::{t as pt, Msg as PMsg};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use atomcode_kernel::message::{Message, Role, SessionSnapshot};
use atomcode_kernel::session::{
    derive_messages_with_meta, InjectionOrigin, LoggedEvent, NoticeKind, RewindScope, SeqNo,
    SessionEvent, SessionHeader, BASE_SESSION_FORMAT_VERSION, SESSION_FORMAT_VERSION,
    TOOL_IMAGE_SIDECAR_FORMAT_VERSION,
};

use super::manager::{
    io_at, open_append_file, open_read_file, read_regular_file_bounded, regular_file_len,
    retry_transient_file_access, SessionLease, SessionManager, SessionMeta, SessionResult,
    SessionStoreError, StorageOwner, MAX_JSONL_BYTES, MAX_JSONL_LINE_BYTES,
};
use super::transcript::TurnRecord;

/// The checkpoint observation for a single turn. An empty measured diff is
/// distinct from an unavailable capture and from an old log with no fact.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TurnFiles {
    Measured {
        files: Vec<super::FileChangeSummary>,
    },
    /// Measured, but the list was too long to keep in the log.
    Summarized(super::rewind::RewindTotals),
    Unavailable,
}

/// The largest file list one turn may leave in the log, roughly 2,500 paths.
/// The log is append-only and capped, so a repository that tracks its build
/// output would otherwise spend megabytes of it on every turn.
const MAX_TURN_FILES_BYTES: usize = 256 * 1024;

impl TurnFiles {
    const NS: &'static str = "atomcode.workspace";
    const KIND: &'static str = "turn.files.v1";

    pub fn into_event(self, session: &str, turn: u64) -> SessionEvent {
        let kept = match self {
            Self::Measured { files }
                if serde_json::to_vec(&files)
                    .map_or(true, |bytes| bytes.len() > MAX_TURN_FILES_BYTES) =>
            {
                Self::Summarized(super::rewind::RewindTotals::from_files(&files))
            }
            other => other,
        };
        let data = serde_json::json!(kept);
        SessionEvent::ExtensionFact {
            turn,
            ns: Self::NS.into(),
            fact_id: format!("workspace-files-{turn}"),
            agent: session.into(),
            origin: serde_json::json!({"source":"checkpoint"}),
            event_type: Self::KIND.into(),
            data,
        }
    }

    pub fn from_event(event: &SessionEvent) -> Option<Self> {
        match event {
            SessionEvent::ExtensionFact {
                ns,
                event_type,
                data,
                ..
            } if ns == Self::NS && event_type == Self::KIND => {
                Some(<Self as serde::Deserialize>::deserialize(data).unwrap_or(Self::Unavailable))
            }
            _ => None,
        }
    }
}

const PROMPT_PREVIEW_BYTES: u64 = 64 * 1024;
/// How much of a log [`SessionManager::logs_a_prompt`] reads before giving
/// up: room for the header and the context injected ahead of the prompt as
/// well as a prompt as large as a record can be. Each record is held to
/// `MAX_JSONL_LINE_BYTES` on its own.
const PROMPT_PROBE_BYTES: u64 = 4 * MAX_JSONL_LINE_BYTES as u64;
pub(super) const INLINE_TOOL_IMAGE_VERSION: u32 = TOOL_IMAGE_SIDECAR_FORMAT_VERSION - 1;

/// Read a log's records from the start until `preview` gives a value. Each
/// record may take up to `record_limit` bytes and all of them together up to
/// `total_limit`, so what comes before the prompt cannot eat the prompt's own
/// allowance.
fn first_prompt_in_prefix(
    path: &Path,
    record_limit: u64,
    total_limit: u64,
    mut preview: impl FnMut(&[u8], usize) -> SessionResult<Option<String>>,
) -> SessionResult<Option<String>> {
    regular_file_len(path)?;
    let file = open_read_file(path)?;
    super::manager::lock_for_reading(&file).map_err(|error| io_at(path, error))?;
    let mut reader = BufReader::new(file.take(total_limit));
    let mut line = Vec::new();
    for index in 0.. {
        line.clear();
        (&mut reader)
            .take(record_limit)
            .read_until(b'\n', &mut line)
            .map_err(|e| io_at(path, e))?;
        // A torn append or the last bytes of a read budget are not a record.
        if line.last() != Some(&b'\n') {
            break;
        }
        if !line.iter().all(u8::is_ascii_whitespace) {
            if let Some(label) = preview(&line, index)? {
                return Ok(Some(label));
            }
        }
    }
    Ok(None)
}

fn prompt_preview(text: &str) -> Option<String> {
    let words = crate::attachment_prompt::prompt_for_name(text);
    let label: String = words
        .as_deref()
        .unwrap_or(text)
        .split(|ch: char| ch.is_whitespace() || ch.is_control())
        .filter(|word| !word.is_empty())
        .flat_map(|word| std::iter::once(' ').chain(word.chars()))
        .skip(1)
        .take(60)
        .collect();
    (!label.is_empty()).then(|| label.trim_end().to_owned())
}

/// What an event log line holds.
#[derive(serde::Deserialize)]
struct Line {
    #[serde(default)]
    header: Option<SessionHeader>,
    #[serde(default)]
    seq: Option<u64>,
    #[serde(default)]
    at: u64,
    #[serde(default)]
    event: Option<serde_json::Value>,
    /// How many pictures the fact carried, when they are kept beside the log
    /// rather than in it. Absent for an ordinary fact, and for a session
    /// written before pictures moved out (whose bytes are still in the line).
    #[serde(default)]
    image_count: Option<usize>,
}

/// Ordinary IDs are unchanged. A final dot is forbidden in a logical ID,
/// but safe inside a filename (every path appends its own extension).
/// For each tilde in the flattened ID, one bit says whether it was a slash
/// (most significant first). At 128 bytes this costs at most 32 hex digits,
/// leaving room for the extension and the atomic writer's temporary suffix.
pub fn storage_id(session_id: &str) -> String {
    if !session_id.contains('/') {
        return session_id.to_owned();
    }
    const { assert!(super::manager::MAX_SESSION_ID_BYTES <= u128::BITS as usize) };
    let separators = session_id
        .bytes()
        .filter(|&b| matches!(b, b'~' | b'/'))
        .fold(0u128, |bits, b| (bits << 1) | u128::from(b == b'/'));
    format!("{}.{separators:x}.", session_id.replace('/', "~"))
}

/// Only for checking an existing log against its own header. Never use the
/// ambiguous old spelling to select a log without checking its identity.
pub(super) fn matches_storage_id(header: &SessionHeader, id: &str) -> bool {
    if let Some((parent, _)) = header.id.rsplit_once('/') {
        header.parent.as_deref() == Some(parent)
            && (storage_id(&header.id) == id || header.id.replace('/', "~") == id)
    } else {
        !id.ends_with('.') && header.id == id
    }
}

impl SessionManager {
    /// Resolve a logical member ID. Continue an old log in place, with its
    /// original lease and sidecars, only when both header and index agree.
    pub fn resolve_storage_id(&self, session: &str) -> SessionResult<String> {
        let key = storage_id(session);
        let Some((parent, _)) = session.rsplit_once('/') else {
            super::manager::validate_session_id(session)?;
            if session.contains('~')
                && self.has_event_index(session)?
                && self.read_event_header(session)?.id != session
            {
                return Err(SessionStoreError::Corrupt {
                    kind: "session events",
                    message: pt(PMsg::CapLegacyMemberOccupies {
                        session: &format!("{:?}", session),
                    })
                    .into_owned(),
                });
            }
            return Ok(key);
        };
        let legacy = session.replace('/', "~");
        let id = if self.has_event_index(&key)? {
            &key
        } else if self.has_event_index(&legacy)? {
            &legacy
        } else {
            return Ok(key);
        };
        let header = self.read_event_header(id)?;
        if id == &legacy && header.id != session && matches_storage_id(&header, id) {
            // An unrelated lead or a different delegated session owns this name.
            return Ok(key);
        }
        if header.id != session
            || !matches_storage_id(&header, id)
            || self.read_meta(id)?.parent.as_deref() != Some(parent)
        {
            return Err(SessionStoreError::Corrupt {
                kind: "session events",
                message: pt(PMsg::CapStoredIdentityNotMatch {
                    session: &format!("{:?}", session),
                })
                .into_owned(),
            });
        }
        Ok(id.clone())
    }
}

// Only presentation payloads are shortened. Sequence numbers and structural
// facts remain intact so the canonical projector still decides what is visible.
fn reference_hit(text: &str, query: &str) -> Option<usize> {
    if query.is_empty() {
        return None;
    }
    // Prefer the latest mention inside a long answer: an earlier proposal may
    // have been corrected near its end. The result still reports a partial window.
    let target = text.to_lowercase().rfind(&query.to_lowercase())?;
    let mut lowered = 0;
    for (offset, ch) in text.char_indices() {
        let width: usize = ch.to_lowercase().map(char::len_utf8).sum();
        if target < lowered + width {
            return Some(offset);
        }
        lowered += width;
    }
    None
}

fn trim_reference_payload(value: &mut serde_json::Value, clipped: &mut bool, query: &str) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, value) in fields.iter_mut() {
                if matches!(key.as_str(), "reasoning" | "reasoning_blocks" | "images") {
                    *value = if value.is_array() {
                        serde_json::json!([])
                    } else {
                        serde_json::json!("")
                    };
                } else if key == "arguments" && value.is_string() {
                    // Calls remain paired by id, but their inputs are never quoted.
                    *value = serde_json::json!("{}");
                } else if matches!(key.as_str(), "text" | "content" | "summary") {
                    if let Some(text) = value.as_str() {
                        let count = text.chars().count();
                        if count > 8000 {
                            let hit = reference_hit(text, query);
                            let excerpt: String = if let Some(hit) = hit {
                                let start = text[..hit].chars().count().saturating_sub(2000);
                                text.chars().skip(start).take(8000).collect()
                            } else if key == "summary"
                                || text.starts_with(crate::compaction::ANCHOR_SENTINEL)
                            {
                                text.chars().take(8000).collect()
                            } else {
                                text.chars().skip(count - 8000).collect()
                            };
                            *clipped = true;
                            *value = serde_json::json!(excerpt);
                        }
                    } else {
                        trim_reference_payload(value, clipped, query);
                    }
                } else {
                    trim_reference_payload(value, clipped, query);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                trim_reference_payload(item, clipped, query);
            }
        }
        _ => {}
    }
}

/// The `TooLarge` kind the reference projector reports when the retained text
/// does not fit the attachment budget. Shared so the projector and the
/// reference resolver cannot drift apart over a label.
pub(super) const REFERENCE_PROJECTION_KIND: &str = "reference projection";

impl SessionManager {
    /// Whether `id` is stored as an event log. The index is the commit point of
    /// such a session, so it is what decides.
    pub fn is_event_session(&self, id: &str) -> bool {
        self.has_event_index(id).unwrap_or(false)
    }

    // Only a missing index permits looking for a legacy key. An I/O error
    // must not send a writer to a different log.
    fn has_event_index(&self, id: &str) -> SessionResult<bool> {
        let path = self.index_path(id)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(io_at(&path, error)),
        }
    }

    /// `<id>.events`.
    pub fn events_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.path_for(id, "events")
    }

    /// `<id>.index`: an event session's metadata.
    pub fn index_path(&self, id: &str) -> SessionResult<PathBuf> {
        self.path_for(id, "index")
    }

    /// Create an event session under its lease: the log with its header first,
    /// then the index, which is when the catalog can see it. A session that
    /// already has any content is refused rather than overwritten.
    pub fn create_event_session(
        &self,
        lease: &SessionLease,
        header: &SessionHeader,
        meta: &SessionMeta,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        let id = lease.id();
        if storage_id(&header.id) != id
            || meta.id != id
            || !matches_storage_id(header, id)
            || (header.id.contains('/') && meta.parent != header.parent)
        {
            return Err(SessionStoreError::Corrupt {
                kind: "session events",
                message: pt(PMsg::CapCreatingHeaderMeta {
                    id: &format!("{:?}", id),
                    other: &format!("{:?}", header.id),
                    id3: &format!("{:?}", meta.id),
                })
                .into_owned(),
            });
        }
        if meta.owner != StorageOwner::Native {
            return Err(SessionStoreError::OwnershipConflict {
                id: id.to_string(),
                owner: meta.owner.clone(),
                operation: "create event session",
            });
        }
        let header_line = header_line(header)?;
        self.with_meta_lock(id, || {
            for existing in [
                self.index_path(id)?,
                self.events_path(id)?,
                self.path_for(id, "meta")?,
                self.path_for(id, "snapshot")?,
            ] {
                if fs::symlink_metadata(&existing).is_ok() {
                    return Err(SessionStoreError::Corrupt {
                        kind: "session events",
                        message: pt(PMsg::CapAlreadyExists {
                            existing: &existing.display().to_string(),
                        })
                        .into_owned(),
                    });
                }
            }
            super::manager::atomic_write(&self.events_path(id)?, &header_line)?;
            self.write_index_unlocked(meta, header.version)
        })
    }

    /// Append committed facts under the session's lease. Chunks are skipped.
    ///
    /// One write, under the file's exclusive lock, so records from two writers
    /// can never interleave; the lease is what keeps there being one writer.
    /// Callers allocate sequence numbers from the log they read before the
    /// write, which is safe only while that lease keeps a single writer; a
    /// second writer would need the allocation moved inside the append lock.
    pub fn append_events(&self, lease: &SessionLease, events: &[LoggedEvent]) -> SessionResult<()> {
        self.append_events_inner(lease, events, true)
    }

    /// [`Self::append_events`], optionally skipping projections for inherited
    /// facts: a fork supplies its own index and copies the parent's todo sidecar.
    /// Rebuilding todos here could resurrect calls compaction drained.
    fn append_events_inner(
        &self,
        lease: &SessionLease,
        events: &[LoggedEvent],
        project_events: bool,
    ) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        let id = lease.id();
        if !self.is_event_session(id) {
            return Err(SessionStoreError::NotFound {
                path: self.index_path(id)?,
            });
        }
        let buffer = self.encode_facts(lease, events)?;
        if buffer.is_empty() {
            return Ok(());
        }
        // Reserve the reader version after preflight and before exposing any
        // extension bytes. Keep the index -> journal lock order used by mutations.
        if holds_extension(events) {
            self.with_meta_lock(id, || self.append_encoded(id, &buffer, true))?;
        } else {
            self.append_encoded(id, &buffer, false)?;
        }
        if project_events {
            self.project_appended(id, events);
        }
        Ok(())
    }

    /// The lines `events` are stored as; pictures kept beside the log are
    /// written on the way.
    pub(super) fn encode_facts(
        &self,
        lease: &SessionLease,
        events: &[LoggedEvent],
    ) -> SessionResult<Vec<u8>> {
        let id = lease.id();
        let mut buffer = Vec::new();
        for logged in events {
            if logged.event.is_transient() {
                continue;
            }
            buffer.extend_from_slice(&record_line_with_images(logged, |images| {
                if self.read_event_header(id)?.version <= INLINE_TOOL_IMAGE_VERSION {
                    return Ok(false);
                }
                self.write_tool_images(lease, logged.seq, images.to_vec())?;
                Ok(true)
            })?);
        }
        Ok(buffer)
    }

    /// Append lines already encoded. With `extension` the caller holds the
    /// metadata lock, for the index is raised to the version that reads them.
    pub(super) fn append_encoded(
        &self,
        id: &str,
        buffer: &[u8],
        extension: bool,
    ) -> SessionResult<()> {
        let path = self.events_path(id)?;
        let mut file = retry_transient_file_access(|| open_append_file(&path))?;
        // Advisory locks where the filesystem has them, an atomic directory
        // where it does not: Android's shared storage is FUSE and answers
        // ENOSYS to `flock`, which used to fail every append.
        let _held =
            super::manager::lock_session_file(&file, &path, super::manager::META_LOCK_WAIT_TIMEOUT)
                .map_err(|e| io_at(&path, e))?;
        Self::drop_unterminated_tail(&mut file, &path)?;
        let current = usize::try_from(file.metadata().map_err(|e| io_at(&path, e))?.len())
            .unwrap_or(usize::MAX);
        let next = current.saturating_add(buffer.len());
        if next > MAX_JSONL_BYTES {
            return Err(SessionStoreError::TooLarge {
                kind: "session events",
                limit: MAX_JSONL_BYTES,
                actual: next,
            });
        }
        // The handle also carries plain write access so a torn tail can be cut
        // off; anchor the record at the end instead of trusting the cursor.
        file.seek(SeekFrom::End(0)).map_err(|e| io_at(&path, e))?;
        if extension {
            let mut meta = self.read_meta(id)?;
            if meta.format_version < atomcode_kernel::session::EXTENSION_FACT_FORMAT_VERSION {
                meta.format_version = atomcode_kernel::session::EXTENSION_FACT_FORMAT_VERSION;
                self.write_index_unlocked(&meta, meta.format_version)?;
            }
        }
        file.write_all(buffer).map_err(|e| io_at(&path, e))?;
        Ok(())
    }

    /// Bring what is derived from the log along with facts just appended. Reads
    /// the log again for an undo, so not under the metadata lock.
    pub(super) fn project_appended(&self, id: &str, events: &[LoggedEvent]) {
        self.index_session_title(id, events);
        #[cfg(feature = "tools")]
        if events.iter().any(|logged| match &logged.event {
            SessionEvent::Rewound { scope, .. } => scope.takes_back_conversation(),
            // Reconcile settled calls on interruption; undone cancellation
            // also removes the interrupted turn from the projection.
            SessionEvent::Interrupted { .. } => true,
            _ => false,
        }) {
            // Rebuild from standing turns so undo removes reverted changes,
            // while an ordinary interruption preserves the committed plan.
            if let Err(error) = self.rebuild_todo_sidecar_after_undo(id) {
                // The append itself stands: a stale sidecar is a cache problem,
                // not a reason to report the committed fact as failed.
                tracing::warn!(
                    %error,
                    session = id,
                    "todo sidecar could not follow a rewind; the log append stands"
                );
            }
        }
    }

    /// Append one fact whose sequence number is allocated under the log's write
    /// lock.
    ///
    /// `build` runs while the lock is held so it can record the exact sequence,
    /// and `commit` runs under the same lock once the record is serialized and
    /// the log has room for it, immediately before the bytes are written. A
    /// failed `build`, a record that cannot be serialized or a full log thus
    /// writes nothing before `commit`: a caller persisting a retry marker there
    /// never leaves one naming a fact this call decided not to write. A `commit`
    /// that fails leaves the log untouched; a write that fails after it leaves
    /// the caller's marker to be reconciled against the log.
    ///
    /// `floor` is the highest sequence the caller's read of this log already
    /// saw. The allocation is one past the later of it and the file's last
    /// record, so a log whose tail is not its maximum — one an earlier build
    /// appended out of order — is still never given a sequence it already
    /// holds. The two agree for every log written in increasing order, which is
    /// every log this store writes.
    pub(super) fn append_event_allocating<F, C>(
        &self,
        lease: &SessionLease,
        floor: SeqNo,
        build: F,
        commit: C,
    ) -> SessionResult<()>
    where
        F: FnOnce(SeqNo) -> SessionResult<LoggedEvent>,
        C: FnOnce(SeqNo) -> SessionResult<()>,
    {
        self.validate_active_lease(lease)?;
        let id = lease.id();
        if !self.is_event_session(id) {
            return Err(SessionStoreError::NotFound {
                path: self.index_path(id)?,
            });
        }
        let path = self.events_path(id)?;
        let mut file = retry_transient_file_access(|| open_append_file(&path))?;
        // The same directory fallback as the append above: a filesystem that
        // refuses advisory locks altogether (Android's FUSE answers ENOSYS)
        // must not fail every event write.
        let _held =
            super::manager::lock_session_file(&file, &path, super::manager::META_LOCK_WAIT_TIMEOUT)
                .map_err(|e| io_at(&path, e))?;
        // The same handle reads and writes: Windows locks are mandatory, so a
        // second handle could not read the region this one has locked. An
        // append that never completed is cut off first, so the allocation and
        // the write both see the log a reader would.
        Self::drop_unterminated_tail(&mut file, &path)?;
        let next = Self::last_recorded_seq(&mut file, &path)?
            .unwrap_or(0)
            .max(floor)
            .saturating_add(1);
        let event = build(next)?;
        let buffer = record_line_with_images(&event, |images| {
            file.seek(SeekFrom::Start(0))
                .map_err(|error| io_at(&path, error))?;
            if read_event_header_from(&mut file, &path)?.version <= INLINE_TOOL_IMAGE_VERSION {
                return Ok(false);
            }
            self.write_tool_images(lease, event.seq, images.to_vec())?;
            Ok(true)
        })?;
        let current = usize::try_from(file.metadata().map_err(|e| io_at(&path, e))?.len())
            .unwrap_or(usize::MAX);
        let next_len = current.saturating_add(buffer.len());
        if next_len > MAX_JSONL_BYTES {
            return Err(SessionStoreError::TooLarge {
                kind: "session events",
                limit: MAX_JSONL_BYTES,
                actual: next_len,
            });
        }
        commit(next)?;
        // The handle also carries plain write access so a torn tail can be cut
        // off; anchor the record at the end instead of trusting the cursor.
        file.seek(SeekFrom::End(0)).map_err(|e| io_at(&path, e))?;
        file.write_all(&buffer).map_err(|e| io_at(&path, e))?;
        drop(file);
        self.index_session_title(id, std::slice::from_ref(&event));
        Ok(())
    }

    /// Cut off a final line that no write completed.
    ///
    /// Every record this store appends ends with a newline, written in the same
    /// buffer, so a last line without one is the prefix a failed `write_all`
    /// left behind — not a fact. Readers skip it (see `read_event_log_bounded`);
    /// appends remove it here, under the log's exclusive lock, so the next
    /// record is not glued onto its prefix. A file with no complete line at all
    /// (a torn header) is refused: there is nothing sound to append behind.
    fn drop_unterminated_tail(file: &mut fs::File, path: &Path) -> SessionResult<()> {
        let len = file.metadata().map_err(|error| io_at(path, error))?.len();
        if len == 0 {
            return Ok(());
        }
        let mut buffer = Vec::new();
        read_log_window(file, path, len - 1, len, &mut buffer)?;
        if buffer.first() == Some(&b'\n') {
            return Ok(());
        }
        // The newline that ends the last complete line is within one widest
        // record of the end: the residue is the prefix of a single record, and
        // a record this store writes never exceeds `MAX_JSONL_LINE_BYTES`.
        let start = len.saturating_sub((MAX_JSONL_LINE_BYTES as u64).saturating_add(1));
        read_log_window(file, path, start, len, &mut buffer)?;
        let Some(position) = buffer.iter().rposition(|byte| *byte == b'\n') else {
            return Err(SessionStoreError::Corrupt {
                kind: "session events",
                message: pt(PMsg::CapUnreadableLastRecord {
                    path: &path.display().to_string(),
                })
                .into_owned(),
            });
        };
        let keep = start + position as u64 + 1;
        file.set_len(keep).map_err(|error| io_at(path, error))?;
        // `set_len` leaves the cursor where it was; on Windows the handle now
        // also carries plain write access, so the next write follows the cursor
        // instead of always appending. Put it back at the new end.
        file.seek(SeekFrom::Start(keep))
            .map_err(|error| io_at(path, error))?;
        Ok(())
    }

    /// The last fact's sequence in the log, read from its tail through the
    /// locked append handle. `None` for a log with only its header (or nothing).
    ///
    /// The last record, not the maximum: [`Self::append_event_allocating`]
    /// raises it to the caller's floor, which is what covers a log an earlier
    /// build appended out of order.
    ///
    /// Trailing blank lines are skipped the way the reader skips them
    /// ([`Self::read_event_log_bounded`]): a log that ends with one still ends
    /// with the record above it, and treating that blank line as the record
    /// would refuse to allocate for a log that reads back fine.
    ///
    /// The lock is held for the whole scan, into one buffer that is reused: the
    /// tail window holds every record an append writes, so a normal log pays one
    /// read and parses the line where it was read. A record wider than the
    /// window — or a tail buried under more blank bytes than one — takes a
    /// second read, of the widest line this store writes
    /// ([`MAX_JSONL_LINE_BYTES`]), which covers it without keeping every window
    /// alive or joining copies. A tail without a line boundary within that
    /// bound is not a line this store wrote.
    fn last_recorded_seq(file: &mut fs::File, path: &Path) -> SessionResult<Option<SeqNo>> {
        #[derive(serde::Deserialize)]
        struct SeqRecord {
            #[serde(default)]
            seq: Option<SeqNo>,
        }

        let len = file.metadata().map_err(|error| io_at(path, error))?.len();
        if len == 0 {
            return Ok(None);
        }
        let corrupt = || SessionStoreError::Corrupt {
            kind: "session events",
            message: pt(PMsg::CapUnreadableLastRecord {
                path: &path.display().to_string(),
            })
            .into_owned(),
        };
        let parse = |line: &[u8]| {
            serde_json::from_slice::<SeqRecord>(line)
                .map(|record| record.seq)
                .map_err(|_| corrupt())
        };

        // `end` is the position just past the last non-blank byte. Only blanks
        // leave it at the window's start.
        let mut buffer = Vec::new();
        let mut start = len.saturating_sub(TAIL_WINDOW);
        read_log_window(file, path, start, len, &mut buffer)?;
        let mut end = start + trimmed_len(&buffer) as u64;
        if end == 0 {
            return Ok(None);
        }
        if !buffer[..(end - start) as usize].contains(&b'\n') && start > 0 {
            // No line boundary in the window: the last record is wider than it,
            // or the window is all blanks and the record ends before it. Either
            // way the boundary it follows is within one widest line of the end.
            start = len.saturating_sub((MAX_JSONL_LINE_BYTES as u64).saturating_add(1));
            read_log_window(file, path, start, len, &mut buffer)?;
            end = start + trimmed_len(&buffer) as u64;
        }
        if end == start {
            // Blanks all the way back to the start of the file: no record, like
            // an empty log. Anywhere else, the tail is wider than this store
            // writes.
            return if start == 0 { Ok(None) } else { Err(corrupt()) };
        }
        let used = (end - start) as usize;
        let line = match buffer[..used].iter().rposition(|byte| *byte == b'\n') {
            Some(position) => &buffer[position + 1..used],
            // The log's first line is a header, not a record: `seq` stays
            // `None`, and the caller allocates from its own floor.
            None if start == 0 => &buffer[..used],
            None => return Err(corrupt()),
        };
        parse(line)
    }

    /// Rebuild the todo sidecar from the log after a rewind or a cancelled-and-
    /// undone turn.
    ///
    /// The sidecar is the model's list once compaction has drained the
    /// transcript's calls. An undo takes those calls out of the projection but
    /// leaves the facts in the log, so folding the standing turns here is the
    /// only way the cache can agree with what the model is about to be shown.
    #[cfg(feature = "tools")]
    fn rebuild_todo_sidecar_after_undo(&self, id: &str) -> SessionResult<()> {
        use crate::tools::todo::{
            apply_todo_action, is_todo_call, is_todo_plan, reduce_todos, TodoItem, TodoStatus,
        };

        let events = self.load_events(id)?;
        let undone = atomcode_kernel::session::undone_turns(&events);

        // Interruptions preserve standing plans. Only rewound turns are excluded.
        // A result answers the nearest earlier call with its id that no earlier
        // result has settled — the same association the transcript fold makes by
        // message order. A result never reaches back past the last call its id
        // settled, so a duplicated or late failure cannot take back a call a
        // success already answered. Every call is a candidate (a non-todo call
        // can be the one a result answers); only todo calls join the fold.
        let mut calls: Vec<(u64, u32, u32, &str, &str)> = Vec::new();
        let mut last_settled: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        // Per id, the calls a result has not settled yet, newest last. A result
        // pops the nearest one in constant time; rescanning the prefix made a
        // long session's association quadratic.
        let mut pending: std::collections::HashMap<&str, Vec<(usize, Option<usize>)>> =
            std::collections::HashMap::new();
        let mut failed: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let mut candidate = 0usize;
        for logged in &events {
            if undone.contains(&logged.event.turn()) {
                continue;
            }
            match &logged.event {
                SessionEvent::AssistantMessage {
                    turn,
                    round,
                    tool_calls,
                    ..
                } => {
                    for (call_index, call) in tool_calls.iter().enumerate() {
                        let todo = is_todo_call(&call.name).then(|| {
                            calls.push((
                                *turn,
                                *round,
                                u32::try_from(call_index).unwrap_or(u32::MAX),
                                call.name.as_str(),
                                call.arguments.as_str(),
                            ));
                            calls.len() - 1
                        });
                        pending
                            .entry(call.id.as_str())
                            .or_default()
                            .push((candidate, todo));
                        candidate += 1;
                    }
                }
                SessionEvent::ToolResultLogged {
                    call_id, is_error, ..
                } => {
                    let Some(open) = pending.get_mut(call_id.as_str()) else {
                        continue;
                    };
                    let Some((position, todo)) = open.last().copied() else {
                        continue;
                    };
                    if last_settled
                        .get(call_id.as_str())
                        .is_some_and(|last| position < *last)
                    {
                        // The nearest unsettled call is older than the last one
                        // this id settled: a late duplicate, not its answer.
                        continue;
                    }
                    open.pop();
                    last_settled.insert(call_id.as_str(), position);
                    if *is_error {
                        if let Some(todo) = todo {
                            failed.insert(todo);
                        }
                    }
                }
                _ => {}
            }
        }
        if !failed.is_empty() {
            calls = calls
                .into_iter()
                .enumerate()
                .filter(|(position, _)| !failed.contains(position))
                .map(|(_, call)| call)
                .collect();
        }

        let has_plan = calls
            .iter()
            .any(|(_, _, _, _, arguments)| is_todo_plan(arguments));
        // A converted session's plan can live only in the sidecar: compaction
        // removed it from the snapshot the log was built from, so no full-plan
        // call exists anywhere in this log. Its *increments* are still log
        // facts, so an undo of the turn they were made in must be able to take
        // them back — from the baseline written beside the aggregate.
        let had_plan_in_log = events.iter().any(|logged| match &logged.event {
            SessionEvent::AssistantMessage { tool_calls, .. } => tool_calls
                .iter()
                .any(|call| is_todo_call(&call.name) && is_todo_plan(&call.arguments)),
            _ => false,
        });
        let existing = match self.read_todo_sidecar(id) {
            Ok(sidecar) => sidecar,
            // An unreadable sidecar is not evidence that its plan is gone.
            Err(_) if !has_plan => return Ok(()),
            Err(_) => None,
        };
        // A sidecar remains a valid baseline unless its reflected turn was undone.
        let stands = existing.as_ref().is_some_and(|sidecar| {
            sidecar
                .through
                .is_none_or(|through| !undone.contains(&through.turn))
        });

        // The list before the reflected calls, unless it came from a plan that was
        // taken back too: a turn writes the sidecar at each of its calls and again
        // when it ends, so its own plan becomes the baseline of its last write.
        // Without that plan in the log the baseline is the only copy, and stays.
        let baseline = existing
            .as_ref()
            .and_then(|sidecar| sidecar.baseline.as_ref())
            .filter(|baseline| {
                !had_plan_in_log
                    || baseline
                        .through
                        .is_none_or(|through| !undone.contains(&through.turn))
            });

        let to_items = |items: &[super::manager::TodoSidecarItem]| -> Vec<TodoItem> {
            items
                .iter()
                .map(|item| TodoItem {
                    content: item.content.clone(),
                    status: match item.status.as_str() {
                        "in_progress" => TodoStatus::InProgress,
                        "completed" => TodoStatus::Completed,
                        _ => TodoStatus::Pending,
                    },
                })
                .collect()
        };
        let mut items: Vec<TodoItem> = Vec::new();
        let mut through: Option<super::manager::TodoCallPosition> = None;
        let mut legacy_baseline = false;
        let mut sources: Vec<u64> = Vec::new();
        if has_plan {
            // A full plan in the standing log is authoritative; fold from empty.
            items = reduce_todos(
                calls
                    .iter()
                    .map(|(_, _, _, name, arguments)| (*name, *arguments)),
            );
            through =
                calls.last().map(
                    |(turn, round, index, _, _)| super::manager::TodoCallPosition {
                        turn: *turn,
                        round: *round,
                        index: *index,
                    },
                );
            sources = crate::tools::todo_sources::source_plan(&events).source_seqs;
        } else {
            if stands {
                if let Some(sidecar) = existing.as_ref() {
                    items = to_items(&sidecar.todos);
                    through = sidecar.through;
                    legacy_baseline = sidecar.through.is_none();
                    sources = sidecar.source_seqs.clone();
                }
            } else if let Some(recover) = baseline {
                // The plan is gone from the log, but the increment the undo
                // took back is not the plan: start where the list stood before
                // it and lay the standing calls over that.
                items = to_items(&recover.todos);
                through = recover.through;
                legacy_baseline = recover.through.is_none();
                sources = existing
                    .as_ref()
                    .map(|sidecar| sidecar.source_seqs.clone())
                    .unwrap_or_default();
            } else if had_plan_in_log {
                // The log held the plan and the undo took it back: the list
                // goes with it, and so do its sources.
            } else if let Some(sidecar) = existing.as_ref() {
                // A sidecar written before baselines existed: the aggregate is
                // all there is, so keep it rather than drop the only plan.
                items = to_items(&sidecar.todos);
                through = sidecar.through;
                legacy_baseline = sidecar.through.is_none();
                sources = sidecar.source_seqs.clone();
            }
            // A sidecar written before positions existed cannot say which calls
            // it already reflects. Align it once: replay the calls and keep the
            // first prefix whose fold equals the sidecar's own list. Calls
            // after that prefix are facts it has not seen — including a call
            // that merely folds to the same list (a no-op update) and an `add`
            // whose content repeats an older task, which the old
            // anywhere-in-the-list match used to swallow. When no prefix
            // matches (a converted session whose plan was never in this log),
            // fall back to the longest suffix of the sidecar's own list that is
            // also a run of leading `add` calls: those are the adds it already
            // reflects. The run is captured before the replay because the calls
            // below extend the list: a repeat of a task this rebuild just added
            // is a new fact, not the reflected one. And only that leading run
            // is eligible — once a different add is applied the sidecar's tail
            // is behind it, so a later repeat of the old tail is new too.
            fn same_items(left: &[TodoItem], right: &[TodoItem]) -> bool {
                left.len() == right.len()
                    && left
                        .iter()
                        .zip(right)
                        .all(|(a, b)| a.content.trim() == b.content.trim() && a.status == b.status)
            }
            /// The content of an `add` action, when the call is one.
            fn added_content(arguments: &str) -> Option<String> {
                let value = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
                if value.get("action").and_then(|action| action.as_str()) != Some("add") {
                    return None;
                }
                let content = value.get("content").and_then(|content| content.as_str())?;
                let content = content.trim();
                (!content.is_empty()).then(|| content.to_string())
            }
            let mut start = 0;
            if legacy_baseline {
                // This path only runs when the log holds no full plan at all
                // (`has_plan` is false), so every call is an action: fold them
                // in one pass. Re-folding every prefix made this alignment
                // quadratic in the calls of a long session.
                let mut folded: Vec<TodoItem> = Vec::new();
                for (count, (_, _, _, _, arguments)) in calls.iter().enumerate() {
                    apply_todo_action(&mut folded, arguments);
                    if same_items(&folded, &items) {
                        // The sidecar first reached this state here. Anything
                        // after it is replayed below, including calls that fold
                        // back to the same list; they are facts the sidecar had
                        // not seen.
                        start = count + 1;
                        break;
                    }
                }
                if start > 0 {
                    let (turn, round, index, _, _) = calls[start - 1];
                    through = Some(super::manager::TodoCallPosition { turn, round, index });
                }
            }
            let tail_only = start == 0 && legacy_baseline;
            // The adds the sidecar's tail already reflects: the longest prefix
            // of the add calls that is also a suffix of its list. The suffix
            // is read before the replay below extends the list, so a repeat of
            // a task this rebuild adds later stays a new fact.
            let reflected_adds: Vec<String> = if tail_only {
                fn longest_prefix_that_suffixes(pattern: &[&str], text: &[&str]) -> usize {
                    if pattern.is_empty() {
                        return 0;
                    }
                    let mut pi = vec![0usize; pattern.len()];
                    for i in 1..pattern.len() {
                        let mut j = pi[i - 1];
                        while j > 0 && pattern[i] != pattern[j] {
                            j = pi[j - 1];
                        }
                        if pattern[i] == pattern[j] {
                            j += 1;
                        }
                        pi[i] = j;
                    }
                    let mut state = 0;
                    for (index, &word) in text.iter().enumerate() {
                        while state > 0 && word != pattern[state] {
                            state = pi[state - 1];
                        }
                        if word == pattern[state] {
                            state += 1;
                        }
                        if state == pattern.len() {
                            if index + 1 == text.len() {
                                return pattern.len();
                            }
                            state = pi[state - 1];
                        }
                    }
                    state
                }
                // Only consecutive leading adds can be reflected by the old
                // tail. Looking past an update can falsely match a longer suffix
                // and discard a new add before replay reaches that update.
                let added: Vec<String> = calls
                    .iter()
                    .map_while(|(_, _, _, _, arguments)| added_content(arguments))
                    .collect();
                let pattern: Vec<&str> = added.iter().map(String::as_str).collect();
                let text: Vec<&str> = items.iter().map(|item| item.content.trim()).collect();
                let matched = longest_prefix_that_suffixes(&pattern, &text);
                added[..matched].to_vec()
            } else {
                Vec::new()
            };
            let mut reflected_next = 0;
            for (turn, round, index, _, arguments) in &calls[start..] {
                let position = super::manager::TodoCallPosition {
                    turn: *turn,
                    round: *round,
                    index: *index,
                };
                if through.is_some_and(|current| position <= current) {
                    continue;
                }
                if let Some(expected) = reflected_adds.get(reflected_next) {
                    if let Some(content) = added_content(arguments) {
                        if expected == &content {
                            reflected_next += 1;
                            through = Some(position);
                            continue;
                        }
                        // The reflected run ended before this add; it and every
                        // later one are new facts.
                        reflected_next = reflected_adds.len();
                    } else {
                        // A non-add fact this rebuild applies ends the run:
                        // the sidecar's tail no longer names the next
                        // reflected add, so a later add is a new fact too.
                        reflected_next = reflected_adds.len();
                    }
                }
                apply_todo_action(&mut items, arguments);
                through = Some(position);
            }
        }

        if items.is_empty() && through.is_none() && !has_plan {
            let Some(_sidecar) = existing.as_ref() else {
                return Ok(());
            };
            if stands {
                // The list stood and no call changed it; there is nothing to
                // rewrite.
                return Ok(());
            }
            // The log holds the plan this sidecar cached and took it back
            // (an undone through turn); write the empty
            // list so the cache agrees.
        }

        if sources.len() > 4 || sources.contains(&0) {
            sources.clear();
        }
        // The state this rebuild recovered from is still the furthest one a
        // later undo can reach; keep it. A plan the log held and took back must
        // not leave its baseline behind to be resurrected.
        let baseline = if !has_plan && !stands && had_plan_in_log {
            None
        } else {
            existing
                .as_ref()
                .and_then(|sidecar| sidecar.baseline.clone())
        };
        let todos: Vec<super::manager::TodoSidecarItem> = items
            .into_iter()
            .map(|item| super::manager::TodoSidecarItem {
                content: item.content,
                status: match item.status {
                    TodoStatus::Pending => "pending",
                    TodoStatus::InProgress => "in_progress",
                    TodoStatus::Completed => "completed",
                }
                .to_string(),
            })
            .collect();
        // `message_count` is the conversation size this list was written against,
        // so it must be the projection, not a raw event count. Rewinds are rare;
        // one projection here is cheaper than a marker with the wrong meaning.
        let message_count = atomcode_kernel::session::derive_messages(&events).len();
        self.write_todo_sidecar_full(id, &todos, message_count, through, &sources, baseline)
    }

    /// Project the log's name into the catalog. A classic-screen rename can
    /// also update the index directly, so a background title must preserve it.
    /// The log remains authoritative if this best-effort projection fails.
    fn index_session_title(&self, id: &str, events: &[LoggedEvent]) {
        let Some((title, user_set)) = events
            .iter()
            .filter_map(|logged| match &logged.event {
                SessionEvent::Titled {
                    title, user_set, ..
                } if !title.trim().is_empty() => Some((title.trim(), *user_set)),
                _ => None,
            })
            .max_by_key(|(_, user_set)| *user_set)
        else {
            return;
        };
        let _ = self.update_meta(id, |meta| {
            if user_set || !meta.user_renamed {
                meta.name = title.to_owned();
                meta.user_renamed = user_set;
                meta.ai_named |= !user_set;
                meta.name_unlogged = false;
            }
        });
    }

    /// The header an event session was created with.
    pub fn read_event_header(&self, id: &str) -> SessionResult<SessionHeader> {
        let path = self.events_path(id)?;
        read_event_header_from(open_read_file(&path)?, &path)
    }

    /// Every stored fact of an event session, in file order.
    pub fn load_events(&self, id: &str) -> SessionResult<Vec<LoggedEvent>> {
        self.load_events_bounded(id, MAX_JSONL_BYTES)
    }

    /// Read the log with a caller-specific byte ceiling, including growth while reading.
    pub fn load_events_bounded(&self, id: &str, limit: usize) -> SessionResult<Vec<LoggedEvent>> {
        Ok(self.read_event_log_bounded(id, limit)?.1)
    }

    /// A short display label from the first prompt recorded for an unnamed
    /// session, including a turn that never finished. Reads only a log prefix.
    pub fn first_prompt_preview(&self, id: &str) -> SessionResult<Option<String>> {
        let preview = if self.is_event_session(id) {
            self.first_event_prompt_preview(id)?
        } else {
            first_prompt_in_prefix(
                &self.jsonl_path(id)?,
                PROMPT_PREVIEW_BYTES,
                PROMPT_PREVIEW_BYTES,
                |raw, _| {
                    let record: TurnRecord = super::manager::deserialize(raw, "transcript record")?;
                    if record.v > super::transcript::RECORD_VERSION {
                        return Err(SessionStoreError::FutureSchema {
                            kind: "transcript record",
                            found: record.v,
                            supported: super::transcript::RECORD_VERSION,
                        });
                    }
                    Ok(prompt_preview(&record.user))
                },
            )?
        };
        let Some(preview) = preview else {
            return Ok(None);
        };
        let meta = self.read_meta(id)?;
        Ok((!meta.user_renamed
            && !meta.ai_named
            && !meta.needs_newer_version()
            && (meta.name.trim().is_empty() || SessionMeta::name_needs_fallback(&meta.name, id)))
        .then_some(preview))
    }

    fn first_event_prompt_preview(&self, id: &str) -> SessionResult<Option<String>> {
        self.first_event_prompt(
            id,
            PROMPT_PREVIEW_BYTES,
            PROMPT_PREVIEW_BYTES,
            prompt_preview,
        )
    }

    /// Whether the log records a prompt, including one whose turn never
    /// committed. The index counts messages only when a turn commits, so a
    /// first turn cut off by a crash leaves a conversation the index calls
    /// empty (#1851); this is how a reader tells that apart from a session
    /// nothing was said in. A picture-only prompt counts. Reads up to the
    /// first prompt: any record up to the size a record can be, and at most
    /// [`PROMPT_PROBE_BYTES`] in all.
    ///
    /// An `Io` error (the writer holds the log, a read failed) means "cannot
    /// tell now", not "no prompt"; the caller decides what to do with that.
    pub fn logs_a_prompt(&self, id: &str) -> SessionResult<bool> {
        Ok(self
            .first_event_prompt(id, MAX_JSONL_LINE_BYTES as u64, PROMPT_PROBE_BYTES, |_| {
                Some(String::new())
            })?
            .is_some())
    }

    /// The first prompt in an event log for which `pick` gives a value.
    fn first_event_prompt(
        &self,
        id: &str,
        record_limit: u64,
        total_limit: u64,
        pick: impl Fn(&str) -> Option<String>,
    ) -> SessionResult<Option<String>> {
        let path = self.events_path(id)?;
        let mut header = None;
        first_prompt_in_prefix(&path, record_limit, total_limit, |raw, index| {
            let line: Line = super::manager::deserialize(raw, "session events")?;
            if let Some(found) = line.header {
                if found.version > SESSION_FORMAT_VERSION {
                    return Err(SessionStoreError::FutureSchema {
                        kind: "session events",
                        found: found.version,
                        supported: SESSION_FORMAT_VERSION,
                    });
                }
                if header.is_none() && matches_storage_id(&found, id) {
                    header = Some(found);
                    return Ok(None);
                }
            } else if let (Some(header), Some(_), Some(event)) = (&header, line.seq, line.event) {
                return match event_of(event, &path, index, Some(header))? {
                    SessionEvent::UserMessage { text, .. } => Ok(pick(&text)),
                    _ => Ok(None),
                };
            }
            Err(SessionStoreError::Corrupt {
                kind: "session events",
                message: pt(PMsg::CapInvalidPreviewRecord {
                    path: &path.display().to_string(),
                    index: &(index + 1).to_string(),
                })
                .into_owned(),
            })
        })
    }

    /// The conversation an event session's log projects to, as a snapshot.
    ///
    /// Messages only: the system prompt is assembled per request and was never
    /// a fact.
    pub fn project_snapshot(&self, id: &str) -> SessionResult<SessionSnapshot> {
        self.project_snapshot_bounded(id, MAX_JSONL_BYTES)
    }

    pub(super) fn project_snapshot_bounded(
        &self,
        id: &str,
        limit: usize,
    ) -> SessionResult<SessionSnapshot> {
        Ok(snapshot_of(&self.read_event_log_bounded(id, limit)?.1))
    }

    /// Read-only reference projection. Scan with the store's line/file guards,
    /// retain bounded text, and use the canonical projector for rewind/compaction.
    pub(super) fn reference_projection(
        &self,
        id: &str,
        retained_limit: usize,
    ) -> SessionResult<(SessionMeta, Vec<(Message, bool)>, bool, Option<u64>)> {
        self.reference_projection_query(id, retained_limit, "", false)
    }

    pub(super) fn reference_projection_query(
        &self,
        id: &str,
        retained_limit: usize,
        query: &str,
        historical: bool,
    ) -> SessionResult<(SessionMeta, Vec<(Message, bool)>, bool, Option<u64>)> {
        let meta = self.read_meta(id)?;
        if meta.needs_newer_version() {
            return Err(SessionStoreError::FutureSchema {
                kind: "session events",
                found: meta.format_version,
                supported: SESSION_FORMAT_VERSION,
            });
        }
        if meta.owner != StorageOwner::Native {
            return Err(SessionStoreError::OwnershipConflict {
                id: id.into(),
                owner: meta.owner,
                operation: "reference session",
            });
        }
        if !self.is_event_session(id) {
            if historical {
                return Err(SessionStoreError::Corrupt {
                    kind: "session reference",
                    message: "raw history is unavailable for an unmigrated snapshot".into(),
                });
            }
            let loaded = self.load_native_session_bounded(id, retained_limit)?;
            return Ok((
                loaded.meta,
                loaded
                    .snapshot
                    .messages
                    .into_iter()
                    .map(|m| (m, false))
                    .collect(),
                false,
                None,
            ));
        }
        let path = self.events_path(id)?;
        let mut header = None;
        let mut events = Vec::new();
        let mut retained = 0usize;
        let mut clipped = false;
        let mut index = 0usize;
        super::manager::for_each_jsonl_line_limited(&path, 64 * 1024 * 1024, true, |raw| {
            index += 1;
            if raw.iter().all(u8::is_ascii_whitespace) {
                return Ok(());
            }
            let line: Line =
                serde_json::from_slice(raw).map_err(|e| SessionStoreError::Corrupt {
                    kind: "session events",
                    message: format!("{}:{index}: {e}", path.display()),
                })?;
            if let Some(found) = line.header {
                if header.is_some() || !events.is_empty() || !matches_storage_id(&found, id) {
                    return Err(SessionStoreError::Corrupt {
                        kind: "session events",
                        message: "invalid reference session header".into(),
                    });
                }
                if found.version > SESSION_FORMAT_VERSION {
                    return Err(SessionStoreError::FutureSchema {
                        kind: "session events",
                        found: found.version,
                        supported: SESSION_FORMAT_VERSION,
                    });
                }
                header = Some(found);
                return Ok(());
            }
            let (Some(seq), Some(value)) = (line.seq, line.event) else {
                return Err(SessionStoreError::Corrupt {
                    kind: "session events",
                    message: "not an event record".into(),
                });
            };
            if header.is_none()
                || events
                    .last()
                    .is_some_and(|last: &LoggedEvent| last.seq >= seq)
            {
                return Err(SessionStoreError::Corrupt {
                    kind: "session events",
                    message: "missing header or non-increasing sequence".into(),
                });
            }
            // Validate before trimming, and count the canonical event representation:
            // ignored fields and omitted serde defaults must not change the budget.
            let event = event_of(value, &path, index - 1, header.as_ref())?;
            let mut value =
                serde_json::to_value(event).map_err(|error| SessionStoreError::Corrupt {
                    kind: "session events",
                    message: error.to_string(),
                })?;
            trim_reference_payload(&mut value, &mut clipped, query);
            retained = retained
                .saturating_add(serialized_len(&value)?)
                .saturating_add(64);
            if retained > retained_limit {
                return Err(SessionStoreError::TooLarge {
                    kind: REFERENCE_PROJECTION_KIND,
                    limit: retained_limit,
                    actual: retained,
                });
            }
            let event = event_of(value, &path, index - 1, header.as_ref())?;
            events.push(LoggedEvent {
                seq,
                at: line.at,
                event,
            });
            Ok(())
        })?;
        if header.is_none() {
            return Err(SessionStoreError::Corrupt {
                kind: "session events",
                message: "missing session header".into(),
            });
        }
        let captured_through_seq = events.last().map(|e| e.seq);
        if historical {
            let messages = events
                .iter()
                .filter_map(|logged| match &logged.event {
                    SessionEvent::UserMessage { text, .. } => Some((Message::user(text), false)),
                    SessionEvent::AssistantMessage { text, .. } => {
                        Some((Message::assistant(text, vec![]), false))
                    }
                    _ => None,
                })
                .collect();
            return Ok((meta, messages, clipped, captured_through_seq));
        }
        let messages = atomcode_kernel::session::derive_traced(&events)
            .into_iter()
            .map(|traced| {
                let summary = matches!(
                    traced.source,
                    atomcode_kernel::session::Provenance::Summary(_)
                );
                (traced.message, summary)
            })
            .collect();
        Ok((meta, messages, clipped, captured_through_seq))
    }

    pub(super) fn read_event_log_bounded(
        &self,
        id: &str,
        limit: usize,
    ) -> SessionResult<(Option<SessionHeader>, Vec<LoggedEvent>)> {
        let path = self.events_path(id)?;
        let bytes = read_regular_file_bounded(&path, "session events", limit.min(MAX_JSONL_BYTES))?;
        // A failed append can leave the prefix of a record at the end, without
        // the newline that terminates every line this store writes. It is not a
        // fact: reading it as one would turn a single failed write into a
        // session that can never be opened or resumed. The next append cuts it
        // off (see `drop_unterminated_tail`).
        let complete = if bytes.last().is_none_or(|byte| *byte == b'\n') {
            &bytes[..]
        } else {
            bytes
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(&bytes[..0], |position| &bytes[..=position])
        };
        let mut header = None;
        let mut events = Vec::new();
        for (index, raw) in complete.split(|b| *b == b'\n').enumerate() {
            if raw.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let line: Line =
                serde_json::from_slice(raw).map_err(|error| SessionStoreError::Corrupt {
                    kind: "session events",
                    message: format!("{}:{}: {error}", path.display(), index + 1),
                })?;
            if let Some(found) = line.header {
                validate_header_version(&found)?;
                header = Some(found);
                continue;
            }
            match (line.seq, line.event) {
                (Some(seq), Some(event)) => {
                    let mut event = event_of(event, &path, index, header.as_ref())?;
                    if let Some(count) = line.image_count {
                        let invalid = |message: &str| SessionStoreError::Corrupt {
                            kind: "tool images",
                            message: pt(PMsg::CapSeq {
                                path: &path.display().to_string(),
                                index: &(index + 1).to_string(),
                                seq: &seq.to_string(),
                                message: &message.to_string(),
                            })
                            .into_owned(),
                        };
                        let (images, words) = match &mut event {
                            // The first v16 writer also moved inline user pictures
                            // during resume. Recover those records as written.
                            SessionEvent::ToolResultLogged {
                                images, content, ..
                            } => (images, content),
                            SessionEvent::UserMessage { images, text, .. } => (images, text),
                            _ => return Err(invalid("unexpected image reference")),
                        };
                        // A malformed reference is the log itself being wrong:
                        // nothing sound to read past.
                        if count == 0 || !images.is_empty() {
                            return Err(invalid("invalid image reference"));
                        }
                        // A sidecar that is gone or does not match is the
                        // pictures being lost, not the conversation: the fact
                        // stays, says so in its own words, and the session still
                        // opens. Refusing it would make one deleted file cost
                        // resume, fork, recall and every runtime write after.
                        match self.read_tool_images(id, seq) {
                            Ok(Some(saved))
                                if saved.count == count && saved.images.len() == count =>
                            {
                                *images = saved.images;
                            }
                            found => {
                                tracing::warn!(
                                    session = id,
                                    seq,
                                    count,
                                    problem = %match &found {
                                        Ok(None) => "missing sidecar".to_string(),
                                        Ok(Some(_)) => "sidecar image count does not match the log".to_string(),
                                        Err(error) => error.to_string(),
                                    },
                                    "tool images could not be restored; the fact is kept without them"
                                );
                                if !words.is_empty() {
                                    words.push_str("\n\n");
                                }
                                words.push_str(&lost_images_note(count));
                            }
                        }
                    }
                    events.push(LoggedEvent {
                        seq,
                        at: line.at,
                        event,
                    })
                }
                _ => {
                    return Err(SessionStoreError::Corrupt {
                        kind: "session events",
                        message: format!("{}:{}: not a record", path.display(), index + 1),
                    })
                }
            }
        }
        Ok((header, events))
    }

    fn write_index_unlocked(&self, meta: &SessionMeta, version: u32) -> SessionResult<()> {
        let mut meta = meta.clone();
        meta.format_version = meta.format_version.max(version);
        let meta = &meta;
        super::manager::validate_meta(meta)?;
        let bytes = super::manager::serialize_pretty_bounded(
            meta,
            "session index",
            super::manager::MAX_META_BYTES,
        )?;
        let path = self.index_path(&meta.id)?;
        let result = super::manager::atomic_write(&path, &bytes);
        self.invalidate_meta_cache_path(&path);
        result
    }

    /// Fork an event session: the new one starts from every fact the source has,
    /// with the source as its parent and all of them counted as inherited.
    pub(crate) fn fork_event_session(
        &self,
        source_id: &str,
        destination: &SessionLease,
        meta: &SessionMeta,
        presentation: &super::presentation::PresentationFile,
        now_ms: i64,
    ) -> SessionResult<()> {
        let source_header = self.read_event_header(source_id)?;
        let events = self.load_events(source_id)?;
        let mut header = source_header;
        let uses_tool_image_sidecars = header.version >= TOOL_IMAGE_SIDECAR_FORMAT_VERSION
            && events.iter().any(|logged| {
                matches!(&logged.event, SessionEvent::ToolResultLogged { images, .. } if !images.is_empty())
            });
        header.version = if uses_tool_image_sidecars {
            TOOL_IMAGE_SIDECAR_FORMAT_VERSION
        } else {
            BASE_SESSION_FORMAT_VERSION
        };
        header.id = destination.id().to_string();
        header.parent = Some(source_id.to_string());
        header.inherited = events.len();
        header.created_at = u64::try_from(now_ms).unwrap_or(0);
        // Re-encoding the facts into a new journal can remove the v16
        // requirement. Keep any higher floor the source index recorded.
        let mut meta = meta.clone();
        if !uses_tool_image_sidecars && meta.format_version == TOOL_IMAGE_SIDECAR_FORMAT_VERSION {
            meta.format_version = BASE_SESSION_FORMAT_VERSION;
        }
        self.create_event_session(destination, &header, &meta)?;
        let copied = self
            .append_events_inner(destination, &events, false)
            .and_then(|()| self.write_presentation(destination.id(), presentation));
        if copied.is_err() {
            // Only remove a destination we created, never an existing session
            // rejected by create_event_session. A failed copy is not offered.
            self.delete(destination)?;
        } else {
            // The source facts keep their sequence numbers in a fork. Copy only
            // verified display attachments; an auxiliary failure cannot invalidate
            // the already committed fork or change what its model sees.
            for logged in &events {
                if let SessionEvent::UserMessage { text, .. } = &logged.event {
                    match self.read_display_images(source_id, logged.seq) {
                        Ok(Some(saved)) if saved.matches(text) => {
                            if let Err(_error) = self.write_display_images(
                                destination,
                                logged.seq,
                                text,
                                saved.images,
                            ) {
                                #[cfg(feature = "tools")]
                                tracing::warn!(error = %_error, "fork display images could not be copied");
                            }
                        }
                        Err(_error) => {
                            #[cfg(feature = "tools")]
                            tracing::warn!(error = %_error, "fork display images could not be read");
                        }
                        _ => {}
                    }
                }
            }
            #[cfg(feature = "tools")]
            {
                let last_turn = events
                    .iter()
                    .map(|logged| logged.event.turn())
                    .max()
                    .unwrap_or(0);
                self.carry_todo_sidecar(source_id, destination.id(), last_turn);
            }
        }
        copied
    }

    /// Turn timestamps of an event session: when each turn started and ended.
    pub(crate) fn event_turn_timestamps(
        &self,
        id: &str,
    ) -> SessionResult<std::collections::BTreeMap<u64, super::transcript::TurnTimestamp>> {
        Ok(turn_timestamps(&self.load_events(id)?))
    }
}

/// When each turn of a log started and ended.
pub fn turn_timestamps(
    events: &[LoggedEvent],
) -> std::collections::BTreeMap<u64, super::transcript::TurnTimestamp> {
    let mut out = std::collections::BTreeMap::new();
    for logged in events {
        let at = Some(i64::try_from(logged.at).unwrap_or(i64::MAX));
        let (turn, ended) = match logged.event {
            SessionEvent::TurnStart { turn } => (turn, false),
            SessionEvent::TurnEnd { turn, .. } => (turn, true),
            _ => continue,
        };
        let times = out.entry(turn).or_insert(super::transcript::TurnTimestamp {
            started_at: None,
            completed_at: None,
        });
        if ended {
            times.completed_at = at;
        } else {
            times.started_at = at;
        }
    }
    out
}

impl SessionManager {
    /// How long the log is now: a point [`Self::truncate_events`] can take an
    /// append back to.
    pub fn events_mark(&self, id: &str) -> SessionResult<u64> {
        let path = self.events_path(id)?;
        Ok(fs::symlink_metadata(&path)
            .map_err(|error| io_at(&path, error))?
            .len())
    }

    /// Whether the bytes a rollback would cut (everything after `mark`) can
    /// move the todo fold: an undo or cancel fact, a todo call, or a tool
    /// result whose settlement can change which call stands. Only then can the
    /// sidecar differ from its pre-append state.
    #[cfg(feature = "tools")]
    fn truncated_tail_moves_todo_boundary(&self, id: &str, mark: u64) -> bool {
        let Ok(path) = self.events_path(id) else {
            return true;
        };
        // The store's opener refuses symlinks and special files; a rollback probe
        // holds the same rule as every other read of the log.
        let Ok(mut file) = open_read_file(&path) else {
            return true;
        };
        let Ok(meta) = file.metadata() else {
            return true;
        };
        let len = meta.len();
        if mark > len || file.seek(SeekFrom::Start(mark)).is_err() {
            return true;
        }
        // Only the rolled-back tail is read, one line at a time, and only the
        // few fields this predicate asks about are deserialized: the prefix is
        // already validated, and a tool-call-heavy line need not become a JSON
        // tree just to read its `kind`.
        #[derive(serde::Deserialize)]
        struct TailEvent {
            #[serde(default)]
            kind: Option<String>,
            // The real enum, not its spelling: a new scope that takes back the
            // conversation is then understood here without a second list to
            // forget. A scope this build cannot read fails the record parse and
            // is treated as "may have moved the boundary".
            #[serde(default)]
            scope: Option<atomcode_kernel::session::RewindScope>,
            #[serde(default)]
            tool_calls: Vec<TailCall>,
        }
        #[derive(serde::Deserialize)]
        struct TailCall {
            #[serde(default)]
            name: String,
        }
        #[derive(serde::Deserialize)]
        struct TailRecord {
            #[serde(default)]
            event: Option<TailEvent>,
        }

        use std::io::{BufRead, BufReader};
        for line in BufReader::new(file).take(MAX_JSONL_BYTES as u64).lines() {
            let Ok(line) = line else {
                // An unreadable tail is not evidence that no undo was cut.
                return true;
            };
            if line.is_empty() {
                continue;
            }
            let Ok(record) = serde_json::from_str::<TailRecord>(&line) else {
                return true;
            };
            let Some(event) = record.event else {
                continue;
            };
            match event.kind.as_deref() {
                Some("rewound") => {
                    if event
                        .scope
                        .is_some_and(atomcode_kernel::session::RewindScope::takes_back_conversation)
                    {
                        return true;
                    }
                }
                Some("interrupted") => return true,
                // A cut todo call leaves the sidecar describing work the log no
                // longer has; a cut result can change which todo call stands.
                Some("assistant_message")
                    if event
                        .tool_calls
                        .iter()
                        .any(|call| crate::tools::todo::is_todo_call(&call.name)) =>
                {
                    return true;
                }
                Some("tool_result_logged") => return true,
                _ => {}
            }
        }
        false
    }

    /// Take back an append nobody has read yet: the log is cut to `mark`.
    ///
    /// The log is append-only for everyone who reads it. This exists for the one
    /// writer that appended a change and then failed to put the rest of it in
    /// place — a rebuilt agent that would not assemble after an undo — and is
    /// rolling its own transaction back under the lease, with no agent running.
    pub fn truncate_events(&self, lease: &SessionLease, mark: u64) -> SessionResult<()> {
        self.validate_active_lease(lease)?;
        #[cfg(feature = "tools")]
        let tail_moves_boundary = self.truncated_tail_moves_todo_boundary(lease.id(), mark);
        let path = self.events_path(lease.id())?;
        let mut file = retry_transient_file_access(|| {
            // Read as well as write: after the cut, the last record the log
            // still holds is read back from this same handle to know which
            // sidecar entries went with the facts that were removed. A
            // write-only handle cannot be read on Windows, which would make
            // that boundary silently unknown.
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .map_err(|error| io_at(&path, error))
        })?;
        let _held =
            super::manager::lock_session_file(&file, &path, super::manager::META_LOCK_WAIT_TIMEOUT)
                .map_err(|error| io_at(&path, error))?;
        let len = file.metadata().map_err(|error| io_at(&path, error))?.len();
        if mark > len {
            return Err(SessionStoreError::Corrupt {
                kind: "session events",
                message: pt(PMsg::CapCannotCutByteLogBackBytes {
                    path: &path.display().to_string(),
                    size: &len.to_string(),
                    mark: &mark.to_string(),
                })
                .into_owned(),
            });
        }
        file.set_len(mark).map_err(|error| io_at(&path, error))?;
        // The pictures kept beside the log belong to the facts that were just
        // cut away. Left behind, they are bytes no fact accounts for — and the
        // next append at those sequence numbers would read them back.
        //
        // `mark` is a BYTE offset, not a sequence number, so the boundary is
        // the last sequence the log still holds: the pictures of facts at or
        // after that one are the ones that went.
        if let Ok(last) = Self::last_recorded_seq(&mut file, &path) {
            self.drop_tool_images_after(lease.id(), last.map_or(0, |seq| seq.saturating_add(1)));
        }
        drop(file);
        #[cfg(feature = "tools")]
        {
            // Only a rollback that cuts an undo fact can have changed the list,
            // and only a session that keeps a sidecar has a cache to follow. The
            // log rollback already landed; a cache failure is reported, not fatal.
            if tail_moves_boundary && self.read_todo_sidecar(lease.id()).ok().flatten().is_some() {
                if let Err(error) = self.rebuild_todo_sidecar_after_undo(lease.id()) {
                    tracing::warn!(
                        %error,
                        session = lease.id(),
                        "todo sidecar could not follow the truncated log; the log rollback stands"
                    );
                }
            }
        }
        Ok(())
    }

    /// What making this session's conversation `target` would append, stamped
    /// `at` — planned, not appended, so what is kept beside the log can be
    /// brought along before the one write that commits it. `taken_back` is as in
    /// [`events_to_undo`].
    pub fn plan_conversation_change(
        &self,
        id: &str,
        target: &[Message],
        taken_back: &[SeqNo],
        at: u64,
    ) -> SessionResult<ConversationChange> {
        Ok(self
            .read_stored_log(id)?
            .plan_conversation_change(target, taken_back, at))
    }

    /// An event session's log as it stands now.
    pub(super) fn read_stored_log(&self, id: &str) -> SessionResult<StoredLog> {
        // Measured before the read: a log that grows during it is then not the
        // one measured, and whoever commits against it reads it again.
        let mark = self.events_mark(id)?;
        let (header, events) = self.read_event_log_bounded(id, MAX_JSONL_BYTES)?;
        let header = header.ok_or_else(|| SessionStoreError::Corrupt {
            kind: "session events",
            message: pt(PMsg::CapMissingHeader {
                id: &id.to_string(),
            })
            .into_owned(),
        })?;
        Ok(StoredLog {
            snapshot: snapshot_of(&events),
            events,
            mark,
            version: header.version,
        })
    }

    /// Append what makes this session's conversation `target`, stamped `at`.
    /// Returns where the log stood before, for [`Self::truncate_events`].
    pub fn append_conversation_change(
        &self,
        lease: &SessionLease,
        target: &[Message],
        at: u64,
    ) -> SessionResult<u64> {
        let plan = self.plan_conversation_change(lease.id(), target, &[], at)?;
        self.append_events(lease, &plan.change)?;
        Ok(plan.mark)
    }

    /// Open a session as an event log, converting it once if it is still a
    /// snapshot (`docs/adr/0024` §10). Returns whether it converted.
    ///
    /// The log, the sidecars and then the index are written — the index is the
    /// commit point — and only then are the files a build from before the
    /// format reads moved aside with a `.migrated` suffix, never deleted. A
    /// conversion that stopped half way is finished the next time: files left
    /// behind are moved aside again.
    pub fn open_as_events(&self, lease: &SessionLease) -> SessionResult<bool> {
        self.validate_active_lease(lease)?;
        let id = lease.id();
        self.refuse_newer(id)?;
        if self.is_event_session(id) {
            self.move_snapshot_files_aside(id)?;
            self.record_unlogged_name(lease);
            return Ok(false);
        }
        self.convert(lease, self.load_native_session(id)?, None)?;
        Ok(true)
    }

    /// [`Self::open_as_events`] for a resume: a prompt a snapshot-format
    /// session had accepted but not answered when its process died is carried
    /// across the conversion and handed back, the way a resume of one always
    /// has.
    pub fn open_for_resume(
        &self,
        lease: &SessionLease,
    ) -> SessionResult<(super::manager::LoadedSession, Option<Message>)> {
        self.open_for_resume_noting(lease, &mut Vec::new())
    }

    /// [`Self::open_for_resume`], with what the person should be told about
    /// the resume in `notes` (see
    /// [`SessionManager::load_native_session_for_resume_noting`]).
    pub fn open_for_resume_noting(
        &self,
        lease: &SessionLease,
        notes: &mut Vec<String>,
    ) -> SessionResult<(super::manager::LoadedSession, Option<Message>)> {
        let (loaded, pending, _) = self.open_for_resume_with_log(lease, notes)?;
        Ok((loaded, pending))
    }

    /// [`Self::open_for_resume_noting`], and the facts it read, for the caller
    /// that is about to replay them. `None` for a session converted just now.
    pub fn open_for_resume_with_log(
        &self,
        lease: &SessionLease,
        notes: &mut Vec<String>,
    ) -> SessionResult<(
        super::manager::LoadedSession,
        Option<Message>,
        Option<OpenedLog>,
    )> {
        self.validate_active_lease(lease)?;
        let id = lease.id();
        self.refuse_newer(id)?;
        if self.is_event_session(id) {
            self.move_snapshot_files_aside(id)?;
            self.record_unlogged_name(lease);
            let (loaded, pending, log) = self.resume_event_session(lease, notes)?;
            return Ok((loaded, pending, Some(log)));
        }
        let (loaded, pending) = self.load_native_session_for_resume_noting(lease, notes)?;
        self.convert(lease, loaded, pending.as_ref())?;
        if pending.is_some() {
            // The accepted turn is now a fact of the log; the log's own resume
            // hands it back, with the marker and pending view every replay of a
            // log fact has.
            let (loaded, pending) = self.load_native_session_for_resume_noting(lease, notes)?;
            return Ok((loaded, pending, None));
        }
        Ok((self.load_native_session(id)?, None, None))
    }

    /// The facts opening read, if the log is still the one they were read from.
    /// It only grows under the lease its opener holds, so its length says so.
    pub fn still_current(&self, id: &str, opened: OpenedLog) -> Option<Vec<LoggedEvent>> {
        (self.event_log_len(id).ok()? == opened.bytes).then_some(opened.events)
    }

    pub(super) fn event_log_len(&self, id: &str) -> SessionResult<u64> {
        let path = self.events_path(id)?;
        Ok(fs::metadata(&path)
            .map_err(|error| io_at(&path, error))?
            .len())
    }

    fn convert(
        &self,
        lease: &SessionLease,
        loaded: super::manager::LoadedSession,
        accepted: Option<&Message>,
    ) -> SessionResult<()> {
        let id = lease.id();
        let times = self.load_transcript_timestamps(id).unwrap_or_default();
        let mut events = events_from_snapshot(&loaded.snapshot, 1);
        end_each_turn(&mut events);
        stamp_turn_times(&mut events, &times);

        let meta = loaded.meta;
        // The name travels with the conversation. A snapshot kept it only in its
        // meta, and the log is what a screen reads a session's name from — a
        // session renamed before the log existed came back nameless, its `/rename`
        // gone from the composer until it was renamed again.
        if let Some(titled) = name_from_meta(&meta, &events) {
            let seq = next_seq(&events);
            let at = events.last().map_or(0, |last| last.at);
            events.push(LoggedEvent {
                seq,
                at,
                event: titled,
            });
        }
        if let Some(prompt) = accepted {
            // A log turn means "the person said this", so only a message that
            // is one becomes a turn: the checkpoint's tail can also be a tool
            // result, an injected continuation or a synthetic note, and writing
            // one of those as a `UserMessage` would replay it as the person's
            // next prompt. The resume loader asks the same predicate, so a
            // prompt it hands back is always one this write accepts.
            if is_resumable_prompt(prompt) {
                // The snapshot's in-flight prompt was accepted before the process
                // died but never entered a log. It becomes the turn the log would
                // have held, so its replay retracts a log fact like any other
                // instead of being sent beside a conversation that lacks it. The
                // index is not advanced for it: `turn_count` is the number of turn
                // stats (a runtime commit sets exactly that) and a turn that never
                // ran has none, while turn ids are read from the log, not the index.
                let turn = last_turn(&events) + 1;
                let at = u64::try_from(super::now_ms()).unwrap_or(0);
                let seq = next_seq(&events);
                events.push(LoggedEvent {
                    seq,
                    at,
                    event: SessionEvent::TurnStart { turn },
                });
                events.push(LoggedEvent {
                    seq: seq + 1,
                    at,
                    event: SessionEvent::UserMessage {
                        turn,
                        text: prompt.text.clone(),
                        images: prompt.images.clone(),
                    },
                });
            }
        }
        let mut header = SessionHeader::new(id);
        // Conversion changes the container of an existing session. Its tool
        // pictures stay inline, as they did in the snapshot.
        header.version = INLINE_TOOL_IMAGE_VERSION;
        header.created_at = u64::try_from(meta.created_at).unwrap_or(0);
        header.cwd = Some(meta.working_dir.clone());
        header.parent = meta.fork_info.as_ref().map(|fork| fork.parent_id.clone());
        header.context = stored_prompt(&loaded.snapshot);

        let mut log = header_line(&header)?;
        for logged in &mut events {
            let line = match record_line(logged) {
                // A snapshot had room for pictures that a line of a log has not, and a
                // session without them is better than one that cannot be opened.
                Err(SessionStoreError::TooLarge { .. }) if leave_out_pictures(logged) => {
                    record_line(logged)?
                }
                line => line?,
            };
            log.extend_from_slice(&line);
        }
        if log.len() > MAX_JSONL_BYTES {
            return Err(SessionStoreError::TooLarge {
                kind: "session events",
                limit: MAX_JSONL_BYTES,
                actual: log.len(),
            });
        }
        self.with_meta_lock(id, || {
            super::manager::atomic_write(&self.events_path(id)?, &log)?;
            for (from, to) in SIDECARS {
                let source = self.path_for(id, from)?;
                if fs::symlink_metadata(&source).is_err() {
                    continue;
                }
                let bytes = read_regular_file_bounded(
                    &source,
                    "session sidecar",
                    super::manager::MAX_META_BYTES.max(MAX_JSONL_BYTES),
                )?;
                super::manager::atomic_write(&self.path_for(id, to)?, &bytes)?;
            }
            self.write_index_unlocked(&meta, header.version)
        })?;
        self.move_snapshot_files_aside(id)
    }

    /// Record in the log a name only the index holds: one the person chose, or
    /// one generated after its runtime had ended — see [`missing_name`]. Once:
    /// after it the log holds it.
    ///
    /// Appended, not rewritten (`docs/adr/0024`), under the lease the opener
    /// holds, before anything replays the log. Best-effort: a session that
    /// cannot take the fact still opens, only without its name on the composer
    /// — what it did before this existed.
    fn record_unlogged_name(&self, lease: &SessionLease) {
        let id = lease.id();
        // The index first: only a session with such a name is worth reading the
        // whole log for, and that is a handful — every other open costs nothing.
        let Ok(meta) = self.read_meta(id) else {
            return;
        };
        if !meta.user_renamed && !meta.name_unlogged {
            return;
        }
        let Ok(events) = self.load_events(id) else {
            return;
        };
        let inherited = self
            .read_event_header(id)
            .map(|header| header.inherited)
            .unwrap_or(0);
        let Some(titled) = missing_name(&meta, &events, inherited) else {
            return;
        };
        let fact = LoggedEvent {
            seq: events.iter().map(|e| e.seq).max().unwrap_or(0) + 1,
            at: u64::try_from(super::now_ms()).unwrap_or(0),
            event: titled,
        };
        let _ = self.append_events(lease, &[fact]);
    }

    /// A session a newer build last wrote is listed, never opened here: its log
    /// may hold facts this build would misread. A delegated agent's session is
    /// not opened on its own either.
    fn refuse_newer(&self, id: &str) -> SessionResult<()> {
        if !self.is_event_session(id) {
            return Ok(());
        }
        let meta = self.read_meta(id)?;
        if meta.needs_newer_version() {
            return Err(SessionStoreError::FutureSchema {
                kind: "session events",
                found: meta.format_version,
                supported: SESSION_FORMAT_VERSION,
            });
        }
        // Nor one kept under the session it was delegated from: that session's
        // resume is what brings it back (`docs/adr/0024` §11).
        if meta.parent.is_some() {
            return Err(SessionStoreError::InvalidId {
                id: id.to_string(),
                reason: "is kept under the session it was delegated from; open that one",
            });
        }
        Ok(())
    }

    /// Move what a build from before the event format reads out of its sight.
    fn move_snapshot_files_aside(&self, id: &str) -> SessionResult<()> {
        for extension in SNAPSHOT_FILES {
            let path = self.path_for(id, extension)?;
            if fs::symlink_metadata(&path).is_err() {
                continue;
            }
            let aside = self.path_for(id, &format!("{extension}.migrated"))?;
            fs::rename(&path, &aside).map_err(|error| io_at(&path, error))?;
            self.invalidate_meta_cache_path(&path);
        }
        Ok(())
    }
}

/// Whether a message the resume paths hand back is one the person said, and so
/// one the log can hold as this turn's `UserMessage`.
///
/// The resume loader and the snapshot conversion both ask here because they
/// must agree: a message the loader hands back but the conversion refuses
/// leaves no turn in the log, and the next resume then finds nothing to hand
/// back — the prompt the person lost their turn to disappears without a trace.
pub(super) fn is_resumable_prompt(message: &Message) -> bool {
    message.role == Role::User
        && message.tool_call_id.is_none()
        && !message.synthetic
        && message.internal_origin.is_none()
        && message.tool_calls.is_empty()
}

/// How much of the log's tail the first read of
/// [`SessionManager::last_recorded_seq`] covers. Fixed so the normal scan holds
/// one window at a time, never the file.
const TAIL_WINDOW: u64 = 64 * 1024;

/// Where the last non-blank byte of `buffer` ends, or zero when it holds only
/// blanks. Trailing blank lines are skipped the way the reader skips them.
fn trimmed_len(buffer: &[u8]) -> usize {
    buffer
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(0, |position| position + 1)
}

/// Fill `buffer` with bytes `start..end` of the locked append handle.
///
/// Seeking on an append handle is safe: the handle's writes go to the end of the
/// file whatever its position (append semantics), and Windows locks cover the
/// same handle that holds them. The buffer is reused across both tail reads, so
/// the normal one-window scan allocates nothing beyond it.
fn read_log_window(
    file: &mut fs::File,
    path: &Path,
    start: u64,
    end: u64,
    buffer: &mut Vec<u8>,
) -> SessionResult<()> {
    let len =
        usize::try_from(end.saturating_sub(start)).map_err(|_| SessionStoreError::Corrupt {
            kind: "session events",
            message: pt(PMsg::CapUnreadableLastRecord {
                path: &path.display().to_string(),
            })
            .into_owned(),
        })?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| io_at(path, error))?;
    buffer.clear();
    buffer.resize(len, 0);
    file.read_exact(buffer).map_err(|error| io_at(path, error))
}

/// Whether storing any of `events` needs a reader that knows extension facts.
pub(super) fn holds_extension(events: &[LoggedEvent]) -> bool {
    events.iter().any(|item| {
        matches!(
            item.event,
            SessionEvent::ExtensionFact { .. }
                | SessionEvent::Injected {
                    origin: InjectionOrigin::Extension { .. },
                    ..
                }
        )
    })
}

/// An event session's log, read whole: what a change to the session is planned
/// from (see [`SessionManager::commit_event_change`]).
#[derive(Clone, Debug)]
pub struct StoredLog {
    pub events: Vec<LoggedEvent>,
    /// What `events` project to.
    pub snapshot: SessionSnapshot,
    /// How long the log was, which says whether it is still this one.
    pub(super) mark: u64,
    /// The format its header names.
    pub(super) version: u32,
}

impl StoredLog {
    /// See [`SessionManager::plan_conversation_change`].
    pub fn plan_conversation_change(
        &self,
        target: &[Message],
        taken_back: &[SeqNo],
        at: u64,
    ) -> ConversationChange {
        self.plan_facts(events_to_undo(&self.events, target, taken_back), at)
    }

    /// What appending `facts` would change, stamped `at`.
    pub fn plan_facts(&self, facts: Vec<SessionEvent>, at: u64) -> ConversationChange {
        let next = self.events.iter().map(|e| e.seq).max().unwrap_or(0) + 1;
        let change: Vec<LoggedEvent> = facts
            .into_iter()
            .enumerate()
            .map(|(offset, event)| LoggedEvent {
                seq: next + offset as SeqNo,
                at,
                event,
            })
            .collect();
        let mut after = self.events.clone();
        after.extend(change.iter().cloned());
        ConversationChange {
            mark: self.mark,
            change,
            after,
        }
    }
}

/// A change to a session's conversation, planned against its log.
#[derive(Clone, Debug)]
pub struct ConversationChange {
    /// Where the log stands before it: what [`SessionManager::truncate_events`]
    /// cuts back to.
    pub mark: u64,
    /// The facts to append.
    pub change: Vec<LoggedEvent>,
    /// The log as it will be once they are.
    pub after: Vec<LoggedEvent>,
}

impl ConversationChange {
    /// The turns the conversation will still show.
    pub fn visible_turns(&self) -> std::collections::BTreeSet<u64> {
        atomcode_kernel::session::visible_turns(&self.after)
    }

    /// The conversation once the change is appended. Not always the one asked
    /// for: what stands for the session, a memory or a summary, outlives it.
    pub fn snapshot(&self) -> SessionSnapshot {
        snapshot_of(&self.after)
    }

    /// What the session's index counts once the change is appended.
    pub fn message_count(&self) -> u32 {
        u32::try_from(self.snapshot().messages.len()).unwrap_or(u32::MAX)
    }
}

/// Snapshot-format sidecars and their names beside an event log.
const SIDECARS: [(&str, &str); 4] = [
    ("ui.json", "ui"),
    ("rewind.json", "rewind"),
    ("rewind.txn.json", "rewind.txn"),
    ("todos.json", "todos"),
];

/// What stands in for pictures a fact recorded but whose sidecar is gone or
/// damaged. Written into the fact's own text, so a person reading the
/// conversation and the model shown it both learn the pictures were there.
fn lost_images_note(count: usize) -> String {
    format!(
        "[{count} image(s) could not be restored: the session's saved copy is missing or damaged]"
    )
}

fn read_event_header_from(file: impl Read, path: &Path) -> SessionResult<SessionHeader> {
    let mut reader = BufReader::new(file.take(MAX_JSONL_LINE_BYTES as u64 + 1));
    let mut bytes = Vec::new();
    reader
        .read_until(b'\n', &mut bytes)
        .map_err(|error| io_at(path, error))?;
    if bytes.len() > MAX_JSONL_LINE_BYTES {
        return Err(SessionStoreError::TooLarge {
            kind: "session event header",
            limit: MAX_JSONL_LINE_BYTES,
            actual: bytes.len(),
        });
    }
    let missing = || SessionStoreError::Corrupt {
        kind: "session events",
        message: pt(PMsg::CapNoHeader {
            path: &path.display().to_string(),
        })
        .into_owned(),
    };
    if bytes.last() != Some(&b'\n') {
        return Err(missing());
    }
    let record: Line = super::manager::deserialize(&bytes, "session event header")?;
    let header = record.header.ok_or_else(missing)?;
    validate_header_version(&header)?;
    Ok(header)
}

fn validate_header_version(header: &SessionHeader) -> SessionResult<()> {
    if header.version > SESSION_FORMAT_VERSION {
        return Err(SessionStoreError::FutureSchema {
            kind: "session events",
            found: header.version,
            supported: SESSION_FORMAT_VERSION,
        });
    }
    Ok(())
}

/// Every file a snapshot-format session keeps that a build from before the
/// event format reads.
pub(super) const SNAPSHOT_FILES: [&str; 8] = [
    "snapshot",
    "snapshot.inflight",
    "meta",
    "jsonl",
    "ui.json",
    "rewind.json",
    "rewind.txn.json",
    "todos.json",
];

/// End every turn of a converted session where the next one starts. A snapshot
/// holds only what was said, and a turn that never ended is in no record: recall
/// and the worklog did not know it, and a page could not say how long it took.
fn end_each_turn(events: &mut Vec<LoggedEvent>) {
    let first = events.first().map_or(1, |logged| logged.seq);
    let mut ended: Vec<LoggedEvent> = Vec::with_capacity(events.len());
    let mut open = None;
    for logged in events.drain(..) {
        match logged.event {
            SessionEvent::TurnStart { turn } => {
                if let Some(turn) = open.replace(turn) {
                    // A note left between the two came after the first was over.
                    let at = ended
                        .iter()
                        .rposition(|said| !matches!(said.event, SessionEvent::Injected { .. }))
                        .map_or(0, |last| last + 1);
                    let end = SessionEvent::TurnEnd {
                        turn,
                        stop: atomcode_kernel::event::StopReason::Stopped,
                        error: None,
                    };
                    ended.insert(
                        at,
                        LoggedEvent {
                            seq: 0,
                            at: 0,
                            event: end,
                        },
                    );
                }
            }
            SessionEvent::TurnEnd { .. } => open = None,
            _ => {}
        }
        ended.push(logged);
    }
    for (seq, logged) in (first..).zip(&mut ended) {
        logged.seq = seq;
    }
    *events = ended;
}

/// A converted session's facts carry the times its transcript recorded: a
/// turn's facts when it started, its end when it completed.
fn stamp_turn_times(
    events: &mut [LoggedEvent],
    times: &std::collections::BTreeMap<u64, super::transcript::TurnTimestamp>,
) {
    for logged in events {
        let Some(time) = times.get(&logged.event.turn()) else {
            continue;
        };
        let Some(at) = (match logged.event {
            SessionEvent::TurnEnd { .. } => time.completed_at,
            _ => time.started_at.or(time.completed_at),
        }) else {
            continue;
        };
        logged.at = u64::try_from(at).unwrap_or(0);
    }
}

/// The prompt a snapshot-format session was stored with: its leading system
/// messages that no compaction wrote.
pub fn stored_prompt(snapshot: &SessionSnapshot) -> Option<String> {
    let prompt = snapshot
        .messages
        .iter()
        .take_while(|m| m.role == Role::System && !m.synthetic)
        .map(|m| m.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!prompt.is_empty()).then_some(prompt)
}

/// A conversation as a log projects it: without the system prompt, which is
/// assembled for each request and was never a fact.
pub fn without_system_prompt(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .filter(|m| m.role != Role::System || m.synthetic)
        .cloned()
        .collect()
}

/// Whether two conversations are the same one, stats aside: what a log
/// projects against what a snapshot holds.
pub fn same_conversation(a: &[Message], b: &[Message]) -> bool {
    as_compared(a) == as_compared(b)
}

/// What of a conversation is compared: see [`same_conversation`].
fn as_compared(messages: &[Message]) -> Vec<Message> {
    without_system_prompt(messages)
        .into_iter()
        .map(|mut m| {
            m.meta = None;
            m
        })
        .collect()
}

/// The facts that, appended to `events`, make its projection `target`.
///
/// Nothing when it already is. When `target` is what the log held before one
/// of its turns, or before the first thing an undo takes back ahead of one, a
/// [`SessionEvent::Rewound`] to there — an undo, a rewind
/// of the conversation, a restore to an earlier point. When it is a summary
/// followed by the log from one of its turns on, a [`SessionEvent::Compacted`]
/// through the turn before. Otherwise the log is taken back to where it last
/// agrees with `target` and only the rest of `target` is committed after it, so
/// what already stands stays where it is, and a restore to a conversation this
/// log never held is still a fact, not a rewrite; what of the rest the log did
/// hold keeps saying who put it there (`keep_origins`). Either way a memory or a
/// compaction summary already injected stays, as it does for every undo.
pub fn events_to_become(events: &[LoggedEvent], target: &[Message]) -> Vec<SessionEvent> {
    events_to_undo(events, target, &[])
}

/// [`events_to_become`] for an undo, which knows more than `target` shows:
/// `taken_back` are the injections it left out ahead of the prompt it goes back
/// to. Another that reads the same may have stayed, and the messages alone
/// cannot say which of the two it was.
pub fn events_to_undo(
    events: &[LoggedEvent],
    target: &[Message],
    taken_back: &[SeqNo],
) -> Vec<SessionEvent> {
    events_to_undo_trying(&mut Cuts::new(events), events, target, taken_back)
}

fn events_to_undo_trying(
    cuts: &mut Cuts,
    events: &[LoggedEvent],
    target: &[Message],
    taken_back: &[SeqNo],
) -> Vec<SessionEvent> {
    let wanted = as_compared(target);
    if as_compared(&derive_messages_with_meta(events)) == wanted {
        return Vec::new();
    }
    let turn = events.iter().map(|e| e.event.turn()).max().unwrap_or(0);
    let next = events.iter().map(|e| e.seq).max().unwrap_or(0) + 1;
    let rewound = |to: SeqNo| SessionEvent::Rewound {
        turn,
        to,
        scope: RewindScope::Conversation,
    };
    let starts: Vec<SeqNo> = events
        .iter()
        .filter_map(|logged| {
            matches!(logged.event, SessionEvent::TurnStart { .. }).then_some(logged.seq)
        })
        .collect();
    // Where the log can be taken back to: a turn's start, or something injected
    // right ahead of one. From inside a turn, its start would be left.
    let mut places: Vec<SeqNo> = Vec::new();
    let mut ahead = false;
    for logged in events.iter().rev() {
        ahead = match logged.event {
            SessionEvent::TurnStart { .. } => true,
            SessionEvent::Injected { .. } => ahead,
            _ => false,
        };
        if ahead {
            places.push(logged.seq);
        }
    }
    let mut agrees: Option<(SeqNo, usize)> = None;
    let mut trailing_memory = None;
    for to in places {
        if taken_back.iter().any(|seq| *seq < to) {
            continue;
        }
        let left = cuts.taken_back_to(to, rewound(to), &wanted);
        if left.is(&wanted) {
            return vec![rewound(to)];
        }
        if agrees.is_some() {
            continue;
        }
        if left.begins(&wanted, left.len()) {
            agrees = Some((to, left.len()));
        } else if let Some(last) = left.last() {
            let before = left.len() - 1;
            // Rewinding across a memory refresh leaves it at the end of the
            // projection, even when notes that preceded it must be put back.
            // The latest memory replaces its predecessor, so the suffix can
            // restore its position without withdrawing the preceding turns.
            if last.role == Role::System
                && last.synthetic
                && last.text.starts_with(MEMORY_INJECTION_HEADER)
                && left.begins(&wanted, before)
                && events.iter().any(|e| {
                    e.seq >= to
                        && matches!(
                            e.event,
                            SessionEvent::Injected {
                                origin: InjectionOrigin::Memory,
                                ..
                            }
                        )
                })
            {
                agrees = Some((to, before));
                // A prompt undo can cut off the refresh itself. Keep it after
                // the retained notes, unless the target already supplies it.
                let rest = &wanted[before..];
                if !rest.is_empty() && rest.iter().all(|m| m.synthetic && m.role == Role::User) {
                    trailing_memory = Some(last.clone());
                }
            }
        }
    }
    if let Some(summary) = target
        .first()
        .filter(|m| m.role == Role::System && m.synthetic)
        // A synthetic system block is a compaction summary only when it is not
        // the memory block; memory is reseeded below as an `Injected` fact of its
        // own, so the log keeps its provenance instead of hiding it in a summary.
        .filter(|m| !m.text.starts_with(MEMORY_INJECTION_HEADER))
    {
        let compacted = |to: SeqNo| SessionEvent::Compacted {
            turn,
            through: to.saturating_sub(1),
            summary: summary.text.clone(),
            from: 0,
        };
        cuts.forget();
        for to in starts.iter().rev().copied() {
            if cuts
                .folded_before(to, starts[0], &compacted, &wanted)
                .is(&wanted)
            {
                return vec![compacted(to)];
            }
        }
    }
    // Agreeing nowhere, from the first thing said, which in a log converted from
    // a snapshot is ahead of the first turn's start.
    let (from, said) = agrees.unwrap_or_else(|| {
        let first = events
            .iter()
            .find(|logged| match &logged.event {
                SessionEvent::TurnStart { .. } => true,
                SessionEvent::Injected { origin, .. } => !matches!(
                    origin,
                    InjectionOrigin::Memory | InjectionOrigin::CompactionSummary
                ),
                _ => false,
            })
            .or(events.first());
        (first.map_or(next, |logged| logged.seq), 0)
    });
    let target = without_system_prompt(target);
    let (standing, rest) = target.split_at(said);
    let prompts = standing
        .iter()
        .filter(|m| m.role == Role::User && !m.synthetic)
        .count();
    let mut suffix = rest.to_vec();
    suffix.extend(trailing_memory);
    let mut reseeded = events_from_snapshot(&SessionSnapshot::new(suffix), 1);
    keep_origins(&mut reseeded, events, taken_back, from, prompts);
    let mut change = vec![rewound(from)];
    let mut probe = std::mem::take(&mut cuts.log);
    probe.push(LoggedEvent {
        seq: next,
        at: 0,
        event: change[0].clone(),
    });
    if agrees.is_none() {
        // A summary outlives the rewind. The one `target` has is not said again;
        // another is one that a later compaction, taken back with the rest, had
        // replaced, and it is replaced again.
        let outlives: Vec<String> = derive_messages_with_meta(&probe)
            .into_iter()
            .filter(|m| m.role == Role::System && !m.text.starts_with(MEMORY_INJECTION_HEADER))
            .map(|m| m.text)
            .collect();
        let summary = reseeded.iter().position(|logged| {
            matches!(
                &logged.event,
                SessionEvent::Injected {
                    origin: InjectionOrigin::CompactionSummary,
                    ..
                }
            )
        });
        if let Some(at) = summary.filter(|_| !outlives.is_empty()) {
            if let SessionEvent::Injected { text, .. } = reseeded.remove(at).event {
                if outlives != [text.as_str()] {
                    change.push(SessionEvent::Compacted {
                        turn,
                        through: next,
                        summary: text,
                        from: 0,
                    });
                }
            }
        }
    }
    let offset = reseeded
        .iter()
        .map(|e| e.event.turn())
        .filter(|t| *t > 0)
        .min()
        .map(|first| turn.saturating_add(1).saturating_sub(first))
        .unwrap_or(0);
    // What is injected ahead of the first prompt committed here belongs with the
    // last turn that stands, not with one taken back.
    let last = atomcode_kernel::session::visible_turns(&probe)
        .last()
        .copied()
        .unwrap_or(0);
    change.extend(reseeded.into_iter().map(|logged| {
        let mut event = logged.event;
        let by = if event.turn() == 0 { last } else { offset };
        shift_turn(&mut event, by);
        event
    }));
    change
}

/// What a log would project to with one fact more, for many such facts, without
/// projecting it again for each.
///
/// Where the log is settled ([`CuttableProjection::settled_before`]) a rewind
/// leaves what was said before it as it was and takes the rest, but for what
/// stands for the session; a fold is the same from the other side. Only a fact
/// in between that says how others are shown makes a difference, and there, as
/// where the log is not settled, it is projected anew.
struct Cuts {
    /// The log, and room for the fact being tried.
    log: Vec<LoggedEvent>,
    next: SeqNo,
    /// Facts that change how the ones before them are shown.
    showing: Vec<SeqNo>,
    memory: Option<SeqNo>,
    pinned: std::collections::BTreeSet<SeqNo>,
    base: Option<CutBase>,
    /// Something other than a person's words is pinned. It may be waiting for
    /// what a fold took, so no place is settled after one.
    pins_more_than_words: bool,
    /// Project for every cut.
    always_project: bool,
    /// How often the log was projected.
    projected: usize,
}

struct CutBase {
    /// Where the log was cut for it.
    at: SeqNo,
    projection: atomcode_kernel::session::CuttableProjection,
    /// How many of its messages, from the first, are the wanted ones.
    agrees: usize,
}

/// The messages a cut leaves, as places in the projection it is read from.
struct Left<'a> {
    base: &'a CutBase,
    kept: Vec<usize>,
}

impl Cuts {
    fn new(events: &[LoggedEvent]) -> Self {
        let mut log = Vec::with_capacity(events.len() + 1);
        log.extend_from_slice(events);
        let pinned: std::collections::BTreeSet<SeqNo> =
            atomcode_kernel::session::retention::active_sources(events)
                .into_keys()
                .collect();
        Self {
            next: events.iter().map(|e| e.seq).max().unwrap_or(0) + 1,
            showing: events
                .iter()
                .filter(|logged| {
                    matches!(
                        logged.event,
                        SessionEvent::Compacted { .. }
                            | SessionEvent::ToolResultsStubbed { .. }
                            | SessionEvent::MessagesRewritten { .. }
                            | SessionEvent::ContextRetention { .. }
                    )
                })
                .map(|logged| logged.seq)
                .collect(),
            memory: events
                .iter()
                .filter(|logged| {
                    matches!(
                        logged.event,
                        SessionEvent::Injected {
                            origin: InjectionOrigin::Memory,
                            ..
                        }
                    )
                })
                .map(|logged| logged.seq)
                .max(),
            pins_more_than_words: events.iter().any(|logged| {
                pinned.contains(&logged.seq)
                    && !matches!(logged.event, SessionEvent::UserMessage { .. })
            }),
            pinned,
            base: None,
            // Cuts are told apart by sequence number; one out of order says
            // nothing about what came before it.
            always_project: !events.windows(2).all(|two| two[0].seq < two[1].seq),
            projected: 0,
            log,
        }
    }

    fn forget(&mut self) {
        self.base = None;
    }

    fn project(&mut self, at: SeqNo, event: SessionEvent, wanted: &[Message]) {
        self.log.push(LoggedEvent {
            seq: self.next,
            at: 0,
            event,
        });
        let mut projection = atomcode_kernel::session::derive_cuttable(&self.log);
        self.log.pop();
        self.projected += 1;
        // As `as_compared` has them.
        projection
            .messages
            .retain(|m| m.message.role != Role::System || m.message.synthetic);
        for traced in &mut projection.messages {
            traced.message.meta = None;
        }
        let agrees = projection
            .messages
            .iter()
            .zip(wanted)
            .take_while(|(traced, wanted)| traced.message == **wanted)
            .count();
        self.base = Some(CutBase {
            at,
            projection,
            agrees,
        });
    }

    /// What `rewound`, a rewind to `to`, leaves. Asked from the end of the log
    /// towards its start.
    fn taken_back_to(&mut self, to: SeqNo, rewound: SessionEvent, wanted: &[Message]) -> Left<'_> {
        use atomcode_kernel::session::Provenance;
        let known = !self.always_project
            && self.base.as_ref().is_some_and(|base| {
                to <= base.at
                    && base.projection.settled_before(to)
                    && !self.showing.iter().any(|seq| (to..base.at).contains(seq))
            });
        if !known {
            self.project(to, rewound, wanted);
        }
        let memory = self.memory;
        self.left(|source| {
            source.seq() < to
                || matches!(source, Provenance::Summary(_))
                || Some(source.seq()) == memory
        })
    }

    /// What `compacted(to)`, folding everything before `to`, leaves; `first` is
    /// the earliest `to` that will be asked about.
    fn folded_before(
        &mut self,
        to: SeqNo,
        first: SeqNo,
        compacted: &impl Fn(SeqNo) -> SessionEvent,
        wanted: &[Message],
    ) -> Left<'_> {
        use atomcode_kernel::session::Provenance;
        let from = |base: &CutBase| base.at <= to && base.projection.settled_before(to);
        if self.always_project || self.pins_more_than_words {
            self.project(to, compacted(to), wanted);
        } else if !self.base.as_ref().is_some_and(from) {
            if self.base.as_ref().is_none_or(|base| base.at != first) {
                self.project(first, compacted(first), wanted);
            }
            if !self.base.as_ref().is_some_and(from) {
                self.project(to, compacted(to), wanted);
            }
        }
        let (memory, pinned) = (self.memory, self.pinned.clone());
        self.left(|source| {
            source.seq() >= to
                || matches!(source, Provenance::Summary(_))
                || Some(source.seq()) == memory
                || pinned.contains(&source.seq())
        })
    }

    fn left(&self, keep: impl Fn(atomcode_kernel::session::Provenance) -> bool) -> Left<'_> {
        let base = self.base.as_ref().expect("projected before it is read");
        let kept = base
            .projection
            .messages
            .iter()
            .enumerate()
            .filter_map(|(place, traced)| keep(traced.source).then_some(place))
            .collect();
        Left { base, kept }
    }
}

impl Left<'_> {
    fn len(&self) -> usize {
        self.kept.len()
    }

    fn last(&self) -> Option<&Message> {
        let place = *self.kept.last()?;
        Some(&self.base.projection.messages[place].message)
    }

    fn is(&self, wanted: &[Message]) -> bool {
        self.len() == wanted.len() && self.begins(wanted, self.len())
    }

    /// Whether `wanted` starts with the first `count` of these.
    fn begins(&self, wanted: &[Message], count: usize) -> bool {
        count <= wanted.len()
            && self.kept[..count].iter().enumerate().all(|(at, &place)| {
                if place == at && at <= self.base.agrees {
                    return at < self.base.agrees;
                }
                self.base.projection.messages[place].message == wanted[at]
            })
    }
}

/// Give the injections of `reseeded`, rebuilt from messages that cannot say who
/// put them there, the origin they have in `events`.
///
/// One is the same when it reads the same between the same two prompts, those
/// `taken_back` aside. Where that still leaves a different number of them, by
/// different hands, which is which is not known and is not guessed. `reseeded`
/// takes the place of the log from `from` on, after `prompts` prompts.
fn keep_origins(
    reseeded: &mut [LoggedEvent],
    events: &[LoggedEvent],
    taken_back: &[SeqNo],
    from: SeqNo,
    prompts: usize,
) {
    let by_seq: std::collections::HashMap<SeqNo, &SessionEvent> = events
        .iter()
        .map(|logged| (logged.seq, &logged.event))
        .collect();
    let mut place = 0usize;
    let mut held: std::collections::HashMap<(usize, String), Vec<&SessionEvent>> =
        std::collections::HashMap::new();
    for traced in atomcode_kernel::session::derive_traced(events) {
        let message = &traced.message;
        if message.role != Role::User {
            continue;
        }
        if !message.synthetic {
            place += 1;
            continue;
        }
        let seq = traced.source.seq();
        if seq < from || taken_back.contains(&seq) {
            continue;
        }
        if let Some(event @ SessionEvent::Injected { .. }) = by_seq.get(&seq) {
            held.entry((place, message.display_text().to_string()))
                .or_default()
                .push(event);
        }
    }
    let mut place = prompts;
    let mut rebuilt: std::collections::HashMap<(usize, String), Vec<usize>> =
        std::collections::HashMap::new();
    for (index, logged) in reseeded.iter().enumerate() {
        match &logged.event {
            SessionEvent::UserMessage { .. } => place += 1,
            SessionEvent::Injected {
                text,
                origin: InjectionOrigin::Continuation,
                ..
            } => rebuilt
                .entry((place, text.clone()))
                .or_default()
                .push(index),
            _ => {}
        }
    }
    for (place, slots) in rebuilt {
        let Some(held) = held.remove(&place) else {
            continue;
        };
        let by = |event: &SessionEvent| match event {
            SessionEvent::Injected { origin, .. } => Some(origin.clone()),
            _ => None,
        };
        if held.len() != slots.len() && held.iter().any(|event| by(event) != by(held[0])) {
            continue;
        }
        for (slot, original) in slots.into_iter().zip(held) {
            // Its own words with it: what a teammate said is framed when it is
            // projected, and would be framed twice.
            if let (
                SessionEvent::Injected { text, origin, .. },
                SessionEvent::Injected {
                    text: said,
                    origin: by,
                    ..
                },
            ) = (&mut reseeded[slot].event, original)
            {
                text.clone_from(said);
                origin.clone_from(by);
            }
        }
    }
}

/// The prompt a turn accepted but never answered: the fact a process that died
/// mid-turn leaves behind. A turn qualifies only when nothing after its
/// `TurnStart` shows it ran — turn-start context, titles, checkpoints and a
/// compaction of earlier history are fine; a request, streamed or final
/// output, a tool, usage, a question or a stop means replaying would repeat
/// work the log cannot undo.
///
/// Returns the `TurnStart` sequence the caller rewinds to, the turn, and the
/// prompt to hand back to the runtime.
pub(crate) fn unanswered_prompt(events: &[LoggedEvent]) -> Option<(SeqNo, u64, Message)> {
    // The position is what decides the turn; re-finding it later by sequence
    // would pick the first record carrying that number, which a log read after
    // a truncation can have written twice.
    let (position, seq, turn) =
        events
            .iter()
            .enumerate()
            .rev()
            .find_map(|(position, logged)| match logged.event {
                SessionEvent::TurnStart { turn } => Some((position, logged.seq, turn)),
                _ => None,
            })?;
    unanswered_from(events, position, turn).map(|prompt| (seq, turn, prompt))
}

/// The number of the last turn in `events` when no `TurnEnd` follows its
/// `TurnStart` in file order and no conversation rewind withdrew it.
/// A code-only rewind does not close a conversation turn. This diagnoses the
/// log, not the cause of the interruption. `None` for a closed or empty log.
pub(crate) fn unterminated_turn(events: &[LoggedEvent]) -> Option<u64> {
    let (position, turn) = events
        .iter()
        .enumerate()
        .rev()
        .find_map(|(position, logged)| match logged.event {
            SessionEvent::TurnStart { turn } => Some((position, turn)),
            _ => None,
        })?;
    let mut closed = false;
    for logged in &events[position + 1..] {
        match logged.event {
            SessionEvent::TurnEnd { turn: ended, .. } if ended == turn => closed = true,
            // A rewind that takes the conversation back means the person
            // withdrew the turn; it did not die part way through.
            SessionEvent::Rewound { scope, .. } if scope.takes_back_conversation() => closed = true,
            _ => {}
        }
    }
    (!closed).then_some(turn)
}

/// The prompt of the turn at `start` when that turn is still accepted and
/// unanswered. A resume marker names this position, so `prepare` can retract
/// exactly what it handed back instead of re-deciding against a log that moved.
pub(crate) fn unanswered_at(events: &[LoggedEvent], start: SeqNo, turn: u64) -> Option<Message> {
    // Read from the turn's own record in file order, the order the log projects
    // in: a `Rewound` written after the turn answers it however the records
    // were numbered. Filtering by `seq > start` would mix the two orders —
    // skipping a record written after the turn but numbered below it, and
    // reading one written before it but numbered above.
    let (position, found) = turn_start_at(events, start)?;
    if found != turn {
        return None;
    }
    unanswered_from(events, position, turn)
}

/// [`unanswered_at`] for a caller that already holds the `TurnStart`'s position.
fn unanswered_from(events: &[LoggedEvent], position: usize, turn: u64) -> Option<Message> {
    let mut prompt = None;
    for logged in &events[position + 1..] {
        match &logged.event {
            SessionEvent::UserMessage {
                turn: said_in,
                text,
                images,
            } if *said_in == turn && prompt.is_none() => {
                prompt = Some(if images.is_empty() {
                    Message::user(text)
                } else {
                    Message::user_with_images(text, images.clone())
                });
            }
            SessionEvent::Injected { .. }
            | SessionEvent::Titled { .. }
            | SessionEvent::Checkpointed { .. }
            | SessionEvent::Compacted { .. }
            | SessionEvent::ToolResultsStubbed { .. }
            | SessionEvent::MessagesRewritten { .. } => {}
            // Notices that only describe the session or its setup do not mean
            // the model ran. A retry, a truncated answer or a recovered stream
            // does, so those stay on the refusal side.
            SessionEvent::Notice {
                notice:
                    NoticeKind::CompactionDegraded
                    | NoticeKind::ConfigSkipped
                    | NoticeKind::MemberNotRestored,
                ..
            } => {}
            _ => return None,
        }
    }
    prompt
}

/// The position and turn of the `TurnStart` at `seq`, read in file order — the
/// order the log projects in. Sequence numbers name positions; they do not order
/// records, so every walk that starts from a turn locates it through here.
pub(crate) fn turn_start_at(events: &[LoggedEvent], seq: SeqNo) -> Option<(usize, u64)> {
    let position = events.iter().position(|logged| logged.seq == seq)?;
    match events[position].event {
        SessionEvent::TurnStart { turn } => Some((position, turn)),
        _ => None,
    }
}

/// The turn whose `TurnStart` still sits at `seq`, when the log still has one
/// there. A marker records a position; a log that was truncated and rewritten
/// can reuse it for another turn, and a retraction must not follow it there.
pub(crate) fn turn_started_at(events: &[LoggedEvent], seq: SeqNo) -> Option<u64> {
    turn_start_at(events, seq).map(|(_, turn)| turn)
}

/// Move a reseeded fact's turn past the turns the log already used.
fn shift_turn(event: &mut SessionEvent, offset: u64) {
    if offset == 0 {
        return;
    }
    match event {
        SessionEvent::TurnStart { turn }
        | SessionEvent::UserMessage { turn, .. }
        | SessionEvent::AssistantMessage { turn, .. }
        | SessionEvent::ToolResultLogged { turn, .. }
        | SessionEvent::Injected { turn, .. }
        | SessionEvent::TurnEnd { turn, .. } => *turn += offset,
        _ => {}
    }
}

/// The `Titled` fact a converted session's stored name becomes, if it has one.
///
/// Any real name — the person's, a model's, or one read off the first prompt —
/// with `user_set` saying which it was, so a screen shows a name the person chose
/// the way it shows one chosen now. A placeholder (`session-…`, `default`) is not
/// a name and becomes nothing.
fn name_from_meta(meta: &SessionMeta, events: &[LoggedEvent]) -> Option<SessionEvent> {
    let name = meta.name.trim();
    if name.is_empty() || SessionMeta::name_needs_fallback(name, &meta.id) {
        return None;
    }
    Some(SessionEvent::Titled {
        turn: last_turn(events),
        title: name.to_string(),
        user_set: meta.user_renamed,
    })
}

/// The `Titled` fact a log is missing: its index says the person named the
/// session (`user_renamed`) and the log's own last name is not that one, chosen;
/// or a generated name came too late for the log (`name_unlogged`) and the log
/// has none.
///
/// How an index and its log come apart: a front end that renames by writing the
/// index only (`SessionManager::rename`, a page's rename of a closed session), while
/// a screen that reads its session from the log — the name on its composer is
/// the log's last `Titled` — sees none of it. `inherited` facts are a parent's:
/// a fork's name is only the ones it committed itself.
fn missing_name(
    meta: &SessionMeta,
    events: &[LoggedEvent],
    inherited: usize,
) -> Option<SessionEvent> {
    let name = meta.name.trim();
    if name.is_empty() || !(meta.user_renamed || meta.name_unlogged) {
        return None;
    }
    let last = events
        .iter()
        .skip(inherited)
        .rev()
        .find_map(|logged| match &logged.event {
            SessionEvent::Titled {
                title, user_set, ..
            } => Some((title.trim(), *user_set)),
            _ => None,
        });
    let logged = match last {
        Some(last) => !meta.user_renamed || last == (name, true),
        None => false,
    };
    if logged {
        return None;
    }
    Some(SessionEvent::Titled {
        turn: last_turn(events),
        title: name.to_string(),
        user_set: meta.user_renamed,
    })
}

fn last_turn(events: &[LoggedEvent]) -> u64 {
    events
        .iter()
        .map(|logged| logged.event.turn())
        .max()
        .unwrap_or(0)
}

/// One past the highest sequence the built log holds.
///
/// The append path allocates from the log's maximum, not its last record; a
/// whole-file conversion keeps the same shape so the two cannot disagree if a
/// builder ever stops numbering consecutively.
fn next_seq(events: &[LoggedEvent]) -> SeqNo {
    events
        .iter()
        .map(|logged| logged.seq)
        .max()
        .map_or(1, |highest| highest.saturating_add(1))
}

/// First line of the memory block `MemoryContext` injects. A synthetic system
/// message carrying it is memory, not a compaction summary.
const MEMORY_INJECTION_HEADER: &str = "=== MEMORY ===";

/// The facts a stored conversation is made of, numbered from `first_seq`.
///
/// The one crossing from a snapshot into a log: converting a session stored as
/// a snapshot, restoring one the log never held, and a runtime with no store
/// continuing from what it kept in memory. Lossy by construction — a snapshot
/// holds messages, not what happened — so it is never on the resume path of a
/// session that has a log.
///
/// Non-synthetic system messages are left out: they are regenerated for every
/// request. A synthetic user message cannot say which kind of injection it was,
/// so it comes back as a continuation — the same message to the model, one
/// provenance fewer.
///
/// Turn numbers come from the stored ids where the messages carry them, and are
/// counted otherwise; the last fact's turn is at least the snapshot's own
/// `turn_counter`, so the next turn continues the session's sequence instead of
/// reusing an id a rewind point or a turn stat was filed under.
pub fn events_from_snapshot(snapshot: &SessionSnapshot, first_seq: SeqNo) -> Vec<LoggedEvent> {
    let turns = turn_of_each_prompt(&snapshot.messages);
    let mut events: Vec<SessionEvent> = Vec::new();
    let mut turn = 0u64;
    let mut round = 0u32;
    let mut prompt = 0usize;

    for message in &snapshot.messages {
        match message.role {
            Role::System => {
                if message.synthetic {
                    let origin = if message.text.starts_with(MEMORY_INJECTION_HEADER) {
                        InjectionOrigin::Memory
                    } else {
                        InjectionOrigin::CompactionSummary
                    };
                    events.push(SessionEvent::Injected {
                        turn,
                        text: message.text.clone(),
                        origin,
                    });
                }
            }
            Role::User if !message.synthetic => {
                let opens;
                (turn, opens) = turns[prompt];
                prompt += 1;
                // One sent into a running turn is said in it: its rounds go on.
                if opens {
                    round = 0;
                    events.push(SessionEvent::TurnStart { turn });
                }
                events.push(SessionEvent::UserMessage {
                    turn,
                    text: message.text.clone(),
                    images: message.images.clone(),
                });
            }
            Role::User => {
                // An empty synthetic user message carrying images right after a
                // tool result is how a tool's picture reaches a vision model:
                // it belongs to that result, not to the conversation.
                let carrier = message.text.is_empty() && !message.images.is_empty();
                if carrier {
                    if let Some(SessionEvent::ToolResultLogged { images, .. }) = events.last_mut() {
                        if images.is_empty() {
                            images.clone_from(&message.images);
                            continue;
                        }
                    }
                }
                events.push(SessionEvent::Injected {
                    turn,
                    text: message.text.clone(),
                    origin: InjectionOrigin::Continuation,
                });
            }
            Role::Assistant => {
                round = message
                    .meta
                    .as_ref()
                    .map(|meta| meta.round)
                    .filter(|r| *r > round)
                    .unwrap_or(round + 1);
                events.push(SessionEvent::AssistantMessage {
                    turn,
                    round,
                    text: message.text.clone(),
                    reasoning: message.reasoning.clone().unwrap_or_default(),
                    tool_calls: message.tool_calls.clone(),
                    reasoning_blocks: message.reasoning_blocks.clone(),
                    meta: message.meta.clone(),
                });
            }
            Role::Tool => {
                events.push(SessionEvent::ToolResultLogged {
                    turn,
                    round,
                    call_id: message.tool_call_id.clone().unwrap_or_default(),
                    content: message.text.clone(),
                    is_error: message.is_error,
                    images: message.images.clone(),
                });
            }
        }
    }

    // The last turn is over, whatever it holds. Left open, a prompt with no reply
    // would be taken for one a dead process never answered and sent again when
    // the session is next opened, and any other for a turn that was cut off. A
    // turn that stored nothing (it failed before any message was kept) still
    // consumed its id and ends the same way. The boundary is not model-visible.
    let last = turn.max(snapshot.turn_counter);
    if turn > 0 && last > turn {
        events.push(SessionEvent::TurnEnd {
            turn,
            stop: atomcode_kernel::event::StopReason::Stopped,
            error: None,
        });
    }
    if last > 0 {
        events.push(SessionEvent::TurnEnd {
            turn: last,
            stop: atomcode_kernel::event::StopReason::Stopped,
            error: None,
        });
    }

    events
        .into_iter()
        .enumerate()
        .map(|(offset, event)| LoggedEvent {
            seq: first_seq + offset as SeqNo,
            at: 0,
            event,
        })
        .collect()
}

/// The turn each real user prompt belongs to, in order, and whether it opened it.
///
/// A turn takes one number, whatever comes of it. So where fewer numbers went by
/// between two replies than prompts were made, the first of those prompts were
/// sent into the turn that was running. A number seen again is that same turn
/// only while its rounds go on; otherwise the numbering had started over.
fn turn_of_each_prompt(messages: &[Message]) -> Vec<(u64, bool)> {
    let mut turns = Vec::new();
    let mut last = 0u64;
    let mut before: Option<(u64, u32)> = None;
    let mut waiting = 0u64;
    let mut place = |waiting: u64, before: Option<(u64, u32)>, after: Option<(u64, u32)>| {
        let joined = match (before, after) {
            (Some((from, _)), Some((to, _))) if to > from => waiting.saturating_sub(to - from),
            (Some((from, round)), Some((to, next))) if to == from && next > round => waiting,
            _ => 0,
        };
        for nth in 1..=waiting {
            // Where the start of the running turn was folded away, the first
            // prompt left of it opens it.
            let opens = nth > joined || last == 0;
            if opens {
                let number = if nth <= joined {
                    before
                } else {
                    after.filter(|_| nth == waiting)
                };
                last = number
                    .map(|(turn, _)| turn)
                    .filter(|turn| *turn > last)
                    .unwrap_or(last + 1);
            }
            turns.push((last, opens));
        }
    };
    for message in messages {
        if message.role == Role::User && !message.synthetic {
            waiting += 1;
        } else if let Some(meta) = message.meta.as_ref().filter(|meta| meta.turn_id > 0) {
            let after = Some((meta.turn_id, meta.round));
            place(waiting, before, after);
            (waiting, before) = (0, after);
        }
    }
    place(waiting, before, None);
    turns
}

/// Length of `value` as compact JSON, without allocating a throwaway buffer.
/// The reference projection only needs the size to enforce its retained bound;
/// `serde_json::to_vec(..).len()` allocated the whole encoding to measure it.
fn serialized_len(value: &serde_json::Value) -> SessionResult<usize> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_err(|error| SessionStoreError::Corrupt {
        kind: "session events",
        message: error.to_string(),
    })?;
    Ok(count.0)
}

/// A record's fact. A kind this build does not know was added by a newer one
/// — a later build appends kinds to a file an earlier one created, so the
/// header's version alone cannot say — and the file is refused as newer, not
/// read as corrupt.
///
/// Consume the value so ordinary event-log reads can move large strings into
/// the event instead of cloning the body from a borrowed JSON tree.
fn event_of(
    value: serde_json::Value,
    path: &std::path::Path,
    index: usize,
    header: Option<&SessionHeader>,
) -> SessionResult<SessionEvent> {
    let kind = value
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    serde_json::from_value(value).map_err(|error| {
        if error.to_string().starts_with("unknown variant") {
            SessionStoreError::FutureSchema {
                kind: "session events",
                found: header
                    .map(|h| h.version)
                    .unwrap_or(SESSION_FORMAT_VERSION)
                    .max(SESSION_FORMAT_VERSION)
                    + 1,
                supported: SESSION_FORMAT_VERSION,
            }
        } else {
            SessionStoreError::Corrupt {
                kind: "session events",
                message: format!(
                    "{}:{}: {} {error}",
                    path.display(),
                    index + 1,
                    kind.unwrap_or_default()
                ),
            }
        }
    })
}

/// Take a fact's pictures out of it, and say so in its text. Whether it had any.
fn leave_out_pictures(logged: &mut LoggedEvent) -> bool {
    let (text, images) = match &mut logged.event {
        SessionEvent::UserMessage { text, images, .. } => (text, images),
        SessionEvent::ToolResultLogged {
            content, images, ..
        } => (content, images),
        _ => return false,
    };
    let count = std::mem::take(images).len();
    if count > 0 {
        text.push_str(&format!("\n\n[{count} image(s) too large to keep]"));
    }
    count > 0
}

/// One inline record, including its terminating newline.
fn record_line(logged: &LoggedEvent) -> SessionResult<Vec<u8>> {
    serialize_record_line(logged, &logged.event, None)
}

/// Separate a tool result's pictures when its log supports the sidecar format.
/// Resolve that policy only for the events that can actually have a sidecar.
fn record_line_with_images(
    logged: &LoggedEvent,
    keep: impl FnOnce(&[atomcode_kernel::message::ImageContent]) -> SessionResult<bool>,
) -> SessionResult<Vec<u8>> {
    if let SessionEvent::ToolResultLogged {
        turn,
        round,
        call_id,
        content,
        is_error,
        images,
    } = &logged.event
    {
        if !images.is_empty() && keep(images)? {
            let event = SessionEvent::ToolResultLogged {
                turn: *turn,
                round: *round,
                call_id: call_id.clone(),
                content: content.clone(),
                is_error: *is_error,
                images: Vec::new(),
            };
            return serialize_record_line(logged, &event, Some(images.len()));
        }
    }
    record_line(logged)
}

fn serialize_record_line(
    logged: &LoggedEvent,
    event: &SessionEvent,
    image_count: Option<usize>,
) -> SessionResult<Vec<u8>> {
    #[derive(serde::Serialize)]
    struct Record<'a> {
        at: u64,
        event: &'a SessionEvent,
        #[serde(skip_serializing_if = "Option::is_none")]
        image_count: Option<usize>,
        seq: SeqNo,
    }

    let mut line = serde_json::to_vec(&Record {
        at: logged.at,
        event,
        image_count,
        seq: logged.seq,
    })
    .map_err(|error| SessionStoreError::Corrupt {
        kind: "session event",
        message: error.to_string(),
    })?;
    if line.len() + 1 > MAX_JSONL_LINE_BYTES {
        return Err(SessionStoreError::TooLarge {
            kind: "session event",
            limit: MAX_JSONL_LINE_BYTES,
            actual: line.len() + 1,
        });
    }
    line.push(b'\n');
    Ok(line)
}

/// Each finished turn of a session's log as the record `recall` and `/worklog`
/// read — the shape the transcript hook used to append, now folded from the
/// facts (`docs/adr/0024` §14).
///
/// Started when its `TurnStart` was committed and finished when its `TurnEnd`
/// was; the prompt, every reply's text and reasoning (a stopped reply's too),
/// each call paired with its result, the turn's usage. A turn taken back is kept
/// and marked `undone`, which the transcript never could. A turn with neither
/// words nor calls — a refused prompt — is left out, as it always was.
pub fn turn_records(session_id: &str, events: &[LoggedEvent]) -> Vec<TurnRecord> {
    use super::transcript::{ToolRecord, UsageRecord, RECORD_VERSION};

    let undone = atomcode_kernel::session::undone_turns(events);
    let results: std::collections::HashMap<_, _> = events
        .iter()
        .filter_map(|logged| match &logged.event {
            SessionEvent::ToolResultLogged {
                turn,
                round,
                call_id,
                content,
                is_error,
                ..
            } => Some((
                (*turn, *round, call_id.as_str()),
                (content.as_str(), *is_error),
            )),
            _ => None,
        })
        .collect();
    let mut records = Vec::new();
    let mut open: Option<TurnRecord> = None;
    for logged in events {
        let at = i64::try_from(logged.at).unwrap_or(i64::MAX);
        match &logged.event {
            SessionEvent::TurnStart { turn } => {
                open = Some(TurnRecord {
                    v: RECORD_VERSION,
                    started_at: Some(at),
                    ts: at,
                    iso: String::new(),
                    session_id: session_id.to_string(),
                    turn_id: *turn,
                    undone: undone.contains(turn),
                    user: String::new(),
                    assistant: String::new(),
                    reasoning: String::new(),
                    tools: Vec::new(),
                    usage: UsageRecord::default(),
                });
            }
            SessionEvent::UserMessage { text, .. } => {
                if let Some(record) = open.as_mut().filter(|r| r.user.is_empty()) {
                    record.user = text.clone();
                }
            }
            SessionEvent::AssistantMessage {
                turn,
                round,
                text,
                reasoning,
                tool_calls,
                meta,
                ..
            } => {
                let Some(record) = open.as_mut() else {
                    continue;
                };
                record.assistant.push_str(text);
                record.reasoning.push_str(reasoning);
                for call in tool_calls {
                    let (result, is_error) = results
                        .get(&(*turn, *round, call.id.as_str()))
                        .map(|(content, is_error)| (content.to_string(), *is_error))
                        .unwrap_or_default();
                    record.tools.push(ToolRecord {
                        name: call.name.clone(),
                        args: call.arguments.clone(),
                        result,
                        is_error,
                    });
                }
                if let Some(meta) = meta {
                    // The last round's prompt is how far the turn's context
                    // reached; output adds up across rounds.
                    record.usage.prompt = meta.tokens.prompt;
                    record.usage.completion = record
                        .usage
                        .completion
                        .saturating_add(meta.tokens.completion);
                    record.usage.cached = record.usage.cached.max(meta.tokens.cached);
                }
            }
            SessionEvent::PartialReply {
                text, reasoning, ..
            } => {
                if let Some(record) = open.as_mut() {
                    record.assistant.push_str(text);
                    record.reasoning.push_str(reasoning);
                }
            }
            SessionEvent::TurnEnd { turn, .. } => {
                let Some(mut record) = open.take().filter(|r| r.turn_id == *turn) else {
                    continue;
                };
                if record.assistant.is_empty() && record.tools.is_empty() {
                    continue;
                }
                record.ts = at;
                record.iso = chrono::DateTime::from_timestamp_millis(at)
                    .map(|d| d.to_rfc3339())
                    .unwrap_or_default();
                records.push(record);
            }
            _ => {}
        }
    }
    records
}

/// What the session picker and input history need from a completed turn.
pub struct HistoryTurn {
    pub user: String,
    pub assistant: String,
}

/// Text from completed, non-withdrawn turns, ordered oldest first.
pub struct HistoryText {
    pub model: Option<String>,
    pub turns: Vec<HistoryTurn>,
}

impl SessionManager {
    /// Visit each committed fact in order, holding one line at a time: a log
    /// may be hundreds of megabytes, most of it payload its reader drops.
    /// Pictures kept beside the log are not read. `Break` stops early.
    fn for_each_fact(
        &self,
        id: &str,
        mut visit: impl FnMut(LoggedEvent) -> ControlFlow<()>,
    ) -> SessionResult<()> {
        let path = self.events_path(id)?;
        let size = regular_file_len(&path)?;
        let too_large = |actual| SessionStoreError::TooLarge {
            kind: "session events",
            limit: MAX_JSONL_BYTES,
            actual,
        };
        if size > MAX_JSONL_BYTES {
            return Err(too_large(size));
        }
        let file = open_read_file(&path)?;
        let mut reader = BufReader::new(file.take(MAX_JSONL_BYTES as u64 + 1));
        let mut line = Vec::new();
        let mut total = 0;
        let mut header = None;
        for index in 0.. {
            line.clear();
            total += reader
                .read_until(b'\n', &mut line)
                .map_err(|error| io_at(&path, error))?;
            if total > MAX_JSONL_BYTES {
                return Err(too_large(total));
            }
            // As in the full reader, a failed append without a newline is not
            // a committed fact.
            if line.pop() != Some(b'\n') {
                break;
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let record: Line =
                serde_json::from_slice(&line).map_err(|error| SessionStoreError::Corrupt {
                    kind: "session events",
                    message: format!("{}:{}: {error}", path.display(), index + 1),
                })?;
            if let Some(found) = record.header {
                if found.version > SESSION_FORMAT_VERSION {
                    return Err(SessionStoreError::FutureSchema {
                        kind: "session events",
                        found: found.version,
                        supported: SESSION_FORMAT_VERSION,
                    });
                }
                header = Some(found);
                continue;
            }
            let (Some(seq), Some(value)) = (record.seq, record.event) else {
                return Err(SessionStoreError::Corrupt {
                    kind: "session events",
                    message: format!("{}:{}: not a record", path.display(), index + 1),
                });
            };
            let fact = LoggedEvent {
                seq,
                at: record.at,
                event: event_of(value, &path, index, header.as_ref())?,
            };
            if visit(fact).is_break() {
                break;
            }
        }
        Ok(())
    }

    /// When a session's first fact was written.
    pub(super) fn first_fact_at(&self, id: &str) -> SessionResult<Option<u64>> {
        let mut at = None;
        self.for_each_fact(id, |fact| {
            at = Some(fact.at);
            ControlFlow::Break(())
        })?;
        Ok(at)
    }

    /// [`turn_records`] of a session's log, one at a time as each turn ends, so
    /// that only the turn being read is held. Which turns were taken back is
    /// known only at the end: the records come unmarked, and those turns are
    /// what is returned.
    pub(super) fn for_each_turn_record(
        &self,
        id: &str,
        mut visit: impl FnMut(TurnRecord),
    ) -> SessionResult<std::collections::BTreeSet<u64>> {
        // What says a turn was taken back, and the facts of the turn being read.
        let mut marks: Vec<LoggedEvent> = Vec::new();
        let mut turn: Vec<LoggedEvent> = Vec::new();
        self.for_each_fact(id, |mut fact| {
            match &mut fact.event {
                SessionEvent::TurnStart { .. } => {
                    marks.push(fact.clone());
                    turn.clear();
                    turn.push(fact);
                    return ControlFlow::Continue(());
                }
                SessionEvent::Rewound { .. } | SessionEvent::Interrupted { .. } => {
                    marks.push(fact);
                    return ControlFlow::Continue(());
                }
                SessionEvent::UserMessage { images, .. }
                | SessionEvent::ToolResultLogged { images, .. } => *images = Vec::new(),
                SessionEvent::AssistantMessage {
                    reasoning_blocks, ..
                } => *reasoning_blocks = Vec::new(),
                SessionEvent::PartialReply { .. } | SessionEvent::TurnEnd { .. } => {}
                _ => return ControlFlow::Continue(()),
            }
            if turn.is_empty() {
                return ControlFlow::Continue(());
            }
            let ended = matches!(fact.event, SessionEvent::TurnEnd { .. });
            turn.push(fact);
            if ended {
                turn_records(id, &turn).into_iter().for_each(&mut visit);
                turn.clear();
            }
            ControlFlow::Continue(())
        })?;
        Ok(atomcode_kernel::session::undone_turns(&marks))
    }

    /// Validate all committed facts, without keeping tool payloads, images, or
    /// reasoning from the full log. Use the same turn and rewind rules as the
    /// transcript projection.
    pub fn read_history_text(&self, id: &str) -> SessionResult<HistoryText> {
        let mut model = None;
        let mut events = Vec::new();
        self.for_each_fact(id, |mut fact| {
            match &mut fact.event {
                SessionEvent::TurnStart { .. }
                | SessionEvent::TurnEnd { .. }
                | SessionEvent::Rewound { .. }
                | SessionEvent::Interrupted { .. } => {}
                SessionEvent::UserMessage { images, .. } => *images = Vec::new(),
                SessionEvent::AssistantMessage {
                    reasoning,
                    tool_calls,
                    reasoning_blocks,
                    meta,
                    ..
                } => {
                    *reasoning = String::new();
                    *reasoning_blocks = Vec::new();
                    *meta = None;
                    // Only the presence of a call matters for a text preview.
                    tool_calls.truncate(1);
                    if let Some(call) = tool_calls.first_mut() {
                        call.arguments = String::new();
                    }
                }
                SessionEvent::PartialReply { reasoning, .. } => *reasoning = String::new(),
                SessionEvent::RequestHeader { model: name, .. } => {
                    model = Some(std::mem::take(name));
                    return ControlFlow::Continue(());
                }
                _ => return ControlFlow::Continue(()),
            }
            events.push(fact);
            ControlFlow::Continue(())
        })?;
        let turns = turn_records(id, &events)
            .into_iter()
            .filter(|record| !record.undone)
            .map(|record| HistoryTurn {
                user: record.user,
                assistant: record.assistant,
            })
            .collect();
        Ok(HistoryText { model, turns })
    }
}

/// The facts one read of a session's log found, handed from opening the session
/// to the agent that replays them, so that a long log is not read again for it.
/// The file stays the authority: see [`SessionManager::still_current`].
pub struct OpenedLog {
    events: Vec<LoggedEvent>,
    /// How long the file was when it was read.
    bytes: u64,
}

impl OpenedLog {
    pub(super) fn new(events: Vec<LoggedEvent>, bytes: u64) -> Self {
        Self { events, bytes }
    }

    pub(super) fn events(&self) -> &[LoggedEvent] {
        &self.events
    }
}

/// A snapshot of what `events` project to.
pub fn snapshot_of(events: &[LoggedEvent]) -> SessionSnapshot {
    let mut snapshot = SessionSnapshot::new(derive_messages_with_meta(events));
    let turns = events.iter().map(|e| e.event.turn()).max().unwrap_or(0);
    snapshot.turn_counter = snapshot.turn_counter.max(turns);
    snapshot
}

pub(super) fn header_line(header: &SessionHeader) -> SessionResult<Vec<u8>> {
    let mut line =
        serde_json::to_vec(&serde_json::json!({ "header": header })).map_err(|error| {
            SessionStoreError::Corrupt {
                kind: "session header",
                message: error.to_string(),
            }
        })?;
    line.push(b'\n');
    Ok(line)
}

/// What a session is doing right now, as any process reading its files can
/// tell — the TUI that has it open need not be asked.
///
/// Only a session someone holds has an activity: a log whose last turn never
/// ended but whose lease is free was interrupted (the process died), and is not
/// running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionActivity {
    /// Open in a runtime, between turns.
    Open,
    /// A turn is under way.
    Running,
    /// A turn is waiting on a question put to the person.
    Waiting,
}

impl SessionManager {
    /// [`SessionActivity`] of `id`, or `None` when no runtime holds it.
    ///
    /// Reads the lease and the end of the log; never writes. A session from
    /// before the event log can only be told `Open`.
    pub fn activity(&self, id: &str) -> SessionResult<Option<SessionActivity>> {
        if !self.lease_is_held(id)? {
            return Ok(None);
        }
        if !self.is_event_session(id) {
            return Ok(Some(SessionActivity::Open));
        }
        self.activity_from_log_tail(id)
    }

    /// Scan newest complete lines first. Keep one line, not the entire log or
    /// growing windows; older history is never read after a decisive boundary.
    pub(super) fn activity_from_log_tail(
        &self,
        id: &str,
    ) -> SessionResult<Option<SessionActivity>> {
        let path = self.events_path(id)?;
        let mut file = open_read_file(&path)?;
        let len = file.metadata().map_err(|error| io_at(&path, error))?.len();
        scan_activity_backwards(&mut file, &path, len)
    }
}

#[derive(serde::Deserialize)]
struct ActivityLine {
    event: Option<ActivityFact>,
}

/// Unknown payload fields are skipped by serde, so a large tool result is not
/// allocated again as a JSON Value just to learn its event kind.
#[derive(serde::Deserialize)]
struct ActivityFact {
    kind: String,
    scope: Option<RewindScope>,
}

fn scan_activity_backwards(
    file: &mut fs::File,
    path: &Path,
    mut end: u64,
) -> SessionResult<Option<SessionActivity>> {
    let mut chunk = Vec::new();
    let mut reversed_line = Vec::new();
    let mut complete = false;
    let mut answers = 0usize;
    loop {
        let start = end.saturating_sub(TAIL_WINDOW);
        read_log_window(file, path, start, end, &mut chunk)?;
        for byte in chunk.iter().rev() {
            if *byte == b'\n' {
                if complete {
                    reversed_line.reverse();
                    if let Some(activity) = activity_line(&reversed_line, &mut answers, path)? {
                        return Ok(Some(activity));
                    }
                    reversed_line.clear();
                }
                // Discard any trailing append that has not committed a newline.
                complete = true;
            } else if complete {
                if reversed_line.len() >= MAX_JSONL_LINE_BYTES {
                    return Err(SessionStoreError::Corrupt {
                        kind: "session activity",
                        message: pt(PMsg::CapEventLineExceedsSizeLimit {
                            path: &path.display().to_string(),
                        })
                        .into_owned(),
                    });
                }
                reversed_line.push(*byte);
            }
        }
        if start == 0 {
            if complete && !reversed_line.is_empty() {
                reversed_line.reverse();
                if let Some(activity) = activity_line(&reversed_line, &mut answers, path)? {
                    return Ok(Some(activity));
                }
            }
            return Ok(Some(SessionActivity::Open));
        }
        end = start;
    }
}

fn activity_line(
    raw: &[u8],
    answers: &mut usize,
    path: &Path,
) -> SessionResult<Option<SessionActivity>> {
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let line: ActivityLine =
        serde_json::from_slice(raw).map_err(|error| SessionStoreError::Corrupt {
            kind: "session activity",
            message: format!("{}: {error}", path.display()),
        })?;
    let Some(event) = line.event else {
        return Ok(None);
    };
    Ok(match event.kind.as_str() {
        "turn_end" => Some(SessionActivity::Open),
        "rewound"
            if event
                .scope
                .is_some_and(|scope| scope.takes_back_conversation()) =>
        {
            Some(SessionActivity::Open)
        }
        "answered" => {
            *answers += 1;
            None
        }
        "asked" if *answers == 0 => Some(SessionActivity::Waiting),
        "asked" => {
            *answers -= 1;
            None
        }
        "turn_start" => Some(SessionActivity::Running),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::manager::{PrepareResumeReplay, ResumeReplay, StorageOwner};
    use atomcode_kernel::event::StopReason;
    use atomcode_kernel::message::Message;
    use atomcode_kernel::tool::ToolCall;

    const BUCKET: &str = "0123456789abcdef";

    fn store() -> (tempfile::TempDir, SessionManager) {
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(dir.path().join(BUCKET));
        (dir, manager)
    }

    fn meta(id: &str) -> SessionMeta {
        let mut meta = SessionMeta::new(id, "/work", 1_000);
        meta.owner = StorageOwner::Native;
        meta
    }

    fn created(manager: &SessionManager, id: &str) -> SessionLease {
        let lease = manager.acquire_lease(id).unwrap();
        manager
            .create_event_session(&lease, &SessionHeader::new(id), &meta(id))
            .unwrap();
        lease
    }

    #[test]
    fn prompt_preview_stops_at_the_first_prompt_and_ignores_an_incomplete_record() {
        let (_dir, manager) = store();
        let lease = created(&manager, "preview");
        let path = manager.events_path("preview").unwrap();
        let event = logged(
            1,
            0,
            SessionEvent::UserMessage {
                turn: 1,
                text: "first\n\tquestion".into(),
                images: Vec::new(),
            },
        );
        let mut line = record_line(&event).unwrap();
        assert_eq!(line.pop(), Some(b'\n'));
        let mark = manager.events_mark("preview").unwrap();
        open_append_file(&path).unwrap().write_all(&line).unwrap();
        assert_eq!(manager.first_prompt_preview("preview").unwrap(), None);

        manager.truncate_events(&lease, mark).unwrap();
        manager.append_events(&lease, &[event]).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(PROMPT_PREVIEW_BYTES * 2)
            .unwrap();
        assert_eq!(
            manager.first_prompt_preview("preview").unwrap().as_deref(),
            Some("first question")
        );
        manager.rename("preview", "default").unwrap();
        assert_eq!(manager.first_prompt_preview("preview").unwrap(), None);
    }

    /// #1851: a first turn cut off before it committed leaves its prompt in
    /// the log and a count of 0 in the index. The catalog finds the
    /// conversation in the log; a session nothing was said in stays empty.
    #[test]
    fn a_first_turn_cut_off_before_commit_still_has_a_conversation() {
        let (dir, manager) = store();
        let prompt = |text: &str, images: Vec<atomcode_kernel::message::ImageContent>| {
            vec![
                logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                logged(
                    2,
                    0,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: text.into(),
                        images,
                    },
                ),
            ]
        };
        let crashed = created(&manager, "crashed");
        manager
            .append_events(&crashed, &prompt("fix the build", vec![]))
            .unwrap();
        created(&manager, "empty");
        // A picture with no words is still something said.
        let picture = created(&manager, "picture");
        let image = atomcode_kernel::message::ImageContent {
            data: "AAAA".into(),
            media_type: "image/png".into(),
        };
        manager
            .append_events(&picture, &prompt("", vec![image]))
            .unwrap();
        // A first prompt past the label's 64 KiB read budget is still found.
        let large = created(&manager, "large");
        let big = "x".repeat(PROMPT_PREVIEW_BYTES as usize * 2);
        manager
            .append_events(&large, &prompt(&big, vec![]))
            .unwrap();
        assert_eq!(manager.first_prompt_preview("large").unwrap(), None);

        for id in ["crashed", "empty", "picture", "large"] {
            assert_eq!(manager.read_meta(id).unwrap().message_count, 0, "{id}");
        }
        let scan = SessionManager::scan_catalog(dir.path());
        let entry = |id: &str| scan.entries.iter().find(|e| e.id == id).unwrap();
        assert!(entry("crashed").unindexed_conversation);
        assert!(entry("crashed").has_conversation());
        assert!(entry("picture").has_conversation());
        assert!(entry("large").has_conversation());
        assert!(!entry("empty").has_conversation());
        assert!(!manager.logs_a_prompt("empty").unwrap());
    }

    /// A scan that meets the log locked by its writer cannot tell; it must
    /// not keep "no conversation" in the catalog cache. Unlocking changes
    /// neither the log's size nor its time, so a cached answer would outlive
    /// the lock until something else in the store changed.
    #[test]
    fn a_log_locked_during_a_scan_is_not_cached_as_empty() {
        let (dir, manager) = store();
        let lease = created(&manager, "writing");
        manager
            .append_events(
                &lease,
                &[logged(
                    1,
                    0,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "first question".into(),
                        images: vec![],
                    },
                )],
            )
            .unwrap();
        let path = manager.events_path("writing").unwrap();
        let before = fs::metadata(&path).unwrap();
        let writer = open_append_file(&path).unwrap();
        fs2::FileExt::lock_exclusive(&writer).unwrap();
        let scan = SessionManager::scan_catalog(dir.path());
        let locked = scan.entries.iter().find(|e| e.id == "writing").unwrap();
        assert!(!locked.has_conversation(), "nothing to tell while locked");
        drop(writer);
        let after = fs::metadata(&path).unwrap();
        assert_eq!(
            (before.len(), before.modified().ok()),
            (after.len(), after.modified().ok())
        );
        let scan = SessionManager::scan_catalog(dir.path());
        let entry = scan.entries.iter().find(|e| e.id == "writing").unwrap();
        assert!(
            entry.has_conversation(),
            "the next scan reads the log again"
        );
    }

    /// The harness writes injected context before the prompt. Each record has
    /// its own size limit; what came before the prompt must not use up the
    /// prompt's.
    #[test]
    fn a_prompt_near_the_record_limit_after_injected_context_is_found() {
        let (_dir, manager) = store();
        let lease = created(&manager, "context");
        let context = "c".repeat(MAX_JSONL_LINE_BYTES / 2);
        let prompt = "p".repeat(MAX_JSONL_LINE_BYTES - 4 * 1024);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::Injected {
                            turn: 1,
                            text: context,
                            origin: atomcode_kernel::session::InjectionOrigin::Memory,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: prompt,
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        assert!(manager.logs_a_prompt("context").unwrap());
    }

    /// Once a turn commits, the index is the authority: its count is used and
    /// the log is not read.
    #[test]
    fn a_committed_session_is_counted_by_its_index() {
        let (dir, manager) = store();
        let lease = created(&manager, "done");
        manager
            .append_events(
                &lease,
                &[logged(
                    1,
                    0,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "hi".into(),
                        images: vec![],
                    },
                )],
            )
            .unwrap();
        let mut meta = manager.read_meta("done").unwrap();
        meta.message_count = 2;
        meta.turn_count = 1;
        manager.write_meta(&meta).unwrap();
        let scan = SessionManager::scan_catalog(dir.path());
        let entry = scan.entries.iter().find(|e| e.id == "done").unwrap();
        assert!(!entry.unindexed_conversation);
        assert!(entry.has_conversation());
    }

    #[test]
    fn prompt_preview_skips_a_prompt_record_beyond_its_budget() {
        let (_dir, manager) = store();
        let lease = created(&manager, "large");
        manager
            .append_events(
                &lease,
                &[logged(
                    1,
                    0,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "x".repeat(PROMPT_PREVIEW_BYTES as usize),
                        images: Vec::new(),
                    },
                )],
            )
            .unwrap();
        assert_eq!(manager.first_prompt_preview("large").unwrap(), None);
    }

    #[test]
    fn prompt_preview_defers_while_the_event_log_is_locked_for_writing() {
        let (_dir, manager) = store();
        let lease = created(&manager, "busy");
        manager
            .append_events(
                &lease,
                &[logged(
                    1,
                    0,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "first question".into(),
                        images: Vec::new(),
                    },
                )],
            )
            .unwrap();

        let writer = open_append_file(&manager.events_path("busy").unwrap()).unwrap();
        fs2::FileExt::lock_exclusive(&writer).unwrap();
        assert!(manager.first_prompt_preview("busy").is_err());
        drop(writer);
        assert_eq!(
            manager.first_prompt_preview("busy").unwrap().as_deref(),
            Some("first question")
        );
    }

    #[test]
    fn a_turn_without_its_end_is_reported_as_unterminated() {
        let mid_turn = vec![
            logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
            logged(
                2,
                0,
                SessionEvent::UserMessage {
                    turn: 1,
                    text: "hello".into(),
                    images: vec![],
                },
            ),
        ];
        assert_eq!(
            unterminated_turn(&mid_turn),
            Some(1),
            "a TurnStart with no TurnEnd after it is a mid-turn death"
        );

        let finished = vec![
            logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
            logged(
                2,
                0,
                SessionEvent::TurnEnd {
                    turn: 1,
                    stop: StopReason::Stopped,
                    error: None,
                },
            ),
        ];
        assert_eq!(
            unterminated_turn(&finished),
            None,
            "a turn that recorded its end is not unterminated"
        );

        let later_turn_ended = vec![
            logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
            logged(
                2,
                0,
                SessionEvent::TurnEnd {
                    turn: 1,
                    stop: StopReason::Stopped,
                    error: None,
                },
            ),
            logged(3, 0, SessionEvent::TurnStart { turn: 2 }),
            logged(
                4,
                0,
                SessionEvent::TurnEnd {
                    turn: 2,
                    stop: StopReason::Stopped,
                    error: None,
                },
            ),
        ];
        assert_eq!(
            unterminated_turn(&later_turn_ended),
            None,
            "only the last turn decides: earlier ends do not leak"
        );
        assert_eq!(unterminated_turn(&[]), None, "an empty log holds no turn");
    }

    #[test]
    fn resume_notes_distinguish_unfinished_completed_and_withdrawn_turns() {
        for (ending, expect_note) in [
            (None, true),
            (
                Some(SessionEvent::TurnEnd {
                    turn: 1,
                    stop: StopReason::Stopped,
                    error: None,
                }),
                false,
            ),
            (
                Some(SessionEvent::TurnEnd {
                    turn: 1,
                    stop: StopReason::Cancelled,
                    error: None,
                }),
                false,
            ),
            (
                Some(SessionEvent::Rewound {
                    turn: 1,
                    to: 1,
                    scope: RewindScope::Conversation,
                }),
                false,
            ),
            (
                Some(SessionEvent::Rewound {
                    turn: 1,
                    to: 1,
                    scope: RewindScope::Both,
                }),
                false,
            ),
            (
                Some(SessionEvent::Rewound {
                    turn: 1,
                    to: 1,
                    scope: RewindScope::Code,
                }),
                true,
            ),
        ] {
            let (_dir, manager) = store();
            let lease = created(&manager, "resume-note");
            let mut events = vec![
                logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                logged(
                    2,
                    0,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "task".into(),
                        images: vec![],
                    },
                ),
                logged(
                    3,
                    0,
                    SessionEvent::AssistantMessage {
                        turn: 1,
                        round: 1,
                        text: "partial work".into(),
                        reasoning: String::new(),
                        tool_calls: vec![],
                        reasoning_blocks: vec![],
                        meta: None,
                    },
                ),
            ];
            if let Some(ending) = ending {
                events.push(logged(4, 0, ending));
            }
            manager.append_events(&lease, &events).unwrap();
            let before = manager.load_native_session(lease.id()).unwrap().snapshot;
            let mut notes = Vec::new();
            let (loaded, pending) = manager.open_for_resume_noting(&lease, &mut notes).unwrap();
            assert!(pending.is_none(), "work already began; do not replay");
            assert_eq!(loaded.snapshot, before, "diagnosis must not change history");
            assert_eq!(
                notes.iter().any(|n| n.contains("never recorded its end")),
                expect_note,
                "{events:?}: {notes:?}"
            );
            assert_eq!(manager.load_events(lease.id()).unwrap(), events);
        }
    }

    fn logged(seq: u64, at: u64, event: SessionEvent) -> LoggedEvent {
        LoggedEvent { seq, at, event }
    }

    fn create_v16_image_session(manager: &SessionManager, id: &str) -> SessionLease {
        let lease = manager.acquire_lease(id).unwrap();
        let mut header = SessionHeader::new(id);
        header.version = TOOL_IMAGE_SIDECAR_FORMAT_VERSION;
        manager
            .create_event_session(&lease, &header, &meta(id))
            .unwrap();
        lease
    }

    /// A tool result's pictures are kept beside the log, not in it: the fact
    /// records how many there were, the bytes live in `tool-images`, and a
    /// reader gets back the fact the model saw. A rollback and a fork move the
    /// sidecar with the facts it belongs to.
    #[test]
    fn a_tool_results_pictures_are_kept_beside_the_log() {
        let (_dir, manager) = store();
        let lease = create_v16_image_session(&manager, "shots");
        let images = vec![atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: "c2NyZWVuc2hvdA==".into(),
        }];
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 10, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        11,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "look".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        12,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![call("shot")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        13,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "shot".into(),
                            content: "a picture".into(),
                            is_error: false,
                            images: images.clone(),
                        },
                    ),
                    logged(
                        5,
                        14,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                ],
            )
            .unwrap();

        // Not one byte of picture data reaches the log; the count says it was there.
        let path = manager.events_path("shots").unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("c2NyZWVuc2hvdA=="), "the bytes left the log");
        assert!(raw.contains("\"image_count\":1"), "the count stays: {raw}");

        // A reader projects the fact the model saw, bytes and all.
        let events = manager.load_events("shots").unwrap();
        let pictures = events
            .iter()
            .find_map(|fact| match &fact.event {
                SessionEvent::ToolResultLogged { images, .. } => Some(images.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(pictures, images);

        // A fork carries the sidecar with the facts it copied.
        let (_, fork) = manager
            .fork_native_session("shots", "shots-fork", 20)
            .unwrap();
        assert_eq!(manager.read_event_header(fork.id()).unwrap().version, 16);
        assert_eq!(manager.read_meta(fork.id()).unwrap().format_version, 16);
        let forked = manager.load_events(fork.id()).unwrap();
        let copied = forked
            .iter()
            .find_map(|fact| match &fact.event {
                SessionEvent::ToolResultLogged { images, .. } => Some(images.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(copied, images, "a fork shows what the source showed");

        // A rollback that cuts the fact away cuts its pictures too.
        let forked_raw = std::fs::read_to_string(manager.events_path(fork.id()).unwrap()).unwrap();
        let mut cut = 0;
        for line in forked_raw.split_inclusive('\n') {
            if serde_json::from_str::<Line>(line).unwrap().seq == Some(4) {
                break;
            }
            cut += line.len();
        }
        assert!(cut > 0, "the fourth record is in the fork's log");
        manager.truncate_events(&fork, cut as u64).unwrap();
        assert!(
            manager.read_tool_images(fork.id(), 4).unwrap().is_none(),
            "no fact accounts for those bytes any more"
        );
        manager.delete(&fork).unwrap();

        manager.delete(&lease).unwrap();
    }

    fn stored_picture() -> atomcode_kernel::message::ImageContent {
        atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: "c2NyZWVuc2hvdA==".into(),
        }
    }

    fn pictured_tool_result(seq: SeqNo) -> LoggedEvent {
        logged(
            seq,
            13,
            SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "shot".into(),
                content: "a picture".into(),
                is_error: false,
                images: vec![stored_picture()],
            },
        )
    }

    #[test]
    fn opening_and_appending_to_a_v15_log_keep_pictures_inline() {
        let (_dir, manager) = store();
        let id = "old-shots";
        let lease = created(&manager, id);
        let header = manager.read_event_header(id).unwrap();
        assert_eq!(header.version, 15);
        let user = logged(
            2,
            11,
            SessionEvent::UserMessage {
                turn: 1,
                text: "look".into(),
                images: vec![stored_picture()],
            },
        );
        let first_tool = pictured_tool_result(3);
        let mut raw = header_line(&header).unwrap();
        raw.extend(record_line(&logged(1, 10, SessionEvent::TurnStart { turn: 1 })).unwrap());
        raw.extend(record_line(&user).unwrap());
        raw.extend(record_line(&first_tool).unwrap());
        raw.extend(
            record_line(&logged(
                4,
                14,
                SessionEvent::TurnEnd {
                    turn: 1,
                    stop: StopReason::Stopped,
                    error: None,
                },
            ))
            .unwrap(),
        );
        let complete = raw.len();
        raw.extend_from_slice(b"{\"seq\":");
        let path = manager.events_path(id).unwrap();
        fs::write(&path, &raw).unwrap();

        manager.open_for_resume(&lease).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            raw,
            "resume does not rewrite the log"
        );

        let appended = pictured_tool_result(5);
        manager
            .append_events(&lease, std::slice::from_ref(&appended))
            .unwrap();
        manager
            .append_event_allocating(&lease, 5, |seq| Ok(pictured_tool_result(seq)), |_| Ok(()))
            .unwrap();
        let updated = fs::read(&path).unwrap();
        assert!(updated.starts_with(&raw[..complete]));
        assert!(!String::from_utf8(updated).unwrap().contains("image_count"));
        assert_eq!(manager.read_event_header(id).unwrap().version, 15);
        assert_eq!(manager.read_meta(id).unwrap().format_version, 15);
        assert!(!manager.path_for(id, "tool-images").unwrap().exists());
        let events = manager.load_events(id).unwrap();
        assert_eq!(events[1], user);
        assert_eq!(events[2], first_tool);
        assert_eq!(events[4], appended);
        assert_eq!(events[5], pictured_tool_result(6));

        let snapshot = manager.project_snapshot(id).unwrap();
        manager
            .commit_native_runtime_mutation(&lease, &snapshot, |_, _, _| Ok(()))
            .unwrap();
        assert_eq!(manager.read_meta(id).unwrap().format_version, 15);

        let (_, fork) = manager.fork_native_session(id, "new-shots", 20).unwrap();
        assert_eq!(manager.read_event_header(fork.id()).unwrap().version, 15);
        assert_eq!(manager.read_meta(fork.id()).unwrap().format_version, 15);
        assert_eq!(manager.load_events(fork.id()).unwrap(), events);
        assert!(manager.read_tool_images(fork.id(), 3).unwrap().is_none());
    }

    #[test]
    fn an_existing_plain_v16_session_can_be_branched_for_rollback() {
        let (_dir, manager) = store();
        let source = create_v16_image_session(&manager, "plain-v16");
        manager.append_events(&source, &a_turn()).unwrap();
        let facts = manager.load_events(source.id()).unwrap();
        let source_path = manager.events_path(source.id()).unwrap();
        let original = fs::read(&source_path).unwrap();

        let (_, branch) = manager
            .branch_native_session(&source, "rollback-copy", 20)
            .unwrap();
        assert_eq!(manager.read_event_header(branch.id()).unwrap().version, 15);
        assert_eq!(manager.read_meta(branch.id()).unwrap().format_version, 15);
        assert_eq!(manager.load_events(branch.id()).unwrap(), facts);
        assert_eq!(fs::read(source_path).unwrap(), original);
        assert_eq!(manager.read_meta(source.id()).unwrap().format_version, 16);
    }

    #[test]
    fn the_reader_restores_sidecars_written_by_the_first_v16_writer() {
        let (_dir, manager) = store();
        let id = "already-written";
        let lease = manager.acquire_lease(id).unwrap();
        let mut header = SessionHeader::new(id);
        header.version = 15;
        manager
            .create_event_session(&lease, &header, &meta(id))
            .unwrap();
        let user = logged(
            2,
            11,
            SessionEvent::UserMessage {
                turn: 1,
                text: "look".into(),
                images: vec![stored_picture()],
            },
        );
        let mut raw = header_line(&header).unwrap();
        let tool = pictured_tool_result(1);
        for fact in [&tool, &user] {
            let mut event = serde_json::to_value(&fact.event).unwrap();
            event["images"] = serde_json::json!([]);
            raw.extend(
                serde_json::to_vec(&serde_json::json!({
                    "seq": fact.seq, "at": fact.at, "event": event, "image_count": 1,
                }))
                .unwrap(),
            );
            raw.push(b'\n');
            manager
                .write_tool_images(&lease, fact.seq, vec![stored_picture()])
                .unwrap();
        }
        let path = manager.events_path(id).unwrap();
        fs::write(&path, &raw).unwrap();
        assert_eq!(manager.load_events(id).unwrap(), vec![tool, user]);
    }

    /// A sidecar that is gone or does not match loses the pictures, not the
    /// session: the fact is read back without them and says so in its own
    /// text, and every other fact is as written. A malformed reference in the
    /// log itself is still refused.
    #[test]
    fn a_lost_or_mismatched_sidecar_keeps_the_fact_and_says_the_pictures_are_gone() {
        let (_dir, manager) = store();
        let lease = create_v16_image_session(&manager, "broken-shots");
        manager
            .append_event_allocating(&lease, 0, |seq| Ok(pictured_tool_result(seq)), |_| Ok(()))
            .unwrap();
        let after = logged(
            2,
            14,
            SessionEvent::TurnEnd {
                turn: 1,
                stop: StopReason::Stopped,
                error: None,
            },
        );
        manager
            .append_events(&lease, std::slice::from_ref(&after))
            .unwrap();
        assert_eq!(
            manager.load_events(lease.id()).unwrap(),
            vec![pictured_tool_result(1), after.clone()]
        );

        let degraded = || {
            let events = manager.load_events(lease.id()).unwrap();
            let SessionEvent::ToolResultLogged {
                content, images, ..
            } = &events[0].event
            else {
                panic!("{events:?}");
            };
            assert!(images.is_empty(), "{images:?}");
            assert_eq!(content, &format!("a picture\n\n{}", lost_images_note(1)));
            assert_eq!(events[1], after, "the rest of the log is untouched");
        };
        // More pictures beside the log than the line recorded.
        manager
            .write_tool_images(&lease, 1, vec![stored_picture(), stored_picture()])
            .unwrap();
        degraded();
        // A file whose own count disagrees with what it holds.
        let file = manager
            .path_for(lease.id(), "tool-images")
            .unwrap()
            .join("1.image");
        let forged_count = super::super::presentation::ToolImages {
            count: 1,
            images: vec![stored_picture(), stored_picture()],
        };
        fs::write(&file, serde_json::to_vec(&forged_count).unwrap()).unwrap();
        degraded();
        // Unreadable.
        fs::write(&file, b"not json").unwrap();
        degraded();
        // Gone.
        manager.write_tool_images(&lease, 1, Vec::new()).unwrap();
        degraded();
        // And the session still takes writes: a runtime mutation reads the log.
        let snapshot = manager.project_snapshot(lease.id()).unwrap();
        manager
            .commit_native_runtime_mutation(&lease, &snapshot, |_, _, _| Ok(()))
            .unwrap();

        // A reference the log itself got wrong is not a lost picture.
        let path = manager.events_path(lease.id()).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        fs::write(&path, raw.replace("\"image_count\":1", "\"image_count\":0")).unwrap();
        assert!(matches!(
            manager.load_events(lease.id()),
            Err(SessionStoreError::Corrupt {
                kind: "tool images",
                ..
            })
        ));
    }

    #[test]
    fn storage_ids_separate_members_from_literal_escapes_and_other_members() {
        let ids = [
            "a~b", "a/b", "a~1b", "a~b/c", "a/b~c", "a/b/c", "a~0b/c", "a%2Fb",
        ];
        let keys: std::collections::BTreeSet<_> = ids.map(storage_id).into_iter().collect();
        assert_eq!(keys.len(), ids.len());
        assert_eq!(storage_id("a~b"), "a~b");
        let (_dir, manager) = store();
        for key in keys {
            assert!(manager.events_path(&key).is_ok());
        }
        assert!(manager.resolve_storage_id("a~b.1.").is_err());
        assert!(manager.events_path("a~b.2.").is_err());
        assert!(manager.events_path("a~../x.1.").is_err());
    }

    #[test]
    fn a_maximum_length_member_with_literal_tildes_fits_the_atomic_writer() {
        let (_dir, manager) = store();
        let parent = "~".repeat(super::super::manager::MAX_SESSION_ID_BYTES - 2);
        let mut header = SessionHeader::new(format!("{parent}/x"));
        header.parent = Some(parent);
        let id = storage_id(&header.id);
        let mut index = meta(&id);
        index.parent = header.parent.clone();
        let lease = manager.acquire_lease(&id).unwrap();
        manager
            .create_event_session(&lease, &header, &index)
            .unwrap();
        assert_eq!(manager.resolve_storage_id(&header.id).unwrap(), id);
    }

    #[test]
    fn a_literal_tilde_session_survives_member_creation_and_lead_deletion() {
        let (_dir, manager) = store();
        let lead = created(&manager, "a");
        let literal = created(&manager, "a~b");
        manager.append_events(&literal, &a_turn()).unwrap();
        let original = manager.load_events("a~b").unwrap();
        assert!(!original.is_empty());
        let key = manager.resolve_storage_id("a/b").unwrap();
        assert_ne!(key, literal.id());
        let member = manager.acquire_lease(&key).unwrap();
        let mut header = SessionHeader::new("a/b");
        header.parent = Some("a".into());
        let mut index = meta(&key);
        index.parent = header.parent.clone();
        manager
            .create_event_session(&member, &header, &index)
            .unwrap();
        assert!(manager.load_events(&key).unwrap().is_empty());
        drop((member, literal));
        manager.delete(&lead).unwrap();
        assert!(!manager.is_event_session(&key));
        let literal = manager.acquire_lease("a~b").unwrap();
        manager.open_for_resume(&literal).unwrap();
        assert_eq!(manager.load_events("a~b").unwrap(), original);
    }

    #[test]
    fn member_resolution_propagates_index_lookup_errors() {
        let (_dir, manager) = store();
        fs::write(manager.root(), b"not a directory").unwrap();
        assert!(manager.resolve_storage_id("a/b").is_err());
    }

    #[test]
    fn a_legacy_member_keeps_its_lease_and_requires_a_matching_index() {
        let (_dir, manager) = store();
        let mut header = SessionHeader::new("a~b/c");
        header.parent = Some("a~b".into());
        let mut index = meta("a~b~c");
        index.parent = header.parent.clone();
        let lease = manager.acquire_lease(&index.id).unwrap();
        fs::write(
            manager.events_path(&index.id).unwrap(),
            header_line(&header).unwrap(),
        )
        .unwrap();
        manager
            .write_index_unlocked(&index, header.version)
            .unwrap();
        let key = manager.resolve_storage_id(&header.id).unwrap();
        assert_eq!(key, index.id);
        assert!(manager.acquire_lease(&key).is_err());
        manager.append_events(&lease, &a_turn()).unwrap();
        assert_eq!(manager.load_events(&key).unwrap().len(), 4);
        assert!(manager.resolve_storage_id("a~b~c").is_err());
        assert_eq!(
            manager.resolve_storage_id("a/b/c").unwrap(),
            storage_id("a/b/c")
        );
        index.parent = Some("other".into());
        manager
            .write_index_unlocked(&index, header.version)
            .unwrap();
        assert!(manager.resolve_storage_id(&header.id).is_err());
        assert!(!manager.is_event_session(&storage_id(&header.id)));

        // A committed new key wins even if the old index is damaged.
        let new_key = storage_id(&header.id);
        let new_lease = manager.acquire_lease(&new_key).unwrap();
        let mut new_index = meta(&new_key);
        new_index.parent = header.parent.clone();
        manager
            .create_event_session(&new_lease, &header, &new_index)
            .unwrap();
        assert_eq!(manager.resolve_storage_id(&header.id).unwrap(), new_key);
        assert!(manager.load_events(&new_key).unwrap().is_empty());
        assert_eq!(manager.load_events(&key).unwrap().len(), 4);
    }

    /// A delegated agent's session is kept under its parent (`docs/adr/0024`
    /// §11): stored under an id a file can have, found through its parent,
    /// never listed, searched or opened on its own, and deleted with it.
    #[test]
    fn a_delegated_session_is_kept_under_its_parent() {
        let (dir, manager) = store();
        let lead = created(&manager, "lead");
        let said = |text: &str| {
            a_turn()
                .into_iter()
                .map(|mut logged| {
                    if let SessionEvent::UserMessage { text: said, .. } = &mut logged.event {
                        *said = text.into();
                    }
                    logged
                })
                .collect::<Vec<_>>()
        };
        manager
            .append_events(&lead, &said("the lead asked about kiwi"))
            .unwrap();

        let child = storage_id("lead/scout");
        assert_eq!(child, "lead~scout.1.");
        let child_lease = manager.acquire_lease(&child).unwrap();
        let mut header = SessionHeader::new("lead/scout");
        header.parent = Some("lead".into());
        let mut child_meta = meta(&child);
        child_meta.parent = Some("lead".into());
        manager
            .create_event_session(&child_lease, &header, &child_meta)
            .unwrap();
        manager
            .append_events(&child_lease, &said("the scout looked for kiwi"))
            .unwrap();
        assert_eq!(manager.read_event_header(&child).unwrap().id, "lead/scout");

        let ids = |metas: Vec<SessionMeta>| metas.into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(manager.list()), ["lead"]);
        assert_eq!(ids(manager.children("lead")), ["lead~scout.1."]);
        assert_eq!(
            SessionManager::scan_catalog(dir.path())
                .entries
                .into_iter()
                .map(|e| e.id)
                .collect::<Vec<_>>(),
            ["lead"],
            "no catalog offers it"
        );
        let found = crate::session::RecallTool::new(manager.root())
            .search_dir(manager.root(), "kiwi", None, None, 8)
            .unwrap();
        assert!(
            found.contains("the lead asked") && !found.contains("the scout looked"),
            "{found}"
        );
        assert!(
            matches!(
                manager.open_for_resume(&child_lease),
                Err(SessionStoreError::InvalidId { .. })
            ),
            "it is not opened on its own"
        );

        drop(child_lease);
        manager.delete(&lead).unwrap();
        assert!(!manager.is_event_session(&child), "it went with its parent");
    }

    fn a_turn() -> Vec<LoggedEvent> {
        vec![
            logged(1, 10, SessionEvent::TurnStart { turn: 1 }),
            logged(
                2,
                11,
                SessionEvent::UserMessage {
                    turn: 1,
                    text: "hello".into(),
                    images: vec![],
                },
            ),
            logged(
                3,
                12,
                SessionEvent::AssistantChunk {
                    turn: 1,
                    round: 1,
                    delta: "hi".into(),
                    reasoning: false,
                },
            ),
            logged(
                4,
                13,
                SessionEvent::AssistantMessage {
                    turn: 1,
                    round: 1,
                    text: "hi there".into(),
                    reasoning: String::new(),
                    tool_calls: vec![],
                    reasoning_blocks: Vec::new(),
                    meta: None,
                },
            ),
            logged(
                5,
                14,
                SessionEvent::TurnEnd {
                    turn: 1,
                    stop: StopReason::Stopped,
                    error: None,
                },
            ),
        ]
    }

    #[test]
    fn text_history_matches_full_projection_on_older_rewound_logs_with_a_torn_tail() {
        let (_dir, manager) = store();
        let id = "history";
        let lease = manager.acquire_lease(id).unwrap();
        let mut header = SessionHeader::new(id);
        header.version = SESSION_FORMAT_VERSION - 1;
        manager
            .create_event_session(&lease, &header, &meta(id))
            .unwrap();
        let mut facts = Vec::new();
        for turn in 1..=4 {
            for mut fact in a_turn() {
                match &mut fact.event {
                    SessionEvent::TurnStart { turn: slot }
                    | SessionEvent::AssistantChunk { turn: slot, .. }
                    | SessionEvent::TurnEnd { turn: slot, .. } => *slot = turn,
                    SessionEvent::UserMessage {
                        turn: slot, text, ..
                    } => {
                        *slot = turn;
                        *text = format!("question {turn}");
                    }
                    SessionEvent::AssistantMessage {
                        turn: slot,
                        text,
                        tool_calls,
                        ..
                    } => {
                        *slot = turn;
                        if turn == 1 {
                            text.clear();
                            tool_calls.push(atomcode_kernel::tool::ToolCall {
                                id: "call".into(),
                                name: "read".into(),
                                arguments: "large".repeat(30_000),
                            });
                        }
                    }
                    _ => unreachable!(),
                }
                fact.seq += (turn - 1) * 5;
                facts.push(fact);
            }
        }
        facts.extend([
            logged(
                21,
                20,
                SessionEvent::Rewound {
                    turn: 4,
                    to: 16,
                    scope: RewindScope::Conversation,
                },
            ),
            logged(
                22,
                21,
                SessionEvent::Interrupted {
                    turn: 3,
                    undone: true,
                },
            ),
            logged(
                23,
                22,
                SessionEvent::RequestHeader {
                    turn: 5,
                    round: 1,
                    model: "latest-model".into(),
                    reason: atomcode_kernel::session::HeaderReason::Series,
                },
            ),
        ]);
        manager.append_events(&lease, &facts).unwrap();
        let mut file = open_append_file(&manager.events_path(id).unwrap()).unwrap();
        file.write_all(b"{\"event\":{\"kind\":\"rewound\"").unwrap();

        let full = turn_records(id, &manager.load_events(id).unwrap());
        let history = manager.read_history_text(id).unwrap();
        assert_eq!(history.model.as_deref(), Some("latest-model"));
        assert_eq!(history.turns.len(), 2);
        assert_eq!(
            history
                .turns
                .iter()
                .map(|turn| (&turn.user, &turn.assistant))
                .collect::<Vec<_>>(),
            full.iter()
                .filter(|turn| !turn.undone)
                .map(|turn| (&turn.user, &turn.assistant))
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn a_running_turn_has_no_completion_timestamp_until_turn_end() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        let events = a_turn();
        manager.append_events(&lease, &events[..4]).unwrap();
        let times = manager.load_transcript_timestamps("s1").unwrap();
        assert_eq!(times[&1].started_at, Some(10));
        assert_eq!(times[&1].completed_at, None);
        manager.append_events(&lease, &events[4..]).unwrap();
        let times = manager.load_transcript_timestamps("s1").unwrap();
        assert_eq!(times[&1].started_at, Some(10));
        assert_eq!(times[&1].completed_at, Some(14));
    }

    /// An event session keeps its facts — not the chunks — with their numbers
    /// and times; a snapshot read of it is the projection of those facts; its
    /// turn times come from them; and the catalog lists it.
    #[test]
    fn an_event_session_is_created_appended_and_read_back() {
        let (dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();

        let stored = manager.load_events("s1").unwrap();
        assert_eq!(
            stored.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2, 4, 5],
            "chunks are not written"
        );
        assert_eq!(
            stored.iter().map(|e| e.at).collect::<Vec<_>>(),
            vec![10, 11, 13, 14]
        );
        assert_eq!(manager.read_event_header("s1").unwrap().id, "s1");

        let loaded = manager.load_native_session("s1").unwrap();
        assert_eq!(
            loaded.snapshot.messages,
            derive_messages_with_meta(&stored),
            "a snapshot of an event session is its projection"
        );
        assert_eq!(loaded.meta.id, "s1");

        let times = manager.load_transcript_timestamps("s1").unwrap();
        assert_eq!(times[&1].started_at, Some(10));
        assert_eq!(times[&1].completed_at, Some(14));

        let scan = SessionManager::scan_catalog(dir.path());
        assert!(
            scan.entries.iter().any(|entry| entry.id == "s1"),
            "{scan:#?}"
        );
        assert!(scan.diagnostics.is_empty(), "{:#?}", scan.diagnostics);
    }

    /// Nothing an event session writes has a name a build from before the
    /// format scans for (`docs/adr/0024` §16): rolling back cannot pick up half
    /// of it.
    #[test]
    fn an_event_session_leaves_nothing_an_older_version_recognises() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        manager.rename("s1", "renamed").unwrap();
        manager.write_todo_sidecar("s1", &[], 2, None).unwrap();
        manager
            .commit_native_runtime_mutation(
                &lease,
                &SessionSnapshot::new(Vec::new()),
                |_, meta, _| {
                    meta.turn_count += 1;
                    Ok(())
                },
            )
            .unwrap();

        let names: Vec<String> = fs::read_dir(manager.root())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        for name in &names {
            for older in [".snapshot", ".meta", ".jsonl", ".json"] {
                assert!(
                    !name.ends_with(older),
                    "`{name}` is a file an older build would read: {names:?}"
                );
            }
        }
        assert!(names.iter().any(|n| n == "s1.events") && names.iter().any(|n| n == "s1.index"));
    }

    /// The log is the content: a runtime mutation writes only what sits beside
    /// it, whatever snapshot it is handed.
    #[test]
    fn a_runtime_mutation_leaves_the_log_alone() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        let before = fs::read(manager.events_path("s1").unwrap()).unwrap();

        manager
            .commit_native_runtime_mutation(
                &lease,
                &SessionSnapshot::new(Vec::new()),
                |current, meta, _| {
                    assert_eq!(current.messages.len(), 2, "handed the projection");
                    meta.turn_count = 7;
                    Ok(())
                },
            )
            .unwrap();

        assert_eq!(
            fs::read(manager.events_path("s1").unwrap()).unwrap(),
            before
        );
        assert_eq!(manager.read_meta("s1").unwrap().turn_count, 7);
        assert_eq!(manager.load_snapshot("s1").unwrap().messages.len(), 2);
    }

    /// `recall` and `/worklog` read a session's turns out of its log: each
    /// finished turn with its prompt, what was said (a stopped reply's words
    /// too), each call beside its result and when it ran. A turn taken back is
    /// kept and marked, and the day's recap leaves it out.
    #[test]
    fn a_sessions_turns_are_read_out_of_its_log() {
        use atomcode_kernel::tool::ToolCall;

        let (dir, manager) = store();
        let lease = created(&manager, "s1");
        let call = ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        };
        let mut facts = vec![
            logged(1, 1_000, SessionEvent::TurnStart { turn: 1 }),
            logged(
                2,
                1_000,
                SessionEvent::UserMessage {
                    turn: 1,
                    text: "remember kiwi".into(),
                    images: vec![],
                },
            ),
            logged(
                3,
                1_100,
                SessionEvent::AssistantMessage {
                    turn: 1,
                    round: 1,
                    text: "reading".into(),
                    reasoning: String::new(),
                    tool_calls: vec![call],
                    reasoning_blocks: Vec::new(),
                    meta: None,
                },
            ),
            logged(
                4,
                1_200,
                SessionEvent::ToolResultLogged {
                    turn: 1,
                    round: 1,
                    call_id: "c1".into(),
                    content: "kiwi.txt".into(),
                    is_error: false,
                    images: vec![],
                },
            ),
            logged(
                5,
                1_500,
                SessionEvent::TurnEnd {
                    turn: 1,
                    stop: StopReason::Stopped,
                    error: None,
                },
            ),
        ];
        // Turn 2, taken back.
        facts.extend(a_turn().into_iter().map(|mut fact| {
            fact.seq += 10;
            fact.at += 2_000;
            shift_turn(&mut fact.event, 1);
            fact
        }));
        facts.push(logged(
            20,
            2_600,
            SessionEvent::Rewound {
                turn: 2,
                to: 11,
                scope: RewindScope::Conversation,
            },
        ));
        // Turn 3, stopped part way and kept.
        facts.extend([
            logged(21, 3_000, SessionEvent::TurnStart { turn: 3 }),
            logged(
                22,
                3_000,
                SessionEvent::UserMessage {
                    turn: 3,
                    text: "and then?".into(),
                    images: vec![],
                },
            ),
            logged(
                23,
                3_100,
                SessionEvent::PartialReply {
                    turn: 3,
                    round: 1,
                    text: "I was saying".into(),
                    reasoning: String::new(),
                },
            ),
            logged(
                24,
                3_100,
                SessionEvent::Interrupted {
                    turn: 3,
                    undone: false,
                },
            ),
            logged(
                25,
                3_200,
                SessionEvent::TurnEnd {
                    turn: 3,
                    stop: StopReason::Cancelled,
                    error: None,
                },
            ),
        ]);
        manager.append_events(&lease, &facts).unwrap();

        // Exercise the shared history reader used by the WebUI as well as recall's
        // projection: an event header must never be parsed as a legacy TurnRecord.
        let records = manager.load_transcript_records("s1").unwrap();
        assert_eq!(
            records
                .iter()
                .map(|r| (r.turn_id, r.undone))
                .collect::<Vec<_>>(),
            vec![(1, false), (2, true), (3, false)]
        );
        assert_eq!(records[0].user, "remember kiwi");
        assert_eq!((records[0].started_at, records[0].ts), (Some(1_000), 1_500));
        assert_eq!(records[0].tools[0].result, "kiwi.txt");
        assert_eq!(records[2].assistant, "I was saying");

        let recalled = crate::session::RecallTool::new(manager.root())
            .search_dir(manager.root(), "kiwi", None, None, 8)
            .unwrap();
        assert!(recalled.contains("remember kiwi"), "{recalled}");

        let day = crate::session::collect_day_turns(dir.path(), 0, 10_000);
        assert_eq!(
            day.iter().map(|t| t.user.as_str()).collect::<Vec<_>>(),
            vec!["remember kiwi", "and then?"]
        );
    }

    #[tokio::test]
    async fn recall_expands_the_original_review_after_two_compactions_and_reopen() {
        use atomcode_kernel::tool::{Tool, ToolCall, ToolContext};

        let (_dir, manager) = store();
        let lease = created(&manager, "review-session");
        let other = created(&manager, "other-session");
        let reply = format!("{}\nC4: escape_html 单趟化", "界".repeat(3_000));
        let review = "P5: MAX_CHAIN_DEPTH 提升\nP7: json write_char";
        let facts = vec![
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::AssistantMessage {
                turn: 1,
                round: 1,
                text: reply.clone(),
                reasoning: "private reasoning".into(),
                tool_calls: vec![
                    ToolCall {
                        id: "review".into(),
                        name: "code_review".into(),
                        arguments: "private arguments".into(),
                    },
                    ToolCall {
                        id: "bash".into(),
                        name: "bash".into(),
                        arguments: "{}".into(),
                    },
                ],
                reasoning_blocks: vec![],
                meta: None,
            },
            SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "review".into(),
                content: review.into(),
                is_error: false,
                images: vec![],
            },
            SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "bash".into(),
                content: "unrelated tool output".into(),
                is_error: false,
                images: vec![],
            },
            SessionEvent::TurnEnd {
                turn: 1,
                stop: StopReason::Stopped,
                error: None,
            },
            SessionEvent::Compacted {
                turn: 2,
                through: 5,
                summary: "Reviewed code.".into(),
                from: 0,
            },
            SessionEvent::Compacted {
                turn: 3,
                through: 6,
                summary: "Worked on code.".into(),
                from: 0,
            },
            SessionEvent::TurnStart { turn: 4 },
            SessionEvent::AssistantMessage {
                turn: 4,
                round: 1,
                text: "unfinished review".into(),
                reasoning: String::new(),
                tool_calls: vec![],
                reasoning_blocks: vec![],
                meta: None,
            },
        ];
        let facts: Vec<_> = facts
            .into_iter()
            .enumerate()
            .map(|(index, event)| logged(index as u64 + 1, 1000, event))
            .collect();
        manager.append_events(&lease, &facts).unwrap();
        manager.append_events(&other, &facts).unwrap();
        drop(lease);
        drop(other);

        let reopened = SessionManager::with_root(manager.root());
        let recall =
            crate::session::RecallTool::new(reopened.root()).with_current_session("review-session");
        assert!(recall.self_bounds_output());
        let context = ToolContext {
            working_dir: reopened.root().into(),
            cancel: Default::default(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        };
        let hit = recall
            .execute(
                r#"{"current_session":true,"query":"MAX_CHAIN_DEPTH"}"#,
                &context,
            )
            .await;
        assert!(!hit.is_error, "{}", hit.content);
        assert_eq!(hit.content.matches("read_turn 1").count(), 1);
        assert!(!hit.content.contains("other-s"));
        assert!(!hit.content.contains("P7:"));

        let page = recall.execute(r#"{"read_turn":1}"#, &context).await;
        assert!(!page.is_error, "{}", page.content);
        let first: serde_json::Value = serde_json::from_str(&page.content).unwrap();
        let offset = first["next_offset"].as_u64().unwrap();
        let next = recall
            .execute(&format!(r#"{{"read_turn":1,"offset":{offset}}}"#), &context)
            .await;
        assert!(!next.is_error, "{}", next.content);
        let next: serde_json::Value = serde_json::from_str(&next.content).unwrap();
        assert!(next["next_offset"].is_null());
        let recovered = format!(
            "{}{}",
            first["text"].as_str().unwrap(),
            next["text"].as_str().unwrap()
        );
        assert_eq!(recovered, format!("{reply}\n\n[code_review]\n{review}"));
        assert_eq!(next["undone"], false);
        assert!(
            recall
                .execute(r#"{"read_turn":4}"#, &context)
                .await
                .is_error
        );
        assert!(
            recall
                .execute(r#"{"read_turn":1,"session":"other-session"}"#, &context)
                .await
                .is_error
        );

        let lease = reopened.acquire_lease("review-session").unwrap();
        reopened
            .append_events(
                &lease,
                &[logged(
                    10,
                    1001,
                    SessionEvent::Rewound {
                        turn: 4,
                        to: 0,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();
        let withdrawn = recall.execute(r#"{"read_turn":1}"#, &context).await;
        let withdrawn: serde_json::Value = serde_json::from_str(&withdrawn.content).unwrap();
        assert_eq!(withdrawn["undone"], true);
    }

    /// A session a newer build last wrote is listed and marked, and opening it is
    /// refused before its log is read; the rest of the project is untouched.
    #[test]
    fn a_session_a_newer_build_wrote_is_listed_but_not_opened() {
        let (dir, manager) = store();
        let newer = created(&manager, "newer");
        let current = created(&manager, "current");
        manager
            .update_meta("newer", |meta| {
                meta.format_version = SESSION_FORMAT_VERSION + 1
            })
            .unwrap();

        let scan = SessionManager::scan_catalog(dir.path());
        let marked = |id: &str| {
            scan.entries
                .iter()
                .find(|entry| entry.id == id)
                .unwrap_or_else(|| panic!("{id} listed: {scan:#?}"))
                .needs_newer_version
        };
        assert!(marked("newer"));
        assert!(!marked("current"));

        assert!(matches!(
            manager.open_for_resume(&newer),
            Err(SessionStoreError::FutureSchema { .. })
        ));
        manager.open_for_resume(&current).unwrap();

        // What marks a session is this build writing it: at creation, and at
        // every runtime write after one an older build made.
        assert_eq!(
            manager.read_meta("current").unwrap().format_version,
            atomcode_kernel::session::BASE_SESSION_FORMAT_VERSION
        );
        manager
            .update_meta("current", |meta| meta.format_version = 1)
            .unwrap();
        manager
            .commit_native_runtime_mutation(
                &current,
                &SessionSnapshot::new(Vec::new()),
                |_, _, _| Ok(()),
            )
            .unwrap();
        assert_eq!(
            manager.read_meta("current").unwrap().format_version,
            atomcode_kernel::session::BASE_SESSION_FORMAT_VERSION
        );
    }

    #[test]
    fn extension_facts_raise_only_their_own_reader_floor() {
        for version in [15, 16] {
            verify_extension_floors(version, None);
        }
    }

    #[test]
    #[ignore = "requires an independently built v15 reader in DSH_V15_READER"]
    fn v15_reader_resumes_plain_history_and_refuses_extension_sessions() {
        let reader = std::env::var_os("DSH_V15_READER").expect("set DSH_V15_READER");
        verify_extension_floors(15, Some(std::path::Path::new(&reader)));
    }

    #[test]
    #[ignore = "requires an independently built v16 reader in DSH_V16_READER"]
    fn v16_reader_resumes_plain_history_and_refuses_extension_sessions() {
        let reader = std::env::var_os("DSH_V16_READER").expect("set DSH_V16_READER");
        verify_extension_floors(16, Some(std::path::Path::new(&reader)));
    }

    fn verify_extension_floors(version: u32, reader: Option<&std::path::Path>) {
        for fact in [
            SessionEvent::ExtensionFact {
                ns: "dsh".into(),
                turn: 0,
                agent: "extended".into(),
                fact_id: "receipt".into(),
                origin: serde_json::json!({"listener":"startup"}),
                event_type: "todo/write".into(),
                data: serde_json::json!({"todos":[]}),
            },
            SessionEvent::Injected {
                turn: 1,
                text: "clock".into(),
                origin: InjectionOrigin::Extension {
                    namespace: "dsh".into(),
                    id: "clock-msg".into(),
                    source: serde_json::json!({"kind":"time-context"}),
                },
            },
        ] {
            check_extension_floor(fact, version, reader);
        }
    }

    fn check_extension_floor(fact: SessionEvent, version: u32, reader: Option<&std::path::Path>) {
        let (dir, manager) = store();
        let create = |id| {
            let lease = manager.acquire_lease(id).unwrap();
            let mut header = SessionHeader::new(id);
            header.version = version;
            manager
                .create_event_session(&lease, &header, &meta(id))
                .unwrap();
            lease
        };
        let plain = create("plain");
        manager.append_events(&plain, &a_turn()).unwrap();
        let extended = create("extended");
        let stale = manager.read_meta("extended").unwrap();
        manager
            .append_events(&extended, &[logged(1, 0, fact.clone())])
            .unwrap();
        manager.write_meta(&stale).unwrap();
        for lease in [&plain, &extended] {
            let snapshot = manager.project_snapshot(lease.id()).unwrap();
            manager
                .commit_native_runtime_mutation(lease, &snapshot, |_, _, _| Ok(()))
                .unwrap();
        }
        assert_eq!(manager.read_meta("plain").unwrap().format_version, version);
        assert_eq!(manager.read_meta("extended").unwrap().format_version, 17);
        assert_eq!(manager.load_events("extended").unwrap()[0].event, fact);
        let (_, branch) = manager
            .branch_native_session(&extended, "extension-copy", 20)
            .unwrap();
        assert_eq!(manager.read_meta(branch.id()).unwrap().format_version, 17);
        assert_eq!(manager.load_events(branch.id()).unwrap()[0].event, fact);
        drop((plain, extended));
        if let Some(reader) = reader {
            let status = std::process::Command::new(reader)
                .arg(dir.path().join(BUCKET))
                .arg(version.to_string())
                .status()
                .unwrap();
            assert!(status.success());
            let lease = manager.acquire_lease("extended").unwrap();
            manager.open_for_resume(&lease).unwrap();
            assert_eq!(manager.load_events("extended").unwrap()[0].event, fact);
        }
    }

    /// A journal an earlier build of this line kept under `sessions/harness/`
    /// is never read (`docs/adr/0024` §15): the catalog and recall come out the
    /// same with it there as without it.
    #[test]
    fn an_old_harness_journal_is_not_read() {
        let (dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        let listed = |dir: &std::path::Path| {
            let scan = super::super::manager::scan_catalog_root(dir);
            (scan.entries, scan.diagnostics)
        };
        let recalled = || {
            crate::session::RecallTool::new(manager.root())
                .search_dir(manager.root(), "hello", None, None, 8)
                .unwrap()
        };
        let (before_list, before_recall) = (listed(dir.path()), recalled());

        let journals = dir.path().join(SessionManager::JOURNAL_DIR).join(BUCKET);
        fs::create_dir_all(&journals).unwrap();
        fs::write(
            journals.join("1700000000000-9.jsonl"),
            "{\"header\":{\"version\":1,\"id\":\"1700000000000-9\",\"created_at\":1,\"inherited\":0}}\n\
             {\"seq\":1,\"event\":{\"kind\":\"user_message\",\"turn\":1,\"text\":\"hello from a journal\"}}\n",
        )
        .unwrap();

        assert_eq!(listed(dir.path()), before_list);
        assert_eq!(recalled(), before_recall);
    }

    /// A fact too long for one line is refused before anything is written: a
    /// log never holds half a record.
    #[test]
    fn an_oversized_fact_is_refused_and_nothing_is_written() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        let before = fs::read(manager.events_path("s1").unwrap()).unwrap();
        let huge = logged(
            1,
            0,
            SessionEvent::UserMessage {
                turn: 1,
                text: "x".repeat(MAX_JSONL_LINE_BYTES),
                images: vec![],
            },
        );
        assert!(matches!(
            manager.append_events(&lease, &[a_turn()[0].clone(), huge]),
            Err(SessionStoreError::TooLarge {
                kind: "session event",
                ..
            })
        ));
        assert_eq!(
            fs::read(manager.events_path("s1").unwrap()).unwrap(),
            before
        );
    }

    /// Only the holder of the session's own lease appends, and only to an event
    /// session.
    #[test]
    fn appending_needs_the_sessions_own_lease() {
        let (_dir, manager) = store();
        let _lease = created(&manager, "s1");
        let other = created(&manager, "s2");
        let foreign = SessionManager::with_root(manager.root().join("elsewhere"));
        let stray = foreign.acquire_lease("s1").unwrap();
        assert!(matches!(
            manager.append_events(&stray, &a_turn()),
            Err(SessionStoreError::LeaseMismatch { .. })
        ));
        let snapshot_session = manager.acquire_lease("s3").unwrap();
        assert!(matches!(
            manager.append_events(&snapshot_session, &a_turn()),
            Err(SessionStoreError::NotFound { .. })
        ));
        manager.append_events(&other, &a_turn()).unwrap();
        assert!(manager.load_events("s1").unwrap().is_empty());
    }

    /// A log written by a newer build is refused, not misread.
    #[test]
    fn a_log_from_a_newer_format_is_refused() {
        let (_dir, manager) = store();
        let lease = manager.acquire_lease("s1").unwrap();
        let mut header = SessionHeader::new("s1");
        header.version = SESSION_FORMAT_VERSION + 1;
        manager
            .create_event_session(&lease, &header, &meta("s1"))
            .unwrap();
        assert!(matches!(
            manager.load_events("s1"),
            Err(SessionStoreError::FutureSchema { .. })
        ));
    }

    /// A later build appends kinds of fact to a file an earlier one created:
    /// a kind this build does not know is a newer file, refused as one.
    #[test]
    fn a_fact_of_a_kind_this_build_does_not_know_is_refused_as_newer() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        let mut log = fs::OpenOptions::new()
            .append(true)
            .open(manager.events_path("s1").unwrap())
            .unwrap();
        writeln!(
            log,
            "{}",
            serde_json::json!({ "seq": 9, "at": 0, "event": { "kind": "from_the_future", "turn": 1 } })
        )
        .unwrap();
        assert!(matches!(
            manager.load_events("s1"),
            Err(SessionStoreError::FutureSchema { .. })
        ));
        assert!(matches!(
            manager.read_history_text("s1"),
            Err(SessionStoreError::FutureSchema { .. })
        ));
    }

    #[test]
    fn deleting_an_event_session_removes_its_files() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        manager.write_todo_sidecar("s1", &[], 2, None).unwrap();
        manager.delete(&lease).unwrap();
        let left: Vec<String> = fs::read_dir(manager.root())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.ends_with(".lease") && !name.ends_with(".lock"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(!manager.is_event_session("s1"));
    }

    fn snapshot_session(manager: &SessionManager, id: &str) -> (SessionLease, SessionSnapshot) {
        let lease = manager.acquire_lease(id).unwrap();
        let mut answer = Message::assistant("hi there", vec![]);
        answer.meta = Some(atomcode_kernel::message::MessageMeta {
            turn_id: 3,
            round: 1,
            request_id: 4,
            ..Default::default()
        });
        let mut snapshot = SessionSnapshot::new(vec![
            Message::system("You are AtomCode\n\n=== CONTEXT"),
            Message::user("hello"),
            answer,
        ]);
        snapshot.turn_counter = 3;
        manager
            .commit_native_import(
                &lease,
                Some(&snapshot),
                Some(&crate::session::PresentationFile::default()),
                &meta(id),
            )
            .unwrap();
        fs::write(
            manager.path_for(id, "jsonl").unwrap(),
            "{\"v\":1,\"ts\":2000,\"started_at\":1500,\"session_id\":\"s1\",\"turn_id\":3}\n",
        )
        .unwrap();
        (lease, snapshot)
    }

    fn names(manager: &SessionManager) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(manager.root())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.ends_with(".lease") && !name.ends_with(".lock"))
            .collect();
        names.sort();
        names
    }

    /// A session a released build stored as a snapshot is converted the first
    /// time it is opened: the same conversation, the prompt it was stored with
    /// and the times its transcript recorded, now as a log — and every file the
    /// released build reads is moved aside, not deleted, so rolling back finds
    /// nothing to continue behind the log's back.
    #[test]
    fn a_snapshot_session_is_converted_once_and_its_old_files_moved_aside() {
        let (_dir, manager) = store();
        let (lease, snapshot) = snapshot_session(&manager, "s1");

        assert!(manager.open_as_events(&lease).unwrap(), "converted");
        assert!(manager.is_event_session("s1"));
        let events = manager.load_events("s1").unwrap();
        assert!(same_conversation(
            &derive_messages_with_meta(&events),
            &snapshot.messages
        ));
        assert!(events.iter().all(|e| e.at >= 1500), "{events:?}");
        let header = manager.read_event_header("s1").unwrap();
        assert_eq!(header.version, 15);
        assert_eq!(manager.read_meta("s1").unwrap().format_version, 15);
        assert_eq!(
            header.context.as_deref(),
            Some("You are AtomCode\n\n=== CONTEXT")
        );

        let after = names(&manager);
        for name in &after {
            for older in [".snapshot", ".meta", ".jsonl", ".json"] {
                assert!(!name.ends_with(older), "`{name}` left behind: {after:?}");
            }
        }
        for moved in [
            "s1.snapshot.migrated",
            "s1.meta.migrated",
            "s1.jsonl.migrated",
        ] {
            assert!(
                after.iter().any(|n| n == moved),
                "{moved} missing: {after:?}"
            );
        }

        assert!(!manager.open_as_events(&lease).unwrap(), "only once");
        fs::remove_file(manager.path_for("s1", "snapshot.migrated").unwrap()).unwrap();
        assert_eq!(manager.load_events("s1").unwrap(), events);

        // Deleting the session deletes those too: they hold the conversation.
        fs::write(manager.path_for("s1", "images.json").unwrap(), "{}").unwrap();
        manager.delete(&lease).unwrap();
        let left: Vec<_> = names(&manager)
            .into_iter()
            .filter(|name| name.starts_with("s1."))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// The times of a turn are filed under its number. A message sent into a turn
    /// moves none of them to another.
    #[test]
    fn turns_after_an_interjection_keep_their_own_times_when_converted() {
        let (_dir, manager) = store();
        let lease = manager.acquire_lease("s1").unwrap();
        let snapshot = stored(&[
            Ok("one"),
            Err((1, 1)),
            Ok("into one"),
            Err((1, 2)),
            Ok("two"),
            Err((2, 1)),
            Ok("three"),
            Err((3, 1)),
        ]);
        let presentation = crate::session::PresentationFile::default();
        manager
            .commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta("s1"))
            .unwrap();
        let times: String = (1..=3)
            .map(|turn| {
                format!(
                    "{{\"v\":1,\"ts\":{turn}900,\"started_at\":{turn}000,\"session_id\":\"s1\",\"turn_id\":{turn}}}\n"
                )
            })
            .collect();
        fs::write(manager.path_for("s1", "jsonl").unwrap(), times).unwrap();

        assert!(manager.open_as_events(&lease).unwrap(), "converted");
        let events = manager.load_events("s1").unwrap();
        let sent: Vec<_> = events
            .iter()
            .filter_map(|logged| match &logged.event {
                SessionEvent::UserMessage { turn, text, .. } => {
                    Some((*turn, text.as_str(), logged.at))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            sent,
            [
                (1, "one", 1000),
                // When it was sent was not kept.
                (1, "into one", 1000),
                (2, "two", 2000),
                (3, "three", 3000),
            ]
        );
        let took: Vec<_> = turn_timestamps(&events)
            .into_iter()
            .map(|(turn, time)| (turn, time.started_at, time.completed_at))
            .collect();
        assert_eq!(
            took,
            [
                (1, Some(1000), Some(1900)),
                (2, Some(2000), Some(2900)),
                (3, Some(3000), Some(3900)),
            ]
        );
    }

    /// Only the last turn of a converted session was ended, and what reads a log
    /// turn by turn, as recall and the worklog do, knew no other.
    #[test]
    fn every_turn_of_a_converted_session_is_on_record() {
        let (_dir, manager) = store();
        let lease = manager.acquire_lease("s1").unwrap();
        let mut snapshot = stored(&[
            Ok("one"),
            Err((1, 1)),
            Ok("two"),
            Err((2, 1)),
            Ok("into two"),
            Err((2, 2)),
            Ok("never answered"),
            Ok("four"),
            Err((4, 1)),
        ]);
        // Left for the agent between the first turn and the second.
        snapshot
            .messages
            .insert(3, Message::synthetic_user("switched modes"));
        let presentation = crate::session::PresentationFile::default();
        manager
            .commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta("s1"))
            .unwrap();
        assert!(manager.open_as_events(&lease).unwrap(), "converted");
        let events = manager.load_events("s1").unwrap();
        assert!(same_conversation(
            &derive_messages_with_meta(&events),
            &snapshot.messages
        ));
        assert!(events
            .iter()
            .map(|logged| logged.seq)
            .eq(1..=events.len() as u64));
        let bounds: Vec<_> = events
            .iter()
            .filter_map(|logged| match &logged.event {
                SessionEvent::TurnStart { turn } => Some(("start", *turn)),
                SessionEvent::TurnEnd { turn, .. } => Some(("end", *turn)),
                SessionEvent::Injected { turn, .. } => Some(("note", *turn)),
                _ => None,
            })
            .collect();
        assert_eq!(
            bounds,
            [
                ("start", 1),
                ("end", 1),
                ("note", 1),
                ("start", 2),
                ("end", 2),
                ("start", 3),
                ("end", 3),
                ("start", 4),
                ("end", 4),
            ]
        );

        let recorded = [
            (1, "one", "turn 1 round 1"),
            (2, "two", "turn 2 round 1turn 2 round 2"),
            (4, "four", "turn 4 round 1"),
        ];
        let records = turn_records("s1", &events);
        let of = |record: &TurnRecord| {
            let tools: Vec<_> = record.tools.iter().map(|t| t.result.clone()).collect();
            assert!(!tools.is_empty() && tools.iter().all(|result| result == "read it"));
            (
                record.turn_id,
                record.user.clone(),
                record.assistant.clone(),
            )
        };
        let recorded = recorded.map(|(turn, user, said)| (turn, user.into(), said.into()));
        assert_eq!(records.iter().map(of).collect::<Vec<_>>(), recorded);
        let mut visited = Vec::new();
        manager
            .for_each_turn_record("s1", |record| visited.push(of(&record)))
            .unwrap();
        assert_eq!(visited, recorded);
        let history = manager.read_history_text("s1").unwrap();
        assert_eq!(history.turns.len(), 3);

        // Every prompt can be gone back to, and one that opened its turn by one
        // fact, the note left ahead of it included.
        for (at, message) in snapshot.messages.iter().enumerate() {
            if message.role != Role::User || message.synthetic {
                continue;
            }
            let ahead = usize::from(snapshot.messages[..at].last().is_some_and(|m| m.synthetic));
            let target = &snapshot.messages[..at - ahead];
            let change = events_to_undo(&events, target, &[]);
            let in_a_turn = message.text == "into two";
            assert_eq!(change.len() == 1, !in_a_turn, "{:?}", message.text);
            let mut after = events.clone();
            for event in change {
                let seq = next_seq(&after);
                after.push(logged(seq, 0, event));
            }
            assert!(
                same_conversation(&derive_messages_with_meta(&after), target),
                "back to {:?}",
                message.text
            );
        }
    }

    fn titles(manager: &SessionManager, id: &str) -> Vec<(String, bool)> {
        manager
            .load_events(id)
            .unwrap()
            .into_iter()
            .filter_map(|logged| match logged.event {
                SessionEvent::Titled {
                    title, user_set, ..
                } => Some((title, user_set)),
                _ => None,
            })
            .collect()
    }

    /// The reported case: a session renamed in a build that stored snapshots
    /// kept its name in the meta only, and converting it dropped the name —
    /// the screen that reads names from the log showed none until it was
    /// renamed again. The name, and whose it was, now come across.
    #[test]
    fn a_converted_session_keeps_the_name_it_was_given() {
        let (_dir, manager) = store();
        let (lease, _) = snapshot_session(&manager, "s1");
        manager.rename("s1", "验证缺陷5155修复效果").unwrap();

        manager.open_for_resume(&lease).unwrap();
        assert_eq!(
            titles(&manager, "s1"),
            vec![("验证缺陷5155修复效果".to_string(), true)]
        );
        // Opened again, nothing more is added.
        manager.open_for_resume(&lease).unwrap();
        assert_eq!(titles(&manager, "s1").len(), 1);
    }

    /// A placeholder is not a name, and a name nobody chose is carried as not
    /// chosen.
    #[test]
    fn a_placeholder_is_not_carried_and_an_automatic_name_is_not_chosen() {
        let (_dir, manager) = store();
        let (lease, _) = snapshot_session(&manager, "s1");
        assert!(manager.open_as_events(&lease).unwrap());
        assert!(titles(&manager, "s1").is_empty(), "`session-s1` is no name");

        let (_dir, manager) = store();
        let (lease, _) = snapshot_session(&manager, "s2");
        manager
            .update_meta("s2", |meta| meta.name = "帮我读取下配置".into())
            .unwrap();
        assert!(manager.open_as_events(&lease).unwrap());
        assert_eq!(
            titles(&manager, "s2"),
            vec![("帮我读取下配置".to_string(), false)]
        );
    }

    /// An event session renamed where only the index is written (the classic
    /// screen's `/rename`): the next open records the name in the log, once.
    #[test]
    fn a_name_only_the_index_knows_is_recorded_in_the_log_on_open() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    100,
                    0,
                    SessionEvent::Titled {
                        turn: 1,
                        title: "hello".into(),
                        user_set: false,
                    },
                )],
            )
            .unwrap();
        manager.rename("s1", "我的会话").unwrap();

        manager.open_for_resume(&lease).unwrap();
        let named = titles(&manager, "s1");
        assert_eq!(
            named.last(),
            Some(&("我的会话".to_string(), true)),
            "{named:?}"
        );
        let seqs: Vec<u64> = manager
            .load_events("s1")
            .unwrap()
            .iter()
            .map(|e| e.seq)
            .collect();
        assert!(
            seqs.windows(2).all(|w| w[0] < w[1]),
            "appended in order: {seqs:?}"
        );

        manager.open_as_events(&lease).unwrap();
        assert_eq!(titles(&manager, "s1").len(), named.len(), "only once");

        // A session nobody renamed is left as it is.
        let (_dir, manager) = store();
        let lease = created(&manager, "s2");
        manager.append_events(&lease, &a_turn()).unwrap();
        manager.open_for_resume(&lease).unwrap();
        assert!(titles(&manager, "s2").is_empty());
    }

    /// The reported regression: a session the classic screen named "A" is renamed
    /// "B" on the screen that writes names to the log. Reopening it must keep
    /// "B" — an index still saying "A" would be read as the person's latest
    /// choice and put back. And a later rename on the classic screen still wins.
    #[test]
    fn a_rename_in_the_log_is_not_undone_by_the_next_open() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        manager.rename("s1", "A").unwrap();
        manager.open_for_resume(&lease).unwrap();
        assert_eq!(
            titles(&manager, "s1").last(),
            Some(&("A".to_string(), true))
        );

        // Renamed through the log, the way `/rename` does on the new screen.
        let next = manager.load_events("s1").unwrap().last().unwrap().seq + 1;
        manager
            .append_events(
                &lease,
                &[logged(
                    next,
                    0,
                    SessionEvent::Titled {
                        turn: 1,
                        title: "B".into(),
                        user_set: true,
                    },
                )],
            )
            .unwrap();
        assert_eq!(
            manager.read_meta("s1").unwrap().name,
            "B",
            "the index follows"
        );

        manager.open_for_resume(&lease).unwrap();
        assert_eq!(
            titles(&manager, "s1").last(),
            Some(&("B".to_string(), true)),
            "reopening kept the newer name"
        );

        // The classic screen renames it again: the index's name is the newest
        // choice now, and the next open records it.
        manager.rename("s1", "C").unwrap();
        manager.open_for_resume(&lease).unwrap();
        assert_eq!(
            titles(&manager, "s1").last(),
            Some(&("C".to_string(), true))
        );
    }

    /// A generated name that came back after its runtime had ended is in the
    /// catalog at once, and in the log from the next open on — as a generated
    /// name, so a later `/rename` still reads as the person's.
    #[test]
    fn a_name_that_came_late_reaches_the_log_on_the_next_open() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        assert!(manager.name_late("s1", " 修复登录 ").unwrap());
        let meta = manager.read_meta("s1").unwrap();
        assert_eq!(meta.name, "修复登录");
        assert!(meta.ai_named && !meta.user_renamed && meta.name_unlogged);
        assert!(titles(&manager, "s1").is_empty(), "the log was not touched");

        manager.open_for_resume(&lease).unwrap();
        assert_eq!(
            titles(&manager, "s1"),
            vec![("修复登录".to_string(), false)]
        );
        assert!(!manager.read_meta("s1").unwrap().name_unlogged);
        manager.open_for_resume(&lease).unwrap();
        assert_eq!(titles(&manager, "s1").len(), 1, "only once");

        // Generated once: a second answer to the same question changes nothing.
        assert!(!manager.name_late("s1", "另一个名字").unwrap());
        assert_eq!(manager.read_meta("s1").unwrap().name, "修复登录");
    }

    #[test]
    fn a_late_name_never_replaces_the_persons_or_brings_a_session_back() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        manager.rename("s1", "我的会话").unwrap();
        assert!(!manager.name_late("s1", "修复登录").unwrap());
        assert_eq!(manager.read_meta("s1").unwrap().name, "我的会话");

        // Named by the person after the late name, before the next open.
        let other = created(&manager, "s2");
        manager.append_events(&other, &a_turn()).unwrap();
        assert!(manager.name_late("s2", "修复登录").unwrap());
        manager.rename("s2", "登录").unwrap();
        manager.open_for_resume(&other).unwrap();
        assert_eq!(titles(&manager, "s2"), vec![("登录".to_string(), true)]);

        manager.delete(&lease).unwrap();
        assert!(manager.name_late("s1", "修复登录").is_err());
        assert!(
            manager.read_meta("s1").is_err(),
            "a deleted session stays deleted"
        );
    }

    /// A fork's name is the ones it committed itself: a user-set name among
    /// the parent's inherited facts does not count as the fork's.
    #[test]
    fn a_forks_own_facts_are_what_its_name_is_read_from() {
        let named = |title: &str| SessionEvent::Titled {
            turn: 1,
            title: title.into(),
            user_set: true,
        };
        let mut meta = meta("f1");
        meta.name = "我的会话".into();
        meta.user_renamed = true;
        let inherited = vec![logged(1, 0, named("我的会话"))];
        assert!(missing_name(&meta, &inherited, 0).is_none());
        assert!(missing_name(&meta, &inherited, 1).is_some());
    }

    /// Making a log's conversation some other one appends facts and rewrites
    /// nothing: back to before a turn is one `Rewound`; a summary in front of
    /// the later turns is one `Compacted`; a conversation the log never held is
    /// everything taken back and that conversation committed.
    #[test]
    fn a_conversation_change_is_appended_as_facts() {
        let mut log = a_turn();
        log.extend(a_turn().into_iter().map(|mut logged| {
            logged.seq += 10;
            shift_turn(&mut logged.event, 1);
            logged
        }));
        let first_turn = derive_messages_with_meta(&log[..5]);

        let undo = events_to_become(&log, &first_turn);
        assert_eq!(
            undo,
            vec![SessionEvent::Rewound {
                turn: 2,
                to: 11,
                scope: RewindScope::Conversation
            }]
        );

        let mut summary = Message::system("the first turn, summarised");
        summary.synthetic = true;
        let mut compacted = vec![summary];
        compacted.extend(derive_messages_with_meta(&log[5..]));
        assert_eq!(
            events_to_become(&log, &compacted),
            vec![SessionEvent::Compacted {
                turn: 2,
                through: 10,
                summary: "the first turn, summarised".into(),
                from: 0,
            }]
        );

        let elsewhere = vec![
            Message::user("restored"),
            Message::assistant("noted", vec![]),
        ];
        let change = events_to_become(&log, &elsewhere);
        let mut after = log.clone();
        after.extend(
            change
                .into_iter()
                .enumerate()
                .map(|(i, event)| LoggedEvent {
                    seq: 100 + i as u64,
                    at: 0,
                    event,
                }),
        );
        assert!(same_conversation(
            &derive_messages_with_meta(&after),
            &elsewhere
        ));
        assert!(events_to_become(&after, &elsewhere).is_empty());
    }

    /// A conversation committed again says who put each thing there, as it did
    /// the first time, and the model reads the same words, once framed. Of some
    /// that read alike, an undo says which it took back; without that, nobody
    /// is named.
    #[test]
    fn a_reseed_keeps_who_said_what() {
        let peer = InjectionOrigin::Peer {
            from: "scout".into(),
            source_turn: None,
            outside: false,
        };
        let skill = InjectionOrigin::Skill { name: "x".into() };
        let extension = InjectionOrigin::Extension {
            namespace: "dsh".into(),
            id: "x".into(),
            source: Default::default(),
        };
        let said = |text: &str, origin: &InjectionOrigin| SessionEvent::Injected {
            turn: 1,
            text: text.into(),
            origin: origin.clone(),
        };
        let prompt = |turn, text: &str| SessionEvent::UserMessage {
            turn,
            text: text.into(),
            images: vec![],
        };
        let log: Vec<LoggedEvent> = (1..)
            .zip([
                SessionEvent::TurnStart { turn: 1 },
                said("body", &skill),
                prompt(1, "first"),
                said("report", &peer),
                SessionEvent::TurnStart { turn: 2 },
                said("same", &InjectionOrigin::Reminder),
                said("same", &extension),
                said("same", &skill),
                prompt(2, "second"),
            ])
            .map(|(seq, event)| logged(seq, 0, event))
            .collect();
        let mut target = derive_messages_with_meta(&log);
        // Before the second prompt, with one of the three that read alike left.
        target.truncate(4);

        let origins = |target: &[Message], taken_back: &[SeqNo]| -> Vec<InjectionOrigin> {
            let change = events_to_undo(&log, target, taken_back);
            assert!(change.len() > 1, "said as one fact: {change:?}");
            let mut after = log.clone();
            after.extend(
                (100..)
                    .zip(change)
                    .map(|(seq, event)| logged(seq, 0, event)),
            );
            assert!(same_conversation(
                &derive_messages_with_meta(&after),
                target
            ));
            after[log.len()..]
                .iter()
                .filter_map(|logged| match &logged.event {
                    SessionEvent::Injected { origin, .. } => Some(origin.clone()),
                    _ => None,
                })
                .collect()
        };
        for (taken_back, last) in [
            (&[7, 8][..], InjectionOrigin::Reminder),
            (&[6, 8][..], extension.clone()),
            (&[6, 7][..], skill.clone()),
            (&[][..], InjectionOrigin::Continuation),
        ] {
            // What stands is not said again; with another first prompt, all is.
            assert_eq!(origins(&target, taken_back), [last.clone()]);
            let mut other = target.clone();
            other[1].text = "another first".into();
            let all = [skill.clone(), peer.clone(), last];
            assert_eq!(origins(&other, taken_back), all);
        }
    }

    /// A turn over a repository that tracks its build output leaves its totals
    /// in the log, not megabytes of paths; one of ordinary size keeps its list.
    #[test]
    fn a_turn_with_too_many_files_leaves_only_its_totals_in_the_log() {
        let list = |count: usize| {
            (0..count)
                .map(|i| crate::session::FileChangeSummary {
                    path: format!("target/debug/incremental/测试/{i:06}-sample.o"),
                    additions: u64::from(i % 2 == 0),
                    deletions: 0,
                    binary: i % 2 != 0,
                })
                .collect::<Vec<_>>()
        };
        let read = |files: Vec<_>| {
            let event = TurnFiles::Measured { files }.into_event("s", 1);
            let bytes = serde_json::to_vec(&event).unwrap();
            assert!(bytes.len() < MAX_TURN_FILES_BYTES + 1024);
            TurnFiles::from_event(&serde_json::from_slice(&bytes).unwrap()).unwrap()
        };

        let files = list(1000);
        assert_eq!(read(files.clone()), TurnFiles::Measured { files });
        let totals = crate::session::rewind::RewindTotals {
            count: 75000,
            additions: 37500,
            deletions: 0,
            binary: 37500,
        };
        assert_eq!(read(list(75000)), TurnFiles::Summarized(totals));

        // A long list an earlier build already wrote is still read in full.
        let long = TurnFiles::Measured { files: list(5000) };
        let mut event = TurnFiles::Unavailable.into_event("s", 1);
        if let SessionEvent::ExtensionFact { data, .. } = &mut event {
            *data = serde_json::json!(long);
        }
        assert_eq!(TurnFiles::from_event(&event), Some(long));
    }

    /// A turn committed again is over. After a compaction that kept the first
    /// prompt and folded its reply away, an undo of the last turn leaves that
    /// prompt at the end: opened again, it is not one that is still waiting,
    /// and what is written back is not a turn that was cut off.
    #[test]
    fn a_prompt_left_by_an_undo_is_not_sent_again() {
        for answered in [false, true] {
            let (_dir, manager) = store();
            let lease = created(&manager, "s1");
            let said = |turn, text: &str| SessionEvent::UserMessage {
                turn,
                text: text.into(),
                images: vec![],
            };
            let reply = |turn| SessionEvent::AssistantMessage {
                turn,
                round: 1,
                text: "ok".into(),
                reasoning: String::new(),
                tool_calls: vec![],
                reasoning_blocks: vec![],
                meta: None,
            };
            let end = |turn| SessionEvent::TurnEnd {
                turn,
                stop: atomcode_kernel::event::StopReason::Stopped,
                error: None,
            };
            let log: Vec<LoggedEvent> = [
                SessionEvent::TurnStart { turn: 1 },
                said(1, "first"),
                reply(1),
                end(1),
                SessionEvent::TurnStart { turn: 2 },
                said(2, "second"),
                SessionEvent::Compacted {
                    turn: 2,
                    through: 5,
                    summary: "SUMMARY".into(),
                    from: 2,
                },
                reply(2),
                end(2),
            ]
            .into_iter()
            .zip(1..)
            .map(|(event, seq)| logged(seq, 0, event))
            .collect();
            manager.append_events(&lease, &log).unwrap();
            let mut target = derive_messages_with_meta(&log);
            target.truncate(2);
            assert_eq!(target[1].text, "first");
            if answered {
                target.push(Message::assistant("another", vec![]));
            }

            let plan = manager
                .plan_conversation_change("s1", &target, &[], 2)
                .unwrap();
            assert!(plan.change.len() > 1, "said as one fact: {:?}", plan.change);
            manager.append_events(&lease, &plan.change).unwrap();
            let after = manager.load_events("s1").unwrap();
            let texts = |messages: &[Message]| -> Vec<String> {
                messages.iter().map(|m| m.text.clone()).collect()
            };
            assert_eq!(texts(&derive_messages_with_meta(&after)), texts(&target));
            assert_eq!(unterminated_turn(&after), None);

            let (_, pending) = manager.open_for_resume(&lease).unwrap();
            assert_eq!(pending, None);
            assert_eq!(manager.recover_interrupted_turn(&lease).unwrap(), None);
            assert_eq!(manager.load_events("s1").unwrap().len(), after.len());
        }
    }

    /// The writer that appended a change can take it back while nobody has read
    /// it, and only under the lease.
    #[test]
    fn an_append_can_be_taken_back_to_its_mark() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        let before = manager.load_events("s1").unwrap();
        let mark = manager.append_conversation_change(&lease, &[], 99).unwrap();
        assert_ne!(manager.load_events("s1").unwrap(), before);
        manager.truncate_events(&lease, mark).unwrap();
        assert_eq!(manager.load_events("s1").unwrap(), before);
    }

    /// Copies nobody said anything in go when the next one is made; the log each has
    /// holds its parent's turns, and that is no use of it.
    #[test]
    fn an_unused_copy_goes_when_the_next_one_is_made() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        for (id, at) in [("unused", 2_000), ("used", 2_100)] {
            let (_, copy) = manager.fork_native_session("s1", id, at).unwrap();
            if id == "used" {
                let next = next_seq(&manager.load_events(id).unwrap());
                let turn = SessionEvent::TurnStart { turn: 9 };
                manager
                    .append_events(&copy, &[logged(next, 3_000, turn)])
                    .unwrap();
            }
        }
        let _next = manager.fork_native_session("s1", "next", 4_000).unwrap();
        let kept = ["s1", "unused", "used", "next"].map(|id| manager.is_event_session(id));
        assert_eq!(kept, [true, false, true, true]);
    }

    /// A fork has its parent's turns, which ran once: the day's worklog tells them once.
    #[test]
    fn a_turn_a_fork_copied_is_in_the_worklog_once() {
        use super::super::worklog::collect_day_turns;
        let (dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        manager
            .update_meta("s1", |meta| meta.message_count = 2)
            .unwrap();
        let before = collect_day_turns(dir.path(), 0, i64::MAX);
        assert_eq!(before.len(), 1, "{before:?}");
        let _fork = manager.fork_native_session("s1", "s2", 2_000).unwrap();
        assert_eq!(collect_day_turns(dir.path(), 0, i64::MAX), before);
    }

    /// The copy a refused switch was to open is taken back, unless it is open after all.
    #[test]
    fn a_copy_is_taken_back_only_when_nobody_has_it() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        let (_, copy) = manager.fork_native_session("s1", "s2", 2_000).unwrap();
        let open = copy.clone();
        assert!(!SessionManager::discard_copy(&copy).unwrap());
        assert!(manager.is_event_session("s2"));
        drop(open);
        assert!(SessionManager::discard_copy(&copy).unwrap());
        assert!(!manager.is_event_session("s2") && manager.is_event_session("s1"));
    }

    /// The log has the prompt from the start: there is no second copy of the
    /// conversation to write for each turn and each answer.
    #[test]
    fn an_event_session_keeps_no_inflight_snapshot() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        let snapshot = manager.load_native_session("s1").unwrap().snapshot;
        manager
            .save_inflight_snapshot_with_lease(&lease, &snapshot, true)
            .unwrap();
        manager.mark_inflight_not_replayable("s1").unwrap();
        assert!(!manager.has_inflight_snapshot("s1"));
    }

    /// A snapshot took a picture of any size; the log it becomes has one line for it.
    #[test]
    fn a_picture_too_large_for_a_line_does_not_keep_a_session_from_opening() {
        let (_dir, manager) = store();
        let lease = manager.acquire_lease("s1").unwrap();
        let mut meta = SessionMeta::new("s1", "/project", 10);
        meta.owner = StorageOwner::Native;
        meta.message_count = 2;
        let picture = atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: "A".repeat(MAX_JSONL_LINE_BYTES + 4),
        };
        let snapshot = SessionSnapshot::new(vec![
            Message::user_with_images("look at this", vec![picture]),
            Message::assistant("a cat", Vec::new()),
        ]);
        manager
            .commit_native_import(&lease, Some(&snapshot), Some(&Default::default()), &meta)
            .unwrap();
        let (loaded, _) = manager.open_for_resume(&lease).unwrap();
        let messages = &loaded.snapshot.messages;
        assert!(messages[0].text.starts_with("look at this"));
        assert!(messages[0].text.contains("1 image(s) too large to keep"));
        assert!(messages[0].images.is_empty());
        assert_eq!(messages[1].text, "a cat");
    }

    /// A fork starts from every fact of the source, under its own identity, with
    /// the source as its parent and all of them counted as inherited.
    #[test]
    fn forking_an_event_session_copies_its_log() {
        use crate::session::presentation::{
            DisplayAnchor, PresentationEntry, PresentationFile, PresentationRole,
        };
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        let presentation = PresentationFile {
            entries: vec![PresentationEntry {
                anchor: DisplayAnchor::AtStart,
                role: PresentationRole::Assistant,
                text: "local command output".into(),
            }],
            ..Default::default()
        };
        manager.write_presentation("s1", &presentation).unwrap();

        let (forked, _fork_lease) = manager.fork_native_session("s1", "s2", 2_000).unwrap();
        assert_eq!(forked.meta.id, "s2");
        assert_eq!(forked.presentation, presentation);
        assert_eq!(manager.read_presentation("s1").unwrap(), presentation);
        assert_eq!(
            forked.meta.fork_info.as_ref().map(|f| f.parent_id.as_str()),
            Some("s1")
        );
        assert!(manager.is_event_session("s2"));
        assert_eq!(
            manager.load_events("s2").unwrap(),
            manager.load_events("s1").unwrap()
        );
        let header = manager.read_event_header("s2").unwrap();
        assert_eq!(header.parent.as_deref(), Some("s1"));
        assert_eq!(header.inherited, 4);
    }

    #[test]
    fn a_failed_event_fork_does_not_publish_a_partial_copy() {
        let (_dir, manager) = store();
        let _source = created(&manager, "s1");
        let destination = manager.acquire_lease("s2").unwrap();
        let invalid = super::super::presentation::PresentationFile {
            v: u32::MAX,
            ..Default::default()
        };
        assert!(manager
            .fork_event_session("s1", &destination, &meta("s2"), &invalid, 2_000)
            .is_err());
        assert!(!manager.index_path("s2").unwrap().exists());
        assert!(!manager.events_path("s2").unwrap().exists());
        assert!(manager.load_native_session("s1").is_ok());
    }

    fn reply_in(turn_id: u64, round: u32) -> Message {
        let call = atomcode_kernel::tool::ToolCall {
            id: "call".into(),
            name: "read".into(),
            arguments: "{}".into(),
        };
        let mut reply = Message::assistant(format!("turn {turn_id} round {round}"), vec![call]);
        reply.meta = Some(atomcode_kernel::message::MessageMeta {
            turn_id,
            round,
            ..Default::default()
        });
        reply
    }

    /// A stored conversation: a prompt by its words, a reply by its turn and round.
    fn stored(said: &[Result<&str, (u64, u32)>]) -> SessionSnapshot {
        let mut messages = Vec::new();
        for one in said {
            match one {
                Ok(prompt) => messages.push(Message::user(*prompt)),
                Err((turn, round)) => {
                    messages.push(reply_in(*turn, *round));
                    messages.push(Message::tool_result("call", "read it", false));
                }
            }
        }
        SessionSnapshot::new(messages)
    }

    /// The turn of each prompt; one that did not open it is marked.
    fn prompts_of(events: &[LoggedEvent]) -> Vec<(u64, &str, bool)> {
        let mut started = None;
        let mut prompts = Vec::new();
        for logged in events {
            match &logged.event {
                SessionEvent::TurnStart { turn } => started = Some(*turn),
                SessionEvent::UserMessage { turn, text, .. } => {
                    prompts.push((*turn, text.as_str(), started.take() == Some(*turn)));
                }
                _ => {}
            }
        }
        prompts
    }

    /// A message sent into a running turn was made a turn of its own, and every
    /// later turn was given the number, and with it the times, of the one before.
    #[test]
    fn a_message_sent_into_a_running_turn_is_converted_into_that_turn() {
        let snapshot = stored(&[
            Ok("one"),
            Err((1, 1)),
            Ok("two"),
            Err((2, 1)),
            Err((2, 2)),
            Ok("into two"),
            Err((2, 3)),
            Ok("and"),
            Ok("again"),
            Err((2, 4)),
            Ok("three"),
            Err((3, 1)),
        ]);
        let events = events_from_snapshot(&snapshot, 1);
        assert_eq!(
            prompts_of(&events),
            [
                (1, "one", true),
                (2, "two", true),
                (2, "into two", false),
                (2, "and", false),
                (2, "again", false),
                (3, "three", true),
            ]
        );
        assert!(same_conversation(
            &derive_messages_with_meta(&events),
            &snapshot.messages
        ));
        // A result is found by its turn and round: neither may come twice.
        let mut rounds: Vec<_> = events
            .iter()
            .filter_map(|logged| match &logged.event {
                SessionEvent::AssistantMessage { turn, round, .. } => Some((*turn, *round)),
                _ => None,
            })
            .collect();
        assert_eq!(rounds, [(1, 1), (2, 1), (2, 2), (2, 3), (2, 4), (3, 1)]);
        rounds.dedup();
        assert_eq!(rounds.len(), 6);

        // Any prompt can still be gone back to, those sent into a turn included.
        for (at, message) in snapshot.messages.iter().enumerate() {
            if message.role != Role::User {
                continue;
            }
            let target = &snapshot.messages[..at];
            let mut after = events.clone();
            for event in events_to_undo(&events, target, &[]) {
                let seq = next_seq(&after);
                after.push(logged(seq, 0, event));
            }
            assert!(
                same_conversation(&derive_messages_with_meta(&after), target),
                "back to {:?}",
                message.text
            );
        }
    }

    #[test]
    fn only_a_message_that_was_sent_into_a_turn_is_converted_into_it() {
        type Said<'a> = Result<&'a str, (u64, u32)>;
        let cases: [(&str, &[Said], &[(u64, &str, bool)]); 7] = [
            (
                "sent into a turn whose start was folded into a summary",
                &[
                    Err((5, 3)),
                    Ok("a"),
                    Err((5, 4)),
                    Ok("b"),
                    Err((5, 5)),
                    Ok("c"),
                    Err((6, 1)),
                ],
                &[(5, "a", true), (5, "b", false), (6, "c", true)],
            ),
            (
                "stopped before it was answered: no number was taken for it",
                &[Ok("a"), Err((5, 1)), Ok("b"), Ok("c"), Err((6, 1))],
                &[(5, "a", true), (5, "b", false), (6, "c", true)],
            ),
            (
                "a turn of its own that failed: it took a number",
                &[Ok("a"), Err((5, 1)), Ok("b"), Ok("c"), Err((7, 1))],
                &[(5, "a", true), (6, "b", true), (7, "c", true)],
            ),
            (
                "the numbering started over: the rounds did too",
                &[Ok("a"), Err((1, 1)), Err((1, 2)), Ok("b"), Err((1, 1))],
                &[(1, "a", true), (2, "b", true)],
            ),
            (
                "the last one, never answered: nothing says whose it was",
                &[Ok("a"), Err((5, 1)), Ok("b")],
                &[(5, "a", true), (6, "b", true)],
            ),
            (
                "replies that carry no number",
                &[Ok("a"), Err((0, 1)), Ok("b"), Err((0, 2))],
                &[(1, "a", true), (2, "b", true)],
            ),
            (
                "nothing answered before it",
                &[Ok("a"), Ok("b"), Err((9, 1))],
                &[(1, "a", true), (9, "b", true)],
            ),
        ];
        for (why, said, expected) in cases {
            let events = events_from_snapshot(&stored(said), 1);
            assert_eq!(prompts_of(&events), expected, "{why}");
        }
    }

    #[test]
    fn snapshot_memory_is_replayed_as_memory_not_as_a_compaction_summary() {
        let mut memory = Message::system("=== MEMORY ===\n- prefers tabs");
        memory.synthetic = true;
        let snapshot = SessionSnapshot::new(vec![
            Message::system("You are AtomCode"),
            memory,
            Message::user("hello"),
        ]);
        let events = events_from_snapshot(&snapshot, 1);
        let origin = events.iter().find_map(|logged| match &logged.event {
            SessionEvent::Injected { text, origin, .. } if text.contains("prefers tabs") => {
                Some(origin)
            }
            _ => None,
        });
        assert_eq!(origin, Some(&InjectionOrigin::Memory));
        assert!(!events.iter().any(|logged| matches!(
            &logged.event,
            SessionEvent::Injected {
                origin: InjectionOrigin::CompactionSummary,
                ..
            }
        )));
    }

    #[test]
    fn events_to_become_keeps_memory_out_of_a_summary() {
        let events = vec![
            logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
            logged(
                2,
                0,
                SessionEvent::Injected {
                    turn: 1,
                    text: "=== MEMORY ===\n- prefers tabs".into(),
                    origin: InjectionOrigin::Memory,
                },
            ),
            logged(
                3,
                0,
                SessionEvent::UserMessage {
                    turn: 1,
                    text: "one".into(),
                    images: vec![],
                },
            ),
            logged(
                4,
                0,
                SessionEvent::AssistantMessage {
                    turn: 1,
                    round: 1,
                    text: "ok1".into(),
                    reasoning: String::new(),
                    tool_calls: vec![],
                    reasoning_blocks: vec![],
                    meta: None,
                },
            ),
            logged(5, 0, SessionEvent::TurnStart { turn: 2 }),
            logged(
                6,
                0,
                SessionEvent::UserMessage {
                    turn: 2,
                    text: "two".into(),
                    images: vec![],
                },
            ),
            logged(
                7,
                0,
                SessionEvent::AssistantMessage {
                    turn: 2,
                    round: 1,
                    text: "ok2".into(),
                    reasoning: String::new(),
                    tool_calls: vec![],
                    reasoning_blocks: vec![],
                    meta: None,
                },
            ),
        ];
        let mut memory = Message::system("=== MEMORY ===\n- prefers tabs");
        memory.synthetic = true;
        let target = vec![
            memory,
            Message::user("two"),
            Message::assistant("ok2", vec![]),
        ];
        let change = events_to_become(&events, &target);
        assert!(!change.iter().any(|event| matches!(
            event,
            SessionEvent::Compacted { summary, .. } if summary.contains("prefers tabs")
        )));
        // It stands in the log already: there once, where it was.
        let mut after = events.clone();
        after.extend((8..).zip(change).map(|(seq, event)| logged(seq, 0, event)));
        assert!(same_conversation(
            &derive_messages_with_meta(&after),
            &target
        ));
    }

    #[test]
    fn events_to_become_reseeds_a_memory_snapshot_instead_of_summarizing_it() {
        // The log holds no memory fact; the snapshot's leading synthetic system
        // message is a memory block. It must be reseeded as `Injected` memory, not
        // recorded as a `Compacted` summary that a later compaction could drop.
        let events = vec![
            logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
            logged(
                3,
                0,
                SessionEvent::UserMessage {
                    turn: 1,
                    text: "one".into(),
                    images: vec![],
                },
            ),
            logged(
                4,
                0,
                SessionEvent::AssistantMessage {
                    turn: 1,
                    round: 1,
                    text: "ok1".into(),
                    reasoning: String::new(),
                    tool_calls: vec![],
                    reasoning_blocks: vec![],
                    meta: None,
                },
            ),
            logged(5, 0, SessionEvent::TurnStart { turn: 2 }),
            logged(
                6,
                0,
                SessionEvent::UserMessage {
                    turn: 2,
                    text: "two".into(),
                    images: vec![],
                },
            ),
            logged(
                7,
                0,
                SessionEvent::AssistantMessage {
                    turn: 2,
                    round: 1,
                    text: "ok2".into(),
                    reasoning: String::new(),
                    tool_calls: vec![],
                    reasoning_blocks: vec![],
                    meta: None,
                },
            ),
        ];
        let mut memory = Message::system("=== MEMORY ===\n- prefers tabs");
        memory.synthetic = true;
        let target = vec![
            memory,
            Message::user("two"),
            Message::assistant("ok2", vec![]),
        ];
        let change = events_to_become(&events, &target);
        assert!(
            !change.iter().any(|event| matches!(
                event,
                SessionEvent::Compacted { summary, .. } if summary.contains("prefers tabs")
            )),
            "memory must not become a compaction summary: {change:?}"
        );
        assert!(
            change.iter().any(|event| matches!(
                event,
                SessionEvent::Injected {
                    origin: InjectionOrigin::Memory,
                    ..
                }
            )),
            "memory is reseeded as its own fact: {change:?}"
        );
    }

    #[test]
    fn an_unanswered_prompt_is_the_one_to_replay() {
        let accepted = vec![
            logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
            logged(
                2,
                0,
                SessionEvent::Injected {
                    turn: 1,
                    text: "=== MEMORY ===\n- prefers tabs".into(),
                    origin: InjectionOrigin::Memory,
                },
            ),
            logged(
                3,
                0,
                SessionEvent::UserMessage {
                    turn: 1,
                    text: "hello".into(),
                    images: vec![],
                },
            ),
        ];
        let (to, turn, prompt) =
            unanswered_prompt(&accepted).expect("the accepted prompt is replayable");
        assert_eq!((to, turn, prompt.text.as_str()), (1, 1, "hello"));

        for notice in [
            NoticeKind::CompactionDegraded,
            NoticeKind::ConfigSkipped,
            NoticeKind::MemberNotRestored,
        ] {
            let mut events = accepted.clone();
            events.push(logged(
                4,
                0,
                SessionEvent::Notice {
                    turn: 1,
                    notice,
                    detail: String::new(),
                    retry: None,
                },
            ));
            assert!(
                unanswered_prompt(&events).is_some(),
                "a notice about the session is not model progress"
            );
        }

        for progress in [
            SessionEvent::AssistantMessage {
                turn: 1,
                round: 1,
                text: "ok".into(),
                reasoning: String::new(),
                tool_calls: vec![],
                reasoning_blocks: vec![],
                meta: None,
            },
            SessionEvent::StepStart { turn: 1, step: 1 },
            SessionEvent::TurnEnd {
                turn: 1,
                stop: atomcode_kernel::event::StopReason::Stopped,
                error: None,
            },
            SessionEvent::Interrupted {
                turn: 1,
                undone: false,
            },
            SessionEvent::Rewound {
                turn: 1,
                to: 1,
                scope: RewindScope::Conversation,
            },
            SessionEvent::Notice {
                turn: 1,
                notice: NoticeKind::ProviderRetry,
                detail: String::new(),
                retry: None,
            },
        ] {
            let mut events = accepted.clone();
            events.push(logged(4, 0, progress));
            assert!(
                unanswered_prompt(&events).is_none(),
                "a turn that made progress must not be replayed"
            );
        }
        let mut second_prompt = accepted.clone();
        second_prompt.push(logged(
            4,
            0,
            SessionEvent::UserMessage {
                turn: 1,
                text: "again".into(),
                images: vec![],
            },
        ));
        assert!(unanswered_prompt(&second_prompt).is_none());
    }

    #[test]
    fn a_withdrawal_answers_a_turn_whatever_its_sequence_says() {
        // File order is the order the log projects in; the sequence only names
        // positions. A record written after the turn but numbered below it still
        // answers it, and one written before but numbered above it still does not
        // belong to it.
        let events = vec![
            logged(5, 0, SessionEvent::TurnStart { turn: 1 }),
            logged(
                6,
                0,
                SessionEvent::UserMessage {
                    turn: 1,
                    text: "hello".into(),
                    images: vec![],
                },
            ),
            logged(
                2,
                0,
                SessionEvent::Rewound {
                    turn: 1,
                    to: 5,
                    scope: RewindScope::Conversation,
                },
            ),
        ];
        assert!(unanswered_at(&events, 5, 1).is_none());
        assert!(unanswered_prompt(&events).is_none());
        assert_eq!(turn_started_at(&events, 5), Some(1));
        assert_eq!(turn_started_at(&events, 2), None);

        let before_the_withdrawal = &events[..2];
        assert_eq!(
            unanswered_at(before_the_withdrawal, 5, 1).map(|prompt| prompt.text),
            Some("hello".to_string())
        );
    }

    #[test]
    fn a_fork_does_not_replay_its_parents_unstarted_turn() {
        let (_dir, manager) = store();
        let id = "resume-unanswered";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        let (_forked, fork_lease) = manager.fork_native_session(id, "fork", 100).unwrap();
        manager.recover_interrupted_turn(&fork_lease).unwrap();
        let (_, pending) = manager.open_for_resume(&fork_lease).unwrap();
        assert!(
            pending.is_none(),
            "the inherited unfinished turn belongs to the parent, not the fork"
        );
        assert_eq!(
            manager
                .prepare_resume_replay(&fork_lease, &Message::user("hello"))
                .unwrap(),
            crate::session::manager::PrepareResumeReplay::Obsolete
        );
        manager
            .append_events(
                &fork_lease,
                &[
                    logged(3, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        4,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "the fork's own prompt".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager.recover_interrupted_turn(&fork_lease).unwrap();
        let (_, pending) = manager.open_for_resume(&fork_lease).unwrap();
        assert_eq!(pending.unwrap().text, "the fork's own prompt");
    }

    #[test]
    fn a_cold_resume_replays_an_unanswered_prompt() {
        let (_dir, manager) = store();
        let id = "resume-unanswered";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        manager.recover_interrupted_turn(&lease).unwrap();
        let (loaded, pending) = manager.open_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert!(
            !loaded
                .snapshot
                .messages
                .iter()
                .any(|message| message.text == "hello"),
            "the pending view excludes the prompt it will replay"
        );
        assert!(!manager
            .load_events(id)
            .unwrap()
            .iter()
            .any(|event| matches!(event.event, SessionEvent::Rewound { .. })));

        manager
            .prepare_resume_replay(&lease, &Message::user("hello"))
            .unwrap();

        let (loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert!(
            !loaded
                .snapshot
                .messages
                .iter()
                .any(|message| message.text == "hello"),
            "the unanswered turn is retracted once the replay is prepared"
        );
        let events = manager.load_events(id).unwrap();
        let (turn, to, scope) = events
            .iter()
            .find_map(|logged| match &logged.event {
                SessionEvent::Rewound { turn, to, scope } => Some((*turn, *to, *scope)),
                _ => None,
            })
            .expect("the prepared replay records a retraction");
        assert_eq!(turn, 1, "the retraction names the unanswered turn");
        assert_eq!(to, 1, "the retraction rewinds to that turn's TurnStart");
        assert!(matches!(scope, RewindScope::Conversation));
        assert!(
            !atomcode_kernel::session::derive_messages(&events)
                .iter()
                .any(|message| message.text == "hello"),
            "the retraction removes the prompt from the projection"
        );
    }

    #[test]
    fn resume_rewinds_an_unanswered_prompt_for_replay() {
        let (_dir, manager) = store();
        let id = "resume-unanswered";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        let (loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert!(
            !loaded
                .snapshot
                .messages
                .iter()
                .any(|message| message.text == "hello"),
            "the pending view excludes the prompt it will replay"
        );
        assert!(!manager
            .load_events(id)
            .unwrap()
            .iter()
            .any(|event| matches!(event.event, SessionEvent::Rewound { .. })));
        // The retraction is the view's alone: the facts handed on are the log's.
        let (_, pending, log) = manager
            .open_for_resume_with_log(&lease, &mut Vec::new())
            .unwrap();
        assert!(pending.is_some());
        assert_eq!(
            manager.still_current(id, log.unwrap()).unwrap(),
            manager.load_events(id).unwrap()
        );

        manager
            .prepare_resume_replay(&lease, &Message::user("hello"))
            .unwrap();

        let (loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert!(
            !loaded
                .snapshot
                .messages
                .iter()
                .any(|message| message.text == "hello"),
            "the unanswered turn is retracted once the replay is prepared"
        );
        let events = manager.load_events(id).unwrap();
        let (turn, to, scope) = events
            .iter()
            .find_map(|logged| match &logged.event {
                SessionEvent::Rewound { turn, to, scope } => Some((*turn, *to, *scope)),
                _ => None,
            })
            .expect("the prepared replay records a retraction");
        assert_eq!(turn, 1, "the retraction names the unanswered turn");
        assert_eq!(to, 1, "the retraction rewinds to that turn's TurnStart");
        assert!(matches!(scope, RewindScope::Conversation));
        assert!(
            !atomcode_kernel::session::derive_messages(&events)
                .iter()
                .any(|message| message.text == "hello"),
            "the retraction removes the prompt from the projection"
        );
    }

    #[test]
    fn a_blank_tail_does_not_hide_the_last_record() {
        let (_dir, manager) = store();
        let id = "resume-blank-tail";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        // A crash after a partial line, or an editor, can leave blank lines
        // after the last record. The reader skips them, so the allocator must
        // not mistake one for a record and refuse a log that reads back fine.
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(manager.events_path(id).unwrap())
            .unwrap();
        log.write_all(b"\n   \n\t\n").unwrap();
        drop(log);

        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        assert_eq!(
            manager
                .prepare_resume_replay(&lease, &Message::user("hello"))
                .unwrap(),
            PrepareResumeReplay::Prepared
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: Some(3)
            }),
            "the rewind still takes the sequence after the last record"
        );
    }

    #[test]
    fn a_prepare_allocates_the_sequence_after_a_large_tail() {
        let (_dir, manager) = store();
        let id = "resume-large-tail";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                    // Larger than the tail window the allocator scans, and a
                    // fact the replayable-turn rule tolerates.
                    logged(
                        3,
                        0,
                        SessionEvent::Injected {
                            turn: 1,
                            text: "x".repeat(10 * 1024),
                            origin: atomcode_kernel::session::InjectionOrigin::Continuation,
                        },
                    ),
                ],
            )
            .unwrap();

        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        assert_eq!(
            manager
                .prepare_resume_replay(&lease, &Message::user("hello"))
                .unwrap(),
            PrepareResumeReplay::Prepared
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: Some(4)
            }),
            "the rewind takes the sequence after the log's actual last record"
        );
    }

    #[test]
    fn an_allocation_never_reuses_a_sequence_the_log_already_holds() {
        let (_dir, manager) = store();
        let id = "resume-out-of-order-tail";
        let lease = created(&manager, id);
        manager.append_events(&lease, &a_turn()).unwrap();
        // The last record is not the file's maximum: an earlier build wrote the
        // tail out of order. Allocating after the tail alone would reuse a
        // sequence the log already holds, so the caller's read of the log is
        // the floor.
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(manager.events_path(id).unwrap())
            .unwrap();
        log.write_all(b"{\"seq\":3,\"at\":0,\"event\":{\"kind\":\"user_message\",\"turn\":1,\"text\":\"late\",\"images\":[]}}\n")
            .unwrap();
        drop(log);

        let mut allocated = None;
        manager
            .append_event_allocating(
                &lease,
                5,
                |seq| {
                    allocated = Some(seq);
                    Ok(logged(seq, 0, SessionEvent::TurnStart { turn: 2 }))
                },
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(
            allocated,
            Some(6),
            "the allocation is one past the log's maximum, not its tail"
        );
        assert_eq!(manager.load_events(id).unwrap().last().unwrap().seq, 6);
    }

    #[test]
    fn an_allocation_walks_back_a_last_record_larger_than_a_tail_window() {
        let (_dir, manager) = store();
        let id = "resume-long-tail";
        let lease = created(&manager, id);
        manager.append_events(&lease, &a_turn()).unwrap();
        // A record wider than the scan window still ends the file; the scan
        // walks back to its start instead of assuming the whole line is in view.
        manager
            .append_events(
                &lease,
                &[logged(
                    6,
                    15,
                    SessionEvent::UserMessage {
                        turn: 2,
                        text: "x".repeat(200 * 1024),
                        images: vec![],
                    },
                )],
            )
            .unwrap();
        // A crash's trailing blank line is skipped the way the reader skips it.
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(manager.events_path(id).unwrap())
            .unwrap();
        log.write_all(b"\n\n").unwrap();
        drop(log);

        let mut allocated = None;
        manager
            .append_event_allocating(
                &lease,
                5,
                |seq| {
                    allocated = Some(seq);
                    Ok(logged(seq, 16, SessionEvent::TurnStart { turn: 3 }))
                },
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(allocated, Some(7));
        assert_eq!(manager.load_events(id).unwrap().last().unwrap().seq, 7);
    }

    #[test]
    fn a_blank_tail_wider_than_the_scan_window_does_not_hide_the_last_record() {
        let (_dir, manager) = store();
        let id = "resume-wide-blank-tail";
        let lease = created(&manager, id);
        manager.append_events(&lease, &a_turn()).unwrap();
        // More blank bytes than the tail window holds: the first read sees only
        // blanks, so the allocator has to widen its read to reach the record.
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(manager.events_path(id).unwrap())
            .unwrap();
        log.write_all(&vec![b'\n'; 100 * 1024]).unwrap();
        drop(log);

        let mut allocated = None;
        manager
            .append_event_allocating(
                &lease,
                5,
                |seq| {
                    allocated = Some(seq);
                    Ok(logged(seq, 0, SessionEvent::TurnStart { turn: 2 }))
                },
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(allocated, Some(6));
        assert_eq!(manager.load_events(id).unwrap().last().unwrap().seq, 6);
    }

    #[test]
    fn a_tail_a_failed_write_left_behind_is_ignored_and_cut_off() {
        let (_dir, manager) = store();
        let id = "resume-torn-tail";
        let lease = created(&manager, id);
        manager.append_events(&lease, &a_turn()).unwrap();
        let path = manager.events_path(id).unwrap();
        let tear = || {
            let mut log = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            // The prefix a write cut short leaves behind: no newline, so not a
            // line this store completed.
            log.write_all(
                b"{\"seq\":6,\"at\":16,\"event\":{\"kind\":\"user_message\",\"turn\":3,\"text\":\"TORN-RESIDUE",
            )
            .unwrap();
        };

        tear();
        // One failed write must not strand the log: the reader ignores the
        // prefix and still hands back every completed record.
        assert_eq!(manager.load_events(id).unwrap().last().unwrap().seq, 5);

        let mut allocated = None;
        manager
            .append_event_allocating(
                &lease,
                5,
                |seq| {
                    allocated = Some(seq);
                    Ok(logged(seq, 17, SessionEvent::TurnStart { turn: 3 }))
                },
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(allocated, Some(6));
        let raw = std::fs::read(&path).unwrap();
        assert!(
            !raw.windows(12).any(|window| window == b"TORN-RESIDUE"),
            "the prefix is cut off instead of being glued to the new record"
        );
        assert_eq!(raw.last(), Some(&b'\n'));
        assert_eq!(manager.load_events(id).unwrap().last().unwrap().seq, 6);

        // The ordinary append path repairs it the same way.
        tear();
        manager
            .append_events(
                &lease,
                &[logged(7, 18, SessionEvent::TurnStart { turn: 4 })],
            )
            .unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(12).any(|window| window == b"TORN-RESIDUE"));
        assert_eq!(manager.load_events(id).unwrap().last().unwrap().seq, 7);
    }

    #[test]
    fn a_resumable_prompt_is_exactly_a_message_the_log_would_hold() {
        assert!(is_resumable_prompt(&Message::user("hello")));
        assert!(is_resumable_prompt(&Message::user_with_images(
            "hello",
            vec![]
        )));
        // Every other shape the loader can meet at the checkpoint's tail is not
        // a turn the log can hold as the person's prompt.
        assert!(!is_resumable_prompt(&Message::synthetic_user("note")));
        assert!(!is_resumable_prompt(&Message::tool_result(
            "call-1", "out", false
        )));
        assert!(!is_resumable_prompt(&Message::assistant("answer", vec![])));
        let mut tool_call_id = Message::user("hello");
        tool_call_id.tool_call_id = Some("call-1".into());
        assert!(!is_resumable_prompt(&tool_call_id));
        let mut injected = Message::user("hello");
        injected.internal_origin = Some("continuation".into());
        assert!(!is_resumable_prompt(&injected));
    }

    #[test]
    fn loading_for_resume_does_not_retract_the_prompt() {
        let (_dir, manager) = store();
        let id = "resume-preview";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        for _ in 0..2 {
            let (loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
            assert_eq!(
                pending.map(|message| message.text),
                Some("hello".to_string())
            );
            assert!(
                !loaded
                    .snapshot
                    .messages
                    .iter()
                    .any(|message| message.text == "hello"),
                "the pending view excludes the prompt it will replay"
            );
            assert_eq!(
                manager.read_resume_replay(id).unwrap(),
                Some(ResumeReplay {
                    to: 1,
                    turn: 1,
                    rewound: None
                })
            );
            assert!(!manager
                .load_events(id)
                .unwrap()
                .iter()
                .any(|event| matches!(event.event, SessionEvent::Rewound { .. })));
        }
    }

    #[test]
    fn an_unreadable_replay_marker_is_replaced_by_a_readable_one() {
        let (_dir, manager) = store();
        let id = "resume-unreadable-marker";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        // Another build's marker, or a damaged one: this build cannot read it,
        // so it cannot be left to anchor a retry.
        std::fs::write(manager.root().join(format!("{id}.replay")), b"not a replay").unwrap();

        let mut notes = Vec::new();
        let (_loaded, pending) = manager.open_for_resume_noting(&lease, &mut notes).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert!(
            notes.iter().any(|note| note.contains("could not be read")),
            "the unreadable marker is reported: {notes:?}"
        );
        // The prompt is still in the log, and the replacement names this load's
        // target, so the replay it enables retracts exactly that turn.
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: None
            })
        );
        assert_eq!(
            manager
                .prepare_resume_replay(&lease, &Message::user("hello"))
                .unwrap(),
            PrepareResumeReplay::Prepared
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: Some(3)
            })
        );
    }

    #[test]
    fn resume_does_not_replay_an_answered_turn() {
        let (_dir, manager) = store();
        let id = "resume-answered";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: "ok".into(),
                            reasoning: String::new(),
                            tool_calls: vec![],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: atomcode_kernel::event::StopReason::Stopped,
                            error: None,
                        },
                    ),
                ],
            )
            .unwrap();

        let (loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_none());
        assert!(loaded
            .snapshot
            .messages
            .iter()
            .any(|message| message.text == "hello"));
        assert!(!manager
            .load_events(id)
            .unwrap()
            .iter()
            .any(|event| matches!(event.event, SessionEvent::Rewound { .. })));
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_fork_carries_the_plans_source_references() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};

        let (_dir, manager) = store();
        let lease = created(&manager, "src");
        manager.append_events(&lease, &a_turn()).unwrap();
        manager
            .write_todo_sidecar_with_sources(
                "src",
                &[TodoSidecarItem {
                    content: "apply the fix".into(),
                    status: "in_progress".into(),
                }],
                4,
                Some(TodoCallPosition {
                    turn: 1,
                    round: 1,
                    index: 0,
                }),
                &[2],
            )
            .unwrap();

        let _ = manager.fork_native_session("src", "dst", 2_000).unwrap();

        let sidecar = manager
            .read_todo_sidecar("dst")
            .unwrap()
            .expect("the items travel");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(
            sidecar.source_seqs,
            vec![2],
            "the fork keeps the original guidance pointers, not an empty list"
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_fork_drops_a_sidecar_position_past_its_own_turns() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};

        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        manager
            .write_todo_sidecar(
                "s1",
                &[TodoSidecarItem {
                    content: "a".into(),
                    status: "in_progress".into(),
                }],
                4,
                Some(TodoCallPosition {
                    turn: 9,
                    round: 1,
                    index: 0,
                }),
            )
            .unwrap();

        let (_forked, _fork_lease) = manager.fork_native_session("s1", "s2", 2_000).unwrap();

        let sidecar = manager
            .read_todo_sidecar("s2")
            .unwrap()
            .expect("the items still travel");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].content, "a");
        assert_eq!(sidecar.through, None);
    }

    #[cfg(feature = "tools")]
    #[test]
    fn an_undo_takes_back_a_sidecar_only_increment_to_its_baseline() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "sidecar-only-increment-undone";
        let lease = created(&manager, id);
        let planned_at = TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 10, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        11,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "first".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        12,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                ],
            )
            .unwrap();
        // The plan exists only here: this is what a converted session's log
        // looks like after compaction drained the plan call.
        manager
            .write_todo_sidecar_with_sources(
                id,
                &[TodoSidecarItem {
                    content: "finish it".into(),
                    status: "pending".into(),
                }],
                3,
                Some(planned_at),
                &[2],
            )
            .unwrap();

        manager
            .append_events(
                &lease,
                &[
                    logged(4, 20, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        5,
                        21,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "done".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        6,
                        22,
                        SessionEvent::AssistantMessage {
                            turn: 2,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![ToolCall {
                                id: "u".into(),
                                name: "todowrite".into(),
                                arguments: r#"{"action":"update","id":1,"status":"completed"}"#
                                    .into(),
                            }],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        7,
                        23,
                        SessionEvent::ToolResultLogged {
                            turn: 2,
                            round: 1,
                            call_id: "u".into(),
                            content: "#1 [x] finish it".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        // The hook's write, with the previous list kept as its baseline.
        manager
            .write_todo_sidecar_with_sources(
                id,
                &[TodoSidecarItem {
                    content: "finish it".into(),
                    status: "completed".into(),
                }],
                7,
                Some(TodoCallPosition {
                    turn: 2,
                    round: 1,
                    index: 0,
                }),
                &[2],
            )
            .unwrap();

        manager
            .append_events(
                &lease,
                &[logged(
                    8,
                    30,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 4,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the sidecar keeps the only copy of the plan");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(
            sidecar.todos[0].status, "pending",
            "the undone completion is taken back, not kept as work already done"
        );
        assert_eq!(
            sidecar.through,
            Some(planned_at),
            "back to the position the baseline was recovered at"
        );
        assert_eq!(sidecar.source_seqs, vec![2], "and it keeps its sources");
        assert!(
            sidecar.baseline.is_some(),
            "the recoverable state stays reachable for a later undo"
        );
    }

    /// A turn writes the sidecar at its todo call and again when it ends, so the
    /// second write keeps the first as its baseline: the plan being undone. It
    /// used to come back from there, and the model was told it was current.
    #[cfg(feature = "tools")]
    #[test]
    fn an_undone_plan_does_not_come_back_from_its_own_baseline() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};
        use atomcode_kernel::tool::ToolCall;

        let todo = |content: &str| TodoSidecarItem {
            content: content.into(),
            status: "pending".into(),
        };
        let turn = |n: u64, arguments: &str| {
            let first = (n - 1) * 5;
            [
                SessionEvent::TurnStart { turn: n },
                SessionEvent::UserMessage {
                    turn: n,
                    text: format!("question {n}"),
                    images: vec![],
                },
                SessionEvent::AssistantMessage {
                    turn: n,
                    round: 1,
                    text: String::new(),
                    reasoning: String::new(),
                    tool_calls: vec![ToolCall {
                        id: format!("c{n}"),
                        name: "todowrite".into(),
                        arguments: arguments.into(),
                    }],
                    reasoning_blocks: vec![],
                    meta: None,
                },
                SessionEvent::ToolResultLogged {
                    turn: n,
                    round: 1,
                    call_id: format!("c{n}"),
                    content: "ok".into(),
                    is_error: false,
                    images: vec![],
                },
                SessionEvent::TurnEnd {
                    turn: n,
                    stop: StopReason::Stopped,
                    error: None,
                },
            ]
            .into_iter()
            .enumerate()
            .map(|(at, event)| logged(first + at as u64 + 1, 10, event))
            .collect::<Vec<_>>()
        };
        let back_to = |seq: u64, turn: u64, to: u64| {
            logged(
                seq,
                20,
                SessionEvent::Rewound {
                    turn,
                    to,
                    scope: RewindScope::Conversation,
                },
            )
        };

        // Undone one turn at a time, and both at once.
        for undos in [
            vec![back_to(11, 2, 6), back_to(12, 1, 1)],
            vec![back_to(11, 1, 1)],
        ] {
            let (_dir, manager) = store();
            let id = "undone-plan";
            let lease = created(&manager, id);
            for (n, call, held) in [
                (
                    1,
                    r#"{"todos":[{"content":"first","status":"pending"}]}"#,
                    vec![todo("first")],
                ),
                (
                    2,
                    r#"{"action":"add","content":"second"}"#,
                    vec![todo("first"), todo("second")],
                ),
            ] {
                manager.append_events(&lease, &turn(n, call)).unwrap();
                let through = Some(TodoCallPosition {
                    turn: n,
                    round: 1,
                    index: 0,
                });
                for _ in ["at the call", "at the end of the turn"] {
                    manager
                        .write_todo_sidecar_with_sources(id, &held, 3, through, &[])
                        .unwrap();
                }
            }

            let last = undos.len() - 1;
            for (at, undo) in undos.into_iter().enumerate() {
                manager.append_events(&lease, &[undo]).unwrap();
                let held: Vec<String> = manager
                    .read_todo_sidecar(id)
                    .unwrap()
                    .unwrap()
                    .todos
                    .into_iter()
                    .map(|item| item.content)
                    .collect();
                if at == last {
                    assert!(held.is_empty(), "the undone plan came back: {held:?}");
                } else {
                    assert_eq!(held, ["first"], "the plan still stands");
                }
            }
        }
    }

    #[cfg(feature = "tools")]
    #[test]
    fn an_undo_after_a_shrunk_projection_still_takes_back_the_increment() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "sidecar-increment-after-shrink";
        let lease = created(&manager, id);
        let planned_at = TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        };
        let added_at = TodoCallPosition {
            turn: 2,
            round: 1,
            index: 0,
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 10, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        11,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "plan".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        12,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                ],
            )
            .unwrap();
        // The plan lives only in the sidecar (a converted session); this first
        // write has no older baseline.
        manager
            .write_todo_sidecar_with_sources(
                id,
                &[TodoSidecarItem {
                    content: "finish it".into(),
                    status: "pending".into(),
                }],
                10,
                Some(planned_at),
                &[2],
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[
                    logged(4, 20, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        5,
                        21,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "more".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        6,
                        22,
                        SessionEvent::AssistantMessage {
                            turn: 2,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![ToolCall {
                                id: "a".into(),
                                name: "todowrite".into(),
                                arguments: r#"{"action":"add","content":"second"}"#.into(),
                            }],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        7,
                        23,
                        SessionEvent::ToolResultLogged {
                            turn: 2,
                            round: 1,
                            call_id: "a".into(),
                            content: "#2 [ ] second".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        // A compaction shrank the projection before this write (10 -> 5).
        // That is not an undo: the state before the write is still the only
        // fallback a later undo has, so it is kept as the baseline.
        manager
            .write_todo_sidecar_with_sources(
                id,
                &[
                    TodoSidecarItem {
                        content: "finish it".into(),
                        status: "pending".into(),
                    },
                    TodoSidecarItem {
                        content: "second".into(),
                        status: "pending".into(),
                    },
                ],
                5,
                Some(added_at),
                &[2],
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    8,
                    40,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 4,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the plan survives");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].content, "finish it");
        assert_eq!(
            sidecar.through,
            Some(planned_at),
            "the increment written after the shrink is taken back"
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn an_undo_replays_the_standing_turns_over_the_earliest_baseline() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "sidecar-only-increments-undone-in-order";
        let lease = created(&manager, id);
        let planned_at = TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        };
        let updated_at = TodoCallPosition {
            turn: 2,
            round: 1,
            index: 0,
        };
        let item = |content: &str, status: &str| TodoSidecarItem {
            content: content.into(),
            status: status.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 10, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        11,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "plan".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        12,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                ],
            )
            .unwrap();
        // The plan exists only in the sidecar (a converted session).
        manager
            .write_todo_sidecar_with_sources(
                id,
                &[item("finish it", "pending")],
                3,
                Some(planned_at),
                &[2],
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[
                    logged(4, 20, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        5,
                        21,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "done".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        6,
                        22,
                        SessionEvent::AssistantMessage {
                            turn: 2,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![ToolCall {
                                id: "u".into(),
                                name: "todowrite".into(),
                                arguments: r#"{"action":"update","id":1,"status":"completed"}"#
                                    .into(),
                            }],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        7,
                        23,
                        SessionEvent::ToolResultLogged {
                            turn: 2,
                            round: 1,
                            call_id: "u".into(),
                            content: "#1 [x] finish it".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .write_todo_sidecar_with_sources(
                id,
                &[item("finish it", "completed")],
                7,
                Some(updated_at),
                &[2],
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[
                    logged(8, 30, SessionEvent::TurnStart { turn: 3 }),
                    logged(
                        9,
                        31,
                        SessionEvent::UserMessage {
                            turn: 3,
                            text: "more".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        10,
                        32,
                        SessionEvent::AssistantMessage {
                            turn: 3,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![ToolCall {
                                id: "a".into(),
                                name: "todowrite".into(),
                                arguments: r#"{"action":"add","content":"second"}"#.into(),
                            }],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        11,
                        33,
                        SessionEvent::ToolResultLogged {
                            turn: 3,
                            round: 1,
                            call_id: "a".into(),
                            content: "#2 [ ] second".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .write_todo_sidecar_with_sources(
                id,
                &[item("finish it", "completed"), item("second", "pending")],
                11,
                Some(TodoCallPosition {
                    turn: 3,
                    round: 1,
                    index: 0,
                }),
                &[2],
            )
            .unwrap();

        // Undo turn 3. The baseline is the state after turn 1, but the
        // standing turn-2 update must be replayed on top of it: stopping at
        // the baseline itself would be the too-early list.
        manager
            .append_events(
                &lease,
                &[logged(
                    12,
                    40,
                    SessionEvent::Rewound {
                        turn: 3,
                        to: 8,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();
        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(
            sidecar.todos[0].status, "completed",
            "the standing update is applied over the baseline"
        );
        assert_eq!(sidecar.through, Some(updated_at));
        assert!(
            sidecar.baseline.is_some(),
            "the earliest recovery point stays reachable for the next undo"
        );

        // Undo turn 2 as well: back to the plan, not to an empty list.
        manager
            .append_events(
                &lease,
                &[logged(
                    13,
                    41,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 4,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();
        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].status, "pending");
        assert_eq!(sidecar.through, Some(planned_at));
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_sidecar_only_plan_survives_an_undo_of_its_through_turn() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};

        let (_dir, manager) = store();
        let id = "sidecar-only-plan-undone";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "first".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: "ok".into(),
                            reasoning: String::new(),
                            tool_calls: vec![],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                ],
            )
            .unwrap();
        let through = Some(TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        });
        manager
            .write_todo_sidecar(
                id,
                &[TodoSidecarItem {
                    content: "keep me".into(),
                    status: "in_progress".into(),
                }],
                3,
                through,
            )
            .unwrap();

        // The plan never appears in this log (a converted/compacted session);
        // undoing the turn its through points at must not erase the only copy.
        manager
            .append_events(
                &lease,
                &[logged(
                    5,
                    0,
                    SessionEvent::Rewound {
                        turn: 1,
                        to: 1,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("a sidecar-only plan is not evidence of a taken-back plan");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].content, "keep me");
        assert_eq!(sidecar.through, through);
    }

    /// A session whose turn 1 plans two tasks and turn 2 completes the second,
    /// with the sidecar already reflecting that completion.
    #[cfg(feature = "tools")]
    fn todo_session(manager: &SessionManager, id: &str) -> SessionLease {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};
        use atomcode_kernel::tool::ToolCall;

        let lease = created(manager, id);
        let plan = ToolCall {
            id: "p".into(),
            name: "todowrite".into(),
            arguments: r#"{"todos":[{"content":"a","status":"pending"},{"content":"b","status":"in_progress"}]}"#.into(),
        };
        let update = ToolCall {
            id: "u".into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"update","id":2,"status":"completed"}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![plan],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "p".into(),
                            content: "#1 [ ] a\n#2 [~] b".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(4, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        5,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 2,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![update],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        6,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 2,
                            round: 1,
                            call_id: "u".into(),
                            content: "#2 [x] b".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .write_todo_sidecar(
                id,
                &[
                    TodoSidecarItem {
                        content: "a".into(),
                        status: "pending".into(),
                    },
                    TodoSidecarItem {
                        content: "b".into(),
                        status: "completed".into(),
                    },
                ],
                6,
                Some(TodoCallPosition {
                    turn: 2,
                    round: 1,
                    index: 0,
                }),
            )
            .unwrap();
        lease
    }

    #[test]
    fn resume_keeps_an_unreplayed_prompt_recoverable() {
        let (_dir, manager) = store();
        let id = "resume-replay";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        let (loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert!(
            !loaded
                .snapshot
                .messages
                .iter()
                .any(|message| message.text == "hello"),
            "the pending view excludes the prompt it will replay"
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: None
            })
        );
        manager
            .prepare_resume_replay(&lease, &Message::user("hello"))
            .unwrap();

        let (loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert!(
            !loaded
                .snapshot
                .messages
                .iter()
                .any(|message| message.text == "hello"),
            "the unanswered turn is retracted once the replay is prepared"
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: Some(3),
            })
        );
        let rewinds = || {
            manager
                .load_events(id)
                .unwrap()
                .iter()
                .filter(|event| matches!(event.event, SessionEvent::Rewound { .. }))
                .count()
        };
        assert_eq!(rewinds(), 1);

        // The replayed turn never landed: a second death must hand the prompt
        // back again, not leave it hidden behind the first retraction.
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert_eq!(rewinds(), 1, "a retry must not append another rewind");
        manager
            .prepare_resume_replay(&lease, &Message::user("hello"))
            .unwrap();
        assert_eq!(
            rewinds(),
            1,
            "preparing an already-prepared replay is a no-op"
        );

        // A complete turn after the rewind means the replay was accepted.
        manager
            .append_events(
                &lease,
                &[
                    logged(4, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        5,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        6,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 2,
                            round: 1,
                            text: "ok".into(),
                            reasoning: String::new(),
                            tool_calls: vec![],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        7,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 2,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                ],
            )
            .unwrap();
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_none());
        assert!(manager.read_resume_replay(id).unwrap().is_none());
    }

    #[test]
    fn a_marker_without_its_rewind_is_retried() {
        let (_dir, manager) = store();
        let id = "resume-replay-ghost";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .write_resume_replay(
                id,
                &ResumeReplay {
                    to: 1,
                    turn: 1,
                    rewound: None,
                },
            )
            .unwrap();

        let (loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert!(
            !loaded
                .snapshot
                .messages
                .iter()
                .any(|message| message.text == "hello"),
            "the pending view excludes the prompt it will replay"
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: None
            })
        );
        assert!(!manager
            .load_events(id)
            .unwrap()
            .iter()
            .any(|event| matches!(event.event, SessionEvent::Rewound { .. })));

        manager
            .prepare_resume_replay(&lease, &Message::user("hello"))
            .unwrap();

        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: Some(3),
            })
        );
        assert_eq!(
            manager
                .load_events(id)
                .unwrap()
                .iter()
                .filter(|event| matches!(event.event, SessionEvent::Rewound { .. }))
                .count(),
            1
        );
    }

    #[cfg(feature = "tools")]
    fn assert_todo_reverted(manager: &SessionManager, id: &str) {
        use crate::session::manager::TodoCallPosition;

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("a list survives the undo");
        let shown: Vec<(&str, &str)> = sidecar
            .todos
            .iter()
            .map(|todo| (todo.content.as_str(), todo.status.as_str()))
            .collect();
        assert_eq!(shown, vec![("a", "pending"), ("b", "in_progress")]);
        assert_eq!(
            sidecar.through,
            Some(TodoCallPosition {
                turn: 1,
                round: 1,
                index: 0,
            })
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_without_a_position_does_not_double_apply_a_log_add() {
        use crate::session::manager::TodoSidecarItem;
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "legacy-sidecar-add";
        let lease = created(&manager, id);
        let add = ToolCall {
            id: "a".into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"add","content":"new"}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "a".into(),
                            content: "#1 [ ] new".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(5, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        6,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "later".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .write_todo_sidecar(
                id,
                &[TodoSidecarItem {
                    content: "new".into(),
                    status: "pending".into(),
                }],
                2,
                None,
            )
            .unwrap();

        // Rewinding turn 2 triggers a rebuild; the legacy sidecar cannot say
        // which calls it already reflects, so the log's add must not append a
        // second copy on top of it.
        manager
            .append_events(
                &lease,
                &[logged(
                    7,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 5,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].content, "new");
        assert!(sidecar.through.is_some());
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_keeps_a_new_add_that_repeats_a_task() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "legacy-sidecar-new-same-add";
        let lease = created(&manager, id);
        let add = |call: &str| ToolCall {
            id: call.into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"add","content":"task"}"#.into(),
        };
        let call = |seq: u64, turn: u64, call: ToolCall| {
            logged(
                seq,
                0,
                SessionEvent::AssistantMessage {
                    turn,
                    round: 1,
                    text: String::new(),
                    reasoning: String::new(),
                    tool_calls: vec![call],
                    reasoning_blocks: vec![],
                    meta: None,
                },
            )
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    call(2, 1, add("a1")),
                    logged(
                        3,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "a1".into(),
                            content: "#1 [ ] task".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(4, 0, SessionEvent::TurnStart { turn: 2 }),
                    call(5, 2, add("a2")),
                    logged(
                        6,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 2,
                            round: 1,
                            call_id: "a2".into(),
                            content: "#2 [ ] task".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(7, 0, SessionEvent::TurnStart { turn: 3 }),
                    logged(
                        8,
                        0,
                        SessionEvent::UserMessage {
                            turn: 3,
                            text: "later".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        // The legacy sidecar already reflects the first add; the second one is
        // a new fact even though its content repeats the first task.
        manager
            .write_todo_sidecar(
                id,
                &[crate::session::manager::TodoSidecarItem {
                    content: "task".into(),
                    status: "pending".into(),
                }],
                2,
                None,
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    9,
                    0,
                    SessionEvent::Rewound {
                        turn: 3,
                        to: 7,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        assert_eq!(
            sidecar.todos.len(),
            2,
            "the repeat is a new task, not a duplicate to swallow"
        );
        assert!(sidecar.through.is_some());
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_still_skips_the_add_it_ends_with() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "legacy-sidecar-tail-add";
        let lease = created(&manager, id);
        let add = ToolCall {
            id: "a".into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"add","content":"task"}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(3, 0, SessionEvent::TurnStart { turn: 2 }),
                ],
            )
            .unwrap();
        // A converted session's list may hold a plan the log never had; the
        // add it ends with is the one the trailing call reflects.
        manager
            .write_todo_sidecar(
                id,
                &[
                    crate::session::manager::TodoSidecarItem {
                        content: "plan".into(),
                        status: "pending".into(),
                    },
                    crate::session::manager::TodoSidecarItem {
                        content: "task".into(),
                        status: "pending".into(),
                    },
                ],
                2,
                None,
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    4,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 3,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        assert_eq!(
            sidecar.todos.len(),
            2,
            "the reflected add is not written twice"
        );
        assert!(sidecar.through.is_some());
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_swallows_only_the_add_it_ends_with() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "legacy-sidecar-two-tail-adds";
        let lease = created(&manager, id);
        let add = |call: &str| ToolCall {
            id: call.into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"add","content":"task"}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add("a1")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 2,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add("a2")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(4, 0, SessionEvent::TurnStart { turn: 2 }),
                ],
            )
            .unwrap();
        // The sidecar ends with the first add; the second, with the same
        // content, is a new fact. The tail fallback may skip only one.
        manager
            .write_todo_sidecar(
                id,
                &[
                    crate::session::manager::TodoSidecarItem {
                        content: "plan".into(),
                        status: "pending".into(),
                    },
                    crate::session::manager::TodoSidecarItem {
                        content: "task".into(),
                        status: "pending".into(),
                    },
                ],
                2,
                None,
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    5,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 4,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        let shown: Vec<&str> = sidecar
            .todos
            .iter()
            .map(|todo| todo.content.as_str())
            .collect();
        assert_eq!(
            shown,
            vec!["plan", "task", "task"],
            "the first repeat is the reflected add, the second is a new task"
        );
        assert_eq!(
            sidecar.through,
            Some(crate::session::manager::TodoCallPosition {
                turn: 1,
                round: 2,
                index: 0,
            })
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_skips_every_add_it_ends_with() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "legacy-sidecar-multi-tail-adds";
        let lease = created(&manager, id);
        let add = |call: &str, content: &str| ToolCall {
            id: call.into(),
            name: "todowrite".into(),
            arguments: format!(r#"{{"action":"add","content":"{content}"}}"#),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add("a1", "first")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 2,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add("a2", "second")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 3,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add("a3", "third")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(5, 0, SessionEvent::TurnStart { turn: 2 }),
                ],
            )
            .unwrap();
        // The converted plan is not in the log, so no prefix fold matches.
        // The sidecar ends with two adds the log holds; the third is new.
        manager
            .write_todo_sidecar(
                id,
                &[
                    crate::session::manager::TodoSidecarItem {
                        content: "plan".into(),
                        status: "pending".into(),
                    },
                    crate::session::manager::TodoSidecarItem {
                        content: "first".into(),
                        status: "pending".into(),
                    },
                    crate::session::manager::TodoSidecarItem {
                        content: "second".into(),
                        status: "pending".into(),
                    },
                ],
                2,
                None,
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    6,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 5,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        let shown: Vec<&str> = sidecar
            .todos
            .iter()
            .map(|todo| todo.content.as_str())
            .collect();
        assert_eq!(
            shown,
            vec!["plan", "first", "second", "third"],
            "both reflected adds are skipped; only the new add is applied"
        );
        assert_eq!(
            sidecar.through,
            Some(crate::session::manager::TodoCallPosition {
                turn: 1,
                round: 3,
                index: 0,
            })
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_does_not_match_adds_across_an_update() {
        use crate::session::manager::TodoSidecarItem;
        use atomcode_kernel::tool::ToolCall;
        let (_dir, manager) = store();
        let id = "legacy-leading-run-cross-update";
        let lease = created(&manager, id);
        let actions = [
            r#"{"action":"add","content":"A"}"#,
            r#"{"action":"update","id":1,"status":"completed"}"#,
            r#"{"action":"add","content":"B"}"#,
        ];
        manager
            .append_events(&lease, &[logged(1, 0, SessionEvent::TurnStart { turn: 1 })])
            .unwrap();
        for (i, args) in actions.iter().enumerate() {
            manager
                .append_events(
                    &lease,
                    &[logged(
                        i as u64 + 2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: i as u32 + 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![ToolCall {
                                id: format!("c{i}"),
                                name: "todowrite".into(),
                                arguments: (*args).into(),
                            }],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    )],
                )
                .unwrap();
        }
        let original: Vec<_> = ["plan", "A", "B"]
            .into_iter()
            .map(|content| TodoSidecarItem {
                content: content.into(),
                status: "pending".into(),
            })
            .collect();
        manager
            .append_events(&lease, &[logged(5, 0, SessionEvent::TurnStart { turn: 2 })])
            .unwrap();
        manager.write_todo_sidecar(id, &original, 2, None).unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    6,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 5,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();
        let actual = manager.read_todo_sidecar(id).unwrap().unwrap();
        let contents: Vec<_> = actual
            .todos
            .iter()
            .map(|item| item.content.as_str())
            .collect();
        // The only leading add is A, but the old sidecar ends in B: no
        // reflected leading run matches. Both new adds must be retained.
        assert_eq!(contents, vec!["plan", "A", "B", "A", "B"]);
        assert_eq!(actual.todos[0].status, "completed");
        manager.rebuild_todo_sidecar_after_undo(id).unwrap();
        let repeated = manager.read_todo_sidecar(id).unwrap().unwrap();
        assert_eq!(
            repeated
                .todos
                .iter()
                .map(|item| (&item.content, &item.status))
                .collect::<Vec<_>>(),
            actual
                .todos
                .iter()
                .map(|item| (&item.content, &item.status))
                .collect::<Vec<_>>(),
            "rebuilding again must not replay the adds"
        );
        assert_eq!(repeated.through, actual.through);
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_does_not_skip_an_add_after_an_applied_fact() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "legacy-sidecar-run-ended-by-update";
        let lease = created(&manager, id);
        let call = |seq: u64, round: u32, call: ToolCall| {
            logged(
                seq,
                0,
                SessionEvent::AssistantMessage {
                    turn: 1,
                    round,
                    text: String::new(),
                    reasoning: String::new(),
                    tool_calls: vec![call],
                    reasoning_blocks: vec![],
                    meta: None,
                },
            )
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    call(
                        2,
                        1,
                        ToolCall {
                            id: "u1".into(),
                            name: "todowrite".into(),
                            arguments: r#"{"action":"update","id":2,"status":"completed"}"#.into(),
                        },
                    ),
                    call(
                        3,
                        2,
                        ToolCall {
                            id: "a1".into(),
                            name: "todowrite".into(),
                            arguments: r#"{"action":"add","content":"task"}"#.into(),
                        },
                    ),
                    logged(4, 0, SessionEvent::TurnStart { turn: 2 }),
                ],
            )
            .unwrap();
        // The sidecar's plan is not in the log; its tail names the add. The
        // update is a fact the sidecar does not carry, so once it is applied
        // the tail run is over: the add after it is new, not reflected.
        manager
            .write_todo_sidecar(
                id,
                &[
                    crate::session::manager::TodoSidecarItem {
                        content: "plan".into(),
                        status: "pending".into(),
                    },
                    crate::session::manager::TodoSidecarItem {
                        content: "task".into(),
                        status: "pending".into(),
                    },
                ],
                2,
                None,
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    5,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 4,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        let shown: Vec<(&str, &str)> = sidecar
            .todos
            .iter()
            .map(|todo| (todo.content.as_str(), todo.status.as_str()))
            .collect();
        assert_eq!(
            shown,
            vec![
                ("plan", "pending"),
                ("task", "completed"),
                ("task", "pending"),
            ],
            "an applied fact ends the run; the later add is a new fact"
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_keeps_a_repeat_of_a_new_add() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "legacy-sidecar-new-add-repeat";
        let lease = created(&manager, id);
        let add = |call: &str| ToolCall {
            id: call.into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"add","content":"other"}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add("a1")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 2,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add("a2")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(4, 0, SessionEvent::TurnStart { turn: 2 }),
                ],
            )
            .unwrap();
        // The sidecar ends with a task neither add repeats. The first add grows
        // the list to "other"; the second repeats it and is still a new fact —
        // the tail it repeats is one this rebuild just made, not the sidecar's.
        manager
            .write_todo_sidecar(
                id,
                &[crate::session::manager::TodoSidecarItem {
                    content: "task".into(),
                    status: "pending".into(),
                }],
                2,
                None,
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    5,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 4,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        let shown: Vec<&str> = sidecar
            .todos
            .iter()
            .map(|todo| todo.content.as_str())
            .collect();
        assert_eq!(
            shown,
            vec!["task", "other", "other"],
            "a repeat of a new add is a new task"
        );
        assert_eq!(
            sidecar.through,
            Some(crate::session::manager::TodoCallPosition {
                turn: 1,
                round: 2,
                index: 0,
            })
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_keeps_a_new_add_that_repeats_its_old_tail_after_another() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "legacy-sidecar-old-tail-after-new-add";
        let lease = created(&manager, id);
        let add = |call: &str, content: &str| ToolCall {
            id: call.into(),
            name: "todowrite".into(),
            arguments: format!(r#"{{"action":"add","content":"{content}"}}"#),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add("a1", "other")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 2,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![add("a2", "task")],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(4, 0, SessionEvent::TurnStart { turn: 2 }),
                ],
            )
            .unwrap();
        // "other" is a new add and takes the new-fact decision with it: the
        // later "task" repeats the sidecar's *old* tail, but the reflected add
        // (if any) was the first one, so this one is new too.
        manager
            .write_todo_sidecar(
                id,
                &[
                    crate::session::manager::TodoSidecarItem {
                        content: "plan".into(),
                        status: "pending".into(),
                    },
                    crate::session::manager::TodoSidecarItem {
                        content: "task".into(),
                        status: "pending".into(),
                    },
                ],
                2,
                None,
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    5,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 4,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        let shown: Vec<&str> = sidecar
            .todos
            .iter()
            .map(|todo| todo.content.as_str())
            .collect();
        assert_eq!(shown, vec!["plan", "task", "other", "task"]);
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_duplicate_error_does_not_fail_a_settled_plan_in_the_rebuild() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "duplicate-error-settled-plan";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![ToolCall {
                                id: "p".into(),
                                name: "todowrite".into(),
                                arguments:
                                    r#"{"todos":[{"content":"task","status":"in_progress"}]}"#
                                        .into(),
                            }],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "p".into(),
                            content: "#1 [~] task".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    // A duplicated, late failure for the same call id.
                    logged(
                        4,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "p".into(),
                            content: "late failure".into(),
                            is_error: true,
                            images: vec![],
                        },
                    ),
                    logged(
                        5,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(6, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        7,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "later".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    8,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 6,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the settled plan survives the duplicate failure");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].status, "in_progress");
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_late_duplicate_result_does_not_fail_an_older_unanswered_todo_call() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "late-duplicate-older-todo";
        let lease = created(&manager, id);
        let call = |round: u32, id: &str, arguments: &str| {
            logged(
                1 + round as u64,
                0,
                SessionEvent::AssistantMessage {
                    turn: 1,
                    round,
                    text: String::new(),
                    reasoning: String::new(),
                    tool_calls: vec![ToolCall {
                        id: id.into(),
                        name: "todowrite".into(),
                        arguments: arguments.into(),
                    }],
                    reasoning_blocks: vec![],
                    meta: None,
                },
            )
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    call(
                        1,
                        "p",
                        r#"{"todos":[{"content":"plan","status":"pending"}]}"#,
                    ),
                    call(2, "p", r#"{"action":"add","content":"task"}"#),
                    // The success answers the nearest (add) call; the late
                    // duplicate error must not reach back to the plan.
                    logged(
                        4,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 2,
                            call_id: "p".into(),
                            content: "#2 [ ] task".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(
                        5,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 2,
                            call_id: "p".into(),
                            content: "late failure".into(),
                            is_error: true,
                            images: vec![],
                        },
                    ),
                    logged(6, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        7,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "later".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    8,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 6,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the plan survives the late duplicate");
        let shown: Vec<&str> = sidecar
            .todos
            .iter()
            .map(|todo| todo.content.as_str())
            .collect();
        assert_eq!(
            shown,
            vec!["plan", "task"],
            "the late error did not fail the older plan"
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_rewind_rebuilds_the_todo_sidecar() {
        let (_dir, manager) = store();
        let lease = todo_session(&manager, "rewind-todos");
        manager
            .append_events(
                &lease,
                &[logged(
                    7,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 4,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        assert_todo_reverted(&manager, "rewind-todos");
    }

    #[test]
    fn a_user_undo_with_the_same_target_before_prepare_is_not_replayed() {
        let (_dir, manager) = store();
        let id = "resume-user-undo-before";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        // A load records the target but no rewind; a user's undo of that same
        // turn must not be mistaken for the resume's own retraction.
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        manager
            .append_events(
                &lease,
                &[logged(
                    3,
                    0,
                    SessionEvent::Rewound {
                        turn: 1,
                        to: 1,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_none());
        assert!(manager.read_resume_replay(id).unwrap().is_none());
    }

    #[test]
    fn a_user_undo_with_the_same_target_after_prepare_retires_the_replay() {
        let (_dir, manager) = store();
        let id = "resume-user-undo-after";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        manager
            .prepare_resume_replay(&lease, &Message::user("hello"))
            .unwrap();
        // The person undoes the same turn after resume prepared its own rewind.
        manager
            .append_events(
                &lease,
                &[logged(
                    4,
                    0,
                    SessionEvent::Rewound {
                        turn: 1,
                        to: 1,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_none());
        assert!(manager.read_resume_replay(id).unwrap().is_none());
    }

    #[test]
    fn a_user_rewind_without_a_marker_is_not_replayed() {
        let (_dir, manager) = store();
        let id = "resume-user-rewind";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::Rewound {
                            turn: 1,
                            to: 1,
                            scope: RewindScope::Conversation,
                        },
                    ),
                ],
            )
            .unwrap();

        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_none());
        assert!(manager.read_resume_replay(id).unwrap().is_none());
    }

    #[test]
    fn a_replay_turn_lost_before_its_answer_is_replayed_again() {
        let (_dir, manager) = store();
        let id = "resume-replay-chain";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        manager
            .prepare_resume_replay(&lease, &Message::user("hello"))
            .unwrap();

        // The replay's turn was accepted, then the process died before answering.
        manager
            .append_events(
                &lease,
                &[
                    logged(4, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        5,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        manager
            .prepare_resume_replay(&lease, &Message::user("hello"))
            .unwrap();

        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 4,
                turn: 2,
                rewound: Some(6),
            })
        );
        assert_eq!(
            manager
                .load_events(id)
                .unwrap()
                .iter()
                .filter(|event| matches!(event.event, SessionEvent::Rewound { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn prepare_does_not_retract_a_newer_turn_the_resume_did_not_name() {
        let (_dir, manager) = store();
        let id = "resume-replay-moved";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());

        // The person typed a new message before the replay was sent.
        manager
            .append_events(
                &lease,
                &[
                    logged(3, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        4,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "new message".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        assert!(
            matches!(
                manager.prepare_resume_replay(&lease, &Message::user("hello")),
                Ok(PrepareResumeReplay::Obsolete)
            ),
            "the marker names turn 1; a newer turn must not be retracted"
        );
        assert!(!manager
            .load_events(id)
            .unwrap()
            .iter()
            .any(|event| matches!(event.event, SessionEvent::Rewound { .. })));
    }

    #[test]
    fn prepare_after_the_replay_started_does_not_retract_again() {
        let (_dir, manager) = store();
        let id = "resume-replay-started";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        manager
            .prepare_resume_replay(&lease, &Message::user("hello"))
            .unwrap();

        // The replay's turn was accepted; a retry must not rewind it.
        manager
            .append_events(
                &lease,
                &[
                    logged(4, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        5,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        assert!(matches!(
            manager.prepare_resume_replay(&lease, &Message::user("hello")),
            Ok(PrepareResumeReplay::Obsolete)
        ));
        assert_eq!(
            manager
                .load_events(id)
                .unwrap()
                .iter()
                .filter(|event| matches!(event.event, SessionEvent::Rewound { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn a_marker_pointing_at_another_turns_start_is_not_retracted() {
        let (_dir, manager) = store();
        let id = "resume-replay-retargeted";
        let lease = created(&manager, id);
        // A truncated and rewritten log can reuse the sequence a marker names.
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .write_resume_replay(
                id,
                &ResumeReplay {
                    to: 1,
                    turn: 1,
                    rewound: None,
                },
            )
            .unwrap();

        assert!(
            matches!(
                manager.prepare_resume_replay(&lease, &Message::user("hello")),
                Ok(PrepareResumeReplay::Obsolete)
            ),
            "the marker no longer names this turn's TurnStart"
        );
        assert!(manager.read_resume_replay(id).unwrap().is_none());
        assert_eq!(
            manager
                .load_events(id)
                .unwrap()
                .iter()
                .filter(|event| matches!(event.event, SessionEvent::Rewound { .. }))
                .count(),
            0
        );
    }

    #[test]
    fn a_corrupt_replay_marker_does_not_hide_the_still_visible_prompt() {
        let (dir, manager) = store();
        let id = "resume-replay-corrupt";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        // A first load writes a marker; corrupt it before the next load.
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        std::fs::write(
            dir.path().join(BUCKET).join(format!("{id}.replay")),
            b"not a marker",
        )
        .unwrap();

        let (loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert!(
            !loaded
                .snapshot
                .messages
                .iter()
                .any(|message| message.text == "hello"),
            "the pending view excludes the prompt it will replay"
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: None
            })
        );
        assert!(!manager
            .load_events(id)
            .unwrap()
            .iter()
            .any(|event| matches!(event.event, SessionEvent::Rewound { .. })));
    }

    #[test]
    fn prepare_without_a_marker_does_not_replay_an_answered_prompt() {
        let (_dir, manager) = store();
        let id = "resume-replay-no-marker";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        // The marker is a retry aid. Without it, a prompt the log no longer
        // shows unanswered must not be sent again unretracted.
        manager.clear_resume_replay(id).unwrap();
        manager
            .append_events(
                &lease,
                &[
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: "ok".into(),
                            reasoning: String::new(),
                            tool_calls: vec![],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                ],
            )
            .unwrap();

        assert!(matches!(
            manager.prepare_resume_replay(&lease, &Message::user("hello")),
            Ok(PrepareResumeReplay::Obsolete)
        ));
        assert!(!manager
            .load_events(id)
            .unwrap()
            .iter()
            .any(|event| matches!(event.event, SessionEvent::Rewound { .. })));
    }

    #[test]
    fn a_mismatched_prompt_keeps_the_committed_retraction() {
        let (_dir, manager) = store();
        let id = "resume-replay-kept";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::Rewound {
                            turn: 1,
                            to: 1,
                            scope: RewindScope::Conversation,
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .write_resume_replay(
                id,
                &ResumeReplay {
                    to: 1,
                    turn: 1,
                    rewound: Some(3),
                },
            )
            .unwrap();

        // A copy that is not the retracted prompt must not be sent, and must
        // not take the marker — the only record of the retracted prompt — with
        // it.
        assert_eq!(
            manager
                .prepare_resume_replay(&lease, &Message::user("other"))
                .unwrap(),
            PrepareResumeReplay::Obsolete
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: Some(3)
            })
        );
        assert_eq!(
            manager
                .load_events(id)
                .unwrap()
                .iter()
                .filter(|event| matches!(event.event, SessionEvent::Rewound { .. }))
                .count(),
            1
        );

        // The next resume hands the log's prompt back, and preparing it is a
        // no-op on the rewind already committed.
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("hello".to_string())
        );
        assert_eq!(
            manager
                .prepare_resume_replay(&lease, &Message::user("hello"))
                .unwrap(),
            PrepareResumeReplay::Prepared
        );
    }

    #[test]
    fn an_unreadable_marker_does_not_strand_the_visible_prompt() {
        let (dir, manager) = store();
        let id = "resume-replay-unreadable";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        std::fs::write(
            dir.path().join(BUCKET).join(format!("{id}.replay")),
            b"not a marker",
        )
        .unwrap();

        // A marker that cannot be read must not block a prompt the log still
        // shows unanswered: the log decides and a fresh marker replaces it.
        assert_eq!(
            manager
                .prepare_resume_replay(&lease, &Message::user("hello"))
                .unwrap(),
            PrepareResumeReplay::Prepared
        );
        assert_eq!(
            manager.read_resume_replay(id).unwrap(),
            Some(ResumeReplay {
                to: 1,
                turn: 1,
                rewound: Some(3)
            })
        );
        assert_eq!(
            manager
                .load_events(id)
                .unwrap()
                .iter()
                .filter(|event| matches!(event.event, SessionEvent::Rewound { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn an_unreadable_marker_does_not_retract_a_different_prompt() {
        let (dir, manager) = store();
        let id = "resume-replay-unreadable-moved";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let (_loaded, pending) = manager.load_native_session_for_resume(&lease).unwrap();
        assert!(pending.is_some());
        std::fs::write(
            dir.path().join(BUCKET).join(format!("{id}.replay")),
            b"not a marker",
        )
        .unwrap();
        // The person typed a new message before the replay was sent.
        manager
            .append_events(
                &lease,
                &[
                    logged(3, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        4,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "new message".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        assert!(matches!(
            manager.prepare_resume_replay(&lease, &Message::user("hello")),
            Ok(PrepareResumeReplay::Obsolete)
        ));
        assert!(!manager
            .load_events(id)
            .unwrap()
            .iter()
            .any(|event| matches!(event.event, SessionEvent::Rewound { .. })));
    }

    #[test]
    fn a_converted_sessions_inflight_prompt_becomes_a_log_turn() {
        let (_dir, manager) = store();
        let (lease, snapshot) = snapshot_session(&manager, "s1");
        let mut inflight = snapshot.clone();
        inflight
            .messages
            .push(Message::user("continue after crash"));
        manager
            .save_inflight_snapshot("s1", &inflight, true)
            .unwrap();

        let (loaded, pending) = manager.open_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("continue after crash".to_string())
        );
        assert!(
            !loaded
                .snapshot
                .messages
                .iter()
                .any(|message| message.text == "continue after crash"),
            "the pending view excludes the prompt it will replay"
        );

        let events = manager.load_events("s1").unwrap();
        assert!(
            events.iter().any(|logged| matches!(
                &logged.event,
                SessionEvent::UserMessage { text, .. } if text == "continue after crash"
            )),
            "the accepted prompt is a fact of the log, not only of the checkpoint"
        );
        assert!(
            events.iter().any(|logged| matches!(
                &logged.event,
                SessionEvent::TurnStart { turn } if *turn == 4
            )),
            "the prompt continues the session's turn numbering"
        );

        assert_eq!(
            manager
                .prepare_resume_replay(&lease, &Message::user("continue after crash"))
                .unwrap(),
            PrepareResumeReplay::Prepared
        );
        // The retraction is a fact now: a second resume hands the same prompt
        // back without depending on the checkpoint, which conversion moved aside.
        let (_loaded, pending) = manager.open_for_resume(&lease).unwrap();
        assert_eq!(
            pending.map(|message| message.text),
            Some("continue after crash".to_string())
        );
    }

    #[test]
    fn a_converted_sessions_tail_that_is_not_a_prompt_is_not_a_log_turn() {
        let (_dir, manager) = store();
        let (lease, _snapshot) = snapshot_session(&manager, "s1");
        let loaded = manager.load_native_session("s1").unwrap();
        // A synthetic note is a `User`-role message, so only the prompt test
        // keeps it from becoming a turn the model would read as the person's.
        let note = Message::synthetic_user("=== RESUME ===");
        manager.convert(&lease, loaded, Some(&note)).unwrap();

        assert!(!manager.load_events("s1").unwrap().iter().any(|logged| {
            matches!(
                &logged.event,
                SessionEvent::UserMessage { text, .. } if text == "=== RESUME ==="
            )
        }));
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_rewind_before_the_plan_clears_the_todo_sidecar() {
        let (_dir, manager) = store();
        let lease = todo_session(&manager, "rewind-clear-todos");
        manager
            .append_events(
                &lease,
                &[logged(
                    7,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 1,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar("rewind-clear-todos")
            .unwrap()
            .expect("the sidecar is rewritten, not left stale");
        assert!(sidecar.todos.is_empty());
        assert_eq!(sidecar.through, None);
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_standing_cancel_preserves_the_todo_sidecar() {
        let (_dir, manager) = store();
        let lease = todo_session(&manager, "cancel-rebuilds-todos");
        // A plain interruption preserves the standing plan and its progress.
        manager
            .append_events(
                &lease,
                &[logged(
                    7,
                    0,
                    SessionEvent::Interrupted {
                        turn: 2,
                        undone: false,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar("cancel-rebuilds-todos")
            .unwrap()
            .expect("the sidecar is rewritten, not left stale");
        assert_eq!(sidecar.todos.len(), 2);
        assert_eq!(sidecar.todos[0].content, "a");
        assert_eq!(sidecar.todos[0].status, "pending");
        assert_eq!(sidecar.todos[1].content, "b");
        assert_eq!(sidecar.todos[1].status, "completed");
        assert!(sidecar.through.is_some());
        let messages = atomcode_kernel::session::derive_messages(
            &manager.load_events("cancel-rebuilds-todos").unwrap(),
        );
        let resumed = crate::tools::todo::derive_current_todos(&messages);
        assert_eq!(resumed.len(), 2);
        assert_eq!(resumed[1].status, crate::tools::todo::TodoStatus::Completed);
    }

    #[cfg(feature = "tools")]
    #[test]
    fn an_undo_that_does_not_touch_the_plan_keeps_a_sidecar_only_list() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};

        let (_dir, manager) = store();
        let id = "sidecar-only-plan";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "first".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: "ok".into(),
                            reasoning: String::new(),
                            tool_calls: vec![],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(5, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        6,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "second".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let through = Some(TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        });
        manager
            .write_todo_sidecar(
                id,
                &[TodoSidecarItem {
                    content: "keep me".into(),
                    status: "in_progress".into(),
                }],
                4,
                through,
            )
            .unwrap();

        manager
            .append_events(
                &lease,
                &[logged(
                    7,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 5,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("a sidecar-only plan is not evidence of a taken-back plan");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].content, "keep me");
        assert_eq!(sidecar.through, through);
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_cancel_boundary_does_not_erase_a_sidecar_only_plan() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};

        let (_dir, manager) = store();
        let id = "sidecar-only-cancel";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "first".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: "ok".into(),
                            reasoning: String::new(),
                            tool_calls: vec![],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(5, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        6,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "second".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        7,
                        0,
                        SessionEvent::Interrupted {
                            turn: 2,
                            undone: false,
                        },
                    ),
                    logged(8, 0, SessionEvent::TurnStart { turn: 3 }),
                    logged(
                        9,
                        0,
                        SessionEvent::UserMessage {
                            turn: 3,
                            text: "third".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let through = Some(TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        });
        manager
            .write_todo_sidecar(
                id,
                &[TodoSidecarItem {
                    content: "keep me".into(),
                    status: "in_progress".into(),
                }],
                4,
                through,
            )
            .unwrap();

        // The undo takes back turn 3. The cancel at turn 2 must not retire a
        // plan the log never held: the sidecar is its only copy.
        manager
            .append_events(
                &lease,
                &[logged(
                    10,
                    0,
                    SessionEvent::Rewound {
                        turn: 3,
                        to: 8,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the sidecar is the only copy of the plan");
        assert_eq!(sidecar.todos.len(), 1, "{sidecar:?}");
        assert_eq!(sidecar.todos[0].content, "keep me");
        assert_eq!(sidecar.through, through);
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_cancel_boundary_does_not_truncate_a_sidecar_only_plan() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "sidecar-only-cancel-call";
        let lease = created(&manager, id);
        let update = ToolCall {
            id: "u".into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"update","id":1,"status":"completed"}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "first".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: "ok".into(),
                            reasoning: String::new(),
                            tool_calls: vec![],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(5, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        6,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "second".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        7,
                        0,
                        SessionEvent::Interrupted {
                            turn: 2,
                            undone: false,
                        },
                    ),
                    logged(8, 0, SessionEvent::TurnStart { turn: 3 }),
                    logged(
                        9,
                        0,
                        SessionEvent::UserMessage {
                            turn: 3,
                            text: "third".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        10,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 3,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![update],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        11,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 3,
                            round: 1,
                            call_id: "u".into(),
                            content: "#1 [x] keep me".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(
                        12,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 3,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(13, 0, SessionEvent::TurnStart { turn: 4 }),
                    logged(
                        14,
                        0,
                        SessionEvent::UserMessage {
                            turn: 4,
                            text: "fourth".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .write_todo_sidecar(
                id,
                &[TodoSidecarItem {
                    content: "keep me".into(),
                    status: "pending".into(),
                }],
                4,
                Some(TodoCallPosition {
                    turn: 1,
                    round: 1,
                    index: 0,
                }),
            )
            .unwrap();

        // The update after the cancel still sees the sidecar's list; the undo of
        // turn 4 must fold it over that baseline, not from an empty one.
        manager
            .append_events(
                &lease,
                &[logged(
                    15,
                    0,
                    SessionEvent::Rewound {
                        turn: 4,
                        to: 13,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the list survives the rebuild");
        assert_eq!(sidecar.todos.len(), 1, "{sidecar:?}");
        assert_eq!(sidecar.todos[0].content, "keep me");
        assert_eq!(sidecar.todos[0].status, "completed");
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_legacy_sidecar_keeps_its_list_when_the_log_only_updates() {
        use crate::session::manager::TodoSidecarItem;
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "legacy-sidecar-update";
        let lease = created(&manager, id);
        let update = ToolCall {
            id: "u".into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"update","id":2,"status":"completed"}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![update],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "u".into(),
                            content: "#2 [x] b".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(
                        5,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(6, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        7,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "later".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .write_todo_sidecar(
                id,
                &[
                    TodoSidecarItem {
                        content: "a".into(),
                        status: "pending".into(),
                    },
                    TodoSidecarItem {
                        content: "b".into(),
                        status: "in_progress".into(),
                    },
                ],
                2,
                None,
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    8,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 6,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        // A sidecar from before positions existed cannot say whether the log's
        // update is already reflected; folding from empty would erase the plan.
        let sidecar = manager.read_todo_sidecar(id).unwrap().unwrap();
        assert_eq!(sidecar.todos.len(), 2, "{sidecar:?}");
        assert_eq!(sidecar.todos[0].content, "a");
        assert_eq!(sidecar.todos[1].content, "b");
        assert_eq!(sidecar.todos[1].status, "completed");
        assert!(sidecar.through.is_some());
    }

    #[cfg(feature = "tools")]
    #[test]
    fn the_sidecar_fold_keeps_a_later_call_with_a_reused_id() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "failed-call-id";
        let lease = created(&manager, id);
        // A provider that numbers calls per response can reuse an id.
        let failed = ToolCall {
            id: "call_0".into(),
            name: "todowrite".into(),
            arguments: r#"{"todos":[{"content":"failed","status":"pending"}]}"#.into(),
        };
        let later = ToolCall {
            id: "call_0".into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"add","content":"later"}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![failed],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "call_0".into(),
                            content: "denied".into(),
                            is_error: true,
                            images: vec![],
                        },
                    ),
                    logged(
                        5,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(6, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        7,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "retry".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        8,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 2,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![later],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        9,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 2,
                            round: 1,
                            call_id: "call_0".into(),
                            content: "#1 [ ] later".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(
                        10,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 2,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(11, 0, SessionEvent::TurnStart { turn: 3 }),
                    logged(
                        12,
                        0,
                        SessionEvent::UserMessage {
                            turn: 3,
                            text: "undo".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    13,
                    0,
                    SessionEvent::Rewound {
                        turn: 3,
                        to: 11,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the later call shapes the list");
        assert_eq!(sidecar.todos.len(), 1, "{sidecar:?}");
        assert_eq!(sidecar.todos[0].content, "later");
    }

    #[cfg(feature = "tools")]
    #[test]
    fn the_sidecar_fold_matches_a_result_to_the_call_it_followed() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "failed-result-other-round";
        let lease = created(&manager, id);
        let plan = ToolCall {
            id: "p".into(),
            name: "todowrite".into(),
            arguments: r#"{"todos":[{"content":"failed","status":"pending"}]}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![plan],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    // A rewritten transcript can file the result under another
                    // round; the fold still binds it to the call it follows.
                    logged(
                        4,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 2,
                            call_id: "p".into(),
                            content: "denied".into(),
                            is_error: true,
                            images: vec![],
                        },
                    ),
                    logged(6, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        7,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "undo".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    8,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 6,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap();
        assert!(
            sidecar
                .as_ref()
                .is_none_or(|sidecar| sidecar.todos.is_empty()),
            "the call the failed result answered is not part of the list: {sidecar:?}"
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_baseline_does_not_halve_the_current_todo_size_budget() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};
        let (_dir, manager) = store();
        let id = "large-sidecar-baseline";
        let _lease = created(&manager, id);
        // Three quarters of one state's ceiling: each list fits the per-state
        // budget, and the two together are over a single one — so a shared
        // budget would have to drop one of them.
        let item = super::super::manager::MAX_TODO_SIDECAR_BYTES * 3 / 4;
        let mut items = vec![TodoSidecarItem {
            content: "x".repeat(item),
            status: "pending".into(),
        }];
        let through = Some(TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        });
        manager.write_todo_sidecar(id, &items, 3, through).unwrap();
        items[0].status = "completed".into();
        manager
            .write_todo_sidecar(id, &items, 3, through)
            .expect("same valid plan must remain writable when baseline is retained");
        let saved = manager.read_todo_sidecar(id).unwrap().unwrap();
        assert_eq!(saved.todos[0].status, "completed");
        assert_eq!(saved.baseline.unwrap().todos[0].status, "pending");

        // The larger file budget is for recovery data, not larger individual
        // plans. A rejected write must leave both saved states intact.
        items[0].content = "x".repeat(super::super::manager::MAX_TODO_SIDECAR_BYTES);
        assert!(manager.write_todo_sidecar(id, &items, 3, through).is_err());
        let saved = manager.read_todo_sidecar(id).unwrap().unwrap();
        assert_eq!(saved.todos[0].content.len(), item);
        assert_eq!(saved.todos[0].status, "completed");
        assert_eq!(saved.baseline.unwrap().todos[0].status, "pending");
    }

    #[cfg(feature = "tools")]
    #[test]
    fn a_duplicate_failure_does_not_erase_a_successful_plan_during_rebuild() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "duplicate-result-rebuild";
        let lease = created(&manager, id);
        let plan = ToolCall {
            id: "p".into(),
            name: "todowrite".into(),
            arguments: r#"{"todos":[{"content":"keep me","status":"pending"}]}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "hello".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![plan],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "p".into(),
                            content: "success".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    // A duplicate error filed under another round must not
                    // settle the already successful call a second time.
                    logged(
                        5,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 2,
                            call_id: "p".into(),
                            content: "denied".into(),
                            is_error: true,
                            images: vec![],
                        },
                    ),
                    logged(6, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        7,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "undo".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    8,
                    0,
                    SessionEvent::Rewound {
                        turn: 2,
                        to: 6,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();

        let sidecar = manager.read_todo_sidecar(id).unwrap();
        assert_eq!(
            sidecar.as_ref().map(|s| s.todos.len()),
            Some(1),
            "successful plan must survive duplicate failure: {sidecar:?}"
        );
    }

    #[cfg(feature = "tools")]
    #[test]
    fn an_interrupted_plan_survives_a_later_rebuild() {
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "cancelled-plan";
        let lease = created(&manager, id);
        let plan = ToolCall {
            id: "p".into(),
            name: "todowrite".into(),
            arguments: r#"{"todos":[{"content":"cancelled","status":"pending"}]}"#.into(),
        };
        let update = ToolCall {
            id: "u".into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"update","id":1,"status":"completed"}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![plan],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "p".into(),
                            content: "#1 [ ] cancelled".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Cancelled,
                            error: None,
                        },
                    ),
                    logged(
                        5,
                        0,
                        SessionEvent::Interrupted {
                            turn: 1,
                            undone: false,
                        },
                    ),
                    logged(6, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        7,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 2,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![update],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        8,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 2,
                            round: 1,
                            call_id: "u".into(),
                            content: "#1 already completed".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(
                        9,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 2,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                    logged(10, 0, SessionEvent::TurnStart { turn: 3 }),
                    logged(
                        11,
                        0,
                        SessionEvent::UserMessage {
                            turn: 3,
                            text: "undo this".into(),
                            images: vec![],
                        },
                    ),
                    logged(
                        12,
                        0,
                        SessionEvent::Rewound {
                            turn: 3,
                            to: 10,
                            scope: RewindScope::Conversation,
                        },
                    ),
                ],
            )
            .unwrap();

        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the update after the cancel writes the current list");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].content, "cancelled");
        assert_eq!(sidecar.todos[0].status, "completed");
    }

    #[cfg(feature = "tools")]
    #[test]
    fn truncation_rebuilds_only_when_the_cut_tail_moves_the_todo_boundary() {
        let (_dir, manager) = store();
        let id = "truncate-tail-plain";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "first".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let mark = manager.events_mark(id).unwrap();
        manager
            .append_events(
                &lease,
                &[
                    logged(3, 0, SessionEvent::TurnStart { turn: 2 }),
                    logged(
                        4,
                        0,
                        SessionEvent::UserMessage {
                            turn: 2,
                            text: "second".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        assert!(!manager.truncated_tail_moves_todo_boundary(id, mark));

        let id = "truncate-tail-undo";
        let lease = created(&manager, id);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "first".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        let mark = manager.events_mark(id).unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    3,
                    0,
                    SessionEvent::Rewound {
                        turn: 1,
                        to: 1,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();
        assert!(manager.truncated_tail_moves_todo_boundary(id, mark));

        // Interruption can reconcile a sidecar, so truncation conservatively
        // rebuilds it too (including cancelled-and-undone interruptions).
        let id = "truncate-tail-cancel";
        let lease = created(&manager, id);
        manager.append_events(&lease, &a_turn()).unwrap();
        let mark = manager.events_mark(id).unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    6,
                    0,
                    SessionEvent::Interrupted {
                        turn: 1,
                        undone: false,
                    },
                )],
            )
            .unwrap();
        assert!(manager.truncated_tail_moves_todo_boundary(id, mark));

        // A cut tail carrying a todo call moves the fold even without an undo:
        // the sidecar may already reflect a call the log would no longer have.
        let id = "truncate-tail-todo-call";
        let lease = created(&manager, id);
        manager.append_events(&lease, &a_turn()).unwrap();
        let mark = manager.events_mark(id).unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    6,
                    0,
                    SessionEvent::AssistantMessage {
                        turn: 1,
                        round: 2,
                        text: String::new(),
                        reasoning: String::new(),
                        tool_calls: vec![atomcode_kernel::tool::ToolCall {
                            id: "t".into(),
                            name: "todowrite".into(),
                            arguments: r#"{"action":"add","content":"x"}"#.into(),
                        }],
                        reasoning_blocks: vec![],
                        meta: None,
                    },
                )],
            )
            .unwrap();
        assert!(manager.truncated_tail_moves_todo_boundary(id, mark));

        // A cut tool result can change which call stands even when the result
        // is not itself a todo result: it settles (or fails) the call it
        // answers, and the sidecar may already reflect that.
        let id = "truncate-tail-result";
        let lease = created(&manager, id);
        manager.append_events(&lease, &a_turn()).unwrap();
        let mark = manager.events_mark(id).unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    6,
                    0,
                    SessionEvent::ToolResultLogged {
                        turn: 1,
                        round: 2,
                        call_id: "t".into(),
                        content: "failed".into(),
                        is_error: true,
                        images: vec![],
                    },
                )],
            )
            .unwrap();
        assert!(manager.truncated_tail_moves_todo_boundary(id, mark));

        // A cut assistant message with no todo call leaves the fold alone.
        let id = "truncate-tail-plain-message";
        let lease = created(&manager, id);
        manager.append_events(&lease, &a_turn()).unwrap();
        let mark = manager.events_mark(id).unwrap();
        manager
            .append_events(
                &lease,
                &[logged(
                    6,
                    0,
                    SessionEvent::AssistantMessage {
                        turn: 1,
                        round: 2,
                        text: "just prose".into(),
                        reasoning: String::new(),
                        tool_calls: vec![],
                        reasoning_blocks: vec![],
                        meta: None,
                    },
                )],
            )
            .unwrap();
        assert!(!manager.truncated_tail_moves_todo_boundary(id, mark));
    }

    #[cfg(feature = "tools")]
    #[test]
    fn truncating_an_append_rolls_the_todo_sidecar_back() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};
        use atomcode_kernel::tool::ToolCall;

        let (_dir, manager) = store();
        let id = "truncate-todos";
        let lease = created(&manager, id);
        let plan = ToolCall {
            id: "p".into(),
            name: "todowrite".into(),
            arguments: r#"{"todos":[{"content":"task","status":"in_progress"}]}"#.into(),
        };
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::AssistantMessage {
                            turn: 1,
                            round: 1,
                            text: String::new(),
                            reasoning: String::new(),
                            tool_calls: vec![plan],
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::ToolResultLogged {
                            turn: 1,
                            round: 1,
                            call_id: "p".into(),
                            content: "#1 [~] task".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::TurnEnd {
                            turn: 1,
                            stop: StopReason::Stopped,
                            error: None,
                        },
                    ),
                ],
            )
            .unwrap();
        let through = Some(TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        });
        manager
            .write_todo_sidecar(
                id,
                &[TodoSidecarItem {
                    content: "task".into(),
                    status: "in_progress".into(),
                }],
                4,
                through,
            )
            .unwrap();
        let mark = manager.events_mark(id).unwrap();

        manager
            .append_events(
                &lease,
                &[logged(
                    5,
                    0,
                    SessionEvent::Rewound {
                        turn: 1,
                        to: 1,
                        scope: RewindScope::Conversation,
                    },
                )],
            )
            .unwrap();
        assert!(manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the rewind writes the current list")
            .todos
            .is_empty());

        manager.truncate_events(&lease, mark).unwrap();
        let sidecar = manager
            .read_todo_sidecar(id)
            .unwrap()
            .expect("the truncated log's list is rebuilt");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].content, "task");
        assert_eq!(sidecar.through, through);
    }

    #[cfg(feature = "tools")]
    #[test]
    fn forking_an_event_session_copies_its_todo_sidecar() {
        use crate::session::manager::{TodoCallPosition, TodoSidecarItem};

        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager.append_events(&lease, &a_turn()).unwrap();
        let items = vec![TodoSidecarItem {
            content: "a".into(),
            status: "in_progress".into(),
        }];
        let through = Some(TodoCallPosition {
            turn: 1,
            round: 1,
            index: 0,
        });
        manager
            .write_todo_sidecar("s1", &items, 4, through)
            .unwrap();

        let (_forked, _fork_lease) = manager.fork_native_session("s1", "s2", 2_000).unwrap();

        let sidecar = manager
            .read_todo_sidecar("s2")
            .unwrap()
            .expect("the fork carries the plan");
        assert_eq!(sidecar.todos.len(), 1);
        assert_eq!(sidecar.todos[0].content, "a");
        assert_eq!(sidecar.todos[0].status, "in_progress");
        assert_eq!(sidecar.through, through);
    }

    #[cfg(feature = "memory")]
    #[test]
    fn memory_injection_header_matches_the_real_block() {
        use crate::memory::context::MemoryContext;
        use crate::memory::store::MemoryStore;

        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path().join("memory.md"));
        store.append("prefers tabs").unwrap();
        let context = MemoryContext::load(
            &store,
            &store,
            &store,
            "project",
            &dir.path().join("knowledge/INDEX.md"),
        );
        assert!(context.prompt.starts_with(MEMORY_INJECTION_HEADER));
    }
    #[test]
    fn discarded_reasoning_is_never_written_to_native_sessions() {
        let (_dir, manager) = store();
        let lease = created(&manager, "discarded");
        manager
            .append_events(
                &lease,
                &[
                    logged(
                        1,
                        10,
                        SessionEvent::AssistantChunk {
                            turn: 1,
                            round: 1,
                            delta: "bad prefix".into(),
                            reasoning: true,
                        },
                    ),
                    logged(
                        2,
                        11,
                        SessionEvent::ReasoningDiscarded { turn: 1, round: 1 },
                    ),
                ],
            )
            .unwrap();
        let text = std::fs::read_to_string(manager.events_path("discarded").unwrap()).unwrap();
        assert!(!text.contains("bad prefix"));
        assert!(!text.contains("reasoning_discarded"));
        assert_eq!(text.lines().count(), 1, "only the header remains");
    }

    #[test]
    fn reference_retained_budget_uses_canonical_events_at_the_exact_boundary() {
        for (index, raw) in [
            serde_json::json!({"kind":"user_message","turn":1,"text":"hello","images":[]}),
            serde_json::json!({"kind":"user_message","turn":1,"text":"hello","extra":"x".repeat(65536)}),
            serde_json::json!({"kind":"titled","turn":1,"title":"old title without user_set"}),
        ]
        .into_iter()
        .enumerate()
        {
            let (_dir, manager) = store();
            let id = format!("budget-{index}");
            let _lease = created(&manager, &id);
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(manager.events_path(&id).unwrap())
                .unwrap();
            writeln!(file, "{}", serde_json::json!({"seq":1,"at":0,"event":raw})).unwrap();
            drop(file);
            let event: SessionEvent = serde_json::from_value(raw).unwrap();
            let mut canonical = serde_json::to_value(event).unwrap();
            trim_reference_payload(&mut canonical, &mut false, "");
            let limit = serde_json::to_vec(&canonical).unwrap().len() + 64;
            manager
                .reference_projection(&id, limit)
                .expect("canonical event fits at the old exact boundary");
            assert!(matches!(manager.reference_projection(&id, limit - 1),
                Err(SessionStoreError::TooLarge { actual, .. }) if actual == limit));
        }
    }

    #[test]
    fn ordinary_event_decode_reuses_the_owned_text_allocation() {
        let raw = serde_json::json!({"kind":"user_message","turn":1,"text":"x".repeat(1024*1024)});
        let original = raw["text"].as_str().unwrap().as_ptr();
        let event = event_of(raw, Path::new("fixture.events"), 0, None).unwrap();
        let SessionEvent::UserMessage { text, .. } = event else {
            panic!("expected a user message")
        };
        assert_eq!(
            text.as_ptr(),
            original,
            "ordinary reads must move rather than copy the body"
        );
    }

    /// `serialized_len` must measure exactly what the allocating form did, so
    /// the retained bound does not change when the measurement changes shape.
    #[test]
    fn serialized_len_matches_the_allocating_encoding() {
        for value in [
            serde_json::json!(null),
            serde_json::json!({"kind":"AssistantMessage","text":"你好","n":[1,2,3]}),
            serde_json::json!([true, false, 0, -1.5, "x"]),
        ] {
            assert_eq!(
                serialized_len(&value).unwrap(),
                serde_json::to_vec(&value).unwrap().len()
            );
        }
    }

    #[test]
    fn a_session_nobody_holds_has_no_activity_even_mid_turn() {
        let (dir, manager) = store();
        assert_eq!(manager.activity("never-opened").unwrap(), None);
        assert!(
            !dir.path().join(BUCKET).join("never-opened.lease").exists(),
            "probing does not create a lease file"
        );

        let lease = created(&manager, "died");
        manager
            .append_events(&lease, &[logged(1, 0, SessionEvent::TurnStart { turn: 1 })])
            .unwrap();
        drop(lease);
        assert_eq!(
            manager.activity("died").unwrap(),
            None,
            "an unfinished turn whose holder is gone was interrupted, not running"
        );
    }

    #[test]
    fn a_held_session_tells_open_running_and_waiting_apart() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s");
        let append = |seq, event| {
            manager
                .append_events(&lease, &[logged(seq, 0, event)])
                .unwrap()
        };
        let other = SessionManager::with_root(manager.root());
        let activity = || other.activity("s").unwrap();

        assert_eq!(activity(), Some(SessionActivity::Open));
        append(1, SessionEvent::TurnStart { turn: 1 });
        assert_eq!(activity(), Some(SessionActivity::Running));
        append(
            2,
            SessionEvent::Asked {
                turn: 1,
                question: atomcode_kernel::session::Question::plain("allow?", &["yes", "no"]),
            },
        );
        assert_eq!(activity(), Some(SessionActivity::Waiting));
        append(
            3,
            SessionEvent::Answered {
                turn: 1,
                answer: Some("yes".into()),
                by: "the person at the terminal".into(),
                reason: None,
            },
        );
        assert_eq!(activity(), Some(SessionActivity::Running));
        append(
            4,
            SessionEvent::TurnEnd {
                turn: 1,
                stop: StopReason::Stopped,
                error: None,
            },
        );
        assert_eq!(activity(), Some(SessionActivity::Open));
    }

    #[test]
    fn a_turn_longer_than_the_tail_window_is_still_running() {
        let (_dir, manager) = store();
        let lease = created(&manager, "long");
        let big = "x".repeat(TAIL_WINDOW as usize * 2);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: big,
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        assert_eq!(
            manager.activity("long").unwrap(),
            Some(SessionActivity::Running)
        );
    }

    #[test]
    fn activity_scan_stops_before_unrelated_old_history_and_ignores_partial_append() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        // This old prefix would fail a full log load. A recent turn boundary
        // must suffice even when it is several chunks behind a tool result.
        file.write_all(&vec![b'x'; TAIL_WINDOW as usize * 2])
            .unwrap();
        file.write_all(b"\n").unwrap();
        for event in [
            SessionEvent::TurnStart { turn: 2 },
            SessionEvent::UserMessage {
                turn: 2,
                text: "x".repeat(TAIL_WINDOW as usize * 3),
                images: vec![],
            },
        ] {
            serde_json::to_writer(&mut file, &serde_json::json!({"event": event})).unwrap();
            file.write_all(b"\n").unwrap();
        }
        file.write_all(b"{\"event\":{\"kind\":\"turn_end\"")
            .unwrap();
        let path = file.path().to_owned();
        let len = file.as_file().metadata().unwrap().len();
        assert_eq!(
            scan_activity_backwards(file.as_file_mut(), &path, len).unwrap(),
            Some(SessionActivity::Running)
        );
    }

    #[test]
    fn activity_pairs_questions_across_chunk_boundaries() {
        let (_dir, manager) = store();
        let lease = created(&manager, "questions");
        let question = || atomcode_kernel::session::Question::plain("allow?", &["yes", "no"]);
        manager
            .append_events(
                &lease,
                &[
                    logged(1, 0, SessionEvent::TurnStart { turn: 1 }),
                    logged(
                        2,
                        0,
                        SessionEvent::Asked {
                            turn: 1,
                            question: question(),
                        },
                    ),
                    logged(
                        3,
                        0,
                        SessionEvent::Asked {
                            turn: 1,
                            question: question(),
                        },
                    ),
                    logged(
                        4,
                        0,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "x".repeat(TAIL_WINDOW as usize * 2),
                            images: vec![],
                        },
                    ),
                    logged(
                        5,
                        0,
                        SessionEvent::Answered {
                            turn: 1,
                            answer: Some("yes".into()),
                            by: "test".into(),
                            reason: None,
                        },
                    ),
                ],
            )
            .unwrap();
        assert_eq!(
            manager.activity("questions").unwrap(),
            Some(SessionActivity::Waiting)
        );
        manager
            .append_events(
                &lease,
                &[logged(
                    6,
                    0,
                    SessionEvent::Answered {
                        turn: 1,
                        answer: None,
                        by: "test".into(),
                        reason: None,
                    },
                )],
            )
            .unwrap();
        assert_eq!(
            manager.activity("questions").unwrap(),
            Some(SessionActivity::Running)
        );
    }

    #[test]
    fn probing_a_lease_never_keeps_a_runtime_from_taking_it() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s");
        assert!(manager.lease_is_held("s").unwrap());
        drop(lease);
        assert!(!manager.lease_is_held("s").unwrap());
        let again = manager.acquire_lease("s").unwrap();
        assert!(manager.lease_is_held("s").unwrap());
        drop(again);
    }

    /// A log of `turns` turns, of every fact that says something to the model or
    /// about how the rest is shown, in orders a run can leave them in.
    fn any_log(roll: &mut impl FnMut(u64) -> u64, turns: u64) -> Vec<LoggedEvent> {
        let mut log: Vec<LoggedEvent> = Vec::new();
        let picture = || atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: "AA==".into(),
        };
        for turn in 1..=turns {
            let mut say = |event| log.push(logged(log.len() as u64 + 1, 0, event));
            let note = |roll: &mut dyn FnMut(u64) -> u64| {
                let origin = match roll(7) {
                    0 | 1 => InjectionOrigin::Memory,
                    2 => InjectionOrigin::CompactionSummary,
                    3 => InjectionOrigin::Skill { name: "k".into() },
                    4 => InjectionOrigin::TeamNote { member: "m".into() },
                    5 => InjectionOrigin::Peer {
                        from: "m".into(),
                        source_turn: None,
                        outside: false,
                    },
                    _ => InjectionOrigin::Reminder,
                };
                let text = match origin {
                    InjectionOrigin::Memory => format!("{MEMORY_INJECTION_HEADER}\n{}", roll(3)),
                    _ => format!("note {}", roll(3)),
                };
                SessionEvent::Injected { turn, text, origin }
            };
            if roll(4) == 0 {
                say(note(roll));
            }
            say(SessionEvent::TurnStart { turn });
            if roll(8) > 0 {
                say(SessionEvent::UserMessage {
                    turn,
                    text: format!("ask {}", roll(4)),
                    images: (0..roll(5) / 4).map(|_| picture()).collect(),
                });
            }
            for round in 1..=roll(3) as u32 {
                let calls: Vec<String> = (0..roll(3)).map(|n| format!("c{n}")).collect();
                say(SessionEvent::AssistantMessage {
                    turn,
                    round,
                    text: format!("say {}", roll(4)),
                    reasoning: String::new(),
                    tool_calls: calls
                        .iter()
                        .map(|id| atomcode_kernel::tool::ToolCall {
                            id: id.clone(),
                            name: "bash".into(),
                            arguments: "{}".into(),
                        })
                        .collect(),
                    reasoning_blocks: vec![],
                    meta: None,
                });
                for call_id in calls {
                    if roll(5) == 0 {
                        say(note(roll));
                    }
                    // Now and then one never came back.
                    if roll(8) > 0 {
                        say(SessionEvent::ToolResultLogged {
                            turn,
                            round,
                            call_id,
                            content: format!("out {}", roll(4)).repeat(200),
                            is_error: false,
                            images: (0..roll(4) / 3).map(|_| picture()).collect(),
                        });
                    }
                }
            }
            let said: Vec<SeqNo> = log
                .iter()
                .filter(|e| {
                    matches!(
                        e.event,
                        SessionEvent::UserMessage { .. } | SessionEvent::AssistantMessage { .. }
                    )
                })
                .map(|e| e.seq)
                .collect();
            let so_far = log.len() as u64;
            let mut say = |event| log.push(logged(log.len() as u64 + 1, 0, event));
            match roll(14) {
                0 => say(SessionEvent::Compacted {
                    turn,
                    through: roll(so_far) + 1,
                    summary: format!("summary {}", roll(3)),
                    from: roll(2) * roll(4),
                }),
                1 => say(SessionEvent::ToolResultsStubbed {
                    turn,
                    through: roll(so_far) + 1,
                }),
                2 if !said.is_empty() => say(SessionEvent::MessagesRewritten {
                    turn,
                    texts: vec![atomcode_kernel::session::RewrittenText {
                        seq: said[roll(said.len() as u64) as usize],
                        text: "rewritten".into(),
                    }],
                }),
                3 if !said.is_empty() => say(SessionEvent::ContextRetention {
                    turn,
                    source: said[roll(said.len() as u64) as usize],
                    active: roll(4) > 0,
                    bytes: 0,
                    sha256: String::new(),
                }),
                4 => say(SessionEvent::Rewound {
                    turn,
                    to: roll(so_far) + 1,
                    scope: RewindScope::Conversation,
                }),
                5 | 6 => say(SessionEvent::Interrupted {
                    turn,
                    undone: roll(2) == 0,
                }),
                7 => say(SessionEvent::PartialReply {
                    turn,
                    round: 9,
                    text: "half".into(),
                    reasoning: String::new(),
                }),
                _ => {}
            }
            if roll(6) > 0 {
                say(SessionEvent::TurnEnd {
                    turn,
                    stop: atomcode_kernel::event::StopReason::Stopped,
                    error: None,
                });
            }
        }
        log
    }

    fn dice(seed: u64) -> impl FnMut(u64) -> u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        move |sides| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 16) % sides
        }
    }

    /// What a cut leaves, read off one projection, is what projecting the log
    /// with that cut in it says.
    #[test]
    fn a_cut_leaves_what_projecting_it_would() {
        let (mut asked, mut projected) = (0, 0);
        for seed in 1..=600 {
            let mut roll = dice(seed);
            let turns = roll(9) + 1;
            let log = any_log(&mut roll, turns);
            let next = log.len() as u64 + 1;
            let wanted = as_compared(&derive_messages_with_meta(&log[..roll(next) as usize]));
            let anew = |event: SessionEvent| {
                let mut log = log.clone();
                log.push(logged(next, 0, event));
                as_compared(&derive_messages_with_meta(&log))
            };
            let check = |left: Left<'_>, event: SessionEvent| {
                let anew = anew(event.clone());
                let read: Vec<Message> = left
                    .kept
                    .iter()
                    .map(|&place| left.base.projection.messages[place].message.clone())
                    .collect();
                assert_eq!(read, anew, "seed {seed}, {event:?}, {log:#?}");
                assert_eq!(left.is(&wanted), anew == wanted, "seed {seed}, {event:?}");
                assert_eq!(
                    left.begins(&wanted, left.len()),
                    wanted.starts_with(&anew),
                    "seed {seed}, {event:?}"
                );
            };
            let rewound = |to| SessionEvent::Rewound {
                turn: turns,
                to,
                scope: RewindScope::Conversation,
            };
            let compacted = |to: SeqNo| SessionEvent::Compacted {
                turn: turns,
                through: to - 1,
                summary: "S".into(),
                from: 0,
            };
            let mut cuts = Cuts::new(&log);
            for to in (1..next).rev() {
                check(cuts.taken_back_to(to, rewound(to), &wanted), rewound(to));
            }
            cuts.forget();
            for to in (1..next).rev() {
                check(
                    cuts.folded_before(to, 1, &compacted, &wanted),
                    compacted(to),
                );
            }
            asked += 2 * (next - 1);
            projected += cuts.projected as u64;
        }
        assert!(projected < asked, "every cut was projected");
    }

    /// Looking for where a long conversation is taken back to, or folded, does
    /// not project all of it for every turn it has.
    #[test]
    fn a_long_log_is_not_projected_for_every_turn() {
        let log: Vec<LoggedEvent> = (1..=200)
            .flat_map(|turn| {
                [
                    SessionEvent::TurnStart { turn },
                    SessionEvent::UserMessage {
                        turn,
                        text: format!("ask {turn}"),
                        images: vec![],
                    },
                    SessionEvent::AssistantMessage {
                        turn,
                        round: 1,
                        text: format!("say {turn}"),
                        reasoning: String::new(),
                        tool_calls: vec![],
                        reasoning_blocks: vec![],
                        meta: None,
                    },
                ]
            })
            .zip(1..)
            .map(|(event, seq)| logged(seq, 0, event))
            .collect();
        let all = derive_messages_with_meta(&log);
        let mut summary = Message::system("S");
        summary.synthetic = true;
        let folded: Vec<Message> = [summary].into_iter().chain(all[6..].to_vec()).collect();
        for (target, is_it) in [(all[..6].to_vec(), "rewound"), (folded, "compacted")] {
            let mut cuts = Cuts::new(&log);
            let change = events_to_undo_trying(&mut cuts, &log, &target, &[]);
            match (&change[..], is_it) {
                ([SessionEvent::Rewound { to: 10, .. }], "rewound") => {}
                ([SessionEvent::Compacted { through: 9, .. }], "compacted") => {}
                _ => panic!("{is_it}: {change:?}"),
            }
            assert!(cuts.projected <= 2, "{is_it}: {} times", cuts.projected);
        }
    }

    fn one_turn(turn: u64, first: SeqNo, text: &str) -> [LoggedEvent; 2] {
        [
            logged(first, 0, SessionEvent::TurnStart { turn }),
            logged(
                first + 1,
                0,
                SessionEvent::UserMessage {
                    turn,
                    text: text.into(),
                    images: vec![],
                },
            ),
        ]
    }

    /// Reading a log takes as long as it is large. A rename does not wait for
    /// it, and the session read is the renamed one, not half of each.
    #[test]
    fn a_rename_does_not_wait_for_a_log_being_read() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager
            .append_events(&lease, &one_turn(1, 1, "hello"))
            .unwrap();
        let pause = manager.pause_next_log_read();
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| manager.load_native_session("s1"));
            pause.wait_until_read();
            let renamed = manager.update_meta("s1", |meta| meta.name = "renamed".into());
            pause.resume();
            renamed.unwrap();
            let read = reader.join().unwrap().unwrap();
            assert_eq!(read.meta.name, "renamed");
            assert_eq!(read.snapshot.messages.len(), 1);
        });
    }

    /// Nor for a change to the conversation being worked out. One worked out
    /// against a log that has grown since is worked out again, and what was
    /// written beside the log meanwhile stays.
    #[test]
    fn a_change_is_planned_again_when_the_log_grew() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        manager
            .append_events(&lease, &one_turn(1, 1, "first"))
            .unwrap();
        let pause = manager.pause_next_log_read();
        std::thread::scope(|scope| {
            let change = scope.spawn(|| {
                let mut planned = 0;
                let done = manager.commit_event_change(
                    &lease,
                    |log| {
                        planned += 1;
                        let plan = log.plan_conversation_change(&[], &[], 7);
                        Ok((plan.message_count(), plan.change))
                    },
                    |count, meta, _| {
                        meta.message_count = count;
                        Ok(())
                    },
                );
                (planned, done)
            });
            pause.wait_until_read();
            let renamed = manager.update_meta("s1", |meta| {
                meta.name = "renamed".into();
                meta.message_count = 9;
            });
            let grew = manager.append_events(&lease, &one_turn(2, 3, "second"));
            pause.resume();
            renamed.unwrap();
            grew.unwrap();
            let (planned, done) = change.join().unwrap();
            done.unwrap();
            assert_eq!(planned, 2);
        });
        let read = manager.load_native_session("s1").unwrap();
        assert!(read.snapshot.messages.is_empty());
        assert_eq!(read.meta.message_count, 0);
        assert_eq!(read.meta.name, "renamed");
        let seqs: Vec<SeqNo> = manager
            .load_events("s1")
            .unwrap()
            .iter()
            .map(|logged| logged.seq)
            .collect();
        assert_eq!(seqs, [1, 2, 3, 4, 5]);
    }

    /// A log that keeps growing is in the end read where nothing else commits.
    #[test]
    fn a_change_to_a_log_that_never_rests_still_lands() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        let mut planned = 0;
        manager
            .commit_event_change(
                &lease,
                |log| {
                    planned += 1;
                    let next = log.events.len() as SeqNo + 1;
                    manager.append_events(&lease, &one_turn(planned, next, "more"))?;
                    Ok(((), Vec::new()))
                },
                |(), meta, _| {
                    meta.turn_count = 5;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(planned, 4);
        assert_eq!(manager.read_meta("s1").unwrap().turn_count, 5);
    }

    /// What an extension put in is written under the metadata lock, for the
    /// index names the version that reads it. A change that holds the lock
    /// already does not wait for itself.
    #[test]
    fn a_change_can_put_back_what_an_extension_injected() {
        let (_dir, manager) = store();
        let lease = created(&manager, "s1");
        let note = SessionEvent::Injected {
            turn: 1,
            text: "note".into(),
            origin: InjectionOrigin::Extension {
                namespace: "ext".into(),
                id: "one".into(),
                source: serde_json::json!({}),
            },
        };
        manager
            .commit_event_change(
                &lease,
                |_| Ok(((), vec![logged(1, 0, note.clone())])),
                |(), _, _| Ok(()),
            )
            .unwrap();
        assert_eq!(manager.load_events("s1").unwrap()[0].event, note);
        assert_eq!(
            manager.read_meta("s1").unwrap().format_version,
            atomcode_kernel::session::EXTENSION_FACT_FORMAT_VERSION
        );
    }
}
