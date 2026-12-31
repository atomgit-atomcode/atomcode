use atomcode_config::i18n::{t, Msg};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use atomcode_coding::{
    CodingRuntime, CodingRuntimeConfig, DriverCommand, RuntimeMode, RuntimePhase, UserInput,
};
use atomcode_kernel::message::SessionSnapshot;
use atomcode_telemetry::Telemetry;
use tokio::sync::Mutex;

use crate::hub_registry::HubRegistry;
use crate::live_hub::{HubError, LiveBinding, LiveJoin, LiveRuntimeControl, LiveViewHub};

/// The embedded runtime's binding, when this process hosts one.
///
/// The embedded runtime is the in-process TUI's: it lives in the terminal, not
/// in the daemon, and the daemon only mirrors its live view.
static EMBEDDED_BINDING: StdMutex<Option<LiveBinding>> = StdMutex::new(None);
/// The daemon's own runtimes, keyed by **hub id** — see [`headless`].
static HEADLESS: OnceLock<Mutex<std::collections::HashMap<u64, HeadlessRuntime>>> = OnceLock::new();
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

/// Whether the terminal holds `session` — on screen or in one of its
/// background slots. Those are the terminal's conversations: switching to one
/// brings it to the terminal's front, it is never opened a second time beside.
pub fn terminal_holds(session: &str) -> bool {
    embedded_sessions().is_some_and(|owner| owner.owns(session))
}

pub fn background_session_hidden(session: &str) -> bool {
    embedded_sessions().is_some_and(|owner| owner.hidden(session))
}

struct HeadlessRuntime {
    binding: LiveBinding,
    handle: atomcode_coding::CodingRuntimeHandle,
    /// The hub that holds this runtime. The authority on which session it is
    /// in, and what tells two runtimes apart (a binding's id does not: it
    /// counts from one per hub).
    hub: Arc<LiveViewHub>,
    /// When this runtime was last asked for. A daemon that serves many
    /// sessions keeps a runtime for each one it started; without a way to let
    /// the idle ones go, browsing sessions grows the map for as long as the
    /// daemon runs.
    last_used: std::time::Instant,
}

/// How many headless runtimes a daemon keeps before it lets the idle ones go.
///
/// One per session the daemon served recently. A daemon that serves many
/// sessions (the shared-daemon case) would otherwise hold a runtime — and the
/// session's snapshot with it — for every session it ever opened.
const HEADLESS_KEEP: usize = 8;

fn hubs() -> &'static HubRegistry {
    // The one registry of this process. The hubs report their session moves
    // to it, so a switch is routed correctly whichever path caused it.
    crate::hub_registry::registry()
}

/// The hub of the session a request that names none is about.
///
/// A request that names no session is about the daemon's current one — what
/// `/live/stop` and `/live/cancel` always meant. With nothing current there
/// is no hub to speak for, and the empty one answers `Unbound`.
///
/// **One hub per session**, so several sessions can be live at once — each with
/// its own runtime, its own pending requests and its own event stream. See
/// [`HubRegistry`] for how a request finds the session it is about.
///
/// Owned rather than borrowed: the current hub changes as sessions come and
/// go, so there is no one `&'static` hub to hand out. The registry owns it.
///
/// **With the terminal's runtime embedded, it is the terminal's session**, not
/// whichever the daemon served last. The WebUI can keep other conversations
/// running beside the terminal's, each on a headless runtime of its own, and
/// serving one of those moves the registry's "current" to it. A request that
/// names no session comes from a client that only knows the terminal's
/// conversation — the phone's stop button, an answer without a session id, the
/// terminal echoing what was typed into it — and landing it on another
/// conversation would stop, answer or show the wrong one.
fn hub() -> Arc<LiveViewHub> {
    match embedded_binding() {
        // A terminal whose hub is gone has nothing to speak for: the empty hub
        // answers `Unbound` rather than handing the request to another session.
        Some(binding) => hub_of(&binding).unwrap_or_else(|_| crate::hub_registry::unbound_hub()),
        None => hubs().current(),
    }
}

/// The session a request that names none is about — see [`hub`].
fn unscoped_session() -> Option<String> {
    match embedded_binding() {
        Some(binding) => Some(binding.session_id),
        None => hubs().current_session(),
    }
}

/// Whether the daemon is holding more headless runtimes than it should.
///
/// Cheap: one length check under the lock, without walking the table. The sweep
/// itself is expensive, and it must not run on every request — only when the
/// table can actually have outgrown its limit.
async fn headless_over_limit() -> bool {
    let owner = headless().lock().await;
    owner.len() > HEADLESS_KEEP
}

