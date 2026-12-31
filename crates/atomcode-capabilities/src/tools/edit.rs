//! `edit_file` — replace an exact, UNIQUE text fragment in a file (or all of them
//! with `replace_all`). Mutates the filesystem ⇒ always `Risky`. This is the
//! production editor's neutral TEXT mode only — the line-number / edits-array /
//! symbol modes and the auto-fix / file_store / LSP enrichments are dropped (they
//! need the heavy coding context).

use super::{coerce_eol, err, ok, resolve_path};
use async_trait::async_trait;
use atomcode_kernel::tool::{RiskLevel, Tool, ToolContext, ToolResult};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use tokio::sync::Mutex as AsyncMutex;

pub struct EditFileTool {
    world: Arc<dyn crate::world::FileSystem>,
    diff_sensitive_paths: Option<super::SensitivePaths>,
}

impl Default for EditFileTool {
    fn default() -> Self {
        Self::with_world(Arc::new(crate::world::LocalFs::unfenced()))
    }
}

impl EditFileTool {
    /// Route this tool's reads and writes through `world`.
    pub fn with_world(world: Arc<dyn crate::world::FileSystem>) -> Self {
        Self {
            world,
            diff_sensitive_paths: None,
        }
    }

    /// Opt in to file diffs with the host's sensitive-path policy.
    pub fn with_file_diffs(mut self, sensitive: super::SensitivePaths) -> Self {
        self.diff_sensitive_paths = Some(sensitive);
        self
    }

    /// Whether this edit may report the file's whole text to a listening driver.
    async fn reports_file_diffs(&self, path: &Path, raw: &str, ctx: &ToolContext) -> bool {
        match &self.diff_sensitive_paths {
            Some(sensitive) if ctx.progress.file_edit_budget(path, "").is_some() => {
                sensitive
                    .allows_file_diff(path, raw, &ctx.working_dir, &*self.world)
                    .await
            }
            _ => false,
        }
    }
}

type PathLock = AsyncMutex<()>;

fn edit_path_locks() -> &'static Mutex<HashMap<PathBuf, Weak<PathLock>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<PathLock>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Deliberately NOT routed through the world.
///
/// This canonicalisation produces a *lock key*, not a fact about the file: it
/// serialises this process's own concurrent edits to one path. A world that
/// cannot canonicalise (a remote one, say) falls through to the raw path, which
/// is still a perfectly good key — and going through the async seam would turn a
/// synchronous helper async to buy nothing. The rule "branch only on facts from
/// your own world" is about what the tool *decides*; this decides nothing.
pub(crate) fn edit_path_lock(path: &Path) -> Arc<PathLock> {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut locks = edit_path_locks().lock().unwrap_or_else(|p| p.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(AsyncMutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

#[derive(Deserialize)]
struct Args {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[async_trait]
impl Tool for EditFileTool {
    fn name(&self) -> &str {
        "edit_file"
    }
    fn description(&self) -> &str {
        "Replace an exact text fragment in a file. `old_string` must match EXACTLY \
         (including whitespace and indentation) and, unless `replace_all` is true, must \
         be UNIQUE in the file — include enough surrounding context to make it unique. \
         On no-match or an ambiguous match the file is left UNCHANGED. Relative paths \
         resolve against the working directory. Use the latest read_file output, omit \
         its line-number prefixes, and choose a short unique fragment. Do not build \
         old_string from memory or reuse text from before another edit. After a no-match, \
         rebuild old_string from the returned CURRENT text or re-read the file; never \
         repeat the same failed arguments."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": { "type": "string", "description": "Path to edit (absolute, or relative to the working directory)" },
                "old_string": { "type": "string", "description": "Exact text to find. Must be unique unless replace_all is true." },
                "new_string": { "type": "string", "description": "Replacement text." },
                "replace_all": { "type": "boolean", "description": "Replace ALL occurrences (default false = require a unique match)." }
            },
            "required": ["file_path", "old_string", "new_string"]
        })
    }
    fn risk(&self, _args: &str) -> RiskLevel {
        RiskLevel::Risky // mutates an existing file
    }
    fn always_grant_scope(&self, _args: &str) -> String {
        // Tool-wide: "总是 / Always" approves every edit this session (v1 parity),
        // not just this one exact file/old/new triple.
        String::new()
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let a: Args = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => {
                return err(format!(
                    "edit_file: invalid arguments: {e}. Expected \
                     {{\"file_path\",\"old_string\",\"new_string\"}}."
                ))
            }
        };
        if a.old_string == a.new_string {
            return err(
                "edit_file: old_string and new_string are identical — nothing to change."
                    .to_string(),
            );
        }
        if a.old_string.is_empty() {
            return err(
                "edit_file: old_string is empty — provide the exact text fragment to replace."
                    .to_string(),
            );
        }
        let path = resolve_path(&a.file_path, &ctx.working_dir);
        // Serialize AtomCode edits to the same canonical file. The byte-for-byte
        // pre-commit check also catches external changes that happen before the check.
        let path_lock = edit_path_lock(&path);
        let _path_guard = path_lock.lock().await;
        let file_diffs = self.reports_file_diffs(&path, &a.file_path, ctx).await;
        let raw = match self.world.read_bytes(&path).await {
            Ok(b) => b,
            Err(e) => {
                return err(format!(
                    "edit_file: cannot read {}: {e}",
                    crate::pathnorm::to_display(&path)
                ))
            }
        };
        // Decode to UTF-8 for matching, remembering the on-disk encoding so the edit is
        // written back in the SAME encoding. A GBK/GB18030 file (Chinese Windows) is
        // edited in place; an ambiguous non-UTF-8 file is refused, not corrupted.
        let decoded = match crate::tools::encoding::decode_for_edit(&path, &raw) {
            Some(d) => d,
            None => {
                return err(format!(
                    "edit_file: cannot read {} as UTF-8 or a supported legacy text encoding \
                     (GBK/GB18030, or UTF-16 with a byte order mark). Convert it to UTF-8 first. \
                     The file was NOT modified.",
                    crate::pathnorm::to_display(&path)
                ))
            }
        };
        let content = decoded.text;
        let file_encoding = decoded.encoding;

        // Line-ending tolerance: read_file shows the model LF-normalized text (it does
        // `str::lines()`, which strips the `\r` from every `\r\n`), but the file on disk
        // may be CRLF. Match literally first; on a literal hit the model's strings already
        // agree with the file's bytes, so old/new are used VERBATIM. Only if the literal
        // match fails do we coerce BOTH old_string and new_string to the file's EOL — that
        // rescues an LF-copied edit of a CRLF file without injecting mixed endings, and
        // (unlike coercing unconditionally) leaves verbatim edits of LF files untouched.
        let literal = literal_matches(&content, &a.old_string);
        let (old_match, new_match, count) = if literal > 0 {
            // One line of a file that ends every line with CRLF matches as it is, and
            // the lines the edit adds must end the same way.
            let new = if crlf_only(&content) {
                coerce_eol(&a.new_string, "\r\n")
            } else {
                a.new_string.clone()
            };
            (a.old_string.clone(), new, literal)
        } else {
            let file_eol = if content.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            let old_c = coerce_eol(&a.old_string, file_eol);
            let c = content.matches(&old_c).count();
            (old_c, coerce_eol(&a.new_string, file_eol), c)
        };
        if count == 0 {
            // Last-resort whitespace-normalized fuzzy fallback (ported from the v1
            // editor). The common failure it rescues: the model reproduced the snippet
            // with the wrong INDENTATION whitespace (e.g. spaces where the file uses
            // tabs — read_file passes the real tabs, but the model emits spaces), so the
            // exact / EOL-coerced match can't find it and the model resorts to a shell
            // script. `try_fuzzy_replace` matches line-by-line ignoring leading/trailing
            // whitespace, then re-anchors the replacement to the file's REAL indent. It
            // is guarded (≥10 chars of trimmed content, and unique unless replace_all)
            // so it can't fire on short/ambiguous fragments.
            if let Some((fuzzy_result, fuzzy_count)) =
                try_fuzzy_replace(&content, &a.old_string, &a.new_string, a.replace_all)
            {
                if fuzzy_result == content {
                    return err(
                        "edit_file: the fuzzy (whitespace-normalized) match produced no \
                         change — old_string and new_string differ only in whitespace."
                            .to_string(),
                    );
                }
                if let Err(msg) = write_encoded_if_unchanged(
                    self.world.as_ref(),
                    &path,
                    &raw,
                    &fuzzy_result,
                    file_encoding,
                )
                .await
                {
                    return err(msg);
                }
                if file_diffs {
                    ctx.progress
                        .report_file_edit(&path, &content, &fuzzy_result);
                }
                let diff = build_compact_diff(&content, &fuzzy_result);
                return ok(format!(
                    "Edited {} (fuzzy whitespace match, {fuzzy_count} replacement{})\n{}",
                    crate::pathnorm::to_display(&path),
                    if fuzzy_count == 1 { "" } else { "s" },
                    diff,
                ));
            }
            // Tier 2: whitespace-INSENSITIVE match (interior spaces/tabs deleted before
            // comparing). Rescues the single dense line whose interior spacing the model got
            // wrong — or dropped entirely (`["a","b"]` vs `["a", "b"]`) — which edge-trim
            // fuzzy can't absorb and block-anchor can't reach (needs ≥3 lines). Same ≥10-char
            // + uniqueness guards as the fuzzy tier.
            if let Some((ws_result, ws_count)) = try_whitespace_insensitive_replace(
                &content,
                &a.old_string,
                &a.new_string,
                a.replace_all,
            ) {
                if ws_result == content {
                    return err(
                        "edit_file: the whitespace-insensitive match produced no change — \
                         old_string and new_string differ only in whitespace."
                            .to_string(),
                    );
                }
                if let Err(msg) = write_encoded_if_unchanged(
                    self.world.as_ref(),
                    &path,
                    &raw,
                    &ws_result,
                    file_encoding,
                )
                .await
                {
                    return err(msg);
                }
                if file_diffs {
                    ctx.progress.report_file_edit(&path, &content, &ws_result);
                }
                let diff = build_compact_diff(&content, &ws_result);
                return ok(format!(
                    "Edited {} (whitespace-insensitive match, {ws_count} replacement{})\n{}",
                    crate::pathnorm::to_display(&path),
                    if ws_count == 1 { "" } else { "s" },
                    diff,
                ));
            }
            // Tier 3: block-anchor match (first+last line anchors, ONE interior line's drift
            // tolerated). Absorbs the "model got one interior line slightly wrong" case that
            // otherwise sends a weak model reaching for `sed`. Unique + at-most-one-drift guarded.
            if let Some((anchor_result, _)) =
                try_block_anchor_replace(&content, &a.old_string, &a.new_string)
            {
                if anchor_result != content {
                    if let Err(msg) = write_encoded_if_unchanged(
                        self.world.as_ref(),
                        &path,
                        &raw,
                        &anchor_result,
                        file_encoding,
                    )
                    .await
                    {
                        return err(msg);
                    }
                    if file_diffs {
                        ctx.progress
                            .report_file_edit(&path, &content, &anchor_result);
                    }
                    let diff = build_compact_diff(&content, &anchor_result);
                    return ok(format!(
                        "Edited {} (anchored block match, 1 replacement)\n{}",
                        crate::pathnorm::to_display(&path),
                        diff,
                    ));
                }
            }
            return err(format!(
                "edit_file: old_string not found in {}. The file was NOT modified. {}",
                crate::pathnorm::to_display(&path),
                closest_match_hint(&content, &a.old_string)
            ));
        }
        if count > 1 && !a.replace_all {
            return err(format!(
                "edit_file: old_string appears {count} times in {} — it must be unique. Add \
                 surrounding context to disambiguate, or set replace_all=true. The file was \
                 NOT modified.",
                crate::pathnorm::to_display(&path)
            ));
        }
        if old_match == new_match {
            // Originals differed (the early guard passed) but EOL-coercion collapsed them
            // to the same bytes → the replacement would be a silent no-op.
            return err(
                "edit_file: old_string and new_string are identical after line-ending \
                 normalization — nothing to change."
                    .to_string(),
            );
        }

        let updated = if a.replace_all {
            content.replace(&old_match, &new_match)
        } else {
            content.replacen(&old_match, &new_match, 1)
        };
        if let Err(msg) =
            write_encoded_if_unchanged(self.world.as_ref(), &path, &raw, &updated, file_encoding)
                .await
        {
            return err(msg);
        }
        let replaced = if a.replace_all { count } else { 1 };
        if file_diffs {
            ctx.progress.report_file_edit(&path, &content, &updated);
        }
        let diff = build_compact_diff(&content, &updated);
        ok(format!(
            "Edited {} ({replaced} replacement{})\n{}",
            crate::pathnorm::to_display(&path),
            if replaced == 1 { "" } else { "s" },
            diff,
        ))
    }
}

