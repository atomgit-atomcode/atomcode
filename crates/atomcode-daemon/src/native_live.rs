use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use atomcode_coding::{CodingRuntimeConfig, DriverCommand, RuntimeMode, RuntimePhase, UserInput};
use atomcode_kernel::message::SessionSnapshot;
use atomcode_telemetry::Telemetry;
use tokio::sync::Mutex;

use crate::hub_registry::HubRegistry;
use crate::live_hub::{HubError, LiveBinding, LiveJoin, LiveRuntimeControl, LiveViewHub};

/// Every session's live view, each in its own hub.
///
/// One hub per session, so several sessions can be live at once — each with
/// its own runtime, its own pending requests and its own event stream. See
/// [`HubRegistry`] for how a request finds the session it is about.
static HUBS: OnceLock<HubRegistry> = OnceLock::new();
static EMBEDDED_BINDING: StdMutex<Option<LiveBinding>> = StdMutex::new(None);
/// The daemon's own runtimes, one per session it started itself.
static HEADLESS: OnceLock<Mutex<std::collections::HashMap<String, HeadlessRuntime>>> =
    OnceLock::new();
static REMOTE_COMMAND: StdMutex<Option<tokio::sync::mpsc::UnboundedSender<String>>> =
    StdMutex::new(None);

/// The embedded driver's existing session owner, never another runtime owner.
/// Weak registration lets undelivered work reappear in history after it exits.
#[async_trait::async_trait]
pub trait EmbeddedSessions: Send + Sync {
    fn owns(&self, session: &str) -> bool;
    fn hidden(&self, session: &str) -> bool;
    async fn switch(&self, expected: String, session: String) -> Result<Resumed, HubError>;
}

static EMBEDDED_SESSIONS: StdMutex<Option<std::sync::Weak<dyn EmbeddedSessions>>> =
    StdMutex::new(None);

pub fn register_embedded_sessions(owner: std::sync::Weak<dyn EmbeddedSessions>) {
    *EMBEDDED_SESSIONS.lock().unwrap_or_else(|e| e.into_inner()) = Some(owner);
}

fn embedded_sessions() -> Option<Arc<dyn EmbeddedSessions>> {
    EMBEDDED_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .upgrade()
}

pub fn background_session_hidden(session: &str) -> bool {
    embedded_sessions().is_some_and(|owner| owner.hidden(session))
}

struct HeadlessRuntime {
    binding: LiveBinding,
    handle: atomcode_coding::CodingRuntimeHandle,
    /// The host adapter's control over this runtime: the daemon answers a
    /// remote terminal's `HostCommand` through it, so there is one
    /// implementation of the contract rather than a second one here.
    control: Arc<atomcode_runtime_host::RuntimeControl>,
}

fn hubs() -> &'static HubRegistry {
    HUBS.get_or_init(HubRegistry::new)
}

/// The hub of the session a request that names none is about.
///
/// A request that names no session is about the daemon's current one — what
/// `/live/stop` and `/live/cancel` always meant. With nothing current there
/// is no hub to speak for, and the empty one answers `Unbound`.
///
/// Owned rather than borrowed: the current hub changes as sessions come and
/// go, so there is no one `&'static` hub to hand out. The registry owns it.
fn hub() -> Arc<LiveViewHub> {
    hubs().current()
}

/// The hub of a named session, creating it if the session is new.
fn hub_for(session: &str) -> Arc<LiveViewHub> {
    hubs().hub_for(session)
}

/// The hub a binding belongs to.
fn hub_of(binding: &LiveBinding) -> Result<Arc<LiveViewHub>, HubError> {
    hubs().hub_of_binding(binding)
}

/// The daemon's own runtimes, one per session.
fn headless() -> &'static Mutex<std::collections::HashMap<String, HeadlessRuntime>> {
    HEADLESS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

pub fn register_embedded_runtime(
    session_id: String,
    working_dir: PathBuf,
    provider: String,
    provider_fingerprint: String,
    snapshot: SessionSnapshot,
    control: Arc<dyn LiveRuntimeControl>,
) -> Result<LiveBinding, HubError> {
    let headless_owner = headless()
        .try_lock()
        .map_err(|_| HubError::RuntimeUnavailable)?;
    if !headless_owner.is_empty() {
        return Err(HubError::RuntimeUnavailable);
    }
    // Into the hub that speaks for THIS session, not the current one: the
    // binding records this session's id, and the registry routes a runtime's
    // events by that id. Binding it elsewhere would leave the events with a
    // hub that does not own them.
    let binding = hub_for(&session_id).bind_with_provider(
        session_id,
        working_dir,
        provider,
        provider_fingerprint,
        snapshot,
        control,
    )?;
    *EMBEDDED_BINDING
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(binding.clone());
    // Seed the daemon's project state to the shared TUI's working dir so the webui footer
    // + session list match it. A no-op if the server hasn't started yet (DAEMON_PROJECT is
    // None) — that case is covered by `init_project_state` reading the embedded binding at
    // startup; this call handles an ALREADY-running (persistent) daemon, where the embed
    // happens after init. `/cd` keeps it current afterward via the same `live_set_working_dir`.
    crate::live_set_working_dir(binding.working_dir.clone());
    Ok(binding)
}

/// Register a running embedded runtime from its sequenced presentation view.
pub fn register_embedded_live_view(
    view: atomcode_coding::runtime::RuntimeLiveView,
    provider: String,
    provider_fingerprint: String,
    control: Arc<dyn LiveRuntimeControl>,
) -> Result<LiveBinding, HubError> {
    let owner = headless()
        .try_lock()
        .map_err(|_| HubError::RuntimeUnavailable)?;
    if !owner.is_empty() {
        return Err(HubError::RuntimeUnavailable);
    }
    // Into the hub that speaks for THIS session, not the current one — the
    // same reason as `register_embedded_runtime`: the binding records this
    // session's id, and the registry routes by that id.
    let binding =
        hub_for(&view.session_id).bind_live_view(view, provider, provider_fingerprint, control)?;
    *EMBEDDED_BINDING
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(binding.clone());
    crate::live_set_working_dir(binding.working_dir.clone());
    Ok(binding)
}

