//! `SessionContextHook` — injects the per-session "context block" (environment + project
//! instructions + git snapshot) as ONE leading `Role::System` message at session start,
//! replacing the former core runtime-injected prompt sections.
//!
//! Cache-safe: the block is read ONCE at session start and frozen — a SNAPSHOT of where
//! the session began, not a live view (the git section says so explicitly). The wire
//! adapter then coalesces persona + this block + memory into a single system message
//! (commit `3956f9fc`), so a model never sees more than one system message.
//!
//! Identified by [`CONTEXT_HEADER`] so `--resume` can locate it; lands after the
//! leading-system run (persona). On resume env + project instructions are re-rendered (edits to
//! AGENTS.md apply, the shell label refreshes), but the saved GIT section is FROZEN — its bytes
//! drift on every commit and rewriting them would invalidate prefix caching for the whole
//! resumed conversation on its first turn. When env/instructions are unchanged the re-rendered
//! block is byte-identical, so the cache still holds. A full fresh block is inserted only when a
//! legacy session carries none. `/cd` is a NEW SESSION (the driver re-prepares in the new dir),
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

/// Start of the machine-resources line. On resume a NEW hook would re-probe the host and
/// produce different free-memory / disk bytes, drifting the base that the prefix cache
/// keeps — so the SAVED line (found by this prefix) is spliced back instead of re-probed.
const RESOURCES_LINE_PREFIX: &str = "Machine (session-start snapshot):";

/// Injects environment + project-instructions + git-status context at session start.
pub struct SessionContextHook {
    working_dir: PathBuf,
    /// The user tree (`~/.atomcode`) — the GLOBAL instructions tier's base.
    home: PathBuf,
    worktree: std::sync::OnceLock<Result<PathBuf, String>>,
    instructions: std::sync::OnceLock<LoadedInstructions>,
    /// Machine CPU/RAM/disk, frozen at session start. Cached so repeated renders within
    /// this hook reuse the same bytes; on resume a new hook pre-seeds it from the line
    /// saved in the session block (see [`RESOURCES_LINE_PREFIX`]) instead of re-probing, so
    /// the cached prompt prefix does not drift (see the module note on caching).
    resources: std::sync::OnceLock<Option<String>>,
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
            resources: std::sync::OnceLock::new(),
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
    pub async fn task_worktree_status(&self) -> crate::worktree_status::WorktreeStatus {
        crate::worktree_status::inspect(&self.working_dir).await
    }

    /// The context block for a session, as a host that holds the prompt itself
    /// (rather than a conversation this hook inserts into) needs it.
    ///
    /// `stored` is text a continued session was saved with — a leading system
    /// message, or a whole rendered system prompt with this block somewhere in
    /// it. When it carries a block with a git section, that section is kept
    /// verbatim and the rest re-rendered: the same freeze [`LifecycleHooks::session_start`]
    /// applies on resume, for the same prefix-cache reason. Otherwise the block
    /// is rendered fresh.
    pub fn block(&self, stored: Option<&str>) -> String {
        let Some(saved) = stored.and_then(|text| text.find(CONTEXT_HEADER).map(|at| &text[at..]))
        else {
            return self.render();
        };
        // Reuse the saved resources line so the re-rendered base keeps the same volatile
        // free-memory / disk bytes (only the git section was frozen before); otherwise the
        // re-rendered base drifts and the cached prefix is lost on the continued turn.
        if let Some(line) = saved.lines().find(|l| l.starts_with(RESOURCES_LINE_PREFIX)) {
            let _ = self.resources.set(Some(line.to_string()));
        }
        match saved.find(GIT_SECTION_SEP) {
            Some(sep) => {
                let git = &saved[sep + 2..];
                // Inside a whole system prompt the block is followed by other
                // fragments; the git section ends at its own closing sentence.
                let git = match git.find(GIT_SECTION_END) {
                    Some(end) => &git[..end + GIT_SECTION_END.len()],
                    None => git,
                };
                format!("{}\n\n{}", self.render_base(), git)
            }
            None => self.render_base(),
        }
    }

    /// Render the full context block. Always non-empty (the env sub-section is
    /// unconditional), so the session always carries a context message.
    fn render(&self) -> String {
        match self.git_snapshot() {
            Some(git) => format!("{}\n\n{}", self.render_base(), git),
            None => self.render_base(),
        }
    }

