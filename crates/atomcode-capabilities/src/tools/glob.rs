//! `glob` — find files by glob pattern under a base directory, gitignore-aware by default. For a known file path use read_file directly; discovery can omit files. Set respect_gitignore/include_hidden/follow_symlinks explicitly when needed.
//! Read-only ⇒ always `Safe`. Standard glob semantics (`**` crosses directories, `*`
//! does not) via `globset` with `literal_separator(true)`. Build/VCS/cache dirs are
//! skipped; results sorted, capped at 100.

use super::{err, is_absolute_path, not_found_hint, ok, resolve_path};
use crate::world::{FileSystem, LocalFs};
use async_trait::async_trait;
use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_RESULTS: usize = 100;

pub struct GlobTool {
    /// Where the tree being searched lives. The walk is the world's
    /// ([`FileSystem::walk`]); which subtrees are noise and how hits are shown
    /// stay here.
    world: Arc<dyn FileSystem>,
    /// Where the product keeps its data: our own per-project dir is skipped
    /// in walks (plugin clones, artifacts, team worktrees).
    dirs: crate::ProductDirs,
    options: crate::world::WalkOptions,
}

#[cfg(test)]
impl Default for GlobTool {
    fn default() -> Self {
        Self::new(crate::product_dirs::test_dirs())
    }
}

