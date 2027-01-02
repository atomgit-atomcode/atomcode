//! daemon `/live` transport and the shared `/chat` turn-construction helpers.

// This module runs IN the TUI process under `/webui`, so any write to the real
// stdout/stderr corrupts the terminal — diagnostics MUST use the file-sink
// `ctrace!`. These denies catch the common console-print forms when clippy runs;
// the `no_console_prints_in_live_path` test is the always-on backstop (clippy is
// not currently wired into CI). Inert (not an error) under a plain `cargo build`.
#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use atomcode_capabilities::tools::PermissionDecision;
use atomcode_coding::runtime::{CodingRuntimeEvent, CompactionCompletion};
use atomcode_config::config::Config;
use atomcode_i18n::product::{t, t_verbatim, Msg};
use atomcode_kernel::message::{ImageContent, Message as KernelMessage, SessionSnapshot};
use atomcode_telemetry::Telemetry;
use tokio::sync::{broadcast, mpsc, Mutex};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use std::sync::OnceLock;

pub(crate) use crate::approval_mode::ApprovalMode;

pub(crate) fn fallback_approval_decision(mode: ApprovalMode, explicit: bool) -> PermissionDecision {
    if explicit {
        return PermissionDecision::Deny;
    }
    match mode {
        // AcceptEdits auto-approval is implemented by WriteApprovalGate. Any
        // request that still reaches the driver requires a real approver
        // (for example bash or a sensitive path), so missing responders must
        // fail closed.
        ApprovalMode::AcceptEdits | ApprovalMode::Plan => PermissionDecision::Deny,
        ApprovalMode::Build | ApprovalMode::Auto => PermissionDecision::AllowOnce,
    }
}

/// Web/TUI 共同显示并下发给 Coding Runtime 的审批模式。
static LIVE_APPROVAL_MODE: StdMutex<ApprovalMode> = StdMutex::new(ApprovalMode::Build);

#[derive(Serialize)]
pub(crate) struct LiveGoalSnapshot {
    control_id: String,
    active: bool,
    round: u32,
    elapsed_secs: u64,
    condition: String,
    terminal: Option<String>,
    phase: String,
    last_reason: Option<String>,
    recovery: Option<atomcode_coding::GoalRecoveryProgress>,
}

/// 读取当前生效的审批模式。`pub(crate)` 以便 `/chat` 路径（非 sync webui）也据此
/// 选择 PermissionDecider——否则模式 pill 只在 sync 模式生效。
pub fn live_current_approval_mode() -> ApprovalMode {
    *LIVE_APPROVAL_MODE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn native_runtime_mode(mode: ApprovalMode) -> atomcode_coding::RuntimeMode {
    match mode {
        ApprovalMode::Plan => atomcode_coding::RuntimeMode::Plan,
        ApprovalMode::Auto => atomcode_coding::RuntimeMode::Auto,
        ApprovalMode::AcceptEdits => atomcode_coding::RuntimeMode::AcceptEdits,
        ApprovalMode::Build => atomcode_coding::RuntimeMode::Build,
    }
}

/// Coding Runtime 是工作目录的唯一运行时所有者；未绑定时使用 daemon 项目状态。
fn live_current_working_dir(fallback: &Path) -> std::path::PathBuf {
    crate::native_live::binding()
        .map(|binding| binding.working_dir)
        .unwrap_or_else(|_| fallback.to_path_buf())
}

/// The working directory a request about `session` is served from.
///
/// A request that **names** a session is about that session, so it belongs to
/// that session's directory — not to the daemon's current one, which may be
/// another project's. Loading a session from the wrong directory gives it the
/// wrong project, and replacing a runtime that is serving it tears that one
/// down.
fn live_working_dir_for(session: Option<&str>, fallback: &Path) -> std::path::PathBuf {
    session
        .and_then(crate::native_live::working_dir_of)
        .unwrap_or_else(|| live_current_working_dir(fallback))
}

struct AuthoritativeTerminal {
    snapshot: SessionSnapshot,
}

/// 设置 live 视图审批模式；已绑定 runtime 的调用方另行下发 `SetMode`。
pub fn live_set_mode(mode: ApprovalMode) {
    *LIVE_APPROVAL_MODE.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    if let Ok(binding) = crate::native_live::binding() {
        let _ = crate::native_live::publish_unsequenced(
            &binding,
            atomcode_coding::CodingRuntimeEvent::ModeChanged {
                mode: native_runtime_mode(mode),
            },
        );
    }
}

/// The value `permissions.default_mode` stores for a runtime mode.
fn default_mode_value(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Build => "build",
        ApprovalMode::Plan => "plan",
        ApprovalMode::AcceptEdits => "accept-edits",
        ApprovalMode::Auto => "auto",
    }
}

/// Persist the chosen mode as the startup default, in place, so WebUI mode
/// switches survive the next start. Best-effort: the runtime switch already
/// landed, so a write failure is reported as a warning rather than refusing it.
fn persist_default_mode(mode: ApprovalMode) -> Result<(), String> {
    if !mode_can_persist(mode) {
        return Err(t(Msg::WebAutoModeNotSavedStartupDefault).into_owned());
    }
    persist_default_mode_at(&Config::default_path(), mode)
}

fn persist_default_mode_at(path: &Path, mode: ApprovalMode) -> Result<(), String> {
    let spec = atomcode_config::settings::SETTINGS
        .iter()
        .find(|spec| spec.id == "permissions.default_mode")
        .ok_or_else(|| t(Msg::WebPermissionsDefaultModeNotKnownSetting).into_owned())?;
    atomcode_config::ConfigStore::new(path)
        .update_document(|document| spec.patch(document, default_mode_value(mode)))
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn mode_can_persist(mode: ApprovalMode) -> bool {
    mode != ApprovalMode::Auto
}

fn persist_default_model(provider: &str) -> Result<(), String> {
    atomcode_config::provider_book::ProviderBook::default_book()
        .set_default(provider)
        .map_err(crate::api_provider_accounts::said)
}

fn provider_saved_warning(provider: &str) -> Option<String> {
    persist_default_model(provider).err().map(|error| {
        t(Msg::WebModelSwitchedSavingDefaultFailed {
            error: &error.to_string(),
        })
        .into_owned()
    })
}

fn provider_ok_response(provider: &str, persist: bool) -> serde_json::Value {
    let mut body = serde_json::json!({ "ok": true });
    if persist {
        if let Some(warning) = provider_saved_warning(provider) {
            body["warning"] = serde_json::Value::String(warning);
        }
    }
    body
}

#[cfg(test)]
pub(crate) struct ScopedApprovalModeForTest {
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl ScopedApprovalModeForTest {
    pub(crate) fn new() -> Self {
        static LOCK: OnceLock<StdMutex<()>> = OnceLock::new();
        let guard = LOCK
            .get_or_init(|| StdMutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        live_set_mode(ApprovalMode::Build);
        Self { _guard: guard }
    }
}

#[cfg(test)]
impl Drop for ScopedApprovalModeForTest {
    fn drop(&mut self) {
        live_set_mode(ApprovalMode::Build);
    }
}

/// 同步 daemon 的项目视图状态；运行时切换由 CodingRuntime 的可等待接口负责。
pub fn live_set_working_dir(dir: std::path::PathBuf) {
    let dir = crate::normalize_working_dir_case(dir);

    if let Some(store) = crate::DAEMON_PROJECT.lock().unwrap().as_ref() {
        let store = store.clone();
        let dir = dir.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut project = store.write().await;
                let old_dir = project.working_dir.clone();
                if old_dir != dir {
                    project.previous_dir = Some(old_dir);
                    project.working_dir = dir.clone();
                    project.name = dir
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "project".to_string());
                    let new_key = atomcode_capabilities::pathnorm::path_case_key(&dir);
                    project
                        .recent_dirs
                        .retain(|d| atomcode_capabilities::pathnorm::path_case_key(d) != new_key);
                    project.recent_dirs.insert(0, dir.clone());
                    project.recent_dirs.truncate(5);
                }
            });
        } else {
            let mut project = store.blocking_write();
            let old_dir = project.working_dir.clone();
            if old_dir != dir {
                project.previous_dir = Some(old_dir);
                project.working_dir = dir.clone();
                project.name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "project".to_string());
                let new_key = atomcode_capabilities::pathnorm::path_case_key(&dir);
                project
                    .recent_dirs
                    .retain(|d| atomcode_capabilities::pathnorm::path_case_key(d) != new_key);
                project.recent_dirs.insert(0, dir.clone());
                project.recent_dirs.truncate(5);
            }
        }
    }
}

/// Open `session` as a conversation of its own beside the terminal's.
///
/// With the terminal's runtime embedded, only the terminal's own session is
/// shared with it: a WebUI that opens or starts **another** conversation gets a
/// headless runtime for it, and the terminal stays where it is — so the two can
/// run at once instead of taking turns with one runtime.
///
/// `None` when there is no embedded terminal or the terminal holds `session`
/// (on screen or in a background slot): the caller keeps its usual path, which
/// brings a held session to the terminal's front. Otherwise where the
/// conversation now runs, or why it could not be opened.
pub(crate) async fn open_beside_terminal(
    state: &AppState,
    session: &str,
) -> Option<Result<(String, Option<String>), crate::native_live::LiveJoinError>> {
    let terminal = crate::native_live::embedded_binding()?;
    if terminal.session_id == session || crate::native_live::terminal_holds(session) {
        return None;
    }
    let working_dir = { state.project.read().await.working_dir.clone() };
    let open = |target: String, pending_copy| {
        crate::native_live::ensure_headless_with_lease(
            live_working_dir_for(Some(&target), &working_dir),
            state.telemetry.clone(),
            live_current_provider(),
            native_runtime_mode(live_current_approval_mode()),
            Some(target),
            pending_copy,
        )
    };
    // The session itself first: one this daemon already runs beside the
    // terminal is joined under the same lock that started it, so a tab that
    // opens it at the same moment cannot make it look taken.
    let refused = match open(session.to_string(), None).await {
        Ok(join) => return Some(Ok((join.binding.session_id, None))),
        Err(refused) => refused,
    };
    // Refused because another atomcode holds it (a terminal window, VS Code):
    // open a copy, as switching to such a session always did. Any other refusal
    // (a provider that is gone, a session that cannot be read) is answered as
    // it is — copying would leave a conversation on disk for nothing.
    if !refused.session_in_use() {
        return Some(Err(refused));
    }
    let mut copy = match crate::native_live::session_to_open_beside(session, &terminal.working_dir)
    {
        Ok(copy) if copy.forked_from.is_some() => copy,
        Ok(_) | Err(_) => return Some(Err(refused)),
    };
    match open(copy.id.clone(), Some(&mut copy)).await {
        Ok(join) => Some(Ok((join.binding.session_id, copy.forked_from))),
        Err(error) => {
            copy.discard_copy();
            Some(Err(error))
        }
    }
}

/// 请求当前 Coding Runtime 恢复指定会话。
pub async fn live_switch_session(
    session_id: String,
) -> Result<atomcode_coding::SessionChanged, crate::live_hub::HubError> {
    crate::native_live::resume_session(session_id).await
}

/// 当前生效的 provider 名由绑定 runtime 投影；未绑定时才回退共享启动默认。
fn live_current_provider() -> String {
    if let Ok(binding) = crate::native_live::binding() {
        return binding.provider;
    }
    Config::load(&Config::default_path())
        .map(|config| resolve_provider_name(&config, None))
        .unwrap_or_default()
}

/// Resolve the effective provider key: an explicit `provider_name` override wins,
/// otherwise the config's `default_provider`. Shared by the `/compact` and
/// `/context` commands so both select the same model for the same input.
pub(crate) fn resolve_provider_name(config: &Config, provider_name: Option<&str>) -> String {
    provider_name
        .map(|s| s.to_string())
        // Prefer the canonical selection (`default_model` then legacy
        // `default_provider`) so a new-schema default resolves correctly.
        .or_else(|| config.effective_model_selection())
        .unwrap_or_default()
}

// ============================================================================
/// Split a kernel user message into (text, images). Non-user messages yield empty.
fn extract_user_input(m: &KernelMessage) -> (String, Vec<ImageContent>) {
    use atomcode_kernel::message::Role;
    if m.role == Role::User {
        (m.text.clone(), m.images.clone())
    } else {
        (String::new(), Vec::new())
    }
}

/// Re-attach the VL-stripped originals onto the terminal snapshot. The runtime
/// strips image bytes from the caption it sends a text-only model, so the
/// authoritative terminal messages come back image-less; match each real user
/// turn (in order, skipping synthetics/system) to its `turn_base` twin and copy
/// the original text+images back so the persisted/display conversation keeps the
/// thumbnail. Operates directly on kernel messages (image bytes live in
/// `Message::images`, not a MultiPart wrapper).
fn restore_images_from_turn_base(
    mut messages: Vec<KernelMessage>,
    turn_base: &[KernelMessage],
) -> Vec<KernelMessage> {
    use atomcode_kernel::message::Role;

    let final_user_indexes: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(idx, msg)| (msg.role == Role::User && !msg.synthetic).then_some(idx))
        .collect();
    let mut final_user_indexes = final_user_indexes.into_iter();

    for original in turn_base
        .iter()
        .filter(|msg| msg.role == Role::User && !msg.synthetic)
    {
        let Some(idx) = final_user_indexes.next() else {
            continue;
        };
        if original.images.is_empty() {
            continue;
        }

        let Some(final_message) = messages.get_mut(idx) else {
            continue;
        };
        // Only restore when the terminal message lost its images (the common
        // VL-strip case); if it already carries images leave it untouched.
        if !final_message.images.is_empty() {
            continue;
        }
        if !original.text.is_empty() {
            final_message.text = original.text.clone();
        }
        final_message.images = original.images.clone();
    }

    messages
}

fn install_authoritative_terminal_snapshot(
    buffer: &mut Vec<KernelMessage>,
    mut snapshot: SessionSnapshot,
    turn_base: &[KernelMessage],
) {
    snapshot.messages = restore_images_from_turn_base(snapshot.messages, turn_base);
    *buffer = snapshot.messages;
}
fn committed_compaction_snapshot(
    event: &CodingRuntimeEvent,
) -> Result<Option<SessionSnapshot>, std::borrow::Cow<'static, str>> {
    let CodingRuntimeEvent::CompactionFinished {
        completion: CompactionCompletion::Completed(outcome),
    } = event
    else {
        return Ok(None);
    };
    if !outcome.committed || !outcome.is_manual() {
        return Ok(None);
    }
    let snapshot = outcome
        .committed_snapshot
        .as_deref()
        .ok_or_else(|| t(Msg::WebCompactCompletedWithoutResumableSessionSnapshot))?;
    Ok(Some(snapshot.clone()))
}

/// Derive the native runtime config for a `/chat` request.
pub(crate) fn chat_runtime_config(
    config: &Config,
    provider_name: &str,
    working_dir: &Path,
    telemetry: Arc<Telemetry>,
) -> atomcode_coding::CodingRuntimeConfig {
    // This configuration was just read, so its model proxy is the current one.
    atomcode_config::proxy::set_model_proxy(&config.network.model_proxy);
    // Resolve through the boundary so a new-schema / folded-CodingPlan selection
    // (which no longer lives in `config.providers`) still builds a runtime.
    let resolved = config.provider_config_for_selection(provider_name);
    let p = resolved.as_ref();
    let (permission_rules, mut startup_warnings) =
        atomcode_coding::config::permission_rules_from_config(&config.permissions);
    // Only a model profile can state a compaction budget; a legacy provider
    // entry has none.
    let profile = config.models.get(provider_name);
    startup_warnings.extend(profile.and_then(|m| m.effective_window_problem(provider_name)));
    atomcode_coding::CodingRuntimeConfig {
        require_approval_hook: false,
        startup_warnings,
        extra_skill_dirs: config.skills.extra_dirs.clone(),
        compact_token_limit: config.compaction.token_limit.map(|limit| limit.get()),
        compact_stub_recent_budget: config
            .compaction
            .stub_recent_budget
            .map(|limit| limit.get()),
        compact_resume_policy: config.compaction.resume_policy.clone(),
        compact_summary_model: config.compaction.summary_model.clone(),
        dirs: atomcode_coding::config::product_dirs_from_env(),
        api_key: p.and_then(|p| p.api_key.clone()).unwrap_or_default(),
        base_url: p.and_then(|p| p.base_url.clone()).unwrap_or_default(),
        model: p.map(|p| p.model.clone()).unwrap_or_default(),
        system_prompt: p.and_then(|p| p.system_prompt.clone()),
        prompt_overrides: Default::default(),
        supports_vision: p.is_some_and(|p| p.accepts_images()),
        preferred_language: Some(atomcode_config::i18n::resolve_initial_locale(
            None,
            config.language,
        )),
        todo: config.tools.todo.clone(),
        atomgit_tool_search: config.tools.atomgit.tool_search,
        atomgit_enabled: atomcode_config::config::atomgit_enabled_from_env(
            std::env::var("ATOMCODE_ATOMGIT").ok().as_deref(),
            config.tools.atomgit.enabled,
        ),
        tool_output_threshold_bytes: config.tools.output.threshold_bytes,
        mcp_tool_search: config.tools.mcp.tool_search,
        tool_search: config.tools.search.clone(),
        provider_name: provider_name.to_string(),
        working_dir: working_dir.to_path_buf(),
        context_window: p.map(|p| p.context_window as u32).unwrap_or(128_000),
        effective_window: profile
            .and_then(|m| m.compaction_budget())
            .map(|value| value as u32),
        max_tokens: p.and_then(|p| p.max_tokens).map(|m| m as u32),
        mcp: true,
        telemetry: Some(telemetry),
        datalog: config.datalog.clone(),
        quality: config.quality.clone(),
        reasoning_history: p.and_then(|p| p.reasoning_history.clone()),
        reasoning_effort: p.and_then(|p| p.reasoning_effort.clone()),
        reasoning_effort_levels: p.and_then(|p| p.reasoning_effort_levels.clone()),
        provider_type: p
            .map(|p| p.provider_type.clone())
            .unwrap_or_else(|| "openai".into()),
        thinking_enabled: p.and_then(|p| p.thinking_enabled),
        thinking_type: p.and_then(|p| p.thinking_type.clone()),
        thinking_keep: p.and_then(|p| p.thinking_keep.clone()),
        // The daemon answers `/chat` approvals at its own seam when an interactive
        // responder is registered; otherwise run_chat_turn_v2 applies the mode-specific,
        // fail-closed fallback. Keep the runtime round-trip enabled here.
        dangerously_skip_permissions: false,
        // Keep the fail-closed approval timeout for the daemon (current behavior).
        interactive: false,
        keep_interrupted_context: config.keep_interrupted_context,
        credential_shell_policy: atomcode_coding::config::credential_shell_policy_from_config(
            config.coding.shell_guard_policy,
        ),
        permission_rules: std::sync::Arc::new(permission_rules),
        automation_approval: config.permissions.automation_approval,
        initial_mode: config
            .permissions
            .default_mode
            .map(Into::into)
            .unwrap_or_default(),
        user_agent: p.and_then(|p| p.user_agent.clone()),
        headers: p.map(|p| p.headers.clone()).unwrap_or_default(),
        skip_tls_verify: p.map(|p| p.skip_tls_verify).unwrap_or(false),
        retry_max_attempts: p.and_then(|p| p.retry_max_attempts),
        response_header_timeout_secs: p.and_then(|p| p.response_header_timeout_secs),
        upstream_retry_max_attempts: config.network.upstream_retry_max_attempts,
        loop_max_rounds: atomcode_coding::resolve_loop_max_rounds(
            config.loop_config.max_rounds,
            std::env::var("ATOMCODE_LOOP_MAX_ROUNDS").ok().as_deref(),
        ),
        // Turn-level round cap. Reuse the canonical resolver (env > TOML) instead
        // of re-implementing the parse — same pattern as loop_max_rounds above.
        turn_max_rounds: atomcode_coding::resolve_turn_max_rounds(
            config.coding.max_rounds,
            std::env::var("ATOMCODE_TURN_MAX_ROUNDS").ok().as_deref(),
        ),
        architecture_topology: config.coding.architecture_topology,
        project_check_hint: config.coding.project_check_hint,
        auto_review: atomcode_coding::config::resolve_auto_review(
            config.coding.auto_review,
            std::env::var("ATOMCODE_AUTO_REVIEW").ok().as_deref(),
        ),
        repeat_stop_rounds: config.coding.repeat_stop_rounds,
        bash_timeout_action: config.coding.bash_timeout_action,
        max_reasoning_continuations: config.coding.max_reasoning_continuations,
        subagent_config: Some(Arc::new(config.clone())),
        // Daemon path has no TUI checkpoint picker; keep the hard round-cap.
        round_cap_checkpoint: false,
        // WebUI/daemon projection is intentionally deferred; avoid a hidden
        // auxiliary model request until that driver renders the suggestion.
        next_prompt_suggestions: false,
        // `/chat` answers one request; only `/live` (below) shows later turns.
        background_wakeups: false,
        lsp: atomcode_coding::config::lsp_settings_from_config(
            &config.lsp,
            &atomcode_coding::config::product_dirs_from_env(),
        ),
        dap: atomcode_coding::config::dap_settings_from_config(&config.dap),
        web_search_provider: atomcode_coding::config::web_search_from_config(&config.web_search).0,
        web_search_api_key: atomcode_coding::config::web_search_from_config(&config.web_search).1,
    }
}

/// Derive the runtime config for `/live`, whose UI has a complete request/respond
/// transport. Interactive requests park until an answer, cancellation, or shutdown.
pub(crate) fn live_runtime_config(
    config: &Config,
    provider_name: &str,
    working_dir: &Path,
    telemetry: Arc<Telemetry>,
) -> atomcode_coding::CodingRuntimeConfig {
    let mut runtime = chat_runtime_config(config, provider_name, working_dir, telemetry);
    runtime.interactive = true;
    // The live hub shows turns it did not submit (`live_hub`: a turn started
    // outside `submit`), so a background completion's turn reaches the page.
    runtime.background_wakeups = true;
    runtime
}

fn send_chat_runtime_error(
    events: &mpsc::UnboundedSender<ChatTurnEvent>,
    message: impl Into<String>,
) {
    let _ = events.send(ChatTurnEvent::Runtime(CodingRuntimeEvent::Agent(
        atomcode_kernel::event::AgentEvent::Error {
            message: message.into(),
            http_status: None,
            code: None,
            retryable: None,
            retry_after_secs: None,
            ends_turn: false,
        },
    )));
}

// Keep the native stream ordered while the HTTP driver is waiting for a person.
// A requester can withdraw without cancelling the turn (for example a plugin signal).
struct ChatRuntimeEvents {
    source: atomcode_coding::runtime::CodingRuntimeEvents,
    buffered: std::collections::VecDeque<CodingRuntimeEvent>,
}

impl ChatRuntimeEvents {
    async fn recv(&mut self) -> Option<CodingRuntimeEvent> {
        if let Some(event) = self.buffered.pop_front() {
            return Some(event);
        }
        self.source.recv().await.map(|e| e.event)
    }

    async fn wait_for_withdrawal(&mut self, request: &atomcode_coding::RuntimeRequest) {
        let outlives_turn =
            atomcode_coding::runtime::request_outlives_turn(&request.kind, &request.payload);
        let closes = |event: &CodingRuntimeEvent| {
            matches!(event, CodingRuntimeEvent::RequestResolved {id,..} if *id == request.id)
                || matches!(event, CodingRuntimeEvent::RuntimeStopped(_))
                || (!outlives_turn && matches!(event, CodingRuntimeEvent::TurnFinished(_)))
        };
        if self.buffered.iter().any(closes) {
            return;
        }
        while let Some(envelope) = self.source.recv().await {
            let done = closes(&envelope.event);
            self.buffered.push_back(envelope.event);
            if done {
                return;
            }
        }
    }
}
/// Bring the runtime to the mode chosen for this turn since it was admitted.
/// Returns the choice the runtime refused, whose turn goes on in `applied`.
async fn adopt_chosen_mode(
    handle: &atomcode_coding::CodingRuntimeHandle,
    changes: &mut tokio::sync::watch::Receiver<Option<ApprovalMode>>,
    applied: &mut ApprovalMode,
) -> Option<ApprovalMode> {
    loop {
        let chosen = *changes.borrow_and_update();
        let mode = chosen.filter(|mode| mode != applied)?;
        if let Err(error) = handle.set_mode(native_runtime_mode(mode)).await {
            tracing::warn!("running turn kept its approval mode: {error}");
            return Some(mode);
        }
        *applied = mode;
    }
}

/// Resolves once the running turn is switched to Auto.
async fn switched_to_auto(changes: &mut tokio::sync::watch::Receiver<Option<ApprovalMode>>) {
    if changes
        .wait_for(|mode| *mode == Some(ApprovalMode::Auto))
        .await
        .is_err()
    {
        std::future::pending::<()>().await;
    }
}

/// Wait for a structured user-input answer. An interactive question waits for
/// a human, so a configured `request_timeout` is honored as-is. `/chat` runs
/// with `request_timeout = None`, though: waiting unbounded there would let an
/// older extension (which still reports `X-AtomCode-Client: vscode` but does
/// not implement `/chat/user-input`) or a destroyed webview pin the whole turn,
/// so a bounded fallback degrades to `Null` instead — same contract as the
/// permission flow's degrade path.
const CHAT_USER_INPUT_FALLBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

async fn await_chat_user_input_response(
    rx: tokio::sync::oneshot::Receiver<serde_json::Value>,
    request_timeout: Option<std::time::Duration>,
) -> serde_json::Value {
    // A configured `request_timeout` is honored as-is. `/chat` runs with
    // `request_timeout = None`, though: waiting unbounded there would let an
    // older extension (which does not implement `/chat/user-input`) or a
    // destroyed webview pin the whole turn, so those waits are bounded by the
    // fallback timeout instead.
    let wait = request_timeout.unwrap_or(CHAT_USER_INPUT_FALLBACK_TIMEOUT);
    tokio::time::timeout(wait, rx)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(serde_json::Value::Null)
}

/// Startup advisories consumed by a `/chat` response.
///
/// Every `/chat` request builds its own temporary `CodingRuntime`, and each
/// runtime re-derives the same startup advisories (instruction-file states such
/// as an empty `AGENTS.md`, skill notices, resume notes) and
/// re-emits them as leading `ControllerWarning` events. Left alone the WebUI
/// repeats them on every input. The SSE stream records the texts as it
/// consumes them, so dropping an unpolled response leaves its warnings eligible.
pub(crate) struct StartupAdvisories {
    inner: std::sync::Mutex<AdvisoryIndex>,
}

type AdvisorySession = (String, String);

struct AdvisoryIndex {
    order: std::collections::VecDeque<AdvisorySession>,
    seen: std::collections::HashMap<AdvisorySession, std::collections::HashSet<String>>,
}

/// Bound the registry: one entry per chat session, warnings are few per
/// session, and a long-lived daemon should not accumulate every session id.
const STARTUP_ADVISORY_SESSIONS: usize = 512;

impl Default for StartupAdvisories {
    fn default() -> Self {
        Self {
            inner: std::sync::Mutex::new(AdvisoryIndex {
                order: Default::default(),
                seen: Default::default(),
            }),
        }
    }
}

