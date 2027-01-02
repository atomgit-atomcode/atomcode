//! Configuration for assembling a coding agent.

use atomcode_config::i18n::{t, Msg};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

// Stream deadlines live beside the watchdog that enforces them, so the
// `code_review` child reviewer reads the same defaults as the conversation.
use atomcode_capabilities::provider::{default_first_token_timeout, default_stream_timeout};
use atomcode_config::locale::Locale;
use atomcode_kernel::agent::ToolLoopPolicy;

/// Everything an assembly needs: provider credentials, the working directory the
/// tools are scoped to, and liveness bounds.
///
/// Timeouts default to sane non-infinite values — the kernel itself defaults to
/// unbounded, and the assembly map flagged "L2 MUST set stream/request timeouts" so a
/// stalled provider or silent driver can never park a turn forever.
#[derive(Clone)]
pub struct CodingAgentConfig {
    /// Require a catch-all approval hook from the user configuration on every prepare.
    pub require_approval_hook: bool,
    /// Host-injected persistent automation service; absent in generic library agents.
    pub automation: Option<Arc<dyn atomcode_capabilities::tools::automation::AutomationService>>,
    /// User-only follow-up dispatch/history port. Never exposed as a model tool.
    /// Hosts inject a separate one-shot store; libraries do not select executables.
    pub follow_up_service:
        Option<Arc<dyn atomcode_capabilities::tools::automation::AutomationService>>,
    /// What the configuration asked for that was left out or changed — a
    /// malformed permission rule, an external agent with an unknown kind — said
    /// in one line each. The runtime tells the person when it starts
    /// (`CodingRuntimeEvent::ControllerWarning`), which every front end renders;
    /// not stderr, which a full-screen front end is holding.
    pub startup_warnings: Vec<String>,
    /// Explicit trusted skill roots from `[skills].extra_dirs`.
    pub extra_skill_dirs: Vec<String>,
    /// Where the product keeps its data — the one place this runtime learns it.
    /// Every capability that persists or guards something (skills, memory, MCP,
    /// sessions, plugins, the credential gates) is built from this, and nothing
    /// in the runtime reads `$ATOMCODE_HOME` behind its back. A program that
    /// embeds the runtime under its own name sets its own here.
    pub dirs: atomcode_capabilities::ProductDirs,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    /// Configured base persona; other prompt contributions remain independent.
    pub system_prompt: Option<String>,
    /// Final image-input capability resolved from the model profile override or
    /// the backwards-compatible Auto heuristic.
    pub supports_vision: bool,
    /// Whether this concrete endpoint accepts a reasoning-effort control.
    /// Kept separate from `chat_options.reasoning_effort`: API-default effort is
    /// still a supported endpoint with no per-call value.
    pub supports_reasoning_effort: bool,
    /// The reasoning-effort LEVELS this endpoint exposes, canonical order.
    /// **Empty when the endpoint has no reasoning-effort control** (i.e.
    /// `!supports_reasoning_effort`); otherwise every level the config allows
    /// (all of them when unrestricted). Surfaced to `AgentDescription` so the
    /// TUI `/effort` menu and the webui selector offer the same set.
    pub effort_levels: Vec<String>,
    /// Preferred language for natural-language commit subjects and bodies.
    /// `None` means follow the current conversation language.
    pub preferred_language: Option<Locale>,
    /// Resolved `[tools.todo]` policy for this runtime generation.
    pub todo: atomcode_config::config::TodoToolConfig,
    /// Resolved `[tools.atomgit]` switch for this runtime generation.
    /// `true` ⇒ the 4 typed AtomGit tools are registered and the persona guidance
    /// block is included; `false` ⇒ both are omitted (no phantom tool calls).
    /// See `atomcode_config::config::AtomGitToolConfig` for the excluded paths
    /// (`GitPushLabelMiddleware`, raw REST via `bash`).
    pub atomgit_enabled: bool,
    /// Request-only AtomGit schema discovery.
    pub atomgit_tool_search: bool,
    /// `[tools.output] threshold_bytes`: spill a tool result above this many
    /// bytes instead of the default. `None` leaves the row as the tree mounts it.
    pub tool_output_threshold_bytes: Option<usize>,
    /// `[tools.mcp] tool_search`: model-facing schema projection, not permissions.
    pub mcp_tool_search: atomcode_config::config::McpToolSearchMode,
    /// `[tools.search]` discovery filters and scan budgets.
    pub tool_search: atomcode_config::config::SearchToolConfig,
    /// Stable config/provider registry key exposed to drivers. This is distinct
    /// from `provider_type`, which selects the adapter implementation.
    pub provider_name: String,
    /// Directory the agent's tools see as their working dir — PINNED (via the kernel
    /// `working_dir` seam), not the process-global cwd, so concurrent agents don't race.
    pub working_dir: PathBuf,
    /// Model context window in tokens (forwarded to the provider). Default 128k.
    pub context_window: u32,
    /// `[models.<id>].effective_window` of this model: a budget smaller than
    /// `context_window` that compaction pressure is measured against. `None`
    /// when it has none. Read it through [`Self::compaction_window`].
    pub effective_window: Option<u32>,
    /// Liveness: max wait without content progress, once the first content byte
    /// has arrived (inter-token). Default 300s, override via `ATOMCODE_STREAM_TIMEOUT_SECS`.
    /// The prefill / first-token wait is governed separately by `first_token_timeout`.
    pub stream_timeout: Duration,
    /// Liveness: max wait for the FIRST content byte (prefill / time-to-first-token).
    /// A slow local model on a large prompt can churn far longer before the first byte
    /// than between subsequent tokens, so this budget is separate from — and usually
    /// larger than — `stream_timeout`. Env `ATOMCODE_FIRST_TOKEN_TIMEOUT_SECS` (explicit
    /// value wins), else `max(600s, stream_timeout)` so it never drops below the
    /// inter-token budget. Once the first content arrives, `stream_timeout` takes over.
    /// Reconnecting on a slow-but-progressing prefill just restarts it, so we wait longer.
    pub first_token_timeout: Duration,
    /// Liveness: max wait for a driver approval response before it degrades to deny.
    /// `Some(d)` ⇒ fail-closed after `d` — for HEADLESS / no-human drivers where a never-
    /// answered approval must not park a turn forever. `None` ⇒ PARK: block until the driver
    /// answers (or the turn is cancelled / the driver dies) — for INTERACTIVE drivers, so a
    /// present human is never auto-denied for thinking too long. Default `Some(300s)`.
    /// Applies to every kernel request/respond round-trip, including approvals and
    /// structured `request_user_input` prompts.
    pub request_timeout: Option<Duration>,
    /// Safety fuse: max edit-then-verify continuations per turn (kernel default is 50).
    pub max_continuations: u32,
    /// Optional coarse safety fuse for LLM/tool rounds in one turn (`0` = unbounded).
    /// Deployments that need an additional varying-call runaway budget can opt in through
    /// `[coding].max_rounds` or `ATOMCODE_TURN_MAX_ROUNDS`; exact repetition guards remain
    /// active independently.
    pub max_rounds: u32,
    /// Encourage code_review before handoff; false keeps explicit reviews available.
    pub auto_review: bool,
    /// Mount the read-only repo_architecture tool. Default off.
    pub architecture_topology: bool,
    /// Offer a known project check on failure repairs in trusted projects. Default on.
    pub project_check_hint: bool,
    /// When the coarse repetition fuse (`repeat-fuse`) stops a turn: after this
    /// many rounds of the very same tool calls. `None` keeps the row's own (6);
    /// `Some(0)` removes the fuse. Rounds that waited a minute or more are not
    /// counted whatever this says — that is a model watching a job.
    pub repeat_stop_rounds: Option<u32>,
    /// `[coding] bash_timeout_action`. `Background` takes effect only together with
    /// [`Self::background_wakeups`]: without it nobody reports the job's end.
    pub bash_timeout_action: atomcode_config::config::BashTimeoutAction,
    /// `[coding].max_reasoning_continuations` for reasoning-only stops.
    pub max_reasoning_continuations: Option<u32>,
    /// Enables the kernel's fixed interactive safety checkpoints (round cap and
    /// exhausted output-limit recovery). Default false; only the TUI sets it.
    pub round_cap_checkpoint: bool,
    /// Whether a HUMAN is attending this run (interactive TUI, ACP editor, webui-live) and
    /// reviews edits as they happen — as opposed to a headless / scheduled / daemon run. Set by
    /// every driver that also parks approvals for a present human (it mirrors the same intent as
    /// clearing `request_timeout`, but is a first-class signal so consumers don't overload the
    /// approval-timeout field). Consumed by [`Self::is_attended`] to gate the forced post-edit
    /// verify cadence. Default false (unattended → keep forcing verification).
    pub interactive: bool,
    /// Generate an ephemeral next-prompt suggestion after a naturally completed
    /// turn. The coding runtime owns the auxiliary request and cancellation;
    /// drivers only project the resulting neutral event. Default false so
    /// headless/daemon/ACP paths do not incur a hidden model request before they
    /// implement the corresponding UI. The interactive TUI opts in explicitly.
    /// Whether the person wants them is `[ui] next_prompt_suggestions`, read from
    /// the configuration this carries ([`Self::suggests_next_prompt`]).
    pub next_prompt_suggestions: bool,
    /// Whether this driver stays attached after a turn ends and shows the turn a
    /// background completion starts, so the model may end its response instead of
    /// polling for a `bash_start` job. Default false: `-p` exits at its first turn
    /// terminal and ACP only forwards the turns it prompted, so there the model is
    /// told to wait with `bash_poll`. The interactive TUI opts in.
    pub background_wakeups: bool,
    /// Exact no-progress loop policy. `None` disables it for explicitly intentional
    /// identical repetition. Defaults to 3/5 and is configurable through
    /// `ATOMCODE_TOOL_LOOP_WARNING_THRESHOLD` / `ATOMCODE_TOOL_LOOP_STOP_THRESHOLD`;
    /// a stop threshold of `0` disables the policy.
    pub tool_loop_policy: Option<ToolLoopPolicy>,
    /// Goal-mode round cap (0 = unbounded). Override via `ATOMCODE_GOAL_MAX_ROUNDS`.
    pub goal_max_rounds: u32,
    /// Goal-mode wall-clock cap in seconds (0 = unbounded). Override via
    /// `ATOMCODE_GOAL_MAX_DURATION_SECS`.
    pub goal_max_duration_secs: u64,
    /// Self-paced `/loop` round cap. Default 100; the runtime overrides it from
    /// `[loop_config] max_rounds`. Env override `ATOMCODE_LOOP_MAX_ROUNDS`.
    pub loop_max_rounds: u32,
    /// Per-call provider options (reasoning effort / max_tokens / temperature).
    /// Default = no opinion. A respawn (re-`assemble` on the same parts) picks up
    /// changes — how a driver implements `/effort`.
    pub chat_options: atomcode_kernel::provider::ChatOptions,
    /// Optional telemetry sink. `Some` ⇒ `prepare` registers a [`TelemetryHook`]
    /// that emits `LlmChat` per round (the kernel's neutral telemetry seam). `None`
    /// (default) ⇒ no telemetry — the kernel stays zero-telemetry.
    ///
    /// [`TelemetryHook`]: crate::TelemetryHook
    pub telemetry: Option<std::sync::Arc<atomcode_telemetry::Telemetry>>,
    /// Best-effort per-turn Markdown + per-round JSONL logging.
    pub datalog: atomcode_config::config::DatalogConfig,
    pub quality: atomcode_config::config::QualityConfig,
    /// Provider `reasoning_history` override (`"include"` | `"exclude"`), passed
    /// through verbatim to the provider builder. `None`/empty (default) ⇒ the
    /// adapter's per-model auto-detect ([`ReasoningPolicy::derive`]). This is the
    /// config knob, not a code default — the heuristic only applies when it's unset.
    ///
    /// [`ReasoningPolicy::derive`]: atomcode_capabilities::provider::ReasoningPolicy::derive
    pub reasoning_history: Option<String>,
    /// Provider adapter kind: `"openai"` (default, OpenAI-compatible), `"claude"`
    /// (Anthropic Messages API), or `"ollama"`. Selects which v2 provider adapter the
    /// builder constructs — mirrors v1's `provider_type` dispatch. Empty/unknown ⇒ openai.
    pub provider_type: String,
    /// Extended-thinking toggle for the Anthropic adapter (`/think on|off`). `Some(true)`
    /// ⇒ `thinking: {type:"adaptive"}` on the wire. `None`/`Some(false)` ⇒ off. (v2 uses
    /// adaptive thinking, so v1's `thinking_budget` has no direct mapping and is dropped.)
    pub thinking_enabled: Option<bool>,
    /// Kimi-family thinking control for the OpenAI-compatible adapter: `thinking.type`
    /// (`"enabled"`/`"disabled"`). `None` ⇒ omit.
    pub thinking_type: Option<String>,
    /// Kimi K2.6 preserved thinking: `thinking.keep`. `None` ⇒ omit.
    pub thinking_keep: Option<String>,
    /// Auto-compaction trigger as a fraction of the context window (real utilization
    /// from the provider's reported prompt tokens). At/above this, the task-boundary
    /// trigger runs [`StubCompaction`] to stub old tool results. Default `0.7` (the
    /// normal-path threshold ported from core). Set `>= 1.0` to effectively disable.
    ///
    /// [`StubCompaction`]: atomcode_capabilities::compaction::StubCompaction
    pub compact_threshold: f32,
    /// Optional absolute prompt-token budget for earlier automatic compaction.
    /// None preserves window-relative behavior. Read from `[compaction].token_limit`
    /// in config.toml; the mounted `compaction-coding` row carries the same value.
    pub compact_token_limit: Option<u32>,
    /// Optional budget for the recent turns kept full before old tool results
    /// are stubbed. Read from `[compaction].stub_recent_budget`; lower values
    /// stub older output sooner, and values above the window-relative budget
    /// are clamped to it. None keeps the window-relative budget.
    pub compact_stub_recent_budget: Option<u32>,
    /// What the first request of a resumed session does about its stored
    /// history (`[compaction].resume_policy`): `"off"`, `"prompt"` (default) or
    /// `"auto"`. None keeps the default.
    pub compact_resume_policy: Option<String>,
    /// Model selection id that writes the compaction summaries
    /// (`[compaction].summary_model`), so the drain bill lands on a cheap
    /// account instead of the conversation's paid one. None keeps the
    /// conversation model, and for a team member or sub-agent the one it runs on.
    pub compact_summary_model: Option<String>,
    /// Web search backend: auto (default), exa, parallel, tavily, firecrawl,
    /// tinyfish or legacy duckduckgo/ddg. An explicit backend stays pinned.
    pub web_search_provider: Option<String>,
    /// `[web_search] api_key`, for Exa. `None` leaves the tool to `EXA_API_KEY` or
    /// the keyless tier.
    pub web_search_api_key: Option<String>,
    /// Opt-in read-only LSP policy. The manager is created by this runtime's tool
    /// assembly, so provider/session reloads cannot create a second hidden owner.
    pub lsp: atomcode_capabilities::codeintel::LspSettings,
    pub dap: atomcode_capabilities::tools::debug::Settings,
    /// On Ctrl-C / cancel: `false` (default) ⇒ CANCEL = UNDO (roll back the interrupted
    /// turn). `true` ⇒ PRESERVE the partial turn + backfill dangling tool_calls + inject
    /// an interruption marker, forwarded to the kernel `Agent` builder
    /// (`keep_interrupted_context`). Sourced from `Config::keep_interrupted_context`.
    pub keep_interrupted_context: bool,
    pub credential_shell_policy: atomcode_capabilities::tools::CredentialShellPolicy,
    /// User-declared `[permissions]` allow/deny rules. Empty (the default) leaves every
    /// approval gate untouched; a non-empty set registers `PermissionRuleGate` ahead of the
    /// convenience gates so a matched rule skips (or blocks) the prompt. Shared, so a
    /// `/model` swap re-assembling the agent keeps the same parsed rules.
    pub permission_rules: std::sync::Arc<atomcode_capabilities::tools::PermissionRules>,
    /// Explicit schedule-management policy; live Auto is still required for inherit.
    pub automation_approval: atomcode_config::config::AutomationApproval,
    /// Initial mode only; runtime rebuilds preserve the live flags instead.
    pub initial_mode: crate::runtime::RuntimeMode,
    /// Per-provider User-Agent override (`ProviderConfig::user_agent`). `None` ⇒
    /// `build_provider` falls back to the product `atomcode/<version>` so the gateway
    /// can attribute/slice traffic by version. Restores parity with v1's
    /// `build_http_client`, which the v2 adapters had dropped.
    pub user_agent: Option<String>,
    pub headers: atomcode_config::provider_headers::ProviderHeaders,
    /// Disable TLS certificate verification (self-signed / internal gateways).
    /// Sourced from `ProviderConfig::skip_tls_verify`; default false.
    pub skip_tls_verify: bool,
    /// Total attempts for a native logical model request, shared by OPEN,
    /// transient retry, 429 and stream continuation. `None` uses six.
    /// An explicit upstream retry count takes precedence.
    /// Sourced from `ProviderConfig::retry_max_attempts`.
    pub retry_max_attempts: Option<u32>,
    /// Maximum wait for HTTP response headers per attempt; positive seconds.
    /// Unset uses ATOMCODE_RESPONSE_HEADER_TIMEOUT_SECS, then 300 seconds.
    pub response_header_timeout_secs: Option<std::num::NonZeroU64>,
    /// Retry count after the initial attempt, sourced from `[network]
    /// upstream_retry_max_attempts`. When set, the native shared total is this
    /// count plus one, taking precedence over the provider's total-attempt cap.
    pub upstream_retry_max_attempts: Option<u32>,
    /// Full provider registry used to resolve task-tool fast/capable tiers.
    pub subagent_config: Option<Arc<atomcode_config::config::Config>>,
    /// Swap-aware, lazily-built FAST-tier provider for the `task` tool. `None` ⇒ the fast
    /// tier reuses the host provider slot. Set by the runtime as a SHARED cell ([`TierProvider`])
    /// so a mid-session `/model` swap can `reset()` it — re-resolve the tier against the new
    /// host and drop the cache — and the already-built TaskTool picks up the new routing on its
    /// next dispatch (no `prepare` rerun). Built ON FIRST use, so startup stays cheap. NOT in
    /// the manual `Debug` impl.
    pub subagent_fast_provider: Option<Arc<TierProvider>>,
    /// Swap-aware, lazily-built CAPABLE-tier provider (same contract as above).
    pub subagent_capable_provider: Option<Arc<TierProvider>>,
    /// Swap-aware resolver for an explicit `task.tasks[].model` selection id.
    pub subagent_model_providers: Option<Arc<SubagentModelProviders>>,
}