pub fn embedded_binding() -> Option<LiveBinding> {
    EMBEDDED_BINDING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

pub fn replace_embedded_live_view(
    expected: &LiveBinding,
    view: atomcode_coding::runtime::RuntimeLiveView,
    provider: String,
    fingerprint: String,
    control: Arc<dyn LiveRuntimeControl>,
    commit: impl FnOnce(),
) -> Result<LiveBinding, HubError> {
    let mut embedded = EMBEDDED_BINDING.lock().unwrap_or_else(|e| e.into_inner());
    if embedded
        .as_ref()
        .is_none_or(|current| current.id != expected.id)
    {
        return Err(HubError::StaleBinding);
    }
    let hub = hub_of(expected)?;
    let next = hub.replace_live_view_and(expected, view, provider, fingerprint, control, commit)?;
    // The hub's binding now speaks for the new session, so the registry has to
    // point that session at this hub — otherwise the events of the replaced
    // runtime have nowhere to go and every one of them is refused as
    // `Unbound`.
    hubs().attach_replacing(&expected.session_id, &next.session_id, hub);
    *embedded = Some(next.clone());
    crate::live_set_working_dir(next.working_dir.clone());
    Ok(next)
}

pub fn unregister_embedded_runtime(binding: &LiveBinding) -> Result<(), HubError> {
    // Embedded execution belongs to the terminal. Revoking its shared view
    // must work during a turn without cancelling that execution.
    // Into the hub that owns this binding — not the current one.
    hub_of(binding)?.detach(binding)?;
    let mut embedded = EMBEDDED_BINDING
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if embedded
        .as_ref()
        .is_some_and(|current| current.id == binding.id)
    {
        *embedded = None;
        *REMOTE_COMMAND
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }
    Ok(())
}

pub fn register_remote_command_sink() -> tokio::sync::mpsc::UnboundedReceiver<String> {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    *REMOTE_COMMAND
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(sender);
    receiver
}

pub fn send_remote_command(command: String) -> bool {
    REMOTE_COMMAND
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .is_some_and(|sender| sender.send(command).is_ok())
}

pub fn publish(
    binding: &LiveBinding,
    event: atomcode_coding::SequencedRuntimeEvent,
) -> Result<(), HubError> {
    // Into the hub that speaks for the runtime's own session.
    hub_of(binding)?.publish(binding, event)
}

pub fn publish_unsequenced(
    binding: &LiveBinding,
    event: atomcode_coding::CodingRuntimeEvent,
) -> Result<(), HubError> {
    // Into the hub that speaks for the runtime's own session.
    hub_of(binding)?.publish_unsequenced(binding, event)
}

pub fn seed_goal_progress(
    binding: &LiveBinding,
    progress: atomcode_coding::GoalProgress,
) -> Result<(), HubError> {
    // Into the hub that speaks for the runtime's own session.
    hub_of(binding)?.seed_goal_progress(binding, progress)
}

pub fn join() -> Result<LiveJoin, HubError> {
    hub().join()
}

/// The live view of a named session.
///
/// A session that is not known has no hub, so this answers `Unbound` — the
/// same answer a client gets for a session nobody started.
pub fn join_for(session: &str) -> Result<LiveJoin, HubError> {
    match hubs().existing(session) {
        Some(hub) => hub.join(),
        None => Err(HubError::Unbound),
    }
}

pub fn join_for_provider(expected_session_id: Option<&str>) -> Result<LiveJoin, HubError> {
    // About the session it names, when it names one: a client that asks for a
    // specific session wants THAT session's view. With no session named, it is
    // about the current one.
    match expected_session_id {
        Some(session) => match hubs().existing(session) {
            Some(hub) => hub.join_for_provider(Some(session)),
            None => Err(HubError::Unbound),
        },
        None => hub().join_for_provider(None),
    }
}

pub async fn refresh_quota_wait() -> Result<bool, HubError> {
    hub().refresh_quota_wait().await
}

pub fn binding() -> Result<LiveBinding, HubError> {
    hub().binding()
}

/// The runtime handle behind `binding`, for the host wire translating a remote
/// terminal's commands onto it.
pub fn handle_for(binding: &LiveBinding) -> Result<atomcode_coding::CodingRuntimeHandle, HubError> {
    hub_of(binding)?.handle_for(binding)
}

pub fn submit(input: UserInput) -> Result<(), HubError> {
    hub().submit(input)
}

pub async fn submit_confirmed(
    input: UserInput,
) -> Result<atomcode_coding::SubmitReceipt, HubError> {
    hub().submit_confirmed(input).await
}

/// Submit `runtime_input` to the model while echoing `echo_input` to the live view
/// (see [`crate::live_hub::LiveViewHub::submit_confirmed_with_echo`]). Used by the
/// webui image path so the VL caption feeds the model but the user's original
/// message + image is what displays.
pub async fn submit_confirmed_with_echo(
    binding: &crate::live_hub::LiveBinding,
    runtime_input: UserInput,
    echo_input: UserInput,
    client_input_id: Option<String>,
) -> Result<atomcode_coding::SubmitReceipt, HubError> {
    // Into the hub that owns this binding — not the current one.
    hub_of(binding)?
        .submit_confirmed_with_echo_for(binding, runtime_input, echo_input, client_input_id)
        .await
}

pub fn accept_local_input(input: UserInput) -> Result<(), HubError> {
    hub().accept_local_input(input)
}

pub fn respond(
    id: atomcode_kernel::event::RequestId,
    value: serde_json::Value,
) -> Result<(), HubError> {
    hub().respond(id, value)
}

pub fn respond_pending_kind(kind: &str, value: serde_json::Value) -> Result<u64, HubError> {
    hub().respond_pending_kind(kind, value)
}

pub async fn respond_confirmed(
    id: atomcode_kernel::event::RequestId,
    value: serde_json::Value,
) -> Result<(), HubError> {
    hub().respond_confirmed(id, value).await
}

pub async fn resolve_policy_intervention(
    intervention_id: u64,
    action: atomcode_kernel::event::PolicyRecoveryAction,
) -> Result<(), HubError> {
    hub()
        .resolve_policy_intervention(intervention_id, action)
        .await
}

/// The pending request of `kind` as the runtime raised it (id and payload).
pub fn pending_of_kind(
    kind: &str,
) -> Option<(atomcode_kernel::event::RequestId, serde_json::Value)> {
    hub().pending_of_kind(kind)
}

pub fn cancel() -> Result<(), HubError> {
    hub().cancel()
}

pub async fn cancel_confirmed() -> Result<(), HubError> {
    hub().cancel_confirmed().await
}

/// The host adapter's control over one daemon-owned session, when this process
/// started that runtime.
///
/// A remote terminal asks its `HostCommand` here; an embedded runtime belongs to
/// the in-process front end and is not this map's to answer for.
pub async fn control_for(session: &str) -> Option<Arc<atomcode_runtime_host::RuntimeControl>> {
    let owner = headless().lock().await;
    owner.get(session).map(|runtime| runtime.control.clone())
}

/// Force-tear-down the daemon's headless live runtime regardless of its phase or
/// turn state, and unbind — so a wedged/orphaned runtime can be replaced.
///
/// The explicit recovery for feedback B12. `ensure_headless_runtime` refuses to
/// replace a runtime whose phase is `InTurn`/`WaitingApproval`/`Reconfiguring`,
/// while `cancel_confirmed` refuses when the hub's `turn_active` is false — so if
/// those two ever disagree (a stalled reconfigure, an orphaned approval whose
/// consumer disconnected), NEITHER the rebind nor the cancel converges it and
/// every `GET /live?session_id=` 404s forever. This is the escape hatch a client
/// calls after that refusal: kill the current turn and unbind, unconditionally.
///
/// `Ok(true)` when something was released, `Ok(false)` when nothing was bound.
/// Scoped to the daemon-owned (headless) runtime; an **embedded** runtime (the
/// in-process TUI's) is refused — it is the TUI's to own, not the daemon's to kill.
pub async fn force_release() -> Result<bool, String> {
    if embedded_binding().is_some() {
        return Err("live runtime is owned by the in-process TUI; not force-releasing it".into());
    }
    let old = {
        let mut owner = headless().lock().await;
        // The current session's runtime — the one this escape hatch is about.
        // Another session's runtime is none of this caller's business: it may
        // be mid-turn on another project.
        let Some(session) = hubs().current_session() else {
            return Ok(false);
        };
        let Some(old) = owner.remove(&session) else {
            return Ok(false);
        };
        // Unbind in the same critical section as the removal, BEFORE any await.
        // The handler can be dropped at an await (the client gives up); after
        // the removal but before an unbind that used to leave `owner == None`
        // with the hub still bound and `turn_active == true` — the very wedge
        // this exists to clear, now unreachable by a second release (nothing to
        // take). Scoped to this runtime's binding (`unbind_retired`), and it
        // clears `turn_active` too, so the next bind succeeds.
        // `Unbound`/`StaleBinding` mean the hub no longer holds this runtime:
        // nothing left to clear.
        if let Ok(hub) = hub_of(&old.binding) {
            let _ = hub.unbind_retired(&old.binding);
        }
        old
        // The headless lock is released here: a wedged runtime's shutdown must
        // not hold every `GET /live` / `/live/message` behind it.
    };
    // Bounded: the target is a runtime that may not be processing commands at
    // all, and `shutdown` waits for its terminal. Past the bound the task is
    // abandoned (its handle is already out of the owner and the hub).
    match tokio::time::timeout(FORCE_RELEASE_SHUTDOWN_TIMEOUT, old.handle.shutdown()).await {
        Ok(_) => {}
        Err(_) => tracing::warn!(
            session = %old.binding.session_id,
            "force-released runtime did not shut down within {:?}; abandoned",
            FORCE_RELEASE_SHUTDOWN_TIMEOUT
        ),
    }
    Ok(true)
}

/// How long [`force_release`] waits for the released runtime to shut down.
const FORCE_RELEASE_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub async fn import_patch(session: String, bytes: Vec<u8>) -> Result<String, HubError> {
    // About the session it names — not the current one.
    match hubs().existing(&session) {
        Some(hub) => hub.import_patch(session, bytes).await,
        None => Err(HubError::Unbound),
    }
}

pub fn dispatch(command: DriverCommand) -> Result<(), HubError> {
    hub().dispatch(command)
}

pub(crate) async fn control_goal(
    session_id: &str,
    control_id: uuid::Uuid,
    action: crate::live_hub::LiveGoalAction,
) -> Result<(), HubError> {
    // About the session it names — not the current one.
    match hubs().existing(session_id) {
        Some(hub) => hub.control_goal(session_id, control_id, action).await,
        None => Err(HubError::Unbound),
    }
}

pub async fn update_mode_bindings(
    bindings: atomcode_config::mode_models::ModeModels,
) -> Result<(), HubError> {
    hub().update_mode_bindings(bindings).await
}
pub async fn current_turn_model(
) -> Result<Option<atomcode_coding::runtime::RunningModelIdentity>, HubError> {
    hub().current_turn_model().await
}

pub async fn model_selection() -> Result<atomcode_config::mode_models::ModeSelection, HubError> {
    hub().model_selection().await
}

pub fn current_mode() -> Option<RuntimeMode> {
    hub().current_mode()
}

pub async fn set_mode(mode: RuntimeMode) -> Result<(), HubError> {
    hub().set_mode(mode).await
}

pub async fn select_provider(
    expected: &LiveBinding,
    next: atomcode_coding::CodingAgentConfig,
    fingerprint: String,
) -> Result<atomcode_coding::RuntimeGeneration, HubError> {
    // About the runtime the binding names — not the current one.
    hub_of(expected)?
        .select_provider(expected, next, fingerprint)
        .await
}

pub async fn reload_provider(
    expected: &LiveBinding,
    next: atomcode_coding::CodingAgentConfig,
    provider_fingerprint: String,
) -> Result<atomcode_coding::RuntimeGeneration, HubError> {
    // About the runtime the binding names — not the current one.
    hub_of(expected)?
        .reload_provider(expected, next, provider_fingerprint)
        .await
}

pub fn provider_fingerprint(
    config: &atomcode_config::config::Config,
    provider_name: &str,
) -> Result<String, String> {
    // The hash is a property of the configuration, not of the daemon: a host's
    // own control has to compute the same value, so it lives in the config leaf.
    atomcode_config::provider_fingerprint::provider_fingerprint(config, provider_name)
}

/// Where a switch landed, and whether it is the session asked for or a copy of it.
pub struct Resumed {
    pub changed: atomcode_coding::SessionChanged,
    /// The session asked for, when another atomcode held it and a copy was
    /// opened instead (`None` for the session itself).
    pub forked_from: Option<String>,
}

/// Switch the bound runtime to exactly `session_id`; a session another atomcode
/// holds is refused. For callers that go on to use the id they asked for — a
/// directory change's paired switch, its rollback — and so must not be moved
/// to a copy behind their back.
pub async fn resume_session(
    session_id: String,
) -> Result<atomcode_coding::SessionChanged, HubError> {
    resume(session_id, false)
        .await
        .map(|resumed| resumed.changed)
}

/// Switch the bound runtime to `session_id` — or, when another atomcode
/// process holds it (a terminal window, VS Code), to a copy of it.
///
/// The copy is what the terminal's `/resume` has always done for a session in
/// use: the conversation so far, in a session of its own, the original left to
/// whoever has it. Refusing instead sent the person off to find which process
/// that was, with nothing on screen to say where to look.
pub async fn resume_or_fork_session(session_id: String) -> Result<Resumed, HubError> {
    resume(session_id, true).await
}

async fn resume(session_id: String, fork_on_busy: bool) -> Result<Resumed, HubError> {
    // The runtime that is being navigated: the current session's. A client
    // that names another session is asking to switch TO it, not to navigate
    // some other session's runtime.
    let current = hub();
    let binding = current.binding()?;
    if binding.session_id == session_id {
        return Ok(Resumed {
            changed: atomcode_coding::SessionChanged {
                generation: atomcode_coding::RuntimeGeneration(binding.generation),
                session_id: Some(binding.session_id),
                working_dir: binding.working_dir,
            },
            forked_from: None,
        });
    }
    if fork_on_busy && embedded_binding().is_some() {
        if let Some(owner) = embedded_sessions().filter(|owner| owner.owns(&binding.session_id)) {
            // A disconnected browser must not drop the driver's candidate
            // runtime or abandon an accepted handover halfway through.
            return tokio::spawn(async move { owner.switch(binding.session_id, session_id).await })
                .await
                .map_err(|error| {
                    HubError::RuntimeRejected(format!("session navigation failed: {error}"))
                })?;
        }
    }
    let project_bucket = atomcode_capabilities::session::SessionManager::project_hash(
        &binding.working_dir,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let prepare = if fork_on_busy {
        crate::legacy_convert::prepare_catalog_session_resume_or_fork_in_project
    } else {
        crate::legacy_convert::prepare_catalog_session_resume_in_project
    };
    let prepare_any = if fork_on_busy {
        crate::legacy_convert::prepare_catalog_session_resume_or_fork_any_project
    } else {
        crate::legacy_convert::prepare_catalog_session_resume_any_project
    };
    let prepared = match prepare(&project_bucket, &session_id) {
        Ok(Some(prepared)) => prepared,
        // Found here but not to be had (unreadable, or in use and not copyable):
        // that is the answer, not a reason to look in every other project and
        // report whatever the second search says instead.
        Err(error) => return Err(HubError::RuntimeRejected(error.to_string())),
        Ok(None) => prepare_any(&session_id)
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))?
            .ok_or_else(|| {
                HubError::RuntimeRejected(format!("session {session_id:?} not found in catalog"))
            })?,
    };
    let target_dir = PathBuf::from(&prepared.view.meta.working_dir);
    // A copy is resumed under its own id; the original stays where it is.
    let resumed_id = prepared.view.meta.id.clone();
    let changed = current
        .resume_session_with_lease(resumed_id, target_dir, prepared.lease)
        .await?;
    Ok(Resumed {
        changed,
        forked_from: prepared.forked_from,
    })
}

