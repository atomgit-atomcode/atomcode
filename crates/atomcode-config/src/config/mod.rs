pub mod instructions;
pub mod offline;
pub mod prompt_sections;
pub mod provider;
pub mod provider_preset;

use crate::i18n::{t, Msg};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::proxy::{ModelProxyConfig, ProxyConfig};
use provider::{ModelProfileConfig, ProviderAccountConfig, ProviderConfig, ResolvedModelConfig};

/// The `[telemetry]` section of `config.toml`: what the person said about
/// telemetry, `None` where they said nothing.
///
/// The schema is this crate's — it is a section of the file this crate reads.
/// `atomcode-telemetry` takes the two answers (`atomcode_telemetry::config::resolve`)
/// and knows nothing of the file, so neither crate depends on the other.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelemetryConfig {
    pub enabled: Option<bool>,
    pub endpoint: Option<String>,
}

// DEFAULT_SYSTEM_PROMPT removed — single source of truth is now
// config/prompt_sections.rs::UNIFIED_PROMPT (~500 tok).
// Do NOT add prompt rules here. Edit prompt_sections.rs instead.

/// Windows-specific rules appended to the system prompt.
/// Only injected on Windows builds — macOS/Linux never see these.
#[allow(clippy::needless_raw_string_hashes)]
pub const WINDOWS_RULES: &str = r##"\

## WINDOWS PLATFORM RULES:

- Bash runs via cmd.exe, NOT WSL. Use Windows syntax: dir (not ls), where (not which), type (not cat).
- Path separators: use \\ in commands. Example: cd src\\components
- Install tools: use winget, choco, or direct download. NOT apt/brew.
- Check tools: where <tool_name> (not which).
- PowerShell: for complex scripts, use powershell -Command "..."
- Virtual environments: check for Scripts\\ subdirectory (not bin/)"##;

/// macOS-specific rules (minimal — macOS is the primary dev platform).
pub const MACOS_RULES: &str = "";

/// Linux-specific rules.
pub const LINUX_RULES: &str = "";

/// Get platform-specific rules for the current OS.
pub fn platform_rules() -> &'static str {
    if cfg!(target_os = "windows") {
        WINDOWS_RULES
    } else if cfg!(target_os = "macos") {
        MACOS_RULES
    } else {
        LINUX_RULES
    }
}

/// Default-on stdio DAP debugging; optional adapter overrides, no credential payloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DapConfig {
    pub enabled: bool,
    pub adapters: std::collections::BTreeMap<String, DapAdapterConfig>,
}

impl Default for DapConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            adapters: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DapAdapterConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

pub const DEFAULT_REASONING_STOP_RETRIES: u32 = 2;
pub const MAX_REASONING_STOP_RETRIES: u32 = 3;

/// `[coding]` table. Turn-level knobs for the main coding agent. `max_rounds` is
/// the per-turn round cap (the interactive checkpoint threshold); `0` = unbounded.
/// Env `ATOMCODE_TURN_MAX_ROUNDS` overrides this.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CodingConfig {
    /// Opt-in read-only repository architecture evidence; scans only on tool use.
    pub architecture_topology: bool,
    /// Offer a known project check on failure repairs in trusted projects. Default on.
    pub project_check_hint: bool,
    /// Default pre-handoff code review guidance; explicit reviews remain available.
    pub auto_review: bool,
    pub max_rounds: u32,
    pub shell_guard_policy: ShellGuardPolicy,
    /// After how many rounds of the very same tool calls a turn is stopped as a
    /// loop (`repeat-fuse`). Absent: the built-in 6. `0`: never. A round that
    /// waited a minute or more is not counted either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_stop_rounds: Option<u32>,
    /// What happens to a `bash` command still running at its timeout.
    pub bash_timeout_action: BashTimeoutAction,
    /// Automatic retries after a reasoning-only response ends with a stop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_reasoning_continuations: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BashTimeoutAction {
    /// Stop it and report the timeout.
    Kill,
    /// Keep it as a background job, where the host reports a job's completion to
    /// the model; elsewhere (`-p`, one-shot requests) it is stopped all the same.
    /// Default: stopping made models run the same command again from the start.
    #[default]
    Background,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellGuardPolicy {
    /// No extra credential detection — ordinary tool-approval rules apply.
    Off,
    /// Prompt for approval on detected credential access; never terminate the turn.
    /// The retired `recover` value maps here. Default.
    #[default]
    #[serde(alias = "recover")]
    Prompt,
    /// Block credentials in the generic shell; terminate the turn where a retry
    /// through another spelling would be unsafe.
    Strict,
}

/// How aggressively the coding agent should start a structured todo list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TodoEagerness {
    /// Prefer todo tracking only for models known to benefit from a stronger nudge.
    #[default]
    Auto,
    /// Add a high-recency reminder for a new task when no todo list exists.
    Preferred,
    /// Require the first model request for a new task to use `todowrite`.
    Always,
}

/// `[tools.todo]` policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TodoToolConfig {
    pub enabled: bool,
    pub eager: TodoEagerness,
}

impl Default for TodoToolConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            eager: TodoEagerness::Auto,
        }
    }
}

/// `[tools.atomgit]` policy — runtime switch for the AtomGit typed REST tools
/// (`atomgit_repo` / `atomgit_pr` / `atomgit_issue` / `atomgit_api`).
///
/// Default is `enabled: true` so production builds keep exposing the tools without
/// a recompile. The switch is ADDITIVE: old config files without `[tools.atomgit]`
/// parse identically to before.
///
/// NOT covered by this switch (contract behavior, not implementation detail):
/// - AtomGit OAuth login / signed-in state / CodingPlan claim — the login flow
///   lives in `atomcode-auth::oauth` and is decoupled from this coding-assembly
///   gate. Signed-in accounts keep using the OAuth signer for CodingPlan
///   providers, and `/login` / `atomcode login` / TUI `/login` all work under
///   both switch states. Users who want zero AtomGit interaction must
///   additionally `atomcode logout`, avoid setting `ATOMGIT_TOKEN`, and (optionally)
///   use `permissions.deny = ["Bash(curl https://api.atomgit.com*)"]` to block
///   raw REST via `bash`.
/// - `GitPushLabelMiddleware` — post-push `atomcode` label is non-model-facing,
///   occupies no prompt tokens, and disabling it would silently drop labels.
/// - Raw AtomGit REST calls via the `bash` tool — intentionally not gated here;
///   credential exposure risk is covered by `CredentialBashGate` (`$ATOMGIT_TOKEN`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AtomGitToolConfig {
    pub enabled: bool,
    /// Offer the schemas of AtomGit and the other low-frequency built-ins
    /// (scheduled tasks, `debug`, patch files) through builtin_search; false
    /// restores eager loading. Kept under its first name for saved configs.
    pub tool_search: bool,
}

impl Default for AtomGitToolConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tool_search: true,
        }
    }
}

/// Screen preferences from existing configuration files. Only the row-assembled
/// TUI is shipped. `Classic` is retained as an input compatibility value; the CLI
/// reports its retirement and uses the supported screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Screen {
    /// The screen this build opens by default: the row-assembled UI.
    #[default]
    Default,
    /// The screen assembled from plugin rows (`atomcode --tui`).
    Rows,
    /// Retired input value, accepted for existing configuration files only.
    Classic,
}

/// Tool-specific policies. Persisted as `[tools.*]` tables.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolsConfig {
    pub todo: TodoToolConfig,
    pub atomgit: AtomGitToolConfig,
    #[serde(skip_serializing_if = "OutputToolConfig::is_default")]
    pub output: OutputToolConfig,
    #[serde(skip_serializing_if = "McpToolConfig::is_default")]
    pub mcp: McpToolConfig,
    #[serde(skip_serializing_if = "SearchToolConfig::is_default")]
    pub search: SearchToolConfig,
}

/// `[tools.search]` defaults for read-only Glob/Grep discovery. Per-call boolean
/// switches override these values; access permissions remain independent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchToolConfig {
    pub respect_gitignore: bool,
    pub include_hidden: bool,
    pub follow_symlinks: bool,
    /// Clamped to 1..=300 seconds at mounting.
    pub timeout_secs: u64,
    /// Clamped to 1..=1,000,000 visited entries at mounting.
    pub max_entries: usize,
    /// Files Grep reads at once, clamped to 1..=8 at mounting; 1 reads them one
    /// after another.
    pub threads: usize,
}
impl Default for SearchToolConfig {
    fn default() -> Self {
        Self {
            respect_gitignore: true,
            include_hidden: false,
            follow_symlinks: false,
            timeout_secs: 30,
            max_entries: 100_000,
            threads: 8,
        }
    }
}
impl SearchToolConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
    /// Merge a dedicated project search.toml; absence preserves global defaults.
    pub fn with_project_file(&self, path: &Path) -> Result<Self> {
        use std::io::Read;
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(self.clone()),
            Err(e) => anyhow::bail!(t(Msg::ConfigCannotReadProjectSearchConfig {
                path: &path.display().to_string(),
                error: &e.to_string()
            })),
        };
        let mut text = String::new();
        file.take(64 * 1024 + 1)
            .read_to_string(&mut text)
            .map_err(|_| {
                anyhow::anyhow!(t(Msg::ConfigCannotReadProjectSearchConfig2 {
                    path: &path.display().to_string()
                }))
            })?;
        if text.len() > 64 * 1024 {
            anyhow::bail!(t(Msg::ConfigProjectSearchConfigTooLarge {
                path: &path.display().to_string()
            }));
        }
        let overrides: toml::Value = toml::from_str(&text).map_err(|e: toml::de::Error| {
            anyhow::anyhow!(t(Msg::ConfigInvalidProjectSearchConfig {
                path: &path.display().to_string(),
                message: &e.message().to_string()
            }))
        })?;
        let mut merged = serde_json::to_value(self)?;
        let fields = merged.as_object_mut().expect("search options are a table");
        for (key, value) in overrides
            .as_table()
            .ok_or_else(|| anyhow::anyhow!(t(Msg::ConfigProjectSearchConfigTable)))?
        {
            if !fields.contains_key(key) {
                anyhow::bail!(t(Msg::ConfigUnknownProjectSearchSetting {
                    key: &key.to_string()
                }));
            }
            fields.insert(key.clone(), serde_json::to_value(value)?);
        }
        serde_json::from_value(merged).map_err(|_| {
            anyhow::anyhow!(t(Msg::ConfigInvalidProjectSearchSettingType {
                path: &path.display().to_string()
            }))
        })
    }
}

/// How model-facing MCP schemas are offered; transport and approval are unchanged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpToolSearchMode {
    Auto,
    #[default]
    On,
    Off,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpToolConfig {
    pub tool_search: McpToolSearchMode,
}

impl McpToolConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// `[tools.output]` — how an oversized tool result reaches the model.
///
/// A result over `threshold_bytes` is kept whole as an artifact and shown as a
/// head + tail preview that names the range it leaves out; `fetch_output` reads
/// the rest. Unset is the built-in default (50 KiB). Out-of-range values are
/// clamped where they are applied, and `ATOMCODE_TOOL_OUTPUT_THRESHOLD_BYTES`
/// wins — the file is for a deployment that cannot set the process's
/// environment, such as a daemon an editor extension starts.
///
/// ```toml
/// [tools.output]
/// threshold_bytes = 204800
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputToolConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold_bytes: Option<usize>,
}

impl OutputToolConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// Default execution mode for newly constructed coding runtimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DefaultExecutionMode {
    Build,
    Plan,
    AcceptEdits,
    Auto,
}

impl DefaultExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Plan => "plan",
            Self::AcceptEdits => "accept-edits",
            Self::Auto => "auto",
        }
    }
}

/// Human-consent policy for persistent automation management. Execution mode
/// and the permissions of the scheduled task itself are separate decisions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationApproval {
    #[default]
    Always,
    Inherit,
}
impl AutomationApproval {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Inherit => "inherit",
        }
    }
    pub fn is_always(&self) -> bool {
        *self == Self::Always
    }
}

/// `[permissions]` — user-declared pre-authorization for tool calls, so the common
/// commands in a project stop prompting without reaching for the all-or-nothing
/// `--dangerously-skip-permissions`.
///
/// Rules are Claude Code compatible (`Bash(git *)`, `Read(~/.zshrc)`, bare `Bash`,
/// `mcp__server__tool`, `*`); `deny` wins over `allow`, and an `allow` never applies to a
/// call whose arguments reference a sensitive path. See
/// `atomcode_capabilities::tools::permission_rules` for the full matching contract.
///
/// ```toml
/// [permissions]
/// default_mode = "build" # plan / accept-edits / auto
/// allow = ["Bash(git *)", "Bash(cargo test*)", "Read(src/**)"]
/// deny  = ["Bash(rm -rf *)"]
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionsConfig {
    /// Inherit permits schedule mutations without a click only in live Auto mode.
    #[serde(default, skip_serializing_if = "AutomationApproval::is_always")]
    pub automation_approval: AutomationApproval,
    /// Startup mode; terminal mode changes stay temporary, while an explicit
    /// WebUI selection of a non-Auto mode is saved here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<DefaultExecutionMode>,
    /// Calls matching any of these run WITHOUT an approval prompt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Calls matching any of these are blocked outright. Checked before `allow`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
}

impl PermissionsConfig {
    /// No startup mode or rules declared — omit the empty table on save.
    pub fn is_empty(&self) -> bool {
        self.automation_approval.is_always()
            && self.default_mode.is_none()
            && self.allow.is_empty()
            && self.deny.is_empty()
    }
}

impl Default for CodingConfig {
    fn default() -> Self {
        Self {
            architecture_topology: false,
            project_check_hint: true,
            auto_review: true,
            max_rounds: 0,
            shell_guard_policy: ShellGuardPolicy::Prompt,
            repeat_stop_rounds: None,
            bash_timeout_action: BashTimeoutAction::Background,
            max_reasoning_continuations: None,
        }
    }
}

/// /loop command configuration. Persisted as the `[loop_config]` table
/// (NOT `[loop]` — `loop` is a Rust keyword and is rejected by toml_edit).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopConfig {
    /// Hard cap on /loop iterations (both modes) before auto-stop; `0` is unbounded.
    pub max_rounds: u32,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self { max_rounds: 100 }
    }
}

/// `[subagent]` execution policy for delegated agents.
///
/// `max_concurrent` bounds execution while `max_rounds` bounds each delegated
/// conversation. Persistent team roster capacity lives in [`TeamConfig`]. Whether the tools are
/// mounted at all is the driver's `SubagentPolicy` first, then the env gate
/// `ATOMCODE_SUBAGENT` (`0`/`false`/`off` turns them off) — there is no config key
/// for it. The old `enabled`, `initial_turns`, `max_turns` and `timeout_secs` keys
/// were read by nothing and are gone; a file that still has them parses unchanged
/// (see `legacy_dead_keys_still_parse`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubAgentConfig {
    /// Max parallel subagents the `task` tool runs at once (floored to 1). Default 3.
    pub max_concurrent: usize,
    /// Per-subtask model-round high-water mark. Default 0 (unbounded); positive values opt into a budget.
    /// Overridden by `ATOMCODE_SUBAGENT_MAX_ROUNDS` when set.
    pub max_rounds: u32,
    /// Convenience switch for a built-in Codex subagent, editable from `/config`:
    /// `"off"` (default) / `"read-only"` / `"accept-edits"` / `"auto"`. Any level
    /// other than off mounts a `subagent_codex` tool at that permission. For
    /// multiple instances / a model / a timeout / bypass, use `external` instead.
    #[serde(default = "default_subagent_level")]
    pub codex: String,
    /// Convenience switch for a built-in Claude Code subagent (see [`Self::codex`]).
    #[serde(default = "default_subagent_level")]
    pub claude: String,
    /// External-agent subagent instances (`[[subagent.external]]`). Each drives
    /// Claude Code / Codex as a named subagent tool. Empty by default. Merged with
    /// the `codex`/`claude` convenience switches (an explicit entry with the same
    /// name wins).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external: Vec<ExternalSubagentConfig>,
}

/// Default for the `codex`/`claude` convenience switches: off.
fn default_subagent_level() -> String {
    "off".to_string()
}

impl Default for SubAgentConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 3,
            max_rounds: 0,
            codex: default_subagent_level(),
            claude: default_subagent_level(),
            external: Vec::new(),
        }
    }
}

/// `[team]` policy for persistent named agents.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TeamConfig {
    /// Maximum members retained by one lead, including idle members. Default 6.
    pub max_members: usize,
    /// Per-role provider calls per member turn, plus at most one text-only closing call.
    /// An omitted role or zero has no request limit of its own.
    pub role_request_budgets: std::collections::BTreeMap<String, u32>,
}

impl Default for TeamConfig {
    fn default() -> Self {
        Self {
            max_members: 6,
            role_request_budgets: Default::default(),
        }
    }
}

/// One `[[subagent.external]]` entry: a named external coding agent driven as a
/// subagent. Plain config data — string enums are validated/converted in the
/// coding layer (which owns the `SubagentKind` / `PermissionMode` types).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalSubagentConfig {
    /// Instance name, e.g. `"codex-primary"` → tool `subagent_codex_primary`.
    pub name: String,
    /// `"codex"`, `"claude-code"`, `"grok"`, or `"opencode"`.
    pub kind: String,
    /// Optional model override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Default reasoning effort for Codex or Claude Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// `"read-only"` (default) / `"accept-edits"` / `"auto"` / `"bypass"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// Permit the dangerous `bypass` permission mode for this instance.
    #[serde(default)]
    pub allow_dangerous: bool,
    /// Overall run timeout in seconds (`None` → adapter default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Set `false` to keep the profile in config but not mount it.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Recovery policy for an in-process autonomous goal.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalConfig {
    pub recovery: GoalRecoveryConfig,
}
impl GoalConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GoalRecoveryConfig {
    /// Optional additional low-frequency main-provider recovery after short retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_wait: Option<GoalLongWaitConfig>,
    /// Additional main-agent attempts per transient outage; 0 disables them.
    pub max_attempts: u32,
    /// Outage budget includes cooldowns and subsequent requests.
    pub max_elapsed_secs: u64,
    pub base_delay_secs: u64,
    pub max_delay_secs: u64,
    /// Additional tool-free evaluator attempts, independent of main rounds.
    pub evaluator_max_attempts: u32,
    pub evaluator_timeout_secs: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GoalLongWaitConfig {
    pub max_attempts: u32,
    pub max_elapsed_secs: u64,
    pub interval_secs: u64,
}
impl Default for GoalLongWaitConfig {
    fn default() -> Self {
        Self {
            max_attempts: 32,
            max_elapsed_secs: 28_800,
            interval_secs: 900,
        }
    }
}
impl Default for GoalRecoveryConfig {
    fn default() -> Self {
        Self {
            long_wait: None,
            max_attempts: 12,
            max_elapsed_secs: 1800,
            base_delay_secs: 30,
            max_delay_secs: 300,
            evaluator_max_attempts: 3,
            evaluator_timeout_secs: 600,
        }
    }
}

/// Additional trusted skill roots. Relative paths use the runtime working directory;
/// `~` uses the user's home. Existing standard roots keep higher priority.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsConfig {
    pub extra_dirs: Vec<String>,
}

/// Optional absolute prompt budget. Omission preserves window-relative compaction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompactionConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_limit: Option<std::num::NonZeroU32>,
    /// Token budget for the recent turns kept full before old tool results are
    /// stubbed. Lower values stub older output sooner; a value above the
    /// window-relative budget (a quarter of the context window, clamped) is
    /// clamped to it, so this can only make stubbing earlier. Omission keeps
    /// the window-relative default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stub_recent_budget: Option<std::num::NonZeroU32>,
    /// What the first request of a resumed session does about its stored
    /// history: `"off"` says nothing, `"prompt"` (the default) says once that
    /// the context came back heavy, `"auto"` also folds old tool output first —
    /// model-free, so no summary bill. A resumed session's first request rides
    /// the whole stored history at the cold rate; this is the one moment to say
    /// so, or act on it, before that request goes out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_policy: Option<String>,
    /// Model selection id that writes the compaction summaries, so the drain
    /// bill lands on a cheap account instead of the conversation's paid one.
    /// Omission keeps the conversation model, and for a team member or sub-agent
    /// the one it runs on. ADR 0015: a summary model must not be *too* cheap — a
    /// bad title is only ugly, a bad summary makes the main conversation carry
    /// wrong memory from then on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary_model: Option<String>,
}
impl CompactionConfig {
    fn is_default(&self) -> bool {
        self.token_limit.is_none()
            && self.stub_recent_budget.is_none()
            && self.resume_policy.is_none()
            && self.summary_model.is_none()
    }
}

/// Speech input that cannot borrow the phone's recogniser.
///
/// A phone whose only speech engine is private to its keyboard (measured: OPLUS +
/// Baidu IME exposes no `RecognitionService`) has no
/// `ACTION_RECOGNIZE_SPEECH` handler at all, so the transcript has to come from
/// somewhere else. Two routes: a locally installed transcription plugin, or a
/// model provider's audio endpoint. This section configures the second one;
/// omitting it means "use the provider the current model already points at",
/// which is what a single-provider setup wants.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VoiceConfig {
    /// Model selection whose provider sends the audio. Omitted uses the default
    /// model's provider (the same selection the agent talks to).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Transcription model name at that provider. Omitted means `whisper-1` —
    /// the name every OpenAI-compatible endpoint uses for `/audio/transcriptions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl VoiceConfig {
    fn is_default(&self) -> bool {
        self.provider.is_none() && self.model.is_none()
    }

    /// The transcription model to ask for.
    pub fn transcription_model(&self) -> &str {
        self.model
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(DEFAULT_TRANSCRIPTION_MODEL)
    }
}

/// The name OpenAI-compatible `/audio/transcriptions` endpoints answer to.
pub const DEFAULT_TRANSCRIPTION_MODEL: &str = "whisper-1";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WebuiConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

impl WebuiConfig {
    fn is_empty(&self) -> bool {
        self.host.is_none() && self.port.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, skip_serializing_if = "WebuiConfig::is_empty")]
    pub webui: WebuiConfig,
    #[serde(
        default,
        skip_serializing_if = "crate::mode_models::ModeModels::is_empty"
    )]
    pub modes: crate::mode_models::ModeModels,
    #[serde(default, skip_serializing_if = "CompactionConfig::is_default")]
    pub compaction: CompactionConfig,
    /// Where speech-to-text comes from when the phone has no recogniser.
    #[serde(default, skip_serializing_if = "VoiceConfig::is_default")]
    pub voice: VoiceConfig,
    #[serde(default)]
    pub skills: SkillsConfig,
    /// Legacy default selection (a `[providers.*]` key). `#[serde(default)]` so a
    /// pure new-schema config selecting via `default_model` needs neither legacy
    /// field. Superseded by `default_model` (design §14.1).
    #[serde(default)]
    pub default_provider: String,
    /// Optional provider key for /goal evaluator (fast model like Haiku).
    /// Falls back to `default_provider` when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator_provider: Option<String>,
    #[serde(default, skip_serializing_if = "GoalConfig::is_default")]
    pub goal: GoalConfig,
    /// The daemon's default working directory: written by a `/cd` request that
    /// asks for `set_default`, read when the daemon starts (a launch-time
    /// directory, as `atomcode webui` passes, wins over it). The terminal UI
    /// neither reads nor writes it.
    pub default_workdir: Option<String>,
    /// Legacy flattened providers. `#[serde(default)]` so a pure new-schema
    /// config (accounts + models only, no `[providers]`) loads (design §4).
    #[serde(default)]
    pub providers: HashMap<String, ProviderConfig>,
    /// Provider accounts (connection + credential), keyed by account id. New
    /// schema (design §3.2); empty when only legacy `[providers.*]` are used.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub provider_accounts: HashMap<String, ProviderAccountConfig>,
    /// Model profiles (selectable model + limits), keyed by selection id
    /// (recommended `<account>/<model>`). New schema (design §3.3).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub models: HashMap<String, ModelProfileConfig>,
    /// Canonical model selection (new schema, design §14.1). When set it
    /// supersedes `default_provider` for resolution (wired in Task 4). Optional
    /// so legacy configs (`default_provider` only) keep working unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Per-turn datalog settings. Missing from older configs → defaults to
    /// enabled=false, dir="$ATOMCODE_HOME/datalog" (project slug appended underneath).
    ///
    /// `skip_serializing` intentionally suppresses serde's automatic output;
    /// `save()` writes this section manually with explanatory comments and
    /// the resolved default `dir` value so users can see and edit it without
    /// having to know the field names in advance.
    #[serde(default, skip_serializing)]
    pub datalog: DatalogConfig,
    /// Explicit opt-in coding quality checks, independent of approval mode.
    #[serde(default, skip_serializing_if = "QualityConfig::is_default")]
    pub quality: QualityConfig,
    /// Task-finished notifications. Saved manually with help comments so users
    /// can discover the terminal-first strategy and platform fallbacks.
    #[serde(default, skip_serializing)]
    pub notifications: NotificationConfig,
    /// Network behavior shared by every outbound HTTP client.
    #[serde(default, skip_serializing)]
    pub network: NetworkConfig,
    /// When true (default), atomcode polls for new releases every hour
    /// while running and stages any newer version it finds. The stage is
    /// applied on the next startup (see `self_update::apply_pending_upgrade`).
    /// Set to `false` to disable auto-staging entirely; `/upgrade` still
    /// works manually. Missing from older configs → defaults to `true`.
    #[serde(default = "default_true")]
    pub auto_update: bool,
    /// Telemetry configuration. Missing from older configs → defaults to
    /// enabled=None (consent-pending), endpoint=None (use the built-in default).
    /// Uses `#[serde(default)]` because `TelemetryConfig` has its own `Default`
    /// impl that matches the no-section-present semantics.
    #[serde(default, skip_serializing)]
    pub telemetry: TelemetryConfig,
    /// LSP integration configuration.
    #[serde(default)]
    pub lsp: LspConfig,
    /// Dynamic debugging; runtime sessions are never persisted.
    #[serde(default)]
    pub dap: DapConfig,
    /// CUE — AI inline completion (the ghost-text suggestions an IDE shows at
    /// the cursor). Off by default: it spends the user's model quota on every
    /// pause in typing, so it is opt-in.
    #[serde(default)]
    pub cue: CueConfig,
    /// `task` subagent tool policy. Missing from older configs uses the defaults in
    /// [`SubAgentConfig`], including an optional per-subtask round budget (default unbounded).
    #[serde(default)]
    pub subagent: SubAgentConfig,
    /// Persistent team roster policy. This is independent of task execution
    /// concurrency because idle members remain on a team until explicitly stopped.
    #[serde(default)]
    pub team: TeamConfig,
    /// /loop command policy. Missing from older configs → max_rounds=100.
    /// TOML section is `[loop_config]` (bare `loop` is a Rust keyword).
    #[serde(default)]
    pub loop_config: LoopConfig,
    /// `[coding]` turn-level policy. Missing from older configs → max_rounds=0 (unbounded).
    #[serde(default)]
    pub coding: CodingConfig,
    /// Tool-specific behavior. Missing from older configs keeps todo enabled with
    /// model-aware automatic eagerness.
    #[serde(default)]
    pub tools: ToolsConfig,
    /// `[permissions]` allow/deny pre-authorization. Empty in older configs, which
    /// leaves every existing approval gate exactly as it was. Skipped when empty so a
    /// config save does not sprinkle a meaningless `[permissions]` header into every
    /// user's file — the table is opt-in, and an empty one reads as if something is
    /// configured when nothing is.
    #[serde(default, skip_serializing_if = "PermissionsConfig::is_empty")]
    pub permissions: PermissionsConfig,
    /// Provider key (matches a key in `Config.providers`) of a vision-language
    /// model used to preprocess images before forwarding to a non-vision main
    /// provider. When `None` or empty, image preprocessing is disabled — pasted
    /// images either go directly to a vision-capable main provider, or get
    /// degraded to `"[image attached]"` placeholder by the existing path.
    ///
    /// Example value: `"AtomGit-Qwen-Qwen3-VL-32B-Instruct"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_preprocessor_provider: Option<String>,
    /// UI / prompt language override. `None` means auto-detect from the
    /// environment (LC_ALL / LANG / system default). Persisted as the
    /// short key defined by `Locale`'s serde rename (e.g. `"zh_CN"`).
    #[serde(default)]
    pub language: Option<crate::locale::Locale>,
    /// Optional UTF-8 file whose content is appended to the built-in `/init`
    /// instructions. Relative paths resolve from the AtomCode config directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_prompt_file: Option<std::path::PathBuf>,
    /// UI rendering preferences. Currently exposes the light/dark theme
    /// switch driving the TUIX colour palette (markdown headings, code
    /// block syntax highlight, session-name pill). Missing from older
    /// configs → defaults to `dark` (legacy behaviour).
    #[serde(default)]
    pub ui: UiConfig,
    /// Plugin marketplace bootstrap + auto-update behaviour. Missing
    /// from older configs → both knobs default to `true`, matching the
    /// "ship batteries included" UX: first-startup auto-installs the
    /// official `atomcode-plugins-official` marketplace, and an in-place
    /// version upgrade silently `git pull`s every installed marketplace so
    /// plugins track the binary.
    #[serde(default)]
    pub plugin: PluginConfig,
    /// Web search backend. Missing from older configs → defaults to the
    /// `exa` provider (reachable without a VPN, returns LLM-ready result
    /// text). Set `provider = "duckduckgo"` to restore the legacy
    /// HTML-scraping backend.
    #[serde(default)]
    pub web_search: WebSearchConfig,
    /// On Ctrl-C / cancel: `true` (default) ⇒ PRESERVE the partial turn (backfill
    /// dangling tool_calls, inject an interruption marker) so the next message continues
    /// with that context. `false` ⇒ CANCEL = UNDO (the interrupted turn is rolled back).
    /// Missing from config → `true` (preserve). Set `keep_interrupted_context = false`
    /// to restore the legacy undo-on-cancel behaviour.
    #[serde(default = "default_true")]
    pub keep_interrupted_context: bool,
    /// Offline deployment switch (intranet / air-gapped). Default off = online build unchanged.
    #[serde(default)]
    pub offline_mode: offline::OfflineMode,

    /// Environment-level note appended to the OFFLINE ENVIRONMENT persona block:
    /// declares which internal mirrors/registries ARE available (e.g. npm private
    /// registry, Maven internal repo) so the model doesn't over-restrict itself.
    #[serde(default)]
    pub offline_note: Option<String>,

    /// Provider sections that failed strict validation during a *tolerant* load
    /// (see [`Self::parse_disk_content_tolerant`]). Held verbatim as raw TOML so
    /// a later write-back (`/model`, theme change, …) re-emits the user's
    /// malformed `[providers.<name>]` text unchanged instead of silently
    /// dropping it — they can repair it in place later. Never (de)serialized by
    /// serde (`skip`); populated on load and re-emitted by `serialize_for_disk`.
    #[serde(skip)]
    pub quarantined_providers: std::collections::BTreeMap<String, toml::Value>,
}

