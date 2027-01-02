//! `grep` — regex content search under a directory, gitignore-aware. Read-only ⇒
//! always `Safe`. Smart-case (case-insensitive unless the pattern has an uppercase
//! letter); an invalid regex falls back to a literal search, and says so. Build/VCS/cache dirs and
//! `.log` files are skipped. Neutral core — the production graph/semantic annotations
//! are dropped.

use super::read::lenient_usize;
use super::sensitive_path::is_credential_path;
use super::{err, not_found_hint, ok, resolve_path};
use crate::world::{FileSystem, LocalFs, SearchLine, SearchQuery, SHOWN_LINE_CHARS};
use async_trait::async_trait;
use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
use grep::regex::RegexMatcherBuilder;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

const DEFAULT_MAX_RESULTS: usize = 50;
const DEFAULT_CONTEXT: usize = 3;
const MAX_CONTEXT: usize = 10;
/// Past this many matches a search that asked for no context gets none. It is
/// finding out where to look; the lines around every match were two thirds of
/// what such a search sent, most of them in files nobody opened afterwards.
const CONTEXT_MATCHES: usize = 30;
/// Past this many bytes the context gives way, never a match. A broad search with a
/// wide context was 20 to 35 KB, read again with every later request, to find the one
/// or two places that were then opened.
const CONTEXT_BYTES: usize = 8 * 1024;
/// Hard upper cap on `max_results` — bounds the in-memory result buffer even if a
/// caller sends an enormous value.
const MAX_RESULTS_CAP: usize = 10_000;

pub struct GrepTool {
    /// Where the tree being searched lives. The walk and the per-file search
    /// are the world's ([`FileSystem::search`]); the pattern, the caps, what to
    /// skip and how a hit is shown stay here.
    world: Arc<dyn FileSystem>,
    /// Where the product keeps its data: our own per-project dir is skipped
    /// in walks (plugin clones, artifacts, team worktrees).
    dirs: crate::ProductDirs,
    options: crate::world::WalkOptions,
}

#[cfg(test)]
impl Default for GrepTool {
    fn default() -> Self {
        Self::new(crate::product_dirs::test_dirs())
    }
}

impl GrepTool {
    /// Work on this machine's disk.
    pub fn new(dirs: crate::ProductDirs) -> Self {
        Self::with_world(Arc::new(LocalFs::unfenced()), dirs)
    }

    /// Search `world` instead of this machine's disk.
    pub fn with_world(world: Arc<dyn FileSystem>, dirs: crate::ProductDirs) -> Self {
        Self {
            world,
            dirs,
            options: Default::default(),
        }
    }
    pub fn with_options(mut self, options: crate::world::WalkOptions) -> Self {
        self.options = options.bounded();
        self
    }
}