/// Move the bound runtime to a fresh staged session. This is the only safe way
/// for the daemon to release the current idle session's lease before deleting
/// that session from disk.
pub async fn fork_session(
    expected: &LiveBinding,
) -> Result<crate::live_hub::FreshSessionOutcome, HubError> {
    // About the runtime the binding names — not the current one.
    hub_of(expected)?.fork_session(expected).await
}

pub async fn fresh_session(
    expected: &LiveBinding,
) -> Result<crate::live_hub::FreshSessionOutcome, HubError> {
    // About the runtime the binding names — not the current one.
    hub_of(expected)?.fresh_session(expected).await
}

/// Navigate a remote client in one runtime transition. A selected session
/// determines its own working directory; the requested directory is used only
/// when opening a project without selecting a history session.
pub async fn navigate(
    working_dir: PathBuf,
    session_id: Option<String>,
) -> Result<atomcode_coding::SessionChanged, HubError> {
    match session_id.filter(|id| !id.trim().is_empty()) {
        Some(id) => resume_or_fork_session(id.trim().to_string())
            .await
            .map(|resumed| resumed.changed),
        None => change_directory(working_dir).await,
    }
}

pub async fn change_directory(
    working_dir: PathBuf,
) -> Result<atomcode_coding::SessionChanged, HubError> {
    hub().change_directory(working_dir).await
}