/// Let the idle headless runtimes go.
///
/// A daemon that serves many sessions keeps a runtime for each one it started;
/// without a way to let the idle ones go, browsing sessions grows that map for
/// as long as the daemon runs — and each runtime holds its session's snapshot.
///
/// The candidates are taken **out** of the map under the lock and the lock is
/// released before anything is awaited: stopping a runtime waits for its turn
/// to end, and holding the lock through that would block every other headless
/// request behind a runtime that is refusing to die.
///
/// `keep` names a session this call is about: its runtime is not a candidate,
/// even if it looks idle — tearing it down and building it again would lose the
/// session's place for no reason.
async fn evict_idle_runtimes(keep: Option<&str>) {
    let candidates: Vec<(
        atomcode_coding::CodingRuntimeHandle,
        LiveBinding,
        Arc<LiveViewHub>,
    )> = {
        let mut owner = headless().lock().await;
        if owner.len() <= HEADLESS_KEEP {
            return;
        }
        let mut idle: Vec<(u64, std::time::Instant)> = owner
            .iter()
            .map(|(hub_id, runtime)| (*hub_id, runtime.last_used))
            .collect();
        idle.sort_by_key(|(_, used)| *used);
        let mut taken = Vec::new();
        for (hub_id, _) in idle.into_iter().take(owner.len() - HEADLESS_KEEP) {
            if let Some(runtime) = owner.remove(&hub_id) {
                // The session this call is about: not a candidate.
                if keep.is_some_and(|keep| headless_session(&runtime) == keep) {
                    owner.insert(hub_id, runtime);
                    continue;
                }
                // A runtime with a turn running, or a goal, loop, compaction or
                // queue still to go on, is not idle: it belongs to
                // whoever is watching it, and stopping it would cancel their
                // work. Nor is one that goes on when a background command ends.
                // It goes back into the map.
                if runtime.handle.has_unfinished_work()
                    || runtime.handle.awaits_background_job()
                    || runtime.handle.status().phase == RuntimePhase::Reconfiguring
                {
                    owner.insert(hub_id, runtime);
                    continue;
                }
                // A runtime somebody is **watching** is not idle either, however
                // long ago it was last asked for: a window may sit and read it
                // for minutes. The hub knows how many are subscribed.
                if runtime.hub.has_watchers() {
                    owner.insert(hub_id, runtime);
                    continue;
                }
                taken.push((
                    runtime.handle.clone(),
                    runtime.binding.clone(),
                    runtime.hub.clone(),
                ));
            }
        }
        // The hub goes with its runtime **while this lock is held**: it holds
        // the session's snapshot, and a runtime created for that session in the
        // meantime would otherwise find a hub that is about to be forgotten —
        // and be left pointing at a hub the registry no longer knows.
        //
        // The lock order is headless → registry, and nothing takes them the
        // other way round.
        for (_, _, hub) in &taken {
            hubs().forget_hub(hub);
        }
        taken
    };
    for (handle, binding, hub) in candidates {
        // The stop itself is **not** awaited here: this runs on the request
        // path, and a runtime that will not stop would hold every request
        // behind it for the whole bound. It is stopped in the background, with
        // the same bound.
        tokio::spawn(async move {
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(5), handle.shutdown()).await;
            // Unbind through **this runtime's own hub**, not by looking the
            // binding's session up in the registry: the binding's session id is
            // the one it was bound under, and the runtime may have moved since —
            // looking that name up would find a different hub and leave this one
            // bound.
            let _ = hub.unbind_retired(&binding);
        });
    }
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
///
/// Keyed by the **hub id**, not by the binding id: a binding's id counts from
/// one *per hub*, so two hubs both have a binding with id 1 — a map keyed by
/// that would let one session's runtime overwrite another's, and the two would
/// be indistinguishable afterwards.
///
/// The session a runtime is in is read from its hub, which is the authority: it
/// rewrites the binding's session id when the runtime switches sessions, and
/// the copy this map holds is from bind time.
fn headless() -> &'static Mutex<std::collections::HashMap<u64, HeadlessRuntime>> {
    HEADLESS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// The turn a session's runtimes are started and handed over in.
///
/// Starting one can wait half a minute for an MCP server that does not answer, so
/// it does not hold the table of runtimes: every other conversation would wait
/// with it. Taken **before** the table, never while holding it.
async fn session_start(session: &str) -> tokio::sync::OwnedMutexGuard<()> {
    static STARTS: std::sync::Mutex<
        std::collections::BTreeMap<String, std::sync::Weak<Mutex<()>>>,
    > = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let turn = {
        let mut starts = STARTS.lock().unwrap_or_else(|error| error.into_inner());
        starts.retain(|_, turn| turn.strong_count() > 0);
        match starts.get(session).and_then(std::sync::Weak::upgrade) {
            Some(turn) => turn,
            None => {
                let turn = Arc::new(Mutex::new(()));
                starts.insert(session.to_string(), Arc::downgrade(&turn));
                turn
            }
        }
    };
    turn.lock_owned().await
}

/// Whether a live conversation has something left to go on with: a turn, or a goal, a
/// loop, a queue between two of them.
pub async fn has_unfinished_work() -> bool {
    headless()
        .lock()
        .await
        .values()
        .any(|runtime| runtime.handle.has_unfinished_work())
}

