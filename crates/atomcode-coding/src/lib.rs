//! # atomcode-coding (L2)
//!
//! The CODING specialization. It assembles the neutral kernel ([`atomcode_kernel`]),
//! the capabilities ([`atomcode_capabilities`]) and the plugin harness
//! ([`atomcode_harness`]) into a runnable coding agent that **self-corrects** — and
//! it does so with ZERO `atomcode-core` involvement.
//!
//! Two phases, both public:
//!
//! 1. [`prepare`] builds the capability graph — tools, skills, MCP, the session
//!    binding, the approval stores — and hands back [`CodingParts`].
//! 2. [`runtime::mount`] mounts that graph as a plexus tree and returns the
//!    [`AgentHandle`](atomcode_kernel::agent::AgentHandle) a driver speaks to. The
//!    product IS the row list in [`on_harness`] plus the host rows in
//!    [`host_rows`]; there is no second assembly.
//!
//! What this crate owns on top of the neutral parts:
//! - **the row list** — which rows this product mounts, and the host rows only it
//!   can build (its session store, its delegation tools, its rate-limit policy);
//! - **the persona** — [`persona::coding_persona`], the coding system prompt;
//! - **the discipline** — [`discipline::unverified_edit`], the edit-then-verify
//!   judgement the `verify-cadence` row acts on.
//!
//! ```no_run
//! # async fn demo() -> Result<(), String> {
//! use atomcode_coding::{prepare, CodingAgentConfig, PrepareOptions};
//!
//! // Where this host keeps its data. This product's own hosts use
//! // `atomcode_coding::config::product_dirs_from_env()`; an embedder names its own.
//! let dirs = atomcode_capabilities::ProductDirs::new("/home/me/.myapp", ".myapp");
//! let cfg = CodingAgentConfig::new("sk-...", "https://api.deepseek.com/v1", "deepseek-chat", ".", dirs);
//! let opts = PrepareOptions::default();
//! let parts = prepare(&cfg, opts.clone()).await.map_err(|e| e.to_string())?;
//! # let provider: std::sync::Arc<dyn atomcode_kernel::provider::LlmProvider> = todo!();
//! let mounted = atomcode_coding::runtime::mount(&parts, &cfg, &opts, provider).await?;
//! // `mounted.handle` drives turns; `mounted.app` must outlive it.
//! # Ok(()) }
//! ```
//!
//! For the whole product with its session lifecycle, `/model`, undo and the rest,
//! use [`runtime::CodingRuntime`] rather than mounting by hand.

// Redirect ATOMCODE_HOME to a throwaway temp dir before any unit test runs, so the
// suite can't persist into the developer's real ~/.atomcode (see
// atomcode_kernel::test_support).
#[cfg(test)]
#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

mod background_jobs;
pub mod config;
mod controllers;
pub mod discipline;
mod display_images;
mod follow_up;
pub mod front_end;
mod git_index_policy;
pub mod host;
pub mod on_harness;
pub mod parts;
pub mod permission_settings;
pub mod persona;
pub mod plan_mode;
pub mod plugin_hooks;
pub mod policy_rows;
pub mod provider_factory;
pub mod read_only;
pub mod review_rows;
pub mod runtime;
pub mod session_store;
pub mod session_title;
pub mod team;
mod team_progress;
pub mod telemetry;
mod told;
pub mod told_once;
pub mod vision;

mod context_maintenance;
mod execution_policy;
pub mod host_rows;
mod init_prompt;
mod mcp_instructions;
mod mcp_tool_search;
pub mod native_log;
mod next_prompt_suggestion;
mod rate_limit;
mod recap;
pub use recap::CommittedRecap;
mod skill_first;
pub mod subagent_tiers;
mod todo;
mod tool_intent;