#[derive(Deserialize)]
struct Args {
    #[serde(flatten)]
    discovery: super::SearchOverrides,
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default, alias = "include")]
    glob: Option<String>,
    #[serde(default, deserialize_with = "lenient_usize")]
    max_results: Option<usize>,
    #[serde(default, deserialize_with = "lenient_usize")]
    context: Option<usize>,
    /// What this tool has no parameter for: said, or the model takes the result for
    /// what it asked.
    #[serde(flatten)]
    unknown: serde_json::Map<String, serde_json::Value>,
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }
    fn description(&self) -> &str {
        "Search file contents by regular expression, skipping ignored files, build directories \
         and .log files. Use it to locate code, then read that window with `read_file`. \
         Case-insensitive unless the pattern has an uppercase letter. A pattern matches within \
         one line unless it contains `\\n` or `[\\s\\S]`. An empty result under these filters \
         does not prove absence: retry within the same path, not in parent directories or the \
         whole disk. Results are grouped by file: its path on a line of its own, then \
         `line:text` for a match and `-text` for the context around it."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "respect_gitignore": { "type": "boolean", "description": "false also searches ignored and build content" },
                "include_hidden": { "type": "boolean" },
                "follow_symlinks": { "type": "boolean" },
                "pattern": { "type": "string" },
                "path": { "type": "string", "description": "Default: the working directory" },
                "glob": { "type": "string", "description": "e.g. \"*.{ts,tsx}\"; start with ! to exclude; separate several with commas" },
                "max_results": { "type": "integer", "description": "Default 50" },
                "context": { "type": "integer", "description": "Lines around each match, max 10. Default 3, or 0 past 30 matches; narrowed when the result gets long" }
            },
            "required": ["pattern"]
        })
    }
    /// No side effects — a pure read. Makes it `parallel_safe` (concurrent
    /// execution) and allowed in plan mode.
    fn read_only_hint(&self) -> bool {
        true
    }
    // read-only → risk() defaults to Safe.
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let a: Args = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => {
                return err(format!(
                    "grep: invalid arguments: {e}. Expected {{\"pattern\":\"<regex>\"}}."
                ))
            }
        };
        if ctx.cancel.is_cancelled() {
            return err("grep: cancelled before completion.");
        }
        let options = a.discovery.resolve(&self.options, ctx);
        let raw = a.path.clone().unwrap_or_else(|| ".".to_string());
        let root = resolve_path(&raw, &ctx.working_dir);
        let scope = crate::pathnorm::to_display(&root);
        let timeout_secs = options.timeout_secs;
        let timeout_hint = options.filter_hint(&scope);
        let scan_cancel = ctx.cancel.child_token();
        let _stop_scan = scan_cancel.clone().drop_guard();
        let search = async {
            let walks_a_dir = match self.world.info(&root).await {
                Ok(m) if m.exists => m.is_dir,
                // Denied is not missing — see the same note in `read`.
                Err(e) => return err(format!("grep: {e}")),
                _ => {
                    return err(format!(
                        "grep: path not found: {}{}",
                        crate::pathnorm::to_display(&root),
                        not_found_hint(&root, &ctx.working_dir).await
                    ))
                }
            };
            let max = a
                .max_results
                .unwrap_or(DEFAULT_MAX_RESULTS)
                .clamp(1, MAX_RESULTS_CAP);
            let context = a.context.unwrap_or(DEFAULT_CONTEXT).min(MAX_CONTEXT);

            // Smart-case + literal fallback. The decision is made here and the world
            // gets a final pattern: what counts as a regex is the caller's, not a
            // property of where the files live.
            let mut notes = Vec::new();
            let mut case_insensitive = !has_uppercase_literal(&a.pattern);
            let compile = |pattern: &str, case_insensitive| {
                RegexMatcherBuilder::new()
                    .case_insensitive(case_insensitive)
                    .build(pattern)
            };
            let pattern = match compile(&a.pattern, case_insensitive) {
                Ok(_) => a.pattern.clone(),
                Err(invalid) => {
                    let literal = regex::escape(&a.pattern);
                    case_insensitive = !a.pattern.chars().any(char::is_uppercase);
                    if let Err(e) = compile(&literal, case_insensitive) {
                        return err(format!("grep: invalid pattern '{}': {e}", a.pattern));
                    }
                    // The last line of the error says what is wrong, the ones before
                    // it draw where.
                    let invalid = invalid.to_string();
                    let why = invalid.lines().last().unwrap_or_default();
                    notes.push(format!(
                        "[The pattern is not a valid regular expression ({}), so it was \
                         searched for as literal text.]",
                        why.trim_start_matches("error: ")
                    ));
                    literal
                }
            };
            if !a.unknown.is_empty() {
                let names: Vec<_> = a.unknown.keys().map(String::as_str).collect();
                notes.push(format!(
                    "[Not supported by grep and ignored: {}.]",
                    names.join(", ")
                ));
            }
            let notes: String = notes.iter().map(|note| format!("{note}\n")).collect();

            // A credential store in the user tree (`config.toml` with its api keys,
            // `auth.toml`, …) is searched only when the call names it — and then the
            // sensitive-path gate has already asked. A walk that merely passes through
            // the home must not read it: `grep api_key ~/.atomcode` would otherwise
            // hand over what `read_file ~/.atomcode/config.toml` asks about. Resolved
            // on the first file the walk meets, on the walker's own thread.
            let sensitive = super::sensitive_path::SensitivePaths::of(&self.dirs);
            let explicitly_sensitive = sensitive
                .references_in(
                    &json!({ "path": root }).to_string(),
                    &ctx.working_dir,
                    &*self.world,
                )
                .await;
            let mut named_roots = vec![root.clone()];
            if let Ok(real) = self.world.canonicalize(&root).await {
                named_roots.push(real);
            }
            let wanted = match a.glob.as_deref().filter(|_| walks_a_dir) {
                Some(globs) => {
                    let mut bases = named_roots.clone();
                    bases.push(ctx.working_dir.clone());
                    bases.extend(self.world.canonicalize(&ctx.working_dir).await.ok());
                    match super::glob::FileFilter::new(globs, bases) {
                        Ok(filter) => Some(filter),
                        Err(e) => return err(format!("grep: invalid glob '{globs}': {e}")),
                    }
                }
                None => None,
            };
            let credential_homes = std::sync::OnceLock::new();
            let user_dir = self.dirs.user().to_path_buf();
            let passed_over = crate::pathutil::PassedOver::default();
            let respect_ignored_logs = options.respect_gitignore && walks_a_dir;
            let query = SearchQuery {
                pattern,
                case_insensitive,
                context,
                max_matches: max,
                cancel: scan_cancel.clone(),
                walk: options.clone(),
                skip_dir: passed_over.noting(crate::pathutil::search_skip_dir_for(
                    &self.dirs,
                    options.respect_gitignore,
                )),
                skip_file: Arc::new(move |path: &std::path::Path| {
                    wanted
                        .as_ref()
                        .is_some_and(|wanted| !wanted.lets_through(path))
                        || (respect_ignored_logs
                            && path
                                .extension()
                                .map(|x| x.eq_ignore_ascii_case("log"))
                                .unwrap_or(false))
                        || (walks_a_dir
                            && sensitive.references_path(path)
                            && !(explicitly_sensitive
                                && named_roots.iter().any(|root| path.starts_with(root))))
                        || (walks_a_dir
                            && credential_homes
                                .get_or_init(|| home_spellings(&user_dir))
                                .iter()
                                .any(|home| is_credential_path(path, home)))
                }),
            };
            let mut shown_from = vec![ctx.working_dir.clone()];
            shown_from.extend(self.world.canonicalize(&ctx.working_dir).await.ok());
            let base = ctx.working_dir.clone();
            let display_path = raw.clone();
            let shown_pattern = a.pattern.clone();
            let searched = self.world.search(&root, &query).await;
            // The walk gives back what it had when it saw the stop, which is not an
            // answer to what was asked: a "no matches" from a search that was cut
            // short reads to the model as a fact about the tree. Said the way `bash`
            // says it.
            if ctx.cancel.is_cancelled() {
                return err("grep: cancelled before completion.".to_string());
            }
            let passed_over = match &searched {
                Ok(result) if !result.scan.stopped_early() => passed_over.note(&shown_from),
                _ => String::new(),
            };
            match searched {
                Ok(result) if result.lines.is_empty() => ok(format!(
                    "{} for '{shown_pattern}' in {display_path} ({} files searched)\n{notes}{}{passed_over}\n{}",
                    if result.scan.incomplete() {
                        "No matches collected in the scanned portion"
                    } else {
                        "No matches found under the active filters"
                    },
                    result.files_searched,
                    result.scan.summary(),
                    options.filter_hint(&scope)
                )),
                Ok(mut result) => {
                    let bare = a.context.is_none() && result.matches > CONTEXT_MATCHES;
                    if bare {
                        result
                            .lines
                            .retain(|row| matches!(row, SearchLine::Match { .. }));
                    }
                    // Cap on the real MATCH count — not total output rows, which also include
                    // context + `--` separators (that over-reported "capped" with any context).
                    let capped = result.matches >= max;
                    let mut out = render_search_lines(&result.lines, &base);
                    let mut around = if bare { 0 } else { context };
                    while out.len() > CONTEXT_BYTES && around > 0 {
                        around -= 1;
                        result.lines = narrow_context(&result.lines, around as u64);
                        out = render_search_lines(&result.lines, &base);
                    }
                    if capped {
                        out.push_str(&format!(
                            "\n\n[Results capped at {max} matches; there may be more]"
                        ));
                    }
                    if bare {
                        out.push_str("\n\n[Matching lines only; pass `context` to see around them]");
                    } else if around < context {
                        out.push_str(&format!(
                            "\n\n[Every match is here, with {around} lines around each instead of \
                             {context}: the result was too long. `read_file` the place you need, \
                             or search for less at once.]"
                        ));
                    }
                    out.push_str(&format!("\n{notes}{}{passed_over}", result.scan.summary()));
                    ok(out)
                }
                Err(e) => err(format!("grep: {e}")),
            }
        };
        super::search_with_activity(&scope, &ctx.progress, async {
            tokio::select! {
                biased;
                _ = ctx.cancel.cancelled() => err("grep: cancelled before completion."),
                result = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), search) => {
                    result.unwrap_or_else(|_| err(format!(
                        "grep: search timed out after {timeout_secs}s in {scope}; scan incomplete. Narrow the path. {timeout_hint}"
                    )))
                }
            }
        }).await
    }
}