impl GlobTool {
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
}

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }
    fn description(&self) -> &str {
        "Find files by glob pattern (e.g. `**/*.rs`, `src/**/*.ts`) under a base \
         directory, gitignore-aware by default. For a known file path use read_file directly; discovery can omit files. Set respect_gitignore/include_hidden/follow_symlinks explicitly when needed. `**` crosses directories, `*` does not. Build/VCS/ \
         cache directories are skipped. Relative base paths resolve against the working \
         directory. If a filtered search is empty, retry within the same path with the relevant filters; do not expand to parent directories or an entire disk without the user's request."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "respect_gitignore": { "type": "boolean", "description": "Honor ignore files and skip build directories; false includes ignored/build content, excluding VCS metadata and product internals" },
                "include_hidden": { "type": "boolean", "description": "Include hidden files and directories" },
                "follow_symlinks": { "type": "boolean", "description": "Follow directory links within filesystem permissions; loops are not traversed" },
                "pattern": { "type": "string", "description": "Glob pattern, e.g. **/*.rs" },
                "path": { "type": "string", "description": "Base directory to search (default: the working directory)" }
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
                    "glob: invalid arguments: {e}. Expected {{\"pattern\":\"<glob>\"}}."
                ))
            }
        };
        // Models routinely paste an absolute path straight into `pattern` (e.g.
        // `G:/VR2024/keystore/*`) with no `path` base. Without honoring that, the walk
        // would run in the working dir and silently match nothing — making an existing
        // file look like it "does not exist". An absolute prefix in the pattern wins
        // over `path`; otherwise fall back to `path` (default: the working dir).
        if ctx.cancel.is_cancelled() {
            return err("glob: cancelled before completion.");
        }
        let mut options = a.discovery.resolve(&self.options, ctx);
        // The directory the pattern itself names, when it is not `path`.
        let mut named = None;
        let (base, match_pattern) = match split_absolute_base(&a.pattern) {
            Some((dir, rest)) => (dir, rest),
            None => {
                let raw = a.path.clone().unwrap_or_else(|| ".".to_string());
                let base = resolve_path(&raw, &ctx.working_dir);
                match split_relative_base(&a.pattern) {
                    Some((dir, rest)) => {
                        named = Some(dir);
                        (base.join(dir), rest.to_string())
                    }
                    None => (base, a.pattern.clone()),
                }
            }
        };
        // As in a shell, a dot written out asks for hidden files.
        options.include_hidden |= names_hidden(&match_pattern);
        let scope = crate::pathnorm::to_display(&base);
        let timeout_secs = options.timeout_secs;
        let timeout_hint = options.filter_hint(&scope);
        let scan_cancel = ctx.cancel.child_token();
        let _stop_scan = scan_cancel.clone().drop_guard();
        let search = async {
            match self.world.info(&base).await {
                Ok(m) if m.is_dir => {}
                // Denied is not missing — see the same note in `read`.
                Err(e) => return err(format!("glob: {e}")),
                _ if named.is_some() => {
                    return ok(format!(
                        "No files matching \"{}\": there is no directory {}{}",
                        a.pattern,
                        crate::pathnorm::to_display(&base),
                        not_found_hint(&base, &ctx.working_dir).await
                    ))
                }
                _ => {
                    return err(format!(
                        "glob: base directory does not exist: {}{}",
                        crate::pathnorm::to_display(&base),
                        not_found_hint(&base, &ctx.working_dir).await
                    ))
                }
            }

            // A literal filename is an explicit lookup, not tree discovery. Like
            // read_file and grep(path=file), it bypasses ignore/link traversal rules
            // and never expands a missing filename into an expensive whole-tree walk.
            // A name may hold a glob character too: `app/[id]/page.tsx`.
            let literal = !match_pattern
                .chars()
                .any(|c| matches!(c, '*' | '?' | '[' | ']' | '{' | '}'));
            let exact = resolve_path(&match_pattern, &base);
            let looked_up = self.world.info(&exact).await;
            if literal
                || looked_up
                    .as_ref()
                    .is_ok_and(|info| info.exists && !info.is_dir)
            {
                if ctx.cancel.is_cancelled() {
                    return err("glob: cancelled before completion.");
                }
                return match looked_up {
                    Ok(info) if info.exists && !info.is_dir => ok(format!(
                        "1 files found:\n{}",
                        crate::pathnorm::to_display(
                            exact.strip_prefix(&ctx.working_dir).unwrap_or(&exact)
                        )
                    )),
                    Ok(info) if info.exists => ok(format!(
                        "\"{0}\" is a directory; glob finds files. Use \"{1}/**\" for the \
                         files in it, or list_directory.",
                        a.pattern,
                        a.pattern.trim_end_matches(['/', '\\'])
                    )),
                    Ok(_) => ok(format!(
                        "No files matching \"{}\" at the exact path {}{}{}",
                        a.pattern,
                        crate::pathnorm::to_display(&exact),
                        if a.pattern.contains(['/', '\\']) {
                            String::new()
                        } else {
                            format!(
                                ". To look for it in subdirectories as well, use \"**/{}\"",
                                a.pattern
                            )
                        },
                        not_found_hint(&exact, &ctx.working_dir).await
                    )),
                    Err(e) => err(format!("glob: {e}")),
                };
            }

            let matcher = match compile(&match_pattern) {
                Ok(matcher) => matcher,
                Err(e) => return err(format!("glob: invalid pattern '{}': {e}", a.pattern)),
            };

            // A world may walk the real path of a directory that was named another way.
            let mut bases = vec![base.clone()];
            bases.extend(self.world.canonicalize(&base).await.ok());
            let mut shown_from = vec![ctx.working_dir.clone()];
            shown_from.extend(self.world.canonicalize(&ctx.working_dir).await.ok());
            let pattern = a.pattern.clone();
            let passed_over = crate::pathutil::PassedOver::default();
            let skip = passed_over.noting(crate::pathutil::search_skip_dir_for(
                &self.dirs,
                options.respect_gitignore,
            ));
            let res = self
                .world
                .walk_with_options(&base, &skip, &scan_cancel, &options)
                .await
                .map(|walked| {
                    let mut hits = Vec::new();
                    for path in &walked.files {
                        if matcher.is_match(relative_to(path, &bases)) {
                            hits.push(crate::pathnorm::to_display(relative_to(path, &shown_from)));
                        }
                    }
                    hits.sort();
                    // Nothing to show, but perhaps it was a directory that was meant.
                    let mut dirs = std::collections::BTreeSet::new();
                    if hits.is_empty() {
                        for path in &walked.files {
                            for dir in path.ancestors().skip(1) {
                                let rel = relative_to(dir, &bases);
                                if rel == dir || rel.as_os_str().is_empty() {
                                    break;
                                }
                                if matcher.is_match(rel) {
                                    dirs.insert(crate::pathnorm::to_display(relative_to(
                                        dir,
                                        &shown_from,
                                    )));
                                }
                            }
                        }
                    }
                    (hits, dirs, walked.scan)
                });

            // A walk that was stopped gives back what it had, and "no files matching"
            // out of half a tree is a claim about the tree that is not true. Said the
            // way `bash` says it.
            if ctx.cancel.is_cancelled() {
                return err("glob: cancelled before completion.".to_string());
            }
            let passed_over = match &res {
                Ok((_, _, scan)) if !scan.stopped_early() => passed_over.note(&shown_from),
                _ => String::new(),
            };
            match res {
                Ok((hits, dirs, _)) if hits.is_empty() && !dirs.is_empty() => {
                    let total = dirs.len();
                    let shown: Vec<String> = dirs.into_iter().take(MAX_RESULTS).collect();
                    ok(format!(
                        "No files matching \"{pattern}\", but {total} directories do (add \"/**\" for the files in them):\n{}{}",
                        shown.join("/\n"),
                        if total > shown.len() {
                            format!("/\n[{} more directories not shown]", total - shown.len())
                        } else {
                            "/".into()
                        }
                    ))
                }
                Ok((hits, _, scan)) if hits.is_empty() => {
                    ok(format!(
                        "{}\n{}{passed_over}\n{}",
                        if scan.incomplete() {
                            format!("No matching files collected in the scanned portion for \"{pattern}\"")
                        } else {
                            format!("No files matching \"{pattern}\" under the active filters")
                        },
                        scan.summary(),
                        options.filter_hint(&scope)
                    ))
                }
                Ok((mut hits, _, scan)) => {
                    let total = hits.len();
                    let extra = total.saturating_sub(MAX_RESULTS);
                    if total > MAX_RESULTS {
                        hits.truncate(MAX_RESULTS);
                    }
                    let mut out = format!("{total} files found:\n{}", hits.join("\n"));
                    if extra > 0 {
                        out.push_str(&format!("\n[{extra} more files not shown]"));
                    }
                    out.push_str(&format!("\n{}{passed_over}", scan.summary()));
                    ok(out)
                }
                Err(e) => err(format!("glob: {e}")),
            }
        };
        super::search_with_activity(&scope, &ctx.progress, async {
            tokio::select! {
                biased;
                _ = ctx.cancel.cancelled() => err("glob: cancelled before completion."),
                result = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), search) => {
                    result.unwrap_or_else(|_| err(format!(
                        "glob: search timed out after {timeout_secs}s in {scope}; scan incomplete. Narrow the path. {timeout_hint}"
                    )))
                }
            }
        }).await
    }
}