/// This product's dirs as its own hosts resolve them: the user tree from
/// `$ATOMCODE_HOME` (else `~/<distribution::HOME_DIR_NAME>`), the per-project
/// dir named `distribution::PROJECT_DIR_NAME`.
///
/// For the CLI, daemon and TUI — the hosts that ARE this product. It is the only
/// place in the runtime that reads the environment for a directory, and it is
/// called by the host, explicitly, where it builds the config. A program
/// embedding the runtime under another name builds its own `ProductDirs`.
pub fn product_dirs_from_env() -> atomcode_capabilities::ProductDirs {
    let dirs = atomcode_capabilities::ProductDirs::new(
        atomcode_config::config::Config::config_dir(),
        atomcode_config::distribution::PROJECT_DIR_NAME,
    )
    .with_home_dir_name(atomcode_config::distribution::HOME_DIR_NAME);
    // `$ATOMCODE_SESSIONS_DIR` — where the Android host points sessions so an
    // externally started daemon and the in-app one read one history. Resolved here,
    // with the rest of the host's directories, rather than by pinning a
    // process-global that would move every runtime in the process.
    let sessions = std::env::var("ATOMCODE_SESSIONS_DIR").ok();
    let sessions = sessions
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    dirs.with_sessions_root(sessions)
}

/// Tell the message tables where `dirs` are, so `{user_dir}` / `{project_dir}`
/// render as this host's trees. The user tree is shown `~/…` when it is under
/// the home, which is how a person would type it.
pub fn settle_dir_names(dirs: &atomcode_capabilities::ProductDirs) {
    let user = dirs.user();
    let shown = match dirs::home_dir()
        .and_then(|home| user.strip_prefix(home).ok().map(|r| r.to_path_buf()))
    {
        Some(rest) => format!("~/{}", rest.display()),
        None => user.display().to_string(),
    };
    atomcode_config::i18n::set_dirs(&shown, dirs.project_dir_name());
}

/// Host-resolved inputs shared by CLI and daemon runtime construction.
/// This is a driver configuration object, not a legacy command protocol.
#[derive(Clone)]
pub struct CodingRuntimeConfig {
    /// Host opt-in to require a user approval hook when assembling the runtime.
    pub require_approval_hook: bool,
    /// See [`CodingAgentConfig::startup_warnings`].
    pub startup_warnings: Vec<String>,
    /// Optional absolute prompt budget from `[compaction].token_limit`.
    pub compact_token_limit: Option<u32>,
    /// Optional fixed stub keep budget from `[compaction].stub_recent_budget`.
    pub compact_stub_recent_budget: Option<u32>,
    /// `[compaction].resume_policy`: what the first request of a resumed session
    /// does about its stored history. None keeps the default (`"prompt"`).
    pub compact_resume_policy: Option<String>,
    /// Model selection id that writes the compaction summaries, from
    /// `[compaction].summary_model`. None keeps the side-provider default.
    pub compact_summary_model: Option<String>,
    /// Explicit trusted skill roots from `[skills].extra_dirs`.
    pub extra_skill_dirs: Vec<String>,
    /// See [`CodingAgentConfig::dirs`].
    pub dirs: atomcode_capabilities::ProductDirs,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    /// Configured base persona; other prompt contributions remain independent.
    pub system_prompt: Option<String>,
    /// Explicit host overrides retained across runtime rebuilds.
    pub prompt_overrides: crate::host::PromptOverrides,
    pub preferred_language: Option<Locale>,
    pub todo: atomcode_config::config::TodoToolConfig,
    /// Resolved `[tools.atomgit]` switch — see `CodingAgentConfig::atomgit_enabled`.
    pub atomgit_enabled: bool,
    /// Request-only AtomGit schema discovery.
    pub atomgit_tool_search: bool,
    /// See `CodingAgentConfig::tool_output_threshold_bytes`.
    pub tool_output_threshold_bytes: Option<usize>,
    /// `[tools.mcp] tool_search`: model-facing schema projection, not permissions.
    pub mcp_tool_search: atomcode_config::config::McpToolSearchMode,
    /// `[tools.search]` discovery filters and scan budgets.
    pub tool_search: atomcode_config::config::SearchToolConfig,
    pub provider_name: String,
    pub working_dir: PathBuf,
    pub context_window: u32,
    /// See [`CodingAgentConfig::effective_window`].
    pub effective_window: Option<u32>,
    pub max_tokens: Option<u32>,
    pub mcp: bool,
    pub telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
    pub datalog: atomcode_config::config::DatalogConfig,
    pub quality: atomcode_config::config::QualityConfig,
    pub reasoning_history: Option<String>,
    pub reasoning_effort: Option<String>,
    /// The effort levels this endpoint exposes (server-advertised or folded builtin).
    /// Carried so `agent_config` can derive `supports_reasoning_effort` from CONFIG
    /// (via `endpoint_supports_reasoning_effort`) instead of a hardcoded model name.
    pub reasoning_effort_levels: Option<Vec<String>>,
    pub provider_type: String,
    pub thinking_enabled: Option<bool>,
    pub thinking_type: Option<String>,
    pub thinking_keep: Option<String>,
    pub dangerously_skip_permissions: bool,
    pub interactive: bool,
    pub keep_interrupted_context: bool,
    pub credential_shell_policy: atomcode_capabilities::tools::CredentialShellPolicy,
    /// Parsed `[permissions]` allow/deny rules (see `CodingAgentConfig::permission_rules`).
    pub permission_rules: std::sync::Arc<atomcode_capabilities::tools::PermissionRules>,
    /// Explicit schedule-management policy; live Auto is still required for inherit.
    pub automation_approval: atomcode_config::config::AutomationApproval,
    /// Initial mode only; runtime rebuilds preserve the live flags instead.
    pub initial_mode: crate::runtime::RuntimeMode,
    pub user_agent: Option<String>,
    pub headers: atomcode_config::provider_headers::ProviderHeaders,
    pub skip_tls_verify: bool,
    /// Total attempts for a native logical model request, shared by OPEN,
    /// transient retry, 429 and stream continuation. `None` uses six.
    /// An explicit upstream retry count takes precedence.
    pub retry_max_attempts: Option<u32>,
    /// Maximum wait for HTTP response headers per attempt; positive seconds.
    /// Unset uses ATOMCODE_RESPONSE_HEADER_TIMEOUT_SECS, then 300 seconds.
    pub response_header_timeout_secs: Option<std::num::NonZeroU64>,
    /// Retry count after the first attempt (`[network] upstream_retry_max_attempts`).
    /// Takes precedence over the provider's shared total-attempt cap.
    pub upstream_retry_max_attempts: Option<u32>,
    pub loop_max_rounds: u32,
    pub turn_max_rounds: u32,
    pub auto_review: bool,
    /// Mount the read-only repo_architecture tool. Default off.
    pub architecture_topology: bool,
    /// Offer a known project check on failure repairs in trusted projects. Default on.
    pub project_check_hint: bool,
    /// `[coding] repeat_stop_rounds`; see [`CodingAgentConfig::repeat_stop_rounds`].
    pub repeat_stop_rounds: Option<u32>,
    /// See [`CodingAgentConfig::bash_timeout_action`].
    pub bash_timeout_action: atomcode_config::config::BashTimeoutAction,
    pub max_reasoning_continuations: Option<u32>,
    pub subagent_config: Option<Arc<atomcode_config::config::Config>>,
    /// Enables TUI-owned interactive safety checkpoints. A `max_rounds` hit
    /// sends `ROUND_CAP_CHECKPOINT_KIND`; exhausted output-limit recovery sends
    /// `OUTPUT_TRUNCATION_CHECKPOINT_KIND`. This must stay `false` for headless /
    /// ACP / daemon runtimes that do not implement these fixed pickers.
    pub round_cap_checkpoint: bool,
    /// Driver opt-in for ephemeral next-prompt sampling. Default false;
    /// currently only the interactive TUI renders and accepts the result.
    pub next_prompt_suggestions: bool,
    /// Driver opt-in: see [`CodingAgentConfig::background_wakeups`].
    pub background_wakeups: bool,
    pub supports_vision: bool,
    pub lsp: atomcode_capabilities::codeintel::LspSettings,
    pub dap: atomcode_capabilities::tools::debug::Settings,
    /// `[web_search]`, see [`web_search_from_config`].
    pub web_search_provider: Option<String>,
    pub web_search_api_key: Option<String>,
}

