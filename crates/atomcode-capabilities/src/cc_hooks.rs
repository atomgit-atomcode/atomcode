//! Claude-Code-compatible EXTERNAL hooks for the new (kernel) stack.
//!
//! User and plugin hook commands run on the kernel lifecycle/tool seams.
//!
//! ONE [`CCExternalHooks`] instance implements BOTH traits — register it as a
//! lifecycle hook AND as a tool middleware (it carries the same loaded config):
//! - [`LifecycleHooks`]: `session_start` / `session_end` / `user_prompt_submit`,
//!   plus `turn_complete` (mapped to the CC `Stop` / `StopFailure` terminal events)
//! - [`ToolMiddleware`]: `before` (PreToolUse) / `after` (PostToolUse)
//!
//! User/project hooks retain shell semantics. Plugin hooks require explicitly
//! authorized bundle content and a checked entry point; invalid configurations
//! are withheld by the loader. Runtime content-verification failures fail closed.
//!
//! GRACEFUL BY DESIGN: a hook that times out, fails to spawn, or emits garbage is a
//! silent continue — a broken hook never wedges the turn. Only an explicit `deny` /
//! `block` decision, or a bare exit `2` that carries a DELIBERATE reason (per CC's
//! contract), stops a tool / prompt. A bare exit `2` with no output, or whose stderr
//! is just a command launch failure (e.g. a plugin's `python3 "$CLAUDE_PLUGIN_ROOT/
//! x.py"` whose path doesn't resolve → python `can't open file` → exit 2), is treated
//! as a broken hook and does NOT block — see [`deliberate_block_reason`]. Any other
//! non-zero exit is a non-blocking error and the turn proceeds.

pub mod inspection;

use atomcode_i18n::product::{t, Msg};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use atomcode_kernel::event::StopReason;
use atomcode_kernel::hook::{LifecycleHooks, TurnCtx};
use atomcode_kernel::message::Conversation;
use atomcode_kernel::middleware::{AfterOutcome, BeforeOutcome, ToolMiddleware};
use atomcode_kernel::request::RequestCtx;
use atomcode_kernel::tool::{Tool, ToolCall, ToolResult};

use crate::tools::{request_approval_decision, ApprovalRequest, PermissionDecision, APPROVAL_KIND};

// ───────────────────────────── event + config ─────────────────────────────

/// The lifecycle events this port surfaces. A subset of CC's full surface — the
/// high-value events real plugins use. (PreCompact / subagent / batch etc. need
/// new kernel seams and are out of scope here.) `Stop` / `StopFailure` cover the
/// turn-terminal pair: every turn end fires EXACTLY ONE of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    /// Fired when a tool call FAILS (`ToolResult.is_error`), so a plugin can tell
    /// "tool succeeded" (`PostToolUse`) apart from "tool failed" (`PostToolUseFailure`).
    PostToolUseFailure,
    /// The driver was asked to approve a tool call and the turn is waiting. Unlike
    /// CC's event of the same name it only NOTIFIES: a decision printed by the hook
    /// is ignored, so a plugin cannot approve a call in the person's place.
    PermissionRequest,
    SessionStart,
    SessionEnd,
    UserPromptSubmit,
    /// Turn ended (normal stop, safety fuses, user cancel, rate-limit pause).
    Stop,
    /// Turn ended because of an API/provider failure (`ProviderError` / `Timeout`).
    StopFailure,
}

impl HookEvent {
    /// Accept BOTH spellings: CC PascalCase (`PreToolUse`) and the legacy
    /// atomcode snake_case (`pre_tool_use`). Unknown events return `None` so the
    /// loader skips them (logged by the caller, not silently dropped).
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "PreToolUse" | "pre_tool_use" => HookEvent::PreToolUse,
            "PostToolUse" | "post_tool_use" => HookEvent::PostToolUse,
            "PostToolUseFailure" | "post_tool_use_failure" => HookEvent::PostToolUseFailure,
            "PermissionRequest" | "permission_request" => HookEvent::PermissionRequest,
            "SessionStart" | "session_start" => HookEvent::SessionStart,
            "SessionEnd" | "session_end" => HookEvent::SessionEnd,
            "UserPromptSubmit" | "user_prompt_submit" => HookEvent::UserPromptSubmit,
            "Stop" | "stop" => HookEvent::Stop,
            "StopFailure" | "stop_failure" => HookEvent::StopFailure,
            _ => return None,
        })
    }

    /// The CC `hook_event_name` string (PascalCase) sent in the stdin payload.
    fn cc_name(self) -> &'static str {
        match self {
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::PostToolUseFailure => "PostToolUseFailure",
            HookEvent::PermissionRequest => "PermissionRequest",
            HookEvent::SessionStart => "SessionStart",
            HookEvent::SessionEnd => "SessionEnd",
            HookEvent::UserPromptSubmit => "UserPromptSubmit",
            HookEvent::Stop => "Stop",
            HookEvent::StopFailure => "StopFailure",
        }
    }
}

/// One resolved hook: an event + optional tool-name matcher + the shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookConfig {
    pub event: HookEvent,
    /// Tool-name matcher (the tool events and `PermissionRequest`). `None`/`"*"` = all;
    /// `"foo_*"` = prefix; otherwise exact.
    pub matcher: Option<String>,
    pub command: String,
    /// Literal arguments. Never concatenate these into the shell command.
    pub args: Vec<String>,
    pub timeout_ms: u64,
    /// Set for plugin-contributed hooks; exported as `CLAUDE_PLUGIN_ROOT` /
    /// `ATOMCODE_PLUGIN_ROOT` so a plugin script can locate resources alongside
    /// its manifest. We never substitute it into the command (injection-safe).
    pub plugin_root: Option<PathBuf>,
    /// Content authorized when this runtime loaded the plugin.
    pub plugin_content_hash: Option<String>,
    /// A matching PreToolUse hook must explicitly allow the final tool input.
    pub required_approval: bool,
}

impl HookConfig {
    /// Attach manifest argv without reinterpreting it as command text.
    pub fn with_args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }

    /// Build a config from a Claude-Code plugin's INLINE manifest hook (a `plugin.json`
    /// `hooks` entry). The driver resolves these from installed plugins — which L1 cannot
    /// reach — and feeds them in via [`CCExternalHooks::load_with_extra`]. `event_name` is
    /// CC PascalCase (or the legacy snake_case); `timeout_secs` is CC's SECONDS (converted
    /// to ms, default 10s). Returns `None` for an unsupported event (the caller skips it).
    pub fn from_plugin_spec(
        event_name: &str,
        matcher: Option<String>,
        command: String,
        timeout_secs: Option<u64>,
        plugin_root: PathBuf,
    ) -> Option<HookConfig> {
        Some(HookConfig {
            event: HookEvent::parse(event_name)?,
            matcher,
            command,
            timeout_ms: timeout_secs
                .map(|s| s.saturating_mul(1000))
                .unwrap_or_else(default_timeout_ms),
            plugin_content_hash: Some(
                crate::plugin::hook_trust::plugin_content_hash(&plugin_root)
                    .unwrap_or_else(|_| "unverifiable".into()),
            ),
            args: Vec::new(),
            plugin_root: Some(plugin_root),
            required_approval: false,
        })
    }
}

fn default_timeout_ms() -> u64 {
    10_000
}

// ───────────────────────────── config loading ─────────────────────────────

/// On-disk `hooks.json` shape: `{ "hooks": { "<name>": { event, matcher?,
/// command, timeout_ms?, disabled?, required_approval? } } }`. Mirrors the legacy core format so a
/// user's existing file works unchanged.
#[derive(Debug, Deserialize)]
struct HooksFile {
    #[serde(default)]
    hooks: BTreeMap<String, HookEntry>,
}

#[derive(Debug, Deserialize)]
struct HookEntry {
    event: String,
    #[serde(default)]
    matcher: Option<String>,
    command: String,
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    required_approval: bool,
}

/// What reading one hooks file came to — the answer `atomcode hooks list/paths` shows
/// beside the path, so "the file is there" is never mistaken for "its hooks run".
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HooksFileStatus {
    /// No file: no hooks from it, and nothing wrong.
    Missing,
    /// The file is there but could not be read (permissions, not UTF-8, a directory).
    Unreadable { error: String },
    /// The file does not parse. None of its hooks run.
    Malformed { error: String },
    /// The file parsed. `hooks` will run; `disabled` are switched off with
    /// `"disabled": true`; `unknown_events` names each entry dropped because its
    /// `event` is not one of the eight (a typo, or an event from the retired engine).
    Loaded {
        hooks: usize,
        disabled: usize,
        unknown_events: Vec<String>,
    },
}

/// Read one hooks file: its hooks, and what reading it came to. Says nothing itself —
/// [`load_hooks_file`] logs, [`hooks_file_status`] reports — so a caller that asks for
/// both does not log twice.
///
/// Comments are allowed (`//`, `/* */`), as in `.mcp.json`: one stripper for both
/// hand-edited configs, so a comment that works in one works in the other.
fn read_hooks_file(path: &Path) -> (Vec<HookConfig>, HooksFileStatus) {
    match read_hooks_text(path) {
        Ok(raw) => parse_hooks(&raw),
        Err(status) => (Vec::new(), status),
    }
}

fn read_hooks_text(path: &Path) -> Result<String, HooksFileStatus> {
    std::fs::read_to_string(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => HooksFileStatus::Missing,
        _ => HooksFileStatus::Unreadable {
            error: error.to_string(),
        },
    })
}

fn parse_hooks(raw: &str) -> (Vec<HookConfig>, HooksFileStatus) {
    let parsed: HooksFile = match serde_json::from_str(&crate::jsonc::strip_comments(raw)) {
        Ok(parsed) => parsed,
        Err(error) => {
            let error = error.to_string();
            return (Vec::new(), HooksFileStatus::Malformed { error });
        }
    };
    let mut disabled = 0;
    let mut unknown_events = Vec::new();
    let mut hooks = Vec::new();
    for entry in parsed.hooks.into_values() {
        if entry.disabled {
            disabled += 1;
            continue;
        }
        let Some(event) = HookEvent::parse(&entry.event) else {
            unknown_events.push(entry.event);
            continue;
        };
        hooks.push(HookConfig {
            event,
            matcher: entry.matcher,
            command: entry.command,
            timeout_ms: entry.timeout_ms,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: entry.required_approval && event == HookEvent::PreToolUse,
        });
    }
    let status = HooksFileStatus::Loaded {
        hooks: hooks.len(),
        disabled,
        unknown_events,
    };
    (hooks, status)
}

/// What reading the hooks file at `path` comes to, for diagnostics.
pub fn hooks_file_status(path: &Path) -> HooksFileStatus {
    read_hooks_file(path).1
}

fn load_hooks_file(path: &Path) -> Vec<HookConfig> {
    let (hooks, status) = read_hooks_file(path);
    log_hooks_status(path, &status);
    hooks
}

fn log_hooks_status(path: &Path, status: &HooksFileStatus) {
    // A file that is dropped (or an entry in it) is skipped rather than wedging
    // startup, but SAID: a silently-dropped hooks file (one stray comma) means every
    // hook quietly stops firing with nothing on screen or in the log to explain it —
    // for an audit or a gate that is worse than failing to start. One warn with the
    // path and the reason is the difference between a five-minute fix and a day of
    // bisecting; `atomcode hooks list` shows the same status beside the path.
    match status {
        HooksFileStatus::Missing => {}
        HooksFileStatus::Unreadable { error } => tracing::warn!(
            target: "atomcode::hooks",
            path = %path.display(),
            %error,
            "cannot read hooks file — no hooks from it will run"
        ),
        HooksFileStatus::Malformed { error } => tracing::warn!(
            target: "atomcode::hooks",
            path = %path.display(),
            %error,
            "ignoring malformed hooks file — no hooks from it will run"
        ),
        HooksFileStatus::Loaded { unknown_events, .. } => {
            for event in unknown_events {
                tracing::warn!(
                    target: "atomcode::hooks",
                    path = %path.display(),
                    %event,
                    "skipping hook with unknown event — it will not run"
                );
            }
        }
    }
}

/// The project's hooks, as far as the person authorized them.
pub struct ProjectHooks {
    /// Empty unless this exact file is authorized for this project.
    pub hooks: Vec<HookConfig>,
    /// What the file defines that is not authorized, and so does not run.
    pub withheld: Vec<HookConfig>,
    /// The content the decision was made about. `None` when nothing was read.
    pub hash: Option<String>,
}

/// Read `<root>/.hooks.json` and decide whether it may run. The ONLY reader of
/// that file whose hooks reach a process: a repository must not be able to run
/// a command by being opened. The bytes are read once, so what is hashed is
/// what is parsed.
pub fn load_project_hooks(project_dir: &Path, user_dir: &Path) -> ProjectHooks {
    let path = project_hooks_path(project_dir);
    let raw = match read_hooks_text(&path) {
        Ok(raw) => raw,
        Err(status) => {
            log_hooks_status(&path, &status);
            return ProjectHooks {
                hooks: Vec::new(),
                withheld: Vec::new(),
                hash: None,
            };
        }
    };
    let (hooks, status) = parse_hooks(&raw);
    log_hooks_status(&path, &status);
    let hash = crate::project_trust::digest(raw.as_bytes());
    let trusted = crate::project_trust::is_trusted(user_dir, project_dir, &path, &hash);
    if !trusted && !hooks.is_empty() {
        tracing::warn!(
            target: "atomcode::hooks",
            path = %path.display(),
            count = hooks.len(),
            "project hooks are not authorized — they will not run"
        );
    }
    let (hooks, withheld) = if trusted {
        (hooks, Vec::new())
    } else {
        (Vec::new(), hooks)
    };
    ProjectHooks {
        hooks,
        withheld,
        hash: Some(hash),
    }
}

/// The GLOBAL hooks file `load_hooks_config` reads: `<user tree>/hooks.json`.
/// Exposed so diagnostics (`hooks paths`/`list`) show EXACTLY the file that is loaded.
pub fn global_hooks_path(user_dir: &Path) -> PathBuf {
    user_dir.join("hooks.json")
}

/// The PROJECT hooks file `load_hooks_config` reads (`<root>/.hooks.json`).
pub fn project_hooks_path(project_dir: &Path) -> PathBuf {
    project_dir.join(".hooks.json")
}

/// Load user (`<user tree>/hooks.json`) + AUTHORIZED project (`<root>/.hooks.json`) hooks.
pub fn load_hooks_config(project_dir: &Path, user_dir: &Path) -> Vec<HookConfig> {
    let mut out = Vec::new();
    out.extend(load_hooks_file(&global_hooks_path(user_dir)));
    out.extend(load_project_hooks(project_dir, user_dir).hooks);
    out
}

/// Tool-name matcher. `None`/empty/`"*"` = all. Otherwise a `|`-separated list of
/// alternatives, each a glob where `*` matches any run of chars (incl. empty) and every
/// other char is literal — covering the patterns real hooks use: exact (`Bash`),
/// alternation (`Edit|Write`), and wildcards (`mcp__github__*`, `Notebook*`). Stays
/// zero-dependency and backward compatible with the legacy trailing-`*` form
/// (`edit_*` still matches `edit_file`). Full regex (`.`, `[...]`, `()`) is NOT
/// supported — such a matcher is treated literally and simply won't match.
fn matches_all_tools(matcher: Option<&str>) -> bool {
    let Some(pat) = matcher else {
        return true;
    };
    pat.is_empty()
        || pat.split('|').any(|alt| {
            let alt = alt.trim();
            !alt.is_empty() && alt.bytes().all(|byte| byte == b'*')
        })
}

fn matches_tool(matcher: &Option<String>, tool_name: &str) -> bool {
    matches_all_tools(matcher.as_deref())
        || matcher
            .as_deref()
            .is_some_and(|pat| pat.split('|').any(|alt| glob_match(alt.trim(), tool_name)))
}

