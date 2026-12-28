//! The changes a review covers, as git tells them.
//!
//! The diff is asked for in one fixed shape, whatever the person's own git settings say:
//! the code reading it knows `a/` and `b/`, and with `diff.external` set there would be no
//! diff to read at all.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A new file larger than this is named without its contents,
const NEW_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// and so are those that come after this much of them.
const NEW_FILES_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone)]
pub(crate) enum ReviewScope {
    WorkingTree,
    Staged,
    Range { base: String, head: String },
    Commit { rev: String },
    LegacyBase { base: String },
}

pub(crate) struct ScopedDiff {
    pub diff: String,
    pub label: String,
    pub commit_count: Option<usize>,
}

/// The uncommitted changes, the `staged` ones, or those made on this branch since it left
/// `base`: what `atomcode review` looks at when it is given no diff.
pub fn local_diff(dir: &Path, base: Option<&str>, staged: bool) -> Result<String, String> {
    let scope = match base {
        _ if staged => ReviewScope::Staged,
        Some(base) => ReviewScope::Range {
            base: base.into(),
            head: "HEAD".into(),
        },
        None => ReviewScope::WorkingTree,
    };
    git_diff(dir, &scope, &[]).map(|scoped| scoped.diff)
}

pub(crate) fn git_diff(
    dir: &Path,
    scope: &ReviewScope,
    paths: &[String],
) -> Result<ScopedDiff, String> {
    let mut cmd = git(dir);
    cmd.args([
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--full-index",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ]);
    // Set where the working tree is part of the scope, and with it the files git does not
    // know yet.
    let mut top = None;
    let (label, commit_count) = match scope {
        ReviewScope::WorkingTree => {
            top = Some(work_tree(dir)?);
            match resolve_commit(dir, "HEAD") {
                Ok(_) => cmd.arg("HEAD"),
                // Nothing is committed yet, so everything is a change.
                Err(_) => cmd.arg(empty_tree(dir)?),
            };
            ("working tree vs HEAD".to_string(), None)
        }
        ReviewScope::Staged => {
            cmd.arg("--cached");
            ("staged changes".to_string(), None)
        }
        ReviewScope::Range { base, head } => {
            let base_oid = resolve_commit(dir, base)?;
            let head_oid = resolve_commit(dir, head)?;
            cmd.arg(fork_point(dir, &base_oid, &head_oid))
                .arg(&head_oid);
            let count = rev_count(dir, &base_oid, &head_oid)?;
            (format!("{base}...{head}"), Some(count))
        }
        ReviewScope::Commit { rev } => {
            let oid = resolve_commit(dir, rev)?;
            // Against the first parent: a merge then shows what it brought in. The first
            // commit has none, and `<oid>^!` would compare it with the working tree.
            let parent = resolve_commit(dir, &format!("{oid}^1")).or_else(|_| empty_tree(dir))?;
            cmd.arg(parent).arg(&oid);
            (format!("commit {rev}"), Some(1))
        }
        ReviewScope::LegacyBase { base } => {
            top = Some(work_tree(dir)?);
            let base_oid = resolve_commit(dir, base)?;
            let head_oid = resolve_commit(dir, "HEAD")?;
            cmd.arg(fork_point(dir, &base_oid, &head_oid));
            let count = rev_count(dir, &base_oid, &head_oid)?;
            (format!("{base}..working tree"), Some(count))
        }
    };
    // The `--` is there without paths too: a file called `HEAD` is not the commit.
    cmd.arg("--").args(paths);
    let out = run(cmd, "git diff")?;
    let mut diff = String::from_utf8_lossy(&out).into_owned();
    if let Some(top) = top {
        add_new_files(&mut diff, dir, &top, paths)?;
    }
    Ok(ScopedDiff {
        diff,
        label,
        commit_count,
    })
}

fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        // Looking must not hold the index lock a commit of the person's may need.
        .env("GIT_OPTIONAL_LOCKS", "0")
        // Paths as they are, not `\346\226\207`, and all of them from the top.
        .args(["-c", "core.quotePath=false", "-c", "diff.relative=false"]);
    atomcode_capabilities::process_utils::suppress_console_window_sync(&mut cmd);
    cmd
}

fn run(mut cmd: Command, what: &str) -> Result<Vec<u8>, String> {
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(format!("{what} failed: {}", stderr.trim()))
    }
}