pub async fn reload_capabilities() -> Result<atomcode_coding::SessionChanged, HubError> {
    hub().reload_capabilities().await
}

/// "Always allow" an MCP tool through the live runtime — see
/// [`atomcode_coding::CodingRuntimeHandle::approve_mcp_tool`].
pub async fn approve_mcp_tool(
    alias: String,
) -> Result<Option<atomcode_coding::McpToolApproval>, HubError> {
    hub().approve_mcp_tool(alias).await
}

pub async fn mcp_session(session: String, paused: Option<bool>) -> Result<bool, HubError> {
    // About the session it names — not the current one.
    match hubs().existing(&session) {
        Some(hub) => hub.mcp_session(session, paused).await,
        None => Err(HubError::Unbound),
    }
}

pub async fn mcp_servers() -> Result<(PathBuf, Vec<crate::live_hub::LiveMcpServer>), HubError> {
    hub().mcp_servers().await
}

pub fn publish_command_output(text: String) -> Result<(), HubError> {
    hub().publish_command_output(text)
}

pub fn replace_snapshot(
    binding: &LiveBinding,
    session_id: String,
    working_dir: PathBuf,
    snapshot: SessionSnapshot,
) -> Result<LiveBinding, HubError> {
    let hub = hub_of(binding)?;
    let next = hub.replace_snapshot(binding, session_id, working_dir, snapshot)?;
    // The hub's binding now speaks for the new session, so the registry has to
    // point that session at this hub. The old session id keeps its entry: a
    // late event carrying the old binding still finds the hub that owns it,
    // and the hub rejects it as stale on its own terms.
    hubs().attach_replacing(&binding.session_id, &next.session_id, hub);
    let mut embedded = EMBEDDED_BINDING
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if embedded
        .as_ref()
        .is_some_and(|current| current.id == binding.id)
    {
        *embedded = Some(next.clone());
    }
    Ok(next)
}

