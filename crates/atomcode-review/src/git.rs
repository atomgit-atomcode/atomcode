//! The changes a review covers, as git tells them.
//!
//! The diff is asked for in one fixed shape, whatever the person's own git settings say:
//! the code reading it knows `a/` and `b/`, and with `diff.external` set there would be no
//! diff to read at all.

use atomcode_i18n::product::{t, Msg};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use atomcode_capabilities::tools::SensitivePaths;
use atomcode_capabilities::ProductDirs;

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
pub fn local_diff(
    dir: &Path,
    base: Option<&str>,
    staged: bool,
    dirs: &ProductDirs,
) -> Result<String, String> {
    let scope = match base {
        _ if staged => ReviewScope::Staged,
        Some(base) => ReviewScope::Range {
            base: base.into(),
            head: "HEAD".into(),
        },
        None => ReviewScope::WorkingTree,
    };
    git_diff(dir, &scope, &[], dirs).map(|scoped| scoped.diff)
}

pub(crate) fn git_diff(
    dir: &Path,
    scope: &ReviewScope,
    paths: &[String],
    dirs: &ProductDirs,
) -> Result<ScopedDiff, String> {
    let mut cmd = git(dir);
    cmd.args([
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--full-index",
        "--submodule=short",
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
            let (from, how) = fork_point(dir, &base_oid, &head_oid)?;
            cmd.arg(from).arg(&head_oid);
            let count = rev_count(dir, &base_oid, &head_oid)?;
            (format!("{base}...{head}{how}"), Some(count))
        }
        ReviewScope::Commit { rev } => {
            let oid = resolve_commit(dir, rev)?;
            cmd.arg(parent_of(dir, rev, &oid)?).arg(&oid);
            (format!("commit {rev}"), Some(1))
        }
        ReviewScope::LegacyBase { base } => {
            top = Some(work_tree(dir)?);
            let base_oid = resolve_commit(dir, base)?;
            let head_oid = resolve_commit(dir, "HEAD")?;
            let (from, how) = fork_point(dir, &base_oid, &head_oid)?;
            cmd.arg(from);
            let count = rev_count(dir, &base_oid, &head_oid)?;
            (format!("{base}..working tree{how}"), Some(count))
        }
    };
    // The `--` is there without paths too: a file called `HEAD` is not the commit.
    cmd.arg("--").args(paths);
    let out = run(cmd, "git diff")?;
    let mut diff = String::from_utf8_lossy(&out).into_owned();
    if let Some(top) = top {
        add_new_files(&mut diff, dir, &top, paths, &SensitivePaths::of(dirs))?;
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
        .args(["-c", "core.quotePath=false", "-c", "diff.relative=false"])
        // An empty line of context without its space reads as no line at all.
        .args(["-c", "diff.suppressBlankEmpty=false"]);
    atomcode_capabilities::process_utils::suppress_console_window_sync(&mut cmd);
    cmd
}

fn run(mut cmd: Command, what: &str) -> Result<Vec<u8>, String> {
    let out = cmd.output().map_err(|e| {
        t(Msg::ReviewRunGitFailed {
            error: &e.to_string(),
        })
        .into_owned()
    })?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(t(Msg::ReviewGitStepFailed {
            step: what,
            error: stderr.trim(),
        })
        .into_owned())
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
/// would read as undone here. Two histories that never met are compared directly, which
/// comes back as a note for the label; one that is cut short may just not show where.
fn fork_point(dir: &Path, base: &str, head: &str) -> Result<(String, &'static str), String> {
    let mut cmd = git(dir);
    cmd.args(["merge-base", base, head]);
    let met = line(cmd, "git merge-base").ok();
    if let Some(oid) = met.filter(|oid| !oid.is_empty()) {
        return Ok((oid, ""));
    }
    let mut cmd = git(dir);
    cmd.args(["rev-parse", "--is-shallow-repository"]);
    if line(cmd, "git rev-parse")? == "true" {
        return Err(t(Msg::ReviewShallowHistoriesDoNotMeet).into_owned());
    }
    Ok((base.to_string(), " (no common history, compared directly)"))
}

/// What the commit `oid`, asked for as `rev`, is compared with: its first parent, so that a
/// merge shows what it brought in. The first commit of all has none, and `<oid>^!` would
/// compare it with the working tree.
fn parent_of(dir: &Path, rev: &str, oid: &str) -> Result<String, String> {
    if let Ok(parent) = resolve_commit(dir, &format!("{oid}^1")) {
        return Ok(parent);
    }
    let mut cmd = git(dir);
    cmd.args(["cat-file", "-p", oid]);
    let commit = run(cmd, "git cat-file")?;
    let mut headers = commit
        .split(|byte| *byte == b'\n')
        .take_while(|line| !line.is_empty());
    if headers.any(|line| line.starts_with(b"parent ")) {
        return Err(t(Msg::ReviewShallowParentMissing { rev }).into_owned());
    }
    empty_tree(dir)
}

fn resolve_commit(dir: &Path, rev: &str) -> Result<String, String> {
    let rev = rev.trim();
    if rev.is_empty() {
        return Err(t(Msg::ReviewGitRefEmpty).into_owned());
    }
    let mut cmd = git(dir);
    cmd.args([
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{rev}^{{commit}}"),
    ]);
    line(cmd, "git rev-parse")
        .map_err(|e| t(Msg::ReviewGitRefInvalid { rev, error: &e }).into_owned())
}

fn rev_count(dir: &Path, base: &str, head: &str) -> Result<usize, String> {
    let mut cmd = git(dir);
    cmd.args(["rev-list", "--count", &format!("{base}..{head}")]);
    line(cmd, "git rev-list")?
        .parse()
        .map_err(|e: std::num::ParseIntError| {
            t(Msg::ReviewRevListCountInvalid {
                error: &e.to_string(),
            })
            .into_owned()
        })
}

/// Append the files git does not know yet, each as the diff that would add it. `git diff`
/// leaves them out, so whatever was written since the last commit went unreviewed.
fn add_new_files(
    diff: &mut String,
    dir: &Path,
    top: &Path,
    paths: &[String],
    sensitive: &SensitivePaths,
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
        // Nobody put it into git, and nobody was asked whether the model may read it.
        let limit = if sensitive.names_a_secret(top, &name) {
            None
        } else {
            let room = NEW_FILES_BYTES.saturating_sub(diff.len() - start) as u64;
            Some(NEW_FILE_BYTES.min(room))
        };
        add_new_file(diff, top, &name, limit);
    }
    Ok(())
}

/// `limit` is how large it may be to be shown, `None` for one that never is.
fn add_new_file(diff: &mut String, top: &Path, name: &str, limit: Option<u64>) {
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
        if limit.is_none_or(|limit| meta.len() > limit) {
            return Ok(None);
        }
        std::fs::read(&path).map(Some)
    });
    let (old, new) = (header_path("a/", name), header_path("b/", name));
    diff.push_str(&format!("diff --git {old} {new}\nnew file mode {mode}\n"));
    let bytes = match contents {
        Ok(Some(bytes)) => bytes,
        Ok(None) if limit.is_none() => {
            return diff.push_str("(may hold secrets: contents not shown)\n");
        }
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

    fn dirs() -> ProductDirs {
        ProductDirs::new("/nowhere/tree", ".tree")
    }

    fn scoped(dir: &Path, scope: &ReviewScope, paths: &[String]) -> Result<ScopedDiff, String> {
        git_diff(dir, scope, paths, &dirs())
    }

    fn diff(dir: &Path, scope: ReviewScope) -> String {
        scoped(dir, &scope, &[]).unwrap().diff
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
            let scoped = scoped(root, &ReviewScope::WorkingTree, &[path.into()]).unwrap();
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
        add_new_file(&mut got, dir.path(), "big.txt", Some(9));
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
        let error = scoped(dir.path(), &ReviewScope::WorkingTree, &[])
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
        let scoped = scoped(root, &range, &[]).unwrap();
        assert_eq!(
            changed_files(&scoped.diff),
            ["feature.rs"],
            "{}",
            scoped.diff
        );
        assert_eq!(scoped.commit_count, Some(1));
        let local = local_diff(root, Some("main"), false, &dirs()).unwrap();
        assert_eq!(local, scoped.diff);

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
    fn a_new_file_that_may_hold_secrets_is_named_without_its_contents() {
        let dir = repo();
        let root = dir.path();
        let hidden = [
            ".env",
            "certs/server.key",
            "certs/server.pem",
            "deploy/id_rsa",
            "web/.env.local",
        ];
        for name in hidden {
            write(root, name, "hunter2\n");
        }
        write(root, ".env.example", "NAME=value\n");
        write(root, "keys.rs", "fn keys() {}\n");
        let got = diff(root, ReviewScope::WorkingTree);
        assert!(!got.contains("hunter2"), "{got}");
        assert_eq!(got.matches("contents not shown").count(), hidden.len());
        assert!(got.contains("+NAME=value"), "{got}");
        assert!(got.contains("+fn keys() {}"), "{got}");
        // They are changes all the same.
        let mut all = changed_files(&got);
        all.sort();
        let mut expected = hidden.to_vec();
        expected.extend([".env.example", "keys.rs"]);
        expected.sort();
        assert_eq!(all, expected);
        let local = local_diff(root, None, false, &dirs()).unwrap();
        assert_eq!(local, got);
    }

    #[test]
    fn where_the_repository_lies_hides_none_of_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("secrets/.kube/project");
        std::fs::create_dir_all(&root).unwrap();
        sh(&root, &["init", "-q"]);
        write(&root, "new.rs", "fn n() {}\n");
        assert!(diff(&root, ReviewScope::WorkingTree).contains("+fn n() {}"));
    }

    #[test]
    fn a_clone_that_is_cut_short_says_so() {
        let dir = repo();
        let root = dir.path();
        sh(root, &["checkout", "-qb", "feature"]);
        commit(root, "feature.rs", "fn f() {}\n");
        sh(root, &["checkout", "-q", "main"]);
        commit(root, "later.rs", "fn l() {}\n");

        let clone = tempfile::tempdir().unwrap();
        let from = format!("file://{}", root.display().to_string().replace('\\', "/"));
        let into = clone.path().join("c");
        let into_arg = into.to_str().unwrap();
        sh(
            root,
            &[
                "clone",
                "-q",
                "--depth=1",
                "--no-single-branch",
                &from,
                into_arg,
            ],
        );
        let range = ReviewScope::Range {
            base: "origin/main".into(),
            head: "origin/feature".into(),
        };
        let commit = ReviewScope::Commit { rev: "HEAD".into() };
        for scope in [range, commit] {
            let error = scoped(&into, &scope, &[]).err().unwrap();
            assert!(error.contains("--unshallow"), "{error}");
        }
    }

    #[test]
    fn histories_that_never_met_are_compared_directly() {
        let dir = repo();
        let root = dir.path();
        sh(root, &["checkout", "-q", "--orphan", "other"]);
        commit(root, "b.rs", "fn b() {}\n");
        let range = ReviewScope::Range {
            base: "main".into(),
            head: "other".into(),
        };
        let scoped = scoped(root, &range, &[]).unwrap();
        assert_eq!(changed_files(&scoped.diff), ["b.rs"], "{}", scoped.diff);
        assert!(
            scoped.label.contains("no common history"),
            "{}",
            scoped.label
        );
    }

    #[test]
    fn the_diff_has_one_shape_whatever_git_is_set_to() {
        let dir = repo();
        let root = dir.path();
        commit(root, "文档.md", "\none\n");
        write(root, "文档.md", "\ntwo\n");
        let plain = diff(root, ReviewScope::WorkingTree);
        assert_eq!(changed_files(&plain), ["文档.md"], "{plain}");
        assert!(plain.contains("+++ b/文档.md"), "{plain}");
        for (key, value) in [
            ("diff.noprefix", "true"),
            ("diff.mnemonicPrefix", "true"),
            ("diff.external", "echo"),
            ("core.quotePath", "true"),
            ("color.ui", "always"),
            ("diff.suppressBlankEmpty", "true"),
        ] {
            sh(root, &["config", key, value]);
            assert_eq!(diff(root, ReviewScope::WorkingTree), plain, "{key}");
            sh(root, &["config", "--unset", key]);
        }
    }
}