/// The one line `git` answers with.
fn line(cmd: Command, what: &str) -> Result<String, String> {
    let out = run(cmd, what)?;
    let text = String::from_utf8_lossy(&out);
    Ok(text.trim_end_matches(['\r', '\n']).to_string())
}

fn work_tree(dir: &Path) -> Result<PathBuf, String> {
    let mut cmd = git(dir);
    cmd.args(["rev-parse", "--show-toplevel"]);
    line(cmd, "git rev-parse").map(PathBuf::from)
}

/// The tree with nothing in it. Its name depends on the repository's hash.
fn empty_tree(dir: &Path) -> Result<String, String> {
    let mut cmd = git(dir);
    cmd.args(["hash-object", "-t", "tree", "--stdin"]);
    line(cmd, "git hash-object")
}

/// Where `head` left `base`. Compared with `base` itself, what was committed there since
/// would read as undone here. Two histories that never met are compared directly.
fn fork_point(dir: &Path, base: &str, head: &str) -> String {
    let mut cmd = git(dir);
    cmd.args(["merge-base", base, head]);
    line(cmd, "git merge-base")
        .ok()
        .filter(|oid| !oid.is_empty())
        .unwrap_or_else(|| base.to_string())
}

fn resolve_commit(dir: &Path, rev: &str) -> Result<String, String> {
    let rev = rev.trim();
    if rev.is_empty() {
        return Err("git ref cannot be empty".into());
    }
    let mut cmd = git(dir);
    cmd.args([
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{rev}^{{commit}}"),
    ]);
    line(cmd, "git rev-parse").map_err(|e| format!("invalid git ref `{rev}`: {e}"))
}

fn rev_count(dir: &Path, base: &str, head: &str) -> Result<usize, String> {
    let mut cmd = git(dir);
    cmd.args(["rev-list", "--count", &format!("{base}..{head}")]);
    line(cmd, "git rev-list")?
        .parse()
        .map_err(|e| format!("invalid git rev-list count: {e}"))
}

/// Append the files git does not know yet, each as the diff that would add it. `git diff`
/// leaves them out, so whatever was written since the last commit went unreviewed.
fn add_new_files(
    diff: &mut String,
    dir: &Path,
    top: &Path,
    paths: &[String],
) -> Result<(), String> {
    let mut cmd = git(dir);
    cmd.args([
        "ls-files",
        "--others",
        "--exclude-standard",
        "--full-name",
        "-z",
        "--",
    ]);
    if paths.is_empty() {
        // The whole repository, as `git diff` takes it, not only the directory we are in.
        cmd.arg(":/");
    } else {
        cmd.args(paths);
    }
    let listed = run(cmd, "git ls-files")?;
    let start = diff.len();
    for name in listed.split(|byte| *byte == 0) {
        let name = String::from_utf8_lossy(name);
        // A repository of its own inside this one is listed as a directory.
        if name.is_empty() || name.ends_with('/') {
            continue;
        }
        let room = NEW_FILES_BYTES.saturating_sub(diff.len() - start) as u64;
        add_new_file(diff, top, &name, NEW_FILE_BYTES.min(room));
    }
    Ok(())
}

