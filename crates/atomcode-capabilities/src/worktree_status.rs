//! What the checkout looks like right now, as git sees it.
//!
//! **A different question from `/diff`'s default, not a deeper version of it.**
//! The session's own diff answers "what has this agent done"; this answers "how
//! dirty is my tree" — including everything a person changed in their editor
//! before the session started, and everything they staged by hand. A coding
//! session asks the first more often, which is why it is the default; but the
//! second is the one you need before committing, and it was the only one the
//! classic front end had (`docs/plans/2026-09-23-tuix-parity-remaining.md`,
//! 决策 1: both, with the session's as the default).
//!
//! **Not the checkpoint repo.** [`crate::session::rewind`] runs git against a
//! shadow `--git-dir` holding this session's snapshots; the answer here comes
//! from the person's own repository, and the two must never be confused — a
//! file staged in the shadow repo means nothing to anybody.
//!
//! The parsing is separated from the running for the usual reason: `git
//! status`'s output format is the whole of what is worth judging here, and a
//! judgement that needed a repository on disk to reach it would be judging
//! `git` as much as this.

#[cfg(feature = "tools")]
pub(crate) mod detail;
mod task_probe;
pub use task_probe::{inspect, is_start_reminder, WorktreeStatus};

use std::path::{Path, PathBuf};
use std::process::Command;

/// What happened to one file, on one side.
///
/// Git spells these as letters in `git status --porcelain`; they are named here
/// because a screen that drew `R` would be asking every reader to know git's
/// alphabet, and because the set is closed — an unknown letter is
/// [`Status::Other`] rather than a parse failure, so a future git cannot make
/// this refuse to answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Status {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    /// Not in the index at all: a new file nobody has told git about.
    Untracked,
    /// A merge left both sides in it.
    Conflicted,
    /// A letter this build does not know. Shown as changed rather than dropped.
    Other,
}

impl Status {
    fn from_letter(c: u8) -> Option<Self> {
        Some(match c {
            b' ' => return None,
            b'A' => Self::Added,
            b'M' => Self::Modified,
            b'D' => Self::Deleted,
            b'R' => Self::Renamed,
            b'C' => Self::Copied,
            b'?' => Self::Untracked,
            b'U' => Self::Conflicted,
            _ => Self::Other,
        })
    }
}

/// One file the checkout has something to say about.
///
/// **Both sides, separately.** Git tracks the index and the working tree
/// independently, and a file can be modified in both — staged one way and
/// edited again since. Collapsing them into one状态 is what makes a person
/// commit something other than what they read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeFile {
    pub path: String,
    /// What the index has, against `HEAD`.
    pub staged: Option<Status>,
    /// What the working tree has, against the index.
    pub unstaged: Option<Status>,
}

impl WorktreeFile {
    /// Whether any of this file is staged — what the two sections of a `/diff`
    /// listing are split by.
    pub fn is_staged(&self) -> bool {
        self.staged.is_some()
    }
}

/// Read `git status --porcelain -z` output into files.
///
/// **`-z`, not lines.** A path with a newline in it is legal on every platform
/// this runs on, and git's line-oriented output quotes and escapes such a path
/// — so a line parser sees one entry as two, and the second is nonsense. The
/// NUL-separated form is the only one that is unambiguous, which is why it is
/// worth the slightly fiddlier parse.
///
/// A rename entry carries two paths (`to\0from`); the new name is what a person
/// is looking at, so that is what is reported.
pub fn parse_porcelain_z(out: &[u8]) -> Vec<WorktreeFile> {
    let mut files = Vec::new();
    let mut records = out.split(|b| *b == 0).filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        // `XY <path>`: two status letters, a space, then the path.
        if record.len() < 4 {
            continue;
        }
        let (x, y) = (record[0], record[1]);
        let path = String::from_utf8_lossy(&record[3..]).into_owned();
        let (staged, unstaged) = if x == b'?' && y == b'?' {
            // Untracked is neither staged nor a working-tree modification; it
            // is a file git has never heard of, and saying that once is truer
            // than saying it twice.
            (None, Some(Status::Untracked))
        } else {
            (Status::from_letter(x), Status::from_letter(y))
        };
        if staged.is_none() && unstaged.is_none() {
            continue;
        }
        // A rename or copy is followed by its source path, in its own record.
        if matches!(staged, Some(Status::Renamed) | Some(Status::Copied)) {
            let _from = records.next();
        }
        files.push(WorktreeFile {
            path,
            staged,
            unstaged,
        });
    }
    files
}

