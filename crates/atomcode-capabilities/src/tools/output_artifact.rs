//! Content-addressed storage for full tool outputs — large blobs indexed by
//! sha256 hash, one directory per session. Conversation carries only previews;
//! full outputs live on disk, deduplicated by content.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// 16 lowercase hex chars of sha256 — deterministic content id (dedup + cache-safe).
pub fn artifact_id(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(16);
    for b in &digest[..8] {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn is_valid_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Content-addressed store for full tool outputs, one directory per session.
pub struct ArtifactStore {
    dir: PathBuf,
}

/// Resolve a host-owned optional store when a call/schema is built, not at mount.
pub type ArtifactStoreProvider = Arc<dyn Fn() -> Option<Arc<ArtifactStore>> + Send + Sync>;

/// Where a capture goes when the configured store cannot be written. Content-addressed
/// and process-independent, so an id printed in one turn still resolves in the next —
/// and `get` consults it on a miss.
fn fallback_dir() -> PathBuf {
    std::env::temp_dir().join("atomcode-artifacts")
}

impl ArtifactStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Also repairs a missing sentinel on dedup hits and input-only stores.
    fn prepare_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        crate::gitignore_sentinel::ensure_gitignore_sentinel(&self.dir)
    }

    pub fn put(&self, bytes: &[u8]) -> std::io::Result<String> {
        let id = artifact_id(bytes);
        let path = self.dir.join(&id);
        self.prepare_dir()?;
        if path.exists() {
            // Named again now, so it is kept for as long as one written now.
            let _ = std::fs::File::options()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_modified(std::time::SystemTime::now()));
        } else {
            // Concurrent jobs can produce identical segments. Give each
            // writer its own sibling so a second writer cannot truncate
            // a file the first writer has already published.
            use std::io::Write;
            let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
            tmp.write_all(bytes)?;
            tmp.persist(&path).map_err(|err| err.error)?;
        }
        Ok(id)
    }

    pub fn get(&self, id: &str, offset: usize, limit: usize) -> std::io::Result<Option<Vec<u8>>> {
        if !is_valid_id(id) {
            return Ok(None);
        }
        // A long report is fetched page by page. Read only that range
        // instead of allocating and reading the entire file on every page.
        let read_page = |path| -> std::io::Result<Vec<u8>> {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(path)?;
            file.seek(SeekFrom::Start((offset as u64).min(file.metadata()?.len())))?;
            let mut bytes = Vec::new();
            file.take(limit as u64).read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        let bytes = match read_page(self.dir.join(id)) {
            Ok(b) => b,
            // A configured store that is unwritable (or not even a directory) spilled
            // this capture to `fallback_dir`; an id we handed out must still resolve.
            Err(primary) => match read_page(fallback_dir().join(id)) {
                Ok(b) => b,
                Err(_) if primary.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(primary),
            },
        };
        Ok(Some(bytes))
    }

    /// Keep input grants separate across sessions, even when output storage is
    /// shared by the project. Hash the scope so it can never become a path.
    pub fn scoped_inputs(&self, scope: &str) -> Self {
        Self::new(
            self.dir
                .join("input-sessions")
                .join(format!("{:x}", Sha256::digest(scope.as_bytes()))),
        )
    }

    /// Query records are readable by their own team after resume, and never
    /// double as input grants for patch execution.
    pub fn team_evidence(&self, lead: &str, member: &str) -> Self {
        let mut hash = Sha256::new();
        hash.update((lead.len() as u64).to_be_bytes());
        hash.update(lead.as_bytes());
        hash.update(member.as_bytes());
        Self::new(
            self.dir
                .join("team-evidence")
                .join(format!("{:x}", hash.finalize())),
        )
    }

    /// The id [`Self::put_input`] files `bytes` under: their full SHA-256.
    pub fn input_id(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    /// Immutable input records use full SHA-256 and a separate namespace. They
    /// cannot be fetched as ordinary model-visible output artifacts.
    pub fn put_input(&self, bytes: &[u8]) -> std::io::Result<String> {
        self.prepare_dir()?;
        let id = Self::input_id(bytes);
        let dir = self.dir.join("inputs");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(&id);
        match crate::create_once::write_new(&path, bytes) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                #[cfg(target_os = "macos")]
                let _guard = crate::create_once::read_guard(&dir)?;
                let meta = std::fs::symlink_metadata(&path)?;
                if !meta.is_file()
                    || meta.len() != bytes.len() as u64
                    || std::fs::read(&path)? != bytes
                {
                    return Err(std::io::Error::other(
                        "input artifact hash collision or corruption",
                    ));
                }
            }
            Err(e) => return Err(e),
        }
        Ok(id)
    }

    pub fn get_input(&self, id: &str) -> std::io::Result<Vec<u8>> {
        if id.len() != 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Err(std::io::Error::other("invalid input artifact id"));
        }
        let dir = self.dir.join("inputs");
        #[cfg(target_os = "macos")]
        let _guard = crate::create_once::read_guard(&dir)?;
        let path = dir.join(id);
        let meta = std::fs::symlink_metadata(&path)?;
        if !meta.is_file() {
            return Err(std::io::Error::other(
                "input artifact must be a regular file",
            ));
        }
        if meta.len() > 64 * 1024 * 1024 {
            return Err(std::io::Error::other("input artifact too large"));
        }
        let bytes = std::fs::read(path)?;
        if format!("{:x}", Sha256::digest(&bytes)) != id {
            return Err(std::io::Error::other(
                "input artifact integrity check failed",
            ));
        }
        Ok(bytes)
    }

    /// Byte length of a stored artifact — an O(1) `metadata` stat, so the fetch
    /// pagination hint doesn't re-read the whole (≤4 MiB) blob just for its size.
    /// `Ok(None)` for a missing file or an id that isn't `[0-9a-f]{16}`.
    pub fn size(&self, id: &str) -> std::io::Result<Option<u64>> {
        if !is_valid_id(id) {
            return Ok(None);
        }
        match std::fs::metadata(self.dir.join(id)) {
            Ok(m) => Ok(Some(m.len())),
            // Mirror `get`: a capture that spilled to the temp store must report its real
            // length, otherwise the fetch hint reads "showing bytes 0–0 of 0".
            Err(primary) => match std::fs::metadata(fallback_dir().join(id)) {
                Ok(m) => Ok(Some(m.len())),
                Err(_) if primary.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err(primary),
            },
        }
    }
}

/// What [`ArtifactStore::prune`] leaves. The store is the project's, not a
/// session's, so deleting sessions never emptied it: a project worked in every day
/// grew by gigabytes a month.
#[derive(Clone, Copy, Debug)]
pub struct ArtifactRetention {
    /// Older ones go, whatever the total.
    pub max_age: Duration,
    /// Oldest first until the store is under this.
    pub max_total_bytes: u64,
    /// Never younger than this: a session running now may name them again.
    pub min_age: Duration,
}

impl Default for ArtifactRetention {
    fn default() -> Self {
        Self {
            max_age: Duration::from_secs(30 * 24 * 60 * 60),
            max_total_bytes: 512 * 1024 * 1024,
            min_age: Duration::from_secs(24 * 60 * 60),
        }
    }
}

impl ArtifactStore {
    /// Remove what is older than the retention allows, then the oldest until the
    /// store is small enough; returns the bytes removed. An output that is gone reads
    /// as not found, which `fetch_output` already says.
    pub fn prune(&self, keep: &ArtifactRetention) -> u64 {
        let mut files = Vec::new();
        collect(&self.dir, 0, &mut files);
        files.sort_by_key(|(age, ..)| std::cmp::Reverse(*age));
        let mut total: u64 = files.iter().map(|(_, bytes, _)| bytes).sum();
        let mut removed = 0;
        for (age, bytes, path) in files {
            if age < keep.min_age || (age <= keep.max_age && total <= keep.max_total_bytes) {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(bytes);
                removed += bytes;
            }
        }
        removed
    }

    /// [`prune`](Self::prune) this store and the shared fallback, off the caller's
    /// thread and once a day for each directory: a daemon opens sessions for weeks.
    pub fn prune_in_background(&self) {
        type Pruned = Vec<(PathBuf, std::time::Instant)>;
        const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
        static PRUNED: std::sync::Mutex<Pruned> = std::sync::Mutex::new(Vec::new());
        for dir in [self.dir.clone(), fallback_dir()] {
            {
                let mut pruned = PRUNED.lock().unwrap_or_else(|error| error.into_inner());
                if pruned
                    .iter()
                    .any(|(done, at)| *done == dir && at.elapsed() < EVERY)
                {
                    continue;
                }
                pruned.retain(|(done, _)| *done != dir);
                pruned.push((dir.clone(), std::time::Instant::now()));
            }
            let _ = std::thread::Builder::new()
                .name("artifact-retention".into())
                .spawn(move || {
                    let removed = Self::new(&dir).prune(&ArtifactRetention::default());
                    if removed > 0 {
                        tracing::info!(dir = %dir.display(), removed_bytes = removed, "pruned stored tool outputs");
                    }
                });
        }
    }
}