    /// The NON-git portion — header + env + project instructions. Split from the git snapshot
    /// because on resume we RE-RENDER this (the user may have edited AGENTS.md, or the shell
    /// changed) while KEEPING the saved git section: git bytes drift on every commit and would
    /// otherwise break the cached prefix (see `session_start`). `GIT_SECTION_SEP` assumes this
    /// base carries no `=== GIT STATUS` marker of its own.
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
        let shell = if cfg!(windows) {
            crate::tools::bash::windows_shell_label(crate::tools::bash::windows_bash_active())
                .to_string()
        } else {
            std::env::var("SHELL").unwrap_or_else(|_| "sh".into())
        };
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
        if let Some(line) = self
            .resources
            .get_or_init(|| machine_resources_block(&self.working_dir))
        {
            block.push('\n');
            block.push_str(line);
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
            convo.messages.insert(at, Message::system(self.render()));
            return;
        }
        // RESUME (same project): re-render env + project instructions (the user may have edited
        // AGENTS.md, or the shell changed), but FREEZE the saved git section.
        //
        // The block lives in the leading, cached prefix (it coalesces into the persona system
        // message on the wire). The one part that drifts on nearly every resume is the git
        // section — a new HEAD after a commit, `git status` after edits — and rewriting it
        // changes the prefix, invalidating the gateway's prefix cache for the WHOLE resumed
        // conversation on its first turn (observed: HEAD `fcf0b5b6` → `dd526cb4` across a resume
        // forcing a full re-prefill). Git is a session-start snapshot by design — its header
        // says "run `git status` for live state" — so freezing it is the intended contract.
        // Env/instructions, by contrast, are stable-or-rarely-edited and SHOULD apply on resume:
        // when they are unchanged the re-rendered base is byte-identical and the cache still
        // holds; when a rule genuinely changed, a one-turn re-prefill is the correct cost.
        //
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
                // Reuse the saved resources line so the re-rendered base keeps the same
                // volatile free-memory / disk bytes instead of re-probing the host (a new
                // hook is built per prepare, so the OnceLock would otherwise be empty and
                // available_memory / disk free would almost always differ, drifting the
                // prefix the cache holds — the same reason git is spliced, not re-rendered).
                if let Some(line) = saved.lines().find(|l| l.starts_with(RESOURCES_LINE_PREFIX)) {
                    let _ = self.resources.set(Some(line.to_string()));
                }
                let refreshed = match saved.rfind(GIT_SECTION_SEP) {
                    // Splice the frozen git bytes (marker → end) onto a freshly rendered base.
                    // `+ 2` skips the "\n\n" the separator carries so the join isn't doubled.
                    Some(sep) => format!("{}\n\n{}", self.render_base(), &saved[sep + 2..]),
                    // Saved block carried no git section (not a repo at save time) — just refresh.
                    None => self.render_base(),
                };
                convo.messages[i] = Message::system(refreshed);
            }
            // Legacy/pre-upgrade session that never carried the block — insert a full fresh one.
            None => convo
                .messages
                .insert(leading, Message::system(self.render())),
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

/// One session-start snapshot of the machine's capacity, so the model can decide whether a
/// command (a whole-workspace build, a high-parallelism `make`, a big dependency install)
/// can exhaust this host. Without it the model only ever learns the OS, working directory
/// and shell, and naturally runs commands sized for a machine it knows nothing about (#1789).
///
/// Frozen per [`SessionContextHook`] (see the `resources` field): the numbers are a
/// snapshot, not a live gauge, and re-probing on every re-render would change the cached
/// prompt prefix for no benefit.
fn machine_resources_block(working_dir: &std::path::Path) -> Option<String> {
    use sysinfo::{CpuRefreshKind, System};

    let mut system = System::new();
    system.refresh_memory();
    // Only the CPU list is needed (`cpus().len()`); usage sampling would need two
    // refreshes and a sleep, which a session-start probe should not pay.
    system.refresh_cpu_list(CpuRefreshKind::everything());
    let cores = system.cpus().len();
    // A container / CI cgroup can cap memory below the host's totals. The model needs the
    // limit it actually runs under, so prefer the cgroup's memory limit whenever Linux
    // reports it. (`cores` stays the host total: sysinfo exposes no cgroup CPU-quota count.)
    let cgroup = system.cgroup_limits();
    let total_memory = cgroup
        .as_ref()
        .map(|limits| limits.total_memory)
        .unwrap_or_else(|| system.total_memory());
    let free_memory = cgroup
        .as_ref()
        .map(|limits| limits.free_memory)
        .unwrap_or_else(|| system.available_memory());
    let disk_free = disk_free_bytes(working_dir);

    if cores == 0 && total_memory == 0 && disk_free.is_none() {
        return None;
    }
    Some(format_machine_resources(
        cores,
        total_memory,
        free_memory,
        disk_free,
    ))
}