/// Web search backend configuration. Persisted as the `[web_search]` table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebSearchConfig {
    /// One-time upgrade marker. After migration, explicit provider choices stay pinned.
    #[serde(default)]
    pub auto_default_migrated: bool,
    /// Search backend: `auto` (default, bounded failover across hosted providers),
    /// `exa`, `parallel`, `tavily`, `firecrawl`, `tinyfish`, or legacy `duckduckgo`.
    /// Explicit providers stay pinned. Other provider keys use their corresponding
    /// PARALLEL_API_KEY / TAVILY_API_KEY / FIRECRAWL_API_KEY / TINYFISH_API_KEY env vars.
    #[serde(default = "default_search_provider")]
    pub provider: String,
    /// Optional Exa API key. Also read from the `EXA_API_KEY` env var, which
    /// takes precedence. When unset, Exa runs in its keyless tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

fn default_search_provider() -> String {
    "auto".to_string()
}

impl WebSearchConfig {
    fn migrate_auto_default(&mut self) {
        if !self.auto_default_migrated {
            if self.provider.trim().eq_ignore_ascii_case("exa") {
                self.provider = default_search_provider();
            }
            self.auto_default_migrated = true;
        }
    }

    pub const PROVIDERS: &'static [&'static str] = &[
        "auto",
        "exa",
        "parallel",
        "tavily",
        "firecrawl",
        "tinyfish",
        "duckduckgo",
    ];
}

impl Default for WebSearchConfig {
    fn default() -> Self {
        Self {
            auto_default_migrated: true,
            provider: default_search_provider(),
            api_key: None,
        }
    }
}

/// Plugin / marketplace bootstrap configuration. Persisted as the
/// `[plugin]` table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginConfig {
    /// First-startup behaviour: when true (default), atomcode runs a
    /// one-time `git clone` of the official `atomcode-plugins-official`
    /// marketplace into `$ATOMCODE_HOME/plugins/marketplaces/`. A marker
    /// file (`~/.atomcode/.plugin_bootstrap_v2`) is touched after the
    /// first attempt — set or unset — so the install fires exactly
    /// once per user. A subsequent `/plugin marketplace remove` is
    /// respected; the marker stays in place and the directory is NOT
    /// recreated. To force a re-bootstrap, delete the marker.
    #[serde(default = "default_true")]
    pub auto_install_default_skills: bool,
    /// Per-startup sync: when true (default), every startup runs
    /// `git pull --ff-only` on all installed marketplaces so plugins
    /// stay in sync with the remote. Failures (no network, fast-forward
    /// conflict from local edits) are warned and ignored — never block
    /// startup.
    #[serde(default = "default_true")]
    pub auto_update_marketplaces: bool,
}

impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            auto_install_default_skills: true,
            auto_update_marketplaces: true,
        }
    }
}

fn default_auto_copy_code_blocks() -> bool {
    // OFF by default. Auto-copying every rendered code block silently overwrote
    // the user's clipboard on each reply (issue #699 feedback), so it is opt-in.
    // Explicit `/copy` remains available regardless.
    false
}

fn default_ai_session_naming() -> bool {
    true
}

fn default_terminal_status_glyph() -> bool {
    // ON by default: a colored status dot (🟢 idle / 🟡 busy / 🔴 approval)
    // prefixed to the terminal tab title so the user can tell state without
    // switching windows. Off for terminals that render emoji as tofu boxes
    // (tmux, plain VT, some embedded IDE terminals). Read from ctx.config, so
    // /reload picks up a change.
    true
}

/// Visibility of the full-screen conversation's scrollbar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrollbarMode {
    Auto,
    Always,
    #[default]
    Hidden,
}

/// Terminal UI preferences, persisted as a top-level `[ui]` table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    /// Soft-wrap diff rows in tool results and the /diff reader.
    #[serde(default = "default_true")]
    pub wrap_diff: bool,
    /// A bare `/copy` lists the reply's code blocks and quotes to pick from
    /// when it has any; `false` always copies the whole reply.
    #[serde(default = "default_true")]
    pub copy_picker: bool,
    /// User overrides for composer shortcuts; omitted actions keep defaults.
    #[serde(default)]
    pub keybindings: UiKeybindings,
    /// Colour palette to use for markdown / code-block / chrome
    /// rendering. `dark` keeps the legacy palette (designed for dark
    /// terminals); `light` swaps in darker saturated variants that hit
    /// WCAG AA contrast on `#FFFFFF`. Defaults to `dark` so existing
    /// configs see no behaviour change.
    #[serde(default)]
    pub theme: UiTheme,
    /// Existing screen preference. All values use the row-assembled UI;
    /// `classic` is accepted only as a retired input alias with a CLI notice.
    #[serde(default)]
    pub screen: Screen,
    /// Report the pointer for in-app mouse — click-to-fold a tool call, the copy
    /// menu, drag-select, and wheel-scroll. `false` hands the pointer to the
    /// terminal so PLAIN click-drag does the terminal's OWN selection (spans the
    /// scrollback, copies clean) — at the cost of ALL in-app mouse: no
    /// click-to-fold, no copy menu, and the wheel becomes the terminal's (native
    /// scrollback where the emulator keeps it, otherwise scroll with
    /// PageUp/PageDown). Most people are better off leaving this ON and holding
    /// Shift to drag-select natively when they want to. Read once at startup (like
    /// `theme`); `--no-mouse` overrides it off for one launch, Ctrl+G toggles it
    /// live. Default on locally — except on HarmonyOS, whose terminal reports no
    /// mouse at all (see [`default_mouse`]). Ordinary SSH uses reported mouse
    /// events too, so a wheel cannot be confused with input-history arrows.
    /// Explicit PuTTY/browser terminals prefer native selection at startup;
    /// ATOMCODE_MOUSE=1 opts in there when enabled here. Ctrl+G toggles it live.
    /// In a tmux with `mouse off` it is taken while AtomCode's pane is the only
    /// one showing, and left to the terminal beside other panes.
    #[serde(default = "default_mouse")]
    pub mouse: bool,
    /// Conversation scrollbar visibility in the full-screen UI; read at startup.
    #[serde(default)]
    pub scrollbar: ScrollbarMode,
    /// One tick per prompt at the conversation's right edge: a click jumps to
    /// it, the pointer over it previews the turn. Only where the terminal
    /// reports the mouse and `scrollbar` is `hidden`; read at startup.
    #[serde(default = "default_true")]
    pub turn_rail: bool,
    /// Auto-copy a rendered code block's raw source to the clipboard when the
    /// AI finishes emitting it. OFF by default — it silently overwrote the
    /// user's clipboard on every code-block reply (issue #699 feedback). Env
    /// `ATOMCODE_AUTO_COPY` overrides this when set. Explicit `/copy` is
    /// always available regardless of this setting. Read once at startup (like
    /// `theme`), so a change takes effect on restart, not via `/reload`.
    #[serde(default = "default_auto_copy_code_blocks")]
    pub auto_copy_code_blocks: bool,
    /// AI-generate the session name from the first turn (default on). When
    /// off, the session keeps the truncation name.
    #[serde(default = "default_ai_session_naming")]
    pub ai_session_naming: bool,
    /// Prefix a colored status dot (🟢 idle / 🟡 busy / 🔴 needs-approval) to
    /// the terminal tab/window title. Default on; turn off if your terminal
    /// shows emoji as monochrome tofu boxes.
    #[serde(default = "default_terminal_status_glyph")]
    pub terminal_status_glyph: bool,
    /// On the first launch after an upgrade, one line naming what the release
    /// brought and pointing at `/changelog` (`crate::changelog`). Default on;
    /// off keeps the launch quiet, and `/changelog` still answers.
    #[serde(default = "default_true")]
    pub whats_new: bool,
    /// The holiday decoration on the welcome block and the panel's Status, Usage
    /// and Stats pages: fireworks at New Year, lanterns at Spring Festival. Up on
    /// its own dates only; off keeps the screen plain on those too. Default on.
    #[serde(default = "default_true")]
    pub festive: bool,
    /// When a person has been away from the window for a few minutes, one dim
    /// line saying where things stand and what is next (`※ recap:`). Default on;
    /// off saves the side call it costs and leaves `/recap`.
    #[serde(default = "default_true")]
    pub recap: bool,
    /// When a turn ends with a question to the person, suggest an answer in the empty
    /// input box. Default on; off saves the model request each one costs.
    #[serde(default = "default_true")]
    pub next_prompt_suggestions: bool,
    /// Initial transcript layout budget in rows. Older history is measured
    /// progressively as the reader scrolls up. `None` selects a terminal-aware
    /// default; `Some(0)` disables the budget and lays out the full history.
    /// Whole blocks may exceed the budget. Runtime restores the full native session.
    #[serde(default)]
    pub history_replay_max_rows: Option<usize>,
    /// Whether resumed history replay is bounded. Disabling this keeps the
    /// configured row cap intact so re-enabling restores the previous limit.
    #[serde(default = "default_true")]
    pub truncate_resumed_history: bool,
    /// User-visible brand name shown in i18n strings. Default `"AtomCode"`.
    /// A distribution sets this to its own name (e.g. `"LongCode"`) so i18n
    /// renders its brand without each `Msg` variant gaining a fork branch.
    /// Env `ATOMCODE_BRAND_NAME` overrides when set. Read once at startup,
    /// like `theme`, so a change takes effect on restart.
    #[serde(default = "default_brand_name")]
    pub brand_name: String,
    /// OAuth provider display name shown in login messages. Default
    /// `"AtomGit OAuth"`. A distribution sets this to its own name (e.g.
    /// `"OA OAuth"`) via config or env `ATOMCODE_OAUTH_PROVIDER_NAME`.
    #[serde(default = "default_oauth_provider_name")]
    pub oauth_provider_name: String,
    /// Which key cycles the execution mode (Plan/Build/Auto/AcceptEdits).
    /// Defaults to `shift_tab` on most platforms and `tab` on HarmonyOS
    /// (`target_env = "ohos"`), where terminals cannot deliver Shift+Tab.
    /// See [`ModeSwitchKey`]. Read live on each keypress, so a `/config`
    /// change takes effect immediately.
    #[serde(default)]
    pub mode_switch_key: ModeSwitchKey,
    /// Directories a person marked to come back to, newest first — what `/cd`
    /// offers before it offers anything it found by looking around.
    ///
    /// A list rather than a settings-catalogue entry: the catalogue is one
    /// value per key (a person types it), and this one is written by the
    /// gesture that marks a directory, never by hand.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cd_bookmarks: Vec<String>,
    /// The terminal's status row: which fields, in what order, in what colour.
    #[serde(default, skip_serializing_if = "UiFooter::is_empty")]
    pub footer: UiFooter,
}

/// `[ui.footer]`. Ids and colours are the ones in [`crate::footer`]; the TUI
/// skips one it does not know rather than refusing the whole file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiFooter {
    /// Fields in display order; `None` is the built-in row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<String>>,
    /// Field id (or `separator`) to colour; a field left out keeps its own.
    /// A 256-colour index may be written bare (`clock = 244`): it is what a
    /// person types, and refusing it would refuse the whole file.
    #[serde(
        skip_serializing_if = "std::collections::BTreeMap::is_empty",
        deserialize_with = "footer_colors"
    )]
    pub colors: std::collections::BTreeMap<String, String>,
}

fn footer_colors<'de, D>(
    deserializer: D,
) -> Result<std::collections::BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Text(String),
        Index(i64),
    }
    let written = std::collections::BTreeMap::<String, Written>::deserialize(deserializer)?;
    Ok(written
        .into_iter()
        .map(|(id, color)| {
            let color = match color {
                Written::Text(text) => text,
                Written::Index(index) => index.to_string(),
            };
            (id, color)
        })
        .collect())
}

impl UiFooter {
    pub fn is_empty(&self) -> bool {
        self.segments.is_none() && self.colors.is_empty()
    }
}

/// Shortcut names are interpreted by the terminal driver, not the runtime.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiKeybindings {
    /// None restores shipped bindings; an empty list disables the chords.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newline: Option<Vec<String>>,
    /// Edit the highlighted suggested answer; absent means Ctrl+E. Interpreted by TUI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question_edit: Option<String>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            wrap_diff: true,
            copy_picker: true,
            keybindings: UiKeybindings::default(),
            theme: UiTheme::default(),
            screen: Screen::default(),
            mouse: default_mouse(),
            scrollbar: ScrollbarMode::default(),
            turn_rail: true,
            auto_copy_code_blocks: default_auto_copy_code_blocks(),
            ai_session_naming: default_ai_session_naming(),
            terminal_status_glyph: default_terminal_status_glyph(),
            whats_new: true,
            festive: true,
            recap: true,
            next_prompt_suggestions: true,
            history_replay_max_rows: None,
            truncate_resumed_history: true,
            brand_name: default_brand_name(),
            oauth_provider_name: default_oauth_provider_name(),
            mode_switch_key: ModeSwitchKey::default(),
            cd_bookmarks: Vec::new(),
            footer: UiFooter::default(),
        }
    }
}

/// Which key cycles the execution mode (Plan → Build → Auto → AcceptEdits),
/// the footer mode badge. This is NOT model selection (that is `/model`).
///
/// - `ShiftTab` (default on most platforms): Shift+Tab (or `BackTab`) cycles
///   the mode; plain Tab stays reserved for slash/@/skill completion.
/// - `Tab` (default on HarmonyOS / `target_env = "ohos"`, where the terminal
///   cannot deliver Shift+Tab): plain Tab cycles the mode; completion is
///   accepted with → (inline suggestion) or Enter (menu). `BackTab` and
///   Shift+Tab keep cycling too, so no terminal loses the gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeSwitchKey {
    ShiftTab,
    Tab,
}

/// `[ui] mouse` when the file does not say.
///
/// Off on HarmonyOS (`target_env = "ohos"`): its terminal sends nothing for a
/// wheel, a drag or a click, and stops its own selection when asked to report —
/// so the screen keeps the mouse off there whatever this says
/// (`atomcode_tui::caps::mouse_reported`). The default says the same, so
/// `/config` shows what is in effect rather than `true` over a mouse that is off.
pub fn default_mouse() -> bool {
    !cfg!(target_env = "ohos")
}

impl Default for ModeSwitchKey {
    fn default() -> Self {
        // HarmonyOS terminals don't deliver Shift+Tab, so default that platform
        // to plain Tab; every other platform keeps the Shift+Tab gesture.
        if cfg!(target_env = "ohos") {
            ModeSwitchKey::Tab
        } else {
            ModeSwitchKey::ShiftTab
        }
    }
}

/// Default brand name shown in i18n strings. Upstream keeps `"AtomCode"`;
/// a distribution overrides via config `[ui] brand_name` or env
/// `ATOMCODE_BRAND_NAME`.
fn default_brand_name() -> String {
    "AtomCode".to_string()
}

/// Default OAuth provider display name shown in login messages. Upstream
/// keeps `"AtomGit OAuth"`; a distribution overrides via config
/// `[ui] oauth_provider_name` or env `ATOMCODE_OAUTH_PROVIDER_NAME`.
fn default_oauth_provider_name() -> String {
    "AtomGit OAuth".to_string()
}

/// UI colour palette selector.
///
/// - `Auto` (default): query the terminal's background colour via
///   OSC 11 at startup and pick light or dark accordingly. Terminals
///   that don't respond (macOS Terminal.app, Windows conhost) fall
///   back to dark.
/// - `Dark` / `Light`: skip detection, use the explicit palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiTheme {
    #[default]
    Auto,
    Dark,
    Light,
}

/// Why an attached image can (or cannot) reach a model that will process it —
/// the resolution behind [`Config::can_handle_attached_images`]. Lets the paste
/// gate tell the user WHY it rejected: nothing configured (switch model / set a
/// preprocessor) vs. a preprocessor IS set but its name doesn't resolve (a
/// typo), which the old blanket "未配置" message wrongly reported as absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageAttachSupport {
    /// The active model accepts images, or `vision_preprocessor_provider`
    /// resolves — the image will be handled.
    Supported,
    /// Active model is text-only and no `vision_preprocessor_provider` is set.
    Unconfigured,
    /// `vision_preprocessor_provider` IS set but does not resolve to a real
    /// model-selection id (typo'd / removed name). Carries the offending value.
    PreprocessorUnresolvable(String),
}

impl Config {
    /// True iff attaching an image to the active turn will reach a model
    /// that can process it — either the active provider accepts images
    /// directly, or `vision_preprocessor_provider` points at a real entry
    /// in `providers` that will OCR them before forwarding. Used by the
    /// TUIX Ctrl+V paste gate to decide whether to accept the image or
    /// reject with the "switch to a vision-capable model" hint.
    pub fn can_handle_attached_images(&self) -> bool {
        matches!(self.image_attach_support(), ImageAttachSupport::Supported)
    }

    /// Like [`Self::image_attach_support`], but uses the model that the live
    /// runtime actually selected instead of resolving the persisted default.
    /// Drivers with a runtime-local `/model` / `--provider` override must use
    /// this form or they can accept images for a text-only model (or reject
    /// them for a vision model) based on stale configuration.
    pub fn image_attach_support_for_model(&self, active_model: &str) -> ImageAttachSupport {
        self.image_attach_support_for_selection(None, active_model)
    }

    /// Resolve image support for the exact active selection. Drivers should
    /// prefer this over matching only the wire model name because two accounts
    /// may expose the same model with different explicit capability overrides.
    pub fn image_attach_support_for_selection(
        &self,
        active_selection: Option<&str>,
        active_model: &str,
    ) -> ImageAttachSupport {
        // Prefer the active resolved selection so an explicit profile override
        // reaches the TUI paste gate. Fall back to a unique matching wire model
        // for runtime-local selections, then to the legacy name heuristic.
        let selected = self
            .resolve_model(active_selection)
            .ok()
            .filter(|resolved| resolved.model == active_model)
            .map(|resolved| resolved.supports_vision);
        let matching: Vec<_> = self
            .logical_models()
            .into_values()
            .filter(|model| model.model == active_model)
            .collect();
        let unique = (matching.len() == 1).then(|| {
            matching[0]
                .supports_vision
                .unwrap_or_else(|| crate::util::model_name_suggests_vision(active_model))
        });
        if selected
            .or(unique)
            .unwrap_or_else(|| crate::util::model_name_suggests_vision(active_model))
        {
            return ImageAttachSupport::Supported;
        }
        match self.vision_preprocessor_provider.as_deref() {
            Some(k) if !k.is_empty() => {
                if self.resolve_model(Some(k)).is_ok() {
                    ImageAttachSupport::Supported
                } else {
                    ImageAttachSupport::PreprocessorUnresolvable(k.to_string())
                }
            }
            _ => ImageAttachSupport::Unconfigured,
        }
    }

    /// Resolved reason behind [`Self::can_handle_attached_images`] so the paste
    /// gate can distinguish "nothing configured" from "preprocessor configured
    /// but unresolvable" (a typo) and message accordingly.
    pub fn image_attach_support(&self) -> ImageAttachSupport {
        // Route through the single resolution boundary (§14.1) so both schemas
        // work and the active model matches what the runtime builds.
        let active_model = self
            .resolve_model(None)
            .map(|r| r.model)
            .unwrap_or_default();
        self.image_attach_support_for_model(&active_model)
    }
}

impl Default for Config {
    fn default() -> Self {
        let mut cfg = Self {
            webui: WebuiConfig::default(),
            default_provider: String::new(),
            evaluator_provider: None,
            goal: GoalConfig::default(),
            compaction: CompactionConfig::default(),
            voice: VoiceConfig::default(),
            default_workdir: None,
            providers: HashMap::new(),
            provider_accounts: HashMap::new(),
            models: HashMap::new(),
            default_model: None,
            modes: Default::default(),
            quality: Default::default(),
            datalog: Default::default(),
            notifications: Default::default(),
            network: Default::default(),
            auto_update: true,
            telemetry: Default::default(),
            lsp: Default::default(),
            dap: Default::default(),
            cue: Default::default(),
            subagent: Default::default(),
            team: Default::default(),
            loop_config: Default::default(),
            coding: CodingConfig::default(),
            skills: SkillsConfig::default(),
            tools: ToolsConfig::default(),
            permissions: PermissionsConfig::default(),
            vision_preprocessor_provider: None,
            language: None,
            init_prompt_file: None,
            ui: UiConfig::default(),
            plugin: PluginConfig::default(),
            web_search: WebSearchConfig::default(),
            keep_interrupted_context: true,
            offline_mode: offline::OfflineMode::default(),
            offline_note: None,
            quarantined_providers: std::collections::BTreeMap::new(),
        };
        // Honour env overrides for [ui] display fields even on the default
        // fallback path (no config file / parse failure), so a distribution
        // launched without a config still renders its env-chosen brand.
        // Mirrors apply_env_overrides() used on the parsed path.
        apply_env_overrides(&mut cfg);
        cfg
    }
}

impl Config {
    /// Create a `Config` with `default_provider` set and all other fields at
    /// their defaults. Useful for tests and fallback paths: [`Default`] remains
    /// the single source of truth when fields are added, while callers only
    /// specify the provider name they actually care about.
    pub fn with_default_provider(default_provider: impl Into<String>) -> Self {
        Self {
            default_provider: default_provider.into(),
            ..Default::default()
        }
    }

    /// Validate the new-schema provider accounts and model profiles. Returns a
    /// diagnostic per problem (empty ⇒ valid). Pure — does not mutate. Checks
    /// account endpoint requirements, model→account referential integrity,
    /// context/token limits, and `default_model` resolvability. Mixed-schema
    /// loading (Task 3) uses this to quarantine, rather than fail, bad entries.
    pub fn validate_provider_accounts_and_models(&self) -> Vec<String> {
        let mut diags = Vec::new();
        for (id, account) in &self.provider_accounts {
            if account.provider.trim().is_empty() {
                diags.push(
                    t(Msg::ConfigProviderAccountMissingProvider {
                        id: &id.to_string(),
                    })
                    .into_owned(),
                );
                continue;
            }
            // A preset (or the custom-compatible fallback) without a built-in
            // base URL needs one supplied on the account.
            let preset = provider_preset::preset_or_compatible(&account.provider);
            if preset.default_base_url.is_none() && account.base_url.is_none() {
                diags.push(
                    t(Msg::ConfigProviderAccountUsesWhichDefaultEndpoint {
                        id: &id.to_string(),
                        provider: &account.provider.to_string(),
                    })
                    .into_owned(),
                );
            }
        }
        for (id, model) in &self.models {
            if model.model.trim().is_empty() {
                diags.push(
                    t(Msg::ConfigModelMissingModel {
                        id: &id.to_string(),
                    })
                    .into_owned(),
                );
            }
            if model.account.trim().is_empty() {
                diags.push(
                    t(Msg::ConfigModelMissingAccount {
                        id: &id.to_string(),
                    })
                    .into_owned(),
                );
            } else if !self.provider_accounts.contains_key(&model.account)
                // A model may reference a legacy provider (which projects to a
                // synthetic account of the same id) — that resolves, so accept it.
                && !self.providers.contains_key(&model.account)
            {
                diags.push(
                    t(Msg::ConfigModelReferencesUnknownAccount {
                        id: &id.to_string(),
                        account: &model.account.to_string(),
                    })
                    .into_owned(),
                );
            }
            if model.context_window == 0 {
                diags.push(
                    t(Msg::ConfigModelContextWindow {
                        id: &id.to_string(),
                    })
                    .into_owned(),
                );
            }
            diags.extend(model.effective_window_problem(id));
            if model.max_tokens == Some(0) {
                diags.push(
                    t(Msg::ConfigModelMaxTokens {
                        id: &id.to_string(),
                    })
                    .into_owned(),
                );
            }
        }
        if let Some(sel) = &self.default_model {
            if !self.models.contains_key(sel) {
                diags.push(
                    t(Msg::ConfigDefaultModelMatchAnyModelProfile {
                        sel: &sel.to_string(),
                    })
                    .into_owned(),
                );
            }
        }
        diags
    }

    /// The unified account catalog: real `provider_accounts` plus one synthetic
    /// account projected from each legacy `[providers.*]` (design §5). On an
    /// exact id collision the new-schema account wins; see
    /// [`Self::model_catalog_collisions`] for the diagnostics. Read-only — never
    /// rewrites config.
    pub fn logical_accounts(&self) -> HashMap<String, ProviderAccountConfig> {
        let mut out: HashMap<String, ProviderAccountConfig> = HashMap::new();
        for (name, p) in &self.providers {
            if is_codingplan_provider_name(name)
                && codingplan_shares_group_gateway(p.base_url.as_deref())
            {
                // All CodingPlan flat providers on the canonical shared gateway
                // share one account + OAuth signer; fold them together. Fields
                // are uniform across the group, so the first one seen defines
                // them. Providers on a different per-model gateway keep their
                // own account (see `codingplan_shares_group_gateway`).
                let id = codingplan_group_account_id(&p.provider_type);
                out.entry(id.to_string())
                    .or_insert_with(|| project_legacy_account(p));
            } else if is_codingplan_provider_name(name) {
                // A per-model gateway keeps its own account; the provider key
                // is the composite `{account}-{model}`, so strip the model
                // suffix to recover the account id.
                let id = codingplan_explicit_account_id(name, &p.model);
                out.entry(id).or_insert_with(|| project_legacy_account(p));
            } else {
                out.insert(name.clone(), project_legacy_account(p));
            }
        }
        // New-schema accounts take precedence on an exact id collision.
        for (id, a) in &self.provider_accounts {
            out.insert(id.clone(), a.clone());
        }
        out
    }

    /// Whether an account is owned by the CodingPlan login flow and therefore
    /// read-only in manual provider management.
    pub fn account_is_codingplan_managed(&self, account_id: &str) -> bool {
        if is_codingplan_provider_name(account_id) {
            return true;
        }
        let Some(account) = self.provider_accounts.get(account_id) else {
            return self.providers.get(account_id).is_some_and(|provider| {
                provider
                    .base_url
                    .as_deref()
                    .is_some_and(crate::endpoints::is_codingplan_llm_gateway)
            });
        };
        let preset = provider_preset::preset_or_compatible(&account.provider);
        account
            .base_url
            .as_deref()
            .or(preset.default_base_url)
            .is_some_and(crate::endpoints::is_codingplan_llm_gateway)
    }

    /// Managed status for a concrete model selection, following its owning
    /// account rather than assuming model ids use the `AtomGit-*` convention.
    pub fn selection_is_codingplan_managed(&self, selection_id: &str) -> bool {
        if let Some(model) = self.models.get(selection_id) {
            return self.account_is_codingplan_managed(&model.account);
        }
        is_codingplan_provider_name(selection_id)
            || self.providers.get(selection_id).is_some_and(|provider| {
                provider
                    .base_url
                    .as_deref()
                    .is_some_and(crate::endpoints::is_codingplan_llm_gateway)
            })
    }

    /// The unified model catalog: real `models` plus one synthetic model
    /// projected from each legacy `[providers.*]` (keyed by the legacy provider
    /// name, so `default_provider` maps to the same selection id). New-schema
    /// models win on collision.
    pub fn logical_models(&self) -> HashMap<String, ModelProfileConfig> {
        let mut out: HashMap<String, ModelProfileConfig> = HashMap::new();
        for (name, p) in &self.providers {
            // Model id stays the legacy provider name (so `default_provider`
            // resolves); only the parent account folds for CodingPlan providers
            // on the canonical shared gateway. A per-model gateway keeps its
            // own account id (== provider name) so distinct base URLs survive.
            let account = if is_codingplan_provider_name(name)
                && codingplan_shares_group_gateway(p.base_url.as_deref())
            {
                codingplan_group_account_id(&p.provider_type).to_string()
            } else if is_codingplan_provider_name(name) {
                codingplan_explicit_account_id(name, &p.model)
            } else {
                name.clone()
            };
            let mut model = project_legacy_model(&account, p);
            model.reasoning_effort_levels = effective_reasoning_effort_levels(
                self.selection_is_codingplan_managed(name),
                &model.model,
                model.reasoning_effort_levels.as_deref(),
            );
            out.insert(name.clone(), model);
        }
        for (id, m) in &self.models {
            let mut model = m.clone();
            model.reasoning_effort_levels = effective_reasoning_effort_levels(
                self.account_is_codingplan_managed(&model.account),
                &model.model,
                model.reasoning_effort_levels.as_deref(),
            );
            out.insert(id.clone(), model);
        }
        out
    }

