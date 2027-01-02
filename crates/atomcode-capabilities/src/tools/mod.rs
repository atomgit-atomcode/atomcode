//! Neutral coding **tools** (L1): fs `read`/`write`/`edit`/`list` + `bash` +
//! `grep`/`glob`, plus a generic approval middleware. Each implements the kernel
//! [`Tool`](atomcode_kernel::tool::Tool) trait against the kernel's MINIMAL
//! [`ToolContext`](atomcode_kernel::tool::ToolContext) (`working_dir` + `cancel`) —
//! deliberately WITHOUT any coding enrichments (no semantic / graph / lsp /
//! file_store / read_cache / file_history / budgets). Those belong to a higher
//! `codeintel` (L1) / `coding` (L2) layer; the neutral fs/exec core lives here.
//!
//! # Trust model (inherited from the kernel)
//!
//! These tools run with the host process's FULL ambient authority — the kernel does
//! not sandbox them (see [`atomcode_kernel::tool`]). Relative paths resolve against
//! `ctx.working_dir`; absolute paths are honored as-is. There is deliberately NO
//! path-escape enforcement here: faking a sandbox at this layer would be FALSE
//! security. OS-level isolation (containers, seccomp, a restricted user) is the
//! EMBEDDER's responsibility.
//!
//! # Risk & approval
//!
//! Each tool declares an arg-aware [`risk`](atomcode_kernel::tool::Tool::risk):
//! read/list/grep/glob are always `Safe`; write/edit are always `Risky` (they mutate
//! the filesystem); `bash` is `Risky` only for commands its danger classifier flags.
//! Risk is advisory metadata — the GATE is the composable [`ApprovalMiddleware`],
//! which reads `risk`, consults an injected [`PermissionStore`], and otherwise
//! round-trips the driver for a decision.

use atomcode_kernel::tool::{ToolRegistry, ToolResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Last-resort per-turn high-water mark for composed child agents. Products can
/// override it, including `0` for unbounded; exact no-progress loops are handled
/// separately by the result-aware tool-loop policy.
const DEFAULT_CHILD_MAX_ROUNDS: u32 = 200;

pub mod apply_patch;
pub mod approval;
pub mod ast_grep;
/// AtomGit REST tools (repo / pr / issue). Opt-in `atomgit` feature.
#[cfg(feature = "atomgit")]
pub mod atomgit;
pub mod automation;
pub mod bash;
pub mod bash_workspace_gate;
pub mod cd;
pub mod credential_bash_gate;
pub mod debug;
pub mod edit;
pub mod encoding;
pub mod git_index;
mod git_status;
pub mod glob;
#[cfg(feature = "grape")]
pub mod grape;
pub mod grep;
pub mod list;
/// Model-facing memory tool (remember / forget / list). Opt-in `memory` feature.
#[cfg(feature = "memory")]
mod memory;
pub(crate) mod office;
pub mod open_file;
pub mod output_artifact;
pub mod parallel_edit;
mod passed_tests;
pub mod pdf;
pub mod permission_rules;
pub mod read;
mod read_paths;
pub mod repair;
pub mod report_finding;
pub mod request_user_input;
pub mod search_replace;
pub mod sensitive_path;
pub(crate) mod shell_commands;
pub mod task;
pub mod todo;
pub mod todo_sources;
mod unified_patch;
pub use apply_patch::{ApplyPatchTool, ImportPatchTool};
/// Network tools (`web_fetch` / `web_search`). Opt-in `web` feature (HTTP stack).
#[cfg(feature = "web")]
pub mod web_fetch;
#[cfg(feature = "web")]
pub mod web_search;
pub mod write;
pub mod write_approval;

/// Tool names that execute an ARBITRARY shell command and must therefore face the same
/// name-keyed middlewares as the foreground `bash` tool: the workspace-boundary gate, the
/// credential-exfil gate, and git-push labeling. `bash_start` backgrounds a command — it
/// runs exactly what `bash` runs — so it belongs here; `bash_poll` / `bash_kill` only read
/// or stop an existing job and carry no command. Single source of truth so a newly added
/// command-running tool can't silently slip past these gates (this exists because a review
/// caught `bash_start` bypassing all three when they hard-coded the literal `"bash"`).
/// Public because a driver's approval policy keys on the same thing (the CLI's `-p`).
pub fn is_command_shell_tool(name: &str) -> bool {
    matches!(name, "bash" | "bash_start" | "pwsh" | "pwsh_start")
}

#[cfg(feature = "memory")]
pub use memory::{memory_writes, MemoryTool};

#[cfg(feature = "atomgit")]
pub use crate::atomgit::push_label_mw::GitPushLabelMiddleware;
#[cfg(feature = "atomgit")]
pub use crate::atomgit::{AtomgitClient, AtomgitConfig, LiveTokenProvider, TokenProvider};
pub use approval::{
    parse_permission_decision, request_approval_decision, ApprovalMiddleware, ApprovalRequest,
    ApprovalResponse, InMemoryPermissionStore, PermissionDecision, PermissionStore, APPROVAL_KIND,
};
pub use ast_grep::AstGrepTool;
#[cfg(feature = "atomgit")]
pub use atomgit::{
    atomgit_tool_names, register_atomgit_tools, AtomgitIssueTool, AtomgitPrTool, AtomgitRepoTool,
};
pub mod powershell;
pub use bash::{
    bash_invocations, normalize_command_for_grant, run_shell, shell_always_grant_scope,
    BashInvocation, BashTool, ShellExit, ShellOutcome,
};
pub use bash_workspace_gate::BashWorkspaceGate;
pub use cd::ChangeDirTool;
pub use credential_bash_gate::{
    bash_command_may_expose_credentials, CredentialBashGate, CredentialShellPolicy,
};
pub use edit::EditFileTool;
pub use glob::GlobTool;
pub use grep::GrepTool;
pub use list::ListDirTool;
pub use open_file::{
    open_local_path, open_local_url, LocalOpener, OpenFileTool, OpenFileWorkspaceGate, OpenTarget,
    Opener,
};
pub use output_artifact::{
    artifact_id, ArtifactMiddleware, ArtifactStore, FetchOutputTool,
    ARTIFACT_TRUNCATION_MARKER_PREFIX, THRESHOLD_BYTES,
};
pub use parallel_edit::ParallelEditTool;
pub use permission_rules::{PermissionRule, PermissionRuleGate, PermissionRules, RuleDecision};
pub use read::ReadFileTool;
pub use repair::{repair_tool_args, RepairToolArgsMiddleware};
pub use report_finding::{Finding, ReportFindingTool};
pub use search_replace::SearchReplaceTool;
pub use sensitive_path::{SensitivePathGate, SensitivePaths};
// What is left of `task`: the scope gate the harness's `DelegationBoundsPlugin`
// puts around a delegated child, and nothing else. The tool itself, its child
// runner and its middlewares had no production caller — the agent that runs
// today mounts the harness's own `subagent-in-process` row, which carries its
// own `task` tool (`harness/src/plugins/subagent.rs`).
pub use task::delegated_write_violation;
pub use todo::TodoTool;
#[cfg(feature = "web")]
pub use web_fetch::WebFetchTool;
#[cfg(feature = "web")]
pub use web_search::WebSearchTool;
pub use write::WriteFileTool;
pub use write_approval::WriteApprovalGate;

/// Names of the full neutral coding toolset — pass to
/// [`ToolRegistry::mount`](atomcode_kernel::tool::ToolRegistry::mount).
pub fn coding_tool_names() -> &'static [&'static str] {
    // NOTE: env-gated tools (`memory`, `request_user_input`) keep their name here
    // UNCONDITIONALLY — `mount()` selects them only when actually registered (gate on),
    // but the name MUST be in this allowlist or the registered tool never reaches the
    // model's API `tools` array (registered != mounted).
    //
    // `memory` is feature-gated on the register side (`#[cfg(feature = "memory")]`
    // around `MemoryTool`), so its name is gated here too — without this gate the
    // default-features `cargo test` would assert a never-registered tool is mounted.
    #[cfg(feature = "memory")]
    {
        return &[
            "read_file",
            "write_file",
            "edit_file",
            "list_directory",
            "open_file",
            "bash",
            "git_status",
            "grep",
            "glob",
            "search_replace",
            "ast_grep",
            "todowrite",
            "fetch_output",
            "memory",
            "request_user_input",
        ];
    }
    #[cfg(not(feature = "memory"))]
    {
        return &[
            "read_file",
            "write_file",
            "edit_file",
            "list_directory",
            "open_file",
            "bash",
            "git_status",
            "grep",
            "glob",
            "search_replace",
            "ast_grep",
            "todowrite",
            "fetch_output",
            "request_user_input",
        ];
    }
}