/// The session a headless runtime is in, as its hub now says.
fn headless_session(runtime: &HeadlessRuntime) -> String {
    runtime
        .hub
        .binding()
        .map(|binding| binding.session_id)
        .unwrap_or_else(|_| runtime.binding.session_id.clone())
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
    // Headless runtimes may be live for other sessions: the WebUI can open a
    // second conversation while the TUI shares its own. Only a runtime already
    // holding **this** session is in the way — two owners of one session are
    // still refused.
    if headless_owner
        .values()
        .any(|runtime| headless_session(runtime) == session_id)
    {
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
    // Headless runtimes may be live for other sessions (parallel WebUI
    // conversations); only one for **this** session is in the way.
    if owner
        .values()
        .any(|runtime| headless_session(runtime) == view.session_id)
    {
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

/// Whether the embedded runtime serves a request about `requested`.
///
/// A request that names no session is about the current one, which the embedded
/// runtime is; a request that names its session is too. A request for a
/// **different** session is a second conversation: it is served by a headless
/// runtime so both can run at once without navigating the terminal's runtime.
fn requested_is_embedded(requested: Option<&str>, embedded_session: &str) -> bool {
    requested.is_none_or(|requested| requested == embedded_session)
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
    // The replaced runtime answers for a different conversation now, so the
    // recorded results of the old one are not news for anyone: forget them and
    // let the host re-accumulate from the next turn (the semantics
    // [`crate::turn_outcome::reset`] documents — until now nothing called it).
    crate::turn_outcome::reset();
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
        // The runtime is gone, so its hub goes with it. A hub holds the
        // session's snapshot, its pending requests and its event stream —
        // leaving it in the registry would keep every session this daemon ever
        // served resident for as long as it runs.
        hubs().forget(&binding.session_id);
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
    // The hub registered under that name must still be **that** session's: a hub
    // that moved leaves its old name behind, and joining through it would give
    // the caller the view of the session it moved to.
    let hub = hubs()
        .existing(session)
        .filter(|hub| {
            hub.binding()
                .is_ok_and(|binding| binding.session_id == session)
        })
        .ok_or(HubError::Unbound)?;
    hub.join()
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

/// Number of live turns currently executing or parked for an interaction.
/// This is a read-only projection for host resource management; joining the
/// live stream would create a runtime when none exists and is not equivalent.
///
/// Every live session's, not only the current one's: with the terminal's
/// session and the WebUI's other conversations running side by side, a host
/// that read one hub would think the daemon idle while another session is
/// mid-turn.
pub fn active_count() -> usize {
    live_hubs()
        .iter()
        .filter(|hub| hub.turn_in_progress())
        .count()
}

/// The hubs of every live session — the registry's, and the one an unscoped
/// request reaches — each once.
fn live_hubs() -> Vec<Arc<LiveViewHub>> {
    let mut all = hubs().distinct();
    let unscoped = hub();
    if !all.iter().any(|seen| Arc::ptr_eq(seen, &unscoped)) {
        all.push(unscoped);
    }
    all
}

/// The hub that speaks for `session` now: registered under that name **and**
/// still bound to it. A hub that moved leaves its old name behind.
fn bound_hub(session: &str) -> Option<Arc<LiveViewHub>> {
    hubs().existing(session).filter(|hub| {
        hub.binding()
            .is_ok_and(|binding| binding.session_id == session)
    })
}

/// The binding of the runtime this process runs `session` on, if it does: the
/// terminal's, or one the WebUI opened beside it. [`binding`] answers for the
/// unscoped session only.
pub fn binding_in(session: &str) -> Option<LiveBinding> {
    bound_hub(session)
        .and_then(|hub| hub.binding().ok())
        .or_else(|| binding().ok())
        .filter(|binding| binding.session_id == session)
}

/// Give the runtime this process runs `session` on, if it does, the name a
/// person chose on a page. It commits the name to the live log, so the terminal
/// and every other page show it now; a session that is not open here reads it
/// from the index when it is opened. Returns whether a runtime took it.
pub async fn name_session(session: &str, name: &str) -> bool {
    let Some(binding) = binding_in(session) else {
        return false;
    };
    match hub_of(&binding) {
        Ok(hub) => hub.name_session(session, name).await.is_ok(),
        Err(_) => false,
    }
}

/// Whether switching a page to `session` opens that very conversation although
/// a runtime holds it: the runtime is this process's own. A lease only says
/// "held", which a page would otherwise read as "open in another terminal".
///
/// Without a terminal, a switch navigates the one bound runtime, so only its
/// own session qualifies. A session in one of the terminal's background slots
/// does not: opening it would change what the terminal shows.
pub fn opens_in_place(session: &str) -> bool {
    match embedded_binding() {
        Some(terminal) => terminal.session_id == session || bound_hub(session).is_some(),
        None => binding().is_ok_and(|binding| binding.session_id == session),
    }
}

/// Whether `session` runs in this process and waits for an answer. Its log says
/// so for a question, but never for an approval.
pub fn waits_for_answer(session: &str) -> bool {
    bound_hub(session).is_some_and(|hub| hub.waits_for_answer())
}

/// The working directory of the session `session`, when it has one.
///
/// A request that names a session is about **that** session, so it is served
/// from that session's directory — not from the daemon's current one, which may
/// be another project's.
pub fn working_dir_of(session: &str) -> Option<std::path::PathBuf> {
    hubs().working_dir_of(session)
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

/// Queue a browser's message to run after the current turn (issue #1909), in
/// the hub that owns `binding`.
pub async fn enqueue_confirmed_with_echo(
    binding: &crate::live_hub::LiveBinding,
    runtime_input: UserInput,
    echo_input: UserInput,
    client_input_id: String,
) -> Result<atomcode_coding::SubmitReceipt, HubError> {
    hub_of(binding)?
        .enqueue_confirmed_with_echo_for(binding, runtime_input, echo_input, client_input_id)
        .await
}

/// 引导 or remove one queued message of the session it names, or of the one a
/// request naming none is about — see [`dispatch_in_session`].
pub async fn queued_action(
    session: Option<&str>,
    client_input_id: String,
    action: atomcode_coding::QueuedAction,
) -> Result<bool, HubError> {
    let hub = match session {
        Some(session) => bound_hub(session).ok_or(HubError::Unbound)?,
        None => hub(),
    };
    hub.queued_action(client_input_id, action).await
}

pub fn accept_local_input(input: UserInput) -> Result<(), HubError> {
    hub().accept_local_input(input)
}

/// Answer a pending request, in the hub that raised it.
///
/// **The current session's hub**, and only that one. A pending request's id is
/// counted per runtime, so two sessions can hold the same number: looking the
/// id up across every hub and taking the first that has it would answer
/// whichever session was asked first — the wrong one's question, silently.
///
/// A caller that knows its session says so: [`respond_confirmed_in`] and
/// [`respond_approval_confirmed_in`] take the session and go straight there.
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

/// Answer a question, in the session that asked it.
///
/// `session` is the session the caller is answering for. It is not optional:
/// the pending request's id is counted per runtime, so two sessions can hold
/// the same number, and looking the id up across every hub would answer
/// whichever came first — the wrong session's question.
pub async fn respond_confirmed_in(
    session: &str,
    id: atomcode_kernel::event::RequestId,
    value: serde_json::Value,
) -> Result<(), HubError> {
    let hub = hubs().existing(session).ok_or(HubError::Unbound)?;
    hub.respond_confirmed(id, value).await
}

pub async fn resolve_policy_intervention(
    intervention_id: u64,
    action: atomcode_kernel::event::PolicyRecoveryAction,
) -> Result<(), HubError> {
    hub()
        .resolve_policy_intervention(intervention_id, action)
        .await
}

/// Resolve a security intervention in the session that raised it.
///
/// An intervention id is counted per runtime, like a request id: with more
/// than one conversation live, resolving it in "the current" session could
/// skip or retry a step in a conversation nobody was looking at.
pub async fn resolve_policy_intervention_in(
    session: &str,
    intervention_id: u64,
    action: atomcode_kernel::event::PolicyRecoveryAction,
) -> Result<(), HubError> {
    // The hub registered under that name must still be **that** session's: a hub
    // that moved leaves its old name behind.
    let hub = hubs()
        .existing(session)
        .filter(|hub| {
            hub.binding()
                .is_ok_and(|binding| binding.session_id == session)
        })
        .ok_or(HubError::Unbound)?;
    hub.resolve_policy_intervention(intervention_id, action)
        .await
}

/// The pending request of `kind` as the runtime raised it (id and payload).
///
/// In the current session's hub — see [`respond`].
/// The approval `token` was given out for, in whichever session raised it.
pub fn pending_approval(
    token: &str,
) -> Option<(atomcode_kernel::event::RequestId, serde_json::Value)> {
    hubs()
        .hub_with_pending_approval(token)?
        .pending_approval(token)
}

/// How many live-runtime requests of `kind` are blocked waiting for a person.
/// Across every live session, for the same reason [`active_count`] is: an
/// approval waiting in a conversation beside the terminal's is still waiting.
pub fn pending_count_of_kind(kind: &str) -> usize {
    live_hubs()
        .iter()
        .map(|hub| hub.pending_count_of_kind(kind))
        .sum()
}

pub fn cancel() -> Result<(), HubError> {
    hub().cancel()
}

pub async fn stoppable_turn(session: &str) -> Result<Option<(LiveBinding, u64)>, HubError> {
    let hub = hubs().existing(session).ok_or(HubError::Unbound)?;
    hub.stoppable_turn(session).await
}

pub async fn cancel_turn(
    session: &str,
    binding: &str,
    generation: u64,
    turn: u64,
) -> Result<(), HubError> {
    let hub = hubs().existing(session).ok_or(HubError::Unbound)?;
    hub.cancel_turn(session, binding, generation, turn).await
}

/// Cancel the turn of the session `session` names, or of the current one.
///
/// A window on another session must not cancel someone else's turn: with more
/// than one session live, "the current one" is whichever the daemon served last,
/// and the stop meant for this window's session would land on another's.
pub async fn cancel_confirmed_for(session: Option<String>) -> Result<(), HubError> {
    match session {
        Some(session) => {
            // The hub registered under that name must still be **that** session's:
            // a hub that moved leaves its old name behind, and cancelling through
            // it would stop the session it moved to — a different one.
            let hub = hubs()
                .existing(&session)
                .filter(|hub| {
                    hub.binding()
                        .is_ok_and(|binding| binding.session_id == session)
                })
                .ok_or(HubError::Unbound)?;
            hub.cancel_confirmed(Some(&session)).await
        }
        None => cancel_confirmed().await,
    }
}

pub async fn cancel_confirmed() -> Result<(), HubError> {
    hub().cancel_confirmed(None).await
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
///
/// `session` says which runtime to release. Without it, the **current** one is
/// released — but "current" is whichever session the daemon last served, which
/// may be another window's: a window whose session is wedged asked for the
/// escape hatch and got the other window's runtime killed instead, leaving its
/// own wedge in place. A caller that knows its session should say so.
pub async fn force_release(session: Option<String>) -> Result<bool, String> {
    // The runtime this call is about: the session it names, or the one a
    // request naming none is about. Another session's runtime is none of this
    // caller's business: it may be mid-turn on another project.
    let Some(session) = session.or_else(unscoped_session) else {
        return Ok(false);
    };
    // The terminal's runtime is the terminal's to own, not the daemon's to kill.
    // The conversations the WebUI runs beside it are the daemon's, and a wedged
    // one still needs this way out.
    if embedded_binding().is_some_and(|binding| binding.session_id == session) {
        return Err(t(Msg::WebLiveRuntimeOwnedProcessTuiForce).into());
    }
    let _start = session_start(&session).await;
    let old = {
        let mut owner = headless().lock().await;
        // Found by the session its hub now names: a runtime that switched
        // sessions is still the current session's runtime, and a map keyed by
        // the session id it was bound under would no longer find it.
        let Some(hub_id) = owner
            .values()
            .find(|runtime| headless_session(runtime) == session)
            .map(|runtime| runtime.hub.hub_id())
        else {
            return Ok(false);
        };
        let Some(old) = owner.remove(&hub_id) else {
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
        // Unbind through **this runtime's own hub**: the binding's session id is
        // the one it was bound under, and the runtime may have moved since —
        // looking that name up would find a different hub and leave this one
        // bound.
        let _ = old.hub.unbind_retired(&old.binding);
        // The runtime is gone, so its hub goes with it: a hub holds the
        // session's snapshot, its pending requests and its event stream, and a
        // daemon that serves many sessions would otherwise keep every one of
        // them resident.
        hubs().forget_hub(&old.hub);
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

/// Dispatch to the session it names, or to the current one.
///
/// A named session is the one the command is about: with more than one
/// session live, "the current one" is whichever was served last — another
/// window's. The hub must still be **that** session's: one that moved leaves
/// its old name behind, and dispatching through it would act on the session it
/// moved to.
pub fn dispatch_in_session(session: Option<&str>, command: DriverCommand) -> Result<(), HubError> {
    match session {
        Some(session) => {
            let hub = hubs()
                .existing(session)
                .filter(|hub| {
                    hub.binding()
                        .is_ok_and(|binding| binding.session_id == session)
                })
                .ok_or(HubError::Unbound)?;
            hub.dispatch(command)
        }
        None => hub().dispatch(command),
    }
}

pub(crate) async fn start_goal(binding: &LiveBinding, condition: String) -> Result<(), HubError> {
    hub_of(binding)?.start_goal(binding, condition).await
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
/// The model the running turn of `binding`'s session is on.
pub async fn current_turn_model(
    binding: &LiveBinding,
) -> Result<Option<atomcode_coding::runtime::RunningModelIdentity>, HubError> {
    hub_of(binding)?.current_turn_model().await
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

/// The approval mode of the session `session` names, if it is live.
pub fn current_mode_of(session: &str) -> Option<RuntimeMode> {
    bound_hub(session)?.current_mode()
}

/// Set the approval mode of the session `session` names — only that one.
///
/// The mode decides what runs without asking, so it is the one setting that
/// must never reach another conversation: a WebUI tab switching its own
/// session to Auto must not switch the terminal's.
pub async fn set_mode_in(session: &str, mode: RuntimeMode) -> Result<(), HubError> {
    bound_hub(session)
        .ok_or(HubError::Unbound)?
        .set_mode(mode)
        .await
}

/// The model the session `session` names is on, if it is live.
pub async fn model_selection_of(
    session: &str,
) -> Result<atomcode_config::mode_models::ModeSelection, HubError> {
    bound_hub(session)
        .ok_or(HubError::Unbound)?
        .model_selection()
        .await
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

pub async fn update_reasoning_effort(
    expected: &LiveBinding,
    next: atomcode_coding::CodingAgentConfig,
    fingerprint: String,
) -> Result<(), HubError> {
    hub_of(expected)?
        .update_reasoning_effort(expected, next, fingerprint)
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

/// Whether the runtime `expected` names already runs on `provider` as `config`
/// describes it. A mode bound to a model moves the runtime there by itself,
/// with the effort bound to that mode; reloading the same configuration over
/// it would throw that effort away.
pub async fn runs_on(expected: &LiveBinding, provider: &str, fingerprint: &str) -> bool {
    let Ok(hub) = hub_of(expected) else {
        return false;
    };
    match hub.configuration(expected).await {
        Ok(running) => holds_provider(&running, provider, fingerprint),
        Err(_) => false,
    }
}

fn holds_provider(
    running: &atomcode_coding::CodingAgentConfig,
    provider: &str,
    fingerprint: &str,
) -> bool {
    running.provider_name == provider
        && running
            .subagent_config
            .as_deref()
            .and_then(|config| provider_fingerprint(config, provider).ok())
            .is_some_and(|held| held == fingerprint)
}

pub use atomcode_config::provider_fingerprint::provider_fingerprint;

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
                    HubError::RuntimeRejected(
                        t(Msg::WebSessionNavigationFailed {
                            error: &error.to_string(),
                        })
                        .into_owned(),
                    )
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
                HubError::RuntimeRejected(
                    t(Msg::WebSessionNotFoundCatalog {
                        session_id: &format!("{:?}", session_id),
                    })
                    .into_owned(),
                )
            })?,
    };
    let target_dir = PathBuf::from(&prepared.meta.working_dir);
    // A copy is resumed under its own id; the original stays where it is.
    let resumed_id = prepared.meta.id.clone();
    let copy = prepared
        .forked_from
        .as_ref()
        .map(|_| prepared.lease.clone());
    let changed = match current
        .resume_session_with_lease(resumed_id, target_dir, prepared.lease)
        .await
    {
        Ok(changed) => changed,
        Err(error) => {
            if let Some(copy) = copy {
                atomcode_coding::runtime::discard_refused_copy(copy).await;
            }
            return Err(error);
        }
    };
    Ok(Resumed {
        changed,
        forked_from: prepared.forked_from,
    })
}

/// Move the embedded terminal to `session`, for a page that follows it.
///
/// `Ok(None)` leaves the terminal where it is and the caller to its usual path:
/// there is no terminal, it holds the session already, or — unless the person
/// asked for exactly this (`now`) — the session is somebody else's view or is
/// working on a runtime beside the terminal, which moving it would disturb, or
/// the terminal cannot leave its own: a question on its screen stays there.
///
/// A session the WebUI runs beside the terminal is handed over: that runtime is
/// stopped first, or its lease would make the terminal open a copy. No runtime of
/// the session is started until the terminal has arrived, so a page reconnecting
/// to it in between cannot take the lease back.
pub async fn move_terminal_to(session: String, now: bool) -> Result<Option<Resumed>, HubError> {
    // Detached: a browser that goes away must not leave the handover half done.
    tokio::spawn(async move {
        let _start = session_start(&session).await;
        let mut owner = headless().lock().await;
        match embedded_binding() {
            Some(terminal) if terminal.session_id != session && !terminal_holds(&session) => {}
            _ => return Ok(None),
        }
        let beside = owner
            .iter()
            .find(|(_, runtime)| headless_session(runtime) == session)
            .map(|(hub_id, runtime)| (*hub_id, runtime.hub.clone()));
        if let Some((hub_id, hub)) = beside {
            if !now && hub.has_watchers() {
                return Ok(None);
            }
            if hub.work_in_progress() {
                return if now {
                    Err(HubError::ActiveTurn)
                } else {
                    Ok(None)
                };
            }
            if let Some(runtime) = owner.remove(&hub_id) {
                let _ = hub.unbind_retired(&runtime.binding);
                hubs().forget_hub(&hub);
                if !matches!(
                    tokio::time::timeout(FORCE_RELEASE_SHUTDOWN_TIMEOUT, runtime.handle.shutdown())
                        .await,
                    Ok(Ok(_))
                ) {
                    return Err(HubError::RuntimeRejected(
                        t(Msg::WebSessionNotHandedTerminal {
                            session: &session.to_string(),
                        })
                        .into_owned(),
                    ));
                }
            }
        }
        match resume_or_fork_session(session).await {
            Err(HubError::ActiveTurn) if !now => Ok(None),
            resumed => resumed.map(Some),
        }
    })
    .await
    .map_err(|error| {
        HubError::RuntimeRejected(
            t(Msg::WebSessionNavigationFailed {
                error: &error.to_string(),
            })
            .into_owned(),
        )
    })?
}

/// The session a conversation opened beside the terminal runs in: `session`
/// itself, or — when another atomcode process holds it — a copy of it, the same
/// way [`resume_or_fork_session`] answers for the session being navigated.
///
/// Keep the fork leased until the runtime takes over or cleanup finishes.
pub fn session_to_open_beside(session: &str, around: &Path) -> Result<OpenBeside, HubError> {
    let project_bucket = atomcode_capabilities::session::SessionManager::project_hash(
        around,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let prepared = match crate::legacy_convert::prepare_catalog_session_resume_or_fork_in_project(
        &project_bucket,
        session,
    ) {
        Ok(Some(prepared)) => prepared,
        Err(error) => return Err(HubError::RuntimeRejected(error.to_string())),
        Ok(None) => {
            crate::legacy_convert::prepare_catalog_session_resume_or_fork_any_project(session)
                .map_err(|error| HubError::RuntimeRejected(error.to_string()))?
                .ok_or_else(|| {
                    HubError::RuntimeRejected(
                        t(Msg::WebSessionNotFoundCatalog2 {
                            session: &format!("{:?}", session),
                        })
                        .into_owned(),
                    )
                })?
        }
    };
    let opened = OpenBeside {
        id: prepared.meta.id.clone(),
        pending_lease: prepared.forked_from.as_ref().map(|_| prepared.lease),
        forked_from: prepared.forked_from,
        working_dir: PathBuf::from(&prepared.meta.working_dir),
    };
    Ok(opened)
}

/// What [`session_to_open_beside`] found: the session to open, and — for a copy —
/// the one it was copied from.
#[derive(Debug)]
pub struct OpenBeside {
    pending_lease: Option<atomcode_capabilities::session::SessionLease>,
    pub id: String,
    pub forked_from: Option<String>,
    working_dir: PathBuf,
}

impl OpenBeside {
    /// Take back a copy nothing could be opened on, so a failed open leaves no
    /// conversation behind that the person never saw. The session itself, when
    /// it was not a copy, is not this call's to delete.
    pub fn discard_copy(self) {
        let Some(lease) = self.pending_lease else {
            return;
        };
        let manager = atomcode_capabilities::session::SessionManager::for_project(
            &self.working_dir,
            &atomcode_coding::config::product_dirs_from_env(),
        );
        let deleted = manager.delete(&lease);
        if let Err(error) = deleted {
            tracing::warn!(copy = %self.id, %error, "could not take back an unopened session copy");
        }
    }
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

/// Only runtimes serving this project's /mcp/status need to reconnect.
/// A project without a live connection reads trust on its next prepare.
pub(crate) async fn reload_trusted_project(project: &Path) -> Result<(), HubError> {
    let mut failure = None;
    for hub in hubs().distinct() {
        match hub.binding() {
            Ok(binding) if binding.working_dir == project => {
                if let Err(error) = hub.reload_capabilities_for(Some(&binding)).await {
                    failure = Some(error);
                }
            }
            Ok(_) => {}
            Err(HubError::Unbound) => {}
            Err(error) => failure = Some(error),
        }
    }
    failure.map_or(Ok(()), Err)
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

pub(crate) async fn mcp_server_action(
    session: &str,
    server: String,
    action: atomcode_coding::parts::McpAction,
) -> Result<(), HubError> {
    let hub = hubs().existing(session).ok_or(HubError::Unbound)?;
    hub.mcp_server_action(session, server, action).await
}

/// The live sessions whose `server` comes from the user's own file. Asked before
/// that file changes: afterwards a removed server is in nobody's list.
pub(crate) async fn sessions_with_user_mcp_server(
    server: &str,
) -> Vec<Arc<crate::live_hub::LiveViewHub>> {
    let mut found = Vec::new();
    for hub in hubs().distinct() {
        if hub.has_user_mcp_server(server).await {
            found.push(hub);
        }
    }
    found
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
        .ok_or_else(|| {
            t(Msg::WebSessionNotFound3 {
                session_id: &format!("{:?}", session_id),
            })
            .into_owned()
        })
}

async fn bind_after_mcp_ready<T, E>(
    readiness: impl std::future::Future<Output = Result<(), E>>,
    bind: impl FnOnce() -> Result<T, String>,
) -> Result<T, String>
where
    E: std::fmt::Debug,
{
    readiness.await.map_err(|error| {
        t(Msg::WebMcpReadinessWaitFailed {
            error: &format!("{:?}", error),
        })
        .into_owned()
    })?;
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
    /// The session's lease is held by another runtime — another atomcode
    /// process, as a rule. Known from the store's own error, not its wording:
    /// it is what lets a caller open a copy, and only this refusal may.
    session_in_use: bool,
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

    /// Whether the runtime was refused because another runtime holds the
    /// session's lease.
    pub fn session_in_use(&self) -> bool {
        self.session_in_use
    }

    fn from_start(error: atomcode_coding::RuntimeStartError) -> Self {
        let session_in_use = match &error {
            atomcode_coding::RuntimeStartError::SessionInUse { .. } => true,
            atomcode_coding::RuntimeStartError::Prepare(error) => error
                .get_ref()
                .and_then(|source| {
                    source.downcast_ref::<atomcode_capabilities::session::SessionStoreError>()
                })
                .is_some_and(|error| {
                    matches!(
                        error,
                        atomcode_capabilities::session::SessionStoreError::SessionInUse { .. }
                    )
                }),
            _ => false,
        };
        Self {
            message: error.to_string(),
            occupant: None,
            session_in_use,
        }
    }
}

impl From<String> for LiveJoinError {
    fn from(message: String) -> Self {
        Self {
            message,
            occupant: None,
            session_in_use: false,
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
        session_in_use: false,
    }
}

pub async fn ensure_headless_runtime(
    working_dir: PathBuf,
    telemetry: Arc<Telemetry>,
    provider_name: String,
    mode: RuntimeMode,
    requested_session_id: Option<String>,
) -> Result<LiveJoin, LiveJoinError> {
    ensure_headless_with_lease(
        working_dir,
        telemetry,
        provider_name,
        mode,
        requested_session_id,
        None,
    )
    .await
}

pub(crate) async fn ensure_headless_with_lease(
    working_dir: PathBuf,
    telemetry: Arc<Telemetry>,
    provider_name: String,
    mode: RuntimeMode,
    requested_session_id: Option<String>,
    pending_copy: Option<&mut OpenBeside>,
) -> Result<LiveJoin, LiveJoinError> {
    if let Some(binding) = embedded_binding() {
        // The embedded runtime belongs to the in-process TUI. A request about
        // its session joins that view; a request about **another** session is
        // a second conversation, and it gets a headless runtime of its own
        // below. That is the same parallel-session behaviour the daemon has:
        // one runtime per session, each browser window on its own. The TUI's
        // runtime is not navigated, so neither window interrupts the other.
        if requested_is_embedded(requested_session_id.as_deref(), &binding.session_id) {
            // Join the embedded session's own hub, not the registry's current
            // one: serving another session headlessly moves `current` there,
            // and an unscoped request (`GET /live`) still means the TUI's view.
            return join_for(&binding.session_id).map_err(|error| {
                t(Msg::WebLiveHubJoinFailed {
                    error: &format!("{:?}", error),
                })
                .into_owned()
                .into()
            });
        }
    }

    // Which session this request is about: the one it names, or the current
    // one. A request that names a session is about THAT session — so a second
    // window on another project does not disturb the first one's runtime.
    let target = match requested_session_id.as_deref() {
        Some(id) => Some(id.to_string()),
        None => hubs().current_session(),
    };

    // One start at a time for a session. Another conversation's does not wait.
    let _start = match target.as_deref() {
        Some(session) => Some(session_start(session).await),
        None => None,
    };

    // The runtimes this daemon started and is not serving any more. A daemon
    // that serves many sessions would otherwise hold one runtime — and the
    // session's snapshot with it — for every session it ever opened.
    //
    // The sweep is **not** on this path: it walks the whole table, and every
    // request would pay for it. It runs when a runtime is added — the moment
    // the table can have outgrown its limit.
    let mut owner = headless().lock().await;

    // The runtime that is in that session, if this daemon started one. Found by
    // the session its hub now names — the hub is the authority on which
    // session its runtime is in, and it changes when the runtime switches.
    let runtime_in = |owner: &std::collections::HashMap<u64, HeadlessRuntime>, session: &str| {
        owner
            .values()
            .find(|runtime| headless_session(runtime) == session)
            .map(|runtime| runtime.hub.hub_id())
    };

    // isolated_workspace 会话的元数据写在其隔离目录对应的 bucket，而入参
    // working_dir 是 daemon 全局 cwd。runtime 的 working_dir 决定 agent 的
    // 文件落盘位置：必须解析到会话自己绑定的目录，并在复用判断、runtime
    // 配置、hub 绑定三处保持一致，否则会写到 workspace 根或误判不可复用。
    let effective_working_dir = requested_session_id
        .as_deref()
        .and_then(|id| {
            crate::resolve_session_by_id(&id)
                .ok()
                .flatten()
                .map(|entry| entry.meta.working_dir)
        })
        .unwrap_or_else(|| working_dir.clone());
    let can_reuse = target
        .as_ref()
        .and_then(|id| runtime_in(&owner, id))
        .and_then(|hub_id| owner.get(&hub_id))
        .is_some_and(|current| {
            current.binding.working_dir == effective_working_dir
                && requested_session_id
                    .as_deref()
                    .is_none_or(|requested| requested == headless_session(current))
        });
    if can_reuse {
        let id = target.expect("a reusable runtime has a session");
        // Touch it, so the sweep below keeps the one that is in use — and make
        // it the daemon's current session: a request that names no session
        // (`/live/goal/*`, `/live/compact`) is about the one being served now,
        // and without this it would go to whichever session was served last.
        if let Some(hub_id) = runtime_in(&owner, &id) {
            if let Some(runtime) = owner.get_mut(&hub_id) {
                runtime.last_used = std::time::Instant::now();
            }
        }
        hubs().set_current(&id);
        return join_for(&id).map_err(|error| {
            t(Msg::WebLiveHubJoinFailed {
                error: &format!("{:?}", error),
            })
            .into_owned()
            .into()
        });
    }

    // The session's own runtime, if it had one: it is replaced, but only that
    // one. Another session's runtime keeps running.
    let old = target
        .as_ref()
        .and_then(|id| runtime_in(&owner, id))
        .and_then(|hub_id| owner.remove(&hub_id));
    if let Some(old) = old {
        let phase = old.handle.status().phase;
        if matches!(
            phase,
            RuntimePhase::InTurn | RuntimePhase::WaitingApproval | RuntimePhase::Reconfiguring
        ) {
            let refused = occupied_by(&old.binding, phase);
            owner.insert(old.hub.hub_id(), old);
            return Err(refused);
        }
        // Out of the table; stopping it is only this session's wait.
        drop(owner);
        old.handle
            .shutdown()
            .await
            .map_err(|_| t(Msg::WebFailedStopPreviousLiveRuntime).into_owned())?;
        // Shut down, so there is no turn left to protect: a `turn_active` the
        // hub still holds only means the terminal event never reached it, and
        // the plain `unbind` would refuse — leaving this dead runtime bound and
        // the bind below rejected. Someone else's binding is not ours to clear.
        //
        // Unbind through **this runtime's own hub**: the binding's session id
        // is the one it was bound under, and the runtime may have moved since —
        // looking that name up would find a different hub and leave this one
        // bound.
        match old.hub.unbind_retired(&old.binding) {
            Ok(()) | Err(HubError::Unbound) | Err(HubError::StaleBinding) => {}
            Err(error) => {
                return Err(t(Msg::WebFailedUnbindPreviousLiveRuntime {
                    error: &format!("{:?}", error),
                })
                .into_owned()
                .into())
            }
        }
    } else {
        drop(owner);
    }

    let config =
        atomcode_config::config::Config::load(&atomcode_config::config::Config::default_path())
            .map_err(|error| error.to_string())?;
    if !config.selection_exists(&provider_name) {
        return Err(t(Msg::ConfigProviderNotFound {
            provider_name: &format!("{:?}", provider_name),
        })
        .into_owned()
        .into());
    }
    let provider_fingerprint = provider_fingerprint(&config, &provider_name)?;
    let runtime_config: CodingRuntimeConfig = crate::live_api::live_runtime_config(
        &config,
        &provider_name,
        &effective_working_dir,
        telemetry,
    );
    let (runtime, _) = if let Some(copy) = pending_copy.as_deref() {
        let lease = copy
            .pending_lease
            .as_ref()
            .ok_or_else(|| t(Msg::WebMissingPendingForkLease).into_owned())?;
        if requested_session_id.as_deref() != Some(lease.id()) {
            return Err(t(Msg::WebForkLeaseNotMatchRequestedSession)
                .into_owned()
                .into());
        }
        crate::kernel_runtime::start_fork_runtime(runtime_config, lease.clone()).await
    } else {
        let session_mode = match requested_session_id {
            Some(id) => atomcode_coding::SessionMode::ExternalSnapshot {
                snapshot: load_snapshot(&effective_working_dir, &id)?,
                id,
            },
            None => atomcode_coding::SessionMode::Fresh,
        };
        crate::start_native_runtime_with_session(runtime_config, session_mode).await
    }
    .map_err(LiveJoinError::from_start)?;
    let CodingRuntime {
        handle,
        mut events,
        task,
        ..
    } = runtime;
    // Taken once the servers are in, and before the runtime is published: nothing
    // may be awaited between binding it and putting it in the table, or a request
    // given up there would leave a bound runtime nobody owns.
    let mut owner = None;
    let binding = async {
        handle.set_mode(mode).await.map_err(|error| {
            t(Msg::WebFailedSetLiveMode {
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        // Publish the initial runtime view only after MCP is ready or has timed
        // out. Use the session's own hub, never an alias bound to another agent.
        bind_after_mcp_ready(
            async {
                let ready = handle
                    .wait_mcp_ready(atomcode_capabilities::mcp::CONNECT_TIMEOUT)
                    .await;
                owner = Some(headless().lock().await);
                ready
            },
            || {
                let mut view = handle.live_view().map_err(|error| error.to_string())?;
                // SetMode has acknowledged the mode. Its observation may still
                // be queued, and an unchanged mode produces no observation.
                view.mode = mode;
                let session_id = &view.session_id;
                let session_hub = hubs()
                    .existing(session_id)
                    .filter(|hub| {
                        hub.binding()
                            .is_ok_and(|binding| binding.session_id == *session_id)
                    })
                    .unwrap_or_else(|| hub_for(session_id));
                session_hub
                    .bind_live_view(
                        view,
                        provider_name,
                        provider_fingerprint,
                        Arc::new(handle.clone()),
                    )
                    .map(|binding| (binding, session_hub))
                    .map_err(|error| {
                        t(Msg::WebLiveHubBindFailed {
                            error: &format!("{:?}", error),
                        })
                        .into_owned()
                    })
            },
        )
        .await
    }
    .await;
    let (binding, session_hub) = match binding {
        Ok(binding) => binding,
        Err(error) => {
            drop(owner);
            if let Err(shutdown_error) = handle.shutdown().await {
                // An unconfirmed shutdown may leave the runtime writing.
                if let Some(copy) = pending_copy {
                    copy.pending_lease = None;
                }
                tracing::warn!(%shutdown_error, "failed to stop an unbound live runtime");
            }
            return Err(error.into());
        }
    };
    // Binding publishes the runtime. A later join can still fail (for
    // example after a concurrent release), but the copy is no longer ours
    // to delete, even if that runtime has already released its own lease.
    if let Some(copy) = pending_copy {
        copy.pending_lease = None;
    }
    let event_binding = binding.clone();
    let event_handle = handle.clone();
    let event_hub = session_hub.clone();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            let session_change = match &event.event {
                atomcode_coding::CodingRuntimeEvent::SessionChanged(changed) => {
                    Some((changed.session_id.clone(), changed.working_dir.clone()))
                }
                _ => None,
            };
            match event_hub.publish(&event_binding, event) {
                Ok(()) => {}
                Err(HubError::StaleEvent) => {
                    tracing::warn!("discarded stale live runtime event");
                    continue;
                }
                Err(error) => {
                    tracing::warn!("stopping live event forwarding: {error:?}");
                    break;
                }
            }
            if let Some((Some(session_id), working_dir)) = session_change {
                match event_handle.snapshot().await {
                    Ok(snapshot) => {
                        if let Err(error) = event_hub.commit_runtime_snapshot(
                            &event_binding,
                            session_id,
                            working_dir,
                            snapshot.as_ref().clone(),
                        ) {
                            tracing::warn!("live session snapshot commit failed: {error:?}");
                            break;
                        }
                    }
                    Err(error) => {
                        tracing::warn!("live runtime session snapshot unavailable: {error}");
                    }
                }
            }
        }
        let _ = task.await;
    });
    let runtime_session = binding.session_id.clone();
    let hub_id = session_hub.hub_id();
    let mut owner = owner.expect("a runtime is bound with the table held");
    owner.insert(
        hub_id,
        HeadlessRuntime {
            binding,
            handle,
            hub: session_hub.clone(),
            last_used: std::time::Instant::now(),
        },
    );
    drop(owner);
    // The sweep runs **here**, at the moment the table can have outgrown its
    // limit — not on the request path. Every request would otherwise pay for
    // a walk of the whole table, and a daemon whose candidates all refuse to
    // go (a turn running, a window watching) would pay it on every request
    // for ever.
    if headless_over_limit().await {
        evict_idle_runtimes(Some(&runtime_session)).await;
    }
    join_for(&runtime_session).map_err(|error| {
        t(Msg::WebLiveHubJoinFailed {
            error: &format!("{:?}", error),
        })
        .into_owned()
        .into()
    })
}

#[cfg(test)]
mod tests {
    use super::bind_after_mcp_ready;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// A mode bound to a model moves the runtime there with the bound effort,
    /// and the next message names that model. It is already on it: reloading
    /// put the model's own effort back and lost the one bound to the mode.
    #[test]
    fn a_runtime_moved_by_its_mode_is_not_reloaded_over_the_same_configuration() {
        let mut config: atomcode_config::config::Config = toml::from_str(
            r#"
            default_provider = "fast"
            [providers.fast]
            type = "openai"
            api_key = "k"
            model = "fast-wire"
            [providers.deep]
            type = "openai"
            api_key = "k"
            model = "deep-wire"
            reasoning_effort_levels = ["low", "high"]
            "#,
        )
        .unwrap();
        let telemetry = atomcode_telemetry::Telemetry::init(
            atomcode_telemetry::config::ResolvedConfig {
                state: atomcode_telemetry::config::TelemetryState::Disabled("test"),
                endpoint: String::new(),
                atomcode_dir: std::env::temp_dir(),
            },
            "test".into(),
        );
        let running = crate::kernel_runtime::coding_config_from_runtime(
            &crate::live_api::chat_runtime_config(
                &config,
                "deep",
                std::path::Path::new("/work"),
                telemetry,
            ),
        );
        let now = |config: &atomcode_config::config::Config, provider: &str| {
            super::provider_fingerprint(config, provider).unwrap()
        };

        assert!(super::holds_provider(
            &running,
            "deep",
            &now(&config, "deep")
        ));
        // Another model, or a configuration edited since, still reloads.
        assert!(!super::holds_provider(
            &running,
            "fast",
            &now(&config, "fast")
        ));
        config.providers.get_mut("deep").unwrap().api_key = Some("rotated".into());
        assert!(!super::holds_provider(
            &running,
            "deep",
            &now(&config, "deep")
        ));
    }

    /// Refused because another runtime is busy: the refusal says **which one
    /// and doing what**. "cannot replace an active live runtime" alone left an
    /// operator with every health check green and no way to see that session X
    /// was parked on an approval nobody could answer.
    #[test]
    fn a_refused_rebind_names_the_runtime_in_the_way() {
        let binding = crate::live_hub::LiveBinding {
            hub_id: 1,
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

    /// A request about the embedded session joins it; a request that names a
    /// different session is a second conversation and gets its own runtime
    /// instead of being refused.
    #[test]
    fn only_the_embedded_session_is_served_by_the_embedded_runtime() {
        assert!(super::requested_is_embedded(None, "session-a"));
        assert!(super::requested_is_embedded(Some("session-a"), "session-a"));
        assert!(!super::requested_is_embedded(
            Some("session-b"),
            "session-a"
        ));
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

pub(crate) fn plugin_command_target(
    session: &str,
) -> Result<
    (
        atomcode_coding::RuntimeGeneration,
        atomcode_coding::CodingRuntimeHandle,
    ),
    HubError,
> {
    hub().plugin_command_target(session)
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
    // The token names the approval request exactly, so the hub that raised it
    // is found by that — not by the daemon's **current** session, which with
    // more than one session live is whichever was served last. Answering
    // through it would answer nobody, and the approval would wait for ever.
    match hubs().hub_with_pending_approval(token) {
        Some(hub) => {
            hub.respond_approval_confirmed(id, token, call_id, value, persist)
                .await
        }
        None => {
            hub()
                .respond_approval_confirmed(id, token, call_id, value, persist)
                .await
        }
    }
}

/// Answer an approval, in the session that raised it.
///
/// `session` is the session the caller is answering for. It is not optional:
/// the pending request's id is counted per runtime, so two sessions can hold the
/// same number, and looking the id up across every hub would answer whichever
/// came first — the wrong session's approval.
pub async fn respond_approval_confirmed_in(
    session: &str,
    id: u64,
    token: &str,
    call_id: &str,
    value: serde_json::Value,
    persist: bool,
) -> Result<(), crate::live_hub::HubError> {
    let hub = hubs()
        .existing(session)
        .ok_or(crate::live_hub::HubError::Unbound)?;
    hub.respond_approval_confirmed(id, token, call_id, value, persist)
        .await
}

/// [`pending_approval`] of the session `session` only.
pub fn pending_approval_of(
    session: &str,
    token: &str,
) -> Option<(atomcode_kernel::event::RequestId, serde_json::Value)> {
    // The hub must still be **this** session's: a hub that moved leaves its old
    // name behind, and reading through it would hand back the pending request
    // of the session it moved to.
    let hub = hubs().existing(session).filter(|hub| {
        hub.binding()
            .is_ok_and(|binding| binding.session_id == session)
    })?;
    hub.pending_approval(token)
}
