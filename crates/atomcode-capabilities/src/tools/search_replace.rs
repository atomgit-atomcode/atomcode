//! `search_replace` — bulk find-and-replace across many files (literal or regex),
//! optionally scoped by a glob. Mutates the filesystem ⇒ always `Risky`. Neutral port of
//! the production tool, minus the coding bookkeeping (file_history / file_store / LSP) —
//! the L1 `ToolContext` has none of that. Reads, writes and compensation all go
//! through the same execution world's filesystem.

use super::encoding::FileEncoding;
use super::{coerce_eol, err, looks_binary, ok, resolve_path};
use crate::world::{FileSystem, LocalFs};
use async_trait::async_trait;
use atomcode_kernel::tool::{RiskLevel, Tool, ToolContext, ToolResult};
use globset::{Glob, GlobMatcher};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct SearchReplaceTool {
    /// The tree being rewritten. Walk, read and write all go through it, so a
    /// fenced or read-only world refuses the write it would have refused for
    /// `write_file` — which is the reason this tool waited for `walk`: routing
    /// only its writes would have found matches outside the fence and then
    /// failed to apply some of them, a worse outcome than not routing at all.
    world: Arc<dyn FileSystem>,
    /// Where the product keeps its data: our own per-project dir is skipped
    /// in walks (plugin clones, artifacts, team worktrees).
    dirs: crate::ProductDirs,
    /// What the previews this tool recently issued were computed from, so a
    /// refused apply can say *why* its token no longer matches (which argument,
    /// which file) instead of a bare "stale". Explanation only: the token
    /// comparison alone decides whether anything is written.
    previews: std::sync::Mutex<std::collections::VecDeque<Arc<IssuedPreview>>>,
}

/// How many issued previews are remembered for explaining a refusal.
const REMEMBERED_PREVIEWS: usize = 32;

/// A preview as issued: its token, the arguments it was planned from, and a
/// digest of each target file's content at planning time, sorted by path like
/// the plan it came from.
struct IssuedPreview {
    token: String,
    root: PathBuf,
    search: String,
    replace: String,
    regex: bool,
    glob: Option<String>,
    files: Vec<(PathBuf, [u8; 32])>,
}

impl IssuedPreview {
    fn new(token: &str, args: &Args, root: &Path, edits: &[PlannedEdit]) -> Self {
        Self {
            token: token.to_owned(),
            root: root.to_path_buf(),
            search: args.search.clone(),
            replace: args.replace.clone(),
            regex: args.regex,
            glob: args.glob.clone(),
            files: edits
                .iter()
                .map(|e| (e.path.clone(), Sha256::digest(e.before.as_bytes()).into()))
                .collect(),
        }
    }
}

#[cfg(test)]
impl Default for SearchReplaceTool {
    fn default() -> Self {
        Self::new(crate::product_dirs::test_dirs())
    }
}

impl SearchReplaceTool {
    /// Work on this machine's disk.
    pub fn new(dirs: crate::ProductDirs) -> Self {
        Self::with_world(Arc::new(LocalFs::unfenced()), dirs)
    }

    /// Rewrite files in `world` instead of on this machine's disk.
    pub fn with_world(world: Arc<dyn FileSystem>, dirs: crate::ProductDirs) -> Self {
        Self {
            world,
            dirs,
            previews: Default::default(),
        }
    }

    fn remember_preview(&self, preview: IssuedPreview) {
        let mut previews = self.previews.lock().unwrap_or_else(|p| p.into_inner());
        previews.retain(|p| p.token != preview.token);
        if previews.len() == REMEMBERED_PREVIEWS {
            previews.pop_front();
        }
        previews.push_back(Arc::new(preview));
    }

    /// Why `supplied` no longer matches the plan just computed from `args`.
    fn stale_reason(
        &self,
        supplied: &str,
        args: &Args,
        root: &Path,
        edits: &[PlannedEdit],
    ) -> String {
        let issued = {
            let previews = self.previews.lock().unwrap_or_else(|p| p.into_inner());
            previews.iter().find(|p| p.token == supplied).cloned()
        };
        let Some(issued) = issued else {
            return format!(
                "search_replace: preview_token does not match the current plan, and no record of \
                 its preview is kept (only the last {REMEMBERED_PREVIEWS} previews are; it may also \
                 come from another agent or session, or be mistyped), so the cause cannot be named. \
                 No files written. Run dry_run:true again and apply the new token."
            );
        };
        stale_explanation(&issued, args, root, edits)
    }
}

fn stale_explanation(
    issued: &IssuedPreview,
    args: &Args,
    root: &Path,
    edits: &[PlannedEdit],
) -> String {
    let mut differ = Vec::new();
    if issued.root != root {
        differ.push("path");
    }
    if issued.search != args.search {
        differ.push("search");
    }
    if issued.replace != args.replace {
        differ.push("replace");
    }
    if issued.regex != args.regex {
        differ.push("regex");
    }
    if issued.glob != args.glob {
        differ.push("glob");
    }
    if !differ.is_empty() {
        return format!(
            "search_replace: arguments differ from the preview this token came from ({}). No files written. \
             Apply with exactly the previewed search/replace/path/glob/regex, or run dry_run:true with the new arguments.",
            differ.join(", ")
        );
    }
    // Same arguments, different plan: the files moved under the preview.
    // Both sides are sorted by path, so one merge pass pairs them up.
    let mut changes = Vec::new();
    let (mut then, mut now) = (issued.files.iter().peekable(), edits.iter().peekable());
    loop {
        let order = match (then.peek(), now.peek()) {
            (None, None) => break,
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some((path, _)), Some(edit)) => path.cmp(&edit.path),
        };
        match order {
            std::cmp::Ordering::Less => {
                let (path, _) = then.next().expect("peeked");
                changes.push(format!(
                    "{} (no longer matches)",
                    crate::pathnorm::to_display(path)
                ));
            }
            std::cmp::Ordering::Greater => {
                let edit = now.next().expect("peeked");
                changes.push(format!(
                    "{} (now matches)",
                    crate::pathnorm::to_display(&edit.path)
                ));
            }
            std::cmp::Ordering::Equal => {
                let ((_, digest), edit) =
                    (then.next().expect("peeked"), now.next().expect("peeked"));
                if *digest != <[u8; 32]>::from(Sha256::digest(edit.before.as_bytes())) {
                    changes.push(format!(
                        "{} (modified)",
                        crate::pathnorm::to_display(&edit.path)
                    ));
                }
            }
        }
    }
    if changes.is_empty() {
        // Not expected (the plan is sorted and derived from these inputs),
        // but never print an empty list as if it were a cause.
        return "search_replace: the plan no longer matches the preview, though no argument or \
                file difference could be identified. No files written. Run dry_run:true again \
                and review the new plan."
            .to_owned();
    }
    const SHOWN: usize = 10;
    let more = changes.len().saturating_sub(SHOWN);
    changes.truncate(SHOWN);
    let mut list = changes.join(", ");
    if more > 0 {
        list.push_str(&format!(", and {more} more"));
    }
    format!(
        "search_replace: target files changed since the preview: {list}. No files written. \
         A preview pins each file's content, so applying one preview (or any other edit) makes every \
         other pending preview of the same file stale. For several replacements in one file, run \
         dry_run:true and apply one at a time, previewing the next only after the previous apply — \
         or use edit_file. Run dry_run:true again and review the new plan."
    )
}

#[derive(Deserialize)]
struct Args {
    search: String,
    replace: String,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    preview_token: Option<String>,
    #[serde(default)]
    expected_files: Option<usize>,
    #[serde(default)]
    expected_replacements: Option<usize>,
}

