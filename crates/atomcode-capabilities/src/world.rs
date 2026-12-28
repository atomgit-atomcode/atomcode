//! The execution world: where a tool's reads, writes and commands actually happen.
//!
//! # Why this lives beside the tools rather than above them
//!
//! A tool that calls `std::fs::read` directly has hard-coded its world. Every
//! layer above it can then only *ask* it to behave — an approval policy, a path
//! allowlist, a prompt — and every one of those is a rule the tool cooperates
//! with rather than a boundary it cannot cross. Swap the world instead and the
//! guarantee holds even when the policy above is misconfigured or absent, which
//! is the difference between "read-only" as a promise and read-only as a fact.
//!
//! The seam therefore belongs next to the implementations that go through it,
//! not in the layer that assembles them. An assembly that wanted the seam
//! somewhere else would have to re-implement every tool to reach it — which is
//! exactly what happened before this module existed.
//!
//! # Bytes are the primitive; text is derived
//!
//! [`FileSystem`] requires five methods. Text reading, text writing and
//! single-occurrence editing are default implementations over them, so a new
//! world — a container, a remote sandbox, an in-memory fixture — implements the
//! five and inherits the rest, and cannot accidentally make `read_text` and
//! `read_bytes` disagree about the same file.
//!
//! # What deliberately does not route through here
//!
//! Not every tool has a world. Three categories, and only the first belongs
//! here:
//!
//! * **Operates on the world** — read, write, edit, list, glob, grep, bash.
//!   These route.
//! * **Pure session state** — `todo`, `report_finding`, `request_user_input`.
//!   Their behaviour is identical in every world, so routing them would be
//!   ceremony.
//! * **Belongs to a *different* world** — `open_file` launches the viewer's
//!   desktop application (`open` / `xdg-open` / `explorer.exe`). That is the
//!   machine the *person* is at, not the machine the agent runs on. A remote
//!   world should not mount it at all rather than route it somewhere wrong.
//!
//! # Routing the I/O is only half of it
//!
//! A tool that performs its I/O through a world but *decides* from the host has
//! a split brain: the command runs in a Linux container while "which shell, and
//! how are paths written" was answered by the Windows machine that launched it.
//! So the rule is stronger than "call the seam":
//!
//! > **Every fact a tool branches on must come from the same world its I/O
//! > goes to.**
//!
//! Two kinds of branch, and only one is a problem:
//!
//! * **Derived from content** — `edit` and `search_replace` pick a line ending
//!   with `content.contains("\r\n")`, i.e. from the bytes the world just handed
//!   back. That is already correct: change the world and the answer changes with
//!   it. No interface needed.
//! * **Probed from the host** — `where bash`, `reg query`, `/proc/version`.
//!   These are the split brain. They belong *inside* the local implementation of
//!   a seam, as its private business, which is why [`Shell::spawn`] takes a
//!   command string rather than an argv, and why decoding its output is
//!   [`Shell::decode`] rather than the caller's business: which shell exists,
//!   where it lives and what code page it answers in are all properties of the
//!   world, and a remote world knows its own answers without probing anything.
//!
//! The filesystem tools currently branch on nothing from the host, so
//! [`FileSystem`] deliberately exposes no world *properties* (os, separator,
//! case-sensitivity) yet. When a world needs them it should add them here rather
//! than let a tool ask the host — but adding them before a caller exists would be
//! guessing at the shape of a world nobody has built.

#[cfg(all(feature = "tools", any(unix, windows)))]
mod guarded_write;
mod versioned;
#[cfg(feature = "dsh")]
mod watch;
pub use versioned::{EntryKind, FileObservation};

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

// ---- errors and value types ---------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsErrorKind {
    SameTarget,
    AlreadyExists,
    StaleVersion,
    Aborted,
    NotFound,
    NotAFile,
    NotADirectory,
    /// Outside the world's containment root, or the world is read-only.
    Denied,
    /// Not valid UTF-8, or otherwise not text.
    NotText,
    Io,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsError {
    pub kind: FsErrorKind,
    pub message: String,
}

impl FsError {
    pub fn denied(message: impl Into<String>) -> Self {
        Self {
            kind: FsErrorKind::Denied,
            message: message.into(),
        }
    }
    pub fn not_found(path: &Path) -> Self {
        Self {
            kind: FsErrorKind::NotFound,
            message: format!("{} does not exist", path.display()),
        }
    }
    pub fn not_a_file(path: &Path) -> Self {
        Self {
            kind: FsErrorKind::NotAFile,
            message: format!("{} is a directory", path.display()),
        }
    }
    pub fn io(error: impl std::fmt::Display) -> Self {
        Self {
            kind: FsErrorKind::Io,
            message: error.to_string(),
        }
    }
    /// True when the world refused rather than failed — the distinction a
    /// caller needs to tell "you may not" from "it broke".
    pub fn is_denied(&self) -> bool {
        self.kind == FsErrorKind::Denied
    }
}

impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for FsError {}

/// Paths as requested by the caller and as resolved at policy review.
#[derive(Clone, Copy)]
pub struct ReviewedPath<'a> {
    pub path: &'a Path,
    pub canonical: &'a Path,
}

/// An active observation. Dropping the subscription closes the native watcher.
#[async_trait]
pub trait FileWatch: Send {
    /// Wait for an invalidation. A burst of changes can produce one notification.
    async fn changed(&mut self) -> Result<(), FsError>;
}

#[derive(Clone, Copy)]
pub enum MoveDestination<'a> {
    Create,
    Replace(&'a str),
    Overwrite,
}

/// A published destination is a committed effect even if source removal failed.
#[derive(Debug)]
pub struct MoveReceipt {
    pub destination: FileObservation,
    pub previous_destination: Option<String>,
    pub source_failure: Option<FsError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub path: PathBuf,
    pub is_dir: bool,
}

/// A caller's "do not descend into this directory". Shared and `'static` because a
/// walker hands it to a filter that outlives the call frame.
pub type SkipDir = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// A caller's "do not search this file" — by path, so an extension rule or a
/// size rule both fit.
pub type SkipFile = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileInfo {
    pub exists: bool,
    pub is_dir: bool,
    pub len: u64,
}

/// More than this gains nothing on files already in memory, and takes the
/// machine from the person at it on files that are not.
pub const MAX_SEARCH_THREADS: usize = 8;

/// Read-only discovery policy. Defaults preserve existing ignore and link behavior.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WalkOptions {
    pub respect_gitignore: bool,
    pub include_hidden: bool,
    pub follow_symlinks: bool,
    pub timeout_secs: u64,
    pub max_entries: usize,
    /// How many files a content search reads at once, at most; fewer on a
    /// machine with fewer cores, or while other searches are running.
    pub threads: usize,
    #[serde(skip)]
    pub progress: atomcode_kernel::tool::ProgressSink,
}
impl Default for WalkOptions {
    fn default() -> Self {
        Self {
            respect_gitignore: true,
            include_hidden: false,
            follow_symlinks: false,
            timeout_secs: 30,
            max_entries: 100_000,
            threads: MAX_SEARCH_THREADS,
            progress: Default::default(),
        }
    }
}
impl WalkOptions {
    pub fn bounded(mut self) -> Self {
        self.timeout_secs = self.timeout_secs.clamp(1, 300);
        self.max_entries = self.max_entries.clamp(1, 1_000_000);
        self.threads = self.threads.clamp(1, MAX_SEARCH_THREADS);
        self
    }
    pub fn filter_hint(&self, scope: &str) -> String {
        let retry = serde_json::json!({
            "path": scope,
            "respect_gitignore": false,
            "include_hidden": true,
            "follow_symlinks": true,
        });
        format!("Active filters: respect_gitignore={}, include_hidden={}, follow_symlinks={}. An empty filtered search does not prove the file is absent. For a known filename, use read_file directly. Retry within this same path; when relevant, adjust ignore/hidden/link switches using {retry}. Do not expand to parent directories or entire disks without the user's request. These options do not bypass permissions.", self.respect_gitignore, self.include_hidden, self.follow_symlinks)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub entries_scanned: usize,
    pub skipped_entries: usize,
    pub entry_limit_reached: bool,
    pub result_limit_reached: bool,
    /// Retained search results exhausted their byte budget.
    pub byte_limit_reached: bool,
    pub timed_out: bool,
}
impl ScanReport {
    pub fn incomplete(&self) -> bool {
        self.stopped_early() || self.skipped_entries > 0
    }
    /// Whether a limit ended the scan before it had been everywhere.
    pub fn stopped_early(&self) -> bool {
        self.entry_limit_reached
            || self.result_limit_reached
            || self.byte_limit_reached
            || self.timed_out
    }
    pub fn summary(&self) -> String {
        format!("Scan {}: {} entries visited; {} unreadable, restricted or invalid entries skipped{}{}{}{}. Narrow the search path if needed.",
            if self.incomplete() { "incomplete" } else { "completed" },
            self.entries_scanned, self.skipped_entries,
            if self.entry_limit_reached { "; entry limit reached" } else { "" },
            if self.timed_out { "; time limit reached" } else { "" },
            if self.result_limit_reached { "; match limit reached" } else { "" },
            if self.byte_limit_reached { "; result byte limit reached" } else { "" })
    }
}
#[derive(Default)]
pub struct WalkResult {
    pub files: Vec<PathBuf>,
    pub scan: ScanReport,
}

/// A content search, as the caller wants it run. Everything here is the
/// caller's decision — the world only executes it.
#[cfg(feature = "tools")]
#[derive(Clone)]
pub struct SearchQuery {
    /// The regex, already final: smart-case and the literal fallback are the
    /// caller's to decide, so a world never guesses at them.
    pub pattern: String,
    pub case_insensitive: bool,
    /// Lines of context around each match.
    pub context: usize,
    /// Stop after this many matching lines.
    pub max_matches: usize,
    pub skip_dir: SkipDir,
    pub skip_file: SkipFile,
    /// The caller's stop, as for [`Fs::walk`]: a search over a big tree is the
    /// other thing here that a person can be left waiting on.
    pub cancel: CancellationToken,
    pub walk: WalkOptions,
}

/// One bounded line preview, **undecoded** — the world's bytes, for the same
/// reason [`Chunk`] carries bytes. Line endings are omitted; where a preview is
/// shortened stands a UTF-8 ellipsis. That of a match shows where it is.
#[cfg(feature = "tools")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchLine {
    Match {
        path: PathBuf,
        line: u64,
        text: Vec<u8>,
    },
    Context {
        path: PathBuf,
        line: u64,
        text: Vec<u8>,
    },
    /// Between two non-contiguous groups of context.
    Break,
}

#[cfg(feature = "tools")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResult {
    pub lines: Vec<SearchLine>,
    /// Accounted retained bytes: text, paths and inline result records. This
    /// bounds retained data, not allocator overhead or the searcher's buffer.
    pub retained_bytes: usize,
    pub matches: usize,
    pub files_searched: usize,
    pub scan: ScanReport,
}

// ---- the filesystem seam -------------------------------------------------

/// Previous state observed by the same operation that wrote the new text.
pub enum PreviousText {
    Created,
    Replaced(String),
    Unavailable,
}

/// One execution world's view of files.
///
/// Paths arriving here are model-supplied. **Containment is the world's job**,
/// not the caller's: a consumer must not have to know whether it is talking to
/// a local disk or a sandbox, so it also must not be the one enforcing the
/// boundary. A world that resolves a path outside its root returns
/// [`FsErrorKind::Denied`].
#[async_trait]
pub trait FileSystem: Send + Sync {
    /// Human-readable identity, for diagnostics and for telling the model which
    /// world it is operating in.
    fn describe(&self) -> String;

    /// The root that relative paths resolve against.
    fn root(&self) -> PathBuf;

    async fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, FsError>;

    /// Read up to `length` raw bytes starting at `offset` in a regular file.
    /// At or past EOF the window is empty. The world enforces containment and
    /// must bound the actual read, even if the file grows concurrently.
    async fn read_byte_range(
        &self,
        path: &Path,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, FsError>;

    /// Read the complete file, returning None if any bytes exceed the budget.
    async fn read_bytes_bounded(
        &self,
        path: &Path,
        max_bytes: u64,
    ) -> Result<Option<Vec<u8>>, FsError> {
        let bytes = self
            .read_byte_range(path, 0, max_bytes.saturating_add(1))
            .await?;
        Ok((bytes.len() as u64 <= max_bytes).then_some(bytes))
    }

    /// Best-effort line count for display, reading at most `max_bytes + 1` bytes.
    /// Return None when too large or unsupported. Never fall back to read_bytes:
    /// worlds without a bounded reader must skip this optional inspection.
    /// Counts LF-delimited lines plus a final unterminated line, like str::lines.
    async fn count_lines_bounded(
        &self,
        _path: &Path,
        _max_bytes: u64,
    ) -> Result<Option<usize>, FsError> {
        Ok(None)
    }

    /// Read at most `len` bytes starting at byte `offset`. Returns fewer bytes
    /// only at end of file.
    ///
    /// The default reads the whole file and slices it. That keeps every world
    /// working without a new primitive, but it does not bound memory. A world
    /// that can seek overrides this method and [`Self::supports_random_read`],
    /// so a windowed read never has to load the whole file.
    async fn read_at(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        let bytes = self.read_bytes(path).await?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let end = start.saturating_add(len).min(bytes.len());
        Ok(bytes[start..end].to_vec())
    }

    /// Whether [`Self::read_at`] avoids a full-file read. Callers use this to
    /// choose a streaming path only where it actually bounds memory.
    fn supports_random_read(&self) -> bool {
        false
    }

    async fn write_bytes(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError>;

    /// Publish fully written bytes only if the reviewed destination is still absent.
    /// None denotes a collision. Other worlds must explicitly support this guarantee.
    async fn create_bytes_if_absent(
        &self,
        _path: &Path,
        _approved: &Path,
        _bytes: &[u8],
        _cancel: &CancellationToken,
    ) -> Result<Option<FileObservation>, FsError> {
        Err(FsError::io(
            "This filesystem cannot publish a guarded create",
        ))
    }

    /// Atomically publish a whole file at the reviewed target. Return its new
    /// observation and the version it replaced (None when created).
    async fn publish_bytes(
        &self,
        _path: &Path,
        _approved: &Path,
        _bytes: &[u8],
        _cancel: &CancellationToken,
    ) -> Result<(FileObservation, Option<String>), FsError> {
        Err(FsError::io(
            "This filesystem cannot atomically publish a file",
        ))
    }

    /// Replace an existing regular file at the reviewed path and version.
    async fn replace_bytes_if_version(
        &self,
        _path: &Path,
        _approved: &Path,
        _version: &str,
        _bytes: &[u8],
        _cancel: &CancellationToken,
    ) -> Result<FileObservation, FsError> {
        Err(FsError::io(
            "This filesystem cannot publish a guarded replacement",
        ))
    }

    /// Remove the regular file at the reviewed target, returning the removed version.
    async fn delete_file(
        &self,
        _path: &Path,
        _approved: &Path,
        _expected: Option<&str>,
        _cancel: &CancellationToken,
    ) -> Result<String, FsError> {
        Err(FsError::io("This filesystem cannot remove a reviewed file"))
    }

    /// Publish the reviewed source text (possibly edited) then remove the source.
    async fn move_file(
        &self,
        _source: ReviewedPath<'_>,
        _version: &str,
        _destination: ReviewedPath<'_>,
        _intent: MoveDestination<'_>,
        _bytes: &[u8],
        _cancel: &CancellationToken,
    ) -> Result<MoveReceipt, FsError> {
        Err(FsError::io("This filesystem cannot move a reviewed file"))
    }

    /// Create `path` and every missing ancestor.
    ///
    /// Separate from [`write_bytes`](Self::write_bytes) (which creates parents on
    /// its own) because a caller that wants to report *which* step failed — "could
    /// not create the parent directory" rather than "could not write" — has to be
    /// able to do the two in sequence.
    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError>;

    /// Direct children of `path`, one level, sorted by name.
    ///
    /// Deliberately **unfiltered**: a world reports what is there. Which entries
    /// are worth showing, which subtrees are too noisy to descend into, and how
    /// deep to go are the caller's policy — and a world that quietly hid
    /// `node_modules` would be answering a presentation question on behalf of a
    /// tool that has its own opinion about it, leaving two skip-lists to disagree.
    async fn list(&self, path: &Path) -> Result<Vec<DirEntry>, FsError>;

    async fn info(&self, path: &Path) -> Result<FileInfo, FsError>;

    /// Observe a target's type, size and opaque freshness token. Missing targets
    /// are None. Worlds without identity metadata must decline the observation.
    async fn versioned_info(&self, _path: &Path) -> Result<Option<FileObservation>, FsError> {
        Err(FsError::io("This world does not provide file versions"))
    }

    /// Inspect the directory entry itself, including dangling links.
    async fn entry_info(&self, _path: &Path) -> Result<Option<FileObservation>, FsError> {
        Err(FsError::io("This world does not provide entry metadata"))
    }

    /// Resolve and fence the parent without dereferencing the final component.
    async fn canonical_entry(&self, path: &Path) -> Result<PathBuf, FsError> {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            match self.canonicalize(parent).await {
                Ok(dir) => return Ok(dir.join(name)),
                Err(error) => {
                    // A world may expose a root or a single file but not its parent.
                    if self.canonicalize(path).await.as_deref() == Ok(path) {
                        return Ok(path.to_owned());
                    }
                    return Err(error);
                }
            }
        }
        self.canonicalize(path).await
    }

    /// The real path, with symlinks resolved and containment applied.
    ///
    /// Required because a *gate* — a policy that decides whether a write may
    /// happen — has to compare real paths, and a gate that canonicalizes
    /// through `std::fs` while the tool it guards writes through a remote world
    /// is checking one machine and permitting another.
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError>;

    /// Observe a file (including one awaiting creation) or a directory's direct entries.
    /// The subscription is ready when this returns.
    async fn watch(&self, _target: ReviewedPath<'_>) -> Result<Box<dyn FileWatch>, FsError> {
        Err(FsError::io("filesystem watching unavailable in this world"))
    }

    // ---- derived, overridable -------------------------------------------

    /// Every file under `root`, recursively, in the order the world walks them.
    ///
    /// `skip_dir` is the **caller's** policy — directories it does not want
    /// descended (`target`, `node_modules`, …) — for the same reason
    /// [`list`](Self::list) takes no skip-list: which subtrees are noise is the
    /// tool's opinion, and two tools hold different ones. What the world adds on
    /// top is its own notion of what is *part of* its tree: hidden entries are
    /// left out, and a world that has ignore files honours them. The default
    /// here honours none — reading a tree's `.gitignore` chain and the host's
    /// global excludes is the local world's business (see `LocalFs`), and a
    /// remote world knows its own — so it is the plain tree minus dotfiles and
    /// the caller's skips, built on [`list`](Self::list). A world with a git
    /// tree should override.
    ///
    /// This is the primitive `glob` and `grep` walk with. Before it existed
    /// they walked the host disk directly and were the two tools a fenced world
    /// could not contain.
    ///
    /// `cancel` is the caller's stop: a walk is the one thing here that can run
    /// for minutes on a large tree, and a person who pressed stop should not
    /// wait out the rest of it. A cancelled walk gives back what it had when it
    /// noticed — the caller decides whether that is an answer or a refusal.
    /// Callers with nothing to stop pass a token nobody cancels.
    async fn walk(
        &self,
        root: &Path,
        skip_dir: &SkipDir,
        cancel: &CancellationToken,
    ) -> Result<Vec<PathBuf>, FsError> {
        let mut files = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            if cancel.is_cancelled() {
                break;
            }
            let mut subdirs = Vec::new();
            for entry in self.list(&dir).await? {
                let name = entry
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if name.starts_with('.') {
                    continue;
                }
                if entry.is_dir {
                    if !skip_dir(&entry.path) {
                        subdirs.push(entry.path);
                    }
                } else {
                    files.push(entry.path);
                }
            }
            // Depth-first in listing order, so the result reads like a tree.
            pending.extend(subdirs.into_iter().rev());
        }
        Ok(files)
    }