    /// Channel (account) label that disambiguates the active model in compact UI
    /// like the TUI footer — returns `Some(label)` ONLY when the active model's
    /// wire name collides with another configured model (the same rule the webui
    /// model picker uses), and `None` when the name is unique so nothing is shown.
    ///
    /// The label is the owning account's `display_name`, falling back to the
    /// account id — which for a legacy `[providers.*]` entry is the provider name
    /// itself, so both schemas yield a sensible channel name. Returns `None` for
    /// an unknown/empty selection.
    pub fn disambiguating_channel_label(&self, selection: &str) -> Option<String> {
        if selection.is_empty() {
            return None;
        }
        let models = self.logical_models();
        let active = models.get(selection)?;
        // Only disambiguate when the wire model NAME is shared by 2+ configured
        // models (i.e. the bare name alone can't tell the user which channel).
        let shares_name = models.values().filter(|m| m.model == active.model).count() > 1;
        if !shares_name {
            return None;
        }
        let label = self
            .logical_accounts()
            .get(&active.account)
            .and_then(|a| a.display_name.clone())
            .unwrap_or_else(|| active.account.clone());
        (!label.is_empty()).then_some(label)
    }

    /// Diagnostics for exact id collisions between new-schema entries and
    /// legacy provider names (the new-schema entry wins). Visible, not silent.
    pub fn model_catalog_collisions(&self) -> Vec<String> {
        let mut diags = Vec::new();
        for id in self.provider_accounts.keys() {
            if self.providers.contains_key(id) {
                diags.push(
                    t(Msg::ConfigProviderAccountCollidesLegacyProviderSame {
                        id: &id.to_string(),
                    })
                    .into_owned(),
                );
            }
        }
        for id in self.models.keys() {
            if self.providers.contains_key(id) {
                diags.push(
                    t(Msg::ConfigModelCollidesLegacyProviderSameName {
                        id: &id.to_string(),
                    })
                    .into_owned(),
                );
            }
        }
        diags
    }

    /// The effective model selection id: the new `default_model` when set,
    /// otherwise the legacy `default_provider` (which projects to a synthetic
    /// model of the same id). `None` when neither is set. Bridges legacy and new
    /// selection for the single resolution boundary (Task 4).
    pub fn effective_model_selection(&self) -> Option<String> {
        self.default_model.clone().or_else(|| {
            let legacy = self.default_provider.trim();
            (!legacy.is_empty()).then(|| legacy.to_string())
        })
    }

    /// Convert a legacy `[providers.<name>]` into a new-schema account + model
    /// in place (design §5 rule 5/6). Removes the legacy entry. Pure in-memory
    /// mutation; the caller persists it through `ConfigStore` CAS. Errors if the
    /// provider is unknown or the target ids already exist in the new schema.
    pub fn upgrade_legacy_provider(&mut self, name: &str) -> Result<()> {
        let provider = self.providers.get(name).ok_or_else(|| {
            anyhow::anyhow!(t(Msg::ConfigLegacyProviderNotFound {
                name: &name.to_string()
            }))
        })?;
        if self.provider_accounts.contains_key(name) || self.models.contains_key(name) {
            anyhow::bail!(t(Msg::ConfigUpgradeNewSchemaAccountModelAlready {
                name: &name.to_string()
            }));
        }
        let account = project_legacy_account(provider);
        let model = project_legacy_model(name, provider);
        // Note: manual upgrade keeps the model under its own account `name`;
        // CodingPlan grouping happens only via the read-only projection above.
        self.provider_accounts.insert(name.to_string(), account);
        self.models.insert(name.to_string(), model);
        self.providers.remove(name);
        // Keep the active selection pointing at the same model.
        if self.default_provider == name && self.default_model.is_none() {
            self.default_model = Some(name.to_string());
        }
        Ok(())
    }

    /// What it takes to reach an account's endpoint, resolved the way a request
    /// resolves it: the preset's base URL when none is stored, the key with its
    /// environment fallbacks. Covers a legacy `[providers.*]` entry by its id too.
    /// `None` for an id this file does not have.
    pub fn account_endpoint(&self, id: &str) -> Option<AccountEndpoint> {
        if let Some(account) = self.provider_accounts.get(id) {
            let preset = provider_preset::preset_or_compatible(&account.provider);
            return Some(AccountEndpoint {
                provider_type: preset.provider_type.wire().to_string(),
                base_url: account
                    .base_url
                    .clone()
                    .or_else(|| preset.default_base_url.map(str::to_string)),
                api_key: resolve_account_api_key(account, preset),
                user_agent: account.user_agent.clone(),
                headers: account.headers.clone(),
                skip_tls_verify: account.skip_tls_verify,
            });
        }
        let legacy = self.providers.get(id)?;
        Some(AccountEndpoint {
            provider_type: legacy.provider_type.clone(),
            base_url: legacy.base_url.clone(),
            api_key: legacy.resolved_api_key(),
            user_agent: legacy.user_agent.clone(),
            headers: legacy.headers.clone(),
            skip_tls_verify: legacy.skip_tls_verify,
        })
    }

    /// THE single provider/model resolution boundary (design §3.4, §10). Given a
    /// selection id (or `None` for the active [`Self::effective_model_selection`]),
    /// resolve the model profile, its account, the preset, environment API keys,
    /// and legacy projection into one flattened [`ResolvedModelConfig`] that
    /// provider construction consumes. Every consumer (footer, runtime, CLI
    /// overrides, daemon, respawn) must route through this, never re-derive from
    /// raw fields (§14.1). Errors are secret-safe: they name ids/models, never
    /// credentials.
    pub fn resolve_model(&self, selection: Option<&str>) -> Result<ResolvedModelConfig> {
        let selection_id = selection
            .map(str::to_string)
            .or_else(|| self.effective_model_selection())
            .ok_or_else(|| anyhow::anyhow!(t(Msg::ConfigModelSelectedSetDefaultModelDefault)))?;
        let models = self.logical_models();
        let model = models.get(&selection_id).ok_or_else(|| {
            anyhow::anyhow!(t(Msg::ConfigModelNotFound {
                selection_id: &selection_id.to_string()
            }))
        })?;
        let accounts = self.logical_accounts();
        let account = accounts.get(&model.account).ok_or_else(|| {
            anyhow::anyhow!(t(Msg::ConfigModelReferencesUnknownAccount2 {
                selection_id: &selection_id.to_string(),
                account: &model.account.to_string()
            }))
        })?;
        let preset = provider_preset::preset_or_compatible(&account.provider);
        let base_url = account
            .base_url
            .clone()
            .or_else(|| preset.default_base_url.map(str::to_string));
        let api_key = resolve_account_api_key(account, preset);
        if account.disable_api_key_fallback && account.api_key.is_some() && api_key.is_none() {
            return Err(MissingBoundApiKey(model.account.clone()).into());
        }
        Ok(ResolvedModelConfig {
            selection_id,
            account_id: model.account.clone(),
            provider_id: account.provider.clone(),
            provider_type: preset.provider_type.wire().to_string(),
            base_url,
            api_key,
            model: model.model.clone(),
            supports_vision: model
                .supports_vision
                .unwrap_or_else(|| crate::util::model_name_suggests_vision(&model.model)),
            context_window: model.context_window,
            effective_window: model.compaction_budget(),
            max_tokens: model.max_tokens,
            system_prompt: model.system_prompt.clone(),
            user_agent: account.user_agent.clone(),
            headers: account.headers.clone(),
            skip_tls_verify: account.skip_tls_verify,
            thinking_type: model.thinking_type.clone(),
            thinking_keep: model.thinking_keep.clone(),
            reasoning_history: model.reasoning_history.clone(),
            // Clamp the resolved effort to the endpoint's allowed levels so the
            // wire never sends a level the model declares unsupported (covers a
            // hand-edited config, or a stale value left after the level set shrank).
            reasoning_effort: clamp_effort_to_levels(
                model.reasoning_effort.as_deref(),
                model.reasoning_effort_levels.as_deref(),
            ),
            reasoning_effort_levels: model.reasoning_effort_levels.clone(),
            alias: model.alias.clone(),
            desc: model.desc.clone(),
            alias_en: model.alias_en.clone(),
            desc_en: model.desc_en.clone(),
            thinking_enabled: model.thinking_enabled,
            thinking_budget: model.thinking_budget,
            capable_model: model.capable_model,
            retry_max_attempts: model.retry_max_attempts,
            response_header_timeout_secs: model.response_header_timeout_secs,
        })
    }

    /// A legacy-shaped [`ProviderConfig`] view of any selection id — a legacy
    /// `[providers.*]` key OR a new-schema model id (including a folded
    /// CodingPlan model). Consumers that still key off `config.providers`
    /// (the daemon live runtime, `/think`/`/effort`) call this so a new-schema
    /// selection resolves instead of returning `None`.
    ///
    /// Legacy providers are returned verbatim (raw api_key preserved for the
    /// caller's own env expansion); new-schema selections are reconstructed via
    /// [`Self::resolve_model`].
    pub fn provider_config_for_selection(&self, selection_id: &str) -> Option<ProviderConfig> {
        // New-schema entry wins on a colliding id — same precedence as
        // `resolve_model` / `update_selection_reasoning`, so read and write agree.
        if self.models.contains_key(selection_id) {
            return self
                .resolve_model(Some(selection_id))
                .ok()
                .map(|r| r.to_provider_config());
        }
        if let Some(p) = self.providers.get(selection_id) {
            let mut provider = p.clone();
            provider.reasoning_effort_levels = effective_reasoning_effort_levels(
                self.selection_is_codingplan_managed(selection_id),
                &provider.model,
                provider.reasoning_effort_levels.as_deref(),
            );
            provider.reasoning_effort = clamp_effort_to_levels(
                provider.reasoning_effort.as_deref(),
                provider.reasoning_effort_levels.as_deref(),
            );
            return Some(provider);
        }
        self.resolve_model(Some(selection_id))
            .ok()
            .map(|r| r.to_provider_config())
    }

    /// Raw image-capability override for a persisted selection. This preserves
    /// the distinction between Auto (`None`) and an explicit true/false value;
    /// callers needing the effective capability should use [`Self::resolve_model`].
    pub fn model_vision_override(&self, selection_id: &str) -> Option<bool> {
        if let Some(model) = self.models.get(selection_id) {
            return model.supports_vision;
        }
        self.providers
            .get(selection_id)
            .and_then(|provider| provider.supports_vision)
    }

    /// Whether a selection id resolves to any provider/model (legacy or new
    /// schema). Replaces bare `config.providers.contains_key(id)` guards that
    /// would wrongly reject a new-schema selection. Short-circuits on the raw
    /// maps first so the common case avoids materializing the folded catalog.
    pub fn selection_exists(&self, selection_id: &str) -> bool {
        self.providers.contains_key(selection_id)
            || self.models.contains_key(selection_id)
            || self.logical_models().contains_key(selection_id)
    }

    /// Apply a mutation to a selection's thinking/reasoning fields regardless of
    /// which schema stores it: prefer the new-schema `[models.*]` entry, else
    /// the legacy `[providers.*]` entry. Returns `false` when `id` names no
    /// writable target (e.g. a purely projected legacy provider is writable via
    /// `providers`; a folded-only account is not). Used by `/think`, `/effort`,
    /// the daemon reasoning-effort + thinking setters so they work on new-schema
    /// models.
    pub fn update_selection_reasoning(
        &mut self,
        id: &str,
        f: impl FnOnce(ReasoningFieldsMut<'_>),
    ) -> bool {
        if let Some(m) = self.models.get_mut(id) {
            f(ReasoningFieldsMut {
                thinking_enabled: &mut m.thinking_enabled,
                thinking_budget: &mut m.thinking_budget,
                thinking_type: &mut m.thinking_type,
                thinking_keep: &mut m.thinking_keep,
                reasoning_history: &mut m.reasoning_history,
                reasoning_effort: &mut m.reasoning_effort,
            });
            true
        } else if let Some(p) = self.providers.get_mut(id) {
            f(ReasoningFieldsMut {
                thinking_enabled: &mut p.thinking_enabled,
                thinking_budget: &mut p.thinking_budget,
                thinking_type: &mut p.thinking_type,
                thinking_keep: &mut p.thinking_keep,
                reasoning_history: &mut p.reasoning_history,
                reasoning_effort: &mut p.reasoning_effort,
            });
            true
        } else {
            false
        }
    }
}

/// Mutable borrow of the reasoning/thinking fields common to a legacy
/// `ProviderConfig` and a new-schema `ModelProfileConfig`, so callers can toggle
/// them without caring which schema stores the selection. See
/// [`Config::update_selection_reasoning`].
pub struct ReasoningFieldsMut<'a> {
    pub thinking_enabled: &'a mut Option<bool>,
    pub thinking_budget: &'a mut Option<u32>,
    pub thinking_type: &'a mut Option<String>,
    pub thinking_keep: &'a mut Option<String>,
    pub reasoning_history: &'a mut Option<String>,
    pub reasoning_effort: &'a mut Option<String>,
}

/// The account requires its own configured key, which could not be resolved.
#[derive(Debug)]
pub struct MissingBoundApiKey(String);

impl std::fmt::Display for MissingBoundApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::i18n::t(
            crate::i18n::Msg::ConfigAccountHasNoApiKeyValue { id: &self.0 },
        ))
    }
}

impl std::error::Error for MissingBoundApiKey {}

/// See [`Config::account_endpoint`]. `Debug` redacts the key.
#[derive(Clone)]
pub struct AccountEndpoint {
    /// The wire type (`openai`, `responses`, `anthropic`, `deepseek-messages`, `ollama`).
    pub provider_type: String,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub user_agent: Option<String>,
    pub headers: crate::provider_headers::ProviderHeaders,
    pub skip_tls_verify: bool,
}

impl std::fmt::Debug for AccountEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountEndpoint")
            .field("provider_type", &self.provider_type)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Resolve an account's API key with environment fallbacks, mirroring
/// [`ProviderConfig::resolved_api_key`]: an explicit `$VAR`/`${VAR}` expands, a
/// bare env-var name resolves, anything else is a literal; otherwise fall back
/// to the preset's declared env var, then the wire-type env var, then
/// `ATOMCODE_API_KEY`.
fn resolve_account_api_key(
    account: &ProviderAccountConfig,
    preset: &provider_preset::ProviderPreset,
) -> Option<String> {
    if account.disable_api_key_fallback {
        let value = account.api_key.as_deref()?.trim();
        if value.contains('$') {
            let expanded = provider::expand_env_vars(value);
            return (!expanded.trim().is_empty()).then_some(expanded);
        }
        return (!value.is_empty()).then(|| value.to_owned());
    }
    if let Some(raw) = account.api_key.as_deref() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if trimmed.contains('$') {
                let expanded = provider::expand_env_vars(trimmed);
                if !expanded.trim().is_empty() {
                    return Some(expanded);
                }
            } else if let Ok(v) = std::env::var(trimmed) {
                if !v.trim().is_empty() {
                    return Some(v);
                }
            } else {
                return Some(trimmed.to_string());
            }
        }
    }
    let wire_env = match preset.provider_type {
        provider_preset::ProviderType::DeepSeekMessages => "DEEPSEEK_API_KEY",
        provider_preset::ProviderType::Anthropic => "ANTHROPIC_API_KEY",
        provider_preset::ProviderType::Ollama => "OLLAMA_API_KEY",
        provider_preset::ProviderType::OpenAi => "OPENAI_API_KEY",
        provider_preset::ProviderType::Responses => "OPENAI_API_KEY",
    };
    for env in [preset.api_key_env, Some(wire_env), Some("ATOMCODE_API_KEY")]
        .into_iter()
        .flatten()
    {
        if let Ok(v) = std::env::var(env) {
            if !v.trim().is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// Map a legacy `provider_type` wire string to the preset id whose
/// [`provider_preset::ProviderType`] matches, so the projected account resolves
/// to the correct wire protocol. The legacy `base_url` is carried on the account
/// and overrides the preset default, so the choice of preset only fixes the
/// protocol, never the endpoint.
fn legacy_provider_to_preset_id(provider_type: &str) -> &'static str {
    match provider_type {
        "claude" | "anthropic" => "anthropic",
        "deepseek-messages" => "deepseek-messages",
        "ollama" => "ollama",
        // OpenAI Responses API wire — distinct protocol from chat/completions,
        // so it must resolve to the Responses preset, not the generic OpenAI one.
        "responses" => "openai-responses",
        // Preserve the vendor preset for legacy OpenCode Zen entries. Falling
        // through to the generic OpenAI preset would resolve OPENAI_API_KEY
        // instead of OPENCODE_API_KEY even though the wire protocol is the same.
        "opencode" => "opencode",
        _ => "openai",
    }
}

/// The prefix shipped before it became configurable.
///
/// Pinned here rather than in [`crate::endpoints`] on purpose: that module is
/// the one a distribution replaces wholesale to retarget a build, and
/// recognition of already-written `AtomGit-*` keys must survive that regardless
/// of what the replacement says.
const LEGACY_CODINGPLAN_PREFIX: &str = "AtomGit";

/// Whether `name` is `prefix` itself or `prefix-<something>`.
///
/// The separator is what makes a key CodingPlan-managed, so `AtomGitx` and
/// `AtomGit_GLM` are ordinary custom providers.
fn name_matches_prefix(name: &str, prefix: &str) -> bool {
    name == prefix
        || name
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('-'))
}

/// The prefix set to recognise, given the one currently configured.
///
/// Always includes [`LEGACY_CODINGPLAN_PREFIX`]. A config written before the
/// prefix changed still holds `AtomGit-*` keys; if those stopped being
/// recognised they would silently degrade into ordinary custom providers — no
/// plan info, and the next `/login` would leave them behind instead of
/// replacing them. Recognising both means the next login adopts them on its own.
fn prefixes_for(configured: &str) -> Vec<String> {
    if configured == LEGACY_CODINGPLAN_PREFIX {
        vec![configured.to_string()]
    } else {
        vec![configured.to_string(), LEGACY_CODINGPLAN_PREFIX.to_string()]
    }
}

/// Prefixes recognised as CodingPlan-managed, resolved once per process.
fn codingplan_prefixes() -> &'static [String] {
    static PREFIXES: OnceLock<Vec<String>> = OnceLock::new();
    PREFIXES.get_or_init(|| prefixes_for(crate::endpoints::codingplan_provider_prefix()))
}

/// The `[providers.*]` keys the CodingPlan login flow writes: the bare prefix
/// (single model) plus `<prefix>-<sanitized>` (multi-model). They all share one
/// gateway base_url + OAuth signer, so the projection folds them into one
/// synthetic account per wire format rather than one account each.
///
/// Single source of truth — `atomcode-codingplan` and `atomcode-tuix` delegate
/// here instead of re-implementing the prefix rule.
pub fn is_codingplan_provider_name(name: &str) -> bool {
    codingplan_prefixes()
        .iter()
        .any(|prefix| name_matches_prefix(name, prefix))
}

/// The synthetic account id a legacy CodingPlan provider folds into. An account
/// carries exactly one preset (one wire format), so models are grouped by wire
/// format: openai → `<prefix>`, claude → `<prefix>-anthropic`, ollama →
/// `<prefix>-ollama`. Matches the ids the `/login` flow writes into the new
/// schema, so a re-login is a no-op transition. `pub` so `atomcode-codingplan`
/// can label the login report by account.
pub fn codingplan_group_account_id(provider_type: &str) -> &'static str {
    // Cached so this keeps returning `&'static str` and every call site stays
    // unchanged even though the prefix is now resolved at runtime.
    static IDS: OnceLock<(String, String, String)> = OnceLock::new();
    let (openai, anthropic, ollama) = IDS.get_or_init(|| {
        let prefix = crate::endpoints::codingplan_provider_prefix();
        (
            prefix.to_string(),
            format!("{prefix}-anthropic"),
            format!("{prefix}-ollama"),
        )
    });
    match legacy_provider_to_preset_id(provider_type) {
        "anthropic" => anthropic.as_str(),
        "ollama" => ollama.as_str(),
        _ => openai.as_str(),
    }
}

/// The canonical reasoning-effort levels, in the order UIs cycle through them.
/// The single source of truth for the level SET, so the TUI cycle, the
/// `/provider` panel, `/effort`, the daemon, and the webui can never disagree
/// about which levels exist. (`"auto"`/`None` are default values handled
/// separately, not levels.)
pub const REASONING_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Built-in reasoning levels advertised by an official CodingPlan model.
/// `None` means the model has no product-owned restriction and should use its
/// persisted declaration. The API-default state is represented separately by
/// `reasoning_effort = None`, so it does not appear in this level list.
pub fn codingplan_builtin_effort_levels(model: &str) -> Option<Vec<String>> {
    model
        .eq_ignore_ascii_case("deepseek-v4-flash")
        .then(|| vec!["high".to_string(), "max".to_string()])
}

/// Resolve a model's effective level declaration. A `declared` list (persisted
/// from the CodingPlan gateway's `reasoning_effort_levels`, or a custom provider's
/// own config) is AUTHORITATIVE. The client-side [`codingplan_builtin_effort_levels`]
/// table is only a FALLBACK for CodingPlan models on older/production servers that
/// don't advertise the field yet — once the server sends a list, it wins.
pub fn effective_reasoning_effort_levels(
    codingplan_managed: bool,
    model: &str,
    declared: Option<&[String]>,
) -> Option<Vec<String>> {
    // A NON-EMPTY declared list is authoritative. An empty list is "no opinion"
    // (matching `build_codingplan_provider`'s empty→None filter), so it falls through
    // rather than being taken as an authoritative "unrestricted" that would widen a
    // CodingPlan model past its builtin.
    if let Some(levels) = declared.filter(|l| !l.is_empty()) {
        return Some(levels.to_vec());
    }
    if codingplan_managed {
        return codingplan_builtin_effort_levels(model);
    }
    None
}

/// Whether the wire may send a reasoning-effort value: a concrete configured
/// value or an explicit list of known levels. `auto`/default alone do not
/// establish capability. Selectors use `declared_effort_levels` instead.
pub fn endpoint_supports_reasoning_effort(
    reasoning_effort: Option<&str>,
    reasoning_effort_levels: Option<&[String]>,
) -> bool {
    reasoning_effort.is_some_and(|value| {
        REASONING_EFFORT_LEVELS
            .iter()
            .any(|level| value.trim().eq_ignore_ascii_case(level))
    }) || !declared_effort_levels(reasoning_effort_levels).is_empty()
}

/// Switchable levels require an explicit declaration; a default or one fixed value
/// cannot tell us which other levels the endpoint accepts.
pub fn declared_effort_levels(declared: Option<&[String]>) -> Vec<&'static str> {
    let Some(list) = declared else {
        return Vec::new();
    };
    REASONING_EFFORT_LEVELS
        .iter()
        .copied()
        .filter(|level| {
            list.iter()
                .any(|value| value.trim().eq_ignore_ascii_case(level))
        })
        .collect()
}

/// Validation set for concrete configured reasoning-effort values.
/// Selectors must use [`declared_effort_levels`] and never infer support from
/// this function's fallback vocabulary.
///
/// `declared` is the per-endpoint `reasoning_effort_levels` list (from config).
/// `None` or an EMPTY list means "unrestricted" ⇒ every [`REASONING_EFFORT_LEVELS`]
/// level. A non-empty list restricts to exactly the canonical levels it names,
/// matched case-insensitively, always returned in canonical order (not the
/// config's order) and with unknown tokens dropped. So an endpoint that supports
/// `low`/`high`/`max` but not `medium` yields `["low", "high", "max"]`.
pub fn allowed_effort_levels(declared: Option<&[String]>) -> Vec<&'static str> {
    let Some(list) = declared.filter(|l| !l.is_empty()) else {
        return REASONING_EFFORT_LEVELS.to_vec();
    };
    let restricted: Vec<&'static str> = REASONING_EFFORT_LEVELS
        .iter()
        .copied()
        .filter(|level| list.iter().any(|d| d.trim().eq_ignore_ascii_case(level)))
        .collect();
    // A list naming ONLY unknown tokens filters to nothing — treat that as
    // unrestricted (same as an empty list), NOT "zero levels". Otherwise a typo
    // silently hides every level, and the panel's `effort_levels_from_config`
    // (which derives from this) would round-trip the restriction away.
    if restricted.is_empty() {
        REASONING_EFFORT_LEVELS.to_vec()
    } else {
        restricted
    }
}

/// Clamp a persisted `reasoning_effort` VALUE to an endpoint's allowed levels, so
/// the wire (and every display) can never carry a level the endpoint declares
/// unsupported. A concrete level (`low`/`medium`/`high`/`xhigh`/`max`) outside
/// [`allowed_effort_levels`] becomes `None` (the API default); `"auto"` and
/// `None` are default values, not levels, and pass through unchanged. A valid
/// value is returned verbatim (no normalization).
pub fn clamp_effort_to_levels(effort: Option<&str>, declared: Option<&[String]>) -> Option<String> {
    let value = effort?;
    if value.trim().eq_ignore_ascii_case("auto") {
        return Some(value.to_string());
    }
    if allowed_effort_levels(declared)
        .iter()
        .any(|level| level.eq_ignore_ascii_case(value.trim()))
    {
        Some(value.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod codingplan_prefix_tests {
    use super::*;

    #[test]
    fn default_prefix_recognises_exactly_what_it_always_did() {
        assert!(is_codingplan_provider_name("AtomGit"));
        assert!(is_codingplan_provider_name("AtomGit-GLM-5.2"));
        assert!(is_codingplan_provider_name("AtomGit-anthropic"));
        // A name that merely starts with the letters is not a CodingPlan key —
        // the separator is what makes it one.
        assert!(!is_codingplan_provider_name("AtomGitx"));
        assert!(!is_codingplan_provider_name("AtomGit_GLM"));
        assert!(!is_codingplan_provider_name("deepseek"));
        assert!(!is_codingplan_provider_name(""));
    }

    #[test]
    fn account_ids_group_by_wire_format() {
        // The rule under test is the grouping — one account per wire format,
        // all under the configured prefix — not what that prefix happens to
        // say, which a distribution may replace.
        let prefix = crate::endpoints::codingplan_provider_prefix();
        assert_eq!(codingplan_group_account_id("openai"), prefix);
        assert_eq!(
            codingplan_group_account_id("claude"),
            format!("{prefix}-anthropic")
        );
        assert_eq!(
            codingplan_group_account_id("ollama"),
            format!("{prefix}-ollama")
        );
        // Distinct wire formats must never collapse into one account.
        assert_ne!(
            codingplan_group_account_id("openai"),
            codingplan_group_account_id("claude")
        );
    }

    // `codingplan_prefixes` caches the configured prefix once per process, so
    // the override path is covered through the two pure helpers it is built
    // from — the same ones the shipped predicate calls, not copies of them.

    #[test]
    fn an_override_keeps_the_historical_prefix_in_the_set() {
        assert_eq!(prefixes_for("Longyuan"), vec!["Longyuan", "AtomGit"]);
        // No duplicate when the configured prefix already is the historical one.
        assert_eq!(prefixes_for("AtomGit"), vec!["AtomGit"]);
    }

    #[test]
    fn a_key_written_under_either_prefix_is_recognised() {
        for prefix in prefixes_for("Longyuan") {
            assert!(name_matches_prefix(&prefix, &prefix), "{prefix}");
            assert!(
                name_matches_prefix(&format!("{prefix}-GLM-5.2"), &prefix),
                "{prefix}"
            );
        }
        // A config written before the prefix changed must not degrade into an
        // ordinary custom provider.
        assert!(name_matches_prefix("AtomGit-GLM-5.2", "AtomGit"));
        assert!(!name_matches_prefix("deepseek", "Longyuan"));
        assert!(!name_matches_prefix("Longyuanx", "Longyuan"));
    }
}

/// Recover the explicit CodingPlan account id from a composite selection key:
/// the setup writes `{account}-{model}` for providers on a per-model gateway,
/// so stripping the trailing `-{model}` yields the account (`AtomGit-Auto-
/// Gateway-auto` → `AtomGit-Auto-Gateway`). Falls back to the full name when
/// the suffix does not match, keeping the key usable as an account id.
fn codingplan_explicit_account_id(name: &str, model: &str) -> String {
    let suffix = format!("-{model}");
    match name.strip_suffix(&suffix) {
        Some(head) if !head.is_empty() => head.to_string(),
        _ => name.to_string(),
    }
}

/// Whether a legacy CodingPlan provider points at the canonical shared
/// gateway (same origin as `codingplan_llm_base_url`). Only those fold into
/// the single group account; a per-model gateway (e.g. an `auto` route on a
/// different host) keeps its own account so its distinct base URL survives.
/// Strict origin equality — not `is_codingplan_llm_gateway`, whose whitelist
/// deliberately admits sibling gateways that must NOT be folded together.
fn codingplan_shares_group_gateway(base_url: Option<&str>) -> bool {
    let Some(u) = base_url else {
        return true; // no base_url ⇒ historical payload ⇒ shared gateway
    };
    match (
        url::Url::parse(u),
        url::Url::parse(crate::endpoints::codingplan_llm_base_url()),
    ) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => u == crate::endpoints::codingplan_llm_base_url(),
    }
}

/// Project a legacy provider into a synthetic [`ProviderAccountConfig`].
fn project_legacy_account(p: &ProviderConfig) -> ProviderAccountConfig {
    ProviderAccountConfig {
        disable_api_key_fallback: p.api_key_is_resolved,
        provider: legacy_provider_to_preset_id(&p.provider_type).to_string(),
        display_name: None,
        api_key: p.api_key.clone(),
        base_url: p.base_url.clone(),
        user_agent: p.user_agent.clone(),
        headers: p.headers.clone(),
        skip_tls_verify: p.skip_tls_verify,
        enterprise_url: None,
        ephemeral: p.ephemeral,
    }
}

/// Project a legacy provider into a synthetic [`ModelProfileConfig`] belonging to
/// `account_id`. The model's own id (the catalog key) stays the legacy provider
/// name at the call site, so `default_provider` keeps resolving; only the parent
/// account can differ (CodingPlan providers fold into a shared account).
fn project_legacy_model(account_id: &str, p: &ProviderConfig) -> ModelProfileConfig {
    ModelProfileConfig {
        account: account_id.to_string(),
        model: p.model.clone(),
        display_name: None,
        system_prompt: p.system_prompt.clone(),
        supports_vision: p.supports_vision,
        context_window: p.context_window,
        // A legacy `[providers.*]` entry has nowhere to write one; the new-schema
        // `[models.*]` form does. The budget window falls back to the physical one.
        effective_window: None,
        max_tokens: p.max_tokens,
        capable_model: p.capable_model,
        // A legacy `[providers.*]` entry has nowhere to write one; the new-schema
        // `[models.*]` form does.
        note: None,
        thinking_type: p.thinking_type.clone(),
        thinking_keep: p.thinking_keep.clone(),
        reasoning_history: p.reasoning_history.clone(),
        reasoning_effort: p.reasoning_effort.clone(),
        reasoning_effort_levels: p.reasoning_effort_levels.clone(),
        alias: p.alias.clone(),
        desc: p.desc.clone(),
        alias_en: p.alias_en.clone(),
        desc_en: p.desc_en.clone(),
        thinking_enabled: p.thinking_enabled,
        thinking_budget: p.thinking_budget,
        retry_max_attempts: p.retry_max_attempts,
        response_header_timeout_secs: p.response_header_timeout_secs,
        origin: None,
        rank: None,
    }
}

/// Controls the per-turn markdown datalog writer.
///
/// Privacy: datalog files contain the full request body (system prompt, messages,
/// tools). On Unix they are created private (0o700/0o600); Windows has no equivalent
/// create-mode bit, so files inherit the parent directory's ACLs — safe under the
/// default per-user `dir`, but not if `dir` points at a world-readable location on a
/// shared machine. Keep `dir` inside your user profile when enabling this.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatalogConfig {
    /// When false, `DatalogWriter` becomes a no-op and no files are created.
    #[serde(default)]
    pub enabled: bool,
    /// Root directory under which datalog files are written. The per-project
    /// slug (`<basename>-<hash8>`) is always appended underneath, so two
    /// projects never collide. Accepted forms:
    /// - `None` (or omitted) → `~/.atomcode/datalog/` (default)
    /// - Absolute path        → used as-is, not affected by /cd
    /// - `~/...`              → expanded relative to home, not affected by /cd
    /// - Relative path        → resolved against working_dir, follows /cd
    #[serde(default)]
    pub dir: Option<String>,
}

/// Controls long-running task completion notifications.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationConfig {
    /// Master switch for all completion notifications.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Only notify when the turn runs for at least this many seconds.
    #[serde(default = "default_notification_min_duration_secs")]
    pub min_duration_secs: u64,
    /// Try terminal-native notification escape sequences first.
    #[serde(default = "default_true")]
    pub terminal: bool,
    /// Fall back to OS-native notifications when terminal protocols are unavailable.
    #[serde(default = "default_true")]
    pub system: bool,
    /// Emit BEL so terminals can play a sound or request attention.
    #[serde(default = "default_true")]
    pub bell: bool,
    /// Best-effort background-only behavior where the terminal protocol supports it.
    #[serde(default = "default_true")]
    pub background_only: bool,
}