/// `additions, deletions, path` from `git diff --numstat -z` output.
///
/// The counts git will not give — a binary file — arrive as `-`, and that is
/// reported as such rather than as zero: "changed by nothing" and "changed by
/// an amount nobody can count" are different things to read.
pub fn parse_numstat_z(out: &[u8]) -> Vec<(u64, u64, bool, String)> {
    let mut found = Vec::new();
    // In `-z` form the counts and the path are one record for ordinary files
    // (`add\tdel\tpath\0`) but a rename splits into three (`add\tdel\0to\0from`).
    let mut records = out.split(|b| *b == 0).filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        let text = String::from_utf8_lossy(record);
        let mut fields = text.splitn(3, '\t');
        let (Some(added), Some(removed)) = (fields.next(), fields.next()) else {
            continue;
        };
        let binary = added == "-" || removed == "-";
        let (added, removed) = (added.parse().unwrap_or(0), removed.parse().unwrap_or(0));
        match fields.next() {
            Some(path) if !path.is_empty() => {
                found.push((added, removed, binary, path.to_string()))
            }
            // A rename: the new name is the next record, the old one the one
            // after. The new name is what the listing shows.
            _ => {
                let Some(to) = records.next() else { break };
                let _from = records.next();
                found.push((
                    added,
                    removed,
                    binary,
                    String::from_utf8_lossy(to).into_owned(),
                ));
            }
        }
    }
    found
}

/// Run `git` in `at` and hand back its stdout, or why it could not.
fn git(at: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(at)
        // A pager would hang forever with no terminal to page into, and a
        // prompt for credentials would hang waiting for an answer nobody is
        // there to give.
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        // A path is a file's name, not a pattern: `app/[id]/page.tsx`.
        .env("GIT_LITERAL_PATHSPECS", "1")
        .output()
        .map_err(|why| format!("git: {why}"))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        return Err(said.trim().to_string());
    }
    Ok(out.stdout)
}