    /// Options-aware discovery. Worlds with different filter semantics must override
    /// this method rather than silently accepting an option they cannot implement.
    async fn walk_with_options(
        &self,
        root: &Path,
        skip_dir: &SkipDir,
        cancel: &CancellationToken,
        options: &WalkOptions,
    ) -> Result<WalkResult, FsError> {
        if !options.respect_gitignore || options.include_hidden || options.follow_symlinks {
            return Err(FsError::io(
                "this filesystem does not support alternate discovery filters",
            ));
        }
        let mut files = self.walk(root, skip_dir, cancel).await?;
        let scan = ScanReport {
            entries_scanned: files.len(),
            entry_limit_reached: files.len() > options.max_entries,
            ..Default::default()
        };
        files.truncate(options.max_entries);
        Ok(WalkResult { files, scan })
    }

    /// Search file contents under `root`.
    ///
    /// Derived from [`walk`](Self::walk) + [`read_bytes`](Self::read_bytes):
    /// correct in any world, at the cost of reading each file whole. The local
    /// world overrides it with a streaming searcher whose memory is bounded per
    /// line, not per file; a remote world would override it with its own
    /// `ripgrep` and return the lines — which is the shape a sandbox wants
    /// anyway. What a caller decides (the pattern, the caps, what to skip) and
    /// what it renders stay with the caller.
    #[cfg(feature = "tools")]
    async fn search(&self, root: &Path, query: &SearchQuery) -> Result<SearchResult, FsError> {
        let matcher = build_matcher(query)?;
        let mut searcher = build_searcher(query.context, &matcher);
        let mut result = SearchResult::default();
        let walked = self
            .walk_with_options(root, &query.skip_dir, &query.cancel, &query.walk)
            .await?;
        result.scan = walked.scan;
        for path in walked.files {
            if result.matches >= query.max_matches
                || result.scan.byte_limit_reached
                || query.cancel.is_cancelled()
            {
                break;
            }
            if (query.skip_file)(&path) {
                continue;
            }
            let Ok(bytes) = self.read_bytes(&path).await else {
                continue;
            };
            result.files_searched += 1;
            let sink = CollectingSink::new(&path, &matcher, &mut result, query.max_matches);
            let text = legacy_text(&path, &bytes);
            let bytes = text.as_ref().map_or(&bytes[..], |text| text.as_bytes());
            let _ = searcher.search_slice(&matcher, bytes, sink);
        }
        result.scan.result_limit_reached = result.matches >= query.max_matches;
        Ok(result)
    }

    async fn read_text(&self, path: &Path) -> Result<String, FsError> {
        let bytes = self.read_bytes(path).await?;
        String::from_utf8(bytes).map_err(|_| FsError {
            kind: FsErrorKind::NotText,
            message: format!("{} is not UTF-8 text", path.display()),
        })
    }

    async fn write_text(&self, path: &Path, content: &str) -> Result<(), FsError> {
        self.write_bytes(path, content.as_bytes()).await
    }

    /// Write text, retaining at most `max_previous_bytes` of complete previous text
    /// for display where supported. Writes that cannot capture it still proceed.
    async fn write_text_with_previous(
        &self,
        path: &Path,
        content: &str,
        _max_previous_bytes: usize,
    ) -> Result<PreviousText, FsError> {
        self.write_text(path, content).await?;
        Ok(PreviousText::Unavailable)
    }

    /// Replace the single occurrence of `old` with `new`.
    ///
    /// Default-implemented over read + write, but overridable: a world with real
    /// atomicity should do the match and the rewrite in one critical section
    /// rather than leaving a read-modify-write race in the open.
    async fn edit_text(&self, path: &Path, old: &str, new: &str) -> Result<(), FsError> {
        let content = self.read_text(path).await?;
        let Some(index) = content.find(old) else {
            return Err(FsError {
                kind: FsErrorKind::NotFound,
                message: "the text to replace was not found".into(),
            });
        };
        if content[index + old.len()..].contains(old) {
            return Err(FsError::denied(
                "the text to replace is not unique; include more context",
            ));
        }
        let mut updated = String::with_capacity(content.len() - old.len() + new.len());
        updated.push_str(&content[..index]);
        updated.push_str(new);
        updated.push_str(&content[index + old.len()..]);
        self.write_text(path, &updated).await
    }
}

// ---- the process seam ----------------------------------------------------

/// What a caller can say about a command *before* it starts.
///
/// Two things that look like they belong here are deliberately absent, for the
/// same reason the skip-list is absent from [`FileSystem::list`]: they are the
/// caller's policy, and the callers disagree.
///
/// * **A timeout.** The foreground tool wants a hard wall-clock ceiling it can
///   report as advice ("pass a larger `timeout`"); a background job wants none
///   at all; a streaming runner wants to kill on *silence* rather than on
///   duration. A world that owned the timeout would be answering a question its
///   own callers answer three different ways, and the one that disagreed would
///   have to reach around it.
/// * **An output cap.** Truncation is a presentation decision made against a
///   model's context budget, and it needs the bytes in hand to decide which end
///   to keep. A world that dropped them has destroyed what the caller was going
///   to choose from.
///
/// Both are expressible on the handle: hold the timeout yourself and call
/// [`Process::kill`] when it fires.
#[derive(Clone, Debug, Default)]
pub struct SpawnOptions {
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
}

/// One piece of output, in arrival order, **undecoded**.
///
/// Bytes rather than `String` for the same reason [`FileSystem`] reads bytes: a
/// chunk boundary can land in the middle of a multi-byte character, and a
/// decoder applied per chunk would turn that into a replacement character that
/// no later concatenation can undo. Worse, a lossy decode of a non-UTF-8 chunk
/// can produce an empty string, which a reader loop mistakes for EOF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chunk {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

impl Chunk {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Chunk::Stdout(b) | Chunk::Stderr(b) => b,
        }
    }
}

/// How a process ended, as far as the world can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    /// `None` when the process was terminated by a signal rather than exiting.
    pub code: Option<i32>,
    /// The signal that terminated it, where the world has one. Carried
    /// separately rather than folded into `code` because callers disagree on
    /// the fold: the foreground tool says "terminated by signal", a background
    /// job reports the shell's `128 + signal` so an OOM-kill reads as `137`.
    pub signal: Option<i32>,
}

impl Exit {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// The shell convention: the code, or `128 + signal`, or `-1` when neither
    /// is known.
    pub fn code_or_signal(&self) -> i32 {
        self.code
            .or_else(|| self.signal.map(|sig| 128 + sig))
            .unwrap_or(-1)
    }
}

/// Everything a command produced, once it is over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Collected {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit: Exit,
}

/// The retained bytes of one process stream. A gap is kept out of the bytes
/// so the shell can decode both sides before adding the display marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapturedOutput {
    Whole(Vec<u8>),
    Truncated {
        head: Vec<u8>,
        tail: Vec<u8>,
        omitted: u64,
    },
}

impl CapturedOutput {
    fn into_whole(self) -> Result<Vec<u8>, String> {
        match self {
            Self::Whole(bytes) => Ok(bytes),
            Self::Truncated { .. } => Err("uncapped process output was truncated".into()),
        }
    }

    fn decode_with(self, decode: impl Fn(&[u8]) -> String) -> String {
        match self {
            Self::Whole(bytes) => decode(&bytes),
            Self::Truncated {
                head,
                tail,
                omitted,
            } => with_capture_gap(decode(&head), decode(&tail), omitted),
        }
    }
}

pub(crate) fn with_capture_gap(mut head: String, tail: String, omitted: u64) -> String {
    use std::fmt::Write;
    let _ = write!(
        head,
        "\n[atomcode: captured output truncated - {omitted} bytes omitted]\n"
    );
    head.push_str(&tail);
    head
}

/// Process exit status and the retained portions of both streams.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CappedCollected {
    pub stdout: CapturedOutput,
    pub stderr: CapturedOutput,
    pub exit: Exit,
}

/// A byte stream that keeps at most `cap` bytes: the head and the tail.
///
/// A command that prints without end (`yes`, `cat /dev/urandom`) must not grow
/// this process without bound. The caller chooses `cap`; the head gets the
/// larger share — the opening (a diff header, a log's first lines) is usually
/// the more useful half — and the tail keeps the most recent bytes (the error,
/// the status). [`CappedBytes::finish`] reports the dropped bytes separately.
///
/// A small delta merges into the back chunk, so a world that yields one byte at
/// a time costs one entry per [`TAIL_CHUNK_BYTES`], not one per byte.
const TAIL_CHUNK_BYTES: usize = 4 * 1024;

pub(crate) struct CappedBytes {
    head: Vec<u8>,
    /// Tail chunks, oldest first. Whole chunks are dropped from the front, so a
    /// steady stream costs a memcpy per chunk rather than two ring operations
    /// per byte.
    tail: std::collections::VecDeque<Vec<u8>>,
    tail_bytes: usize,
    head_cap: usize,
    tail_cap: usize,
    total: u64,
}

impl CappedBytes {
    pub(crate) fn new(cap: usize) -> Self {
        let head_cap = cap - cap / 4;
        Self {
            head: Vec::new(),
            tail: std::collections::VecDeque::new(),
            tail_bytes: 0,
            head_cap,
            tail_cap: cap.saturating_sub(head_cap),
            total: 0,
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len() as u64);
        let mut rest = bytes;
        if self.head.len() < self.head_cap {
            let take = (self.head_cap - self.head.len()).min(rest.len());
            self.head.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
        }
        if rest.is_empty() || self.tail_cap == 0 {
            return;
        }
        if rest.len() >= self.tail_cap {
            // The new bytes alone are at least the whole tail: keep only their
            // last `tail_cap`. Pushing them all first would defeat the bound.
            self.tail.clear();
            self.tail_bytes = 0;
            self.tail
                .push_back(rest[rest.len() - self.tail_cap..].to_vec());
            self.tail_bytes = self.tail_cap;
            return;
        }
        // Merge a small delta into the back chunk. One byte at a time would
        // otherwise create one heap entry per byte. The chunk stops growing at
        // `TAIL_CHUNK_BYTES`; the next delta starts a new one.
        if let Some(back) = self.tail.back_mut() {
            if back.len() < TAIL_CHUNK_BYTES {
                back.extend_from_slice(rest);
                self.tail_bytes += rest.len();
                self.trim_tail();
                return;
            }
        }
        self.tail.push_back(rest.to_vec());
        self.tail_bytes += rest.len();
        self.trim_tail();
    }

    /// Drop whole front chunks while the tail still covers `tail_cap` without
    /// them. The retained bytes may exceed `tail_cap` by less than one chunk;
    /// [`CappedBytes::finish`] trims that excess. No partial drain here, so a
    /// steady stream never memmoves the tail.
    fn trim_tail(&mut self) {
        while let Some(front) = self.tail.front() {
            if self.tail_bytes - front.len() < self.tail_cap {
                break;
            }
            self.tail_bytes -= front.len();
            self.tail.pop_front();
        }
    }

    pub(crate) fn finish(self) -> CapturedOutput {
        let total = self.total;
        let tail_bytes = self.tail_bytes;
        let mut tail = Vec::with_capacity(tail_bytes);
        for chunk in self.tail {
            tail.extend_from_slice(&chunk);
        }
        // The buffer may exceed `tail_cap` by less than one chunk; keep the
        // most recent `tail_cap` bytes.
        let excess = tail_bytes.saturating_sub(self.tail_cap);
        if excess > 0 {
            tail.drain(..excess);
        }
        let mut head = self.head;
        let omitted = total.saturating_sub((head.len() + tail.len()) as u64);
        if omitted == 0 {
            head.extend(tail);
            CapturedOutput::Whole(head)
        } else {
            CapturedOutput::Truncated {
                head,
                tail,
                omitted,
            }
        }
    }
}

/// One output stream while it is being collected: whole, or bounded.
enum Retained {
    Whole(Vec<u8>),
    Capped(CappedBytes),
}

impl Retained {
    fn new(cap: Option<usize>) -> Self {
        match cap {
            Some(cap) => Retained::Capped(CappedBytes::new(cap)),
            None => Retained::Whole(Vec::new()),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        match self {
            Retained::Whole(out) => out.extend_from_slice(bytes),
            Retained::Capped(out) => out.push(bytes),
        }
    }

    fn finish(self) -> CapturedOutput {
        match self {
            Retained::Whole(out) => CapturedOutput::Whole(out),
            Retained::Capped(out) => out.finish(),
        }
    }
}

/// A command that is already running.
///
/// # Why a handle and not `run() -> Output`
///
/// The seam used to hand back a collected result with a `timed_out: bool` on it.
/// That shape cannot carry what a real shell tool does, in two escalating ways:
///
/// 1. **The result type was lossy.** One flag has to stand in for "exited",
///    "killed on a wall-clock ceiling", "killed because it went silent" and
///    "terminated by a signal" — four outcomes the caller reports differently,
///    because only some of them are the model's to fix.
/// 2. **It had no way to say "stop".** A person pressing escape has to reach a
///    process that is *mid-flight*. `run()` owns the child until it returns, so
///    the only cancellation available is dropping the future — which kills the
///    direct child and orphans the tree it spawned.
///
/// Hence a handle. And hence `&self` on every method rather than `&mut self`:
/// the whole point is to await the exit in one `select!` arm while killing from
/// another, and a `&mut self` handle makes that un-expressible — the cancel arm
/// would need a borrow the waiting arm is already holding. An implementation
/// keeps whatever it needs for the kill (a process-group id, a job object)
/// *beside* the child rather than inside it.
#[async_trait]
pub trait Process: Send + Sync {
    /// The next chunk of output, or `None` once the process's pipes are closed.
    ///
    /// Note that pipe EOF is not process exit: a grandchild that inherited
    /// stdout (`some-daemon &`) holds the pipe open after the shell itself is
    /// gone. A caller that must not wait for it needs its own bound.
    async fn next_chunk(&self) -> Option<Chunk>;

    /// Wait for the process to exit. Idempotent: later calls return the same
    /// answer rather than blocking forever on an already-reaped child.
    async fn wait(&self) -> Result<Exit, String>;

    /// Kill the process **and everything it spawned**, now.
    ///
    /// Tree-wide rather than child-only because the child is a shell: killing
    /// `bash` while leaving the `cargo` it launched is how a "cancelled" command
    /// keeps holding the build lock.
    async fn kill(&self);

    /// Observe the shell's exit for a background reader. A local Unix process
    /// keeps the leader's identity reserved until the reader calls `wait`.
    async fn wait_for_background_exit(&self) -> Result<Exit, String> {
        self.wait().await
    }

    /// Signal a background job and report whether the signal was accepted.
    /// After shell exit, only worlds with a stable tree handle may opt in.
    async fn signal_background(&self, shell_exited: bool) -> bool {
        if shell_exited {
            return false;
        }
        self.kill().await;
        true
    }

    /// Stop a reviewed batch and confirm that its managed process range is empty.
    /// Drop any concurrent stream/wait future before invoking this operation.
    async fn cancel_batch(&self) -> Result<Exit, String> {
        self.kill().await;
        self.wait().await?;
        Err("process range cannot be observed by this provider".into())
    }

    /// Ask the tree to stop, then make it. Where the world has a gentler
    /// signal it goes first, with a short grace — long enough for a dev server
    /// to release its port and flush its log, short enough that it still feels
    /// like a Ctrl-C. Defaults to [`kill`](Self::kill), so a world without the
    /// distinction is not obliged to invent one.
    async fn terminate(&self) {
        self.kill().await;
    }