impl StartupAdvisories {
    /// Record `message` as shown for `session`; returns `true` when the session
    /// already saw the exact same advisory text (a duplicate to drop).
    pub(super) fn already_shown(&self, session: AdvisorySession, message: &str) -> bool {
        let Ok(mut index) = self.inner.lock() else {
            // A poisoned lock never hides an advisory — show it.
            return false;
        };
        if !index.seen.contains_key(&session) {
            index.seen.insert(session.clone(), Default::default());
            index.order.push_back(session.clone());
            while index.order.len() > STARTUP_ADVISORY_SESSIONS {
                if let Some(evicted) = index.order.pop_front() {
                    index.seen.remove(&evicted);
                }
            }
        }
        match index.seen.get_mut(&session) {
            Some(shown) => !shown.insert(message.to_string()),
            None => false,
        }
    }
}

pub(super) fn chat_startup_advisories() -> &'static StartupAdvisories {
    static LEDGER: std::sync::OnceLock<StartupAdvisories> = std::sync::OnceLock::new();
    LEDGER.get_or_init(StartupAdvisories::default)
}

pub(crate) enum ChatTurnEvent {
    Runtime(CodingRuntimeEvent),
    StartupAdvisory(String),
    /// The turn took, or a stop took back, a message sent into it.
    Steered(String),
    SteerWithdrawn(String),
}

/// Drive a native runtime over `conv` and forward its native events to the shared
/// `/chat` consumer. `perm_rx` carries interactive approval decisions from `/chat/permission`
/// (`None` = apply [`fallback_approval_decision`] for the selected mode). The kernel
/// snapshot is written back to `conv` so the caller persists the completed turn.
/// What the person answered with "always allow this session" to `/chat`. Each of its
/// messages has a runtime of its own, and the answer went with the one it was given to:
/// the next message asked again.
fn session_grants(session_id: &str) -> atomcode_coding::SessionGrants {
    /// The sessions used last. One that is forgotten asks again.
    const KEPT: usize = 64;
    static GRANTS: std::sync::Mutex<Vec<(String, atomcode_coding::SessionGrants)>> =
        std::sync::Mutex::new(Vec::new());
    let mut kept = GRANTS.lock().unwrap_or_else(|error| error.into_inner());
    let grants = match kept.iter().position(|(id, _)| id == session_id) {
        Some(at) => kept.remove(at).1,
        None => Default::default(),
    };
    if kept.len() == KEPT {
        kept.remove(0);
    }
    kept.push((session_id.to_owned(), grants.clone()));
    grants
}

pub(crate) async fn run_chat_turn_v2(
    active_chats: crate::ActiveChatRegistry,
    operation_id: String,
    session_id: String,
    conv: Arc<Mutex<Vec<KernelMessage>>>,
    runtime_event_tx: mpsc::UnboundedSender<ChatTurnEvent>,
    cancel: CancellationToken,
    runtime_cfg: atomcode_coding::CodingRuntimeConfig,
    mut perm_rx: Option<mpsc::UnboundedReceiver<crate::permission_bridge::ChatPermission>>,
    permission_routes: crate::permission_bridge::PermissionResponders,
    user_input_responders: Option<crate::permission_bridge::UserInputResponders>,
    approval_mode: ApprovalMode,
) {
    use atomcode_capabilities::tools::{ApprovalRequest, ApprovalResponse, APPROVAL_KIND};
    use atomcode_coding::{CodingRuntime, TurnCompletion};
    use atomcode_kernel::event::AgentEvent;

    let emit = |event| {
        let _ = runtime_event_tx.send(ChatTurnEvent::Runtime(event));
    };

    // Split the just-submitted user input from the persisted prefix before runtime
    // startup. The buffer already holds kernel messages (cold summaries inline as
    // synthetic messages), so the prefix IS a `SessionSnapshot` of the remaining
    // messages — no core round-trip. The prefix is imported/initialized under the
    // target session's lease.
    let (prefix, user_text, user_images, turn_base) = {
        let c = conv.lock().await;
        let turn_base = c.clone();
        let mut msgs = c.clone();
        let last = msgs.pop();
        let (text, images) = last.as_ref().map(extract_user_input).unwrap_or_default();
        (SessionSnapshot::new(msgs), text, images, turn_base)
    };
    // Stash the ORIGINAL image to the display-only sidecar BEFORE it is stripped from the
    // model conversation below (`user_images = Vec::new()`), so a reloading client refills
    // the thumbnail from the sidecar. The /chat path previously skipped this, so the image
    // was lost after refresh for anyone loading the session fresh from disk. Mirrors /live.
    stash_vl_display_images(
        &runtime_cfg.working_dir,
        &session_id,
        &user_text,
        &user_images,
    );
    let (runtime, coding_cfg) = match crate::kernel_runtime::start_chat_runtime(
        runtime_cfg,
        atomcode_coding::SessionMode::ExternalSnapshot {
            id: session_id.clone(),
            snapshot: prefix,
        },
        session_grants(&session_id),
    )
    .await
    {
        Ok(runtime) => runtime,
        Err(error) => {
            send_chat_runtime_error(&runtime_event_tx, error.to_string());
            return;
        }
    };
    let CodingRuntime {
        handle,
        events,
        task,
        ..
    } = runtime;
    // Runtime preprocessing keeps these originals in its display-only sidecar
    // while retaining the existing text-only input for a non-vision model.
    if let Err(error) = handle.set_mode(native_runtime_mode(approval_mode)).await {
        send_chat_runtime_error(
            &runtime_event_tx,
            t(Msg::ChatModeSwitchFailed {
                error: &error.to_string(),
            })
            .into_owned(),
        );
        return;
    }
    // A headless surface waits for MCP before its first submit (`docs/adr/0002`),
    // as `atomcode -p` and the daemon's headless live runtime do. Every `/chat`
    // request is its own runtime, so every turn is that runtime's first: without
    // this wait a server slower than the first model request was never offered on
    // `/chat` at all, turn after turn. Bounded, and a timeout only lets the turn
    // start without the slow server. A stop while waiting goes to the turn's own
    // cancel path below rather than a second one here.
    tokio::select! {
        _ = handle.wait_mcp_ready(atomcode_capabilities::mcp::CONNECT_TIMEOUT) => {}
        _ = cancel.cancelled() => {}
    }
    let input = atomcode_coding::UserInput {
        text: user_text,
        images: user_images,
    };
    // The mode can be switched while the runtime is starting. What was chosen
    // before the bind is applied here; after it, `set_running_mode` does it.
    let mut mode_changes = active_chats.mode_changes(&operation_id).await;
    let mut applied_mode = approval_mode;
    adopt_chosen_mode(&handle, &mut mode_changes, &mut applied_mode).await;
    // Under this request's id: a stop that overtakes the message while a hook is
    // still judging it is answered, and the page takes its words back.
    if let Err(error) = handle.submit_tagged(operation_id.clone(), input).await {
        send_chat_runtime_error(
            &runtime_event_tx,
            t(Msg::ChatSubmitFailed {
                error: &error.to_string(),
            })
            .into_owned(),
        );
        return;
    }

    let steers = active_chats.steers(&operation_id).await;
    let abandon_steers = || {
        for id in steers.abandon() {
            let _ = runtime_event_tx.send(ChatTurnEvent::SteerWithdrawn(id));
        }
    };
    active_chats
        .bind_runtime(&operation_id, &session_id, handle.clone())
        .await;
    let refused_mode = adopt_chosen_mode(&handle, &mut mode_changes, &mut applied_mode).await;

    let mut events = ChatRuntimeEvents {
        source: events,
        buffered: Default::default(),
    };
    let mut cancelled = false;
    // The runtime's event task sends every startup warning before any other
    // event (its first act, no awaits between sends), so leading
    // `ControllerWarning`s in this stream are exactly the startup advisories.
    // Once anything else arrives the turn is underway and later
    // `ControllerWarning`s are turn-time facts that always forward.
    let mut startup_advisories_open = true;
    // The turn is over and a message sent into it is still unanswered: it opens
    // the next turn, or the runtime refuses it and this was the end.
    let mut finishing: Option<TurnCompletion> = None;
    let final_messages = loop {
        let ev = tokio::select! {
            _ = cancel.cancelled(), if !cancelled => {
                cancelled = true;
                steers.stop();
                let _ = handle.cancel().await;
                continue;
            }
            _ = steers.settled(), if finishing.is_some() => {
                finishing.take().map(CodingRuntimeEvent::TurnFinished)
            }
            ev = events.recv() => ev,
        };
        let ev = match ev {
            // It went without saying what became of them. The turn did end.
            None | Some(CodingRuntimeEvent::RuntimeStopped(_)) if finishing.is_some() => {
                abandon_steers();
                finishing.take().map(CodingRuntimeEvent::TurnFinished)
            }
            ev => ev,
        };
        let Some(ev) = ev else {
            send_chat_runtime_error(
                &runtime_event_tx,
                t(Msg::WebCodingRuntimeEventStreamClosedBefore),
            );
            break None;
        };
        if !matches!(ev, CodingRuntimeEvent::ControllerWarning(_)) {
            startup_advisories_open = false;
        }
        match ev {
            CodingRuntimeEvent::ControllerWarning(message) if startup_advisories_open => {
                let _ = runtime_event_tx.send(ChatTurnEvent::StartupAdvisory(message));
            }
            CodingRuntimeEvent::Request(request) if request.kind == APPROVAL_KIND => {
                let Ok(approval) = serde_json::from_value::<ApprovalRequest>(request.payload.clone())
                else {
                    let _ = handle.respond(request.id, serde_json::Value::Null).await;
                    continue;
                };
                let explicit = request.payload["requires_explicit_approval"] == true;
                let approval_mode = mode_changes
                    .borrow()
                    .filter(|mode| Some(*mode) != refused_mode)
                    .unwrap_or(applied_mode);
                let responder = perm_rx.as_mut().filter(|_| explicit || crate::approval_mode_requires_responder(approval_mode));
                if responder.is_some() {
                    permission_routes.pending_call(&session_id, Some(&approval.call_id));
                }
                // Capture identity before publishing: a fast HTTP client may consume
                // the route as soon as it sees the projected permission event.
                let expected_approval_id = permission_routes.approval_id(&session_id, &approval.call_id);
                emit(CodingRuntimeEvent::Request(request.clone()));
                let mut answer = match responder {
                    None => fallback_approval_decision(approval_mode, explicit).into(),
                    Some(_) if expected_approval_id.is_none() => PermissionDecision::Deny.into(),
                    Some(rx) => tokio::select! {
                        biased;
                        _ = events.wait_for_withdrawal(&request) => {
                            permission_routes.pending_call(&session_id, None);
                            continue;
                        }
                        // A request can already be queued when the outer loop
                        // observes cancellation. Its wait must still fail closed.
                        _ = cancel.cancelled() => {
                            cancelled = true;
                            steers.stop();
                            let _ = handle.cancel().await;
                            PermissionDecision::Deny.into()
                        }
                        answer = async {
                            // A withdrawn route may already have enqueued its HTTP reply.
                            while let Some(answer) = rx.recv().await {
                                if answer.approval_id == expected_approval_id
                                    && answer.call_id.as_deref() == Some(&approval.call_id) {
                                    return answer;
                                }
                            }
                            PermissionDecision::Deny.into()
                        } => answer,
                        // Auto would not have asked this. What needs the
                        // person's own word is still theirs to answer.
                        _ = switched_to_auto(&mut mode_changes), if !explicit => {
                            PermissionDecision::AllowOnce.into()
                        }
                    },
                };
                permission_routes.pending_call(&session_id, None);
                // A cancellation or stale answer can never install a persistent grant.
                // The HTTP route checks this too; the runtime remains authoritative.
                if cancel.is_cancelled() {
                    if !cancelled {
                        cancelled = true;
                        steers.stop();
                        let _ = handle.cancel().await;
                    }
                    answer = PermissionDecision::Deny.into();
                }
                // "Always allow this MCP tool" is carried out by this runtime — the
                // one the call belongs to — and names the tool the request is for,
                // not whatever the client sent alongside its answer.
                if answer.persist_mcp_tool && approval.tool.starts_with("mcp__") {
                    persist_mcp_tool_approval(&handle, approval.tool.clone()).await;
                }
                let decision = answer.decision;
                let response = match decision {
                    PermissionDecision::AllowOnce => ApprovalResponse::allow(),
                    PermissionDecision::AllowAlways => ApprovalResponse::allow_always(),
                    // The session-wide blanket must re-encode as itself, not fall to
                    // the `_ => deny` arm — otherwise "allow all Bash" becomes a denial
                    // on the sync `/chat` path (the `/live` handler mirrors this).
                    PermissionDecision::AllowAlwaysAll => ApprovalResponse::allow_all_bash(),
                    PermissionDecision::Deny => ApprovalResponse::deny(),
                };
                let mut value = serde_json::to_value(response).unwrap_or(serde_json::Value::Null);
                if let Some(command) = answer.edited_command.filter(|_| request.payload["can_edit_command"] == true) {
                    value = atomcode_capabilities::tools::approval::command_edit_response(&command);
                } else if answer.persist_project_rule {
                    value = if answer.call_id.as_deref() == Some(approval.call_id.as_str()) {
                        serde_json::json!({"decision":"allow", "save_project_rule":true})
                    } else { serde_json::json!({"decision":"deny"}) };
                }
                let _ = handle.respond(request.id, value).await;
            }
            CodingRuntimeEvent::Request(request)
                if request.kind
                    == atomcode_capabilities::tools::request_user_input::REQUEST_USER_INPUT_KIND =>
            {
                let Some(responders) = &user_input_responders else {
                    emit(CodingRuntimeEvent::Request(request.clone()));
                    let _ = handle.respond(request.id, serde_json::Value::Null).await;
                    continue;
                };
                let (tx, rx) = tokio::sync::oneshot::channel();
                responders.register(session_id.clone(), request.id, tx);
                // Register before publishing the SSE event so a very fast browser answer
                // cannot race the response route and be rejected as stale.
                emit(CodingRuntimeEvent::Request(request.clone()));
                let answer = await_chat_user_input_response(rx, coding_cfg.request_timeout);
                tokio::pin!(answer);
                let value = tokio::select! {
                    biased;
                    _ = events.wait_for_withdrawal(&request) => {
                        responders.unregister(&session_id, request.id);
                        continue;
                    }
                    _ = cancel.cancelled() => {
                        cancelled = true;
                        steers.stop();
                        let _ = handle.cancel().await;
                        serde_json::Value::Null
                    }
                    answer = &mut answer => answer,
                };
                responders.unregister(&session_id, request.id);
                let _ = handle.respond(request.id, value).await;
            }
            CodingRuntimeEvent::Request(request) => {
                emit(CodingRuntimeEvent::Request(request.clone()));
                let _ = handle.respond(request.id, serde_json::Value::Null).await;
            }
            CodingRuntimeEvent::Agent(AgentEvent::Accepted { ref command, .. })
                if steers.taken(command) =>
            {
                finishing = None;
                let _ = runtime_event_tx.send(ChatTurnEvent::Steered(command.clone()));
            }
            CodingRuntimeEvent::Agent(AgentEvent::Rejected { ref command, .. })
                if steers.withdrawn(command) =>
            {
                let _ = runtime_event_tx.send(ChatTurnEvent::SteerWithdrawn(command.clone()));
            }
            CodingRuntimeEvent::TurnFinished(completion @ TurnCompletion::Completed { .. }) => {
                if !cancelled && !steers.close() {
                    finishing = Some(completion);
                    continue;
                }
                abandon_steers();
                let snapshot = match &completion {
                    TurnCompletion::Completed { snapshot, .. } => snapshot.clone(),
                    TurnCompletion::SnapshotUnavailable { .. } => unreachable!(),
                };
                emit(CodingRuntimeEvent::TurnFinished(completion));
                break Some(AuthoritativeTerminal {
                    snapshot: snapshot.as_ref().clone(),
                });
            }
            event @ CodingRuntimeEvent::TurnFinished(TurnCompletion::SnapshotUnavailable {
                ..
            }) => {
                abandon_steers();
                emit(event);
                break None;
            }
            event @ CodingRuntimeEvent::CompactionStarted { .. }
            | event @ CodingRuntimeEvent::CompactionFinished { .. } => {
                let compact_snapshot = match committed_compaction_snapshot(&event) {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        send_chat_runtime_error(&runtime_event_tx, error);
                        continue;
                    }
                };
                if let Some(snapshot) = compact_snapshot {
                    // Cold summaries live inline as synthetic messages in the kernel
                    // snapshot, so replacing the buffer wholesale carries them.
                    let mut buffer = conv.lock().await;
                    *buffer = snapshot.messages;
                }
                emit(event);
            }
            CodingRuntimeEvent::RuntimeStopped(_) => {
                send_chat_runtime_error(
                    &runtime_event_tx,
                    t(Msg::WebCodingRuntimeStoppedBeforeTurnTerminal),
                );
                break None;
            }
            event => {
                emit(event);
            }
        }
    };
    abandon_steers();
    if let Some(terminal) = final_messages {
        let mut c = conv.lock().await;
        install_authoritative_terminal_snapshot(&mut c, terminal.snapshot, &turn_base);
    }
    let _ = handle.shutdown().await;
    let _ = task.await;
    // Dropping runtime_event_tx here closes the consumer loop, which then shapes
    // the final HTTP events and sends Done.
}

use crate::AppState;
use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Json,
    },
};
use futures::stream::StreamExt;
use serde::Serialize;

// ============================================================================
// Wire DTO: LiveWireEvent + to_wire
// ============================================================================

/// How a compaction someone asked for ended, when nothing else on the wire says so:
/// not a summary recorded, a diagnostic or a stop.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum CompactResult {
    /// There was nothing worth compacting.
    Nothing,
    /// Applied without a new summary to record. Nothing `removed` means only older
    /// tool output is shown shorter. Sizes in tokens.
    Done {
        removed: usize,
        before: usize,
        after: usize,
    },
    /// The runtime it ran in was replaced or stopped; the history is as it was.
    Interrupted,
}

#[derive(Serialize)]
#[serde(tag = "type")]
pub(crate) enum LiveWireEvent {
    #[serde(rename = "context_compacting")]
    ContextCompacting {
        active: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        utilization: Option<f32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        diagnostic: Option<String>,
        /// Someone stopped it: not a failure, and the history is as it was.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        stopped: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<CompactResult>,
    },
    #[serde(rename = "context_summary")]
    ContextSummary { count: u64, record: bool },
    #[serde(rename = "snapshot")]
    Snapshot {
        #[serde(skip_serializing_if = "Vec::is_empty")]
        history_seed: Vec<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        history_older: Option<crate::display_history::Cursor>,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary_count: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        todo_state: Option<Vec<atomcode_capabilities::session::manager::TodoSidecarItem>>,
        messages: Vec<crate::MessageInfo>,
        session_id: String,
        /// 会话名（Session.name）。让 App 端首次扫码连接就能在顶部显示
        /// 已有会话名,不必等 SessionRenamed 事件(切项目场景才有 loadSession 拉名)。
        /// 加载失败或空会话时为空字符串,App 端回退到项目名。
        session_name: String,
        project_hash: String,
        provider: String,
        model: Option<String>,
        /// 当前审批模式（build / accept_edits / bypass / plan），
        /// 让新连上的 tab 立刻显示正确的模式 pill。
        mode: String,
        /// 当前工作目录，让 App 端能展示项目名。
        #[serde(rename = "working_dir")]
        working_dir: String,
        /// Goal controller state is not persisted in SessionSnapshot, so the
        /// initial wire snapshot carries it explicitly for late subscribers.
        goal: Option<LiveGoalSnapshot>,
        #[serde(skip_serializing_if = "Option::is_none")]
        loop_progress: Option<atomcode_coding::LoopProgress>,
        /// With a terminal embedded: `"here"` when this is the session it
        /// shows, `"beside"` when the session runs next to it.
        #[serde(skip_serializing_if = "Option::is_none")]
        terminal: Option<&'static str>,
    },
    #[serde(rename = "provider_selection_pending")]
    ProviderSelectionPending {
        current: Option<atomcode_coding::runtime::RunningModelIdentity>,
    },
    #[serde(rename = "provider")]
    Provider {
        provider: String,
        model: Option<String>,
    },
    #[serde(rename = "model")]
    Model { model: Option<String> },
    #[serde(rename = "reasoning_effort")]
    ReasoningEffort {
        provider: String,
        effort: Option<String>,
        applicable: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        transition: Option<LiveEffortTransition>,
    },
    /// 审批模式切换（build / accept_edits / bypass / plan）——
    /// webui 各 tab 的「模式」pill 据此同步。
    #[serde(rename = "mode")]
    Mode { mode: String },
    /// Goal controller progress. This is deliberately structured so mobile
    /// clients can distinguish completion, failure and user cancellation.
    #[serde(rename = "goal_changed")]
    GoalChanged {
        #[serde(flatten)]
        progress: LiveGoalSnapshot,
    },
    #[serde(rename = "loop_changed")]
    LoopChanged {
        #[serde(flatten)]
        progress: atomcode_coding::LoopProgress,
    },
    /// 斜杠命令的文本输出（如 /status 报告）。`text` 首行即 `/cmd` 标头，
    /// 前端整体显示为一条系统消息即可。
    #[serde(rename = "command_output")]
    CommandOutput { text: String },
    #[serde(rename = "user")]
    UserMessage {
        text: String,
        images: Vec<crate::ImageData>,
        #[serde(skip_serializing_if = "Option::is_none")]
        client_input_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turn_id: Option<u64>,
    },
    #[serde(rename = "text")]
    TextDelta { content: String },
    #[serde(rename = "reasoning")]
    ReasoningDelta { content: String },
    #[serde(rename = "tool_start")]
    ToolStart {
        id: String,
        name: String,
        arguments: String,
    },
    #[serde(rename = "tool_progress")]
    ToolProgress { id: String, progress: String },
    #[serde(rename = "tool_result")]
    ToolResult {
        id: String,
        name: String,
        output: String,
        success: bool,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<crate::ImageData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff_stats: Option<atomcode_capabilities::tools::edit::EditLineCounts>,
    },
    #[serde(rename = "tokens")]
    Tokens {
        prompt: usize,
        completion: usize,
        total: usize,
    },
    #[serde(rename = "state")]
    State {
        running: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stats: Option<crate::TurnStatsWire>,
    },
    #[serde(rename = "error")]
    Error { message: String },
    /// Non-fatal advisory (e.g. "conversation compacted"). A distinct severity from
    /// `Error` so a client can render it as a muted notice instead of a red error.
    #[serde(rename = "warning")]
    Warning { message: String },
    /// Routine automatic retry diagnostics; clients keep these out of live status.
    #[serde(rename = "provider_retry")]
    ProviderRetry { message: String },
    /// Auxiliary session persistence failed. Kept distinct from conversational
    /// warnings so browser clients render it outside the message timeline.
    #[serde(rename = "persistence_warning")]
    PersistenceWarning { message: String },
    #[serde(rename = "permission_request")]
    PermissionRequest {
        request_id: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        session_scoped: bool,
        approval_id: String,
        tool_name: String,
        reason: String,
        call_id: String,
        arguments: String,
        /// Whether the client may show the session-wide "allow all Bash" button
        /// for this call. Omitted (false) for everything but a non-sensitive bash.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_all_bash: bool,
        /// This call needs an answer of its own: an "always allow" would not hold,
        /// so the client must not offer one. Omitted when false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        once: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        can_edit_command: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_rule: Option<atomcode_capabilities::tools::approval::ProjectRuleProposal>,
    },
    #[serde(rename = "user_input_request")]
    UserInputRequest {
        request_id: u64,
        /// The tool continued without an answer; keep the card past normal idle.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        goal_question_pending: bool,
        header: String,
        question: String,
        mode: String,
        options: Vec<serde_json::Value>,
        /// Present for a multi-question batch (each item is a `{header,question,mode,options}`
        /// object). Omitted for a single question — the webui then uses the flat fields above.
        #[serde(skip_serializing_if = "Option::is_none")]
        questions: Option<Vec<serde_json::Value>>,
        /// Whether to offer the "type your own answer" row (single question). Default true.
        custom: bool,
    },
    #[serde(rename = "permission_resolved")]
    PermissionResolved { request_id: u64 },
    #[serde(rename = "user_input_resolved")]
    UserInputResolved { request_id: u64 },
    #[serde(rename = "policy_intervention")]
    PolicyIntervention {
        intervention_id: u64,
        code: atomcode_kernel::event::PolicyInterventionCode,
        actions: Vec<atomcode_kernel::event::PolicyRecoveryAction>,
    },
    #[serde(rename = "policy_intervention_resolved")]
    PolicyInterventionResolved {
        intervention_id: u64,
        action: atomcode_kernel::event::PolicyRecoveryAction,
    },
    #[serde(rename = "policy_intervention_cleared")]
    PolicyInterventionCleared { intervention_id: u64 },
    /// One or more live inputs were folded into the active turn. The exact
    /// payload lets browser clients acknowledge their FIFO pending-steer UI
    /// without guessing from text deltas or turn terminals.
    #[serde(rename = "steered")]
    Steered {
        count: usize,
        inputs: Vec<atomcode_kernel::event::SteeredInput>,
        client_input_ids: Vec<Option<String>>,
    },
    /// What waits to run after the current turn (issue #1909), from every front
    /// end. The whole list, oldest first; each is acted on by its
    /// `client_input_id` (`/live/queue/action`).
    /// `removed` names the ones just deleted (from any tab or front end): a
    /// deletion is never answered, so this is how the tab that queued one lets
    /// go of its words. The list is also the end of a batch of
    /// `queue_withdrawn`: the runtime lists the queue after handing back.
    #[serde(rename = "queue_changed")]
    QueueChanged {
        items: Vec<LiveQueuedItem>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        removed: Vec<String>,
    },
    /// A message this browser queued was handed back (the turn before it was
    /// stopped or failed): put it back in the composer.
    #[serde(rename = "queue_withdrawn")]
    QueueWithdrawn {
        client_input_id: String,
        text: String,
        images: Vec<crate::ImageData>,
    },
    #[serde(rename = "session_switched")]
    SessionSwitched {
        session_id: String,
        /// The session left behind keeps its runtime, and with it its queue.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        handed_over: bool,
    },
    /// Part of the conversation was taken back (`/undo`, `/rewind`). What a page
    /// shows is no longer what the session holds; a new connection's snapshot is.
    #[serde(rename = "history_changed")]
    HistoryChanged,
    /// A session has a new name: from its first prompt, a model, or a person in
    /// any view. Carries `session_id` so a
    /// tab only updates its title when IT is viewing that session — the live
    /// broadcast reaches every subscribed tab, so an unscoped update would flip
    /// the title of tabs viewing other sessions.
    #[serde(rename = "session_renamed")]
    SessionRenamed { session_id: String, name: String },
    /// Working directory switched (any view's `/cd`). Every webui tab updates its
    /// path display + session-list filter to follow. Carries the absolute path.
    #[serde(rename = "working_dir")]
    WorkingDir { working_dir: String },
    /// Rate-limit hit: provider has throttled requests. Carries display-ready reset
    /// time and label so the webui can render a countdown notice instead of a generic error.
    #[serde(rename = "rate_limited")]
    RateLimited {
        reset_at_display: String,
        reset_label: String,
        secs_until_reset: Option<u64>,
        /// `true` = WaitAndRetry (kernel will sleep then retry automatically);
        /// `false` = Pause (kernel stopped the turn, user must act).
        #[serde(default)]
        auto_resuming: bool,
        /// Provider's own 429 message (no `HTTP …:` prefix), for the generic pause.
        #[serde(default)]
        server_message: Option<String>,
    },
}

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct LiveQueuedItem {
    pub recovered: bool,
    pub client_input_id: String,
    pub text: String,
    pub images: usize,
}