pub fn commit_runtime_snapshot(
    binding: &LiveBinding,
    session_id: String,
    working_dir: PathBuf,
    snapshot: SessionSnapshot,
) -> Result<LiveBinding, HubError> {
    let hub = hub_of(binding)?;
    let next = hub.commit_runtime_snapshot(binding, session_id, working_dir, snapshot)?;
    // As above: the hub now speaks for the new session.
    hubs().attach_replacing(&binding.session_id, &next.session_id, hub);
    let mut embedded = EMBEDDED_BINDING
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if embedded
        .as_ref()
        .is_some_and(|current| current.id == binding.id)
    {
        *embedded = Some(next.clone());
    }
    Ok(next)
}

fn load_snapshot(working_dir: &Path, session_id: &str) -> Result<SessionSnapshot, String> {
    let bucket = atomcode_capabilities::session::SessionManager::project_hash(
        working_dir,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    crate::legacy_convert::load_catalog_session_view_in_project(&bucket, session_id)
        .map_err(|error| error.to_string())?
        .map(|session| session.snapshot)
        .ok_or_else(|| format!("session {session_id:?} not found"))
}

async fn bind_after_mcp_ready<T, E>(
    readiness: impl std::future::Future<Output = Result<(), E>>,
    bind: impl FnOnce() -> Result<T, String>,
) -> Result<T, String>
where
    E: std::fmt::Debug,
{
    readiness
        .await
        .map_err(|error| format!("MCP readiness wait failed: {error:?}"))?;
    bind()
}

/// Why a live runtime could not be joined — and, when another runtime is in
/// the way, which one and in what phase.
///
/// Serialized as the bare message, so `{"error": …}` is the same string on the
/// wire it always was and a client that matches it keeps working; who is in
/// the way is carried separately ([`occupant`](Self::occupant)) for the caller
/// that wants to report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveJoinError {
    message: String,
    occupant: Option<LiveOccupant>,
}

/// The runtime that holds the live binding a request wanted.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LiveOccupant {
    pub session_id: String,
    pub working_dir: String,
    pub phase: String,
}

impl LiveJoinError {
    pub fn occupant(&self) -> Option<&LiveOccupant> {
        self.occupant.as_ref()
    }
}

impl From<String> for LiveJoinError {
    fn from(message: String) -> Self {
        Self {
            message,
            occupant: None,
        }
    }
}

impl std::fmt::Display for LiveJoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl serde::Serialize for LiveJoinError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.message)
    }
}

/// The refusal for a rebind while `binding`'s runtime is busy (`phase`).
///
/// The opening words are the ones this refusal has always had — adapters match
/// on them — and after them, which session holds the binding and doing what,
/// since with every health check green that is the one thing an operator
/// cannot otherwise see.
fn occupied_by(binding: &LiveBinding, phase: RuntimePhase) -> LiveJoinError {
    let phase = format!("{phase:?}");
    LiveJoinError {
        message: format!(
            "cannot replace an active live runtime: session {} is {phase} — if it is \
             wedged/orphaned (its consumer disconnected mid-turn), POST /live/release to \
             force-release it, then retry",
            binding.session_id
        ),
        occupant: Some(LiveOccupant {
            session_id: binding.session_id.clone(),
            working_dir: binding.working_dir.display().to_string(),
            phase,
        }),
    }
}