#[async_trait]
impl Tool for SearchReplaceTool {
    fn name(&self) -> &str {
        "search_replace"
    }
    fn description(&self) -> &str {
        "Find and replace text across MANY files at once — replaces every occurrence in \
         every matching file. Use for project-wide renames (a CSS class, an import, a \
         config key, a string literal). For a single file, prefer `edit_file`. \
         `regex:true` enables regex (`^` and `$` match at every line; with `$1`/`$2` capture groups in `replace`; write \
         `${1}` when the number is followed by name characters, e.g. `${1}_DONE` — \
         `$1_DONE` is read as the group name `1_DONE` and is now rejected); the \
         default is literal matching. `glob` limits scope (e.g. \"*.rs\", \"src/**/*.ts\"); \
         `path` sets the search root (default: working directory). Cross-file syntax deletion, or \
         changes exceeding 20 files or 1000 matches, return a PREVIEW without writing. \
         Inspect its counts and before/after samples; narrow an overbroad pattern rather than \
         blindly applying it. To apply the reviewed plan, repeat identical arguments with its \
         `preview_token`, `expected_files` and `expected_replacements` from the preview. \
         Any changed target file or scope invalidates the token, including an earlier apply \
         to the same file: preview and apply one at a time. `dry_run:true` \
         previews any replacement. A failed batch attempts to restore its writes and reports \
         uncertain files. Inspect them before retrying. This is text matching, NOT syntax-aware editing: a regex \
         deleting empty parentheses also deletes function calls and declarations."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "search": { "type": "string", "description": "Text or regex pattern to find" },
                "replace": { "type": "string", "description": "Replacement text (use $1, $2 for regex captures; use ${1} when a digit is followed by name characters — $${1}_DONE, not $1_DONE)" },
                "glob": { "type": "string", "description": "File pattern to limit scope, e.g. \"*.rs\", \"src/**/*.ts\" (default: all files)" },
                "path": { "type": "string", "description": "Directory to search in (default: working directory)" },
                "regex": { "type": "boolean", "description": "Use regex matching (default: false = literal)" },
                "dry_run": { "type": "boolean", "description": "Preview affected files, counts and samples without writing (default: false)" },
                "preview_token": { "type": "string", "description": "Token from a reviewed preview; apply with identical search/replace/path/glob/regex and dry_run:false" },
                "expected_files": { "type": "integer", "minimum": 0, "description": "Exact expected number of changed files; mismatch refuses all writes. Required when applying a guarded preview." },
                "expected_replacements": { "type": "integer", "minimum": 0, "description": "Exact expected replacement count; mismatch refuses all writes. Required when applying a guarded preview." }
            },
            "required": ["search", "replace"]
        })
    }
    fn risk(&self, _args: &str) -> RiskLevel {
        RiskLevel::Risky // mutates the filesystem
    }
    fn always_grant_scope(&self, _args: &str) -> String {
        // Tool-wide: "总是 / Always" approves every search-replace this session (v1 parity).
        String::new()
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let a: Args = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => {
                return err(format!(
                    "search_replace: invalid arguments: {e}. Expected {{\"search\":..., \"replace\":...}}."
                ))
            }
        };
        if a.search.is_empty() {
            return err(
                "search_replace: search is empty — an empty pattern would corrupt every file."
                    .to_string(),
            );
        }
        if ctx.cancel.is_cancelled() {
            return err("search_replace: cancelled. No files written.");
        }
        let root = resolve_path(a.path.as_deref().unwrap_or("."), &ctx.working_dir);
        match self.world.info(&root).await {
            Ok(m) if m.exists => {}
            // Denied is not missing — see the same note in `read`.
            Err(e) if e.is_denied() => return err(format!("search_replace: {e}")),
            _ => {
                return err(format!(
                    "search_replace: directory not found: {}",
                    crate::pathnorm::to_display(&root)
                ))
            }
        }

        // Regex mode compiles the pattern; literal mode matches the raw string verbatim
        // (no regex, so `$1` in the replacement stays literal and an EOL mismatch can be
        // tolerated per-file — see sr_scan).
        let re = if a.regex {
            // As `grep` finds it: `^` and `$` are the ends of a line.
            match compile_search(&a.search) {
                Ok(r) => Some(r),
                Err(e) => return err(format!("search_replace: invalid regex '{}': {e}", a.search)),
            }
        } else {
            None
        };
        // Refuse an unexpandable `$ref` BEFORE the walk touches anything: the
        // regex crate would otherwise expand it to the empty string.
        if let Some(re) = re.as_ref() {
            if let Err(e) = validate_replacement(re, &a.replace) {
                return err(e);
            }
        }
        let glob_filter = match a.glob.as_deref() {
            Some(p) => match FileGlob::new(p) {
                Ok(g) => Some(g),
                Err(e) => return err(format!("search_replace: invalid glob '{p}': {e}")),
            },
            None => None,
        };

        // Phase 1: walk + read + compute replacements, all through the world.
        let passed_over = crate::pathutil::PassedOver::default();
        let (modified, scanned, skipped) = match sr_scan(
            self.world.as_ref(),
            passed_over.noting(crate::pathutil::skip_dir_for(&self.dirs)),
            &root,
            re.as_ref(),
            &a,
            glob_filter.as_ref(),
            &ctx.cancel,
        )
        .await
        {
            Ok(scan) if !ctx.cancel.is_cancelled() => scan,
            Ok(_) => return err("search_replace: cancelled. No files written."),
            Err(e) => return err(format!("search_replace: {e}")),
        };

        let mut shown_from = vec![ctx.working_dir.clone()];
        shown_from.extend(self.world.canonicalize(&ctx.working_dir).await.ok());
        let left_out = format!("{skipped}{}", passed_over.note(&shown_from));

        let total: usize = modified.iter().map(|edit| edit.count).sum();
        // Conservative bulk-operation heuristics, not syntax validation. Small
        // regex edits retain the direct path; cross-file punctuation removal
        // needs review even below the ordinary bulk-size thresholds.
        let needs_preview =
            modified.len() > 20 || total > 1000 || generic_syntax_deletion(&modified);
        let token = (a.dry_run || needs_preview || a.preview_token.is_some())
            .then(|| preview_token(&a, &root, &modified));
        // A stale token is judged before the expected counts: a file changed
        // under the preview usually changes the counts too, and the token can
        // say which file and why where the counts only say "different".
        if let (Some(supplied), Some(token)) = (
            a.preview_token.as_deref().filter(|_| !a.dry_run),
            token.as_deref(),
        ) {
            if supplied != token {
                return err(self.stale_reason(supplied, &a, &root, &modified));
            }
        }
        if !a.dry_run
            && (a.expected_files.is_some_and(|n| n != modified.len())
                || a.expected_replacements.is_some_and(|n| n != total))
        {
            return err(format!("search_replace: expected scope does not match: {} files, {total} replacements actually planned. No files written. Narrow the search or review a fresh dry_run preview.", modified.len()));
        }
        if let Some(token) = token {
            if !modified.is_empty() && (a.dry_run || a.preview_token.is_none()) {
                self.remember_preview(IssuedPreview::new(&token, &a, &root, &modified));
                let report = preview_report(&a, &root, &modified, total, &token);
                return ok(format!("{report}{left_out}"));
            }
        }

        if needs_preview && (a.expected_files.is_none() || a.expected_replacements.is_none()) {
            return err("search_replace: applying this preview requires expected_files and expected_replacements from the reviewed plan. No files written.");
        }

        if modified.is_empty() {
            return ok(format!(
                "No matches for '{}' in {} ({scanned} files scanned).{left_out}",
                a.search,
                crate::pathnorm::to_display(&root)
            ));
        }
        let world = Arc::clone(&self.world);
        let cancel = ctx.cancel.child_token();
        let _stop_commit = cancel.clone().drop_guard();
        // The standalone kernel may drop execute on cancellation. Once a write
        // starts, keep polling it and its compensation to completion.
        let report = match tokio::spawn(async move {
            let targets = commit_edits(world.as_ref(), &modified, &cancel).await?;
            Ok::<_, String>((modified, targets))
        })
        .await
        {
            Ok(Ok((edits, targets))) => {
                // Here and not where they are written: that is another task, which
                // does not know whose call this is.
                for (edit, target) in edits.iter().zip(&targets) {
                    super::git_index::note_write(target, &edit.bytes(&edit.after));
                }
                // Show at most 8 diffs, and stop judging after 32 files so a
                // tree of mostly sensitive matches costs no more than that.
                let sensitive = super::SensitivePaths::of(&self.dirs);
                let mut shown = 0;
                for edit in edits.iter().take(32) {
                    if shown == 8 || ctx.progress.file_edit_budget(&edit.path, "").is_none() {
                        break;
                    }
                    let raw = edit.path.to_string_lossy();
                    if sensitive.allows_file_diff(&edit.path, &raw, &ctx.working_dir, &*self.world).await {
                        ctx.progress.report_file_edit(&edit.path, &edit.before, &edit.after);
                        shown += 1;
                    }
                }
                edits.iter()
                    .map(|edit| format!("  {} ({} replacements)", crate::pathnorm::to_display(&edit.path), edit.count))
                    .collect::<Vec<_>>()
            }
            Ok(Err(error)) => return err(error),
            Err(error) => return err(format!("search_replace: commit task failed ({error}); file states are unknown. Inspect the workspace before retrying.")),
        };
        ok(format!(
            "Replaced '{}' → '{}': {total} replacements across {} files.\n{}{left_out}",
            a.search,
            a.replace,
            report.len(),
            report.join("\n")
        ))
    }
}