#[derive(Default)]
struct NativeLiveWireProjector {
    working_dir: Option<std::path::PathBuf>,
    summary_count: Option<u64>,
    tools: HashMap<String, (String, std::time::Instant)>,
    session_id: String,
}

impl NativeLiveWireProjector {
    fn project_observation(
        &mut self,
        observation: crate::live_hub::LiveObservation,
    ) -> Option<LiveWireEvent> {
        let mut wire = self.project(observation.event)?;
        if let LiveWireEvent::SessionSwitched { handed_over, .. } = &mut wire {
            *handed_over = observation.handed_over;
        }
        if let LiveWireEvent::ContextCompacting {
            active: true,
            elapsed_ms,
            ..
        } = &mut wire
        {
            *elapsed_ms = Some(observation.observed_at.elapsed().as_millis() as u64);
        }
        Some(wire)
    }

    fn project(&mut self, event: crate::live_hub::LiveViewEvent) -> Option<LiveWireEvent> {
        use atomcode_capabilities::tools::{
            request_user_input::REQUEST_USER_INPUT_KIND, ApprovalRequest, APPROVAL_KIND,
        };
        use atomcode_coding::CodingRuntimeEvent as Runtime;
        use atomcode_kernel::event::AgentEvent as Kernel;

        // Runtime owns compaction lifecycle and normalizes the raw kernel
        // events before drivers see them. Read its actual production seam.
        match &event {
            crate::live_hub::LiveViewEvent::Runtime(Runtime::CompactionStarted { trigger }) => {
                return Some(LiveWireEvent::ContextCompacting {
                    active: true,
                    elapsed_ms: None,
                    utilization: match trigger {
                        atomcode_kernel::message::CompactTrigger::Auto { utilization }
                            if *utilization > 0.0 =>
                        {
                            Some(*utilization)
                        }
                        _ => None,
                    },
                    diagnostic: None,
                    stopped: false,
                    result: None,
                })
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::CompactionFinished {
                completion: CompactionCompletion::Completed(outcome),
            }) => {
                if let Some(message) = outcome.diagnostic_message() {
                    return Some(LiveWireEvent::ContextCompacting {
                        active: false,
                        elapsed_ms: None,
                        utilization: None,
                        diagnostic: Some(message),
                        stopped: false,
                        result: None,
                    });
                }
                if outcome.committed {
                    if let Some(count) = self
                        .working_dir
                        .as_deref()
                        .and_then(|dir| crate::context_summary_count(dir, &self.session_id))
                    {
                        if self.summary_count != Some(count) {
                            let record = self.summary_count.is_some_and(|before| count > before);
                            self.summary_count = Some(count);
                            return Some(LiveWireEvent::ContextSummary { count, record });
                        }
                    }
                }
                // An automatic one that changed nothing worth a word stays quiet.
                let result = outcome.is_manual().then(|| {
                    if outcome.committed {
                        CompactResult::Done {
                            removed: outcome.removed_messages,
                            before: outcome.estimated_tokens_before,
                            after: outcome.estimated_tokens_after,
                        }
                    } else {
                        CompactResult::Nothing
                    }
                });
                return Some(LiveWireEvent::ContextCompacting {
                    active: false,
                    elapsed_ms: None,
                    utilization: None,
                    diagnostic: None,
                    stopped: false,
                    result,
                });
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::CompactionFinished {
                completion: CompactionCompletion::Interrupted { trigger, .. },
            }) => {
                let manual = matches!(
                    trigger,
                    atomcode_kernel::message::CompactTrigger::Manual { .. }
                );
                return Some(LiveWireEvent::ContextCompacting {
                    active: false,
                    elapsed_ms: None,
                    utilization: None,
                    diagnostic: None,
                    stopped: false,
                    result: manual.then_some(CompactResult::Interrupted),
                });
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::CompactionFinished {
                completion: CompactionCompletion::Failed { error, .. },
            }) if error.is_stopped() => {
                return Some(LiveWireEvent::ContextCompacting {
                    active: false,
                    elapsed_ms: None,
                    utilization: None,
                    diagnostic: None,
                    stopped: true,
                    result: None,
                })
            }
            _ => {}
        }
        Some(match event {
            crate::live_hub::LiveViewEvent::CommandOutput(text) => {
                LiveWireEvent::CommandOutput { text }
            }
            crate::live_hub::LiveViewEvent::InputAccepted {
                input,
                client_input_id,
                turn_id,
            } => LiveWireEvent::UserMessage {
                text: input.text,
                images: input
                    .images
                    .into_iter()
                    .map(|image| crate::ImageData {
                        media_type: image.media_type,
                        data: image.data,
                        missing: false,
                    })
                    .collect(),
                client_input_id,
                turn_id,
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::QueueChanged { items, removed }) => {
                LiveWireEvent::QueueChanged {
                    removed,
                    items: items
                        .into_iter()
                        .map(|item| LiveQueuedItem {
                            recovered: item.recovered,
                            client_input_id: item.receipt,
                            text: item.text,
                            images: item.images,
                        })
                        .collect(),
                }
            }
            crate::live_hub::LiveViewEvent::QueueWithdrawn {
                client_input_id,
                input,
            } => LiveWireEvent::QueueWithdrawn {
                client_input_id,
                text: input.text,
                images: input
                    .images
                    .into_iter()
                    .map(|image| crate::ImageData {
                        media_type: image.media_type,
                        data: image.data,
                        missing: false,
                    })
                    .collect(),
            },
            crate::live_hub::LiveViewEvent::Steered {
                count,
                inputs,
                client_input_ids,
            } => LiveWireEvent::Steered {
                count,
                inputs,
                client_input_ids,
            },
            crate::live_hub::LiveViewEvent::RequestResolved { request_id, kind } => {
                if kind == atomcode_capabilities::tools::request_user_input::REQUEST_USER_INPUT_KIND
                {
                    LiveWireEvent::UserInputResolved { request_id }
                } else if kind == APPROVAL_KIND {
                    LiveWireEvent::PermissionResolved { request_id }
                } else {
                    return None;
                }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::Agent(event)) => match event {
                Kernel::TurnStarted { .. } => LiveWireEvent::State {
                    running: true,
                    stop_reason: None,
                    message: None,
                    stats: None,
                },
                Kernel::TextDelta(content) => LiveWireEvent::TextDelta { content },
                Kernel::Reasoning(content) => LiveWireEvent::ReasoningDelta { content },
                Kernel::ToolStarted { call } => {
                    self.tools.insert(
                        call.id.clone(),
                        (call.name.clone(), std::time::Instant::now()),
                    );
                    LiveWireEvent::ToolStart {
                        id: call.id,
                        name: call.name,
                        arguments: call.arguments,
                    }
                }
                Kernel::ToolProgress { call_id, message } => LiveWireEvent::ToolProgress {
                    id: call_id,
                    progress: message,
                },
                Kernel::ToolResult { result } => {
                    let (name, started) = self
                        .tools
                        .remove(&result.call_id)
                        .unwrap_or_else(|| ("tool".into(), std::time::Instant::now()));
                    LiveWireEvent::ToolResult {
                        id: result.call_id,
                        diff_stats: crate::edit_diff_stats(
                            Some(&name),
                            &result.content,
                            result.is_error,
                        ),
                        name,
                        output: result.content,
                        images: result
                            .images
                            .into_iter()
                            .map(crate::ImageData::from)
                            .collect(),
                        success: !result.is_error,
                        duration_ms: started.elapsed().as_millis() as u64,
                    }
                }
                Kernel::PolicyIntervention { intervention } => LiveWireEvent::PolicyIntervention {
                    intervention_id: intervention.id,
                    code: intervention.code,
                    actions: intervention.actions,
                },
                Kernel::Usage(meta) => LiveWireEvent::Tokens {
                    prompt: meta.tokens.prompt as usize,
                    completion: meta.tokens.completion as usize,
                    total: (meta.tokens.prompt + meta.tokens.completion) as usize,
                },
                Kernel::Error {
                    message, retryable, ..
                } => LiveWireEvent::Error {
                    message: crate::shown_error(message, retryable),
                },
                Kernel::Warning(message) | Kernel::Hint(message) => {
                    LiveWireEvent::Warning { message }
                }
                Kernel::ProviderRetry {
                    attempt,
                    max_attempts,
                    backoff_secs,
                    reason,
                } => LiveWireEvent::ProviderRetry {
                    message: t(Msg::ApiErrorRetrying {
                        reason: &reason,
                        seconds: backoff_secs,
                        attempt,
                        max: max_attempts,
                    })
                    .into_owned(),
                },
                // The reply goes on by itself: nothing to tell.
                Kernel::StreamRecovery { .. } | Kernel::OutputTruncationRecovery { .. } => {
                    return None
                }
                Kernel::RateLimited {
                    reset_at_display,
                    reset_label,
                    secs_until_reset,
                    auto_resuming,
                    server_message,
                } => LiveWireEvent::RateLimited {
                    reset_at_display,
                    reset_label,
                    secs_until_reset,
                    auto_resuming,
                    server_message,
                },
                Kernel::Described { description } if description.session == self.session_id => {
                    LiveWireEvent::Model {
                        model: description.model,
                    }
                }
                Kernel::ToolCallStreaming { .. }
                | Kernel::ToolBatchStarted { .. }
                | Kernel::ToolBatchCompleted { .. }
                | Kernel::Request { .. }
                | Kernel::Snapshot { .. }
                | Kernel::TurnComplete { .. }
                | Kernel::Cancelled
                | Kernel::CompactionStarted { .. }
                | Kernel::Compacted { .. }
                | Kernel::CompactionFailed { .. } => return None,
                Kernel::Steered { .. } => return None,
                _ => return None,
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::Request(request)) => {
                if request.kind == APPROVAL_KIND {
                    let project_rule = request
                        .payload
                        .get("project_rule")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok());
                    let approval_id = request.payload.get("approval_id")?.as_str()?.to_owned();
                    let session_scoped = atomcode_coding::runtime::request_outlives_turn(
                        &request.kind,
                        &request.payload,
                    );
                    let once = request.payload["requires_explicit_approval"] == true;
                    let can_edit_command = request.payload["can_edit_command"] == true;
                    let approval: ApprovalRequest = serde_json::from_value(request.payload).ok()?;
                    LiveWireEvent::PermissionRequest {
                        request_id: request.id,
                        session_scoped,
                        approval_id,
                        tool_name: approval.tool,
                        reason: approval
                            .reason
                            .unwrap_or_else(|| t(Msg::WebRequiresApproval).into()),
                        call_id: approval.call_id,
                        arguments: approval.args,
                        allow_all_bash: approval.allow_all_bash,
                        can_edit_command,
                        once,
                        project_rule,
                    }
                } else if request.kind == REQUEST_USER_INPUT_KIND {
                    LiveWireEvent::UserInputRequest {
                        request_id: request.id,
                        goal_question_pending:
                            atomcode_capabilities::tools::request_user_input::is_continued_question(
                                &request.kind,
                                &request.payload,
                            ),
                        header: request
                            .payload
                            .get("header")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        question: request
                            .payload
                            .get("question")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        mode: request
                            .payload
                            .get("mode")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("single")
                            .to_string(),
                        options: request
                            .payload
                            .get("options")
                            .and_then(serde_json::Value::as_array)
                            .cloned()
                            .unwrap_or_default(),
                        questions: request
                            .payload
                            .get("questions")
                            .and_then(serde_json::Value::as_array)
                            .cloned(),
                        custom: request
                            .payload
                            .get("custom")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(true),
                    }
                } else {
                    return None;
                }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::TurnFinished(completion)) => {
                self.tools.clear();
                match completion {
                    atomcode_coding::TurnCompletion::Completed {
                        turn_id,
                        reason,
                        snapshot,
                        stats,
                    } => LiveWireEvent::State {
                        running: false,
                        stop_reason: Some(crate::stop_reason_wire(reason).to_string()),
                        message: None,
                        stats: Some(crate::TurnStatsWire {
                            turn_id: Some(crate::session_turn_id(&snapshot, turn_id)),
                            ..stats.into()
                        }),
                    },
                    atomcode_coding::TurnCompletion::SnapshotUnavailable {
                        error, stats, ..
                    } => LiveWireEvent::State {
                        running: false,
                        stop_reason: Some("snapshot_unavailable".into()),
                        message: Some(error.message),
                        stats: Some(stats.into()),
                    },
                }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::ModeChanged { mode }) => {
                LiveWireEvent::Mode {
                    mode: mode.wire().into(),
                }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::LoopChanged(progress)) => {
                LiveWireEvent::LoopChanged { progress }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::GoalChanged(progress)) => {
                LiveWireEvent::GoalChanged {
                    progress: goal_snapshot(&progress),
                }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::ProviderChanged {
                provider,
                model,
            }) => LiveWireEvent::Provider {
                provider,
                model: Some(model),
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::ProviderSelectionPending {
                current,
            }) => LiveWireEvent::ProviderSelectionPending { current },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::ReasoningEffortChanged {
                provider,
                effort,
                applicable,
                transition,
            }) => LiveWireEvent::ReasoningEffort {
                provider,
                effort: effort.map(|value| value.as_str().to_string()),
                applicable,
                transition: transition.map(|change| LiveEffortTransition {
                    previous: change.previous.map(|level| level.as_str().into()),
                    next_turn: change.next_turn,
                }),
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::SessionNamed { session_id, name }) => {
                LiveWireEvent::SessionRenamed { session_id, name }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::PolicyInterventionResolved {
                intervention_id,
                action,
            }) => LiveWireEvent::PolicyInterventionResolved {
                intervention_id,
                action,
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::PolicyInterventionCleared {
                intervention_id,
            }) => LiveWireEvent::PolicyInterventionCleared { intervention_id },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::SessionChanged(changed)) => {
                let session_id = changed.session_id?;
                self.session_id = session_id.clone();
                self.working_dir = Some(changed.working_dir);
                self.summary_count = None;
                LiveWireEvent::SessionSwitched {
                    session_id,
                    handed_over: false,
                }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::WorkingDirectoryChanged(
                working_dir,
            )) => {
                self.working_dir = Some(working_dir.clone());
                LiveWireEvent::WorkingDir {
                    working_dir: working_dir.to_string_lossy().to_string(),
                }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::ControllerWarning(message)) => {
                LiveWireEvent::Warning { message }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::PersistenceWarning(message)) => {
                LiveWireEvent::PersistenceWarning { message }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::RuntimeStopped(_)) => {
                self.tools.clear();
                LiveWireEvent::State {
                    running: false,
                    stop_reason: Some("runtime_stopped".into()),
                    message: Some(t(Msg::WebCodingRuntimeStopped).into_owned()),
                    stats: None,
                }
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::CompactionFinished {
                completion: CompactionCompletion::Failed { error, .. },
            }) => LiveWireEvent::Error {
                message: t(Msg::WebCompactFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::ProviderUnavailable {
                reason,
                ..
            }) => LiveWireEvent::Error {
                message: reason.to_string(),
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::ProviderReloadFinished(Err(
                error,
            ))) => LiveWireEvent::Error {
                message: t(Msg::WebProviderReloadFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::ProviderDeactivationFinished(
                Err(error),
            )) => LiveWireEvent::Error {
                message: t(Msg::WebProviderDeactivationFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::SnapshotRestoreFinished {
                result: Err(error),
                ..
            }) => LiveWireEvent::Error {
                message: t(Msg::WebSnapshotRestoreFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            },
            crate::live_hub::LiveViewEvent::Runtime(Runtime::UndoFinished(Ok(_))) => {
                LiveWireEvent::HistoryChanged
            }
            crate::live_hub::LiveViewEvent::Runtime(Runtime::UndoFinished(Err(error))) => {
                LiveWireEvent::Error {
                    message: t(Msg::WebUndoFailed {
                        error: &error.to_string(),
                    })
                    .into_owned(),
                }
            }
            crate::live_hub::LiveViewEvent::Runtime(_) => return None,
        })
    }
}

fn goal_snapshot(progress: &atomcode_coding::GoalProgress) -> LiveGoalSnapshot {
    use atomcode_coding::{GoalPhase, GoalTerminal};
    LiveGoalSnapshot {
        control_id: progress.control_id.to_string(),
        active: progress.active,
        round: progress.round,
        elapsed_secs: progress.elapsed_secs,
        condition: progress.condition.clone(),
        terminal: progress.terminal.map(|terminal| {
            match terminal {
                GoalTerminal::Met => "met",
                GoalTerminal::Stopped => "stopped",
                GoalTerminal::Failed => "failed",
                GoalTerminal::Cancelled => "cancelled",
            }
            .into()
        }),
        phase: match progress.phase {
            GoalPhase::Pursuing => "pursuing",
            GoalPhase::Paused => "paused",
            GoalPhase::PausedAtCap => "paused_at_cap",
            GoalPhase::Satisfied => "satisfied",
            GoalPhase::Ended => "ended",
        }
        .into(),
        last_reason: progress.last_reason.clone(),
        recovery: progress.recovery.clone(),
    }
}

// ============================================================================
// Handlers: GET /live (SSE) + POST /live/message
// ============================================================================

/// 规范化前端传来的 session id（None/空字符串 → None）。
/// 仅做解析、不读盘；严格的历史加载由 native runtime 绑定流程负责。
fn parse_session_id(session_id_str: Option<String>) -> Option<String> {
    session_id_str.and_then(|id| {
        let id = id.trim();
        (!id.is_empty()).then(|| id.to_string())
    })
}

fn provider_reload_required(
    active: &str,
    active_fingerprint: &str,
    requested: &str,
    requested_fingerprint: &str,
) -> bool {
    active != requested || active_fingerprint != requested_fingerprint
}

/// Config persistence and application to an existing live runtime are separate
/// outcomes. This additive response never claims that a busy/invalid binding
/// has adopted the configuration just saved.
#[derive(Debug, serde::Serialize)]
pub(crate) struct LiveProviderSync {
    status: &'static str,
    provider: Option<String>,
    message: Option<String>,
}

fn configured_live_fingerprint(config: &Config, provider: &str) -> Result<String, String> {
    if !config.selection_exists(provider) {
        return Err(t(Msg::WebProviderLongerConfiguredSelectAvailableModel {
            provider: &format!("{:?}", provider),
        })
        .into_owned());
    }
    crate::native_live::provider_fingerprint(config, provider)
}

fn configured_message_provider(
    config: &Config,
    active: &str,
    requested: Option<&str>,
) -> Result<(String, String), String> {
    let provider = requested.unwrap_or(active);
    Ok((
        provider.to_string(),
        configured_live_fingerprint(config, provider)?,
    ))
}

pub(crate) async fn sync_live_provider_config(
    config: &Config,
    telemetry: Arc<Telemetry>,
) -> LiveProviderSync {
    let binding = match crate::native_live::binding() {
        Ok(binding) => binding,
        Err(crate::live_hub::HubError::Unbound) => {
            return LiveProviderSync {
                status: "unbound",
                provider: None,
                message: None,
            }
        }
        Err(error) => {
            return LiveProviderSync {
                status: "failed",
                provider: None,
                message: Some(
                    t(Msg::WebConfigSavedLiveProviderSynchronizationFailed {
                        error: &error.to_string(),
                    })
                    .into_owned(),
                ),
            }
        }
    };
    let mut result = LiveProviderSync {
        status: "unchanged",
        provider: Some(binding.provider.clone()),
        message: None,
    };
    match configured_live_fingerprint(config, &binding.provider) {
        Err(message) => {
            result.status = "invalid";
            result.message = Some(message);
        }
        Ok(fingerprint) if fingerprint == binding.provider_fingerprint => {}
        Ok(fingerprint) => {
            let next = crate::kernel_runtime::coding_config_from_runtime(&live_runtime_config(
                config,
                &binding.provider,
                &binding.working_dir,
                telemetry,
            ));
            match crate::native_live::reload_provider(&binding, next, fingerprint).await {
                Ok(_) => result.status = "reloaded",
                Err(crate::live_hub::HubError::ActiveTurn) => {
                    result.status = "pending";
                    result.message = Some(t(Msg::WebConfigSavedActiveTurnKeepsCurrent).into());
                }
                Err(error) => {
                    result.status = "failed";
                    result.message = Some(
                        t(Msg::WebConfigSavedLiveProviderReloadFailed {
                            error: &error.to_string(),
                        })
                        .into_owned(),
                    );
                }
            }
        }
    }
    if let Some(message) = &result.message {
        // Existing view notices reach every connected chat without forging a
        // ProviderChanged event for a transition that never happened.
        if crate::native_live::binding().is_ok_and(|current| {
            current.id == binding.id && current.generation == binding.generation
        }) {
            let _ = crate::native_live::publish_command_output(message.clone());
        }
    }
    result
}

/// GET /live 查询参数。`session_id` 可选：提供时绑定到该 native session。
#[derive(serde::Deserialize, Default)]
pub(crate) struct LiveStreamQuery {
    #[serde(default)]
    pub recent: bool,
    #[serde(default)]
    pub session_id: Option<String>,
}

fn serialize_scoped_live_event(session_id: String, event: &LiveWireEvent) -> String {
    let mut value = match serde_json::to_value(event) {
        Ok(value) => value,
        Err(error) => {
            crate::ctrace!("LIVE", "live event serialization failed: {error}");
            return serde_json::json!({
                "type": "error",
                "session_id": session_id,
                "message": t(Msg::WebLiveEventSerializationFailed { error: &error.to_string() }).into_owned(),
            })
            .to_string();
        }
    };
    if let Some(object) = value.as_object_mut() {
        object.insert("session_id".into(), serde_json::Value::String(session_id));
        return serde_json::to_string(&value).unwrap_or_else(|error| {
            crate::ctrace!("LIVE", "live event JSON serialization failed: {error}");
            serde_json::json!({
                "type": "error",
                "message": t(Msg::WebLiveEventSerializationFailed { error: &error.to_string() }).into_owned(),
            })
            .to_string()
        });
    }
    serde_json::json!({
        "type": "error",
        "session_id": session_id,
        "message": "live event is not a JSON object",
    })
    .to_string()
}

#[cfg(test)]
mod scoped_live_event_tests {
    use super::{serialize_scoped_live_event, LiveWireEvent};

    #[test]
    fn every_wire_event_gets_session_id() {
        let json = serialize_scoped_live_event(
            "session-a".into(),
            &LiveWireEvent::TextDelta {
                content: "hello".into(),
            },
        );
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["type"], "text");
        assert_eq!(value["session_id"], "session-a");
    }
}