/// Register the full neutral coding toolset into `reg` (then `mount` the subset a
/// given specialization should expose to the model). Vision support OFF — `read_file`
/// reports images as binary (use [`register_coding_tools_with_vision`] for a VL model).
///
/// `dirs` is where the product keeps its data — the tools that persist or guard
/// it (`memory`, the credential-path checks) take it from here.
pub fn register_coding_tools(reg: &mut ToolRegistry, dirs: &crate::ProductDirs) {
    register_coding_tools_with_vision(reg, false, dirs);
}

/// Like [`register_coding_tools`], but `vision` gates whether `read_file` hands an
/// image file back to the model as an actual picture (a VISION model SEES it) instead
/// of the "binary, cannot display" text. The caller decides the flag from the model
/// using [`crate::provider::model_suggests_vision`], the same detector used by the
/// provider image encoder.
pub fn register_coding_tools_with_vision(
    reg: &mut ToolRegistry,
    vision: bool,
    dirs: &crate::ProductDirs,
) {
    let sensitive = sensitive_path::SensitivePaths::of(dirs);
    reg.register(Arc::new(ReadFileTool::new(vision)));
    reg.register(Arc::new(
        WriteFileTool::default().with_file_diffs(sensitive.clone()),
    ));
    reg.register(Arc::new(
        EditFileTool::default().with_file_diffs(sensitive.clone()),
    ));
    reg.register(Arc::new(ListDirTool::new(dirs.clone())));
    reg.register(Arc::new(OpenFileTool::default()));
    reg.register(Arc::new(git_status::GitStatusTool));
    reg.register(Arc::new(BashTool::new(sensitive.clone())));
    // Background job path for long-running commands (start/poll/kill) — the reference-
    // informed alternative to an ever-larger `timeout` (see tools::bash::background).
    reg.register(Arc::new(bash::BashStartTool::new(sensitive)));
    reg.register(Arc::new(bash::BashPollTool));
    reg.register(Arc::new(bash::BashKillTool));
    reg.register(Arc::new(GrepTool::new(dirs.clone())));
    reg.register(Arc::new(GlobTool::new(dirs.clone())));
    reg.register(Arc::new(SearchReplaceTool::new(dirs.clone())));
    reg.register(Arc::new(AstGrepTool));
    // Gate on ATOMCODE_TODO env var (0/false/off → skip; anything else or absent → register).
    // Mirrors atomcode_core::config::todo_enabled_from_env but inlined here because
    // atomcode-capabilities must NOT depend on atomcode-core (layering constraint).
    let todo_env_off = std::env::var("ATOMCODE_TODO")
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off"
            )
        })
        .unwrap_or(false);
    if !todo_env_off {
        // Single `todowrite` tool: accepts the full-list plan shape AND the incremental
        // `{action}` shape (merged — was a separate `todo` tool). One tool = no plan-vs-patch
        // tool-choice confusion for the model; the reducer distinguishes by arg SHAPE.
        reg.register(Arc::new(TodoTool::new()));
    }
    // Gate on ATOMCODE_REQUEST_USER_INPUT (default ON — opt-out via 0/false/off/empty).
    // Register UNLESS the env var is explicitly set to a falsy value.
    //
    // INTENTIONAL DUPLICATION: the same env-var logic lives in
    // `atomcode_config::config::request_user_input_enabled_from_env` (the authoritative
    // helper used by atomcode-coding's persona gate).  We cannot call that helper here
    // because `atomcode-config` is NOT a dependency of `atomcode-capabilities` under the
    // `tools` feature (it would drag in unwanted transitive deps for embedders that only
    // need the tools layer).  If you change the logic here, mirror the change in
    // `atomcode-config/src/config/mod.rs::request_user_input_enabled_from_env` and vice
    // versa.  The two blocks MUST stay in sync.
    let request_user_input_on = match std::env::var("ATOMCODE_REQUEST_USER_INPUT")
        .ok()
        .as_deref()
        .map(|v| v.trim().to_ascii_lowercase())
    {
        Some(v) if v == "0" || v == "false" || v == "off" || v.is_empty() => false,
        _ => true, // default ON — unset, or any other value
    };
    if request_user_input_on {
        reg.register(Arc::new(
            crate::tools::request_user_input::RequestUserInputTool,
        ));
    }
    // Gate on ATOMCODE_MEMORY_TOOL (0/false/off → skip; absent/other → register).
    // Mirrors the TodoTool env gate; the tool name stays in `coding_tool_names()`
    // unconditionally (mount() skips unregistered names).
    #[cfg(feature = "memory")]
    {
        let memory_off = std::env::var("ATOMCODE_MEMORY_TOOL")
            .ok()
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "off"
                )
            })
            .unwrap_or(false);
        if !memory_off {
            reg.register(Arc::new(MemoryTool::new(dirs.clone())));
        }
    }
}