/// Controls workspace-wide outbound network behavior.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NetworkConfig {
    #[serde(default)]
    pub proxy: ProxyConfig,
    /// A separate route for model requests; absent means the same as `proxy`.
    #[serde(default, skip_serializing_if = "ModelProxyConfig::is_unset")]
    pub model_proxy: ModelProxyConfig,
    /// Maximum retries after the initial model request. Native coding shares
    /// this allowance across OPEN, rate-limit and stream recovery; explicit
    /// values override the provider total-attempt setting. `None` uses five
    /// retries (six total attempts), `0` permits only the initial attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_retry_max_attempts: Option<u32>,
}

/// Controls LSP (Language Server Protocol) integration.
///
/// Off by default. 5-7 atomgr datalog (build 942b615): the only `diagnostics`
/// call in a 99-turn session took 33.6s (cold rust-analyzer spin-up) and
/// returned "No diagnostics found", contributing nothing to task completion.
/// LSP is also platform/toolchain-specific (rust-analyzer, gopls, etc.) and
/// pulling those binaries unprompted violates the project's
/// tech-stack-neutrality rule. Users who want it can flip `enabled = true`
/// in their config.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspConfig {
    /// Opt-in private directory of IDE window connection files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ide_discovery_dir: Option<std::path::PathBuf>,
    /// Private connection-file path selecting an IDE window; no token in config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ide_connection_file: Option<std::path::PathBuf>,
    /// Enable locally managed language servers. IDE window binding is independent.
    #[serde(default)]
    pub enabled: bool,
    /// Automatically detect and start language servers from the built-in
    /// registry. Off by default — even when `enabled = true`, users must
    /// explicitly opt in to auto-detect (or list specific `servers`) to
    /// avoid surprising the user with binary spawns.
    #[serde(default)]
    pub auto_detect: bool,
    #[serde(default)]
    pub features: crate::lsp_registry::LspFeatures,
    #[serde(default)]
    pub trace: crate::lsp_registry::LspTrace,
    /// Custom server configurations keyed by file extension.
    #[serde(default)]
    pub servers: std::collections::HashMap<String, crate::lsp_registry::LspServerConfig>,
    /// Time in milliseconds to wait after file sync before reading diagnostics.
    /// LSP servers need time to process notifications and publish diagnostics.
    /// Larger files or slower servers may need higher values.
    #[serde(default = "default_diagnostics_settle_delay_ms")]
    pub diagnostics_settle_delay_ms: u64,
}

fn default_diagnostics_settle_delay_ms() -> u64 {
    150
}

/// `[cue]` — AI inline completion settings.
///
/// CUE is the ghost-text suggestion an IDE shows at the cursor while you
/// type. It is OFF by default because every suggestion spends model quota:
/// a user who did not ask for it should not pay for it.
///
/// The model is chosen separately from the agent's model. A completion wants
/// a FAST model that answers in a few hundred milliseconds, while the agent
/// wants a strong model that can plan — so `model` names a completion model
/// when set, and the agent's own model answers when it is not.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CueConfig {
    /// Whether CUE answers completion requests at all.
    pub enabled: bool,
    /// The model selection that answers completions. Empty = use the agent's
    /// configured default model.
    pub model: String,
    /// How long one completion request may take, in seconds. Clamped to
    /// 1..=120. A suggestion that arrives after the user kept typing is
    /// worse than no suggestion.
    pub timeout_secs: u64,
}

impl Default for CueConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model: String::new(),
            timeout_secs: 10,
        }
    }
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            ide_discovery_dir: None,
            ide_connection_file: None,
            enabled: false,
            auto_detect: false,
            features: Default::default(),
            trace: Default::default(),
            servers: Default::default(),
            diagnostics_settle_delay_ms: default_diagnostics_settle_delay_ms(),
        }
    }
}

/// One-shot migration for users who had atomcode installed before the
/// "LSP off by default" flip (commit 5b07e2a, 2026-05-07). The setup
/// wizard at install time used `LspConfig::default()` which **at that
/// time** was `enabled=true, auto_detect=true, delay=150, servers={}`,
/// and `Config::save()` serialized those literals into
/// `~/.atomcode/config.toml`. Subsequent loads see explicit `enabled=true`
/// and ignore the new in-memory default — old installs keep spawning
/// rust-analyzer / gopls and surface init failures the user never asked
/// for.
///
/// Heuristic: if the on-disk LspConfig matches the OLD wizard-written
/// shape **byte-for-byte** (every field equals its old default), reset
/// to the new default. Any deviation (custom server, non-default delay,
/// auto_detect=false) means the user customised it intentionally —
/// leave alone.
///
/// False-positive risk: a user who manually wrote `enabled=true +
/// auto_detect=true + delay=150 + servers={}` exactly gets silently
/// reset. The shape is identical to the auto-written default, so
/// distinguishing intent is impossible without a schema-version field.
/// Probability is low; failure mode is mild (re-enable explicitly).
fn migrate_legacy_lsp_default(cfg: &mut Config) {
    let looks_auto_written = cfg.lsp.enabled
        && cfg.lsp.auto_detect
        && cfg.lsp.diagnostics_settle_delay_ms == 150
        && cfg.lsp.servers.is_empty()
        && cfg.lsp.ide_connection_file.is_none()
        && cfg.lsp.ide_discovery_dir.is_none()
        && cfg.lsp.features == crate::lsp_registry::LspFeatures::default()
        && cfg.lsp.trace == crate::lsp_registry::LspTrace::Off;
    if looks_auto_written {
        cfg.lsp = LspConfig::default();
    }
}

/// Apply environment overrides for `[ui]` display fields that a distribution
/// sets per-build via env rather than config.toml. Each key overrides only
/// when set AND non-empty, matching `default_home`'s precedence rule.
fn apply_env_overrides(cfg: &mut Config) {
    if let Ok(v) = std::env::var("ATOMCODE_BRAND_NAME") {
        if !v.trim().is_empty() {
            cfg.ui.brand_name = v;
        }
    }
    if let Ok(v) = std::env::var("ATOMCODE_OAUTH_PROVIDER_NAME") {
        if !v.trim().is_empty() {
            cfg.ui.oauth_provider_name = v;
        }
    }
}

/// Compatibility migration for configs written while the ordinary coding-turn
/// default was 200 rounds. Setup/config persistence serialized that default,
/// so changing [`CodingConfig::default`] alone would leave existing installs on
/// the retired cap forever. Treat the exact former default as auto-written and
/// move it to the new unbounded default. Other explicit budgets remain intact.
///
/// As with the LSP default migration above, intent cannot be distinguished
/// without a historical schema-version marker: a user who deliberately chose
/// exactly 200 must set it again after upgrading. `ATOMCODE_TURN_MAX_ROUNDS=200`
/// remains an unambiguous opt-in and is applied after this migration.
fn migrate_legacy_coding_round_default(cfg: &mut Config) {
    if cfg.coding.max_rounds == 200 {
        cfg.coding.max_rounds = 0;
    }
}

fn default_true() -> bool {
    true
}
fn default_notification_min_duration_secs() -> u64 {
    8
}

/// Resolve the effective AI-naming flag from the env override (if any) and the
/// config value. Env values "0"/"false"/"off" (case-insensitive, trimmed) disable;
/// any other env value enables; `None` ⇒ use the config value.
fn ai_session_naming_from_parts(env_val: Option<&str>, config_val: bool) -> bool {
    match env_val {
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        ),
        None => config_val,
    }
}

/// True when AI session naming should run. Env `ATOMCODE_AI_SESSION_NAMING`
/// ("0"/"false"/"off" ⇒ disabled) overrides the config value.
pub fn ai_session_naming_enabled(cfg: &Config) -> bool {
    ai_session_naming_from_parts(
        std::env::var("ATOMCODE_AI_SESSION_NAMING").ok().as_deref(),
        cfg.ui.ai_session_naming,
    )
}

/// Resolve the effective todo switch: env `ATOMCODE_TODO` (0/false/off vs 1/true/on)
/// overrides the config value; absent/empty env → config value.
pub fn todo_enabled_from_env(env: Option<&str>, cfg_value: bool) -> bool {
    match env.map(|s| s.trim().to_ascii_lowercase()) {
        Some(v) if v == "0" || v == "false" || v == "off" => false,
        Some(v) if v == "1" || v == "true" || v == "on" => true,
        _ => cfg_value,
    }
}

/// Resolve the effective AtomGit typed-tools switch: env `ATOMCODE_ATOMGIT`
/// (0/false/off vs 1/true/on) overrides the config value; absent/empty env → config value.
/// Priority semantics are identical to [`todo_enabled_from_env`].
///
/// Called by `atomcode-coding`'s persona gate (`atomgit_tool_switch_enabled_for`)
/// and the `parts.rs` prepare path — both read the SAME resolved value so the tool
/// catalog and the persona guidance block stay in sync (no phantom tool calls).
pub fn atomgit_enabled_from_env(env: Option<&str>, cfg_value: bool) -> bool {
    match env.map(|s| s.trim().to_ascii_lowercase()) {
        Some(v) if v == "0" || v == "false" || v == "off" => false,
        Some(v) if v == "1" || v == "true" || v == "on" => true,
        _ => cfg_value,
    }
}

/// Resolve the effective `request_user_input` tool switch: DEFAULT-ON semantics.
/// Returns `false` only when `env` is `Some("")`/`"0"`/`"false"`/`"off"` (case-insensitive,
/// trimmed).  `None` (unset) or any other value → `true`.
///
/// Opt-out: set `ATOMCODE_REQUEST_USER_INPUT=0` (or `false`/`off`) to disable.
///
/// Called by `atomcode-coding`'s persona gate (`request_user_input_switch_enabled`).
///
/// NOTE: `atomcode-capabilities`' tool-registration gate contains an INTENTIONAL
/// DUPLICATE of this logic — it cannot call this helper because `atomcode-config` is not
/// a dependency of the capabilities `tools` feature layer.  If you change the logic here
/// you MUST mirror the change in
/// `atomcode-capabilities/src/tools/mod.rs` (the `request_user_input_on` block), and
/// vice versa.
pub fn request_user_input_enabled_from_env(env: Option<&str>) -> bool {
    match env.map(|s| s.trim().to_ascii_lowercase()) {
        Some(v) if v == "0" || v == "false" || v == "off" || v.is_empty() => false,
        _ => true, // default ON — unset, or any other value
    }
}

/// The `[datalog] dir` written into a fresh config.toml: `~/<HOME_DIR_NAME>/datalog`.
///
/// A readable spelling of "the user tree's `datalog/`", not a path to expand:
/// the resolver (`atomcode_capabilities::datalog`) recognises this exact value
/// as the default and puts logs under the tree it was handed — so a person who
/// relocated the tree with `ATOMCODE_HOME` still gets them there.
pub fn default_datalog_dir() -> String {
    format!("~/{}/datalog", crate::distribution::HOME_DIR_NAME)
}

impl Default for DatalogConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            // Pre-fill the default root so it round-trips into config.toml on
            // first save — users see exactly where logs go without having to
            // discover that "unset == the user tree's datalog". Resolver still
            // treats this string the same as `None` (project slug appended).
            dir: Some(default_datalog_dir()),
        }
    }
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_duration_secs: default_notification_min_duration_secs(),
            terminal: true,
            system: true,
            bell: true,
            background_only: true,
        }
    }
}

/// Serialize the `[datalog]` section with help comments so users editing
/// config.toml by hand can discover the options without reading the source.
/// `enabled` and `dir` are always emitted as real values — the default `dir`
/// ([`default_datalog_dir`]) is shown explicitly so users see exactly where
/// logs go without having to discover that "unset == default".
fn render_datalog_section(cfg: &DatalogConfig) -> String {
    let mut out = String::new();
    out.push_str("\n# Per-turn datalog. Each turn writes a markdown summary; each LLM\n");
    out.push_str("# round appends its final request to the paired JSONL file.\n");
    out.push_str(
        "# Logs contain raw prompts, responses, tool inputs and tool outputs; protect them\n",
    );
    out.push_str(
        "# as sensitive data. AtomCode creates project directories/files as 0700/0600 on Unix.\n",
    );
    out.push_str("# A per-project subdirectory is always appended under `dir` so multiple\n");
    out.push_str("# projects never share a bucket.\n");
    out.push_str("# - enabled = false        -> disable logging entirely\n");
    out.push_str(&format!(
        "# - dir = \"{}\" -> default (follows ${}, ignores /cd)\n",
        default_datalog_dir(),
        crate::distribution::HOME_ENV,
    ));
    out.push_str("# - dir = \"/abs/path\"      -> absolute, fixed (unaffected by /cd)\n");
    out.push_str("# - dir = \"rel/path\"       -> joined with current working_dir, follows /cd\n");
    out.push_str("[datalog]\n");
    out.push_str(&format!("enabled = {}\n", cfg.enabled));
    let default_dir = default_datalog_dir();
    let dir_value = cfg.dir.as_deref().unwrap_or(&default_dir);
    let escaped = dir_value.replace('\\', "\\\\").replace('"', "\\\"");
    out.push_str(&format!("dir = \"{}\"\n", escaped));
    out
}

/// Re-emit provider tables that failed strict validation on load, verbatim,
/// so a write-back preserves the user's malformed `[providers.<name>]` text
/// rather than silently dropping it (see [`Config::quarantined_providers`]).
/// Rendered through the toml serializer so key quoting round-trips exactly to
/// what the loader reads back.
///
/// All entries are serialized in a SINGLE pass. Emitting them one at a time
/// produced a separate `[providers]` header for every *non-table* value (e.g.
/// `providers.Foo = "bar"`), and two such headers are a duplicate-table TOML
/// error that would corrupt the file on write-back. Serializing the whole map
/// at once groups any scalar entries under one `[providers]` header while each
/// table entry still gets its own `[providers.<name>]`.
fn render_quarantined_providers(
    quarantined: &std::collections::BTreeMap<String, toml::Value>,
) -> String {
    if quarantined.is_empty() {
        return String::new();
    }
    let mut providers = toml::map::Map::new();
    for (name, value) in quarantined {
        providers.insert(name.clone(), value.clone());
    }
    let mut wrapper = toml::map::Map::new();
    wrapper.insert("providers".to_string(), toml::Value::Table(providers));
    // Values we deserialized from disk always re-serialize; if the batch somehow
    // can't, drop it rather than write a corrupt file.
    let Ok(section) = toml::to_string_pretty(&toml::Value::Table(wrapper)) else {
        return String::new();
    };
    let mut out = String::new();
    out.push_str("\n# The provider section(s) below failed validation on load and were\n");
    out.push_str("# kept as-is so nothing you wrote is lost. Fix or delete them; until\n");
    out.push_str("# then they are ignored (see the startup warning for the reason).\n\n");
    out.push_str(section.trim_end());
    out.push('\n');
    out
}

fn render_notifications_section(cfg: &NotificationConfig) -> String {
    let mut out = String::new();
    out.push_str("\n# Long-running task completion notifications.\n");
    out.push_str("# Strategy: terminal-native notifications first (kitty / WezTerm / iTerm2),\n");
    out.push_str(
        "# then OS-native fallback when available (macOS osascript, Linux notify-send).\n",
    );
    out.push_str("# Windows mainly relies on BEL + terminal attention/taskbar flash.\n");
    out.push_str("# `background_only` is best-effort: focus-aware terminal protocols honor it,\n");
    out.push_str("# while some OS fallbacks may still notify even if AtomCode is focused.\n");
    out.push_str("[notifications]\n");
    out.push_str(&format!("enabled = {}\n", cfg.enabled));
    out.push_str(&format!("min_duration_secs = {}\n", cfg.min_duration_secs));
    out.push_str(&format!("terminal = {}\n", cfg.terminal));
    out.push_str(&format!("system = {}\n", cfg.system));
    out.push_str(&format!("bell = {}\n", cfg.bell));
    out.push_str(&format!("background_only = {}\n", cfg.background_only));
    out
}

fn render_network_section(cfg: &NetworkConfig) -> String {
    let mut out = String::new();
    if let Some(retries) = cfg.upstream_retry_max_attempts {
        out.push_str("\n# Retries after the first model request; 0 sends it once.\n");
        out.push_str("[network]\n");
        out.push_str(&format!("upstream_retry_max_attempts = {retries}\n"));
    }
    out.push_str("\n# Network proxy policy shared by all outbound HTTP clients.\n");
    out.push_str("# Modes:\n");
    out.push_str(
        "# - follow_system  -> follow the launch environment / system proxy state (default)\n",
    );
    out.push_str("#   Model requests refresh this state; a refused loopback proxy temporarily goes direct.\n");
    out.push_str(
        "# - default_proxy  -> pin the proxy values below and reuse them on future launches\n",
    );
    out.push_str("# - no_proxy       -> disable proxy resolution entirely\n");
    out.push_str("[network.proxy]\n");
    out.push_str(&format!("mode = \"{}\"\n", cfg.proxy.mode.label()));
    match &cfg.proxy.http {
        Some(v) => out.push_str(&format!("http = \"{}\"\n", escape_toml(v))),
        None => out.push_str("# http = \"http://127.0.0.1:7890\"\n"),
    }
    match &cfg.proxy.https {
        Some(v) => out.push_str(&format!("https = \"{}\"\n", escape_toml(v))),
        None => out.push_str("# https = \"http://127.0.0.1:7890\"\n"),
    }
    match &cfg.proxy.all {
        Some(v) => out.push_str(&format!("all = \"{}\"\n", escape_toml(v))),
        None => out.push_str("# all = \"socks5://127.0.0.1:7890\"\n"),
    }
    match &cfg.proxy.no_proxy {
        Some(v) => out.push_str(&format!("no_proxy = \"{}\"\n", escape_toml(v))),
        None => out.push_str("# no_proxy = \"localhost,127.0.0.1\"\n"),
    }
    out.push_str(
        "\n# Optional: a separate proxy for model requests only. Without it they use the\n",
    );
    out.push_str("# proxy above. Modes: inherit, follow_system, default_proxy, no_proxy.\n");
    let model = &cfg.model_proxy;
    if model.is_unset() {
        out.push_str("# [network.model_proxy]\n");
        out.push_str("# mode = \"default_proxy\"\n");
        out.push_str("# all = \"http://10.0.0.2:7890\"\n");
    } else {
        out.push_str("[network.model_proxy]\n");
        out.push_str(&format!("mode = \"{}\"\n", model.mode().as_str()));
        for (key, value) in [
            ("http", &model.http),
            ("https", &model.https),
            ("all", &model.all),
            ("no_proxy", &model.no_proxy),
        ] {
            if let Some(value) = value {
                out.push_str(&format!("{key} = \"{}\"\n", escape_toml(value)));
            }
        }
    }
    out
}

fn render_telemetry_section(cfg: &TelemetryConfig) -> String {
    if cfg.enabled.is_none() && cfg.endpoint.is_none() {
        return String::new();
    }

    let mut out = String::new();
    out.push_str("\n# Anonymous telemetry. Omit `enabled` for the default enabled behavior.\n");
    out.push_str("# Set `enabled = false` to opt out persistently.\n");
    out.push_str("[telemetry]\n");
    if let Some(enabled) = cfg.enabled {
        out.push_str(&format!("enabled = {}\n", enabled));
    }
    if let Some(endpoint) = cfg.endpoint.as_deref() {
        out.push_str(&format!("endpoint = \"{}\"\n", escape_toml(endpoint)));
    }
    out
}