pub(crate) async fn live_stream(
    State(state): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<LiveStreamQuery>,
) -> impl IntoResponse {
    let working_dir = { state.project.read().await.working_dir.clone() };
    let sid = parse_session_id(q.session_id);
    let join = match crate::native_live::ensure_headless_runtime(
        live_working_dir_for(sid.as_deref(), &working_dir),
        state.telemetry.clone(),
        live_current_provider(),
        native_runtime_mode(live_current_approval_mode()),
        sid,
    )
    .await
    {
        Ok(join) => join,
        Err(error) => {
            // `error` is the same string it always was; `occupant` says which
            // runtime holds the binding and in what phase, when one does.
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": error, "occupant": error.occupant() })),
            )
                .into_response();
        }
    };
    let snapshot_wd = join.binding.working_dir.clone();
    let project_hash = atomcode_capabilities::session::SessionManager::project_hash(
        &snapshot_wd,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let stored = {
        let (hash, id) = (project_hash.clone(), join.binding.session_id.clone());
        tokio::task::spawn_blocking(move || {
            crate::legacy_convert::load_catalog_session_in_project(&hash, &id).map(|stored| {
                stored.map(|(session, log)| {
                    let timestamps = crate::session_turn_timestamps(&hash, &id, log.as_deref());
                    (session, log, timestamps)
                })
            })
        })
        .await
        .unwrap_or_else(|error| Err(error.into()))
    };
    let (session_name, catalog_session, log, turn_timestamps) = {
        match stored {
            Ok(Some((session, log, timestamps))) => {
                (session.meta.name.clone(), Some(session), log, timestamps)
            }
            Ok(None) => (String::new(), None, None, crate::TurnTimestamps::new()),
            Err(error) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "error": error.to_string() })),
                )
                    .into_response()
            }
        }
    };
    let initial_goal = join.goal_progress.clone();
    // Keep the session id alongside the wire event until serialization.  The
    // projector can update its session after a SessionChanged event, so the id
    // must be captured at the exact point where each event is projected.
    let (tx, out_rx) = mpsc::unbounded_channel::<(String, LiveWireEvent)>();
    let display_manager = crate::NativeSessionManager::for_project(
        &snapshot_wd,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    // Only issue HTTP paging cursors over the HTTP display projection. A live
    // snapshot may contain request-only system context, or an uncommitted tail.
    // In the latter case retain the complete live view with no paging cursor.
    let canonical = catalog_session.as_ref().and_then(|session| {
        crate::live_session_messages_for_display(
            &join.snapshot,
            session,
            &turn_timestamps,
            &display_manager,
            log.as_deref(),
        )
        .ok()
        .flatten()
    });
    let (mut snapshot_messages, pageable) = if let Some(messages) = canonical {
        (messages, true)
    } else {
        let mut snapshot_messages: Vec<crate::MessageInfo> = join
            .snapshot
            .messages
            .iter()
            .map(crate::MessageInfo::from_kernel)
            .collect();
        let sources = crate::snapshot_spec_sources(
            &join.snapshot,
            std::path::Path::new(&join.binding.working_dir),
            &join.binding.session_id,
        );
        let tool_images = display_manager
            .load_events(&join.binding.session_id)
            .ok()
            .map(|events| crate::tool_images::from_events(&join.snapshot, &events))
            .unwrap_or_default();
        for (index, ((info, source), raw)) in snapshot_messages
            .iter_mut()
            .zip(&sources.users)
            .zip(&join.snapshot.messages)
            .enumerate()
        {
            if let (Some(result), Some(images)) =
                (info.tool_result.as_mut(), tool_images.get(index))
            {
                result.images = images.clone();
            }
            info.attach_user_source(*source);
            crate::attach_native_display_images(
                info,
                &display_manager,
                &join.binding.session_id,
                &raw.text,
            );
        }
        if let Some(meta) = catalog_session.as_ref().map(|session| &session.meta) {
            crate::attach_snapshot_message_timestamps(
                &mut snapshot_messages,
                &join.snapshot,
                meta,
                &turn_timestamps,
            );
        }
        sources.attach_times(&mut snapshot_messages);
        // Re-attach display-only images (VL-preprocessed originals) so a refresh — which
        // rebuilds from the kernel snapshot (image stripped) — shows the thumbnail, not the
        // "missing image" placeholder. Same sidecar the HTTP session-load path reads.
        crate::attach_display_images(
            &mut snapshot_messages,
            &snapshot_wd,
            &join.binding.session_id,
        );
        (snapshot_messages, false)
    };
    let summary_count = match &log {
        Some(events) => Some(atomcode_kernel::session::context_summary_count(events)),
        None => crate::context_summary_count(&snapshot_wd, &join.binding.session_id),
    };
    let history_seed = if q.recent {
        crate::display_history::state_seed(&snapshot_messages)
    } else {
        Vec::new()
    };
    let history_older = if q.recent && pageable {
        crate::display_history::window(
            &format!("{project_hash}/{}", join.binding.session_id),
            &mut snapshot_messages,
            None,
        )
        .unwrap_or(None)
    } else {
        None
    };
    let _ = tx.send((
        join.binding.session_id.clone(),
        LiveWireEvent::Snapshot {
            history_seed,
            history_older,
            summary_count,
            messages: snapshot_messages,
            todo_state: atomcode_coding::session_todo_state(
                &join.snapshot,
                &display_manager,
                &join.binding.session_id,
            ),
            session_id: join.binding.session_id.clone(),
            session_name,
            project_hash,
            provider: join.binding.provider.clone(),
            model: join.model.clone(),
            mode: join.mode.wire().to_string(),
            working_dir: snapshot_wd.to_string_lossy().to_string(),
            goal: initial_goal.as_ref().map(goal_snapshot),
            loop_progress: join.loop_progress.clone(),
            terminal: crate::native_live::embedded_binding().map(|terminal| {
                if terminal.session_id == join.binding.session_id {
                    "here"
                } else {
                    "beside"
                }
            }),
        },
    ));
    if let Some(current) = join.pending_turn_model.clone() {
        let _ = tx.send((
            join.binding.session_id.clone(),
            LiveWireEvent::ProviderSelectionPending {
                current: Some(current),
            },
        ));
    }
    let mut projector = NativeLiveWireProjector {
        working_dir: Some(snapshot_wd.clone()),
        summary_count,
        session_id: join.binding.session_id.clone(),
        ..Default::default()
    };
    // Goal is controller state rather than persisted conversation history. It
    // is therefore restored separately from the message snapshot so an App
    // connecting after the TUI turn has finished still sees the Goal badge.
    if let Some(goal) = join.goal_progress {
        if let Some(w) = projector.project(crate::live_hub::LiveViewEvent::Runtime(
            atomcode_coding::CodingRuntimeEvent::GoalChanged(goal),
        )) {
            let _ = tx.send((projector.session_id.clone(), w));
        }
    }
    // Ahead of the replay: the list of what still waits closes a hand-back.
    let handed_back = !join.withdrawn.is_empty();
    for (client_input_id, input) in join.withdrawn {
        if let Some(wire) = projector.project(crate::live_hub::LiveViewEvent::QueueWithdrawn {
            client_input_id,
            input,
        }) {
            let _ = tx.send((projector.session_id.clone(), wire));
        }
    }
    let queue_listed = join.replay.iter().any(|observation| {
        matches!(
            observation.event,
            crate::live_hub::LiveViewEvent::Runtime(
                atomcode_coding::CodingRuntimeEvent::QueueChanged { .. }
            )
        )
    });
    if handed_back && !queue_listed {
        let _ = tx.send((
            projector.session_id.clone(),
            LiveWireEvent::QueueChanged {
                items: Vec::new(),
                removed: Vec::new(),
            },
        ));
    }
    for observation in join.replay {
        if let Some(mut wire) = projector.project_observation(observation) {
            if let LiveWireEvent::ReasoningEffort { transition, .. } = &mut wire {
                *transition = None;
            }
            let _ = tx.send((projector.session_id.clone(), wire));
        }
    }
    let binding_id = join.binding.id;
    let mut rx = join.receiver;
    tokio::spawn(async move {
        loop {
            // Gone with the page, not with the session's next event: an idle
            // session has none, and would count as watched ever after.
            let observed = tokio::select! {
                _ = tx.closed() => break,
                observed = rx.recv() => observed,
            };
            match observed {
                Ok(observation) if observation.binding_id == binding_id => {
                    if let Some(w) = projector.project_observation(observation) {
                        let scoped = (projector.session_id.clone(), w);
                        if tx.send(scoped).is_err() {
                            break;
                        }
                    }
                }
                Ok(_) => break,
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    let _ = tx.send((
                        projector.session_id.clone(),
                        LiveWireEvent::Error {
                            message: t(Msg::WebLiveStreamLaggedEventsReconnect {
                                skipped: &skipped.to_string(),
                            })
                            .into_owned(),
                        },
                    ));
                    break;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let stream =
        tokio_stream::wrappers::UnboundedReceiverStream::new(out_rx).map(|(session_id, event)| {
            let json = serialize_scoped_live_event(session_id, &event);
            Ok::<_, std::convert::Infallible>(Event::default().data(json))
        });
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(std::time::Duration::from_secs(15))
                .text("ping"),
        )
        .into_response()
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveMessageReq {
    pub message: String,
    /// Opaque browser-generated correlation id. It is projected back on input
    /// echo and steer acknowledgement, but never enters model context.
    #[serde(default)]
    pub client_input_id: Option<String>,
    #[serde(default)]
    pub images: Vec<crate::ImageInput>,
    /// webui 选中的模型（provider 名）。Some 时切换当前绑定 runtime。
    #[serde(default)]
    pub provider: Option<String>,
    /// 调用方的当前 session_id。
    #[serde(default)]
    pub session_id: Option<String>,
    /// Queue it to run after the current turn instead of steering it in
    /// (issue #1909). With no turn running it starts one, like any message.
    #[serde(default)]
    pub queue: bool,
}

/// Apply the shared daemon image-preprocessing policy to one user caption.

#[derive(serde::Deserialize)]
pub(crate) struct LiveQueueActionReq {
    pub client_input_id: String,
    /// `steer` (引导: hand it to the running turn now) or `remove`.
    pub action: String,
    /// The session it is queued in. Without it, the one a request naming none
    /// is about — the terminal's, when one is embedded.
    #[serde(default)]
    pub session_id: Option<String>,
}

/// POST /live/queue/action — 引导 or remove one queued message (issue #1909).
/// `applied: false` when it was not queued any more: it already started, or
/// another tab acted on it first.
pub(crate) async fn live_queue_action(
    State(_state): State<AppState>,
    Json(req): Json<LiveQueueActionReq>,
) -> impl IntoResponse {
    let action = match req.action.as_str() {
        "steer" => atomcode_coding::QueuedAction::Steer,
        "remove" => atomcode_coding::QueuedAction::Remove,
        other => {
            return Json(serde_json::json!({
                "applied": false,
                "error": t(Msg::WebUnknownQueueAction { value: &other.to_string() }).into_owned(),
            }))
        }
    };
    let session = parse_session_id(req.session_id);
    match crate::native_live::queued_action(session.as_deref(), req.client_input_id, action).await {
        Ok(applied) => Json(serde_json::json!({ "applied": applied })),
        Err(error) => Json(serde_json::json!({
            "applied": false,
            "error": error.to_string(),
        })),
    }
}
///
/// Build the runtime input for a pasted image and report the matching UI notice.
/// Native vision and unconfigured VL paths preserve the original image bytes; successful
/// preprocessing and explicit VL failures return text-only input for text models.
pub(crate) async fn preprocess_image_input(
    config: &Config,
    supports_vision: bool,
    working_dir: &std::path::Path,
    telemetry: std::sync::Arc<atomcode_telemetry::Telemetry>,
    session_id: Option<&str>,
    message: &str,
    images: &[ImageContent],
) -> (
    atomcode_coding::UserInput,
    Option<atomcode_coding::VisionNotice>,
) {
    use atomcode_coding::vision::{
        run_vl_caption, should_skip, vl_model_display, PreprocessOutcome,
    };
    // Short-circuit: no images, or the main model already accepts images.
    if should_skip(supports_vision, !images.is_empty()) {
        return (
            atomcode_coding::UserInput {
                text: message.to_string(),
                images: images.to_vec(),
            },
            None,
        );
    }
    // Nothing configured (None or empty) ⇒ pass through unchanged (Skipped).
    let Some(vl_name) = config
        .vision_preprocessor_provider
        .clone()
        .filter(|s| !s.is_empty())
    else {
        return (
            atomcode_coding::UserInput {
                text: message.to_string(),
                images: images.to_vec(),
            },
            None,
        );
    };
    // Configured but absent from `config.providers` ⇒ Failed (mirror the retired
    // core `maybe_preprocess`): fold the failure marker so the caller strips the
    // images — otherwise raw image bytes reach a text-only model (HTTP 400).
    let Some(vl_pc) = config.provider_config_for_selection(&vl_name) else {
        let reason = t(Msg::WebVlProviderNotFoundConfig {
            vl_name: &vl_name.to_string(),
        })
        .into_owned();
        return (
            atomcode_coding::UserInput {
                text: fold_vl_failure(message),
                images: Vec::new(),
            },
            Some(atomcode_coding::VisionNotice::Failed { reason }),
        );
    };
    let vl_model = vl_model_display(&vl_pc.model).to_string();
    // Build the one-off VL provider via the daemon's native chain (the SAME
    // chain `/chat` and `/compact` use), yielding a kernel-native provider —
    // no core provider. `build` may block on auth I/O (gateway token) → run it
    // off the async runtime. `session_id` is bound at build so the VL call
    // rides the same upstream account/replica as the main turn.
    let coding_cfg = crate::kernel_runtime::coding_config_from_runtime(&chat_runtime_config(
        config,
        &vl_name,
        working_dir,
        telemetry,
    ));
    let factory = crate::runtime_host::coding_provider_factory();
    let sid = session_id.filter(|s| !s.is_empty()).map(|s| s.to_string());
    let provider =
        match tokio::task::spawn_blocking(move || factory.build(&coding_cfg, sid.as_deref())).await
        {
            Ok(Ok(p)) => p,
            failure => {
                use atomcode_coding::ProviderBuildError;
                let detail = match failure {
                    Ok(Err(ProviderBuildError::SourceBuildGatewayUnsupported { .. })) => {
                        t(Msg::WebBuildCannotAuthenticateGateway)
                    }
                    Ok(Err(ProviderBuildError::Authentication(_))) => {
                        t(Msg::WebAuthenticationFailed)
                    }
                    _ => t(Msg::WebProviderSetupFailed),
                };
                let reason = format!("VL '{vl_model}': {detail}");
                return (
                    atomcode_coding::UserInput {
                        text: fold_vl_failure(message),
                        images: Vec::new(),
                    },
                    Some(atomcode_coding::VisionNotice::Failed { reason }),
                );
            }
        };
    match run_vl_caption(provider, vl_model, message, images).await {
        PreprocessOutcome::Skipped => (
            atomcode_coding::UserInput {
                text: message.to_string(),
                images: images.to_vec(),
            },
            None,
        ),
        PreprocessOutcome::Replaced { text, vl_model } => {
            let char_count = text.chars().count();
            let caption = t_verbatim(Msg::VisionRecognised {
                model: &vl_model,
                text: &text,
            });
            let merged = if message.trim().is_empty() {
                caption.into_owned()
            } else {
                format!("{message}\n\n{caption}")
            };
            (
                atomcode_coding::UserInput {
                    text: merged,
                    images: Vec::new(),
                },
                Some(atomcode_coding::VisionNotice::Recognised {
                    vl_model,
                    char_count,
                }),
            )
        }
        PreprocessOutcome::Failed { reason } => (
            atomcode_coding::UserInput {
                text: fold_vl_failure(message),
                images: Vec::new(),
            },
            Some(atomcode_coding::VisionNotice::Failed { reason }),
        ),
    }
}

// /chat (SSE error) and /live/message (rejected receipt) report the same
// pre-submit failure. No conversation entry, sidecar or tool run on rejection.
const IMAGE_REJECTED: &str = "Image input rejected: ";

pub(crate) async fn preprocess_image_caption(
    config: &Config,
    supports_vision: bool,
    working_dir: &std::path::Path,
    telemetry: std::sync::Arc<atomcode_telemetry::Telemetry>,
    session_id: Option<&str>,
    message: &str,
    images: &[ImageContent],
) -> anyhow::Result<String> {
    use atomcode_config::vision_preprocessor::{
        vision_preprocessor_status, VisionPreprocessorStatus,
    };
    if images.is_empty() || supports_vision {
        return Ok(message.to_owned());
    }
    match vision_preprocessor_status(config) {
        VisionPreprocessorStatus::Resolved => {}
        VisionPreprocessorStatus::Unconfigured => {
            anyhow::bail!(t(Msg::WebNoVisionModelConfigured {
                image_rejected: &IMAGE_REJECTED.to_string()
            }))
        }
        VisionPreprocessorStatus::Unresolvable => {
            anyhow::bail!(t(Msg::WebVisionModelNotFound {
                image_rejected: &IMAGE_REJECTED.to_string()
            }))
        }
        VisionPreprocessorStatus::Unsupported => {
            anyhow::bail!(t(Msg::WebSelectedVisionModelNotAcceptImages {
                image_rejected: &IMAGE_REJECTED.to_string()
            }))
        }
    }
    let (input, notice) = preprocess_image_input(
        config,
        supports_vision,
        working_dir,
        telemetry,
        session_id,
        message,
        images,
    )
    .await;
    if let Some(atomcode_coding::VisionNotice::Failed { reason }) = notice {
        anyhow::bail!("{IMAGE_REJECTED}{reason}");
    }
    Ok(input.text)
}

/// Fold the marker for a picture nobody could read into a caption (VL build or stream
/// failure). It is the table's, as in the CLI `apply_outcome` failure path, so
/// `text_carries_vl_caption` recognises both.
fn fold_vl_failure(message: &str) -> String {
    let failed = t(Msg::VisionFailed);
    if message.trim().is_empty() {
        failed.into_owned()
    } else {
        format!("{message}\n\n{failed}")
    }
}

/// Whether `text` is a VL-preprocessed caption produced by [`preprocess_image_caption`]
/// (image described, or recognition failed) rather than the user's own words. The two
/// markers are the canonical signal the daemon uses to decide the raw image must NOT
/// reach a text-only model. Centralized so the runtime-strip and the webui-echo split
/// agree on one definition instead of open-coding the marker strings at each site.
fn text_carries_vl_caption(text: &str) -> bool {
    crate::vision_marker_at(text).is_some()
}

/// Stash a VL-preprocessed submission's ORIGINAL images into the session's display-only
/// sidecar so another client (or a page refresh) re-attaches the thumbnail. No-op unless
/// the runtime text carries a VL caption — i.e. the image was stripped from the model
/// conversation, leaving the persisted snapshot image-less — AND at least one image exists.
/// Both the `/live` and `/chat` VL-strip paths call this; the `/chat` path previously
/// skipped it, so reloading clients (other users) saw only the "missing image" placeholder.
fn stash_vl_display_images(
    working_dir: &std::path::Path,
    session_id: &str,
    runtime_text: &str,
    original_images: &[ImageContent],
) {
    if !text_carries_vl_caption(runtime_text) || original_images.is_empty() {
        return;
    }
    // Ensure the project sessions dir exists: `append_display_images` is best-effort and
    // never creates it, and on `/chat` a brand-new session's first turn can reach here
    // before any snapshot save has created the dir — without this the sidecar write would
    // silently fail and the image would still be lost after refresh.
    let _ = std::fs::create_dir_all(
        atomcode_capabilities::session::SessionManager::for_project(
            working_dir,
            &atomcode_coding::config::product_dirs_from_env(),
        )
        .root(),
    );
    let display: Vec<crate::ImageData> = original_images
        .iter()
        .map(|image| crate::ImageData {
            media_type: image.media_type.clone(),
            data: image.data.clone(),
            missing: false,
        })
        .collect();
    crate::append_display_images(working_dir, session_id, display);
}

/// 对 live 输入做视觉预处理：主模型不支持视觉时，用 VL 模型把图片转文字拼进 caption
/// （原图始终保留在 MultiPart 里用于缩略图渲染）。与 `/chat` 路径共享
/// [`preprocess_image_caption`]；无法确认图片可读时，在提交前拒绝本次发送。
/// `provider_name` 为本轮已解析的 selection id；显式能力覆盖优先，Auto
/// 才回退到模型名启发式判断。
async fn preprocess_live_caption(
    message: &str,
    images: &[ImageContent],
    provider_name: Option<&str>,
    session_id: Option<&str>,
    working_dir: &std::path::Path,
    telemetry: std::sync::Arc<atomcode_telemetry::Telemetry>,
) -> anyhow::Result<String> {
    if images.is_empty() {
        return Ok(message.to_string());
    }
    let config = match Config::load(&Config::default_path()) {
        Ok(c) => c,
        Err(_) => anyhow::bail!(t(Msg::WebCannotReadConfiguration {
            image_rejected: &IMAGE_REJECTED.to_string()
        })),
    };
    // The resolved model capability decides whether preprocessing is needed; the
    // one-off VL request rides `session_id` onto the same upstream account.
    let name = resolve_provider_name(&config, provider_name);
    let supports_vision = match config.provider_config_for_selection(&name) {
        Some(pc) => pc.accepts_images(),
        None => anyhow::bail!(t(Msg::WebModelNotFound {
            image_rejected: &IMAGE_REJECTED.to_string()
        })),
    };
    preprocess_image_caption(
        &config,
        supports_vision,
        working_dir,
        telemetry,
        session_id,
        message,
        images,
    )
    .await
}

pub(crate) async fn live_message(
    State(state): State<AppState>,
    Extension(_client_mode): Extension<atomcode_telemetry::SessionMode>,
    Json(req): Json<LiveMessageReq>,
) -> impl IntoResponse {
    let working_dir = { state.project.read().await.working_dir.clone() };
    let sid = parse_session_id(req.session_id);
    let requested_provider = req.provider.clone();
    let bootstrap_provider = requested_provider
        .clone()
        .unwrap_or_else(live_current_provider);
    let join = match crate::native_live::ensure_headless_runtime(
        live_working_dir_for(sid.as_deref(), &working_dir),
        state.telemetry.clone(),
        bootstrap_provider,
        native_runtime_mode(live_current_approval_mode()),
        sid,
    )
    .await
    {
        Ok(join) => join,
        Err(error) => {
            return Json(serde_json::json!({ "accepted": false, "error": error }));
        }
    };
    let mut submission_binding = join.binding.clone();
    let active_provider = join.binding.provider.clone();
    let mut provider_name = active_provider.clone();
    let mut provider_change_applied = true;
    {
        // An omitted provider still has to validate the live selection against
        // current config; reuse must not keep deleted credentials alive.
        let config = match Config::load(&Config::default_path()) {
            Ok(config) => config,
            Err(error) => {
                return Json(serde_json::json!({
                    "accepted": false,
                    "error": t(Msg::WebLoadProviderConfigFailed { error: &error.to_string() }).into_owned(),
                }));
            }
        };
        let (requested_provider, requested_fingerprint) = match configured_message_provider(
            &config,
            &active_provider,
            requested_provider.as_deref(),
        ) {
            Ok(fingerprint) => fingerprint,
            Err(error) => {
                return Json(serde_json::json!({ "accepted": false, "error": error }));
            }
        };
        if provider_reload_required(
            &active_provider,
            &join.binding.provider_fingerprint,
            &requested_provider,
            &requested_fingerprint,
        ) && !crate::native_live::runs_on(
            &join.binding,
            &requested_provider,
            &requested_fingerprint,
        )
        .await
        {
            let runtime_config = live_runtime_config(
                &config,
                &requested_provider,
                &join.binding.working_dir,
                state.telemetry.clone(),
            );
            let next = crate::kernel_runtime::coding_config_from_runtime(&runtime_config);
            match crate::native_live::reload_provider(&join.binding, next, requested_fingerprint)
                .await
            {
                Ok(generation) => {
                    // Only our own successful reload may advance the captured
                    // target. Never reacquire whichever session is current.
                    submission_binding.generation = generation.0;
                    provider_name = requested_provider;
                }
                // A turn is active, so this /live/message is a STEER that folds into
                // the current turn — which cannot switch providers. Accept the steer
                // with the active provider and tell the client the optimistic provider
                // selection was not applied. We deliberately do not claim this is
                // queued: a later idle request must explicitly switch again.
                Err(crate::live_hub::HubError::ActiveTurn) => {
                    provider_change_applied = false;
                }
                Err(error) => {
                    return Json(serde_json::json!({
                        "accepted": false,
                        "active_turn": false,
                        "error": t(Msg::WebProviderReloadRejected { error: &error.to_string() }).into_owned(),
                    }));
                }
            }
        } else {
            provider_name = requested_provider;
        }
    }
    let original_images: Vec<ImageContent> = req
        .images
        .into_iter()
        .map(|image| {
            // Downscale/re-encode oversized attachments before they enter the
            // conversation (a big image is re-sent every turn — see image_normalize).
            let (media_type, data) = atomcode_capabilities::image_normalize::normalize_image_base64(
                &image.media_type,
                &image.data,
            );
            ImageContent { media_type, data }
        })
        .collect();
    // Steering still belongs to the captured turn model even after an explicit
    // selection changed the model for the following turn.
    let current_turn_model = if original_images.is_empty() {
        None
    } else {
        match crate::native_live::current_turn_model(&submission_binding).await {
            Ok(current) => current,
            Err(error) => {
                return Json(
                    serde_json::json!({"accepted":false,"error":t(Msg::WebDetermineImageInputModel { error: &error.to_string() }).into_owned()}),
                )
            }
        }
    };
    let input_provider = current_turn_model
        .as_ref()
        .map(|model| model.provider.as_str())
        .unwrap_or(&provider_name);
    let runtime_text = match preprocess_live_caption(
        &req.message,
        &original_images,
        Some(input_provider),
        Some(&join.binding.session_id),
        &join.binding.working_dir,
        state.telemetry.clone(),
    )
    .await
    {
        Ok(text) => text,
        Err(error) => {
            return Json(serde_json::json!({
                "accepted": false, "error": error.to_string(), "provider_change_applied": provider_change_applied,
            }))
        }
    };
    // VL preprocessing produced a caption ⇒ the runtime strips the image from the
    // conversation (it must never re-enter model context — see estimate_tokens). Stash the
    // originals in the display-only sidecar so a page refresh re-attaches the thumbnail.
    stash_vl_display_images(
        &join.binding.working_dir,
        &join.binding.session_id,
        &runtime_text,
        &original_images,
    );
    let (runtime_input, echo_input) = split_live_inputs(req.message, original_images, runtime_text);
    let submitted = if req.queue {
        // A queued message is answered later under its receipt, so it needs one.
        let client_input_id = req
            .client_input_id
            .unwrap_or_else(|| format!("web-queue-{}", uuid::Uuid::new_v4()));
        crate::native_live::enqueue_confirmed_with_echo(
            &submission_binding,
            runtime_input,
            echo_input,
            client_input_id,
        )
        .await
    } else {
        crate::native_live::submit_confirmed_with_echo(
            &submission_binding,
            runtime_input,
            echo_input,
            req.client_input_id,
        )
        .await
    };
    match submitted {
        Ok(atomcode_coding::SubmitReceipt::Started {
            generation,
            turn_id,
        }) => Json(serde_json::json!({
            "accepted": true,
            "disposition": "started",
            "binding_id": submission_binding.receipt_id(),
            "generation": generation,
            "turn_id": turn_id,
            "provider": provider_name,
            "provider_change_applied": provider_change_applied,
        })),
        Ok(atomcode_coding::SubmitReceipt::Steered {
            generation,
            turn_id,
        }) => Json(serde_json::json!({
            "accepted": true,
            "disposition": "steered",
            "binding_id": submission_binding.receipt_id(),
            "generation": generation,
            "turn_id": turn_id,
            "provider": provider_name,
            "provider_change_applied": provider_change_applied,
        })),
        Ok(atomcode_coding::SubmitReceipt::Queued {
            generation,
            turn_id,
        }) => Json(serde_json::json!({
            "accepted": true,
            "disposition": "queued",
            "binding_id": submission_binding.receipt_id(),
            "generation": generation,
            "turn_id": turn_id,
            "provider": provider_name,
            "provider_change_applied": provider_change_applied,
        })),
        Ok(atomcode_coding::SubmitReceipt::NotSent {
            generation,
            turn_id,
        }) => Json(serde_json::json!({
            "accepted": false,
            "disposition": "not_sent",
            "generation": generation,
            "turn_id": turn_id,
            "provider": provider_name,
            "provider_change_applied": provider_change_applied,
        })),
        // The runtime's own words, for the person: a command that needs an
        // argument, a session reference that cannot be read.
        Err(crate::live_hub::HubError::RuntimeRejected(message)) => {
            Json(serde_json::json!({ "accepted": false, "error": message }))
        }
        Err(error) => Json(serde_json::json!({
            "accepted": false,
            "error": t(Msg::WebLiveSubmitRejected { error: &error.to_string() }).into_owned(),
        })),
    }
}

/// Split a submitted live message into the input fed to the model (`runtime`) vs the
/// input echoed to the live view (`echo`). BOTH keep the user's original image: the
/// runtime conversation must carry it so the image PERSISTS and reappears after a page
/// refresh (previously the sync path stripped it here, so the saved session had no
/// image). The raw bytes never reach a text-only model anyway — the provider adapter
/// degrades images at the wire when the model lacks vision (openai_compat
/// `supports_vision`). The two inputs differ only in TEXT: the runtime gets the VL
/// caption (the image description the text model needs) while the echo keeps the
/// user's ORIGINAL words, so the machine caption never overwrites what the user typed.
///
/// Every shipped adapter receives the same resolved `supports_vision` capability and
/// degrades images before constructing a text-only wire request.
fn split_live_inputs(
    message: String,
    original_images: Vec<atomcode_kernel::message::ImageContent>,
    runtime_text: String,
) -> (atomcode_coding::UserInput, atomcode_coding::UserInput) {
    (
        atomcode_coding::UserInput {
            text: runtime_text,
            images: original_images.clone(),
        },
        atomcode_coding::UserInput {
            text: message,
            images: original_images,
        },
    )
}

/// POST /live/stop — cancel the turn shared by the TUI and synchronized webui tabs.
///
/// The body may name the session to stop. A body that cannot be read is
/// **refused**, not treated as "no session named": the request meant to stop
/// one session, and silently stopping the daemon's current one — another
/// window's — is the opposite of what was asked.
///
/// The body is read as bytes and parsed here rather than through
/// `Option<Json<…>>`: that extractor turns a malformed body into `None`, which
/// is exactly the "no session named" case above. An **empty** body still means
/// "no session named" — that is what a client that names nothing sends.
pub(crate) async fn live_stop(body: axum::body::Bytes) -> impl IntoResponse {
    let session = match read_named_session(&body, "session_id") {
        Ok(session) => session,
        Err(reason) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "accepted": false, "error": reason })),
            )
                .into_response();
        }
    };
    let accepted = crate::native_live::cancel_confirmed_for(session)
        .await
        .is_ok();
    Json(serde_json::json!({ "accepted": accepted })).into_response()
}