/// Apply `CREATE_NO_WINDOW` on Windows so a spawned child does not pop a console window;
/// no-op elsewhere. Critical in headless/daemon mode (e.g. the WeChat clawbot / OpenClaw
/// bridge): with no console to inherit, each `cmd.exe` spawn would otherwise allocate a
/// NEW console window — the "一对话桌面就闪" flash the user reported. Re-exported from the
/// crate-shared [`crate::process_utils`] so there is ONE implementation (this module's
/// local copy was deduped into that home, which also carries the `std` `_sync` variant).
pub(crate) use crate::process_utils::suppress_console_window;

/// Argument keys whose value names the THING a call acts on, in probe order. Covers every
/// current target-taking tool (`file_path` for read/write/edit, `path` for list/glob,
/// `pattern` for glob/grep, `url` for web_fetch).
pub(crate) const TARGET_ARG_KEYS: &[&str] = &["file_path", "path", "pattern", "url", "query"];

/// The target values a call names, as written. Used to build grant keys and to match
/// permission rules — both need "what does this call act on?" to be stable against argument
/// NOISE that does not change the answer (a different `offset`/`limit` window over the same
/// file must not look like a different target). Empty when the call names no target, in which
/// case callers fall back to the raw arguments.
pub(crate) fn target_arg_values(args: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(args) else {
        return Vec::new();
    };
    let mut targets: Vec<String> = TARGET_ARG_KEYS
        .iter()
        .filter_map(|key| value.get(*key).and_then(|v| v.as_str()).map(String::from))
        .collect();
    if let Some(paths) = value.get("file_paths").and_then(|v| v.as_array()) {
        targets.extend(paths.iter().filter_map(|v| v.as_str().map(str::to_owned)));
    }
    targets
}

/// Concrete file targets, excluding search patterns and network/query strings.
pub(crate) fn file_target_arg_values(args: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(args) else {
        return Vec::new();
    };
    let mut paths: Vec<String> = ["file_path", "path"]
        .into_iter()
        .filter_map(|k| value.get(k).and_then(|v| v.as_str()).map(str::to_owned))
        .collect();
    if let Some(many) = value.get("file_paths").and_then(|v| v.as_array()) {
        paths.extend(many.iter().filter_map(|v| v.as_str().map(str::to_owned)));
    }
    paths
}

/// Resolve a model-supplied path: leading `~`/`~/` → home dir; absolute → as-is;
/// relative → joined to `working_dir`. NO escape enforcement (see the module
/// trust-model note). `~` expansion (via the crate-shared [`crate::pathutil`], so
/// `tools` and `codeintel` agree) gives parity with the shell the `bash` tool relies
/// on — fixing `read_file("~/.atomcode/x")` resolving to the broken `<cwd>/~/…`.
pub fn resolve_path(raw: &str, working_dir: &Path) -> PathBuf {
    if let Some(home) = crate::pathutil::expand_tilde(raw) {
        return home;
    }
    if is_absolute_path(raw) {
        PathBuf::from(raw)
    } else {
        working_dir.join(raw)
    }
}

/// Max entries listed in a not-found hint before it is truncated.
const HINT_MAX_ENTRIES: usize = 40;