fn lsp_mode(
    mode: atomcode_config::lsp_registry::LspMode,
) -> atomcode_capabilities::codeintel::lsp_policy::LspMode {
    use atomcode_capabilities::codeintel::lsp_policy::LspMode as R;
    use atomcode_config::lsp_registry::LspMode as C;
    match mode {
        C::On => R::On,
        C::Auto => R::Auto,
        C::Off => R::Off,
    }
}
fn lsp_features(
    features: &atomcode_config::lsp_registry::LspFeatures,
) -> atomcode_capabilities::codeintel::lsp_policy::LspFeatures {
    atomcode_capabilities::codeintel::lsp_policy::LspFeatures {
        definition: features.definition.map(lsp_mode),
        references: features.references.map(lsp_mode),
        hover: features.hover.map(lsp_mode),
        diagnostics: features.diagnostics.map(lsp_mode),
        document_symbols: features.document_symbols.map(lsp_mode),
    }
}

/// Keep the file schema in the config leaf and the debugger policy in L1.
pub fn dap_settings_from_config(
    config: &atomcode_config::config::DapConfig,
) -> atomcode_capabilities::tools::debug::Settings {
    use atomcode_capabilities::tools::debug::{Adapter, Settings};
    Settings {
        enabled: config.enabled,
        adapters: config
            .adapters
            .iter()
            .map(|(id, adapter)| {
                (
                    id.clone(),
                    Adapter {
                        command: adapter.command.clone(),
                        args: adapter.args.clone(),
                    },
                )
            })
            .collect(),
    }
}

/// `dirs` hold the initialization files and the trace the settings name.
pub fn lsp_settings_from_config(
    config: &atomcode_config::config::LspConfig,
    dirs: &atomcode_capabilities::ProductDirs,
) -> atomcode_capabilities::codeintel::LspSettings {
    atomcode_capabilities::codeintel::LspSettings {
        config_dir: Some(dirs.user().to_path_buf()),
        trace_file: Some(dirs.user().join("logs").join("lsp.log")),
        init_options_off: std::env::var("ATOMCODE_LSP_INIT_OPTIONS")
            .is_ok_and(|value| value.eq_ignore_ascii_case("off")),
        ide_connection_file: config.ide_connection_file.clone(),
        ide_discovery_dir: config.ide_discovery_dir.clone(),
        enabled: config.enabled,
        auto_detect: config.auto_detect,
        settle_delay_ms: config.diagnostics_settle_delay_ms,
        features: lsp_features(&config.features),
        trace: match config.trace {
            atomcode_config::lsp_registry::LspTrace::Off => {
                atomcode_capabilities::codeintel::lsp_policy::LspTrace::Off
            }
            atomcode_config::lsp_registry::LspTrace::Messages => {
                atomcode_capabilities::codeintel::lsp_policy::LspTrace::Messages
            }
            atomcode_config::lsp_registry::LspTrace::Verbose => {
                atomcode_capabilities::codeintel::lsp_policy::LspTrace::Verbose
            }
        },
        servers: config
            .servers
            .iter()
            .map(|(extension, server)| {
                (
                    extension.clone(),
                    atomcode_capabilities::codeintel::LspServerSetting {
                        command: server.command.clone(),
                        args: server.args.clone(),
                        root_markers: server.root_markers.clone(),
                        options: atomcode_capabilities::codeintel::lsp_policy::LspOptions {
                            disabled: server.options.disabled,
                            retry_attempts: server.options.retry_attempts,
                            retry_interval_ms: server.options.retry_interval_ms,
                            init_options_mode: lsp_mode(server.options.init_options_mode),
                            init_options_file: server.options.init_options_file.clone(),
                            init_options: server.options.init_options.clone(),
                            settings_file: server.options.settings_file.clone(),
                            settings: server.options.settings.clone(),
                            features: lsp_features(&server.options.features),
                        },
                    },
                )
            })
            .collect(),
    }
}

/// Parse `[permissions] allow/deny` into the neutral capabilities rule set. Malformed rules
/// are skipped and come back as warnings rather than silently widening or narrowing the
/// policy — a typo in a permission rule is exactly the kind of mistake that must not pass
/// unnoticed. The caller puts them in [`CodingAgentConfig::startup_warnings`].
pub fn permission_rules_from_config(
    permissions: &atomcode_config::config::PermissionsConfig,
) -> (atomcode_capabilities::tools::PermissionRules, Vec<String>) {
    let (rules, invalid) =
        atomcode_capabilities::tools::PermissionRules::parse(&permissions.allow, &permissions.deny);
    let warnings = invalid
        .iter()
        .map(|raw| {
            t(Msg::RunPermissionsIgnoringMalformedRuleExpectedTool {
                raw: &format!("{:?}", raw),
            })
            .into_owned()
        })
        .collect();
    (rules, warnings)
}

/// What this runtime takes from `config.toml`, for an agent asked how AtomCode is
/// configured.
///
/// Here, beside [`CodingRuntimeConfig::from_config`] and the `*_from_config`
/// helpers, because these are the functions that read each section: a key
/// added or dropped there is a sentence to change a few lines away, not in a
/// document somewhere else. Sections a front end reads (`[ui]`,
/// `[notifications]`, the proxy) are the front end's to describe.
pub fn describe_config_file(config_file: &std::path::Path) -> String {
    describe_config_file_for(config_file, &crate::persona::ProductIdentity::default())
}

/// [`describe_config_file`] for a product that goes by `identity`: the home the
/// file is in is that product's.
pub fn describe_config_file_for(
    config_file: &std::path::Path,
    identity: &crate::persona::ProductIdentity,
) -> String {
    let product = identity.name();
    format!(
        "CONFIG FILE. This runtime was configured from `{file}` — the {product} home's \
         `config.toml`, unless the front end was started with `--config <file>`. It read \
         the file when it was built and does not watch it: an edit reaches a runtime \
         built after the file is read again (a new session, or a restart). Switching the \
         model is `/model`, not an edit.\n\
         What this runtime takes from it:\n\
         - Model: `default_model` names a `[models.<id>]` entry (`account`, `model`, and \
         optional `context_window`, `effective_window`, `max_tokens`, `supports_vision`, `reasoning_effort`, \
         `capable_model`, `note`) whose `account` is a `[provider_accounts.<id>]` entry \
         (`provider`, `api_key`, `base_url`, optional `headers` map). Headers can authenticate \
         with an empty API key; custom names override defaults. Header values are secrets. The legacy form is `default_provider` naming \
         a `[providers.<name>]` entry (`type`, `model`, `api_key`, `base_url`, …); \
         `default_model` wins. An `api_key` may be written `${{VAR}}`. `capable_model` \
         ranks models for `task` and `team`: the lowest rank is the fast tier, the \
         highest the capable one. `response_header_timeout_secs` sets a positive HTTP response-header wait (default 300 seconds), with a cumulative OPEN/retry allowance of twice that value; streaming after headers is separate. `ATOMCODE_RESPONSE_HEADER_TIMEOUT_SECS` supplies the fallback when unset.\n\
         - `[skills]` `extra_dirs`: additional trusted skill roots, e.g. [`~/shared-skills`]. \
         Relative paths use the session working directory; `~` uses the user home. Standard \
         roots take precedence over extra roots; later extra roots win among themselves. \
         Skill files can contain executable workflows. Existing permission checks still apply. \
         Directory configuration is read when this runtime is configured; skill reload re-reads \
         those directories, not config.toml.\n\
         - `evaluator_provider`: the model that judges whether a `/goal` is met.\n\
         - `[goal.recovery]`: transient goal outage recovery, using the selected model. \
         `max_attempts` (default 12) and `max_elapsed_secs` (1800) bound new retries; \
         `base_delay_secs` (30) / `max_delay_secs` (300) set backoff. \
         `evaluator_max_attempts` (3) retries only the verdict, with \
         `evaluator_timeout_secs` (600) per attempt. Zero attempts disables that tier. \
         Optional `[goal.recovery.long_wait]` adds low-frequency main retries after that: \
         `max_attempts` (32), `max_elapsed_secs` (28800), `interval_secs` (900). \
         Omit the table to disable long waits; zero short attempts disables both stages. \
         Existing goal caps and permissions still apply. Automatic retries stop on process exit; \
         native persistent sessions restore unfinished goals paused for review.\n\
         - `[compaction]` `token_limit`: optional positive prompt-token budget for earlier \
         automatic history summarization; omit to keep the window-relative policy. \
         `stub_recent_budget`: optional positive budget for the recent turns kept full before \
         old tool results are stubbed once compaction is triggered. Lower values keep fewer \
         completed turns full; the active turn and read_file results remain protected by the \
         gentle stub policy. This does not lower the compaction trigger or cap total context. \
         Values above the window-relative budget are clamped (at most 256000 tokens when the \
         window is unknown). Omit to keep the window-relative default. Both settings apply \
         when the agent is rebuilt; the model's physical context window is unchanged. \
         `resume_policy`: what the first request of a resumed session does about its stored \
         history - \"off\", \"prompt\" (default, says once that the context came back heavy), \
         or \"auto\" (also folds old tool output first, model-free so no summary bill). \
         A resumed session's first request rides the whole stored history at the cold rate; \
         this is the one moment to say so, or act on it, before that request goes out. \
         `summary_model`: optional model-selection id whose account writes the compaction \
         summaries, so the drain bill lands there instead of the conversation's paid model. \
         Omit to keep the conversation model (a team member's or sub-agent's is the one it runs \
         on); when the id is unknown or its model does not answer, that model writes the summary \
         and a notice says why.\n\
         - `[webui]` `host` (default `127.0.0.1`) and `port` (omit to scan from 13457, `0` for an OS-assigned port, or a nonzero fixed port). Configure via `/config`; changes apply on the next WebUI start. Explicit WebUI command options override the file.\n\
         - `[modes.plan]` and `[modes.build]` optionally bind a `model` selection id and `reasoning_effort` (unset inherits the model profile; `default` uses the API default). Cross-mode transitions apply them for this session without writing `default_model`; `/model` temporarily overrides until the next mode transition. Configure via `/config` or WebUI mode settings.\n\
         - `[permissions]` `automation_approval`: `always` (default, consent for each schedule change) or `inherit` (preauthorize schedule changes only in current Auto mode; does not elevate scheduled task execution). Apply via capability reprepare. `default_mode`: startup mode (`build`, `plan`, `accept-edits`, `auto`); explicit -y overrides it; terminal mode switches are temporary, while the WebUI records its non-Auto selection here. `allow` / `deny`: rules such as `Bash(git *)`, `Read(<path>)` or \
         `mcp__<server>__<tool>`. `deny` wins, and `allow` never opens a sensitive path.\n\
         - `[dap]` `enabled` (default true): local DAP debugging with automatic Python/debugpy and LLDB discovery on launch. Optional `[dap.adapters.<id>]` `command` / `args` override built-ins; adapters are installed separately. Reload configuration after editing; never put credentials in adapter arguments. Debugging uses execution approval and is not restored with a session.\n\
         - `[coding]` `architecture_topology` (default false): opt in to read-only repository architecture evidence; use `/config` to toggle and reload capabilities, or reload/restart after editing the file. No scan until the tool is called.\n\
         - `[coding]` `project_check_hint` (default true): offer a known check from a trusted project on a failed-test repair when the command is missing. Grants no permission to run it.\n\
         - `[quality]` `enabled` (default false), `[[quality.gates]]` with unique `name`, explicit shell `command`, and `timeout_secs` (1–300, default 60). Independent of approval mode; `/quality on|off|status|evidence|waive <reason>` controls ordinary-task checks. No automatic rollback or commit. Commands still obey tool approvals.\n\
         - `[coding]` `auto_review` (default true; false removes automatic pre-handoff review guidance while retaining explicit reviews; `ATOMCODE_AUTO_REVIEW` overrides), \
         `max_rounds` (per turn; 0 = no cap; `ATOMCODE_TURN_MAX_ROUNDS` wins), \
         `max_reasoning_continuations` (automatic retries after a reasoning-only stop; 0–{max_reasoning_stop_retries}, default {default_reasoning_stop_retries}; configure via /config), \
         `repeat_stop_rounds` (stop a turn after this many rounds of the very same tool \
         calls; default 6, 0 = never; a round that waited a minute or more is not counted), \
         `bash_timeout_action` (a command still running at its timeout: `background`, the \
         default, keeps it as a background job whose end is reported, and stops it after 30 \
         minutes without output; `kill` stops it at the timeout; `-p` always stops it) \
         and `shell_guard_policy`: a shell command that reaches for credentials is asked \
         about (`prompt`, the default), refused and the turn ended (`strict`), or left to \
         the ordinary approval rules (`off`).\n\
         - `[loop_config]` `max_rounds`: how many passes a `/loop` may run (default 100; \
         0 = no cap).\n\
         - `[subagent]` `max_concurrent` (default 3) and `max_rounds` (default 0 = unbounded) for \
         delegated execution; `[team]` `max_members` (default 6) limits the persistent \
         roster, including idle members. `[team.role_request_budgets]` maps role names to provider calls per member turn (omitted or 0 = unlimited, plus at most one text-only closing call); `codex` / `claude` = `off` | `read-only` | `accept-edits` | \
         `auto`, and `[[subagent.external]]` entries (`name`, `kind` = `codex` | \
         `claude-code` | `grok` | `opencode`, `model`, `permission`, `timeout_secs`, `enabled`), add \
         an external CLI as a delegate. Codex and Claude Code also accept `reasoning_effort`. \
         Calls may override the profile's model and effort or shorten its timeout (default 1800s). \
         Use separate Git worktrees for simultaneous writable external agents. \
         Grok and OpenCode support only `read-only`. A `read-only` Claude Code has only its \
         Read, Grep and Glob tools and loads nothing from the project (hooks, permissions, MCP servers, CLAUDE.md).\n\
         - `[tools.todo]` `enabled`, and `eager` = `auto` | `preferred` | `always`.\n\
         - `[tools.atomgit]` `tool_search` (default true): discover the schemas of AtomGit and other low-frequency built-ins (scheduled tasks, `debug`, patch files) via `builtin_search`; false sends them all eagerly.\n\
         - `[tools.mcp]` `tool_search`: `on` (default), `auto`, or `off`; \
         lazily expose large MCP schemas through `mcp_search`, without changing approvals.\n\
         - `[tools.search]` `respect_gitignore`, `include_hidden`, `follow_symlinks`, `timeout_secs`, `max_entries`, `threads`: Glob/Grep discovery defaults; per-project search.toml under the product settings directory overrides individual keys; permissions still apply.\n\
         - `[tools.output]` `threshold_bytes`: a tool result larger than this (default \
         51200, clamped to 46080..=4194304) is saved whole and shown as a head + tail \
         preview that `fetch_output` reads past; `ATOMCODE_TOOL_OUTPUT_THRESHOLD_BYTES` \
         wins.\n\
         - `[lsp]` `enabled`, `auto_detect`, `ide_discovery_dir` (opt-in private window discovery), `ide_connection_file` (private IDE window binding path), and `[lsp.servers.<extension>]` = \
         `{{ command, args, root_markers, disabled, init_options_file or init_options, init_options_mode = on|auto|off, settings_file or settings }}`. \
         `[lsp.features]` and service `features` select definition/references/hover/diagnostics/document_symbols with on|auto|off. \
         `[lsp] trace = off|messages|verbose` enables bounded, redacted protocol logging. Relative LSP JSON files use the user config directory. \
         Use the lsp tool probe/status/reload operations to diagnose initialization and reread JSON files; command/policy changes require a new runtime.\n\
         - `[web_search]` `provider` = `auto` (default) | `exa` | `parallel` | `tavily` | `firecrawl` | `tinyfish` | `duckduckgo`, and `api_key` for Exa; the \
         `ATOMCODE_WEB_SEARCH_PROVIDER` and `EXA_API_KEY` environment variables win.\n\
         - `[cue]` `enabled` (default false): AI inline completion in an IDE (the ghost-text \
         suggestion at the cursor). Off by default because every suggestion spends model quota. \
         `model` names the selection that answers completions — empty uses the default model; a \
         completion wants a FAST model, so prefer a small one over the agent's capable one. \
         `timeout_secs` (1..=120, default 10) bounds one request: a suggestion that arrives after \
         the user kept typing is worse than none. Read by the daemon, which owns the credential \
         and the model; the IDE never holds a key. See docs/cue-inline-completion.md.\n\
         - `keep_interrupted_context` (keep a cancelled turn's partial work; default \
         true), `language` (`en` | `zh_CN`), `[network]` `upstream_retry_max_attempts`, \
         `[network.model_proxy]` (a proxy for model requests alone: `mode` = `inherit` (default) | \
         `follow_system` | `default_proxy` | `no_proxy`, `all` = its address; absent = same as \
         `[network.proxy]`), and `[datalog]` `enabled` / `dir`.\n\
         Sections not listed here are read by the front end, not by this runtime. \
         `describe_self` with `aspect: settings` lists the settings that are safe to \
         edit and when each takes effect.",
        file = config_file.display(),
        max_reasoning_stop_retries = atomcode_config::config::MAX_REASONING_STOP_RETRIES,
        default_reasoning_stop_retries = atomcode_config::config::DEFAULT_REASONING_STOP_RETRIES,
    )
}