/// Whether the pattern asks for an uppercase letter. The letter of an escape (`\S`,
/// `\B`, `\p{Lu}`) and the name of a group are not asked for.
fn has_uppercase_literal(pattern: &str) -> bool {
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        let named = match c {
            '\\' => {
                let class = rest.starts_with(['p', 'P', 'x', 'u', 'U']);
                rest = rest
                    .get(rest.chars().next().map_or(0, char::len_utf8)..)
                    .unwrap_or("");
                (class && rest.starts_with('{')).then_some('}')
            }
            '(' if rest.starts_with("?P<") || rest.starts_with("?<") => Some('>'),
            c if c.is_uppercase() => return true,
            _ => None,
        };
        if let Some(end) = named.and_then(|end| rest.find(end)) {
            rest = &rest[end..];
        }
    }
    false
}

/// The user tree as a walk may spell it: as handed in, and canonical when
/// that differs — a fenced world walks the canonical path.
fn home_spellings(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let home = home.to_path_buf();
    let canonical = home.canonicalize().ok().filter(|real| *real != home);
    std::iter::once(home).chain(canonical).collect()
}

/// The same rows with at most `context` lines on either side of a match.
fn narrow_context(lines: &[SearchLine], context: u64) -> Vec<SearchLine> {
    let mut matched: std::collections::HashMap<&std::path::Path, Vec<u64>> = Default::default();
    for row in lines {
        if let SearchLine::Match { path, line, .. } = row {
            matched.entry(path).or_default().push(*line);
        }
    }
    let near = |path: &std::path::Path, line: u64| {
        matched.get(path).is_some_and(|at| {
            let after = at.partition_point(|m| *m < line);
            at.get(after).is_some_and(|m| m - line <= context)
                || (after > 0 && line - at[after - 1] <= context)
        })
    };
    let mut kept = Vec::new();
    let mut last: Option<(&std::path::Path, u64)> = None;
    for row in lines {
        let (path, line) = match row {
            SearchLine::Match { path, line, .. } => (path.as_path(), *line),
            SearchLine::Context { path, line, .. } if near(path, *line) => (path.as_path(), *line),
            _ => continue,
        };
        if context > 0 && last.is_some_and(|(file, above)| file == path && above + 1 < line) {
            kept.push(SearchLine::Break);
        }
        last = Some((path, line));
        kept.push(row.clone());
    }
    kept
}

/// The rows under the file they are in, as `rg --heading` shows them: the path once,
/// then `num:content` for a match and `-content` for context, `--` between groups
/// apart in one file and an empty line between files. With the path on every row it
/// was a third of what a search sent to the model. Context has no number of its own:
/// it is counted from the match beside it.
fn render_search_lines(lines: &[SearchLine], base: &std::path::Path) -> String {
    let mut rows = Vec::with_capacity(lines.len());
    let mut file: Option<&std::path::Path> = None;
    let mut apart = false;
    for row in lines {
        let (path, mark, text) = match row {
            SearchLine::Match { path, line, text } => (path, format!("{line}:"), text),
            SearchLine::Context { path, text, .. } => (path, "-".to_string(), text),
            SearchLine::Break => {
                apart = true;
                continue;
            }
        };
        if file != Some(path.as_path()) {
            if file.is_some() {
                rows.push(String::new());
            }
            rows.push(crate::pathnorm::to_display(
                path.strip_prefix(base).unwrap_or(path),
            ));
            file = Some(path);
        } else if apart {
            rows.push("--".to_string());
        }
        apart = false;
        rows.push(format!("{mark}{}", render_line(text)));
    }
    rows.join("\n")
}