pub async fn ensure_headless_runtime(
    working_dir: PathBuf,
    telemetry: Arc<Telemetry>,
    provider_name: String,
    mode: RuntimeMode,
    requested_session_id: Option<String>,
) -> Result<LiveJoin, LiveJoinError> {
    if let Some(binding) = embedded_binding() {
        if requested_session_id
            .as_deref()
            .is_some_and(|requested| requested != binding.session_id)
        {
            return Err(format!(
                "embedded runtime is bound to session {:?}, requested {:?}",
                binding.session_id,
                requested_session_id.as_deref().unwrap_or_default()
            )
            .into());
        }
        return join().map_err(|error| format!("live hub join failed: {error:?}").into());
    }

    let mut owner = headless().lock().await;

    // Which session this request is about: the one it names, or the current
    // one. A request that names a session is about THAT session — so a second
    // window on another project does not disturb the first one's runtime.
    let target = match requested_session_id.as_deref() {
        Some(id) => Some(id.to_string()),
        None => hubs().current_session(),
    };

    let can_reuse = target
        .as_ref()
        .and_then(|id| owner.get(id))
        .is_some_and(|current| {
            current.binding.working_dir == working_dir
                && requested_session_id
                    .as_deref()
                    .is_none_or(|requested| requested == current.binding.session_id)
        });
    if can_reuse {
        let id = target.expect("a reusable runtime has a session");
        return join_for(&id).map_err(|error| format!("live hub join failed: {error:?}").into());
    }

    // The session's own runtime, if it had one: it is replaced, but only that
    // one. Another session's runtime keeps running.
    if let Some(old) = target.as_ref().and_then(|id| owner.remove(id)) {
        let phase = old.handle.status().phase;
        if matches!(
            phase,
            RuntimePhase::InTurn | RuntimePhase::WaitingApproval | RuntimePhase::Reconfiguring
        ) {
            let refused = occupied_by(&old.binding, phase);
            owner.insert(old.binding.session_id.clone(), old);
            return Err(refused);
        }
        old.handle
            .shutdown()
            .await
            .map_err(|_| "failed to stop previous live runtime".to_string())?;
        // Shut down, so there is no turn left to protect: a `turn_active` the
        // hub still holds only means the terminal event never reached it, and
        // the plain `unbind` would refuse — leaving this dead runtime bound and
        // the bind below rejected. Someone else's binding is not ours to clear.
        match hub_of(&old.binding)
            .map(|hub| hub.unbind_retired(&old.binding))
            .unwrap_or(Ok(()))
        {
            Ok(()) | Err(HubError::Unbound) | Err(HubError::StaleBinding) => {}
            Err(error) => {
                return Err(format!("failed to unbind previous live runtime: {error:?}").into())
            }
        }
    }

    let config =
        atomcode_config::config::Config::load(&atomcode_config::config::Config::default_path())
            .map_err(|error| error.to_string())?;
    if !config.selection_exists(&provider_name) {
        return Err(format!("provider {provider_name:?} not found").into());
    }
    let provider_fingerprint = provider_fingerprint(&config, &provider_name)?;
    let runtime_config: CodingRuntimeConfig =
        crate::live_api::live_runtime_config(&config, &provider_name, &working_dir, telemetry);
    let (session_mode, initial_snapshot) = match requested_session_id {
        Some(id) => {
            let snapshot = load_snapshot(&working_dir, &id)?;
            (
                atomcode_coding::SessionMode::ExternalSnapshot {
                    id,
                    snapshot: snapshot.clone(),
                },
                snapshot,
            )
        }
        None => (
            atomcode_coding::SessionMode::Fresh,
            SessionSnapshot::new(Vec::new()),
        ),
    };
    let (runtime, agent_config) =
        crate::start_native_runtime_with_session(runtime_config, session_mode)
            .await
            .map_err(|error| error.to_string())?;
    let session_id = runtime
        .session
        .as_ref()
        .map(|session| session.id.clone())
        .ok_or_else(|| "live runtime started without a persistent session".to_string())?;
    runtime
        .handle
        .set_mode(mode)
        .await
        .map_err(|error| format!("failed to set live mode: {error}"))?;

    // Wait for initial MCP tools to be published to the mounted kernel catalog
    // before the first turn. Without this, a headless
    // runtime created by `atomcode.exe webui` (which has no pre-existing
    // CodingRuntime from the TUI) would start its first turn before background
    // MCP connections complete, making MCP tools invisible to the agent even
    // though `/mcp/status` shows them as connected.
    // Timeout prevents a stalled MCP server from blocking the first message.
    // This session's own hub — not the current one. A runtime publishes its
    // events to the hub that speaks for its session.
    let session_hub = hub_for(&session_id);
    // The host adapter owns the runtime's event pump from here, so a daemon and
    // an in-process screen translate the same events with the same code. What
    // the hub needs — every raw runtime event, and the snapshot after a session
    // change — arrives through this process's services.
    let services = Arc::new(LiveHostServices::new());
    let (connection, control) = atomcode_runtime_host::attach(
        runtime,
        atomcode_coding::front_end::FrontEnd::new(),
        agent_config,
        None,
        false,
        services.clone(),
    )
    .map_err(|error| format!("live runtime attach failed: {error}"))?;
    // No screen in this process reads the adapter's event channel. Held open and
    // drained, so a send never fails and stops the pump.
    let mut adapter_events = connection.events;
    tokio::spawn(async move { while adapter_events.recv().await.is_some() {} });
    let handle = control.runtime().clone();
    let binding = bind_after_mcp_ready(
        handle.wait_mcp_ready(atomcode_capabilities::mcp::CONNECT_TIMEOUT),
        || {
            session_hub
                .bind_with_provider(
                    session_id.clone(),
                    working_dir.clone(),
                    provider_name,
                    provider_fingerprint,
                    initial_snapshot,
                    Arc::new(AdapterControl(control.clone())),
                )
                .map_err(|error| format!("live hub bind failed: {error:?}"))
        },
    )
    .await?;
    services
        .follow(&session_hub, &binding, handle.clone())
        .await;
    let runtime_session = binding.session_id.clone();
    owner.insert(
        runtime_session.clone(),
        HeadlessRuntime {
            binding,
            handle,
            control,
        },
    );
    drop(owner);
    join_for(&runtime_session).map_err(|error| format!("live hub join failed: {error:?}").into())
}

/// What the host adapter asks this process for while the daemon serves a live
/// session.
///
/// `observe_runtime` is the one that matters here: the adapter owns the only
/// event pump, and the daemon's live view — the one the web UI draws — still
/// needs every raw runtime event plus the snapshot after a session change.
/// Events that arrive before the hub knows its binding are held and replayed in
/// order rather than dropped: the runtime starts before the binding exists.
struct LiveHostServices {
    state: StdMutex<LiveHostState>,
}