/// What to say of the files left out, nothing when there are none.
impl std::fmt::Display for NotSearched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let too_large = format!(
            "larger than {} MB",
            super::read::MAX_IN_MEMORY_BYTES / (1024 * 1024)
        );
        for (why, files) in [
            (too_large.as_str(), &self.too_large),
            ("neither UTF-8 nor GBK text", &self.unknown_encoding),
        ] {
            if files.is_empty() {
                continue;
            }
            let named: Vec<String> = files
                .iter()
                .take(5)
                .map(|path| crate::pathnorm::to_display(path).to_string())
                .collect();
            let more = if files.len() > named.len() {
                ", …"
            } else {
                ""
            };
            write!(
                f,
                "\nNot searched, {why}: {} files ({}{more}).",
                files.len(),
                named.join(", ")
            )?;
        }
        Ok(())
    }
}

struct PlannedEdit {
    path: PathBuf,
    before: String,
    after: String,
    count: usize,
    /// What the file is written in, and stays written in.
    encoding: FileEncoding,
}

impl PlannedEdit {
    /// `before` came from these bytes, and every character of `after` exists in either
    /// encoding: nothing is lost on the way back.
    fn bytes(&self, text: &str) -> Vec<u8> {
        super::encoding::encode(text, self.encoding).unwrap_or_else(|| text.as_bytes().to_vec())
    }
}

/// The files that would have been searched, but could not be.
#[derive(Default)]
struct NotSearched {
    too_large: Vec<PathBuf>,
    /// Text of an encoding this tool cannot write back.
    unknown_encoding: Vec<PathBuf>,
}

fn check_cancelled(cancel: &CancellationToken) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    Ok(())
}