fn escape_toml(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Render a documentation comment about the layered instruction file system.
/// Always emitted (even on first save) so users discover the feature.
fn render_instructions_section() -> String {
    let mut out = String::new();
    out.push_str("\n# Project instructions — customize AI behavior via Markdown files.\n");
    out.push_str("# AtomCode loads instructions from three levels (low → high priority):\n");
    out.push_str("#\n");
    let home = crate::distribution::HOME_DIR_NAME;
    out.push_str(&format!(
        "#   1. ~/{home}/ATOMCODE.md           (global — your personal defaults)\n"
    ));
    out.push_str(
        "#   2. <project>/.atomcode.md            (project — team-shared, commit to git)\n",
    );
    out.push_str("#      or <project>/ATOMCODE.md\n");
    out.push_str("#      or <project>/AGENTS.md           (AGENTS.md open standard)\n");
    out.push_str("#      or <project>/CLAUDE.md / claude.md (Claude Code compat)\n");
    out.push_str(
        "#   3. <project>/.atomcode.user.md       (user — personal per-project, .gitignore)\n",
    );
    out.push_str("#\n");
    out.push_str("# Higher priority files appear later in the prompt (recency effect).\n");
    out.push_str(
        "# Use /status to see which files are loaded. Use /init to generate a template.\n",
    );
    out.push_str("#\n");
    out.push_str(&format!("# Example ~/{home}/ATOMCODE.md:\n"));
    out.push_str("#   ## Global Preferences\n");
    out.push_str("#   - Reply in Chinese\n");
    out.push_str("#   - Don't add AI co-author tags to commits\n");
    out.push_str("#\n");
    out.push_str("# Example <project>/.atomcode.md:\n");
    out.push_str("#   ## Project Rules\n");
    out.push_str("#   - This is a Rust workspace with 5 crates\n");
    out.push_str("#   - Use anyhow::Result for error handling\n");
    out.push_str("#   - All public APIs must have doc comments\n");
    out
}

fn render_hooks_json_section() -> String {
    let mut out = String::new();
    out.push_str("\n# Lifecycle hooks — configure in separate JSON files:\n");
    let home = crate::distribution::HOME_DIR_NAME;
    out.push_str(&format!("#   ~/{home}/hooks.json       (global hooks)\n"));
    out.push_str("#   <project>/.hooks.json         (project hooks — loaded too, once authorized with `atomcode trust`)\n");
    out.push_str("#\n");
    out.push_str("# Example hooks.json:\n");
    out.push_str("#   {\n");
    out.push_str("#     \"hooks\": {\n");
    out.push_str("#       \"audit-all\": {\n");
    out.push_str("#         \"event\": \"pre_tool_use\",\n");
    out.push_str(&format!(
        "#         \"command\": \"jq -c '{{tool_name, tool_input}}' >> ~/{home}/audit.log\"\n",
    ));
    out.push_str("#       },\n");
    out.push_str("#       \"block-rm\": {\n");
    out.push_str("#         \"event\": \"pre_tool_use\",\n");
    out.push_str("#         \"matcher\": \"bash\",\n");
    out.push_str("#         \"command\": \"your-safety-check.sh\",\n");
    out.push_str("#         \"timeout_ms\": 5000\n");
    out.push_str("#       }\n");
    out.push_str("#     }\n");
    out.push_str("#   }\n");
    out.push_str("#\n");
    out.push_str(
        "# Events (PascalCase or snake_case): PreToolUse, PostToolUse, PostToolUseFailure,\n",
    );
    out.push_str(
        "#   PermissionRequest, SessionStart, SessionEnd, UserPromptSubmit, Stop, StopFailure\n",
    );
    out.push_str("# matcher: tool names, `|`-separated, `*` as a wildcard (e.g. \"Edit|Write\", \"mcp__github__*\")\n");
    out.push_str(
        "# Input: a JSON object on stdin — hook_event_name, session_id, cwd, and tool_name /\n",
    );
    out.push_str("#   tool_input for tool events (Claude Code's hook payload)\n");
    out.push_str("# PreToolUse stdout: {\"action\":\"allow\"} or {\"action\":\"block\",\"reason\":\"...\"},\n");
    out.push_str("#   or Claude Code's {\"hookSpecificOutput\":{\"permissionDecision\":\"allow|deny|ask\"}};\n");
    out.push_str("#   exiting with code 2 and a reason also blocks\n");
    out
}

/// One line for each key of a `[lsp.servers.<ext>]` table nothing reads.
fn lsp_option_warnings(document: &toml::Value) -> Vec<String> {
    let servers = document
        .get("lsp")
        .and_then(|lsp| lsp.get("servers"))
        .and_then(toml::Value::as_table);
    let mut warnings = Vec::new();
    for (extension, server) in servers.into_iter().flatten() {
        // A server that is no table fails the load of the whole file.
        let Some(server) = server.as_table() else {
            continue;
        };
        for (key, meant) in crate::lsp_registry::LspServerConfig::unknown_keys(server) {
            warnings.push(
                t(Msg::ConfigUnknownLspServerOption {
                    extension,
                    key: &key,
                    meant: meant.as_deref(),
                })
                .into_owned(),
            );
        }
    }
    warnings
}

impl Config {
    /// Context window of the active selection, resolved through the single
    /// [`Self::resolve_model`] boundary (§14.1) so the displayed window can never
    /// diverge from what the runtime builds. Falls back to 128_000 when nothing
    /// resolves. For a legacy config this equals the old
    /// `providers[default_provider].context_window` lookup (the legacy provider
    /// projects to a model of the same id), so behavior is unchanged.
    pub fn default_context_window(&self) -> usize {
        self.resolve_model(None)
            .map(|r| r.context_window)
            .unwrap_or(128_000)
    }

    pub fn load(path: &Path) -> Result<Self> {
        Self::load_with_diagnostics(path).map(|(config, _warnings)| config)
    }

    /// Strictly validate every section in a config file.
    ///
    /// Use this at persistence and seed-import boundaries where accepting a
    /// partially valid document would incorrectly bless malformed input.
    pub fn load_strict(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path).with_context(|| {
            t(Msg::ConfigFailedReadConfig {
                path: &path.display().to_string(),
            })
            .into_owned()
        })?;
        Self::parse_disk_content(&content, path)
    }

    /// Load a user-edited config while isolating invalid provider sections.
    ///
    /// The strict [`Self::load_strict`] path remains the validation boundary
    /// for seeds and writes. Interactive startup uses the diagnostics so one
    /// malformed `[providers.<name>]` table cannot silently disappear.
    pub fn load_with_diagnostics(path: &Path) -> Result<(Self, Vec<String>)> {
        // Pricing support was retired after v5.0.7. Clean only those known
        // legacy tables; keep startup readable when the file is read-only.
        let _ = crate::store::ConfigStore::new(path).remove_legacy_pricing();
        let _ = crate::store::ConfigStore::new(path).migrate_web_search_default();
        let content = std::fs::read_to_string(path).with_context(|| {
            t(Msg::ConfigFailedReadConfig {
                path: &path.display().to_string(),
            })
            .into_owned()
        })?;
        let (config, mut warnings) = Self::parse_disk_content_tolerant(&content, path)?;
        warnings.extend(crate::tls::ca_bundle_problem());
        Ok((config, warnings))
    }

    /// What `[lsp.servers.*]` of the file at `path` says that nothing reads, as
    /// [`Self::load_with_diagnostics`] tells it. Only reads: nothing when the
    /// file cannot be, which the load itself reports.
    pub fn lsp_option_warnings(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|content| toml::from_str(&content).ok())
            .map(|document| lsp_option_warnings(&document))
            .unwrap_or_default()
    }

    pub(crate) fn parse_disk_content(content: &str, path: &Path) -> Result<Self> {
        let mut config: Config = toml::from_str(content)
            .map_err(|e: toml::de::Error| anyhow::anyhow!("{}", e.message()))
            .with_context(|| {
                t(Msg::ConfigFailedParseConfig {
                    path: &path.display().to_string(),
                })
                .into_owned()
            })?;
        migrate_legacy_lsp_default(&mut config);
        migrate_legacy_coding_round_default(&mut config);
        config.web_search.migrate_auto_default();
        apply_env_overrides(&mut config);
        Ok(config)
    }

    pub(crate) fn parse_disk_content_tolerant(
        content: &str,
        path: &Path,
    ) -> Result<(Self, Vec<String>)> {
        let mut document: toml::Value = toml::from_str(content)
            .map_err(|e: toml::de::Error| anyhow::anyhow!("{}", e.message()))
            .with_context(|| {
                t(Msg::ConfigFailedParseConfig {
                    path: &path.display().to_string(),
                })
                .into_owned()
            })?;
        let mut warnings = Vec::new();
        let mut quarantined: std::collections::BTreeMap<String, toml::Value> =
            std::collections::BTreeMap::new();

        if let Some(providers) = document
            .get_mut("providers")
            .and_then(toml::Value::as_table_mut)
        {
            let names: Vec<String> = providers.keys().cloned().collect();
            for name in names {
                let Some(value) = providers.get(&name).cloned() else {
                    continue;
                };
                // Validate against a clone so the original raw value survives to
                // be quarantined verbatim on the error path.
                if let Err(error) = value.clone().try_into::<ProviderConfig>() {
                    providers.remove(&name);
                    warnings.push(
                        t(Msg::ConfigProvidersIgnored {
                            name: &name.to_string(),
                            error: &error.to_string(),
                        })
                        .into_owned(),
                    );
                    quarantined.insert(name, value);
                }
            }
        }

        warnings.extend(lsp_option_warnings(&document));

        let mut config: Config = document.try_into().with_context(|| {
            t(Msg::ConfigFailedParseConfig {
                path: &path.display().to_string(),
            })
            .into_owned()
        })?;
        config.quarantined_providers = quarantined;
        migrate_legacy_lsp_default(&mut config);
        migrate_legacy_coding_round_default(&mut config);
        config.web_search.migrate_auto_default();
        apply_env_overrides(&mut config);
        if config
            .quarantined_providers
            .contains_key(&config.default_provider)
        {
            let unavailable = config.default_provider.clone();
            if let Some(fallback) = config.providers.keys().min().cloned() {
                config.default_provider = fallback.clone();
                warnings.push(
                    t(Msg::ConfigDefaultProviderUnavailableUsing {
                        unavailable: &unavailable.to_string(),
                        fallback: &fallback.to_string(),
                    })
                    .into_owned(),
                );
            } else {
                warnings.push(
                    t(Msg::ConfigDefaultProviderUnavailableValidProvidersRemain {
                        unavailable: &unavailable.to_string(),
                    })
                    .into_owned(),
                );
            }
        }
        Ok((config, warnings))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::store::ConfigStore::new(path).replace(self)?;
        Ok(())
    }

    pub(crate) fn serialize_for_disk(&self, disk: Option<&Config>) -> Result<String> {
        // Filter out ephemeral providers (e.g. OAuth /login) — they live in memory only.
        let mut persistent = self.clone();
        persistent.providers.retain(|_, v| !v.ephemeral);
        // Same for ephemeral provider accounts (their api_key is runtime-only),
        // and drop any model profile that would be orphaned by that removal so
        // the saved file never references a stripped account.
        let ephemeral_accounts: std::collections::HashSet<String> = self
            .provider_accounts
            .iter()
            .filter(|(_, a)| a.ephemeral)
            .map(|(k, _)| k.clone())
            .collect();
        persistent.provider_accounts.retain(|_, a| !a.ephemeral);
        persistent
            .models
            .retain(|_, m| !ephemeral_accounts.contains(&m.account));
        // If `default_model` pointed at a now-stripped ephemeral model, don't
        // persist a dangling selection — restore the disk value if we have one,
        // else clear it so `resolve_model(None)` falls back cleanly.
        if let Some(sel) = persistent.default_model.clone() {
            if !persistent.models.contains_key(&sel) && !persistent.providers.contains_key(&sel) {
                persistent.default_model = disk.and_then(|d| d.default_model.clone());
            }
        }
        // If default_provider is ephemeral, don't change the saved default
        if !self
            .providers
            .get(&self.default_provider)
            .map(|p| !p.ephemeral)
            .unwrap_or(true)
        {
            // Restore original default from disk if possible
            if let Some(disk) = disk {
                persistent.default_provider = disk.default_provider.clone();
            }
        }
        let mut content = toml::to_string_pretty(&persistent)?;
        content.push_str(&render_datalog_section(&self.datalog));
        content.push_str(&render_notifications_section(&self.notifications));
        content.push_str(&render_network_section(&self.network));
        content.push_str(&render_telemetry_section(&self.telemetry));
        content.push_str(&render_instructions_section());
        content.push_str(&render_hooks_json_section());
        content.push_str(&render_quarantined_providers(&self.quarantined_providers));
        Ok(content)
    }

    /// The active provider resolved to a legacy-shaped [`ProviderConfig`], via
    /// the unified catalog so a new-schema / folded-CodingPlan selection resolves
    /// (its id no longer lives in `config.providers`). Falls back to the first
    /// catalog model when the selection is empty or dangling, so the TUI still
    /// boots and the user can self-correct via `/provider`.
    pub fn active_provider(&self, override_name: Option<&str>) -> Result<ProviderConfig> {
        let selection = override_name
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.effective_model_selection());
        let first_catalog = || {
            let mut ids: Vec<String> = self.logical_models().into_keys().collect();
            ids.sort();
            ids.into_iter().next()
        };
        let name = selection
            .filter(|s| self.selection_exists(s))
            .or_else(first_catalog)
            .ok_or_else(|| anyhow::anyhow!(t(Msg::ConfigProvidersConfiguredRunLoginProvider)))?;
        self.provider_config_for_selection(&name)
            .ok_or_else(|| anyhow::anyhow!(t(Msg::ConfigProvidersConfiguredRunLoginProvider)))
    }

    /// Resolve the atomcode config dir. Pure function for testability —
    /// `config_dir()` is a thin wrapper that injects real env + real home.
    ///
    /// `pub(crate)` so [`crate::distribution`] can assert that what
    /// `bootstrap_home` materialises is byte-identical to this fallback.
    pub(crate) fn resolve_config_dir(
        env_atomcode_home: Option<String>,
        home: Option<PathBuf>,
    ) -> PathBuf {
        if let Some(p) = env_atomcode_home {
            return PathBuf::from(p);
        }
        home.unwrap_or_else(|| PathBuf::from("."))
            .join(crate::distribution::HOME_DIR_NAME)
    }

    pub fn config_dir() -> PathBuf {
        Self::resolve_config_dir(
            std::env::var(crate::distribution::HOME_ENV)
                .ok()
                .filter(|s| !s.is_empty()),
            crate::util::real_home_dir(),
        )
    }

    pub fn default_path() -> PathBuf {
        Self::config_dir().join("config.toml")
    }

    /// FIRST-RUN ONLY config seed for offline / managed deploys (e.g. a government
    /// intranet that ships a bundled `atomcode-default-config.toml` next to the
    /// binary and points `--seed-config` / `ATOMCODE_SEED_CONFIG` at it).
    ///
    /// If `config_path` does NOT yet exist and `seed_source` is a readable, parseable
    /// config, copy it into place so the very first launch is already configured (no
    /// per-machine setup). The user then owns that writable copy — this NEVER
    /// overwrites an existing config, so the launcher can pass the flag unconditionally.
    ///
    /// Every failure mode is non-fatal and returned (not panicked / logged here) so the
    /// caller can warn and fall back to normal onboarding — a bad seed must never block
    /// startup. The raw file is copied verbatim (comments/formatting preserved), only
    /// after `Config::load` confirms it parses.
    pub fn seed_user_config(config_path: &Path, seed_source: Option<&Path>) -> SeedOutcome {
        if config_path.exists() {
            return SeedOutcome::AlreadyConfigured;
        }
        let Some(src) = seed_source else {
            return SeedOutcome::NoSource;
        };
        // Validate by loading (read + toml parse + migrations) before adopting, so a
        // malformed seed can't wedge the user into a broken config.
        let seed = match Config::load_strict(src) {
            Ok(c) => c,
            Err(e) => return SeedOutcome::Invalid(e.to_string()),
        };
        // Parse-valid is not enough: a seed whose `default_provider` is empty or
        // doesn't name a real `[providers.*]` entry (an easy IT typo) would copy in
        // fine, then launch the user into a config that EXISTS but has no working
        // provider — and because it exists, onboarding won't fire, so there's no
        // recovery hint. Reject it here so we fall back to onboarding instead.
        if seed.default_provider.is_empty() {
            return SeedOutcome::Invalid("seed config has no default_provider set".to_string());
        }
        if !seed.providers.contains_key(&seed.default_provider) {
            return SeedOutcome::Invalid(
                t(Msg::ConfigSeedConfigDefaultProviderMatchAny {
                    default_provider: &seed.default_provider.to_string(),
                })
                .into_owned(),
            );
        }
        if let Some(parent) = config_path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return SeedOutcome::IoError(e.to_string());
            }
        }
        if let Err(e) = std::fs::copy(src, config_path) {
            return SeedOutcome::IoError(e.to_string());
        }
        SeedOutcome::Seeded
    }
}

/// Result of [`Config::seed_user_config`]. Only `Seeded` changed anything on disk.
#[derive(Debug, PartialEq, Eq)]
pub enum SeedOutcome {
    /// Copied the seed into `config_path`.
    Seeded,
    /// The user already had a config — left untouched (the common steady-state case).
    AlreadyConfigured,
    /// No `--seed-config` / `ATOMCODE_SEED_CONFIG` provided (the default for normal builds).
    NoSource,
    /// Seed file was unreadable or not a valid config — skipped, keep onboarding.
    Invalid(String),
    /// Filesystem error creating/writing the target — skipped, keep onboarding.
    IoError(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_skill_directories_roundtrip_and_default_to_empty() {
        let old: Config = toml::from_str("default_provider = 'test'").unwrap();
        assert!(old.skills.extra_dirs.is_empty());
        let mut config = old;
        config.skills.extra_dirs = vec!["~/.other/skills".into(), r"C:\Users\person\skills".into()];
        let rendered = toml::to_string_pretty(&config).unwrap();
        let restored: Config = toml::from_str(&rendered).unwrap();
        assert_eq!(restored.skills, config.skills);
    }

    /// Which screen opens is a setting, and a config that does not mention it
    /// keeps this build's default — an upgrade must not move anyone's screen
    /// (`docs/tui-replaces-tuix-plan.md` M6.2).
    #[test]
    fn the_screen_is_a_setting_and_a_config_that_says_nothing_keeps_the_default() {
        let silent: Config = toml::from_str("").unwrap();
        assert_eq!(silent.ui.screen, Screen::Default);

        let chosen: Config = toml::from_str("[ui]\nscreen = \"rows\"\n").unwrap();
        assert_eq!(chosen.ui.screen, Screen::Rows);
        let back: Config = toml::from_str("[ui]\nscreen = \"classic\"\n").unwrap();
        assert_eq!(back.ui.screen, Screen::Classic);

        // And a `[ui]` about something else does not drag the screen with it.
        let other: Config = toml::from_str("[ui]\ntheme = \"dark\"\n").unwrap();
        assert_eq!(other.ui.screen, Screen::Default);
    }

    #[test]
    fn subagent_external_entries_deserialize_with_defaults() {
        let toml = r#"
[subagent]

[[subagent.external]]
name = "codex-primary"
kind = "codex"
permission = "accept-edits"
model = "gpt-5-codex"
reasoning_effort = "high"

[[subagent.external]]
name = "claude-review"
kind = "claude-code"
"#;
        let cfg: Config = toml::from_str(toml).unwrap();
        assert_eq!(cfg.subagent.external.len(), 2);
        let a = &cfg.subagent.external[0];
        assert_eq!(a.name, "codex-primary");
        assert_eq!(a.kind, "codex");
        assert_eq!(a.permission.as_deref(), Some("accept-edits"));
        assert_eq!(a.model.as_deref(), Some("gpt-5-codex"));
        assert!(!a.allow_dangerous, "defaults to fail-closed");
        assert!(a.enabled, "defaults enabled");
        assert!(a.timeout_secs.is_none());
        assert_eq!(a.reasoning_effort.as_deref(), Some("high"));
        let b = &cfg.subagent.external[1];
        assert_eq!(b.kind, "claude-code");
        assert!(b.reasoning_effort.is_none());
        assert_eq!(
            b.permission, None,
            "absent permission stays None (→ read-only downstream)"
        );
    }

    #[test]
    fn subagent_external_absent_is_empty() {
        let cfg: Config = toml::from_str("").unwrap();
        assert!(cfg.subagent.external.is_empty());
    }

    #[test]
    fn subagent_codex_claude_switches_default_off_and_deserialize() {
        // Absent → "off" (the /config convenience switches).
        let cfg: Config = toml::from_str("").unwrap();
        assert_eq!(cfg.subagent.codex, "off");
        assert_eq!(cfg.subagent.claude, "off");
        // Explicit levels round-trip.
        let cfg: Config =
            toml::from_str("[subagent]\ncodex = \"read-only\"\nclaude = \"accept-edits\"\n")
                .unwrap();
        assert_eq!(cfg.subagent.codex, "read-only");
        assert_eq!(cfg.subagent.claude, "accept-edits");
    }

    #[test]
    fn allowed_effort_levels_defaults_to_all_and_filters_a_subset() {
        // No declared subset ⇒ the full canonical set, in cycle order.
        assert_eq!(
            allowed_effort_levels(None),
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        // An empty list is treated as "unrestricted", not "no levels".
        assert_eq!(
            allowed_effort_levels(Some(&[])),
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        // `xhigh` is a recognized canonical level (motivating case: an AtomGit Qwen
        // endpoint declaring low/medium/xhigh keeps all three, in canonical order).
        let with_xhigh = ["xhigh".to_string(), "low".to_string(), "medium".to_string()];
        assert_eq!(
            allowed_effort_levels(Some(&with_xhigh)),
            vec!["low", "medium", "xhigh"]
        );
        // A declared subset keeps CANONICAL order (not the config's order),
        // is case-insensitive, and drops unknown tokens.
        let declared = [
            "MAX".to_string(),
            "low".to_string(),
            "bogus".to_string(),
            "high".to_string(),
        ];
        assert_eq!(
            allowed_effort_levels(Some(&declared)),
            vec!["low", "high", "max"]
        );
        // The motivating case: an endpoint that supports low/high/max but NOT medium.
        let no_medium = ["low".to_string(), "high".to_string(), "max".to_string()];
        assert_eq!(
            allowed_effort_levels(Some(&no_medium)),
            vec!["low", "high", "max"]
        );
        // A list naming ONLY unknown tokens is unrestricted, NOT "no levels" — a
        // typo must not silently hide every level (and diverge from the panel's
        // toggles, which read this).
        let only_unknown = ["none".to_string(), "bogus".to_string()];
        assert_eq!(
            allowed_effort_levels(Some(&only_unknown)),
            vec!["low", "medium", "high", "xhigh", "max"]
        );
    }

    #[test]
    fn clamp_effort_to_levels_drops_out_of_set_values() {
        let low_high = ["low".to_string(), "high".to_string()];
        // A concrete level not in the allowed set ⇒ None (API default), so the wire
        // never sends a level the endpoint declares unsupported.
        assert_eq!(
            clamp_effort_to_levels(Some("medium"), Some(&low_high)),
            None
        );
        // An allowed level passes through (case/space-insensitive membership).
        assert_eq!(
            clamp_effort_to_levels(Some(" High "), Some(&low_high)).as_deref(),
            Some(" High ")
        );
        // `auto` and None are default values, not levels — always pass through.
        assert_eq!(
            clamp_effort_to_levels(Some("auto"), Some(&low_high)).as_deref(),
            Some("auto")
        );
        assert_eq!(clamp_effort_to_levels(None, Some(&low_high)), None);
        // An unrestricted endpoint keeps any level.
        assert_eq!(
            clamp_effort_to_levels(Some("medium"), None).as_deref(),
            Some("medium")
        );
    }

    #[test]
    fn resolve_model_clamps_effort_outside_declared_levels() {
        // A (hand-edited or stale) config whose default effort names a level the
        // endpoint no longer exposes must NOT reach the wire: resolution drops it
        // to the API default so `openai_compat` never sends the forbidden level.
        let catalog: Config = serde_json::from_value(serde_json::json!({
            "provider_accounts": {
                "custom": { "provider": "openai-compatible", "base_url": "https://example.invalid/v1" }
            },
            "models": {
                "custom/model": {
                    "account": "custom",
                    "model": "vendor-model",
                    "reasoning_effort": "medium",
                    "reasoning_effort_levels": ["low", "high", "max"]
                }
            },
            "default_model": "custom/model"
        }))
        .unwrap();
        let resolved = catalog.resolve_model(Some("custom/model")).unwrap();
        assert_eq!(
            resolved.reasoning_effort, None,
            "medium is not in [low,high,max] ⇒ dropped to API default at resolution"
        );
        // The declared levels themselves still flow through.
        assert_eq!(
            resolved.reasoning_effort_levels.as_deref(),
            Some(["low".to_string(), "high".to_string(), "max".to_string()].as_slice())
        );
    }

    #[test]
    fn official_deepseek_flash_exposes_only_high_and_max() {
        let expected = ["high".to_string(), "max".to_string()];
        assert_eq!(
            codingplan_builtin_effort_levels("deepseek-v4-flash").as_deref(),
            Some(expected.as_slice())
        );
        assert_eq!(codingplan_builtin_effort_levels("GLM-5.2"), None);
    }

    // Once the CodingPlan gateway advertises per-model `reasoning_effort_levels`, that
    // server list is authoritative: it must override the client-side builtin (which knew
    // only `deepseek-v4-flash -> [high, max]`). With NO server list the builtin remains
    // the fallback for older/production servers that don't send the field yet.
    /// An empty `[permissions]` table must not be written back into every user's config:
    /// a header with nothing under it reads as if something is configured.
    #[test]
    fn empty_permissions_table_is_not_serialized() {
        let cfg = Config::default();
        let text = toml::to_string(&cfg).unwrap();
        assert!(
            !text.contains("[permissions]"),
            "an empty permissions table must be omitted on save:\n{text}"
        );
        let mut with_rules = Config::default();
        with_rules.permissions.allow = vec!["Bash(git *)".to_string()];
        let text = toml::to_string(&with_rules).unwrap();
        assert!(
            text.contains("[permissions]"),
            "a non-empty table must persist"
        );
    }

    #[test]
    fn default_execution_mode_round_trips_without_losing_rules() {
        for mode in ["build", "plan", "accept-edits", "auto"] {
            let input = format!("[permissions]\ndefault_mode = {mode:?}\nallow = [\"Read(src/**)\"]\ndeny = [\"Bash(rm *)\"]\n");
            let config: Config = toml::from_str(&input).unwrap();
            assert_eq!(config.permissions.default_mode.unwrap().as_str(), mode);
            let text = toml::to_string(&config).unwrap();
            let restored: Config = toml::from_str(&text).unwrap();
            assert_eq!(
                restored.permissions.default_mode,
                config.permissions.default_mode
            );
            assert_eq!(restored.permissions.allow, config.permissions.allow);
            assert_eq!(restored.permissions.deny, config.permissions.deny);
        }
        let config: Config = toml::from_str("[permissions]\ndefault_mode = \"auto\"\n").unwrap();
        assert!(!config.permissions.is_empty());
        assert!(toml::to_string(&config).unwrap().contains("[permissions]"));
        for value in ["typo", "bypass", "accept_edits", ""] {
            assert!(toml::from_str::<Config>(&format!(
                "[permissions]\ndefault_mode = {value:?}\n"
            ))
            .is_err());
        }
    }

    /// `[permissions]` must parse from TOML and default to empty when absent — an older
    /// config file has to keep behaving exactly as it did.
    #[test]
    fn permissions_table_parses_and_defaults_to_empty() {
        let cfg: Config = toml::from_str(
            "[permissions]\n\
             allow = [\"Bash(git *)\", \"Read(src/**)\"]\n\
             deny = [\"Bash(rm -rf *)\"]\n",
        )
        .unwrap();
        assert_eq!(cfg.permissions.allow, ["Bash(git *)", "Read(src/**)"]);
        assert_eq!(cfg.permissions.deny, ["Bash(rm -rf *)"]);

        let absent: Config = toml::from_str("[coding]\nmax_rounds = 0\n").unwrap();
        assert!(absent.permissions.allow.is_empty());
        assert!(absent.permissions.deny.is_empty());
    }

    #[test]
    fn server_declared_effort_levels_win_over_the_client_builtin() {
        let declared = ["low".to_string(), "medium".to_string(), "xhigh".to_string()];
        assert_eq!(
            effective_reasoning_effort_levels(true, "deepseek-v4-flash", Some(&declared)),
            Some(declared.to_vec()),
            "a server-advertised effort list must win over the builtin"
        );
        assert_eq!(
            effective_reasoning_effort_levels(true, "deepseek-v4-flash", None),
            Some(vec!["high".to_string(), "max".to_string()]),
            "with no server list, the builtin stays the CodingPlan fallback"
        );
        // An EMPTY declared list is "no authoritative opinion" (same as build's
        // empty→None filter), NOT an authoritative "unrestricted" that would widen a
        // CodingPlan model past its builtin — fall through to the builtin.
        assert_eq!(
            effective_reasoning_effort_levels(true, "deepseek-v4-flash", Some(&[])),
            Some(vec!["high".to_string(), "max".to_string()]),
            "an empty declared list falls through to the CodingPlan builtin"
        );
    }

    #[test]
    fn endpoint_supports_reasoning_effort_is_config_driven() {
        let levels = ["low".to_string(), "medium".to_string(), "xhigh".to_string()];
        // Non-empty levels (server-advertised) → supported, regardless of a set effort.
        assert!(endpoint_supports_reasoning_effort(None, Some(&levels)));
        // An explicit effort → supported even with no declared levels.
        assert!(endpoint_supports_reasoning_effort(Some("high"), None));
        // Neither → not supported. Empty levels → not supported (no switching).
        assert!(!endpoint_supports_reasoning_effort(None, None));
        assert!(!endpoint_supports_reasoning_effort(None, Some(&[])));
        assert!(!endpoint_supports_reasoning_effort(Some("auto"), None));
        assert!(!endpoint_supports_reasoning_effort(Some("default"), None));
        assert!(endpoint_supports_reasoning_effort(
            Some("auto"),
            Some(&levels)
        ));
        assert!(declared_effort_levels(None).is_empty());
        assert!(declared_effort_levels(Some(&["unknown".into()])).is_empty());
        assert_eq!(
            declared_effort_levels(Some(&["HIGH".into(), "low".into()])),
            ["low", "high"]
        );
    }

    #[test]
    fn stale_official_deepseek_effort_falls_back_to_api_default() {
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "providers": {
                "AtomGit-deepseek-v4-flash": {
                    "type": "openai",
                    "base_url": "https://llm-api.atomgit.com/v1",
                    "model": "deepseek-v4-flash",
                    "context_window": 1000000,
                    "reasoning_effort": "medium"
                }
            }
        }))
        .unwrap();

        let provider = cfg
            .provider_config_for_selection("AtomGit-deepseek-v4-flash")
            .unwrap();
        assert_eq!(provider.reasoning_effort, None);
        assert_eq!(
            provider.reasoning_effort_levels.as_deref(),
            Some(["high".to_string(), "max".to_string()].as_slice())
        );
        assert_eq!(
            allowed_effort_levels(provider.reasoning_effort_levels.as_deref()),
            vec!["high", "max"]
        );

        let catalog: Config = serde_json::from_value(serde_json::json!({
            "provider_accounts": {
                "official": {
                    "provider": "openai",
                    "base_url": "https://llm-api.atomgit.com/v1"
                }
            },
            "models": {
                "flash-primary": {
                    "account": "official",
                    "model": "deepseek-v4-flash",
                    "reasoning_effort": "low",
                    "context_window": 1000000
                }
            }
        }))
        .unwrap();
        let resolved = catalog.resolve_model(Some("flash-primary")).unwrap();
        assert_eq!(resolved.reasoning_effort, None);
        assert_eq!(
            resolved.reasoning_effort_levels.as_deref(),
            Some(["high".to_string(), "max".to_string()].as_slice())
        );
    }

    #[test]
    fn reasoning_effort_levels_survive_deser_and_resolution() {
        // A per-model `reasoning_effort_levels` must deserialize and flow through
        // `resolve_model` to the flattened `ResolvedModelConfig` unchanged, so every
        // downstream consumer can restrict the offered levels.
        let catalog: Config = serde_json::from_value(serde_json::json!({
            "provider_accounts": {
                "custom": { "provider": "openai-compatible", "base_url": "https://example.invalid/v1" }
            },
            "models": {
                "custom/model": {
                    "account": "custom",
                    "model": "vendor-model",
                    "reasoning_effort_levels": ["low", "high", "max"]
                }
            },
            "default_model": "custom/model"
        }))
        .unwrap();
        let resolved = catalog.resolve_model(Some("custom/model")).unwrap();
        assert_eq!(
            resolved.reasoning_effort_levels.as_deref(),
            Some(["low".to_string(), "high".to_string(), "max".to_string()].as_slice()),
            "declared levels must survive resolution"
        );
        // …and the single source of truth restricts to exactly that subset.
        assert_eq!(
            allowed_effort_levels(resolved.reasoning_effort_levels.as_deref()),
            vec!["low", "high", "max"]
        );
    }

    // NOTE: the provider-type key in TOML is `type` (ProviderConfig uses
    // #[serde(rename = "type")]), NOT `provider_type`.
    const SEED_TOML: &str = "default_provider = \"glm-internal\"\n\
        [providers.glm-internal]\n\
        type = \"openai\"\n\
        base_url = \"http://gw.internal/v1\"\n\
        model = \"glm-5.2\"\n\
        api_key = \"internal\"\n";

    #[test]
    fn seed_copies_when_no_user_config() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("atomcode-default-config.toml");
        std::fs::write(&seed, SEED_TOML).unwrap();
        let target = dir.path().join("home/.atomcode/config.toml");

        let outcome = Config::seed_user_config(&target, Some(&seed));
        assert_eq!(outcome, SeedOutcome::Seeded);
        assert!(target.exists(), "seed must create the user config");
        // Copied verbatim + parses to the internal provider default.
        let loaded = Config::load(&target).unwrap();
        assert_eq!(loaded.default_provider, "glm-internal");
    }

    #[test]
    fn seed_never_overwrites_existing_config() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("seed.toml");
        std::fs::write(&seed, SEED_TOML).unwrap();
        let target = dir.path().join("config.toml");
        std::fs::write(&target, "default_provider = \"mine\"\n").unwrap();

        let outcome = Config::seed_user_config(&target, Some(&seed));
        assert_eq!(outcome, SeedOutcome::AlreadyConfigured);
        // User's file is untouched.
        assert!(std::fs::read_to_string(&target).unwrap().contains("mine"));
    }

    #[test]
    fn seed_no_source_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        assert_eq!(
            Config::seed_user_config(&target, None),
            SeedOutcome::NoSource
        );
        assert!(!target.exists());
    }

    #[test]
    fn seed_rejects_malformed_source() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("bad.toml");
        std::fs::write(&seed, "this = is = not valid toml =\n").unwrap();
        let target = dir.path().join("config.toml");

        let outcome = Config::seed_user_config(&target, Some(&seed));
        assert!(matches!(outcome, SeedOutcome::Invalid(_)));
        assert!(!target.exists(), "a bad seed must not create a config");
    }

    /// Issue #1942: a misspelled server option used to be dropped in silence.
    /// It is told and the rest still counts: refusing the file over it would
    /// cost the person every other setting.
    #[test]
    fn a_misspelled_lsp_server_option_is_told_and_costs_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let load = |servers: &str| {
            std::fs::write(&path, format!("default_model = \"kept\"\n{servers}")).unwrap();
            let (config, warnings) = Config::load_with_diagnostics(&path).unwrap();
            assert_eq!(config.default_model.as_deref(), Some("kept"));
            (config, warnings)
        };

        let (config, warnings) = load(
            "[lsp.servers.rs]\ncommand = \"rust-analyzer\"\nretry_atempts = 31337\n\
             retry_interval_ms = 10\n",
        );
        let options = &config.lsp.servers["rs"].options;
        assert_eq!(options.retry_attempts, None);
        assert_eq!(options.retry_interval_ms, Some(10));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        for part in ["lsp.servers.rs", "retry_atempts", "retry_attempts"] {
            assert!(warnings[0].contains(part), "{part}: {warnings:?}");
        }
        assert!(!warnings[0].contains("31337"), "no value: {warnings:?}");

        // Spelled right, and what goes to the language server as it is.
        let (config, warnings) = load(
            "[lsp.servers.rs]\ncommand = \"rust-analyzer\"\nretry_attempts = 3\n\
             [lsp.servers.rs.settings]\nretry_atempts = 1\n\
             [lsp.servers.rs.init_options.cargo]\nfeaturez = \"all\"\n",
        );
        assert_eq!(
            config.lsp.servers["rs"].options.retry_attempts,
            Some(3),
            "{warnings:?}"
        );
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn tolerant_load_skips_only_the_invalid_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
default_provider = "AtomGit"
auto_update = false