/// Explain a not-found path by naming the deepest ancestor that DOES exist and listing what
/// is in it. Returns `""` when there is nothing safe or useful to say.
///
/// Why: `path not found: <abs path>` tells the model only that it was wrong, not where the
/// tree actually stops — so it guesses again, deeper (`app/src` → `app/src/main/java`), and
/// burns a turn per guess. The nearest existing ancestor plus its entries is the one fact
/// that ends the loop, and it is a fact we can prove by reading the directory (nothing here
/// asserts anything about what the model was *trying* to find).
///
/// SAFETY: the walk stops at the workspace boundary. These tools deliberately do NOT enforce
/// containment (see the module trust-model note), so a model may pass any absolute path; a
/// hint that listed whatever lies outside would turn a typo into "enumerate the user's home
/// directory into model context".
///
/// HANG-SAFE: the blocking `canonicalize`/`read_dir` run OFF the async runtime thread and are
/// bounded by [`GATE_FS_TIMEOUT`] (a workspace on a stalled network mount can wedge these for
/// minutes — the same reason the permission gate uses [`run_bounded`]). A timeout degrades to
/// no hint, never a frozen turn loop. Centralized here so no call site can forget it.
pub(crate) async fn not_found_hint(missing: &Path, working_dir: &Path) -> String {
    let missing = missing.to_path_buf();
    let working_dir = working_dir.to_path_buf();
    run_bounded(GATE_FS_TIMEOUT, String::new(), move || {
        not_found_hint_blocking(&missing, &working_dir)
    })
    .await
}

/// Pure, blocking core of [`not_found_hint`] (kept separate so the boundary logic is unit-
/// testable without a runtime). MUST run off the async worker — see the wrapper.
fn not_found_hint_blocking(missing: &Path, working_dir: &Path) -> String {
    let Ok(root) = crate::pathnorm::canonicalize(working_dir) else {
        return String::new();
    };
    // Walk up from the parent — `missing` itself is the thing that does not exist.
    let mut cur = missing.parent();
    while let Some(candidate) = cur {
        // `canonicalize` succeeds only for paths that exist, so this doubles as the
        // existence test for each ancestor.
        if let Ok(real) = crate::pathnorm::canonicalize(candidate) {
            if !real.starts_with(&root) {
                return String::new(); // left the workspace — say nothing
            }
            if !real.is_dir() {
                return String::new(); // an ancestor is a FILE; there is nothing to list
            }
            return render_dir_hint(&real);
        }
        cur = candidate.parent();
    }
    String::new()
}

/// Render `dir`'s entries for a not-found hint: directories first (trailing `/`), then files,
/// each group sorted by name so the text is deterministic. Build/VCS/cache dirs are dropped —
/// the same noise the walkers skip.
fn render_dir_hint(dir: &Path) -> String {
    let Ok(read) = std::fs::read_dir(dir) else {
        return String::new();
    };
    let mut names: Vec<(bool, String)> = Vec::new();
    for ent in read.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        // Same filter the walkers use (`is_skip_dir` also drops `.venv-*`), so the hint
        // never surfaces noise the tools would otherwise skip.
        if is_skip_dir(&name) {
            continue;
        }
        let is_dir = ent.file_type().map(|t| t.is_dir()).unwrap_or(false);
        names.push((is_dir, name));
    }
    if names.is_empty() {
        return format!(
            "\nNearest existing directory: {} (it is empty).",
            crate::pathnorm::to_display(dir)
        );
    }
    names.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let total = names.len();
    let mut shown: Vec<String> = names
        .iter()
        .take(HINT_MAX_ENTRIES)
        .map(|(is_dir, n)| if *is_dir { format!("{n}/") } else { n.clone() })
        .collect();
    if total > HINT_MAX_ENTRIES {
        shown.push(format!("… (+{} more)", total - HINT_MAX_ENTRIES));
    }
    format!(
        "\nNearest existing directory: {} — contains: {}",
        crate::pathnorm::to_display(dir),
        shown.join(", ")
    )
}

/// Coerce every line ending in `s` to `eol` (`"\n"` or `"\r\n"`): collapse any `\r\n`
/// to `\n`, then expand to the target. Idempotent for `"\n"`. Used by the editors so a
/// model that copied LF text from `read_file` (which strips `\r` via `str::lines()`) can
/// still match — and not corrupt — a CRLF file on disk.
pub(crate) fn coerce_eol(s: &str, eol: &str) -> String {
    if eol == "\r\n" {
        s.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        s.replace("\r\n", "\n")
    }
}

/// Windows-aware absolute-path test. `Path::is_absolute()` is **platform-dependent**:
/// on a Unix build it rejects `G:\foo` (treats the whole thing as one relative name),
/// so `working_dir.join("G:\\…")` silently produces garbage. A coding agent receives
/// paths for the USER's platform, which may differ from the build target (and tests
/// must be reproducible off Windows), so we additionally recognize Windows roots:
/// drive-letter (`C:\`, `C:/`) and UNC (`\\server\share`).
pub(crate) fn is_absolute_path(raw: &str) -> bool {
    if Path::new(raw).is_absolute() {
        return true;
    }
    let b = raw.as_bytes();
    // Drive-rooted: `X:\` or `X:/` (a bare `X:` is drive-RELATIVE, not absolute).
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        return true;
    }
    // UNC: `\\server\share` (the `//…` form is already caught by is_absolute on Unix).
    b.len() >= 2 && b[0] == b'\\' && b[1] == b'\\'
}

// The walk-exclusion list lives in the ungated `pathutil` module so the `codeintel`
// index walk (independent of the `tools` feature) shares the SAME list — re-exported
// here so the in-crate walkers keep referring to it as `is_skip_dir` / `SKIP_DIRS`.
pub(crate) use crate::pathutil::is_skip_dir;