/// Same, except that an exit of **1** is an answer rather than a failure.
///
/// `git diff --no-index` follows `diff(1)`: `0` = the two are the same, `1` =
/// they differ, `>=2` = something actually went wrong. Reading `1` as a failure
/// reads "here is the diff" as "git could not do it" — and with the caller
/// swallowing that into an empty string, an untracked file's whole content came
/// out on screen as **没有改动**.
fn git_comparing(at: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(at)
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|why| format!("git: {why}"))?;
    match out.status.code() {
        Some(0) => Ok(out.stdout),
        // It answers `1` as well for a file it could not open.
        Some(1) if !out.stdout.is_empty() || out.stderr.is_empty() => Ok(out.stdout),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

/// The top of the checkout `at` is in: git names files from there, wherever in the
/// tree it is asked, and finds them by those names only there.
fn top(at: &Path) -> Result<PathBuf, String> {
    let out = git(at, &["rev-parse", "--show-toplevel"])?;
    let out = String::from_utf8_lossy(&out);
    Ok(PathBuf::from(out.trim_end_matches(['\r', '\n'])))
}

/// What the working tree is compared with: the last commit, or nothing at all
/// before the first one.
fn base(at: &Path) -> Result<String, String> {
    if git(at, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok() {
        return Ok("HEAD".into());
    }
    // The empty tree, by the name it has under this repository's hash.
    let out = git(at, &["hash-object", "-t", "tree", "--stdin"])?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// Every file the checkout at `at` has something to say about, with how much
/// each changed.
///
/// `Err` is "this is not a repository, or git could not be run" — which is an
/// answer a person needs, not a failure to hide: `/diff git` outside a repo has
/// to say so rather than show an empty list that reads as "nothing changed".
pub fn read(at: &Path) -> Result<Vec<(WorktreeFile, u64, u64, bool)>, String> {
    let at = &top(at)?;
    // Every new file by itself: a new directory has no diff to open.
    let files = parse_porcelain_z(&git(
        at,
        &["status", "--porcelain", "-z", "--untracked-files=all"],
    )?);
    // Counts for both sides in one read: `HEAD` compares the working tree to
    // the last commit, which is the number a person means by "how much has
    // changed here" whether or not they have staged any of it.
    let counted = parse_numstat_z(&git(at, &["diff", "--numstat", "-z", &base(at)?])?);
    Ok(files
        .into_iter()
        .map(|file| {
            let found = counted.iter().find(|(_, _, _, path)| *path == file.path);
            match found {
                Some((added, removed, binary, _)) => (file, *added, *removed, *binary),
                // An untracked file is in no diff against HEAD — git has never
                // heard of it — so it has no counts. Shown as changed with
                // nothing counted rather than left out, which is what a person
                // looking for "what is in my tree" needs.
                None => (file, 0, 0, false),
            }
        })
        .collect())
}

/// The unified diff of one file in the checkout at `at`, against `HEAD`.
pub fn file_diff(at: &Path, path: &str) -> Result<String, String> {
    let at = &top(at)?;
    // `--` so a path that looks like a revision is still read as a path.
    let out = git(at, &["diff", &base(at)?, "--", path])?;
    let text = String::from_utf8_lossy(&out).into_owned();
    if !text.is_empty() {
        return Ok(text);
    }
    // Empty against HEAD has **two** meanings: the file is untouched, or git
    // has never heard of it. Only the second has anything to show, and asking
    // which it is costs one call — while guessing costs a tracked, untouched
    // file being drawn as though every line of it had just been written.
    if !git(at, &["ls-files", "--", path])?.is_empty() {
        return Ok(text);
    }
    // Untracked, so: diff it against nothing, which is how `git diff` shows a
    // new file. `git_comparing` and not `git`, because this one answers by its
    // exit code.
    let out = git_comparing(at, &["diff", "--no-index", "--", "/dev/null", path])?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn z(records: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for r in records {
            out.extend_from_slice(r.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn both_sides_of_a_file_are_kept_apart() {
        let got = parse_porcelain_z(&z(&["MM src/a.rs"]));
        assert_eq!(
            got,
            vec![WorktreeFile {
                path: "src/a.rs".into(),
                staged: Some(Status::Modified),
                unstaged: Some(Status::Modified),
            }],
            "staged one way and edited again since is two facts, not one"
        );

        let got = parse_porcelain_z(&z(&["M  staged.rs", " M dirty.rs"]));
        assert_eq!(got[0].staged, Some(Status::Modified));
        assert_eq!(got[0].unstaged, None);
        assert_eq!(got[1].staged, None);
        assert_eq!(got[1].unstaged, Some(Status::Modified));
        assert!(got[0].is_staged() && !got[1].is_staged());
    }

    #[test]
    fn the_letters_git_uses_are_named() {
        let got = parse_porcelain_z(&z(&[
            "A  new.rs",
            "D  gone.rs",
            "?? untracked.rs",
            "UU conflict.rs",
        ]));
        assert_eq!(got[0].staged, Some(Status::Added));
        assert_eq!(got[1].staged, Some(Status::Deleted));
        assert_eq!(
            (got[2].staged, got[2].unstaged),
            (None, Some(Status::Untracked)),
            "untracked is one fact: git has never heard of it"
        );
        assert_eq!(got[3].staged, Some(Status::Conflicted));
    }

    /// A letter this build does not know must not make it refuse to answer.
    #[test]
    fn an_unknown_letter_is_still_a_changed_file() {
        let got = parse_porcelain_z(&z(&["Z  strange.rs"]));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].staged, Some(Status::Other));
    }

    /// **The reason this reads `-z` and not lines.** A path with a newline is
    /// legal, and git's line form quotes and escapes it — one entry read as
    /// two, the second nonsense.
    #[test]
    fn a_path_with_a_newline_in_it_is_one_file() {
        let got = parse_porcelain_z(&z(&[" M src/od\nd.rs", " M src/b.rs"]));
        assert_eq!(got.len(), 2, "two files, not three: {got:?}");
        assert_eq!(got[0].path, "src/od\nd.rs");
        assert_eq!(got[1].path, "src/b.rs");
    }

    /// A rename carries its old name in a record of its own, and that record is
    /// not a second file.
    #[test]
    fn a_rename_reports_the_new_name_once() {
        let got = parse_porcelain_z(&z(&["R  new.rs", "old.rs", " M other.rs"]));
        assert_eq!(got.len(), 2, "the source path is not a file: {got:?}");
        assert_eq!(got[0].path, "new.rs");
        assert_eq!(got[0].staged, Some(Status::Renamed));
        assert_eq!(got[1].path, "other.rs");
    }

    #[test]
    fn numstat_reads_counts_and_says_which_are_uncountable() {
        let got = parse_numstat_z(&z(&["3\t1\tsrc/a.rs", "-\t-\tlogo.png"]));
        assert_eq!(got[0], (3, 1, false, "src/a.rs".to_string()));
        assert_eq!(
            got[1],
            (0, 0, true, "logo.png".to_string()),
            "a binary file is uncountable, which is not the same as zero"
        );
    }

    #[test]
    fn numstat_reads_a_rename_that_split_across_records() {
        let got = parse_numstat_z(&z(&["2\t2", "new.rs", "old.rs", "1\t0\tplain.rs"]));
        assert_eq!(got[0], (2, 2, false, "new.rs".to_string()));
        assert_eq!(
            got[1],
            (1, 0, false, "plain.rs".to_string()),
            "and the record after a rename is read as its own file"
        );
    }

    /// 一个还没被 git 记过的文件,`/diff` 要能看见它整个内容。
    ///
    /// **`git diff --no-index` 用退出码回答问题**:0 = 一样,1 = 不一样,
    /// ≥2 = 真出错了。把 1 当成出错,再把出错吞成空字符串,屏幕上写的就是
    /// 「没有改动」—— 而那个文件通篇都是改动。刚建的文件正是人最想看一眼的
    /// 那一种。
    ///
    /// 用真 git 跑,因为被测的恰恰是**真 git 的退出码**:一个假的 git 会按
    /// 写这条判据的人以为的样子退出,而那个以为正是这条 bug 本身。
    #[test]
    fn a_file_git_has_never_heard_of_still_shows_its_diff() {
        let work = tempfile::tempdir().unwrap();
        let at = work.path();
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "t@t"],
            &["config", "user.name", "t"],
        ] {
            Command::new("git")
                .args(args)
                .current_dir(at)
                .status()
                .unwrap();
        }
        std::fs::write(at.join("README"), "x\n").unwrap();
        for args in [&["add", "-A"][..], &["commit", "-q", "-m", "init"]] {
            Command::new("git")
                .args(args)
                .current_dir(at)
                .status()
                .unwrap();
        }

        // 新文件,git 没听说过。
        std::fs::write(at.join("fresh.rs"), "fn main() {}\n").unwrap();
        let shown = file_diff(at, "fresh.rs").expect("git ran");
        assert!(
            shown.contains("fn main() {}"),
            "新文件的内容就是它的 diff:{shown:?}"
        );

        // 而一个真的没动过的文件仍然是空的 —— 否则这条判据只是在说
        // 「随便什么都别返回空」。
        assert!(
            file_diff(at, "README").expect("git ran").is_empty(),
            "没动过的就是没动过"
        );
    }

    /// Git names files from the top of the checkout. A session started below it, in
    /// a repository without a commit, or with a new directory in it, sees each file's
    /// change as well.
    #[test]
    fn every_listed_file_has_its_diff_wherever_the_session_stands() {
        let work = tempfile::tempdir().unwrap();
        let at = work.path();
        let run = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(at)
                .status()
                .unwrap()
                .success());
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@t"]);
        run(&["config", "user.name", "t"]);
        let below = at.join("sub");
        std::fs::create_dir(&below).unwrap();
        std::fs::write(below.join("old.txt"), "one\n").unwrap();
        run(&["add", "-A"]);

        let shown = |path: &str| file_diff(&below, path).expect("git ran");
        let listed = || {
            let mut files: Vec<_> = read(&below)
                .expect("git ran")
                .into_iter()
                .map(|(file, added, removed, _)| (file.path, added, removed))
                .collect();
            files.sort();
            files
        };
        // Before the first commit.
        assert_eq!(listed(), [("sub/old.txt".to_string(), 1, 0)]);
        assert!(shown("sub/old.txt").contains("+one"));

        run(&["commit", "-qm", "init"]);
        std::fs::write(below.join("old.txt"), "two\n").unwrap();
        std::fs::create_dir(at.join("new")).unwrap();
        std::fs::write(at.join("new").join("fresh.txt"), "fresh\n").unwrap();
        assert_eq!(
            listed(),
            [
                ("new/fresh.txt".to_string(), 0, 0),
                ("sub/old.txt".to_string(), 1, 1)
            ]
        );
        assert!(shown("sub/old.txt").contains("+two"));
        assert!(shown("new/fresh.txt").contains("+fresh"));
        assert!(file_diff(&below, "gone.txt").is_err());
    }
}