/// Write edited text back to `path` in its original on-disk `encoding`. Refuses (Err
/// with a user-facing message) rather than write replacement bytes if the text cannot
/// be represented — so a failed re-encode leaves the file untouched, never corrupted.
async fn write_encoded(
    world: &dyn crate::world::FileSystem,
    path: &std::path::Path,
    text: &str,
    encoding: crate::tools::encoding::FileEncoding,
) -> Result<(), String> {
    let bytes = crate::tools::encoding::encode(text, encoding).ok_or_else(|| {
        format!(
            "edit_file: cannot re-encode the edit to {}'s original encoding; the file was \
             NOT modified. Convert it to UTF-8 first.",
            crate::pathnorm::to_display(path)
        )
    })?;
    world.write_bytes(path, &bytes).await.map_err(|e| {
        format!(
            "edit_file: failed to write {}: {e}",
            crate::pathnorm::to_display(path)
        )
    })?;
    super::git_index::note_write(path, &bytes);
    Ok(())
}

/// Commit an edit only while the file still contains the bytes read at the start of
/// this tool invocation. This is a process-local locked compare-and-write: other
/// AtomCode workers serialize on the same canonical path. The comparison is an additional
/// best-effort guard for external writers; because ordinary filesystems do not provide a
/// portable compare-and-swap write, an unrelated process can still race after the check.
async fn write_encoded_if_unchanged(
    world: &dyn crate::world::FileSystem,
    path: &Path,
    expected: &[u8],
    text: &str,
    encoding: crate::tools::encoding::FileEncoding,
) -> Result<(), String> {
    let current = world.read_bytes(path).await.map_err(|e| {
        format!(
            "edit_file: cannot re-read {} before commit: {e}. The file was NOT modified.",
            crate::pathnorm::to_display(path)
        )
    })?;
    if current != expected {
        return Err(format!(
            "edit_file: {} changed after it was read. The file was NOT modified. Re-read it \
             and retry the edit against the current content.",
            crate::pathnorm::to_display(path)
        ));
    }
    write_encoded(world, path, text, encoding).await
}

/// How far the closest-line scan looks into the file. The verbatim window below may sit
/// at the very end of that range, so the line cache holds a little more.
const MAX_SCAN_LINES: usize = 20_000;

/// Hard caps on the verbatim excerpt handed back on a failed match.
///
/// The window SHRINKS to fit `MAX_EXCERPT_CHARS`; it never truncates a line, because a
/// truncated line is worthless here — the excerpt exists precisely so it can be copied
/// EXACTLY. A file whose closest line alone busts the budget (minified bundles, one-line
/// JSON) therefore yields no excerpt and falls back to the short "re-read" hint.
const MAX_EXCERPT_CHARS: usize = 2000;
const MAX_EXCERPT_LINES: usize = 40;

// Real use logs: of 45 `old_string not found` errors, 7 were a RETRY with the SAME
// old_string — the model re-sent the identical fragment that just failed. The error already
// hands back the current text, so the only missing piece is telling it plainly that the
// retry it is about to make cannot succeed.
const REREAD_HINT: &str =
    "Re-read the file and copy the exact current text (including whitespace). Do NOT retry \
     with the same old_string — it just failed and will fail identically; the file's current \
     text must come from a fresh read, not from the fragment you already sent.";

/// A verbatim window of the file's CURRENT text around `center` (0-based line index),
/// sized to cover roughly what `old_string` spanned. Returns `(first, last, text)` with
/// 1-based INCLUSIVE line numbers.
///
/// Built from `content.lines()`, i.e. LF-normalized — exactly the shape `read_file` shows
/// the model, and the shape `edit_file`'s EOL coercion accepts back on a CRLF file.
fn current_text_window(
    lines: &[&str],
    center: usize,
    wanted_lines: usize,
) -> Option<(usize, usize, String)> {
    let cost = |line: &str| line.chars().count() + 1;
    if cost(lines.get(center)?) > MAX_EXCERPT_CHARS {
        return None;
    }
    let span = (wanted_lines + 4).clamp(8, MAX_EXCERPT_LINES);
    let mut start = center.saturating_sub(2);
    let mut end = (start + span).min(lines.len()); // exclusive
    let mut used: usize = lines[start..end].iter().copied().map(cost).sum();
    // Shrink from the edges, tail first, never dropping the centre line.
    while used > MAX_EXCERPT_CHARS && end > center + 1 {
        end -= 1;
        used -= cost(lines[end]);
    }
    while used > MAX_EXCERPT_CHARS && start < center {
        used -= cost(lines[start]);
        start += 1;
    }
    if used > MAX_EXCERPT_CHARS {
        return None;
    }
    Some((start + 1, end, lines[start..end].join("\n")))
}

/// What to tell the model when `old_string` did not match.
///
/// Beyond naming the closest line, this hands back the file's CURRENT text for the
/// surrounding block VERBATIM. The failure this addresses is not a near-miss on the text
/// the model just read — it is an edit written from MEMORY of a region that scrolled out
/// of context (long session, large single file, post-compaction). Telling such a model to
/// "re-read the surrounding block" costs a whole extra round-trip before it can even try
/// again, and it has to guess which range to read; the block is already in hand here, so
/// hand it over. Only the text we actually hold is asserted — when no window fits the
/// budget the wording falls back to asking for a re-read, because then we genuinely have
/// nothing to give.
fn closest_match_hint(content: &str, old_string: &str) -> String {
    let wanted = old_string
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(str::trim)
        .unwrap_or("");
    if wanted.chars().count() < 4 {
        return REREAD_HINT.to_string();
    }

    let lines: Vec<&str> = content
        .lines()
        .take(MAX_SCAN_LINES + MAX_EXCERPT_LINES)
        .collect();
    let wanted_lower = wanted.to_lowercase();
    let mut best: Option<(usize, usize)> = None;
    for (index, line) in lines.iter().take(MAX_SCAN_LINES).enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let score = common_prefix_chars(&wanted_lower, &trimmed.to_lowercase());
        if best.as_ref().map_or(true, |(_, current)| score > *current) {
            best = Some((index, score));
        }
    }
    let Some((index, _)) = best.filter(|(_, score)| *score >= 4) else {
        return REREAD_HINT.to_string();
    };
    let head = format!(
        "The closest current line starts at line {}: {:?}.",
        index + 1,
        lines[index].trim().chars().take(160).collect::<String>()
    );
    match current_text_window(&lines, index, old_string.lines().count()) {
        Some((first, last, text)) => format!(
            "{head} The file's CURRENT text for lines {first}-{last} follows verbatim — build \
             old_string from it rather than from memory, and do NOT retry with the old_string \
             you just sent (it failed and will fail identically):\n\
             --- current lines {first}-{last} ---\n{text}\n--- end current lines ---"
        ),
        None => {
            format!(
                "{head} Re-read the surrounding block and retry with its exact current \
                     text — do NOT reuse the old_string that just failed."
            )
        }
    }
}

fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

const MAX_DIFF_LINES: usize = 60;

/// The `+N -M` an `edit_file` result shows, counted from the diff it carries.
/// `partial` when the diff was cut — at [`MAX_DIFF_LINES`] here, or by the
/// runtime's byte cap on a result of long lines — so the counts cover only
/// the part that was kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EditLineCounts {
    pub additions: usize,
    pub deletions: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// The lines of a diff as `similar` splits them: at `\r\n`, `\n` or a lone