/// Heuristic binary sniff over the first 8 KiB: any NUL byte ⇒ binary (the `file(1)`
/// heuristic); otherwise >30% non-text control bytes ⇒ binary. The 30% threshold
/// tolerates UTF-8 multibyte text (CJK / emoji), which a byte-level scan would
/// otherwise misread as "control".
pub(crate) fn looks_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    // Half the bytes of UTF-16 text are zero. Its mark says what it is; whether the rest
    // holds to that is seen when it is decoded.
    if sample.is_empty() || encoding::utf16_mark(sample).is_some() {
        return false;
    }
    if sample.contains(&0) {
        return true;
    }
    let nonprint = sample
        .iter()
        .filter(|&&b| b < 9 || (b > 13 && b < 32))
        .count();
    nonprint * 100 / sample.len() > 30
}

/// A successful tool result (`is_error: false`). `call_id` is filled by the kernel
/// after `execute` returns.
pub(crate) fn ok(content: impl Into<String>) -> ToolResult {
    ToolResult {
        call_id: String::new(),
        content: content.into(),
        is_error: false,
        images: vec![],
    }
}
/// A successful tool result that also carries inline `images` for a VISION model to
/// SEE (e.g. `read_file` returning a picture). The agent loop lifts these onto a
/// follow-up `Role::User` message — the only role a provider serializes images on.
pub(crate) fn ok_with_images(
    content: impl Into<String>,
    images: Vec<atomcode_kernel::message::ImageContent>,
) -> ToolResult {
    ToolResult {
        call_id: String::new(),
        content: content.into(),
        is_error: false,
        images,
    }
}
/// A failed tool result (`is_error: true`) — surfaced to the model so it can recover.
pub(crate) fn err(content: impl Into<String>) -> ToolResult {
    ToolResult {
        call_id: String::new(),
        content: content.into(),
        is_error: true,
        images: vec![],
    }
}