    /// Read the output until the process has exited and its output has ended,
    /// then answer — the shape a caller that only wants the finished result
    /// would otherwise write for itself.
    ///
    /// **The process exiting ends the wait, not its pipes closing.** Something
    /// the command left running on purpose — `node server.js &`, `start /b` —
    /// inherits stdout and keeps it open; waiting for EOF waited for the server
    /// to stop, so the call sat until its timeout and the timeout killed the
    /// server it had just started. Once the process has exited, what is still
    /// coming is read until the pipes go quiet for [`POST_EXIT_IDLE`], and for
    /// at most [`POST_EXIT_DRAIN`], and the result returned (oh-my-pi: 250 ms
    /// idle, 2 s cap; codex a flat 2 s).
    ///
    /// Provided rather than required so a world implements the three primitives
    /// and inherits this, and so it cannot disagree with them.
    async fn collect(&self) -> Result<Collected, String> {
        Ok(self
            .collect_within(None)
            .await?
            .expect("no limit, so collection never gives up"))
    }

    /// [`collect`](Self::collect) that gives up — `Ok(None)` — if the process
    /// is still running when `limit` runs out.
    ///
    /// The limit covers the process running, never the drain after it exits:
    /// a caller that wrapped `collect` in a timeout could land the timeout
    /// inside those two seconds, kill what the command had just left running,
    /// and report a command that finished as one that timed out.
    async fn collect_within(
        &self,
        limit: Option<std::time::Duration>,
    ) -> Result<Option<Collected>, String> {
        let Some(output) = self.collect_within_capped(limit, None).await? else {
            return Ok(None);
        };
        Ok(Some(Collected {
            stdout: output.stdout.into_whole()?,
            stderr: output.stderr.into_whole()?,
            exit: output.exit,
        }))
    }

    /// [`collect_within`](Self::collect_within) that retains at most `cap` bytes
    /// of each stream.
    ///
    /// The head and tail stay separate when bytes are dropped. `None` keeps
    /// everything, as in [`collect_within`](Self::collect_within).
    async fn collect_within_capped(
        &self,
        limit: Option<std::time::Duration>,
        cap: Option<usize>,
    ) -> Result<Option<CappedCollected>, String> {
        self.collect_within_capped_observing(limit, cap, None).await
    }

    /// The same collection lifecycle, with a synchronous observer for chunks
    /// consumed during execution and the post-exit drain.
    async fn collect_within_capped_observing(
        &self,
        limit: Option<std::time::Duration>,
        cap: Option<usize>,
        mut observe: Option<&mut (dyn for<'a> FnMut(&'a Chunk) + Send)>,
    ) -> Result<Option<CappedCollected>, String> {
        let mut stdout = Retained::new(cap);
        let mut stderr = Retained::new(cap);
        let mut take = |chunk: Chunk| {
            if let Some(observe) = observe.as_mut() {
                observe(&chunk);
            }
            match chunk {
                Chunk::Stdout(bytes) => stdout.push(&bytes),
                Chunk::Stderr(bytes) => stderr.push(&bytes),
            }
        };
        let Some(exit) = self.stream_within(limit, &mut take).await? else {
            return Ok(None);
        };
        Ok(Some(CappedCollected {
            stdout: stdout.finish(),
            stderr: stderr.finish(),
            exit,
        }))
    }

    /// Drain a running process with the same deadline and post-exit rules
    /// as collection, letting the caller decide which output to retain.
    async fn stream_within(
        &self,
        limit: Option<std::time::Duration>,
        take: &mut (dyn FnMut(Chunk) + Send),
    ) -> Result<Option<Exit>, String> {
        let deadline = limit.map(|limit| tokio::time::Instant::now() + limit);
        let running_out = || async move {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        let exit = loop {
            tokio::select! {
                chunk = self.next_chunk() => match chunk {
                    Some(chunk) => take(chunk),
                    // Output ended first: the process is ending or has.
                    None => tokio::select! {
                        exit = self.wait() => break exit?,
                        _ = running_out() => return Ok(None),
                    },
                },
                exit = self.wait() => {
                    let exit = exit?;
                    let drained = tokio::time::Instant::now() + POST_EXIT_DRAIN;
                    loop {
                        let quiet = tokio::time::Instant::now() + POST_EXIT_IDLE;
                        match tokio::time::timeout_at(drained.min(quiet), self.next_chunk())
                            .await
                        {
                            Ok(Some(chunk)) => take(chunk),
                            Ok(None) | Err(_) => break,
                        }
                    }
                    break exit;
                }
                _ = running_out() => return Ok(None),
            }
        };
        Ok(Some(exit))
    }
}

/// How long [`Process::collect`] keeps reading after the process has exited,
/// for output still in the pipes — and no longer, since a process the command
/// left running may hold them open for as long as it lives.
pub const POST_EXIT_DRAIN: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the pipes may stay silent after the process has exited before
/// [`Process::collect`] stops reading. What the process itself wrote is
/// already in the pipe when it exits; a server it left running that has
/// nothing to say should not make the answer wait the whole
/// [`POST_EXIT_DRAIN`].
pub const POST_EXIT_IDLE: std::time::Duration = std::time::Duration::from_millis(250);

/// Why a command could not be started — the same split as [`FsError::is_denied`],
/// because a caller reports the two halves differently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnError {
    /// The world cannot run this command *as written*, and says what to change.
    /// This one is the model's to fix, so it goes back verbatim.
    Unsupported(String),
    /// The world tried and could not start the process.
    Failed(String),
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpawnError::Unsupported(m) | SpawnError::Failed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for SpawnError {}

/// Syntax the world's string-based shell executor understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellDialect {
    Bash,
    Cmd,
    PowerShell,
}

/// Shell execution for one world. Shell discovery and process ownership belong
/// to that world. Trusted probes may opt into direct argv execution through
/// `spawn_program`; unsupported worlds never fall back to the local machine.
#[async_trait]
pub trait Shell: Send + Sync {
    fn describe(&self) -> String;

    /// Existing non-local worlds historically speak Bash unless declared otherwise.
    fn dialect(&self) -> ShellDialect {
        ShellDialect::Bash
    }

    /// Execute a program directly, without interpreting its arguments as shell
    /// source. A world must implement this itself; quoting into `spawn` or
    /// running a remote world's command on the local host is not a fallback.
    async fn spawn_program(
        &self,
        _program: &str,
        _arguments: &[String],
        _options: &SpawnOptions,
    ) -> Result<Arc<dyn Process>, SpawnError> {
        Err(SpawnError::Unsupported(
            "This execution world does not support direct program execution".into(),
        ))
    }

    /// Optional PowerShell executor in THIS world. Remote worlds must opt in;
    /// absence must never cause execution on the local host instead.
    async fn powershell(&self) -> Option<Arc<dyn Shell>> {
        None
    }

    /// Start `command`. Returns once the process exists, not once it is done.
    async fn spawn(
        &self,
        command: &str,
        options: &SpawnOptions,
    ) -> Result<Arc<dyn Process>, SpawnError>;

    /// Run with a caller-supplied environment and optional finite input. The
    /// world must not inherit ambient variables or inject interactive helpers.
    /// Return the handle while input and output can still be in flight.
    async fn spawn_batch(
        &self,
        _command: &str,
        _options: &SpawnOptions,
        _stdin: Option<Vec<u8>>,
    ) -> Result<Arc<dyn Process>, SpawnError> {
        Err(SpawnError::Unsupported(
            "This execution world does not support batch shell input and environment".into(),
        ))
    }

    /// Turn this world's output bytes into text.
    ///
    /// A world property, not a caller's utility: what encoding a command's
    /// output is in depends on the machine it ran on — a Windows console code
    /// page, a legacy locale — and a caller that answered that by probing *its
    /// own* host would be decoding a remote world's bytes with the local
    /// machine's answer. The default is the one every non-local world should
    /// need: UTF-8.
    fn decode(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    /// Decode output that begins in the middle of a stream, and so perhaps in the
    /// middle of a character. `before` is what came right before it, as much of it
    /// as is needed to complete one, and empty when that is gone.
    fn decode_piece(&self, _before: &[u8], bytes: &[u8]) -> String {
        self.decode(bytes)
    }

    /// Decode captured output and render any gap as text. Shells that detect
    /// encoding from a stream header can reuse that encoding for the tail.
    fn decode_capture(&self, output: CapturedOutput) -> String {
        output.decode_with(|bytes| self.decode(bytes))
    }
} // ---- the local world -----------------------------------------------------

/// This machine's shell. Lives beside the bash tool because "which shell is on
/// this machine and how is its tree reaped" is several hundred lines of platform
/// probing with its own tests, and the seam above is the part a *different*
/// world needs; re-exported here so the worlds are found in one place.
#[cfg(feature = "tools")]
pub use crate::tools::bash::LocalShell;

/// The local disk, fenced to a root, optionally read-only.
///
/// Containment lives here rather than in each tool: a consumer cannot forget to
/// call it, and a different world enforces its own boundary its own way.
#[derive(Clone)]
pub struct LocalFs {
    /// `None` means **no containment**: the path is used exactly as given.
    ///
    /// That is the default a tool gets when nobody hands it a world, and it
    /// reproduces byte for byte what these tools did before this seam existed —
    /// a direct `std::fs` call on a path the tool already resolved. Adopting the
    /// seam therefore changes no behaviour anywhere until an assembly actually
    /// chooses a different world.
    root: Option<PathBuf>,
    read_only: bool,
    /// Fence the **write** side only ([`Self::writes_fenced`]).
    ///
    /// Reads are the world's own business: an agent told to work inside one
    /// checkout still has to read its dependency cache, a sibling repository, a
    /// file under `~`. What it must not do is *change* anything out there, and
    /// that is a boundary about writes. Fencing reads instead would refuse the
    /// lookup long before any question could be asked about the change, which
    /// is the wrong question at the wrong moment.
    writes_only: bool,
    /// Places outside `root` this world may still write to.
    ///
    /// The machine's temp directory first: "isolated to my checkout" is not
    /// "unable to make a scratch file", and a world that broke that would break
    /// the toolchain rather than the boundary.
    also_writable: Vec<PathBuf>,
    /// Captured real locations; bool distinguishes directory trees from exact files.
    also_readable: Vec<(PathBuf, bool)>,
}

impl LocalFs {
    /// The transparent default: plain local I/O, no fence, no read-only.
    ///
    /// Path resolution stays where it already is — in the tool, against its
    /// `ToolContext::working_dir`. This world only performs the I/O, which is
    /// what makes adopting it a no-op for every existing caller.
    pub fn unfenced() -> Self {
        Self {
            root: None,
            read_only: false,
            writes_only: false,
            also_writable: Vec::new(),
            also_readable: Vec::new(),
        }
    }

    /// Local I/O fenced to `root`, with optional explicit read-only grants.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
            read_only: false,
            writes_only: false,
            also_writable: Vec::new(),
            also_readable: Vec::new(),
        }
    }

    /// A world that refuses every mutation at the boundary.
    ///
    /// Not a policy: there is no configuration of the layers above that can talk
    /// this into writing.
    pub fn read_only(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
            read_only: true,
            writes_only: false,
            also_writable: Vec::new(),
            also_readable: Vec::new(),
        }
    }

    /// Read-only with no fence — for an audit that may roam but may not write.
    pub fn read_only_unfenced() -> Self {
        Self {
            root: None,
            read_only: true,
            writes_only: false,
            also_writable: Vec::new(),
            also_readable: Vec::new(),
        }
    }

    /// **Writes fenced to `root`, reads unfenced.**
    ///
    /// For a checkout a person deliberately stepped into: the point is that
    /// nothing outside it gets changed, not that nothing outside it may be
    /// looked at. Reads keep whatever reach the unfenced world had, so the
    /// only difference a caller can observe is a refused mutation — and a
    /// mutation outside the fence is exactly what they asked to be stopped.
    pub fn writes_fenced(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
            read_only: false,
            writes_only: true,
            also_writable: Vec::new(),
            also_readable: Vec::new(),
        }
    }

    /// Also allow writes under `dir`, outside the fence (see
    /// [`Self::also_writable`]).
    pub fn also_writable(mut self, dir: impl Into<PathBuf>) -> Self {
        self.also_writable.push(dir.into());
        self
    }

    /// Grant reads to an existing directory tree or one file. Capture its real
    /// location now; a later retargeted symlink cannot widen this grant.
    pub fn also_readable(mut self, path: impl AsRef<Path>) -> Self {
        if let Ok(real) = path.as_ref().canonicalize() {
            if let Ok(metadata) = std::fs::metadata(&real) {
                if metadata.is_dir() || metadata.is_file() {
                    self.also_readable.push((real, metadata.is_dir()));
                }
            }
        }
        self
    }

    /// Resolve a model-supplied read path inside the root or an explicit read
    /// grant. Symlinks are resolved where the path exists, so a link out of
    /// the tree is caught rather than followed.
    ///
    /// With no root, the path is returned untouched: an unfenced world performs
    /// I/O and nothing else. A **writes-only** world ([`Self::writes_fenced`])
    /// takes this path too — its fence is applied by [`Self::resolve_write`],
    /// which is the only door a mutation comes through.
    fn resolve(&self, path: &Path) -> Result<PathBuf, FsError> {
        let Some(root_dir) = self.root.as_ref() else {
            return Ok(path.to_path_buf());
        };
        if self.writes_only {
            // Reads are not this world's business, and neither is containment
            // for them. What still applies is the *root's* meaning for a
            // relative path: a tool hands over `src/main.rs` and means it under
            // the working directory, fence or no fence.
            return Ok(if path.is_absolute() {
                path.to_path_buf()
            } else {
                root_dir.join(path)
            });
        }
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root_dir.join(path)
        };
        let full = Self::real_path(&joined)?;
        let root = root_dir.canonicalize().unwrap_or_else(|_| root_dir.clone());
        if !full.starts_with(&root)
            && !self.also_readable.iter().any(|(allowed, directory)| {
                if *directory {
                    full.starts_with(allowed)
                } else {
                    full == *allowed
                }
            })
        {
            return Err(FsError::denied(format!(
                "{} is outside the world's root {}",
                full.display(),
                root.display()
            )));
        }
        Ok(full)
    }

    /// Where a mutation to `path` may land, or why it may not.
    ///
    /// Two rules, and the second is not an exception to the first: the fence
    /// itself (mutations stay inside it), and the few places outside it this
    /// world was still told it may write ([`Self::also_writable`] — the
    /// machine's temp directory, in practice). Refused otherwise, whatever the
    /// path is and whoever asked.
    ///
    /// Only ever reached for a write: reads go through [`Self::resolve`], which
    /// for a writes-only world imposes nothing.
    fn resolve_write(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.deny_write()?;
        let Some(root_dir) = self.root.as_ref() else {
            return Ok(path.to_path_buf());
        };
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root_dir.join(path)
        };
        let full = Self::real_path(&joined)?;
        let root = root_dir.canonicalize().unwrap_or_else(|_| root_dir.clone());
        let inside = full.starts_with(&root)
            || self.also_writable.iter().any(|allow| {
                let allow = allow.canonicalize().unwrap_or_else(|_| allow.clone());
                full.starts_with(&allow)
            });
        if !inside {
            return Err(FsError::denied(format!(
                "{} is outside the world's root {}",
                full.display(),
                root.display()
            )));
        }
        Ok(full)
    }

    /// The real path of something that may not exist yet, so that a write to it gets a
    /// real-path check like any other: see [`crate::pathutil::landing_path`].
    fn real_path(joined: &Path) -> Result<PathBuf, FsError> {
        crate::pathutil::landing_path(joined).map_err(|error| FsError::denied(error.to_string()))
    }

    fn deny_write(&self) -> Result<(), FsError> {
        if self.read_only {
            return Err(FsError::denied("this filesystem world is read-only"));
        }
        Ok(())
    }
}

// Fixed storage even for a single giant line; the read cap also covers growth
// after metadata inspection. A partial/error count is never reported as exact.
async fn count_reader_lines(
    reader: impl tokio::io::AsyncRead + Unpin,
    max_bytes: u64,
) -> Result<Option<usize>, FsError> {
    use tokio::io::AsyncReadExt;
    let mut reader = reader.take(max_bytes.saturating_add(1));
    let mut buffer = [0u8; 16 * 1024];
    let mut total = 0u64;
    let mut lines = 0usize;
    let mut last = None;
    loop {
        let read = reader.read(&mut buffer).await.map_err(FsError::io)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > max_bytes {
            return Ok(None);
        }
        lines += buffer[..read].iter().filter(|&&byte| byte == b'\n').count();
        last = Some(buffer[read - 1]);
    }
    Ok(Some(
        lines + usize::from(last.is_some_and(|byte| byte != b'\n')),
    ))
}

// One `read(2)` may return fewer bytes than requested without being at EOF: an
// interrupted syscall, or a network / FUSE filesystem serving a short chunk.
// Loop until `len` bytes or EOF so a short result really means end of file, as
// `FileSystem::read_at` promises.
async fn read_up_to(
    reader: impl tokio::io::AsyncRead + Unpin,
    len: usize,
) -> Result<Vec<u8>, FsError> {
    use tokio::io::AsyncReadExt;
    let limit = u64::try_from(len).unwrap_or(u64::MAX);
    // `Vec::with_capacity` reserves without zeroing, so a large `len` costs one
    // allocation and no memset; `read_to_end` fills only what the file has. Cap
    // the reservation: `len` is a caller-supplied request, not a promise that
    // many bytes exist, so reserving it whole could abort on a huge value.
    let mut buf = Vec::with_capacity(len.min(256 * 1024));
    reader
        .take(limit)
        .read_to_end(&mut buf)
        .await
        .map_err(FsError::io)?;
    Ok(buf)
}

/// Run a write to its end on the blocking pool. A caller dropped halfway (Esc
/// during an edit) must not leave the file between its old and new contents.
async fn run_write<T: Send + 'static>(
    write: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, FsError> {
    tokio::task::spawn_blocking(write)
        .await
        .map_err(FsError::io)?
        .map_err(FsError::io)
}