/// The file each edit was written to, links resolved.
async fn commit_edits(
    world: &dyn FileSystem,
    edits: &[PlannedEdit],
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>, String> {
    // Verify every original before the first write and remember the world path
    // so a retargeted path cannot be used for compensation.
    let mut targets = Vec::with_capacity(edits.len());
    for edit in edits {
        let verified = async {
            check_cancelled(cancel)?;
            let target = world
                .canonicalize(&edit.path)
                .await
                .map_err(|e| e.to_string())?;
            verify_bytes(world, &edit.path, &edit.bytes(&edit.before)).await?;
            Ok::<_, String>(target)
        }
        .await;
        targets.push(verified.map_err(|error| {
            format!(
                "search_replace: {}: {error}. No files written; preview again.",
                crate::pathnorm::to_display(&edit.path)
            )
        })?);
    }

    let mut attempted = 0;
    for (edit, target) in edits.iter().zip(&targets) {
        let result = async {
            let lock = super::edit::edit_path_lock(target);
            let _guard = tokio::select! {
                guard = lock.lock() => guard,
                _ = cancel.cancelled() => return Err("cancelled".into()),
            };
            verify_target(world, &edit.path, target).await?;
            verify_bytes(world, &edit.path, &edit.bytes(&edit.before)).await?;
            check_cancelled(cancel)?;
            let after = edit.bytes(&edit.after);
            attempted += 1;
            world
                .write_bytes(&edit.path, &after)
                .await
                .map_err(|e| format!("write failed: {e}"))?;
            verify_target(world, &edit.path, target).await?;
            verify_bytes(world, &edit.path, &after).await?;
            check_cancelled(cancel)
        }
        .await;
        if let Err(error) = result {
            let mut restored_or_unchanged = Vec::new();
            let mut uncertain = Vec::new();
            for (written, target) in edits[..attempted].iter().zip(&targets).rev() {
                let lock = super::edit::edit_path_lock(target);
                let _guard = lock.lock().await;
                let path = crate::pathnorm::to_display(&written.path);
                if restore_original(world, written, target).await {
                    restored_or_unchanged.push(path);
                } else {
                    uncertain.push(path);
                }
            }
            return Err(format!(
                "search_replace: {}",
                json!({
                    "status": "failed",
                    "file": crate::pathnorm::to_display(&edit.path),
                    "error": error,
                    "restored_or_unchanged": restored_or_unchanged,
                    "uncertain": uncertain,
                    "not_attempted": edits[attempted..].iter().map(|e| crate::pathnorm::to_display(&e.path)).collect::<Vec<_>>(),
                    "retry": "Inspect uncertain files and review a fresh preview before retrying.",
                })
            ));
        }
    }
    Ok(targets)
}

async fn verify_target(world: &dyn FileSystem, path: &Path, target: &Path) -> Result<(), String> {
    let current = world.canonicalize(path).await.map_err(|e| e.to_string())?;
    if current != target {
        return Err("resolved target changed".into());
    }
    Ok(())
}

async fn verify_bytes(world: &dyn FileSystem, path: &Path, expected: &[u8]) -> Result<(), String> {
    let current = world.read_bytes(path).await.map_err(|e| e.to_string())?;
    if current != expected {
        return Err("file content differs from expected bytes".into());
    }
    Ok(())
}

async fn restore_original(world: &dyn FileSystem, edit: &PlannedEdit, target: &Path) -> bool {
    if verify_target(world, &edit.path, target).await.is_err() {
        return false;
    }
    let before = edit.bytes(&edit.before);
    match world.read_bytes(&edit.path).await {
        Ok(current) if current == before => true,
        Ok(current) if current == edit.bytes(&edit.after) => {
            world.write_bytes(&edit.path, &before).await.is_ok()
                && verify_target(world, &edit.path, target).await.is_ok()
                && verify_bytes(world, &edit.path, &before).await.is_ok()
        }
        _ => false,
    }
}

fn generic_syntax_deletion(edits: &[PlannedEdit]) -> bool {
    if edits.len() < 2 {
        return false;
    }
    let syntax = |ch: char| "()[]{};,:".contains(ch);
    edits.iter().any(|edit| {
        // Compare actual results, not the spelling of the regex or replacement:
        // `$1` can preserve a function name while deleting its parentheses too.
        let significant = |ch: &char| !ch.is_whitespace() && !syntax(*ch);
        edit.before
            .chars()
            .filter(significant)
            .eq(edit.after.chars().filter(significant))
            && edit.before.chars().filter(|ch| syntax(*ch)).count()
                > edit.after.chars().filter(|ch| syntax(*ch)).count()
    })
}

fn preview_token(args: &Args, root: &Path, edits: &[PlannedEdit]) -> String {
    let mut hash = Sha256::new();
    // Length-delimit fields so neither text nor path boundaries can alias.
    let mut field = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    field(root.as_os_str().as_encoded_bytes());
    field(args.search.as_bytes());
    field(args.replace.as_bytes());
    field(&[u8::from(args.regex)]);
    field(args.glob.as_deref().unwrap_or_default().as_bytes());
    for edit in edits {
        field(edit.path.as_os_str().as_encoded_bytes());
        field(edit.before.as_bytes());
        field(edit.after.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

fn preview_report(
    args: &Args,
    root: &Path,
    edits: &[PlannedEdit],
    total: usize,
    token: &str,
) -> String {
    let mut report = format!("PREVIEW ONLY — no files written. {total} replacements across {} files.\nReview the scope and samples; narrow the pattern if it touches unrelated code.\nApply the reviewed plan with identical arguments, dry_run:false and preview_token:\n{token}\nSamples (first change in up to 5 files; not the full diff):\n", edits.len());
    report.push_str(&format!(
        "Root: {}\nGlob: {}\nApply counts: expected_files={}, expected_replacements={total}\n",
        crate::pathnorm::to_display(root),
        args.glob.as_deref().unwrap_or("(all eligible files)"),
        edits.len()
    ));
    for edit in edits.iter().take(5) {
        let prefix = edit
            .before
            .chars()
            .zip(edit.after.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let sample = |text: &str| {
            text.chars()
                .skip(prefix.saturating_sub(60))
                .take(180)
                .collect::<String>()
        };
        report.push_str(&format!(
            "{} ({} replacements)\n  before: {:?}\n  after:  {:?}\n",
            crate::pathnorm::to_display(&edit.path),
            edit.count,
            sample(&edit.before),
            sample(&edit.after)
        ));
    }
    report
}

/// Walk + read + replace computation, through the world. Does NOT write — returns
/// the original, replacement and match count per changed file, the count of files
/// scanned, and those that could not be searched. `re.is_some()` ⇒ regex mode (capture-group `replace`); else literal mode
/// (verbatim `search`/`replace`, with per-file CRLF/LF tolerance).
async fn sr_scan(
    world: &dyn FileSystem,
    skip: crate::world::SkipDir,
    root: &Path,
    re: Option<&regex::Regex>,
    args: &Args,
    glob_filter: Option<&FileGlob>,
    cancel: &CancellationToken,
) -> Result<(Vec<PlannedEdit>, usize, NotSearched), crate::world::FsError> {
    let mut modified: Vec<PlannedEdit> = Vec::new();
    // Which of them each file is: a link to one found as well is the same file, and what
    // is written through the one would not be what the other was planned on.
    let mut planned: HashMap<PathBuf, usize> = HashMap::new();
    let mut skipped = NotSearched::default();
    let mut scanned = 0usize;
    // A fenced walk can return entries under the resolved root (including
    // Windows' verbatim prefix). Resolve the root once, never each entry.
    let resolved = if glob_filter.is_some_and(|glob| glob.has_path) {
        world.canonicalize(root).await.ok()
    } else {
        None
    };
    // The caller discards the plan on cancellation, including a partial walk.
    for path in world.walk(root, &skip, cancel).await? {
        if cancel.is_cancelled() {
            break;
        }
        if let Some(g) = glob_filter {
            if !g.is_match(&path, root, resolved.as_deref()) {
                continue;
            }
        }
        // A log or a dump of gigabytes in the tree would be read whole, and kept twice.
        if matches!(world.info(&path).await, Ok(info) if info.len > super::read::MAX_IN_MEMORY_BYTES)
        {
            skipped.too_large.push(path);
            continue;
        }
        let Ok(bytes) = world.read_bytes(&path).await else {
            continue; // unreadable
        };
        // Asked first: an archive of plain text files is valid UTF-8 and still no text, and
        // a word of another length in it makes the rest unreadable.
        if looks_binary(&bytes) {
            continue;
        }
        let Some(decoded) = super::encoding::decode_for_edit(&path, &bytes) else {
            // Said, or a rename looks complete that is not.
            skipped.unknown_encoding.push(path);
            continue;
        };
        let (content, encoding) = (decoded.text, decoded.encoding);
        scanned += 1;
        if let Some((new_content, count)) = replace_in(&content, re, &args.search, &args.replace) {
            let real = world.canonicalize(&path).await.unwrap_or(path.clone());
            if let Some(at) = planned.get(&real) {
                if path == real {
                    modified[*at].path = path;
                }
                continue;
            }
            planned.insert(real, modified.len());
            modified.push(PlannedEdit {
                path,
                before: content,
                after: new_content,
                count,
                encoding,
            });
        }
    }
    modified.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((modified, scanned, skipped))
}

/// Capture-group references a replacement string makes, following the `regex`
/// crate's expansion rules: `$$` is a literal `$`, `${name}` is a braced
/// reference, and `$name` takes the longest run of `[0-9A-Za-z_]`.
///
/// Why this exists: `replace_all` treats `$1_DONE` as the group name `1_DONE`,
/// which does not exist, and expands the whole match to the EMPTY string —
/// silently emptying the file. Naming an unknown group is a caller mistake we
/// can detect before touching the disk.
fn dollar_refs(rep: &str) -> Vec<String> {
    let chars: Vec<char> = rep.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            i += 1;
            continue;
        }
        // `$$` → a literal dollar sign, not a reference.
        if i + 1 < chars.len() && chars[i + 1] == '$' {
            i += 2;
            continue;
        }
        // `${name}` — everything up to the closing brace.
        if i + 1 < chars.len() && chars[i + 1] == '{' {
            match chars[i + 2..].iter().position(|c| *c == '}') {
                Some(off) => {
                    out.push(chars[i + 2..i + 2 + off].iter().collect());
                    i = i + 3 + off;
                }
                None => i += 1,
            }
            continue;
        }
        // `$name` — longest run of name characters.
        let start = i + 1;
        let mut end = start;
        while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
            end += 1;
        }
        if end > start {
            out.push(chars[start..end].iter().collect());
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// Reject a replacement that references a capture group the pattern does not
/// have. Called once, before any file is read or written.
fn validate_replacement(re: &regex::Regex, replace: &str) -> Result<(), String> {
    let names: Vec<&str> = re.capture_names().flatten().collect();
    for group in dollar_refs(replace) {
        let known = match group.parse::<usize>() {
            Ok(idx) => idx < re.captures_len(),
            Err(_) => names.iter().any(|n| *n == group),
        };
        if !known {
            return Err(format!(
                "search_replace: replace refers to capture group '${group}', which this pattern does not have. \
                 Use ${{N}} when a digit is followed by name characters (e.g. ${{1}}_DONE, not $1_DONE)."
            ));
        }
    }
    Ok(())
}

/// `content` as a regex `search` is run over it. In a file that ends every line with CRLF,
/// `$` is not before the `\r`, `.*` takes it along, and the lines a replacement adds would
/// end differently. So the line ends are put aside (the text is a copy then), unless the
/// pattern is about them.
fn without_crlf<'a>(content: &'a str, search: &str) -> std::borrow::Cow<'a, str> {
    let named = search.contains('\r') || search.contains("\\r");
    if !named && super::edit::crlf_only(content) {
        std::borrow::Cow::Owned(content.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(content)
    }
}

/// Whether a call looking for `search` finds it in the file at `path`: what [`sr_scan`] and
/// [`replace_in`] ask of each file, for the rules that say which ones it may touch.
pub(super) fn found_in(path: &Path, re: Option<&regex::Regex>, search: &str) -> bool {
    let small =
        std::fs::metadata(path).is_ok_and(|info| info.len() <= super::read::MAX_IN_MEMORY_BYTES);
    let Some(bytes) = small.then(|| std::fs::read(path).ok()).flatten() else {
        return false;
    };
    if looks_binary(&bytes) {
        return false;
    }
    let Some(decoded) = super::encoding::decode_for_edit(path, &bytes) else {
        return false;
    };
    let content = decoded.text;
    match re {
        Some(re) => re.is_match(&without_crlf(&content, search)),
        None => {
            super::edit::literal_matches(&content, search) > 0
                || content.contains(&coerce_eol(search, "\r\n"))
                || content.contains(&coerce_eol(search, "\n"))
        }
    }
}

/// The regex a call looks for: `^` and `$` stand at every line.
pub(super) fn compile_search(search: &str) -> Result<regex::Regex, regex::Error> {
    regex::RegexBuilder::new(search).multi_line(true).build()
}

/// The replacement for one file's content, or `None` when nothing changes. Pure, so
/// the world only ever sees a read and a write.
fn replace_in(
    content: &str,
    re: Option<&regex::Regex>,
    search: &str,
    replace: &str,
) -> Option<(String, usize)> {
    let (new_content, count) = match re {
        Some(re) => {
            let text = without_crlf(content, search);
            let count = re.find_iter(&text).count();
            if count == 0 {
                return None;
            }
            let replaced = re.replace_all(&text, replace);
            let replaced = match text {
                std::borrow::Cow::Owned(_) => coerce_eol(&replaced, "\r\n"),
                std::borrow::Cow::Borrowed(_) => replaced.into_owned(),
            };
            (replaced, count)
        }
        None => {
            // Literal mode. Match verbatim first; on a literal hit the search already
            // agrees with the file's bytes, so search/replace are used as-is. Only if
            // that fails do we coerce BOTH to THIS file's EOL — rescuing an LF-copied
            // multi-line search against a CRLF file without injecting mixed endings.
            // Plain string replace keeps `$1` etc. verbatim (no capture-group expansion).
            let literal = super::edit::literal_matches(content, search);
            let (needle, repl, count) = if literal > 0 {
                let replace = if super::edit::crlf_only(content) {
                    coerce_eol(replace, "\r\n")
                } else {
                    replace.to_string()
                };
                (search.to_string(), replace, literal)
            } else {
                let file_eol = if content.contains("\r\n") {
                    "\r\n"
                } else {
                    "\n"
                };
                let n = coerce_eol(search, file_eol);
                let c = content.matches(&n).count();
                (n, coerce_eol(replace, file_eol), c)
            };
            if count == 0 {
                return None;
            }
            (content.replace(&needle, &repl), count)
        }
    };
    (new_content != content).then_some((new_content, count))
}

/// A file-scope glob. A pattern with a `/` matches against the path RELATIVE to the
/// search root (e.g. `src/**/*.ts`); a bare pattern matches the FILE NAME only (e.g.
/// `*.rs`).
pub(super) struct FileGlob {
    has_path: bool,
    matcher: GlobMatcher,
}

impl FileGlob {
    pub(super) fn new(pattern: &str) -> Result<Self, globset::Error> {
        let normalized = pattern.replace('\\', "/");
        Ok(Self {
            has_path: normalized.contains('/'),
            matcher: Glob::new(&normalized)?.compile_matcher(),
        })
    }

    pub(super) fn is_match(&self, file_path: &Path, root: &Path, resolved: Option<&Path>) -> bool {
        if self.has_path {
            let Some(rel) = file_path
                .strip_prefix(root)
                .ok()
                .or_else(|| file_path.strip_prefix(resolved?).ok())
            else {
                return false;
            };
            self.matcher
                .is_match(rel.to_string_lossy().replace('\\', "/"))
        } else {
            match file_path.file_name().and_then(|n| n.to_str()) {
                Some(name) => self.matcher.is_match(name),
                None => false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{DirEntry, FileInfo, FsError};

    #[derive(Clone, Copy)]
    enum Fault {
        RefuseWrite,
        PartialWrite,
        EditEarlierFile,
        EditNextFile,
        CancelDuringWrite,
        PauseDuringWrite,
    }

    struct FaultWorld {
        inner: LocalFs,
        fault: Fault,
        cancel: CancellationToken,
        write_started: tokio::sync::Notify,
        resume_write: tokio::sync::Notify,
        restored: tokio::sync::Notify,
    }

    impl FaultWorld {
        fn new(root: &Path, fault: Fault, cancel: CancellationToken) -> Self {
            Self {
                inner: LocalFs::new(root),
                fault,
                cancel,
                write_started: tokio::sync::Notify::new(),
                resume_write: tokio::sync::Notify::new(),
                restored: tokio::sync::Notify::new(),
            }
        }
    }

    #[async_trait]
    impl FileSystem for FaultWorld {
        fn root(&self) -> PathBuf {
            self.inner.root()
        }
        fn describe(&self) -> String {
            "search_replace fault fixture".into()
        }
        async fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, FsError> {
            self.inner.read_bytes(path).await
        }
        async fn read_byte_range(
            &self,
            path: &Path,
            offset: u64,
            length: u64,
        ) -> Result<Vec<u8>, FsError> {
            self.inner.read_byte_range(path, offset, length).await
        }
        async fn write_bytes(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
            if matches!(self.fault, Fault::PauseDuringWrite) && path.ends_with("a.txt") {
                if bytes == b"new" {
                    self.write_started.notify_one();
                    self.resume_write.notified().await;
                } else {
                    self.inner.write_bytes(path, bytes).await?;
                    self.restored.notify_one();
                    return Ok(());
                }
            }
            if bytes == b"new" {
                if path.ends_with("a.txt") && matches!(self.fault, Fault::EditNextFile) {
                    self.inner
                        .write_bytes(&path.with_file_name("b.txt"), b"external")
                        .await?;
                }
                if path.ends_with("b.txt") {
                    match self.fault {
                        Fault::RefuseWrite => return Err(FsError::io("second write failed")),
                        Fault::PartialWrite => {
                            self.inner.write_bytes(path, b"partial").await?;
                            return Err(FsError::io("second write failed"));
                        }
                        Fault::EditEarlierFile => {
                            self.inner
                                .write_bytes(&path.with_file_name("a.txt"), b"external")
                                .await?;
                            return Err(FsError::io("second write failed"));
                        }
                        Fault::CancelDuringWrite => self.cancel.cancel(),
                        Fault::EditNextFile | Fault::PauseDuringWrite => {}
                    }
                }
            }
            self.inner.write_bytes(path, bytes).await
        }
        async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
            self.inner.create_dir_all(path).await
        }
        async fn list(&self, path: &Path) -> Result<Vec<DirEntry>, FsError> {
            self.inner.list(path).await
        }
        async fn info(&self, path: &Path) -> Result<FileInfo, FsError> {
            self.inner.info(path).await
        }
        async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
            self.inner.canonicalize(path).await
        }
    }

    async fn batch_with_fault(fault: Fault, files: &[&str]) -> (serde_json::Value, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        for file in files {
            std::fs::write(dir.path().join(file), "old").unwrap();
        }
        let ctx = ctx(dir.path());
        let tool = SearchReplaceTool::with_world(
            Arc::new(FaultWorld::new(dir.path(), fault, ctx.cancel.clone())),
            crate::product_dirs::test_dirs(),
        );
        let result = tool
            .execute(r#"{"search":"old","replace":"new"}"#, &ctx)
            .await;
        assert!(result.is_error, "{}", result.content);
        let report =
            serde_json::from_str(result.content.strip_prefix("search_replace: ").unwrap()).unwrap();
        let contents = files
            .iter()
            .map(|file| std::fs::read_to_string(dir.path().join(file)).unwrap())
            .collect();
        (report, contents)
    }

    fn reported_files(report: &serde_json::Value, field: &str) -> Vec<String> {
        report[field]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| {
                path.as_str()
                    .unwrap()
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }

    #[tokio::test]
    async fn a_failed_write_restores_verified_files_and_reports_unattempted_targets() {
        let (report, contents) =
            batch_with_fault(Fault::RefuseWrite, &["a.txt", "b.txt", "c.txt"]).await;
        assert_eq!(contents, ["old", "old", "old"]);
        assert_eq!(
            reported_files(&report, "restored_or_unchanged"),
            ["b.txt", "a.txt"]
        );
        assert!(reported_files(&report, "uncertain").is_empty());
        assert_eq!(reported_files(&report, "not_attempted"), ["c.txt"]);
    }

    #[tokio::test]
    async fn a_partial_write_and_an_external_edit_are_left_for_review() {
        let files = ["a.txt", "b.txt", "c.txt"];
        let (report, contents) = batch_with_fault(Fault::PartialWrite, &files).await;
        assert_eq!(contents, ["old", "partial", "old"]);
        assert_eq!(reported_files(&report, "uncertain"), ["b.txt"]);
        assert_eq!(reported_files(&report, "restored_or_unchanged"), ["a.txt"]);

        let (report, contents) = batch_with_fault(Fault::EditEarlierFile, &files).await;
        assert_eq!(contents, ["external", "old", "old"]);
        assert_eq!(reported_files(&report, "uncertain"), ["a.txt"]);
        assert_eq!(reported_files(&report, "restored_or_unchanged"), ["b.txt"]);
    }

    #[tokio::test]
    async fn a_target_changed_after_preflight_is_not_written() {
        let (report, contents) =
            batch_with_fault(Fault::EditNextFile, &["a.txt", "b.txt", "c.txt"]).await;
        assert_eq!(contents, ["old", "external", "old"]);
        assert_eq!(reported_files(&report, "not_attempted"), ["b.txt", "c.txt"]);
        assert_eq!(reported_files(&report, "restored_or_unchanged"), ["a.txt"]);
    }

    #[tokio::test]
    async fn cancellation_during_the_last_write_restores_the_batch() {
        let (report, contents) =
            batch_with_fault(Fault::CancelDuringWrite, &["a.txt", "b.txt"]).await;
        assert_eq!(contents, ["old", "old"]);
        assert_eq!(report["error"], "cancelled");
        assert_eq!(
            reported_files(&report, "restored_or_unchanged"),
            ["b.txt", "a.txt"]
        );
        assert!(reported_files(&report, "not_attempted").is_empty());
    }

    #[tokio::test]
    async fn dropping_execute_during_a_write_still_restores_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, "old").unwrap();
        std::fs::write(&b, "old").unwrap();
        let ctx = ctx(dir.path());
        let world = Arc::new(FaultWorld::new(
            dir.path(),
            Fault::PauseDuringWrite,
            ctx.cancel.clone(),
        ));
        let tool = SearchReplaceTool::with_world(world.clone(), crate::product_dirs::test_dirs());
        {
            let execution = tool.execute(r#"{"search":"old","replace":"new"}"#, &ctx);
            tokio::pin!(execution);
            tokio::select! {
                _ = world.write_started.notified() => {}
                result = &mut execution => panic!("finished before the write was resumed: {}", result.content),
            }
        }
        world.resume_write.notify_one();
        world.restored.notified().await;
        // Wait for the worker to finish verification before removing the fixture.
        let lock = super::super::edit::edit_path_lock(&a);
        let _guard = lock.lock().await;
        assert_eq!(std::fs::read_to_string(a).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(b).unwrap(), "old");
        assert!(!ctx.cancel.is_cancelled());
    }

    #[tokio::test]
    async fn a_read_only_world_finds_the_matches_and_refuses_the_rewrite() {
        // The reason this tool waited for `walk`: with only its writes routed it
        // would find matches the world was never asked about and then fail to
        // apply them. Now the walk, the read and the refusal are all the world's.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "foo bar").unwrap();
        let tool = SearchReplaceTool::with_world(
            Arc::new(LocalFs::read_only(d.path())),
            crate::product_dirs::test_dirs(),
        );
        let r = tool
            .execute(r#"{"search":"foo","replace":"baz"}"#, &ctx(d.path()))
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(r.content.contains("read-only"), "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "foo bar",
            "the world refused; the file is untouched"
        );
    }

    #[tokio::test]
    async fn a_fenced_world_refuses_a_root_outside_it_before_walking() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("inside")).unwrap();
        std::fs::write(d.path().join("outside.txt"), "foo").unwrap();
        let tool = SearchReplaceTool::with_world(
            Arc::new(LocalFs::new(d.path().join("inside"))),
            crate::product_dirs::test_dirs(),
        );
        let r = tool
            .execute(
                r#"{"search":"foo","replace":"baz","path":".."}"#,
                &ctx(&d.path().join("inside")),
            )
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(
            r.content.contains("outside the world's root"),
            "{}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("outside.txt")).unwrap(),
            "foo"
        );
    }

    /// `$1_DONE` is read by the `regex` crate as the group name "1_DONE", which does
    /// not exist → the whole match expands to the empty string and the file is silently
    /// emptied. The tool must refuse instead of writing that.
    #[tokio::test]
    async fn regex_replacement_rejects_unknown_group_from_trailing_identifier() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("sr.txt");
        std::fs::write(&file, "SMOKE_OK\n").unwrap();
        let tool = SearchReplaceTool::with_world(
            Arc::new(LocalFs::new(d.path())),
            crate::product_dirs::test_dirs(),
        );
        let r = tool
            .execute(
                r#"{"search":"(SMOKE)_OK","replace":"$1_DONE","path":".","glob":"sr.txt","regex":true}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            r.is_error,
            "unknown group must be rejected, got: {}",
            r.content
        );
        assert!(
            r.content.contains("1_DONE"),
            "the error must name the bad reference, got: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "SMOKE_OK\n",
            "the file must be untouched when the replacement is refused"
        );
    }

    /// The validator must ACCEPT the braced form — it is the documented way to put a
    /// group next to name characters, and a bug in the reference scanner would
    /// otherwise reject it.
    #[tokio::test]
    async fn regex_replacement_accepts_braced_group() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("sr.txt");
        std::fs::write(&file, "SMOKE_OK\n").unwrap();
        let tool = SearchReplaceTool::with_world(
            Arc::new(LocalFs::new(d.path())),
            crate::product_dirs::test_dirs(),
        );
        let r = apply_reviewed(&tool,
            r#"{"search":"(SMOKE)_OK","replace":"${1}_DONE","path":".","glob":"sr.txt","regex":true}"#,
            &ctx(d.path())).await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "SMOKE_DONE\n",
            "braced group expands to the captured text"
        );
    }

    async fn apply_reviewed(tool: &SearchReplaceTool, args: &str, ctx: &ToolContext) -> ToolResult {
        let mut args: serde_json::Value = serde_json::from_str(args).unwrap();
        args["dry_run"] = json!(true);
        let preview = tool.execute(&args.to_string(), ctx).await;
        assert!(!preview.is_error, "{}", preview.content);
        args["dry_run"] = json!(false);
        args["preview_token"] = json!(token_from(&preview));
        tool.execute(&args.to_string(), ctx).await
    }

    fn token_from(result: &ToolResult) -> &str {
        result
            .content
            .lines()
            .find(|line| line.len() == 64 && line.bytes().all(|b| b.is_ascii_hexdigit()))
            .expect("preview token")
    }

    #[tokio::test]
    async fn deleting_parentheses_across_a_project_previews_instead_of_corrupting_code() {
        let d = tempfile::tempdir().unwrap();
        let original = "fn new() { Vec::new() }\n";
        for n in 0..151 {
            std::fs::write(d.path().join(format!("{n}.rs")), original).unwrap();
        }
        let result = SearchReplaceTool::default()
            .execute(
                &json!({"search":r"\(\s*\)|\(\s*/[^()]*\)","replace":"","regex":true}).to_string(),
                &ctx(d.path()),
            )
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("PREVIEW ONLY"));
        assert!(
            result.content.contains("302 replacements across 151 files"),
            "{}",
            result.content
        );
        assert!(
            result.content.contains("fn new()"),
            "show the code being damaged: {}",
            result.content
        );
        for n in 0..151 {
            assert_eq!(
                std::fs::read_to_string(d.path().join(format!("{n}.rs"))).unwrap(),
                original
            );
        }
    }

    #[tokio::test]
    async fn cross_file_syntax_deletion_requires_review_and_exact_counts() {
        for (search, replace, regex) in [
            ("()", "", false),
            (r"\(\s*\)", "", true),
            (r"(\w+)\(\)", "$1", true),
        ] {
            let d = tempfile::tempdir().unwrap();
            for file in ["a.rs", "b.rs"] {
                std::fs::write(d.path().join(file), "fn new() { Vec::new() }").unwrap();
            }
            let tool = SearchReplaceTool::default();
            let mut args = json!({"search": search, "replace":replace, "regex":regex});
            let preview = tool.execute(&args.to_string(), &ctx(d.path())).await;
            assert!(
                preview.content.contains("PREVIEW ONLY"),
                "{}",
                preview.content
            );
            args["preview_token"] = json!(token_from(&preview));
            assert!(
                tool.execute(&args.to_string(), &ctx(d.path()))
                    .await
                    .is_error,
                "counts must be explicit"
            );
            args["expected_files"] = json!(2);
            args["expected_replacements"] = json!(3);
            let refused = tool.execute(&args.to_string(), &ctx(d.path())).await;
            assert!(refused.is_error, "incorrect match count must be refused");
            for file in ["a.rs", "b.rs"] {
                assert_eq!(
                    std::fs::read_to_string(d.path().join(file)).unwrap(),
                    "fn new() { Vec::new() }"
                );
            }
            args["expected_replacements"] = json!(4);
            let applied = tool.execute(&args.to_string(), &ctx(d.path())).await;
            assert!(!applied.is_error, "{}", applied.content);
            assert!(applied.content.contains("4 replacements across 2 files"));
        }
    }

    #[tokio::test]
    async fn small_regex_cleanup_does_not_require_a_preview() {
        let d = tempfile::tempdir().unwrap();
        for file in ["a.rs", "b.rs"] {
            std::fs::write(d.path().join(file), "fn new() {}  \n").unwrap();
        }
        let result = SearchReplaceTool::default().execute(
            &json!({"search":r"(?m) +$", "replace":"", "regex":true, "glob":"*.rs", "expected_files":2, "expected_replacements":2}).to_string(), &ctx(d.path())
        ).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.starts_with("Replaced"), "{}", result.content);
        for file in ["a.rs", "b.rs"] {
            assert_eq!(
                std::fs::read_to_string(d.path().join(file)).unwrap(),
                "fn new() {}\n"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_and_a_link_to_it_are_changed_once() {
        let d = tempfile::tempdir().unwrap();
        for (file, link) in [("AGENTS.md", "CLAUDE.md"), ("b.md", "a.md")] {
            std::fs::write(d.path().join(file), "term, term\n").unwrap();
            std::os::unix::fs::symlink(file, d.path().join(link)).unwrap();
        }
        let args = json!({"search": "term", "replace": "a term", "glob": "*.md"});
        let result = SearchReplaceTool::default()
            .execute(&args.to_string(), &ctx(d.path()))
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(
            result.content.contains("4 replacements across 2 files"),
            "{}",
            result.content
        );
        for (file, link) in [("AGENTS.md", "CLAUDE.md"), ("b.md", "a.md")] {
            let text = std::fs::read_to_string(d.path().join(file)).unwrap();
            assert_eq!(text, "a term, a term\n");
            let link = std::fs::symlink_metadata(d.path().join(link)).unwrap();
            assert!(link.file_type().is_symlink());
        }
    }

    #[tokio::test]
    async fn broad_literal_replacements_require_a_preview_too() {
        for (files, content) in [(21, "foo".to_owned()), (1, "foo ".repeat(1001))] {
            let d = tempfile::tempdir().unwrap();
            for n in 0..files {
                std::fs::write(d.path().join(format!("{n}.txt")), &content).unwrap();
            }
            let result = SearchReplaceTool::default()
                .execute(r#"{"search":"foo","replace":"bar"}"#, &ctx(d.path()))
                .await;
            assert!(
                result.content.contains("PREVIEW ONLY"),
                "{}",
                result.content
            );
            for n in 0..files {
                assert_eq!(
                    std::fs::read_to_string(d.path().join(format!("{n}.txt"))).unwrap(),
                    content
                );
            }
        }
    }

    #[tokio::test]
    async fn stale_previews_refuse_every_write_including_newly_matching_files() {
        for change in ["content", "new_file", "arguments", "all_matches_removed"] {
            let d = tempfile::tempdir().unwrap();
            let file = d.path().join("a.txt");
            std::fs::write(&file, "foo").unwrap();
            let tool = SearchReplaceTool::default();
            let mut args = json!({"search":"foo","replace":"bar","dry_run":true});
            let preview = tool.execute(&args.to_string(), &ctx(d.path())).await;
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "foo");
            args["preview_token"] = json!(token_from(&preview));
            args["dry_run"] = json!(false);
            match change {
                "content" => std::fs::write(&file, "foo changed").unwrap(),
                "new_file" => std::fs::write(d.path().join("b.txt"), "foo").unwrap(),
                "all_matches_removed" => std::fs::write(&file, "unrelated content").unwrap(),
                _ => args["replace"] = json!("baz"),
            }
            let before = std::fs::read_to_string(&file).unwrap();
            let result = tool.execute(&args.to_string(), &ctx(d.path())).await;
            assert!(result.is_error, "{change}: {}", result.content);
            assert!(
                result.content.contains("No files written"),
                "{}",
                result.content
            );
            let expected = match change {
                "content" => "a.txt (modified)",
                "new_file" => "b.txt (now matches)",
                "all_matches_removed" => "a.txt (no longer matches)",
                _ => "arguments differ from the preview this token came from (replace)",
            };
            assert!(
                result.content.contains(expected),
                "{change}: the refusal must name its cause, got: {}",
                result.content
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
            // Refresh must work with stale apply parameters still attached.
            args["dry_run"] = json!(true);
            args["expected_files"] = json!(999);
            args["expected_replacements"] = json!(999);
            let refreshed = tool.execute(&args.to_string(), &ctx(d.path())).await;
            assert!(!refreshed.is_error, "{change}: {}", refreshed.content);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
            if change == "new_file" {
                assert_eq!(
                    std::fs::read_to_string(d.path().join("b.txt")).unwrap(),
                    "foo"
                );
            }
        }
    }

    /// Several previews of one file, then all applied: the first lands, the
    /// rest are refused with the file named and the one-at-a-time remedy.
    #[tokio::test]
    async fn previews_of_one_file_made_stale_by_an_earlier_apply_name_the_file() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("a.txt");
        std::fs::write(&file, "one two three").unwrap();
        let tool = SearchReplaceTool::default();
        let mut pending = Vec::new();
        for (search, replace) in [("one", "1"), ("two", "2"), ("three", "3")] {
            let mut args = json!({"search":search,"replace":replace,"dry_run":true});
            let preview = tool.execute(&args.to_string(), &ctx(d.path())).await;
            args["preview_token"] = json!(token_from(&preview));
            args["dry_run"] = json!(false);
            pending.push(args);
        }
        let first = tool.execute(&pending[0].to_string(), &ctx(d.path())).await;
        assert!(!first.is_error, "{}", first.content);
        for args in &pending[1..] {
            let refused = tool.execute(&args.to_string(), &ctx(d.path())).await;
            assert!(refused.is_error, "{}", refused.content);
            for part in [
                "target files changed since the preview",
                "a.txt (modified)",
                "one at a time",
                "edit_file",
            ] {
                assert!(
                    refused.content.contains(part),
                    "missing {part:?}: {}",
                    refused.content
                );
            }
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "1 two three");
    }

    /// Applying with the reviewed counts, as the description asks, must not
    /// hide the cause: a changed file usually changes the counts too.
    #[tokio::test]
    async fn a_stale_token_names_the_file_even_when_the_counts_also_changed() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("a.txt");
        std::fs::write(&file, "foo").unwrap();
        let tool = SearchReplaceTool::default();
        let mut args = json!({"search":"foo","replace":"bar","dry_run":true});
        let preview = tool.execute(&args.to_string(), &ctx(d.path())).await;
        args["preview_token"] = json!(token_from(&preview));
        args["dry_run"] = json!(false);
        args["expected_files"] = json!(1);
        args["expected_replacements"] = json!(1);
        std::fs::write(&file, "foo foo").unwrap();
        let refused = tool.execute(&args.to_string(), &ctx(d.path())).await;
        assert!(refused.is_error);
        assert!(
            refused.content.contains("a.txt (modified)"),
            "{}",
            refused.content
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "foo foo");
    }

    /// A token whose record has been pushed out by newer previews is not
    /// blamed on another session.
    #[tokio::test]
    async fn a_forgotten_preview_is_not_called_foreign() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("a.txt");
        std::fs::write(&file, "foo").unwrap();
        let tool = SearchReplaceTool::default();
        let mut first = json!({"search":"foo","replace":"bar","dry_run":true});
        let preview = tool.execute(&first.to_string(), &ctx(d.path())).await;
        first["preview_token"] = json!(token_from(&preview));
        first["dry_run"] = json!(false);
        for n in 0..REMEMBERED_PREVIEWS {
            let newer = json!({"search":"foo","replace":format!("bar{n}"),"dry_run":true});
            assert!(
                !tool
                    .execute(&newer.to_string(), &ctx(d.path()))
                    .await
                    .is_error
            );
        }
        std::fs::write(&file, "foo changed").unwrap();
        let refused = tool.execute(&first.to_string(), &ctx(d.path())).await;
        assert!(refused.is_error);
        assert!(
            refused.content.contains("only the last 32 previews"),
            "{}",
            refused.content
        );
        assert!(
            !refused.content.contains("did not issue"),
            "{}",
            refused.content
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "foo changed");
    }

    /// A token this tool never issued is still refused, and says it cannot
    /// name the cause rather than guessing one.
    #[tokio::test]
    async fn an_unknown_token_is_refused_without_a_guessed_cause() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "foo").unwrap();
        let refused = SearchReplaceTool::default()
            .execute(
                &json!({"search":"foo","replace":"bar","preview_token":"0".repeat(64)}).to_string(),
                &ctx(d.path()),
            )
            .await;
        assert!(refused.is_error);
        assert!(
            refused.content.contains("no record of its preview is kept"),
            "{}",
            refused.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "foo"
        );
    }

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            working_dir: dir.to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    #[tokio::test]
    async fn file_diffs_never_carry_a_sensitive_file() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        std::fs::write(root.join("key.pem"), "foo").unwrap();
        std::fs::write(root.join("a.txt"), "foo").unwrap();
        let edits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = edits.clone();
        let mut context = ctx(&root);
        context.progress = context.progress.with_file_edits(Arc::new(move |edit| {
            captured.lock().unwrap().push(edit);
        }));
        let r = SearchReplaceTool::default()
            .execute(r#"{"search":"foo","replace":"bar"}"#, &context)
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(root.join("key.pem")).unwrap(),
            "bar"
        );
        let edits = edits.lock().unwrap();
        assert_eq!(edits.len(), 1, "{edits:?}");
        assert_eq!(edits[0].path, root.join("a.txt"));
        assert_eq!(edits[0].after, "bar");
    }

    #[tokio::test]
    async fn literal_replace_across_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "foo bar foo").unwrap();
        std::fs::write(d.path().join("b.txt"), "no match here").unwrap();
        std::fs::write(d.path().join("c.txt"), "foo").unwrap();
        let r = SearchReplaceTool::default()
            .execute(r#"{"search":"foo","replace":"baz"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("3 replacements across 2 files"),
            "{}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "baz bar baz"
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("c.txt")).unwrap(),
            "baz"
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("b.txt")).unwrap(),
            "no match here"
        );
    }

    #[tokio::test]
    async fn a_relative_glob_stays_inside_the_named_tree_after_the_walk_resolves_its_root() {
        let d = tempfile::tempdir().unwrap();
        let files = [
            "src/a.ts",
            "src/deep/b.ts",
            "src/skip.js",
            "src2/c.ts",
            "lib/src/d.ts",
        ];
        for fs in [LocalFs::unfenced(), LocalFs::new(d.path())] {
            for name in files {
                let path = d.path().join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "before\r\n").unwrap();
            }
            let tool =
                SearchReplaceTool::with_world(Arc::new(fs), crate::product_dirs::test_dirs());
            let result = tool
                .execute(
                    r#"{"search":"before","replace":"after","glob":"src/**/*.ts"}"#,
                    &ctx(d.path()),
                )
                .await;
            assert!(!result.is_error, "{}", result.content);
            for (i, name) in files.iter().enumerate() {
                let expected = if i < 2 { "after\r\n" } else { "before\r\n" };
                assert_eq!(
                    std::fs::read_to_string(d.path().join(name)).unwrap(),
                    expected,
                    "{name}: {}",
                    result.content
                );
            }
        }
    }

    #[tokio::test]
    async fn glob_scopes_by_extension() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("keep.md"), "color").unwrap();
        std::fs::write(d.path().join("x.css"), "color").unwrap();
        let r = SearchReplaceTool::default()
            .execute(
                r#"{"search":"color","replace":"colour","glob":"*.css"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("x.css")).unwrap(),
            "colour"
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("keep.md")).unwrap(),
            "color",
            "md untouched"
        );
    }

    #[tokio::test]
    async fn literal_multiline_matches_crlf_file_and_preserves_crlf() {
        // A literal multi-line search whose break is `\n` (what read_file shows the
        // model) must still match a CRLF file, and the file must stay CRLF.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "alpha\r\nbeta\r\n").unwrap();
        let r = SearchReplaceTool::default()
            .execute(
                r#"{"search":"alpha\nbeta","replace":"ALPHA\nbeta"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "ALPHA\r\nbeta\r\n"
        );
    }

    #[tokio::test]
    async fn literal_match_writes_verbatim_no_crlf_injection() {
        // Mostly-LF file with one stray CRLF line. A literal multi-line replace of an LF
        // region must match it verbatim and NOT force the result to CRLF.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("m.txt"), "head\r\nfoo\nbar\n").unwrap();
        let r = SearchReplaceTool::default()
            .execute(
                r#"{"search":"foo\nbar","replace":"foo\nBAR"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("m.txt")).unwrap(),
            "head\r\nfoo\nBAR\n"
        );
    }

    #[tokio::test]
    async fn empty_search_is_rejected() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "abc").unwrap();
        let r = SearchReplaceTool::default()
            .execute(r#"{"search":"","replace":"X"}"#, &ctx(d.path()))
            .await;
        assert!(
            r.is_error,
            "empty search must be refused (would corrupt every file): {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "abc",
            "unchanged"
        );
    }

    #[tokio::test]
    async fn literal_replace_does_not_expand_dollar_groups() {
        // Literal mode must treat `$1` in the replacement verbatim (not a capture ref).
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "key=val").unwrap();
        let r = SearchReplaceTool::default()
            .execute(r#"{"search":"val","replace":"$1x"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "key=$1x"
        );
    }

    #[tokio::test]
    async fn regex_with_capture_groups() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("v.rs"), "let v1 = 1; let v2 = 2;").unwrap();
        let r = apply_reviewed(
            &SearchReplaceTool::default(),
            r#"{"search":"v(\\d)","replace":"w$1","regex":true}"#,
            &ctx(d.path()),
        )
        .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("v.rs")).unwrap(),
            "let w1 = 1; let w2 = 2;"
        );
    }

    #[tokio::test]
    async fn literal_does_not_treat_search_as_regex() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "a.b a_b axb").unwrap();
        // "a.b" literal must match only "a.b", not "axb" (which `.` would match in regex).
        let r = SearchReplaceTool::default()
            .execute(r#"{"search":"a.b","replace":"Z"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "Z a_b axb"
        );
    }

    #[tokio::test]
    async fn no_matches_reports_and_is_not_error() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "nothing").unwrap();
        let r = SearchReplaceTool::default()
            .execute(r#"{"search":"zzz","replace":"x"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("No matches"), "{}", r.content);
    }

    #[tokio::test]
    async fn invalid_regex_errors() {
        let d = tempfile::tempdir().unwrap();
        let r = SearchReplaceTool::default()
            .execute(
                r#"{"search":"(unclosed","replace":"x","regex":true}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(r.is_error);
        assert!(r.content.contains("invalid regex"), "{}", r.content);
    }

    #[tokio::test]
    async fn skips_skip_dirs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("target")).unwrap();
        std::fs::write(d.path().join("target/gen.rs"), "foo").unwrap();
        std::fs::write(d.path().join("src.rs"), "foo").unwrap();
        let r = SearchReplaceTool::default()
            .execute(r#"{"search":"foo","replace":"bar"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("src.rs")).unwrap(),
            "bar"
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("target/gen.rs")).unwrap(),
            "foo",
            "target/ skipped"
        );
        // Or a rename looks complete that is not.
        assert!(
            r.content.contains(": target. To search one"),
            "{}",
            r.content
        );
    }

    #[test]
    fn risk_is_risky() {
        assert_eq!(SearchReplaceTool::default().risk("{}"), RiskLevel::Risky);
    }

    /// Files of a Windows project: nothing about their line ends changes but what was asked.
    #[tokio::test]
    async fn a_regex_works_on_the_lines_of_a_crlf_file() {
        for (search, replace, after) in [
            (";$", "", "let a = 1\r\n// note\r\nlet b = 2\r\n"),
            ("^// .*", "//", "let a = 1;\r\n//\r\nlet b = 2;\r\n"),
            (r"// note\n", "", "let a = 1;\r\nlet b = 2;\r\n"),
            (
                "^(// note)$",
                "$1\n// more",
                "let a = 1;\r\n// note\r\n// more\r\nlet b = 2;\r\n",
            ),
            (r"// note\r\n", "", "let a = 1;\r\nlet b = 2;\r\n"),
        ] {
            let d = tempfile::tempdir().unwrap();
            let file = d.path().join("a.js");
            std::fs::write(&file, "let a = 1;\r\n// note\r\nlet b = 2;\r\n").unwrap();
            let args = json!({"search": search, "replace": replace, "regex": true}).to_string();
            let r = SearchReplaceTool::default()
                .execute(&args, &ctx(d.path()))
                .await;
            assert!(!r.is_error, "{}", r.content);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), after, "{search}");
        }
    }

    /// A rename has to reach them too, and must not turn them into another encoding.
    #[tokio::test]
    async fn gbk_files_are_replaced_in_their_own_encoding_and_others_are_named() {
        let d = tempfile::tempdir().unwrap();
        let gbk = |text: &str| encoding_rs::GBK.encode(text).0.into_owned();
        std::fs::write(d.path().join("old.c"), gbk("foo(); // 计数\n")).unwrap();
        std::fs::write(d.path().join("new.c"), "foo(); // 计数\n").unwrap();
        std::fs::write(d.path().join("latin.unknown"), b"foo caf\xe9 \xff\n").unwrap();
        std::fs::write(d.path().join("binary.bin"), b"foo\0\xff\n").unwrap();
        // An archive of text files: nothing in it that is not UTF-8.
        std::fs::write(d.path().join("texts.tar"), b"a.c\0\0\0foo(\n").unwrap();
        let r = SearchReplaceTool::default()
            .execute(r#"{"search":"foo(","replace":"求和("}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("2 replacements across 2 files"),
            "{}",
            r.content
        );
        assert_eq!(
            std::fs::read(d.path().join("old.c")).unwrap(),
            gbk("求和(); // 计数\n")
        );
        assert_eq!(
            std::fs::read(d.path().join("new.c")).unwrap(),
            "求和(); // 计数\n".as_bytes()
        );
        assert_eq!(
            std::fs::read(d.path().join("texts.tar")).unwrap(),
            b"a.c\0\0\0foo(\n"
        );
        assert!(
            r.content.contains("neither UTF-8 nor GBK text: 1 files"),
            "{}",
            r.content
        );
        assert!(r.content.contains("latin.unknown"), "{}", r.content);
    }
}
