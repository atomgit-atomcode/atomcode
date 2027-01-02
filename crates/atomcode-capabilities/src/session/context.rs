//! `SessionContextHook` — injects the per-session "context block" (environment + project
//! instructions + VCS snapshot) as ONE leading `Role::System` message at session start,
//! replacing the former core runtime-injected prompt sections.
//!
//! Cache-safe: the block is read ONCE at session start and frozen — a SNAPSHOT of where
//! the session began, not a live view (the VCS section says so explicitly). The wire
//! adapter then coalesces persona + this block + memory into a single system message
//! (commit `3956f9fc`), so a model never sees more than one system message.
//!
//! Identified by [`CONTEXT_HEADER`] so `--resume` can locate it; lands after the
//! leading-system run (persona). On resume env + project instructions are re-rendered (edits to
//! AGENTS.md apply, the shell label refreshes), but the saved VCS section is frozen — its bytes
//! drift on every commit and rewriting them would invalidate prefix caching for the whole
//! resumed conversation on its first turn. When env/instructions are unchanged the re-rendered
//! block stays byte-identical while the VCS stays the same. A legacy session without a context
//! block gets a fresh one. `/cd` is a NEW SESSION (the driver re-prepares in the new dir),
//! so `session_start` runs fresh there.

use crate::instructions::{load_instructions, LoadedInstructions};
use async_trait::async_trait;
use atomcode_kernel::hook::LifecycleHooks;
use atomcode_kernel::message::{Conversation, Message, Role};
use std::path::PathBuf;

/// First line of the rendered block — how the resume path locates it for in-place refresh.
const CONTEXT_HEADER: &str = "=== SESSION CONTEXT ===";

/// Separator + marker that begins the git sub-section (always the LAST section, joined onto
/// the base with a blank line). On resume the saved git bytes — from this marker to the end —
/// are spliced back verbatim so the frozen snapshot survives while env/instructions refresh.
const GIT_SECTION_SEP: &str = "\n\n=== GIT STATUS";

/// The sentence the git section ends with — where a saved section stops when the
/// block sits inside a larger prompt. Must match the tail of `git_snapshot`.
const GIT_SECTION_END: &str = "run `git status` for live state.)";
const JJ_SECTION_SEP: &str = "\n\n=== JUJUTSU WORKSPACE";
const JJ_SECTION_END: &str = "\nUse `jj status` and `jj diff` to check live state.";

/// Whether `text` is the note [`SessionContextHook::prompt_block`] gives.
pub fn is_vcs_note(text: &str) -> bool {
    crate::reminder::is_system_reminder(text)
        && text
            .strip_prefix(&format!("<{}>\n", crate::reminder::SYSTEM_REMINDER_TAG))
            .is_some_and(|body| {
                [GIT_SECTION_SEP, JJ_SECTION_SEP]
                    .iter()
                    .any(|opening| body.starts_with(opening.trim_start()))
            })
}

/// Injects environment, project instructions and VCS context at session start.
pub struct SessionContextHook {
    working_dir: PathBuf,
    /// The user tree (`~/.atomcode`) — the GLOBAL instructions tier's base.
    home: PathBuf,
    worktree: std::sync::OnceLock<Result<PathBuf, String>>,
    instructions: std::sync::OnceLock<LoadedInstructions>,
    freeze_instructions: bool,
    change_notified: std::sync::atomic::AtomicBool,
}