/// Write `bytes` as the whole contents of `path`, creating it if needed.
fn write_contents(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::{ErrorKind, Read};
    let regular = match std::fs::metadata(path) {
        Ok(meta) => meta.is_file(),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(mut file) => return fill_created(&mut file, path, bytes),
                // Made by someone else since, or a link to a missing file.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => path.is_file(),
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };
    if !regular {
        return std::fs::write(path, bytes);
    }
    let (mut file, readable) = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
    {
        Ok(file) => (file, true),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            (std::fs::OpenOptions::new().write(true).open(path)?, false)
        }
        Err(error) => return Err(error),
    };
    let old_len = file.metadata()?.len();
    let mut head = Vec::new();
    if readable {
        // Only what is about to be overwritten: the file may be far larger.
        (&mut file)
            .take(old_len.min(bytes.len() as u64))
            .read_to_end(&mut head)?;
    }
    overwrite(&mut file, old_len, &head, bytes)
}

/// Fill a file this call created; a partial one is removed again.
fn fill_created(file: &mut std::fs::File, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    file.write_all(bytes).inspect_err(|_| {
        let _ = std::fs::remove_file(path);
    })
}

/// Replace a file's contents through `file`, keeping its inode (links, owner,
/// mode, bind mounts), without emptying it first: a full disk used to leave
/// neither the old text nor the new. What makes the file longer is written
/// first, while the old text is untouched; a later failure puts `head`, the old
/// bytes from the start, back.
fn overwrite(
    file: &mut std::fs::File,
    old_len: u64,
    head: &[u8],
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let common = usize::try_from(old_len).map_or(bytes.len(), |old| old.min(bytes.len()));
    if common < bytes.len() {
        let grown = file
            .seek(SeekFrom::Start(old_len))
            .and_then(|_| file.write_all(&bytes[common..]));
        if let Err(error) = grown {
            let _ = file.set_len(old_len);
            return Err(error);
        }
    }
    let replaced = file.seek(SeekFrom::Start(0)).and_then(|_| {
        file.write_all(&bytes[..common])?;
        if (bytes.len() as u64) < old_len {
            file.set_len(bytes.len() as u64)?;
        }
        Ok(())
    });
    let Err(error) = replaced else {
        return Ok(());
    };
    let restored = head.len() >= common
        && file
            .seek(SeekFrom::Start(0))
            .and_then(|_| file.write_all(&head[..common]))
            .and_then(|_| file.set_len(old_len))
            .is_ok();
    if restored {
        return Err(error);
    }
    Err(std::io::Error::new(
        error.kind(),
        format!("{error}; the original contents could not be put back, so the file is damaged"),
    ))
}

#[async_trait]
impl FileSystem for LocalFs {
    fn describe(&self) -> String {
        // The write boundary is stated, because it is the one a reader of this
        // line needs to know about: "local at /x" would leave the reach of a
        // mutation to be guessed.
        let access = if self.read_only {
            "local (read-only)"
        } else if self.writes_only {
            "local (writes fenced)"
        } else {
            "local"
        };
        match &self.root {
            Some(root) => format!("{access} at {}", root.display()),
            None => format!("{access}, unfenced"),
        }
    }

    fn root(&self) -> PathBuf {
        self.root
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    async fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        let path = self.resolve(path)?;
        match tokio::fs::metadata(&path).await {
            Ok(meta) if meta.is_dir() => return Err(FsError::not_a_file(&path)),
            Ok(_) => {}
            Err(_) => return Err(FsError::not_found(&path)),
        }
        tokio::fs::read(&path).await.map_err(FsError::io)
    }

    async fn read_byte_range(
        &self,
        path: &Path,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, FsError> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let path = self.resolve(path)?;
        let map_error = |e: std::io::Error| match e.kind() {
            std::io::ErrorKind::NotFound => FsError::not_found(&path),
            std::io::ErrorKind::PermissionDenied => FsError::denied(e.to_string()),
            _ => FsError::io(e),
        };
        let mut options = tokio::fs::OpenOptions::new();
        options.read(true);
        // Opening a FIFO must not wait for a writer. Check the object actually
        // opened so a replacement between stat and open cannot evade this check.
        #[cfg(unix)]
        options.custom_flags(libc::O_NONBLOCK);
        // Windows requires FILE_FLAG_BACKUP_SEMANTICS to open a directory for
        // metadata and distinguish it from a permission failure.
        #[cfg(windows)]
        options.custom_flags(0x0200_0000);
        let mut file = options.open(&path).await.map_err(map_error)?;
        if !file.metadata().await.map_err(map_error)?.is_file() {
            return Err(FsError {
                kind: FsErrorKind::NotAFile,
                message: format!("{} is not a regular file", path.display()),
            });
        }
        if length == 0 {
            return Ok(Vec::new());
        }
        if offset != 0 {
            if offset > i64::MAX as u64 {
                return Ok(Vec::new());
            }
            file.seek(std::io::SeekFrom::Start(offset))
                .await
                .map_err(map_error)?;
        }
        let mut bytes = Vec::new();
        file.take(length)
            .read_to_end(&mut bytes)
            .await
            .map_err(map_error)?;
        Ok(bytes)
    }

    async fn count_lines_bounded(
        &self,
        path: &Path,
        max_bytes: u64,
    ) -> Result<Option<usize>, FsError> {
        let path = self.resolve(path)?;
        let meta = tokio::fs::metadata(&path).await.map_err(FsError::io)?;
        if !meta.is_file() || meta.len() > max_bytes {
            return Ok(None);
        }
        let file = tokio::fs::File::open(path).await.map_err(FsError::io)?;
        count_reader_lines(file, max_bytes).await
    }

    async fn read_at(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        self.read_byte_range(path, offset, len as u64).await
    }

    fn supports_random_read(&self) -> bool {
        true
    }

    async fn write_bytes(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        // `resolve_write`, not `resolve`: this is a mutation, and a write is the
        // only thing a writes-only world fences.
        let path = self.resolve_write(path)?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(FsError::io)?;
        }
        let bytes = bytes.to_vec();
        run_write(move || write_contents(&path, &bytes)).await
    }

    async fn write_text_with_previous(
        &self,
        path: &Path,
        content: &str,
        max_previous_bytes: usize,
    ) -> Result<PreviousText, FsError> {
        let target = self.resolve_write(path)?;
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(FsError::io)?;
        }
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .await
        {
            Ok(file) => {
                let mut file = file.into_std().await;
                let bytes = content.as_bytes().to_vec();
                run_write(move || fill_created(&mut file, &target, &bytes)).await?;
                return Ok(PreviousText::Created);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(FsError::io(e)),
        }
        let previous = async {
            self.resolve(path).ok()?;
            let meta = tokio::fs::symlink_metadata(&target).await.ok()?;
            if !meta.is_file() || meta.len() > max_previous_bytes as u64 {
                return None;
            }
            let mut file = tokio::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&target)
                .await
                .ok()?;
            let before = read_up_to(&mut file, max_previous_bytes.saturating_add(1))
                .await
                .ok()?;
            if before.len() > max_previous_bytes || before.contains(&0) {
                return None;
            }
            Some((file, String::from_utf8(before).ok()?))
        }
        .await;
        if let Some((file, before)) = previous {
            // Use the same descriptor for the captured bytes and the overwrite.
            let mut file = file.into_std().await;
            let bytes = content.as_bytes().to_vec();
            let before = run_write(move || {
                let old_len = before.len() as u64;
                overwrite(&mut file, old_len, before.as_bytes(), &bytes).map(|()| before)
            })
            .await?;
            return Ok(PreviousText::Replaced(before));
        }
        self.write_text(path, content).await?;
        Ok(PreviousText::Unavailable)
    }

    #[cfg(all(feature = "tools", any(unix, windows)))]
    async fn create_bytes_if_absent(
        &self,
        path: &Path,
        approved: &Path,
        bytes: &[u8],
        cancel: &CancellationToken,
    ) -> Result<Option<FileObservation>, FsError> {
        guarded_write::publish(self, path, approved, bytes, cancel).await
    }

    #[cfg(all(feature = "tools", any(unix, windows)))]
    async fn publish_bytes(
        &self,
        path: &Path,
        approved: &Path,
        bytes: &[u8],
        cancel: &CancellationToken,
    ) -> Result<(FileObservation, Option<String>), FsError> {
        guarded_write::upsert(self, path, approved, bytes, cancel).await
    }

    #[cfg(all(feature = "tools", any(unix, windows)))]
    async fn replace_bytes_if_version(
        &self,
        path: &Path,
        approved: &Path,
        version: &str,
        bytes: &[u8],
        cancel: &CancellationToken,
    ) -> Result<FileObservation, FsError> {
        guarded_write::replace(self, path, approved, version, bytes, cancel).await
    }

    #[cfg(all(feature = "tools", any(unix, windows)))]
    async fn delete_file(
        &self,
        path: &Path,
        approved: &Path,
        expected: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<String, FsError> {
        guarded_write::delete(self, path, approved, expected, cancel).await
    }

    #[cfg(all(feature = "tools", any(unix, windows)))]
    async fn move_file(
        &self,
        source: ReviewedPath<'_>,
        version: &str,
        destination: ReviewedPath<'_>,
        intent: MoveDestination<'_>,
        bytes: &[u8],
        cancel: &CancellationToken,
    ) -> Result<MoveReceipt, FsError> {
        guarded_write::move_file(self, source, version, destination, intent, bytes, cancel).await
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        let path = self.resolve_write(path)?;
        tokio::fs::create_dir_all(&path).await.map_err(FsError::io)
    }

    async fn list(&self, path: &Path) -> Result<Vec<DirEntry>, FsError> {
        let root = self.resolve(path)?;
        let list_error = |error: std::io::Error| FsError {
            kind: match error.kind() {
                std::io::ErrorKind::NotFound => FsErrorKind::NotFound,
                std::io::ErrorKind::NotADirectory => FsErrorKind::NotADirectory,
                std::io::ErrorKind::PermissionDenied => FsErrorKind::Denied,
                _ => FsErrorKind::Io,
            },
            message: format!("cannot list {}: {error}", root.display()),
        };
        let mut reader = tokio::fs::read_dir(&root).await.map_err(list_error)?;
        let mut out = Vec::new();
        while let Some(entry) = reader.next_entry().await.map_err(list_error)? {
            let is_dir = entry.file_type().await.map_err(list_error)?.is_dir();
            out.push(DirEntry {
                path: entry.path(),
                is_dir,
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    async fn versioned_info(&self, path: &Path) -> Result<Option<FileObservation>, FsError> {
        versioned::stat(self.resolve(path)?, true).await
    }

    async fn entry_info(&self, path: &Path) -> Result<Option<FileObservation>, FsError> {
        versioned::stat(self.canonical_entry(path).await?, false).await
    }

    async fn info(&self, path: &Path) -> Result<FileInfo, FsError> {
        let path = self.resolve(path)?;
        Ok(match tokio::fs::metadata(&path).await {
            Ok(meta) => FileInfo {
                exists: true,
                is_dir: meta.is_dir(),
                len: meta.len(),
            },
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(FsError::denied(format!(
                    "cannot access {}: {error}",
                    path.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                for ancestor in path.ancestors() {
                    if let Ok(meta) = tokio::fs::symlink_metadata(ancestor).await {
                        if meta.file_type().is_symlink()
                            && tokio::fs::metadata(ancestor)
                                .await
                                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                        {
                            return Err(FsError::io(format!(
                                "broken symbolic link: {} (target is unavailable)",
                                ancestor.display()
                            )));
                        }
                        if meta.is_dir() {
                            break;
                        }
                    }
                }
                FileInfo::default()
            }
            Err(error) => {
                return Err(FsError::io(format!(
                    "cannot inspect {}: {error}",
                    path.display()
                )))
            }
        })
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        Self::real_path(&self.resolve(path)?)
    }

    #[cfg(feature = "dsh")]
    async fn watch(&self, target: ReviewedPath<'_>) -> Result<Box<dyn FileWatch>, FsError> {
        watch::subscribe(self, target).await
    }

    /// The walker `glob` and `grep` always used, verbatim — gitignore-aware
    /// (tree, global and `.git/info/exclude`), hidden entries skipped, the
    /// caller's skip-list applied to directories — now behind the fence, so a
    /// root outside it is refused before a single entry is read. Runs on the
    /// blocking pool because the `ignore` crate is synchronous.
    #[cfg(feature = "tools")]
    async fn walk(
        &self,
        root: &Path,
        skip_dir: &SkipDir,
        cancel: &CancellationToken,
    ) -> Result<Vec<PathBuf>, FsError> {
        let root = self.resolve(root)?;
        let skip_dir = Arc::clone(skip_dir);
        // Checked on the walker's own thread, per entry: this is a synchronous
        // walk on the blocking pool, so nothing else in it can observe a stop.
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            Ok(local_walker(&root, skip_dir)
                .flatten()
                .take_while(|_| !cancel.is_cancelled())
                .map(|entry| entry.into_path())
                .filter(|path| path.is_file())
                .collect())
        })
        .await
        .map_err(FsError::io)?
    }

    #[cfg(feature = "tools")]
    async fn walk_with_options(
        &self,
        root: &Path,
        skip_dir: &SkipDir,
        cancel: &CancellationToken,
        options: &WalkOptions,
    ) -> Result<WalkResult, FsError> {
        let root = self.resolve(root)?;
        let world = self.clone();
        let skip = skip_dir.clone();
        let cancel = cancel.clone();
        let options = options.clone().bounded();
        tokio::task::spawn_blocking(move || {
            let mut result = WalkResult::default();
            let mut budget = ScanBudget::new(options.clone());
            let skipped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            for entry in option_walker(&root, skip, world, &options, skipped.clone()) {
                if !budget.next(&cancel) {
                    break;
                }
                match entry {
                    Ok(entry) if entry.path().is_file() => result.files.push(entry.into_path()),
                    Ok(_) => {}
                    Err(_) => budget.scan.skipped_entries += 1,
                }
            }
            budget.scan.skipped_entries += skipped.load(std::sync::atomic::Ordering::Relaxed);
            result.scan = budget.scan;
            Ok(result)
        })
        .await
        .map_err(FsError::io)?
    }

    /// The files are read by several threads and their matches put together in
    /// the order of the walk, so the answer, its limits included, is the one a
    /// single thread gives. A per-file heap cap keeps a multi-MB single line
    /// from growing a searcher's buffer without bound. Fenced like everything
    /// else here.
    #[cfg(feature = "tools")]
    async fn search(&self, root: &Path, query: &SearchQuery) -> Result<SearchResult, FsError> {
        let root = self.resolve(root)?;
        let matcher = build_matcher(query)?;
        let query = query.clone();
        let world = self.clone();
        tokio::task::spawn_blocking(move || Ok(search_tree(&world, &root, &query, &matcher)))
            .await
            .map_err(FsError::io)?
    }
}

/// Entries of the walk one thread takes at a time.
#[cfg(feature = "tools")]
const SEARCH_BATCH: usize = 32;

/// What became of one entry of the walk.
#[cfg(feature = "tools")]
enum Visit {
    /// Unreadable, or outside what may be read.
    Skipped,
    /// A directory, or a file the search leaves out.
    Passed,
    /// Its rows in the batch end at `rows`; `cut` when no more bytes fitted.
    Searched {
        rows: usize,
        failed: bool,
        cut: bool,
    },
    /// The time ran out before it was looked at.
    OutOfTime,
}

/// Consecutive entries of the walk, searched.
#[cfg(feature = "tools")]
struct SearchedBatch {
    /// With each, how many entries the walk had held back by the time it came.
    visits: Vec<(Visit, usize)>,
    /// Held to the limits of a whole search, which it can reach no later than
    /// the search does: what is cut off here would have been cut off there.
    found: SearchResult,
    /// What the walk had held back when the entry after these came; `None` when
    /// these are the last.
    after: Option<usize>,
}

/// Entries of the walk, each with how many it had held back by then.
#[cfg(feature = "tools")]
struct EntryBatch {
    number: usize,
    entries: Vec<WalkedEntry>,
    after: Option<usize>,
}

#[cfg(feature = "tools")]
type WalkedEntry = (Result<ignore::DirEntry, ignore::Error>, usize);

/// The walk, and how much of it was handed out.
#[cfg(feature = "tools")]
struct SearchSource {
    walk: ignore::Walk,
    held_back: Arc<std::sync::atomic::AtomicUsize>,
    ahead: Option<WalkedEntry>,
    batches: usize,
}

#[cfg(feature = "tools")]
impl SearchSource {
    fn new(walk: ignore::Walk, held_back: Arc<std::sync::atomic::AtomicUsize>) -> Self {
        let mut source = Self {
            walk,
            held_back,
            ahead: None,
            batches: 0,
        };
        source.step();
        source
    }

    /// Hand out the entry ahead and look for the one after it.
    fn step(&mut self) -> Option<WalkedEntry> {
        let next = self.walk.next().map(|entry| {
            (
                entry,
                self.held_back.load(std::sync::atomic::Ordering::Relaxed),
            )
        });
        std::mem::replace(&mut self.ahead, next)
    }

    /// The next entries, fewer once `stopped`; `None` past the last.
    fn next(&mut self, stopped: &dyn Fn() -> bool) -> Option<EntryBatch> {
        self.ahead.as_ref()?;
        let mut entries = Vec::with_capacity(SEARCH_BATCH);
        while entries.len() < SEARCH_BATCH && !(stopped() && !entries.is_empty()) {
            let Some(entry) = self.step() else { break };
            entries.push(entry);
        }
        self.batches += 1;
        Some(EntryBatch {
            number: self.batches - 1,
            entries,
            after: self.ahead.as_ref().map(|(_, held_back)| *held_back),
        })
    }
}

/// One thread's means of searching.
#[cfg(feature = "tools")]
struct BatchSearcher<'a> {
    world: &'a LocalFs,
    query: &'a SearchQuery,
    matcher: grep::regex::RegexMatcher,
    searcher: grep::searcher::Searcher,
    deadline: std::time::Instant,
}

#[cfg(feature = "tools")]
impl<'a> BatchSearcher<'a> {
    fn new(
        world: &'a LocalFs,
        query: &'a SearchQuery,
        matcher: &grep::regex::RegexMatcher,
        deadline: std::time::Instant,
    ) -> Self {
        Self {
            world,
            query,
            matcher: matcher.clone(),
            searcher: build_searcher(query.context, matcher),
            deadline,
        }
    }

    /// Search `batch`, until `stopped` says nobody will look at the rest.
    fn search(&mut self, batch: EntryBatch, stopped: &dyn Fn() -> bool) -> SearchedBatch {
        let mut searched = SearchedBatch {
            visits: Vec::with_capacity(batch.entries.len()),
            found: SearchResult::default(),
            after: batch.after,
        };
        for (entry, held_back) in batch.entries {
            // The search ends no later than here; the entry only says where.
            if stopped() || searched.found.is_full(self.query.max_matches) {
                searched.visits.push((Visit::Passed, held_back));
                break;
            }
            let visit = if std::time::Instant::now() >= self.deadline {
                Visit::OutOfTime
            } else {
                self.visit(entry, &mut searched.found)
            };
            searched.visits.push((visit, held_back));
        }
        searched
    }

    fn visit(
        &mut self,
        entry: Result<ignore::DirEntry, ignore::Error>,
        found: &mut SearchResult,
    ) -> Visit {
        let Ok(entry) = entry else {
            return Visit::Skipped;
        };
        let path = entry.path();
        // Recheck file containment even when an iterator reports a link as a file.
        if self.world.resolve(path).is_err() {
            return Visit::Skipped;
        }
        let skip_file = &self.query.skip_file;
        if !path.is_file()
            || skip_file(path)
            || LocalFs::real_path(path)
                .ok()
                .is_some_and(|real| skip_file(&real))
        {
            return Visit::Passed;
        }
        // io / binary / decode errors ⇒ skip the file.
        let failed = self.search_file(path, found).is_err();
        Visit::Searched {
            rows: found.lines.len(),
            failed,
            cut: found.scan.byte_limit_reached,
        }
    }

    /// Search one file, decoded first when it is text in a legacy encoding: its bytes
    /// neither contain a pattern in that script nor make rows anybody can read, and the `.`
    /// of `printf.*msg` stands for none of them. Only plain ASCII text is the same in both.
    fn search_file(&mut self, path: &Path, found: &mut SearchResult) -> std::io::Result<()> {
        let max = self.query.max_matches;
        let legacy = crate::tools::encoding::has_text_extension(path);
        let pattern = &self.query.pattern;
        if legacy && !(pattern.is_ascii() && regex::escape(pattern) == *pattern) {
            if let Some(bytes) = read_small_file(path)? {
                let text = legacy_text(path, &bytes);
                let bytes = text.as_ref().map_or(&bytes[..], |text| text.as_bytes());
                let sink = CollectingSink::new(path, &self.matcher, found, max);
                return self.searcher.search_slice(&self.matcher, bytes, sink);
            }
        }
        let before = (found.lines.len(), found.retained_bytes, found.matches);
        let sink = CollectingSink::new(path, &self.matcher, found, max);
        self.searcher.search_path(&self.matcher, path, sink)?;
        // What an ASCII pattern found is found either way; only its rows are not readable.
        let readable = found.lines[before.0..].iter().all(|row| match row {
            SearchLine::Match { text, .. } | SearchLine::Context { text, .. } => {
                std::str::from_utf8(text).is_ok()
            }
            SearchLine::Break => true,
        });
        if legacy && !readable {
            let bytes = read_small_file(path)?;
            if let Some(text) = bytes.and_then(|bytes| legacy_text(path, &bytes)) {
                found.lines.truncate(before.0);
                (found.retained_bytes, found.matches) = (before.1, before.2);
                found.scan.byte_limit_reached = false;
                let sink = CollectingSink::new(path, &self.matcher, found, max);
                return self
                    .searcher
                    .search_slice(&self.matcher, text.as_bytes(), sink);
            }
        }
        Ok(())
    }
}

/// Whether [`FileSystem::search`] on this machine finds `pattern` in one of `files`, written
/// in upper or lower case. For the rules that say which files a search may read: asked in
/// any other way, they would let through what it then shows. `None` for a pattern that
/// cannot be searched for.
#[cfg(feature = "tools")]
pub(crate) fn found_in_any(
    pattern: &str,
    files: impl IntoIterator<Item = PathBuf>,
) -> Option<bool> {
    // In any case `[^a]` leaves out `A` as well, which the search itself may not.
    let cases: &[bool] = if pattern.contains("[^") {
        &[true, false]
    } else {
        &[true]
    };
    let queries: Vec<SearchQuery> = cases
        .iter()
        .map(|case_insensitive| SearchQuery {
            pattern: pattern.to_string(),
            case_insensitive: *case_insensitive,
            context: 0,
            max_matches: 1,
            skip_dir: Arc::new(|_| false),
            skip_file: Arc::new(|_| false),
            cancel: CancellationToken::new(),
            walk: WalkOptions::default(),
        })
        .collect();
    let world = LocalFs::unfenced();
    let mut searchers = Vec::new();
    for query in &queries {
        let matcher = build_matcher(query).ok()?;
        let now = std::time::Instant::now();
        searchers.push(BatchSearcher::new(&world, query, &matcher, now));
    }
    Some(files.into_iter().any(|path| {
        searchers.iter_mut().any(|searcher| {
            let mut found = SearchResult::default();
            let _ = searcher.search_file(&path, &mut found);
            found.matches > 0
        })
    }))
}

/// The bytes of a file no larger than the search may hold; `None` for a larger one.
#[cfg(feature = "tools")]
fn read_small_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_LINE_BUF_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() <= MAX_LINE_BUF_BYTES).then_some(bytes))
}