[providers.AtomGit]
type = "openai"
base_url = "https://example.com/v1"
api_key = "valid"
model = "glm-5.2"

[providers.MyDeepSeek]
base_url = "https://api.siliconflow.cn/v1"
api_key = "also-secret"
model = "deepseek-ai/DeepSeek-V4-Pro"
capable_model = 1
"#,
        )
        .unwrap();

        assert!(
            Config::load_strict(&path).is_err(),
            "strict validation must continue rejecting the malformed file"
        );

        let default_load = Config::load(&path).unwrap();
        assert!(default_load.providers.contains_key("AtomGit"));
        assert!(!default_load.providers.contains_key("MyDeepSeek"));

        let (config, warnings) = Config::load_with_diagnostics(&path).unwrap();
        assert_eq!(config.default_provider, "AtomGit");
        assert!(!config.auto_update);
        assert_eq!(config.providers.len(), 1);
        assert!(config.providers.contains_key("AtomGit"));
        assert!(!config.providers.contains_key("MyDeepSeek"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("[providers.MyDeepSeek]"));
        assert!(warnings[0].contains("missing field"));
        assert!(
            !warnings[0].contains("also-secret"),
            "diagnostics must not expose provider credentials"
        );

        // The invalid section is quarantined verbatim (not discarded) so a
        // write-back can preserve it.
        assert!(config.quarantined_providers.contains_key("MyDeepSeek"));
        assert!(!config.quarantined_providers.contains_key("AtomGit"));
    }

    #[test]
    fn serialize_round_trip_preserves_a_quarantined_provider() {
        let source = r#"
default_provider = "Valid"

[providers.Valid]
type = "openai"
model = "working-model"

[providers.Broken]
model = "missing-type"
api_key = "keep-me-secret"
"#;
        let (config, warnings) =
            Config::parse_disk_content_tolerant(source, Path::new("x")).unwrap();
        assert_eq!(config.providers.len(), 1);
        assert_eq!(warnings.len(), 1);

        // Serialize (as a write-back would) then reload: the Broken section and
        // its fields survive, and it is still isolated from the typed view.
        let rendered = config.serialize_for_disk(None).unwrap();
        assert!(rendered.contains("[providers.Broken]"));
        assert!(rendered.contains("missing-type"));
        assert!(rendered.contains("keep-me-secret"));

        let (reloaded, rewarnings) =
            Config::parse_disk_content_tolerant(&rendered, Path::new("x")).unwrap();
        assert_eq!(reloaded.default_provider, "Valid");
        assert!(reloaded.providers.contains_key("Valid"));
        assert!(!reloaded.providers.contains_key("Broken"));
        assert!(reloaded.quarantined_providers.contains_key("Broken"));
        assert_eq!(rewarnings.len(), 1);
    }

    #[test]
    fn legacy_pricing_fields_are_ignored_and_removed_on_save() {
        let source = r#"
default_provider = "legacy"

[providers.legacy]
type = "openai"
model = "legacy-model"

[providers.legacy.pricing]
input_per_million = 1.0
output_per_million = 2.0
cached_input_per_million = 0.5

[provider_accounts.account]
provider = "openai"

[models.profile]
account = "account"
model = "profile-model"

[models.profile.pricing]
input_per_million = 3.0
output_per_million = 4.0
cached_input_per_million = 1.0
"#;

        let config = Config::parse_disk_content(source, Path::new("legacy.toml")).unwrap();
        assert_eq!(config.providers["legacy"].model, "legacy-model");
        assert_eq!(config.models["profile"].model, "profile-model");

        let rendered = config.serialize_for_disk(None).unwrap();
        assert!(!rendered.contains("pricing"));
        assert!(!rendered.contains("per_million"));
        Config::parse_disk_content(&rendered, Path::new("saved.toml")).unwrap();
    }

    #[test]
    fn serialize_round_trip_survives_multiple_non_table_providers() {
        // Two providers written as inline scalars (`providers.Foo = "..."`) both
        // fail validation. Emitting them one-per-`to_string_pretty` call produced
        // two `[providers]` headers — a duplicate-table TOML error that corrupted
        // the file on write-back. A single serialize pass must round-trip cleanly.
        let source = r#"
default_provider = "V"

[providers.V]
type = "openai"
model = "m"

[providers]
Foo = "one"
Baz = "two"
"#;
        let (config, warnings) =
            Config::parse_disk_content_tolerant(source, Path::new("x")).unwrap();
        assert_eq!(config.providers.len(), 1);
        assert_eq!(warnings.len(), 2);

        let rendered = config.serialize_for_disk(None).unwrap();
        // The critical assertion: the written file must re-parse (not corrupt).
        let (reloaded, _) = Config::parse_disk_content_tolerant(&rendered, Path::new("x"))
            .expect("write-back must produce valid TOML for multiple non-table providers");
        assert!(reloaded.providers.contains_key("V"));
        assert!(reloaded.quarantined_providers.contains_key("Foo"));
        assert!(reloaded.quarantined_providers.contains_key("Baz"));
    }

    #[test]
    fn tolerant_load_replaces_a_skipped_default_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
default_provider = "Broken"

[providers.Valid]
type = "openai"
model = "working-model"

[providers.Broken]
model = "missing-type"
"#,
        )
        .unwrap();

        let (config, warnings) = Config::load_with_diagnostics(&path).unwrap();
        assert_eq!(config.default_provider, "Valid");
        assert_eq!(config.providers.len(), 1);
        assert!(warnings.iter().any(
            |warning| warning == "default_provider \"Broken\" was unavailable; using \"Valid\""
        ));
    }

    #[test]
    fn seed_rejects_unresolvable_default_provider() {
        // Parses fine, but default_provider names no [providers.*] entry (IT typo).
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("typo.toml");
        std::fs::write(
            &seed,
            "default_provider = \"glm-internel\"\n\
             [providers.glm-internal]\n\
             type = \"openai\"\n\
             model = \"glm-5.2\"\n",
        )
        .unwrap();
        let target = dir.path().join("config.toml");

        let outcome = Config::seed_user_config(&target, Some(&seed));
        assert!(
            matches!(outcome, SeedOutcome::Invalid(_)),
            "unresolvable default_provider must be rejected, got {outcome:?}"
        );
        assert!(!target.exists(), "a broken seed must not create a config");
    }

    #[test]
    fn seed_rejects_empty_default_provider() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("noprov.toml");
        // Parses fine (explicit empty string), but names no provider → reject.
        std::fs::write(&seed, "default_provider = \"\"\n").unwrap();
        let target = dir.path().join("config.toml");

        let outcome = Config::seed_user_config(&target, Some(&seed));
        assert!(matches!(outcome, SeedOutcome::Invalid(_)));
        assert!(!target.exists());
    }

    #[test]
    fn seed_missing_source_file_is_invalid_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let outcome = Config::seed_user_config(&target, Some(&dir.path().join("nope.toml")));
        assert!(matches!(outcome, SeedOutcome::Invalid(_)));
        assert!(!target.exists());
    }

    /// LSP must default to disabled. 5-7 atomgr datalog (build 942b615):
    /// the only `diagnostics` call in 99 turns took 33.6s for a "No
    /// diagnostics found" reply. Spinning up rust-analyzer / gopls /
    /// pyright unprompted also conflicts with the framework's
    /// tech-stack-neutrality stance. Users must opt in explicitly.
    #[test]
    fn lsp_config_defaults_to_disabled_opt_in() {
        let cfg = LspConfig::default();
        assert!(!cfg.enabled, "LSP enabled must default to false");
        assert!(
            !cfg.auto_detect,
            "LSP auto_detect must default to false even if enabled flips on"
        );
    }

    #[test]
    fn legacy_auto_copy_on_select_is_ignored() {
        let ui: UiConfig = toml::from_str("auto_copy_on_select = true").unwrap();
        assert!(!ui.auto_copy_code_blocks);
    }

    #[test]
    fn auto_copy_code_blocks_defaults_off() {
        // Opt-in only: the code-block auto-copy must not hijack the clipboard
        // unless the user explicitly turns it on (issue #699 feedback).
        assert!(!UiConfig::default().auto_copy_code_blocks);
        // A config that omits the key (older configs) also lands OFF.
        let ui: UiConfig = toml::from_str("theme = \"dark\"").unwrap();
        assert!(!ui.auto_copy_code_blocks, "missing key → default off");
    }

    #[test]
    fn terminal_status_glyph_defaults_on() {
        // Default-on: fresh config and a config missing the key both enable it.
        assert!(UiConfig::default().terminal_status_glyph);
        let ui: UiConfig = toml::from_str("").unwrap();
        assert!(ui.terminal_status_glyph, "missing key → default on");
    }

    #[test]
    fn history_replay_row_cap_is_optional_and_zero_is_preserved() {
        assert_eq!(UiConfig::default().history_replay_max_rows, None);
        assert!(UiConfig::default().truncate_resumed_history);
        let capped: UiConfig = toml::from_str("history_replay_max_rows = 1234").unwrap();
        assert_eq!(capped.history_replay_max_rows, Some(1234));
        assert!(capped.truncate_resumed_history);
        let unlimited: UiConfig = toml::from_str("history_replay_max_rows = 0").unwrap();
        assert_eq!(unlimited.history_replay_max_rows, Some(0));
        assert!(unlimited.truncate_resumed_history);
    }

    #[test]
    fn ai_session_naming_defaults_true() {
        let ui = UiConfig::default();
        assert!(ui.ai_session_naming);
    }

    #[test]
    fn ai_session_naming_enabled_respects_config() {
        let cfg = Config::default();
        assert!(ai_session_naming_enabled(&cfg));
    }

    #[test]
    fn ai_naming_env_disables_case_insensitively() {
        for v in ["0", "false", "off", "FALSE", "  Off  ", "OFF"] {
            assert!(
                !super::ai_session_naming_from_parts(Some(v), true),
                "{v} should disable"
            );
        }
    }

    #[test]
    fn ai_naming_env_enables_for_other_values() {
        for v in ["1", "true", "on", "yes", ""] {
            assert!(
                super::ai_session_naming_from_parts(Some(v), true),
                "{v} should enable"
            );
        }
        // empty string trims to empty, not a disable token → enable
    }

    #[test]
    fn ai_naming_falls_through_to_config_when_env_unset() {
        assert!(super::ai_session_naming_from_parts(None, true));
        assert!(!super::ai_session_naming_from_parts(None, false));
    }

    #[test]
    fn ui_todo_env_off_overrides() {
        assert!(!super::todo_enabled_from_env(Some("0"), true));
        assert!(super::todo_enabled_from_env(Some("1"), false));
        assert!(super::todo_enabled_from_env(None, true)); // 无 env → 用 config 值
    }

    #[test]
    fn request_user_input_enabled_default_on() {
        // None (unset) → true (default-ON)
        assert!(super::request_user_input_enabled_from_env(None));
        // Explicit opt-out values → false
        assert!(!super::request_user_input_enabled_from_env(Some("")));
        assert!(!super::request_user_input_enabled_from_env(Some("0")));
        assert!(!super::request_user_input_enabled_from_env(Some("false")));
        assert!(!super::request_user_input_enabled_from_env(Some("FALSE")));
        assert!(!super::request_user_input_enabled_from_env(Some("off")));
        assert!(!super::request_user_input_enabled_from_env(Some("OFF")));
        assert!(!super::request_user_input_enabled_from_env(Some("  off  ")));
        // Any other value (truthy) → true
        assert!(super::request_user_input_enabled_from_env(Some("1")));
        assert!(super::request_user_input_enabled_from_env(Some("true")));
        assert!(super::request_user_input_enabled_from_env(Some("yes")));
        assert!(super::request_user_input_enabled_from_env(Some("on")));
    }

    #[test]
    fn explicit_ide_binding_survives_config_migration_without_enabling_local_lsp() {
        let mut config: Config =
            toml::from_str("[lsp]\nide_connection_file = '/private/window.json'\n").unwrap();
        migrate_legacy_lsp_default(&mut config);
        assert!(!config.lsp.enabled);
        assert_eq!(
            config.lsp.ide_connection_file.as_deref(),
            Some(std::path::Path::new("/private/window.json"))
        );
        config.lsp.enabled = true;
        config.lsp.auto_detect = true;
        migrate_legacy_lsp_default(&mut config);
        assert!(config.lsp.ide_connection_file.is_some());
        assert!(config.lsp.enabled);
    }

    #[test]
    fn discovery_config_survives_legacy_migration_and_is_opt_in() {
        assert!(LspConfig::default().ide_discovery_dir.is_none());
        let mut config: Config = toml::from_str(
            "[lsp]\nide_discovery_dir = '/private/windows'\nenabled = true\nauto_detect = true\n",
        )
        .unwrap();
        migrate_legacy_lsp_default(&mut config);
        assert_eq!(
            config.lsp.ide_discovery_dir.as_deref(),
            Some(std::path::Path::new("/private/windows"))
        );
        assert!(config.lsp.enabled);
        assert!(config.lsp.ide_connection_file.is_none());
    }

    /// Migration: on-disk config that looks like it was auto-written by
    /// the OLD setup wizard (enabled=true + auto_detect=true + delay=150
    /// + no custom servers) must be silently reset to disabled. Without
    /// this, users installed before commit 5b07e2a keep spawning
    /// rust-analyzer / gopls every startup despite the new default.
    #[test]
    fn migrate_resets_auto_written_lsp_to_disabled() {
        let mut cfg = blank_config_with_lsp(LspConfig {
            ide_discovery_dir: None,
            ide_connection_file: None,
            enabled: true,
            auto_detect: true,
            features: Default::default(),
            trace: Default::default(),
            servers: Default::default(),
            diagnostics_settle_delay_ms: 150,
        });
        migrate_legacy_lsp_default(&mut cfg);
        assert!(
            !cfg.lsp.enabled,
            "auto-written shape must reset to disabled"
        );
        assert!(!cfg.lsp.auto_detect);
    }

    /// User who deliberately customised LSP (e.g. added a custom server
    /// or tuned the settle delay) must NOT be reset. Migration only fires
    /// for byte-perfect old-default shape.
    #[test]
    fn migrate_keeps_user_customised_lsp_intact() {
        // Case 1: custom server registered.
        let mut servers = std::collections::HashMap::new();
        servers.insert(
            "rs".to_string(),
            crate::lsp_registry::LspServerConfig {
                command: "my-custom-rust-ls".to_string(),
                args: vec![],
                root_markers: vec![],
                options: Default::default(),
            },
        );
        let mut cfg = blank_config_with_lsp(LspConfig {
            ide_discovery_dir: None,
            ide_connection_file: None,
            enabled: true,
            auto_detect: true,
            features: Default::default(),
            trace: Default::default(),
            servers,
            diagnostics_settle_delay_ms: 150,
        });
        migrate_legacy_lsp_default(&mut cfg);
        assert!(cfg.lsp.enabled, "custom servers means user opt-in; keep");

        // Case 2: tuned settle delay.
        let mut cfg2 = blank_config_with_lsp(LspConfig {
            ide_discovery_dir: None,
            ide_connection_file: None,
            enabled: true,
            auto_detect: true,
            features: Default::default(),
            trace: Default::default(),
            servers: Default::default(),
            diagnostics_settle_delay_ms: 500,
        });
        migrate_legacy_lsp_default(&mut cfg2);
        assert!(cfg2.lsp.enabled, "non-default delay means user tuned; keep");

        // Case 3: auto_detect=false but enabled=true (explicit narrow
        // setup with `servers` listed) — already deviates, keep.
        let mut cfg3 = blank_config_with_lsp(LspConfig {
            ide_discovery_dir: None,
            ide_connection_file: None,
            enabled: true,
            auto_detect: false,
            features: Default::default(),
            trace: Default::default(),
            servers: Default::default(),
            diagnostics_settle_delay_ms: 150,
        });
        migrate_legacy_lsp_default(&mut cfg3);
        assert!(
            cfg3.lsp.enabled,
            "auto_detect=false means user picked manual; keep"
        );
    }

    /// Already-disabled config: migration must be a no-op (don't flip
    /// disabled → re-disabled, but more importantly don't trigger any
    /// surprise side effects).
    #[test]
    fn migrate_noop_on_already_disabled() {
        let mut cfg = blank_config_with_lsp(LspConfig::default());
        migrate_legacy_lsp_default(&mut cfg);
        assert!(!cfg.lsp.enabled);
        assert!(!cfg.lsp.auto_detect);
    }

    #[test]
    fn migrate_auto_written_coding_round_cap_to_unbounded() {
        let mut cfg = Config::with_default_provider("x");
        cfg.coding.max_rounds = 200;
        migrate_legacy_coding_round_default(&mut cfg);
        assert_eq!(cfg.coding.max_rounds, 0);
    }

    #[test]
    fn dap_is_default_on_and_rejects_unknown_adapter_fields() {
        assert!(Config::default().dap.enabled);
        assert!(toml::from_str::<Config>("[dap]").unwrap().dap.enabled);
        assert!(
            !toml::from_str::<Config>("[dap]\nenabled=false")
                .unwrap()
                .dap
                .enabled
        );
        let config: Config = toml::from_str("[dap]\nenabled=true\n[dap.adapters.python]\ncommand='python3'\nargs=['-m','debugpy.adapter']").unwrap();
        assert!(config.dap.enabled);
        assert_eq!(
            config.dap.adapters["python"].args,
            ["-m", "debugpy.adapter"]
        );
        assert!(toml::from_str::<Config>(
            "[dap.adapters.python]\ncommand='python3'\nenv={TOKEN='not-accepted'}"
        )
        .is_err());
    }

    #[test]
    fn migrate_keeps_custom_coding_round_caps() {
        for expected in [0, 199, 500] {
            let mut cfg = Config::with_default_provider("x");
            cfg.coding.max_rounds = expected;
            migrate_legacy_coding_round_default(&mut cfg);
            assert_eq!(cfg.coding.max_rounds, expected);
        }
    }

    fn blank_config_with_lsp(lsp: LspConfig) -> Config {
        Config {
            lsp,
            ..Config::with_default_provider("x")
        }
    }

    /// Empty/missing `[lsp]` section in user TOML must produce the
    /// disabled default — not silently flip back to enabled via a
    /// stray `default = "default_true"` serde attribute.
    #[test]
    fn lsp_section_omitted_in_toml_yields_disabled() {
        let toml_str = r#"
            default_provider = "claude"

            [providers.claude]
            type = "claude"
            api_key = "sk-ant-test"
            model = "claude-opus-4-6"
        "#;
        let cfg: Config = toml::from_str(toml_str).expect("config parses");
        assert!(!cfg.lsp.enabled, "missing [lsp] must keep LSP off");
        assert!(!cfg.lsp.auto_detect);
    }

    #[test]
    fn test_resolve_config_dir_uses_env_when_set() {
        let result = Config::resolve_config_dir(
            Some("/tmp/custom-atomcode-home".to_string()),
            Some(PathBuf::from("/Users/foo")),
        );
        assert_eq!(result, PathBuf::from("/tmp/custom-atomcode-home"));
    }

    /// The directory NAME belongs to `distribution::HOME_DIR_NAME` — a build that renames it
    /// is doing the supported thing. What `resolve_config_dir` owns is where that name gets
    /// ROOTED, so assert the rooting and read the name from the constant rather than
    /// re-deriving the whole path, which would just mirror the implementation.
    fn assert_rooted_at(result: &Path, expected_parent: &str) {
        assert_eq!(result.parent(), Some(Path::new(expected_parent)));
        assert_eq!(
            result.file_name(),
            Some(std::ffi::OsStr::new(crate::distribution::HOME_DIR_NAME))
        );
    }

    #[test]
    fn test_resolve_config_dir_falls_back_to_home() {
        let result = Config::resolve_config_dir(None, Some(PathBuf::from("/Users/foo")));
        assert_rooted_at(&result, "/Users/foo");
    }

    #[test]
    fn test_resolve_config_dir_falls_back_to_dot_when_no_home() {
        let result = Config::resolve_config_dir(None, None);
        assert_rooted_at(&result, ".");
    }

    #[test]
    fn test_parse_minimal_config() {
        let toml_str = r#"
            default_provider = "claude"

            [providers.claude]
            type = "claude"
            api_key = "sk-ant-test"
            model = "claude-opus-4-6"
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.default_provider, "claude");
        assert_eq!(config.providers.len(), 1);
        let p = &config.providers["claude"];
        assert_eq!(p.provider_type, "claude");
        assert_eq!(p.api_key.as_deref(), Some("sk-ant-test"));
        assert_eq!(p.model, "claude-opus-4-6");
    }

    #[test]
    fn test_parse_multi_provider_config() {
        let toml_str = r#"
            default_provider = "openai"

            [providers.claude]
            type = "claude"
            api_key = "sk-ant-test"
            model = "claude-opus-4-6"

            [providers.openai]
            type = "openai"
            api_key = "sk-test"
            model = "gpt-4o"
            base_url = "https://api.openai.com/v1"

            [providers.ollama]
            type = "ollama"
            model = "llama3"
            base_url = "http://localhost:11434"
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.default_provider, "openai");
        assert_eq!(config.providers.len(), 3);
        assert_eq!(
            config.providers["ollama"].base_url.as_deref(),
            Some("http://localhost:11434")
        );
        assert!(config.providers["ollama"].api_key.is_none());
    }

    #[test]
    fn test_get_active_provider_config() {
        let toml_str = r#"
            default_provider = "claude"

            [providers.claude]
            type = "claude"
            api_key = "sk-ant-test"
            model = "claude-opus-4-6"
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        let provider = config.active_provider(None).unwrap();
        assert_eq!(provider.model, "claude-opus-4-6");
    }

    #[test]
    fn render_datalog_section_default_emits_active_dir() {
        let rendered = render_datalog_section(&DatalogConfig::default());
        assert!(rendered.contains("[datalog]"));
        assert!(rendered.contains("enabled = false"));
        assert!(
            rendered.contains(&format!("\ndir = \"{}\"\n", default_datalog_dir())),
            "default must emit the resolved dir as a real, uncommented value: {}",
            rendered
        );
    }

    #[test]
    fn omitted_datalog_config_defaults_to_disabled() {
        let config: Config = toml::from_str("").unwrap();
        assert!(!config.datalog.enabled);
    }

    #[test]
    fn render_datalog_section_unset_dir_still_shows_default() {
        // Belt-and-suspenders: even if some caller hands us a Config where
        // `dir` somehow ended up None (older config file, manual deserialize),
        // render still emits the default value rather than omitting the line.
        let cfg = DatalogConfig {
            enabled: true,
            dir: None,
        };
        let rendered = render_datalog_section(&cfg);
        assert!(rendered.contains(&format!("\ndir = \"{}\"\n", default_datalog_dir())));
    }

    #[test]
    fn render_datalog_section_with_dir_emits_real_value() {
        let cfg = DatalogConfig {
            enabled: false,
            dir: Some("~/.atomcode/logs".to_string()),
        };
        let rendered = render_datalog_section(&cfg);
        assert!(rendered.contains("enabled = false"));
        assert!(rendered.contains("dir = \"~/.atomcode/logs\""));
    }

    #[test]
    fn saved_config_roundtrips_datalog() {
        let tmp = std::env::temp_dir().join(format!("atomcode_cfg_rt_{}.toml", std::process::id()));
        let mut cfg = Config {
            webui: WebuiConfig::default(),
            default_provider: "p".to_string(),
            evaluator_provider: None,
            goal: GoalConfig::default(),
            compaction: CompactionConfig::default(),
            voice: VoiceConfig::default(),
            default_workdir: None,
            providers: HashMap::new(),
            provider_accounts: HashMap::new(),
            models: HashMap::new(),
            default_model: None,
            modes: Default::default(),
            quality: Default::default(),
            datalog: DatalogConfig {
                enabled: false,
                dir: Some("/var/log/ac".to_string()),
            },
            notifications: NotificationConfig::default(),
            network: NetworkConfig::default(),
            auto_update: true,
            telemetry: Default::default(),
            lsp: Default::default(),
            dap: Default::default(),
            cue: Default::default(),
            subagent: Default::default(),
            team: Default::default(),
            loop_config: Default::default(),
            coding: CodingConfig::default(),
            skills: SkillsConfig::default(),
            tools: ToolsConfig {
                todo: TodoToolConfig {
                    enabled: false,
                    eager: TodoEagerness::Always,
                },
                atomgit: Default::default(),
                output: OutputToolConfig {
                    threshold_bytes: Some(204_800),
                },
                mcp: Default::default(),
                search: Default::default(),
            },
            vision_preprocessor_provider: None,
            language: None,
            init_prompt_file: None,
            ui: Default::default(),
            plugin: Default::default(),
            web_search: Default::default(),
            permissions: Default::default(),
            keep_interrupted_context: false,
            offline_mode: Default::default(),
            offline_note: None,
            quarantined_providers: std::collections::BTreeMap::new(),
        };
        cfg.providers.insert(
            "p".to_string(),
            ProviderConfig {
                api_key_is_resolved: false,
                provider_type: "openai".to_string(),
                api_key: Some("k".to_string()),
                model: "m".to_string(),
                base_url: None,
                system_prompt: None,
                supports_vision: None,
                user_agent: None,
                headers: Default::default(),
                context_window: 16000,
                max_tokens: None,
                thinking_type: None,
                thinking_keep: None,
                reasoning_history: None,
                reasoning_effort: None,
                reasoning_effort_levels: None,
                alias: None,
                desc: None,
                alias_en: None,
                desc_en: None,
                thinking_enabled: None,
                thinking_budget: None,
                skip_tls_verify: false,
                ephemeral: false,
                capable_model: None,
                retry_max_attempts: None,
                response_header_timeout_secs: None,
            },
        );
        cfg.save(&tmp).unwrap();
        let text = std::fs::read_to_string(&tmp).unwrap();
        assert!(text.contains("[datalog]"));
        assert!(text.contains("enabled = false"));
        assert!(text.contains("dir = \"/var/log/ac\""));
        let reloaded = Config::load(&tmp).unwrap();
        assert!(!reloaded.datalog.enabled);
        assert_eq!(reloaded.datalog.dir.as_deref(), Some("/var/log/ac"));
        assert!(!reloaded.tools.todo.enabled);
        assert_eq!(reloaded.tools.todo.eager, TodoEagerness::Always);
        assert_eq!(reloaded.tools.output.threshold_bytes, Some(204_800));
        assert!(reloaded.notifications.enabled);
        assert_eq!(
            reloaded.network.proxy.mode,
            crate::proxy::ProxyMode::FollowSystem
        );
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn render_notifications_section_emits_defaults() {
        let rendered = render_notifications_section(&NotificationConfig::default());
        assert!(rendered.contains("[notifications]"));
        assert!(rendered.contains("enabled = true"));
        assert!(rendered.contains("min_duration_secs = 8"));
        assert!(rendered.contains("background_only = true"));
    }

    #[test]
    fn a_rewritten_file_keeps_the_upstream_retry_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        // `0` is a choice of its own (one attempt only), not the absent default.
        for (line, expected) in [
            ("upstream_retry_max_attempts = 3\n", Some(3)),
            ("upstream_retry_max_attempts = 0\n", Some(0)),
            ("", None),
        ] {
            std::fs::write(&path, format!("[network]\n{line}")).unwrap();
            let store = crate::ConfigStore::new(path.clone());
            for mode in [
                crate::proxy::ProxyMode::NoProxy,
                crate::proxy::ProxyMode::FollowSystem,
            ] {
                store
                    .update(|config| {
                        config.network.proxy.mode = mode;
                        Ok(())
                    })
                    .unwrap();
                let network = Config::load(&path).unwrap().network;
                assert_eq!(network.upstream_retry_max_attempts, expected);
                assert_eq!(network.proxy.mode, mode);
            }
        }
    }

    #[test]
    fn a_rewritten_file_keeps_the_model_proxy() {
        let text = "[model_proxy]\nall = 'http://u:p@h:1'\nno_proxy = 'corp'\n";
        let cfg: NetworkConfig = toml::from_str(text).unwrap();
        #[derive(serde::Deserialize)]
        struct File {
            network: NetworkConfig,
        }
        let back: File = toml::from_str(&render_network_section(&cfg)).unwrap();
        assert_eq!(back.network.model_proxy.all, cfg.model_proxy.all);
        assert_eq!(back.network.model_proxy.no_proxy, cfg.model_proxy.no_proxy);
        assert_eq!(back.network.model_proxy.mode(), cfg.model_proxy.mode());
        let unset = render_network_section(&NetworkConfig::default());
        assert!(unset.contains("\n# [network.model_proxy]\n"));
    }

    #[test]
    fn render_network_section_emits_proxy_mode() {
        let rendered = render_network_section(&NetworkConfig::default());
        assert!(rendered.contains("[network.proxy]"));
        assert!(rendered.contains("mode = \"follow_system\""));
    }

    #[test]
    fn test_override_provider() {
        let toml_str = r#"
            default_provider = "claude"

            [providers.claude]
            type = "claude"
            api_key = "sk-ant-test"
            model = "claude-opus-4-6"

            [providers.openai]
            type = "openai"
            api_key = "sk-test"
            model = "gpt-4o"
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        let provider = config.active_provider(Some("openai")).unwrap();
        assert_eq!(provider.model, "gpt-4o");
    }

    #[test]
    fn active_provider_falls_back_when_default_is_empty() {
        // Guards against the /logout bug where default_provider got
        // written back as "" — startup must still succeed by falling
        // back to a lexicographically-first provider instead of
        // failing with "Provider '' not found".
        let toml_str = r#"
            default_provider = ""

            [providers.zeta]
            type = "openai"
            api_key = "sk-z"
            model = "gpt-4o"

            [providers.alpha]
            type = "claude"
            api_key = "sk-a"
            model = "claude-opus-4-6"
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        let provider = config.active_provider(None).unwrap();
        assert_eq!(provider.model, "claude-opus-4-6");
    }

    #[test]
    fn active_provider_ignores_empty_override() {
        let toml_str = r#"
            default_provider = "claude"

            [providers.claude]
            type = "claude"
            api_key = "sk-ant-test"
            model = "claude-opus-4-6"
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        let provider = config.active_provider(Some("")).unwrap();
        assert_eq!(provider.model, "claude-opus-4-6");
    }

    #[test]
    fn active_provider_errors_with_no_providers_and_empty_default() {
        let toml_str = r#"
            default_provider = ""
            [providers]
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        let err = config.active_provider(None).unwrap_err();
        assert!(
            err.to_string().contains("No providers configured"),
            "unexpected error: {err}"
        );
    }
    #[test]
    fn active_provider_falls_back_when_default_points_to_deleted_provider() {
        // Regression test for https://gitcode.com/atomgit_atomcode/atomcode/issues/353
        // User deletes a provider section from config.toml but leaves
        // default_provider pointing at it — startup must still succeed by
        // falling back to a lexicographically-first provider instead of
        // failing with "Provider 'xxx' not found".
        let toml_str = r#"
            default_provider = "AtomGit-Qwen"

            [providers.openai]
            type = "openai"
            api_key = "sk-test"
            model = "gpt-4o"

            [providers.claude]
            type = "claude"
            api_key = "sk-a"
            model = "claude-opus-4-6"
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        let provider = config.active_provider(None).unwrap();
        // Should fall back to "claude" (lexicographically first)
        assert_eq!(provider.model, "claude-opus-4-6");
    }

    #[test]
    fn active_provider_falls_back_when_override_points_to_deleted_provider() {
        // Same as above but via the --provider CLI override.
        let toml_str = r#"
            default_provider = "openai"

            [providers.openai]
            type = "openai"
            api_key = "sk-test"
            model = "gpt-4o"

            [providers.claude]
            type = "claude"
            api_key = "sk-a"
            model = "claude-opus-4-6"
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        let provider = config.active_provider(Some("nonexistent")).unwrap();
        // Should fall back to "claude" (lexicographically first)
        assert_eq!(provider.model, "claude-opus-4-6");
    }

    #[test]
    fn active_provider_errors_when_default_deleted_and_no_other_providers() {
        // default_provider points to a deleted section AND there are no
        // other providers — must error (nothing to fall back to).
        let toml_str = r#"
            default_provider = "deleted"
            [providers]
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        let err = config.active_provider(None).unwrap_err();
        assert!(
            err.to_string().contains("No providers configured"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn vision_preprocessor_provider_defaults_to_none() {
        // Existing config.toml files (pre-feature) must parse cleanly with
        // `vision_preprocessor_provider` defaulting to None — feature is opt-in
        // and absence must not break load.
        let toml_str = r#"
            default_provider = "claude"
            [providers.claude]
            type = "claude"
            model = "claude-sonnet-4-5"
            api_key = "sk-test"
        "#;
        let cfg: Config = toml::from_str(toml_str).expect("parse minimal config");
        assert_eq!(cfg.vision_preprocessor_provider, None);
    }

    #[test]
    fn saved_config_roundtrips_language() {
        // A path inside a temp dir, not a live `NamedTempFile`: the store writes by
        // renaming over the target, and Windows refuses that while the target is held
        // open — which a kept `NamedTempFile` is, for the whole test.
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("config.toml");
        let mut cfg = Config {
            language: Some(crate::locale::Locale::ZhCn),
            ..Config::with_default_provider("p")
        };
        cfg.providers.insert(
            "p".to_string(),
            ProviderConfig {
                api_key_is_resolved: false,
                provider_type: "openai".to_string(),
                api_key: Some("k".to_string()),
                model: "m".to_string(),
                base_url: None,
                system_prompt: None,
                supports_vision: None,
                user_agent: None,
                headers: Default::default(),
                context_window: 16000,
                max_tokens: None,
                thinking_type: None,
                thinking_keep: None,
                reasoning_history: None,
                reasoning_effort: None,
                reasoning_effort_levels: None,
                alias: None,
                desc: None,
                alias_en: None,
                desc_en: None,
                thinking_enabled: None,
                thinking_budget: None,
                skip_tls_verify: false,
                ephemeral: false,
                capable_model: None,
                retry_max_attempts: None,
                response_header_timeout_secs: None,
            },
        );
        cfg.save(&target).unwrap();

        let loaded = Config::load(&target).unwrap();
        assert_eq!(loaded.language, Some(crate::locale::Locale::ZhCn));
    }

    #[test]
    fn config_default_has_no_language() {
        let toml_str = r#"
            default_provider = "test"
            [providers]
        "#;
        let cfg: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.language, None);
    }

    #[test]
    fn with_default_provider_only_sets_provider_name() {
        let mut cfg = Config::with_default_provider("mock");
        assert_eq!(cfg.default_provider, "mock");

        cfg.default_provider.clear();
        assert_eq!(
            toml::to_string(&cfg).unwrap(),
            toml::to_string(&Config::default()).unwrap()
        );
    }

    #[test]
    fn config_missing_language_field_loads_as_none() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), "default_provider = \"foo\"\n[providers]\n").unwrap();
        let loaded = Config::load(tmp.path()).unwrap();
        assert_eq!(loaded.language, None);
    }

    #[test]
    fn init_prompt_file_round_trips_and_defaults_to_none() {
        let missing: Config = toml::from_str("default_provider = \"foo\"\n[providers]\n").unwrap();
        assert_eq!(missing.init_prompt_file, None);

        let configured: Config = toml::from_str(
            "default_provider = \"foo\"\ninit_prompt_file = \"prompts/init-zh.md\"\n[providers]\n",
        )
        .unwrap();
        assert_eq!(
            configured.init_prompt_file.as_deref(),
            Some(std::path::Path::new("prompts/init-zh.md"))
        );
        assert!(toml::to_string(&configured)
            .unwrap()
            .contains("init_prompt_file = \"prompts/init-zh.md\""));
    }

    #[test]
    fn vision_preprocessor_provider_round_trips_through_toml() {
        let toml_str = r#"
            default_provider = "claude"
            vision_preprocessor_provider = "AtomGit-Qwen-Qwen3-VL-32B-Instruct"
            [providers.claude]
            type = "claude"
            model = "claude-sonnet-4-5"
            api_key = "sk-test"
        "#;
        let cfg: Config = toml::from_str(toml_str).expect("parse");
        assert_eq!(
            cfg.vision_preprocessor_provider.as_deref(),
            Some("AtomGit-Qwen-Qwen3-VL-32B-Instruct"),
        );
    }

    /// Helper: minimal Config with one provider, configurable model name +
    /// optional preprocessor key. Used by the can_handle_attached_images tests.
    fn cfg_with(active_model: &str, preprocessor_key: Option<&str>) -> Config {
        let mut providers = std::collections::HashMap::new();
        providers.insert(
            "active".to_string(),
            crate::config::provider::ProviderConfig {
                api_key_is_resolved: false,
                provider_type: "openai".into(),
                api_key: Some("sk-test".into()),
                model: active_model.into(),
                base_url: Some("http://127.0.0.1/".into()),
                system_prompt: None,
                supports_vision: None,
                user_agent: None,
                headers: Default::default(),
                context_window: 8000,
                max_tokens: None,
                thinking_type: None,
                thinking_keep: None,
                reasoning_history: None,
                reasoning_effort: None,
                reasoning_effort_levels: None,
                alias: None,
                desc: None,
                alias_en: None,
                desc_en: None,
                thinking_enabled: None,
                thinking_budget: None,
                skip_tls_verify: false,
                ephemeral: false,
                capable_model: None,
                retry_max_attempts: None,
                response_header_timeout_secs: None,
            },
        );
        Config {
            providers,
            vision_preprocessor_provider: preprocessor_key.map(|s| s.to_string()),
            ..Config::with_default_provider("active")
        }
    }

    #[test]
    fn can_handle_attached_images_true_when_active_provider_accepts_images() {
        // Vision-capable main provider — preprocessor irrelevant.
        let cfg = cfg_with("claude-sonnet-4-5", None);
        assert!(cfg.can_handle_attached_images());
    }

    #[test]
    fn explicit_vision_override_allows_unknown_custom_model() {
        let mut cfg = cfg_with("qwen3.8max", None);
        cfg.providers.get_mut("active").unwrap().supports_vision = Some(true);
        assert!(cfg.can_handle_attached_images());
        assert_eq!(
            cfg.image_attach_support_for_model("qwen3.8max"),
            ImageAttachSupport::Supported
        );
    }

    #[test]
    fn exact_selection_disambiguates_duplicate_wire_model_vision_overrides() {
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "default_model": "account-a/qwen",
            "provider_accounts": {
                "account-a": { "provider": "openai", "api_key": "a" },
                "account-b": { "provider": "openai", "api_key": "b" }
            },
            "models": {
                "account-a/qwen": {
                    "account": "account-a",
                    "model": "qwen3.8max",
                    "supports_vision": false
                },
                "account-b/qwen": {
                    "account": "account-b",
                    "model": "qwen3.8max",
                    "supports_vision": true
                }
            }
        }))
        .unwrap();

        assert_eq!(
            cfg.image_attach_support_for_selection(Some("account-a/qwen"), "qwen3.8max"),
            ImageAttachSupport::Unconfigured
        );
        assert_eq!(
            cfg.image_attach_support_for_selection(Some("account-b/qwen"), "qwen3.8max"),
            ImageAttachSupport::Supported
        );
    }

    #[test]
    fn can_handle_attached_images_false_for_text_only_main_and_no_preprocessor() {
        // The original gate's behaviour: refuse paste.
        let cfg = cfg_with("deepseek-v4-flash", None);
        assert!(!cfg.can_handle_attached_images());
    }

    #[test]
    fn can_handle_attached_images_false_when_preprocessor_key_does_not_resolve() {
        // Configured but the key is missing from `providers`. Must NOT
        // accept the paste — the user would just hit `[图片识别失败]` on
        // every send. Better to surface the error at paste time.
        let cfg = cfg_with("deepseek-v4-flash", Some("NoSuchProvider"));
        assert!(!cfg.can_handle_attached_images());
    }

    #[test]
    fn can_handle_attached_images_false_when_preprocessor_key_is_empty_string() {
        let cfg = cfg_with("deepseek-v4-flash", Some(""));
        assert!(!cfg.can_handle_attached_images());
    }

    #[test]
    fn image_attach_support_distinguishes_unconfigured_from_misconfigured() {
        use super::ImageAttachSupport as S;
        // Text-only main, nothing set → Unconfigured.
        assert_eq!(
            cfg_with("deepseek-v4-flash", None).image_attach_support(),
            S::Unconfigured
        );
        // Empty string is treated as unset, not a misconfigured name.
        assert_eq!(
            cfg_with("deepseek-v4-flash", Some("")).image_attach_support(),
            S::Unconfigured
        );
        // Configured but the name doesn't resolve → names the offending value
        // so the gate can say "typo" instead of the misleading "未配置".
        assert_eq!(
            cfg_with("deepseek-v4-flash", Some("NoSuchProvider")).image_attach_support(),
            S::PreprocessorUnresolvable("NoSuchProvider".to_string())
        );
        // Active vision model → Supported regardless of preprocessor.
        assert_eq!(
            cfg_with("claude-sonnet-4-5", None).image_attach_support(),
            S::Supported
        );
    }

    #[test]
    fn can_handle_attached_images_true_when_preprocessor_resolves() {
        // Main is text-only but a preprocessor is configured + present.
        let mut cfg = cfg_with("deepseek-v4-flash", Some("vl-helper"));
        cfg.providers.insert(
            "vl-helper".into(),
            crate::config::provider::ProviderConfig {
                api_key_is_resolved: false,
                provider_type: "openai".into(),
                api_key: Some("sk-vl".into()),
                model: "Qwen/Qwen3-VL-32B-Instruct".into(),
                base_url: Some("http://127.0.0.1/".into()),
                system_prompt: None,
                supports_vision: None,
                user_agent: None,
                headers: Default::default(),
                context_window: 8000,
                max_tokens: None,
                thinking_type: None,
                thinking_keep: None,
                reasoning_history: None,
                reasoning_effort: None,
                reasoning_effort_levels: None,
                alias: None,
                desc: None,
                alias_en: None,
                desc_en: None,
                thinking_enabled: None,
                thinking_budget: None,
                skip_tls_verify: false,
                ephemeral: false,
                capable_model: None,
                retry_max_attempts: None,
                response_header_timeout_secs: None,
            },
        );
        assert!(cfg.can_handle_attached_images());
    }

    #[test]
    fn explicit_runtime_model_overrides_persisted_default_for_image_support() {
        use super::ImageAttachSupport as S;

        let vision_default = cfg_with("claude-sonnet-4-5", None);
        assert_eq!(
            vision_default.image_attach_support_for_model("deepseek-v4-flash"),
            S::Unconfigured,
            "a text-only runtime must not inherit vision support from the default"
        );

        let text_default = cfg_with("deepseek-v4-flash", None);
        assert_eq!(
            text_default.image_attach_support_for_model("qwen3-vl-plus"),
            S::Supported,
            "a vision runtime must not be rejected because the default is text-only"
        );
    }
}