/// Free bytes on the filesystem that backs `working_dir` — the mount with the longest
/// path prefix of it. `None` when no listed mount covers the directory (a bind mount or
/// network volume sysinfo did not list) or sysinfo reports no disks at all; the line then
/// omits the disk figure rather than report an unrelated volume's space.
fn disk_free_bytes(working_dir: &std::path::Path) -> Option<u64> {
    use sysinfo::Disks;

    let disks = Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|disk| working_dir.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().as_os_str().len())
        .map(|disk| disk.available_space())
}

/// Render the capacity figures. Split from the probes so the wording and number
/// formatting are unit-testable with fixed bytes. A field that failed to probe (0 cores,
/// 0 total memory, no disk) is OMITTED rather than rendered as `0` — "0 CPU core(s), 0.0 GB
/// RAM" would read as a fact and tell the model the host cannot build anything, which is
/// worse than saying nothing.
fn format_machine_resources(
    cores: usize,
    total_memory: u64,
    free_memory: u64,
    disk_free: Option<u64>,
) -> String {
    let gib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let mut parts: Vec<String> = Vec::new();
    if cores > 0 {
        parts.push(format!("{cores} CPU core(s)"));
    }
    if total_memory > 0 {
        parts.push(format!(
            "{:.1} GB RAM ({:.1} GB free)",
            gib(total_memory),
            gib(free_memory),
        ));
    }
    if let Some(disk_free) = disk_free {
        parts.push(format!("{:.1} GB disk free", gib(disk_free)));
    }
    let mut line = format!("Machine (session-start snapshot): {}", parts.join(", "));
    line.push_str(
        ". Size commands for this host: avoid whole-workspace builds/tests or high \
parallelism when RAM or cores are limited; narrow the scope or lower the job count instead.",
    );
    line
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
    fn machine_resources_render_cores_memory_and_optional_disk() {
        let gib = 1024_u64 * 1024 * 1024;
        let with_disk = format_machine_resources(4, 8 * gib, 6 * gib, Some(42 * gib));
        assert!(with_disk.contains("4 CPU core(s)"), "{with_disk}");
        assert!(
            with_disk.contains("8.0 GB RAM (6.0 GB free)"),
            "{with_disk}"
        );
        assert!(with_disk.contains("42.0 GB disk free"), "{with_disk}");
        assert!(
            with_disk.contains("avoid whole-workspace builds"),
            "{with_disk}"
        );

        // No disk figure (sandbox without a reported mount) still names CPU + RAM.
        let no_disk = format_machine_resources(2, 2 * gib, 1 * gib, None);
        assert!(no_disk.contains("2 CPU core(s)"), "{no_disk}");
        assert!(!no_disk.contains("disk free"), "{no_disk}");
    }

    #[test]
    fn machine_resources_omit_probe_failed_fields() {
        let gib = 1024_u64 * 1024 * 1024;
        // CPU probe failed (0 cores) but memory succeeded → omit cores, never "0 CPU core(s)".
        let no_cores = format_machine_resources(0, 8 * gib, 6 * gib, None);
        assert!(!no_cores.contains("CPU core(s)"), "{no_cores}");
        assert!(no_cores.contains("8.0 GB RAM (6.0 GB free)"), "{no_cores}");
        // Memory probe failed but cores + disk succeeded → omit RAM, never "0.0 GB RAM".
        let no_mem = format_machine_resources(4, 0, 0, Some(10 * gib));
        assert!(no_mem.contains("4 CPU core(s)"), "{no_mem}");
        assert!(!no_mem.contains("GB RAM"), "{no_mem}");
        assert!(no_mem.contains("10.0 GB disk free"), "{no_mem}");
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
        let dirs = crate::ProductDirs::new(repo.path().join("product"), ".startup-probe");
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
        assert_eq!(hook.block(None), hook.render());
        assert_eq!(hook.block(Some("You are AtomCode")), hook.render());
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
            !h1.render().contains("GIT STATUS"),
            "no git section outside a repo"
        );

        // A repo → git section present.
        let repo = tempfile::tempdir().unwrap();
        git_init(repo.path());
        let h2 = SessionContextHook::new(repo.path(), repo.path().join("nohome"));
        assert!(
            h2.render().contains("=== GIT STATUS"),
            "git section inside a repo"
        );
    }

    #[tokio::test]
    async fn project_instructions_are_included() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("AGENTS.md"), "project rule X").unwrap();
        let hook = SessionContextHook::new(d.path(), d.path().join("nohome"));
        assert!(hook.render().contains("PROJECT INSTRUCTIONS"));
        assert!(hook.render().contains("project rule X"));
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
        let saved = hook.render(); // captures HEAD #1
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