/// `bytes` decoded, when they are text in a legacy encoding that `read_file` reads too.
/// `None` for UTF-8, which is searched as it is, and for anything else.
#[cfg(feature = "tools")]
fn legacy_text(path: &Path, bytes: &[u8]) -> Option<String> {
    if bytes.contains(&0) || std::str::from_utf8(bytes).is_ok() {
        return None;
    }
    crate::tools::encoding::decode_non_utf8_text(path, bytes)
}

/// Batches put together in the order of the walk, to the limits of the search.
#[cfg(feature = "tools")]
struct SearchMerge<'a> {
    query: &'a SearchQuery,
    max_entries: usize,
    result: SearchResult,
}

#[cfg(feature = "tools")]
impl SearchMerge<'_> {
    /// Whether the search goes on after `batch`.
    fn add(&mut self, batch: SearchedBatch) -> bool {
        let mut rows = batch.found.lines.into_iter();
        let mut taken = 0;
        for (visit, held_back) in batch.visits {
            let result = &mut self.result;
            let mut go_on =
                !result.is_full(self.query.max_matches) && !self.query.cancel.is_cancelled();
            if go_on && matches!(visit, Visit::OutOfTime) {
                result.scan.timed_out = true;
                go_on = false;
            }
            if go_on && result.scan.entries_scanned >= self.max_entries {
                result.scan.entry_limit_reached = true;
                go_on = false;
            }
            if !go_on {
                result.scan.skipped_entries += held_back;
                return false;
            }
            result.scan.entries_scanned += 1;
            match visit {
                Visit::Skipped => result.scan.skipped_entries += 1,
                Visit::Passed | Visit::OutOfTime => {}
                Visit::Searched {
                    rows: end,
                    failed,
                    cut,
                } => {
                    result.files_searched += 1;
                    let mut whole = true;
                    for row in rows.by_ref().take(end - taken) {
                        whole = whole && result.keep(row, self.query.max_matches);
                    }
                    taken = end;
                    if whole && cut {
                        // The row that did not fit there does not fit here.
                        result.scan.byte_limit_reached = true;
                    } else if whole && failed {
                        result.scan.skipped_entries += 1;
                    }
                }
            }
        }
        if let Some(held_back) = batch.after {
            if self.result.is_full(self.query.max_matches) || self.query.cancel.is_cancelled() {
                self.result.scan.skipped_entries += held_back;
                return false;
            }
        }
        true
    }
}

#[cfg(feature = "tools")]
fn search_tree(
    world: &LocalFs,
    root: &Path,
    query: &SearchQuery,
    matcher: &grep::regex::RegexMatcher,
) -> SearchResult {
    let options = query.walk.clone().bounded();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(options.timeout_secs);
    let held_back = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut source = SearchSource::new(
        option_walker(
            root,
            Arc::clone(&query.skip_dir),
            world.clone(),
            &query.walk,
            held_back.clone(),
        ),
        held_back.clone(),
    );
    let mut merge = SearchMerge {
        query,
        max_entries: options.max_entries,
        result: SearchResult::default(),
    };
    let mut own = BatchSearcher::new(world, query, matcher, deadline);
    let stopped = || query.cancel.is_cancelled();
    // The first batch is searched right here: a small tree, or a common word,
    // is done with it, and is not worth starting threads for.
    let to_the_end = loop {
        if source.batches > 0 && source.ahead.is_some() {
            if let Some(threads) = SearchThreads::take(options.threads) {
                break search_in_parallel(
                    threads.0,
                    &mut source,
                    || BatchSearcher::new(world, query, matcher, deadline),
                    &mut merge,
                );
            }
        }
        let Some(batch) = source.next(&stopped) else {
            break true;
        };
        if !merge.add(own.search(batch, &stopped)) {
            break false;
        }
    };
    let mut result = merge.result;
    if to_the_end {
        result.scan.skipped_entries += held_back.load(std::sync::atomic::Ordering::Relaxed);
    }
    result.scan.result_limit_reached = result.matches >= query.max_matches;
    result
}

/// Search what is left of `source` on `threads` threads. Whether the search got
/// to the end of it.
#[cfg(feature = "tools")]
fn search_in_parallel<'a>(
    threads: usize,
    source: &mut SearchSource,
    searcher: impl Fn() -> BatchSearcher<'a> + Sync,
    merge: &mut SearchMerge<'_>,
) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex, PoisonError};

    /// Tells the threads to finish, on a panic of the merging one too.
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    let first = source.batches;
    let cancel = merge.query.cancel.clone();
    let stop = AtomicBool::new(false);
    // One batch is taken per ticket, and one ticket given back per batch put
    // together: a slow file holds up a bounded number of results behind it.
    let (give, tickets) = mpsc::channel::<()>();
    for _ in 0..threads * 2 {
        let _ = give.send(());
    }
    let queue = Mutex::new((source, tickets));
    let (done, batches) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let (queue, searcher, stop, cancel) = (&queue, &searcher, &stop, &cancel);
            let done = done.clone();
            scope.spawn(move || {
                let stopped = || stop.load(Ordering::Relaxed) || cancel.is_cancelled();
                let mut searcher = searcher();
                let mut work = || {
                    let batch = {
                        let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
                        queue.1.recv().ok()?;
                        if stopped() {
                            return None;
                        }
                        queue.0.next(&stopped)?
                    };
                    Some((batch.number, searcher.search(batch, &stopped)))
                };
                // A panic is handed over: the merging thread would otherwise
                // wait for a batch that never comes.
                loop {
                    let batch = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut work));
                    let failed = batch.is_err();
                    let Some(batch) = batch.transpose() else {
                        break;
                    };
                    if done.send(batch).is_err() || failed {
                        break;
                    }
                }
            });
        }
        drop(done);
        let _stop = Stop(&stop);
        let give = give;
        let mut early = std::collections::BTreeMap::new();
        let mut next = first;
        for batch in batches {
            let (number, batch) = batch.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            early.insert(number, batch);
            while let Some(batch) = early.remove(&next) {
                next += 1;
                if !merge.add(batch) {
                    return false;
                }
                let _ = give.send(());
            }
        }
        true
    })
}

/// Threads searching, over all searches of this process: several at once share
/// them rather than each taking a machine's worth.
#[cfg(feature = "tools")]
struct SearchThreads(usize);

#[cfg(feature = "tools")]
static SEARCH_THREADS_TAKEN: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(feature = "tools")]
impl SearchThreads {
    /// Up to `wanted` of those free; `None` when that would be no more than the
    /// thread asking.
    fn take(wanted: usize) -> Option<Self> {
        use std::sync::atomic::Ordering;
        static ALL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        if wanted < 2 {
            return None;
        }
        let all = *ALL.get_or_init(|| {
            std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(MAX_SEARCH_THREADS)
        });
        let mut count = 0;
        SEARCH_THREADS_TAKEN
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |taken| {
                count = wanted.min(all.saturating_sub(taken));
                (count > 1).then_some(taken + count)
            })
            .ok()
            .map(|_| Self(count))
    }
}

#[cfg(feature = "tools")]
impl Drop for SearchThreads {
    fn drop(&mut self) {
        SEARCH_THREADS_TAKEN.fetch_sub(self.0, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(feature = "tools")]
struct ScanBudget {
    options: WalkOptions,
    started: std::time::Instant,
    scan: ScanReport,
}
#[cfg(feature = "tools")]
impl ScanBudget {
    fn new(options: WalkOptions) -> Self {
        Self {
            options,
            started: std::time::Instant::now(),
            scan: Default::default(),
        }
    }
    fn next(&mut self, cancel: &CancellationToken) -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        if self.started.elapsed() >= std::time::Duration::from_secs(self.options.timeout_secs) {
            self.scan.timed_out = true;
            return false;
        }
        if self.scan.entries_scanned >= self.options.max_entries {
            self.scan.entry_limit_reached = true;
            return false;
        }
        self.scan.entries_scanned += 1;
        true
    }
}
#[cfg(feature = "tools")]
fn option_walker(
    root: &Path,
    skip: SkipDir,
    world: LocalFs,
    options: &WalkOptions,
    skipped: Arc<std::sync::atomic::AtomicUsize>,
) -> ignore::Walk {
    ignore::WalkBuilder::new(root)
        .hidden(!options.include_hidden)
        .git_ignore(options.respect_gitignore)
        .git_global(options.respect_gitignore)
        .git_exclude(options.respect_gitignore)
        .ignore(options.respect_gitignore)
        .parents(options.respect_gitignore)
        .follow_links(options.follow_symlinks)
        .filter_entry(move |entry| {
            // Do not descend through an alias escaping a read-fenced world.
            // File reads are rechecked too. Never infer access from link location.
            if world.resolve(entry.path()).is_err() {
                skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return false;
            }
            !entry.file_type().is_some_and(|t| t.is_dir()) || !skip(entry.path())
        })
        .build()
}

/// The walker `glob` and `grep` always used: gitignore-aware (tree, global and
/// `.git/info/exclude`), hidden entries skipped, the caller's skip-list applied
/// to directories.
#[cfg(feature = "tools")]
fn local_walker(root: &Path, skip_dir: SkipDir) -> ignore::Walk {
    ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(move |e| {
            // Drop the caller's skip-dirs (gitignore already covers most).
            !e.file_type().is_some_and(|t| t.is_dir()) || !skip_dir(e.path())
        })
        .build()
}

/// Whether `pattern` is about more than one line: it asks for text across them without
/// naming a line end, or names one among the characters of a class. Any other place for one
/// is refused by a matcher that goes line by line, but in a class it is dropped in silence,
/// and `[\r\n]` would find nothing anywhere.
#[cfg(feature = "tools")]
fn spans_lines(pattern: &str) -> bool {
    if SPANS_LINES.iter().any(|asks| pattern.contains(asks)) {
        return true;
    }
    // The classes that are open, and whether each says what does *not* match.
    let mut negated: Vec<bool> = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        let line_end = match c {
            '\\' => chars.next() == Some('n'),
            '[' => {
                negated.push(chars.next_if_eq(&'^').is_some());
                chars.next_if_eq(&']');
                false
            }
            ']' => {
                negated.pop();
                false
            }
            c => c == '\n',
        };
        if line_end && !negated.is_empty() && !negated.contains(&true) {
            return true;
        }
    }
    false
}

/// How a pattern asks for text across lines without naming a line end: a class of
/// everything, or `.` made to match everything.
#[cfg(feature = "tools")]
const SPANS_LINES: [&str; 8] = [
    r"[\s\S]", r"[\S\s]", r"[\w\W]", r"[\W\w]", r"[\d\D]", r"[\D\d]", "(?s)", "(?s:",
];

/// The matcher for `query`. Its line terminator says how it is to be used, see
/// [`build_searcher`]: one that has none matches across lines.
#[cfg(feature = "tools")]
fn build_matcher(query: &SearchQuery) -> Result<grep::regex::RegexMatcher, FsError> {
    let builder = || {
        let mut builder = grep::regex::RegexMatcherBuilder::new();
        builder
            .case_insensitive(query.case_insensitive)
            .multi_line(true);
        builder
    };
    if !spans_lines(&query.pattern) {
        // `$` stands before `\r\n` as well as before `\n`. This refuses a pattern that
        // names a line end, which one naming only `\r` means as a character of the line.
        if let Ok(matcher) = builder().crlf(true).build(&query.pattern) {
            return Ok(matcher);
        }
        if let Ok(matcher) = builder().line_terminator(Some(b'\n')).build(&query.pattern) {
            return Ok(matcher);
        }
    }
    builder()
        .crlf(true)
        .line_terminator(None)
        .build(&any_line_end(&query.pattern))
        .map_err(|e| FsError::io(format!("invalid pattern '{}': {e}", query.pattern)))
}