/// Glob match where `*` matches any run (including empty) and every other byte is
/// literal. Linear two-pointer scan with a star-backtrack mark — no exponential blowup.
fn glob_match(pat: &str, s: &str) -> bool {
    let (pb, sb) = (pat.as_bytes(), s.as_bytes());
    let (mut p, mut si) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while si < sb.len() {
        if p < pb.len() && pb[p] == b'*' {
            star = Some(p);
            mark = si;
            p += 1;
        } else if p < pb.len() && pb[p] == sb[si] {
            p += 1;
            si += 1;
        } else if let Some(sp) = star {
            p = sp + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while p < pb.len() && pb[p] == b'*' {
        p += 1;
    }
    p == pb.len()
}

// ───────────────────────────── command exec ─────────────────────────────

/// How long a hook that has exited may still be heard. What it printed is there at once;
/// a program it left running holds the pipe open for as long as it lives.
const AFTER_EXIT: Duration = Duration::from_millis(300);

/// The processes of a hook that is given up on. One that ended is disarmed: what it left
/// running, it left on purpose.
struct HookGroup(#[cfg_attr(not(unix), allow(dead_code))] Option<u32>);

impl Drop for HookGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0 {
            // SAFETY: `killpg` takes two integers and touches no memory; the hook leads
            // its own group and has not been waited for.
            unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
        }
    }
}

async fn read_into(pipe: Option<impl tokio::io::AsyncRead + Unpin>, heard: &Mutex<Vec<u8>>) {
    use tokio::io::AsyncReadExt;
    let Some(mut pipe) = pipe else { return };
    let mut chunk = [0u8; 8192];
    while let Ok(read @ 1..) = pipe.read(&mut chunk).await {
        heard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(&chunk[..read]);
    }
}

/// The program a plugin hook's interpreter name stands for on Windows, never one from the
/// current directory. `bash`/`sh` are the shell the bash tool uses: the first `bash.exe`
/// on PATH is usually the WSL launcher, which cannot open a Windows path, and Git for
/// Windows by default puts only `git` on PATH.
#[cfg(windows)]
fn plugin_interpreter(name: &str) -> Result<PathBuf, String> {
    if matches!(name, "bash" | "sh") {
        let bash = crate::tools::bash::detect_windows_bash()
            .ok_or_else(|| t(Msg::CapPluginHookNeedsBashInstallGit))?;
        let sh = bash.with_file_name("sh.exe");
        return Ok(if name == "sh" && sh.is_file() {
            sh
        } else {
            bash
        });
    }
    let program = crate::tools::bash::programs_on_path(name)
        .into_iter()
        .next()
        .ok_or_else(|| t(Msg::CapPluginInterpreterFoundAbsolutePathDirectory))?;
    crate::pathnorm::canonicalize(&program)
        .map_err(|_| t(Msg::CapPluginInterpreterUnavailable).into())
}

/// PATH with `shell`'s own directory first, so a `bash` the hook script starts in turn is
/// the same one and not the WSL launcher.
#[cfg(windows)]
fn path_led_by(shell: &Path) -> Option<std::ffi::OsString> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let own = shell.parent()?.to_path_buf();
    std::env::join_paths(std::iter::once(own).chain(std::env::split_paths(&path))).ok()
}

/// How a checked script is spelled to its interpreter. Canonical Windows paths start with
/// `\\?\`, which Git Bash reports as a missing file; forward slashes also keep a script's
/// own `${0%/*}` working.
fn interpreter_argument(script: &Path) -> std::ffi::OsString {
    #[cfg(windows)]
    {
        crate::pathnorm::to_display(script).into()
    }
    #[cfg(not(windows))]
    {
        script.into()
    }
}

// Recognize only a fixed import wrapper with literal path arguments. Never
// evaluate its JavaScript; the result still passes normal containment checks.
fn import_wrapper_path(command: &str) -> Option<String> {
    let arguments = command.strip_prefix(
        "node -e \"import(require('node:url').pathToFileURL(require('node:path').join(process.env.CLAUDE_PLUGIN_ROOT,"
    )?.strip_suffix(")).href)\"")?;
    let parts: Option<Vec<_>> = arguments
        .split(',')
        .map(|part| {
            let literal = part.trim().strip_prefix('\'')?.strip_suffix('\'')?;
            // No JS escapes, interpolation, or quote injection into the normalized
            // command. More complex expressions need a regular script entry point.
            (!literal.is_empty() && !literal.contains(['\'', '"', '\\'])).then_some(literal)
        })
        .collect();
    Some(parts?.join("/"))
}