impl SessionContextHook {
    /// `home` is the user tree ([`crate::ProductDirs::user`]), where the global
    /// instructions tier lives.
    pub fn new(working_dir: impl Into<PathBuf>, home: impl Into<PathBuf>) -> Self {
        Self {
            working_dir: working_dir.into(),
            home: home.into(),
            worktree: std::sync::OnceLock::new(),
            instructions: std::sync::OnceLock::new(),
            freeze_instructions: false,
            change_notified: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Pin instructions for a coding runtime generation, so preparation,
    /// mounting and source reporting share the same bytes. Standalone kernel
    /// embedders retain the default re-read-on-session-start behavior.
    pub fn with_frozen_instructions(mut self) -> Self {
        self.freeze_instructions = true;
        let _ = self.instructions();
        self
    }

    /// The exact instruction tiers this hook will inject. Exposed so other
    /// prompt assembly (notably the budgeted skill catalog) can preserve skills
    /// explicitly named by project rules without reimplementing precedence.
    pub fn instruction_text(&self) -> String {
        if self.freeze_instructions {
            self.instructions().text().to_string()
        } else {
            load_instructions(&self.home, &self.working_dir)
                .text()
                .to_string()
        }
    }

    pub fn instructions(&self) -> &LoadedInstructions {
        self.instructions
            .get_or_init(|| load_instructions(&self.home, &self.working_dir))
    }

    /// One notice per loaded context; source inspection continues to show the
    /// mismatch even after the notice has been emitted.
    pub fn take_change_notice(&self) -> bool {
        self.instructions()
            .sources_on_disk()
            .iter()
            .any(|s| s.disk_changed)
            && !self
                .change_notified
                .swap(true, std::sync::atomic::Ordering::Relaxed)
    }

    /// A fresh, bounded observation for one user input. This deliberately does
    /// not use the cached worktree discovery or alter a resumed system prefix.
    pub async fn task_worktree_status(&self) -> Option<crate::worktree_status::WorktreeStatus> {
        // Jujutsu guidance lives in the session snapshot. Sampling live jj
        // status here would snapshot the working copy on every input.
        if self.jujutsu_workspace().is_some() {
            return None;
        }
        Some(crate::worktree_status::inspect(&self.working_dir).await)
    }

    /// Re-render environment and instructions on resume, keeping the recorded
    /// VCS snapshot in the cached prefix when the VCS has not changed.
    pub fn block(&self, stored: Option<&str>) -> String {
        let jj = self.jujutsu_workspace();
        let saved = stored.and_then(|text| text.find(CONTEXT_HEADER).map(|at| &text[at..]));
        let snapshot = Self::saved_vcs(stored, jj.is_some()).or_else(|| match jj {
            // Older sessions can carry a Git section or no VCS section at all.
            // Pay the prefix-cache miss once to switch them to jj guidance.
            Some(workspace) => Some(self.jujutsu_snapshot(&workspace)),
            // Preserve the prefix for existing sessions that started outside Git.
            None if saved.is_some_and(|text| !text.contains(JJ_SECTION_SEP)) => None,
            None => self.git_snapshot(),
        });
        self.with_vcs(snapshot)
    }

    /// The block for a system prompt, and the note that goes into the conversation
    /// with it.
    ///
    /// Endpoints put the tool definitions after the system prompt, and charge in
    /// full from the first byte that differs from an earlier request. A snapshot
    /// in the prompt differs after every commit and every edited file, so each
    /// session paid for all the tool definitions again. Said in the conversation
    /// it changes nothing ahead of it.
    ///
    /// A session stored with a snapshot in its prompt keeps it there, and gets no
    /// note: moving it would cost that session its whole cached prefix.
    pub fn prompt_block(&self, stored: Option<&str>) -> (String, Option<String>) {
        let jj = self.jujutsu_workspace();
        if let Some(saved) = Self::saved_vcs(stored, jj.is_some()) {
            return (self.with_vcs(Some(saved)), None);
        }
        let snapshot = match jj {
            Some(workspace) => Some(self.jujutsu_snapshot(&workspace)),
            None => self.git_snapshot(),
        };
        let note = snapshot.map(|text| crate::reminder::system_reminder(&text));
        (self.with_vcs(None), note)
    }

    fn with_vcs(&self, snapshot: Option<String>) -> String {
        let base = self.render_base();
        match snapshot {
            Some(snapshot) => format!("{base}\n\n{snapshot}"),
            None => base,
        }
    }

    /// The VCS section `stored` carries, when it is of the kind in use now.
    fn saved_vcs(stored: Option<&str>, jj: bool) -> Option<String> {
        let saved = stored.and_then(|text| text.find(CONTEXT_HEADER).map(|at| &text[at..]));
        let (separator, end) = if jj {
            (JJ_SECTION_SEP, JJ_SECTION_END)
        } else {
            (GIT_SECTION_SEP, GIT_SECTION_END)
        };
        saved.and_then(|text| {
            let complete = text
                .split(separator)
                .skip(1)
                .find_map(|section| section.find(end).map(|at| &section[..at + end.len()]));
            // Older standalone Git blocks can omit the closing sentence.
            let legacy = || {
                if !jj && stored.is_some_and(|prompt| prompt.starts_with(CONTEXT_HEADER)) {
                    return text.split_once(separator).map(|(_, tail)| tail);
                }
                None
            };
            let section = complete.or_else(legacy)?;
            Some(format!("{}{section}", &separator[2..]))
        })
    }

    fn jujutsu_workspace(&self) -> Option<crate::workspace_vcs::JujutsuWorkspace> {
        crate::workspace_vcs::JujutsuWorkspace::discover(&self.working_dir)
    }

    fn jujutsu_snapshot(&self, workspace: &crate::workspace_vcs::JujutsuWorkspace) -> String {
        let kind = if workspace.colocated {
            "Jujutsu (jj) with colocated Git. Use jj for working-copy changes and bookmarks."
        } else {
            "Jujutsu (jj). Use jj for working-copy changes and bookmarks."
        };
        let mut out = format!(
            "=== JUJUTSU WORKSPACE (snapshot at session start, not live) ===\n{kind}\nWorkspace root: {}",
            crate::pathnorm::to_display(&workspace.root)
        );
        match workspace.recorded_change() {
            Some(change) => {
                out.push_str(&format!(
                    "\nRecorded working-copy change (@): {}",
                    change.id
                ));
                if !change.bookmarks.is_empty() {
                    out.push_str(&format!(
                        "\nLocal bookmarks on @: {}",
                        change.bookmarks.join(", ")
                    ));
                }
            }
            None => out.push_str("\nRecorded change and bookmarks unavailable."),
        }
        out.push_str("\nThe current file status was not sampled.");
        out.push_str(JJ_SECTION_END);
        out
    }

    fn render_base(&self) -> String {
        let mut out = vec![CONTEXT_HEADER.to_string(), self.env_block()];
        let instr = self.instruction_text();
        if !instr.is_empty() {
            out.push(instr);
        }
        out.join("\n\n")
    }

    fn env_block(&self) -> String {
        // Report the shell the `bash` tool ACTUALLY uses, so the model's env line agrees
        // with the tool description. On Windows that is Git Bash when present, else
        // cmd.exe (NOT `$SHELL`, which the tool ignores) — the old hard-coded "cmd.exe"
        // lied whenever Git Bash was installed, so the model emitted cmd syntax that then
        // ran in bash and broke. See `crate::tools::bash::windows_bash_active`.
        // Without `tools` there is no `bash` tool to agree with: the session's
        // own shell is the honest answer.
        #[cfg(feature = "tools")]
        let shell = if cfg!(windows) {
            crate::tools::bash::windows_shell_label(crate::tools::bash::windows_bash_active())
                .to_string()
        } else if cfg!(target_env = "ohos") {
            // There the tool runs `sh` or a bash the person installed, whichever
            // `unix_shell` finds — not `$SHELL`, which names the terminal's shell.
            crate::tools::bash::unix_shell().to_string()
        } else {
            std::env::var("SHELL").unwrap_or_else(|_| "sh".into())
        };
        #[cfg(not(feature = "tools"))]
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".into());
        let mut block = format!(
            "Working directory: {}\nPlatform: {}\nShell: {}",
            // Forward-slash on Windows so the model's cwd anchor is bash-safe
            // (matches the bash tool's "use forward slashes" guidance).
            crate::pathnorm::to_display(&self.working_dir),
            std::env::consts::OS,
            shell
        );
        if let Some(line) =
            privileges_line(cfg!(windows), crate::process_utils::is_running_as_admin())
        {
            block.push('\n');
            block.push_str(&line);
        }
        block
    }

    /// `Some(block)` when `working_dir` is inside a git work tree, else `None`. A
    /// session-start snapshot (NOT live) — `git status --short` capped at 20 lines.
    fn git_snapshot(&self) -> Option<String> {
        self.worktree_root().ok()?;
        let (branch, head, raw) = std::thread::scope(|scope| {
            let branch = scope.spawn(|| self.git(&["branch", "--show-current"]));
            let head = scope.spawn(|| self.git(&["log", "-1", "--format=%h %s"]));
            let status = scope.spawn(|| self.git(&["status", "--short"]));
            (
                branch.join().expect("branch probe panicked"),
                head.join().expect("HEAD probe panicked"),
                status.join().expect("status probe panicked"),
            )
        });
        let branch = branch
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "(detached HEAD)".into());
        let head = head.unwrap_or_default().trim().to_string();
        let status = snapshot_status(raw);
        Some(format!(
            "=== GIT STATUS (snapshot at session start, not live) ===\n\
             Branch: {branch}\nHEAD: {head}\n{status}\n\
             (This is a session-start snapshot — run `git status` for live state.)"
        ))
    }

    /// A preparation-local probe shared by the context and workspace checkpoint.
    /// A new hook is required after changing directories or rebuilding a session.
    pub(crate) fn worktree_root(&self) -> Result<&std::path::Path, &str> {
        self.worktree
            .get_or_init(|| {
                let output = self
                    .git(&["rev-parse", "--is-inside-work-tree", "--show-toplevel"])
                    .ok_or_else(|| "code rewind requires a Git worktree".to_string())?;
                let (inside, root) = output
                    .split_once('\n')
                    .ok_or_else(|| "Git returned no worktree root".to_string())?;
                if inside.trim() != "true" {
                    return Err("code rewind requires a Git worktree".into());
                }
                std::fs::canonicalize(root.trim()).map_err(|e| e.to_string())
            })
            .as_deref()
            .map_err(String::as_str)
    }

    pub(crate) fn worktree_root_for(
        &self,
        working_dir: &std::path::Path,
    ) -> Result<&std::path::Path, String> {
        let expected = std::fs::canonicalize(working_dir).map_err(|e| e.to_string())?;
        let actual = std::fs::canonicalize(&self.working_dir).map_err(|e| e.to_string())?;
        if expected != actual {
            return Err("session context belongs to a different working directory".into());
        }
        self.worktree_root().map_err(str::to_owned)
    }

    fn git(&self, args: &[&str]) -> Option<String> {
        let mut cmd = std::process::Command::new("git");
        cmd.args(args).current_dir(&self.working_dir);
        // No console-window flash for the session-start git snapshot when run from a
        // console-less daemon (mirrors core's ctx/env); no-op off Windows.
        crate::process_utils::suppress_console_window_sync(&mut cmd);
        let started = std::time::Instant::now();
        let result = cmd.output();
        let elapsed_ms = started.elapsed().as_millis() as u64;
        if elapsed_ms >= 100 {
            tracing::info!(target: "atomcode_capabilities::startup", phase = "git_snapshot", operation = args.first().copied().unwrap_or(""), elapsed_ms, success = result.as_ref().is_ok_and(|out| out.status.success()), "slow session context probe");
        }
        let out = result.ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[async_trait]
impl LifecycleHooks for SessionContextHook {
    async fn session_start(&self, convo: &mut Conversation, resumed: bool) {
        if !resumed {
            // FRESH: land right after the leading-system run (persona, and any context hook
            // registered before this one), before the first user message.
            let at = convo
                .messages
                .iter()
                .take_while(|m| m.role == Role::System)
                .count();
            convo.messages.insert(at, Message::system(self.block(None)));
            return;
        }
        // Refresh environment and instructions. Keeping the session-start VCS
        // snapshot stable preserves the cached prompt prefix on continuation.
        // Detection is scoped to the leading system run (where the block lives and is inserted)
        // so a stray later message echoing the header can't suppress insertion.
        let leading = convo
            .messages
            .iter()
            .take_while(|m| m.role == Role::System)
            .count();
        match convo.messages[..leading]
            .iter()
            .position(|m| m.text.starts_with(CONTEXT_HEADER))
        {
            Some(i) => {
                let saved = &convo.messages[i].text;
                let refreshed = self.block(Some(saved));
                convo.messages[i] = Message::system(refreshed);
            }
            // Legacy/pre-upgrade session that never carried the block — insert a full fresh one.
            None => convo
                .messages
                .insert(leading, Message::system(self.block(None))),
        }
    }
}

/// Unknown is not clean; this only renders a snapshot, never authorizes writes.
fn snapshot_status(raw: Option<String>) -> String {
    let known = raw.is_some();
    let raw = raw.unwrap_or_default();
    let mut lines: Vec<&str> = raw.lines().collect();
    let status = if lines.len() > 20 {
        let extra = lines.len() - 20;
        lines.truncate(20);
        format!("{}\n... and {extra} more line(s)", lines.join("\n"))
    } else {
        lines.join("\n")
    };
    if !known {
        "(working tree status unknown: Git status probe failed; do not assume clean)".to_string()
    } else if status.trim().is_empty() {
        "(working tree clean)".to_string()
    } else {
        status
    }
}

/// What the commands this agent runs may do, said once at session start.
///
/// The model could not tell. Started from an administrator terminal it still
/// wrapped work in `Start-Process -Verb RunAs` — a UAC prompt the person had to
/// click and a round to read the result back — and not elevated it spent rounds
/// probing (`whoami /groups`) before deciding. Stated as a fact, and with the
/// other causes of "access denied" beside it: a directory a security product or
/// a failed installer has locked refuses an administrator too, and a line that
/// read as "denied means not elevated" would send the model into elevation
/// retries that cannot help (seen on a Windows machine running 360).
///
/// Windows says both states. Elsewhere only root is said: an ordinary user is
/// what a model assumes, and a line every session would be noise.
fn privileges_line(windows: bool, elevated: bool) -> Option<String> {
    const OTHER_CAUSES: &str = "a file in use, or a lock held by another program, \
                                an installer or security software";
    match (windows, elevated) {
        (true, true) => Some(format!(
            "Privileges: elevated (Administrator). Commands already run as administrator; \
             do not wrap them in `-Verb RunAs`. Access denied here is not a missing \
             privilege: look for {OTHER_CAUSES}."
        )),
        (true, false) => Some(format!(
            "Privileges: not elevated. Changes that need an administrator (under Program \
             Files or Windows, HKLM, services) are refused at this level, and `-Verb RunAs` \
             asks the person on a UAC prompt each time. Access denied has other causes too \
             ({OTHER_CAUSES}); tell which it is before elevating, and if a task needs an \
             administrator for many steps, say so: the person can restart this agent from \
             an administrator terminal instead."
        )),
        (false, true) => {
            Some("Privileges: root. Commands already run as root; do not prefix sudo.".into())
        }
        (false, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_init(dir: &std::path::Path) {
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@t"],
            vec!["config", "user.name", "t"],
        ] {
            std::process::Command::new("git")
                .args(&args)
                .current_dir(dir)
                .output()
                .unwrap();
        }
    }

    #[test]
    fn failed_git_status_is_rendered_as_unknown_not_clean() {
        let failed = snapshot_status(None);
        assert!(failed.contains("unknown") && !failed.contains("working tree clean"));
        assert_eq!(snapshot_status(Some(String::new())), "(working tree clean)");
        assert!(snapshot_status(Some(" M existing.txt\n".into())).contains(" M existing.txt"));
    }

    #[test]
    fn a_nested_directory_shares_its_root_with_rewind() {
        let repo = tempfile::tempdir().unwrap();
        git_init(repo.path());
        let nested = repo.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let hook = SessionContextHook::new(&nested, repo.path().join("home"));
        assert_eq!(
            hook.worktree_root().unwrap(),
            std::fs::canonicalize(repo.path()).unwrap()
        );
        assert!(hook.block(None).contains("=== GIT STATUS"));
        let root = hook.worktree_root_for(&nested).unwrap();
        // Outside the repository: rewind refuses to keep its store in the tree
        // it records.
        let product = tempfile::tempdir().unwrap();
        let dirs = crate::ProductDirs::new(product.path(), ".startup-probe");
        let checkpoint =
            super::super::WorkspaceCheckpoint::for_session_root(root, "probe", &dirs).unwrap();
        assert_eq!(checkpoint.worktree(), root);
        assert!(hook.worktree_root_for(repo.path()).is_err());
    }

    #[test]
    fn a_linked_worktree_uses_its_own_root_and_restores_files() {
        let repo = tempfile::tempdir().unwrap();
        let linked_parent = tempfile::tempdir().unwrap();
        let linked = linked_parent.path().join("linked");
        git_init(repo.path());
        for args in [
            vec!["commit", "--allow-empty", "-qm", "initial"],
            vec![
                "worktree",
                "add",
                "-b",
                "startup-linked",
                linked.to_str().unwrap(),
            ],
        ] {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let hook = SessionContextHook::new(&linked, repo.path().join("home"));
        let root = hook.worktree_root_for(&linked).unwrap();
        assert_eq!(root, std::fs::canonicalize(&linked).unwrap());
        assert!(hook.block(None).contains("=== GIT STATUS"));
        let dirs = crate::ProductDirs::new(linked_parent.path().join("product"), ".startup-probe");
        let checkpoint =
            super::super::WorkspaceCheckpoint::for_session_root(root, "linked", &dirs).unwrap();
        std::fs::write(linked.join("example.txt"), "before").unwrap();
        let before = checkpoint.capture().unwrap().unwrap();
        std::fs::write(linked.join("example.txt"), "after").unwrap();
        let after = checkpoint.capture().unwrap().unwrap();
        checkpoint.restore(&before, &after).unwrap();
        assert_eq!(
            std::fs::read_to_string(linked.join("example.txt")).unwrap(),
            "before"
        );
    }

    #[test]
    fn a_non_repository_has_no_git_context_or_checkpoint_root() {
        let dir = tempfile::tempdir().unwrap();
        let hook = SessionContextHook::new(dir.path(), dir.path().join("home"));
        assert!(hook.worktree_root().is_err());
        assert!(!hook.block(None).contains("=== GIT STATUS"));
    }

    #[tokio::test]
    async fn colocated_jj_replaces_saved_git_and_freezes_its_own_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".jj/repo")).unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let hook = SessionContextHook::new(dir.path(), dir.path().join("nohome"));
        let saved =
            format!("{CONTEXT_HEADER}{GIT_SECTION_SEP}\nBranch: old-branch\n{GIT_SECTION_END}");

        let block = hook.block(Some(&saved));
        assert!(block.contains("Jujutsu (jj) with colocated Git"));
        assert!(block.contains(JJ_SECTION_END));
        assert!(!block.contains("old-branch"));
        let saved_prompt =
            format!("Persona\n\n{block}\n\nMEMORY{JJ_SECTION_SEP}\nQuoted status{JJ_SECTION_END}");
        assert_eq!(hook.block(Some(&saved_prompt)), block);
        assert!(hook.task_worktree_status().await.is_none());
    }

    #[test]
    fn a_block_inside_a_saved_prompt_keeps_its_git_section_and_nothing_after_it() {
        let d = tempfile::tempdir().unwrap();
        git_init(d.path());
        let hook = SessionContextHook::new(d.path(), d.path().join("nohome"));
        let saved_git = "=== GIT STATUS (snapshot at session start, not live) ===\n\
                         Branch: frozen-branch\nHEAD: abc123 old\n(working tree clean)\n\
                         (This is a session-start snapshot — run `git status` for live state.)";
        let saved_prompt = format!(
            "You are AtomCode\n\n{CONTEXT_HEADER}\nWorking directory: /old\n\n{saved_git}\n\nMEMORY: something else"
        );

        let block = hook.block(Some(&saved_prompt));
        assert!(block.starts_with(CONTEXT_HEADER));
        assert!(
            block.ends_with(saved_git),
            "the saved git bytes are kept: {block}"
        );
        assert!(
            !block.contains("MEMORY"),
            "a fragment after the block is not the block"
        );
        assert!(
            block.contains(&format!(
                "Working directory: {}",
                crate::pathnorm::to_display(d.path())
            )),
            "env is re-rendered"
        );

        // Nothing saved, or a saved prompt with no block: fresh.
        assert_eq!(hook.block(Some("You are AtomCode")), hook.block(None));
    }

    #[test]
    fn only_an_explicitly_frozen_context_pins_instruction_bytes() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("AGENTS.md");
        std::fs::write(&path, "old rule").unwrap();
        let live = SessionContextHook::new(d.path(), d.path().join("home"));
        let frozen =
            SessionContextHook::new(d.path(), d.path().join("home")).with_frozen_instructions();
        assert!(live.instruction_text().contains("old rule"));
        std::fs::write(&path, "new rule").unwrap();
        assert!(live.instruction_text().contains("new rule"));
        assert!(frozen.instruction_text().contains("old rule"));
        assert!(frozen.take_change_notice());
        assert!(!frozen.take_change_notice());
    }

    #[tokio::test]
    async fn fresh_injects_env_after_persona() {
        let d = tempfile::tempdir().unwrap();
        let hook = SessionContextHook::new(d.path(), d.path().join("nohome"));
        let mut convo = Conversation::new();
        convo.push(Message::system("persona"));
        hook.session_start(&mut convo, false).await;
        assert_eq!(convo.messages.len(), 2);
        assert_eq!(convo.messages[0].text, "persona");
        let ctx = &convo.messages[1];
        assert_eq!(ctx.role, Role::System);
        assert!(
            ctx.text.starts_with(CONTEXT_HEADER),
            "block leads with the header"
        );
        assert!(
            ctx.text.contains("Working directory:"),
            "env block always present"
        );
        assert!(ctx.text.contains("Platform:"));
    }

    /// Windows says both states; elsewhere only root. Neither reads "access
    /// denied" as "not elevated": a lock refuses an administrator too.
    #[test]
    fn the_privilege_line_states_the_level_and_the_other_causes_of_a_refusal() {
        let elevated = privileges_line(true, true).unwrap();
        assert!(elevated.contains("elevated (Administrator)"), "{elevated}");
        assert!(
            elevated.contains("do not wrap them in `-Verb RunAs`"),
            "{elevated}"
        );
        let not = privileges_line(true, false).unwrap();
        assert!(not.starts_with("Privileges: not elevated"), "{not}");
        assert!(not.contains("UAC"), "{not}");
        for line in [&elevated, &not] {
            assert!(line.contains("security software"), "{line}");
        }
        assert!(privileges_line(false, true).unwrap().contains("root"));
        assert_eq!(privileges_line(false, false), None);
    }

    #[tokio::test]
    async fn git_section_only_inside_a_repo() {
        // Not a repo → no git section.
        let bare = tempfile::tempdir().unwrap();
        let h1 = SessionContextHook::new(bare.path(), bare.path().join("nohome"));
        assert!(
            !h1.block(None).contains("GIT STATUS"),
            "no git section outside a repo"
        );

        // A repo → git section present.
        let repo = tempfile::tempdir().unwrap();
        git_init(repo.path());
        let h2 = SessionContextHook::new(repo.path(), repo.path().join("nohome"));
        assert!(
            h2.block(None).contains("=== GIT STATUS"),
            "git section inside a repo"
        );
    }

    #[test]
    fn a_commit_or_an_edit_changes_the_note_and_not_the_prompt() {
        let repo = tempfile::tempdir().unwrap();
        git_init(repo.path());
        std::fs::write(repo.path().join("a.txt"), "1").unwrap();
        git_commit(repo.path(), "first");
        let hook = SessionContextHook::new(repo.path(), repo.path().join("nohome"));
        let (prompt, note) = hook.prompt_block(None);
        let note = note.expect("a repository has a note");
        assert!(is_vcs_note(&note) && note.contains("first"), "{note}");
        assert!(!prompt.contains("GIT STATUS"), "{prompt}");

        std::fs::write(repo.path().join("b.txt"), "2").unwrap();
        git_commit(repo.path(), "second");
        std::fs::write(repo.path().join("c.txt"), "3").unwrap();
        let (later, moved) = hook.prompt_block(None);
        assert_eq!(later, prompt, "every session opens with the same bytes");
        let moved = moved.unwrap();
        assert!(
            moved.contains("second") && moved.contains("c.txt"),
            "{moved}"
        );

        // A continued session renders what it was stored with.
        assert_eq!(hook.prompt_block(Some(&prompt)).0, prompt);
        // One stored before the note existed keeps its snapshot where it was.
        let old = hook.block(None);
        std::fs::write(repo.path().join("d.txt"), "4").unwrap();
        assert_eq!(hook.prompt_block(Some(&old)), (old, None));

        let bare = tempfile::tempdir().unwrap();
        let outside = SessionContextHook::new(bare.path(), bare.path().join("nohome"));
        assert_eq!(outside.prompt_block(None).1, None);
        assert!(!is_vcs_note("=== GIT STATUS the person pasted"));
    }

    #[tokio::test]
    async fn project_instructions_are_included() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("AGENTS.md"), "project rule X").unwrap();
        let hook = SessionContextHook::new(d.path(), d.path().join("nohome"));
        assert!(hook.block(None).contains("PROJECT INSTRUCTIONS"));
        assert!(hook.block(None).contains("project rule X"));
    }

    fn git_commit(dir: &std::path::Path, msg: &str) {
        for args in [vec!["add", "-A"], vec!["commit", "-q", "-m", msg]] {
            std::process::Command::new("git")
                .args(&args)
                .current_dir(dir)
                .output()
                .unwrap();
        }
    }

    #[tokio::test]
    async fn resume_freezes_git_but_refreshes_instructions() {
        // Not a git repo → the live render carries no git section; the ONLY git section is the
        // frozen one already in the saved block.
        let d = tempfile::tempdir().unwrap();
        // The user edited project instructions AFTER the session was saved.
        std::fs::write(d.path().join("AGENTS.md"), "new project rule Z").unwrap();
        let hook = SessionContextHook::new(d.path(), d.path().join("nohome"));
        // Saved block: a stale env/base + a frozen git section from an earlier HEAD.
        let saved = format!(
            "{CONTEXT_HEADER}\n\nWorking directory: /old\n\n=== GIT STATUS (snapshot at session start, not live) ===\nHEAD: oldsha frozen commit"
        );
        let mut convo = Conversation::new();
        convo.push(Message::system("persona"));
        convo.push(Message::system(saved));
        convo.push(Message::user("earlier turn"));
        hook.session_start(&mut convo, true).await;
        assert_eq!(convo.messages.len(), 3, "no growth on resume");
        let block = &convo.messages[1].text;
        assert!(
            block.contains("new project rule Z"),
            "project instructions re-rendered from disk on resume: {block}"
        );
        assert!(
            block.contains("HEAD: oldsha frozen commit"),
            "saved git section frozen (not refreshed): {block}"
        );
        assert!(
            !block.contains("Working directory: /old"),
            "env re-rendered (stale env replaced): {block}"
        );
        assert_eq!(convo.messages[2].text, "earlier turn", "history untouched");
    }

    #[tokio::test]
    async fn resume_git_frozen_across_head_move_keeps_prefix_byte_stable() {
        // The core cache guarantee: even when the repo's HEAD moves between save and resume,
        // the resumed block is BYTE-IDENTICAL to the saved one (git frozen) so the cached
        // prefix survives.
        let repo = tempfile::tempdir().unwrap();
        git_init(repo.path());
        std::fs::write(repo.path().join("a.txt"), "1").unwrap();
        git_commit(repo.path(), "first");
        let hook = SessionContextHook::new(repo.path(), repo.path().join("nohome"));
        let saved = hook.block(None); // captures HEAD #1
                                      // HEAD moves after the save.
        std::fs::write(repo.path().join("b.txt"), "2").unwrap();
        git_commit(repo.path(), "second");
        let mut convo = Conversation::new();
        convo.push(Message::system("persona"));
        convo.push(Message::system(saved.clone()));
        convo.push(Message::user("t"));
        hook.session_start(&mut convo, true).await;
        assert_eq!(
            convo.messages[1].text, saved,
            "git frozen across a HEAD move ⇒ block byte-identical ⇒ prefix cache holds"
        );
    }

    #[tokio::test]
    async fn resume_inserts_when_absent() {
        // Snapshot predates the context hook → insert after the leading system run.
        let d = tempfile::tempdir().unwrap();
        let hook = SessionContextHook::new(d.path(), d.path().join("nohome"));
        let mut convo = Conversation::new();
        convo.push(Message::system("persona"));
        convo.push(Message::user("earlier turn"));
        hook.session_start(&mut convo, true).await;
        assert_eq!(convo.messages.len(), 3);
        assert!(
            convo.messages[1].text.starts_with(CONTEXT_HEADER),
            "lands after persona"
        );
        assert_eq!(convo.messages[2].text, "earlier turn");
    }
}