/// `pattern` with each `\n` matching `\r\n` too: whoever writes it means the end of a
/// line, whichever of the two the file has.
#[cfg(feature = "tools")]
fn any_line_end(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut chars = pattern.chars().peekable();
    // How many character classes are open: there, `\n` is one character of several.
    let mut classes = 0;
    while let Some(c) = chars.next() {
        match c {
            '\n' if classes == 0 => out.push_str(r"(?:\r?\n)"),
            '\\' => match chars.next() {
                Some('n') if classes == 0 => out.push_str(r"(?:\r?\n)"),
                escaped => {
                    out.push(c);
                    out.extend(escaped);
                }
            },
            '[' => {
                classes += 1;
                out.push(c);
                out.extend(chars.next_if_eq(&'^'));
                // A bracket that comes first is not the end.
                out.extend(chars.next_if_eq(&']'));
            }
            ']' if classes > 0 => {
                classes -= 1;
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

/// Per-file heap cap for the searcher's line buffer. Without it the searcher
/// would grow the buffer to hold the LONGEST single line — a multi-MB minified
/// bundle or a one-line giant log would still buffer whole and OOM a small
/// machine. Past this, the file's search errors and is skipped.
#[cfg(feature = "tools")]
pub const MAX_LINE_BUF_BYTES: usize = 10 * 1024 * 1024;

/// Characters of a line that `grep` shows.
#[cfg(feature = "tools")]
pub const SHOWN_LINE_CHARS: usize = 1_000;

/// Keep enough bytes for [`SHOWN_LINE_CHARS`], including four-byte UTF-8
/// characters. An ellipsis (three bytes) stands for what is cut off.
#[cfg(feature = "tools")]
pub const MAX_SEARCH_LINE_BYTES: usize = 4 * SHOWN_LINE_CHARS;

/// One search's retained previews, paths and records, shared across files.
#[cfg(feature = "tools")]
pub const MAX_SEARCH_RESULT_BYTES: usize = 1024 * 1024;

/// Where to begin a line of which `shown` characters fit, so that what stands at the byte
/// `at` is among them: at its start as long as that does.
#[cfg(feature = "tools")]
pub(crate) fn line_window_start(line: &[u8], at: usize, shown: usize) -> usize {
    let begins = |byte: &u8| byte & 0xC0 != 0x80;
    let chars = |bytes: &[u8]| bytes.iter().filter(|byte| begins(byte)).count();
    let before = &line[..at.min(line.len())];
    if line.len() <= shown || chars(before) <= shown / 5 * 4 || chars(line) <= shown {
        return 0;
    }
    let mut starts = before.iter().enumerate().rev();
    starts
        .by_ref()
        .filter(|(_, byte)| begins(byte))
        .nth(shown / 5 - 1)
        .map_or(0, |(start, _)| start)
}

/// What to keep of a line whose match is at the byte `at`, and whether something before
/// and after it is cut off.
#[cfg(feature = "tools")]
fn search_line_preview(bytes: &[u8], at: usize) -> (bool, &[u8], bool) {
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    let start = line_window_start(bytes, at, SHOWN_LINE_CHARS);
    let bytes = &bytes[start..];
    if bytes.len() <= MAX_SEARCH_LINE_BYTES {
        return (start > 0, bytes, false);
    }
    let mut end = MAX_SEARCH_LINE_BYTES;
    // Do not split a UTF-8 character. Invalid source text remains bytes and is
    // still decoded lossily by the tool, as before.
    if let Err(error) = std::str::from_utf8(&bytes[..end]) {
        if error.error_len().is_none() {
            end = error.valid_up_to();
        }
    }
    (start > 0, &bytes[..end], true)
}

#[cfg(feature = "tools")]
fn build_searcher(context: usize, matcher: &grep::regex::RegexMatcher) -> grep::searcher::Searcher {
    let line_end = grep::matcher::Matcher::line_terminator(matcher);
    grep::searcher::SearcherBuilder::new()
        // The two have to agree on it. Matches across lines need the whole file at
        // once, which the heap limit bounds as well.
        .multi_line(line_end.is_none())
        .line_terminator(line_end.unwrap_or_default())
        .line_number(true)
        .before_context(context)
        .after_context(context)
        // Treat NUL-containing files as binary and stop (ripgrep-standard).
        // Non-UTF-8 text is searched lossily rather than skipped, so ASCII
        // patterns still match in e.g. a GBK-encoded file.
        .binary_detection(grep::searcher::BinaryDetection::quit(b'\x00'))
        .heap_limit(Some(MAX_LINE_BUF_BYTES))
        .build()
}

/// Collects bounded byte previews; stops a file when either global cap is hit.
#[cfg(feature = "tools")]
struct CollectingSink<'a> {
    path: &'a Path,
    matcher: &'a grep::regex::RegexMatcher,
    result: &'a mut SearchResult,
    max: usize,
}

#[cfg(feature = "tools")]
impl SearchResult {
    fn is_full(&self, max: usize) -> bool {
        self.matches >= max || self.scan.byte_limit_reached
    }

    /// Charge before allocating the path or preview. Empty lines and group
    /// separators still cost a record, so they cannot bypass the byte budget.
    fn reserve(&mut self, bytes: usize) -> bool {
        if self.scan.byte_limit_reached
            || bytes > MAX_SEARCH_RESULT_BYTES.saturating_sub(self.retained_bytes)
        {
            self.scan.byte_limit_reached = true;
            return false;
        }
        self.retained_bytes += bytes;
        self.scan.byte_limit_reached = self.retained_bytes == MAX_SEARCH_RESULT_BYTES;
        true
    }

    /// Take a row another result collected, as if it had been collected here.
    /// Whether the next one is wanted.
    fn keep(&mut self, row: SearchLine, max: usize) -> bool {
        let bytes = std::mem::size_of::<SearchLine>()
            + match &row {
                SearchLine::Match { path, text, .. } | SearchLine::Context { path, text, .. } => {
                    path.as_os_str().as_encoded_bytes().len() + text.len()
                }
                SearchLine::Break => 0,
            };
        if !self.reserve(bytes) {
            return false;
        }
        self.matches += usize::from(matches!(row, SearchLine::Match { .. }));
        self.lines.push(row);
        !self.is_full(max)
    }
}

#[cfg(feature = "tools")]
impl<'a> CollectingSink<'a> {
    fn new(
        path: &'a Path,
        matcher: &'a grep::regex::RegexMatcher,
        result: &'a mut SearchResult,
        max: usize,
    ) -> Self {
        Self {
            path,
            matcher,
            result,
            max,
        }
    }

    /// Where the first match in `bytes` begins.
    fn find(&self, bytes: &[u8]) -> Option<usize> {
        let found = grep::matcher::Matcher::find(self.matcher, bytes);
        found.ok().flatten().map(|found| found.start())
    }

    /// Keep a row, with the match at the byte `at` of it when it is one.
    fn collect(&mut self, bytes: &[u8], line: u64, at: Option<usize>) -> bool {
        let (cut_before, preview, cut_after) = search_line_preview(bytes, at.unwrap_or(0));
        let ellipsis = |cut| if cut { "…" } else { "" };
        let (before, after) = (ellipsis(cut_before), ellipsis(cut_after));
        let text_len = before.len() + preview.len() + after.len();
        let retained = std::mem::size_of::<SearchLine>()
            .saturating_add(self.path.as_os_str().as_encoded_bytes().len())
            .saturating_add(text_len);
        if !self.result.reserve(retained) {
            return false;
        }
        let text = [before.as_bytes(), preview, after.as_bytes()].concat();
        let path = self.path.to_path_buf();
        self.result.lines.push(if at.is_some() {
            SearchLine::Match { path, line, text }
        } else {
            SearchLine::Context { path, line, text }
        });
        true
    }
}

#[cfg(feature = "tools")]
impl grep::searcher::Sink for CollectingSink<'_> {
    type Error = std::io::Error;

    fn matched(
        &mut self,
        _: &grep::searcher::Searcher,
        mat: &grep::searcher::SinkMatch<'_>,
    ) -> Result<bool, std::io::Error> {
        // More than one line only for a match across lines; each is a row of its own.
        let first = mat.line_number().unwrap_or(0);
        let mut row_start = 0;
        for (line, bytes) in (first..).zip(mat.lines()) {
            // Only a long row is not shown from its start. One that is part of a match
            // across lines may hold no match by itself, but the beginning of that one.
            let at = if bytes.len() > SHOWN_LINE_CHARS {
                self.find(bytes).or_else(|| {
                    let at = self.find(mat.bytes())?.checked_sub(row_start)?;
                    (at < bytes.len()).then_some(at)
                })
            } else {
                None
            };
            row_start += bytes.len();
            if !self.collect(bytes, line, Some(at.unwrap_or(0))) {
                return Ok(false);
            }
            self.result.matches += 1;
            if self.result.is_full(self.max) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn context(
        &mut self,
        _: &grep::searcher::Searcher,
        ctx: &grep::searcher::SinkContext<'_>,
    ) -> Result<bool, std::io::Error> {
        let retained = self.collect(ctx.bytes(), ctx.line_number().unwrap_or(0), None);
        Ok(retained && !self.result.scan.byte_limit_reached)
    }

    fn context_break(&mut self, _: &grep::searcher::Searcher) -> Result<bool, std::io::Error> {
        if !self.result.reserve(std::mem::size_of::<SearchLine>()) {
            return Ok(false);
        }
        self.result.lines.push(SearchLine::Break);
        Ok(!self.result.scan.byte_limit_reached)
    }
}

#[cfg(all(test, feature = "tools"))]
mod search_memory_tests {
    use super::*;
    use std::io::Write;

    fn query(context: usize) -> SearchQuery {
        SearchQuery {
            pattern: "NEEDLE".into(),
            case_insensitive: false,
            context,
            max_matches: 10_000,
            skip_dir: Arc::new(|_| false),
            skip_file: Arc::new(|_| false),
            cancel: CancellationToken::new(),
            walk: WalkOptions::default(),
        }
    }

    /// The threads are shared by the whole process: tests about them take turns,
    /// or one finds none free and has nothing to show.
    static THREADS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Several hundred files over nested directories: ignored ones, binary ones,
    /// links, and one much slower to search than the rest near the front.
    fn a_large_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".gitignore"), "ignored*\n").unwrap();
        for d in 0..12 {
            let sub = dir.path().join(format!("d{d}/inner"));
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..40 {
                let text = match f % 8 {
                    0 => "a\nb\nNEEDLE one\nc\nNEEDLE two\nd\ne\nf\nNEEDLE three\n".to_string(),
                    1 => format!("NEEDLE {}\n", "x".repeat(3_000)).repeat(3),
                    2 => "NEEDLE\nbin\0ary NEEDLE\n".to_string(),
                    _ => "nothing here\n".repeat(20),
                };
                let name = if f == 16 {
                    "ignored".into()
                } else {
                    format!("f{f}")
                };
                let at = if f % 2 == 0 {
                    &sub
                } else {
                    sub.parent().unwrap()
                };
                std::fs::write(at.join(format!("{name}.txt")), text).unwrap();
            }
        }
        let slow = "nothing here at all\n".repeat(200_000);
        std::fs::write(dir.path().join("d3/slow.txt"), slow + "NEEDLE late\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("d0/f1.txt"), dir.path().join("d5/link.txt"))
            .unwrap();
        dir
    }

    #[tokio::test]
    async fn several_threads_answer_exactly_as_one_does() {
        let _turn = THREADS.lock().await;
        let dir = a_large_tree();
        let world = LocalFs::unfenced();
        for context in [0, 2] {
            for max_matches in [1, 7, 50, 200, 10_000] {
                for max_entries in [1, 31, 32, 33, 300, 100_000] {
                    let ask = |threads| SearchQuery {
                        max_matches,
                        walk: WalkOptions {
                            max_entries,
                            threads,
                            ..Default::default()
                        },
                        ..query(context)
                    };
                    let one = world.search(dir.path(), &ask(1)).await.unwrap();
                    let many = world.search(dir.path(), &ask(8)).await.unwrap();
                    assert!(one.matches <= max_matches);
                    assert_eq!(
                        format!("{one:?}"),
                        format!("{many:?}"),
                        "context {context}, {max_matches} matches, {max_entries} entries"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn the_byte_limit_is_the_same_on_several_threads() {
        let _turn = THREADS.lock().await;
        let dir = tempfile::tempdir().unwrap();
        for f in 0..200 {
            // The last ones alone hold more than a whole search may keep.
            let rows = if f < 100 { 1 } else { 400 };
            let text = format!("NEEDLE {}\n", "x".repeat(3_000)).repeat(rows);
            std::fs::write(dir.path().join(format!("f{f:03}")), text).unwrap();
        }
        let ask = |threads| SearchQuery {
            walk: WalkOptions {
                threads,
                ..Default::default()
            },
            ..query(1)
        };
        let world = LocalFs::unfenced();
        let one = world.search(dir.path(), &ask(1)).await.unwrap();
        let many = world.search(dir.path(), &ask(8)).await.unwrap();
        assert!(many.scan.byte_limit_reached);
        assert!(many.retained_bytes <= MAX_SEARCH_RESULT_BYTES);
        assert_eq!(format!("{one:?}"), format!("{many:?}"));
    }

    #[tokio::test]
    async fn cancelling_stops_every_thread_of_a_search() {
        let _turn = THREADS.lock().await;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = a_large_tree();
        let looked_at = Arc::new(AtomicUsize::new(0));
        let mut query = query(0);
        let (cancel, count) = (query.cancel.clone(), looked_at.clone());
        query.skip_file = Arc::new(move |_| {
            if count.fetch_add(1, Ordering::Relaxed) == 150 {
                cancel.cancel();
            }
            false
        });
        LocalFs::unfenced()
            .search(dir.path(), &query)
            .await
            .unwrap();
        let at_return = looked_at.load(Ordering::Relaxed);
        // Each file is looked at twice; every thread may finish the one it has.
        assert!(
            at_return <= 151 + 2 * (MAX_SEARCH_THREADS + 1),
            "{at_return}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(looked_at.load(Ordering::Relaxed), at_return);
    }

    #[tokio::test]
    async fn a_thread_that_panics_fails_the_search_instead_of_hanging_it() {
        let _turn = THREADS.lock().await;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = a_large_tree();
        let count = AtomicUsize::new(0);
        let mut query = query(0);
        query.skip_file = Arc::new(move |_| {
            assert!(count.fetch_add(1, Ordering::Relaxed) != 150, "on purpose");
            false
        });
        let world = LocalFs::unfenced();
        let search = world.search(dir.path(), &query);
        let answer = tokio::time::timeout(std::time::Duration::from_secs(20), search).await;
        assert!(answer.expect("the search hangs").is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn searches_at_once_share_the_threads() {
        let _turn = THREADS.lock().await;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = a_large_tree();
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let searches: Vec<_> = (0..6)
            .map(|_| {
                let (now, most) = (now.clone(), most.clone());
                let mut query = query(0);
                query.skip_file = Arc::new(move |_| {
                    let running = now.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(running, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_micros(200));
                    now.fetch_sub(1, Ordering::SeqCst);
                    false
                });
                let root = dir.path().to_path_buf();
                tokio::spawn(async move { LocalFs::unfenced().search(&root, &query).await })
            })
            .collect();
        for search in searches {
            assert!(search.await.unwrap().unwrap().matches > 0);
        }
        // The shared ones, and the one each search has of its own.
        let most = most.load(Ordering::SeqCst);
        assert!(most <= MAX_SEARCH_THREADS + 6, "{most} at once");
    }

    #[tokio::test]
    async fn overlapping_search_context_is_emitted_once_with_match_markers_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("overlap.txt");
        std::fs::write(
            &path,
            "before\nNEEDLE first\nbetween\nNEEDLE second\nafter\n",
        )
        .unwrap();
        let result = LocalFs::unfenced().search(&path, &query(2)).await.unwrap();
        assert_eq!(result.matches, 2);
        let rows: Vec<_> = result
            .lines
            .iter()
            .map(|row| match row {
                SearchLine::Match { line, .. } => (*line, true),
                SearchLine::Context { line, .. } => (*line, false),
                SearchLine::Break => panic!("overlapping windows should form one group"),
            })
            .collect();
        assert_eq!(
            rows,
            vec![(1, false), (2, true), (3, false), (4, true), (5, false)]
        );
    }

    #[tokio::test]
    async fn long_matches_and_context_are_bounded_before_retention() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = std::fs::File::create(dir.path().join("long.txt")).unwrap();
        // The preview boundary falls inside a four-byte character.
        let context = format!("{}🦀{}", "x".repeat(3_999), "y".repeat(64 * 1024));
        writeln!(file, "{context}").unwrap();
        writeln!(file, "NEEDLE {}", "m".repeat(128 * 1024)).unwrap();
        writeln!(file, "{context}").unwrap();
        let result = LocalFs::unfenced()
            .search(dir.path(), &query(1))
            .await
            .unwrap();
        assert_eq!(result.matches, 1);
        assert_eq!(result.lines.len(), 3);
        assert!(!result.scan.byte_limit_reached);
        for line in &result.lines {
            let (SearchLine::Match { text, .. } | SearchLine::Context { text, .. }) = line else {
                panic!("expected a preview");
            };
            assert!(text.len() <= MAX_SEARCH_LINE_BYTES + "…".len());
            assert!(std::str::from_utf8(text).unwrap().ends_with('…'));
        }
    }

    #[tokio::test]
    async fn invalid_utf8_keeps_a_bounded_raw_preview() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = b"NEEDLE ".to_vec();
        bytes.extend(std::iter::repeat_n(0x80, 8_000));
        // Not a name that says "text": that would be decoded as GBK first.
        std::fs::write(dir.path().join("invalid.dat"), bytes).unwrap();
        let result = LocalFs::unfenced()
            .search(dir.path(), &query(0))
            .await
            .unwrap();
        assert_eq!(result.matches, 1);
        let SearchLine::Match { text, .. } = &result.lines[0] else {
            panic!("expected a matching preview");
        };
        assert_eq!(text.len(), MAX_SEARCH_LINE_BYTES + "…".len());
        assert_eq!(&text[..7], b"NEEDLE ");
        assert_eq!(
            &text[7..MAX_SEARCH_LINE_BYTES],
            vec![0x80; MAX_SEARCH_LINE_BYTES - 7]
        );
    }

    #[tokio::test]
    async fn a_full_result_budget_stops_the_file_and_the_directory_walk() {
        let dir = tempfile::tempdir().unwrap();
        let row = format!("NEEDLE {}\n", "x".repeat(16 * 1024));
        // Either file exhausts the result budget on its own, independent of
        // directory ordering. The second file must never be searched.
        for name in ["one.txt", "two.txt"] {
            let mut file =
                std::io::BufWriter::new(std::fs::File::create(dir.path().join(name)).unwrap());
            for _ in 0..400 {
                file.write_all(row.as_bytes()).unwrap();
            }
            file.flush().unwrap();
        }
        let result = LocalFs::unfenced()
            .search(dir.path(), &query(0))
            .await
            .unwrap();
        assert!(result.matches > 0 && result.matches < 400);
        assert_eq!(result.files_searched, 1);
        assert!(result.scan.byte_limit_reached);
        assert!(!result.scan.result_limit_reached);
        assert!(result.scan.incomplete());
        assert!(result.scan.summary().contains("result byte limit reached"));
        assert!(result.retained_bytes <= MAX_SEARCH_RESULT_BYTES);
        let accounted: usize = result
            .lines
            .iter()
            .map(|line| {
                std::mem::size_of::<SearchLine>()
                    + match line {
                        SearchLine::Match { path, text, .. }
                        | SearchLine::Context { path, text, .. } => {
                            path.as_os_str().as_encoded_bytes().len() + text.len()
                        }
                        SearchLine::Break => 0,
                    }
            })
            .sum();
        assert_eq!(result.retained_bytes, accounted);
    }

    #[tokio::test]
    async fn the_result_byte_budget_is_shared_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let content = format!("NEEDLE {}\n", "x".repeat(5_000)).repeat(100);
        for name in ["one.txt", "two.txt", "three.txt", "four.txt"] {
            std::fs::write(dir.path().join(name), &content).unwrap();
        }
        let result = LocalFs::unfenced()
            .search(dir.path(), &query(0))
            .await
            .unwrap();
        assert!(result.matches > 200 && result.matches < 300);
        assert_eq!(result.files_searched, 3);
        assert!(result.scan.byte_limit_reached);
        assert!(result.retained_bytes <= MAX_SEARCH_RESULT_BYTES);
    }

    #[tokio::test]
    async fn exactly_filling_the_result_budget_stops_without_another_match() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exact.txt");
        let overhead =
            std::mem::size_of::<SearchLine>() + path.as_os_str().as_encoded_bytes().len();
        let row_len = 100;
        let rows = (MAX_SEARCH_RESULT_BYTES - overhead - 7) / (overhead + row_len);
        let last_len = MAX_SEARCH_RESULT_BYTES - rows * (overhead + row_len) - overhead;
        assert!(last_len <= MAX_SEARCH_LINE_BYTES);
        let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        let row = format!("NEEDLE {}\n", "x".repeat(row_len - 7));
        for _ in 0..rows {
            file.write_all(row.as_bytes()).unwrap();
        }
        writeln!(file, "NEEDLE {}", "x".repeat(last_len - 7)).unwrap();
        writeln!(file, "no more matching lines").unwrap();
        file.flush().unwrap();
        let result = LocalFs::unfenced().search(&path, &query(0)).await.unwrap();
        assert_eq!(result.retained_bytes, MAX_SEARCH_RESULT_BYTES);
        assert_eq!(
            result.matches,
            rows + 1,
            "keep the match that fills the budget"
        );
        assert!(result.scan.byte_limit_reached);
        assert!(result.scan.incomplete());
    }

    #[tokio::test]
    async fn a_small_result_can_still_search_past_the_file_buffer_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.txt");
        let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        let block = b"filler\n".repeat(10_000);
        for _ in 0..200 {
            file.write_all(&block).unwrap();
        }
        writeln!(file, "NEEDLE at the end").unwrap();
        file.flush().unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > MAX_LINE_BUF_BYTES as u64);
        let result = LocalFs::unfenced().search(&path, &query(0)).await.unwrap();
        assert_eq!(result.matches, 1);
        assert!(!result.scan.incomplete());
        assert!(matches!(&result.lines[0], SearchLine::Match { text, .. }
            if text == b"NEEDLE at the end"));
    }

    #[test]
    fn paths_and_context_separators_cannot_bypass_the_budget() {
        let path = PathBuf::from("p".repeat(MAX_SEARCH_RESULT_BYTES));
        let mut result = SearchResult::default();
        let matcher = build_matcher(&query(0)).unwrap();
        let mut sink = CollectingSink::new(&path, &matcher, &mut result, 1);
        assert!(!sink.collect(b"tiny", 1, None));
        assert!(result.lines.is_empty());
        assert_eq!(result.retained_bytes, 0);
        assert!(result.scan.byte_limit_reached);

        let mut result = SearchResult::default();
        let matcher = build_matcher(&query(0)).unwrap();
        let mut sink = CollectingSink::new(Path::new("a"), &matcher, &mut result, 1);
        let searcher = build_searcher(0, &matcher);
        while grep::searcher::Sink::context_break(&mut sink, &searcher).unwrap() {}
        assert!(result.scan.byte_limit_reached);
        assert!(result.retained_bytes <= MAX_SEARCH_RESULT_BYTES);
        assert_eq!(
            result.retained_bytes,
            result.lines.len() * std::mem::size_of::<SearchLine>()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cap-world-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir.canonicalize().expect("canonical scratch")
    }

    #[tokio::test]
    async fn extra_read_grants_never_grant_writes_or_neighboring_files() {
        let dir = scratch("skill-read-grants");
        let workspace = dir.join("workspace");
        let skill = dir.join("skill");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&skill).unwrap();
        let resource = skill.join("docs-zh.json");
        std::fs::write(&resource, "offline index").unwrap();
        let flat = dir.join("flat.md");
        std::fs::write(&flat, "flat skill").unwrap();
        let outside = dir.join("private.txt");
        std::fs::write(&outside, "private").unwrap();
        let world = LocalFs::new(&workspace)
            .also_readable(&skill)
            .also_readable(&flat);
        assert_eq!(world.read_text(&resource).await.unwrap(), "offline index");
        assert_eq!(world.read_text(&flat).await.unwrap(), "flat skill");
        assert!(world.read_text(&outside).await.is_err());
        assert!(world
            .read_text(&skill.join("../private.txt"))
            .await
            .is_err());
        assert!(world.write_text(&resource, "changed").await.is_err());
        assert!(world
            .write_text(&skill.join("new.txt"), "changed")
            .await
            .is_err());
        assert!(LocalFs::new(&workspace).read_text(&resource).await.is_err());
        assert_eq!(std::fs::read_to_string(&resource).unwrap(), "offline index");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn extra_read_grants_reject_windows_junction_escape() {
        let dir = scratch("skill-read-junction");
        let workspace = dir.join("workspace");
        let skill = dir.join("skill");
        let private = dir.join("private");
        for path in [&workspace, &skill, &private] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(private.join("secret.txt"), "private").unwrap();
        let junction = skill.join("escape");
        let result = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&private)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "junction creation failed: {result:?}"
        );
        let world = LocalFs::new(&workspace).also_readable(&skill);
        let result = world.read_text(&junction.join("secret.txt")).await;
        std::fs::remove_dir(&junction).unwrap();
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn extra_read_grants_reject_symlink_escape_and_retargeting() {
        let dir = scratch("skill-read-links");
        let workspace = dir.join("workspace");
        let skill = dir.join("skill");
        let outside = dir.join("private");
        for path in [&workspace, &skill, &outside] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(&outside, skill.join("escape")).unwrap();
        let alias = dir.join("alias");
        std::os::unix::fs::symlink(&skill, &alias).unwrap();
        let world = LocalFs::new(&workspace).also_readable(&alias);
        assert!(world
            .read_text(&skill.join("escape/secret.txt"))
            .await
            .is_err());
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&outside, &alias).unwrap();
        assert!(world.read_text(&alias.join("secret.txt")).await.is_err());
    }

    #[tokio::test]
    async fn text_and_bytes_agree_because_one_is_built_on_the_other() {
        let dir = scratch("agree");
        let fs = LocalFs::new(&dir);
        fs.write_text(Path::new("a.txt"), "héllo").await.unwrap();
        assert_eq!(fs.read_text(Path::new("a.txt")).await.unwrap(), "héllo");
        assert_eq!(
            fs.read_bytes(Path::new("a.txt")).await.unwrap(),
            "héllo".as_bytes()
        );
    }

    /// Writing through a link makes the file it leads to, so that is where the fence has
    /// to look when the file is not there yet.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_to_a_missing_file_outside_is_outside() {
        let dir = scratch("dangling");
        let inner = dir.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        for (name, target) in [
            ("out", "../made.txt"),
            ("in", "made.txt"),
            ("round", "round"),
        ] {
            std::os::unix::fs::symlink(target, inner.join(name)).unwrap();
            let expected = name == "in";
            assert_eq!(
                crate::tools::write_approval::path_in_workspace(name, &inner),
                expected,
                "{name}"
            );
            let wrote = LocalFs::new(&inner).write_text(Path::new(name), "x").await;
            assert_eq!(wrote.is_ok(), expected, "{name}: {wrote:?}");
        }
        assert!(!dir.join("made.txt").exists());
        assert_eq!(
            std::fs::read_to_string(inner.join("made.txt")).unwrap(),
            "x"
        );
    }

    #[tokio::test]
    async fn the_default_world_is_transparent() {
        // The property every existing caller depends on: adopting the seam
        // without choosing a world changes nothing. No fence, no extra
        // canonicalisation, no refusal — the path the tool resolved is the path
        // that gets read, exactly as a direct `std::fs` call would have.
        let dir = scratch("transparent");
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, "reachable").unwrap();
        std::fs::create_dir_all(dir.join("inner")).unwrap();

        let fenced = LocalFs::new(dir.join("inner"));
        assert!(
            fenced.read_text(&outside).await.is_err(),
            "a fenced world refuses a path outside it"
        );

        let plain = LocalFs::unfenced();
        assert_eq!(
            plain.read_text(&outside).await.unwrap(),
            "reachable",
            "the default world reaches whatever the tool resolved, like std::fs did"
        );
        plain.write_text(&outside, "written").await.unwrap();
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "written");
        assert_eq!(plain.canonicalize(&outside).await.unwrap(), outside);
    }

    /// A writes-only world fences mutations and nothing else.
    ///
    /// The two halves are one criterion on purpose: a world that refused the
    /// read too would pass an assertion about the write while being a different
    /// world from the one asked for, and "I can still look at my dependency
    /// cache" is the half a person actually feels.
    #[tokio::test]
    async fn a_writes_only_world_fences_the_write_and_not_the_read() {
        let dir = scratch("writes-only");
        let inside = dir.join("checkout");
        let outside = dir.join("elsewhere");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("seen.txt"), "readable").unwrap();

        let fs = LocalFs::writes_fenced(&inside);

        // Writable inside the fence, file and directory alike.
        fs.write_text(Path::new("made.txt"), "mine").await.unwrap();
        assert_eq!(
            std::fs::read_to_string(inside.join("made.txt")).unwrap(),
            "mine"
        );
        fs.create_dir_all(Path::new("sub/dir")).await.unwrap();
        assert!(inside.join("sub").join("dir").is_dir());

        // Readable outside it — that is the whole point of "writes only".
        assert_eq!(
            fs.read_text(&outside.join("seen.txt")).await.unwrap(),
            "readable",
            "a path outside the fence is still readable"
        );
        assert!(
            fs.list(&outside).await.is_ok(),
            "and so is a directory outside it"
        );
        assert!(fs.info(&outside.join("seen.txt")).await.unwrap().exists);

        // And a mutation outside it is refused, with the file untouched.
        for target in [outside.join("seen.txt"), outside.join("new.txt")] {
            let err = fs.write_text(&target, "changed").await.unwrap_err();
            assert!(err.is_denied(), "{target:?}: {err}");
        }
        let err = fs
            .create_dir_all(&outside.join("made-dir"))
            .await
            .unwrap_err();
        assert!(err.is_denied(), "{err}");
        assert_eq!(
            std::fs::read_to_string(outside.join("seen.txt")).unwrap(),
            "readable",
            "the refused write changed nothing"
        );
        assert!(!outside.join("made-dir").exists());
    }

    /// The temp directory is the one place outside the fence a write may land:
    /// a checkout that cannot make a scratch file breaks the toolchain without
    /// protecting anything.
    #[tokio::test]
    async fn a_writes_only_world_still_writes_where_it_was_told_it_may() {
        let dir = scratch("writes-only-allowed");
        let inside = dir.join("checkout");
        let scratch_pad = dir.join("scratch-pad");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&scratch_pad).unwrap();

        let fs = LocalFs::writes_fenced(&inside).also_writable(&scratch_pad);

        fs.write_text(&scratch_pad.join("temp.txt"), "ok")
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(scratch_pad.join("temp.txt")).unwrap(),
            "ok"
        );

        // Everything not named is still refused.
        let err = fs
            .write_text(&dir.join("neighbour.txt"), "no")
            .await
            .unwrap_err();
        assert!(err.is_denied(), "{err}");
    }

    #[tokio::test]
    async fn a_read_only_world_refuses_at_the_boundary() {
        let dir = scratch("ro");
        std::fs::write(dir.join("a.txt"), "before").unwrap();
        let fs = LocalFs::read_only(&dir);

        let err = fs
            .write_text(Path::new("a.txt"), "after")
            .await
            .unwrap_err();
        assert!(err.is_denied(), "{err}");
        // The refusal is the world's, so the file is untouched — not "the write
        // was logged and skipped", actually untouched.
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "before"
        );
        // And reading still works: read-only, not inert.
        assert_eq!(fs.read_text(Path::new("a.txt")).await.unwrap(), "before");
    }

    #[tokio::test]
    async fn a_path_escaping_the_root_is_denied_not_followed() {
        let dir = scratch("escape");
        std::fs::create_dir_all(dir.join("inside")).unwrap();
        let fs = LocalFs::new(dir.join("inside"));

        let err = fs.read_text(Path::new("../outside.txt")).await.unwrap_err();
        assert!(err.is_denied(), "{err}");
    }

    #[tokio::test]
    async fn canonicalize_applies_the_same_containment_a_write_would() {
        // The property a gate depends on: it cannot approve a path the world
        // would then refuse, and cannot refuse one the world would accept.
        let dir = scratch("canon");
        let fs = LocalFs::new(&dir);
        std::fs::write(dir.join("a.txt"), "x").unwrap();

        assert_eq!(
            fs.canonicalize(Path::new("a.txt")).await.unwrap(),
            dir.join("a.txt")
        );
        assert!(fs
            .canonicalize(Path::new("../elsewhere"))
            .await
            .unwrap_err()
            .is_denied());
    }

    #[tokio::test]
    async fn edit_refuses_an_ambiguous_match_rather_than_guessing() {
        let dir = scratch("edit");
        let fs = LocalFs::new(&dir);
        fs.write_text(Path::new("a.txt"), "x = 1\nx = 1\n")
            .await
            .unwrap();

        let err = fs
            .edit_text(Path::new("a.txt"), "x = 1", "x = 2")
            .await
            .unwrap_err();
        assert!(err.is_denied(), "{err}");
        assert_eq!(
            fs.read_text(Path::new("a.txt")).await.unwrap(),
            "x = 1\nx = 1\n",
            "an ambiguous edit must change nothing"
        );
    }

    #[tokio::test]
    async fn listing_reports_what_is_there_and_hides_nothing() {
        // The world does not own the skip-list. `list_directory` wants to print
        // `target/ (skipped)` — it cannot, if the world already dropped the entry.
        let dir = scratch("list");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("a.rs"), "").unwrap();
        let fs = LocalFs::new(&dir);

        let entries = fs.list(Path::new(".")).await.unwrap();
        let names: Vec<_> = entries
            .iter()
            .map(|e| e.path.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(names.contains(&"target".to_string()), "{names:?}");
        assert!(names.contains(&"src".to_string()));
        assert!(names.contains(&"a.rs".to_string()));
        assert!(
            entries
                .iter()
                .find(|e| e.path.ends_with("src"))
                .unwrap()
                .is_dir
        );
        assert!(
            !entries
                .iter()
                .find(|e| e.path.ends_with("a.rs"))
                .unwrap()
                .is_dir
        );
        // One level only — recursion and depth are the caller's policy.
        assert_eq!(names.len(), 3, "{names:?}");
    }

    /// Five methods over a map: the smallest world there is. What it proves is
    /// that a world implements the primitives and *inherits* `walk` — and that
    /// the inherited walk is the plain tree minus dotfiles and the caller's
    /// skips, nothing cleverer.
    struct Memory(std::collections::BTreeMap<PathBuf, Option<Vec<u8>>>); // None = dir

    #[async_trait]
    impl FileSystem for Memory {
        fn describe(&self) -> String {
            "in memory".into()
        }
        fn root(&self) -> PathBuf {
            PathBuf::from("/")
        }
        async fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, FsError> {
            match self.0.get(path) {
                Some(Some(bytes)) => Ok(bytes.clone()),
                Some(None) => Err(FsError::not_a_file(path)),
                None => Err(FsError::not_found(path)),
            }
        }
        async fn read_byte_range(
            &self,
            path: &Path,
            offset: u64,
            length: u64,
        ) -> Result<Vec<u8>, FsError> {
            match self.0.get(path) {
                Some(Some(bytes)) => {
                    let start = offset.min(bytes.len() as u64) as usize;
                    let end = offset.saturating_add(length).min(bytes.len() as u64) as usize;
                    Ok(bytes[start..end].to_vec())
                }
                Some(None) => Err(FsError::not_a_file(path)),
                None => Err(FsError::not_found(path)),
            }
        }
        async fn write_bytes(&self, _: &Path, _: &[u8]) -> Result<(), FsError> {
            Err(FsError::denied("frozen"))
        }
        async fn create_dir_all(&self, _: &Path) -> Result<(), FsError> {
            Err(FsError::denied("frozen"))
        }
        async fn list(&self, path: &Path) -> Result<Vec<DirEntry>, FsError> {
            if !matches!(self.0.get(path), Some(None)) {
                return Err(FsError::not_found(path));
            }
            Ok(self
                .0
                .iter()
                .filter(|(p, _)| p.parent() == Some(path))
                .map(|(p, v)| DirEntry {
                    path: p.clone(),
                    is_dir: v.is_none(),
                })
                .collect())
        }
        async fn info(&self, path: &Path) -> Result<FileInfo, FsError> {
            Ok(match self.0.get(path) {
                Some(v) => FileInfo {
                    exists: true,
                    is_dir: v.is_none(),
                    len: v.as_ref().map_or(0, |b| b.len() as u64),
                },
                None => FileInfo::default(),
            })
        }
        async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
            Ok(path.to_path_buf())
        }
    }

    #[tokio::test]
    async fn a_world_that_implements_the_primitives_inherits_walk() {
        let mut m = std::collections::BTreeMap::new();
        for dir in ["/", "/src", "/src/deep", "/target", "/.git"] {
            m.insert(PathBuf::from(dir), None);
        }
        for file in [
            "/src/a.rs",
            "/src/deep/b.rs",
            "/src/.hidden.rs",
            "/target/x.rs",
            "/.git/HEAD",
            "/top.rs",
        ] {
            m.insert(PathBuf::from(file), Some(Vec::new()));
        }
        let world = Memory(m);
        let skip: SkipDir = Arc::new(|dir: &Path| dir.ends_with("target"));
        let mut found = world
            .walk(Path::new("/"), &skip, &CancellationToken::new())
            .await
            .unwrap();
        found.sort();
        assert_eq!(
            found,
            vec![
                PathBuf::from("/src/a.rs"),
                PathBuf::from("/src/deep/b.rs"),
                PathBuf::from("/top.rs"),
            ],
            "dotfiles and the caller's skip-dir are out; everything else is in"
        );
    }

    #[cfg(feature = "tools")]
    #[tokio::test]
    async fn the_local_walk_is_fenced_and_gitignore_aware() {
        let dir = scratch("walk");
        std::fs::create_dir_all(dir.join("inside/src")).unwrap();
        std::fs::create_dir_all(dir.join("inside/target")).unwrap();
        std::fs::write(dir.join("inside/src/a.rs"), "").unwrap();
        std::fs::write(dir.join("inside/target/x.rs"), "").unwrap();
        std::fs::write(dir.join("inside/gen.rs"), "").unwrap();
        std::fs::write(dir.join("inside/.gitignore"), "gen.rs\n").unwrap();
        // The walker honours `.gitignore` only inside a repository (ripgrep's
        // `require_git`), which is how the tools always behaved; a bare `.git`
        // is enough to make it one.
        std::fs::create_dir_all(dir.join("inside/.git")).unwrap();
        std::fs::write(dir.join("outside.rs"), "").unwrap();
        let fs = LocalFs::new(dir.join("inside"));

        let skip: SkipDir = Arc::new(|dir: &Path| dir.ends_with("target"));
        let mut found = fs
            .walk(Path::new("."), &skip, &CancellationToken::new())
            .await
            .unwrap();
        found.sort();
        assert_eq!(
            found,
            vec![dir.join("inside/src/a.rs")],
            "gitignored, skipped and hidden entries are out"
        );
        // The fence applies to a walk exactly as to a read: a root outside it is
        // refused, not walked.
        let err = fs
            .walk(Path::new(".."), &skip, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.is_denied(), "{err}");
    }

    /// A walk nobody is waiting for stops where it is.
    ///
    /// The walk runs synchronously on the blocking pool, so it is the only
    /// thing in a position to notice a stop: without this it scanned the whole
    /// tree after the person had pressed stop, and the turn stayed open for as
    /// long as that took.
    #[cfg(feature = "tools")]
    #[tokio::test]
    async fn a_walk_the_caller_stopped_goes_no_further() {
        let dir = scratch("walk-stop");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        for name in ["a.rs", "b.rs", "c.rs"] {
            std::fs::write(dir.join("src").join(name), "").unwrap();
        }
        let fs = LocalFs::new(&dir);
        let skip: SkipDir = Arc::new(|_: &Path| false);

        let running = CancellationToken::new();
        assert_eq!(
            fs.walk(Path::new("."), &skip, &running)
                .await
                .unwrap()
                .len(),
            3,
            "the negative control: nothing was stopped, so everything is walked"
        );

        let stopped = CancellationToken::new();
        stopped.cancel();
        assert!(
            fs.walk(Path::new("."), &skip, &stopped)
                .await
                .unwrap()
                .is_empty(),
            "a stopped walk kept going"
        );
    }

    #[tokio::test]
    async fn info_reports_absence_rather_than_failing() {
        let dir = scratch("info");
        let fs = LocalFs::new(&dir);
        let info = fs.info(Path::new("nope.txt")).await.unwrap();
        assert!(!info.exists);
    }

    /// The size limit stands in for a full disk: the write fails partway.
    #[cfg(unix)]
    #[test]
    fn a_write_that_runs_out_of_room_leaves_the_old_contents() {
        const DIR: &str = "ATOMCODE_TEST_NO_ROOM_DIR";
        let old = "old\n".repeat(75);
        if let Some(dir) = std::env::var_os(DIR) {
            let dir = PathBuf::from(dir);
            let new = "new\n".repeat(5000);
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let fs = LocalFs::unfenced();
                let file = dir.join("f.txt");
                assert!(fs.write_bytes(&file, new.as_bytes()).await.is_err());
                assert_eq!(std::fs::read_to_string(&file).unwrap(), old);
                assert!(fs
                    .write_text_with_previous(&file, &new, 1 << 20)
                    .await
                    .is_err());
                assert_eq!(std::fs::read_to_string(&file).unwrap(), old);
                for made in ["one.txt", "two.txt"] {
                    let made = dir.join(made);
                    let failed = if made.ends_with("one.txt") {
                        fs.write_bytes(&made, new.as_bytes()).await.is_err()
                    } else {
                        fs.write_text_with_previous(&made, &new, 1 << 20)
                            .await
                            .is_err()
                    };
                    assert!(failed && !made.exists(), "a partial new file stayed");
                }
            });
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f.txt"), &old).unwrap();
        // Output goes nowhere: the limit covers the harness's own files too.
        let status = std::process::Command::new("sh")
            .args([
                "-c",
                "trap '' XFSZ; ulimit -f 1; exec \"$0\" \"$@\" >/dev/null 2>&1",
            ])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "world::tests::a_write_that_runs_out_of_room_leaves_the_old_contents",
            ])
            .env(DIR, dir.path())
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[tokio::test]
    async fn an_overwrite_replaces_the_whole_contents_whatever_the_lengths() {
        let dir = tempfile::tempdir().unwrap();
        let fs = LocalFs::unfenced();
        let file = dir.path().join("f.txt");
        for contents in ["first", "a much longer second", "3rd", "", "again"] {
            fs.write_bytes(&file, contents.as_bytes()).await.unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), contents);
        }
        for contents in ["first", "a much longer second", "3rd", "", "again"] {
            fs.write_text_with_previous(&file, contents, 1 << 20)
                .await
                .unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), contents);
        }
    }
}