/// Max wall-clock a permission gate may spend on blocking filesystem classification
/// (path canonicalization). The workspace can sit on a stalled mount (e.g. a hung
/// network share) where `std::fs::canonicalize` blocks for minutes; bounding it keeps
/// the kernel's turn loop responsive (Esc/Ctrl-C stay live) instead of freezing — the
/// exact symptom of a `before()` gate hanging on `/Volumes/<share>`.
pub(crate) const GATE_FS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Run blocking `f` OFF the async worker (so a stalled syscall can't pin the runtime
/// thread mid-poll), bounded by `timeout`. Returns `default` if `f` doesn't finish in
/// time or its thread panics — a hung filesystem degrades to a safe fallback, never a
/// hang. The orphaned blocking thread is abandoned (it finishes when the syscall
/// eventually returns); acceptable for the rare stalled-mount case.
pub(crate) async fn run_bounded<T, F>(timeout: std::time::Duration, default: T, f: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    match tokio::time::timeout(timeout, tokio::task::spawn_blocking(f)).await {
        Ok(Ok(v)) => v,
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    /// Nothing these registration tests do reaches the user tree.
    fn test_dirs() -> crate::ProductDirs {
        crate::ProductDirs::new("/nonexistent/tree", ".ours")
    }

    use super::*;
    use atomcode_kernel::tool::ToolRegistry;

    #[test]
    fn command_shell_tools_are_bash_and_bash_start_only() {
        // The name-keyed gates (workspace / credential / push-label) route through this, so a
        // command-running tool is gated and a read/stop tool (or anything else) is not.
        assert!(is_command_shell_tool("bash"));
        assert!(is_command_shell_tool("bash_start"));
        assert!(!is_command_shell_tool("bash_poll"));
        assert!(!is_command_shell_tool("bash_kill"));
        assert!(!is_command_shell_tool("read_file"));
    }

    #[tokio::test]
    async fn run_bounded_yields_default_when_blocking_exceeds_timeout() {
        // A stalled syscall (simulated by a long sleep on the blocking thread) must NOT
        // hang the caller: the bound fires and returns the safe default well before the
        // closure would finish.
        let got = run_bounded(std::time::Duration::from_millis(50), false, || {
            std::thread::sleep(std::time::Duration::from_millis(800));
            true
        })
        .await;
        assert!(
            !got,
            "exceeding the timeout must return the default, not block"
        );
    }

    #[tokio::test]
    async fn run_bounded_returns_value_when_fast() {
        let got = run_bounded(std::time::Duration::from_secs(5), false, || true).await;
        assert!(got, "a fast closure returns its real value");
    }

    #[test]
    fn resolve_path_treats_windows_drive_and_unc_as_absolute() {
        let wd = Path::new("/work/proj");
        // A Windows drive path (either slash style) must NOT be joined onto the
        // working dir — doing so produces garbage like `/work/proj/G:\VR2024\…`
        // and makes the agent report an existing file as "does not exist".
        assert_eq!(
            resolve_path(r"G:\VR2024\keystore", wd),
            PathBuf::from(r"G:\VR2024\keystore")
        );
        assert_eq!(
            resolve_path("G:/VR2024/keystore", wd),
            PathBuf::from("G:/VR2024/keystore")
        );
        // UNC paths are absolute too.
        assert_eq!(
            resolve_path(r"\\server\share\f", wd),
            PathBuf::from(r"\\server\share\f")
        );
        // Plain relative paths still join onto the working dir.
        assert_eq!(
            resolve_path("src/main.rs", wd),
            PathBuf::from("/work/proj/src/main.rs")
        );
    }

    /// A model that guesses a conventional layout (`app/src/main/java` for a Gradle project)
    /// gets `path not found` and nothing else — so it guesses again, deeper. The hint gives it
    /// the one fact that ends the guessing: where the path stops existing, and what is actually
    /// there.
    #[test]
    fn not_found_hint_names_nearest_existing_ancestor_and_its_entries() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path();
        std::fs::create_dir(wd.join("app")).unwrap();
        std::fs::write(wd.join("app").join("build.gradle"), "").unwrap();
        std::fs::create_dir(wd.join("app").join("libs")).unwrap();

        // The model guessed two levels past where the tree actually stops.
        let hint = not_found_hint_blocking(&wd.join("app/src/main/java"), wd);

        assert!(hint.contains("app"), "{hint}");
        assert!(hint.contains("build.gradle"), "{hint}");
        assert!(hint.contains("libs/"), "directories are marked: {hint}");
    }

    /// The tools deliberately do NOT enforce workspace containment (see the module trust-model
    /// note), so a model can hand in any absolute path. Listing a directory outside the
    /// workspace would pull the user's home — or anything else on disk — into model context as
    /// a side effect of a typo. The hint stays inside the workspace or says nothing.
    #[test]
    fn not_found_hint_never_lists_outside_the_working_dir() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path().join("workspace");
        std::fs::create_dir(&wd).unwrap();
        // A sibling of the workspace, holding something we must never enumerate.
        let outside = d.path().join("elsewhere");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("id_rsa"), "").unwrap();

        let hint = not_found_hint_blocking(&outside.join("nope/deeper"), &wd);

        assert!(
            hint.is_empty(),
            "must not enumerate outside the workspace: {hint}"
        );
    }

    /// The HARD escape the boundary actually defends: a symlink INSIDE the workspace that
    /// points OUT of it. A byte-prefix check on the un-resolved path would pass
    /// (`<wd>/link/...` starts with `<wd>`) and leak the target's contents; the guard is only
    /// sound because it canonicalizes both sides (resolving the symlink) before comparing. This
    /// pins that — if `pathnorm::canonicalize` were ever swapped for a lexical normalizer, the
    /// leak would come back and this test would catch it. (Unix-only: reliable symlink creation.)
    #[cfg(unix)]
    #[test]
    fn not_found_hint_does_not_follow_a_symlink_out_of_the_workspace() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path().join("workspace");
        std::fs::create_dir(&wd).unwrap();
        let outside = d.path().join("secrets");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("id_rsa"), "").unwrap();
        // A symlink inside the workspace pointing at the secret dir outside it.
        std::os::unix::fs::symlink(&outside, wd.join("link")).unwrap();

        // The model asks for a missing path UNDER the escaping symlink.
        let hint = not_found_hint_blocking(&wd.join("link/nope"), &wd);

        assert!(
            hint.is_empty() && !hint.contains("id_rsa"),
            "a symlink escaping the workspace must not be enumerated: {hint}"
        );
    }

    /// `..` traversal that climbs out of the workspace is resolved by canonicalize and rejected,
    /// same as the symlink case.
    #[test]
    fn not_found_hint_rejects_dotdot_escape() {
        let d = tempfile::tempdir().unwrap();
        let wd = d.path().join("workspace");
        std::fs::create_dir(&wd).unwrap();
        let outside = d.path().join("secrets");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("id_rsa"), "").unwrap();

        let hint = not_found_hint_blocking(&wd.join("../secrets/nope"), &wd);

        assert!(hint.is_empty(), "a `..` escape must say nothing: {hint}");
    }

    /// The workspace root itself is a valid nearest-existing ancestor — that is the common
    /// case for a first-turn guess like `src/` in a project that has no `src/`.
    #[test]
    fn not_found_hint_accepts_the_working_dir_itself_as_the_ancestor() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.py"), "").unwrap();

        let hint = not_found_hint_blocking(&d.path().join("src"), d.path());

        assert!(hint.contains("main.py"), "{hint}");
    }

    /// The canonical list of tool names `register_coding_tools` and
    /// `coding_tool_names` must agree on — the single source of truth for these
    /// tests. Adding/removing a tool updates only this list; the assertions below
    /// fail if the code doesn't match.
    const EXPECTED_TOOL_NAMES: &[&str] = &[
        "read_file",
        "write_file",
        "edit_file",
        "list_directory",
        "open_file",
        "bash",
        "git_status",
        "grep",
        "glob",
        "search_replace",
        "ast_grep",
        "todowrite",
    ];

    #[test]
    fn coding_tool_names_matches_expected_list() {
        let names = coding_tool_names();
        // Every name in EXPECTED_TOOL_NAMES must appear in coding_tool_names().
        for expected_name in EXPECTED_TOOL_NAMES {
            assert!(
                names.contains(expected_name),
                "coding_tool_names() must include '{expected_name}'"
            );
        }
        // "memory" is included only when the `memory` feature is on (feature-gated
        // both in register_coding_tools_with_vision and in coding_tool_names()).
        #[cfg(feature = "memory")]
        assert!(
            names.contains(&"memory"),
            "coding_tool_names() must include 'memory'"
        );
        // "request_user_input" is always included in coding_tool_names() (mount() skips it
        // when ATOMCODE_REQUEST_USER_INPUT is off; the name itself is unconditional).
        assert!(
            names.contains(&"request_user_input"),
            "coding_tool_names() must include 'request_user_input'"
        );
        // "fetch_output" is always in coding_tool_names() — mount() drops it when the
        // session-gated FetchOutputTool is not registered; the name itself is unconditional.
        assert!(
            names.contains(&"fetch_output"),
            "coding_tool_names() must include 'fetch_output'"
        );
        // No stale or duplicate names beyond EXPECTED_TOOL_NAMES + the gated extras.
        #[cfg(feature = "memory")]
        let extras: &[&str] = &["memory", "request_user_input", "fetch_output"];
        #[cfg(not(feature = "memory"))]
        let extras: &[&str] = &["request_user_input", "fetch_output"];
        let expected_full: Vec<&str> = EXPECTED_TOOL_NAMES
            .iter()
            .copied()
            .chain(extras.iter().copied())
            .collect();
        let mut sorted_names = names.to_vec();
        sorted_names.sort();
        let mut sorted_expected = expected_full.clone();
        sorted_expected.sort();
        assert_eq!(
            sorted_names, sorted_expected,
            "coding_tool_names() must match EXPECTED_TOOL_NAMES + memory + request_user_input + fetch_output"
        );
    }

    #[test]
    fn register_coding_tools_has_no_extra_or_missing_tools() {
        let mut reg = ToolRegistry::new();
        register_coding_tools(&mut reg, &test_dirs());

        // Mount all names from the expected list.
        let mounted = reg.mount(EXPECTED_TOOL_NAMES);
        for name in EXPECTED_TOOL_NAMES {
            assert!(
                mounted.get(name).is_some(),
                "registered tool '{name}' must be mountable by name"
            );
            // Each mounted tool's name() must match the key it was registered under.
            let tool = mounted.get(name).unwrap();
            assert_eq!(
                tool.name(),
                *name,
                "tool.name() must match the registration key '{name}'"
            );
        }
        // The mount must have resolved exactly the expected number of tools.
        assert_eq!(
            mounted.defs().len(),
            EXPECTED_TOOL_NAMES.len(),
            "mount must resolve all expected tools"
        );
    }

    #[test]
    fn register_coding_tools_all_tools_have_valid_defs() {
        let mut reg = ToolRegistry::new();
        register_coding_tools(&mut reg, &test_dirs());
        let mounted = reg.mount(EXPECTED_TOOL_NAMES);

        for def in mounted.defs() {
            assert!(!def.name.is_empty(), "tool name must not be empty");
            assert!(
                !def.description.is_empty(),
                "tool '{}' must have a description",
                def.name
            );
            assert!(
                def.parameters.get("type").and_then(|v| v.as_str()) == Some("object"),
                "tool '{}' parameters must be a JSON object with type=object",
                def.name
            );
        }
    }

    #[test]
    fn unmounted_tools_are_not_resolvable() {
        let mut reg = ToolRegistry::new();
        register_coding_tools(&mut reg, &test_dirs());

        // Mount only a subset; tools not in this list must not resolve.
        let subset = &["read_file", "bash", "grep"];
        let mounted = reg.mount(subset);
        assert!(mounted.get("read_file").is_some());
        assert!(mounted.get("bash").is_some());
        assert!(mounted.get("grep").is_some());
        // An unmounted tool must not be resolvable.
        assert!(
            mounted.get("write_file").is_none(),
            "unmounted tool must not resolve"
        );
        assert!(
            mounted.get("edit_file").is_none(),
            "unmounted tool must not resolve"
        );
        assert!(
            mounted.get("open_file").is_none(),
            "unmounted tool must not resolve"
        );
    }

    /// A `/model` swap re-mounts the row that offers `read_file`, to refresh
    /// its vision flag. This guards the mechanism that fix relies on: re-registering with a
    /// new `vision` value OVERWRITES the prior `read_file`, so a model swap from text→vision
    /// (or vision→text) actually changes how it treats an image — it does not go stale.
    #[tokio::test]
    async fn re_registering_read_file_overwrites_its_vision_flag() {
        use atomcode_kernel::tool::{ProgressSink, ToolContext};
        let d = tempfile::tempdir().unwrap();
        // A real (tiny) JPEG: one that does not decode is never attached.
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(8, 8))
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        std::fs::write(d.path().join("c.jpg"), jpeg).unwrap();
        let ctx = ToolContext {
            working_dir: d.path().to_path_buf(),
            cancel: Default::default(),
            progress: ProgressSink::noop(),
            requester: None,
        };

        // First mount: text-only model → a read of an image says it cannot be seen.
        let mut reg = ToolRegistry::new();
        register_coding_tools_with_vision(&mut reg, false, &test_dirs());
        let r = reg
            .mount(&["read_file"])
            .get("read_file")
            .unwrap()
            .execute(r#"{"file_path":"c.jpg"}"#, &ctx)
            .await;
        assert!(
            r.images.is_empty() && r.content.contains("cannot view images"),
            "{}",
            r.content
        );

        // Re-register on the SAME registry as if the model swapped to a VL model → the read
        // tool must now hand over the image, proving the swap takes effect (no stale flag).
        register_coding_tools_with_vision(&mut reg, true, &test_dirs());
        let r = reg
            .mount(&["read_file"])
            .get("read_file")
            .unwrap()
            .execute(r#"{"file_path":"c.jpg"}"#, &ctx)
            .await;
        assert_eq!(
            r.images.len(),
            1,
            "after re-register with vision, image must be attached: {}",
            r.content
        );
    }

    #[test]
    fn todowrite_registered_under_new_name() {
        let mut reg = ToolRegistry::new();
        register_coding_tools(&mut reg, &test_dirs());
        let mounted = reg.mount(coding_tool_names());
        let names: Vec<String> = mounted.defs().into_iter().map(|d| d.name).collect();
        assert!(
            names.iter().any(|n| n == "todowrite"),
            "todowrite must be registered: {names:?}"
        );
    }

    #[test]
    #[serial_test::serial(request_user_input_env)]
    fn request_user_input_gated_on_by_default_off_when_opt_out() {
        // default (unset) → registered (default ON)
        std::env::remove_var("ATOMCODE_REQUEST_USER_INPUT");
        let mut reg = ToolRegistry::new();
        register_coding_tools_with_vision(&mut reg, false, &test_dirs());
        let names_on: Vec<String> = reg
            .mount(&["request_user_input"])
            .defs()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert!(
            names_on.iter().any(|n| n == "request_user_input"),
            "must be ON by default: {names_on:?}"
        );

        // explicit opt-out → NOT registered
        std::env::set_var("ATOMCODE_REQUEST_USER_INPUT", "0");
        let mut reg2 = ToolRegistry::new();
        register_coding_tools_with_vision(&mut reg2, false, &test_dirs());
        let names_off: Vec<String> = reg2
            .mount(&["request_user_input"])
            .defs()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert!(
            !names_off.iter().any(|n| n == "request_user_input"),
            "must be OFF when opt-out: {names_off:?}"
        );
        std::env::remove_var("ATOMCODE_REQUEST_USER_INPUT");
    }

    /// `memory` is registered when `ATOMCODE_MEMORY_TOOL` is unset, and absent when
    /// `ATOMCODE_MEMORY_TOOL=0`. Uses `MountedTools::defs()` (the stable public API)
    /// since `MountedTools` does not expose `.len()`/`.is_empty()` directly.
    #[cfg(feature = "memory")]
    #[test]
    fn memory_tool_registered_unless_env_off() {
        std::env::remove_var("ATOMCODE_MEMORY_TOOL");
        let mut reg = ToolRegistry::new();
        register_coding_tools_with_vision(&mut reg, false, &test_dirs());
        assert!(
            reg.mount(&["memory"]).defs().len() == 1,
            "memory mounts when env unset"
        );

        std::env::set_var("ATOMCODE_MEMORY_TOOL", "0");
        let mut reg_off = ToolRegistry::new();
        register_coding_tools_with_vision(&mut reg_off, false, &test_dirs());
        assert!(
            reg_off.mount(&["memory"]).defs().is_empty(),
            "memory absent when env=0"
        );
        std::env::remove_var("ATOMCODE_MEMORY_TOOL");
    }

    #[cfg(feature = "memory")]
    #[test]
    fn coding_tool_names_includes_memory() {
        assert!(coding_tool_names().contains(&"memory"));
    }

    /// Regression: the tool must reach `MountedTools::defs()` (the API tools array) by
    /// default — not merely be registered. Previously `request_user_input` was registered
    /// but absent from `coding_tool_names()`, so `mount()` never selected it and the model
    /// never saw it.
    #[test]
    #[serial_test::serial(request_user_input_env)]
    fn request_user_input_default_on_reaches_mounted_defs() {
        std::env::remove_var("ATOMCODE_REQUEST_USER_INPUT");
        let mut reg = ToolRegistry::new();
        register_coding_tools(&mut reg, &test_dirs());
        let mounted = reg.mount(coding_tool_names());
        let has = mounted
            .defs()
            .iter()
            .any(|d| d.name == "request_user_input");
        assert!(
            has,
            "default-on request_user_input must be MOUNTED and present in API defs() when unset"
        );
    }

    #[test]
    #[serial_test::serial(request_user_input_env)]
    fn request_user_input_absent_from_defs_when_opt_out() {
        std::env::set_var("ATOMCODE_REQUEST_USER_INPUT", "0");
        let mut reg = ToolRegistry::new();
        register_coding_tools(&mut reg, &test_dirs());
        let mounted = reg.mount(coding_tool_names());
        std::env::remove_var("ATOMCODE_REQUEST_USER_INPUT");
        assert!(
            !mounted
                .defs()
                .iter()
                .any(|d| d.name == "request_user_input"),
            "opt-out (ATOMCODE_REQUEST_USER_INPUT=0) must not mount request_user_input"
        );
    }
}