/// `[web_search]` as the `tool-web` row takes it: `(provider, api_key)`.
///
/// The environment keeps the last word it always had — `ATOMCODE_WEB_SEARCH_PROVIDER`
/// over `provider`, `EXA_API_KEY` over `api_key` — by leaving the file's value out
/// when the variable is set, so the row falls back to it. Before this the section
/// was parsed and then read by nobody: a person's `provider = "duckduckgo"` did
/// nothing at all.
pub fn web_search_from_config(
    web_search: &atomcode_config::config::WebSearchConfig,
) -> (Option<String>, Option<String>) {
    let set = |name: &str| std::env::var(name).is_ok_and(|value| !value.trim().is_empty());
    let provider = (!set("ATOMCODE_WEB_SEARCH_PROVIDER"))
        .then(|| web_search.provider.trim().to_string())
        .filter(|provider| !provider.is_empty());
    let api_key = (!set("EXA_API_KEY"))
        .then(|| web_search.api_key.clone())
        .flatten()
        .filter(|key| !key.trim().is_empty());
    (provider, api_key)
}

pub fn credential_shell_policy_from_config(
    policy: atomcode_config::config::ShellGuardPolicy,
) -> atomcode_capabilities::tools::CredentialShellPolicy {
    match policy {
        atomcode_config::config::ShellGuardPolicy::Off => {
            atomcode_capabilities::tools::CredentialShellPolicy::Off
        }
        atomcode_config::config::ShellGuardPolicy::Prompt => {
            atomcode_capabilities::tools::CredentialShellPolicy::Prompt
        }
        atomcode_config::config::ShellGuardPolicy::Strict => {
            atomcode_capabilities::tools::CredentialShellPolicy::Strict
        }
    }
}

impl CodingRuntimeConfig {
    pub fn from_config(
        config: &atomcode_config::config::Config,
        working_dir: &std::path::Path,
        dirs: atomcode_capabilities::ProductDirs,
        provider_override: Option<&str>,
        telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
        dangerously_skip_permissions: bool,
        interactive: bool,
    ) -> Self {
        // Resolve through the single boundary (design §14.1). The override is a
        // model-selection id (a legacy provider name still resolves via
        // projection); without one, the active `default_model`/`default_provider`
        // selection is used. Fall back to the first catalog model so a missing or
        // invalid selection still starts something — parity with the old
        // `providers.keys().min()` fallback. For a legacy config the resolved
        // `selection_id` equals the old provider key, so every field below is
        // byte-identical to the previous `providers.get(name)` extraction.
        let requested = provider_override
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| config.effective_model_selection().unwrap_or_default());
        let (permission_rules, mut startup_warnings) =
            permission_rules_from_config(&config.permissions);
        let resolved = match config.resolve_model(Some(&requested)) {
            Ok(resolved) => Some(resolved),
            Err(error) if error.is::<atomcode_config::config::MissingBoundApiKey>() => {
                startup_warnings.push(error.to_string());
                None
            }
            Err(_) => {
                let mut ids: Vec<String> = config.logical_models().into_keys().collect();
                ids.sort();
                ids.into_iter()
                    .find_map(|id| config.resolve_model(Some(&id)).ok())
            }
        };
        let r = resolved.as_ref();
        startup_warnings.extend(r.and_then(|r| {
            let id = &r.selection_id;
            config.models.get(id)?.effective_window_problem(id)
        }));
        // The external agents are resolved again at each spawn site
        // (`parts::prepare_from_config`); what they said about the file is said
        // once, here.
        startup_warnings
            .extend(crate::parts::resolve_external_subagents(&config.subagent, interactive).1);
        Self {
            startup_warnings,
            compact_token_limit: config.compaction.token_limit.map(|limit| limit.get()),
            compact_stub_recent_budget: config
                .compaction
                .stub_recent_budget
                .map(|limit| limit.get()),
            compact_resume_policy: config.compaction.resume_policy.clone(),
            compact_summary_model: config.compaction.summary_model.clone(),
            extra_skill_dirs: config.skills.extra_dirs.clone(),
            dirs: dirs.clone(),
            api_key: r.and_then(|r| r.api_key.clone()).unwrap_or_default(),
            base_url: r.and_then(|r| r.base_url.clone()).unwrap_or_default(),
            model: r.map(|r| r.model.clone()).unwrap_or_default(),
            system_prompt: r.and_then(|r| r.system_prompt.clone()),
            prompt_overrides: Default::default(),
            supports_vision: r.map(|r| r.supports_vision).unwrap_or(false),
            preferred_language: Some(atomcode_config::i18n::resolve_initial_locale(
                None,
                config.language,
            )),
            todo: config.tools.todo.clone(),
            atomgit_enabled: atomcode_config::config::atomgit_enabled_from_env(
                std::env::var("ATOMCODE_ATOMGIT").ok().as_deref(),
                config.tools.atomgit.enabled,
            ),
            tool_output_threshold_bytes: config.tools.output.threshold_bytes,
            atomgit_tool_search: config.tools.atomgit.tool_search,
            mcp_tool_search: config.tools.mcp.tool_search,
            tool_search: config.tools.search.clone(),
            provider_name: r.map(|r| r.selection_id.clone()).unwrap_or_default(),
            working_dir: working_dir.to_path_buf(),
            context_window: r.map(|r| r.context_window as u32).unwrap_or(128_000),
            effective_window: r.and_then(|r| r.effective_window).map(|value| value as u32),
            max_tokens: r.and_then(|r| r.max_tokens).map(|value| value as u32),
            mcp: true,
            telemetry,
            datalog: config.datalog.clone(),
            quality: config.quality.clone(),
            reasoning_history: r.and_then(|r| r.reasoning_history.clone()),
            reasoning_effort: r.and_then(|r| r.reasoning_effort.clone()),
            reasoning_effort_levels: r.and_then(|r| r.reasoning_effort_levels.clone()),
            provider_type: r
                .map(|r| r.provider_type.clone())
                .unwrap_or_else(|| "openai".into()),
            thinking_enabled: r.and_then(|r| r.thinking_enabled),
            thinking_type: r.and_then(|r| r.thinking_type.clone()),
            thinking_keep: r.and_then(|r| r.thinking_keep.clone()),
            initial_mode: if dangerously_skip_permissions {
                crate::runtime::RuntimeMode::Auto
            } else {
                config
                    .permissions
                    .default_mode
                    .map(Into::into)
                    .unwrap_or_default()
            },
            dangerously_skip_permissions,
            interactive,
            keep_interrupted_context: config.keep_interrupted_context,
            credential_shell_policy: credential_shell_policy_from_config(
                config.coding.shell_guard_policy,
            ),
            permission_rules: std::sync::Arc::new(permission_rules),
            automation_approval: config.permissions.automation_approval,
            user_agent: r.and_then(|r| r.user_agent.clone()),
            headers: r.map(|r| r.headers.clone()).unwrap_or_default(),
            skip_tls_verify: r.map(|r| r.skip_tls_verify).unwrap_or(false),
            retry_max_attempts: r.and_then(|r| r.retry_max_attempts),
            response_header_timeout_secs: r.and_then(|r| r.response_header_timeout_secs),
            upstream_retry_max_attempts: config.network.upstream_retry_max_attempts,
            loop_max_rounds: resolve_loop_max_rounds(
                config.loop_config.max_rounds,
                std::env::var("ATOMCODE_LOOP_MAX_ROUNDS").ok().as_deref(),
            ),
            turn_max_rounds: resolve_turn_max_rounds(
                config.coding.max_rounds,
                std::env::var("ATOMCODE_TURN_MAX_ROUNDS").ok().as_deref(),
            ),
            architecture_topology: config.coding.architecture_topology,
            project_check_hint: config.coding.project_check_hint,
            auto_review: resolve_auto_review(
                config.coding.auto_review,
                std::env::var("ATOMCODE_AUTO_REVIEW").ok().as_deref(),
            ),
            repeat_stop_rounds: config.coding.repeat_stop_rounds,
            bash_timeout_action: config.coding.bash_timeout_action,
            max_reasoning_continuations: config.coding.max_reasoning_continuations,
            subagent_config: Some(Arc::new(config.clone())),
            // Default off; only the interactive TUI opts in (see the CLI's
            // TUI spawn sites and `event_loop::reload_runtime_provider_from`).
            round_cap_checkpoint: false,
            next_prompt_suggestions: false,
            background_wakeups: false,
            require_approval_hook: false,
            lsp: lsp_settings_from_config(&config.lsp, &dirs),
            dap: dap_settings_from_config(&config.dap),
            web_search_provider: web_search_from_config(&config.web_search).0,
            web_search_api_key: web_search_from_config(&config.web_search).1,
        }
    }

    pub fn agent_config(&self) -> CodingAgentConfig {
        let mut config = CodingAgentConfig::new(
            &self.api_key,
            &self.base_url,
            &self.model,
            &self.working_dir,
            self.dirs.clone(),
        );
        config.initial_mode = self.initial_mode;
        config.automation_approval = self.automation_approval;
        config.startup_warnings = self.startup_warnings.clone();
        config.extra_skill_dirs = self.extra_skill_dirs.clone();
        config.compact_token_limit = self.compact_token_limit;
        config.compact_stub_recent_budget = self.compact_stub_recent_budget;
        config.compact_resume_policy = self.compact_resume_policy.clone();
        config.compact_summary_model = self.compact_summary_model.clone();
        config.context_window = self.context_window;
        config.effective_window = self.effective_window;
        config.supports_vision = self.supports_vision;
        config.supports_reasoning_effort =
            atomcode_config::config::endpoint_supports_reasoning_effort(
                self.reasoning_effort.as_deref(),
                self.reasoning_effort_levels.as_deref(),
            );
        config.effort_levels = effort_levels_for(
            config.supports_reasoning_effort,
            self.reasoning_effort_levels.as_deref(),
        );
        config.system_prompt = self.system_prompt.clone();
        config.preferred_language = self.preferred_language;
        config.todo = self.todo.clone();
        config.atomgit_enabled = self.atomgit_enabled;
        config.atomgit_tool_search = self.atomgit_tool_search;
        config.tool_output_threshold_bytes = self.tool_output_threshold_bytes;
        config.mcp_tool_search = self.mcp_tool_search;
        config.tool_search = self.tool_search.clone();
        config.provider_name = self.provider_name.clone();
        config.chat_options.max_tokens = self.max_tokens;
        config.telemetry = self.telemetry.clone();
        config.datalog = self.datalog.clone();
        config.quality = self.quality.clone();
        config.reasoning_history = self.reasoning_history.clone();
        config.chat_options.reasoning_effort =
            atomcode_kernel::provider::ReasoningEffort::from_config(
                self.reasoning_effort.as_deref(),
            );
        config.provider_type = self.provider_type.clone();
        config.thinking_enabled = self.thinking_enabled;
        config.thinking_type = self.thinking_type.clone();
        config.thinking_keep = self.thinking_keep.clone();
        config.user_agent = self.user_agent.clone();
        config.headers = self.headers.clone();
        config.skip_tls_verify = self.skip_tls_verify;
        config.retry_max_attempts = self.retry_max_attempts;
        config.response_header_timeout_secs = self.response_header_timeout_secs;
        config.upstream_retry_max_attempts = self.upstream_retry_max_attempts;
        config.loop_max_rounds = self.loop_max_rounds;
        config.max_rounds = self.turn_max_rounds;
        config.auto_review = self.auto_review;
        config.architecture_topology = self.architecture_topology;
        config.project_check_hint = self.project_check_hint;
        config.repeat_stop_rounds = self.repeat_stop_rounds;
        config.bash_timeout_action = self.bash_timeout_action;
        config.max_reasoning_continuations = self.max_reasoning_continuations;
        config.subagent_config = self.subagent_config.clone();
        config.interactive = self.interactive;
        if self.interactive {
            config.request_timeout = None;
        }
        config.keep_interrupted_context = self.keep_interrupted_context;
        config.credential_shell_policy = self.credential_shell_policy;
        config.permission_rules = self.permission_rules.clone();
        config.round_cap_checkpoint = self.round_cap_checkpoint;
        config.next_prompt_suggestions = self.next_prompt_suggestions;
        config.background_wakeups = self.background_wakeups;
        config.require_approval_hook = self.require_approval_hook;
        config.lsp = self.lsp.clone();
        config.dap = self.dap.clone();
        config.web_search_provider = self.web_search_provider.clone();
        config.web_search_api_key = self.web_search_api_key.clone();
        config
    }
}

