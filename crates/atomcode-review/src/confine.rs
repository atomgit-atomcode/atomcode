//! Path-confinement middleware for the REVIEW agent.
//!
//! 1. Pins every read-only tool's path arguments inside the repo root (blocks
//!    `grep /` whole-container scans → OOM, and out-of-repo reads).
//! 2. Optional **review-scope allowlist**: when the driver knows the changed /
//!    reviewable file set, tools may only touch those files (and their ancestor
//!    directories for list/grep). Stops the model from `read_file`ing ignored
//!    siblings like `notes.md` after DefaultIgnore already dropped them from the diff.
//!
//! Mounted ONLY on the review agent (see [`crate::assemble`]); other
//! specializations are untouched.

use async_trait::async_trait;
use atomcode_kernel::middleware::{BeforeOutcome, ToolMiddleware};
use atomcode_kernel::request::RequestCtx;
use atomcode_kernel::tool::{Tool, ToolCall};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// JSON arg fields that carry a filesystem path across the review toolset
/// (read_file/grep/glob/list_directory/ast_grep/read_symbol/list_symbols/
/// find_references/blast_radius/file_dependencies/diagnostics). `paths` (ast_grep)
/// is the only array-valued one.
const PATH_KEYS: &[&str] = &["path", "file_path", "file", "dir", "paths"];

/// Tools that default to the working dir when no path is given. With an allowlist
/// we require an explicit in-scope path so they cannot re-scan the whole repo.
const PATH_SCOPED_TOOLS: &[&str] = &[
    "read_file",
    "grep",
    "glob",
    "list_directory",
    "ast_grep",
    "read_symbol",
    "list_symbols",
    "find_references",
    "blast_radius",
    "file_dependencies",
    "diagnostics",
];

/// Tools exempt from the review-scope ALLOWLIST (root confinement still applies).
///
/// `report_finding`'s `file_path` is data about a changed file, not a request to open it.
/// The diff header spells the path `b/src/a.rs`, weak models echo that spelling back, and
/// the allowlist's exact-prefix test then DENIES the report — a real finding is lost with a
/// message that gives no hint why. The downstream scope filter (`paths_match`, which is
/// suffix-boundary lenient) already rejects findings outside the changed files, so the
/// allowlist adds no safety here, only a silent-finding-loss channel.
const ALLOWLIST_EXEMPT_TOOLS: &[&str] = &["report_finding"];

/// Blocks review tool calls that escape the repo root, and optionally paths
/// outside the reviewable file set.
pub struct PathConfineMiddleware {
    root: PathBuf,
    /// Repo-relative paths (normalized, no `./` prefix). Empty `None` ⇒ root-only
    /// confinement (legacy). `Some(set)` ⇒ also require path ∈ set or ancestor of set.
    allow: Option<HashSet<PathBuf>>,
}

impl PathConfineMiddleware {
    /// `root` is the review repo (the agent's working_dir). Callers pass an
    /// already-canonicalized path (clix canonicalizes `--repo`); we normalize it
    /// lexically too so containment checks compare like-for-like.
    pub fn new(root: PathBuf) -> Self {
        // Strip the Windows `\\?\` verbatim prefix that `canonicalize` adds (clix
        // canonicalizes `--repo`). Without this, `root` carries a `VerbatimDisk("C:")`
        // prefix while model-supplied absolute paths normalize to a plain
        // `Disk("C:")` prefix, so `starts_with(root)` is ALWAYS false and every
        // in-repo absolute path is wrongly rejected on Windows.
        let root = atomcode_capabilities::pathnorm::strip_verbatim_path(&root);
        Self {
            root: normalize_lexical(&root),
            allow: None,
        }
    }

    /// Restrict tools to the given repo-relative reviewable paths (changed files
    /// after ignore/fold). Empty slice leaves root-only confinement.
    pub fn with_allowlist(mut self, paths: &[String]) -> Self {
        if paths.is_empty() {
            self.allow = None;
            return self;
        }
        let mut set = HashSet::with_capacity(paths.len());
        for p in paths {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            let rel = normalize_lexical(Path::new(p));
            // Drop absolute / escape attempts in the allowlist itself.
            if rel.is_absolute() || rel.components().any(|c| matches!(c, Component::ParentDir)) {
                continue;
            }
            if rel.as_os_str().is_empty() {
                continue;
            }
            set.insert(rel);
        }
        self.allow = if set.is_empty() { None } else { Some(set) };
        self
    }
}