/// `path` as seen from the first of `bases` it is under, or as it is.
fn relative_to<'a>(path: &'a Path, bases: &[PathBuf]) -> &'a Path {
    bases
        .iter()
        .find_map(|base| path.strip_prefix(base).ok())
        .unwrap_or(path)
}

/// `pattern`, and the same with its brackets taken as part of a name: `app/[id]/*.tsx`
/// is a directory called `[id]` far more often than one called `i` or `d`.
fn compile(pattern: &str) -> Result<GlobSet, globset::Error> {
    let glob = |pattern: &str| GlobBuilder::new(pattern).literal_separator(true).build();
    let mut set = GlobSetBuilder::new();
    let asked = glob(pattern);
    if pattern.contains('[') {
        if let Ok(named) = glob(&pattern.replace('[', "[[]")) {
            set.add(named);
        }
    }
    set.add(asked?);
    set.build()
}

/// Whether a part of the pattern starts with a written-out dot.
fn names_hidden(pattern: &str) -> bool {
    pattern
        .split(['/', '\\'])
        .map(|part| part.trim_start_matches('{'))
        .any(|part| part.starts_with('.') && part != "." && part != "..")
}

/// Which files a content search is limited to: globs separated by commas, the ones that
/// start with `!` leaving files out. A glob without a `/` is about the name of the file,
/// wherever it is; one with a `/` about the path from the directory that is searched, or
/// from the working directory. Only one written from the root of the disk is about the
/// whole path: what lies above the project is no reason to leave a file out.
pub(super) struct FileFilter {
    wanted: Vec<FileMatcher>,
    unwanted: Vec<FileMatcher>,
    bases: Vec<PathBuf>,
}