/// Advertise only explicitly declared levels. Wire support for a fixed value
/// does not establish which other values a selector may offer.
pub(crate) fn effort_levels_for(supports: bool, declared_levels: Option<&[String]>) -> Vec<String> {
    if supports {
        atomcode_config::config::declared_effort_levels(declared_levels)
            .into_iter()
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    }
}

pub fn apply_provider_config(
    config: &mut CodingAgentConfig,
    provider: &atomcode_config::config::provider::ProviderConfig,
) {
    config.model = provider.model.clone();
    config.supports_vision = provider.accepts_images();
    if let Some(base_url) = &provider.base_url {
        config.base_url = base_url.clone();
    }
    let api_key = provider.resolved_api_key();
    if provider.api_key_is_resolved || api_key.is_some() {
        config.api_key = api_key.unwrap_or_default();
    }
    config.context_window = provider.context_window as u32;
    // A legacy-shaped entry has no budget; the previous model's is not its own.
    config.effective_window = None;
    config.chat_options.max_tokens = provider.max_tokens.map(|value| value as u32);
    config.chat_options.reasoning_effort = atomcode_kernel::provider::ReasoningEffort::from_config(
        provider.reasoning_effort.as_deref(),
    );
    config.supports_reasoning_effort = atomcode_config::config::endpoint_supports_reasoning_effort(
        provider.reasoning_effort.as_deref(),
        provider.reasoning_effort_levels.as_deref(),
    );
    config.effort_levels = effort_levels_for(
        config.supports_reasoning_effort,
        provider.reasoning_effort_levels.as_deref(),
    );
    config.provider_type = provider.provider_type.clone();
    config.reasoning_history = provider.reasoning_history.clone();
    config.thinking_enabled = provider.thinking_enabled;
    config.thinking_type = provider.thinking_type.clone();
    config.thinking_keep = provider.thinking_keep.clone();
    config.user_agent = provider.user_agent.clone();
    config.headers = provider.headers.clone();
    config.skip_tls_verify = provider.skip_tls_verify;
    config.retry_max_attempts = provider.retry_max_attempts;
    config.response_header_timeout_secs = provider.response_header_timeout_secs;
}

/// A thunk the runtime supplies that constructs a (gateway-signed) tier provider. `Some` on
/// success, `None` if construction failed (⇒ the tier falls back to the host provider).
pub type SubagentProvider =
    Arc<dyn Fn() -> Option<Arc<dyn atomcode_kernel::provider::LlmProvider>> + Send + Sync>;

pub type SubagentModelResolver = Arc<
    dyn Fn(&str) -> Result<Option<Arc<dyn atomcode_kernel::provider::LlmProvider>>, String>
        + Send
        + Sync,
>;

pub(crate) type SubagentUsageRecorderFactory =
    Arc<dyn Fn(&str, &str) -> atomcode_capabilities::session::DetachedUsageRecorder + Send + Sync>;
pub(crate) type SubagentTelemetryProviderFactory = Arc<
    dyn Fn(
            &str,
            Arc<dyn atomcode_kernel::provider::LlmProvider>,
        ) -> Result<Arc<dyn atomcode_kernel::provider::LlmProvider>, String>
        + Send
        + Sync,
>;

/// Swap-aware resolver for an explicit per-task model selection. Unlike a tier
/// cell it intentionally does not cache: every isolated child gets a fresh
/// provider, while `/model` reload atomically replaces the resolver.
pub struct SubagentModelProviders {
    resolver: std::sync::RwLock<SubagentModelResolver>,
    session_id: std::sync::RwLock<Option<String>>,
    usage_recorder_factory: std::sync::RwLock<Option<SubagentUsageRecorderFactory>>,
    telemetry_provider_factory: std::sync::RwLock<Option<SubagentTelemetryProviderFactory>>,
}

impl SubagentModelProviders {
    pub fn new(resolver: SubagentModelResolver) -> Arc<Self> {
        Arc::new(Self {
            resolver: std::sync::RwLock::new(resolver),
            session_id: std::sync::RwLock::new(None),
            usage_recorder_factory: std::sync::RwLock::new(None),
            telemetry_provider_factory: std::sync::RwLock::new(None),
        })
    }

    pub fn get(
        &self,
        selection: &str,
    ) -> Result<Option<Arc<dyn atomcode_kernel::provider::LlmProvider>>, String> {
        let resolver = self
            .resolver
            .read()
            .map_err(|_| "subagent model resolver is unavailable".to_string())?
            .clone();
        let mut provider = resolver(selection)?;
        if let Some(inner) = provider.take() {
            let model = inner.model_name().to_string();
            let factory = self
                .usage_recorder_factory
                .read()
                .ok()
                .and_then(|value| value.clone());
            let mut wrapped: Arc<dyn atomcode_kernel::provider::LlmProvider> = match factory {
                Some(factory) => {
                    Arc::new(atomcode_capabilities::session::UsageRecordingProvider::new(
                        inner,
                        factory(selection, &model),
                    ))
                }
                None => inner,
            };
            let telemetry_factory = self
                .telemetry_provider_factory
                .read()
                .map_err(|_| "subagent telemetry provider factory is unavailable".to_string())?
                .clone();
            if let Some(factory) = telemetry_factory {
                wrapped = factory(selection, wrapped)?;
            }
            if let Some(session_id) = self.session_id.read().ok().and_then(|value| value.clone()) {
                wrapped.bind_session_id(&session_id);
            }
            provider = Some(wrapped);
        }
        Ok(provider)
    }

    pub fn reset(&self, resolver: SubagentModelResolver) {
        if let Ok(mut current) = self.resolver.write() {
            *current = resolver;
        }
    }

    pub fn set_session_id(&self, session_id: &str) {
        if let Ok(mut current) = self.session_id.write() {
            *current = Some(session_id.to_string());
        }
    }

    pub(crate) fn set_usage_recorder_factory(&self, factory: SubagentUsageRecorderFactory) {
        if let Ok(mut current) = self.usage_recorder_factory.write() {
            *current = Some(factory);
        }
    }

    pub(crate) fn set_telemetry_provider_factory(
        &self,
        factory: Option<SubagentTelemetryProviderFactory>,
    ) {
        if let Ok(mut current) = self.telemetry_provider_factory.write() {
            *current = factory;
        }
    }
}

/// A `task`-tier provider cell: lazily built and SWAP-AWARE. Holds a `thunk` (re-resolvable
/// on a `/model` swap) plus a lazily-populated build `cache`. `get()` builds on first use and
/// caches (keeps startup cheap — no reqwest client until the first `task`); `reset()` re-points
/// the thunk and drops the cache. Shared as an `Arc` between [`CodingAgentConfig`] and the
/// already-built TaskTool, so the runtime can update tier routing on a model swap in place.
struct TierInner {
    thunk: SubagentProvider,
    /// `None` = not built yet; `Some(inner)` = built exactly once (`inner == None` means the
    /// thunk yielded no provider — host-equal or a failed build — so we do NOT retry the build
    /// on every dispatch). One `Mutex` over both fields makes `get`/`reset` atomic and prevents
    /// a concurrent double-build.
    cache: Option<Option<Arc<dyn atomcode_kernel::provider::LlmProvider>>>,
    /// The parent conversation's `x-atomcode-session-id` (set once at assemble). Bound onto the
    /// tier provider when it's built so a `task` fan-out's children send the SAME session id as
    /// the main conversation — the AtomGit gateway then treats them as one window and permits
    /// their concurrent requests (GLM-5.2 rejects concurrent DISTINCT-session requests, which
    /// otherwise forces the strong-tier subtasks to run serially). Survives `reset` (a `/model`
    /// swap changes the tier model, not the conversation identity).
    session_id: Option<String>,
    usage_recorder: Option<atomcode_capabilities::session::DetachedUsageRecorder>,
}

pub struct TierProvider {
    inner: std::sync::Mutex<TierInner>,
}

impl TierProvider {
    pub fn new(thunk: SubagentProvider) -> Arc<Self> {
        Arc::new(Self {
            inner: std::sync::Mutex::new(TierInner {
                thunk,
                cache: None,
                session_id: None,
                usage_recorder: None,
            }),
        })
    }

    /// The built provider (built lazily on first call, then cached — success OR a `None`
    /// result is remembered, so a failing build isn't re-attempted every dispatch), or `None`
    /// if the thunk yields none (⇒ the caller falls back to the host slot). Lock poisoning
    /// cannot occur under the workspace `panic = "abort"` profile, so `unwrap` is unreachable.
    pub fn get(&self) -> Option<Arc<dyn atomcode_kernel::provider::LlmProvider>> {
        let mut g = self.inner.lock().unwrap();
        if let Some(cached) = &g.cache {
            return cached.clone();
        }
        let mut built = (g.thunk)();
        if let Some(recorder) = g.usage_recorder.clone() {
            if let Some(provider) = built.take() {
                built = Some(Arc::new(
                    atomcode_capabilities::session::UsageRecordingProvider::new(provider, recorder),
                ));
            }
        }
        // Bind the parent session id onto the freshly-built provider so subtask children carry
        // the main conversation's `x-atomcode-session-id` (one gateway window ⇒ concurrent OK).
        if let (Some(sid), Some(p)) = (&g.session_id, &built) {
            p.bind_session_id(sid);
        }
        g.cache = Some(built.clone());
        built
    }

    pub fn set_usage_recorder(
        &self,
        recorder: atomcode_capabilities::session::DetachedUsageRecorder,
    ) {
        let mut g = self.inner.lock().unwrap();
        g.usage_recorder = Some(recorder);
        // A model/provider reload may change attribution. Rebuild lazily so a
        // cached provider can never keep writing under the previous identity.
        g.cache = None;
    }