#[cfg(test)]
mod reflection_config_tests {
    use super::*;

    #[test]
    fn legacy_reflection_cadence_field_is_silently_ignored() {
        // Older configs in the wild still carry `reflection_cadence = 7`
        // (the field's value at the time the mechanism was removed).
        // toml + serde's default permissiveness means the unknown field
        // is dropped without erroring; this test pins that behaviour so
        // an accidental `#[serde(deny_unknown_fields)]` later doesn't
        // start rejecting users' on-disk configs.
        let toml_text = r#"
default_provider = "claude"
reflection_cadence = 7
[providers]
"#;
        let _cfg: Config = toml::from_str(toml_text).expect("legacy field ignored");
    }

    #[test]
    fn subagent_round_budget_defaults_to_unbounded_and_preserves_explicit_limits() {
        for input in ["", "[subagent]", "[subagent]\nmax_rounds = 0"] {
            let cfg: Config = toml::from_str(input).unwrap();
            assert_eq!(cfg.subagent.max_rounds, 0);
            assert_eq!(cfg.subagent.max_concurrent, 3);
        }
        let cfg: Config = toml::from_str("[subagent]\nmax_rounds = 200").unwrap();
        assert_eq!(
            cfg.subagent.max_rounds, 200,
            "existing explicit budgets survive"
        );
    }

    #[test]
    fn legacy_dead_keys_still_parse() {
        // Keys that were parsed and then read by nothing, removed from the schema.
        // Files in the wild still carry them — config.example.toml shipped them —
        // and the live values beside them must keep their meaning.
        let toml_text = r#"
auto_commit = true
[providers]
[subagent]
enabled = false
initial_turns = 4
max_turns = 12
timeout_secs = 900
max_concurrent = 5
max_rounds = 42
"#;
        let cfg: Config = toml::from_str(toml_text).expect("dead keys are ignored");
        assert_eq!(cfg.subagent.max_concurrent, 5);
        assert_eq!(cfg.subagent.max_rounds, 42);
    }

    #[test]
    fn team_capacity_is_independent_of_subagent_concurrency() {
        let cfg: Config = toml::from_str(
            r#"
[subagent]
max_concurrent = 1
"#,
        )
        .expect("config parses");

        assert_eq!(cfg.subagent.max_concurrent, 1);
        assert_eq!(cfg.team.max_members, 6);
    }

    #[test]
    fn notifications_default_when_missing_from_toml() {
        let toml_text = r#"
default_provider = "claude"
[providers]
"#;
        let cfg: Config = toml::from_str(toml_text).expect("parses config");
        assert!(cfg.notifications.enabled);
        assert_eq!(cfg.notifications.min_duration_secs, 8);
        assert!(cfg.notifications.terminal);
        assert!(cfg.notifications.system);
        assert!(cfg.notifications.bell);
        assert!(cfg.notifications.background_only);
    }
}

#[cfg(test)]
mod telemetry_section_tests {
    use super::*;

    #[test]
    fn missing_telemetry_section_uses_defaults() {
        let s = r#"
default_provider = "claude"
[providers]
"#;
        let c: Config = toml::from_str(s).unwrap();
        assert!(c.telemetry.enabled.is_none());
    }

    #[test]
    fn telemetry_section_roundtrip() {
        let s = r#"
default_provider = "claude"
[providers]
[telemetry]
enabled = false
endpoint = "https://test.example/v1"
"#;
        let c: Config = toml::from_str(s).unwrap();
        assert_eq!(c.telemetry.enabled, Some(false));
        assert_eq!(
            c.telemetry.endpoint.as_deref(),
            Some("https://test.example/v1")
        );
    }