struct FileMatcher {
    globs: GlobSet,
    whole_path: bool,
}

// The walk checks both the named entry (often rooted at ".") and its canonical
// destination. Remove interior "." components without following links. Windows
// also spells the latter with a verbatim prefix, absent from a normal glob.
fn whole_filter_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    let path = PathBuf::from(crate::pathnorm::path_case_key(path));
    path.components().collect()
}

impl FileFilter {
    pub(super) fn new(globs: &str, bases: Vec<PathBuf>) -> Result<Self, globset::Error> {
        let mut filter = Self {
            wanted: Vec::new(),
            unwanted: Vec::new(),
            bases,
        };
        for glob in split_globs(globs) {
            let (list, glob) = match glob.strip_prefix('!') {
                Some(glob) => (&mut filter.unwanted, glob),
                None => (&mut filter.wanted, glob),
            };
            let glob = glob.strip_prefix("./").unwrap_or(glob);
            let whole_path = Path::new(glob).has_root() || is_absolute_path(glob);
            let mut full = if whole_path || glob.trim_end_matches('/').contains(['/', '\\']) {
                glob.to_string()
            } else {
                format!("**/{glob}")
            };
            if full.ends_with(std::path::is_separator) {
                full.push_str("**");
            }
            if whole_path {
                full = crate::pathnorm::to_display(&whole_filter_path(Path::new(&full)));
            }
            list.push(FileMatcher {
                globs: compile(&full)?,
                whole_path,
            });
        }
        Ok(filter)
    }

    /// `path` is in one of the bases, or it is where a link in one of them leads. The link
    /// has been asked about by its own name then, and that is the one the globs are about.
    pub(super) fn lets_through(&self, path: &Path) -> bool {
        let inside: Vec<&Path> = self
            .bases
            .iter()
            .filter_map(|base| path.strip_prefix(base).ok())
            .collect();
        if inside.is_empty() {
            return true;
        }
        let full_path = std::cell::LazyCell::new(|| whole_filter_path(path));
        let named = |matchers: &[FileMatcher]| {
            matchers.iter().any(|matcher| {
                if matcher.whole_path {
                    matcher.globs.is_match(&*full_path)
                } else {
                    inside.iter().any(|path| matcher.globs.is_match(path))
                }
            })
        };
        (self.wanted.is_empty() || named(&self.wanted)) && !named(&self.unwanted)
    }
}

/// The globs of a comma-separated list; a comma inside braces belongs to its glob.
fn split_globs(globs: &str) -> impl Iterator<Item = &str> {
    let mut braces = 0usize;
    globs
        .split(move |c| {
            match c {
                '{' => braces += 1,
                '}' => braces = braces.saturating_sub(1),
                _ => {}
            }
            c == ',' && braces == 0
        })
        .map(str::trim)
        .filter(|glob| !glob.is_empty())
}