#[cfg(test)]
mod bounded_line_tests {
    use super::*;

    #[tokio::test]
    async fn bounded_byte_reads_preserve_binary_windows_and_world_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(dir.path());
        let path = Path::new("bytes");
        fs.write_bytes(path, &[255, 0, 129, 13]).await.unwrap();
        assert_eq!(fs.read_byte_range(path, 1, 2).await.unwrap(), [0, 129]);
        assert_eq!(fs.read_byte_range(path, 3, 4).await.unwrap(), [13]);
        assert!(fs.read_byte_range(path, 4, 1).await.unwrap().is_empty());
        assert!(fs.read_byte_range(path, 0, 0).await.unwrap().is_empty());
        assert_eq!(fs.read_bytes_bounded(path, 3).await.unwrap(), None);
        assert_eq!(
            fs.read_bytes_bounded(path, 4).await.unwrap(),
            Some(vec![255, 0, 129, 13])
        );
        assert_eq!(
            fs.read_byte_range(Path::new("."), 0, 0)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::NotAFile
        );
        assert!(fs
            .read_byte_range(dir.path().parent().unwrap(), 0, 0)
            .await
            .unwrap_err()
            .is_denied());
    }

    #[tokio::test]
    async fn byte_window_reads_across_a_sparse_file_without_loading_its_prefix() {
        use std::io::{Seek, SeekFrom, Write};
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let path = Path::new("sparse");
        let offset = 128 * 1024 * 1024;
        let mut file = std::fs::File::create(root.path().join(path)).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&[0xff, 0xfe]).unwrap();
        drop(file);
        assert_eq!(
            world.read_byte_range(path, offset - 1, 3).await.unwrap(),
            [0, 0xff, 0xfe]
        );
        assert_eq!(world.read_bytes_bounded(path, 0).await.unwrap(), None);
        world.write_bytes(path, &[]).await.unwrap();
        assert_eq!(
            world.read_bytes_bounded(path, 0).await.unwrap(),
            Some(Vec::new())
        );
    }

    #[tokio::test]
    async fn bounded_lines_match_text_lines_and_reject_an_over_budget_reader() {
        for text in ["", "a", "a\n", "\n", "a\r\nb\r\n", "a\nb", "中文\n下一行"] {
            assert_eq!(
                count_reader_lines(text.as_bytes(), text.len() as u64)
                    .await
                    .unwrap(),
                Some(text.lines().count())
            );
        }
        // Models a file that grew after the metadata check, including no newline.
        let bytes = vec![b'x'; 100_000];
        assert_eq!(
            count_reader_lines(bytes.as_slice(), 10).await.unwrap(),
            None
        );
        assert_eq!(
            count_reader_lines(bytes.as_slice(), 100_000).await.unwrap(),
            Some(1)
        );
    }

    #[tokio::test]
    async fn read_at_matches_a_slice_and_stops_at_eof() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a"), b"0123456789").unwrap();
        let world = LocalFs::new(root.path());
        assert!(world.supports_random_read());
        assert_eq!(world.read_at(Path::new("a"), 2, 3).await.unwrap(), b"234");
        assert_eq!(world.read_at(Path::new("a"), 8, 99).await.unwrap(), b"89");
        assert!(world
            .read_at(Path::new("a"), 20, 3)
            .await
            .unwrap()
            .is_empty());
    }

    /// Returns at most `per_read` bytes per poll, like an interrupted syscall or
    /// a network filesystem. `read_at` must keep reading until the limit or EOF.
    struct Trickle {
        bytes: Vec<u8>,
        pos: usize,
        per_read: usize,
    }

    impl tokio::io::AsyncRead for Trickle {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let this = self.get_mut();
            let end = (this.pos + this.per_read.min(buf.remaining())).min(this.bytes.len());
            buf.put_slice(&this.bytes[this.pos..end]);
            this.pos = end;
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn read_up_to_fills_the_request_despite_short_reads() {
        let trickle = || Trickle {
            bytes: b"0123456789".to_vec(),
            pos: 0,
            per_read: 3,
        };
        // Short reads are not EOF: keep going until the request is full.
        assert_eq!(read_up_to(trickle(), 10).await.unwrap(), b"0123456789");
        assert_eq!(read_up_to(trickle(), 4).await.unwrap(), b"0123");
        // A short result is only end of file after the source is exhausted.
        assert_eq!(read_up_to(trickle(), 99).await.unwrap(), b"0123456789");
    }

    #[tokio::test]
    async fn read_at_refuses_paths_outside_the_world() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), b"secret").unwrap();
        let world = LocalFs::new(root.path());
        assert_eq!(
            world
                .read_at(&outside.path().join("secret"), 0, 6)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::Denied
        );
    }

    #[tokio::test]
    async fn bounded_local_inspection_respects_the_world_and_size_limit() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a"), "a\nb\n").unwrap();
        std::fs::write(outside.path().join("secret"), "secret").unwrap();
        let world = LocalFs::new(root.path());
        assert_eq!(
            world.count_lines_bounded(Path::new("a"), 4).await.unwrap(),
            Some(2)
        );
        assert_eq!(
            world.count_lines_bounded(Path::new("a"), 3).await.unwrap(),
            None
        );
        assert_eq!(
            world
                .count_lines_bounded(&outside.path().join("secret"), 100)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::Denied
        );
        assert_eq!(
            world
                .count_lines_bounded(Path::new("."), 100)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_read_failure_never_returns_a_partial_line_count() {
        struct Fails;
        impl tokio::io::AsyncRead for Fails {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::other("read failed")))
            }
        }
        use tokio::io::AsyncReadExt;
        assert!(count_reader_lines(b"first\n".as_slice().chain(Fails), 100)
            .await
            .is_err());
    }
}