#[derive(Default)]
struct LiveHostState {
    hub: Option<Arc<LiveViewHub>>,
    binding: Option<LiveBinding>,
    handle: Option<atomcode_coding::CodingRuntimeHandle>,
    pending: Vec<atomcode_coding::runtime::SequencedRuntimeEvent>,
    /// True while [`LiveHostServices::follow`] is still replaying.
    ///
    /// Events that arrive then must queue **behind** the ones already waiting:
    /// publishing them straight away would let a newer event overtake an older
    /// one, and the hub refuses an out-of-order sequence as stale.
    replaying: bool,
}

impl LiveHostServices {
    fn new() -> Self {
        Self {
            state: StdMutex::new(LiveHostState::default()),
        }
    }

    /// Start publishing to `hub` for `binding`, after replaying what arrived
    /// before it existed.
    async fn follow(
        &self,
        hub: &Arc<LiveViewHub>,
        binding: &LiveBinding,
        handle: atomcode_coding::CodingRuntimeHandle,
    ) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.hub = Some(hub.clone());
            state.binding = Some(binding.clone());
            state.handle = Some(handle.clone());
            state.replaying = true;
        }
        // Replay what arrived before the binding existed, oldest first, and keep
        // going until nothing is queued: events that arrive **while** this runs
        // are appended to the same list, so taking the whole list each round is
        // what keeps them behind the ones already waiting.
        //
        // The lock is released around the publishes on purpose — a publish
        // awaits the hub, and holding the lock through it would stall the pump
        // trying to append. The `replaying` flag is what makes that safe.
        //
        // `handle` is passed on: a `SessionChanged` that arrived before the
        // binding existed is still the session change the hub has to commit a
        // snapshot for. Replaying it with `None` made that change a bare event
        // nobody followed.
        loop {
            let batch = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.pending.is_empty() {
                    state.replaying = false;
                    break;
                }
                std::mem::take(&mut state.pending)
            };
            for event in batch {
                observe_live_event(hub.clone(), binding.clone(), Some(handle.clone()), event).await;
            }
        }
    }
}

/// Publish one observed runtime event to the hub, and follow a session change
/// the way the in-process pump used to.
async fn observe_live_event(
    hub: Arc<LiveViewHub>,
    binding: LiveBinding,
    handle: Option<atomcode_coding::CodingRuntimeHandle>,
    event: atomcode_coding::runtime::SequencedRuntimeEvent,
) {
    let changed = match &event.event {
        atomcode_coding::CodingRuntimeEvent::SessionChanged(changed) => {
            Some((changed.session_id.clone(), changed.working_dir.clone()))
        }
        _ => None,
    };
    match hub.publish(&binding, event) {
        Ok(()) => {}
        Err(HubError::StaleEvent) => {
            tracing::warn!("discarded stale live runtime event");
            return;
        }
        Err(error) => {
            tracing::warn!("stopping live event forwarding: {error:?}");
            return;
        }
    }
    if let (Some((Some(session_id), working_dir)), Some(handle)) = (changed, handle) {
        match handle.snapshot().await {
            Ok(snapshot) => {
                if let Err(error) = hub.commit_runtime_snapshot(
                    &binding,
                    session_id,
                    working_dir,
                    snapshot.as_ref().clone(),
                ) {
                    tracing::warn!("live session snapshot commit failed: {error:?}");
                }
            }
            Err(error) => {
                tracing::warn!("live runtime session snapshot unavailable: {error}");
            }
        }
    }
}

#[async_trait::async_trait]
impl atomcode_runtime_host::HostServices for LiveHostServices {
    // The daemon has no `/webui` sharing layers of its own beyond the hub that
    // is fed directly above; these four are a terminal host's business.
    fn remember_live(&self, _control: Arc<dyn atomcode_runtime_host::Live>) {}
    fn publish_live(
        &self,
        _runtime_id: usize,
        _event: &atomcode_coding::runtime::SequencedRuntimeEvent,
    ) {
    }
    fn echo_local_input(&self, _input: &UserInput) {}
    fn stop_all_sharing(&self) -> bool {
        false
    }

    fn apply_language(&self, value: &str) {
        let wanted = (value != "auto")
            .then(|| value.parse::<atomcode_config::locale::Locale>().ok())
            .flatten();
        atomcode_config::i18n::set_locale(atomcode_config::i18n::resolve_initial_locale(
            None, wanted,
        ));
    }

    async fn browser(
        &self,
        _dirs: &atomcode_capabilities::ProductDirs,
        _action: atomcode_host_api::BrowserAction,
    ) -> Result<String, atomcode_host_api::HostError> {
        Err(atomcode_host_api::HostError::Failed {
            message: "browser setup is a terminal host's command".into(),
        })
    }

    fn prepare_catalog_resume(
        &self,
        project_bucket: &str,
        id: &str,
    ) -> Result<Option<atomcode_runtime_host::PreparedResume>, String> {
        crate::legacy_convert::prepare_catalog_session_resume_or_fork_in_project(project_bucket, id)
            .map_err(|error| error.to_string())
            .map(|prepared| {
                prepared.map(|prepared| atomcode_runtime_host::PreparedResume {
                    session_id: prepared.view.meta.id.clone(),
                    forked_from: prepared.forked_from,
                    lease: prepared.lease,
                })
            })
    }

    async fn observe_runtime(&self, event: &atomcode_coding::runtime::SequencedRuntimeEvent) {
        let (hub, binding, handle) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match (state.hub.clone(), state.binding.clone()) {
                (Some(hub), Some(binding)) if !state.replaying => {
                    (hub, binding, state.handle.clone())
                }
                _ => {
                    // Bounded: the hub is bound right after the runtime starts,
                    // so this list is normally empty. A bind that fails leaves
                    // the runtime running with nobody to publish to — and an
                    // unbounded list would then grow for as long as it runs.
                    // The cap keeps that leak small rather than endless; the
                    // oldest events go first, because a late subscriber wants
                    // the recent ones.
                    if state.pending.len() >= PENDING_EVENT_LIMIT {
                        state.pending.remove(0);
                    }
                    state.pending.push(event.clone());
                    return;
                }
            }
        };
        observe_live_event(hub, binding, handle, event.clone()).await;
    }
}