/// Only hash-named store files (including older `.tmp` siblings), here and
/// in the directories the store makes. Ignore in-flight unique temp files.
fn collect(dir: &Path, depth: usize, files: &mut Vec<(Duration, u64, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let (Ok(kind), name) = (entry.file_type(), entry.file_name()) else {
            continue;
        };
        let name = name.to_string_lossy();
        let hash = |name: &str| {
            matches!(name.len(), 16 | 64) && name.bytes().all(|b| b.is_ascii_hexdigit())
        };
        if kind.is_dir() {
            let ours = matches!(&*name, "inputs" | "input-sessions" | "team-evidence");
            if depth < 4 && (ours || hash(&name)) {
                collect(&entry.path(), depth + 1, files);
            }
        } else if kind.is_file() && hash(name.strip_suffix(".tmp").unwrap_or(&name)) {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let age = metadata
                .modified()
                .ok()
                .and_then(|at| at.elapsed().ok())
                .unwrap_or_default();
            files.push((age, metadata.len(), entry.path()));
        }
    }
}

pub const THRESHOLD_BYTES: usize = 50 * 1024;

pub(crate) fn shell_preview_lines(
    requested: Option<u64>,
    available: bool,
) -> Result<Option<usize>, String> {
    match requested {
        None => Ok(None),
        Some(_) if !available => {
            Err("output_tail_lines requires a configured output artifact store".into())
        }
        Some(lines @ 1..=2000) => Ok(Some(lines as usize)),
        Some(_) => Err("output_tail_lines must be between 1 and 2000".into()),
    }
}

pub(crate) fn add_shell_preview_schema(schema: &mut serde_json::Value) {
    schema["properties"]["output_tail_lines"] = serde_json::json!({
        "type": "integer", "minimum": 1, "maximum": 2000,
        "description": "Show only the last N lines, with the real exit status"
    });
}
/// Stable prefix embedded in a conversation-visible result when the complete
/// tool output was replaced by an artifact-backed head/tail preview.
pub const ARTIFACT_TRUNCATION_MARKER_PREFIX: &str = "[atomcode: output truncated";
/// Head/tail kept inline when an oversized result is spilled. HEAD-HEAVY on purpose:
/// the START of a command's output (a diff header, an error's first frames, a log's
/// opening) is usually the more useful half, so the head gets the larger share while a
/// smaller tail preserves a trailing error/summary line. Sized to the ~50 KB peer
/// baseline (the previous 16 KB / 4 KB was ~3× tighter than comparable agents, which is
/// what forced the model to keep working around "output truncated" on ordinary diffs /
/// logs). `THRESHOLD_BYTES` stays above `HEAD + TAIL` so a truncated result always
/// shrinks below the original.
const PREVIEW_HEAD: usize = 32 * 1024;
const PREVIEW_TAIL: usize = 12 * 1024;
/// Rows of passed tests shorter than this stay: the line that says they were left
/// out is some 250 bytes itself.
const PASSES_WORTH_SAVING: usize = 1024;
pub(crate) const MAX_ARTIFACT_BYTES: usize = 4 * 1024 * 1024;

/// Override the spill threshold. Data-dense scenarios (financial reports,
/// whole-market scans) truncate constantly at the 50 KB default; this lets an
/// operator raise it without a rebuild. Default is [`THRESHOLD_BYTES`] to the
/// byte. (Feedback B11.)
const THRESHOLD_ENV: &str = "ATOMCODE_TOOL_OUTPUT_THRESHOLD_BYTES";

/// The spill threshold to use: `ATOMCODE_TOOL_OUTPUT_THRESHOLD_BYTES`, else the
/// configured value (`[tools.output] threshold_bytes`), else the default. The
/// environment wins so an operator can override a file without editing it; the
/// file exists for a process that cannot be given an environment, such as a
/// daemon an editor extension starts. Pure over its inputs so it is testable
/// without touching process env.
///
/// Clamped to `[HEAD + TAIL + marker, MAX_ARTIFACT_BYTES]`:
/// - **Floor** — the preview is head + tail + a ~few-hundred-byte marker, so a
///   threshold below that could make a "truncated" result *larger* than the
///   original (breaking the whole point of spilling); the 1 KiB slack covers the
///   marker with room to spare.
/// - **Ceiling** — never above the artifact ceiling, or a result between the
///   ceiling and an over-large threshold would reach the model *whole* and blow
///   the context (the exact failure `MAX_ARTIFACT_BYTES` exists to prevent).
///
/// A bad/empty value falls back to the default rather than erroring — a typo in
/// an env var must not make every tool output either truncate at 0 or never.
fn resolve_threshold(env_val: Option<&str>, configured: Option<usize>) -> usize {
    const FLOOR: usize = PREVIEW_HEAD + PREVIEW_TAIL + 1024;
    env_val
        .and_then(|v| v.trim().parse::<usize>().ok())
        .or(configured)
        .map(|v| v.clamp(FLOOR, MAX_ARTIFACT_BYTES))
        .unwrap_or(THRESHOLD_BYTES)
}