/// Keep slow searches observable without spawning a second task or changing
/// their existing deadline/cancellation semantics. Fast lookups emit nothing.
async fn search_with_activity(
    scope: &str,
    progress: &atomcode_kernel::tool::ProgressSink,
    search: impl std::future::Future<Output = ToolResult>,
) -> ToolResult {
    use tokio::time::{Duration, Instant, MissedTickBehavior};
    let began = Instant::now();
    let mut ticks =
        tokio::time::interval_at(began + Duration::from_secs(1), Duration::from_secs(1));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tokio::pin!(search);
    loop {
        tokio::select! {
            biased;
            result = &mut search => return result,
            _ = ticks.tick() => progress.emit(format!(
                "Searching · {}s elapsed · {scope} · cancel to stop",
                began.elapsed().as_secs()
            )),
        }
    }
}

/// Per-call discovery switches override the mounted project/user defaults.
#[derive(Default, serde::Deserialize)]
pub(crate) struct SearchOverrides {
    respect_gitignore: Option<bool>,
    include_hidden: Option<bool>,
    follow_symlinks: Option<bool>,
}
impl SearchOverrides {
    pub(crate) fn resolve(
        &self,
        defaults: &crate::world::WalkOptions,
        ctx: &atomcode_kernel::tool::ToolContext,
    ) -> crate::world::WalkOptions {
        let mut out = defaults.clone().bounded();
        if let Some(value) = self.respect_gitignore {
            out.respect_gitignore = value;
        }
        if let Some(value) = self.include_hidden {
            out.include_hidden = value;
        }
        if let Some(value) = self.follow_symlinks {
            out.follow_symlinks = value;
        }
        out.progress = ctx.progress.clone();
        out
    }
}