/// How many runtime events may wait for a hub that has not been bound yet.
///
/// The hub is bound right after the runtime starts, so this list is normally
/// empty; the cap only matters when a bind fails and the runtime keeps running
/// with nobody to publish to.
const PENDING_EVENT_LIMIT: usize = 1024;

/// The adapter's control, as the hub's own `LiveRuntimeControl`.
///
/// One runtime, two roles: the adapter answers `HostCommand` and pumps events;
/// the hub asks this wrapper for the runtime's status and for a handle to
/// dispatch through.
struct AdapterControl(Arc<atomcode_runtime_host::RuntimeControl>);

impl LiveRuntimeControl for AdapterControl {
    fn status(&self) -> atomcode_coding::runtime::RuntimeStatus {
        self.0.runtime().status()
    }

    fn dispatch(
        &self,
        command: DriverCommand,
    ) -> Result<(), atomcode_coding::runtime::RuntimeUnavailable> {
        self.0.runtime().dispatch(command)
    }

    fn handle(&self) -> Option<atomcode_coding::CodingRuntimeHandle> {
        Some(self.0.runtime().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::bind_after_mcp_ready;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// Refused because another runtime is busy: the refusal says **which one
    /// and doing what**. "cannot replace an active live runtime" alone left an
    /// operator with every health check green and no way to see that session X
    /// was parked on an approval nobody could answer.
    #[test]
    fn a_refused_rebind_names_the_runtime_in_the_way() {
        let binding = crate::live_hub::LiveBinding {
            id: 3,
            generation: 1,
            session_id: "session-held".into(),
            working_dir: std::path::PathBuf::from("/work/proj"),
            provider: "p".into(),
            provider_fingerprint: "f".into(),
        };
        let refused = super::occupied_by(&binding, atomcode_coding::RuntimePhase::WaitingApproval);

        let said = refused.to_string();
        // What clients already match on stays where it was.
        assert!(
            said.starts_with("cannot replace an active live runtime"),
            "{said}"
        );
        assert!(
            said.contains("session-held") && said.contains("WaitingApproval"),
            "{said}"
        );
        assert!(
            said.contains("POST /live/release"),
            "the way out is still named: {said}"
        );

        // `error` stays a string on the wire — an adapter that matches it keeps
        // working — and who is in the way rides beside it.
        assert_eq!(
            serde_json::to_value(&refused).unwrap(),
            serde_json::Value::String(said)
        );
        assert_eq!(
            serde_json::to_value(refused.occupant()).unwrap(),
            serde_json::json!({
                "session_id": "session-held",
                "working_dir": "/work/proj",
                "phase": "WaitingApproval",
            })
        );

        // Any other failure has nobody in the way.
        let other = super::LiveJoinError::from("provider \"x\" not found".to_string());
        assert!(other.occupant().is_none());
        assert_eq!(
            serde_json::to_value(&other).unwrap(),
            serde_json::json!("provider \"x\" not found")
        );
    }

    #[tokio::test]
    async fn headless_bind_waits_for_mcp_catalog_readiness() {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        let (waiting_tx, waiting_rx) = tokio::sync::oneshot::channel::<()>();
        let bound = Arc::new(AtomicBool::new(false));
        let bound_in_task = Arc::clone(&bound);

        let bind_task = tokio::spawn(async move {
            bind_after_mcp_ready(
                async move {
                    waiting_tx.send(()).unwrap();
                    ready_rx.await.expect("readiness sender must stay alive");
                    Ok::<(), &'static str>(())
                },
                || {
                    bound_in_task.store(true, Ordering::Release);
                    Ok(())
                },
            )
            .await
        });

        waiting_rx.await.unwrap();
        assert!(
            !bound.load(Ordering::Acquire),
            "the live hub must remain unbound while MCP tools are unpublished"
        );

        ready_tx.send(()).unwrap();
        bind_task.await.unwrap().unwrap();
        assert!(
            bound.load(Ordering::Acquire),
            "the live hub should bind after MCP tools reach the catalog"
        );
    }
}

pub async fn task_specs(
    session: String,
    args: String,
) -> Result<serde_json::Value, crate::live_hub::HubError> {
    // About the session it names — not the current one.
    match hubs().existing(&session) {
        Some(hub) => hub.task_specs(session, args).await,
        None => Err(HubError::Unbound),
    }
}

/// Inspect the currently bound persona without rebinding a viewed session.
pub async fn persona(
    session: String,
) -> Result<Option<atomcode_coding::runtime::RuntimePersonaInfo>, crate::live_hub::HubError> {
    // About the session it names — not the current one.
    match hubs().existing(&session) {
        Some(hub) => hub.persona(session).await,
        None => Err(HubError::Unbound),
    }
}

pub async fn follow_up(
    session: String,
    args: String,
) -> Result<serde_json::Value, crate::live_hub::HubError> {
    // About the session it names — not the current one.
    match hubs().existing(&session) {
        Some(hub) => hub.follow_up(session, args).await,
        None => Err(HubError::Unbound),
    }
}

pub async fn quality(session: String, args: String) -> Result<String, HubError> {
    // About the session it names — not the current one.
    match hubs().existing(&session) {
        Some(hub) => hub.quality(session, args).await,
        None => Err(HubError::Unbound),
    }
}

pub async fn respond_approval_confirmed(
    id: u64,
    token: &str,
    call_id: &str,
    value: serde_json::Value,
    persist: bool,
) -> Result<(), crate::live_hub::HubError> {
    hub()
        .respond_approval_confirmed(id, token, call_id, value, persist)
        .await
}