#[cfg(test)]
mod capped_output_tests {
    use super::*;

    fn display(output: CapturedOutput) -> String {
        output.decode_with(|bytes| String::from_utf8_lossy(bytes).into_owned())
    }

    #[test]
    fn capped_bytes_keeps_the_head_and_tail_and_marks_the_middle() {
        let mut bytes = CappedBytes::new(100);
        bytes.push(&[b'a'; 60]);
        bytes.push(&[b'b'; 60]);
        let output = bytes.finish();
        assert_eq!(
            output,
            CapturedOutput::Truncated {
                head: [vec![b'a'; 60], vec![b'b'; 15]].concat(),
                tail: vec![b'b'; 25],
                omitted: 20,
            }
        );
        assert!(display(output).contains("20 bytes omitted"));
    }

    #[test]
    fn capped_bytes_is_identity_below_the_cap() {
        let mut bytes = CappedBytes::new(100);
        bytes.push(b"hello");
        bytes.push(b" world");
        assert_eq!(
            bytes.finish(),
            CapturedOutput::Whole(b"hello world".to_vec())
        );
    }

    #[test]
    fn capped_bytes_bounds_a_single_huge_chunk() {
        let mut bytes = CappedBytes::new(100);
        bytes.push(&[b'x'; 1_000_000]);
        assert_eq!(
            bytes.finish(),
            CapturedOutput::Truncated {
                head: vec![b'x'; 75],
                tail: vec![b'x'; 25],
                omitted: 999_900,
            }
        );
    }

    #[test]
    fn capped_bytes_merges_tiny_chunks_and_keeps_the_newest() {
        let mut bytes = CappedBytes::new(1024);
        for n in 0..10_000 {
            bytes.push(&[(n % 256) as u8]);
        }
        assert!(bytes.tail.len() <= 2, "{:?}", bytes.tail.len());
        let CapturedOutput::Truncated { tail, .. } = bytes.finish() else {
            panic!("expected capped output");
        };
        assert_eq!(
            tail,
            (9744..10_000).map(|n| (n % 256) as u8).collect::<Vec<_>>()
        );
    }

    #[test]
    fn capped_bytes_preserves_raw_bytes_at_both_sides_of_the_gap() {
        let mut bytes = CappedBytes::new(100);
        bytes.push(&[b'A'; 74]);
        bytes.push(&[0xE4, 0xB8, 0xAD]);
        bytes.push(&[0x81]);
        bytes.push(&[b'B'; 24]);
        let CapturedOutput::Truncated {
            head,
            tail,
            omitted,
        } = bytes.finish()
        else {
            panic!("expected capped output");
        };
        assert_eq!(head.last(), Some(&0xE4));
        assert_eq!(tail.first(), Some(&0x81));
        assert_eq!(omitted, 2);
    }

    #[test]
    #[cfg(feature = "tools")]
    fn the_capture_marker_is_distinct_from_the_artifact_marker() {
        let mut bytes = CappedBytes::new(100);
        bytes.push(&[b'x'; 1_000]);
        let text = display(bytes.finish());
        assert!(
            text.contains("[atomcode: captured output truncated"),
            "{text}"
        );
        assert!(!text.contains(crate::tools::output_artifact::ARTIFACT_TRUNCATION_MARKER_PREFIX));
    }

    struct Flood {
        chunks: std::sync::Mutex<std::collections::VecDeque<Chunk>>,
    }

    #[async_trait::async_trait]
    impl Process for Flood {
        async fn next_chunk(&self) -> Option<Chunk> {
            self.chunks.lock().unwrap().pop_front()
        }
        async fn wait(&self) -> Result<Exit, String> {
            Ok(Exit {
                code: Some(0),
                signal: None,
            })
        }
        async fn kill(&self) {}
    }

    #[tokio::test]
    async fn collect_within_capped_bounds_each_stream_and_marks_the_middle() {
        let mut chunks = std::collections::VecDeque::new();
        for _ in 0..100 {
            chunks.push_back(Chunk::Stdout(vec![b'a'; 100]));
            chunks.push_back(Chunk::Stderr(vec![b'e'; 100]));
        }
        let flood = Flood {
            chunks: std::sync::Mutex::new(chunks),
        };
        let collected = flood
            .collect_within_capped(None, Some(1_000))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            collected.stdout,
            CapturedOutput::Truncated {
                head: vec![b'a'; 750],
                tail: vec![b'a'; 250],
                omitted: 9_000,
            }
        );
        assert_eq!(
            collected.stderr,
            CapturedOutput::Truncated {
                head: vec![b'e'; 750],
                tail: vec![b'e'; 250],
                omitted: 9_000,
            }
        );
    }
}