fn add_new_file(diff: &mut String, top: &Path, name: &str, limit: u64) {
    let path = top.join(name);
    let mut mode = "100644";
    let contents = std::fs::symlink_metadata(&path).and_then(|meta| {
        if meta.file_type().is_symlink() {
            mode = "120000";
            let target = std::fs::read_link(&path)?;
            return Ok(Some(target.to_string_lossy().into_owned().into_bytes()));
        }
        if is_executable(&meta) {
            mode = "100755";
        }
        if meta.len() > limit {
            return Ok(None);
        }
        std::fs::read(&path).map(Some)
    });
    let (old, new) = (header_path("a/", name), header_path("b/", name));
    diff.push_str(&format!("diff --git {old} {new}\nnew file mode {mode}\n"));
    let bytes = match contents {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return diff.push_str("(too large: contents not shown)\n"),
        Err(e) => return diff.push_str(&format!("(contents not shown: {e})\n")),
    };
    if bytes.iter().take(8000).any(|byte| *byte == 0) {
        diff.push_str(&format!("Binary files /dev/null and {new} differ\n"));
        return;
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines = text.split_inclusive('\n').count();
    if lines == 0 {
        return;
    }
    diff.push_str(&format!(
        "--- /dev/null\n+++ {new}\n@@ -0,0 +1,{lines} @@\n"
    ));
    for line in text.split_inclusive('\n') {
        diff.push('+');
        diff.push_str(line);
    }
    if !text.ends_with('\n') {
        diff.push_str("\n\\ No newline at end of file\n");
    }
}

/// A path the way git writes it in a header: quoted when a character in it would end the
/// line or the quotes.
fn header_path(prefix: &str, name: &str) -> String {
    let special = |c: char| c.is_ascii_control() || matches!(c, '"' | '\\');
    if !name.contains(special) {
        return format!("{prefix}{name}");
    }
    let mut out = format!("\"{prefix}");
    for c in name.chars() {
        if c.is_ascii_control() {
            out.push_str(&format!("\\{:03o}", c as u32));
        } else {
            if special(c) {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out.push('"');
    out
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_batches::changed_files;

    fn sh(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(dir: &Path, name: &str, text: impl AsRef<[u8]>) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn commit(dir: &Path, name: &str, text: &str) {
        write(dir, name, text);
        sh(dir, &["add", "-A"]);
        sh(dir, &["commit", "--no-verify", "-qm", name]);
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        sh(dir.path(), &["init", "-q"]);
        // Whatever the machine's default is called.
        sh(dir.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
        commit(dir.path(), "a.rs", "fn a() {}\n");
        dir
    }

    fn diff(dir: &Path, scope: ReviewScope) -> String {
        git_diff(dir, &scope, &[]).unwrap().diff
    }

    #[test]
    fn files_git_does_not_know_yet_are_part_of_the_working_tree() {
        let dir = repo();
        let root = dir.path();
        write(root, ".gitignore", "out/\n");
        write(root, "out/built.txt", "no\n");
        write(root, "src/新 文件.rs", "fn one() {}\nfn two() {}");
        write(root, "empty.txt", "");
        write(root, "logo.bin", b"\x89\0\x01");

        // From a directory further down it is still the whole repository.
        for cwd in [root.to_path_buf(), root.join("src")] {
            let got = diff(&cwd, ReviewScope::WorkingTree);
            assert_eq!(
                changed_files(&got),
                [".gitignore", "empty.txt", "logo.bin", "src/新 文件.rs"],
                "{got}"
            );
            assert!(
                got.contains(
                    "--- /dev/null\n+++ b/src/新 文件.rs\n@@ -0,0 +1,2 @@\n+fn one() {}\n+fn two() {}\n\\ No newline at end of file\n"
                ),
                "{got}"
            );
            assert!(got.contains("Binary files /dev/null and b/logo.bin differ"));
        }

        let only = |path: &str| {
            let scoped = git_diff(root, &ReviewScope::WorkingTree, &[path.into()]).unwrap();
            changed_files(&scoped.diff)
        };
        assert_eq!(only("src"), ["src/新 文件.rs"]);
        // `git diff` is right about these: nothing is staged, nothing was committed.
        assert_eq!(diff(root, ReviewScope::Staged), "");
        let head = ReviewScope::Range {
            base: "HEAD".into(),
            head: "HEAD".into(),
        };
        assert_eq!(diff(root, head), "");
    }

    #[test]
    fn a_new_file_over_the_limit_is_named_without_its_contents() {
        let dir = repo();
        write(dir.path(), "big.txt", "0123456789");
        let mut got = String::new();
        add_new_file(&mut got, dir.path(), "big.txt", 9);
        assert!(got.contains("contents not shown") && !got.contains("0123"));
        assert_eq!(changed_files(&got), ["big.txt"]);
    }

    #[test]
    fn a_path_that_needs_quotes_is_read_back_as_it_was() {
        for name in ["plain/中文 a.rs", "tab\t\"quoted\"\\x.rs"] {
            let (old, new) = (header_path("a/", name), header_path("b/", name));
            let header = format!("diff --git {old} {new}\nnew file mode 100644\n");
            assert_eq!(changed_files(&header), [name], "{header}");
        }
    }

    #[test]
    fn a_repository_without_a_commit_can_be_reviewed() {
        let dir = tempfile::tempdir().unwrap();
        sh(dir.path(), &["init", "-q"]);
        write(dir.path(), "staged.rs", "fn s() {}\n");
        sh(dir.path(), &["add", "staged.rs"]);
        write(dir.path(), "new.rs", "fn n() {}\n");
        let got = diff(dir.path(), ReviewScope::WorkingTree);
        assert_eq!(changed_files(&got), ["staged.rs", "new.rs"], "{got}");
    }

    #[test]
    fn a_directory_without_git_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let error = git_diff(dir.path(), &ReviewScope::WorkingTree, &[])
            .err()
            .unwrap();
        // What follows is git's own message, in the language of the machine.
        assert!(error.starts_with("git rev-parse failed: "), "{error}");
    }

    #[test]
    fn a_range_leaves_out_what_the_base_did_since() {
        let dir = repo();
        let root = dir.path();
        sh(root, &["checkout", "-qb", "feature"]);
        commit(root, "feature.rs", "fn f() {}\n");
        sh(root, &["checkout", "-q", "main"]);
        commit(root, "later.rs", "fn l() {}\n");
        sh(root, &["checkout", "-q", "feature"]);

        let range = ReviewScope::Range {
            base: "main".into(),
            head: "feature".into(),
        };
        let scoped = git_diff(root, &range, &[]).unwrap();
        assert_eq!(
            changed_files(&scoped.diff),
            ["feature.rs"],
            "{}",
            scoped.diff
        );
        assert_eq!(scoped.commit_count, Some(1));
        assert_eq!(local_diff(root, Some("main"), false).unwrap(), scoped.diff);

        write(root, "new.rs", "fn n() {}\n");
        let base = ReviewScope::LegacyBase {
            base: "main".into(),
        };
        let got = diff(root, base);
        assert_eq!(changed_files(&got), ["feature.rs", "new.rs"], "{got}");
    }

    #[test]
    fn a_commit_is_compared_with_its_parent() {
        let dir = repo();
        let root = dir.path();
        let commit_scope = |rev: &str| ReviewScope::Commit { rev: rev.into() };
        // Not with the file being worked on.
        write(root, "a.rs", "fn unfinished() {}\n");
        let first = diff(root, commit_scope("HEAD"));
        assert!(first.contains("+fn a() {}"), "{first}");
        assert!(!first.contains("unfinished"), "{first}");
        sh(root, &["checkout", "-q", "--", "a.rs"]);

        sh(root, &["checkout", "-qb", "feature"]);
        commit(root, "feature.rs", "fn f() {}\n");
        sh(root, &["checkout", "-q", "main"]);
        commit(root, "later.rs", "fn l() {}\n");
        sh(root, &["merge", "-q", "--no-edit", "feature"]);
        let merge = diff(root, commit_scope("HEAD"));
        assert_eq!(changed_files(&merge), ["feature.rs"], "{merge}");
    }

    #[test]
    fn the_diff_has_one_shape_whatever_git_is_set_to() {
        let dir = repo();
        let root = dir.path();
        commit(root, "文档.md", "one\n");
        write(root, "文档.md", "two\n");
        let plain = diff(root, ReviewScope::WorkingTree);
        assert_eq!(changed_files(&plain), ["文档.md"], "{plain}");
        assert!(plain.contains("+++ b/文档.md"), "{plain}");
        for (key, value) in [
            ("diff.noprefix", "true"),
            ("diff.mnemonicPrefix", "true"),
            ("diff.external", "echo"),
            ("core.quotePath", "true"),
            ("color.ui", "always"),
        ] {
            sh(root, &["config", key, value]);
            assert_eq!(diff(root, ReviewScope::WorkingTree), plain, "{key}");
            sh(root, &["config", "--unset", key]);
        }
    }
}