#[async_trait]
impl ToolMiddleware for PathConfineMiddleware {
    async fn before(
        &self,
        call: &mut ToolCall,
        _tool: &Arc<dyn Tool>,
        _rt: &RequestCtx,
    ) -> BeforeOutcome {
        match check_arguments(&self.root, self.allow.as_ref(), &call.name, &call.arguments) {
            Ok(()) => BeforeOutcome::Proceed,
            Err(reason) => BeforeOutcome::deny(reason),
        }
    }
}

/// Reject if any path field escapes `root`, or (when `allow` is set) falls outside
/// the reviewable set. Unparseable args pass through — the tool will reject them.
fn check_arguments(
    root: &Path,
    allow: Option<&HashSet<PathBuf>>,
    tool_name: &str,
    args: &str,
) -> Result<(), String> {
    let v: serde_json::Value = match serde_json::from_str(args) {
        Ok(v) => v,
        Err(_) => return Ok(()),
    };
    // Findings are reports ABOUT changed files, not reads OF them (see
    // ALLOWLIST_EXEMPT_TOOLS): confine them to the repo root only.
    let allow = allow.filter(|_| !ALLOWLIST_EXEMPT_TOOLS.contains(&tool_name));

    let mut saw_path = false;
    for key in PATH_KEYS {
        match v.get(key) {
            Some(serde_json::Value::String(s)) => {
                saw_path = true;
                check_one(root, allow, s)?;
            }
            Some(serde_json::Value::Array(items)) => {
                for it in items {
                    if let Some(s) = it.as_str() {
                        saw_path = true;
                        check_one(root, allow, s)?;
                    }
                }
            }
            _ => {}
        }
    }

    // Allowlist + path-scoped tool + no path ⇒ would default to whole working_dir.
    if allow.is_some() && !saw_path && PATH_SCOPED_TOOLS.contains(&tool_name) {
        return Err(
            "path is required under review scope confinement; pass a path within the changed/reviewable files"
                .into(),
        );
    }
    Ok(())
}

fn check_one(root: &Path, allow: Option<&HashSet<PathBuf>>, raw: &str) -> Result<(), String> {
    let p = Path::new(raw);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    };
    let normalized = normalize_lexical(&joined);
    if !normalized.starts_with(root) {
        return Err(format!(
            "path '{raw}' is outside the review repository; review tools may only access files within the repo"
        ));
    }
    if let Some(existing) = existing_prefix(&joined) {
        if let (Ok(canon_root), Ok(canon_existing)) =
            (std::fs::canonicalize(root), std::fs::canonicalize(existing))
        {
            if !canon_existing.starts_with(canon_root) {
                return Err(format!(
                    "path '{raw}' is outside the review repository; review tools may only access files within the repo"
                ));
            }
        }
    }

    if let Some(allowed) = allow {
        let rel = match normalized.strip_prefix(root) {
            Ok(r) => r.to_path_buf(),
            Err(_) => {
                return Err(format!(
                    "path '{raw}' is outside the review repository; review tools may only access files within the repo"
                ));
            }
        };
        // Empty rel = repo root (".", "", absolute root). Not a useful review target
        // when we have a tighter allowlist — force an explicit scoped path.
        if rel.as_os_str().is_empty() {
            return Err(format!(
                "path '{raw}' is outside the review scope; tools may only access the changed/reviewable files (and their parent directories)"
            ));
        }
        if !path_in_review_scope(&rel, allowed) {
            return Err(format!(
                "path '{raw}' is outside the review scope; tools may only access the changed/reviewable files (and their parent directories){}",
                closest_allowed_hint(&rel, allowed)
            ));
        }
    }
    Ok(())
}

/// `rel` is allowed if it is an allowlisted file, or an ancestor directory of one
/// (so `list_directory` / scoped `grep` on a parent still work).
fn path_in_review_scope(rel: &Path, allowed: &HashSet<PathBuf>) -> bool {
    if allowed.contains(rel) {
        return true;
    }
    for f in allowed {
        if f.starts_with(rel) {
            return true;
        }
    }
    false
}