pub use atomcode_harness::commands::CommandAttachment;
/// The image type carried by [`UserInput`] / [`ImagePreprocessor`], re-exported
/// so driver crates can implement the hook without naming `atomcode_kernel`.
pub use atomcode_kernel::message::ImageContent;
pub use config::{
    apply_provider_config, resolve_loop_max_rounds, resolve_turn_max_rounds, CodingAgentConfig,
    CodingRuntimeConfig, SubagentModelProviders, SubagentModelResolver, SubagentProvider,
    TierProvider,
};
pub use controllers::{
    ended_because, GoalPhase, GoalProgress, GoalRecoveryKind, GoalRecoveryProgress, GoalRunReport,
    GoalTerminal, GoalTokenUsage, LoopProgress,
};
pub use init_prompt::{build_init_prompt, INIT_PROMPT, INIT_PROMPT_ZH_CN};
/// The side-call helper: one stateless, tool-less request whose answer a
/// program reads. Shared by every side call in the product (the next-prompt
/// guess, the recap, the IDE's inline completion) so they hold ONE policy —
/// low effort asked for, NO output cap, a timeout instead, and a truncated
/// answer refused.
pub use next_prompt_suggestion::{sample_side_call_messages, SideAnswer, SideSample};
pub use parts::{
    prepare, prepare_from_config, prepare_with_plugin_hook_source, prepare_with_plugin_hooks,
    subagent_enabled_from_env, CodingParts, HostPlugins, McpRowFacts, PrepareOptions,
    SessionBinding, SessionGrants, SessionMode, SubagentPolicy,
};
pub use persona::{coding_persona, ProductIdentity};
pub use plan_mode::PlanModeGate;
pub use plugin_hooks::{PluginHookSource, StaticPluginHookSource};
pub use provider_factory::{
    atomgit_provider_factory, derive_tier_config, install_subagent_tiers, refresh_subagent_tiers,
    resolve_subagent_tier_thunks, tier_provider_builder, AtomGitProviderAuthenticator,
    CodingProviderFactory, DefaultCodingProviderFactory, ProviderAuthenticator, ProviderBuildError,
};
pub use rate_limit::{
    AccountUsage, DayUse, Entitlement, ModelSeries, ModelUse, RateLimitWindow,
    RateLimitWindowSource,
};
pub use runtime::{
    Allowance, CodingRuntime, CodingRuntimeEvent, CodingRuntimeEvents, CodingRuntimeHandle,
    CodingRuntimeStart, CompactionInterruption, DeferredRuntimeState, DriverCommand,
    ImagePreprocessor, LocalContextInput, McpDetailSnapshot, McpRowsSnapshot, McpStatusSnapshot,
    McpToolApproval, McpToolsSnapshot, ProviderBootstrap, ProviderUnavailableReason, QueuedAction,
    QueuedPreview, ReconfigureKind, RewindCatalog, RewindResult, RewindScope, RuntimeContextStats,
    RuntimeError, RuntimeExit, RuntimeExitReason, RuntimeGeneration, RuntimeMode, RuntimePhase,
    RuntimeRequest, RuntimeSessionInfo, RuntimeSnapshotError, RuntimeStartError, RuntimeStatus,
    RuntimeTurnStats, RuntimeUnavailable, SequencedRuntimeEvent, SessionChanged, SubmitReceipt,
    TurnCompletion, UndoResult, UserInput, VisionNotice, WorkspaceScope,
};
pub use telemetry::{TelemetryHook, ToolTelemetryMiddleware};
pub use todo::{session_todo_state, TodoHook};
pub use vision::{run_vl_caption, should_skip, vl_model_display, PreprocessOutcome};

/// Re-export the CC external-hooks types so host adapters that resolve
/// plugin-contributed hooks can name [`cc_hooks::HookConfig`] without a direct
/// `atomcode-capabilities` dependency or its feature flag.
pub use atomcode_capabilities::cc_hooks;

/// The container a host's rows are written for, whole: [`plexus::Plugin`],
/// [`plexus::Layer`], [`plexus::Entry`], [`plexus::Context`] and the rest.
/// Re-exported because [`HostPlugins`] carries its types, so a host names the
/// same crate this one was built against. What a host can count on about
/// coding's own rows is in [`host`].
pub use atomcode_plexus as plexus;

mod session_reference;

mod mode_models;

/// Opt-in, runtime-owned quality verification and evidence.
pub mod quality;

#[cfg(test)]
mod auxiliary_response_tests;

mod dsh;
pub use dsh::browser_routes::{
    dsh_browser_command, dsh_browser_exchange, dsh_browser_session, BrowserCommandRequest,
    BrowserRouteRequest, BrowserSessionRequest,
};
pub use dsh::inventory::{dsh_browser_modules, dsh_packages, DshPackageStatus};