/// `\r`. A diff line always carries its ` `/`+`/`-` prefix, so the empty
/// pieces this leaves between `\r` and `\n` are never lines of the diff.
/// Every reader of an `edit_file` diff splits with this, so a screen draws the
/// rows the count was taken from.
pub fn diff_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\r', '\n']).filter(|line| !line.is_empty())
}

/// Count an `edit_file` result the way the TUI does (`atomcode-tui` `diff.rs`):
/// skip the `Edited …` preamble and the `---`/`+++` headers before the first
/// `@@`, then count `+`/`-` lines. `None` for any other text, or a diff with
/// no added or removed line.
pub fn edit_line_counts(output: &str) -> Option<EditLineCounts> {
    let mut lines = diff_lines(output);
    if !lines.next()?.starts_with("Edited ") {
        return None;
    }
    let mut counts = EditLineCounts {
        additions: 0,
        deletions: 0,
        partial: false,
    };
    let mut in_hunk = false;
    // The runtime's spill keeps head and tail around one marker line. When it
    // says the tail starts mid-line, the first piece after it is the end of a
    // line whose sign was cut away.
    let mut mid_line = false;
    for line in lines {
        if let Some(cut) = super::output_artifact::spill_tail_starts_mid_line(line) {
            counts.partial = true;
            mid_line = cut;
        } else if mid_line {
            mid_line = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if !in_hunk {
            continue;
        } else if line.starts_with("… (") && line.ends_with(" more diff lines)") {
            counts.partial = true;
            break;
        } else if line.starts_with('+') {
            counts.additions += 1;
        } else if line.starts_with('-') {
            counts.deletions += 1;
        }
    }
    (counts.additions + counts.deletions > 0).then_some(counts)
}

/// A compact GIT UNIFIED DIFF (`@@` hunks, 3 lines of context) between the OLD
/// and NEW whole-file contents, capped so a large edit can't flood the model
/// context / transcript. The TUI re-parses this into a line-numbered, color-
/// coded diff block; the model reads it as a normal unified diff.
fn build_compact_diff(old_file: &str, new_file: &str) -> String {
    let full = unified_diff(old_file, new_file, None);
    let full = full.trim_end();
    // Split as `similar` did, so a file of lone-`\r` lines is capped by its
    // lines, not as one, and [`edit_line_counts`] reads the same lines back.
    let lines: Vec<&str> = diff_lines(full).collect();
    if lines.len() <= MAX_DIFF_LINES {
        return full.to_string();
    }
    let mut out = lines[..MAX_DIFF_LINES].join("\n");
    out.push_str(&format!(
        "\n… ({} more diff lines)",
        lines.len() - MAX_DIFF_LINES
    ));
    out
}

/// Build a unified diff, optionally with absolute or git-style path labels.
pub fn unified_diff(old_file: &str, new_file: &str, paths: Option<(&str, &str)>) -> String {
    let mut config = similar::TextDiff::configure();
    config.timeout(std::time::Duration::from_millis(200));
    let diff = config.diff_lines(old_file, new_file);
    let mut unified = diff.unified_diff();
    unified.context_radius(3);
    if let Some((before, after)) = paths {
        unified.header(before, after);
    }
    unified.to_string()
}

/// Whether every line of `content` ends with CRLF, so that a line added to it must too.
pub(super) fn crlf_only(content: &str) -> bool {
    let crlf = content.matches("\r\n").count();
    crlf > 0 && content.matches('\n').count() == crlf
}

/// How often `old` stands in `content` as it is. Where every line ends with CRLF, one that
/// ends lines with a bare `\n` does not: starting with it, `old` would be found from the
/// middle of a line end on, and the `\r` before it stay behind.
pub(super) fn literal_matches(content: &str, old: &str) -> usize {
    if old.replace("\r\n", "").contains('\n') && crlf_only(content) {
        return 0;
    }
    content.matches(old).count()
}

/// Number of leading whitespace **characters** in `s`. Counts Unicode
/// whitespace consistently with `chars().take(n)` — both operate on
/// characters, not bytes. This is the correct unit for indent arithmetic:
/// `" ".repeat(n)` and `chars().take(n)` both count characters.
fn leading_ws_chars(s: &str) -> usize {
    s.chars().take_while(|c| c.is_whitespace()).count()
}

/// The whitespace a line begins with.
fn indent_of(line: &str) -> &str {
    line.split_at(line.len() - line.trim_start().len()).0
}

/// Write `new_lines` with the FILE's indentation. `old_lines` is the block as the model
/// gave it and `file_lines` the lines it matched, one for one: together they say what the
/// file has where the model wrote a given indentation, for every depth in the block. A
/// depth that is not in it is measured from the nearest one that is, in the file's own
/// characters where the two differ (four spaces for each tab). Shared by all tolerant
/// tiers ([`try_normalized_replace`] and [`try_block_anchor_replace`]).
///
/// The first line alone used to be the measure, and its tabs were counted against the
/// model's spaces: a line two levels in the file and one level out in the model's text
/// lost all of its indentation, whether the edit was about it or not.
fn reanchored_replacement(
    new_lines: &[&str],
    old_lines: &[&str],
    file_lines: &[&str],
) -> Vec<String> {
    struct Depth<'a> {
        at: usize,
        text: &'a str,
        /// Characters of indentation in the model's text.
        width: usize,
        /// The indentation in the file.
        indent: &'a str,
    }
    let depths: Vec<Depth> = old_lines
        .iter()
        .zip(file_lines)
        .enumerate()
        .filter(|(_, (old, file))| !old.trim().is_empty() && !file.trim().is_empty())
        .map(|(at, (old, file))| Depth {
            at,
            text: old.trim(),
            width: leading_ws_chars(old),
            indent: indent_of(file),
        })
        .collect();
    let Some(first) = depths.first() else {
        return new_lines.iter().map(|line| line.to_string()).collect();
    };
    // `from` of the model's characters stand for `to` times `with` in the file.
    let only = |indent: &str| {
        let first = indent.chars().next()?;
        indent.chars().all(|c| c == first).then_some(first)
    };
    let scale = depths.iter().find_map(|depth| {
        let (model, with) = (only(indent_of(old_lines[depth.at]))?, only(depth.indent)?);
        (model != with).then(|| (depth.width, depth.indent.chars().count(), with))
    });
    // A new text that starts at a depth the old one does not have was written with another
    // margin: its first line belongs where the old one's was.
    let base = new_lines
        .iter()
        .find(|line| !line.trim().is_empty())
        .map_or(first.width, |line| leading_ws_chars(line));
    let margin = if depths.iter().any(|depth| depth.width == base) {
        0
    } else {
        first.width as isize - base as isize
    };
    let indent_for = |at: usize, line: &str| -> String {
        let own = leading_ws_chars(line);
        let width = own.saturating_add_signed(margin);
        let near = |depth: &&Depth| (depth.text != line.trim(), depth.at.abs_diff(at));
        if let Some(same) = depths.iter().filter(|d| d.width == width).min_by_key(near) {
            return same.indent.to_string();
        }
        let shallower = depths.iter().filter(|d| d.width < width);
        if let Some(outer) = shallower.max_by_key(|d| d.width) {
            let more = width - outer.width;
            let added = match scale {
                Some((from, to, with)) if more * to % from == 0 => {
                    String::from(with).repeat(more * to / from)
                }
                // As the model wrote it.
                _ if own >= more => line.chars().take(own).skip(own - more).collect(),
                _ => " ".repeat(more),
            };
            return format!("{}{added}", outer.indent);
        }
        let inner = depths.iter().min_by_key(|d| d.width).unwrap_or(first);
        let less = inner.width - width;
        let less = scale.map_or(less, |(from, to, _)| (less * to).div_ceil(from));
        let kept = inner.indent.chars().count().saturating_sub(less);
        inner.indent.chars().take(kept).collect()
    };
    new_lines
        .iter()
        .enumerate()
        .map(|(at, line)| match line.trim() {
            "" => String::new(),
            text => format!("{}{text}", indent_for(at, line)),
        })
        .collect()
}

