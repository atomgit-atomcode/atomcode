//! Workspace discovery for model context and display.
use std::{
    io::{Read, Seek},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JujutsuWorkspace {
    pub root: PathBuf,
    pub colocated: bool,
}

impl JujutsuWorkspace {
    pub fn discover(cwd: &Path) -> Option<Self> {
        let cwd = cwd.canonicalize().ok()?;
        if !cwd.is_dir() {
            return None;
        }
        for root in cwd.ancestors() {
            let git = root.join(".git");
            let has_git = git.is_dir() || git.is_file();
            let repo = root.join(".jj/repo");
            // Secondary workspaces have a pointer file in place of the repo directory.
            if repo.is_dir() || repo.is_file() {
                return Some(Self {
                    root: root.to_owned(),
                    colocated: has_git,
                });
            }
            if has_git {
                break;
            }
        }
        None
    }

    /// Read recorded metadata. A missing executable or failed probe leaves the
    /// workspace identified as Jujutsu, with unknown metadata.
    pub fn recorded_change(&self) -> Option<JujutsuChange> {
        // A regular file lets us read after jj exits even when a local wrapper
        // leaves a descendant holding stdout open.
        let mut stdout = tempfile::tempfile().ok()?;
        let mut command = Command::new(jj_executable()?);
        // --at-op=@ avoids integrating divergent operations on read.
        command
            .current_dir(&self.root)
            .args([
                "--ignore-working-copy",
                "--at-op=@",
                "--no-pager",
                "--color=never",
                "log",
                "--no-graph",
                "-r",
                "@",
                "-T",
                r#"change_id.short(12) ++ "\n" ++ local_bookmarks.map(|b| b.name()).join("\n")"#,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::from(stdout.try_clone().ok()?));
        crate::process_utils::suppress_console_window_sync(&mut command);
        let mut child = command.spawn().ok()?;
        drop(command);
        let deadline = Instant::now() + Duration::from_millis(800);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => return None,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        let mut output = String::new();
        stdout.rewind().ok()?;
        stdout.take(4097).read_to_string(&mut output).ok()?;
        if output.len() > 4096 {
            return None;
        }
        JujutsuChange::parse(&output)
    }
}

/// Resolve on the host PATH before entering the selected workspace. Relative
/// entries (including the implicit current directory) cannot name a probe.
fn jj_executable() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let name = if cfg!(windows) { "jj.exe" } else { "jj" };
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| {
            let Ok(metadata) = candidate.metadata() else {
                return false;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 == 0 {
                    return false;
                }
            }
            metadata.is_file()
        })
}

#[derive(Debug, PartialEq, Eq)]
pub struct JujutsuChange {
    pub id: String,
    pub bookmarks: Vec<String>,
}

impl JujutsuChange {
    fn parse(output: &str) -> Option<Self> {
        let mut lines = output.lines();
        let id = lines.next()?;
        if id.len() != 12 || !id.bytes().all(|byte| matches!(byte, b'k'..=b'z')) {
            return None;
        }
        let bookmarks = lines
            .filter(|b| !b.is_empty() && b.len() <= 128 && !b.chars().any(char::is_control))
            .take(8)
            .map(str::to_owned)
            .collect();
        Some(Self {
            id: id.to_owned(),
            bookmarks,
        })
    }

    pub fn label(&self) -> &str {
        self.bookmarks.first().unwrap_or(&self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_standalone_and_linked_jj_and_prefers_the_nearest_workspace() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        let nested = child.join("nested");
        std::fs::create_dir_all(root.path().join(".jj/repo")).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        let workspace = JujutsuWorkspace::discover(&nested).unwrap();
        assert_eq!(workspace.root, root.path().canonicalize().unwrap());
        assert!(!workspace.colocated);

        std::fs::write(child.join(".git"), "gitdir: somewhere").unwrap();
        assert!(JujutsuWorkspace::discover(&nested).is_none());

        std::fs::create_dir(child.join(".jj")).unwrap();
        std::fs::write(child.join(".jj/repo"), "../../.jj/repo").unwrap();
        let workspace = JujutsuWorkspace::discover(&nested).unwrap();
        assert_eq!(workspace.root, child.canonicalize().unwrap());
        assert!(workspace.colocated);
    }

    #[test]
    #[ignore = "requires the jj executable on an absolute PATH entry"]
    fn recorded_jj_metadata_leaves_unsnapshotted_files_alone() {
        let executable = jj_executable().expect("this integration test requires jj on PATH");
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("main");
        let linked = temp.path().join("linked");
        std::fs::create_dir(&root).unwrap();
        let jj = |cwd: &Path, args: &[&str]| {
            let output = Command::new(&executable)
                .args([
                    "--config",
                    "user.name='Test'",
                    "--config",
                    "user.email='test@example.com'",
                ])
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        jj(&root, &["git", "init", "--no-colocate"]);
        jj(&root, &["bookmark", "create", "demo", "-r", "@"]);
        jj(&root, &["workspace", "add", linked.to_str().unwrap()]);

        for (cwd, expected_bookmark) in [(&root, Some("demo")), (&linked, None)] {
            let workspace = JujutsuWorkspace::discover(cwd).unwrap();
            assert_eq!(workspace.root, cwd.canonicalize().unwrap());
            let head = workspace.root.join(".jj/working_copy/checkout");
            let before = std::fs::read(&head).unwrap();
            std::fs::write(cwd.join("pending.txt"), "pending").unwrap();

            let change = workspace.recorded_change().unwrap();
            assert_eq!(
                change.bookmarks.first().map(String::as_str),
                expected_bookmark
            );
            assert_eq!(std::fs::read(head).unwrap(), before);
            assert!(jj(cwd, &["--ignore-working-copy", "file", "list"]).is_empty());
        }
    }

    #[test]
    fn change_label_uses_a_local_bookmark_or_the_change_id() {
        let id = "klmnopqrstuv";
        let change = JujutsuChange::parse(&format!("{id}\nfeature/test\ninvalid\u{1b}")).unwrap();
        assert_eq!(change.label(), "feature/test");
        assert_eq!(change.bookmarks, ["feature/test"]);
        assert_eq!(JujutsuChange::parse(id).unwrap().label(), id);
        assert!(JujutsuChange::parse("unexpected output").is_none());
    }
}