/// The session a request names, read out of its body.
///
/// `Ok(None)` for an empty body (no session named) or a body that does not
/// mention the field at all.
///
/// `Err` for a body that cannot be read, **and for a field that is there but of
/// the wrong type**: `"session_id": 42` is a mistake, and answering it as "no
/// session named" would act on the daemon's current session — another window's.
fn read_named_session(body: &axum::body::Bytes, field: &str) -> Result<Option<String>, String> {
    if body.is_empty() {
        return Ok(None);
    }
    let text = std::str::from_utf8(body).map_err(|error| {
        t(Msg::WebRequestBodyNotRead {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value = match serde_json::from_str(trimmed) {
        Ok(value) => value,
        Err(error) => {
            // A body that does not even start like JSON is an **older client**
            // sending something else — it named no session, and the historical
            // meaning of that is "the daemon's current one". A body that *does*
            // start like JSON but does not parse is a malformed request, and
            // saying so beats acting on a session nobody named.
            if !trimmed.starts_with('{') {
                return Ok(None);
            }
            return Err(t(Msg::WebRequestBodyNotRead {
                error: &error.to_string(),
            })
            .into_owned());
        }
    };
    // A body that is not an **object** cannot name a session — and an older
    // client sends one (it has no named-session convention to follow). It
    // named no session, and the historical meaning of that is the daemon's
    // current one — the same as a body that *is* an object without the field.
    //
    // A field that **is** there but of the wrong type is a different thing:
    // that client meant to name a session and got it wrong, and saying so
    // beats acting on a session nobody named.
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    let Some(named) = object.get(field) else {
        return Ok(None);
    };
    if named.is_null() {
        return Ok(None);
    }
    let session = named.as_str().ok_or_else(|| {
        t(Msg::WebSessionIdNot {
            field: &field.to_string(),
            named: &kind_of(named).to_string(),
        })
        .into_owned()
    })?;
    // An empty or blank id names no session — that is what a client that names
    // nothing sends.
    Ok(parse_session_id(Some(session.to_string())))
}

/// What a JSON value is, for a message that says what was wrong with it.
fn kind_of(value: &serde_json::Value) -> std::borrow::Cow<'static, str> {
    match value {
        serde_json::Value::Null => "null".into(),
        serde_json::Value::Bool(_) => t(Msg::WebKindBoolean),
        serde_json::Value::Number(_) => t(Msg::WebKindNumber),
        serde_json::Value::String(_) => t(Msg::WebKindString),
        serde_json::Value::Array(_) => t(Msg::WebArray),
        serde_json::Value::Object(_) => t(Msg::WebObject),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveTurnStop {
    session_id: String,
    binding_id: String,
    generation: u64,
    turn_id: u64,
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveSessionScope {
    session_id: String,
}

pub(crate) async fn live_stoppable_turn(
    axum::extract::Query(query): axum::extract::Query<LiveSessionScope>,
) -> impl IntoResponse {
    use crate::live_hub::HubError;
    use axum::http::StatusCode;
    let (status, body) = match crate::native_live::stoppable_turn(&query.session_id).await {
        Ok(Some((binding, turn_id))) => (
            StatusCode::OK,
            serde_json::json!({
                "binding_id": binding.receipt_id(), "generation": binding.generation, "turn_id": turn_id
            }),
        ),
        Ok(None) => (StatusCode::OK, serde_json::Value::Null),
        Err(
            HubError::StaleBinding | HubError::Unbound | HubError::RuntimeGenerationChanged { .. },
        ) => (
            StatusCode::CONFLICT,
            serde_json::json!({"error":t(Msg::WebLiveSessionBindingChanged)}),
        ),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({"error":t(Msg::WebLiveRuntimeUnavailable2)}),
        ),
    };
    (
        status,
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
}

pub(crate) async fn live_stop_turn(Json(target): Json<LiveTurnStop>) -> impl IntoResponse {
    let accepted = crate::native_live::cancel_turn(
        &target.session_id,
        &target.binding_id,
        target.generation,
        target.turn_id,
    )
    .await
    .is_ok();
    Json(serde_json::json!({ "accepted": accepted }))
}

/// POST /live/release — force-tear-down a wedged/orphaned headless runtime so a
/// subsequent `GET /live?session_id=` can bind again. Unlike `/live/stop`
/// (`cancel_confirmed`, which is gated on `turn_active` and refuses a runtime the
/// hub no longer counts as mid-turn), this is unconditional. See
/// `native_live::force_release`. (Feedback B12.)
///
/// The body may name the session to release. Without it, the daemon releases
/// whichever session it last served — which may be another window's, so a
/// window that knows its own session should say so.
pub(crate) async fn live_release(body: axum::body::Bytes) -> impl IntoResponse {
    // Read by hand, like `/live/stop`: a malformed body is a mistake, and
    // answering it as "no session named" would release whichever session the
    // daemon last served — another window's.
    let session = match read_named_session(&body, "session_id") {
        Ok(session) => session,
        Err(reason) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "released": false, "error": reason })),
            )
                .into_response();
        }
    };
    match crate::native_live::force_release(session).await {
        Ok(released) => Json(serde_json::json!({ "released": released })).into_response(),
        Err(reason) => {
            Json(serde_json::json!({ "released": false, "error": reason })).into_response()
        }
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveSwitchSessionReq {
    pub session_id: String,
    /// Whether the embedded terminal goes along. Absent: it stays, unless it
    /// holds the session itself.
    #[serde(default)]
    pub follow: Option<TerminalFollow>,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TerminalFollow {
    /// The page shows the terminal's session and navigates: the terminal goes
    /// along unless that would disturb the session's own runtime or viewers.
    WhenFree,
    /// The person asked for this session in the terminal.
    Now,
}

/// POST /live/switch_session — webui 切到「已存在」的会话。
///
/// 页面开着同步（`follow`）时 TUI 一起切过去，原来在跑的任务转到 TUI 后台。
/// 否则内嵌 TUI 只共享它自己持有的会话（前台或后台槽位）：切到这些会话时 TUI
/// 跟随；切到其他会话则在旁边另起运行时，TUI 不动。
///
/// `moved_from` 是被导航的运行时原来所在的会话：只有订阅着它的事件流会收到
/// `session_switched`。为空表示没有运行时被导航，页面须自行改订目标会话的流。
///
/// 目标会话在当前 live binding 的 project bucket 内精确定位，并在
/// legacy 收敛后将同一 lease 交给 CodingRuntime。无绑定 runtime 时明确
/// 返回拒绝，不隐式创建另一条执行路径。
pub(crate) async fn live_switch_session_endpoint(
    State(state): State<AppState>,
    Json(req): Json<LiveSwitchSessionReq>,
) -> impl IntoResponse {
    let before = crate::native_live::binding()
        .ok()
        .map(|binding| binding.session_id);
    let moved = match req.follow {
        Some(follow) => {
            crate::native_live::move_terminal_to(
                req.session_id.clone(),
                follow == TerminalFollow::Now,
            )
            .await
        }
        None => Ok(None),
    };
    // Without a page that follows it, a terminal shares only its own session:
    // another one is opened beside it rather than navigating the terminal away
    // from what it is doing. The daemon's project view stays the terminal's, too.
    let beside = match &moved {
        Ok(None) => open_beside_terminal(&state, &req.session_id).await,
        _ => None,
    };
    if let Some(opened) = beside {
        return Json(match opened {
            Ok((session_id, forked_from)) => serde_json::json!({
                "ok": true,
                "session_id": session_id,
                "forked_from": forked_from,
                "moved_from": null,
            }),
            Err(error) => serde_json::json!({
                "ok": false,
                "active_turn": false,
                "error": t(Msg::WebSessionSwitchRejected { error: &error.to_string() }).into_owned(),
            }),
        });
    }
    let resumed = match moved {
        Ok(Some(resumed)) => Ok(resumed),
        Ok(None) => crate::native_live::resume_or_fork_session(req.session_id).await,
        Err(error) => Err(error),
    };
    match resumed {
        Ok(resumed) => {
            let moved_from = before.filter(|id| resumed.changed.session_id.as_ref() != Some(id));
            crate::update_project_state(
                &mut *state.project.write().await,
                &resumed.changed.working_dir,
            );
            // `session_id` is where the runtime is now — a copy's own id when
            // the one asked for was held by another atomcode (`forked_from`).
            Json(serde_json::json!({
                "ok": true,
                "session_id": resumed.changed.session_id,
                "forked_from": resumed.forked_from,
                "moved_from": moved_from,
            }))
        }
        Err(error) => {
            let active_turn = matches!(error, crate::live_hub::HubError::ActiveTurn);
            Json(serde_json::json!({
                "ok": false,
                "active_turn": active_turn,
                "code": error.code(),
                "error": t(Msg::WebSessionSwitchRejected { error: &error.to_string() }).into_owned(),
            }))
        }
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveProviderReq {
    pub provider: String,
    #[serde(default)]
    pub session_id: Option<String>,
    /// Whether this accepted switch also becomes `default_model`. The WebUI
    /// asks for it; other clients keep their provider switch runtime-only.
    #[serde(default)]
    pub persist: bool,
}

/// POST /live/provider — 同步模型选择；运行中选择从下一回合生效。
///
/// 与"发送消息才带 provider"不同，下拉框一变就调本端点，让对端立即跟随而无需先发消息。
/// 该端点使用 runtime 的安全 provider patch；当前回合继续持有原 provider。
/// 网页端选择模型时会在同一把 `lock_model_selection_update` 锁内写入 `default_model`，
/// 保证与运行时切换、其他端的选择保持同一顺序。
pub(crate) async fn live_provider(
    State(state): State<AppState>,
    Json(req): Json<LiveProviderReq>,
) -> impl IntoResponse {
    let _update = atomcode_coding::runtime::lock_model_selection_update().await;
    let working_dir = { state.project.read().await.working_dir.clone() };
    let config = match Config::load(&Config::default_path()) {
        Ok(config) => config,
        Err(error) => {
            return Json(serde_json::json!({
                "ok": false,
                "error": t(Msg::WebLoadProviderConfigFailed { error: &error.to_string() }).into_owned(),
            }));
        }
    };
    if !config.selection_exists(&req.provider) {
        return Json(serde_json::json!({
            "ok": false,
            "error": t(Msg::WebProviderNotFound5 { provider: &format!("{:?}", req.provider) }).into_owned(),
        }));
    }
    let requested_session_id = parse_session_id(req.session_id);
    let join = match crate::native_live::join_for_provider(requested_session_id.as_deref()) {
        Ok(join) => join,
        Err(crate::live_hub::HubError::Unbound) => {
            match crate::native_live::ensure_headless_runtime(
                live_working_dir_for(requested_session_id.as_deref(), &working_dir),
                state.telemetry.clone(),
                req.provider.clone(),
                native_runtime_mode(live_current_approval_mode()),
                requested_session_id,
            )
            .await
            {
                Ok(join) => join,
                Err(error) => {
                    return Json(serde_json::json!({
                        "ok": false,
                        "error": error,
                    }));
                }
            }
        }
        Err(error) => {
            return Json(serde_json::json!({
                "ok": false,
                "error": t(Msg::WebProviderSessionRejected { error: &error.to_string() }).into_owned(),
            }));
        }
    };
    let requested_fingerprint =
        match crate::native_live::provider_fingerprint(&config, &req.provider) {
            Ok(fingerprint) => fingerprint,
            Err(error) => {
                return Json(serde_json::json!({ "ok": false, "error": error }));
            }
        };
    if !provider_reload_required(
        &join.binding.provider,
        &join.binding.provider_fingerprint,
        &req.provider,
        &requested_fingerprint,
    ) {
        return Json(provider_ok_response(&req.provider, req.persist));
    }
    let runtime_config = live_runtime_config(
        &config,
        &req.provider,
        &join.binding.working_dir,
        state.telemetry.clone(),
    );
    match crate::native_live::select_provider(
        &join.binding,
        crate::kernel_runtime::coding_config_from_runtime(&runtime_config),
        requested_fingerprint,
    )
    .await
    {
        Ok(_) => Json(provider_ok_response(&req.provider, req.persist)),
        // Busy remains possible during compaction or a competing transition.
        Err(crate::live_hub::HubError::ActiveTurn) => Json(serde_json::json!({
            "ok": false,
            "active_turn": true,
            "error": t(Msg::WebTurnRunningStopBeforeSwitchingModel),
        })),
        Err(error) => Json(serde_json::json!({
            "ok": false,
            "error": t(Msg::WebProviderReloadRejected { error: &error.to_string() }).into_owned(),
        })),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveModeReq {
    /// "build" | "accept_edits" | "bypass" | "plan"
    pub mode: ApprovalMode,
    /// The session whose mode this is. Named, it is that session's alone; left
    /// out, it is the live view's — the terminal's when one shares its own.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub independent: bool,
    /// Browser-generated id of this page's in-flight /chat request.
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub current_model: Option<atomcode_config::mode_models::ModeSelection>,
    #[serde(default)]
    pub return_model: Option<atomcode_config::mode_models::ModeSelection>,
    #[serde(default)]
    pub previous_mode: Option<ApprovalMode>,
    #[serde(default)]
    pub running: bool,
    /// Sessions of this client with a `/chat` turn in flight, to switch as well.
    /// Named rather than implied: another window's turn is not this one's.
    #[serde(default)]
    pub running_sessions: Vec<String>,
    /// Whether the selection should also become the startup default. Only the
    /// WebUI asks for this; other clients keep their mode switch session-local.
    #[serde(default)]
    pub persist: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum ModeApplication {
    NextChat,
    RunningChat,
    Live,
    Unchanged,
}

#[derive(serde::Serialize)]
pub(crate) struct ApprovalModeResp {
    #[serde(skip_serializing_if = "Option::is_none")]
    applied_to: Option<ModeApplication>,
    pub ok: bool,
    pub mode: ApprovalMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<atomcode_config::mode_models::ModeSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Those of `running_sessions` whose turn could not be switched and goes on
    /// in the mode it had (Plan can be bound to another model, and the model of
    /// a running turn cannot change).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub running_unchanged: Vec<String>,
}

impl ApprovalModeResp {
    fn current(mode: ApprovalMode) -> Self {
        Self {
            ok: true,
            mode,
            applied_to: None,
            error: None,
            selection: None,
            warning: None,
            running_unchanged: Vec::new(),
        }
    }

    fn rejected(mode: ApprovalMode, error: String) -> Self {
        Self {
            ok: false,
            error: Some(error),
            applied_to: Some(ModeApplication::Unchanged),
            ..Self::current(mode)
        }
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct ApprovalModeQuery {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    independent: bool,
}

pub(crate) async fn approval_mode_get(
    axum::extract::Query(query): axum::extract::Query<ApprovalModeQuery>,
) -> impl IntoResponse {
    if query.independent {
        // Each /chat supplies its own mode. Never seed an independent page
        // from another session's live (possibly temporary Auto) mode.
        return Json(match crate::api_config::load_config() {
            Ok(config) => ApprovalModeResp::current(
                config
                    .permissions
                    .default_mode
                    .map(Into::into)
                    .unwrap_or_default(),
            ),
            Err(error) => ApprovalModeResp::rejected(ApprovalMode::Build, error),
        });
    }
    let mode = match mode_scope(query.session_id) {
        Some(session) => crate::native_live::current_mode_of(&session),
        None => crate::native_live::current_mode(),
    };
    Json(ApprovalModeResp::current(
        mode.unwrap_or_else(live_current_approval_mode),
    ))
}

/// The session a mode request is scoped to, or `None` for the live view's.
///
/// A named session is that session — except the terminal's own, which is the
/// live view a request that names none already reaches, so the TUI and the
/// shared tab keep one mode between them, as before.
fn mode_scope(session_id: Option<String>) -> Option<String> {
    let session = parse_session_id(session_id)?;
    match crate::native_live::embedded_binding() {
        Some(terminal) if terminal.session_id == session => None,
        _ => Some(session),
    }
}

// An unbound session can become bound while startup waits for the runtime
// lock. Joining a stream's runtime does not change its mode.
async fn set_mode_or_start<F>(
    set: impl Fn() -> F,
    start: impl std::future::Future<Output = Result<(), String>>,
) -> Result<(), String>
where
    F: std::future::Future<Output = Result<(), crate::live_hub::HubError>>,
{
    match set().await {
        Err(crate::live_hub::HubError::Unbound) => {
            start.await?;
            set().await.map_err(|error| error.to_string())
        }
        result => result.map_err(|error| error.to_string()),
    }
}

/// Set the mode of one session and of no other.
///
/// The session's runtime is started for it when it has none yet: a WebUI tab
/// opens a conversation before it sends anything, and a mode chosen then must
/// be the one its first turn runs under — not land on the terminal's runtime
/// for want of a runtime of its own.
async fn apply_session_mode(
    state: &AppState,
    session: String,
    mode: ApprovalMode,
) -> Result<ApprovalMode, String> {
    set_mode_or_start(
        || crate::native_live::set_mode_in(&session, native_runtime_mode(mode)),
        async {
            let working_dir = state.project.read().await.working_dir.clone();
            crate::native_live::ensure_headless_runtime(
                live_working_dir_for(Some(&session), &working_dir),
                state.telemetry.clone(),
                live_current_provider(),
                native_runtime_mode(mode),
                Some(session.clone()),
            )
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
        },
    )
    .await?;
    // With no terminal sharing, the daemon's mode is the default the next
    // conversation starts under, and the last one chosen is what the person
    // expects there. With one sharing it is the terminal's, and stays so.
    if crate::native_live::embedded_binding().is_none() {
        *LIVE_APPROVAL_MODE.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    }
    // The runtime acknowledged `SetMode`; its observation reaches the session's
    // view a moment later, so the view is not the answer yet.
    Ok(mode)
}
async fn apply_live_mode(mode: ApprovalMode) -> Result<(), String> {
    match crate::native_live::binding() {
        Ok(_) => crate::native_live::set_mode(native_runtime_mode(mode))
            .await
            .map_err(|error| error.to_string())?,
        Err(crate::live_hub::HubError::Unbound) => {}
        Err(error) => return Err(error.to_string()),
    }
    live_set_mode(mode);
    Ok(())
}
fn independent_model_selection(
    req: &LiveModeReq,
) -> Result<Option<atomcode_config::mode_models::ModeSelection>, String> {
    use atomcode_config::mode_models::{resolve_driver_selection, ModeSelection};
    if req.previous_mode == Some(req.mode) {
        return Ok(None);
    }
    let config = crate::api_config::load_config()?;
    let current = req.current_model.clone().or_else(|| {
        config
            .effective_model_selection()
            .map(|model| ModeSelection {
                model,
                reasoning_effort: None,
            })
    });
    let Some(current) = current else {
        return Ok(None);
    };
    let mode = match req.mode {
        ApprovalMode::Plan => "plan",
        ApprovalMode::Build => "build",
        _ => "other",
    };
    let selection = resolve_driver_selection(
        &config,
        mode,
        req.previous_mode == Some(ApprovalMode::Plan),
        &current,
        req.return_model.as_ref(),
    )
    .map_err(|error| error.to_string())?;
    if selection.is_some() && req.running {
        return Err(t(Msg::WebStopCurrentTaskBeforeChangingMode).into());
    }
    Ok(selection)
}

/// Independent pages never address a live hub, even if they name a session
/// also open in a terminal. An idle choice travels on the next /chat body.
async fn apply_independent_mode(state: &AppState, req: &LiveModeReq) -> ApprovalModeResp {
    let previous = req.previous_mode.unwrap_or_default();
    let selection = match independent_model_selection(req) {
        Ok(selection) => selection,
        Err(error) => return ApprovalModeResp::rejected(previous, error),
    };
    let mut response = ApprovalModeResp::current(req.mode);
    response.selection = selection;
    if req.running {
        // Never honor the IDE's list of other turns from this branch.
        let session = parse_session_id(req.session_id.clone());
        let request = parse_session_id(req.request_id.clone());
        let changed = match (session.as_deref(), request.as_deref()) {
            (Some(session), Some(request)) => state
                .active_chats
                .change_running_mode(session, Some(request), req.mode)
                .await
                .is_ok(),
            _ => false,
        };
        if !changed {
            let mut rejected =
                ApprovalModeResp::rejected(previous, t(Msg::WebRunningChatNotSwitched).into());
            rejected.running_unchanged = req.running_sessions.clone();
            if let Some(session) = session {
                rejected.running_unchanged.push(session);
            }
            return rejected;
        }
        response.applied_to = Some(ModeApplication::RunningChat);
    } else {
        response.applied_to = Some(ModeApplication::NextChat);
    }
    response
}

async fn apply_mode_request(state: &AppState, req: LiveModeReq) -> ApprovalModeResp {
    let _update = atomcode_coding::runtime::lock_model_selection_update().await;
    let mut response = if req.independent {
        apply_independent_mode(state, &req).await
    } else {
        let scope = mode_scope(req.session_id);
        let applied = match scope.as_deref() {
            Some(session) => apply_session_mode(state, session.to_owned(), req.mode).await,
            None => apply_live_mode(req.mode)
                .await
                .map(|()| live_current_approval_mode()),
        };
        let mode = match applied {
            Ok(mode) => mode,
            Err(error) => {
                let actual = scope
                    .as_deref()
                    .and_then(crate::native_live::current_mode_of)
                    .unwrap_or_else(live_current_approval_mode);
                return ApprovalModeResp::rejected(actual, error);
            }
        };
        let mut response = ApprovalModeResp::current(mode);
        response.applied_to = Some(ModeApplication::Live);
        response.selection = match scope.as_deref() {
            Some(session) => crate::native_live::model_selection_of(session).await,
            None => crate::native_live::model_selection().await,
        }
        .ok();
        for session in req.running_sessions {
            if let Err(error) = state.active_chats.set_running_mode(&session, mode).await {
                tracing::warn!("running turn kept its approval mode: {error}");
                response.running_unchanged.push(session);
            }
        }
        response
    };
    if response.ok && req.persist {
        response.warning = persist_default_mode(response.mode).err();
    }
    response
}

pub(crate) async fn approval_mode_set(
    State(state): State<AppState>,
    Json(req): Json<LiveModeReq>,
) -> impl IntoResponse {
    Json(apply_mode_request(&state, req).await)
}
pub(crate) async fn live_mode(
    State(state): State<AppState>,
    Json(req): Json<LiveModeReq>,
) -> impl IntoResponse {
    Json(apply_mode_request(&state, req).await)
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveReasoningEffortReq {
    /// 目标 provider；None 时取当前默认 provider。
    #[serde(default)]
    pub provider: Option<String>,
    /// "low" | "medium" | "high" | "max" | null（API 默认）。
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

fn parse_live_reasoning_effort(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    atomcode_config::config::REASONING_EFFORT_LEVELS
        .iter()
        .find(|level| level.eq_ignore_ascii_case(value))
        .map(|level| Some((*level).to_string()))
        .ok_or_else(|| {
            t(Msg::WebInvalidReasoningEffort {
                value: &value.to_string(),
            })
            .into_owned()
        })
}

#[derive(serde::Serialize)]
pub(crate) struct LiveEffortTransition {
    previous: Option<String>,
    next_turn: bool,
}

/// POST /live/reasoning_effort — webui 设置当前模型实例的 reasoning_effort。
///
/// 与 /live/provider 同源：持久化进目标 provider 的 `config.reasoning_effort`，
/// 若该实例正在 live runtime 中，则同时更新其后续模型请求。独立 /chat
/// 在下一次提交时读到持久化配置。模型实例必须由配置或内置
/// CodingPlan 能力声明支持；服务端同时校验取值。
pub(crate) async fn live_reasoning_effort(
    State(state): State<AppState>,
    Json(req): Json<LiveReasoningEffortReq>,
) -> impl IntoResponse {
    let effort = match parse_live_reasoning_effort(req.reasoning_effort.as_deref()) {
        Ok(effort) => effort,
        Err(error) => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "ok": false, "error": error })),
            )
                .into_response();
        }
    };
    let _update = atomcode_coding::runtime::lock_model_selection_update().await;
    let store = atomcode_config::ConfigStore::default_store();
    let requested = req.provider;
    let mut target = String::new();
    let mut previous_effort = None;
    let mut provider_missing = false;
    let mut level_disallowed = false;
    let commit = match store.update(|config| {
        target = requested
            .clone()
            .or_else(|| config.effective_model_selection())
            .unwrap_or_default();
        // Whether this endpoint has an effort capability at all (non-empty
        // server-advertised / builtin levels) — config-driven, no hardcoded model name.
        // Used below to keep the `auto` capability marker when the concrete level is cleared.
        let supports_effort = config
            .provider_config_for_selection(&target)
            .and_then(|p| p.reasoning_effort_levels)
            .is_some_and(|levels| !levels.is_empty());
        // Reject a concrete level the endpoint does not expose. The webui filters
        // its dropdown, but a stale/rogue client could still POST a hidden level;
        // without this it would persist and reach the wire.
        if let Some(level) = effort.as_deref() {
            let levels = config
                .provider_config_for_selection(&target)
                .and_then(|p| p.reasoning_effort_levels);
            if atomcode_config::config::clamp_effort_to_levels(Some(level), levels.as_deref())
                .is_none()
            {
                level_disallowed = true;
                anyhow::bail!(t(Msg::WebReasoningEffortNotSupported {
                    level: &format!("{:?}", level),
                    target: &format!("{:?}", target)
                }));
            }
        }
        // Schema-aware write: new-schema models live in `[models.*]`, legacy in
        // `[providers.*]`.
        let found = config.update_selection_reasoning(&target, |r| {
            previous_effort = r.reasoning_effort.clone();
            let keep_capability = previous_effort.is_some() || supports_effort;
            *r.reasoning_effort = effort
                .clone()
                .or_else(|| keep_capability.then(|| "auto".to_string()));
        });
        if !found {
            provider_missing = true;
            anyhow::bail!(t(Msg::WebProviderNotFound6 {
                target: &format!("{:?}", target)
            }));
        }
        Ok(())
    }) {
        Ok(commit) => commit,
        Err(_) if provider_missing => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "ok": false,
                    "error": t(Msg::WebProviderNotFound6 { target: &format!("{:?}", target) }).into_owned(),
                })),
            )
                .into_response();
        }
        Err(_) if level_disallowed => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "ok": false,
                    "error": t(Msg::WebReasoningEffortNotSupported2 { target: &format!("{:?}", target) }).into_owned(),
                })),
            )
                .into_response();
        }
        Err(error) => {
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "ok": false,
                    "error": t(Msg::WebSaveProviderConfigFailed { error: &error.to_string() }).into_owned(),
                })),
            )
                .into_response();
        }
    };
    let config = commit.snapshot.config.clone();

    if let Some(binding) = crate::native_live::binding()
        .ok()
        .filter(|binding| binding.provider == target)
    {
        let runtime_config = live_runtime_config(
            &config,
            &target,
            &binding.working_dir,
            state.telemetry.clone(),
        );
        let reload_result = match crate::native_live::provider_fingerprint(&config, &target) {
            Ok(fingerprint) => {
                crate::native_live::update_reasoning_effort(
                    &binding,
                    crate::kernel_runtime::coding_config_from_runtime(&runtime_config),
                    fingerprint,
                )
                .await
            }
            Err(error) => Err(crate::live_hub::HubError::RuntimeRejected(error)),
        };
        if let Err(error) = reload_result {
            // Roll back the persisted effort (the reload that would apply it was
            // refused). Surface the same active_turn flag as /live/provider.
            let active_turn = matches!(error, crate::live_hub::HubError::ActiveTurn);
            let rollback_error =
                match store.update_if_revision(&commit.snapshot.revision, |config| {
                    config.update_selection_reasoning(&target, |r| {
                        *r.reasoning_effort = previous_effort.clone();
                    });
                    Ok(())
                }) {
                    Ok(Some(_)) | Ok(None) => None,
                    Err(error) => Some(error.to_string()),
                };
            return Json(serde_json::json!({
                "ok": false,
                "active_turn": active_turn,
                "error": match rollback_error {
                    Some(rollback) => t(Msg::WebProviderReloadRejectedConfigRollbackFailed { error: &error.to_string(), rollback: &rollback.to_string() }).into_owned(),
                    None => t(Msg::WebProviderReloadRejected { error: &error.to_string() }).into_owned(),
                },
            }))
            .into_response();
        }
    }

    Json(serde_json::json!({ "ok": true })).into_response()
}