    /// Record the parent conversation's session id, to be bound onto the tier provider when
    /// built (see [`TierInner::session_id`]). Set once at assemble, BEFORE the first `get()`; if
    /// a provider is somehow already cached, bind immediately too (idempotent — the adapter's
    /// `bind_session_id` is a one-shot `OnceLock`).
    pub fn set_session_id(&self, session_id: &str) {
        let mut g = self.inner.lock().unwrap();
        g.session_id = Some(session_id.to_string());
        if let Some(Some(p)) = &g.cache {
            p.bind_session_id(session_id);
        }
    }

    /// Re-point at a freshly-resolved thunk and drop the cache — the next `get()` rebuilds.
    /// Called by the runtime on a `/model` swap so tier routing re-resolves against the new host.
    /// The recorded `session_id` PERSISTS (a model swap changes the tier model, not the
    /// conversation), so the rebuilt provider is re-bound to the same window on the next `get()`.
    pub fn reset(&self, thunk: SubagentProvider) {
        let mut g = self.inner.lock().unwrap();
        g.thunk = thunk;
        g.cache = None;
    }
}

/// Share of the CodingPlan 5h rolling `call_limit` a single `/goal` may consume
/// (percent). A goal that eats more than this starves the user's interactive work
/// and other controllers within the same rolling window.
const GOAL_ROUND_SHARE_PERCENT: i64 = 30;
/// Floor so a micro plan still yields a usable goal budget.
const GOAL_ROUND_FLOOR: u32 = 50;
/// Fallback when there is no CodingPlan `call_limit` to derive from
/// (non-CodingPlan provider, offline, pre-login) and no explicit env override.
const GOAL_ROUND_FALLBACK: u32 = 300;

/// Explicit `ATOMCODE_GOAL_MAX_ROUNDS` override, if set and parseable.
pub fn goal_max_rounds_env() -> Option<u32> {
    std::env::var("ATOMCODE_GOAL_MAX_ROUNDS")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
}

/// Resolve the `/goal` round cap. Precedence: explicit env override → a share of
/// the CodingPlan binding-window `call_limit` (Pro 1000 → 300, Lite 800 → 240) →
/// a flat fallback. Pure so the host can call it once `call_limit` is known
/// without threading config plumbing.
pub fn derive_goal_max_rounds(env_override: Option<u32>, call_limit: Option<i64>) -> u32 {
    if let Some(explicit) = env_override {
        return explicit;
    }
    match call_limit {
        Some(limit) if limit > 0 => {
            u32::try_from(limit.saturating_mul(GOAL_ROUND_SHARE_PERCENT) / 100)
                .unwrap_or(GOAL_ROUND_FALLBACK)
                .max(GOAL_ROUND_FLOOR)
        }
        _ => GOAL_ROUND_FALLBACK,
    }
}