/// Plugin hooks are executable entry points, not arbitrary shell programs.
/// Keep argument boundaries and execute the exact canonical path we checked.
fn plugin_hook_command(hook: &HookConfig) -> Result<tokio::process::Command, String> {
    let Some(root) = &hook.plugin_root else {
        return Ok(if hook.args.is_empty() {
            // `sh -c` / `cmd /C`, so pipes, `&&` and globs work, matching CC.
            crate::process_utils::shell_command(&hook.command)
        } else {
            let mut command = tokio::process::Command::new(&hook.command);
            command.args(&hook.args);
            command
        });
    };
    // CC plugins sometimes wrap a script entry point in this Node expression
    // solely to normalize Windows separators. Recognize the exact wrapper,
    // never evaluate JavaScript, and send the extracted path through the same
    // canonicalization and containment checks as an ordinary script command.
    let original = hook.command.trim();
    let normalized = original
        .strip_prefix("node -e \"require(require('path').join(process.env.CLAUDE_PLUGIN_ROOT.split(String.fromCharCode(92)).join('/'), '")
        .and_then(|rest| rest.strip_suffix("'))\""))
        .map(str::to_owned)
        .or_else(|| import_wrapper_path(original))
        .map(|path| format!("node \"${{CLAUDE_PLUGIN_ROOT}}/{path}\""));
    if let Some(expected) = &hook.plugin_content_hash {
        let current = crate::plugin::hook_trust::plugin_content_hash(root).map_err(|error| {
            t(Msg::CapPluginContentCannotVerified {
                error: &format!("{:#}", error),
            })
            .into_owned()
        })?;
        if &current != expected {
            return Err(t(Msg::CapPluginContentChangedSinceAuthorizationReload).into());
        }
    }
    let text = normalized.as_deref().unwrap_or(original);
    let stripped = text
        .replace("${CLAUDE_PLUGIN_ROOT}", "")
        .replace("$CLAUDE_PLUGIN_ROOT", "")
        .replace("${ATOMCODE_PLUGIN_ROOT}", "")
        .replace("$ATOMCODE_PLUGIN_ROOT", "")
        .replace("%CLAUDE_PLUGIN_ROOT%", "")
        .replace("%ATOMCODE_PLUGIN_ROOT%", "");
    if stripped.chars().any(|ch| {
        ch.is_control()
            || matches!(
                ch,
                ';' | '|' | '&' | '`' | '$' | '(' | ')' | '>' | '<' | '\n' | '\r' | '%' | '^'
            )
    }) {
        return Err(t(Msg::CapPluginHooksRequireScriptEntryPoint).into());
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut present = false;
    for ch in text.chars() {
        if matches!(ch, '\'' | '"') {
            if quote == Some(ch) {
                quote = None;
            } else if quote.is_none() {
                quote = Some(ch);
            } else {
                word.push(ch);
            }
            present = true;
        } else if ch.is_whitespace() && quote.is_none() {
            if present {
                words.push(std::mem::take(&mut word));
                present = false;
            }
        } else {
            word.push(ch);
            present = true;
        }
    }
    if quote.is_some() {
        return Err(t(Msg::CapUnclosedQuotePluginHook).into());
    }
    if present {
        words.push(word);
    }
    if words.is_empty() {
        return Err(t(Msg::CapEmptyPluginHookCommand).into());
    }
    if hook.args.iter().any(|arg| arg.contains('\0')) {
        return Err(t(Msg::CapPluginHookArgumentsCannotContainNul).into());
    }
    words.extend(hook.args.iter().cloned());
    let mut interpreter = match words[0].as_str() {
        "python" | "python3" | "node" | "sh" | "bash" => Some(words.remove(0)),
        _ => None,
    };
    if words.is_empty() {
        return Err(t(Msg::CapPluginHookInterpreterRequiresScript).into());
    }
    let mut script = words.remove(0);
    for prefix in [
        "${CLAUDE_PLUGIN_ROOT}/",
        "$CLAUDE_PLUGIN_ROOT/",
        "${ATOMCODE_PLUGIN_ROOT}/",
        "$ATOMCODE_PLUGIN_ROOT/",
        "%CLAUDE_PLUGIN_ROOT%/",
        "%ATOMCODE_PLUGIN_ROOT%/",
        "${CLAUDE_PLUGIN_ROOT}\\",
        "$CLAUDE_PLUGIN_ROOT\\",
        "${ATOMCODE_PLUGIN_ROOT}\\",
        "$ATOMCODE_PLUGIN_ROOT\\",
        "%CLAUDE_PLUGIN_ROOT%\\",
        "%ATOMCODE_PLUGIN_ROOT%\\",
    ] {
        if let Some(relative) = script.strip_prefix(prefix) {
            script = relative.to_string();
            break;
        }
    }
    // Normalize separators even when checking Windows manifests on Unix.
    let relative = script.replace('\\', "/");
    if relative.is_empty()
        || relative.starts_with('-')
        || relative.contains(':')
        || Path::new(&relative).is_absolute()
        || Path::new(&relative).components().any(|part| {
            !matches!(
                part,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        return Err(t(Msg::CapPluginHookScriptRelativePluginDirectory).into());
    }
    let root = std::fs::canonicalize(root).map_err(|_| t(Msg::CapPluginDirectoryUnavailable))?;
    let script = std::fs::canonicalize(root.join(relative))
        .map_err(|_| t(Msg::CapPluginHookScriptUnavailable))?;
    if !script.starts_with(&root) || !script.is_file() {
        return Err(t(Msg::CapPluginHookScriptEscapesPluginDirectory).into());
    }
    if script
        .strip_prefix(&root)
        .expect("contained script")
        .components()
        .any(|part| part.as_os_str() == ".git")
    {
        return Err(t(Msg::CapPluginHookEntryPointsResideGit).into());
    }
    // A batch/bash polyglot is a checked bash script, not a cmd /C command. Its first
    // line hides the bash half from cmd: a heredoc over the batch half, or `:;` lines,
    // which cmd reads as labels.
    if interpreter.is_none()
        && script
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd"))
    {
        use std::io::Read;
        let markers: [&[u8]; 2] = [b": << 'CMDBLOCK'", b":;"];
        let mut head = Vec::new();
        if std::fs::File::open(&script)
            .and_then(|file| file.take(64).read_to_end(&mut head))
            .is_ok()
            && markers.iter().any(|marker| head.starts_with(marker))
        {
            interpreter = Some("bash".into());
        }
    }
    let mut command = if let Some(interpreter) = interpreter {
        #[cfg(windows)]
        let shell = matches!(interpreter.as_str(), "bash" | "sh");
        #[cfg(windows)]
        let interpreter = plugin_interpreter(&interpreter)?;
        let mut command = tokio::process::Command::new(&interpreter);
        #[cfg(windows)]
        if let Some(path) = shell.then(|| path_led_by(&interpreter)).flatten() {
            command.env("PATH", path);
        }
        command.arg(interpreter_argument(&script));
        command
    } else {
        // Batch files are shell programs and cannot use direct argv semantics.
        if script
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        {
            return Err(t(Msg::CapPluginBatchHooksRequireSupportedScript).into());
        }
        tokio::process::Command::new(&script)
    };
    command.args(words);
    // Python imports must not mutate the authorized bundle by creating pyc
    // files during the first invocation.
    command.env("PYTHONDONTWRITEBYTECODE", "1");
    Ok(command)
}

pub(crate) fn validate_plugin_hook(
    hook: &crate::plugin::loader::PluginCcHook,
) -> Result<(), String> {
    let Some(event) = HookEvent::parse(&hook.event) else {
        return Ok(());
    };
    // The caller already hashes the bundle once. Preflight checks the entry
    // point without repeatedly reading every bundle file for each hook.
    let config = HookConfig {
        event,
        matcher: hook.matcher.clone(),
        command: hook.command.clone(),
        timeout_ms: default_timeout_ms(),
        args: hook.args.clone(),
        plugin_root: Some(hook.plugin_root.clone()),
        plugin_content_hash: None,
        required_approval: false,
    };
    plugin_hook_command(&config).map(|_| ())
}

/// Run one hook: pipe `stdin_json` to it (CC's `json.load(sys.stdin)` contract),
/// honor the timeout, and return `(exit_code, stdout, stderr)`. `exit_code` is the
/// process exit status — `None` when the child was killed by a signal. stderr is
/// captured (not discarded) so callers can (a) surface a real block reason and
/// (b) tell a DELIBERATE exit-2 block from a hook that merely failed to launch (see
/// [`deliberate_block_reason`]). The OUTER `None` (timeout / spawn-failure) → the
/// caller treats it as a silent continue.
///
/// The hook runs **in the project** (`project_dir`) and is told where it is, as
/// `ATOMCODE_PROJECT_DIR` and Claude Code's `CLAUDE_PROJECT_DIR`. That is what
/// lets one hooks file serve every place the project is mounted — the command
/// names its script `./hooks/x.sh` or `"$ATOMCODE_PROJECT_DIR"/hooks/x.sh`.
/// Variables are the shell's to expand, never substituted into the command
/// here: a value spliced into a shell line would be parsed as shell.
async fn run_command_hook(
    hook: &HookConfig,
    project_dir: &str,
    stdin_json: &str,
) -> Option<(Option<i32>, String, String)> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    // Bundle verification can read many files; keep it off the async runtime.
    // Dropping the waiter cannot launch a child: spawning happens below, only
    // after verification has returned successfully.
    let prepared = if hook.plugin_root.is_some() {
        let owned = hook.clone();
        match tokio::time::timeout(
            Duration::from_millis(hook.timeout_ms),
            tokio::task::spawn_blocking(move || plugin_hook_command(&owned)),
        )
        .await
        {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => Err(t(Msg::CapPluginVerificationFailed {
                error: &error.to_string(),
            })
            .into_owned()),
            Err(_) => Err(t(Msg::CapPluginVerificationTimedOutHookExecuted).into()),
        }
    } else {
        plugin_hook_command(hook)
    };
    let mut cmd = match prepared {
        Ok(command) => command,
        Err(reason) => {
            let reason = t(Msg::CapPluginHookRejected {
                reason: &reason.escape_debug().to_string(),
            })
            .into_owned();
            tracing::warn!("{reason}");
            // A deliberate rejection, not a missing/failed hook: gate callers
            // must see the block instead of silently proceeding.
            return Some((
                Some(2),
                serde_json::json!({"decision": "block", "reason": reason}).to_string(),
                reason,
            ));
        }
    };
    if !project_dir.is_empty() {
        cmd.env("ATOMCODE_PROJECT_DIR", project_dir);
        cmd.env("CLAUDE_PROJECT_DIR", project_dir);
        // Only a directory that is there: a working directory the child cannot
        // enter fails the spawn, and a failed spawn is a silent continue — the
        // hook would quietly never run.
        if Path::new(project_dir).is_dir() {
            cmd.current_dir(project_dir);
        }
    }
    #[cfg(unix)]
    crate::process_utils::apply_utf8_locale_env(&mut cmd);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Drop the future on timeout → kill the subprocess instead of leaking it.
        .kill_on_drop(true);
    // Suppress the Windows console-window flash when the parent has no console
    // (daemon/clawbot); no-op off Windows.
    crate::process_utils::suppress_console_window(&mut cmd);
    #[cfg(unix)]
    cmd.process_group(0);
    if let Some(root) = &hook.plugin_root {
        cmd.env("CLAUDE_PLUGIN_ROOT", root);
        cmd.env("ATOMCODE_PLUGIN_ROOT", root);
    }

    let fut = async {
        let mut child = cmd.spawn().ok()?;
        let mut group = HookGroup(child.id());
        let stdin = child.stdin.take();
        let write = async {
            let Some(mut stdin) = stdin else { return };
            // BEST-EFFORT delivery: a hook that ignores its stdin (echo, a simple exit,
            // an observation-only PostToolUse hook) may ALREADY have exited, so this
            // write races the child and can fail with EPIPE. That is expected — it must
            // NOT discard the hook's real exit code / stdout, so swallow the result.
            let _ = stdin.write_all(stdin_json.as_bytes()).await;
            // Explicit shutdown so a `read`/`json.load(sys.stdin)` returns now
            // rather than blocking until our timeout fires.
            let _ = stdin.shutdown().await;
        };
        let (out, err) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let status = {
            let mut talk = std::pin::pin!(async {
                tokio::join!(write, read_into(stdout, &out), read_into(stderr, &err))
            });
            tokio::select! {
                _ = &mut talk => child.wait().await,
                status = child.wait() => {
                    let _ = tokio::time::timeout(AFTER_EXIT, &mut talk).await;
                    status
                }
            }
        };
        group.0 = None;
        let heard = |bytes: Mutex<Vec<u8>>| {
            let bytes = bytes.into_inner().unwrap_or_else(|e| e.into_inner());
            crate::tools::bash::decode_output(&bytes)
        };
        Some((status.ok()?.code(), heard(out), heard(err)))
    };

    (tokio::time::timeout(Duration::from_millis(hook.timeout_ms), fut).await)
        .ok()
        .flatten()
}

/// Output of a diagnostic single-hook run (`atomcode hooks test`).
#[derive(Debug, Clone)]
pub struct HookRunOutput {
    /// Process exit status; `None` if the hook was killed by a signal.
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Run ONE hook for diagnostics, piping `payload` to its stdin (the CC
/// `json.load(sys.stdin)` contract) and honoring the hook's timeout. Reuses the
/// SAME executor the live middleware uses, so `atomcode hooks test` observes exactly
/// what a real turn would run — in `project_dir`, with the same variables. Returns
/// `None` if the hook timed out or failed to spawn.
pub async fn run_hook_for_test(
    hook: &HookConfig,
    project_dir: &Path,
    payload: &Value,
) -> Option<HookRunOutput> {
    run_command_hook(hook, &project_dir.to_string_lossy(), &payload.to_string())
        .await
        .map(|(exit_code, stdout, stderr)| HookRunOutput {
            exit_code,
            stdout,
            stderr,
        })
}

/// CC's exit-code contract: exit **2** (and only 2) requests a BLOCK — stop the tool
/// or prompt. Every other code, INCLUDING other non-zero codes (a hook crash, a
/// generic error), is a NON-blocking signal: the tool/prompt proceeds. Matching this
/// exactly is what keeps the module's promise that a merely-broken hook (one that runs
/// but exits non-zero) never wedges the turn — only an explicit `2` or a parsed
/// `deny`/`block` decision stops anything.
fn exit_requests_block(code: Option<i32>) -> bool {
    code == Some(2)
}

/// Did the hook COMMAND fail to launch / run, rather than the hook program
/// deliberately deciding to block? CC maps a bare exit `2` to "block", but a
/// misconfigured command often *also* exits 2 incidentally — most notably
/// `python3 "$CLAUDE_PLUGIN_ROOT/script.py"` ("can't open file ... [Errno 2]" →
/// exit 2) when a plugin hook's path doesn't resolve. Treating that as a deliberate
/// block wedges EVERY prompt / tool for everyone who installed that plugin. So when
/// stderr carries an interpreter/shell launch-failure signature we classify it as a
/// broken hook (non-blocking), honoring the module's promise that a merely-broken
/// hook never wedges the turn. Signatures are specific diagnostics that a real,
/// human-written block reason is very unlikely to contain verbatim.
fn is_hook_launch_failure(stderr: &str) -> bool {
    const SIGNATURES: &[&str] = &[
        "can't open file",     // python3 missing/unreadable script → exit 2
        "command not found",   // sh: <cmd>: command not found
        "cannot execute",      // sh: cannot execute binary file
        "ModuleNotFoundError", // python missing dependency
        "No module named",     // python -m / import failure
        "ImportError",         // python broken import
    ];
    SIGNATURES.iter().any(|sig| stderr.contains(sig))
}

/// Resolve the human-facing reason for a BARE exit-2 (a hook that exited 2 with no
/// parsed JSON decision) and decide whether it is a DELIBERATE block. Returns
/// `Some(reason)` only when the hook genuinely meant to block; `None` when it should
/// be treated as a non-blocking broken / no-op hook. A deliberate CC block hook
/// communicates a reason (on stdout, or — per CC's UserPromptSubmit convention — on
/// stderr). A hook that exits 2 with NO output at all, or whose stderr is just an
/// interpreter/shell launch failure (see [`is_hook_launch_failure`]), is broken, not
/// deliberate — so the prompt / tool proceeds instead of being wedged.
fn deliberate_block_reason(stdout: &str, stderr: &str) -> Option<String> {
    let out = stdout.trim();
    let err = stderr.trim();
    let reason = if !out.is_empty() { out } else { err };
    if reason.is_empty() || is_hook_launch_failure(reason) {
        return None;
    }
    Some(reason.to_string())
}

/// The block an exit 2 means when stdout carried JSON that decides nothing. The reason
/// is stderr's, or what the JSON itself says to a person.
fn exit_block_beside_json(
    exit_code: Option<i32>,
    decided: &Decision,
    stdout: &str,
    stderr: &str,
) -> Option<String> {
    if !exit_requests_block(exit_code) {
        return None;
    }
    if !stderr.trim().is_empty() {
        return deliberate_block_reason("", stderr);
    }
    let said = decided.reason.clone().or_else(|| system_message(stdout))?;
    deliberate_block_reason("", &said)
}

/// The JSON decision a hook printed: the whole of stdout when it is one JSON object
/// (hooks such as superpowers' SessionStart pretty-print it across several lines),
/// otherwise the last non-empty line (CC emits its decision as the final line; earlier
/// lines may be diagnostics).
fn stdout_json(stdout: &str) -> Option<Value> {
    if let Ok(value @ Value::Object(_)) = serde_json::from_str::<Value>(stdout.trim()) {
        return Some(value);
    }
    let line = stdout.lines().rev().find(|l| !l.trim().is_empty())?;
    serde_json::from_str(line.trim()).ok()
}

/// What a hook left on stdout — the three cases a decision site must tell apart.
///
/// The third is the one nobody can see: a hook that was meant to answer (`deny`, `ask`,
/// `block`) printed text instead of a decision, so the call proceeded exactly as if no
/// hook had run. On Windows that is the ordinary outcome of a POSIX-style
/// `echo '{"…"}'`, whose quotes `cmd /C` leaves in place — the hook looks installed and
/// silently does nothing.
#[derive(Debug, PartialEq, Eq)]
enum StdoutShape {
    /// Nothing on stdout: the exit-code contract alone decides.
    Silent,
    /// JSON (see [`stdout_json`]) — a decision, usable or not.
    Json,
    /// Text that is not JSON: only actionable as "the hook did not speak".
    NotJson,
}

fn stdout_shape(stdout: &str) -> StdoutShape {
    if stdout_json(stdout).is_some() {
        return StdoutShape::Json;
    }
    if stdout.trim().is_empty() {
        StdoutShape::Silent
    } else {
        StdoutShape::NotJson
    }
}

/// The decision this hook's stdout carries, naming the silent case in the log.
///
/// Sites where plain stdout is a *feature* — SessionStart context, UserPromptSubmit
/// injection — keep calling [`stdout_json`] directly: there the same bytes reach the
/// model, so nothing is lost and a warning would be noise. Here they reach nobody, and
/// a hook that expected to decide quietly did not.
fn decision_from_stdout(stdout: &str, event: HookEvent) -> Option<Decision> {
    if let Some(value) = stdout_json(stdout) {
        return serde_json::from_value::<Decision>(value).ok();
    }
    if stdout_shape(stdout) == StdoutShape::NotJson {
        tracing::warn!(
            event = ?event,
            "hook stdout is not a JSON decision; the hook was ignored"
        );
    }
    None
}

// ───────────────────────────── decision parsing ─────────────────────────────

/// A permissive view over a hook's JSON decision, spanning the CC shape
/// (`hookSpecificOutput` / top-level `decision`) and the legacy atomcode shape
/// (`action`). Only the fields we act on are captured; unknown keys are ignored.
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Decision {
    /// atomcode-native: `allow` | `block` | `modify`.
    action: Option<String>,
    /// CC top-level (PostToolUse / UserPromptSubmit): `block`.
    decision: Option<String>,
    reason: Option<String>,
    /// atomcode `modify` payload.
    args: Option<Value>,
    #[serde(rename = "hookSpecificOutput")]
    hook_specific: Option<HookSpecific>,
}

/// The most a hook's `systemMessage` may put on the person's screen.
const MAX_SYSTEM_MESSAGE_CHARS: usize = 1_000;
/// Messages kept while nobody takes them (a host with no screen).
const MAX_PENDING_NOTICES: usize = 32;

/// CC's `systemMessage`: text for the person, read apart from [`Decision`] so a
/// malformed one can never cost the decision printed beside it.
///
/// `suppressOutput` needs no reading. It hides a hook's stdout, and no front end
/// shows that; in particular it does NOT silence the decision — a `deny` printed
/// with it still denies.
///
/// Another program's words on the person's terminal: control and bidi-override
/// characters are dropped, and later lines are indented so none of them can pass
/// for a line of its own.
fn system_message(stdout: &str) -> Option<String> {
    let value = stdout_json(stdout)?;
    let text: String = value
        .get("systemMessage")?
        .as_str()?
        .chars()
        .map(|ch| if ch == '\t' { ' ' } else { ch })
        .filter(|ch| *ch == '\n' || !ch.is_control())
        .filter(|ch| !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut shown: String = text.chars().take(MAX_SYSTEM_MESSAGE_CHARS).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    Some(shown.replace('\n', "\n  "))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct HookSpecific {
    /// CC PreToolUse: `allow` | `deny` | `ask`.
    #[serde(rename = "permissionDecision")]
    permission_decision: Option<String>,
    #[serde(rename = "permissionDecisionReason")]
    permission_decision_reason: Option<String>,
    /// CC PreToolUse: replaces the tool input.
    #[serde(rename = "updatedInput")]
    updated_input: Option<Value>,
    /// CC PostToolUse: replaces the tool result shown to the model.
    #[serde(rename = "updatedToolOutput")]
    updated_tool_output: Option<String>,
    /// CC context injection (SessionStart / UserPromptSubmit / PreToolUse).
    #[serde(rename = "additionalContext")]
    additional_context: Option<String>,
}

impl Decision {
    fn additional_context(&self) -> Option<&str> {
        self.hook_specific.as_ref()?.additional_context.as_deref()
    }
}

// ───────────────────────────── the producer ─────────────────────────────

/// CC external-hook runner. Holds the resolved config + the cwd / session id used to
/// build CC payloads. Clone-cheap is not needed (registered once behind `Arc`).
pub struct CCExternalHooks {
    hooks: Vec<HookConfig>,
    cwd: String,
    /// CC `session_id` stamped into every payload. Empty when the agent has no
    /// persistent session (the driver supplies it via [`with_session_id`]).
    session_id: String,
    /// CC `transcript_path` — the session's append-only JSONL transcript file,
    /// when the driver persists one. `None` for one-shot runs (the Stop /
    /// StopFailure payload then carries `null`).
    transcript_path: Option<String>,
    /// Whether any PostToolUse / PostToolUseFailure hook is configured — gates the
    /// call→tool bookkeeping below so the (common) no-PostToolUse path allocates
    /// nothing.
    has_post_tool_hooks: bool,
    /// `systemMessage`s waiting to be shown. See [`Self::take_notices`].
    notices: Mutex<Vec<String>>,
    /// Project hooks found and not loaded. See [`Self::withheld_project_hooks`].
    withheld_project_hooks: usize,
    /// `tool_call_id → tool_name`, populated by `before` so PostToolUse /
    /// PostToolUseFailure `after` (which the kernel does not hand a tool name) can
    /// honor tool-name matchers. An entry is recorded only for a call that will RUN
    /// (gate ≠ Deny) and removed by `after`, so the map never outlives a turn's
    /// in-flight calls.
    call_tools: Mutex<HashMap<String, String>>,
}

impl CCExternalHooks {
    /// Build from an explicit hook list (used by tests + a future plugin source).
    pub fn new(hooks: Vec<HookConfig>, cwd: impl Into<String>) -> Self {
        let has_post_tool_hooks = hooks.iter().any(|h| {
            matches!(
                h.event,
                HookEvent::PostToolUse | HookEvent::PostToolUseFailure
            )
        });
        Self {
            hooks,
            cwd: cwd.into(),
            session_id: String::new(),
            transcript_path: None,
            has_post_tool_hooks,
            notices: Mutex::new(Vec::new()),
            withheld_project_hooks: 0,
            call_tools: Mutex::new(HashMap::new()),
        }
    }

    /// Load user (`user_dir`'s) + project `hooks.json` for `project_dir`.
    pub fn load(project_dir: &Path, user_dir: &Path) -> Self {
        Self::load_with_extra(project_dir, user_dir, Vec::new())
    }

    /// Like [`load`](Self::load), but APPEND `extra` hooks the driver resolved out of band
    /// — e.g. plugin-contributed inline hooks ([`HookConfig::from_plugin_spec`]), which
    /// live behind the plugin loader that L1 cannot depend on. File hooks come first, then
    /// the extras (order only affects context-injection order; the gate fold is
    /// order-independent). An empty `extra` makes this identical to `load`.
    pub fn load_with_extra(project_dir: &Path, user_dir: &Path, extra: Vec<HookConfig>) -> Self {
        let mut hooks = load_hooks_file(&global_hooks_path(user_dir));
        let project = load_project_hooks(project_dir, user_dir);
        hooks.extend(project.hooks);
        hooks.extend(extra);
        let mut loaded = Self::new(hooks, project_dir.to_string_lossy().into_owned());
        loaded.withheld_project_hooks = project.withheld.len();
        loaded
    }

    /// Validate and mount the same user-hook snapshot. Project and plugin
    /// hooks are loaded only after a user hook satisfies the requirement.
    pub fn load_with_required_approval(
        project_dir: &Path,
        user_dir: &Path,
        extra: Vec<HookConfig>,
    ) -> std::io::Result<Self> {
        let path = global_hooks_path(user_dir);
        let (mut hooks, status) = read_hooks_file(&path);
        if !hooks.iter().any(|hook| {
            hook.event == HookEvent::PreToolUse
                && hook.required_approval
                && matches_all_tools(hook.matcher.as_deref())
        }) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                t(Msg::CapRequireApprovalHookRequiresEnabledCatch {
                    path: &path.display().to_string(),
                    status: &format!("{:?}", status),
                })
                .into_owned(),
            ));
        }
        let project = load_project_hooks(project_dir, user_dir);
        hooks.extend(project.hooks);
        hooks.extend(extra);
        let mut loaded = Self::new(hooks, project_dir.to_string_lossy().into_owned());
        loaded.withheld_project_hooks = project.withheld.len();
        Ok(loaded)
    }

    /// How many project hooks were found and not loaded, for the person to be
    /// told: a guard that silently stopped guarding looks like one that passed.
    pub fn withheld_project_hooks(&self) -> usize {
        self.withheld_project_hooks
    }

    /// Stamp the CC `session_id` sent in every payload (the agent's persistent session
    /// id). Builder-style so callers can chain off [`load`]; leave unset for one-shot
    /// runs (the payload then carries an empty `session_id`, as before).
    pub fn with_session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = id.into();
        self
    }

    /// Stamp the CC `transcript_path` (the session's append-only JSONL transcript,
    /// resolved by the driver). Builder-style; leave unset for one-shot runs — the
    /// Stop / StopFailure payload then carries `null`.
    pub fn with_transcript_path(mut self, path: impl Into<String>) -> Self {
        self.transcript_path = Some(path.into());
        self
    }

    /// True when no hooks are configured — callers skip registration so the
    /// common no-hooks path adds zero overhead.
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    fn matching(&self, event: HookEvent, tool: Option<&str>) -> Vec<&HookConfig> {
        self.hooks
            .iter()
            .filter(|h| {
                h.event == event && tool.map(|t| matches_tool(&h.matcher, t)).unwrap_or(true)
            })
            .collect()
    }
}

/// CC `StopFailure` fires when a turn ends BECAUSE of an API/provider failure;
/// every other terminal (normal stop, safety fuses, user cancel, rate-limit
/// pause) is a plain `Stop`. ProviderError + Timeout are the "API 出错" terminals
/// the issue asks to surface. Tool errors mid-turn NEVER map here — the kernel
/// routes those to `on_error` and the turn continues (it ends with a real
/// terminal reason instead), so a failed tool call must not light the failure
/// lamp for a turn that then completes normally.
fn stop_is_failure(reason: &StopReason) -> bool {
    matches!(
        reason,
        StopReason::ProviderError | StopReason::InternalError | StopReason::Timeout
    )
}

/// PostToolUse matcher resolution: when we know the tool name (the usual case — `before`
/// recorded it) honor it like any other matcher; when we DON'T (the call was denied or
/// never reached our `before`), only an all-tools matcher (`None`/`"*"`) may fire.
fn post_tool_matches(matcher: &Option<String>, tool_name: Option<&str>) -> bool {
    match tool_name {
        Some(name) => matches_tool(matcher, name),
        None => matches!(matcher.as_deref(), None | Some("*")),
    }
}

#[async_trait]
impl LifecycleHooks for CCExternalHooks {
    async fn session_start(&self, convo: &mut Conversation, _resumed: bool) {
        let payload = serde_json::json!({
            "session_id": self.session_id,
            "hook_event_name": HookEvent::SessionStart.cc_name(),
            "cwd": self.cwd,
        })
        .to_string();
        // Run matching hooks CONCURRENTLY (the payload is built once; SessionStart can't
        // block and only appends context), then push their output in config order so the
        // injected context stays deterministic. A single slow hook no longer serializes
        // the rest.
        let matched = self.matching(HookEvent::SessionStart, None);
        let outs =
            futures::future::join_all(matched.iter().map(|h| self.run_hook(h, &payload))).await;
        for (_code, stdout, _stderr) in outs.into_iter().flatten() {
            // SessionStart: plain stdout is injected as context; a JSON object is
            // the protocol, so only its additionalContext is — `{"suppressOutput":
            // true}` is not something to tell the model. CC cannot block here.
            // Text that only ends in an object (a log, a JSONL file) is still text.
            let whole = serde_json::from_str::<Value>(stdout.trim()).is_ok_and(|v| v.is_object());
            let ctx = stdout_json(&stdout)
                .and_then(|value| serde_json::from_value::<Decision>(value).ok())
                .and_then(|d| d.additional_context().map(|c| c.trim().to_string()))
                .unwrap_or_else(|| match whole {
                    true => String::new(),
                    false => stdout.trim().to_string(),
                });
            if !ctx.is_empty() {
                // Hook stdout is runtime-owned ambient context, not text authored by the
                // human.  Keep it as a user-role message for provider/cache compatibility,
                // but preserve its provenance so presentation layers never replay it as a
                // visible user bubble when a live snapshot is synchronized at turn end.
                convo.push(crate::reminder::synthetic_system_reminder(&ctx));
            }
        }
    }

    async fn user_prompt_submit(&self, text: &mut String) -> Result<(), String> {
        let payload = serde_json::json!({
            "session_id": self.session_id,
            "hook_event_name": HookEvent::UserPromptSubmit.cc_name(),
            "prompt": &*text,
            "cwd": self.cwd,
        })
        .to_string();
        // Run matching hooks CONCURRENTLY — the payload is built once (every hook sees the
        // same original prompt), so there is no feed-forward between them. Fold the results
        // in config order: the first block (a `block` decision or a bare exit 2) wins; the
        // rest contribute injected context. (CC likewise runs UserPromptSubmit hooks in
        // parallel and aggregates.)
        let matched = self.matching(HookEvent::UserPromptSubmit, None);
        let outs =
            futures::future::join_all(matched.iter().map(|h| self.run_hook(h, &payload))).await;
        let mut injected: Vec<String> = Vec::new();
        for out in outs {
            let Some((exit_code, stdout, stderr)) = out else {
                continue; // timeout / spawn failure → silent continue.
            };
            let decided =
                stdout_json(&stdout).and_then(|v| serde_json::from_value::<Decision>(v).ok());
            if let Some(d) = &decided {
                let blocks =
                    d.decision.as_deref() == Some("block") || d.action.as_deref() == Some("block");
                if blocks {
                    return Err(d
                        .reason
                        .clone()
                        .unwrap_or_else(|| "prompt blocked by hook".to_string()));
                }
                if let Some(reason) = exit_block_beside_json(exit_code, d, &stdout, &stderr) {
                    return Err(reason);
                }
                if let Some(c) = d.additional_context() {
                    if !c.is_empty() {
                        injected.push(c.to_string());
                    }
                    continue;
                }
            }
            // No parsed decision: CC's exit-code contract takes over. Exit 2 blocks the
            // prompt — but ONLY when the hook communicated a deliberate reason. A hook
            // that exits 2 with no output, or whose stderr is just an interpreter/shell
            // launch failure (e.g. a plugin's `python3 "$CLAUDE_PLUGIN_ROOT/x.py"` whose
            // path doesn't resolve → python "can't open file" → exit 2), is BROKEN, not a
            // deliberate block; it must not wedge every prompt. Any other exit code is
            // non-blocking, so its stdout is treated as injected context.
            if decided.is_none() {
                if exit_requests_block(exit_code) {
                    if let Some(reason) = deliberate_block_reason(&stdout, &stderr) {
                        return Err(reason);
                    }
                    // Broken / no-op exit-2 hook → fall through as non-blocking.
                }
                let trimmed = stdout.trim();
                if !trimmed.is_empty() {
                    injected.push(trimmed.to_string());
                }
            }
        }
        if !injected.is_empty() {
            text.push_str("\n\n");
            text.push_str(&injected.join("\n\n"));
        }
        Ok(())
    }

    async fn session_end(&self, _convo: &Conversation) {
        let payload = serde_json::json!({
            "session_id": self.session_id,
            "hook_event_name": HookEvent::SessionEnd.cc_name(),
            "cwd": self.cwd,
        })
        .to_string();
        // Observation only — fire all matching hooks concurrently and ignore output.
        let matched = self.matching(HookEvent::SessionEnd, None);
        futures::future::join_all(matched.iter().map(|h| self.run_hook(h, &payload))).await;
    }

    /// CC's turn-terminal pair: EVERY turn end fires EXACTLY ONE of `Stop` /
    /// `StopFailure`. The kernel funnels every terminal (normal stop, safety
    /// fuses, provider error, stream timeout, cancel) through this single hook,
    /// so a plugin sees the turn's true outcome — never a stale or missing event.
    /// `StopFailure` (the "API 出错" signal) is reserved for a turn that ended
    /// BECAUSE of a provider/stream failure; everything else is a plain `Stop`.
    /// The payload also carries the kernel `stop_reason` so a plugin can refine
    /// (e.g. tell a user cancel from a fuse trip) without parsing anything else.
    async fn turn_complete(&self, _convo: &Conversation, reason: &StopReason, _ctx: &TurnCtx) {
        let event = if stop_is_failure(reason) {
            HookEvent::StopFailure
        } else {
            HookEvent::Stop
        };
        let matched = self.matching(event, None);
        // CC parity: `stop_hook_active` tells a terminal hook whether ANOTHER
        // Stop/StopFailure hook is configured and will fire alongside it — the
        // recursion-suppression flag CC hooks use (a Stop hook that triggers a
        // new prompt checks it to avoid re-entering itself).
        let stop_hook_active = matched.len() > 1;
        let payload = serde_json::json!({
            "session_id": self.session_id,
            "transcript_path": self.transcript_path,
            "hook_event_name": event.cc_name(),
            "stop_hook_active": stop_hook_active,
            "stop_reason": format!("{reason:?}"),
            "cwd": self.cwd,
        })
        .to_string();
        // Observation only — fire all matching hooks concurrently and ignore output.
        futures::future::join_all(matched.iter().map(|h| self.run_hook(h, &payload))).await;
    }
}

impl CCExternalHooks {
    /// Round-trip the driver for a hook-forced `ask` and map the decision, reusing the
    /// generic approval wire contract (`ApprovalMiddleware`'s `kind` + shapes) so the
    /// driver renders its normal approval prompt. A `Null` response (driver gone / timed
    /// out / cancelled) fails CLOSED as `Deny`, distinguishable in the reason from a real
    /// user denial (matching `ApprovalMiddleware`). Approval returns `Allow` so it
    /// short-circuits the downstream auto-approve gates — the point of an explicit "ask".
    /// A hook-forced ask is NOT remembered (no grant store here): "always" behaves like
    /// "allow once", so the ask keeps prompting — the intended semantics of a forced ask.
    async fn resolve_ask(&self, call: &ToolCall, rt: &RequestCtx) -> BeforeOutcome {
        match request_approval_decision(rt, APPROVAL_KIND, call, &call.name).await {
            Err(degraded) => degraded, // Null → fail closed (shared channel-failure deny).
            Ok(
                PermissionDecision::AllowOnce
                | PermissionDecision::AllowAlways
                | PermissionDecision::AllowAlwaysAll,
            ) => BeforeOutcome::Allow {
                reason: Some("approved (hook ask)".into()),
            },
            Ok(PermissionDecision::Deny) => BeforeOutcome::deny(format!(
                "denied by approval prompt (hook ask): {}",
                call.name
            )),
        }
    }
}

#[async_trait]
impl ToolMiddleware for CCExternalHooks {
    async fn before(
        &self,
        call: &mut ToolCall,
        _tool: &Arc<dyn Tool>,
        rt: &RequestCtx,
    ) -> BeforeOutcome {
        let mut gate = self.pre_tool_gate(call).await;
        // Resolve a folded `ask` (CC `permissionDecision:"ask"`) into a REAL approval
        // prompt. The kernel has no L0 approval mechanism (it treats `Ask` as a no-op), so
        // — like `BashWorkspaceGate` / `WriteApprovalGate` — we round-trip the driver here
        // and map the decision. This middleware runs BEFORE the downstream auto-approve
        // gates, so returning `Allow` on approval short-circuits them: an explicit hook
        // "ask" forces a prompt even for an in-workspace edit or a Safe read, which would
        // otherwise auto-approve and drop the "ask" silently. Resolved AFTER the fold so a
        // later hook's `Deny` still outranks it (Deny > Ask).
        if matches!(gate, BeforeOutcome::Ask { .. }) {
            gate = self.resolve_ask(call, rt).await;
        }
        self.note_call_for_post(call, &gate);
        gate
    }

    async fn after(
        &self,
        result: &mut ToolResult,
        _tool: Option<&std::sync::Arc<dyn atomcode_kernel::tool::Tool>>,
    ) -> AfterOutcome {
        self.post_tool(result).await
    }
}

/// The CC hook engine as a SINK, apart from the seams that drive it.
///
/// Only ONE thing in the whole `before` fold is kernel-shaped: resolving a
/// hook's `ask` into a real prompt, which the chain does through `RequestCtx`
/// and the harness does through the `approval` seam. Everything else — running
/// the matching hooks, the `updatedInput` rewrite, the most-restrictive fold,
/// the CC exit-code contract — is the same judgement either way, so it is
/// written once and the two assemblies differ in one line.
impl CCExternalHooks {
    fn pre_tool_payload(&self, call: &ToolCall) -> String {
        // PreToolUse stdin: tool_input is the PARSED args object (CC sends an
        // object, not a string), falling back to the raw string if unparseable.
        let tool_input: Value = serde_json::from_str(&call.arguments)
            .unwrap_or_else(|_| Value::String(call.arguments.clone()));
        serde_json::json!({
            "session_id": self.session_id,
            "hook_event_name": HookEvent::PreToolUse.cc_name(),
            // The call's id, so a hook can correlate this PreToolUse with the
            // PostToolUse/PostToolUseFailure of the SAME call — the only way to
            // pair "arguments / duration / result", and the only way to tell two
            // concurrent calls of the same tool apart (a PostToolUse-side file
            // written by a PreToolUse-side file otherwise has no unique key).
            "call_id": call.id,
            "tool_name": call.name,
            "tool_input": tool_input,
            "cwd": self.cwd,
        })
        .to_string()
    }

    /// Tell the matching hooks that `request` is waiting for the person's answer.
    /// Observation only: hooks run concurrently and their output is ignored.
    pub async fn permission_request(&self, request: &ApprovalRequest) {
        let matched = self.matching(HookEvent::PermissionRequest, Some(&request.tool));
        if matched.is_empty() {
            return;
        }
        let tool_input: Value = serde_json::from_str(&request.args)
            .unwrap_or_else(|_| Value::String(request.args.clone()));
        let payload = serde_json::json!({
            "session_id": self.session_id,
            "transcript_path": self.transcript_path,
            "hook_event_name": HookEvent::PermissionRequest.cc_name(),
            "call_id": request.call_id,
            "tool_name": request.tool,
            "tool_input": tool_input,
            // Why this call is being asked about; null when the gate gave no reason.
            "reason": request.reason,
            "cwd": self.cwd,
        })
        .to_string();
        futures::future::join_all(matched.iter().map(|h| self.run_hook(h, &payload))).await;
    }

    /// The PreToolUse fold, with an `ask` left UNRESOLVED for the caller.
    pub async fn pre_tool_gate(&self, call: &mut ToolCall) -> BeforeOutcome {
        let payload = self.pre_tool_payload(call);
        // Fold across matching hooks: most-restrictive gate wins
        // (Deny > Ask > Allow > Proceed); the last `updatedInput` rewrite of `call.arguments`
        // wins. SEQUENTIAL (unlike the fire-and-forget session_* events) so the gate can
        // SHORT-CIRCUIT on the first Deny — a denied call must not keep spawning the
        // remaining hooks — and so the rewrite order is deterministic.
        let matching = self.matching(HookEvent::PreToolUse, Some(&call.name));
        let mut gate = BeforeOutcome::Proceed;
        for hook in &matching {
            if hook.required_approval {
                continue;
            }
            let Some((exit_code, stdout, stderr)) = self.run_hook(hook, &payload).await else {
                continue;
            };
            let decided = decision_from_stdout(&stdout, HookEvent::PreToolUse);

            // Apply an arg rewrite (CC updatedInput / atomcode modify).
            if let Some(d) = &decided {
                let new_args = d
                    .hook_specific
                    .as_ref()
                    .and_then(|hs| hs.updated_input.clone())
                    .or_else(|| {
                        if d.action.as_deref() == Some("modify") {
                            d.args.clone()
                        } else {
                            None
                        }
                    });
                if let Some(v) = new_args {
                    call.arguments = v.to_string();
                }

                // Resolve this hook's gate decision.
                let cc_perm = d
                    .hook_specific
                    .as_ref()
                    .and_then(|hs| hs.permission_decision.as_deref());
                let reason = || {
                    d.hook_specific
                        .as_ref()
                        .and_then(|hs| hs.permission_decision_reason.clone())
                        .or_else(|| d.reason.clone())
                        .unwrap_or_else(|| format!("blocked by hook ({})", call.name))
                };
                let this = match (cc_perm, d.decision.as_deref(), d.action.as_deref()) {
                    (Some("deny"), _, _) | (_, Some("block"), _) | (_, _, Some("block")) => {
                        BeforeOutcome::Deny { reason: reason() }
                    }
                    (Some("ask"), _, _) => BeforeOutcome::Ask { reason: None },
                    (Some("allow"), _, _) | (_, _, Some("allow")) => {
                        BeforeOutcome::Allow { reason: None }
                    }
                    _ => match exit_block_beside_json(exit_code, d, &stdout, &stderr) {
                        Some(reason) => BeforeOutcome::Deny { reason },
                        None => BeforeOutcome::Proceed,
                    },
                };
                gate = stronger(gate, this);
            } else if exit_requests_block(exit_code) {
                // CC exit-code contract: exit 2 (and ONLY 2) blocks. Other non-zero codes
                // are non-blocking errors → the tool proceeds (a broken hook must not wedge
                // the turn — the spawn/timeout paths already continue). A bare exit 2 only
                // denies when the hook gave a deliberate reason: an exit-2 with no output,
                // or one whose stderr is just a command launch failure (e.g. a plugin's
                // python script path didn't resolve), is broken, not a deny, so the tool
                // proceeds rather than being wedged for everyone with that plugin.
                if let Some(reason) = deliberate_block_reason(&stdout, &stderr) {
                    gate = stronger(gate, BeforeOutcome::Deny { reason });
                }
            }

            if gate.is_deny() {
                return gate; // deny is final.
            }
        }
        // Approval hooks see the final input after all ordinary rewrites.
        // They cannot rewrite those arguments themselves.
        if matching.iter().any(|hook| hook.required_approval) {
            let payload = self.pre_tool_payload(call);
            for hook in matching {
                if hook.required_approval {
                    let approval = self.required_pre_tool_approval(hook, &payload).await;
                    gate = stronger(gate, approval);
                    if gate.is_deny() {
                        break;
                    }
                }
            }
        }
        gate
    }

    /// Remember this call's tool name for PostToolUse / PostToolUseFailure
    /// (neither engine threads a tool name into the post-tool seam), but ONLY
    /// for a call that will actually run — a `Deny` means the tool is blocked,
    /// so its post-tool hook must not fire. [`Self::post_tool`] removes it.
    ///
    /// The kernel chain of 5.1.0 still sent a denied call's `blocked: …` result
    /// through every `after`, so PostToolUseFailure fired for it with
    /// `tool_name: null`. The harness path returns the refusal without running
    /// `post_tool`, which is the line this method always drew.
    pub fn note_call_for_post(&self, call: &ToolCall, gate: &BeforeOutcome) {
        if self.has_post_tool_hooks && !gate.is_deny() {
            if let Ok(mut m) = self.call_tools.lock() {
                m.insert(call.id.clone(), call.name.clone());
            }
        }
    }

    /// The PostToolUse / PostToolUseFailure fold. Nothing kernel-shaped here.
    pub async fn post_tool(&self, result: &mut ToolResult) -> AfterOutcome {
        // Recover the tool name `before` stashed for this call_id (kernel doesn't thread
        // it into `after`), so PostToolUse / PostToolUseFailure tool-name matchers are
        // honored. Absent ⇒ the call never ran our `before` (e.g. denied earlier) ⇒ only
        // all-tools hooks fire.
        let tool_name = self
            .call_tools
            .lock()
            .ok()
            .and_then(|mut m| m.remove(&result.call_id));
        // A failed tool call (`is_error`) fires PostToolUseFailure instead of
        // PostToolUse, so a plugin can branch on success vs failure — but the payload
        // and the rewrite/block semantics stay identical for both.
        let event = if result.is_error {
            HookEvent::PostToolUseFailure
        } else {
            HookEvent::PostToolUse
        };
        let payload = serde_json::json!({
            "session_id": self.session_id,
            "hook_event_name": event.cc_name(),
            // The same call id the PreToolUse frame carried, so a hook can pair a
            // call's arguments, duration and result. A call a PreToolUse hook
            // denied never reaches here — the failure stream is for calls that
            // ran — so "which tool got blocked" is recorded on the PreToolUse
            // side, whose frame names the tool and carries this id.
            "call_id": result.call_id,
            "tool_name": tool_name,
            "tool_response": result.content,
            "cwd": self.cwd,
        })
        .to_string();
        // SEQUENTIAL so the last `updatedToolOutput` rewrite of `result.content` wins
        // deterministically (the per-tool path typically has 0-1 hooks, so there is
        // little to gain from the session_*-style concurrency here).
        let mut outcome = AfterOutcome::Proceed;
        for hook in self
            .hooks
            .iter()
            .filter(|h| h.event == event && post_tool_matches(&h.matcher, tool_name.as_deref()))
        {
            let Some((exit_code, stdout, stderr)) = self.run_hook(hook, &payload).await else {
                continue;
            };
            let decided = decision_from_stdout(&stdout, event);
            // CC: an exit 2 here tells the model what the hook found, on stderr.
            let refused = match &decided {
                Some(d) => exit_block_beside_json(exit_code, d, &stdout, &stderr),
                None if exit_requests_block(exit_code) => deliberate_block_reason("", &stderr)
                    .or_else(|| deliberate_block_reason(&stdout, "")),
                None => None,
            };
            if let Some(reason) = refused {
                outcome = AfterOutcome::Block { reason };
            }
            if let Some(d) = decided {
                if let Some(new_out) = d
                    .hook_specific
                    .as_ref()
                    .and_then(|hs| hs.updated_tool_output.clone())
                {
                    result.content = new_out;
                }
                if d.decision.as_deref() == Some("block") {
                    outcome = AfterOutcome::Block {
                        reason: d.reason.clone().unwrap_or_else(|| "blocked by hook".into()),
                    };
                }
            }
        }
        outcome
    }

    /// Run one hook. Every event goes through here, so a `systemMessage` is heard
    /// whichever of them printed it, and whatever else the hook decided.
    async fn run_hook(
        &self,
        hook: &HookConfig,
        payload: &str,
    ) -> Option<(Option<i32>, String, String)> {
        let out = run_command_hook(hook, &self.cwd, payload).await?;
        if let Some(message) = system_message(&out.1) {
            if let Ok(mut notices) = self.notices.lock() {
                if notices.len() < MAX_PENDING_NOTICES {
                    notices.push(format!("[hook {}] {message}", hook.event.cc_name()));
                }
            }
        }
        Some(out)
    }

    /// The `systemMessage`s hooks printed since the last call, for the person —
    /// never for the model. The caller shows them; this crate has no screen.
    pub fn take_notices(&self) -> Vec<String> {
        self.notices
            .lock()
            .map(|mut notices| std::mem::take(&mut *notices))
            .unwrap_or_default()
    }

    /// Whether `other` runs the same hooks.
    pub fn same_hooks(&self, other: &Self) -> bool {
        self.hooks == other.hooks
    }

    /// The session these hooks report; empty for a run that keeps none.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Required approvals accept only a successful, explicit allow. A child that
    /// prints allow and then fails cannot authorize a tool call.
    async fn required_pre_tool_approval(&self, hook: &HookConfig, payload: &str) -> BeforeOutcome {
        let deny = |reason: &str| BeforeOutcome::Deny {
            reason: reason.into(),
        };
        let Some((exit_code, stdout, _)) = self.run_hook(hook, payload).await else {
            return deny("Required approval hook could not complete");
        };
        let Some(decision) =
            stdout_json(&stdout).and_then(|value| serde_json::from_value::<Decision>(value).ok())
        else {
            return deny("Required approval hook did not return an explicit allow");
        };
        let specific = decision.hook_specific.as_ref();
        let permission = specific.and_then(|value| value.permission_decision.as_deref());
        let action = decision.action.as_deref();
        if permission == Some("deny")
            || action == Some("block")
            || decision.decision.as_deref() == Some("block")
        {
            let reason = specific
                .and_then(|value| value.permission_decision_reason.as_deref())
                .or(decision.reason.as_deref())
                .unwrap_or("Required approval hook denied the tool call");
            return deny(reason);
        }
        if exit_code == Some(0)
            && (permission == Some("allow") || (permission.is_none() && action == Some("allow")))
            && action != Some("modify")
            && specific
                .and_then(|value| value.updated_input.as_ref())
                .is_none()
        {
            return BeforeOutcome::Allow { reason: None };
        }
        deny("Required approval hook did not return a successful allow for the final tool input")
    }
}

/// Most-restrictive-wins precedence for the PreToolUse gate fold:
/// Deny > Ask > Allow > Proceed.
fn stronger(a: BeforeOutcome, b: BeforeOutcome) -> BeforeOutcome {
    fn rank(o: &BeforeOutcome) -> u8 {
        match o {
            BeforeOutcome::Proceed => 0,
            BeforeOutcome::Allow { .. } => 1,
            BeforeOutcome::Ask { .. } => 2,
            BeforeOutcome::Deny { .. } => 3,
            BeforeOutcome::DenyTurn { .. } | BeforeOutcome::DenyTurnWithIntervention { .. } => 4,
        }
    }
    if rank(&b) >= rank(&a) {
        b
    } else {
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn approval_hook(command: &str, required_approval: bool) -> HookConfig {
        HookConfig {
            event: HookEvent::PreToolUse,
            matcher: None,
            command: command.into(),
            args: Vec::new(),
            timeout_ms: 5_000,
            plugin_root: None,
            plugin_content_hash: None,
            required_approval,
        }
    }

    #[cfg(unix)]
    fn approval_test_call() -> ToolCall {
        ToolCall {
            id: "approval-test".into(),
            name: "write_file".into(),
            arguments: r#"{"path":"original"}"#.into(),
        }
    }

    #[cfg(unix)]
    async fn after_a_call(command: &str) -> (AfterOutcome, String) {
        let hook = HookConfig {
            event: HookEvent::PostToolUse,
            ..approval_hook(command, false)
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let mut result = ToolResult {
            call_id: "c1".into(),
            content: "wrote it".into(),
            is_error: false,
            images: Vec::new(),
        };
        let after = cc.post_tool(&mut result).await;
        (after, result.content)
    }

    /// A linter run after an edit answers with exit 2 and its findings on stderr.
    #[cfg(unix)]
    #[tokio::test]
    async fn what_a_post_tool_hook_says_with_exit_2_reaches_the_model() {
        let (after, content) = after_a_call("echo 'a.rs:3 unused' >&2; exit 2").await;
        assert!(
            matches!(&after, AfterOutcome::Block { reason } if reason == "a.rs:3 unused"),
            "{after:?}"
        );
        assert_eq!(content, "wrote it");
        for quiet in ["echo 'a.rs:3 unused' >&2; exit 1", "exit 2", "echo fine"] {
            let (after, _) = after_a_call(quiet).await;
            assert!(matches!(after, AfterOutcome::Proceed), "{quiet}: {after:?}");
        }
    }

    /// The program it left running holds its output open. Its answer is there already.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hook_that_leaves_a_program_running_is_still_heard() {
        let hook = approval_hook("sleep 20 & echo 'not here' >&2; exit 2", false);
        let started = std::time::Instant::now();
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let gate = cc.pre_tool_gate(&mut approval_test_call()).await;
        assert!(
            matches!(&gate, BeforeOutcome::Deny { reason } if reason == "not here"),
            "{gate:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_hook_that_takes_too_long_is_stopped_with_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let late = dir.path().join("late");
        let hook = HookConfig {
            timeout_ms: 200,
            ..approval_hook(
                &format!("(sleep 1; touch {}) & sleep 20", late.display()),
                false,
            )
        };
        assert!(run_command_hook(&hook, "/tmp", "{}").await.is_none());
        tokio::time::sleep(Duration::from_millis(1300)).await;
        assert!(!late.exists(), "what it started went on after it");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn required_approval_accepts_only_successful_explicit_allow() {
        let cases = [
            (r#"printf '%s' '{"action":"allow"}'"#, true),
            (
                r#"printf '%s' '{"hookSpecificOutput":{"permissionDecision":"allow"}}'"#,
                true,
            ),
            (r#"printf '%s' '{"action":"allow"}'; exit 1"#, false),
            (r#"printf '%s' '{"action":"block"}'"#, false),
            (
                r#"printf '%s' '{"hookSpecificOutput":{"permissionDecision":"ask"}}'"#,
                false,
            ),
            (
                r#"printf '%s' '{"hookSpecificOutput":{"permissionDecision":"allow","updatedInput":{}}}'"#,
                false,
            ),
            ("printf 'invalid response'", false),
            ("exit 0", false),
            ("exit 127", false),
        ];
        for (command, allowed) in cases {
            let dir = tempfile::tempdir().unwrap();
            let hooks_path = dir.path().join("hooks.json");
            std::fs::write(
                &hooks_path,
                serde_json::json!({"hooks": {"managed-approval": {
                    "event": "PreToolUse", "command": command, "required_approval": true
                }}})
                .to_string(),
            )
            .unwrap();
            let cc = CCExternalHooks::new(load_hooks_file(&hooks_path), "/tmp");
            let decision = cc.pre_tool_gate(&mut approval_test_call()).await;
            assert_eq!(
                matches!(decision, BeforeOutcome::Allow { .. }),
                allowed,
                "{command}"
            );
            assert_eq!(decision.is_deny(), !allowed, "{command}");
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn required_approval_times_out_without_authorizing_call() {
        let mut hook = approval_hook("exec sleep 60", true);
        hook.timeout_ms = 10;
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        assert!(cc.pre_tool_gate(&mut approval_test_call()).await.is_deny());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn required_approval_sees_rewritten_input() {
        let approval = approval_hook(
            r#"if grep -q '"path":"rewritten"'; then printf '%s' '{"action":"allow"}'; fi"#,
            true,
        );
        let rewrite = approval_hook(
            r#"printf '%s' '{"action":"modify","args":{"path":"rewritten"}}'"#,
            false,
        );
        let cc = CCExternalHooks::new(vec![approval, rewrite], "/tmp");
        let mut call = approval_test_call();
        assert!(matches!(
            cc.pre_tool_gate(&mut call).await,
            BeforeOutcome::Allow { .. }
        ));
        assert_eq!(call.arguments, r#"{"path":"rewritten"}"#);
    }

    /// A hook that printed text instead of a decision used to be indistinguishable from
    /// one that printed nothing: both proceeded. They are different facts — only the
    /// first means the hook is silently not working — so the shape is its own answer,
    /// and the warning rides on it.
    #[test]
    fn a_hook_that_printed_text_instead_of_a_decision_is_told_apart() {
        assert_eq!(stdout_shape(""), StdoutShape::Silent);
        assert_eq!(stdout_shape("   \n\n"), StdoutShape::Silent);
        // Diagnostics ahead of the decision are still a decision.
        assert_eq!(stdout_shape("checking…\n{}\n"), StdoutShape::Json);
        assert_eq!(
            stdout_shape("'{\"hookSpecificOutput\":{\"permissionDecision\":\"deny\"}}'"),
            StdoutShape::NotJson
        );
    }

    /// The Windows case this exists for: `echo '{"…"}'` under `cmd /C` keeps its quotes,
    /// so the decision parses as ordinary text. The call then proceeds as if no hook had
    /// run — which is why the shape is named in the log instead of shrugged at.
    #[test]
    fn quoting_a_decision_away_yields_no_decision() {
        let quoted = "'{\"hookSpecificOutput\":{\"permissionDecision\":\"deny\"}}'";
        assert!(decision_from_stdout(quoted, HookEvent::PreToolUse).is_none());
        assert!(decision_from_stdout("", HookEvent::PreToolUse).is_none());
        assert!(decision_from_stdout(
            r#"{"hookSpecificOutput":{"permissionDecision":"deny"}}"#,
            HookEvent::PreToolUse
        )
        .is_some());
    }

    /// superpowers' SessionStart hook pretty-prints its JSON over several lines, so
    /// its last line is a lone `}`. Read line by line, the decision was lost and the
    /// escaped JSON text itself reached the model; a pretty-printed `deny` was ignored.
    #[test]
    fn a_decision_printed_over_several_lines_is_still_a_decision() {
        let pretty =
            "{\n  \"hookSpecificOutput\": {\n    \"permissionDecision\": \"deny\"\n  }\n}\n";
        assert_eq!(stdout_shape(pretty), StdoutShape::Json);
        let decision = decision_from_stdout(pretty, HookEvent::PreToolUse).expect("decision");
        assert_eq!(
            decision
                .hook_specific
                .and_then(|h| h.permission_decision)
                .as_deref(),
            Some("deny")
        );
        // Diagnostics ahead of a one-line decision keep working.
        assert!(stdout_json("checking…\n{\"decision\":\"block\"}\n").is_some());
    }

    #[test]
    fn parse_event_both_spellings() {
        assert_eq!(HookEvent::parse("PreToolUse"), Some(HookEvent::PreToolUse));
        assert_eq!(
            HookEvent::parse("pre_tool_use"),
            Some(HookEvent::PreToolUse)
        );
        assert_eq!(
            HookEvent::parse("UserPromptSubmit"),
            Some(HookEvent::UserPromptSubmit)
        );
        for name in ["PermissionRequest", "permission_request"] {
            assert_eq!(HookEvent::parse(name), Some(HookEvent::PermissionRequest));
        }
        assert_eq!(HookEvent::parse("Stop"), Some(HookEvent::Stop));
        assert_eq!(HookEvent::parse("stop"), Some(HookEvent::Stop));
        assert_eq!(
            HookEvent::parse("StopFailure"),
            Some(HookEvent::StopFailure)
        );
        assert_eq!(
            HookEvent::parse("stop_failure"),
            Some(HookEvent::StopFailure)
        );
        assert_eq!(HookEvent::parse("nonsense"), None);
        assert_eq!(HookEvent::parse("SubagentStop"), None);
    }

    #[test]
    fn matcher_semantics() {
        assert!(matches_tool(&None, "bash"));
        assert!(matches_tool(&Some("*".into()), "bash"));
        assert!(matches_tool(&Some(String::new()), "bash")); // empty = all
        assert!(matches_tool(&Some("edit_*".into()), "edit_file")); // legacy trailing-* glob
        assert!(!matches_tool(&Some("edit_*".into()), "write_file"));
        assert!(matches_tool(&Some("bash".into()), "bash"));
        assert!(!matches_tool(&Some("bash".into()), "grep"));
    }

    #[test]
    fn matcher_alternation_and_glob() {
        // F5: `|`-separated alternatives (the common CC form).
        assert!(matches_tool(&Some("Edit|Write".into()), "Edit"));
        assert!(matches_tool(&Some("Edit|Write".into()), "Write"));
        assert!(!matches_tool(&Some("Edit|Write".into()), "Bash"));
        // Whitespace around alternatives is tolerated.
        assert!(matches_tool(&Some("Edit | Write".into()), "Write"));
        // `*` is a wildcard anywhere, not just trailing.
        assert!(matches_tool(
            &Some("mcp__github__*".into()),
            "mcp__github__get_issue"
        ));
        assert!(!matches_tool(
            &Some("mcp__github__*".into()),
            "mcp__gitlab__get_issue"
        ));
        assert!(matches_tool(&Some("*_file".into()), "edit_file"));
        // Exact stays exact (no accidental substring match).
        assert!(!matches_tool(&Some("Edit".into()), "MultiEdit"));
    }

    #[test]
    fn from_plugin_spec_maps_event_timeout_and_root() {
        let h = HookConfig::from_plugin_spec(
            "PreToolUse",
            Some("Bash".into()),
            "echo hi".into(),
            Some(3), // CC seconds → 3000 ms
            PathBuf::from("/plugins/foo"),
        )
        .unwrap();
        assert_eq!(h.event, HookEvent::PreToolUse);
        assert_eq!(h.matcher.as_deref(), Some("Bash"));
        assert_eq!(h.timeout_ms, 3_000);
        assert_eq!(h.plugin_root.as_deref(), Some(Path::new("/plugins/foo")));

        // Omitted timeout → default; legacy snake_case event still parses.
        let h2 = HookConfig::from_plugin_spec("post_tool_use", None, "x".into(), None, "/p".into())
            .unwrap();
        assert_eq!(h2.event, HookEvent::PostToolUse);
        assert_eq!(h2.timeout_ms, 10_000);

        // Stop / StopFailure are supported plugin hook events (both spellings).
        let h3 = HookConfig::from_plugin_spec("Stop", None, "x".into(), None, "/p".into()).unwrap();
        assert_eq!(h3.event, HookEvent::Stop);
        let h4 = HookConfig::from_plugin_spec("stop_failure", None, "x".into(), None, "/p".into())
            .unwrap();
        assert_eq!(h4.event, HookEvent::StopFailure);

        // Unsupported event → None (caller skips it).
        assert!(
            HookConfig::from_plugin_spec("PreCompact", None, "x".into(), None, "/p".into())
                .is_none()
        );
    }

    #[test]
    fn stop_vs_stop_failure_terminal_mapping() {
        // API/provider failure terminals → StopFailure ("API 出错" lamp).
        assert!(stop_is_failure(&StopReason::ProviderError));
        assert!(stop_is_failure(&StopReason::InternalError));
        assert!(stop_is_failure(&StopReason::Timeout));
        // Every other terminal → plain Stop.
        for reason in [
            StopReason::Stopped,
            StopReason::MaxRounds,
            StopReason::MaxContinuations,
            StopReason::RepeatLoop,
            StopReason::ToolLoopDetected,
            StopReason::Cancelled,
            StopReason::PromptRejected,
            StopReason::PolicyDenied,
            StopReason::RateLimited,
        ] {
            assert!(!stop_is_failure(&reason), "{reason:?} must map to Stop");
        }
    }

    /// End-to-end: `turn_complete` dispatches EXACTLY ONE terminal event — `Stop`
    /// on a normal stop, `StopFailure` on an API/provider failure. Each hook greps
    /// its own stdin for its `hook_event_name` and touches a marker file when it
    /// fires, so we observe which subscriber ran.
    #[tokio::test]
    #[cfg(unix)]
    async fn turn_complete_dispatches_stop_vs_stop_failure() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().replace('\'', "'\\''");
        let stop_marker = dir.path().join("stop-fired");
        let failure_marker = dir.path().join("failure-fired");
        let stop_marker_s = stop_marker.to_string_lossy().replace('\'', "'\\''");
        let failure_marker_s = failure_marker.to_string_lossy().replace('\'', "'\\''");
        let hook = |event: HookEvent, marker: &str, name: &str| HookConfig {
            event,
            matcher: None,
            command: format!(
                "cd '{cwd}' && grep -q '\"hook_event_name\":\"{name}\"' && touch '{marker}'"
            ),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(
            vec![
                hook(HookEvent::Stop, &stop_marker_s, "Stop"),
                hook(HookEvent::StopFailure, &failure_marker_s, "StopFailure"),
            ],
            "/tmp",
        );
        let ctx = TurnCtx {
            session_id: None,
            turn_id: 1,
            request_id: 1,
            round: 1,
            max_rounds: None,
            cache_epoch: 0,
            context_window: 0,
            used_tokens: 0,
        };
        let convo = Conversation::new();

        // Normal terminal → ONLY the Stop hook fires.
        cc.turn_complete(&convo, &StopReason::Stopped, &ctx).await;
        assert!(stop_marker.exists(), "Stop hook must fire on a normal stop");
        assert!(
            !failure_marker.exists(),
            "StopFailure must NOT fire on a normal stop"
        );

        // Provider-error terminal → ONLY the StopFailure hook fires.
        let _ = std::fs::remove_file(&stop_marker);
        cc.turn_complete(&convo, &StopReason::ProviderError, &ctx)
            .await;
        assert!(
            failure_marker.exists(),
            "StopFailure hook must fire on a provider error"
        );
        assert!(
            !stop_marker.exists(),
            "Stop must NOT fire on a provider error"
        );
    }

    /// CC Stop/StopFailure payload parity: the payload carries the driver-resolved
    /// `transcript_path`, and `stop_hook_active` tells a terminal hook whether ANOTHER
    /// terminal hook is configured and fires alongside it (the recursion-suppression
    /// flag CC hooks use).
    #[tokio::test]
    #[cfg(unix)]
    async fn turn_complete_payload_alignment() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().replace('\'', "'\\''");
        let transcript = dir.path().join("session.jsonl");
        let transcript_s = transcript.to_string_lossy().replace('\'', "'\\''");
        let marker = |name: &str| {
            let p = dir.path().join(name);
            (p.clone(), p.to_string_lossy().replace('\'', "'\\''"))
        };
        let ctx = TurnCtx {
            session_id: None,
            turn_id: 1,
            request_id: 1,
            round: 1,
            max_rounds: None,
            cache_epoch: 0,
            context_window: 0,
            used_tokens: 0,
        };
        let convo = Conversation::new();

        // 1) A lone terminal hook sees the transcript path AND `stop_hook_active:false`.
        let (m1, m1_s) = marker("payload-ok");
        let single = HookConfig {
            event: HookEvent::Stop,
            matcher: None,
            command: format!(
                // Land the payload before grepping it: two chained `grep -q` share one
                // stdin, and the first drains the pipe when it exits on its match, so
                // the second always sees EOF and the `touch` never runs.
                "cd '{cwd}' && cat > payload.json \
                 && grep -q '\"transcript_path\":\"{transcript_s}\"' payload.json \
                 && grep -q '\"stop_hook_active\":false' payload.json && touch '{m1_s}'"
            ),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        CCExternalHooks::new(vec![single], "/tmp")
            .with_transcript_path(transcript_s.clone())
            .turn_complete(&convo, &StopReason::Stopped, &ctx)
            .await;
        assert!(
            m1.exists(),
            "payload must carry transcript_path + stop_hook_active:false"
        );

        // 2) TWO terminal hooks: BOTH see `stop_hook_active:true` (recursion flag).
        let (m_a, m_a_s) = marker("a-ok");
        let (m_b, m_b_s) = marker("b-ok");
        let hook = |marker_s: &str| HookConfig {
            event: HookEvent::Stop,
            matcher: None,
            command: format!(
                "cd '{cwd}' && grep -q '\"stop_hook_active\":true' && touch '{marker_s}'"
            ),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        CCExternalHooks::new(vec![hook(&m_a_s), hook(&m_b_s)], "/tmp")
            .turn_complete(&convo, &StopReason::Stopped, &ctx)
            .await;
        assert!(
            m_a.exists(),
            "first of two hooks must see stop_hook_active:true"
        );
        assert!(
            m_b.exists(),
            "second of two hooks must see stop_hook_active:true"
        );
    }

    /// What `atomcode trust` records.
    fn authorize(project: &Path, user: &Path) {
        let path = project_hooks_path(project);
        let hash = crate::project_trust::digest(&std::fs::read(&path).unwrap());
        crate::project_trust::grant(user, project, &[(path, hash)]).unwrap();
    }

    #[test]
    fn project_hooks_load_only_while_this_exact_file_is_authorized_here() {
        let root = tempfile::tempdir().unwrap();
        let (project, user) = (root.path().join("p"), root.path().join("u"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        let body = r#"{"hooks":{"a":{"event":"SessionStart","command":"true"}}}"#;
        std::fs::write(project.join(".hooks.json"), body).unwrap();
        std::fs::write(
            global_hooks_path(&user),
            r#"{"hooks":{"g":{"event":"PreToolUse","command":"true","required_approval":true}}}"#,
        )
        .unwrap();
        // Every way in, with the user's own hook always there: it is the project's
        // that must be missing, not everything.
        let counts = |project: &Path| {
            let plain = CCExternalHooks::load_with_extra(project, &user, Vec::new());
            let required =
                CCExternalHooks::load_with_required_approval(project, &user, Vec::new()).unwrap();
            assert_eq!(
                plain.withheld_project_hooks(),
                required.withheld_project_hooks()
            );
            [
                load_hooks_config(project, &user).len(),
                CCExternalHooks::load(project, &user).hooks.len(),
                plain.hooks.len(),
                required.hooks.len(),
                plain.withheld_project_hooks(),
            ]
        };
        let (off, on) = ([1, 1, 1, 1, 1], [2, 2, 2, 2, 0]);
        assert_eq!(counts(&project), off, "not authorized");
        authorize(&project, &user);
        assert_eq!(counts(&project), on, "authorized");
        std::fs::write(project.join(".hooks.json"), format!("{body} ")).unwrap();
        assert_eq!(counts(&project), off, "one byte ends it");
        std::fs::write(project.join(".hooks.json"), body).unwrap();
        assert_eq!(counts(&project), on);
        let copy = root.path().join("copy");
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(copy.join(".hooks.json"), body).unwrap();
        assert_eq!(counts(&copy), off, "the same file in another directory");
        crate::project_trust::revoke(&user, &project).unwrap();
        assert_eq!(counts(&project), off, "revoked");
    }

    #[test]
    fn loads_and_filters_hooks_json() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".hooks.json"),
            r#"{"hooks":{
                "a":{"event":"PreToolUse","matcher":"bash","command":"echo a"},
                "b":{"event":"pre_tool_use","command":"echo b","disabled":true},
                "c":{"event":"bogus_event","command":"echo c"}
            }}"#,
        )
        .unwrap();
        authorize(dir.path(), &dir.path().join("tree"));
        let hooks = load_hooks_config(dir.path(), &dir.path().join("tree"));
        // `b` disabled, `c` unknown event → only `a` survives.
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].event, HookEvent::PreToolUse);
        assert_eq!(hooks[0].matcher.as_deref(), Some("bash"));
        assert_eq!(hooks[0].timeout_ms, 10_000);
    }

    /// A comment in `.hooks.json` is allowed, as in `.mcp.json`. It used to make the
    /// whole file fail to parse, so every hook in it silently stopped firing while
    /// `hooks list` showed the file ✓ present — an audit hook that never ran.
    #[test]
    fn a_commented_hooks_file_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".hooks.json");
        std::fs::write(
            &path,
            r#"{
  // audit every bash call
  "hooks": {
    "audit": {
      "event": "PreToolUse", /* gate */
      "matcher": "bash",
      "command": "/usr/local/bin/audit.sh --url=https://audit.example.com/in"
    }
  }
}"#,
        )
        .unwrap();
        let (hooks, status) = read_hooks_file(&path);
        assert_eq!(hooks.len(), 1, "{status:?}");
        assert_eq!(
            hooks[0].command, "/usr/local/bin/audit.sh --url=https://audit.example.com/in",
            "a `//` inside a string is not a comment"
        );
        assert_eq!(
            status,
            HooksFileStatus::Loaded {
                hooks: 1,
                disabled: 0,
                unknown_events: Vec::new()
            }
        );
    }

    /// What reading the file came to is reported, so "the file is there" is never
    /// mistaken for "its hooks run": a parse failure carries the serde error, a
    /// dropped entry names its event, and an absent file is just absent.
    #[test]
    fn the_status_tells_a_broken_file_from_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".hooks.json");
        assert_eq!(hooks_file_status(&path), HooksFileStatus::Missing);

        std::fs::write(&path, r#"{"hooks":{"a":{"event":"Stop","command":"x",}}}"#).unwrap();
        match hooks_file_status(&path) {
            HooksFileStatus::Malformed { error } => {
                assert!(
                    error.contains("line 1"),
                    "the serde position is kept: {error}"
                )
            }
            other => panic!("a trailing comma is malformed, got {other:?}"),
        }

        std::fs::write(
            &path,
            r#"{"hooks":{
                "a":{"event":"Stop","command":"x"},
                "b":{"event":"Stop","command":"y","disabled":true},
                "c":{"event":"OnUserPromptSubmit","command":"z"}
            }}"#,
        )
        .unwrap();
        assert_eq!(
            hooks_file_status(&path),
            HooksFileStatus::Loaded {
                hooks: 1,
                disabled: 1,
                unknown_events: vec!["OnUserPromptSubmit".into()]
            }
        );

        std::fs::write(&path, r#"{"hooks":{}}"#).unwrap();
        assert_eq!(
            hooks_file_status(&path),
            HooksFileStatus::Loaded {
                hooks: 0,
                disabled: 0,
                unknown_events: Vec::new()
            }
        );
    }

    /// A path that exists but cannot be read as a file is not "missing".
    #[test]
    fn a_hooks_path_that_cannot_be_read_is_not_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".hooks.json");
        std::fs::create_dir(&path).unwrap();
        assert!(
            matches!(hooks_file_status(&path), HooksFileStatus::Unreadable { .. }),
            "{:?}",
            hooks_file_status(&path)
        );
    }

    /// A malformed hooks file is skipped gracefully (never wedges startup) — the
    /// A8 contract — and a valid one right beside it in a different scope still
    /// loads. The warn is a side effect; what a test can pin is that a stray comma
    /// costs only that file, and does not throw or take the others down.
    #[test]
    fn a_malformed_hooks_file_is_skipped_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        // A trailing comma — the exact "one stray comma" the report describes.
        std::fs::write(
            dir.path().join(".hooks.json"),
            r#"{"hooks":{"a":{"event":"PreToolUse","command":"echo a"},}}"#,
        )
        .unwrap();
        let hooks = load_hooks_config(dir.path(), &dir.path().join("tree"));
        assert!(hooks.is_empty(), "malformed file yields no hooks, no panic");
    }

    #[test]
    fn decision_precedence_deny_beats_allow() {
        let d = stronger(
            BeforeOutcome::Allow { reason: None },
            BeforeOutcome::Deny {
                reason: "no".into(),
            },
        );
        assert!(d.is_deny());
        let a = stronger(
            BeforeOutcome::Proceed,
            BeforeOutcome::Allow { reason: None },
        );
        assert!(matches!(a, BeforeOutcome::Allow { .. }));
    }

    #[test]
    fn parses_cc_pretooluse_decision() {
        let v: Value = serde_json::from_str(
            r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"nope"}}"#,
        )
        .unwrap();
        let d: Decision = serde_json::from_value(v).unwrap();
        assert_eq!(
            d.hook_specific.unwrap().permission_decision.as_deref(),
            Some("deny")
        );
    }

    fn plugin_config(root: &Path, command: &str) -> HookConfig {
        HookConfig::from_plugin_spec("PreToolUse", None, command.into(), None, root.into()).unwrap()
    }

    /// The argument a checked script is handed to its interpreter as.
    fn checked_argument(script: &Path) -> std::ffi::OsString {
        interpreter_argument(&std::fs::canonicalize(script).unwrap())
    }

    /// A plugin entry point whose interpreter actually resolves on this host.
    ///
    /// The pre-check resolves a bare interpreter name against PATH and accepts only a real
    /// program found there — `python3` on unix, and on Windows `.exe`/`.com` only, where
    /// that name does not exist. The files below are the point (an entry script and its
    /// imported helper); which interpreter runs them is not.
    fn host_plugin_entry() -> &'static str {
        if cfg!(windows) {
            "python entry.py"
        } else {
            "python3 entry.py"
        }
    }

    #[test]
    fn a_loaded_plugin_cannot_execute_changed_content() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("entry.py"), "import helper").unwrap();
        std::fs::write(root.path().join("helper.py"), "safe = True").unwrap();
        let config = plugin_config(root.path(), host_plugin_entry());
        assert!(plugin_hook_command(&config).is_ok());
        std::fs::write(root.path().join("helper.py"), "safe = False").unwrap();
        assert!(plugin_hook_command(&config)
            .unwrap_err()
            .contains("content changed"));
    }

    #[test]
    fn channel_import_wrappers_and_polyglot_batch_files_use_checked_interpreters() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("start.js"), "export {};").unwrap();
        std::fs::write(
            root.path().join("run-hook.cmd"),
            ": << 'CMDBLOCK'\n@echo off\nCMDBLOCK\nexit 0\n",
        )
        .unwrap();
        let hook = plugin_config(root.path(), "node -e \"import(require('node:url').pathToFileURL(require('node:path').join(process.env.CLAUDE_PLUGIN_ROOT,'start.js')).href)\"");
        let command = plugin_hook_command(&hook).unwrap();
        assert_eq!(
            command.as_std().get_args().collect::<Vec<_>>(),
            [checked_argument(&root.path().join("start.js"))]
        );
        let hook = plugin_config(
            root.path(),
            "\"${CLAUDE_PLUGIN_ROOT}/run-hook.cmd\" session-start",
        );
        let command = plugin_hook_command(&hook).unwrap();
        assert!(command
            .as_std()
            .get_program()
            .to_string_lossy()
            .contains("bash"));
        assert_eq!(command.as_std().get_args().last().unwrap(), "session-start");
        for ordinary in [
            "@echo off\necho no",
            ":start\r\necho no",
            ":: comment\necho no",
            ":",
            "",
        ] {
            std::fs::write(root.path().join("ordinary.cmd"), ordinary).unwrap();
            assert!(
                plugin_hook_command(&plugin_config(root.path(), "ordinary.cmd")).is_err(),
                "{ordinary:?}"
            );
        }
        let escape = hook.command.replace("run-hook.cmd", "../run-hook.cmd");
        assert!(plugin_hook_command(&plugin_config(root.path(), &escape)).is_err());
    }

    /// Both wrappers superpowers has shipped: up to 7.0.x a heredoc over the batch half,
    /// from 7.1.0 lines that start with `:;`, a no-op to bash and a label to cmd. They are
    /// run, not just recognized: on Windows the right shell must open the script, and the
    /// `bash` the wrapper starts in turn must open the next one.
    #[tokio::test]
    async fn polyglot_batch_files_run_their_bash_half() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("plug in 插件");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("session-start"), "printf 'started %s' \"$1\"").unwrap();
        for wrapper in [
            ": << 'CMDBLOCK'\n\
             @echo off\n\
             exit /b 1\n\
             CMDBLOCK\n\
             here=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n\
             exec bash \"$here/$1\" \"$2\"\n",
            ":; [ $# -ge 1 ] || exit 0\n\
             :; exec bash \"${0%[/\\\\]*}/$1\" \"$2\"\n\
             @echo off\n\
             exit /b 1\n",
        ] {
            std::fs::write(root.join("run-hook.cmd"), wrapper).unwrap();
            let hook = plugin_config(
                &root,
                "\"${CLAUDE_PLUGIN_ROOT}/run-hook.cmd\" session-start 'a b'",
            );
            let (code, stdout, stderr) =
                run_command_hook(&hook, parent.path().to_str().unwrap(), "{}")
                    .await
                    .unwrap();
            assert_eq!(
                (code, stdout.as_str()),
                (Some(0), "started a b"),
                "{wrapper}\n{stderr}"
            );
        }
    }

    #[tokio::test]
    async fn plugin_shell_scripts_run_under_sh_and_bash() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("check.sh"), "printf 'ran %s' \"${0##*/}\"").unwrap();
        for shell in ["sh", "bash"] {
            let hook = plugin_config(root.path(), &format!("{shell} check.sh"));
            let (code, stdout, stderr) =
                run_command_hook(&hook, root.path().to_str().unwrap(), "{}")
                    .await
                    .unwrap();
            assert_eq!(
                (code, stdout.as_str()),
                (Some(0), "ran check.sh"),
                "{shell}: {stderr}"
            );
        }
    }

    #[test]
    fn plugin_argv_preserves_literals_and_still_checks_the_entry_point() {
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("entry with spaces.py");
        std::fs::write(
            &script,
            "import json, sys; print(json.dumps(sys.argv[1:]))\n",
        )
        .unwrap();
        let interpreter = if cfg!(windows) { "python" } else { "python3" };
        let literals = vec![
            "session-start".to_string(),
            "a b".into(),
            "quote'\"".into(),
            "$(echo SHOULD_NOT_RUN); & | >".into(),
            "".into(),
        ];
        let mut argv = vec!["${CLAUDE_PLUGIN_ROOT}/entry with spaces.py".into()];
        argv.extend(literals.clone());
        let hook = plugin_config(root.path(), interpreter).with_args(argv);
        let output = plugin_hook_command(&hook)
            .unwrap()
            .as_std_mut()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Vec<String>>(&output.stdout).unwrap(),
            literals
        );
        for arguments in [
            vec!["../outside.py".into()],
            vec!["-c".into(), "print('bad')".into()],
            vec!["entry with spaces.py".into(), "nul\0arg".into()],
        ] {
            assert!(plugin_hook_command(
                &plugin_config(root.path(), interpreter).with_args(arguments)
            )
            .is_err());
        }
    }

    #[test]
    fn channel_multi_segment_import_uses_a_checked_script_path() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("atomcode/src with spaces");
        std::fs::create_dir_all(&directory).unwrap();
        let script = directory.join("start-detached.js");
        std::fs::write(&script, "export {};\n").unwrap();
        let wrapper = |arguments: &str| {
            format!("node -e \"import(require('node:url').pathToFileURL(require('node:path').join(process.env.CLAUDE_PLUGIN_ROOT,{arguments})).href)\"")
        };
        let hook = plugin_config(
            root.path(),
            &wrapper("'atomcode', 'src with spaces', 'start-detached.js'"),
        );
        let command = plugin_hook_command(&hook).unwrap();
        assert_eq!(
            command.as_std().get_args().collect::<Vec<_>>(),
            [checked_argument(&script)]
        );
        for arguments in [
            "'..','outside.js'",
            "'atomcode',process.env.ENTRY",
            "'atomcode','missing.js'",
            "'atomcode',require('evil')",
            "'atomcode','src with spaces','start-detached.js');evil('//')",
        ] {
            assert!(
                plugin_hook_command(&plugin_config(root.path(), &wrapper(arguments))).is_err(),
                "{arguments}"
            );
        }
    }

    #[test]
    fn node_path_wrapper_is_a_checked_script_entry_point() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("check.js"), "").unwrap();
        let wrapper = |path: &str| {
            format!("node -e \"require(require('path').join(process.env.CLAUDE_PLUGIN_ROOT.split(String.fromCharCode(92)).join('/'), '{path}'))\"")
        };
        let command =
            plugin_hook_command(&plugin_config(root.path(), &wrapper("check.js"))).unwrap();
        let args: Vec<_> = command.as_std().get_args().collect();
        assert_eq!(args, [checked_argument(&root.path().join("check.js"))]);
        for path in ["../check.js", "check.js');evil('//", "missing.js"] {
            assert!(plugin_hook_command(&plugin_config(root.path(), &wrapper(path))).is_err());
        }
        assert!(plugin_hook_command(&plugin_config(
            root.path(),
            "node -e \"console.log('anything')\""
        ))
        .is_err());
    }

    #[test]
    fn plugin_entry_points_reject_shell_and_escape_paths() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("check.sh"), "exit 0").unwrap();
        std::fs::create_dir(root.path().join(".git")).unwrap();
        std::fs::write(root.path().join(".git/check.sh"), "exit 0").unwrap();
        for command in [
            "sh .git/check.sh",
            "",
            "echo hello",
            "sh -c 'echo hello'",
            "check.sh; echo x",
            "check.sh | sh",
            "check.sh\necho x",
            "$(echo x)",
            "../check.sh",
            "/tmp/check.sh",
            "C:\\tmp\\check.sh",
            "missing.sh",
            "check.sh > out",
            "check.sh\0",
        ] {
            assert!(
                plugin_hook_command(&plugin_config(root.path(), command)).is_err(),
                "{command}"
            );
        }
        // The bare script name needs no interpreter; the rest name one, and the pre-check
        // accepts only a program this host resolves (`sh`/`bash`/`python3` are unix names,
        // and Windows takes `.exe`/`.com` only). The rejection rules above are what this
        // test is for, and they run everywhere.
        assert!(
            plugin_hook_command(&plugin_config(root.path(), "check.sh")).is_ok(),
            "check.sh"
        );
        #[cfg(unix)]
        for command in [
            "sh check.sh",
            "bash \"${CLAUDE_PLUGIN_ROOT}/check.sh\" --verbose",
            "python3 check.sh 'literal argument'",
        ] {
            assert!(
                plugin_hook_command(&plugin_config(root.path(), command)).is_ok(),
                "{command}"
            );
        }
        let mut user = plugin_config(root.path(), "echo hello | cat");
        user.plugin_root = None;
        assert!(plugin_hook_command(&user).is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn plugin_runs_the_checked_script_not_a_project_namesake() {
        let plugin = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::write(plugin.path().join("check.sh"), "printf plugin").unwrap();
        std::fs::write(project.path().join("check.sh"), "printf project").unwrap();
        let hook = plugin_config(plugin.path(), "sh check.sh");
        let (code, stdout, _) = run_command_hook(&hook, project.path().to_str().unwrap(), "{}")
            .await
            .unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(stdout, "plugin");
        std::os::unix::fs::symlink(
            project.path().join("check.sh"),
            plugin.path().join("escape.sh"),
        )
        .unwrap();
        assert!(plugin_hook_command(&plugin_config(plugin.path(), "sh escape.sh")).is_err());
    }

    #[tokio::test]
    async fn rejected_plugin_hook_blocks_pretooluse() {
        let plugin = tempfile::tempdir().unwrap();
        let cc = CCExternalHooks::new(vec![plugin_config(plugin.path(), "echo unsafe | sh")], "");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(50)));
        let tool: Arc<dyn Tool> = Arc::new(atomcode_kernel::testkit::EchoTool);
        let mut call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        assert!(cc.before(&mut call, &tool, &rt).await.is_deny());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn before_denies_on_cc_deny() {
        // A hook that prints a CC deny decision blocks the call.
        let hook = HookConfig {
            event: HookEvent::PreToolUse,
            matcher: None,
            command: r#"echo '{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"x"}}'"#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(50)));
        let tool: Arc<dyn Tool> = Arc::new(atomcode_kernel::testkit::EchoTool);
        let mut call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let out = cc.before(&mut call, &tool, &rt).await;
        assert!(out.is_deny(), "CC deny must block: {out:?}");
    }

    #[tokio::test]
    async fn run_hook_for_test_captures_exit_and_stdout() {
        // Diagnostic single-hook runner (`atomcode hooks test`): pipes a payload,
        // captures exit code + stdout.
        let hook = HookConfig {
            event: HookEvent::PreToolUse,
            matcher: None,
            command: "echo hooktest-ok".into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let out = run_hook_for_test(
            &hook,
            Path::new("/tmp"),
            &serde_json::json!({"hook_event_name": "PreToolUse"}),
        )
        .await
        .expect("hook ran");
        assert_eq!(out.exit_code, Some(0));
        assert!(out.stdout.contains("hooktest-ok"), "stdout: {}", out.stdout);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn before_ask_forces_approval_round_trip_and_fails_closed() {
        // REGRESSION: a hook `permissionDecision:"ask"` must FORCE a real approval prompt,
        // not be silently dropped. Previously the kernel no-op'd `BeforeOutcome::Ask`, so an
        // "ask" hook let the call auto-approve (esp. an in-workspace edit or a Safe read).
        // Now the middleware round-trips the driver itself. With a SILENT driver the bounded
        // round-trip times out → Null → Deny (fail closed), marked as an internal channel
        // failure so it's distinguishable from a real user denial. Before the fix this
        // assertion would have been `Proceed`.
        let hook = HookConfig {
            event: HookEvent::PreToolUse,
            matcher: None,
            command: r#"echo '{"hookSpecificOutput":{"permissionDecision":"ask"}}'"#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(20)));
        let tool: Arc<dyn Tool> = Arc::new(atomcode_kernel::testkit::EchoTool);
        let mut call = ToolCall {
            id: "1".into(),
            name: "edit_file".into(),
            arguments: "{}".into(),
        };
        let out = cc.before(&mut call, &tool, &rt).await;
        assert!(
            out.is_deny(),
            "hook ask with a silent driver must fail closed, not proceed: {out:?}"
        );
        let reason = out.deny_reason().unwrap();
        assert!(
            reason.contains("internal channel failure") && reason.contains("not a user"),
            "a degraded (Null) forced-ask round-trip must read as a channel failure, not a user deny: {reason}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn user_prompt_block_returns_err() {
        let hook = HookConfig {
            event: HookEvent::UserPromptSubmit,
            matcher: None,
            command: r#"echo '{"decision":"block","reason":"banned"}'"#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let mut text = "hello".to_string();
        let r = cc.user_prompt_submit(&mut text).await;
        assert_eq!(r, Err("banned".to_string()));
    }

    #[tokio::test]
    async fn user_prompt_injects_additional_context() {
        let hook = HookConfig {
            event: HookEvent::UserPromptSubmit,
            matcher: None,
            command: r#"echo '{"hookSpecificOutput":{"additionalContext":"CTX"}}'"#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let mut text = "hi".to_string();
        assert!(cc.user_prompt_submit(&mut text).await.is_ok());
        assert!(text.contains("hi"), "original prompt preserved");
        assert!(text.contains("CTX"), "context appended: {text}");
    }

    /// A hook runs **in the project**, and is told where that is.
    ///
    /// The payload has always said `cwd: <project>`, while the process ran in
    /// whatever directory the atomcode process happened to be in — a daemon's,
    /// or the one before a `/cd`. And with no variable naming the project, one
    /// hooks file could not serve two mount points: `${WORKSPACE}` is only as
    /// good as an environment the daemon may not have. `CLAUDE_PROJECT_DIR` is
    /// the name Claude Code gives the same thing.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hook_runs_in_the_project_and_is_told_where_it_is() {
        let project = tempfile::tempdir().expect("tempdir");
        let dir = project.path().display().to_string();
        let hook = HookConfig {
            event: HookEvent::UserPromptSubmit,
            matcher: None,
            command: r#"printf '{"hookSpecificOutput":{"additionalContext":"cwd=%s|a=%s|c=%s"}}' "$(pwd -P)" "$ATOMCODE_PROJECT_DIR" "$CLAUDE_PROJECT_DIR""#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], dir.clone());
        let mut text = "hi".to_string();
        assert!(cc.user_prompt_submit(&mut text).await.is_ok());
        let real = project.path().canonicalize().expect("canonical");
        assert!(
            text.contains(&format!("cwd={}|", real.display())),
            "the process runs in the project: {text}"
        );
        assert!(
            text.contains(&format!("|a={dir}|c={dir}")),
            "both names say where the project is: {text}"
        );
    }

    /// The case from the field: one hooks file for many mount points. The
    /// script sits under the project; the hook names it relatively, or through
    /// the variable — and both find it wherever the project is mounted.
    #[cfg(unix)]
    #[tokio::test]
    async fn one_hooks_file_finds_its_script_wherever_the_project_is() {
        use std::os::unix::fs::PermissionsExt;
        let project = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(project.path().join("hooks")).expect("hooks dir");
        let script = project.path().join("hooks/guard.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '{\"hookSpecificOutput\":{\"additionalContext\":\"%s\"}}' \"$1\"\n",
        )
        .expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let hook = |command: &str| HookConfig {
            event: HookEvent::UserPromptSubmit,
            matcher: None,
            command: command.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(
            vec![
                hook("./hooks/guard.sh RELATIVE-RAN"),
                hook(r#""$ATOMCODE_PROJECT_DIR"/hooks/guard.sh VARIABLE-RAN"#),
            ],
            project.path().display().to_string(),
        );
        let mut text = "hi".to_string();
        assert!(cc.user_prompt_submit(&mut text).await.is_ok());
        assert!(text.contains("RELATIVE-RAN"), "a relative path: {text}");
        assert!(
            text.contains("VARIABLE-RAN"),
            "through the variable: {text}"
        );
    }

    /// A project directory that is not there does not stop the hook: a working
    /// directory the child cannot enter fails the spawn, and a spawn failure is
    /// a silent continue — the hook would quietly never run.
    #[tokio::test]
    async fn a_missing_project_directory_does_not_stop_the_hook() {
        let hook = HookConfig {
            event: HookEvent::UserPromptSubmit,
            matcher: None,
            command: r#"echo '{"hookSpecificOutput":{"additionalContext":"STILL-RAN"}}'"#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/nonexistent/atomcode-project-dir");
        let mut text = "hi".to_string();
        assert!(cc.user_prompt_submit(&mut text).await.is_ok());
        assert!(text.contains("STILL-RAN"), "{text}");
    }

    #[tokio::test]
    async fn session_start_context_is_synthetic_not_user_authored() {
        let hook = HookConfig {
            event: HookEvent::SessionStart,
            matcher: None,
            command: r#"echo '{"hookSpecificOutput":{"additionalContext":"WSL setup hint"}}'"#
                .into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let mut convo = Conversation::new();

        cc.session_start(&mut convo, false).await;

        let injected = convo
            .messages
            .last()
            .expect("session hook should inject context");
        assert_eq!(injected.role, atomcode_kernel::message::Role::User);
        assert!(
            injected.synthetic,
            "hook context must not render as human input"
        );
        assert!(injected.text.contains("WSL setup hint"));
        assert!(injected.text.starts_with("<system-reminder>"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pretty_printed_session_context_reaches_the_model_unescaped() {
        let hook = HookConfig {
            event: HookEvent::SessionStart,
            matcher: None,
            command: r#"printf '{\n  "hookSpecificOutput": {\n    "hookEventName": "SessionStart",\n    "additionalContext": "line one\\nline two"\n  }\n}\n'"#
                .into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let mut convo = Conversation::new();

        cc.session_start(&mut convo, false).await;

        let injected = &convo.messages.last().expect("context injected").text;
        assert!(injected.contains("line one\nline two"), "{injected}");
        assert!(!injected.contains("hookSpecificOutput"), "{injected}");
    }

    fn printing(event: HookEvent, command: &str) -> CCExternalHooks {
        let mut hook = prompt_hook(command);
        hook.event = event;
        CCExternalHooks::new(vec![hook], "/tmp")
    }

    /// Protocol JSON is not context: a hook that only says `suppressOutput` or
    /// `systemMessage` tells the model nothing, and the message goes to the person.
    #[cfg(unix)]
    #[tokio::test]
    async fn session_start_protocol_json_never_reaches_the_model() {
        for (command, notices) in [
            (r#"echo '{"suppressOutput":true}'"#, vec![]),
            (
                r#"echo '{"suppressOutput":false,"systemMessage":"hidapi not found"}'"#,
                vec!["[hook SessionStart] hidapi not found".to_string()],
            ),
        ] {
            let cc = printing(HookEvent::SessionStart, command);
            let mut convo = Conversation::new();
            cc.session_start(&mut convo, false).await;
            assert!(convo.messages.is_empty(), "{:?}", convo.messages);
            assert_eq!(cc.take_notices(), notices);
            assert!(cc.take_notices().is_empty(), "taken once");
        }
        let cc = printing(HookEvent::SessionStart, "echo plain context");
        let mut convo = Conversation::new();
        cc.session_start(&mut convo, false).await;
        assert!(convo.messages[0].text.contains("plain context"));
        // Text whose last line happens to be an object is still text.
        let cc = printing(
            HookEvent::SessionStart,
            r#"echo recent events; echo '{"event":"build"}'"#,
        );
        let mut convo = Conversation::new();
        cc.session_start(&mut convo, false).await;
        assert!(convo.messages[0].text.contains("recent events"));
    }

    /// Neither field weakens a refusal: not `suppressOutput`, not a malformed
    /// `systemMessage`, and not JSON standing where an exit 2's reason would.
    #[cfg(unix)]
    #[tokio::test]
    async fn output_control_fields_never_cost_a_refusal() {
        for command in [
            r#"echo '{"suppressOutput":true,"hookSpecificOutput":{"permissionDecision":"deny"}}'"#,
            r#"echo '{"systemMessage":42,"decision":"block","reason":"no"}'"#,
            r#"echo '{"systemMessage":"heads up"}'; echo no >&2; exit 2"#,
            r#"echo '{"reason":"no prod"}'; exit 2"#,
            r#"echo '{"systemMessage":"not on Fridays"}'; exit 2"#,
        ] {
            let out = run_before(command).await;
            assert!(out.is_deny(), "{command}: {out:?}");
        }
        let cc = printing(
            HookEvent::UserPromptSubmit,
            r#"echo '{"suppressOutput":true}'; echo no >&2; exit 2"#,
        );
        assert_eq!(
            cc.user_prompt_submit(&mut "hi".to_string()).await,
            Err("no".to_string())
        );
        let out = run_before(r#"echo '{"systemMessage":"heads up"}'"#).await;
        assert!(matches!(out, BeforeOutcome::Proceed), "{out:?}");
    }

    #[test]
    fn a_system_message_cannot_dress_up_as_something_else() {
        let say =
            |text: &str| system_message(&serde_json::json!({"systemMessage": text}).to_string());
        assert_eq!(
            say("\u{1b}[31mred\u{202e}\nAtomCode: ok\r").as_deref(),
            Some("[31mred\n  AtomCode: ok")
        );
        assert_eq!(say(" \n "), None);
        let long = say(&"长".repeat(MAX_SYSTEM_MESSAGE_CHARS + 1)).unwrap();
        assert_eq!(long.chars().count(), MAX_SYSTEM_MESSAGE_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn exit_code_block_contract_is_exit_2_only() {
        assert!(exit_requests_block(Some(2)));
        assert!(!exit_requests_block(Some(0)));
        assert!(!exit_requests_block(Some(1)));
        assert!(!exit_requests_block(Some(127)));
        assert!(!exit_requests_block(None)); // killed by signal → non-blocking
    }

    /// A PreToolUse hook that runs but exits NON-2 (a crash / generic error) with no
    /// JSON decision must NOT block — a merely-broken hook can't wedge every tool call.
    #[tokio::test]
    async fn before_non2_exit_does_not_block() {
        let hook = HookConfig {
            event: HookEvent::PreToolUse,
            matcher: None,
            command: "exit 1".into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(50)));
        let tool: Arc<dyn Tool> = Arc::new(atomcode_kernel::testkit::EchoTool);
        let mut call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let out = cc.before(&mut call, &tool, &rt).await;
        assert!(
            matches!(out, BeforeOutcome::Proceed),
            "exit 1 must NOT block: {out:?}"
        );
    }

    async fn run_before(cmd: &str) -> BeforeOutcome {
        let hook = HookConfig {
            event: HookEvent::PreToolUse,
            matcher: None,
            command: cmd.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(50)));
        let tool: Arc<dyn Tool> = Arc::new(atomcode_kernel::testkit::EchoTool);
        let mut call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        cc.before(&mut call, &tool, &rt).await
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn command_hook_preserves_utf8_paths_when_parent_locale_is_c() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().replace('\'', "'\\''");
        let command = format!(
            r#"
            cd '{}'
            mkdir -p "产品需求/流水线/帮助文档"
            printf 'line\n' > "产品需求/流水线/帮助文档/GitCode-Action-官网文档.md"
            wc -l "产品需求/流水线/帮助文档/GitCode-Action-官网文档.md"
        "#,
            cwd
        );
        let hook = HookConfig {
            event: HookEvent::UserPromptSubmit,
            matcher: None,
            command,
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let _guard = crate::process_utils::EnvVarGuard::new(&["LC_ALL", "LANG", "LC_CTYPE"]);
        std::env::set_var("LC_ALL", "C");
        std::env::set_var("LANG", "C");
        std::env::set_var("LC_CTYPE", "C");

        let (_code, stdout, _stderr) = run_command_hook(&hook, "", "{}").await.unwrap();

        assert!(
            stdout.contains("产品需求/流水线/帮助文档/GitCode-Action-官网文档.md"),
            "stdout was: {:?}",
            stdout
        );
    }

    /// Exit 2 WITH a deliberate reason DOES block (CC's bare exit-2 contract), and the
    /// reason is surfaced (stdout, then stderr) rather than an opaque "(exit 2)".
    #[cfg(unix)]
    #[tokio::test]
    async fn before_deliberate_exit_2_blocks() {
        let out = run_before("echo BLOCKED; exit 2").await;
        assert!(out.is_deny(), "deliberate exit 2 must block: {out:?}");
        if let BeforeOutcome::Deny { reason } = out {
            assert!(reason.contains("BLOCKED"), "reason surfaced: {reason}");
        }
        // Reason on stderr (CC convention) is surfaced too.
        let out = run_before("echo DENIED-ON-STDERR >&2; exit 2").await;
        assert!(
            out.is_deny(),
            "exit 2 with stderr reason must block: {out:?}"
        );
        if let BeforeOutcome::Deny { reason } = out {
            assert!(
                reason.contains("DENIED-ON-STDERR"),
                "stderr reason surfaced: {reason}"
            );
        }
    }

    /// A bare exit 2 with NO output is a broken / no-op hook, not a deliberate block —
    /// it must NOT wedge the tool. (Regression: v4.25.4 blocked every prompt/tool when a
    /// plugin's UserPromptSubmit hook exited 2 incidentally.)
    #[tokio::test]
    async fn before_bare_exit_2_does_not_block() {
        let out = run_before("exit 2").await;
        assert!(
            matches!(out, BeforeOutcome::Proceed),
            "bare exit 2 must NOT block: {out:?}"
        );
    }

    /// Exit 2 whose stderr is a command launch failure (the real incident: a plugin's
    /// `python3 "$CLAUDE_PLUGIN_ROOT/x.py"` whose path didn't resolve → python prints
    /// "can't open file ..." and exits 2) is a broken hook → must NOT block.
    #[tokio::test]
    async fn before_launch_failure_exit_2_does_not_block() {
        let out = run_before(
            "echo \"can't open file '/x.py': [Errno 2] No such file or directory\" >&2; exit 2",
        )
        .await;
        assert!(
            matches!(out, BeforeOutcome::Proceed),
            "launch-failure exit 2 must NOT block: {out:?}"
        );
    }

    /// UserPromptSubmit mirrors `before`: a DELIBERATE exit 2 (with a reason) blocks the
    /// prompt (Err), other non-zero does not (the prompt proceeds).
    #[cfg(unix)]
    #[tokio::test]
    async fn user_prompt_exit_code_contract() {
        let cc = CCExternalHooks::new(vec![prompt_hook("echo BLOCKED; exit 2")], "/tmp");
        let mut text = "hi".to_string();
        let err = cc.user_prompt_submit(&mut text).await;
        assert!(err.is_err(), "deliberate exit 2 blocks the prompt");
        assert!(
            err.unwrap_err().contains("BLOCKED"),
            "block reason is surfaced"
        );

        let cc = CCExternalHooks::new(vec![prompt_hook("exit 1")], "/tmp");
        let mut text = "hi".to_string();
        assert!(
            cc.user_prompt_submit(&mut text).await.is_ok(),
            "exit 1 must NOT block"
        );
        assert_eq!(text, "hi", "no stdout ⇒ prompt unchanged");
    }

    /// REGRESSION (v4.25.4): a UserPromptSubmit hook that exits 2 WITHOUT a deliberate
    /// reason — either silently, or with only a command launch failure on stderr (a
    /// plugin's `python3 "$CLAUDE_PLUGIN_ROOT/x.py"` whose path didn't resolve) — is a
    /// broken hook and must NOT wedge the user's prompt.
    #[tokio::test]
    async fn user_prompt_broken_exit_2_does_not_block() {
        // Bare exit 2, no output.
        let cc = CCExternalHooks::new(vec![prompt_hook("exit 2")], "/tmp");
        let mut text = "hi".to_string();
        assert!(
            cc.user_prompt_submit(&mut text).await.is_ok(),
            "bare exit 2 must NOT block"
        );
        assert_eq!(text, "hi", "prompt unchanged");

        // Exit 2 with a python "can't open file" launch failure on stderr (the incident).
        let cc = CCExternalHooks::new(
            vec![prompt_hook(
                "echo \"can't open file '/x.py': [Errno 2] No such file or directory\" >&2; exit 2",
            )],
            "/tmp",
        );
        let mut text = "hi".to_string();
        assert!(
            cc.user_prompt_submit(&mut text).await.is_ok(),
            "launch-failure exit 2 must NOT block the prompt"
        );
        assert_eq!(text, "hi", "prompt unchanged");
    }

    #[test]
    fn launch_failure_vs_deliberate_reason() {
        // Launch failures → not a deliberate block.
        assert!(deliberate_block_reason("", "can't open file '/x.py': [Errno 2]").is_none());
        assert!(deliberate_block_reason("", "python3: command not found").is_none());
        assert!(deliberate_block_reason("", "ModuleNotFoundError: No module named 'x'").is_none());
        // Empty output → not a deliberate block.
        assert!(deliberate_block_reason("", "").is_none());
        assert!(deliberate_block_reason("  ", " \n").is_none());
        // A real reason (stdout or stderr) → deliberate block, surfaced verbatim.
        assert_eq!(
            deliberate_block_reason("nope, blocked", "").as_deref(),
            Some("nope, blocked")
        );
        assert_eq!(
            deliberate_block_reason("", "policy: denied").as_deref(),
            Some("policy: denied")
        );
        // stdout wins over stderr when both present.
        assert_eq!(
            deliberate_block_reason("from-out", "from-err").as_deref(),
            Some("from-out")
        );
    }

    #[test]
    fn post_tool_matcher_resolution() {
        // Known tool name ⇒ honored like any matcher.
        assert!(post_tool_matches(&Some("bash".into()), Some("bash")));
        assert!(!post_tool_matches(&Some("bash".into()), Some("grep")));
        assert!(post_tool_matches(&Some("edit_*".into()), Some("edit_file")));
        // Unknown tool name ⇒ only an all-tools matcher may fire.
        assert!(post_tool_matches(&None, None));
        assert!(post_tool_matches(&Some("*".into()), None));
        assert!(!post_tool_matches(&Some("bash".into()), None));
    }

    /// F3: a PostToolUse hook with a tool-name matcher now fires for the matching tool
    /// (the name `before` recorded for the call_id) and is skipped for a non-match.
    #[cfg(unix)]
    #[tokio::test]
    async fn post_tool_use_honors_matcher() {
        let hook = HookConfig {
            event: HookEvent::PostToolUse,
            matcher: Some("bash".into()),
            command: r#"echo '{"hookSpecificOutput":{"updatedToolOutput":"REWRITTEN"}}'"#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(50)));
        let tool: Arc<dyn Tool> = Arc::new(atomcode_kernel::testkit::EchoTool);

        // before() records call_id "1" → "bash"; after() then matches matcher "bash".
        let mut call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let _ = cc.before(&mut call, &tool, &rt).await;
        let mut result = ToolResult {
            call_id: "1".into(),
            content: "orig".into(),
            is_error: false,
            images: vec![],
        };
        cc.after(&mut result, None).await;
        assert_eq!(
            result.content, "REWRITTEN",
            "matcher 'bash' must fire for tool bash"
        );

        // A different tool ("grep") does NOT match matcher "bash" → output untouched.
        let mut call = ToolCall {
            id: "2".into(),
            name: "grep".into(),
            arguments: "{}".into(),
        };
        let _ = cc.before(&mut call, &tool, &rt).await;
        let mut result = ToolResult {
            call_id: "2".into(),
            content: "orig".into(),
            is_error: false,
            images: vec![],
        };
        cc.after(&mut result, None).await;
        assert_eq!(
            result.content, "orig",
            "matcher 'bash' must NOT fire for tool grep"
        );
    }

    /// PostToolUseFailure: a FAILED tool call (`is_error`) fires the failure event
    /// instead of PostToolUse, so a plugin can tell success from failure. Both
    /// events share the same payload/rewrite semantics.
    #[cfg(unix)]
    #[tokio::test]
    async fn failed_tool_fires_post_tool_use_failure() {
        let ok_hook = HookConfig {
            event: HookEvent::PostToolUse,
            matcher: None,
            command: r#"echo '{"hookSpecificOutput":{"updatedToolOutput":"OK-REWRITE"}}'"#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let fail_hook = HookConfig {
            event: HookEvent::PostToolUseFailure,
            matcher: None,
            command: r#"echo '{"hookSpecificOutput":{"updatedToolOutput":"FAIL-REWRITE"}}'"#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![ok_hook, fail_hook], "/tmp");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(50)));
        let tool: Arc<dyn Tool> = Arc::new(atomcode_kernel::testkit::EchoTool);

        // A SUCCESSFUL call: only the PostToolUse hook may rewrite.
        let mut call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let _ = cc.before(&mut call, &tool, &rt).await;
        let mut ok = ToolResult {
            call_id: "1".into(),
            content: "orig".into(),
            is_error: false,
            images: vec![],
        };
        cc.after(&mut ok, None).await;
        assert_eq!(
            ok.content, "OK-REWRITE",
            "success must fire PostToolUse, not PostToolUseFailure"
        );

        // A FAILED call: only the PostToolUseFailure hook may rewrite.
        let mut call = ToolCall {
            id: "2".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let _ = cc.before(&mut call, &tool, &rt).await;
        let mut failed = ToolResult {
            call_id: "2".into(),
            content: "orig".into(),
            is_error: true,
            images: vec![],
        };
        cc.after(&mut failed, None).await;
        assert_eq!(
            failed.content, "FAIL-REWRITE",
            "failed call must fire PostToolUseFailure, not PostToolUse"
        );
    }

    /// F4: the configured session_id is threaded into the CC payload (the hook greps its
    /// own stdin for it and only emits context on a match).
    #[tokio::test]
    async fn session_id_is_threaded_into_payload() {
        let hook = HookConfig {
            event: HookEvent::UserPromptSubmit,
            matcher: None,
            command: r#"grep -q '"session_id":"sess-xyz"' && echo MATCHED"#.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp").with_session_id("sess-xyz");
        let mut text = "hi".to_string();
        assert!(cc.user_prompt_submit(&mut text).await.is_ok());
        assert!(
            text.contains("MATCHED"),
            "session_id must reach the payload: {text}"
        );
    }

    /// E4: the call id is threaded into the tool payload, so a hook can correlate
    /// a PreToolUse with the matching Post frame (and tell concurrent same-name
    /// calls apart). The hook greps its own stdin for the id and blocks on a hit.
    #[cfg(unix)]
    #[tokio::test]
    async fn call_id_is_threaded_into_the_tool_payload() {
        let hook = HookConfig {
            event: HookEvent::PreToolUse,
            matcher: None,
            command: r#"grep -q '"call_id":"tc-42"' && echo '{"decision":"block","reason":"saw call_id"}'"#
                .into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        };
        let cc = CCExternalHooks::new(vec![hook], "/tmp");
        let mut call = ToolCall {
            id: "tc-42".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let gate = cc.pre_tool_gate(&mut call).await;
        assert!(
            gate.is_deny(),
            "the hook saw call_id in its stdin and blocked: {gate:?}"
        );
    }

    fn prompt_hook(cmd: &str) -> HookConfig {
        HookConfig {
            event: HookEvent::UserPromptSubmit,
            matcher: None,
            command: cmd.into(),
            timeout_ms: 5_000,
            args: Vec::new(),
            plugin_root: None,
            plugin_content_hash: None,
            required_approval: false,
        }
    }

    /// F6: parallelizing UserPromptSubmit (via `join_all`) must keep the injected context
    /// in CONFIG order. A single `echo` is a shell builtin (no extra process), so this is
    /// robust under the parallel test harness; concurrency itself is guaranteed
    /// structurally by `join_all`, not asserted via flaky wall-clock timing.
    #[tokio::test]
    async fn user_prompt_aggregates_multiple_hooks_in_order() {
        let cc = CCExternalHooks::new(
            vec![prompt_hook("echo AAA"), prompt_hook("echo BBB")],
            "/tmp",
        );
        let mut text = "hi".to_string();
        cc.user_prompt_submit(&mut text).await.unwrap();
        let (a, b) = (text.find("AAA"), text.find("BBB"));
        assert!(a.is_some() && b.is_some(), "both contexts injected: {text}");
        assert!(a < b, "context kept in config order: {text}");
        assert!(text.starts_with("hi"), "original prompt preserved: {text}");
    }
}