#[derive(serde::Deserialize)]
pub(crate) struct LivePermissionReq {
    #[serde(default)]
    pub approval_id: Option<String>,
    pub decision: String,
    pub command: Option<String>,
    /// Full MCP tool name (`mcp__{server}__{tool}`) the client believes it is
    /// answering. Informational only: `allow_persist` grants the tool named by
    /// the pending approval itself, never this field.
    #[serde(default)]
    #[serde(rename = "tool_name")]
    pub _tool_name: Option<String>,
    #[serde(default)]
    pub call_id: Option<String>,
    /// Which session's approval this answers.
    ///
    /// Needed because a pending request's id is counted **per runtime**: two
    /// sessions can hold the same number, so looking the id up across every hub
    /// would answer whichever came first — another session's approval.
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Carry out "always allow this MCP tool" through `handle` — the runtime the
/// call belongs to — and say what happened.
pub(crate) async fn persist_mcp_tool_approval(
    handle: &atomcode_coding::CodingRuntimeHandle,
    alias: String,
) {
    match handle.approve_mcp_tool(alias.clone()).await {
        Ok(approval) => report_mcp_tool_approval(&alias, approval),
        Err(error) => tracing::warn!(
            target: "atomcode::mcp",
            tool = %alias,
            %error,
            "\"always allow\" not applied"
        ),
    }
}

pub(crate) fn report_mcp_tool_approval(
    alias: &str,
    approval: Option<atomcode_coding::McpToolApproval>,
) {
    match approval {
        None => tracing::warn!(
            target: "atomcode::mcp",
            tool = %alias,
            "\"always allow\" not applied: no connected server offers this tool"
        ),
        Some(atomcode_coding::McpToolApproval {
            server,
            tool,
            persist_error: Some(error),
        }) => tracing::warn!(
            target: "atomcode::mcp",
            %server,
            %tool,
            %error,
            "allowed for this session, but not written to autoApprove"
        ),
        Some(_) => {}
    }
}

/// POST /live/permission — Deliver a permission decision for a pending live-session tool-approval
/// request. The hub correlates the response with the pending native request.
///
/// Decision mapping mirrors /chat/permission:
///   "allow"        → PermissionDecision::AllowOnce
///   "always_allow" → PermissionDecision::AllowAlways (persisted for the session)
///   anything else  → PermissionDecision::Deny
pub(crate) async fn live_permission(Json(req): Json<LivePermissionReq>) -> impl IntoResponse {
    use atomcode_capabilities::tools::{parse_permission_decision, PermissionDecision};
    let (Some(token), Some(call_id)) = (req.approval_id.as_deref(), req.call_id.as_deref()) else {
        return Json(serde_json::json!({"accepted": false}));
    };
    // The approval this answers is the one its token was given out for. A
    // session can wait for several at once — two reads outside the project run
    // together — and taking any of them refused the answer to the other one,
    // whose card was then gone while the turn went on waiting.
    let session = parse_session_id(req.session_id.clone());
    let pending = match session.as_deref() {
        Some(session) => crate::native_live::pending_approval_of(session, token),
        None => crate::native_live::pending_approval(token),
    };
    // Answer the approval the runtime is actually waiting on — nothing pending,
    // nothing to answer and nothing to grant. A stale tab replaying an answer
    // must not leave a lasting "always allow" behind.
    let Some((id, payload)) = pending else {
        return Json(serde_json::json!({ "accepted": false }));
    };
    if req.decision == "allow_project"
        && (Some(call_id) != payload.get("call_id").and_then(serde_json::Value::as_str)
            || payload.get("project_rule").is_none())
    {
        return Json(serde_json::json!({"accepted": false}));
    }
    let decision = if req.decision == "allow_persist" {
        PermissionDecision::AllowOnce
    } else {
        parse_permission_decision(&req.decision)
    };
    let response = match decision {
        PermissionDecision::AllowOnce => atomcode_capabilities::tools::ApprovalResponse::allow(),
        PermissionDecision::AllowAlways => {
            atomcode_capabilities::tools::ApprovalResponse::allow_always()
        }
        PermissionDecision::AllowAlwaysAll => {
            atomcode_capabilities::tools::ApprovalResponse::allow_all_bash()
        }
        PermissionDecision::Deny => atomcode_capabilities::tools::ApprovalResponse::deny(),
    };
    let mut value = serde_json::to_value(response).unwrap_or(serde_json::Value::Null);
    if req.decision == "edit_command" && payload["can_edit_command"] == true {
        value = atomcode_capabilities::tools::approval::command_edit_response(
            req.command.as_deref().unwrap_or_default(),
        );
    } else if req.decision == "allow_project" {
        value = serde_json::json!({"decision":"allow", "save_project_rule":true});
    }
    let ok = match session.as_deref() {
        Some(session) => crate::native_live::respond_approval_confirmed_in(
            session,
            id,
            token,
            call_id,
            value,
            req.decision == "allow_persist",
        )
        .await
        .is_ok(),
        None => crate::native_live::respond_approval_confirmed(
            id,
            token,
            call_id,
            value,
            req.decision == "allow_persist",
        )
        .await
        .is_ok(),
    };
    Json(serde_json::json!({ "accepted": ok }))
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct UserInputAnswerReq {
    pub request_id: u64,
    #[serde(default)]
    pub declined: bool,
    #[serde(default)]
    pub selected: Vec<String>,
    /// Which session's question this answers.
    ///
    /// A pending request's id is counted **per runtime**, so two sessions can
    /// hold the same number; without this, the answer would go to whichever
    /// session held that number first.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    /// Present for a multi-question batch: one response object per question. When set,
    /// the daemon responds `{ "responses": [...] }`; otherwise the flat single shape.
    #[serde(default)]
    pub responses: Option<serde_json::Value>,
}

impl UserInputAnswerReq {
    pub(crate) fn into_response_value(self) -> serde_json::Value {
        match self.responses {
            Some(responses) => serde_json::json!({ "responses": responses }),
            None => serde_json::json!({
                "declined": self.declined,
                "selected": self.selected,
                "text": self.text,
            }),
        }
    }
}

/// POST /live/user-input — Deliver the user's answer to a pending `request_user_input`
/// question raised by the agent, correlated by native request id.
///
/// Request body: `{ "request_id": u64, "declined": bool, "selected": [string], "text": string|null }`
/// Response: `{ "accepted": bool }` — false if there is no live session or no pending request
/// with that id.
pub(crate) async fn live_user_input(
    State(_state): State<AppState>,
    Json(req): Json<UserInputAnswerReq>,
) -> impl IntoResponse {
    // Batch answer (webui stepper) → `{ "responses": [...] }`; single → the flat shape.
    let request_id = req.request_id;
    let session = parse_session_id(req.session_id.clone());
    let value = req.into_response_value();
    let answered = match session.as_deref() {
        Some(session) => crate::native_live::respond_confirmed_in(session, request_id, value).await,
        None => crate::native_live::respond_confirmed(request_id, value).await,
    };
    match answered {
        Ok(()) => axum::Json(serde_json::json!({ "accepted": true })),
        Err(error) => axum::Json(serde_json::json!({
            "accepted": false,
            "error": t(Msg::WebUserInputRequestNotAccepted { error: &error.to_string() }).into_owned(),
        })),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct PolicyInterventionResolutionReq {
    pub intervention_id: u64,
    pub action: atomcode_kernel::event::PolicyRecoveryAction,
    /// The conversation that raised it. Without one, the session a request
    /// naming none is about (the terminal's, when one is embedded).
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Resolve a pending security intervention without creating model input.
pub(crate) async fn live_policy_intervention_resolution(
    State(_state): State<AppState>,
    Json(req): Json<PolicyInterventionResolutionReq>,
) -> impl IntoResponse {
    let resolved = match parse_session_id(req.session_id) {
        Some(session) => {
            crate::native_live::resolve_policy_intervention_in(
                &session,
                req.intervention_id,
                req.action,
            )
            .await
        }
        None => {
            crate::native_live::resolve_policy_intervention(req.intervention_id, req.action).await
        }
    };
    match resolved {
        Ok(()) => axum::Json(serde_json::json!({ "accepted": true })),
        Err(error) => axum::Json(serde_json::json!({
            "accepted": false,
            "error": t(Msg::WebPolicyInterventionResolutionNotAccepted { error: &error.to_string() }).into_owned(),
        })),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveCommandReq {
    /// 形如 `/status` 的斜杠命令行（带不带前导 `/` 都接受）。
    pub command: String,
}

/// POST /live/command —— 手机 App 请求桌面 TUI 执行一条斜杠命令。
/// 白名单（只读信息类）在 TUI 侧校验；输出经 /live 的 `command_output` 事件
/// 广播回来。返回 `{"accepted": bool}`：false 表示没有 TUI 附着（headless），
/// 命令无人执行。
pub(crate) async fn live_command(
    State(_state): State<AppState>,
    Json(req): Json<LiveCommandReq>,
) -> impl IntoResponse {
    let line = req.command.trim().to_string();
    let ok = !line.is_empty() && crate::native_live::send_remote_command(line);
    Json(serde_json::json!({ "accepted": ok }))
}

/// POST /live/cancel —— 取消当前正在运行的 turn(停止生成)。
/// 任一视图(手机 App「停止」/ webui / TUI)都可调用,先到先停。
/// 返回 `{"cancelled": bool}`:false 表示当前没有运行中的 turn。
pub(crate) async fn live_cancel(State(_state): State<AppState>) -> impl IntoResponse {
    let cancelled = crate::native_live::cancel_confirmed().await.is_ok();
    Json(serde_json::json!({ "cancelled": cancelled }))
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveGoalReq {
    pub condition: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// POST /live/goal/start —— start the native CodingRuntime goal controller.
pub(crate) async fn live_goal_start(
    State(state): State<AppState>,
    Json(req): Json<LiveGoalReq>,
) -> impl IntoResponse {
    let condition = req.condition.unwrap_or_default().trim().to_string();
    if condition.is_empty() {
        return Json(
            serde_json::json!({"accepted": false, "error": t(Msg::WebGoalConditionEmpty)}),
        );
    }
    let sid = parse_session_id(req.session_id);
    let binding = match crate::native_live::embedded_binding() {
        // A goal for the embedded session (or an unscoped one, which means the
        // current session) stays on the TUI command path.
        Some(binding) if sid.as_deref().is_none_or(|id| id == binding.session_id) => {
            if sid.is_none() {
                let command = format!("/goal {condition}");
                let accepted = crate::native_live::send_remote_command(command);
                return Json(serde_json::json!({"accepted": accepted, "delegated": accepted}));
            }
            binding
        }
        // A goal for another session is that session's own headless runtime,
        // just like its messages: it must not land on the terminal's runtime.
        _ => {
            let working_dir = { state.project.read().await.working_dir.clone() };
            // A request that names a session is served from that session's own
            // directory, not from the daemon's current one — `ensure_headless_runtime`
            // then resolves the session's isolated directory on top of it.
            match crate::native_live::ensure_headless_runtime(
                live_working_dir_for(sid.as_deref(), &working_dir),
                state.telemetry.clone(),
                live_current_provider(),
                native_runtime_mode(live_current_approval_mode()),
                sid.clone(),
            )
            .await
            {
                Ok(join) => join.binding,
                Err(error) => return Json(serde_json::json!({"accepted": false, "error": error})),
            }
        }
    };
    if sid.as_ref().is_some_and(|id| id != &binding.session_id) {
        return Json(
            serde_json::json!({"accepted": false, "error": t(Msg::WebLiveSessionChanged)}),
        );
    }
    match crate::native_live::start_goal(&binding, condition).await {
        Ok(()) => Json(serde_json::json!({"accepted": true})),
        Err(crate::live_hub::HubError::RuntimeRejected(message)) => {
            Json(serde_json::json!({"accepted": false, "error": message}))
        }
        Err(_) => {
            Json(serde_json::json!({"accepted": false, "error": t(Msg::WebLiveSessionChanged)}))
        }
    }
}

/// POST /live/goal/stop —— stop the native Goal controller (not just one turn).
pub(crate) async fn live_goal_stop(State(_state): State<AppState>) -> impl IntoResponse {
    if crate::native_live::embedded_binding().is_some() {
        let accepted = crate::native_live::send_remote_command("/goal clear".into());
        return Json(serde_json::json!({"accepted": accepted, "delegated": accepted}));
    }
    let accepted = crate::native_live::dispatch(atomcode_coding::DriverCommand::StopGoal).is_ok();
    Json(serde_json::json!({"accepted": accepted}))
}

#[derive(serde::Deserialize)]
pub(crate) struct LiveGoalActionReq {
    session_id: String,
    control_id: String,
    action: crate::live_hub::LiveGoalAction,
}

/// Controls the goal belonging to the displayed live session.
pub(crate) async fn live_goal_action(Json(req): Json<LiveGoalActionReq>) -> impl IntoResponse {
    use crate::live_hub::HubError;
    let Ok(control_id) = uuid::Uuid::parse_str(&req.control_id) else {
        return Json(serde_json::json!({ "accepted": false, "error": t(Msg::WebInvalidGoalId) }));
    };
    let error =
        match crate::native_live::control_goal(&req.session_id, control_id, req.action).await {
            Ok(()) => return Json(serde_json::json!({ "accepted": true })),
            Err(HubError::RuntimeRejected(message)) => message,
            Err(HubError::StaleBinding | HubError::RuntimeGenerationChanged { .. }) => {
                t(Msg::WebLiveSessionChanged).into()
            }
            Err(_) => t(Msg::WebLiveRuntimeUnavailable).into(),
        };
    Json(serde_json::json!({ "accepted": false, "error": error }))
}

/// POST /live/goal/arm — synchronize the mobile composer's pre-send Goal mode
/// with an attached TUI. No condition is known until either side submits text.
pub(crate) async fn live_goal_arm(State(_state): State<AppState>) -> impl IntoResponse {
    if crate::native_live::embedded_binding().is_some() {
        let accepted = crate::native_live::send_remote_command("/goal __app_arm".into());
        return Json(serde_json::json!({"accepted": accepted}));
    }
    Json(serde_json::json!({"accepted": true}))
}

/// POST /live/compact —— webui/手机端在 sync 模式请求对共享实时运行时执行一次
/// 手动压缩，可带侧重点（`focus`）。派发 `DriverCommand::Compact` 到 live hub；压缩结果经
/// `NativeLiveWireProjector`（CompactionFinished → `context_summary` / `context_compacting`）
/// 回流到各视图。
/// 返回 `{"accepted": bool}`：false 表示当前没有绑定的实时运行时（无可压缩对象）。
pub(crate) async fn live_compact(
    State(_state): State<AppState>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    // The session the compaction is about. A client that names none means the
    // daemon's current one — what this always meant. A client that names one
    // means **that** session: with more than one live, "the current one" is
    // whichever was served last, and compacting that would be another
    // window's work.
    let session = match read_named_session(&body, "session_id") {
        Ok(session) => session,
        Err(error) => return Json(serde_json::json!({ "accepted": false, "error": error })),
    };
    let accepted = crate::native_live::dispatch_in_session(
        session.as_deref(),
        atomcode_coding::DriverCommand::Compact(compact_focus(&body)),
    )
    .is_ok();
    Json(serde_json::json!({ "accepted": accepted }))
}

/// What a `/live/compact` request asks the summary to keep to, when it says.
fn compact_focus(body: &[u8]) -> Option<String> {
    let body: serde_json::Value = serde_json::from_slice(body).ok()?;
    let focus = body.get("focus")?.as_str()?.trim();
    (!focus.is_empty()).then(|| focus.to_owned())
}

#[derive(serde::Deserialize)]
pub(crate) struct McpSessionQuery {
    session: String,
}
#[derive(serde::Deserialize)]
pub(crate) struct McpSessionChange {
    session: String,
    paused: bool,
}

pub(crate) async fn live_mcp_session_get(
    axum::extract::Query(q): axum::extract::Query<McpSessionQuery>,
) -> axum::response::Response {
    mcp_session_reply(crate::native_live::mcp_session(q.session, None).await)
}
pub(crate) async fn live_mcp_session_post(
    Json(q): Json<McpSessionChange>,
) -> axum::response::Response {
    mcp_session_reply(crate::native_live::mcp_session(q.session, Some(q.paused)).await)
}
fn mcp_session_reply(result: Result<bool, crate::live_hub::HubError>) -> axum::response::Response {
    match result {
        Ok(paused) => Json(serde_json::json!({"paused": paused})).into_response(),
        Err(error) => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({"error": error.to_string(), "code": error.code()})),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct McpTrustRequest {
    working_dir: Option<String>,
}

/// POST /live/mcp/trust — only authorize the project shown by /mcp/status.
/// The embedded terminal can be in a different project. Hold the project read
/// lock through the trust write, then release it before waiting for a reload.
pub(crate) async fn live_mcp_trust(
    State(state): State<AppState>,
    body: Option<Json<McpTrustRequest>>,
) -> impl IntoResponse {
    let expected = match body.and_then(|Json(req)| req.working_dir) {
        Some(dir) if !dir.is_empty() => dir,
        _ => {
            return crate::coded_json_error(
                axum::http::StatusCode::BAD_REQUEST,
                "mcp_project_required",
                t(Msg::WebRefreshMcpStatusSendProjectBefore),
                false,
            )
            .into_response();
        }
    };
    let project = state.project.read().await;
    if Some(expected.as_str()) != project.working_dir.to_str() {
        return (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({
                "ok": false, "code": "mcp_project_changed",
                "error": t(Msg::WebRefreshMcpStatusConfirmProjectBefore),
            })),
        )
            .into_response();
    }
    let working_dir = project.working_dir.clone();
    let saved = atomcode_capabilities::mcp::trust::trust_project(
        &working_dir,
        atomcode_coding::config::product_dirs_from_env().user(),
    );
    drop(project);
    match saved {
        Ok(()) => {
            let reloaded = crate::native_live::reload_trusted_project(&working_dir)
                .await
                .is_ok();
            Json(serde_json::json!({
                "ok": reloaded,
                "trusted": true,
            }))
            .into_response()
        }
        Err(e) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recording_the_execution_mode_updates_the_startup_default_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# keep me\n[permissions]\ndefault_mode = \"build\" # keep mode comment\nallow = [\"Read(src/**)\"]\n",
        )
        .unwrap();

        super::persist_default_mode_at(&path, super::ApprovalMode::Plan).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# keep me"), "comments stay in place");
        assert!(
            saved.contains("default_mode = \"plan\" # keep mode comment"),
            "{saved}"
        );
        assert!(saved.contains("allow = [\"Read(src/**)\"]"));

        super::persist_default_mode_at(&path, super::ApprovalMode::AcceptEdits).unwrap();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("default_mode = \"accept-edits\" # keep mode comment"));
        assert!(super::persist_default_mode(super::ApprovalMode::Auto).is_err());
    }

    #[test]
    fn setting_the_default_model_keeps_inline_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "default_model = \"a\" # keep model comment\n\n[providers.a]\ntype = \"openai\"\napi_key = \"k\"\nmodel = \"m\"\n",
        )
        .unwrap();
        atomcode_config::provider_book::ProviderBook::new(&path)
            .set_default("a")
            .unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(
            saved.contains("default_model = \"a\" # keep model comment"),
            "{saved}"
        );
    }

    #[test]
    fn mode_requests_persist_only_when_explicitly_asked() {
        let omitted: super::LiveModeReq =
            serde_json::from_value(serde_json::json!({"mode": "plan"})).unwrap();
        assert!(!omitted.persist);
        let explicit: super::LiveModeReq =
            serde_json::from_value(serde_json::json!({"mode": "plan", "persist": true})).unwrap();
        assert!(explicit.persist);
        assert!(!super::mode_can_persist(super::ApprovalMode::Auto));
        assert!(super::mode_can_persist(super::ApprovalMode::Plan));
    }

    #[test]
    fn tool_result_images_preserve_wire_order_mime_and_failed_status() {
        let mut projector = NativeLiveWireProjector::default();
        let event = atomcode_kernel::event::AgentEvent::ToolResult {
            result: atomcode_kernel::tool::ToolResult {
                call_id: "picture-call".into(),
                content: "captured".into(),
                is_error: true,
                images: vec![
                    atomcode_kernel::message::ImageContent {
                        data: "FIRST".into(),
                        media_type: "image/png".into(),
                    },
                    atomcode_kernel::message::ImageContent {
                        data: "SECOND".into(),
                        media_type: "image/jpeg".into(),
                    },
                ],
            },
        };
        let json = serde_json::to_value(
            &projector
                .project(crate::live_hub::LiveViewEvent::Runtime(
                    atomcode_coding::CodingRuntimeEvent::Agent(event),
                ))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(json["images"][0]["data"], "FIRST");
        assert_eq!(json["images"][1]["data"], "SECOND");
        assert_eq!(json["images"][1]["media_type"], "image/jpeg");
        assert_eq!(json["success"], false);
        assert_eq!(json["output"], "captured");
        assert_eq!(json["id"], "picture-call");
    }

    /// A page showing the session learns that some of it was taken back.
    #[test]
    fn an_undo_crosses_the_live_wire() {
        let wire = NativeLiveWireProjector::default()
            .project(crate::live_hub::LiveViewEvent::Runtime(
                atomcode_coding::CodingRuntimeEvent::UndoFinished(Ok(
                    atomcode_coding::runtime::UndoResult {
                        generation: atomcode_coding::RuntimeGeneration(2),
                        snapshot: SessionSnapshot::new(Vec::new()).into(),
                        restored_prompt: "taken back".into(),
                        target_n: 2,
                        prompts_before: 2,
                    },
                )),
            ))
            .unwrap();
        // Nothing of what was taken back goes with it.
        assert_eq!(
            serde_json::to_value(wire).unwrap(),
            serde_json::json!({ "type": "history_changed" })
        );
    }

    /// Issue #1909: the queue reaches the browser with the receipts deleted
    /// from it, so the tab that queued one lets go of its words, and each
    /// handed-back message with what to restore.
    #[test]
    fn the_queue_crosses_the_live_wire_with_what_was_deleted() {
        let mut projector = NativeLiveWireProjector::default();
        let wire = |projector: &mut NativeLiveWireProjector, event| {
            serde_json::to_value(projector.project(event).unwrap()).unwrap()
        };
        let json = wire(
            &mut projector,
            crate::live_hub::LiveViewEvent::Runtime(
                atomcode_coding::CodingRuntimeEvent::QueueChanged {
                    items: vec![atomcode_coding::QueuedPreview {
                        recovered: true,
                        receipt: "web-2".into(),
                        text: "then this".into(),
                        images: 1,
                    }],
                    removed: vec!["web-1".into()],
                },
            ),
        );
        assert_eq!(json["type"], "queue_changed");
        assert_eq!(json["items"][0]["client_input_id"], "web-2");
        assert_eq!(json["items"][0]["images"], 1);
        assert_eq!(json["items"][0]["recovered"], true);
        assert_eq!(json["removed"], serde_json::json!(["web-1"]));

        let json = wire(
            &mut projector,
            crate::live_hub::LiveViewEvent::QueueWithdrawn {
                client_input_id: "web-2".into(),
                input: atomcode_coding::UserInput::from("then this"),
            },
        );
        assert_eq!(json["type"], "queue_withdrawn");
        assert_eq!(json["client_input_id"], "web-2");
        assert_eq!(json["text"], "then this");
    }

    /// A page reads no log: a name given in the background or in the terminal
    /// reaches it as this event, under the session it is the name of.
    #[test]
    fn a_new_session_name_crosses_the_live_wire() {
        let named = atomcode_coding::CodingRuntimeEvent::SessionNamed {
            session_id: "s1".into(),
            name: "修复登录".into(),
        };
        let wire = NativeLiveWireProjector::default()
            .project(crate::live_hub::LiveViewEvent::Runtime(named))
            .unwrap();
        assert_eq!(
            serde_json::to_value(wire).unwrap(),
            serde_json::json!({ "type": "session_renamed", "session_id": "s1", "name": "修复登录" })
        );
    }

    /// An `edit_file` result carries its `+N -M` on the wire; a failed edit and
    /// another tool printing the same diff do not.
    #[test]
    fn an_edit_result_crosses_the_live_wire_with_its_line_counts() {
        let mut projector = NativeLiveWireProjector::default();
        let mut result = |id: &str, name: &str, is_error: bool| {
            let start = atomcode_kernel::event::AgentEvent::ToolStarted {
                call: atomcode_kernel::tool::ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: "{}".into(),
                },
            };
            projector.project(crate::live_hub::LiveViewEvent::Runtime(
                atomcode_coding::CodingRuntimeEvent::Agent(start),
            ));
            let event = atomcode_kernel::event::AgentEvent::ToolResult {
                result: atomcode_kernel::tool::ToolResult {
                    call_id: id.into(),
                    content: "Edited src/a.vue (1 replacement)\n--- a\n+++ b\n@@ -1,3 +1,4 @@\n keep\n-old\n+new\n+more\n keep".into(),
                    is_error,
                    images: Vec::new(),
                },
            };
            serde_json::to_value(
                &projector
                    .project(crate::live_hub::LiveViewEvent::Runtime(
                        atomcode_coding::CodingRuntimeEvent::Agent(event),
                    ))
                    .unwrap(),
            )
            .unwrap()
        };
        let json = result("e1", "edit_file", false);
        assert_eq!(json["diff_stats"]["additions"], 2);
        assert_eq!(json["diff_stats"]["deletions"], 1);
        assert!(json["diff_stats"].get("partial").is_none());
        assert!(result("e2", "edit_file", true).get("diff_stats").is_none());
        assert!(result("b1", "bash", false).get("diff_stats").is_none());
    }

    #[test]
    fn loop_quota_progress_crosses_the_live_wire_as_a_loop() {
        let mut projector = NativeLiveWireProjector::default();
        let wire = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::LoopChanged(atomcode_coding::LoopProgress {
                    active: true,
                    round: 2,
                    elapsed_secs: 10,
                    label: "check CI".into(),
                    last_reason: None,
                    recovery: Some(atomcode_coding::GoalRecoveryProgress {
                        kind: atomcode_coding::GoalRecoveryKind::Provider,
                        waiting_for_quota: true,
                        attempt: 1,
                        max_attempts: 12,
                        retry_in_secs: 30,
                    }),
                }),
            ))
            .unwrap();
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "loop_changed");
        assert_eq!(json["label"], "check CI");
        assert_eq!(json["recovery"]["waiting_for_quota"], true);
        assert_eq!(json["recovery"]["retry_in_secs"], 30);
    }

    #[test]
    fn failed_summary_has_a_diagnostic_and_stops_the_live_compaction_indicator() {
        let mut outcome = atomcode_coding::runtime::CompactionOutcome::from_kernel(
            atomcode_kernel::message::CompactTrigger::Manual { focus: None },
            0,
            0,
            2_000_000,
            2_000_000,
            false,
            None,
        );
        outcome.diagnostic = Some(atomcode_kernel::message::CompactionDiagnostic::SummaryFailed);
        let expected = outcome.diagnostic_message().unwrap();
        let wire = super::NativeLiveWireProjector::default()
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::CompactionFinished {
                    completion: CompactionCompletion::Completed(outcome),
                },
            ))
            .unwrap();
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "context_compacting");
        assert_eq!(json["active"], false);
        assert_eq!(json["diagnostic"], expected);
    }

    /// Every way a `/compact` can end leaves the page something to say; one the
    /// runtime started itself stays quiet when it changed nothing worth a word.
    #[test]
    fn a_requested_compaction_says_how_it_ended() {
        use atomcode_coding::runtime::{CompactionInterruption, CompactionOutcome};
        use atomcode_kernel::{
            checkpoint::CompactionCheckpointError, message::CompactTrigger,
            message::CompactTrigger::*,
        };
        let completed = |trigger, removed, after, committed| {
            CompactionCompletion::Completed(CompactionOutcome::from_kernel(
                trigger,
                1,
                removed,
                4_000,
                after,
                committed,
                Some(1_000),
            ))
        };
        let asked = || Manual { focus: None };
        let pressure = || Auto { utilization: 0.9 };
        let interrupted = |trigger: CompactTrigger| CompactionCompletion::Interrupted {
            trigger,
            reason: CompactionInterruption::RuntimeReconfigured,
        };
        let quiet = serde_json::json!({"type": "context_compacting", "active": false});
        let with = |field: &str, value: serde_json::Value| {
            let mut wire = quiet.clone();
            wire[field] = value;
            wire
        };
        for (completion, expected) in [
            (
                completed(asked(), 0, 4_000, false),
                with("result", serde_json::json!({"kind": "nothing"})),
            ),
            (
                completed(asked(), 0, 1_000, true),
                with(
                    "result",
                    serde_json::json!({"kind": "done", "removed": 0, "before": 1_000, "after": 250}),
                ),
            ),
            (
                interrupted(asked()),
                with("result", serde_json::json!({"kind": "interrupted"})),
            ),
            (
                CompactionCompletion::Failed {
                    trigger: asked(),
                    error: CompactionCheckpointError::stopped(),
                },
                with("stopped", true.into()),
            ),
            (completed(pressure(), 0, 1_000, true), quiet.clone()),
            (completed(pressure(), 0, 4_000, false), quiet.clone()),
            (interrupted(pressure()), quiet.clone()),
        ] {
            let wire = super::NativeLiveWireProjector::default()
                .project(crate::live_hub::LiveViewEvent::Runtime(
                    CodingRuntimeEvent::CompactionFinished { completion },
                ))
                .unwrap();
            assert_eq!(serde_json::to_value(wire).unwrap(), expected);
        }
    }

    #[test]
    fn a_live_compaction_request_carries_its_focus() {
        let focus = |body: &str| super::compact_focus(body.as_bytes());
        assert_eq!(
            focus(r#"{"session_id":"s","focus":" the parser "}"#).as_deref(),
            Some("the parser")
        );
        for none in ["", "{}", r#"{"focus":"  "}"#, r#"{"focus":null}"#, "[]"] {
            assert_eq!(focus(none), None, "{none}");
        }
    }

    #[test]
    fn normalized_runtime_compaction_progress_has_a_terminal_even_without_a_stored_count() {
        use atomcode_coding::{
            runtime::{CompactionCompletion, CompactionOutcome},
            CodingRuntimeEvent,
        };
        let mut projector = super::NativeLiveWireProjector::default();
        let trigger = atomcode_kernel::message::CompactTrigger::Auto { utilization: 0.9 };
        let start = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::CompactionStarted {
                    trigger: trigger.clone(),
                },
            ))
            .unwrap();
        let wire = serde_json::to_value(start).unwrap();
        assert_eq!(wire["active"], true);
        assert!((wire["utilization"].as_f64().unwrap() - 0.9).abs() < 0.001);
        let done = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::CompactionFinished {
                    completion: CompactionCompletion::Completed(CompactionOutcome::from_kernel(
                        trigger,
                        1,
                        0,
                        100,
                        100,
                        false,
                        Some(100),
                    )),
                },
            ))
            .unwrap();
        let wire = serde_json::to_value(done).unwrap();
        assert_eq!(wire["type"], "context_compacting");
        assert_eq!(wire["active"], false);
        assert!(wire.get("count").is_none());
    }
    #[test]
    fn native_live_approval_preserves_the_reason_and_bound_project_proposal() {
        let mut projector = super::NativeLiveWireProjector::default();
        let wire = projector.project(crate::live_hub::LiveViewEvent::Runtime(atomcode_coding::CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
            id:42, kind:atomcode_capabilities::tools::APPROVAL_KIND.into(),
            payload:serde_json::json!({"approval_id":"approval-42","call_id":"call-42","tool":"bash","can_edit_command":true,"args":"{}","reason":"specific safety reason","project_rule":{"rule":"Bash(rm -rf scratch)","file":"/project/settings.local.json"}}),
        }))).unwrap();
        let value = serde_json::to_value(wire).unwrap();
        assert_eq!(value["approval_id"], "approval-42");
        assert_eq!(value["can_edit_command"], true);
        assert_eq!(value["reason"], "specific safety reason");
        assert_eq!(value["project_rule"]["rule"], "Bash(rm -rf scratch)");
    }
    #[test]
    fn model_wire_uses_runtime_names_and_ignores_member_descriptions() {
        use atomcode_coding::CodingRuntimeEvent;
        use atomcode_kernel::{agent::AgentDescription, event::AgentEvent};
        let mut projector = super::NativeLiveWireProjector {
            session_id: "lead".into(),
            ..Default::default()
        };
        let change = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::ProviderChanged {
                    provider: "alias".into(),
                    model: "lumen-alpha".into(),
                },
            ))
            .unwrap();
        let wire = serde_json::to_value(change).unwrap();
        assert_eq!(wire["type"], "provider");
        assert_eq!(wire["provider"], "alias");
        assert_eq!(wire["model"], "lumen-alpha");
        let described = |session: &str| {
            crate::live_hub::LiveViewEvent::Runtime(CodingRuntimeEvent::Agent(
                AgentEvent::Described {
                    description: AgentDescription {
                        session: session.into(),
                        model: Some("actual-model".into()),
                        ..Default::default()
                    }
                    .into(),
                },
            ))
        };
        assert!(projector.project(described("member")).is_none());
        let wire = serde_json::to_value(projector.project(described("lead")).unwrap()).unwrap();
        assert_eq!(wire["type"], "model");
        assert_eq!(wire["model"], "actual-model");
    }

    #[test]
    fn live_effort_parser_accepts_canonical_levels_without_loosening_endpoint_limits() {
        for level in atomcode_config::config::REASONING_EFFORT_LEVELS {
            let parsed =
                super::parse_live_reasoning_effort(Some(&format!(" {} ", level.to_uppercase())))
                    .unwrap();
            assert_eq!(parsed.as_deref(), Some(level));
            let declared = vec![level.to_string()];
            for candidate in atomcode_config::config::REASONING_EFFORT_LEVELS {
                let accepted = atomcode_config::config::clamp_effort_to_levels(
                    Some(candidate),
                    Some(&declared),
                );
                assert_eq!(accepted.is_some(), candidate == level);
            }
        }
        assert_eq!(super::parse_live_reasoning_effort(None).unwrap(), None);
        assert_eq!(super::parse_live_reasoning_effort(Some(" ")).unwrap(), None);
        assert!(super::parse_live_reasoning_effort(Some("ultra")).is_err());
    }

    use super::*;
    use atomcode_kernel::message::Message;

    fn img(tag: &str) -> atomcode_kernel::message::ImageContent {
        atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: tag.into(),
        }
    }

    // A reloaded VL-stripped user message renders as a "missing image" placeholder
    // (see MessageInfo::from_kernel). Other clients only recover the thumbnail if the
    // ORIGINAL bytes were stashed to the display-only sidecar during the turn.
    fn missing_user_msg() -> crate::MessageInfo {
        crate::MessageInfo {
            source_seq: None,
            turn_id: None,
            task_spec_pinned: false,
            reasoning: None,
            role: "user".into(),
            content: "识别一下".into(),
            synthetic: false,
            internal_origin: None,
            tool_calls: None,
            tool_result: None,
            artifacts: None,
            images: Some(vec![crate::ImageData {
                media_type: "image/png".into(),
                data: String::new(),
                missing: true,
            }]),
            created_at: None,
        }
    }

    #[test]
    fn vl_stripped_image_survives_reload_via_display_sidecar() {
        // Repro of "image lost after refresh for other users": on a VL-strip turn the
        // persisted user message is image-less, so the ORIGINAL image MUST be stashed to
        // the display-only sidecar for a fresh reload to refill it. The /live path did
        // this; the /chat path did NOT — both now share `stash_vl_display_images`.
        let dir = tempfile::tempdir().unwrap();
        let wd = dir.path();
        let sid = "sess-vl-reload";
        // NOTE: the sessions dir is deliberately NOT pre-created — stash_vl_display_images
        // must create it itself (a brand-new session's first /chat turn reaches the stash
        // before any snapshot save has made the dir).

        // BUG: no sidecar written → a fresh reload keeps the "missing" placeholder.
        let mut before = vec![missing_user_msg()];
        crate::attach_display_images(&mut before, wd, sid);
        assert!(
            before[0].images.as_ref().unwrap()[0].missing,
            "no sidecar → other clients still see the missing placeholder"
        );

        // FIX: the shared helper stashes the original bytes (VL caption + image present).
        stash_vl_display_images(
            wd,
            sid,
            "识别一下\n\n[图片内容（由 vl 识别）]\na cat",
            &[img("REAL-BYTES")],
        );

        let mut after = vec![missing_user_msg()];
        crate::attach_display_images(&mut after, wd, sid);
        let refilled = &after[0].images.as_ref().unwrap()[0];
        assert!(!refilled.missing, "sidecar present → placeholder refilled");
        assert_eq!(refilled.data, "REAL-BYTES");

        // Gating: no VL caption OR no image → nothing stashed (don't pollute the sidecar).
        let sid2 = "sess-no-vl";
        stash_vl_display_images(wd, sid2, "plain text, no caption", &[img("X")]);
        stash_vl_display_images(wd, sid2, "[图片内容（由 vl 识别）] no image", &[]);
        let mut plain = vec![missing_user_msg()];
        crate::attach_display_images(&mut plain, wd, sid2);
        assert!(
            plain[0].images.as_ref().unwrap()[0].missing,
            "no VL caption / no image → nothing stashed → stays missing"
        );
    }

    #[test]
    fn split_live_inputs_keeps_image_in_runtime_for_persistence_when_vl_preprocessed() {
        // A text-only model preprocessed the image into a caption. The RUNTIME gets the
        // caption text BUT keeps the original image so it persists (survives a refresh);
        // the adapter degrades the image at the wire for the text-only model. The ECHO
        // keeps the user's ORIGINAL text + image so the caption never overwrites the
        // user's message. (Fixes: image gone after refresh + caption-overwrite.)
        let (runtime, echo) = split_live_inputs(
            "look at this".into(),
            vec![img("orig-bytes")],
            "look at this\n\n[图片内容（由 vl 识别）]\na chart".into(),
        );
        assert_eq!(
            runtime.text,
            "look at this\n\n[图片内容（由 vl 识别）]\na chart"
        );
        assert_eq!(
            runtime.images,
            vec![img("orig-bytes")],
            "runtime conversation must KEEP the image so it persists across a refresh"
        );
        assert_eq!(
            echo.text, "look at this",
            "display must show the user's original text"
        );
        assert_eq!(
            echo.images,
            vec![img("orig-bytes")],
            "display must keep the image"
        );
    }

    #[test]
    fn split_live_inputs_keeps_image_for_vision_model_when_not_preprocessed() {
        // A vision model needs no caption: runtime_text == message, so the raw image
        // flows to BOTH the model and the echo unchanged.
        let (runtime, echo) = split_live_inputs("hi".into(), vec![img("orig-bytes")], "hi".into());
        assert_eq!(runtime.text, "hi");
        assert_eq!(runtime.images, vec![img("orig-bytes")]);
        assert_eq!(echo.text, "hi");
        assert_eq!(echo.images, vec![img("orig-bytes")]);
    }

    #[test]
    fn resolve_provider_name_prefers_override_then_default() {
        let mut config = Config::default();
        config.default_provider = "default-prov".to_string();

        // Explicit override wins.
        assert_eq!(resolve_provider_name(&config, Some("chosen")), "chosen");
        // No override → falls back to the config default.
        assert_eq!(resolve_provider_name(&config, None), "default-prov");
    }

    /// Trust round-trip at the daemon layer: trust_project → is_project_trusted → partition_by_trust
    /// clears blocked list. The store is a temp user tree handed in, so the
    /// developer's real trust store is never touched.
    #[test]
    fn mcp_trust_round_trip_clears_blocked() {
        use atomcode_capabilities::mcp::config::{
            McpConfigSource, McpServerConfig, McpTransportConfig,
        };
        use atomcode_capabilities::mcp::trust::{
            is_project_trusted, partition_by_trust, trust_project,
        };

        let store_dir = tempfile::tempdir().unwrap();
        let tree = store_dir.path().join("tree");

        let proj = store_dir.path().join("fake-project");
        std::fs::create_dir(&proj).unwrap();
        std::fs::write(
            proj.join(".mcp.json"),
            r#"{"mcpServers":{"untrusted-server":{"command":"true"}}}"#,
        )
        .unwrap();

        // Before trust: project-source server appears in blocked.
        let project_cfg = McpServerConfig {
            name: "untrusted-server".to_string(),
            disabled: false,
            config: McpTransportConfig::Stdio {
                command: "true".to_string(),
                args: vec![],
                env: Default::default(),
                timeout_ms: None,
            },
            source: McpConfigSource::Project,
            trust: false,
            auto_approve: vec![],
            team_read_only_tools: Default::default(),
            allowed_tools: None,
            required_experimental_capabilities: Default::default(),
        };
        let part_before = partition_by_trust(vec![project_cfg.clone()], &proj, &tree);
        assert_eq!(
            part_before.blocked.len(),
            1,
            "untrusted project: server should be blocked"
        );
        assert!(part_before.allowed.is_empty());
        assert!(
            !is_project_trusted(&proj, &tree),
            "fresh store: project must be untrusted"
        );

        // Trust the project.
        trust_project(&proj, &tree).expect("trust_project must not fail");
        assert!(
            is_project_trusted(&proj, &tree),
            "after trust_project: project must be trusted"
        );

        // After trust: same config yields empty blocked.
        let part_after = partition_by_trust(vec![project_cfg], &proj, &tree);
        assert!(
            part_after.blocked.is_empty(),
            "trusted project: blocked must be empty"
        );
        assert_eq!(part_after.allowed.len(), 1);

        // Cleanup env so other serial tests see a clean state.
    }

    #[test]
    fn real_empty_terminal_snapshot_clears_the_conversation() {
        // Seed the buffer with a cold-summary synthetic (kernel encoding) + a real
        // user message; an empty authoritative terminal must wipe BOTH — inline cold
        // summaries are just messages now, so nothing survives an empty snapshot.
        let mut cold = Message::user(format!(
            "{}stale summary",
            atomcode_kernel::message::LEGACY_COLD_SUMMARY_PREFIX
        ));
        cold.synthetic = true;
        cold.internal_origin =
            Some(atomcode_kernel::message::LEGACY_COLD_SUMMARY_ORIGIN.to_string());
        let mut buffer = vec![cold, Message::user("cancelled prompt")];

        install_authoritative_terminal_snapshot(&mut buffer, SessionSnapshot::new(Vec::new()), &[]);

        assert!(buffer.is_empty());
        assert!(atomcode_kernel::message::cold_summaries_from_messages(&buffer).is_empty());
    }

    /// The webui `/live/mode` body + `mode`/`snapshot` SSE events serialize the
    /// mode as lowercase `build`/`accept_edits`/`bypass`/`plan`. The frontend `ApprovalMode`
    /// union depends on these EXACT strings — lock the wire contract.
    #[test]
    fn approval_mode_wire_strings_are_lowercase() {
        let cases = [
            (ApprovalMode::Build, "build"),
            (ApprovalMode::AcceptEdits, "accept_edits"),
            (ApprovalMode::Plan, "plan"),
            (ApprovalMode::Auto, "bypass"),
        ];
        for (mode, wire) in cases {
            // Serialize (used by Snapshot.mode + ModeChanged broadcast).
            assert_eq!(serde_json::to_value(mode).unwrap(), serde_json::json!(wire));
            // Deserialize (the `/live/mode` request body → LiveModeReq.mode).
            let back: ApprovalMode = serde_json::from_value(serde_json::json!(wire)).unwrap();
            assert_eq!(back, mode);
        }
        // Default is Build (the safe interactive-approval mode).
        assert_eq!(ApprovalMode::default(), ApprovalMode::Build);
    }

    #[test]
    fn fallback_approval_is_closed_for_prompt_required_modes() {
        for mode in [
            ApprovalMode::Build,
            ApprovalMode::Auto,
            ApprovalMode::Plan,
            ApprovalMode::AcceptEdits,
        ] {
            assert!(matches!(
                fallback_approval_decision(mode, true),
                PermissionDecision::Deny
            ));
        }
        assert!(matches!(
            fallback_approval_decision(ApprovalMode::Plan, false),
            PermissionDecision::Deny
        ));
        assert!(matches!(
            fallback_approval_decision(ApprovalMode::AcceptEdits, false),
            PermissionDecision::Deny
        ));
        assert!(matches!(
            fallback_approval_decision(ApprovalMode::Build, false),
            PermissionDecision::AllowOnce
        ));
        assert!(matches!(
            fallback_approval_decision(ApprovalMode::Auto, false),
            PermissionDecision::AllowOnce
        ));
    }

    #[test]
    fn native_runtime_mode_preserves_all_approval_modes() {
        let cases = [
            (ApprovalMode::Build, atomcode_coding::RuntimeMode::Build),
            (
                ApprovalMode::AcceptEdits,
                atomcode_coding::RuntimeMode::AcceptEdits,
            ),
            (ApprovalMode::Auto, atomcode_coding::RuntimeMode::Auto),
            (ApprovalMode::Plan, atomcode_coding::RuntimeMode::Plan),
        ];

        for (approval_mode, runtime_mode) in cases {
            assert_eq!(native_runtime_mode(approval_mode), runtime_mode);
        }
    }

    #[tokio::test]
    async fn mode_request_applies_plan_after_joining_a_stream_started_in_build() {
        use crate::live_hub::HubError;
        use atomcode_coding::RuntimeMode;
        let mode = std::cell::Cell::new(None);
        set_mode_or_start(
            || async {
                mode.get().ok_or(HubError::Unbound)?;
                mode.set(Some(RuntimeMode::Plan));
                Ok(())
            },
            async {
                // The stream won the startup lock before ensure could start Plan.
                assert_eq!(mode.get(), None);
                mode.set(Some(RuntimeMode::Build));
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(mode.get(), Some(RuntimeMode::Plan));
    }

    #[tokio::test]
    async fn approval_mode_get_returns_current_runtime_mode() {
        let _mode_guard = ScopedApprovalModeForTest::new();
        live_set_mode(ApprovalMode::Auto);

        let response = approval_mode_get(axum::extract::Query(ApprovalModeQuery {
            session_id: None,
            independent: false,
        }))
        .await
        .into_response();
        assert_eq!(response.status().as_u16(), 200);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read response body");
        let value: serde_json::Value =
            serde_json::from_slice(&body).expect("approval mode response json");

        assert_eq!(value, serde_json::json!({ "ok": true, "mode": "bypass" }));
    }

    /// Regression guard (2nd occurrence — see the `never eprintln` note near the
    /// top of this file). Under `/webui` the live path runs IN the TUI
    /// process, so a console print writes straight to the shared terminal and
    /// corrupts the TUI — a stray native-runtime startup diagnostic
    /// landed on the input line when a dir switch during sync spun up the live
    /// stack. Every diagnostic in this file must use the file-sink `ctrace!`.
    ///
    /// This scans our own source for the print-macro family (`print!` / `println!`
    /// / `eprint!` / `eprintln!`) plus `dbg!`, which cover the realistic
    /// regressions. It does NOT catch raw handle writes (`write!(io::stdout(), …)`)
    /// — those are left to the module-level `#![deny(clippy::print_stdout, …)]`
    /// and review, since a `stdout(`/`stderr(` substring scan false-positives on
    /// `Command::stdout(Stdio::…)` and friends. Backstop, not a proof.
    #[test]
    fn no_console_prints_in_live_path() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/live_api.rs"))
            .expect("read live_api.rs source");
        // Needles built at runtime so this test body doesn't match itself. The
        // "println" needle also catches the eprintln variant (it ends the same
        // way); the "print" needle catches the eprint variant; "dbg" catches the
        // one-keystroke debug print that writes to stderr.
        let needles = [
            format!("{}{}", "println", "!("),
            format!("{}{}", "print", "!("),
            format!("{}{}", "dbg", "!("),
        ];
        for (i, line) in src.lines().enumerate() {
            if let Some(hit) = needles.iter().find(|n| line.contains(n.as_str())) {
                panic!(
                    "console print (`{}`) at live_api.rs:{} — use ctrace! (file sink), \
                     never a console print: the /webui live path runs in the TUI process \
                     and any stdout/stderr write here corrupts the terminal. Line: {}",
                    hit,
                    i + 1,
                    line.trim(),
                );
            }
        }
    }

    // 回归：/live/message 必须解析显式 provider，但不接受 per-message mode 覆盖。
    #[test]
    fn live_message_parses_optional_provider() {
        // 带 provider 的请求体被解析。
        // `approval_mode` is deliberately ignored here: live approval mode is
        // global runtime state changed only through /approval_mode or /live/mode,
        // not a per-message override.
        let req: LiveMessageReq =
            serde_json::from_str(r#"{"message":"hi","provider":"openai","approval_mode":"plan"}"#)
                .unwrap();
        assert_eq!(req.provider.as_deref(), Some("openai"));

        // 不带 provider 的请求体默认 None。
        let req2: LiveMessageReq = serde_json::from_str(r#"{"message":"hi"}"#).unwrap();
        assert_eq!(req2.provider, None);
    }

    fn live_provider_config() -> Config {
        let mut config = Config::default();
        config.providers.insert(
            "test".into(),
            serde_json::from_value(serde_json::json!({
                "type": "openai", "model": "model", "base_url": "https://example.invalid/v1"
            }))
            .unwrap(),
        );
        config
    }

    #[test]
    fn implicit_live_selection_is_checked_against_saved_config() {
        let mut config = live_provider_config();
        let (_, before) = configured_message_provider(&config, "test", None).unwrap();
        config.providers.get_mut("test").unwrap().api_key = Some("replacement-secret".into());
        let (name, after) = configured_message_provider(&config, "test", None).unwrap();
        assert_eq!(name, "test");
        assert!(provider_reload_required("test", &before, &name, &after));
        assert!(!after.contains("replacement-secret"));
    }

    #[test]
    fn deleting_and_recreating_a_provider_requires_explicit_selection() {
        let mut config = live_provider_config();
        let provider = config.providers.remove("test").unwrap();
        config.providers.insert("ofox-anthropic".into(), provider);
        for requested in [None, Some("test")] {
            let error = configured_message_provider(&config, "test", requested).unwrap_err();
            assert!(error.contains("test") && error.contains("Select an available model"));
        }
        assert_eq!(
            configured_message_provider(&config, "test", Some("ofox-anthropic"))
                .unwrap()
                .0,
            "ofox-anthropic"
        );
    }

    #[test]
    fn unchanged_live_selection_does_not_require_reassembly() {
        let config = live_provider_config();
        let fingerprint = configured_live_fingerprint(&config, "test").unwrap();
        let (name, current) = configured_message_provider(&config, "test", None).unwrap();
        assert!(!provider_reload_required(
            "test",
            &fingerprint,
            &name,
            &current
        ));
    }

    #[test]
    fn live_message_reloads_only_when_the_runtime_provider_identity_changes() {
        assert!(!provider_reload_required(
            "ds-gf",
            "fingerprint-a",
            "ds-gf",
            "fingerprint-a",
        ));
        assert!(provider_reload_required(
            "ds-gf",
            "fingerprint-a",
            "ds-gf",
            "fingerprint-b",
        ));
        assert!(provider_reload_required(
            "ds-gf",
            "fingerprint-a",
            "other",
            "fingerprint-a",
        ));
    }

    #[test]
    #[serial_test::serial]
    fn live_working_dir_updates_daemon_project_view() {
        let dir_a = std::path::PathBuf::from("/tmp/atomcode-test-a");
        let dir_b = std::path::PathBuf::from("/tmp/atomcode-test-b");

        // Initialize DAEMON_PROJECT with a test ProjectStateStore.
        let project_state = crate::ProjectState {
            working_dir: dir_a.clone(),
            previous_dir: None,
            recent_dirs: vec![dir_a.clone()],
            name: "test-a".to_string(),
        };
        let project_store = Arc::new(tokio::sync::RwLock::new(project_state));
        *crate::DAEMON_PROJECT.lock().unwrap() = Some(project_store.clone());

        live_set_working_dir(dir_b.clone());

        {
            let project = project_store.blocking_read();
            assert_eq!(project.working_dir, dir_b);
            assert_eq!(project.previous_dir.as_ref(), Some(&dir_a));
            assert_eq!(project.name, "atomcode-test-b");
            assert_eq!(project.recent_dirs, vec![dir_b.clone(), dir_a.clone()]);
        }

        *crate::DAEMON_PROJECT.lock().unwrap() = None;
    }

    // 回归：无图时视觉预处理是直通的——caption 原样返回，不触碰 config/网络。
    // （有图的 VL 流式路径覆盖在 atomcode_coding::vision::run_vl_caption 的单测里。）
    #[tokio::test]
    async fn preprocess_live_caption_is_passthrough_without_images() {
        // Disabled telemetry + throwaway dir: empty images short-circuit BEFORE
        // any provider build, so neither is exercised — just needed to type-check.
        let telemetry = atomcode_telemetry::Telemetry::init(
            atomcode_telemetry::config::ResolvedConfig {
                state: atomcode_telemetry::config::TelemetryState::Disabled("test"),
                endpoint: String::new(),
                atomcode_dir: std::env::temp_dir(),
            },
            "test".into(),
        );
        let out = preprocess_live_caption(
            "看下这个图片",
            &[],
            None,
            None,
            &std::env::temp_dir(),
            telemetry,
        )
        .await;
        assert_eq!(out.unwrap(), "看下这个图片");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn caption_rejects_unavailable_vision_before_submitting_a_marker() {
        let telemetry = atomcode_telemetry::Telemetry::init(
            atomcode_telemetry::config::ResolvedConfig {
                state: atomcode_telemetry::config::TelemetryState::Disabled("test"),
                endpoint: String::new(),
                atomcode_dir: std::env::temp_dir(),
            },
            "test".into(),
        );
        let mut config = Config::with_default_provider("text");
        let images = [ImageContent {
            media_type: "image/png".into(),
            data: "AAAA".into(),
        }];
        for selection in [None, Some("missing".to_owned())] {
            config.vision_preprocessor_provider = selection;
            let caption = |vision| {
                preprocess_image_caption(
                    &config,
                    vision,
                    Path::new("."),
                    telemetry.clone(),
                    None,
                    "read",
                    &images,
                )
            };
            assert!(caption(false)
                .await
                .unwrap_err()
                .to_string()
                .starts_with(IMAGE_REJECTED));
            assert_eq!(caption(true).await.unwrap(), "read");
        }
    }

    #[test]
    fn live_runtime_config_parks_interactive_requests_without_timeout() {
        let telemetry = atomcode_telemetry::Telemetry::init(
            atomcode_telemetry::config::ResolvedConfig {
                state: atomcode_telemetry::config::TelemetryState::Disabled("test"),
                endpoint: String::new(),
                atomcode_dir: std::env::temp_dir(),
            },
            "test".into(),
        );
        let mut config = atomcode_config::Config::default();
        config.coding.auto_review = false;
        config.coding.architecture_topology = true;
        config.coding.project_check_hint = true;
        config.permissions.default_mode = Some(atomcode_config::config::DefaultExecutionMode::Plan);
        let runtime = live_runtime_config(
            &config,
            "missing-test-provider",
            &std::env::temp_dir(),
            telemetry,
        );
        assert!(runtime.interactive);
        assert!(
            runtime.agent_config().background_wakeups,
            "the live page shows a turn a background completion starts"
        );
        assert!(runtime.agent_config().architecture_topology);
        assert!(runtime.agent_config().project_check_hint);
        assert_eq!(
            runtime.agent_config().auto_review,
            atomcode_coding::config::resolve_auto_review(
                false,
                std::env::var("ATOMCODE_AUTO_REVIEW").ok().as_deref()
            )
        );
        assert_eq!(
            runtime.agent_config().initial_mode,
            atomcode_coding::RuntimeMode::Plan
        );
        assert_eq!(
            crate::kernel_runtime::coding_config_from_runtime(&runtime).request_timeout,
            None
        );
    }

    #[tokio::test]
    async fn chat_user_input_wait_degrades_to_null_at_driver_timeout() {
        let (_tx, rx) = tokio::sync::oneshot::channel();
        let value =
            await_chat_user_input_response(rx, Some(std::time::Duration::from_millis(1))).await;
        assert!(value.is_null());
    }

    #[tokio::test]
    async fn chat_user_input_wait_returns_the_correlated_answer() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(serde_json::json!({ "selected": ["Blue"] }))
            .unwrap();
        let value =
            await_chat_user_input_response(rx, Some(std::time::Duration::from_secs(1))).await;
        assert_eq!(value["selected"][0], "Blue");
    }

    #[tokio::test]
    async fn chat_user_input_wait_degrades_to_null_when_the_answer_sender_is_dropped() {
        let (tx, rx) = tokio::sync::oneshot::channel::<serde_json::Value>();
        drop(tx);
        let value = await_chat_user_input_response(rx, None).await;
        assert!(value.is_null());
    }

    // The sender stays alive: only the bounded fallback timeout can resolve
    // the wait, exercised against tokio's auto-advancing paused clock.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn chat_user_input_wait_degrades_to_null_after_fallback_timeout() {
        let (_tx, rx) = tokio::sync::oneshot::channel::<serde_json::Value>();
        let value = await_chat_user_input_response(rx, None).await;
        assert!(value.is_null());
    }

    #[test]
    fn restore_images_from_turn_base_preserves_history_user_display_payload() {
        let original_user = Message::user_with_images("识别图片内容", vec![img("aW1hZ2U=")]);
        let final_user =
            Message::user("识别图片内容\n\n[图片内容（由 vl-provider 识别）]\n一张图片");

        let messages = restore_images_from_turn_base(vec![final_user], &[original_user]);

        assert_eq!(messages[0].text, "识别图片内容");
        assert_eq!(messages[0].images.len(), 1);
        assert_eq!(messages[0].images[0].data, "aW1hZ2U=");
    }

    #[test]
    fn restore_images_from_turn_base_matches_user_turns_when_final_snapshot_has_system_prefix() {
        let original_user = Message::user_with_images("分析", vec![img("aW1hZ2U=")]);
        let final_messages = vec![
            Message::system("session context"),
            Message::system("memory"),
            Message::user("分析\n\n[图片内容（由 vl-provider 识别）]\n一张图片"),
            Message::assistant("done", Vec::new()),
        ];

        let messages = restore_images_from_turn_base(final_messages, &[original_user]);

        assert_eq!(messages[2].text, "分析");
        assert_eq!(messages[2].images.len(), 1);
        assert_eq!(messages[2].images[0].data, "aW1hZ2U=");
    }

    #[test]
    fn restore_images_from_turn_base_keeps_user_turn_ordinal_with_prior_text_user() {
        let prior_user = Message::user("上一轮问题");
        let image_user = Message::user_with_images("分析", vec![img("aW1hZ2U=")]);
        let final_messages = vec![
            Message::system("session context"),
            Message::user("上一轮问题"),
            Message::assistant("上一轮回答", Vec::new()),
            Message::user("分析\n\n[图片内容（由 vl-provider 识别）]\n一张图片"),
            Message::assistant("done", Vec::new()),
        ];

        let messages = restore_images_from_turn_base(final_messages, &[prior_user, image_user]);

        // The prior text-only user turn stays untouched (no images restored onto it).
        assert_eq!(messages[1].text, "上一轮问题");
        assert!(messages[1].images.is_empty());
        assert_eq!(messages[3].text, "分析");
        assert_eq!(messages[3].images.len(), 1);
        assert_eq!(messages[3].images[0].data, "aW1hZ2U=");
    }

    #[test]
    fn restore_images_from_turn_base_ignores_synthetic_user_ordinals() {
        let image_user = Message::user_with_images("分析图片", vec![img("aW1hZ2U=")]);
        let final_messages = vec![
            Message::synthetic_user("[Auto-read from error: src/main.rs]\nfn main() {}"),
            Message::user("分析图片\n\n[图片内容（由 vl-provider 识别）]\n一张图片"),
            Message::assistant("done", Vec::new()),
        ];

        let messages = restore_images_from_turn_base(
            final_messages,
            &[
                Message::synthetic_user("[Auto-read from error: src/main.rs]"),
                image_user,
            ],
        );

        // The synthetic user is skipped (not counted as a real user ordinal), so
        // its text is untouched and it never receives restored images.
        assert!(messages[0].synthetic);
        assert!(messages[0].text.contains("Auto-read"));
        assert!(messages[0].images.is_empty());
        assert_eq!(messages[1].text, "分析图片");
        assert_eq!(messages[1].images.len(), 1);
        assert_eq!(messages[1].images[0].data, "aW1hZ2U=");
    }

    #[test]
    fn native_live_projector_preserves_rate_limit_fields() {
        let mut projector = NativeLiveWireProjector::default();
        let wire = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::Agent(atomcode_kernel::event::AgentEvent::RateLimited {
                    reset_at_display: "18:09".into(),
                    reset_label: "5h".into(),
                    secs_until_reset: Some(7200),
                    auto_resuming: false,
                    server_message: Some("provider quota exhausted".into()),
                }),
            ))
            .expect("rate limit must reach the live wire");
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "rate_limited");
        assert_eq!(json["reset_at_display"], "18:09");
        assert_eq!(json["reset_label"], "5h");
        assert_eq!(json["secs_until_reset"], 7200);
        assert_eq!(json["server_message"], "provider quota exhausted");
    }

    #[test]
    fn native_live_projector_preserves_policy_recovery_contract() {
        let mut projector = NativeLiveWireProjector::default();
        let wire = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::Agent(atomcode_kernel::event::AgentEvent::PolicyIntervention {
                    intervention:
                        atomcode_kernel::event::PolicyIntervention::credential_shell_blocked(),
                }),
            ))
            .expect("policy intervention must reach the live wire");
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "policy_intervention");
        assert_eq!(json["code"], "credential_shell_blocked");
        assert_eq!(json["actions"].as_array().map(Vec::len), Some(4));
        assert!(!json.to_string().contains("WECOM_WEBHOOK_URL"));
    }

    #[test]
    fn native_live_projector_exposes_policy_resolution() {
        let mut projector = NativeLiveWireProjector::default();
        let wire = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::PolicyInterventionResolved {
                    intervention_id: 42,
                    action: atomcode_kernel::event::PolicyRecoveryAction::SkipStep,
                },
            ))
            .expect("policy resolution must reach every live client");
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "policy_intervention_resolved");
        assert_eq!(json["intervention_id"], 42);
        assert_eq!(json["action"], "skip_step");
    }

    #[test]
    fn native_live_projector_preserves_the_authoritative_stop_reason() {
        for (reason, expected) in [
            (atomcode_kernel::event::StopReason::MaxRounds, "max_rounds"),
            (
                atomcode_kernel::event::StopReason::RepeatLoop,
                "repeat_loop",
            ),
            (
                atomcode_kernel::event::StopReason::ToolLoopDetected,
                "tool_loop_detected",
            ),
        ] {
            let mut projector = NativeLiveWireProjector::default();
            let wire = projector
                .project(crate::live_hub::LiveViewEvent::Runtime(
                    CodingRuntimeEvent::TurnFinished(atomcode_coding::TurnCompletion::Completed {
                        turn_id: 7,
                        reason,
                        snapshot: std::sync::Arc::new(
                            atomcode_kernel::message::SessionSnapshot::new(Vec::new()),
                        ),
                        stats: atomcode_coding::RuntimeTurnStats::default(),
                    }),
                ))
                .expect("turn terminal must reach the live wire");
            let json = serde_json::to_value(wire).unwrap();
            assert_eq!(json["type"], "state");
            assert_eq!(json["running"], false);
            assert_eq!(json["stop_reason"], expected);
            assert!(json.get("message").is_none());
        }
    }

    #[test]
    fn native_live_projector_projects_runtime_stop_as_authoritative_state() {
        let mut projector = NativeLiveWireProjector::default();
        projector
            .tools
            .insert("call-1".into(), ("bash".into(), std::time::Instant::now()));
        let wire = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::RuntimeStopped(atomcode_coding::RuntimeExit {
                    reason: atomcode_coding::RuntimeExitReason::OwnerStopped,
                    forced: false,
                }),
            ))
            .expect("runtime stop must reach the live wire");
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "state");
        assert_eq!(json["running"], false);
        assert_eq!(json["stop_reason"], "runtime_stopped");
        assert!(json["message"].as_str().is_some_and(|m| !m.is_empty()));
        assert!(projector.tools.is_empty());
    }

    #[test]
    fn native_live_projector_prioritizes_snapshot_failure_over_inner_stop_reason() {
        let mut projector = NativeLiveWireProjector::default();
        let wire = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::TurnFinished(
                    atomcode_coding::TurnCompletion::SnapshotUnavailable {
                        turn_id: 7,
                        reason: atomcode_kernel::event::StopReason::Stopped,
                        error: atomcode_coding::RuntimeSnapshotError {
                            message: "snapshot failed".into(),
                        },
                        stats: atomcode_coding::RuntimeTurnStats::default(),
                    },
                ),
            ))
            .expect("snapshot failure must reach the live wire");
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "state");
        assert_eq!(json["running"], false);
        assert_eq!(json["stop_reason"], "snapshot_unavailable");
        assert_eq!(json["message"], "snapshot failed");
    }

    #[test]
    fn native_live_projector_exposes_only_typed_user_input_requests() {
        use atomcode_capabilities::tools::request_user_input::REQUEST_USER_INPUT_KIND;

        let mut projector = NativeLiveWireProjector::default();
        let request = atomcode_coding::RuntimeRequest {
            id: 42,
            kind: REQUEST_USER_INPUT_KIND.into(),
            payload: serde_json::json!({
                "goal_question_pending": true,
                "header": "Pick one",
                "question": "Red or blue?",
                "mode": "single",
                "options": [{ "label": "Red" }, { "label": "Blue" }]
            }),
        };
        let wire = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::Request(request),
            ))
            .expect("typed request must reach the live wire");
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "user_input_request");
        assert_eq!(json["request_id"], 42);
        assert_eq!(json["goal_question_pending"], true);
        assert_eq!(json["mode"], "single");
        assert_eq!(json["options"][0]["label"], "Red");

        let unknown = atomcode_coding::RuntimeRequest {
            id: 43,
            kind: "unknown_future_kind".into(),
            payload: serde_json::Value::Null,
        };
        assert!(projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::Request(unknown),
            ))
            .is_none());

        let resolved = projector
            .project(crate::live_hub::LiveViewEvent::RequestResolved {
                request_id: 42,
                kind: REQUEST_USER_INPUT_KIND.into(),
            })
            .expect("typed request terminal must reach the live wire");
        assert_eq!(
            serde_json::to_string(&resolved).unwrap(),
            r#"{"type":"user_input_resolved","request_id":42}"#
        );
        assert!(projector
            .project(crate::live_hub::LiveViewEvent::RequestResolved {
                request_id: 43,
                kind: "unknown_future_kind".into(),
            })
            .is_none());
    }

    #[test]
    fn automatic_retries_are_diagnostics_instead_of_warnings() {
        let mut projector = NativeLiveWireProjector::default();
        let wire = projector.project(crate::live_hub::LiveViewEvent::Runtime(
            atomcode_coding::CodingRuntimeEvent::Agent(
                atomcode_kernel::event::AgentEvent::ProviderRetry {
                    attempt: 1,
                    max_attempts: 5,
                    backoff_secs: 3,
                    reason: "timeout".into(),
                },
            ),
        ));
        let wire = wire.unwrap();
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "provider_retry");
        assert!(json["message"].as_str().unwrap().contains("timeout"));
    }

    #[test]
    fn native_live_projector_exposes_exact_steered_inputs() {
        let mut projector = NativeLiveWireProjector::default();
        let wire = projector
            .project(crate::live_hub::LiveViewEvent::Steered {
                count: 1,
                inputs: vec![atomcode_kernel::event::SteeredInput {
                    text: "use the smaller fix".into(),
                    images: Vec::new(),
                }],
                client_input_ids: vec![Some("web-1".into())],
            })
            .expect("steer acknowledgement must reach the live wire");
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "steered");
        assert_eq!(json["count"], 1);
        assert_eq!(json["inputs"][0]["text"], "use the smaller fix");
        assert_eq!(json["inputs"][0]["images"], serde_json::json!([]));
        assert_eq!(json["client_input_ids"][0], "web-1");
    }

    #[test]
    fn native_live_projector_keeps_warning_and_tool_progress_distinct() {
        let mut projector = NativeLiveWireProjector::default();
        let warning = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::Agent(atomcode_kernel::event::AgentEvent::Warning(
                    "conversation compacted".into(),
                )),
            ))
            .expect("warning must reach the live wire");
        assert_eq!(
            serde_json::to_string(&warning).unwrap(),
            r#"{"type":"warning","message":"conversation compacted"}"#
        );

        let progress = projector
            .project(crate::live_hub::LiveViewEvent::Runtime(
                CodingRuntimeEvent::Agent(atomcode_kernel::event::AgentEvent::ToolProgress {
                    call_id: "c1".into(),
                    message: "explore#4 · grep unwrap".into(),
                }),
            ))
            .expect("tool progress must reach the live wire");
        let json = serde_json::to_value(progress).unwrap();
        assert_eq!(json["type"], "tool_progress");
        assert_eq!(json["id"], "c1");
    }

    #[test]
    fn committed_compaction_event_exposes_exact_kernel_snapshot_messages() {
        use atomcode_coding::runtime::{CompactionCompletion, CompactionOutcome};
        use atomcode_kernel::message::{CompactTrigger, Message, SessionSnapshot};

        let mut kernel_message = Message::user("after compact");
        kernel_message.synthetic = true;
        let event = CodingRuntimeEvent::CompactionFinished {
            completion: CompactionCompletion::Completed(CompactionOutcome {
                diagnostic: None,
                trigger: CompactTrigger::Manual { focus: None },
                epoch: 1,
                removed_messages: 2,
                bytes_before: 100,
                bytes_after: 50,
                committed: true,
                estimated_tokens_before: 25,
                estimated_tokens_after: 12,
                committed_snapshot: Some(std::sync::Arc::new(SessionSnapshot::new(vec![
                    kernel_message,
                ]))),
            }),
        };

        let snapshot = committed_compaction_snapshot(&event)
            .expect("valid completion")
            .expect("committed snapshot");
        assert_eq!(snapshot.messages.len(), 1);
        assert!(snapshot.messages[0].synthetic);
        assert_eq!(snapshot.messages[0].text, "after compact");
        // Cold summaries live inline as synthetic messages; none tagged here.
        assert!(
            atomcode_kernel::message::cold_summaries_from_messages(&snapshot.messages).is_empty()
        );
    }

    #[test]
    fn prepare_catalog_session_resume_any_project_locates_session_in_another_bucket() {
        use atomcode_capabilities::session::{SessionManager, SessionMeta};
        use atomcode_kernel::message::SessionSnapshot;

        let root = tempfile::tempdir().unwrap();
        let proj1_dir = root.path().join("proj1");
        let proj2_dir = root.path().join("proj2");
        std::fs::create_dir_all(&proj1_dir).unwrap();
        std::fs::create_dir_all(&proj2_dir).unwrap();

        let bucket1 = SessionManager::project_hash(
            &proj1_dir,
            &atomcode_coding::config::product_dirs_from_env(),
        );
        let bucket2 = SessionManager::project_hash(
            &proj2_dir,
            &atomcode_coding::config::product_dirs_from_env(),
        );

        let mgr2 = SessionManager::with_root(root.path().join(&bucket2));
        let lease2 = mgr2.acquire_lease("session-in-proj2").unwrap();
        let mut meta2 = SessionMeta::new("session-in-proj2", proj2_dir.to_string_lossy(), 1000);
        meta2.owner = atomcode_capabilities::session::StorageOwner::Native;
        let snap2 = SessionSnapshot::new(vec![]);
        let pres2 = atomcode_capabilities::session::PresentationFile::default();
        mgr2.commit_native_import(&lease2, Some(&snap2), Some(&pres2), &meta2)
            .unwrap();
        drop(lease2);

        // Searching explicitly in proj1 bucket fails
        let res1 = crate::legacy_convert::prepare_catalog_session_resume_in_project_root(
            root.path(),
            &bucket1,
            "session-in-proj2",
            false,
        )
        .unwrap();
        assert!(res1.is_none());

        // Searching across any project finds it in proj2 bucket
        let res2 = crate::legacy_convert::prepare_catalog_session_resume_any_project_in_root(
            root.path(),
            "session-in-proj2",
            false,
        )
        .unwrap();
        assert!(res2.is_some());
        let prepared = res2.unwrap();
        assert_eq!(prepared.project_bucket, bucket2);
        assert_eq!(prepared.meta.working_dir, proj2_dir.to_string_lossy());
    }
}