fn default_goal_max_rounds() -> u32 {
    // Construction happens before CodingPlan `call_limit` is known; the host
    // re-derives with the real limit after login via `derive_goal_max_rounds`.
    derive_goal_max_rounds(goal_max_rounds_env(), None)
}
fn default_turn_max_rounds() -> u32 {
    std::env::var("ATOMCODE_TURN_MAX_ROUNDS")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

fn default_tool_loop_policy() -> Option<ToolLoopPolicy> {
    resolve_tool_loop_policy(
        std::env::var("ATOMCODE_TOOL_LOOP_WARNING_THRESHOLD")
            .ok()
            .as_deref(),
        std::env::var("ATOMCODE_TOOL_LOOP_STOP_THRESHOLD")
            .ok()
            .as_deref(),
    )
}

fn resolve_tool_loop_policy(
    warning_env: Option<&str>,
    stop_env: Option<&str>,
) -> Option<ToolLoopPolicy> {
    let requested_stop = stop_env.and_then(|value| value.trim().parse::<u32>().ok());
    if requested_stop == Some(0) {
        return None;
    }
    // Values below 3 cannot satisfy the public policy invariant (warning >= 2
    // and warning < stop), so malformed/unsafe external input retains the shipped
    // 3/5 policy instead of panicking or silently disabling protection.
    let stop = requested_stop.filter(|value| *value >= 3).unwrap_or(5);
    let fallback_warning = 3.min(stop - 1).max(2);
    let warning = warning_env
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|value| *value >= 2 && *value < stop)
        .unwrap_or(fallback_warning);
    Some(
        ToolLoopPolicy::new(warning, stop)
            .expect("resolved tool-loop thresholds satisfy the policy invariant"),
    )
}
fn default_goal_max_duration_secs() -> u64 {
    // Wall-clock is a poor bound for an autonomous goal: it kills slow-but-productive
    // work and lets fast runaways burn a full window well inside the limit, and it is
    // only checked between rounds so a single long round sails past it. Default OFF
    // (0 = disabled); the goal is bounded by the round cap + evaluator. Re-enable
    // explicitly via ATOMCODE_GOAL_MAX_DURATION_SECS if a hard time cap is ever wanted.
    std::env::var("ATOMCODE_GOAL_MAX_DURATION_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}
fn default_loop_max_rounds() -> u32 {
    resolve_loop_max_rounds(
        100,
        std::env::var("ATOMCODE_LOOP_MAX_ROUNDS").ok().as_deref(),
    )
}

/// Resolve the product-level `/loop` round high-water mark.
///
/// Drivers with their own loop controller must use this resolver too so the
/// `ATOMCODE_LOOP_MAX_ROUNDS` override, including `0 = unbounded`, has one
/// meaning across runtime-owned and driver-owned loop modes.
pub fn resolve_loop_max_rounds(configured: u32, env: Option<&str>) -> u32 {
    env.and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(configured)
}

/// Environment policy overrides the config; invalid values keep the config value.
pub fn resolve_auto_review(configured: bool, env: Option<&str>) -> bool {
    match env.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("0" | "false" | "off") => false,
        Some("1" | "true" | "on") => true,
        _ => configured,
    }
}

/// Resolve the per-turn round cap.
///
/// Env `ATOMCODE_TURN_MAX_ROUNDS` (if a valid u32) takes priority over the
/// TOML `[coding] max_rounds` value. `0` is preserved (means unbounded).
/// Non-parseable env values fall back to the TOML-configured value.
/// Same shape as `resolve_loop_max_rounds`.
pub fn resolve_turn_max_rounds(configured: u32, env: Option<&str>) -> u32 {
    env.and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(configured)
}

impl CodingAgentConfig {
    /// Whether to ask the model for a next prompt after a turn: the driver shows
    /// one, and the person has not turned it off.
    pub fn suggests_next_prompt(&self) -> bool {
        self.next_prompt_suggestions
            && self
                .subagent_config
                .as_deref()
                .is_none_or(|config| config.ui.next_prompt_suggestions)
    }

    /// The window compaction pressure is measured against: the model's budget
    /// when it has one, never more than what it can physically hold.
    pub fn compaction_window(&self) -> u32 {
        match self.effective_window.filter(|budget| *budget > 0) {
            Some(budget) if self.context_window > 0 => budget.min(self.context_window),
            Some(budget) => budget,
            None => self.context_window,
        }
    }

    /// Whether a present human is attending this run (see [`Self::interactive`]). The verify
    /// mount sites gate on THIS accessor — not on a raw field — so the "is a human here to ask
    /// for a check?" decision and its rationale live in one place: attended → don't FORCE a
    /// post-edit verify continuation (the human can request one); unattended (headless /
    /// scheduled) → keep the forcing cadence.
    pub fn is_attended(&self) -> bool {
        self.interactive
    }

    /// Construct with the required fields and sane defaults for the rest.
    ///
    /// `dirs` is required on purpose: a runtime that guessed its tree would read a
    /// login, a memory or a session from wherever the environment happened to
    /// point — and a program embedding it would find out from a user.
    pub fn new(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
        working_dir: impl Into<PathBuf>,
        dirs: atomcode_capabilities::ProductDirs,
    ) -> Self {
        let model = model.into();
        Self {
            automation: None,
            follow_up_service: None,
            startup_warnings: Vec::new(),
            extra_skill_dirs: Vec::new(),
            dirs,
            api_key: api_key.into(),
            base_url: base_url.into(),
            provider_name: model.clone(),
            supports_vision: atomcode_capabilities::provider::model_suggests_vision(&model),
            supports_reasoning_effort: false,
            effort_levels: Vec::new(),
            model,
            system_prompt: None,
            preferred_language: None,
            todo: Default::default(),
            atomgit_enabled: true,
            atomgit_tool_search: true,
            tool_output_threshold_bytes: None,
            mcp_tool_search: Default::default(),
            tool_search: Default::default(),
            working_dir: working_dir.into(),
            context_window: 128_000,
            effective_window: None,
            stream_timeout: default_stream_timeout(),
            first_token_timeout: default_first_token_timeout(),
            request_timeout: Some(Duration::from_secs(300)),
            max_continuations: 50,
            max_rounds: default_turn_max_rounds(),
            auto_review: true,
            architecture_topology: false,
            project_check_hint: true,
            repeat_stop_rounds: None,
            bash_timeout_action: Default::default(),
            max_reasoning_continuations: None,
            require_approval_hook: false,
            round_cap_checkpoint: false,
            next_prompt_suggestions: false,
            background_wakeups: false,
            interactive: false,
            tool_loop_policy: default_tool_loop_policy(),
            goal_max_rounds: default_goal_max_rounds(),
            goal_max_duration_secs: default_goal_max_duration_secs(),
            loop_max_rounds: default_loop_max_rounds(),
            chat_options: Default::default(),
            telemetry: None,
            datalog: atomcode_config::config::DatalogConfig::default(),
            quality: Default::default(),
            reasoning_history: None,
            provider_type: "openai".into(),
            thinking_enabled: None,
            thinking_type: None,
            thinking_keep: None,
            compact_threshold: 0.7,
            compact_token_limit: None,
            compact_stub_recent_budget: None,
            compact_resume_policy: None,
            compact_summary_model: None,
            web_search_provider: None,
            web_search_api_key: None,
            lsp: Default::default(),
            dap: Default::default(),
            keep_interrupted_context: false,
            credential_shell_policy: Default::default(),
            permission_rules: Default::default(),
            automation_approval: Default::default(),
            initial_mode: Default::default(),
            user_agent: None,
            headers: Default::default(),
            skip_tls_verify: false,
            retry_max_attempts: None,
            response_header_timeout_secs: None,
            upstream_retry_max_attempts: None,
            subagent_config: None,
            subagent_fast_provider: None,
            subagent_capable_provider: None,
            subagent_model_providers: None,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_configured_reasoning_stop_budget_reaches_the_recovery_row() {
        let config: atomcode_config::Config =
            toml::from_str("[coding]\nmax_reasoning_continuations = 0\n").unwrap();
        let project = tempfile::tempdir().unwrap();
        let runtime = super::CodingRuntimeConfig::from_config(
            &config,
            project.path(),
            super::product_dirs_from_env(),
            None,
            None,
            false,
            false,
        );
        let layer = crate::on_harness::runtime_config_rows(&runtime.agent_config()).unwrap();
        let recovery = layer
            .ops
            .iter()
            .find_map(|op| match op {
                atomcode_plexus::Op::Patch { id, config, .. } if id == "truncation-recovery" => {
                    config.as_ref()
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(recovery["max_reasoning_stop_continuations"], 0);
        assert!(recovery.get("max_no_progress_continuations").is_none());
    }

    /// The mounted `code_review` row builds its reviewer from
    /// `ReviewToolConfig::default()`, not from this config. Its stream deadlines
    /// used to be a private 120s, so a long-reasoning model the conversation
    /// waited on for 300s was cut off the moment it was asked to review.
    #[test]
    fn code_review_reviewer_inherits_conversation_stream_deadlines() {
        let conversation =
            super::CodingAgentConfig::new("", "", "model", "/work", super::product_dirs_from_env());
        let reviewer = atomcode_review::ReviewToolConfig::default();
        assert_eq!(reviewer.stream_timeout, conversation.stream_timeout);
        assert_eq!(
            reviewer.first_token_timeout,
            conversation.first_token_timeout
        );
        let standalone = atomcode_review::ReviewAgentConfig::new(
            "",
            "",
            "model",
            "/work",
            super::product_dirs_from_env(),
        );
        assert_eq!(standalone.stream_timeout, conversation.stream_timeout);
        assert_eq!(
            standalone.first_token_timeout,
            conversation.first_token_timeout
        );
    }

    #[test]
    fn auto_review_environment_policy_is_independent() {
        for configured in [true, false] {
            assert_eq!(super::resolve_auto_review(configured, None), configured);
            assert_eq!(
                super::resolve_auto_review(configured, Some("invalid")),
                configured
            );
            for value in ["0", "false", " OFF "] {
                assert!(!super::resolve_auto_review(configured, Some(value)));
            }
            for value in ["1", "true", " ON "] {
                assert!(super::resolve_auto_review(configured, Some(value)));
            }
        }
    }

    #[test]
    fn auto_review_policy_reaches_agent_configuration() {
        let config = atomcode_config::Config::default();
        let mut runtime = super::CodingRuntimeConfig::from_config(
            &config,
            std::path::Path::new("/work"),
            super::product_dirs_from_env(),
            None,
            None,
            false,
            false,
        );
        for enabled in [false, true] {
            runtime.auto_review = enabled;
            assert_eq!(runtime.agent_config().auto_review, enabled);
        }
    }

    #[test]
    fn automation_approval_reaches_agent_configuration() {
        for policy in ["always", "inherit"] {
            let config: atomcode_config::Config = toml::from_str(&format!(
                "[permissions]\nautomation_approval = {policy:?}\n"
            ))
            .unwrap();
            let runtime = super::CodingRuntimeConfig::from_config(
                &config,
                std::path::Path::new("/work"),
                super::product_dirs_from_env(),
                None,
                None,
                false,
                false,
            );
            assert_eq!(runtime.agent_config().automation_approval.as_str(), policy);
        }
    }

    #[test]
    fn configured_initial_mode_and_explicit_skip_reach_agent_config() {
        use crate::runtime::RuntimeMode;
        for (name, expected) in [
            ("build", RuntimeMode::Build),
            ("plan", RuntimeMode::Plan),
            ("accept-edits", RuntimeMode::AcceptEdits),
            ("auto", RuntimeMode::Auto),
        ] {
            let config = toml::from_str::<atomcode_config::Config>(&format!(
                "[permissions]\ndefault_mode = {name:?}\n"
            ))
            .unwrap();
            for skip in [false, true] {
                let runtime = super::CodingRuntimeConfig::from_config(
                    &config,
                    std::path::Path::new("/work"),
                    super::product_dirs_from_env(),
                    None,
                    None,
                    skip,
                    false,
                );
                assert_eq!(
                    runtime.agent_config().initial_mode,
                    if skip { RuntimeMode::Auto } else { expected }
                );
            }
        }
        let config = atomcode_config::Config::default();
        let runtime = super::CodingRuntimeConfig::from_config(
            &config,
            std::path::Path::new("/work"),
            super::product_dirs_from_env(),
            None,
            None,
            false,
            false,
        );
        assert_eq!(runtime.agent_config().initial_mode, RuntimeMode::Build);
    }

    use super::*;

    #[test]
    fn configured_skill_roots_reach_the_agent_config() {
        let mut source = atomcode_config::config::Config::default();
        source.skills.extra_dirs = vec!["~/external/skills".into()];
        let runtime = CodingRuntimeConfig::from_config(
            &source,
            std::path::Path::new("/project"),
            atomcode_capabilities::ProductDirs::new("/home/test", ".test"),
            None,
            None,
            false,
            true,
        );
        assert_eq!(
            runtime.agent_config().extra_skill_dirs,
            source.skills.extra_dirs
        );
    }

    /// The home the config file is in is the product's: AtomCode's by default,
    /// in the words it always used, and the configured product's otherwise.
    #[test]
    fn the_config_file_is_described_as_the_product_s() {
        let file = std::path::Path::new("/h/config.toml");
        let stock = describe_config_file(file);
        assert!(stock.contains("`reasoning_effort`") && stock.contains("1800s"));
        assert!(
            stock.contains("— the AtomCode home's `config.toml`"),
            "{stock}"
        );
        assert_eq!(
            stock,
            describe_config_file_for(file, &crate::persona::ProductIdentity::default())
        );
        let renamed = describe_config_file_for(
            file,
            &crate::persona::ProductIdentity::new("OtherCode", "示例数据服务中心"),
        );
        assert!(
            renamed.contains("— the OtherCode home's `config.toml`"),
            "{renamed}"
        );
        assert!(!renamed.contains("AtomCode"), "{renamed}");
    }

    /// The whole point of the `[permissions]` table is that it reaches the GATE. Assert the
    /// full TOML → `CodingRuntimeConfig` → `CodingAgentConfig` path, because a config that
    /// parses but is dropped somewhere in the middle looks exactly like a config that works.
    #[test]
    fn permission_rules_survive_the_toml_to_agent_config_path() {
        let mut config = atomcode_config::config::Config::default();
        config.permissions.allow = vec!["Bash(git *)".to_string()];
        config.permissions.deny = vec!["Bash(rm -rf *)".to_string()];

        let runtime = CodingRuntimeConfig::from_config(
            &config,
            std::path::Path::new("/work"),
            crate::config::product_dirs_from_env(),
            None,
            None,
            false,
            false,
        );
        let agent = runtime.agent_config();
        let cwd = std::path::Path::new("/work");
        let git = serde_json::json!({ "command": "git status" }).to_string();
        let rm = serde_json::json!({ "command": "rm -rf /" }).to_string();
        assert_eq!(
            agent.permission_rules.decide(
                &atomcode_capabilities::tools::SensitivePaths::of(
                    &crate::config::product_dirs_from_env()
                ),
                "bash",
                &git,
                cwd
            ),
            atomcode_capabilities::tools::RuleDecision::Allow
        );
        assert_eq!(
            agent.permission_rules.decide(
                &atomcode_capabilities::tools::SensitivePaths::of(
                    &crate::config::product_dirs_from_env()
                ),
                "bash",
                &rm,
                cwd
            ),
            atomcode_capabilities::tools::RuleDecision::Deny
        );
    }

    #[test]
    fn shell_guard_policy_maps_at_the_coding_boundary() {
        assert_eq!(
            credential_shell_policy_from_config(atomcode_config::config::ShellGuardPolicy::Off),
            atomcode_capabilities::tools::CredentialShellPolicy::Off
        );
        assert_eq!(
            credential_shell_policy_from_config(atomcode_config::config::ShellGuardPolicy::Prompt),
            atomcode_capabilities::tools::CredentialShellPolicy::Prompt
        );
        assert_eq!(
            credential_shell_policy_from_config(atomcode_config::config::ShellGuardPolicy::Strict),
            atomcode_capabilities::tools::CredentialShellPolicy::Strict
        );
    }

    #[test]
    fn ordinary_turns_are_unbounded_by_default() {
        let c = CodingAgentConfig::new(
            "k",
            "https://x/v1",
            "m",
            "/tmp",
            crate::config::product_dirs_from_env(),
        );
        assert_eq!(c.max_rounds, 0);
        // No CodingPlan info at construction → the non-CodingPlan fallback.
        assert_eq!(c.goal_max_rounds, 300);
        // The wall-clock cap is OFF by default (0 = disabled); the goal is bounded
        // by the round cap + evaluator instead. Re-enable via env if ever needed.
        assert_eq!(c.goal_max_duration_secs, 0);
    }

    #[test]
    fn lsp_config_maps_to_runtime_and_agent_without_becoming_default_on() {
        let mut config = atomcode_config::config::Config::default();
        assert!(!config.lsp.enabled);
        config.lsp.enabled = true;
        config.lsp.ide_connection_file = Some(std::path::PathBuf::from("/private/ide-window.json"));
        config.lsp.ide_discovery_dir = Some(std::path::PathBuf::from("/private/windows"));
        config.lsp.auto_detect = false;
        config.lsp.diagnostics_settle_delay_ms = 725;
        config.lsp.servers.insert(
            ".rs".into(),
            atomcode_config::lsp_registry::LspServerConfig {
                command: "custom-ra".into(),
                args: vec!["--stdio".into()],
                root_markers: vec!["Cargo.toml".into()],
                options: Default::default(),
            },
        );
        let runtime = CodingRuntimeConfig::from_config(
            &config,
            std::path::Path::new("/workspace"),
            crate::config::product_dirs_from_env(),
            None,
            None,
            false,
            false,
        );
        assert_eq!(
            runtime.lsp.ide_connection_file,
            config.lsp.ide_connection_file
        );
        assert_eq!(runtime.lsp.ide_discovery_dir, config.lsp.ide_discovery_dir);
        assert!(runtime.lsp.enabled);
        assert!(!runtime.lsp.auto_detect);
        assert_eq!(runtime.lsp.settle_delay_ms, 725);
        let agent = runtime.agent_config();
        let rust = agent.lsp.servers.get(".rs").unwrap();
        assert_eq!(rust.command, "custom-ra");
        assert_eq!(rust.args, vec!["--stdio"]);

        let defaults = CodingAgentConfig::new(
            "",
            "",
            "",
            "/workspace",
            crate::config::product_dirs_from_env(),
        );
        assert!(!defaults.lsp.enabled);
    }

    #[test]
    fn derive_goal_rounds_scales_with_plan_call_limit() {
        // 30% of the binding 5h window's call_limit. Pro=1000 → 300, Lite=800 → 240.
        assert_eq!(derive_goal_max_rounds(None, Some(1000)), 300);
        assert_eq!(derive_goal_max_rounds(None, Some(800)), 240);
    }

    #[test]
    fn derive_goal_rounds_env_override_wins_over_plan() {
        // An explicit ATOMCODE_GOAL_MAX_ROUNDS is the user's word — it beats the
        // plan-derived value regardless of call_limit.
        assert_eq!(derive_goal_max_rounds(Some(150), Some(1000)), 150);
        assert_eq!(derive_goal_max_rounds(Some(1), None), 1);
    }

    #[test]
    fn derive_goal_rounds_falls_back_without_plan() {
        // Non-CodingPlan / offline / unknown call_limit → flat fallback, never a
        // hardcoded 200 tied to one plan tier.
        assert_eq!(derive_goal_max_rounds(None, None), 300);
        assert_eq!(derive_goal_max_rounds(None, Some(0)), 300);
        assert_eq!(derive_goal_max_rounds(None, Some(-5)), 300);
    }

    #[test]
    fn derive_goal_rounds_floors_tiny_plans() {
        // A micro window (30% = 30) must still leave a usable goal budget.
        assert_eq!(derive_goal_max_rounds(None, Some(100)), 50);
    }

    // Fix #4: saturating_mul prevents a debug-panic on adversarial i64::MAX
    // call_limit (plain * would overflow in debug builds). After saturation the
    // i64→u32 try_from fails and falls back to GOAL_ROUND_FALLBACK (300).
    #[test]
    fn derive_goal_rounds_saturating_mul_no_panic_on_i64_max() {
        // Must not panic in debug builds, and must return GOAL_ROUND_FALLBACK.
        let result = derive_goal_max_rounds(None, Some(i64::MAX));
        assert_eq!(
            result, 300,
            "i64::MAX call_limit must fall back to GOAL_ROUND_FALLBACK (300)"
        );
    }

    #[test]
    fn runtime_config_passes_preferred_language_to_agent() {
        let mut source = atomcode_config::config::Config::default();
        source.language = Some(Locale::ZhCn);
        let runtime = CodingRuntimeConfig::from_config(
            &source,
            std::path::Path::new("/tmp"),
            crate::config::product_dirs_from_env(),
            None,
            None,
            false,
            true,
        );

        assert_eq!(runtime.preferred_language, Some(Locale::ZhCn));
        assert_eq!(
            runtime.agent_config().preferred_language,
            Some(Locale::ZhCn)
        );
    }

    #[test]
    fn runtime_config_passes_datalog_settings_to_agent() {
        let mut source = atomcode_config::config::Config::default();
        source.datalog = atomcode_config::config::DatalogConfig {
            enabled: false,
            dir: Some("/var/tmp/atomcode-datalog".into()),
        };
        let runtime = CodingRuntimeConfig::from_config(
            &source,
            std::path::Path::new("/tmp"),
            crate::config::product_dirs_from_env(),
            None,
            None,
            false,
            true,
        );

        assert!(!runtime.datalog.enabled);
        assert_eq!(
            runtime.agent_config().datalog.dir.as_deref(),
            Some("/var/tmp/atomcode-datalog")
        );
    }

    #[test]
    fn runtime_config_passes_todo_policy_to_agent() {
        let mut source = atomcode_config::config::Config::default();
        source.tools.todo.enabled = false;
        source.tools.todo.eager = atomcode_config::config::TodoEagerness::Always;
        let runtime = CodingRuntimeConfig::from_config(
            &source,
            std::path::Path::new("/tmp"),
            crate::config::product_dirs_from_env(),
            None,
            None,
            false,
            true,
        );

        assert!(!runtime.todo.enabled);
        let agent = runtime.agent_config();
        assert!(!agent.todo.enabled);
        assert_eq!(
            agent.todo.eager,
            atomcode_config::config::TodoEagerness::Always
        );
    }

    #[test]
    fn from_config_resolves_a_legacy_provider_unchanged() {
        let source: atomcode_config::config::Config = serde_json::from_value(serde_json::json!({
            "default_provider": "MyDS",
            "providers": {
                "MyDS": {
                    "type": "openai",
                    "base_url": "https://api.deepseek.com/v1",
                    "api_key": "sk-legacy",
                    "model": "deepseek-chat",
                    "system_prompt": "LEGACY_PERSONA",
                    "context_window": 128000
                }
            }
        }))
        .unwrap();
        let rt = CodingRuntimeConfig::from_config(
            &source,
            std::path::Path::new("/tmp"),
            crate::config::product_dirs_from_env(),
            None,
            None,
            false,
            true,
        );
        assert_eq!(rt.system_prompt.as_deref(), Some("LEGACY_PERSONA"));
        assert_eq!(rt.agent_config().system_prompt, rt.system_prompt);
        assert_eq!(rt.provider_name, "MyDS");
        assert_eq!(rt.base_url, "https://api.deepseek.com/v1");
        assert_eq!(rt.api_key, "sk-legacy");
        assert_eq!(rt.model, "deepseek-chat");
        assert_eq!(rt.context_window, 128000);
        assert_eq!(rt.provider_type, "openai");
    }

    #[test]
    fn from_config_builds_a_new_schema_model_profile() {
        // One account, and a model profile selected by its `<account>/<model>` id
        // — the "one provider, multiple models" capability, resolved at the
        // runtime build seam without any legacy `[providers.*]`.
        let source: atomcode_config::config::Config = serde_json::from_value(serde_json::json!({
            "default_model": "acc/coder",
            "provider_accounts": { "acc": { "provider": "deepseek", "api_key": "sk-acc" } },
            "models": {
                "acc/coder": { "account": "acc", "model": "deepseek-coder", "context_window": 131072, "system_prompt": "MODEL_PERSONA" },
                "acc/chat": { "account": "acc", "model": "deepseek-chat", "context_window": 131072 }
            }
        }))
        .unwrap();
        // Default selection (acc/coder).
        let rt = CodingRuntimeConfig::from_config(
            &source,
            std::path::Path::new("/tmp"),
            crate::config::product_dirs_from_env(),
            None,
            None,
            false,
            true,
        );
        assert_eq!(rt.system_prompt.as_deref(), Some("MODEL_PERSONA"));
        assert_eq!(rt.agent_config().system_prompt, rt.system_prompt);
        assert_eq!(rt.provider_name, "acc/coder");
        assert_eq!(rt.model, "deepseek-coder");
        assert_eq!(rt.base_url, "https://api.deepseek.com/v1"); // preset default
        assert_eq!(rt.api_key, "sk-acc"); // shared account credential
        assert_eq!(rt.context_window, 131072);
        // The second model on the SAME account, selected by id — no duplicated
        // connection settings.
        let rt2 = CodingRuntimeConfig::from_config(
            &source,
            std::path::Path::new("/tmp"),
            crate::config::product_dirs_from_env(),
            Some("acc/chat"),
            None,
            false,
            true,
        );
        assert_eq!(rt2.model, "deepseek-chat");
        assert_eq!(rt2.api_key, "sk-acc");
        assert_eq!(rt2.base_url, "https://api.deepseek.com/v1");
    }

    #[test]
    fn explicit_vision_override_reaches_runtime_agent_config() {
        let source: atomcode_config::config::Config = serde_json::from_value(serde_json::json!({
            "default_model": "custom/qwen",
            "provider_accounts": {
                "custom": {
                    "provider": "openai",
                    "api_key": "sk-custom",
                    "base_url": "https://example.invalid/v1"
                }
            },
            "models": {
                "custom/qwen": {
                    "account": "custom",
                    "model": "qwen3.8max",
                    "supports_vision": true
                }
            }
        }))
        .unwrap();

        let runtime = CodingRuntimeConfig::from_config(
            &source,
            std::path::Path::new("/tmp"),
            crate::config::product_dirs_from_env(),
            None,
            None,
            false,
            true,
        );

        assert!(runtime.supports_vision);
        assert!(runtime.agent_config().supports_vision);
    }

    #[test]
    fn turn_max_rounds_env_overrides_toml() {
        assert_eq!(resolve_turn_max_rounds(200, Some("500")), 500);
        assert_eq!(resolve_turn_max_rounds(200, Some("0")), 0); // 0 关闭保留
        assert_eq!(resolve_turn_max_rounds(300, Some("bad")), 300); // 非法回退 TOML
        assert_eq!(resolve_turn_max_rounds(300, None), 300);
    }

    #[test]
    fn loop_round_env_override_wins_over_toml_and_preserves_zero() {
        assert_eq!(resolve_loop_max_rounds(100, Some("250")), 250);
        assert_eq!(resolve_loop_max_rounds(100, Some("0")), 0);
        assert_eq!(resolve_loop_max_rounds(80, Some("invalid")), 80);
        assert_eq!(resolve_loop_max_rounds(80, None), 80);
    }

    #[test]
    fn tool_loop_env_policy_is_validated_and_can_be_disabled() {
        let policy = resolve_tool_loop_policy(Some("10"), Some("12")).unwrap();
        assert_eq!(policy.warning_threshold(), 10);
        assert_eq!(policy.stop_threshold(), 12);
        assert!(resolve_tool_loop_policy(Some("10"), Some("0")).is_none());

        let fallback = resolve_tool_loop_policy(Some("99"), Some("4")).unwrap();
        assert_eq!(fallback.warning_threshold(), 3);
        assert_eq!(fallback.stop_threshold(), 4);

        // The shipped default when nothing is configured: warn at 3, stop at 5 —
        // two rounds for the course-correction to land before the turn is cut.
        let default = resolve_tool_loop_policy(None, None).unwrap();
        assert_eq!(default.warning_threshold(), 3);
        assert_eq!(default.stop_threshold(), 5);
    }

    #[test]
    fn coding_cfg_new_defaults_subagent_providers_none() {
        let c = CodingAgentConfig::new(
            "k",
            "https://api.example.com/v1",
            "m",
            "/tmp",
            crate::config::product_dirs_from_env(),
        );
        assert!(c.subagent_fast_provider.is_none());
        assert!(c.subagent_capable_provider.is_none());
        assert!(c.subagent_model_providers.is_none());
    }

    #[test]
    fn explicit_subagent_model_resolver_refreshes_and_binds_parent_session() {
        use std::sync::Mutex;

        struct RecP {
            model: &'static str,
            bound: Arc<Mutex<Option<String>>>,
        }
        #[async_trait::async_trait]
        impl atomcode_kernel::provider::LlmProvider for RecP {
            fn model_name(&self) -> &str {
                self.model
            }

            fn bind_session_id(&self, id: &str) {
                *self.bound.lock().unwrap() = Some(id.to_string());
            }

            async fn chat_stream(
                &self,
                _messages: &[atomcode_kernel::message::Message],
                _tools: &[atomcode_kernel::tool::ToolDef],
                _options: &atomcode_kernel::provider::ChatOptions,
            ) -> Result<
                futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
                atomcode_kernel::stream::ProviderError,
            > {
                unreachable!("not called in this test")
            }
        }

        let first_bound = Arc::new(Mutex::new(None));
        let first_capture = first_bound.clone();
        let resolver: SubagentModelResolver = Arc::new(move |selection| {
            assert_eq!(selection, "chosen");
            Ok(Some(Arc::new(RecP {
                model: "first",
                bound: first_capture.clone(),
            })))
        });
        let cell = SubagentModelProviders::new(resolver);
        cell.set_session_id("parent-session");
        let usage_calls = Arc::new(Mutex::new(Vec::new()));
        let usage_capture = usage_calls.clone();
        let usage_dir = tempfile::tempdir().unwrap();
        let usage_manager = Arc::new(atomcode_capabilities::session::SessionManager::with_root(
            usage_dir.path(),
        ));
        cell.set_usage_recorder_factory(Arc::new(move |selection, model| {
            usage_capture
                .lock()
                .unwrap()
                .push((selection.to_string(), model.to_string()));
            atomcode_capabilities::session::DetachedUsageRecorder::new(
                usage_manager.clone(),
                "parent-session",
                selection,
                model,
            )
        }));
        let telemetry_calls = Arc::new(Mutex::new(Vec::new()));
        let telemetry_capture = telemetry_calls.clone();
        cell.set_telemetry_provider_factory(Some(Arc::new(move |selection, provider| {
            telemetry_capture
                .lock()
                .unwrap()
                .push((selection.to_string(), provider.model_name().to_string()));
            Ok(provider)
        })));

        let first = cell.get("chosen").unwrap().unwrap();
        assert_eq!(first.model_name(), "first");
        assert_eq!(
            first_bound.lock().unwrap().as_deref(),
            Some("parent-session")
        );

        let second_bound = Arc::new(Mutex::new(None));
        let second_capture = second_bound.clone();
        cell.reset(Arc::new(move |_| {
            Ok(Some(Arc::new(RecP {
                model: "second",
                bound: second_capture.clone(),
            })))
        }));

        let second = cell.get("chosen").unwrap().unwrap();
        assert_eq!(second.model_name(), "second");
        assert_eq!(
            second_bound.lock().unwrap().as_deref(),
            Some("parent-session"),
            "resolver refresh must preserve the conversation identity"
        );
        assert_eq!(
            *usage_calls.lock().unwrap(),
            vec![
                ("chosen".to_string(), "first".to_string()),
                ("chosen".to_string(), "second".to_string()),
            ],
            "every explicit model child must receive fresh cost attribution"
        );
        assert_eq!(
            *telemetry_calls.lock().unwrap(),
            vec![
                ("chosen".to_string(), "first".to_string()),
                ("chosen".to_string(), "second".to_string()),
            ],
            "every explicit model child must pass through the telemetry decorator"
        );
    }

    #[test]
    fn tier_provider_builds_once_then_reset_rebuilds() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct StubP(&'static str);
        #[async_trait::async_trait]
        impl atomcode_kernel::provider::LlmProvider for StubP {
            fn model_name(&self) -> &str {
                self.0
            }
            async fn chat_stream(
                &self,
                _m: &[atomcode_kernel::message::Message],
                _t: &[atomcode_kernel::tool::ToolDef],
                _o: &atomcode_kernel::provider::ChatOptions,
            ) -> Result<
                futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
                atomcode_kernel::stream::ProviderError,
            > {
                unreachable!("not called in this test")
            }
        }

        let builds = Arc::new(AtomicUsize::new(0));
        let mk = |name: &'static str, builds: Arc<AtomicUsize>| -> SubagentProvider {
            Arc::new(move || {
                builds.fetch_add(1, Ordering::SeqCst);
                Some(Arc::new(StubP(name)) as Arc<dyn atomcode_kernel::provider::LlmProvider>)
            })
        };

        let cell = TierProvider::new(mk("deepseek", builds.clone()));
        // Lazy + cached: two gets, one build.
        assert_eq!(cell.get().unwrap().model_name(), "deepseek");
        assert_eq!(cell.get().unwrap().model_name(), "deepseek");
        assert_eq!(builds.load(Ordering::SeqCst), 1, "built once, then cached");

        // A /model swap resets the cell: new thunk + dropped cache → next get rebuilds.
        cell.reset(mk("glm", builds.clone()));
        assert_eq!(cell.get().unwrap().model_name(), "glm");
        assert_eq!(
            builds.load(Ordering::SeqCst),
            2,
            "reset forces a rebuild with the new model"
        );
    }

    #[test]
    fn tier_provider_caches_none_result_no_retry() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // A thunk that yields no provider (host-equal or a failed build) must be called ONCE,
        // then its `None` is remembered — not re-attempted (which would re-run build_provider)
        // every dispatch.
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let thunk: SubagentProvider = Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
            None
        });
        let cell = TierProvider::new(thunk);
        assert!(cell.get().is_none());
        assert!(cell.get().is_none());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "None result must be cached, thunk called once"
        );
    }

    #[test]
    fn tier_provider_binds_parent_session_id_on_build() {
        use std::sync::Mutex;
        // A provider that records what session id it was bound with.
        struct RecP(Arc<Mutex<Option<String>>>);
        #[async_trait::async_trait]
        impl atomcode_kernel::provider::LlmProvider for RecP {
            fn model_name(&self) -> &str {
                "rec"
            }
            fn bind_session_id(&self, id: &str) {
                *self.0.lock().unwrap() = Some(id.to_string());
            }
            async fn chat_stream(
                &self,
                _m: &[atomcode_kernel::message::Message],
                _t: &[atomcode_kernel::tool::ToolDef],
                _o: &atomcode_kernel::provider::ChatOptions,
            ) -> Result<
                futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
                atomcode_kernel::stream::ProviderError,
            > {
                unreachable!("not called in this test")
            }
        }
        let bound = Arc::new(Mutex::new(None));
        let b2 = bound.clone();
        let thunk: SubagentProvider = Arc::new(move || {
            Some(Arc::new(RecP(b2.clone())) as Arc<dyn atomcode_kernel::provider::LlmProvider>)
        });
        let cell = TierProvider::new(thunk);
        // Set the parent session id BEFORE the first build (as `assemble` does).
        cell.set_session_id("parent-sess-123");
        let _ = cell.get(); // first get builds the provider → binds the id
        assert_eq!(
            bound.lock().unwrap().as_deref(),
            Some("parent-sess-123"),
            "the tier provider must bind the parent session id when built"
        );
    }
}

// Manual Debug: `atomcode_telemetry::Telemetry` is not `Debug`. Skip it; redact the
// api_key while we're here.
impl std::fmt::Debug for CodingAgentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodingAgentConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("provider_name", &self.provider_name)
            .field("working_dir", &self.working_dir)
            .field("dirs", &self.dirs)
            .field("context_window", &self.context_window)
            .field("effective_window", &self.effective_window)
            .field("stream_timeout", &self.stream_timeout)
            .field("first_token_timeout", &self.first_token_timeout)
            .field("request_timeout", &self.request_timeout)
            .field("interactive", &self.interactive)
            .field("max_continuations", &self.max_continuations)
            .field("max_rounds", &self.max_rounds)
            .field("tool_loop_policy", &self.tool_loop_policy)
            .field("goal_max_rounds", &self.goal_max_rounds)
            .field("goal_max_duration_secs", &self.goal_max_duration_secs)
            .field("chat_options", &self.chat_options)
            .field("telemetry", &self.telemetry.is_some())
            .finish_non_exhaustive()
    }
}