/// A deny message that names the path the caller probably meant. The diff's `b/`-prefixed
/// spelling (or a bare file name) is the usual cause of a scope rejection; a suggestion
/// turns a silent retry-until-the-loop-fuse into one corrected call.
fn closest_allowed_hint(rel: &Path, allowed: &HashSet<PathBuf>) -> String {
    let name = rel.file_name();
    let mut candidates: Vec<&PathBuf> = allowed
        .iter()
        .filter(|f| {
            f.as_path().ends_with(rel)
                || rel.ends_with(f.as_path())
                || (name.is_some() && f.file_name() == name)
        })
        .collect();
    if candidates.is_empty() {
        return String::new();
    }
    candidates.sort();
    let shown: Vec<String> = candidates
        .iter()
        .take(2)
        .map(|f| format!("`{}`", f.display()))
        .collect();
    format!("; did you mean {}?", shown.join(" or "))
}

/// Longest existing prefix of `p`, used to catch symlink escapes without requiring
/// the final path (or glob tail) to exist.
fn existing_prefix(p: &Path) -> Option<&Path> {
    for candidate in p.ancestors() {
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// Lexical normalization: drop `.` and resolve `..` against prior components.
/// This catches `../` escapes before the later existing-prefix symlink check.
fn normalize_lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("/work/repo")
    }

    fn allow(files: &[&str]) -> HashSet<PathBuf> {
        files.iter().map(|f| PathBuf::from(f)).collect()
    }

    #[test]
    fn rejects_grep_root() {
        // The actual production failure: `grep /` scanned the whole container → OOM.
        assert!(check_arguments(&root(), None, "grep", r#"{"pattern":"foo","path":"/"}"#).is_err());
    }

    #[test]
    fn allows_relative_inside_repo() {
        assert!(check_arguments(&root(), None, "read_file", r#"{"file_path":"src/a.rs"}"#).is_ok());
    }

    #[test]
    fn allows_absolute_inside_repo() {
        assert!(check_arguments(
            &root(),
            None,
            "read_file",
            r#"{"file_path":"/work/repo/src/a.rs"}"#
        )
        .is_ok());
    }

    #[test]
    fn rejects_parent_escape() {
        assert!(check_arguments(
            &root(),
            None,
            "read_file",
            r#"{"file_path":"../../etc/passwd"}"#
        )
        .is_err());
    }

    #[test]
    fn rejects_absolute_outside_repo() {
        assert!(
            check_arguments(&root(), None, "read_file", r#"{"file_path":"/etc/passwd"}"#).is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("link")).unwrap();

        let root = std::fs::canonicalize(&repo).unwrap();
        assert!(check_arguments(
            &root,
            None,
            "read_file",
            r#"{"file_path":"link/secret.txt"}"#
        )
        .is_err());
    }

    #[test]
    fn pattern_with_slash_not_treated_as_path() {
        // grep with no `path` field: a regex pattern containing '/' must NOT be
        // mistaken for a path argument. Without allowlist this still passes.
        assert!(check_arguments(&root(), None, "grep", r#"{"pattern":"a/b/c"}"#).is_ok());
    }

    #[test]
    fn array_paths_any_escape_blocks() {
        // ast_grep `paths`: one inside, one escaping → blocked; all inside → ok.
        assert!(check_arguments(&root(), None, "ast_grep", r#"{"paths":["src","/etc"]}"#).is_err());
        assert!(check_arguments(&root(), None, "ast_grep", r#"{"paths":["src","lib"]}"#).is_ok());
    }

    #[test]
    fn missing_path_field_passes_without_allowlist() {
        // grep default path "." (field absent) → tool resolves to working_dir, safe
        // when we only confine to repo root.
        assert!(check_arguments(&root(), None, "grep", r#"{"pattern":"foo"}"#).is_ok());
    }

    #[test]
    fn unparseable_args_pass_through() {
        assert!(check_arguments(&root(), None, "read_file", "not json").is_ok());
    }

    #[test]
    fn allowlist_allows_changed_file() {
        let a = allow(&["pkg/conanfile.py", "pkg/patches/a.patch"]);
        assert!(check_arguments(
            &root(),
            Some(&a),
            "read_file",
            r#"{"file_path":"pkg/conanfile.py"}"#
        )
        .is_ok());
        assert!(check_arguments(
            &root(),
            Some(&a),
            "read_file",
            r#"{"file_path":"/work/repo/pkg/patches/a.patch"}"#
        )
        .is_ok());
    }

    #[test]
    fn allowlist_allows_ancestor_dir() {
        let a = allow(&["pkg/conanfile.py"]);
        assert!(check_arguments(&root(), Some(&a), "list_directory", r#"{"path":"pkg"}"#).is_ok());
    }

    #[test]
    fn allowlist_rejects_sibling_not_in_scope() {
        // The production anomaly: notes.md ignored from diff but still read_file'd.
        let a = allow(&["pkg/conanfile.py", "pkg/patches/a.patch"]);
        let err = check_arguments(
            &root(),
            Some(&a),
            "read_file",
            r#"{"file_path":"pkg/notes.md"}"#,
        );
        assert!(err.is_err(), "notes.md must be denied");
        let msg = err.unwrap_err();
        assert!(
            msg.contains("review scope"),
            "message should mention scope: {msg}"
        );
    }

    #[test]
    fn allowlist_rejects_unrelated_path() {
        let a = allow(&["pkg/conanfile.py"]);
        assert!(check_arguments(
            &root(),
            Some(&a),
            "read_file",
            r#"{"file_path":"other/main.go"}"#
        )
        .is_err());
    }

    #[test]
    fn allowlist_requires_path_on_scoped_tools() {
        let a = allow(&["pkg/a.go"]);
        assert!(check_arguments(&root(), Some(&a), "grep", r#"{"pattern":"foo"}"#).is_err());
        assert!(check_arguments(&root(), Some(&a), "list_directory", r#"{}"#).is_err());
    }

    #[test]
    fn allowlist_rejects_repo_root_dot() {
        let a = allow(&["pkg/a.go"]);
        assert!(
            check_arguments(&root(), Some(&a), "grep", r#"{"pattern":"x","path":"."}"#).is_err()
        );
    }

    #[test]
    fn with_allowlist_builder() {
        let mw = PathConfineMiddleware::new(root()).with_allowlist(&[
            "pkg/a.go".into(),
            "".into(),
            "  ".into(),
        ]);
        assert!(mw.allow.as_ref().unwrap().contains(Path::new("pkg/a.go")));
        assert_eq!(mw.allow.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn allowlist_does_not_reject_a_report_finding_on_a_changed_file() {
        // `report_finding` arguments carry the path the diff header spells — `b/src/a.rs`
        // — which the exact-prefix allowlist rejected, silently dropping a real finding.
        let a = allow(&["src/a.rs"]);
        let args = r#"{"title":"t","body":"b","priority":"P1","confidence":0.9,"file_path":"src/a.rs","line_start":1,"line_end":2}"#;
        assert!(check_arguments(&root(), Some(&a), "report_finding", args).is_ok());
        let prefixed = args.replace("src/a.rs", "b/src/a.rs");
        assert!(
            check_arguments(&root(), Some(&a), "report_finding", &prefixed).is_ok(),
            "b/-prefixed spelling of a changed file must be reportable"
        );
    }

    #[test]
    fn report_finding_is_still_confined_to_the_repo_root() {
        let a = allow(&["src/a.rs"]);
        let args = r#"{"title":"t","body":"b","priority":"P1","confidence":0.9,"file_path":"/etc/passwd","line_start":1,"line_end":2}"#;
        let err = check_arguments(&root(), Some(&a), "report_finding", args).unwrap_err();
        assert!(err.contains("outside the review repository"), "{err}");
    }

    #[test]
    fn scope_denial_names_the_path_the_caller_meant() {
        let a = allow(&["pkg/conanfile.py"]);
        let err = check_arguments(
            &root(),
            Some(&a),
            "read_file",
            r#"{"file_path":"conanfile.py"}"#,
        )
        .unwrap_err();
        assert!(
            err.contains("did you mean `pkg/conanfile.py`"),
            "denial must point at the in-scope spelling: {err}"
        );
    }
}