/// Whitespace-normalized fuzzy replace (faithful port of the v1 editor's
/// `try_fuzzy_replace`). Matches `old_string` against `content` line-by-line with each
/// line `.trim()`-ed, so a model that reproduced indentation with the wrong whitespace
/// (spaces vs the file's tabs, or a slightly-off indent) still matches. The replacement
/// is re-anchored to the file's REAL indentation (see [`reanchored_replacement`]).
///
/// Returns `None` (caller falls back to the normal "not found" error) when: the old
/// string is empty, its trimmed content totals < 10 chars (too short to match safely),
/// no window matches, or `!replace_all` but more than one window matches (ambiguous).
fn try_fuzzy_replace(
    content: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> Option<(String, usize)> {
    try_normalized_replace(content, old_string, new_string, replace_all, |l| {
        l.trim().to_string()
    })
}

/// Trim a line AND delete every interior space/tab, so a line matches regardless of how
/// much interior whitespace it has OR whether it has any at all: `["json","stream"]`,
/// `["json", "stream"]`, and `["json",  "stream"]` all normalize to the same string.
///
/// Deliberately MORE lenient than opencode's/oh-my-pi's `[ \t]+` → single-space COLLAPSE:
/// collapse equalizes the AMOUNT of whitespace but still distinguishes present-vs-absent
/// (`,"` ≠ `, "`), which is the exact drift a weak model makes on a dense config line — so
/// collapse wouldn't rescue it. Full deletion does, and stays safe via the caller-tier
/// guards (≥ 10 chars in the whitespace-STRIPPED fragment, UNIQUE unless replace_all,
/// window == old's line count so the matched span can't balloon).
fn strip_interior_ws(line: &str) -> String {
    line.trim()
        .chars()
        .filter(|c| *c != ' ' && *c != '\t')
        .collect()
}

/// Whitespace-INSENSITIVE fuzzy replace: the tier below [`try_fuzzy_replace`]'s
/// edge-trim, for the interior-spacing drift a weak model makes on a single dense line
/// (a comma/bracket with the wrong — or no — spaces) that edge-trim can't absorb and
/// block-anchor can't reach (it needs ≥ 3 lines). Works for a SINGLE line. See
/// [`strip_interior_ws`] for why deletion (not collapse) is used.
fn try_whitespace_insensitive_replace(
    content: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> Option<(String, usize)> {
    try_normalized_replace(
        content,
        old_string,
        new_string,
        replace_all,
        strip_interior_ws,
    )
}

/// Shared window-match engine for the whitespace-tolerant tiers: normalize `old_string`
/// and each content window line-by-line via `normalize`, match where the normalized
/// windows are equal, and re-anchor the replacement to the file's REAL indent. Guards:
/// normalized content < 10 chars → `None` (too short to match safely); no window → `None`;
/// more than one window but `!replace_all` → `None` (ambiguous; the caller's "not found"
/// path is safer than guessing).
fn try_normalized_replace(
    content: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
    normalize: impl Fn(&str) -> String,
) -> Option<(String, usize)> {
    let old_normalized: Vec<String> = old_string.lines().map(&normalize).collect();
    if old_normalized.is_empty() || old_normalized.iter().all(|l| l.is_empty()) {
        return None;
    }

    let content_lines: Vec<&str> = content.lines().collect();
    let mut matches: Vec<std::ops::Range<usize>> = Vec::new();

    // Only attempt a fuzzy match if old_string has substantial content (guards against
    // a short fragment matching the wrong place after normalizing).
    let total_non_ws: usize = old_normalized.iter().map(|l| l.len()).sum();
    if total_non_ws < 10 {
        return None;
    }

    // Slide a window over content lines (normalized), skipping past each match.
    let normalized: Vec<String> = content_lines.iter().map(|l| normalize(l)).collect();
    let mut i = 0;
    while i + old_normalized.len() <= normalized.len() {
        let window = i..i + old_normalized.len();
        if normalized[window.clone()] == old_normalized[..] {
            matches.push(window);
            i += old_normalized.len();
        } else {
            i += 1;
        }
    }

    if matches.is_empty() {
        return None;
    }
    // For a unique edit, require exactly one match; else the caller's "not found" path
    // is safer than guessing which occurrence the model meant.
    if !replace_all && matches.len() > 1 {
        return None;
    }

    // Re-anchor the replacement to each match's REAL indentation (see `reanchored_replacement`).
    let old_lines: Vec<&str> = old_string.lines().collect();
    let new_lines: Vec<&str> = new_string.lines().collect();
    let edits: Vec<_> = matches
        .into_iter()
        .map(|block| {
            let replacement =
                reanchored_replacement(&new_lines, &old_lines, &content_lines[block.clone()]);
            (block, replacement)
        })
        .collect();
    let count = edits.len();
    Some((replace_lines(content, edits), count))
}

/// `content` with blocks of its lines replaced, in order, and everything else byte for byte
/// as it was: a file may mix `\r\n` and `\n`, and an edit must not change the endings of
/// lines it does not touch. A new line ends as the one it takes the place of did, and lines
/// beyond those as the last of them.
fn replace_lines(content: &str, edits: Vec<(std::ops::Range<usize>, Vec<String>)>) -> String {
    fn ending(line: &str) -> &'static str {
        if line.ends_with("\r\n") {
            "\r\n"
        } else if line.ends_with('\n') {
            "\n"
        } else {
            ""
        }
    }
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    // For what now follows a line that ended the file without one.
    let usual = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = String::with_capacity(content.len());
    let mut at = 0;
    for (block, replacement) in edits {
        out.extend(lines[at..block.start].iter().copied());
        at = block.end;
        let replaced = &lines[block];
        let last = replaced.last().map_or("", |line| ending(line));
        for (i, line) in replacement.iter().enumerate() {
            out.push_str(line);
            out.push_str(if i + 1 == replacement.len() {
                last
            } else {
                match replaced.get(i).map_or(last, |line| ending(line)) {
                    "" => usual,
                    own => own,
                }
            });
        }
        if replacement.is_empty() && last.is_empty() {
            // The end of the file is gone, and what comes before it had no newline to give.
            let kept = out.strip_suffix('\n').map_or(out.len(), |rest| {
                rest.strip_suffix('\r').unwrap_or(rest).len()
            });
            out.truncate(kept);
        }
    }
    out.extend(lines[at..].iter().copied());
    out
}

/// BLOCK-ANCHOR fuzzy replace — the tier below [`try_fuzzy_replace`]. When the model
/// reproduced a multi-line block but got an INTERIOR line slightly wrong (a typo, a
/// reordered token, a comment tweak), the whitespace-normalized tier — which requires
/// EVERY trimmed line to match — fails, and a weak model then resorts to a shell script.
/// This tier anchors on the FIRST and LAST trimmed lines and tolerates interior drift,
/// replacing the whole window (re-anchored to the file's real indent via
/// [`reanchored_replacement`]).
///
/// Conservative guards so it can't clobber the wrong block: needs ≥ 3 lines; both
/// anchors non-empty and ≥ 3 trimmed chars (so a bare `{`/`}` can't anchor); the window
/// length equals the old block's; ALL BUT AT MOST ONE line still matches trimmed (so a
/// window that merely shares its first/last line with an unrelated region is rejected —
/// a plain "≥ half" rule would degenerate to "anchors only" for n ≤ 4); and the anchored
/// window must be UNIQUE (no `replace_all` at this tier — guessing which of several to
/// rewrite is unsafe). Returns `None` on any miss so the caller falls back to not-found.
fn try_block_anchor_replace(
    content: &str,
    old_string: &str,
    new_string: &str,
) -> Option<(String, usize)> {
    let old_lines: Vec<&str> = old_string.lines().collect();
    let n = old_lines.len();
    if n < 3 {
        return None; // need first + last anchors AND ≥ 1 interior line
    }
    let first = old_lines[0].trim();
    let last = old_lines[n - 1].trim();
    if first.chars().count() < 3 || last.chars().count() < 3 {
        return None; // anchors too short to identify a block safely
    }

    let content_lines: Vec<&str> = content.lines().collect();
    let mut matches: Vec<usize> = Vec::new();
    let mut i = 0;
    while i + n <= content_lines.len() {
        if content_lines[i].trim() == first && content_lines[i + n - 1].trim() == last {
            // Require ALL BUT AT MOST ONE line to still match (trimmed) at its position.
            // This matches the intent — the model got a SINGLE interior line slightly wrong —
            // and (unlike a "≥ half" rule, which for n≤4 degenerates to "anchors only" and
            // would ignore the interior) rejects a window that merely shares its first/last
            // line with an unrelated region.
            let matched = (0..n)
                .filter(|&k| content_lines[i + k].trim() == old_lines[k].trim())
                .count();
            if matched + 1 >= n {
                matches.push(i);
            }
        }
        i += 1;
    }
    if matches.len() != 1 {
        return None; // no match, or ambiguous → let the caller error out
    }

    let start = matches[0];
    let new_lines: Vec<&str> = new_string.lines().collect();
    let mut replacement =
        reanchored_replacement(&new_lines, &old_lines, &content_lines[start..start + n]);
    // The line that differs may be one the edit is not about: the file moved on (the
    // person changed it) and the model repeats the old text on both sides. Writing
    // that back would undo the change without a word, so the file's line stays.
    let drifted = (0..n).find(|&k| content_lines[start + k].trim() != old_lines[k].trim());
    if let Some(k) = drifted {
        let same = |line: &&&str| line.trim() == old_lines[k].trim();
        let kept = new_lines.iter().filter(same).count();
        if kept > 0 {
            // Which of several the file's line belongs to would be a guess.
            if kept > 1 || old_lines.iter().filter(same).count() > 1 {
                return None;
            }
            let at = new_lines.iter().position(|line| same(&line))?;
            let own = content_lines[start + k];
            let depth = |lines: &[&str], line: usize| {
                leading_ws_chars(lines[line]) as isize - leading_ws_chars(lines[0]) as isize
            };
            replacement[at] = if depth(&new_lines, at) == depth(&old_lines, k) {
                own.to_string()
            } else {
                let indent = leading_ws_chars(&replacement[at]);
                let indent: String = replacement[at].chars().take(indent).collect();
                format!("{indent}{}", own.trim())
            };
        }
    }
    let edits = vec![(start..start + n, replacement)];
    Some((replace_lines(content, edits), 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::tool::ToolContext;
    use tokio_util::sync::CancellationToken;

    fn ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            working_dir: dir.to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    #[tokio::test]
    async fn file_diffs_never_carry_a_sensitive_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join(".env"), "TOKEN=old\n").unwrap();
        std::fs::write(root.join("notes.txt"), "old\n").unwrap();
        let edits = Arc::new(Mutex::new(Vec::new()));
        let captured = edits.clone();
        let mut context = ctx(&root);
        context.progress = context.progress.with_file_edits(Arc::new(move |edit| {
            captured.lock().unwrap().push(edit);
        }));
        let edit = |file: &str| {
            json!({"file_path": file, "old_string": "old", "new_string": "new"}).to_string()
        };

        // Without the host's policy the tool reports nothing at all.
        let r = EditFileTool::default()
            .execute(&edit("notes.txt"), &context)
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(edits.lock().unwrap().is_empty());

        let tool =
            EditFileTool::default().with_file_diffs(super::super::sensitive_path::test_guard());
        for file in [".env", "notes.txt"] {
            std::fs::write(root.join(file), "old\n").unwrap();
            let r = tool.execute(&edit(file), &context).await;
            assert!(!r.is_error, "{}", r.content);
            assert_eq!(std::fs::read_to_string(root.join(file)).unwrap(), "new\n");
        }
        let edits = edits.lock().unwrap();
        assert_eq!(edits.len(), 1, "{edits:?}");
        assert_eq!(edits[0].path, root.join("notes.txt"));
        assert_eq!(edits[0].before.as_deref(), Some("old\n"));
        assert_eq!(edits[0].after, "new\n");
    }

    #[test]
    fn line_counts_read_the_diff_an_edit_returns() {
        let old = "a\nb\nc\n";
        let new = "a\nB\nc\nd\n";
        let output = format!(
            "Edited x.rs (1 replacement)\n{}",
            build_compact_diff(old, new)
        );
        assert_eq!(
            edit_line_counts(&output),
            Some(EditLineCounts {
                additions: 2,
                deletions: 1,
                partial: false
            })
        );
        // The `---`/`+++` headers are not changed lines; a removed `-- x` line
        // that reads `--- x` inside a hunk is.
        let output = "Edited y.rs (1 replacement)\n--- a\n+++ b\n@@ -1,2 +1,1 @@\n--- x\n keep";
        assert_eq!(
            edit_line_counts(output).map(|c| (c.additions, c.deletions)),
            Some((0, 1))
        );
    }

    #[test]
    fn line_counts_mark_a_cut_diff_and_ignore_other_text() {
        let old: String = (0..100).map(|i| format!("{i}\n")).collect();
        let new: String = (0..100).map(|i| format!("x{i}\n")).collect();
        let output = format!(
            "Edited z.rs (1 replacement)\n{}",
            build_compact_diff(&old, &new)
        );
        let counts = edit_line_counts(&output).unwrap();
        assert!(counts.partial);
        assert!(counts.additions + counts.deletions < 200, "{counts:?}");

        // Only an edit result counts: a bash `git diff` printing hunks does not.
        assert_eq!(edit_line_counts("@@ -1 +1 @@\n-a\n+b"), None);
        assert_eq!(
            edit_line_counts("Edited x.rs (1 replacement)\n@@ -1 +1 @@\n a"),
            None
        );
        assert_eq!(edit_line_counts(""), None);
    }

    /// A diff of long lines can pass 50 KiB inside its 60-line cap; the
    /// runtime then keeps head and tail around a marker, and the tail starts
    /// mid-line. What was cut is not counted, and the counts say so.
    #[tokio::test]
    async fn line_counts_of_a_spilled_result_are_partial() {
        let long = "x".repeat(8 * 1024);
        let old: String = (0..8).map(|i| format!("{i}{long}\n")).collect();
        let new: String = (0..8).map(|i| format!("{i}{long}y\n")).collect();
        let mut result = atomcode_kernel::tool::ToolResult {
            call_id: "c".into(),
            content: format!(
                "Edited big.rs (1 replacement)\n{}",
                build_compact_diff(&old, &new)
            ),
            is_error: false,
            images: Vec::new(),
        };
        let whole = edit_line_counts(&result.content).unwrap();
        assert_eq!(
            (whole.additions, whole.deletions, whole.partial),
            (8, 8, false)
        );

        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::tools::output_artifact::ArtifactStore::new(
            dir.path().to_path_buf(),
        ));
        crate::tools::output_artifact::ArtifactMiddleware::new(store)
            .spill(&mut result, false)
            .await;
        assert!(result
            .content
            .contains(crate::tools::output_artifact::ARTIFACT_TRUNCATION_MARKER_PREFIX));
        let cut = edit_line_counts(&result.content).unwrap();
        assert!(cut.partial, "{cut:?}");
        assert!(cut.additions <= 8 && cut.deletions <= 8, "{cut:?}");
        assert!(cut.additions + cut.deletions < 16, "{cut:?}");
    }

    /// A spill whose tail opens on a whole line keeps that line in the count;
    /// one cut mid-line drops only the cut piece.
    #[test]
    fn line_counts_keep_a_whole_first_tail_line() {
        let marker = |where_| {
            format!(
                "{} — 9 bytes total. {where_}]",
                super::super::output_artifact::ARTIFACT_TRUNCATION_MARKER_PREFIX
            )
        };
        let at_line = marker(super::super::output_artifact::TAIL_STARTS_AT_LINE);
        let output =
            format!("Edited a.rs (1 replacement)\n@@ -1,3 +1,3 @@\n-a\n\n\n{at_line}\n\n+b\n+c");
        let counts = edit_line_counts(&output).unwrap();
        assert_eq!(
            (counts.additions, counts.deletions, counts.partial),
            (2, 1, true)
        );

        let mid = marker(super::super::output_artifact::TAIL_STARTS_MID_LINE);
        let output =
            format!("Edited a.rs (1 replacement)\n@@ -1,3 +1,3 @@\n-a\n\n\n{mid}\n\n+of b\n+c");
        let counts = edit_line_counts(&output).unwrap();
        assert_eq!(
            (counts.additions, counts.deletions, counts.partial),
            (1, 1, true)
        );
    }

    /// A file whose lines end in a lone `\r`: the diff splits there, so the
    /// count must too.
    #[test]
    fn line_counts_split_where_the_diff_does() {
        let output = format!(
            "Edited mac.txt (1 replacement)\n{}",
            build_compact_diff("a\rb\rc\r", "x\ry\rz\r")
        );
        let counts = edit_line_counts(&output).unwrap();
        assert_eq!((counts.additions, counts.deletions), (3, 3), "{output:?}");
    }

    #[tokio::test]
    async fn conditional_commit_rejects_stale_source_bytes() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("stale.txt");
        std::fs::write(&path, "original\n").unwrap();
        let expected = std::fs::read(&path).unwrap();
        std::fs::write(&path, "changed elsewhere\n").unwrap();

        let world = crate::world::LocalFs::unfenced();
        let error = write_encoded_if_unchanged(
            &world,
            &path,
            &expected,
            "our replacement\n",
            crate::tools::encoding::FileEncoding::Utf8,
        )
        .await
        .unwrap_err();

        assert!(error.contains("changed after it was read"), "{error}");
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "changed elsewhere\n"
        );
    }

    #[tokio::test]
    async fn missing_old_string_reports_closest_current_line() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("sample.py"),
            "def test_rate_limit():\n    assert response.status == 429\n",
        )
        .unwrap();

        let result = EditFileTool::default()
            .execute(
                r#"{"file_path":"sample.py","old_string":"def test_rate_limit_old():\n    assert response.status == 429","new_string":"replacement"}"#,
                &ctx(d.path()),
            )
            .await;

        assert!(result.is_error);
        assert!(result
            .content
            .contains("closest current line starts at line 1"));
        assert!(result.content.contains("def test_rate_limit()"));
        // Real logs: 7 of 45 not-found errors were a retry with the SAME old_string. The
        // error must say plainly that this retry cannot succeed. (Case-insensitive: the
        // verbatim-window branch words it "do NOT retry", the short hint "Do NOT retry".)
        assert!(
            result.content.to_ascii_lowercase().contains("not retry"),
            "must forbid the identical retry: {}",
            result.content
        );
    }

    /// The whole point of the excerpt: the model can build the next `old_string` from the
    /// error alone. It must therefore carry the surrounding lines EXACTLY — indentation
    /// included — and the failed edit must still have changed nothing.
    #[tokio::test]
    async fn missing_old_string_hands_back_the_current_block_verbatim() {
        let d = tempfile::tempdir().unwrap();
        let mut file = String::new();
        for i in 1..=60 {
            file.push_str(&format!("line {i} filler\n"));
        }
        // A distinctive, INDENTED block the model will misremember.
        file.push_str("  Promise.all([\n    api('/a'),\n    api('/b')\n  ]).then(go);\n");
        for i in 61..=120 {
            file.push_str(&format!("line {i} filler\n"));
        }
        std::fs::write(d.path().join("app.js"), &file).unwrap();

        let result = EditFileTool::default()
            .execute(
                r#"{"file_path":"app.js","old_string":"  Promise.all([\n    api('/a'),\n    api('/b'),\n    api('/c')\n  ]).then(go);","new_string":"x"}"#,
                &ctx(d.path()),
            )
            .await;

        assert!(result.is_error, "{}", result.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("app.js")).unwrap(),
            file,
            "a failed match must leave the file untouched"
        );
        assert!(
            result.content.contains("--- current lines "),
            "the error must carry the current block: {}",
            result.content
        );
        // Verbatim, indentation and all — a trimmed copy would not match on the retry.
        assert!(
            result
                .content
                .contains("  Promise.all([\n    api('/a'),\n    api('/b')\n  ]).then(go);"),
            "the block must be exact: {}",
            result.content
        );
        assert!(
            !result.content.contains("Re-read the surrounding block"),
            "do not ask for a re-read while handing back the block: {}",
            result.content
        );
        // Handing back the block is only useful if the model builds the NEXT old_string
        // from it — forbid re-sending the fragment that just failed.
        assert!(
            result.content.contains("do NOT retry"),
            "must forbid the identical retry: {}",
            result.content
        );
    }

    /// Both `REREAD_HINT` early returns (first non-empty line shorter than 4 chars; no
    /// file line sharing a ≥4-char prefix with the wanted line) carry the short hint —
    /// and the short hint must forbid re-sending the failed fragment. Pure ⇒ no file IO.
    #[test]
    fn short_hint_branches_carry_the_reread_and_no_retry_guidance() {
        // Branch 1: wanted first non-empty line < 4 chars.
        let too_short = closest_match_hint("def test_rate_limit():\n    pass\n", "ab\n");
        assert_eq!(too_short, REREAD_HINT);
        assert!(too_short.contains("Re-read the file"), "{too_short}");
        assert!(
            too_short.contains("Do NOT retry"),
            "short hint must forbid the identical retry: {too_short}"
        );
        // Branch 2: no file line shares a ≥4-char prefix with the wanted line.
        let no_overlap = closest_match_hint("def alpha():\n    pass\n", "zzzqqqq never present\n");
        assert_eq!(no_overlap, REREAD_HINT);
        assert!(
            no_overlap.contains("Do NOT retry"),
            "short hint must forbid the identical retry: {no_overlap}"
        );
        // The no-window fallback (closest line found, excerpt unquotable) also forbids it.
        let no_window =
            closest_match_hint(&"x".repeat(MAX_EXCERPT_CHARS * 2), "x".repeat(10).as_str());
        assert!(
            no_window.contains("do NOT reuse"),
            "no-window fallback must forbid reuse: {no_window}"
        );
    }

    /// A file whose closest line alone busts the excerpt budget (minified bundle, one-line
    /// JSON) gets no excerpt — a truncated line cannot be copied exactly, so the short
    /// hint is the honest answer.
    #[tokio::test]
    async fn oversized_line_falls_back_to_the_short_hint() {
        let d = tempfile::tempdir().unwrap();
        let huge = format!("function bundle(){}", "x".repeat(MAX_EXCERPT_CHARS * 2));
        std::fs::write(d.path().join("bundle.js"), format!("{huge}\n")).unwrap();

        let result = EditFileTool::default()
            .execute(
                r#"{"file_path":"bundle.js","old_string":"function bundleXYZ(){nope}","new_string":"x"}"#,
                &ctx(d.path()),
            )
            .await;

        assert!(result.is_error);
        assert!(
            !result.content.contains("--- current lines "),
            "an unquotable line must not be excerpted: {}",
            result.content
        );
        assert!(result.content.contains("Re-read"), "{}", result.content);
        assert!(
            result.content.contains("do NOT reuse"),
            "the short hint must also forbid the identical retry: {}",
            result.content
        );
    }

    /// The excerpt is bounded: a long block near the match cannot flood the model's
    /// context, and the window shrinks by whole lines rather than cutting one in half.
    #[test]
    fn excerpt_window_shrinks_by_whole_lines_within_budget() {
        let long: String = "y".repeat(300);
        let lines: Vec<&str> = (0..80).map(|_| long.as_str()).collect();
        let (first, last, text) = current_text_window(&lines, 40, 30).unwrap();
        assert!(
            text.chars().count() + 1 <= MAX_EXCERPT_CHARS,
            "{}",
            text.len()
        );
        assert!(
            first <= 41 && last >= 41,
            "the centre line must survive: {first}-{last}"
        );
        assert!(
            text.lines().all(|l| l.chars().count() == 300),
            "no line may be truncated"
        );
    }

    #[tokio::test]
    async fn gbk_file_edits_in_place_and_stays_gbk() {
        // A GBK/GB18030-encoded file (common on Chinese Windows) must be editable
        // directly — matched in UTF-8 space, then written back in its ORIGINAL encoding,
        // never silently converted to UTF-8.
        let d = tempfile::tempdir().unwrap();
        let (gbk, _, had_err) = encoding_rs::GB18030.encode("第一行\n第二行\n第三行\n");
        assert!(!had_err);
        std::fs::write(d.path().join("notes.txt"), &gbk[..]).unwrap();

        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"notes.txt","old_string":"第二行","new_string":"改过的第二行"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);

        let on_disk = std::fs::read(d.path().join("notes.txt")).unwrap();
        // Still GBK: the Chinese bytes are not valid UTF-8, and decode as GB18030.
        assert!(
            std::str::from_utf8(&on_disk).is_err(),
            "file must stay GBK, not be converted to UTF-8"
        );
        let (decoded, _, had_err) = encoding_rs::GB18030.decode(&on_disk);
        assert!(!had_err);
        assert_eq!(decoded, "第一行\n改过的第二行\n第三行\n");
    }

    #[tokio::test]
    async fn ambiguous_non_utf8_file_is_refused_and_left_untouched() {
        // A non-UTF-8 file that does not losslessly round-trip as GB18030 (here a stray
        // 0x80 byte) must be refused rather than corrupted — the file stays byte-identical.
        let d = tempfile::tempdir().unwrap();
        let mut bytes = b"plain text\n".to_vec();
        bytes.push(0x80);
        bytes.extend_from_slice(b"\n");
        std::fs::write(d.path().join("weird.txt"), &bytes).unwrap();

        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"weird.txt","old_string":"plain","new_string":"changed"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(r.content.contains("UTF-8"), "{}", r.content);
        assert_eq!(
            std::fs::read(d.path().join("weird.txt")).unwrap(),
            bytes,
            "refused edit must leave the file byte-identical"
        );
    }

    #[tokio::test]
    async fn unique_replace_succeeds() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "fn main() {\n    let x = 1;\n}\n").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.rs","old_string":"let x = 1;","new_string":"let x = 2;"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("-    let x = 1;"), "{}", r.content);
        assert!(r.content.contains("+    let x = 2;"), "{}", r.content);
        let on_disk = std::fs::read_to_string(d.path().join("a.rs")).unwrap();
        assert!(on_disk.contains("let x = 2;"), "{on_disk}");
    }

    #[test]
    fn compact_diff_is_unified_with_line_numbers() {
        // Whole-file old vs new; a real diff must produce a `@@` hunk header whose
        // new-side start reflects the changed line's position in the file.
        let old = "fn main() {\n    let x = 1;\n}\n";
        let new = "fn main() {\n    let x = 2;\n}\n";
        let diff = build_compact_diff(old, new);
        assert!(
            diff.contains("@@"),
            "must be a unified diff with a hunk header: {diff}"
        );
        assert!(
            diff.contains("-    let x = 1;"),
            "removed line present: {diff}"
        );
        assert!(
            diff.contains("+    let x = 2;"),
            "added line present: {diff}"
        );
        // The change is on file line 2, which falls within lines 1-3 shown in the hunk header.
        assert!(
            diff.contains("@@ -1,3 +1,3 @@"),
            "hunk header shows lines 1-3: {diff}"
        );
    }

    #[test]
    fn compact_diff_caps_huge_diffs() {
        let old = String::new();
        let new: String = (0..200).map(|i| format!("line {i}\n")).collect();
        let diff = build_compact_diff(&old, &new);
        assert!(
            diff.lines().count() <= 61,
            "capped: {} lines",
            diff.lines().count()
        );
        assert!(
            diff.contains("more diff lines"),
            "shows a truncation note: {diff}"
        );
    }

    #[tokio::test]
    async fn ambiguous_match_refuses() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "dup\ndup\n").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","old_string":"dup","new_string":"x"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(r.content.contains("appears 2 times"), "{}", r.content);
        // file unchanged
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "dup\ndup\n"
        );
    }

    #[tokio::test]
    async fn replace_all_handles_duplicates() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "dup\ndup\ndup\n").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","old_string":"dup","new_string":"x","replace_all":true}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("3 replacements"), "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "x\nx\nx\n"
        );
    }

    #[tokio::test]
    async fn missing_string_errors_and_keeps_file() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "hello\n").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","old_string":"absent","new_string":"x"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(r.content.contains("not found"), "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "hello\n"
        );
    }

    #[tokio::test]
    async fn edit_is_risky() {
        assert_eq!(EditFileTool::default().risk("{}"), RiskLevel::Risky);
    }

    // A CRLF (Windows) file edited with a multi-line `old_string` whose line break is
    // `\n` — which is exactly what read_file shows the model, because read_file does
    // `text.lines()` and strips the `\r`. The edit must still succeed, and the file must
    // stay CRLF (no mixed line endings introduced).
    #[tokio::test]
    async fn crlf_file_matches_lf_oldstring_and_preserves_crlf() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("router.js"),
            "  path: '/help',\r\n  next: 1,\r\n",
        )
        .unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"router.js","old_string":"  path: '/help',\n  next: 1,","new_string":"  path: '/proxyCase',\n  next: 1,"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            !r.is_error,
            "CRLF file must match an LF old_string: {}",
            r.content
        );
        let on_disk = std::fs::read_to_string(d.path().join("router.js")).unwrap();
        assert_eq!(
            on_disk, "  path: '/proxyCase',\r\n  next: 1,\r\n",
            "must stay CRLF: {on_disk:?}"
        );
    }

    // A literal match must write new_string VERBATIM — never coerce its line endings.
    // Here a mostly-LF file has one stray CRLF line; editing an LF region must NOT force
    // the replacement to CRLF (that would inject mixed endings, the opposite of intent).
    #[tokio::test]
    async fn literal_match_writes_new_verbatim_no_crlf_injection() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("m.txt"), "head\r\nalpha\nbeta\n").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"m.txt","old_string":"alpha\nbeta","new_string":"alpha\nBETA"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        // The edited LF region stays LF; the unrelated CRLF line is untouched.
        assert_eq!(
            std::fs::read_to_string(d.path().join("m.txt")).unwrap(),
            "head\r\nalpha\nBETA\n"
        );
    }

    // old_string and new_string that differ ONLY by line-ending form collapse to the
    // same bytes after normalization → a no-op; it must be refused, not reported as a
    // successful edit.
    #[tokio::test]
    async fn eol_only_difference_is_rejected_as_noop() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("c.txt"), "a\r\nb\r\n").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"c.txt","old_string":"a\nb","new_string":"a\r\nb"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(r.is_error, "a no-op edit must be refused: {}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("c.txt")).unwrap(),
            "a\r\nb\r\n",
            "unchanged"
        );
    }

    #[tokio::test]
    async fn empty_old_string_is_rejected() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "abc").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","old_string":"","new_string":"X","replace_all":true}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            r.is_error,
            "empty old_string must be refused (would insert everywhere): {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "abc",
            "unchanged"
        );
    }

    #[tokio::test]
    async fn lf_file_is_unaffected_by_eol_tolerance() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "let x = 1;\nlet y = 2;\n").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.rs","old_string":"let x = 1;\nlet y = 2;","new_string":"let x = 9;\nlet y = 2;"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.rs")).unwrap(),
            "let x = 9;\nlet y = 2;\n"
        );
    }

    // The reported "改不动只能写脚本" case: the file is TAB-indented but the model
    // reproduced the body with SPACE indentation (read_file faithfully passes the tabs;
    // the model dropped them). Exact + EOL match both fail. The whitespace-normalized
    // fuzzy fallback must match line-by-line ignoring leading whitespace, and write back
    // using the file's REAL indentation (tabs preserved).
    #[tokio::test]
    async fn fuzzy_matches_tab_vs_space_indentation_and_preserves_tabs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("f.rs"),
            "fn f() {\n\tlet x = 1;\n\tlet y = 2;\n}\n",
        )
        .unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"f.rs","old_string":"    let x = 1;\n    let y = 2;","new_string":"    let x = 9;\n    let y = 2;"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            !r.is_error,
            "fuzzy whitespace match must succeed: {}",
            r.content
        );
        assert!(
            r.content.contains("fuzzy"),
            "should report a fuzzy match: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("f.rs")).unwrap(),
            "fn f() {\n\tlet x = 9;\n\tlet y = 2;\n}\n",
            "the file's tab indentation must be preserved"
        );
    }

    // A fuzzy edit on a CRLF file must NOT rewrite the whole file to LF: `lines()`
    // strips every `\r`, so without restoring the file's EOL the entire file (incl.
    // untouched lines) would be silently downgraded to LF — a whole-file corruption.
    #[tokio::test]
    async fn fuzzy_match_preserves_crlf_line_endings() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("f.rs"),
            "fn f() {\r\n\tlet x = 1;\r\n\tlet y = 2;\r\n}\r\n",
        )
        .unwrap();
        // Model copied LF text (read_file strips \r) with SPACE indentation.
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"f.rs","old_string":"    let x = 1;\n    let y = 2;","new_string":"    let x = 9;\n    let y = 2;"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("f.rs")).unwrap(),
            "fn f() {\r\n\tlet x = 9;\r\n\tlet y = 2;\r\n}\r\n",
            "CRLF must be preserved across the WHOLE file, not just the edited region"
        );
    }

    // Safety guard: a tiny fragment must NOT fuzzy-match (too ambiguous to be safe).
    /// Only the lines of the edit change, whichever tolerant match found them.
    #[tokio::test]
    async fn a_file_of_mixed_line_endings_keeps_those_of_other_lines() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("mixed.c");
        let file = "int first = 1;\r\nint second = 2;\nint third = 3;\r\nint fourth = 4;\nend";
        for (old, new, want) in [
            (
                "int first = 1;\nint second = 2;\nint third = 3;",
                "int first = 9;\nint second = 9;\nint third = 9;\nint more = 9;",
                "int first = 9;\r\nint second = 9;\nint third = 9;\r\nint more = 9;\r\nint fourth = 4;\nend",
            ),
            // One line of the block is not what the file has.
            (
                "int first = 1;\nint 2nd = 2;\nint third = 3;",
                "int first = 9;",
                "int first = 9;\r\nint fourth = 4;\nend",
            ),
            (
                "int  third = 3;\nint  fourth = 4;\nend",
                "int third = 9;\nend\nmore",
                "int first = 1;\r\nint second = 2;\nint third = 9;\r\nend\nmore",
            ),
            (
                "int  fourth = 4;\nend",
                "",
                "int first = 1;\r\nint second = 2;\nint third = 3;",
            ),
        ] {
            std::fs::write(&path, file).unwrap();
            let args = json!({"file_path": "mixed.c", "old_string": old, "new_string": new});
            let r = EditFileTool::default()
                .execute(&args.to_string(), &ctx(d.path()))
                .await;
            assert!(!r.is_error, "{}", r.content);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), want, "{old:?}");
        }
    }

    #[tokio::test]
    async fn a_utf16_file_is_edited_in_place_and_stays_utf16() {
        use crate::tools::encoding::{encode, FileEncoding};
        let d = tempfile::tempdir().unwrap();
        // PowerShell's `>` gives it any name.
        let path = d.path().join("build.out");
        for encoding in [FileEncoding::Utf16Le, FileEncoding::Utf16Be] {
            std::fs::write(&path, encode("结果 😀\r\nold\r\n", encoding).unwrap()).unwrap();
            let args = r#"{"file_path":"build.out","old_string":"old","new_string":"新的"}"#;
            let r = EditFileTool::default().execute(args, &ctx(d.path())).await;
            assert!(!r.is_error, "{}", r.content);
            assert_eq!(
                std::fs::read(&path).unwrap(),
                encode("结果 😀\r\n新的\r\n", encoding).unwrap()
            );
        }
    }

    #[tokio::test]
    async fn fuzzy_does_not_fire_for_short_fragments() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "\tx\n").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","old_string":"  x","new_string":"  y"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            r.is_error,
            "a short fragment must not fuzzy-match: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "\tx\n",
            "unchanged"
        );
    }

    // WHITESPACE-INSENSITIVE tier: a weak model (longcat) reproduced a dense SINGLE line
    // but dropped the spaces after commas (`["json","stream"]` vs the file's `["json",
    // "stream"]`). Edge-trim fuzzy can't absorb interior spacing and block-anchor needs
    // ≥3 lines, so this used to hard-fail and the model looped / reached for `sed`.
    #[tokio::test]
    async fn whitespace_insensitive_matches_missing_comma_spaces_singleline() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("Cargo.toml"),
            "[dependencies]\nreqwest = { version = \"0.12\", features = [\"json\", \"stream\", \"gzip\"] }\nmysql = { version = \"25\" }\n",
        )
        .unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"Cargo.toml","old_string":"reqwest = { version = \"0.12\", features = [\"json\",\"stream\",\"gzip\"] }","new_string":"reqwest = { version = \"0.12\", default-features = false, features = [\"json\", \"stream\", \"gzip\"] }"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            !r.is_error,
            "whitespace-insensitive edit must succeed: {}",
            r.content
        );
        let after = std::fs::read_to_string(d.path().join("Cargo.toml")).unwrap();
        assert!(
            after.contains("default-features = false"),
            "edit not applied: {after}"
        );
        // Untouched neighbors preserved exactly.
        assert!(after.contains("mysql = { version = \"25\" }"), "{after}");
    }

    // MULTI-LINE whitespace-insensitive: a YAML block where the model got the interior
    // spacing wrong on more than one line (`run:  rm` vs the file's `run: rm`) — more drift
    // than block-anchor's ≤1-line tolerance, but every line matches once whitespace is
    // ignored. Re-anchors to the file's real (6-space) indent.
    #[tokio::test]
    async fn whitespace_insensitive_matches_multiline_block() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("android.yml"),
            "steps:\n      - name: Remove local Cargo config for CI\n        run: rm -f .cargo/config.toml\n        shell: bash\n      - name: Build\n",
        )
        .unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"android.yml","old_string":"- name: Remove local Cargo config for CI\n  run:  rm -f .cargo/config.toml\n  shell:  bash","new_string":"- name: Copy CI Cargo config\n  run: cp ci/config.toml .cargo/config.toml\n  shell: bash"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            !r.is_error,
            "multi-line whitespace-insensitive edit must succeed: {}",
            r.content
        );
        let after = std::fs::read_to_string(d.path().join("android.yml")).unwrap();
        assert!(
            after.contains("      - name: Copy CI Cargo config"),
            "indent not re-anchored: {after}"
        );
        assert!(after.contains("cp ci/config.toml"), "{after}");
        assert!(
            after.contains("      - name: Build"),
            "neighbor preserved: {after}"
        );
    }

    // The whitespace-insensitive tier must NOT fire on a short fragment (< 10 non-ws chars),
    // or stripping all whitespace could match the wrong dense line.
    #[tokio::test]
    async fn whitespace_insensitive_skips_short_fragment() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "a = [1, 2]\nb = 9\n").unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","old_string":"a=[1,2]","new_string":"a=[3]"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            r.is_error,
            "short whitespace-insensitive fragment must not match: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "a = [1, 2]\nb = 9\n",
            "unchanged"
        );
    }

    // The whitespace-insensitive tier must still REFUSE when the normalized fragment is
    // ambiguous (matches >1 place) — guessing which to rewrite is unsafe.
    #[tokio::test]
    async fn whitespace_insensitive_refuses_ambiguous() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("a.toml"),
            "alpha = [\"one\", \"two\", \"three\"]\nbeta = 1\nalpha = [\"one\", \"two\", \"three\"]\n",
        )
        .unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.toml","old_string":"alpha = [\"one\",\"two\",\"three\"]","new_string":"alpha = [\"one\"]"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            r.is_error,
            "ambiguous whitespace-insensitive match must be refused: {}",
            r.content
        );
        assert!(
            std::fs::read_to_string(d.path().join("a.toml"))
                .unwrap()
                .matches("alpha")
                .count()
                == 2,
            "file must be untouched"
        );
    }

    // Regression: indent arithmetic must count *characters*, not bytes. When the file
    // is indented with a multi-byte whitespace char (here U+3000 IDEOGRAPHIC SPACE,
    // 3 bytes / 1 char), the old byte-based `file_indent` fed into `chars().take(n)`
    // grabbed content chars into the indent prefix, producing corruption like
    // "\u{3000}x x = 99". The fix (leading_ws_chars) keeps exactly the whitespace.
    // BLOCK-ANCHOR tier: the model reproduced a multi-line block but got ONE interior
    // line slightly wrong (`let b = 20;` vs the file's `let b = 2;`) AND used spaces where
    // the file uses tabs. Exact + whitespace-normalized fuzzy both fail (fuzzy needs EVERY
    // trimmed line to match). Block-anchor matches on the first/last trimmed lines, replaces
    // the real window, and re-anchors to the file's tabs — so the model doesn't reach for sed.
    #[tokio::test]
    async fn block_anchor_matches_interior_drift_and_preserves_tabs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("f.rs"),
            "fn f() {\n\tlet a = 1;\n\tlet b = 2;\n\tlet c = 3;\n}\n",
        )
        .unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"f.rs","old_string":"    let a = 1;\n    let b = 20;\n    let c = 3;","new_string":"    let a = 1;\n    let b = 99;\n    let c = 3;"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "block-anchor must succeed: {}", r.content);
        assert!(
            r.content.contains("anchored block"),
            "should report an anchored match: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("f.rs")).unwrap(),
            "fn f() {\n\tlet a = 1;\n\tlet b = 99;\n\tlet c = 3;\n}\n",
            "the intended edit applies with the file's tab indentation preserved"
        );
    }

    /// An edit of one line of a CRLF file that puts in several.
    #[tokio::test]
    async fn a_line_end_of_a_crlf_file_is_never_cut_in_two() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("a.txt");
        for (old, new, left) in [
            ("\nfoo", "", "bar\r\nbaz\r\n"),
            ("\nfoo", "\nfood", "bar\r\nfood\r\nbaz\r\n"),
            ("\n", "\n", "bar\r\nfoo\r\nbaz\r\n"),
        ] {
            std::fs::write(&path, "bar\r\nfoo\r\nbaz\r\n").unwrap();
            let args = json!({"file_path": "a.txt", "old_string": old, "new_string": new});
            EditFileTool::default()
                .execute(&args.to_string(), &ctx(d.path()))
                .await;
            assert_eq!(std::fs::read_to_string(&path).unwrap(), left, "{old:?}");
            std::fs::write(&path, "bar\r\nfoo\r\nbaz\r\n").unwrap();
            let args = json!({"search": old, "replace": new, "path": "."});
            crate::tools::search_replace::SearchReplaceTool::default()
                .execute(&args.to_string(), &ctx(d.path()))
                .await;
            assert_eq!(std::fs::read_to_string(&path).unwrap(), left, "{old:?}");
        }
    }

    #[tokio::test]
    async fn lines_added_to_a_crlf_file_end_the_way_its_lines_do() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("a.cs");
        for (file, expected) in [
            ("one\r\ntwo\r\n", "one\r\n2\r\n3\r\n"),
            ("one\ntwo\n", "one\n2\n3\n"),
            // Mixed already: nothing says which it should be.
            ("one\r\ntwo\n", "one\r\n2\n3\n"),
        ] {
            std::fs::write(&path, file).unwrap();
            let r = EditFileTool::default()
                .execute(
                    r#"{"file_path":"a.cs","old_string":"two","new_string":"2\n3"}"#,
                    &ctx(d.path()),
                )
                .await;
            assert!(!r.is_error, "{}", r.content);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        }
    }

    /// The one line that differs was changed in the file, and the edit is about another
    /// one: the change stays. Written back from the model's copy, it was undone and the
    /// edit reported as done.
    #[tokio::test]
    async fn an_anchored_edit_keeps_a_line_the_file_changed_and_the_edit_does_not() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("f.py");
        let file = "def f():\n\tretries = 3\n\ttimeout = 60\n\tverbose = False\n";
        for (new_string, expected) in [
            (
                "    retries = 5\n    timeout = 30\n    verbose = False",
                Some("def f():\n\tretries = 5\n\ttimeout = 60\n\tverbose = False\n"),
            ),
            // Moved under a condition: the file's line, at the new place.
            (
                "    retries = 3\n    if slow:\n        timeout = 30\n    verbose = False",
                Some("def f():\n\tretries = 3\n\tif slow:\n\t\ttimeout = 60\n\tverbose = False\n"),
            ),
            // The edit is about that very line.
            (
                "    retries = 3\n    timeout = 90\n    verbose = False",
                Some("def f():\n\tretries = 3\n\ttimeout = 90\n\tverbose = False\n"),
            ),
            // Twice in the new text: not a guess to make.
            (
                "    timeout = 30\n    retries = 3\n    timeout = 30\n    verbose = False",
                None,
            ),
        ] {
            std::fs::write(&path, file).unwrap();
            let args = serde_json::json!({
                "file_path": "f.py",
                "old_string": "    retries = 3\n    timeout = 30\n    verbose = False",
                "new_string": new_string,
            });
            let r = EditFileTool::default()
                .execute(&args.to_string(), &ctx(d.path()))
                .await;
            assert_eq!(r.is_error, expected.is_none(), "{}", r.content);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                expected.unwrap_or(file)
            );
        }
    }

    // Guard: a block that merely SHARES its first/last line with an unrelated region (all
    // interior lines differ) must be REJECTED (< half match), not clobbered.
    #[tokio::test]
    async fn block_anchor_rejects_low_similarity_block() {
        let d = tempfile::tempdir().unwrap();
        let original = "start marker\nreal one\nreal two\nreal three\nend marker\n";
        std::fs::write(d.path().join("a.txt"), original).unwrap();
        let r = EditFileTool::default()
            .execute(
                // first/last match, but all 3 interior lines are wrong → 2/5 < half → reject.
                r#"{"file_path":"a.txt","old_string":"start marker\nWRONG a\nWRONG b\nWRONG c\nend marker","new_string":"start marker\nX\nend marker"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            r.is_error,
            "a low-similarity block must be refused: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            original,
            "file must be unchanged"
        );
    }

    // Guard: at-most-ONE drifted line. A 4-line block whose BOTH interior lines differ
    // (only the anchors match) must be REJECTED — a plain "≥ half" rule would have passed
    // this (2/4), clobbering an unrelated region that happens to share first/last lines.
    #[tokio::test]
    async fn block_anchor_rejects_two_drifted_interior_lines() {
        let d = tempfile::tempdir().unwrap();
        let original = "region top\n\treal one\n\treal two\nregion bottom\n";
        std::fs::write(d.path().join("a.txt"), original).unwrap();
        let r = EditFileTool::default()
            .execute(
                // first/last match; BOTH interior lines wrong → matched 2/4 → reject.
                r#"{"file_path":"a.txt","old_string":"region top\nWRONG one\nWRONG two\nregion bottom","new_string":"region top\nX\nregion bottom"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            r.is_error,
            "two drifted interior lines must be refused: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            original
        );
    }

    // Coverage: the OUTDENTED-line re-anchor path (`signed_relative < 0`) — a new line less
    // indented than the block's anchor (e.g. a top-level call after an indented statement).
    // The file uses tabs; the fuzzy tier matches and re-anchors, dropping indent for the
    // outdented line.
    #[tokio::test]
    async fn reanchor_handles_outdented_new_line() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("f.rs"),
            "fn f() {\n\tlet a = 1;\n\tlet b = 2;\n}\n",
        )
        .unwrap();
        let r = EditFileTool::default()
            .execute(
                // Model copied with spaces; new_string's 2nd line is OUTDENTED to column 0.
                r#"{"file_path":"f.rs","old_string":"    let a = 1;\n    let b = 2;","new_string":"    let a = 1;\ndone();"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            !r.is_error,
            "outdented re-anchor must succeed: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("f.rs")).unwrap(),
            "fn f() {\n\tlet a = 1;\ndone();\n}\n",
            "the kept line stays tab-indented; the outdented line drops to column 0"
        );
    }

    /// Every line keeps the depth it has in the file, also the ones the edit does not
    /// change: measured from the first line alone, a tab-indented block copied with spaces
    /// came back with lines at column 0 or with spaces among the tabs.
    #[tokio::test]
    async fn a_block_of_several_depths_keeps_each_of_them() {
        let d = tempfile::tempdir().unwrap();
        for (file, old, new, expected) in [
            (
                "def f(a):\n\tif a:\n\t\tx = 1\n\treturn x\n",
                "        x = 1\n    return x",
                "        x = 2\n    return x",
                "def f(a):\n\tif a:\n\t\tx = 2\n\treturn x\n",
            ),
            (
                "build:\n\tcargo build\n",
                "build:\n    cargo build",
                "build:\n    cargo build --release\n    cargo doc",
                "build:\n\tcargo build --release\n\tcargo doc\n",
            ),
            // A blank line first says nothing about the depth; the file has blanks at the
            // end of a line that the model left out.
            (
                "class A:\n\n    def one(self):  \n        return 1\n",
                "\n    def one(self):\n        return 1",
                "\n    def one(self):\n        return 2",
                "class A:\n\n    def one(self):\n        return 2\n",
            ),
            // The first line goes away, the one left is less deep.
            (
                "\tif a {\n\t\tfoo_bar();\n\t}\n",
                "        foo_bar();\n    }",
                "    }",
                "\tif a {\n\t}\n",
            ),
            // Deeper than anything in the block: in the file's tabs.
            (
                "func f() {\n\tfirst()\n\tsecond()\n}\n",
                "    first()\n    second()",
                "    if ok {\n        first()\n    }\n    second()",
                "func f() {\n\tif ok {\n\t\tfirst()\n\t}\n\tsecond()\n}\n",
            ),
            // The other way round: tabs in the model's text, spaces in the file.
            (
                "fn f() {\n    first();\n    second();\n}\n",
                "\tfirst();\n\tsecond();",
                "\tif ok {\n\t\tfirst();\n\t}\n\tsecond();",
                "fn f() {\n    if ok {\n        first();\n    }\n    second();\n}\n",
            ),
            // Written without the margin the old text has.
            (
                "fn f() {\n    first(1);  \n    second();\n}\n",
                "    first(1);\n    second();",
                "first(2);\nif ok {\n    second();\n}",
                "fn f() {\n    first(2);\n    if ok {\n        second();\n    }\n}\n",
            ),
        ] {
            std::fs::write(d.path().join("f"), file).unwrap();
            let args = json!({"file_path": "f", "old_string": old, "new_string": new});
            let r = EditFileTool::default()
                .execute(&args.to_string(), &ctx(d.path()))
                .await;
            assert!(!r.is_error, "{}", r.content);
            let written = std::fs::read_to_string(d.path().join("f")).unwrap();
            assert_eq!(written, expected, "{old:?}");
        }
    }

    // Guard: two windows share the same first/last anchors → ambiguous → refuse.
    #[tokio::test]
    async fn block_anchor_rejects_ambiguous_windows() {
        let d = tempfile::tempdir().unwrap();
        let original =
            "open block\n  middle here\nclose block\n\nopen block\n  other mid\nclose block\n";
        std::fs::write(d.path().join("a.txt"), original).unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","old_string":"open block\n  drifted\nclose block","new_string":"open block\n  changed\nclose block"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            r.is_error,
            "ambiguous anchored windows must be refused: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            original
        );
    }

    // Guard: bare-brace anchors (`{` / `}`, < 3 trimmed chars) can't anchor a block.
    #[tokio::test]
    async fn block_anchor_ignores_short_anchors() {
        let d = tempfile::tempdir().unwrap();
        let original = "if x {\n\tfoo();\n}\n";
        std::fs::write(d.path().join("a.rs"), original).unwrap();
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"a.rs","old_string":"{\n    bar();\n}","new_string":"{\n    baz();\n}"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            r.is_error,
            "short brace anchors must not fire: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.rs")).unwrap(),
            original
        );
    }

    #[tokio::test]
    async fn fuzzy_preserves_multibyte_whitespace_indentation() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("f.py"),
            "def f():\n\u{3000}x = 1\n\u{3000}y = 2\n",
        )
        .unwrap();
        // Model reproduced the body with plain-space indentation → exact match fails,
        // fuzzy path fires.
        let r = EditFileTool::default()
            .execute(
                r#"{"file_path":"f.py","old_string":"    x = 1\n    y = 2","new_string":"    x = 99\n    y = 2"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "fuzzy match must succeed: {}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("f.py")).unwrap(),
            "def f():\n\u{3000}x = 99\n\u{3000}y = 2\n",
            "the file's multi-byte whitespace indent must be preserved with no content leaking into it"
        );
    }
}