/// Render a raw line (bytes from the searcher) for display: strip the trailing line
/// ending, lossily decode, and truncate an over-long (e.g. minified) line.
fn render_line(bytes: &[u8]) -> String {
    let cow = String::from_utf8_lossy(bytes);
    let line = cow.strip_suffix('\n').unwrap_or(&cow);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.chars().count() > SHOWN_LINE_CHARS {
        line.chars().take(SHOWN_LINE_CHARS).collect::<String>() + "…"
    } else {
        line.to_string()
    }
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

    /// A stopped turn's search does not answer out of what it had.
    ///
    /// The walk is synchronous on the blocking pool, so nothing but the walk
    /// itself can observe a stop: before it looked, `grep` over a big tree kept
    /// the turn (and the screen's 正在停止) up for as long as the tree took, and
    /// then answered as though nothing had happened.
    #[tokio::test]
    async fn a_stopped_search_is_refused_rather_than_answered_from_half_a_tree() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("a.rs"),
            "let TODO = 1;
",
        )
        .unwrap();
        let mut ctx = ctx(d.path());
        ctx.cancel = CancellationToken::new();
        ctx.cancel.cancel();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"TODO","path":"."}"#, &ctx)
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(r.content.contains("cancelled"), "{}", r.content);
    }

    #[tokio::test]
    async fn finds_matches_with_line_numbers() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("a.rs"),
            "fn main() {\n    let TODO = 1;\n    other();\n}\n",
        )
        .unwrap();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"TODO","path":"."}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content
                .starts_with("a.rs\n-fn main() {\n2:    let TODO = 1;\n"),
            "{}",
            r.content
        );
    }

    /// The real-world shape (a Windows user, 2026-08-05): a Gradle project whose `app/` has no
    /// `src/`. The model grepped `app/src`, got a bare "path not found", and spent the next
    /// three turns guessing deeper paths. The error must name where the tree actually stops.
    #[tokio::test]
    async fn missing_path_error_carries_the_nearest_existing_ancestor() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("app")).unwrap();
        std::fs::write(d.path().join("app/build.gradle"), "").unwrap();
        let r = GrepTool::default()
            .execute(
                r#"{"pattern":"Serial","path":"app/src/main/java"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(
            r.content.contains("Nearest existing directory"),
            "{}",
            r.content
        );
        assert!(r.content.contains("build.gradle"), "{}", r.content);
    }

    // Issue #722 parity (v2): weak models send max_results/context as a string ("50")
    // or float (50.0 / "3.0") instead of an integer; the args must still deserialize.
    #[test]
    fn args_accept_lenient_numeric_max_results_and_context() {
        let a: Args = serde_json::from_str(r#"{"pattern":"x","max_results":"50","context":3.0}"#)
            .expect("string max_results + float context must deserialize");
        assert_eq!(a.max_results, Some(50));
        assert_eq!(a.context, Some(3));

        let b: Args = serde_json::from_str(r#"{"pattern":"x","max_results":"50.0"}"#)
            .expect("float-string max_results must deserialize");
        assert_eq!(b.max_results, Some(50));
    }

    #[tokio::test]
    async fn smart_case_is_insensitive_for_lowercase_pattern() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "Hello World\n").unwrap();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"hello"}"#, &ctx(d.path()))
            .await;
        assert!(r.content.contains("a.txt\n1:"), "{}", r.content);
    }

    #[tokio::test]
    async fn zero_matches_is_success() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "nothing here\n").unwrap();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"absent_xyz"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "zero matches must be a success: {}", r.content);
        assert!(r.content.contains("No matches found"), "{}", r.content);
    }

    #[tokio::test]
    async fn invalid_regex_falls_back_to_literal() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "value = foo(bar)\n").unwrap();
        // "foo(bar" is an invalid regex (unbalanced paren) → literal fallback finds it.
        let r = GrepTool::default()
            .execute(r#"{"pattern":"foo(bar"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("a.txt\n1:"), "{}", r.content);
    }

    #[tokio::test]
    async fn context_lines_are_marked_and_groups_separated() {
        let d = tempfile::tempdir().unwrap();
        // 10 lines, matches on line 2 and line 8 → two non-contiguous groups at context 1.
        let content = (1..=10)
            .map(|i| match i {
                2 => "NEEDLE two".to_string(),
                8 => "NEEDLE eight".to_string(),
                _ => format!("line {i}"),
            })
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(d.path().join("f.txt"), content + "\n").unwrap();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"NEEDLE","context":1}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        // Match lines have their number and `:`, context lines a `-` alone.
        assert!(
            r.content.contains("\n2:NEEDLE two\n"),
            "match line: {}",
            r.content
        );
        assert!(
            r.content.contains("f.txt\n-line 1\n"),
            "before-context: {}",
            r.content
        );
        assert!(
            r.content.contains("\n-line 3\n"),
            "after-context: {}",
            r.content
        );
        assert!(
            r.content.contains("\n8:NEEDLE eight\n"),
            "second match: {}",
            r.content
        );
        // Non-contiguous groups are separated by `--`.
        assert!(
            r.content.contains("\n--\n"),
            "group separator: {}",
            r.content
        );
    }

    /// A search over several files says each path once: with it on every row, a third
    /// of what the search sent to the model was the same few paths again.
    #[tokio::test]
    async fn a_files_path_is_said_once_above_its_rows() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "x\nHIT 1\nx\nx\nx\nHIT 2\n").unwrap();
        std::fs::write(d.path().join("b.rs"), "HIT 3\n").unwrap();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"HIT","context":1}"#, &ctx(d.path()))
            .await;
        let a = "a.rs\n-x\n2:HIT 1\n-x\n--\n-x\n6:HIT 2";
        let b = "b.rs\n1:HIT 3";
        // The walk decides which file comes first.
        assert!(
            r.content.starts_with(&format!("{a}\n\n{b}\n"))
                || r.content.starts_with(&format!("{b}\n\n{a}\n")),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn searches_a_large_file_via_streaming_not_whole_read() {
        let d = tempfile::tempdir().unwrap();
        // ~3 MB of filler + one match near the end. The streaming searcher finds it
        // WITHOUT a whole-file `read_to_string` (which was the OOM/freeze risk).
        let mut big = "filler line\n".repeat(250_000); // ~3 MB
        big.push_str("HAYSTACK_NEEDLE at the end\n");
        std::fs::write(d.path().join("big.txt"), big).unwrap();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"HAYSTACK_NEEDLE"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("\n250001:HAYSTACK_NEEDLE"),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn giant_single_line_file_is_skipped_not_buffered_whole() {
        let d = tempfile::tempdir().unwrap();
        // One line LARGER than the heap cap (e.g. a minified bundle). The searcher errors
        // on it and skips it, instead of buffering the whole line into memory (the OOM case).
        let mut giant = String::from("NEEDLE ");
        giant.push_str(&"x".repeat(crate::world::MAX_LINE_BUF_BYTES + 1024)); // > cap, no newline
        std::fs::write(d.path().join("min.js"), &giant).unwrap();
        std::fs::write(d.path().join("ok.txt"), "NEEDLE\n").unwrap();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"NEEDLE"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "grep must not error/hang on a giant line");
        assert!(
            r.content.contains("ok.txt\n1:"),
            "normal match found: {}",
            &r.content[..r.content.len().min(120)]
        );
        assert!(
            !r.content.contains("min.js"),
            "over-cap single-line file must be skipped"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_byte_limited_search_returns_previews_and_reports_incomplete() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let mut file =
            std::io::BufWriter::new(std::fs::File::create(dir.path().join("many.txt")).unwrap());
        let row = format!("NEEDLE {}\n", "x".repeat(16 * 1024));
        for _ in 0..400 {
            file.write_all(row.as_bytes()).unwrap();
        }
        file.flush().unwrap();
        let result = GrepTool::default()
            .execute(
                r#"{"pattern":"NEEDLE","context":0,"max_results":10000}"#,
                &ctx(dir.path()),
            )
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("many.txt\n1:NEEDLE"));
        assert!(result.content.contains('…'));
        assert!(result.content.contains("Scan incomplete"));
        assert!(result.content.contains("result byte limit reached"));
        assert!(!result.content.contains("Results capped at 10000 matches"));
        assert!(!result.content.contains("No matches"));
    }

    #[tokio::test]
    async fn capped_message_counts_matches_not_output_rows() {
        let d = tempfile::tempdir().unwrap();
        // 3 scattered matches at context 3 → ~23 output ROWS but only 3 MATCHES.
        let lines: Vec<String> = (1..=30)
            .map(|i| {
                if i % 10 == 5 {
                    format!("HIT {i}")
                } else {
                    format!("line {i}")
                }
            })
            .collect();
        std::fs::write(d.path().join("f.txt"), lines.join("\n") + "\n").unwrap();
        // max_results 10: output rows (23) >= 10 but matches (3) < 10 → must NOT report capped.
        let r = GrepTool::default()
            .execute(
                r#"{"pattern":"HIT","max_results":10,"context":3}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            r.content.matches("HIT").count(),
            3,
            "exactly 3 matches: {}",
            r.content
        );
        assert!(
            !r.content.contains("Results capped"),
            "false 'capped' with only 3<10 matches: {}",
            r.content
        );
    }

    #[tokio::test]
    async fn many_matches_come_without_context_unless_it_is_asked_for() {
        let d = tempfile::tempdir().unwrap();
        let file = |hits: usize| "before\nHIT\nafter\n".repeat(hits);
        for (hits, args, shown) in [
            (CONTEXT_MATCHES, json!({"pattern": "HIT"}), true),
            (CONTEXT_MATCHES + 1, json!({"pattern": "HIT"}), false),
            (
                CONTEXT_MATCHES + 1,
                json!({"pattern": "HIT", "context": 1}),
                true,
            ),
        ] {
            std::fs::write(d.path().join("f.txt"), file(hits)).unwrap();
            let r = GrepTool::default()
                .execute(&args.to_string(), &ctx(d.path()))
                .await;
            assert_eq!(r.content.matches(":HIT").count(), hits, "{}", r.content);
            assert_eq!(r.content.contains("-before"), shown, "{}", r.content);
            assert_eq!(
                r.content.contains("Matching lines only"),
                !shown,
                "{}",
                r.content
            );
        }
    }

    /// The context gives way to the size of the result; a match never does.
    #[tokio::test]
    async fn a_long_result_keeps_every_match_and_narrows_the_context() {
        let d = tempfile::tempdir().unwrap();
        let text: String = (1..=1000)
            .map(|n| match n % 25 {
                0 => format!("HIT {n}\n"),
                _ => format!("line {n} {}\n", "x".repeat(30)),
            })
            .collect();
        std::fs::write(d.path().join("long.txt"), text).unwrap();
        let out = grep(d.path(), json!({"pattern": "HIT", "context": 10})).await;
        let rows = |mark: &str| out.matches(mark).count();
        assert_eq!(rows(":HIT "), 40, "{}", out);
        let around = (0..10)
            .find(|n| out.contains(&format!("with {n} lines around each instead of 10")))
            .expect("says what it left out");
        // The last match ends the file: nothing after it.
        assert_eq!(rows("\n-line "), 79 * around, "{}", out);
        // As wide as fits, and one line more on either side would not.
        let row = "-line 500 ".len() + 31;
        assert!(out.len() < CONTEXT_BYTES + 400, "{}", out);
        assert!(out.len() + 79 * row > CONTEXT_BYTES, "{around}");
        // Groups that no longer touch are told apart, and the lines left are the
        // ones beside the match.
        assert_eq!(rows("\n--\n"), 39, "{}", out);
        assert!(out.contains("\n-line 24 "), "{}", out);
        assert!(out.contains("\n-line 26 "), "{}", out);

        let few = grep(d.path(), json!({"pattern": "HIT 500", "context": 10})).await;
        assert!(few.contains("line 490 "), "{}", few);
        assert!(!few.contains("instead of"), "{}", few);
    }

    #[tokio::test]
    async fn skips_binary_files() {
        let d = tempfile::tempdir().unwrap();
        // A NUL byte ⇒ binary ⇒ the searcher quits and reports nothing for it.
        std::fs::write(d.path().join("blob"), b"\x00 NEEDLE inside binary\n").unwrap();
        std::fs::write(d.path().join("text.txt"), "NEEDLE\n").unwrap();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"NEEDLE"}"#, &ctx(d.path()))
            .await;
        assert!(
            r.content.contains("text.txt\n1:"),
            "text match: {}",
            r.content
        );
        assert!(
            !r.content.contains("blob"),
            "binary file must be skipped: {}",
            r.content
        );
    }

    #[tokio::test]
    async fn skips_gitignored_and_build_dirs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("target")).unwrap();
        std::fs::write(d.path().join("target/junk.rs"), "NEEDLE\n").unwrap();
        std::fs::write(d.path().join("keep.rs"), "NEEDLE\n").unwrap();
        let r = GrepTool::default()
            .execute(r#"{"pattern":"NEEDLE"}"#, &ctx(d.path()))
            .await;
        assert!(r.content.contains("keep.rs\n1:"), "{}", r.content);
        assert!(
            !r.content.contains("junk.rs"),
            "target/ should be skipped: {}",
            r.content
        );
    }

    /// Some projects keep sources in a `log` or a `build`. What the answer leaves out for
    /// its name it says; what is ignored, or nobody expects in it, it does not mention.
    #[tokio::test]
    async fn a_directory_passed_over_for_its_name_is_named() {
        let d = tempfile::tempdir().unwrap();
        for dir in [".git", "src/log", "node_modules/x", "dist"] {
            std::fs::create_dir_all(d.path().join(dir)).unwrap();
            std::fs::write(d.path().join(dir).join("a.rs"), "NEEDLE\n").unwrap();
        }
        std::fs::write(d.path().join(".gitignore"), "dist\n").unwrap();
        std::fs::write(d.path().join("keep.rs"), "NEEDLE\nother\n").unwrap();
        let grep = |args: &'static str| async {
            let context = ctx(d.path());
            GrepTool::default().execute(args, &context).await.content
        };
        let found = grep(r#"{"pattern":"NEEDLE"}"#).await;
        assert!(found.contains("keep.rs\n1:"), "{found}");
        assert!(found.contains(": src/log. To search one"), "{found}");
        let none = grep(r#"{"pattern":"absent"}"#).await;
        assert!(none.contains(": src/log. To search one"), "{none}");
        for args in [
            // Named, it is searched.
            r#"{"pattern":"NEEDLE","path":"src/log"}"#,
            r#"{"pattern":"NEEDLE","respect_gitignore":false}"#,
            // Stopped before it had been everywhere, it says that instead.
            r#"{"pattern":"NEEDLE","max_results":1}"#,
        ] {
            let found = grep(args).await;
            assert!(!found.contains("Not searched"), "{found}");
        }
    }

    /// A match far along a line, as in a bundle or a line of JSON, is what was asked for.
    #[tokio::test]
    async fn a_long_line_is_shown_around_its_match() {
        let d = tempfile::tempdir().unwrap();
        let line = format!("{}中文NEEDLE{}", "左".repeat(50_000), "右".repeat(50_000));
        std::fs::write(d.path().join("a.json"), line).unwrap();
        // One that fits is shown whole.
        std::fs::write(d.path().join("b.json"), "x".repeat(990) + "NEEDLE").unwrap();
        for pattern in ["NEEDLE", "needle", r"NEEDLE[\\s\\S]"] {
            let args = format!(r#"{{"pattern":"{pattern}","context":0}}"#);
            let r = GrepTool::default().execute(&args, &ctx(d.path())).await;
            let row = |file: &str| {
                let mut lines = r.content.lines().skip_while(|line| *line != file);
                lines.nth(1).and_then(|line| line.strip_prefix("1:"))
            };
            let shown = row("a.json").unwrap();
            assert!(shown.contains("左中文NEEDLE右"), "{pattern}: {shown}");
            assert!(
                shown.starts_with("…左") && shown.ends_with("右…"),
                "{shown}"
            );
            assert_eq!(shown.chars().count(), SHOWN_LINE_CHARS + 1);
            if pattern == "NEEDLE" {
                assert_eq!(row("b.json").unwrap().len(), 996);
            }
        }
    }

    /// Walking the user tree must not read its credential stores on the way past.
    /// The sensitive-path gate asks before `read_file ~/.atomcode/config.toml`, and it
    /// asks before a grep that names that file — but a grep rooted at the home names
    /// only the directory, so without this every plain `api_key` in `config.toml` (and
    /// in its hand-made backups) came back as a match line, unasked.
    #[tokio::test]
    async fn a_walk_through_the_home_skips_its_credential_stores() {
        // The test user tree (a throwaway dir) — the one `GrepTool::default()` guards.
        let home = crate::product_dirs::test_dirs().user().to_path_buf();
        std::fs::create_dir_all(&home).unwrap();
        let needle = "sk-grep-walk-criterion";
        let line = format!("api_key = \"{needle}\"\n");
        // Not `mcp_auth.toml`: this home is shared with the OAuth store's own tests.
        for store in ["config.toml", "config.toml.bak"] {
            std::fs::write(home.join(store), &line).unwrap();
        }
        // Proof the walk reached the home at all: an ordinary file with the same line.
        std::fs::write(home.join("grep-walk-criterion.md"), &line).unwrap();

        let args = serde_json::json!({ "pattern": needle, "path": home }).to_string();
        let r = GrepTool::default().execute(&args, &ctx(&home)).await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("grep-walk-criterion.md\n1:"),
            "the walk must still search the rest of the home: {}",
            r.content
        );
        assert!(
            !r.content.lines().any(|l| l.starts_with("config.toml")),
            "config.toml and its copies must not be searched by a walk: {}",
            r.content
        );

        // Named outright, the file is searched: asking about it is the gate's call,
        // and a silent "no matches" after the person allowed it would be a lie.
        let named = home.join("config.toml");
        let args = serde_json::json!({ "pattern": needle, "path": named }).to_string();
        let r = GrepTool::default().execute(&args, &ctx(&home)).await;
        assert!(r.content.contains(needle), "{}", r.content);
    }

    /// A walk that includes hidden entries still skips the secret `.env`
    /// variants while searching the committed template. This is the per-file
    /// check the sensitive-path filter applies directly to the walked path.
    #[tokio::test]
    async fn a_walk_skips_dotenv_secrets_but_searches_templates() {
        let d = tempfile::tempdir().unwrap();
        let needle = "grep-walk-dotenv-criterion";
        for name in [".env", ".env.local", ".env'backup", ".env.example"] {
            std::fs::write(d.path().join(name), format!("KEY={needle}\n")).unwrap();
        }

        let args = serde_json::json!({
            "pattern": needle,
            "path": d.path(),
            "include_hidden": true,
        })
        .to_string();
        let r = GrepTool::default().execute(&args, &ctx(d.path())).await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            !r.content.contains(".env\n1:"),
            "a secret .env must not be searched by a walk: {}",
            r.content
        );
        assert!(
            !r.content.contains(".env.local\n1:"),
            "a secret variant must not be searched by a walk: {}",
            r.content
        );
        assert!(
            !r.content.contains(".env'backup\n1:"),
            "the legacy apostrophe boundary must stay protected: {}",
            r.content
        );
        assert!(
            r.content.contains(".env.example\n1:"),
            "a committed template must stay searchable: {}",
            r.content
        );
    }

    async fn grep(dir: &std::path::Path, args: serde_json::Value) -> String {
        let r = GrepTool::default()
            .execute(&args.to_string(), &ctx(dir))
            .await;
        assert!(!r.is_error, "{args}: {}", r.content);
        r.content
    }

    /// Files written on Windows end their lines with two characters.
    #[tokio::test]
    async fn an_end_of_line_anchor_works_with_either_line_ending() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("win.txt"), "let value;\r\n}\r\n").unwrap();
        std::fs::write(d.path().join("unix.txt"), "let value;\n}\n").unwrap();
        for pattern in ["value;$", "^}$", r"value;\n}"] {
            let out = grep(d.path(), json!({"pattern": pattern, "context": 0})).await;
            assert!(out.contains("win.txt\n"), "{pattern}: {out}");
            assert!(out.contains("unix.txt\n"), "{pattern}: {out}");
        }
    }

    #[tokio::test]
    async fn a_pattern_that_names_a_line_end_matches_across_lines() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("a.rs"),
            "#[test]\nfn one() {\n}\nfn two() {\n}\n",
        )
        .unwrap();
        for pattern in [r"#\[test\]\nfn \w+", r"#\[test\][\s\S]{1,2}fn"] {
            let out = grep(d.path(), json!({"pattern": pattern, "context": 0})).await;
            assert!(
                out.contains("a.rs\n1:#[test]\n2:fn one"),
                "{pattern}: {out}"
            );
            assert!(!out.contains("fn two"), "{pattern}: {out}");
        }
    }

    #[tokio::test]
    async fn a_line_end_in_a_class_matches_across_lines() {
        let d = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("lf.ts", "foo(\n  bar)\n"),
            ("crlf.ts", "foo(\r\n  bar)\r\n"),
        ] {
            std::fs::write(d.path().join(name), text).unwrap();
        }
        for pattern in [
            r"foo\([\r\n]+\s*bar",
            r"foo\([\s\n]*bar",
            "foo\\([ \r\n]*bar",
            r"foo(.|[\r\n])*bar",
        ] {
            let out = grep(d.path(), json!({"pattern": pattern})).await;
            for row in ["\nlf.ts\n1:foo(\n2:  bar)", "crlf.ts\n1:foo(\n2:  bar)"] {
                assert!(out.contains(row), "{pattern}: {out}");
            }
        }
        // One that leaves line ends out stays in its line.
        let out = grep(d.path(), json!({"pattern": r"foo[^\n]*"})).await;
        assert!(!out.contains(":2:"), "{out}");
    }

    #[tokio::test]
    async fn a_pattern_searched_literally_says_so() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "call(foo(\n").unwrap();
        let out = grep(d.path(), json!({"pattern": "foo("})).await;
        assert!(out.contains("a.txt\n1:"), "{out}");
        assert!(out.contains("not a valid regular expression"), "{out}");
        let out = grep(d.path(), json!({"pattern": "(?=foo)"})).await;
        assert!(
            out.starts_with("No matches") && out.contains("literal text"),
            "{out}"
        );
        let out = grep(d.path(), json!({"pattern": "foo"})).await;
        assert!(!out.contains("literal text"), "{out}");
    }

    #[test]
    fn only_letters_that_are_looked_for_make_a_pattern_case_sensitive() {
        for sensitive in ["Foo", r"\bFoo", "[A-Z]", r"\\N", r"\p{Lu}X", "(?P<name>X)"] {
            assert!(has_uppercase_literal(sensitive), "{sensitive}");
        }
        for not in [
            "foo",
            r"foo\S+",
            r"\Bbar\W",
            r"\p{Lu}",
            r"\P{Han}",
            "(?P<Name>x)",
            r"\x{4E2D}",
        ] {
            assert!(!has_uppercase_literal(not), "{not}");
        }
    }

    #[tokio::test]
    async fn a_glob_limits_the_files_and_an_unknown_parameter_is_named() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src/deep")).unwrap();
        for name in ["a.rs", "b.md", "src/c.rs", "src/deep/d.ts"] {
            std::fs::write(d.path().join(name), "needle\n").unwrap();
        }
        let files = |out: String| -> Vec<String> {
            let lines: Vec<_> = out.lines().collect();
            let mut files: Vec<_> = lines
                .windows(2)
                .filter(|pair| pair[1] == "1:needle")
                .map(|pair| pair[0].to_string())
                .collect();
            files.sort();
            files
        };
        let src = crate::pathnorm::to_display(&d.path().join("src"));
        for (args, want) in [
            (json!({"glob": "*.rs"}), vec!["a.rs", "src/c.rs"]),
            (
                json!({"include": "*.{rs,ts}"}),
                vec!["a.rs", "src/c.rs", "src/deep/d.ts"],
            ),
            (json!({"glob": "!*.rs"}), vec!["b.md", "src/deep/d.ts"]),
            (json!({"glob": "src/**/*.ts"}), vec!["src/deep/d.ts"]),
            (json!({"glob": format!("{src}/*.rs")}), vec!["src/c.rs"]),
            (json!({"glob": format!("!{src}/**")}), vec!["a.rs", "b.md"]),
            (
                json!({"glob": d.path().join("src").join("*.rs")}),
                vec!["src/c.rs"],
            ),
            (
                json!({"glob": "src/**", "path": "src"}),
                vec!["src/c.rs", "src/deep/d.ts"],
            ),
        ] {
            let mut args = args;
            args["pattern"] = json!("needle");
            assert_eq!(files(grep(d.path(), args.clone()).await), want, "{args}");
        }
        let out = grep(d.path(), json!({"pattern": "needle", "type": "rust"})).await;
        assert!(
            out.contains("[Not supported by grep and ignored: type.]"),
            "{out}"
        );
    }

    /// Sources of older Chinese projects: the match is found, and its text is readable.
    #[tokio::test]
    async fn gbk_files_are_found_and_shown() {
        let d = tempfile::tempdir().unwrap();
        let (gbk, _, _) = encoding_rs::GBK.encode("int n; // 初始化计数\nint m;\n");
        std::fs::write(d.path().join("old.c"), &gbk).unwrap();
        std::fs::write(d.path().join("new.c"), "int n; // 初始化计数\n").unwrap();
        for pattern in ["初始化", "int n"] {
            let out = grep(d.path(), json!({"pattern": pattern, "context": 0})).await;
            for file in ["old.c", "new.c"] {
                let row = format!("{file}\n1:int n; // 初始化计数");
                assert!(out.contains(&row), "{pattern}: {out}");
            }
        }
        // `.` stands for characters, which the bytes of the file are not.
        let (gbk, _, _) = encoding_rs::GBK.encode("printf(\"错误: %s\", msg);\n");
        std::fs::write(d.path().join("say.c"), &gbk).unwrap();
        for pattern in ["printf.*msg", r"\w\w: %s"] {
            let out = grep(d.path(), json!({ "pattern": pattern })).await;
            assert!(out.contains("say.c\n1:printf(\"错误"), "{pattern}: {out}");
        }
    }
}