/// The directory a relative pattern starts with, and the rest: `src/ui/**/*.ts` is
/// `**/*.ts` in `src/ui`. Walked from there, `./` and `../` mean what they do in any
/// path, a hidden or ignored directory that is named is looked into, and the rest of
/// the tree is not walked at all. `None` for a pattern that names no directory first,
/// and for one without anything to match.
fn split_relative_base(pattern: &str) -> Option<(&str, &str)> {
    let literal = pattern.find(['*', '?', '[', '{'])?;
    let separator = pattern[..literal].rfind(std::path::is_separator)?;
    (separator > 0).then(|| (&pattern[..separator], &pattern[separator + 1..]))
}

/// If `pattern` begins with an ABSOLUTE directory prefix (the leading run of literal,
/// glob-free path segments), split it off as a search base and return the remaining
/// pattern relative to it. Splits on BOTH `/` and `\` and normalizes the remainder to
/// `/` so Windows-style paths work regardless of build target (`\` is glob-escape in
/// globset, so it must not survive into the matcher). Returns `None` for purely
/// relative patterns (e.g. `**/*.rs`, `src/**/*.ts`), which keep the existing
/// base-relative behavior.
fn split_absolute_base(pattern: &str) -> Option<(PathBuf, String)> {
    // Everything before the first glob metacharacter is a literal path region.
    let scan_end = pattern.find(['*', '?', '[', '{']).unwrap_or(pattern.len());
    // The base ends at the last separator within that literal region.
    let sep = pattern[..scan_end].rfind(['/', '\\'])?;
    let dir = &pattern[..sep];
    // A `~`-prefixed base is an absolute location too (parity with the `path` arg,
    // which resolves `~` via resolve_path); expand it so `glob("~/proj/**/*.rs")`
    // isn't silently walked relative to cwd.
    let base = if let Some(home) = crate::pathutil::expand_tilde(dir) {
        home
    } else if !dir.is_empty() && is_absolute_path(dir) {
        PathBuf::from(dir)
    } else {
        return None;
    };
    let rest = pattern[sep + 1..].replace('\\', "/");
    // A trailing separator (a pasted directory path) leaves no remainder — list the
    // directory's direct children rather than building an empty matcher that matches
    // nothing (which would falsely report "No files matching").
    let rest = if rest.is_empty() {
        "*".to_string()
    } else {
        rest
    };
    Some((base, rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::tool::ToolContext;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn split_absolute_base_handles_windows_roots() {
        // Windows drive, forward slashes.
        let (base, rest) = split_absolute_base("G:/VR2024/keystore/*").unwrap();
        assert_eq!(base, PathBuf::from("G:/VR2024/keystore"));
        assert_eq!(rest, "*");
        // Windows drive, backslashes + recursive glob → remainder normalized to `/`.
        let (base, rest) = split_absolute_base(r"G:\VR2024\**\*.jks").unwrap();
        assert_eq!(base, PathBuf::from(r"G:\VR2024"));
        assert_eq!(rest, "**/*.jks");
        // Relative patterns are left for base-relative matching.
        assert!(split_absolute_base("**/*.rs").is_none());
        assert!(split_absolute_base("src/**/*.ts").is_none());
    }

    /// `/abs/dir/…` is absolute only where the BUILD TARGET says so: on Windows
    /// it is root-relative (no drive/UNC prefix), so `split_absolute_base` leaves
    /// it to base-relative matching. These assertions pin the Unix-root form and
    /// can only hold on Unix builds.
    #[cfg(unix)]
    #[test]
    fn split_absolute_base_handles_unix_roots() {
        // An absolute exact file path (no metachar) is a degenerate glob that resolves
        // to its own directory + literal name.
        let (base, rest) = split_absolute_base("/abs/dir/screenshare.jks").unwrap();
        assert_eq!(base, PathBuf::from("/abs/dir"));
        assert_eq!(rest, "screenshare.jks");
        // A trailing separator (a pasted directory path) leaves no remainder; it must
        // become a "list this dir" glob, not an empty matcher that matches nothing.
        let (base, rest) = split_absolute_base("/abs/dir/").unwrap();
        assert_eq!(base, PathBuf::from("/abs/dir"));
        assert_eq!(rest, "*");
    }

    #[test]
    fn split_absolute_base_expands_leading_tilde() {
        // A `~/…` base is absolute (home-relative), NOT a cwd-relative walk — parity
        // with the `path` arg. Assert relative to the same home the code reads.
        if let Some(home) = crate::pathutil::home_dir() {
            let (base, rest) = split_absolute_base("~/proj/**/*.rs").unwrap();
            assert_eq!(base, home.join("proj"));
            assert_eq!(rest, "**/*.rs");
            // Bare `~/` base lists the home dir's children.
            let (base, rest) = split_absolute_base("~/*").unwrap();
            assert_eq!(base, home);
            assert_eq!(rest, "*");
        }
    }

    fn ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            working_dir: dir.to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    /// A stopped turn's walk does not answer out of what it had — the same
    /// reason as `grep`'s: half a tree is not a fact about the tree, and the
    /// walk is the only thing in a position to notice the stop.
    #[tokio::test]
    async fn a_stopped_walk_is_refused_rather_than_answered_from_half_a_tree() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "").unwrap();
        let mut ctx = ctx(d.path());
        ctx.cancel = CancellationToken::new();
        ctx.cancel.cancel();
        let r = GlobTool::default()
            .execute(r#"{"pattern":"*.rs"}"#, &ctx)
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(r.content.contains("cancelled"), "{}", r.content);
    }

    /// Same recovery clue as `grep`/`list_directory` — glob failed on the identical guessed
    /// path in the reported session.
    #[tokio::test]
    async fn missing_base_dir_error_carries_the_nearest_existing_ancestor() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("app")).unwrap();
        std::fs::write(d.path().join("app/build.gradle"), "").unwrap();
        let r = GlobTool::default()
            .execute(
                r#"{"pattern":"**/*.java","path":"app/src/main/java"}"#,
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

    #[tokio::test]
    async fn matches_recursive_pattern() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src/sub")).unwrap();
        std::fs::write(d.path().join("src/a.rs"), "").unwrap();
        std::fs::write(d.path().join("src/sub/b.rs"), "").unwrap();
        std::fs::write(d.path().join("src/c.txt"), "").unwrap();
        let r = GlobTool::default()
            .execute(r#"{"pattern":"**/*.rs"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("src/a.rs"), "{}", r.content);
        assert!(r.content.contains("src/sub/b.rs"), "{}", r.content);
        assert!(!r.content.contains("c.txt"), "{}", r.content);
    }

    #[tokio::test]
    async fn single_star_does_not_cross_dirs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("top.rs"), "").unwrap();
        std::fs::write(d.path().join("src/deep.rs"), "").unwrap();
        let r = GlobTool::default()
            .execute(r#"{"pattern":"*.rs"}"#, &ctx(d.path()))
            .await;
        assert!(r.content.contains("top.rs"), "{}", r.content);
        assert!(
            !r.content.contains("deep.rs"),
            "* must not cross /: {}",
            r.content
        );
    }

    #[tokio::test]
    async fn no_match_reports_cleanly() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "").unwrap();
        let r = GlobTool::default()
            .execute(r#"{"pattern":"**/*.zig"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("No files matching"), "{}", r.content);
    }

    #[tokio::test]
    async fn absolute_pattern_searches_outside_working_dir() {
        // The target lives OUTSIDE the working directory; the model pastes its
        // absolute path straight into `pattern` with no `path` base (exactly what
        // happened with `G:\VR2024\keystore\screenshare.jks`). It must still be found.
        let target = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(target.path().join("keystore")).unwrap();
        std::fs::write(target.path().join("keystore/screenshare.jks"), "").unwrap();

        let work = tempfile::tempdir().unwrap(); // unrelated cwd, on a "different drive"
        let pattern = format!("{}/keystore/*", target.path().display());
        let args = serde_json::json!({ "pattern": pattern }).to_string();
        let r = GlobTool::default().execute(&args, &ctx(work.path())).await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("screenshare.jks"), "{}", r.content);
    }

    #[tokio::test]
    async fn absolute_recursive_pattern_searches_outside_working_dir() {
        let target = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(target.path().join("keystore")).unwrap();
        std::fs::write(target.path().join("keystore/screenshare.jks"), "").unwrap();

        let work = tempfile::tempdir().unwrap();
        let pattern = format!("{}/**/*.jks", target.path().display());
        let args = serde_json::json!({ "pattern": pattern }).to_string();
        let r = GlobTool::default().execute(&args, &ctx(work.path())).await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("screenshare.jks"), "{}", r.content);
    }

    #[tokio::test]
    async fn absolute_directory_with_trailing_slash_lists_children() {
        // A model pastes a bare absolute directory path (trailing slash, no glob).
        let target = tempfile::tempdir().unwrap();
        std::fs::write(target.path().join("screenshare.jks"), "").unwrap();
        let work = tempfile::tempdir().unwrap();
        let pattern = format!("{}/", target.path().display());
        let args = serde_json::json!({ "pattern": pattern }).to_string();
        let r = GlobTool::default().execute(&args, &ctx(work.path())).await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("screenshare.jks"), "{}", r.content);
    }

    async fn found(dir: &std::path::Path, args: serde_json::Value) -> String {
        let r = GlobTool::default()
            .execute(&args.to_string(), &ctx(dir))
            .await;
        assert!(!r.is_error, "{args}: {}", r.content);
        r.content
    }

    /// A pattern that starts with a path means that path.
    #[tokio::test]
    async fn the_directory_a_pattern_starts_with_is_a_path_like_any_other() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        for dir in [
            "src/ui",
            ".github/workflows",
            "node_modules/react",
            "app/[id]",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [
            "src/ui/a.ts",
            ".github/workflows/ci.yml",
            "node_modules/react/index.js",
            "app/[id]/page.tsx",
            ".eslintrc.json",
            "other.ts",
        ] {
            std::fs::write(root.join(file), "").unwrap();
        }
        for (pattern, path, expected) in [
            ("./src/**/*.ts", ".", "1 files found:\nsrc/ui/a.ts\n"),
            ("../src/ui/*.ts", "src", "a.ts"),
            ("*.ts", "src/../src/ui", "a.ts"),
            (".github/**/*.yml", ".", ".github/workflows/ci.yml"),
            ("**/.github/**/*.yml", ".", ".github/workflows/ci.yml"),
            (".eslintrc*", ".", ".eslintrc.json"),
            (
                "node_modules/react/*.js",
                ".",
                "node_modules/react/index.js",
            ),
            ("app/[id]/page.tsx", ".", "app/[id]/page.tsx"),
            ("app/[id]/*.tsx", ".", "app/[id]/page.tsx"),
        ] {
            let args = json!({"pattern": pattern, "path": path});
            let found = found(root, args).await.replace('\\', "/");
            assert!(found.starts_with("1 files found:"), "{pattern}: {found}");
            assert!(found.contains(expected), "{pattern}: {found}");
        }
        let none = found(root, json!({"pattern": "lib/**/*.ts"})).await;
        assert!(none.contains("there is no directory"), "{none}");
    }

    /// An empty answer says what to ask instead.
    #[tokio::test]
    async fn a_pattern_that_only_misses_the_mark_is_told_how() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src/ui")).unwrap();
        std::fs::write(d.path().join("src/ui/a.ts"), "").unwrap();
        let says = |args| found(d.path(), args);
        let name = says(json!({"pattern": "a.ts"})).await;
        assert!(name.contains("use \"**/a.ts\""), "{name}");
        for dir in ["src", "src/"] {
            let dir = says(json!({"pattern": dir})).await;
            assert!(dir.contains("Use \"src/**\""), "{dir}");
        }
        let dirs = says(json!({"pattern": "**/ui"})).await.replace('\\', "/");
        assert!(
            dirs.contains("1 directories do") && dirs.ends_with("src/ui/"),
            "{dirs}"
        );
    }

    #[test]
    fn a_file_filter_reads_names_paths_and_exceptions() {
        let base = PathBuf::from("/work/proj");
        for (globs, yes, no) in [
            (
                "*.ts",
                &["a.ts", "src/b.ts"][..],
                &["a.tsx", "a.ts/readme"][..],
            ),
            (
                "*.{ts,tsx}, *.md",
                &["a.ts", "x/a.tsx", "README.md"],
                &["a.js"],
            ),
            (
                "src/**/*.ts",
                &["src/a.ts", "src/x/a.ts"],
                &["a.ts", "lib/src/a.ts"],
            ),
            ("./src/", &["src/a.ts", "src/x/b"], &["a.ts"]),
            (
                "!*.test.ts",
                &["a.ts", "b.js"],
                &["a.test.ts", "x/b.test.ts"],
            ),
            ("*.ts,!*.test.ts", &["a.ts"], &["a.test.ts", "b.js"]),
            ("/work/proj/src/*.ts", &["src/a.ts"], &["a.ts"]),
        ] {
            let filter = FileFilter::new(globs, vec![base.clone()]).unwrap();
            for file in yes {
                assert!(filter.lets_through(&base.join(file)), "{globs}: {file}");
            }
            for file in no {
                assert!(!filter.lets_through(&base.join(file)), "{globs}: {file}");
            }
        }
        assert!(FileFilter::new("*.{ts", vec![]).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_filter_matches_the_walk_and_its_canonical_destination() {
        for (root, canonical) in [
            (r"c:\项目", r"\\?\C:\项目"),
            (r"\\server\share\项目", r"\\?\UNC\server\share\项目"),
        ] {
            let bases = vec![PathBuf::from(root), PathBuf::from(canonical)];
            for glob in [
                format!(r"{root}\src\*.ts"),
                format!(r"{canonical}\src\*.ts"),
                format!("{}/src/*.ts", root.replace('\\', "/")),
            ] {
                let filter = FileFilter::new(&glob, bases.clone()).unwrap();
                for base in &bases {
                    assert!(
                        filter.lets_through(&base.join("src").join("a.ts")),
                        "{glob}"
                    );
                    assert!(
                        !filter.lets_through(&base.join("src2").join("a.ts")),
                        "{glob}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_file_filter_is_not_about_what_lies_above_the_project() {
        let base = PathBuf::from("/home/me/tests/src/proj");
        for (globs, lets_through) in [
            ("!**/tests/**", true),
            ("**/tests/**", false),
            ("src/", false),
            ("**/src/**", false),
            ("!/home/me/tests/**", false),
        ] {
            let filter = FileFilter::new(globs, vec![base.clone()]).unwrap();
            assert_eq!(
                filter.lets_through(&base.join("lib/a.ts")),
                lets_through,
                "{globs}"
            );
        }
    }

    #[tokio::test]
    async fn skips_build_dirs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("target")).unwrap();
        std::fs::write(d.path().join("target/x.rs"), "").unwrap();
        std::fs::write(d.path().join("keep.rs"), "").unwrap();
        let r = GlobTool::default()
            .execute(r#"{"pattern":"**/*.rs"}"#, &ctx(d.path()))
            .await;
        assert!(r.content.contains("keep.rs"), "{}", r.content);
        assert!(!r.content.contains("target/x.rs"), "{}", r.content);
        // Nothing but its name keeps it out, and the count reads as the whole answer.
        assert!(r.content.contains("Not searched"), "{}", r.content);
        assert!(
            r.content.contains(": target. To search one"),
            "{}",
            r.content
        );
    }
}