/// Explicit user upload. Raw bytes bypass model output and command-line argv.
pub(crate) async fn live_import_patch(
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    bytes: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Some(session) = query.get("session_id").filter(|s| !s.is_empty()) else {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({"error":t(Msg::WebSessionIdRequired)})),
        )
            .into_response();
    };
    match crate::native_live::import_patch(session.clone(), bytes.to_vec()).await {
        Ok(reference) => (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({"reference":reference})),
        )
            .into_response(),
        Err(error) => (
            axum::http::StatusCode::CONFLICT,
            axum::Json(serde_json::json!({"error":error.to_string(),"code":error.code()})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod patch_upload_tests {
    use super::live_import_patch;
    use axum::{
        body::Body,
        extract::DefaultBodyLimit,
        http::{Request, StatusCode},
        routing::post,
        Router,
    };
    use tower::ServiceExt;
    #[tokio::test]
    async fn patch_upload_requires_session_and_bounds_raw_body_before_dispatch() {
        let app = Router::new().route(
            "/live/patch",
            post(live_import_patch).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        );
        let missing = app
            .clone()
            .oneshot(
                Request::post("/live/patch")
                    .body(Body::from("patch"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
        let large = app
            .oneshot(
                Request::post("/live/patch?session_id=unused")
                    .body(Body::from(vec![b'x'; 8 * 1024 * 1024 + 1]))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PluginCommandTarget {
    #[default]
    Live,
    Chat,
}

#[derive(serde::Deserialize)]
pub(crate) struct PluginCommandQuery {
    session_id: String,
    menu_id: Option<String>,
    #[serde(default)]
    target: PluginCommandTarget,
}

impl PluginCommandTarget {
    async fn resolve(
        &self,
        state: &AppState,
        session: &str,
    ) -> Result<
        (
            atomcode_coding::RuntimeGeneration,
            atomcode_coding::CodingRuntimeHandle,
        ),
        crate::live_hub::HubError,
    > {
        match self {
            Self::Live => crate::native_live::plugin_command_target(session),
            Self::Chat => state
                .active_chats
                .plugin_command_target(session)
                .await
                .ok_or(crate::live_hub::HubError::RuntimeUnavailable),
        }
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct PluginCommandRequest {
    #[serde(default, rename = "submittedAttachments")]
    attachments: Vec<atomcode_coding::CommandAttachment>,
    #[serde(default)]
    receipt: bool,
    #[serde(default)]
    interactive: bool,
    menu_id: Option<String>,
    #[serde(default)]
    target: PluginCommandTarget,
    session_id: String,
    name: String,
    instance: String,
    args: String,
}

impl PluginCommandRequest {
    async fn run_text(
        self,
        handle: &atomcode_coding::CodingRuntimeHandle,
        generation: atomcode_coding::RuntimeGeneration,
    ) -> Result<String, atomcode_coding::RuntimeError> {
        if self.attachments.is_empty() {
            return handle
                .run_plugin_command(
                    self.session_id,
                    generation,
                    &self.name,
                    &self.instance,
                    &self.args,
                )
                .await;
        }
        handle
            .run_plugin_command_with_receipt(
                self.session_id,
                generation,
                &self.name,
                &self.instance,
                &self.args,
                &self.attachments,
            )
            .await?
            .into_text()
            .map_err(atomcode_coding::RuntimeError::CommandRefused)
    }
}

pub(crate) fn plugin_command_error(error: impl std::fmt::Display) -> axum::response::Response {
    use axum::response::IntoResponse;
    (
        axum::http::StatusCode::CONFLICT,
        Json(serde_json::json!({"error":error.to_string()})),
    )
        .into_response()
}

pub(crate) async fn list_plugin_commands(
    State(state): State<AppState>,
    axum::extract::Query(req): axum::extract::Query<PluginCommandQuery>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let target = match (&req.target, &req.menu_id) {
        (PluginCommandTarget::Chat, Some(id)) => state
            .active_chats
            .menu_command_target(&req.session_id, id)
            .await
            .ok_or(crate::live_hub::HubError::RuntimeUnavailable),
        (PluginCommandTarget::Live, Some(_)) => return plugin_command_error("wrong menu target"),
        (_, None) => req.target.resolve(&state, &req.session_id).await,
    };
    let (generation, handle) = match target {
        Ok(target) => target,
        Err(error) => return plugin_command_error(error),
    };
    match handle.plugin_commands(req.session_id, generation).await {
        Ok(commands) => Json(commands).into_response(),
        Err(error) => plugin_command_error(error),
    }
}

pub(crate) async fn run_plugin_command(
    State(state): State<AppState>,
    Extension(client_mode): Extension<atomcode_telemetry::SessionMode>,
    Json(req): Json<PluginCommandRequest>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if req.interactive
        && (req.receipt
            || !matches!(req.target, PluginCommandTarget::Chat)
            || req.menu_id.is_none()
            || !crate::client_interactive_permission(
                client_mode,
                state.enforce_token,
                &state.bind_host,
            ))
    {
        return plugin_command_error("interactive command unavailable");
    }
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let interaction = req
        .interactive
        .then(|| crate::command_menu::Interaction::new(tx.clone()));
    let menu = if let Some(id) = &req.menu_id {
        if !matches!(req.target, PluginCommandTarget::Chat) {
            return plugin_command_error("wrong menu target");
        }
        match state
            .active_chats
            .claim_menu(&req.session_id, id, interaction)
            .await
        {
            Some((generation, handle, cancel)) => Some((generation, handle, cancel.drop_guard())),
            None => return plugin_command_error("command menu expired"),
        }
    } else {
        None
    };
    let (generation, handle) = if let Some((generation, handle, _)) = &menu {
        (*generation, handle.clone())
    } else {
        match req.target.resolve(&state, &req.session_id).await {
            Ok(target) => target,
            Err(error) => return plugin_command_error(error),
        }
    };
    if req.interactive {
        let cancel = menu.unwrap().2.disarm();
        let guard = cancel.clone().drop_guard();
        tokio::spawn(async move {
            let event = tokio::select! {
                biased;
                _ = cancel.cancelled() => serde_json::json!({"type":"error","error":"command cancelled"}),
                result = req.run_text(&handle, generation) => match result {
                    Ok(text) => serde_json::json!({"type":"result","text":text}),
                    Err(error) => serde_json::json!({"type":"error","error":error.to_string()}),
                }
            };
            cancel.cancel();
            let _ = tx.send(event);
        });
        let stream = futures::stream::unfold(Some((rx, guard)), |state| async move {
            let (mut rx, guard) = state?;
            let value = rx.recv().await?;
            let terminal = matches!(value["type"].as_str(), Some("result" | "error"));
            let event = Event::default().data(value.to_string());
            Some((
                Ok::<_, std::convert::Infallible>(event),
                (!terminal).then_some((rx, guard)),
            ))
        });
        return Sse::new(stream)
            .keep_alive(KeepAlive::default())
            .into_response();
    }
    if req.receipt {
        return match handle
            .run_plugin_command_with_receipt(
                req.session_id,
                generation,
                &req.name,
                &req.instance,
                &req.args,
                &req.attachments,
            )
            .await
        {
            Ok(execution) => Json(execution).into_response(),
            Err(error) => plugin_command_error(error),
        };
    }
    match req.run_text(&handle, generation).await {
        Ok(text) => Json(serde_json::json!({"text":text})).into_response(),
        Err(error) => plugin_command_error(error),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct TaskSpecsReq {
    session_id: String,
    args: String,
}
/// User-only operation, authenticated by the existing live API middleware.
pub(crate) async fn live_task_specs(Json(req): Json<TaskSpecsReq>) -> axum::response::Response {
    use axum::response::IntoResponse;
    match crate::native_live::task_specs(req.session_id, req.args).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({"error":error.to_string(),"code":error.code()})),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct PersonaReq {
    session_id: String,
}

pub(crate) async fn live_persona(Json(req): Json<PersonaReq>) -> axum::response::Response {
    use axum::response::IntoResponse;
    match crate::native_live::persona(req.session_id).await {
        Ok(persona) => Json(serde_json::json!({"persona":persona})).into_response(),
        Err(error) => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({"error":error.to_string(),"code":error.code()})),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct FollowUpReq {
    session_id: String,
    args: String,
}

pub(crate) async fn live_follow_up(Json(req): Json<FollowUpReq>) -> axum::response::Response {
    use axum::response::IntoResponse;
    match crate::native_live::follow_up(req.session_id, req.args).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({"error":error.to_string(),"code":error.code()})),
        )
            .into_response(),
    }
}