    #[test]
    fn saved_config_preserves_explicit_telemetry_section() {
        let tmp = std::env::temp_dir().join(format!(
            "atomcode_cfg_telemetry_rt_{}.toml",
            std::process::id()
        ));
        let cfg = Config {
            default_provider: "p".to_string(),
            telemetry: TelemetryConfig {
                enabled: Some(false),
                endpoint: Some("https://telemetry.example/v1".to_string()),
            },
            ..Config::default()
        };

        cfg.save(&tmp).unwrap();
        let text = std::fs::read_to_string(&tmp).unwrap();
        assert!(text.contains("[telemetry]"));
        assert!(text.contains("enabled = false"));
        assert!(text.contains("endpoint = \"https://telemetry.example/v1\""));

        let reloaded = Config::load(&tmp).unwrap();
        assert_eq!(reloaded.telemetry.enabled, Some(false));
        assert_eq!(
            reloaded.telemetry.endpoint.as_deref(),
            Some("https://telemetry.example/v1")
        );
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod provider_accounts_model_profiles_tests {
    use super::*;

    const NEW_SCHEMA: &str = r#"
default_provider = ""
default_model = "aliyun-default/qwen3-coder-plus"

[provider_accounts.aliyun-default]
provider = "aliyun"
api_key = "sk-secret"

[models."aliyun-default/qwen3-coder-plus"]
account = "aliyun-default"
model = "qwen3-coder-plus"
context_window = 131072

[models."aliyun-default/qwen3-max"]
account = "aliyun-default"
model = "qwen3-max"
context_window = 131072
capable_model = 5
"#;

    #[test]
    fn imported_accounts_never_resolve_an_unrelated_api_key() {
        let previous = std::env::var_os("ATOMCODE_API_KEY");
        std::env::set_var("ATOMCODE_API_KEY", "ambient-key");
        let config: Config = toml::from_str(
            r#"
[provider_accounts.explicit]
provider = "openai-compatible"
base_url = "https://example.invalid/v1"
disable_api_key_fallback = true
api_key = "${ATOMCODE_TEST_MIGRATION_UNSET_KEY}"
[models.explicit-model]
account = "explicit"
model = "demo"

[provider_accounts.anonymous]
provider = "openai-compatible"
base_url = "https://example.invalid/v1"
disable_api_key_fallback = true
[models.anonymous-model]
account = "anonymous"
model = "demo"
"#,
        )
        .unwrap();
        let missing = config.resolve_model(Some("explicit-model"));
        let explicit_endpoint = config.account_endpoint("explicit").unwrap();
        let anonymous = config.resolve_model(Some("anonymous-model")).unwrap();
        let projected_key = anonymous.to_provider_config().resolved_api_key();
        match previous {
            Some(value) => std::env::set_var("ATOMCODE_API_KEY", value),
            None => std::env::remove_var("ATOMCODE_API_KEY"),
        }

        assert!(missing.unwrap_err().is::<MissingBoundApiKey>());
        assert!(explicit_endpoint.api_key.is_none());
        assert!(anonymous.api_key.is_none());
        assert!(projected_key.is_none());
    }

    #[test]
    fn new_schema_parses_accounts_models_and_default_model() {
        let cfg: Config = toml::from_str(NEW_SCHEMA).unwrap();
        assert_eq!(cfg.provider_accounts.len(), 1);
        assert_eq!(cfg.provider_accounts["aliyun-default"].provider, "aliyun");
        assert_eq!(cfg.models.len(), 2);
        assert_eq!(
            cfg.models["aliyun-default/qwen3-coder-plus"].model,
            "qwen3-coder-plus"
        );
        assert_eq!(
            cfg.models["aliyun-default/qwen3-max"].capable_model,
            Some(5)
        );
        assert_eq!(
            cfg.default_model.as_deref(),
            Some("aliyun-default/qwen3-coder-plus")
        );
    }

    #[test]
    fn new_schema_round_trips_through_serialize() {
        let cfg: Config = toml::from_str(NEW_SCHEMA).unwrap();
        let rendered = cfg.serialize_for_disk(None).unwrap();
        let reparsed: Config = toml::from_str(&rendered).unwrap();
        assert_eq!(reparsed.default_model, cfg.default_model);
        assert_eq!(reparsed.provider_accounts.len(), 1);
        assert_eq!(reparsed.models.len(), 2);
        assert_eq!(
            reparsed.models["aliyun-default/qwen3-max"].context_window,
            131072
        );
    }

    #[test]
    fn ephemeral_account_and_its_models_are_not_serialized() {
        let mut cfg: Config = toml::from_str(NEW_SCHEMA).unwrap();
        cfg.provider_accounts.insert(
            "oauth-live".into(),
            provider::ProviderAccountConfig {
                disable_api_key_fallback: false,
                provider: "openai".into(),
                display_name: None,
                api_key: Some("sk-runtime-only".into()),
                base_url: None,
                user_agent: None,
                headers: Default::default(),
                skip_tls_verify: false,
                enterprise_url: None,
                ephemeral: true,
            },
        );
        cfg.models.insert(
            "oauth-live/gpt".into(),
            provider::ModelProfileConfig {
                account: "oauth-live".into(),
                model: "gpt-x".into(),
                display_name: None,
                system_prompt: None,
                supports_vision: None,
                context_window: 128_000,
                effective_window: None,
                max_tokens: None,
                capable_model: None,
                note: None,
                retry_max_attempts: None,
                response_header_timeout_secs: None,
                origin: None,
                rank: None,
                thinking_type: None,
                thinking_keep: None,
                reasoning_history: None,
                reasoning_effort: None,
                reasoning_effort_levels: None,
                alias: None,
                desc: None,
                alias_en: None,
                desc_en: None,
                thinking_enabled: None,
                thinking_budget: None,
            },
        );
        let rendered = cfg.serialize_for_disk(None).unwrap();
        assert!(
            !rendered.contains("sk-runtime-only"),
            "ephemeral account credential leaked into saved config"
        );
        assert!(
            !rendered.contains("oauth-live"),
            "ephemeral account persisted"
        );
        // The persistent account + models survive.
        assert!(rendered.contains("aliyun-default"));
    }

    #[test]
    fn only_a_smaller_positive_effective_window_is_a_budget() {
        let resolve = |window: serde_json::Value| {
            let cfg: Config = serde_json::from_value(serde_json::json!({
                "provider_accounts": { "acc": { "provider": "openai", "api_key": "sk-x" } },
                "models": { "acc/m": {
                    "account": "acc", "model": "m",
                    "context_window": 1000, "effective_window": window
                } }
            }))
            .unwrap();
            (
                cfg.resolve_model(Some("acc/m")).unwrap().effective_window,
                cfg.validate_provider_accounts_and_models().join("\n"),
            )
        };
        assert_eq!(resolve(serde_json::Value::Null), (None, String::new()));
        assert_eq!(resolve(400.into()), (Some(400), String::new()));
        assert_eq!(resolve(1000.into()), (None, String::new()));
        for bad in [0, 1001] {
            let (budget, said) = resolve(bad.into());
            assert_eq!(budget, None);
            assert!(
                said.contains(&format!("effective_window = {bad}")) && said.contains("ignored"),
                "{said}"
            );
        }
    }

    #[test]
    fn validation_catches_bad_references_and_limits() {
        let mut cfg = Config::default();
        cfg.provider_accounts.insert(
            "corp".into(),
            provider::ProviderAccountConfig {
                disable_api_key_fallback: false,
                provider: "openai-compatible".into(), // no default endpoint…
                display_name: None,
                api_key: None,
                base_url: None, // …and none supplied → error
                user_agent: None,
                headers: Default::default(),
                skip_tls_verify: false,
                enterprise_url: None,
                ephemeral: false,
            },
        );
        cfg.models.insert(
            "corp/bad".into(),
            provider::ModelProfileConfig {
                account: "does-not-exist".into(), // dangling reference → error
                model: "".into(),                 // empty model → error
                display_name: None,
                system_prompt: None,
                supports_vision: None,
                context_window: 0, // zero window → error
                effective_window: None,
                max_tokens: None,
                capable_model: None,
                note: None,
                retry_max_attempts: None,
                response_header_timeout_secs: None,
                origin: None,
                rank: None,
                thinking_type: None,
                thinking_keep: None,
                reasoning_history: None,
                reasoning_effort: None,
                reasoning_effort_levels: None,
                alias: None,
                desc: None,
                alias_en: None,
                desc_en: None,
                thinking_enabled: None,
                thinking_budget: None,
            },
        );
        cfg.default_model = Some("nope".into()); // unresolvable default → error

        let diags = cfg.validate_provider_accounts_and_models();
        assert!(
            diags.iter().any(|d| d.contains("no default endpoint")),
            "{diags:?}"
        );
        assert!(
            diags.iter().any(|d| d.contains("unknown account")),
            "{diags:?}"
        );
        assert!(
            diags.iter().any(|d| d.contains("missing `model`")),
            "{diags:?}"
        );
        assert!(
            diags.iter().any(|d| d.contains("context_window = 0")),
            "{diags:?}"
        );
        assert!(
            diags.iter().any(|d| d.contains("default_model")),
            "{diags:?}"
        );
    }

    #[test]
    fn valid_new_schema_passes_validation() {
        let cfg: Config = toml::from_str(NEW_SCHEMA).unwrap();
        assert!(
            cfg.validate_provider_accounts_and_models().is_empty(),
            "{:?}",
            cfg.validate_provider_accounts_and_models()
        );
    }
}

#[cfg(test)]
mod legacy_projection_tests {
    use super::*;

    struct EnvRestore {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvRestore {
        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.take() {
                std::env::set_var(self.key, previous);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    const LEGACY: &str = r#"
default_provider = "MyDeepSeek"

[providers.MyDeepSeek]
type = "openai"
base_url = "https://api.deepseek.com/v1"
api_key = "sk-legacy"
model = "deepseek-chat"
context_window = 128000
capable_model = 3

[providers.MyDeepSeek.headers]
X-Custom-Auth = "legacy-header-secret"
"#;

    #[test]
    fn legacy_provider_projects_to_synthetic_account_and_model() {
        let cfg: Config = toml::from_str(LEGACY).unwrap();
        let accounts = cfg.logical_accounts();
        let a = accounts.get("MyDeepSeek").expect("synthetic account");
        assert_eq!(a.provider, "openai");
        assert_eq!(a.base_url.as_deref(), Some("https://api.deepseek.com/v1"));
        assert_eq!(a.api_key.as_deref(), Some("sk-legacy"));
        // A legacy flat entry carries custom headers like any account: the
        // connection editor writes them in place, and the projection must not
        // drop them on the way to the runtime.
        let got = a.headers.iter().collect::<Vec<_>>();
        assert_eq!(
            got,
            vec![("x-custom-auth", "legacy-header-secret")],
            "legacy headers survive the projection: {got:?}"
        );

        let models = cfg.logical_models();
        let m = models.get("MyDeepSeek").expect("synthetic model");
        assert_eq!(m.account, "MyDeepSeek");
        assert_eq!(m.model, "deepseek-chat");
        assert_eq!(m.context_window, 128000);
        assert_eq!(m.capable_model, Some(3));

        assert_eq!(
            cfg.effective_model_selection().as_deref(),
            Some("MyDeepSeek")
        );

        // And the resolution the provider factory consumes carries them too.
        let resolved = cfg.resolve_model(None).expect("legacy resolves");
        let got = resolved.headers.iter().collect::<Vec<_>>();
        assert_eq!(
            got,
            vec![("x-custom-auth", "legacy-header-secret")],
            "resolved model keeps the legacy headers: {got:?}"
        );
    }

    #[test]
    fn mixed_schema_catalog_includes_legacy_and_new() {
        let toml = format!(
            "{LEGACY}\n[provider_accounts.corp]\nprovider = \"openai-compatible\"\nbase_url = \"https://llm.corp/v1\"\n\n[models.\"corp/code\"]\naccount = \"corp\"\nmodel = \"corp-code\"\ncontext_window = 200000\n"
        );
        let cfg: Config = toml::from_str(&toml).unwrap();
        let accounts = cfg.logical_accounts();
        assert!(accounts.contains_key("MyDeepSeek"), "legacy projected");
        assert!(accounts.contains_key("corp"), "new-schema account");
        let models = cfg.logical_models();
        assert!(models.contains_key("MyDeepSeek"));
        assert!(models.contains_key("corp/code"));
        assert!(cfg.validate_provider_accounts_and_models().is_empty());
    }

    #[test]
    fn new_schema_wins_on_id_collision_with_diagnostic() {
        let toml = r#"
default_provider = "dup"

[providers.dup]
type = "openai"
base_url = "https://legacy/v1"
model = "legacy-model"
context_window = 64000

[provider_accounts.dup]
provider = "deepseek"

[models.dup]
account = "dup"
model = "new-model"
context_window = 131072
"#;
        let cfg: Config = toml::from_str(toml).unwrap();
        // New-schema entries win.
        assert_eq!(cfg.logical_accounts()["dup"].provider, "deepseek");
        assert_eq!(cfg.logical_models()["dup"].model, "new-model");
        // …and the collision is reported, not silent.
        let diags = cfg.model_catalog_collisions();
        assert_eq!(diags.len(), 2, "{diags:?}");
        assert!(diags.iter().all(|d| d.contains("dup")));
    }

    #[test]
    fn effective_selection_prefers_default_model_over_default_provider() {
        let toml = "default_provider = \"X\"\ndefault_model = \"acc/y\"\n\n[provider_accounts.acc]\nprovider = \"openai\"\n\n[models.\"acc/y\"]\naccount = \"acc\"\nmodel = \"y\"\ncontext_window = 8000\n";
        let cfg: Config = toml::from_str(toml).unwrap();
        assert_eq!(cfg.effective_model_selection().as_deref(), Some("acc/y"));
    }

    #[test]
    fn upgrade_legacy_provider_moves_entry_and_repoints_default() {
        let mut cfg: Config = toml::from_str(LEGACY).unwrap();
        cfg.upgrade_legacy_provider("MyDeepSeek").unwrap();
        assert!(!cfg.providers.contains_key("MyDeepSeek"), "legacy removed");
        assert!(cfg.provider_accounts.contains_key("MyDeepSeek"));
        assert!(cfg.models.contains_key("MyDeepSeek"));
        assert_eq!(cfg.default_model.as_deref(), Some("MyDeepSeek"));
        // Unknown / colliding upgrades error rather than corrupt.
        assert!(cfg.upgrade_legacy_provider("nope").is_err());
        let mut legacy2: Config = toml::from_str(LEGACY).unwrap();
        legacy2.provider_accounts.insert(
            "MyDeepSeek".into(),
            provider::ProviderAccountConfig {
                disable_api_key_fallback: false,
                provider: "deepseek".into(),
                display_name: None,
                api_key: None,
                base_url: None,
                user_agent: None,
                headers: Default::default(),
                skip_tls_verify: false,
                enterprise_url: None,
                ephemeral: false,
            },
        );
        assert!(legacy2.upgrade_legacy_provider("MyDeepSeek").is_err());
    }

    #[test]
    fn model_referencing_a_legacy_provider_account_validates_and_resolves() {
        // A new-schema model may point its `account` at a legacy provider name
        // (which projects to a synthetic account). Validation must accept it and
        // resolution must succeed.
        let toml = "default_model = \"leg/extra\"\n\n[providers.leg]\ntype = \"openai\"\nbase_url = \"https://api.deepseek.com/v1\"\napi_key = \"sk-leg\"\nmodel = \"deepseek-chat\"\ncontext_window = 128000\n\n[models.\"leg/extra\"]\naccount = \"leg\"\nmodel = \"deepseek-coder\"\ncontext_window = 131072\n";
        let cfg: Config = toml::from_str(toml).unwrap();
        assert!(
            cfg.validate_provider_accounts_and_models().is_empty(),
            "{:?}",
            cfg.validate_provider_accounts_and_models()
        );
        let r = cfg.resolve_model(None).unwrap();
        assert_eq!(r.model, "deepseek-coder");
        assert_eq!(r.api_key.as_deref(), Some("sk-leg"));
        assert_eq!(r.base_url.as_deref(), Some("https://api.deepseek.com/v1"));
    }

    #[test]
    fn legacy_only_config_is_not_rewritten_on_serialize() {
        let cfg: Config = toml::from_str(LEGACY).unwrap();
        let rendered = cfg.serialize_for_disk(None).unwrap();
        assert!(
            rendered.contains("[providers.MyDeepSeek]"),
            "legacy section kept verbatim"
        );
        assert!(
            !rendered.contains("[provider_accounts"),
            "load/serialize must not auto-upgrade legacy into the new schema"
        );
    }

    #[test]
    fn provider_config_for_selection_covers_legacy_and_new_schema() {
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "providers": { "leg": { "type": "openai", "base_url": "https://legacy/v1", "model": "m", "context_window": 8000 } },
            "provider_accounts": { "acc": { "provider": "deepseek", "base_url": "https://mirror/v1" } },
            "models": { "acc/ds": { "account": "acc", "model": "deepseek-chat", "context_window": 131072 } }
        }))
        .unwrap();
        // Legacy provider returned verbatim.
        let leg = cfg.provider_config_for_selection("leg").unwrap();
        assert_eq!(leg.model, "m");
        assert_eq!(leg.base_url.as_deref(), Some("https://legacy/v1"));
        // New-schema model id reconstructs a ProviderConfig via resolve_model.
        let new = cfg.provider_config_for_selection("acc/ds").unwrap();
        assert_eq!(new.model, "deepseek-chat");
        assert_eq!(new.base_url.as_deref(), Some("https://mirror/v1"));
        assert_eq!(new.context_window, 131072);
        assert!(!new.ephemeral);
        // Unknown id → None.
        assert!(cfg.provider_config_for_selection("nope").is_none());
        assert!(cfg.selection_exists("leg") && cfg.selection_exists("acc/ds"));
        assert!(!cfg.selection_exists("nope"));
    }

    #[test]
    fn active_provider_resolves_new_schema_when_providers_empty() {
        // A CodingPlan-style config: everything in the new schema, no legacy
        // `[providers.*]`. active_provider must still resolve (regression: it
        // used to read only config.providers → Err → footer "未配置").
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "default_model": "AtomGit-deepseek-v4-flash",
            "provider_accounts": { "AtomGit": { "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1" } },
            "models": { "AtomGit-deepseek-v4-flash": { "account": "AtomGit", "model": "deepseek-v4-flash", "context_window": 128000 } }
        }))
        .unwrap();
        assert!(cfg.providers.is_empty());
        let p = cfg.active_provider(None).unwrap();
        assert_eq!(p.model, "deepseek-v4-flash");
        assert_eq!(
            p.base_url.as_deref(),
            Some("https://llm-api.atomgit.com/v1")
        );
        // Falls back to a catalog model when the selection is dangling.
        let p2 = cfg.active_provider(Some("nope")).unwrap();
        assert_eq!(p2.model, "deepseek-v4-flash");
    }

    #[test]
    fn update_selection_reasoning_writes_to_correct_schema() {
        let mut cfg: Config = serde_json::from_value(serde_json::json!({
            "providers": { "leg": { "type": "openai", "base_url": "https://legacy/v1", "model": "m", "context_window": 8000 } },
            "provider_accounts": { "acc": { "provider": "deepseek" } },
            "models": { "acc/ds": { "account": "acc", "model": "deepseek-chat", "context_window": 131072 } }
        }))
        .unwrap();
        // New-schema model — covers the full reasoning/thinking field set.
        assert!(cfg.update_selection_reasoning("acc/ds", |r| {
            *r.thinking_enabled = Some(true);
            *r.reasoning_effort = Some("high".into());
            *r.thinking_type = Some("enabled".into());
            *r.thinking_keep = Some("all".into());
        }));
        assert_eq!(cfg.models["acc/ds"].thinking_enabled, Some(true));
        assert_eq!(
            cfg.models["acc/ds"].reasoning_effort.as_deref(),
            Some("high")
        );
        assert_eq!(
            cfg.models["acc/ds"].thinking_type.as_deref(),
            Some("enabled")
        );
        assert_eq!(cfg.models["acc/ds"].thinking_keep.as_deref(), Some("all"));
        // Legacy provider.
        assert!(cfg.update_selection_reasoning("leg", |r| *r.thinking_budget = Some(2048)));
        assert_eq!(cfg.providers["leg"].thinking_budget, Some(2048));
        // Unknown id → false, no write.
        assert!(!cfg.update_selection_reasoning("nope", |r| *r.thinking_enabled = Some(false)));
    }

    #[test]
    fn codingplan_flat_providers_fold_into_grouped_accounts() {
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "providers": {
                "AtomGit-GLM-5.2": { "type": "openai", "base_url": "https://llm-api.atomgit.com/v1", "model": "GLM-5.2", "context_window": 64000 },
                "AtomGit-Qwen": { "type": "openai", "base_url": "https://llm-api.atomgit.com/v1", "model": "Qwen", "context_window": 64000 },
                "AtomGit-anthropic-claude": { "type": "claude", "base_url": "https://llm-api.atomgit.com/v1", "model": "claude-3.5", "context_window": 200000 },
                "my-openai": { "type": "openai", "base_url": "https://api.openai.com/v1", "model": "gpt-4", "context_window": 128000 }
            }
        }))
        .unwrap();
        // Keys stay written under the historical prefix on purpose: this also
        // exercises the path a config predating a prefix change takes. The
        // account ids they fold into follow the *configured* prefix, so derive
        // them rather than spelling a vendor name.
        let openai_account = codingplan_group_account_id("openai");
        let claude_account = codingplan_group_account_id("claude");

        let accounts = cfg.logical_accounts();
        // Two openai CodingPlan models collapse into ONE account; claude gets its
        // own; the user's manual provider is untouched.
        assert!(accounts.contains_key(openai_account));
        assert!(accounts.contains_key(claude_account));
        assert!(accounts.contains_key("my-openai"));
        assert!(!accounts.contains_key("AtomGit-GLM-5.2"), "folded away");
        assert!(!accounts.contains_key("AtomGit-Qwen"), "folded away");

        let models = cfg.logical_models();
        // Model ids stay = legacy provider keys (default_provider stays resolvable),
        // only the parent account folds.
        assert_eq!(models["AtomGit-GLM-5.2"].account, openai_account);
        assert_eq!(models["AtomGit-Qwen"].account, openai_account);
        assert_eq!(models["AtomGit-anthropic-claude"].account, claude_account);
        assert_eq!(models["my-openai"].account, "my-openai");

        // Resolving by the stable legacy id still works and keeps the gateway
        // base_url (so the OAuth request signer still fires).
        let r = cfg.resolve_model(Some("AtomGit-GLM-5.2")).unwrap();
        assert_eq!(r.account_id, openai_account);
        assert_eq!(r.model, "GLM-5.2");
        assert_eq!(r.provider_type, "openai");
        assert!(r.base_url.as_deref().unwrap().contains("atomgit"));
        let c = cfg.resolve_model(Some("AtomGit-anthropic-claude")).unwrap();
        assert_eq!(c.account_id, claude_account);
        assert_eq!(c.provider_type, "anthropic");
    }

    #[test]
    fn resolve_model_resolves_a_legacy_selection() {
        let cfg: Config = toml::from_str(LEGACY).unwrap();
        let r = cfg.resolve_model(None).unwrap();
        assert_eq!(r.selection_id, "MyDeepSeek");
        assert_eq!(r.account_id, "MyDeepSeek");
        assert_eq!(r.provider_type, "openai");
        assert_eq!(r.base_url.as_deref(), Some("https://api.deepseek.com/v1"));
        assert_eq!(r.api_key.as_deref(), Some("sk-legacy"));
        assert_eq!(r.model, "deepseek-chat");
        assert_eq!(r.context_window, 128000);
        assert_eq!(r.capable_model, Some(3));
    }

    #[test]
    fn deepseek_messages_survives_new_and_legacy_config_resolution() {
        for input in [
            r#"default_model = "native/flash"
[provider_accounts.native]
provider = "deepseek-messages"
api_key = "test-key"
[models."native/flash"]
account = "native"
model = "deepseek-flash"
context_window = 1000000
thinking_enabled = true
reasoning_effort = "high"
reasoning_effort_levels = ["low", "high", "max"]
"#,
            r#"default_provider = "native"
[providers.native]
type = "deepseek-messages"
api_key = "test-key"
base_url = "https://api.deepseek.com/anthropic"
model = "deepseek-flash"
context_window = 1000000
thinking_enabled = true
reasoning_effort = "high"
reasoning_effort_levels = ["low", "high", "max"]
"#,
        ] {
            let config: Config = toml::from_str(input).unwrap();
            let resolved = config.resolve_model(None).unwrap();
            assert_eq!(resolved.provider_type, "deepseek-messages");
            assert_eq!(
                resolved.base_url.as_deref(),
                Some("https://api.deepseek.com/anthropic")
            );
            assert_eq!(resolved.thinking_enabled, Some(true));
            assert_eq!(resolved.reasoning_effort.as_deref(), Some("high"));
        }
    }

    /// `[providers.*]` names its protocol in `type`. An account that uses the
    /// same name speaks the same protocol, instead of becoming an OpenAI one.
    #[test]
    fn an_account_takes_the_protocol_names_a_provider_entry_takes() {
        for (name, wire) in [
            ("claude", "anthropic"),
            ("anthropic", "anthropic"),
            ("responses", "responses"),
            ("deepseek-messages", "deepseek-messages"),
            ("ollama", "ollama"),
            ("opencode", "openai"),
            ("openai", "openai"),
        ] {
            let account = format!(
                "default_model = \"m\"\n[provider_accounts.a]\nprovider = \"{name}\"\n\
                 base_url = \"https://gw.example/v1\"\napi_key = \"k\"\n\
                 [models.m]\naccount = \"a\"\nmodel = \"x\"\n"
            );
            let entry = format!(
                "default_provider = \"m\"\n[providers.m]\ntype = \"{name}\"\n\
                 base_url = \"https://gw.example/v1\"\napi_key = \"k\"\nmodel = \"x\"\n"
            );
            for input in [account, entry] {
                let config: Config = toml::from_str(&input).unwrap();
                let resolved = config.resolve_model(None).unwrap();
                assert_eq!(resolved.provider_type, wire, "{input}");
            }
        }
    }

    #[test]
    fn an_account_named_claude_has_what_the_anthropic_one_has() {
        let _env = EnvRestore::set("ANTHROPIC_API_KEY", "sk-ant-test");
        let config: Config = toml::from_str(
            "default_model = \"m\"\n[provider_accounts.a]\nprovider = \"claude\"\n\
             [models.m]\naccount = \"a\"\nmodel = \"claude-haiku-5-5\"\n",
        )
        .unwrap();
        assert_eq!(
            config.validate_provider_accounts_and_models(),
            Vec::<String>::new()
        );
        // What a screen matches against the presets it offers.
        assert_eq!(config.provider_accounts["a"].provider, "anthropic");
        let resolved = config.resolve_model(None).unwrap();
        assert_eq!(
            resolved.base_url.as_deref(),
            Some("https://api.anthropic.com")
        );
        assert_eq!(resolved.api_key.as_deref(), Some("sk-ant-test"));
    }

    #[test]
    fn resolve_model_uses_preset_default_base_url_when_account_omits_it() {
        let toml = "default_model = \"acc/ds\"\n\n[provider_accounts.acc]\nprovider = \"deepseek\"\napi_key = \"sk-x\"\n\n[models.\"acc/ds\"]\naccount = \"acc\"\nmodel = \"deepseek-chat\"\ncontext_window = 131072\n";
        let cfg: Config = toml::from_str(toml).unwrap();
        let r = cfg.resolve_model(None).unwrap();
        assert_eq!(r.provider_id, "deepseek");
        assert_eq!(r.provider_type, "openai");
        // Falls back to the deepseek preset's default endpoint.
        assert_eq!(r.base_url.as_deref(), Some("https://api.deepseek.com/v1"));
    }

    #[test]
    fn opencode_resolves_vendor_preset_for_new_and_legacy_schema() {
        let _env = EnvRestore::set("OPENCODE_API_KEY", "sk-opencode-test");
        let new_schema = r#"
default_model = "zen/model"

[provider_accounts.zen]
provider = "opencode"

[models."zen/model"]
account = "zen"
model = "deepseek-v3.2"
context_window = 131072
"#;
        let cfg: Config = toml::from_str(new_schema).unwrap();
        let resolved = cfg.resolve_model(None).unwrap();
        assert_eq!(resolved.provider_id, "opencode");
        assert_eq!(resolved.provider_type, "openai");
        assert_eq!(resolved.api_key.as_deref(), Some("sk-opencode-test"));
        assert_eq!(
            resolved.base_url.as_deref(),
            Some("https://opencode.ai/zen/v1")
        );

        let legacy = r#"
default_provider = "zen"

[providers.zen]
type = "opencode"
model = "deepseek-v3.2"
context_window = 131072
"#;
        let cfg: Config = toml::from_str(legacy).unwrap();
        let resolved = cfg.resolve_model(None).unwrap();
        assert_eq!(resolved.provider_id, "opencode");
        assert_eq!(resolved.provider_type, "openai");
        assert_eq!(resolved.api_key.as_deref(), Some("sk-opencode-test"));
        assert_eq!(
            resolved.base_url.as_deref(),
            Some("https://opencode.ai/zen/v1")
        );
    }

    #[test]
    fn account_base_url_overrides_preset_default() {
        let toml = "default_model = \"acc/ds\"\n\n[provider_accounts.acc]\nprovider = \"deepseek\"\nbase_url = \"https://mirror.internal/v1\"\n\n[models.\"acc/ds\"]\naccount = \"acc\"\nmodel = \"deepseek-chat\"\ncontext_window = 131072\n";
        let cfg: Config = toml::from_str(toml).unwrap();
        assert_eq!(
            cfg.resolve_model(None).unwrap().base_url.as_deref(),
            Some("https://mirror.internal/v1")
        );
    }

    #[test]
    fn resolve_model_errors_are_secret_safe() {
        // A resolution failure must never echo an account credential.
        let toml = "default_model = \"missing\"\n\n[provider_accounts.acc]\nprovider = \"openai\"\napi_key = \"sk-SUPER-SECRET-XYZ\"\n\n[models.\"acc/m\"]\naccount = \"acc\"\nmodel = \"gpt\"\ncontext_window = 8000\n";
        let cfg: Config = toml::from_str(toml).unwrap();
        let err = cfg.resolve_model(None).unwrap_err().to_string();
        assert!(err.contains("missing"), "{err}");
        assert!(
            !err.contains("SUPER-SECRET"),
            "credential leaked in error: {err}"
        );
    }

    #[test]
    fn resolve_model_errors_without_a_selection() {
        let cfg = Config::default(); // no default_model, empty default_provider
        assert!(cfg.resolve_model(None).is_err());
    }

    #[test]
    fn default_context_window_routes_through_resolution() {
        // Legacy: equals providers[default_provider].context_window (128000).
        let legacy: Config = toml::from_str(LEGACY).unwrap();
        assert_eq!(legacy.default_context_window(), 128000);
        // New schema: equals the selected model profile's window.
        let toml = "default_model = \"acc/ds\"\n\n[provider_accounts.acc]\nprovider = \"deepseek\"\napi_key = \"sk-x\"\n\n[models.\"acc/ds\"]\naccount = \"acc\"\nmodel = \"deepseek-chat\"\ncontext_window = 200000\n";
        let cfg: Config = toml::from_str(toml).unwrap();
        assert_eq!(cfg.default_context_window(), 200000);
    }

    #[test]
    fn disambiguating_channel_label_only_fires_on_a_shared_model_name() {
        // Two accounts expose the SAME wire model name; a third is unique.
        let toml = r#"
default_model = "atomgit/ds"
[provider_accounts.atomgit]
provider = "openai"
display_name = "AtomGit"
[provider_accounts.taotoken]
provider = "openai"
[models."atomgit/ds"]
account = "atomgit"
model = "deepseek-v4-flash"
[models."taotoken/ds"]
account = "taotoken"
model = "deepseek-v4-flash"
[models."atomgit/glm"]
account = "atomgit"
model = "glm-5.1"
"#;
        let cfg: Config = toml::from_str(toml).unwrap();

        // Shared name → the owning account's display_name.
        assert_eq!(
            cfg.disambiguating_channel_label("atomgit/ds").as_deref(),
            Some("AtomGit")
        );
        // Shared name, account WITHOUT display_name → fall back to the account id.
        assert_eq!(
            cfg.disambiguating_channel_label("taotoken/ds").as_deref(),
            Some("taotoken")
        );
        // Unique wire name → no suffix.
        assert_eq!(cfg.disambiguating_channel_label("atomgit/glm"), None);
        // Unknown / empty selection → no suffix (never panics).
        assert_eq!(cfg.disambiguating_channel_label("nope"), None);
        assert_eq!(cfg.disambiguating_channel_label(""), None);
    }

    #[test]
    fn disambiguating_channel_label_handles_legacy_providers() {
        // Legacy `[providers.*]` with the same model name → the provider key is
        // the channel label (there is no separate account for legacy entries).
        let toml = r#"
default_provider = "AtomGit"
[providers.AtomGit]
type = "openai"
model = "deepseek-v4-flash"
base_url = "https://a.invalid/v1"
[providers.TaoToken]
type = "openai"
model = "deepseek-v4-flash"
base_url = "https://b.invalid/v1"
"#;
        let cfg: Config = toml::from_str(toml).unwrap();
        assert_eq!(
            cfg.disambiguating_channel_label("AtomGit").as_deref(),
            Some("AtomGit")
        );
        assert_eq!(
            cfg.disambiguating_channel_label("TaoToken").as_deref(),
            Some("TaoToken")
        );
    }

    #[test]
    fn todo_tool_policy_defaults_and_parses() {
        let defaulted: Config = toml::from_str("").unwrap();
        assert!(defaulted.tools.todo.enabled);
        assert_eq!(defaulted.tools.todo.eager, TodoEagerness::Auto);

        let configured: Config =
            toml::from_str("[tools.todo]\nenabled = false\neager = \"always\"\n").unwrap();
        assert!(!configured.tools.todo.enabled);
        assert_eq!(configured.tools.todo.eager, TodoEagerness::Always);
    }

    #[test]
    fn atomgit_tool_policy_defaults_and_parses() {
        // Default: enabled, absent [tools.atomgit] section.
        let defaulted: Config = toml::from_str("").unwrap();
        assert!(defaulted.tools.atomgit.enabled);

        // Explicit enabled = true.
        let enabled: Config = toml::from_str("[tools.atomgit]\nenabled = true\n").unwrap();
        assert!(enabled.tools.atomgit.enabled);

        // Explicit enabled = false.
        let disabled: Config = toml::from_str("[tools.atomgit]\nenabled = false\n").unwrap();
        assert!(!disabled.tools.atomgit.enabled);

        // Existing fields (todo) are unaffected by the new section.
        let both: Config =
            toml::from_str("[tools.todo]\nenabled = false\n[tools.atomgit]\nenabled = false\n")
                .unwrap();
        assert!(!both.tools.todo.enabled);
        assert!(!both.tools.atomgit.enabled);
    }

    /// An account's endpoint resolves as a request would: a stored base_url and
    /// key as given, the preset's base URL when none is stored, and a legacy
    /// `[providers.*]` entry by its id.
    #[test]
    fn an_accounts_endpoint_resolves_like_a_request() {
        let config: Config = toml::from_str(
            r#"
[provider_accounts.gw]
provider = "openai-compatible"
base_url = "https://gw.example.com"
api_key = "sk-literal"

[provider_accounts.ds]
provider = "deepseek"
api_key = "sk-ds"

[providers.old]
type = "openai"
model = "m"
base_url = "https://old.example.com/v1"
api_key = "sk-old"
"#,
        )
        .unwrap();
        let gw = config.account_endpoint("gw").unwrap();
        assert_eq!(gw.provider_type, "openai");
        assert_eq!(gw.base_url.as_deref(), Some("https://gw.example.com"));
        assert_eq!(gw.api_key.as_deref(), Some("sk-literal"));
        let ds = config.account_endpoint("ds").unwrap();
        assert!(
            ds.base_url.is_some(),
            "the preset's base URL fills in: {ds:?}"
        );
        let old = config.account_endpoint("old").unwrap();
        assert_eq!(old.base_url.as_deref(), Some("https://old.example.com/v1"));
        assert_eq!(old.api_key.as_deref(), Some("sk-old"));
        assert!(config.account_endpoint("nobody").is_none());
    }

    /// `[tools.output] threshold_bytes` is read when present, absent when not —
    /// and a file that never set it is not written back with an empty table.
    #[test]
    fn output_tool_threshold_parses_and_stays_out_of_an_unset_file() {
        let defaulted: Config = toml::from_str("").unwrap();
        assert_eq!(defaulted.tools.output.threshold_bytes, None);
        let written = toml::to_string(&defaulted).unwrap();
        assert!(!written.contains("[tools.output]"), "{written}");

        let configured: Config =
            toml::from_str("[tools.output]\nthreshold_bytes = 204800\n").unwrap();
        assert_eq!(configured.tools.output.threshold_bytes, Some(204_800));
        let written = toml::to_string(&configured).unwrap();
        assert!(written.contains("threshold_bytes = 204800"), "{written}");
    }

    #[test]
    fn atomgit_enabled_from_env_priority() {
        // env overrides config in both directions.
        assert!(!super::atomgit_enabled_from_env(Some("0"), true));
        assert!(!super::atomgit_enabled_from_env(Some("false"), true));
        assert!(!super::atomgit_enabled_from_env(Some("off"), true));
        assert!(!super::atomgit_enabled_from_env(Some("OFF"), true));
        assert!(!super::atomgit_enabled_from_env(Some("  off  "), true));
        assert!(super::atomgit_enabled_from_env(Some("1"), false));
        assert!(super::atomgit_enabled_from_env(Some("true"), false));
        assert!(super::atomgit_enabled_from_env(Some("on"), false));
        assert!(super::atomgit_enabled_from_env(Some("ON"), false));
        // absent / empty / unknown → config value.
        assert!(super::atomgit_enabled_from_env(None, true));
        assert!(!super::atomgit_enabled_from_env(None, false));
        assert!(super::atomgit_enabled_from_env(Some(""), true));
        assert!(super::atomgit_enabled_from_env(Some("maybe"), true));
        assert!(!super::atomgit_enabled_from_env(Some("maybe"), false));
    }
}

#[cfg(test)]
mod goal_recovery_policy_tests {
    use super::*;
    #[test]
    fn old_configs_keep_defaults_and_explicit_recovery_policy_survives_roundtrip() {
        let original = Config::default();
        let old = toml::to_string(&original).unwrap();
        assert!(!old.contains("[goal"));
        let restored: Config = toml::from_str(&old).unwrap();
        assert_eq!(restored.goal.recovery, GoalRecoveryConfig::default());
        let configured = format!("{old}\n[goal.recovery]\nmax_attempts = 0\nmax_elapsed_secs = 900\nevaluator_max_attempts = 2\nevaluator_timeout_secs = 800\n");
        let restored: Config = toml::from_str(&configured).unwrap();
        assert_eq!(restored.goal.recovery.max_attempts, 0);
        assert_eq!(restored.goal.recovery.base_delay_secs, 30);
        assert_eq!(restored.goal.recovery.evaluator_timeout_secs, 800);
        let again: Config = toml::from_str(&toml::to_string(&restored).unwrap()).unwrap();
        assert_eq!(again.goal, restored.goal);
        let overnight: Config =
            toml::from_str(&format!("{old}\n[goal.recovery.long_wait]\n")).unwrap();
        assert_eq!(
            overnight.goal.recovery.long_wait,
            Some(GoalLongWaitConfig::default())
        );
        let roundtrip: Config = toml::from_str(&toml::to_string(&overnight).unwrap()).unwrap();
        assert_eq!(roundtrip.goal, overnight.goal);
    }
}

/// Trusted, explicitly configured foreground checks. Never inferred from repository text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualityConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub gates: Vec<QualityGate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualityGate {
    pub name: String,
    pub command: String,
    #[serde(default = "quality_timeout")]
    pub timeout_secs: u64,
}
fn quality_timeout() -> u64 {
    60
}
impl QualityConfig {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.gates.is_empty() {
            return Err(t(Msg::ConfigQualityConfiguredGatesConfigureQualityGates).into());
        }
        if self.gates.len() > 16 {
            return Err(t(Msg::ConfigQualitySupportsMostGates).into());
        }
        let mut names = std::collections::HashSet::new();
        for gate in &self.gates {
            if gate.name.trim().is_empty()
                || gate.command.trim().is_empty()
                || !names.insert(&gate.name)
            {
                return Err(t(Msg::ConfigQualityGatesNeedUniqueNonemptyNames).into());
            }
            if !(1..=300).contains(&gate.timeout_secs) {
                return Err(t(Msg::ConfigQualityTimeoutSecsBetween).into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod quality_config_tests {
    use super::*;
    #[test]
    fn quality_configuration_survives_save_and_load() {
        let mut config = Config::default();
        config.quality = QualityConfig {
            enabled: true,
            gates: vec![QualityGate {
                name: "types".into(),
                command: "tsc --noEmit".into(),
                timeout_secs: 120,
            }],
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap().quality, config.quality);
    }
    #[test]
    fn quality_requires_explicit_bounded_unique_checks() {
        assert!(QualityConfig::default().validate().is_err());
        let gate = QualityGate {
            name: "test".into(),
            command: "true".into(),
            timeout_secs: 60,
        };
        assert!(QualityConfig {
            enabled: true,
            gates: vec![gate.clone()]
        }
        .validate()
        .is_ok());
        assert!(QualityConfig {
            enabled: true,
            gates: vec![gate.clone(), gate.clone()]
        }
        .validate()
        .is_err());
        assert!(QualityConfig {
            enabled: true,
            gates: vec![QualityGate {
                timeout_secs: 301,
                ..gate
            }]
        }
        .validate()
        .is_err());
    }
}