/// Largest char-boundary index ≤ n.
fn head_boundary(s: &str, n: usize) -> usize {
    let mut i = n.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Smallest char-boundary index ≥ (len - n).
fn tail_start(s: &str, n: usize) -> usize {
    let mut i = s.len().saturating_sub(n);
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// The opening of a truncation marker: what is shown, what is NOT, and that
/// nothing in the missing range may be used.
///
/// Said as a byte range rather than left for the model to work out from "first
/// N + last M bytes". A preview of structured output (JSON, a table) cut in two
/// reads as one broken document, and a model that does not see it is missing a
/// stretch fills the stretch in: in a financial deployment on 5.1.0 an answer
/// quoted three figures, credited to the tool, that appeared in none of its
/// results. The marker ends at the first `]` after its prefix (see
/// `next_prompt_suggestion`), so none may appear before the end.
///
/// It ends by saying whether the tail opens on a whole line: the tail starts at
/// a byte offset, and a reader of line-structured output (an edit's diff) would
/// otherwise have to guess whether its first line was cut.
fn missing_range(total: usize, head_end: usize, tail_begin: usize, tail_mid_line: bool) -> String {
    format!(
        "{ARTIFACT_TRUNCATION_MARKER_PREFIX} — {total} bytes total. Shown: bytes 0–{head_end} and \
{tail_begin}–{total}. NOT shown: bytes {head_end}–{tail_begin} ({} bytes) — do not quote, total or infer \
any value from that range until you have read it. {}",
        tail_begin - head_end,
        if tail_mid_line {
            TAIL_STARTS_MID_LINE
        } else {
            TAIL_STARTS_AT_LINE
        }
    )
}

/// How a spill marker ends: the kept tail opens partway through a line, or on
/// a whole one. Neither may contain `]` (see [`missing_range`]).
pub const TAIL_STARTS_MID_LINE: &str = "The tail starts mid-line.";
pub const TAIL_STARTS_AT_LINE: &str = "The tail starts at a line.";

/// For a spill marker line, whether the tail after it starts mid-line; `None`
/// when `line` is not a marker. A marker written before markers said so is
/// read as mid-line, the reading every reader used then.
pub fn spill_tail_starts_mid_line(line: &str) -> Option<bool> {
    line.starts_with(ARTIFACT_TRUNCATION_MARKER_PREFIX)
        .then(|| !line.contains(TAIL_STARTS_AT_LINE))
}

/// The message for a capture that could not be saved anywhere. Both errors are
/// named: the bare "(could not be saved.)" it replaces left the reader unable to
/// tell a full disk from a permission problem, which is why the smoke run could
/// not explain why `fetch_output` had no id to read.
fn both_failed_message(primary: &std::io::Error, fallback: &std::io::Error) -> String {
    format!(
        "Full captured result unavailable — could not be saved: primary store error: {primary}; \
fallback store error: {fallback}."
    )
}

pub(super) enum BackgroundScope {
    Increment,
    Whole,
    Prefix,
}

pub struct ArtifactMiddleware {
    pub(super) store: Arc<ArtifactStore>,
    /// `[tools.output] threshold_bytes`, when the deployment set one.
    threshold: Option<usize>,
}

impl ArtifactMiddleware {
    /// Save a full capture, preferring the configured store and falling back to the
    /// shared temp store. `Err` means neither could write and carries BOTH reasons:
    /// the caller inlines the range away, but the reader learns why instead of seeing
    /// a bare "(could not be saved)".
    fn save_capture(&self, bytes: &[u8]) -> Result<(String, Option<std::io::Error>), String> {
        match self.store.put(bytes) {
            Ok(id) => Ok((id, None)),
            Err(primary) => match ArtifactStore::new(fallback_dir()).put(bytes) {
                Ok(id) => Ok((id, Some(primary))),
                Err(fallback) => Err(both_failed_message(&primary, &fallback)),
            },
        }
    }

    /// A running poll owns just its missed increment. The terminal poll
    /// publishes the whole job, including previously delivered increments,
    /// without replaying those increments into the conversation.
    pub(super) fn background_preview(
        &self,
        full: &str,
        increment: &str,
        scope: BackgroundScope,
        lines: Option<usize>,
        status: &str,
    ) -> String {
        use std::fmt::Write;
        let label = match scope {
            BackgroundScope::Whole => "whole job",
            BackgroundScope::Increment => "this poll only",
            BackgroundScope::Prefix => {
                "partial job, first 16 MiB only. There may be a gap before the retained tail"
            }
        };
        let mut marker = format!(
            "{ARTIFACT_TRUNCATION_MARKER_PREFIX} — tail preview, {label}. {} bytes. ",
            full.len()
        );
        let mut save = |name: &str, bytes: &[u8]| match self.save_capture(bytes) {
            Ok((id, fallback)) => {
                let temporary = if fallback.is_some() { "temporary " } else { "" };
                let _ = write!(marker, "{name} ({temporary}artifact {id}): fetch_output(artifact_id=\"{id}\", offset=0, limit={FETCH_MAX_LIMIT}). ");
            }
            Err(reason) => {
                let _ = write!(marker, "{name} unavailable. {reason} ");
            }
        };
        let mut start = 0;
        let mut part = 1;
        while start < full.len() {
            let end = start + head_boundary(&full[start..], MAX_ARTIFACT_BYTES);
            save(
                &format!("Part {part}, bytes {start}–{end}"),
                &full.as_bytes()[start..end],
            );
            start = end;
            part += 1;
        }
        let body = increment.trim_end_matches('\n');
        let from = lines
            .and_then(|n| body.rmatch_indices('\n').nth(n - 1))
            .map_or(0, |(i, _)| i + 1);
        let tail = &body[from.max(tail_start(body, PREVIEW_TAIL))..];
        // When the spool has filled, the final unread bytes may only exist in
        // the live tail. Do not discard those bytes when shortening the preview.
        if matches!(scope, BackgroundScope::Prefix) && tail.len() < body.len() {
            save(
                "Retained tail (may overlap the prefix)",
                increment.as_bytes(),
            );
        }
        marker.push_str("Read the omitted evidence before reporting conclusions. Follow each page's next offset within its part. If evidence is missing, report the gap.]\n");
        if !tail.is_empty() {
            marker.push_str(tail);
            marker.push('\n');
        }
        marker.push_str(status);
        marker
    }

    /// A caller-requested shell preview. Only presentation changes; the caller
    /// supplies the status from its process result, never from output text.
    pub(crate) fn shell_tail(
        &self,
        result: &mut atomcode_kernel::tool::ToolResult,
        lines: usize,
        status: &str,
        status_in_body: bool,
        notice: &str,
    ) {
        let captured = result.content.trim_end_matches('\n');
        let body = if status_in_body {
            captured
                .strip_suffix(status)
                .map(|s| s.trim_end_matches('\n'))
                .unwrap_or(captured)
        } else {
            captured
        };
        let line_start = body
            .rmatch_indices('\n')
            .nth(lines - 1)
            .map_or(0, |(i, _)| i + 1);
        let start = line_start.max(tail_start(body, PREVIEW_TAIL));
        if start > 0 {
            let capture = if result.content.len() > MAX_ARTIFACT_BYTES {
                format!("Full captured result unavailable (exceeds {MAX_ARTIFACT_BYTES}-byte artifact ceiling).")
            } else {
                match self.save_capture(result.content.as_bytes()) {
                    Ok((id, None)) => format!("Full captured result saved as artifact {id}; before summarizing, read missing evidence with fetch_output(artifact_id=\"{id}\", offset=0, limit={FETCH_MAX_LIMIT})."),
                    Ok((id, Some(primary))) => format!(
                        "Full captured result saved as a TEMPORARY artifact {id} (primary store failed: {primary}); read it with fetch_output(artifact_id=\"{id}\") in this session."
                    ),
                    Err(reason) => reason,
                }
            };
            result.content = format!(
                "{notice}{ARTIFACT_TRUNCATION_MARKER_PREFIX} — tail preview; earlier bytes 0–{start} omitted. {capture}]\n{}",
                &body[start..],
            );
        }
        if !result.content.ends_with(status) {
            if !result.content.ends_with('\n') {
                result.content.push('\n');
            }
            result.content.push_str(status);
        }
    }

    pub fn new(store: Arc<ArtifactStore>) -> Self {
        Self {
            store,
            threshold: None,
        }
    }

    /// Spill above `threshold` bytes rather than the default; see
    /// [`resolve_threshold`] for how it ranks against the environment.
    pub fn with_threshold(mut self, threshold: Option<usize>) -> Self {
        self.threshold = threshold;
        self
    }

    fn threshold_bytes(&self) -> usize {
        resolve_threshold(std::env::var(THRESHOLD_ENV).ok().as_deref(), self.threshold)
    }
}

impl ArtifactMiddleware {
    /// Keep a test run whole but for the rows of the tests that passed, whatever
    /// its length. In a long one, a head and a tail would be mostly those rows and
    /// could leave out the failure. Nothing changes unless the full output was
    /// saved and leaving the rows out is worth the line that says so.
    fn leave_out_passed_tests(&self, result: &mut atomcode_kernel::tool::ToolResult) -> bool {
        let full = &result.content;
        if full.len() > MAX_ARTIFACT_BYTES {
            return false;
        }
        let Some((rest, passed)) = super::passed_tests::without(full) else {
            return false;
        };
        if rest.len() > PREVIEW_HEAD + PREVIEW_TAIL || full.len() - rest.len() < PASSES_WORTH_SAVING
        {
            return false;
        }
        let Ok((id, fallback)) = self.save_capture(full.as_bytes()) else {
            return false;
        };
        let temporary = if fallback.is_some() { "temporary " } else { "" };
        result.content = format!(
            "{ARTIFACT_TRUNCATION_MARKER_PREFIX} — {} bytes total. The rows of {passed} passed tests are \
left out; everything else is below. Full output saved as {temporary}artifact {id}: \
fetch_output(artifact_id=\"{id}\", offset=0, limit={FETCH_MAX_LIMIT}).]\n{rest}",
            full.len()
        );
        true
    }

    /// Spill an oversized result to the store and leave head+tail inline.
    ///
    /// The judgement, with no opinion about how it is delivered — the kernel
    /// `ToolMiddleware::after` below wears one shell, a harness `tools/execute`
    /// listener wears the other, and both call this. `self_bounds_output` is
    /// passed as a plain bool rather than the resolved tool so neither shell has
    /// to agree with the other about how a tool is looked up.
    pub async fn spill(
        &self,
        result: &mut atomcode_kernel::tool::ToolResult,
        self_bounds_output: bool,
    ) {
        // A tool that bounds and structures its own output (e.g. `read_file`: self-capped,
        // 1-based line numbers, pagination) must reach the model WHOLE — head/tail
        // truncation would corrupt it. Read the contract off the resolved tool, so this is
        // robust even if an earlier `before` short-circuited the chain with `Allow`.
        if self_bounds_output {
            return;
        }
        let total = result.content.len();
        if self.leave_out_passed_tests(result) || total <= self.threshold_bytes() {
            return;
        }
        let head_end = head_boundary(&result.content, PREVIEW_HEAD);
        let tail_begin = tail_start(&result.content, PREVIEW_TAIL);
        let head = &result.content[..head_end];
        let tail = &result.content[tail_begin..];
        let tail_mid_line = !matches!(
            result.content.as_bytes()[..tail_begin].last(),
            Some(b'\n' | b'\r')
        );
        let missing = missing_range(total, head_end, tail_begin, tail_mid_line);

        if total > MAX_ARTIFACT_BYTES {
            // Too large to store; inline-truncate only.
            let marker = format!(
                "\n\n{missing} Full output unavailable (exceeds {MAX_ARTIFACT_BYTES}-byte artifact ceiling); \
re-run the tool call with narrower output to see that range.]\n\n"
            );
            result.content = format!("{head}{marker}{tail}");
            return;
        }

        let marker = match self.save_capture(result.content.as_bytes()) {
            Ok((id, None)) => format!(
                "\n\n{missing} Full output saved as artifact {id}; the missing range is {} part(s) of up to \
{FETCH_MAX_LIMIT} bytes. Before summarizing, read missing evidence. Read part 1: fetch_output(artifact_id=\"{id}\", offset={head_end}, limit={FETCH_MAX_LIMIT}).]\n\n",
                (tail_begin - head_end).div_ceil(FETCH_MAX_LIMIT).max(1),
            ),
            Ok((id, Some(primary))) => format!(
                "\n\n{missing} Full output saved as a TEMPORARY artifact {id} (primary store failed: {primary}); \
read part 1: fetch_output(artifact_id=\"{id}\", offset={head_end}, limit={FETCH_MAX_LIMIT}).]\n\n"
            ),
            Err(reason) => format!(
                "\n\n{missing} {reason} Re-run the tool call with narrower output to see that range.]\n\n"
            ),
        };
        result.content = format!("{head}{marker}{tail}");
    }
}

#[async_trait::async_trait]
impl atomcode_kernel::middleware::ToolMiddleware for ArtifactMiddleware {
    async fn after(
        &self,
        result: &mut atomcode_kernel::tool::ToolResult,
        tool: Option<&Arc<dyn atomcode_kernel::tool::Tool>>,
    ) -> atomcode_kernel::middleware::AfterOutcome {
        // Read the contract off the RESOLVED tool, so this is robust even if an
        // earlier `before` short-circuited the chain with `Allow`.
        self.spill(result, tool.is_some_and(|t| t.self_bounds_output()))
            .await;
        atomcode_kernel::middleware::AfterOutcome::Proceed
    }
}

#[cfg(test)]
mod tests {
    /// Old outputs go, then the oldest until the store is small enough; never one of
    /// today, and never a file the store did not make.
    #[test]
    fn stored_outputs_are_pruned_by_age_and_then_by_size() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let store = ArtifactStore::new(dir.path().join("artifacts"));
        let day = Duration::from_secs(24 * 60 * 60);
        let aged = |path: &Path, days: u32| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - day * days)
                .unwrap();
        };
        let mut paths = Vec::new();
        for (index, days) in [40u32, 20, 10, 5, 0].into_iter().enumerate() {
            let id = store.put(&vec![index as u8; 1000]).unwrap();
            aged(&store.dir.join(&id), days);
            paths.push((id, days));
        }
        let input = store.scoped_inputs("s").put_input(&[7; 1000]).unwrap();
        let inputs = store.scoped_inputs("s").dir.join("inputs").join(&input);
        aged(&inputs, 40);
        let foreign = store.dir.join("notes.txt");
        std::fs::write(&foreign, "a person's").unwrap();
        aged(&foreign, 400);

        let removed = store.prune(&ArtifactRetention {
            max_age: day * 30,
            max_total_bytes: 3000,
            min_age: day,
        });
        assert_eq!(removed, 3000, "the two old ones, then the oldest left");
        let left: Vec<u32> = paths
            .iter()
            .filter(|(id, _)| store.size(id).unwrap().is_some())
            .map(|(_, days)| *days)
            .collect();
        assert_eq!(left, [10, 5, 0]);
        assert!(!inputs.exists());
        assert!(foreign.exists() && store.dir.join(".gitignore").exists());

        // Said again, one is as good as new; and today's stay over any limit.
        store.put(&vec![2; 1000]).unwrap();
        let removed = store.prune(&ArtifactRetention {
            max_age: day * 30,
            max_total_bytes: 0,
            min_age: day,
        });
        assert_eq!(removed, 1000, "only the one five days old");
        assert!(store.size(&paths[2].0).unwrap().is_some());
    }

    /// The same defect lived in `spill`: a failed store write inlined the missing
    /// range away with "(could not be saved)" — no id, no reason, no fallback.
    #[tokio::test]
    async fn spill_falls_back_to_a_readable_temp_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"not a dir").unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(blocked.join("artifacts")));
        let preview = super::ArtifactMiddleware::new(store.clone());
        let mut result = atomcode_kernel::tool::ToolResult {
            content: format!("{}\nlast\n", "x".repeat(super::THRESHOLD_BYTES + 10_000)),
            ..Default::default()
        };
        preview.spill(&mut result, false).await;
        assert!(
            result.content.contains("TEMPORARY artifact"),
            "must fall back instead of dropping the range: {}",
            &result.content[..400.min(result.content.len())]
        );
        let id = result
            .content
            .split("TEMPORARY artifact ")
            .nth(1)
            .and_then(|rest| rest.split([' ', '(']).next())
            .expect("the marker must carry an id")
            .to_string();
        assert!(
            store.get(&id, 0, 16).unwrap().is_some(),
            "an id we print must be readable"
        );
    }

    /// The smoke run saw `(could not be saved.)` for three different sizes with no
    /// id and no reason. A spill that cannot reach its configured directory must
    /// still hand the model a readable artifact, and must name the failure.
    #[test]
    fn primary_store_failure_falls_back_to_a_temp_artifact() {
        let d = tempfile::tempdir().unwrap();
        // A regular FILE where the store's parent directory must be → create_dir_all fails.
        let blocked = d.path().join("blocked");
        std::fs::write(&blocked, b"not a dir").unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(blocked.join("artifacts")));
        let preview = super::ArtifactMiddleware::new(store);
        let mut result = atomcode_kernel::tool::ToolResult {
            content: "first\nsecond\nthird\n[exit code 0]".into(),
            ..Default::default()
        };
        preview.shell_tail(
            &mut result,
            1,
            "[exit code 0]",
            true,
            "[atomcode: output truncated",
        );
        assert!(
            result.content.contains("TEMPORARY artifact"),
            "must fall back instead of giving up: {}",
            result.content
        );
        assert!(
            result.content.contains("primary store failed"),
            "must name the primary failure: {}",
            result.content
        );
    }

    /// The fallback id was unusable in practice: `get` only read the configured
    /// directory, so `fetch_output` answered "no longer available" for an id we had
    /// just handed out. An id we print must be readable.
    #[test]
    fn a_fallback_artifact_is_readable_through_the_primary_store() {
        let d = tempfile::tempdir().unwrap();
        let blocked = d.path().join("blocked");
        std::fs::write(&blocked, b"not a dir").unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(blocked.join("artifacts")));
        let preview = super::ArtifactMiddleware::new(store.clone());
        let mut result = atomcode_kernel::tool::ToolResult {
            content: "first\nsecond\nthird\n[exit code 0]".into(),
            ..Default::default()
        };
        preview.shell_tail(
            &mut result,
            1,
            "[exit code 0]",
            true,
            "[atomcode: output truncated",
        );
        assert!(
            result.content.contains("TEMPORARY artifact"),
            "{}",
            result.content
        );
        let id = result
            .content
            .split("TEMPORARY artifact ")
            .nth(1)
            .and_then(|rest| rest.split([' ', '(']).next())
            .expect("the message must carry an id")
            .to_string();
        let got = store.get(&id, 0, usize::MAX).unwrap();
        let got = got.unwrap_or_else(|| panic!("artifact {id} must be readable, got None"));
        assert!(
            String::from_utf8_lossy(&got).contains("second"),
            "wrong bytes"
        );
    }

    /// `get` falls back to the temp store, but `size` did not — so a temporary
    /// artifact reported `[showing bytes 0–0 of 0]` while its bytes came back fine.
    #[test]
    fn a_fallback_artifact_reports_its_real_size() {
        let d = tempfile::tempdir().unwrap();
        let blocked = d.path().join("blocked");
        std::fs::write(&blocked, b"not a dir").unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(blocked.join("artifacts")));
        let preview = super::ArtifactMiddleware::new(store.clone());
        let original = "first\nsecond\nthird\n[exit code 0]";
        let mut result = atomcode_kernel::tool::ToolResult {
            content: original.into(),
            ..Default::default()
        };
        preview.shell_tail(
            &mut result,
            1,
            "[exit code 0]",
            true,
            "[atomcode: output truncated",
        );
        let id = result
            .content
            .split("TEMPORARY artifact ")
            .nth(1)
            .and_then(|rest| rest.split([' ', '(']).next())
            .expect("the message must carry an id")
            .to_string();
        assert!(
            store.get(&id, 0, 1).unwrap().is_some(),
            "get reads the temp store"
        );
        assert_eq!(
            store.size(&id).unwrap(),
            Some(original.len() as u64),
            "size must agree with get for a temporary artifact"
        );
    }

    #[test]
    fn both_failed_message_names_both_errors() {
        let primary = std::io::Error::other("primary denied");
        let fallback = std::io::Error::other("fallback denied");
        let msg = super::both_failed_message(&primary, &fallback);
        assert!(msg.contains("primary denied"), "{msg}");
        assert!(msg.contains("fallback denied"), "{msg}");
        assert!(
            !msg.contains("could not be saved.)"),
            "no bare message: {msg}"
        );
    }

    #[test]
    fn requested_shell_tail_keeps_status_and_saves_utf8_capture() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(dir.path()));
        let preview = super::ArtifactMiddleware::new(store.clone());
        let full = "首行错误\n继续\n末行\n[exit code 23]";
        let mut result = atomcode_kernel::tool::ToolResult {
            content: full.into(),
            ..Default::default()
        };
        preview.shell_tail(&mut result, 2, "[exit code 23]", true, "");
        assert!(!result.content.contains("首行错误"));
        assert!(result.content.ends_with("末行\n[exit code 23]"));
        let id = super::artifact_id(full.as_bytes());
        assert_eq!(
            store.get(&id, 0, full.len()).unwrap().unwrap(),
            full.as_bytes()
        );
        assert!(result.content.contains(&id));
        assert!(!result.is_error);
    }

    #[test]
    fn partial_job_keeps_the_unread_tail_when_the_preview_omits_it() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::new(dir.path()));
        let preview = ArtifactMiddleware::new(store.clone());
        let increment = format!("last error\n{}\nend\n", "x".repeat(PREVIEW_TAIL));
        for lines in [None, Some(1)] {
            let result = preview.background_preview(
                "prefix",
                &increment,
                BackgroundScope::Prefix,
                lines,
                "status: exited (code 1)",
            );
            assert!(result.contains("partial job") && result.contains("gap"));
            assert!(!result.contains("last error"));
            assert!(result.ends_with("end\nstatus: exited (code 1)"));
            for part in ["prefix", increment.as_str()] {
                let id = artifact_id(part.as_bytes());
                assert!(result.contains(&id));
                assert_eq!(
                    store.get(&id, 0, usize::MAX).unwrap().unwrap(),
                    part.as_bytes()
                );
            }
        }
    }

    #[test]
    fn shell_tail_storage_failure_and_ceiling_do_not_claim_saved_output() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "not a directory").unwrap();
        for (path, full, reason) in [
            // An unwritable primary store now falls back to a per-process temp store,
            // so the honest message names the TEMPORARY artifact and the primary error.
            (blocker, "first\nlast".to_string(), "TEMPORARY artifact"),
            (
                dir.path().join("ceiling"),
                format!("{}\nlast", "x".repeat(super::MAX_ARTIFACT_BYTES)),
                "artifact ceiling",
            ),
        ] {
            let store = std::sync::Arc::new(super::ArtifactStore::new(&path));
            let preview = super::ArtifactMiddleware::new(store);
            let mut result = atomcode_kernel::tool::ToolResult {
                content: full,
                ..Default::default()
            };
            preview.shell_tail(
                &mut result,
                1,
                "[exit code 23]",
                false,
                "[earlier output dropped]\n",
            );
            assert!(result.content.contains(reason));
            assert!(!result.content.contains("saved as artifact"));
            assert!(result.content.starts_with("[earlier output dropped]"));
            assert!(result.content.ends_with("last\n[exit code 23]"));
        }
    }

    #[test]
    fn shell_preview_validation_is_explicit() {
        assert_eq!(super::shell_preview_lines(None, false).unwrap(), None);
        assert_eq!(super::shell_preview_lines(Some(1), true).unwrap(), Some(1));
        assert_eq!(
            super::shell_preview_lines(Some(2000), true).unwrap(),
            Some(2000)
        );
        for n in [0, 2001, u64::MAX] {
            assert!(super::shell_preview_lines(Some(n), true).is_err());
        }
        assert!(super::shell_preview_lines(Some(12), false).is_err());
    }

    #[test]
    fn a_single_huge_utf8_line_is_bounded_without_losing_status() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(dir.path()));
        let preview = super::ArtifactMiddleware::new(store.clone());
        let full = format!("{}\n[exit code 0]", "🦀".repeat(super::PREVIEW_TAIL));
        let mut result = atomcode_kernel::tool::ToolResult {
            content: full.clone(),
            ..Default::default()
        };
        preview.shell_tail(&mut result, 1, "[exit code 0]", true, "");
        assert!(result.content.len() < super::PREVIEW_TAIL + 1024);
        assert!(result.content.ends_with("[exit code 0]"));
        assert!(!result.content.contains('�'));
        assert_eq!(
            store
                .get(&super::artifact_id(full.as_bytes()), 0, full.len())
                .unwrap()
                .unwrap(),
            full.as_bytes()
        );
    }
    #[test]
    fn threshold_env_override_defaults_byte_identical_and_clamps() {
        use super::{
            resolve_threshold, MAX_ARTIFACT_BYTES, PREVIEW_HEAD, PREVIEW_TAIL, THRESHOLD_BYTES,
        };
        let floor = PREVIEW_HEAD + PREVIEW_TAIL + 1024;
        // Unset / empty / garbage → the default, to the byte.
        assert_eq!(resolve_threshold(None, None), THRESHOLD_BYTES);
        assert_eq!(resolve_threshold(Some("  "), None), THRESHOLD_BYTES);
        assert_eq!(
            resolve_threshold(Some("not-a-number"), None),
            THRESHOLD_BYTES
        );
        // A larger value (the data-dense case) is honored verbatim.
        assert_eq!(resolve_threshold(Some("200000"), None), 200_000);
        assert_eq!(resolve_threshold(Some(" 200000 "), None), 200_000);
        // Below head+tail+marker → floored, so a spill still SHRINKS the result.
        assert_eq!(resolve_threshold(Some("1000"), None), floor);
        // Above the artifact ceiling → clamped, so the hard context cap holds.
        assert_eq!(
            resolve_threshold(Some("8388608"), None),
            MAX_ARTIFACT_BYTES,
            "an over-large threshold must not defeat the {MAX_ARTIFACT_BYTES}-byte ceiling"
        );
    }

    /// `[tools.output] threshold_bytes` is used when the environment says
    /// nothing usable, is clamped the same way, and gives way to the
    /// environment when both are set.
    #[test]
    fn a_configured_threshold_is_used_clamped_and_yields_to_the_environment() {
        use super::{
            resolve_threshold, MAX_ARTIFACT_BYTES, PREVIEW_HEAD, PREVIEW_TAIL, THRESHOLD_BYTES,
        };
        let floor = PREVIEW_HEAD + PREVIEW_TAIL + 1024;
        assert_eq!(resolve_threshold(None, Some(204_800)), 204_800);
        assert_eq!(resolve_threshold(Some("junk"), Some(204_800)), 204_800);
        assert_eq!(resolve_threshold(None, Some(1)), floor);
        assert_eq!(
            resolve_threshold(None, Some(usize::MAX)),
            MAX_ARTIFACT_BYTES
        );
        assert_eq!(resolve_threshold(Some("100000"), Some(204_800)), 100_000);
        assert_eq!(resolve_threshold(None, None), THRESHOLD_BYTES);
    }

    /// A middleware given a threshold spills by it: a result between the default
    /// and the configured value reaches the model whole.
    #[tokio::test]
    async fn a_configured_threshold_decides_what_is_spilled() {
        use atomcode_kernel::tool::ToolResult;
        // Only when the environment is silent; the ranking itself is pinned above.
        if std::env::var_os(super::THRESHOLD_ENV).is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(dir.path()));
        let big = "x".repeat(super::THRESHOLD_BYTES + 10_000);
        let mut result = ToolResult {
            call_id: "c".into(),
            content: big.clone(),
            is_error: false,
            images: vec![],
        };
        super::ArtifactMiddleware::new(store.clone())
            .with_threshold(Some(super::THRESHOLD_BYTES + 20_000))
            .spill(&mut result, false)
            .await;
        assert_eq!(
            result.content, big,
            "under the configured threshold: untouched"
        );

        super::ArtifactMiddleware::new(store)
            .spill(&mut result, false)
            .await;
        assert!(
            result
                .content
                .contains(super::ARTIFACT_TRUNCATION_MARKER_PREFIX),
            "and the default still spills it"
        );
    }

    #[test]
    fn sentinel_is_repaired_on_output_and_input_dedup_hits() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::ArtifactStore::new(dir.path());
        let output = store.put(b"output").unwrap();
        std::fs::remove_file(dir.path().join(".gitignore")).unwrap();
        assert_eq!(store.put(b"output").unwrap(), output);
        assert_eq!(
            std::fs::read(dir.path().join(".gitignore")).unwrap(),
            b"*\n"
        );
        let scoped = store.scoped_inputs("session");
        let input = scoped.put_input(b"input only").unwrap();
        assert_eq!(
            std::fs::read(scoped.dir.join(".gitignore")).unwrap(),
            b"*\n"
        );
        std::fs::remove_file(scoped.dir.join(".gitignore")).unwrap();
        assert_eq!(scoped.put_input(b"input only").unwrap(), input);
        assert_eq!(scoped.get_input(&input).unwrap(), b"input only");
        assert_eq!(
            std::fs::read(scoped.dir.join(".gitignore")).unwrap(),
            b"*\n"
        );
    }

    #[test]
    fn an_existing_ignore_file_is_preserved_and_non_files_fail_before_output() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::ArtifactStore::new(dir.path());
        let sentinel = dir.path().join(".gitignore");
        std::fs::write(&sentinel, b"# user owned\n*.log\n").unwrap();
        store.put(b"output").unwrap();
        store.put_input(b"input").unwrap();
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"# user owned\n*.log\n");
        std::fs::remove_file(&sentinel).unwrap();
        std::fs::create_dir(&sentinel).unwrap();
        assert!(store.put(b"new output").is_err());
        assert!(!dir.path().join(super::artifact_id(b"new output")).exists());
        assert!(store.put_input(b"new input").is_err());
    }

    #[test]
    fn concurrent_first_outputs_publish_one_complete_sentinel() {
        let dir = tempfile::tempdir().unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        std::thread::scope(|scope| {
            for i in 0..16 {
                let barrier = barrier.clone();
                let root = dir.path();
                scope.spawn(move || {
                    barrier.wait();
                    let store = super::ArtifactStore::new(root);
                    let content = format!("output {i}");
                    let id = store.put(content.as_bytes()).unwrap();
                    assert_eq!(store.get(&id, 0, 100).unwrap().unwrap(), content.as_bytes());
                    assert_eq!(std::fs::read(root.join(".gitignore")).unwrap(), b"*\n");
                });
            }
        });
        let mut expected: std::collections::BTreeSet<_> = (0..16)
            .map(|i| super::artifact_id(format!("output {i}").as_bytes()))
            .collect();
        expected.insert(".gitignore".to_owned());
        let mut actual = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            // macOS may store extended attributes alongside each file on exFAT.
            // Only allow AppleDouble records paired with an expected final file.
            #[cfg(target_os = "macos")]
            if name
                .strip_prefix("._")
                .is_some_and(|base| expected.contains(base))
                && std::fs::read(entry.path())
                    .unwrap()
                    .starts_with(&[0, 5, 0x16, 7])
            {
                continue;
            }
            actual.insert(name);
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn git_ignores_output_and_input_only_stores_without_a_root_rule() {
        let repo = tempfile::tempdir().unwrap();
        let config = tempfile::NamedTempFile::new().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .current_dir(repo.path())
                .env("GIT_CONFIG_GLOBAL", config.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        let store = super::ArtifactStore::new(repo.path().join("state/outputs"));
        let output = store.put(b"output").unwrap();
        let input_store = super::ArtifactStore::new(repo.path().join("state/inputs-only"));
        let input = input_store.put_input(b"input").unwrap();
        for path in [
            format!("state/outputs/{output}"),
            format!("state/inputs-only/inputs/{input}"),
        ] {
            assert!(
                git(&["check-ignore", "--no-index", "--", &path])
                    .status
                    .success(),
                "not ignored: {path}"
            );
            assert!(git(&["ls-files", "--", &path]).stdout.is_empty());
        }
        assert!(git(&["status", "--porcelain", "--untracked-files=all"])
            .stdout
            .is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_sentinel_is_not_followed_or_accepted_as_git_protection() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("user-file");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(".gitignore")).unwrap();
        assert!(super::ArtifactStore::new(dir.path())
            .put(b"output")
            .is_err());
        assert_eq!(std::fs::read(target).unwrap(), b"keep");
    }

    #[test]
    fn id_is_16_hex_and_deterministic() {
        let a = super::artifact_id(b"hello world");
        let b = super::artifact_id(b"hello world");
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(a, super::artifact_id(b"hello worlD"));
    }

    #[test]
    fn put_get_roundtrip_and_dedup() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::ArtifactStore::new(dir.path());
        let id = store.put(b"0123456789abcdef").unwrap();
        // dedup: same bytes → same id, one file (the wildcard `.gitignore`
        // sentinel guards the dir and is not an artifact).
        assert_eq!(store.put(b"0123456789abcdef").unwrap(), id);
        let artifact_files = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name() != ".gitignore")
            .count();
        assert_eq!(artifact_files, 1);
        // slice
        assert_eq!(store.get(&id, 2, 4).unwrap().unwrap(), b"2345");
        // offset past end → empty
        assert_eq!(store.get(&id, 100, 4).unwrap().unwrap(), b"");
        // limit past end → clamped
        assert_eq!(store.get(&id, 14, 999).unwrap().unwrap(), b"ef");
    }

    #[test]
    fn size_is_metadata_len_and_none_for_missing_or_bad_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::ArtifactStore::new(dir.path());
        let id = store.put(&b"z".repeat(1234)).unwrap();
        assert_eq!(store.size(&id).unwrap(), Some(1234));
        assert_eq!(store.size("0123456789abcdef").unwrap(), None); // absent
        assert_eq!(store.size("../etc/passwd").unwrap(), None); // traversal → rejected
    }

    #[test]
    fn get_missing_or_bad_id_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::ArtifactStore::new(dir.path());
        assert!(store.get("0123456789abcdef", 0, 10).unwrap().is_none()); // absent
        assert!(store.get("../etc/passwd", 0, 10).unwrap().is_none()); // traversal → rejected
        assert!(store.get("XYZ", 0, 10).unwrap().is_none()); // non-hex → rejected
    }

    #[tokio::test]
    async fn under_threshold_untouched() {
        use atomcode_kernel::middleware::{AfterOutcome, ToolMiddleware};
        use atomcode_kernel::tool::ToolResult;
        let dir = tempfile::tempdir().unwrap();
        let mw = super::ArtifactMiddleware::new(std::sync::Arc::new(super::ArtifactStore::new(
            dir.path(),
        )));
        let mut r = ToolResult {
            call_id: "c".into(),
            content: "small".into(),
            is_error: false,
            images: vec![],
        };
        assert!(matches!(
            mw.after(&mut r, None).await,
            AfterOutcome::Proceed
        ));
        assert_eq!(r.content, "small");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0); // nothing stored
    }

    /// The marker says whether the kept tail opens on a whole line, so a
    /// reader of line-structured output (an edit's diff) keeps that line
    /// instead of guessing it was cut.
    #[tokio::test]
    async fn the_marker_says_where_the_tail_starts() {
        let dir = tempfile::tempdir().unwrap();
        let mw = super::ArtifactMiddleware::new(std::sync::Arc::new(super::ArtifactStore::new(
            dir.path(),
        )));
        let head = format!("{}\n", "h".repeat(50 * 1024));
        for (tail_len, mid) in [
            (super::PREVIEW_TAIL, false),
            (super::PREVIEW_TAIL + 1, true),
        ] {
            let mut result = atomcode_kernel::tool::ToolResult {
                call_id: "c".into(),
                content: format!("{head}{}", "t".repeat(tail_len)),
                is_error: false,
                images: vec![],
            };
            mw.spill(&mut result, false).await;
            let marker = result
                .content
                .lines()
                .find(|l| l.starts_with(super::ARTIFACT_TRUNCATION_MARKER_PREFIX))
                .expect("a marker line");
            assert_eq!(
                super::spill_tail_starts_mid_line(marker),
                Some(mid),
                "{marker}"
            );
        }
        // A marker written before this said nothing: a reader still assumes the
        // tail was cut mid-line, as it did then.
        let old = format!(
            "{} — 9 bytes total.]",
            super::ARTIFACT_TRUNCATION_MARKER_PREFIX
        );
        assert_eq!(super::spill_tail_starts_mid_line(&old), Some(true));
        assert_eq!(super::spill_tail_starts_mid_line("+ a diff line"), None);
    }

    /// A head and a tail of this run would show 270 passes and not the failure.
    #[tokio::test]
    async fn a_long_test_run_shows_its_failure_and_not_the_passes() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(dir.path()));
        let row = |n: usize, ok: &str| {
            format!(
                "# Subtest: case {n} {0}\n{ok} {n} - case {n} {0}\n",
                "x".repeat(60)
            )
        };
        let full = format!(
            "TAP version 13\n{}{}{}1..600\n# fail 1\n",
            (1..350).map(|n| row(n, "ok")).collect::<String>(),
            row(350, "not ok"),
            (351..601).map(|n| row(n, "ok")).collect::<String>(),
        );
        let mut result = atomcode_kernel::tool::ToolResult {
            call_id: "c".into(),
            content: full.clone(),
            is_error: false,
            images: vec![],
        };
        super::ArtifactMiddleware::new(store.clone())
            .spill(&mut result, false)
            .await;
        let (marker, rest) = result.content.split_once('\n').unwrap();
        assert!(marker.starts_with(super::ARTIFACT_TRUNCATION_MARKER_PREFIX));
        assert!(marker.contains("599 passed tests"), "{marker}");
        assert_eq!(marker.find(']'), Some(marker.len() - 1), "{marker}");
        let failure = row(350, "not ok");
        assert_eq!(rest, format!("TAP version 13\n{failure}1..600\n# fail 1\n"));
        let id = super::artifact_id(full.as_bytes());
        assert!(marker.contains(&id), "{marker}");
        let saved = store.get(&id, 0, full.len()).unwrap().unwrap();
        assert_eq!(saved, full.as_bytes());
    }

    /// Well under the limit, the passes are still what every later request would
    /// read again. A short list of them stays, and so does anything that is not a
    /// finished test run.
    #[tokio::test]
    async fn a_short_test_run_leaves_its_passes_out_too() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(dir.path()));
        let run = |tests: usize| {
            let rows: String = (1..=tests)
                .map(|n| format!("# Subtest: case {n}\nok {n} - case {n}\n  ---\n  duration_ms: 0.2\n  type: 'test'\n  ...\n"))
                .collect();
            format!("TAP version 13\n{rows}1..{tests}\n# pass {tests}\n")
        };
        let spill = |content: String| {
            let store = store.clone();
            async move {
                let mut result = atomcode_kernel::tool::ToolResult {
                    call_id: "c".into(),
                    content,
                    is_error: false,
                    images: vec![],
                };
                super::ArtifactMiddleware::new(store)
                    .spill(&mut result, false)
                    .await;
                result.content
            }
        };
        let full = run(30);
        assert!(full.len() < 4096, "nowhere near the limit");
        let shown = spill(full.clone()).await;
        let (marker, rest) = shown.split_once('\n').unwrap();
        assert!(marker.contains("30 passed tests"), "{marker}");
        assert_eq!(rest, "TAP version 13\n1..30\n# pass 30\n");
        let id = super::artifact_id(full.as_bytes());
        assert!(marker.contains(&id), "{marker}");
        assert_eq!(
            store.get(&id, 0, full.len()).unwrap().unwrap(),
            full.as_bytes()
        );

        let unfinished = full.replace("1..30\n", "");
        for whole in [run(9), unfinished, "test a ... ok\n".repeat(9)] {
            assert_eq!(spill(whole.clone()).await, whole);
        }
    }

    #[tokio::test]
    async fn over_threshold_stores_and_rewrites_deterministically() {
        use atomcode_kernel::middleware::ToolMiddleware;
        use atomcode_kernel::tool::ToolResult;
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::ArtifactStore::new(dir.path()));
        let mw = super::ArtifactMiddleware::new(store.clone());
        let big = "x".repeat(60 * 1024);
        let mk = || ToolResult {
            call_id: "c".into(),
            content: big.clone(),
            is_error: false,
            images: vec![],
        };

        let mut r1 = mk();
        mw.after(&mut r1, None).await;
        // rewritten: smaller, has head+tail+marker, names fetch_output + the id
        assert!(r1.content.len() < big.len());
        assert!(r1.content.contains("fetch_output"));
        // The marker names what is missing — the byte range that is NOT shown and
        // that it is not to be used — and how many reads cover it, from where.
        let (head_end, tail_begin) = (super::PREVIEW_HEAD, big.len() - super::PREVIEW_TAIL);
        assert!(
            r1.content
                .contains(&format!("NOT shown: bytes {head_end}–{tail_begin}")),
            "marker names the missing range: {}",
            r1.content
        );
        assert!(r1.content.contains("do not quote"), "{}", r1.content);
        assert!(
            r1.content.contains("1 part(s)") && r1.content.contains(&format!("offset={head_end}")),
            "marker says how many reads cover it, and where the first starts: {}",
            r1.content
        );
        let id = super::artifact_id(big.as_bytes());
        assert!(r1.content.contains(&id));
        // artifact holds the FULL original
        assert_eq!(
            store.get(&id, 0, big.len()).unwrap().unwrap(),
            big.as_bytes()
        );

        // determinism: same output → byte-identical rewritten content
        let mut r2 = mk();
        mw.after(&mut r2, None).await;
        assert_eq!(r1.content, r2.content);
        assert!(!r1.is_error);
    }

    #[tokio::test]
    async fn self_bounding_tool_output_passes_through_whole() {
        use atomcode_kernel::middleware::{AfterOutcome, ToolMiddleware};
        use atomcode_kernel::tool::{Tool, ToolResult};
        let dir = tempfile::tempdir().unwrap();
        let mw = super::ArtifactMiddleware::new(std::sync::Arc::new(super::ArtifactStore::new(
            dir.path(),
        )));
        // read_file declares `self_bounds_output() == true`.
        let tool: std::sync::Arc<dyn Tool> =
            std::sync::Arc::new(crate::tools::read::ReadFileTool::new(false));

        // A large read_file result (over THRESHOLD) must reach the model WHOLE.
        let big = "x".repeat(60 * 1024);
        let mut r = ToolResult {
            call_id: "rc".into(),
            content: big.clone(),
            is_error: false,
            images: vec![],
        };
        assert!(matches!(
            mw.after(&mut r, Some(&tool)).await,
            AfterOutcome::Proceed
        ));
        assert_eq!(r.content, big, "self-bounding output must be untouched");
        assert!(!r.content.contains("fetch_output"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0); // nothing stored

        // Control: the same size from a non-self-bounding tool (None) is STILL truncated.
        let mut other = ToolResult {
            call_id: "bash-1".into(),
            content: big.clone(),
            is_error: false,
            images: vec![],
        };
        mw.after(&mut other, None).await;
        assert!(other.content.len() < big.len());
        assert!(other.content.contains("fetch_output"));
    }

    #[tokio::test]
    async fn over_ceiling_inline_truncates_without_artifact() {
        use atomcode_kernel::middleware::ToolMiddleware;
        use atomcode_kernel::tool::ToolResult;
        let dir = tempfile::tempdir().unwrap();
        let mw = super::ArtifactMiddleware::new(std::sync::Arc::new(super::ArtifactStore::new(
            dir.path(),
        )));
        let huge = "y".repeat(5 * 1024 * 1024);
        let mut r = ToolResult {
            call_id: "c".into(),
            content: huge,
            is_error: false,
            images: vec![],
        };
        mw.after(&mut r, None).await;
        assert!(r.content.contains("Full output unavailable"));
        assert!(!r.content.contains("fetch_output"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

pub struct FetchOutputTool {
    store: Arc<ArtifactStore>,
}

impl FetchOutputTool {
    pub fn new(store: Arc<ArtifactStore>) -> Self {
        Self { store }
    }
}

#[derive(serde::Deserialize)]
struct FetchArgs {
    artifact_id: String,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

const FETCH_MAX_LIMIT: usize = 64 * 1024;

#[async_trait::async_trait]
impl atomcode_kernel::tool::Tool for FetchOutputTool {
    fn name(&self) -> &str {
        "fetch_output"
    }

    fn description(&self) -> &str {
        "Read more of a tool output that was truncated: the artifact_id from its marker, a byte \
         offset and a limit. Read the missing part before summarizing; if it is unavailable, \
         say so instead of running the command again."
    }

    fn read_only_hint(&self) -> bool {
        true
    }

    /// A page is at most `FETCH_MAX_LIMIT` bytes and says where the next one
    /// starts. Spilled again, a default-sized page lost its middle to a fresh
    /// artifact, and no page size the marker asked for could be read whole.
    fn self_bounds_output(&self) -> bool {
        true
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "artifact_id": {"type": "string"},
                "offset": {"type": "integer"},
                "limit": {"type": "integer", "description": "Default and maximum 65536"}
            },
            "required": ["artifact_id"]
        })
    }

    async fn execute(
        &self,
        args: &str,
        _ctx: &atomcode_kernel::tool::ToolContext,
    ) -> atomcode_kernel::tool::ToolResult {
        let parsed: FetchArgs = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => return super::err(format!("invalid fetch_output args: {e}")),
        };

        // `0` is "no preference": an empty page whose hint names the same offset
        // again is a page the model can only ask for forever.
        let limit = parsed
            .limit
            .filter(|&limit| limit > 0)
            .unwrap_or(FETCH_MAX_LIMIT)
            .min(FETCH_MAX_LIMIT);

        match self.store.get(&parsed.artifact_id, parsed.offset, limit) {
            Ok(Some(bytes)) => {
                // Total via an O(1) metadata stat, not a full re-read.
                let total = self
                    .store
                    .size(&parsed.artifact_id)
                    .ok()
                    .flatten()
                    .unwrap_or(0) as usize;
                // Clamp the reported window to the artifact so an offset past the
                // end yields a coherent "at end" hint (never "5000–5000 of 3000").
                // `start <= total` holds, so `end` lands in `[start, total]`.
                let (skip, keep) = on_char_boundaries(&bytes, parsed.offset.saturating_add(bytes.len()) < total);
                let start = parsed.offset.saturating_add(skip).min(total);
                let end = start.saturating_add(keep.len()).min(total);
                let body = String::from_utf8_lossy(keep);
                let hint = if end < total {
                    format!(
                        "\n\n[showing bytes {start}–{end} of {total}; call fetch_output(artifact_id=\"{}\", offset={end}) for more]",
                        parsed.artifact_id
                    )
                } else {
                    format!("\n\n[showing bytes {start}–{end} of {total} (end)]")
                };
                super::ok(format!("{body}{hint}"))
            }
            Ok(None) => super::err(format!(
                "Artifact {} is no longer available (truncated captures don't survive across machines or after cleanup). \
Report missing evidence. Only re-run a command if it is safe and authorized.",
                parsed.artifact_id
            )),
            Err(e) => super::err(format!("fetch_output failed: {e}")),
        }
    }
}

/// A page's bytes, cut back to whole UTF-8 characters: the continuation bytes an
/// offset landed among are skipped (returned as the count), and — when more of the
/// capture follows (`more`) — a character cut off at the page's end is left for the
/// next page. Byte offsets are what the paging speaks, so a page edge fell inside a
/// character wherever one straddled it: `�` at the end of one page, `��` at the start
/// of the next, on nearly every edge of Chinese output.
///
/// Only ever at most 3 bytes either side, and never down to nothing: a capture that
/// is not UTF-8 (or a limit smaller than one character) is returned as it came.
fn on_char_boundaries(bytes: &[u8], more: bool) -> (usize, &[u8]) {
    let is_continuation = |b: &u8| b & 0b1100_0000 == 0b1000_0000;
    let skip = bytes
        .iter()
        .take(3)
        .take_while(|b| is_continuation(b))
        .count();
    let rest = &bytes[skip..];
    let rest = match std::str::from_utf8(rest) {
        Err(error)
            if more && error.error_len().is_none() && rest.len() - error.valid_up_to() <= 3 =>
        {
            &rest[..error.valid_up_to()]
        }
        _ => rest,
    };
    if rest.is_empty() {
        (0, bytes)
    } else {
        (skip, rest)
    }
}

#[cfg(test)]
mod fetch_output_tests {
    use super::*;
    use atomcode_kernel::tool::{Tool, ToolContext};
    use tokio_util::sync::CancellationToken;

    fn ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            working_dir: dir.to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    /// A page `fetch_output` returns reaches the model whole.
    ///
    /// The page is already bounded (at most `FETCH_MAX_LIMIT` bytes plus a hint
    /// naming the next offset), but it came back through the same spill as any
    /// other result, and a default-sized page is over the spill threshold: it
    /// was cut to head + tail again, into a fresh artifact, and the middle of
    /// every page was out of reach at the size the marker told the model to ask
    /// for. On 5.1.0 (threshold 16 KiB, 4 KiB each side) a 64 KiB page kept 8.
    ///
    /// Negative control: drop `self_bounds_output` from `FetchOutputTool` and
    /// the page carries a truncation marker.
    #[tokio::test]
    async fn a_fetched_page_reaches_the_model_whole() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(ArtifactStore::new(dir.path()));
        let full: String = (0..200_000u32)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let id = store.put(full.as_bytes()).unwrap();
        let tool = FetchOutputTool::new(store.clone());

        let mut page = tool
            .execute(
                &format!(r#"{{"artifact_id":"{id}","offset":0}}"#),
                &ctx(dir.path()),
            )
            .await;
        assert!(!page.is_error, "{}", page.content);
        ArtifactMiddleware::new(store.clone())
            .spill(&mut page, tool.self_bounds_output())
            .await;

        assert!(
            !page.content.contains(ARTIFACT_TRUNCATION_MARKER_PREFIX),
            "the page was truncated again on its way to the model"
        );
        assert!(page.content.starts_with(&full[..FETCH_MAX_LIMIT]));
    }

    /// The page after the page after the page, read back to back, is the capture —
    /// not a capture with a `�` wherever a character straddled a page edge. Chinese
    /// output (3 bytes a character) put one on nearly every edge.
    #[tokio::test]
    async fn pages_split_between_characters_not_inside_them() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(ArtifactStore::new(dir.path()));
        let full = "收入同比增长百分之十二。".repeat(10_000); // 3 bytes a char, 360 000 bytes
        let id = store.put(full.as_bytes()).unwrap();
        let tool = FetchOutputTool::new(store);
        let test_ctx = ctx(dir.path());

        let mut read = String::new();
        let mut offset = 0usize;
        for _ in 0..20 {
            let r = tool
                .execute(
                    &format!(r#"{{"artifact_id":"{id}","offset":{offset}}}"#),
                    &test_ctx,
                )
                .await;
            assert!(!r.is_error, "{}", r.content);
            let (body, hint) = r.content.rsplit_once("\n\n[showing bytes ").unwrap();
            assert!(
                !body.contains('\u{FFFD}'),
                "a character was cut at {offset}"
            );
            read.push_str(body);
            match hint.split_once("offset=") {
                Some((_, next)) => offset = next.trim_end_matches(") for more]").parse().unwrap(),
                None => break,
            }
        }
        assert_eq!(read, full);

        // An offset that lands inside a character starts at the next one.
        let r = tool
            .execute(
                &format!(r#"{{"artifact_id":"{id}","offset":1,"limit":9}}"#),
                &test_ctx,
            )
            .await;
        assert!(
            r.content
                .starts_with("入同\n\n[showing bytes 3–9 of 360000;"),
            "{}",
            r.content
        );
    }

    /// `limit: 0` is "no preference", not an empty page pointing at the same offset.
    #[tokio::test]
    async fn a_zero_limit_reads_a_default_page() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(ArtifactStore::new(dir.path()));
        let id = store.put(&b"B".repeat(100_000)).unwrap();
        let r = FetchOutputTool::new(store)
            .execute(
                &format!(r#"{{"artifact_id":"{id}","offset":0,"limit":0}}"#),
                &ctx(dir.path()),
            )
            .await;
        assert!(
            r.content.contains("[showing bytes 0–65536 of 100000;"),
            "{}",
            &r.content[65530..]
        );
    }

    #[tokio::test]
    async fn fetch_slices_paginates_and_reports_missing() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(ArtifactStore::new(dir.path()));
        let id = store.put(&b"A".repeat(100_000)).unwrap();
        let tool = FetchOutputTool::new(store.clone());
        let test_ctx = ctx(dir.path());

        // slice with explicit offset/limit
        let r = tool
            .execute(
                &format!(r#"{{"artifact_id":"{}","offset":0,"limit":10}}"#, id),
                &test_ctx,
            )
            .await;
        assert!(!r.is_error, "first fetch should succeed: {}", r.content);
        assert!(
            r.content.starts_with("AAAAAAAAAA"),
            "content should start with 10 As: {}",
            r.content
        );
        assert!(
            r.content.contains("of 100000"),
            "pagination hint should mention total: {}",
            r.content
        );

        // limit hard-capped at 64 KiB even if bigger requested
        let r = tool
            .execute(
                &format!(r#"{{"artifact_id":"{}","offset":0,"limit":999999}}"#, id),
                &test_ctx,
            )
            .await;
        assert!(
            !r.is_error,
            "fetch with huge limit should succeed (get capped): {}",
            r.content
        );
        assert!(
            r.content.starts_with(&format!(
                "{}\n\n[showing bytes 0–65536 of 100000;",
                "A".repeat(65536)
            )),
            "the page is exactly the 64 KiB cap, then the hint: {}",
            &r.content[65530..]
        );

        // missing artifact → terminal, actionable error, no "fetch" retry wording
        let r = tool
            .execute(
                r#"{"artifact_id":"0000000000000000","offset":0,"limit":10}"#,
                &test_ctx,
            )
            .await;
        assert!(
            r.is_error,
            "missing artifact should be an error: {}",
            r.content
        );
        assert!(
            r.content.to_lowercase().contains("re-run"),
            "error should tell user to re-run: {}",
            r.content
        );
        assert!(
            !r.content.to_lowercase().contains("try fetch again"),
            "error should not suggest fetching again: {}",
            r.content
        );

        // offset PAST the end → coherent "at end" hint, not "N–N of <smaller>".
        let small = std::sync::Arc::new(ArtifactStore::new(dir.path()));
        let sid = small.put(b"abc").unwrap(); // 3 bytes
        let tool2 = FetchOutputTool::new(small);
        let r = tool2
            .execute(
                &format!(r#"{{"artifact_id":"{}","offset":5000,"limit":10}}"#, sid),
                &test_ctx,
            )
            .await;
        assert!(!r.is_error, "past-end fetch is not an error: {}", r.content);
        assert!(
            r.content.contains("3–3 of 3 (end)"),
            "past-end window clamps to total, coherent hint: {}",
            r.content
        );
    }
}

#[cfg(test)]
mod input_integrity_tests {
    use super::*;
    #[test]
    fn concurrent_immutable_input_writers_deduplicate_and_reject_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let store = ArtifactStore::new(dir.path());
        let bytes = vec![42; 64 * 1024];
        let id = format!("{:x}", Sha256::digest(&bytes));
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    barrier.wait();
                    assert_eq!(store.put_input(&bytes).unwrap(), id);
                    assert_eq!(store.get_input(&id).unwrap(), bytes);
                });
            }
        });
        let path = dir.path().join("inputs").join(&id);
        let damaged = vec![43; bytes.len()];
        std::fs::write(&path, &damaged).unwrap();
        assert!(store.put_input(&bytes).is_err());
        assert_eq!(std::fs::read(path).unwrap(), damaged);
    }

    #[test]
    fn inputs_are_session_isolated_and_verified_on_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = ArtifactStore::new(dir.path());
        let a = store.scoped_inputs("lead/a");
        let b = store.scoped_inputs("lead/b");
        let id = a.put_input(b"exact input bytes\r\n").unwrap();
        assert_eq!(id.len(), 64);
        assert_eq!(a.get_input(&id).unwrap(), b"exact input bytes\r\n");
        assert!(b.get_input(&id).is_err());
        assert!(store.get(&id, 0, 100).unwrap().is_none());
        assert!(a.get_input("../escape").is_err());
        std::fs::write(a.dir.join("inputs").join(&id), b"changed").unwrap();
        assert!(a.get_input(&id).is_err());
    }
}
