use atomcode_config::i18n::{t, Msg};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use atomcode_coding::{
    CodingRuntimeEvent, CodingRuntimeHandle, DriverCommand, RuntimePhase, RuntimeStatus,
    RuntimeUnavailable, SequencedRuntimeEvent, SubmitReceipt, TurnCompletion, UserInput,
};
use atomcode_kernel::event::{AgentEvent, PolicyRecoveryAction, RequestId};
use atomcode_kernel::message::SessionSnapshot;
use tokio::sync::broadcast;

const BROADCAST_CAPACITY: usize = 1024;

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LiveGoalAction {
    Pause,
    Remove,
}

pub trait LiveRuntimeControl: Send + Sync {
    fn status(&self) -> RuntimeStatus;
    fn dispatch(&self, command: DriverCommand) -> Result<(), RuntimeUnavailable>;
    fn handle(&self) -> Option<CodingRuntimeHandle>;
}

impl LiveRuntimeControl for CodingRuntimeHandle {
    fn status(&self) -> RuntimeStatus {
        CodingRuntimeHandle::status(self)
    }

    fn dispatch(&self, command: DriverCommand) -> Result<(), RuntimeUnavailable> {
        CodingRuntimeHandle::dispatch(self, command)
    }

    fn handle(&self) -> Option<CodingRuntimeHandle> {
        Some(self.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveBinding {
    /// The hub's own id, unique across the process.
    ///
    /// A binding's `id` is counted **per hub**, so two hubs both have a binding
    /// with id 1 — it says which binding within its hub, not which hub. This one
    /// says which hub, and it is what makes a binding findable.
    pub hub_id: u64,
    pub id: u64,
    pub generation: u64,
    pub session_id: String,
    pub working_dir: PathBuf,
    pub provider: String,
    pub provider_fingerprint: String,
}

impl LiveBinding {
    /// A browser may retain a receipt across daemon restarts. The numeric
    /// binding counter starts at one again in the replacement process.
    pub fn receipt_id(&self) -> String {
        static INSTANCE: std::sync::OnceLock<uuid::Uuid> = std::sync::OnceLock::new();
        format!("{}:{}", INSTANCE.get_or_init(uuid::Uuid::new_v4), self.id)
    }
}

/// One MCP server of the live runtime, as [`LiveViewHub::mcp_servers`] reports it.
#[derive(Clone, Debug)]
pub struct LiveMcpServer {
    pub name: String,
    pub status: atomcode_capabilities::mcp::ServerStatus,
    /// How many of its tools the model is offered right now.
    pub published_tools: usize,
}

#[derive(Clone, Debug)]
pub enum LiveViewEvent {
    InputAccepted {
        input: UserInput,
        client_input_id: Option<String>,
        /// The turn opened by this input. Steers keep their own input identity.
        turn_id: Option<u64>,
    },
    /// Browser-facing correlation for a kernel steer acknowledgement. The raw
    /// runtime event is still published for embedded drivers such as the TUI;
    /// this additive projection keeps transport identity out of the kernel.
    Steered {
        count: usize,
        inputs: Vec<atomcode_kernel::event::SteeredInput>,
        client_input_ids: Vec<Option<String>>,
    },
    CommandOutput(String),
    /// A browser's message was handed back by the runtime, so the browser that
    /// wrote it puts the words back in its composer: one that was queued (the
    /// turn before it was stopped or failed, or the agent went away), or one that
    /// was stopped while a hook was still judging it. The latter was already
    /// echoed, and every view takes it off again.
    QueueWithdrawn {
        client_input_id: String,
        input: UserInput,
    },
    /// A driver successfully delivered the response for a previously published
    /// runtime request. This is view coordination owned by the live hub, not a
    /// second runtime terminal: peers use it to dismiss the matching prompt.
    RequestResolved {
        request_id: RequestId,
        kind: String,
    },
    Runtime(CodingRuntimeEvent),
}

#[derive(Clone, Debug)]
pub struct LiveObservation {
    /// Monotonic time the hub first saw this event, preserved across joins.
    pub observed_at: tokio::time::Instant,
    pub binding_id: u64,
    pub generation: u64,
    pub cursor: u64,
    pub event: LiveViewEvent,
    /// A session change that left the previous session's runtime to itself,
    /// rather than moving that runtime: what was queued there still runs.
    pub handed_over: bool,
}

pub struct LiveJoin {
    pub binding: LiveBinding,
    pub snapshot: Arc<SessionSnapshot>,
    pub mode: atomcode_coding::RuntimeMode,
    pub model: Option<String>,
    /// Latest Goal controller state. Unlike turn replay, this must survive a
    /// completed turn so late `/live` subscribers can restore the Goal UI.
    pub goal_progress: Option<atomcode_coding::GoalProgress>,
    pub loop_progress: Option<atomcode_coding::LoopProgress>,
    pub pending_turn_model: Option<atomcode_coding::runtime::RunningModelIdentity>,
    pub replay: Vec<LiveObservation>,
    /// Messages browsers queued here that were handed back, oldest first.
    pub withdrawn: Vec<(String, UserInput)>,
    pub receiver: broadcast::Receiver<LiveObservation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreshSessionOutcome {
    pub changed: atomcode_coding::SessionChanged,
    /// The runtime transition is already committed when this is populated.
    /// Callers must not report the operation as wholly rejected or retry the
    /// transition against the replacement runtime.
    pub projection_error: Option<HubError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubError {
    Unbound,
    StaleBinding,
    StaleEvent,
    RuntimeUnavailable,
    RuntimeGenerationChanged {
        expected: u64,
        actual: u64,
    },
    UnknownRequest(RequestId),
    ActiveTurn,
    NoActiveTurn,
    /// The session's MCP is paused, so none of its servers can be started.
    McpPaused,
    SnapshotUnavailable(String),
    RuntimeRejected(String),
}

impl HubError {
    /// What a page decides by; the sentence is only for reading.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Unbound => Some("unbound"),
            Self::RuntimeUnavailable => Some("runtime_unavailable"),
            _ => None,
        }
    }
}

/// What a person is told: what is the matter and what to do, never the variant.
impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use atomcode_i18n::product::{t, Msg};
        let said = match self {
            Self::Unbound => t(Msg::WebCodingRuntimeAttachedProjectYetStart),
            Self::StaleBinding => t(Msg::WebRuntimeBindingStaleSessionReplacedRefresh),
            Self::StaleEvent | Self::RuntimeGenerationChanged { .. } => {
                t(Msg::WebRuntimeStateChangedWhileRequestFlight)
            }
            Self::RuntimeUnavailable => t(Msg::WebCodingRuntimeUnavailableRestartDaemonOpen),
            Self::UnknownRequest(_) => t(Msg::WebRequestNoLongerWaiting),
            Self::ActiveTurn => t(Msg::WebCurrentSessionStillWorkingTurnCompaction),
            Self::NoActiveTurn => t(Msg::WebNothingRunning),
            Self::McpPaused => t(Msg::WebMcpPausedSessionResumeFirst),
            Self::SnapshotUnavailable(reason) | Self::RuntimeRejected(reason) => reason.into(),
        };
        f.write_str(&said)
    }
}

struct BoundRuntime {
    identity: LiveBinding,
    control: Arc<dyn LiveRuntimeControl>,
}

/// A request the runtime is waiting on, as the runtime raised it. The payload is
/// kept so an answer can act on what was actually asked (e.g. which tool an
/// approval is for) rather than on what a client claims alongside its answer.
struct PendingRequest {
    approval_id: Option<String>,
    kind: String,
    payload: serde_json::Value,
}

impl PendingRequest {
    fn claim_approval(&mut self, token: &str, call_id: &str) -> Result<Option<String>, ()> {
        if self.kind != atomcode_capabilities::tools::APPROVAL_KIND
            || self.approval_id.as_deref() != Some(token)
            || self
                .payload
                .get("call_id")
                .and_then(serde_json::Value::as_str)
                != Some(call_id)
        {
            return Err(());
        }
        self.approval_id = None;
        Ok(self
            .payload
            .get("tool")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned))
    }
}

#[cfg(test)]
#[test]
fn approval_claim_requires_the_exact_single_use_token() {
    let mut pending = PendingRequest {
        approval_id: Some("new-request".into()),
        kind: atomcode_capabilities::tools::APPROVAL_KIND.into(),
        payload: serde_json::json!({"call_id":"reused-call", "tool":"mcp__server__tool"}),
    };
    assert!(pending
        .claim_approval("old-request", "reused-call")
        .is_err());
    assert!(pending.claim_approval("new-request", "other-call").is_err());
    assert_eq!(
        pending.claim_approval("new-request", "reused-call"),
        Ok(Some("mcp__server__tool".into()))
    );
    assert!(pending
        .claim_approval("new-request", "reused-call")
        .is_err());
}

#[derive(Default)]
struct HubState {
    next_binding_id: u64,
    next_cursor: u64,
    /// How many times this hub has moved to another session.
    ///
    /// The move is reported to the registry **after** this hub's lock is
    /// released, so two moves can arrive out of order. The number says which
    /// report is newer: the registry ignores an older one, so a late report
    /// cannot route the session back to where it came from.
    move_sequence: u64,
    binding: Option<BoundRuntime>,
    snapshot: Option<Arc<SessionSnapshot>>,
    mode: atomcode_coding::RuntimeMode,
    model: Option<String>,
    pending_turn_model: Option<atomcode_coding::runtime::RunningModelIdentity>,
    snapshot_error: Option<String>,
    replay: Vec<LiveObservation>,
    goal_progress: Option<atomcode_coding::GoalProgress>,
    loop_progress: Option<atomcode_coding::LoopProgress>,
    loop_sampled_at: Option<tokio::time::Instant>,
    goal_sampled_at: Option<tokio::time::Instant>,
    pending_requests: HashMap<RequestId, PendingRequest>,
    turn_active: bool,
    last_runtime_sequence: Option<u64>,
    pending_web_steers: VecDeque<PendingWebSteer>,
    /// What each queued message (issue #1909) says, by receipt, until a turn
    /// takes it or it is handed back. Echoed as the person's message when it is
    /// taken, because a queued message reaches the runtime without this hub.
    queued_echo: HashMap<String, (UserInput, QueueOrigin)>,
    /// What a browser sent to open a turn, by its own id, until the turn takes it.
    /// It is echoed at once, but a stop can still hand it back.
    opening_sends: HashMap<String, UserInput>,
    /// Browsers' messages the runtime handed back, for the page that queued one
    /// and was elsewhere when it happened. It takes back only its own, once.
    withdrawn: VecDeque<(String, UserInput)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueOrigin {
    Browser,
    Other,
    Draft,
}

/// How many handed-back messages are kept for a page that is away.
const WITHDRAWN_KEPT: usize = 50;

/// Whether a browser queued the message with this receipt. The runtime's own
/// list says no more than the receipt once a hub took over its view.
fn queued_by_browser(receipt: &str) -> bool {
    receipt.starts_with("web-")
}

impl HubState {
    /// A compaction is under way, in a turn or between turns. Its start is kept
    /// for late joiners exactly as long as it runs.
    fn compacting(&self) -> bool {
        self.replay.iter().any(|observation| {
            matches!(
                observation.event,
                LiveViewEvent::Runtime(CodingRuntimeEvent::CompactionStarted { .. })
            )
        })
    }
}

fn sampled_goal_progress(state: &HubState) -> Option<atomcode_coding::GoalProgress> {
    let mut progress = state.goal_progress.clone()?;
    if let Some(at) = state.goal_sampled_at {
        let elapsed = at.elapsed().as_secs();
        if progress.active {
            progress.elapsed_secs = progress.elapsed_secs.saturating_add(elapsed);
        }
        if let Some(recovery) = progress.recovery.as_mut() {
            recovery.retry_in_secs = recovery.retry_in_secs.saturating_sub(elapsed);
        }
    }
    Some(progress)
}

fn sampled_loop_progress(state: &HubState) -> Option<atomcode_coding::LoopProgress> {
    let mut progress = state.loop_progress.clone()?;
    if let (Some(recovery), Some(at)) = (progress.recovery.as_mut(), state.loop_sampled_at) {
        recovery.retry_in_secs = recovery
            .retry_in_secs
            .saturating_sub(at.elapsed().as_secs());
    }
    Some(progress)
}

#[derive(Clone)]
struct PendingWebSteer {
    runtime_input: UserInput,
    client_input_id: String,
}

fn remove_pending_web_steer_locked(state: &mut HubState, client_input_id: Option<&str>) {
    let Some(client_input_id) = client_input_id else {
        return;
    };
    if let Some(index) = state
        .pending_web_steers
        .iter()
        .position(|pending| pending.client_input_id == client_input_id)
    {
        state.pending_web_steers.remove(index);
    }
}

fn correlate_web_steers_locked(
    state: &mut HubState,
    inputs: &[atomcode_kernel::event::SteeredInput],
) -> Vec<Option<String>> {
    inputs
        .iter()
        .map(|input| {
            let matching = state.pending_web_steers.iter().position(|pending| {
                pending.runtime_input.text == input.text
                    && pending.runtime_input.images == input.images
            });
            matching.map(|index| {
                state
                    .pending_web_steers
                    .remove(index)
                    .expect("matching index was found above")
                    .client_input_id
            })
        })
        .collect()
}

fn redact_correlated_steer_images(
    inputs: &mut [atomcode_kernel::event::SteeredInput],
    client_input_ids: &[Option<String>],
) {
    for (input, client_input_id) in inputs.iter_mut().zip(client_input_ids) {
        // Once transport identity is known, browser reconciliation no longer
        // needs a byte-for-byte image comparison. Avoid duplicating potentially
        // large base64 payloads in the live replay buffer. Keep images for the
        // no-id compatibility path, where payload matching is still required.
        if client_input_id.is_some() {
            input.images.clear();
        }
    }
}

/// The next hub id, unique across the process.
///
/// The binding's own id is per hub (each hub counts its bindings from one), so
/// it cannot say which hub is which. This can.
fn next_hub_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Told when this hub's binding moves to another session.
///
/// The registry routes by session id, so a hub that changes its binding's
/// session id has to say so — otherwise every request addressed to the new
/// session finds no hub, while the hub's own view of the runtime was fine.
///
/// Said from **inside** the hub, so every path that moves a session is
/// covered — resume, fork, fresh, the event stream — not only the ones a
/// caller remembered to report. Three of them were remembered and one was not,
/// which is exactly how the gap happened.
///
/// The **hub's own id** travels with the report: the registry cannot look the
/// hub up by the old session name, because by the time the report arrives that
/// name may already point at a different hub — the report would then move the
/// wrong hub's mapping, or find nothing and drop the move entirely.
pub type SessionMoved = Arc<dyn Fn(u64, u64, &str, &str) + Send + Sync>;

pub struct LiveViewHub {
    /// This hub's own id, unique across the process.
    ///
    /// The binding's `id` is **not** unique across hubs: each hub counts its
    /// own bindings from one, so two hubs both have a binding with id 1. A map
    /// keyed by that would let one session's runtime overwrite another's, and
    /// the two would be indistinguishable afterwards.
    id: u64,
    state: Mutex<HubState>,
    events: broadcast::Sender<LiveObservation>,
    /// Where to say that this hub moved to another session.
    ///
    /// `None` for a hub nobody is routing (the empty one a request about no
    /// session gets, and the tests' own).
    moved: Option<SessionMoved>,
}

impl Default for LiveViewHub {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a page that joins later needs no entry of its own for `next`.
///
/// Words arrive in pieces, hundreds of thousands of them in a turn or a loop that works
/// for hours. They are kept as the text they make up, and of a tool's progress only the
/// newest line is ever shown; the arguments being written are not shown to a page at all.
fn continues_last(replay: &mut [LiveObservation], next: &LiveObservation) -> bool {
    use CodingRuntimeEvent::Agent;
    use LiveViewEvent::Runtime;
    if matches!(
        &next.event,
        Runtime(Agent(AgentEvent::ToolCallStreaming { .. }))
    ) {
        return true;
    }
    let Some(last) = replay
        .last_mut()
        .filter(|last| (last.binding_id, last.generation) == (next.binding_id, next.generation))
    else {
        return false;
    };
    match (&mut last.event, &next.event) {
        (
            Runtime(Agent(AgentEvent::TextDelta(said))),
            Runtime(Agent(AgentEvent::TextDelta(more))),
        )
        | (
            Runtime(Agent(AgentEvent::Reasoning(said))),
            Runtime(Agent(AgentEvent::Reasoning(more))),
        ) => said.push_str(more),
        (
            Runtime(Agent(AgentEvent::ToolProgress {
                call_id: of,
                message: shown,
            })),
            Runtime(Agent(AgentEvent::ToolProgress { call_id, message })),
        ) if of == call_id => shown.clone_from(message),
        _ => return false,
    }
    last.cursor = next.cursor;
    true
}

// Session approvals and continued questions can span foreground turns.
fn retain_session_requests(state: &mut HubState) {
    state.pending_requests.retain(|_, request| {
        atomcode_coding::runtime::request_outlives_turn(&request.kind, &request.payload)
    });
    state.replay.retain(|observation| match &observation.event {
        LiveViewEvent::Runtime(CodingRuntimeEvent::Request(request)) => {
            state.pending_requests.contains_key(&request.id)
        }
        // A prompt may arrive while a manual compaction still owns the log.
        LiveViewEvent::Runtime(CodingRuntimeEvent::CompactionStarted { .. }) => true,
        // The queue outlives the turn it waited for (issue #1909): the message
        // that opens the next turn leaves the rest waiting, and a tab that
        // joins then must still see and act on them. Only the latest list is
        // ever kept (`publish`).
        LiveViewEvent::Runtime(CodingRuntimeEvent::QueueChanged { .. }) => true,
        _ => false,
    });
}

impl LiveViewHub {
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            id: next_hub_id(),
            state: Mutex::new(HubState::default()),
            events,
            moved: None,
        }
    }

    /// This hub's id, unique across the process.
    pub fn hub_id(&self) -> u64 {
        self.id
    }

    /// A hub that tells `moved` when its binding moves to another session.
    ///
    /// The registry creates its hubs this way, so a session switch is routed
    /// correctly whichever path caused it — not only the ones a caller
    /// remembered to report.
    pub fn with_mover(moved: SessionMoved) -> Self {
        let mut hub = Self::new();
        hub.moved = Some(moved);
        hub
    }

    /// Say that this hub moved from one session to another.
    ///
    /// `sequence` is the move number, claimed **while the hub's lock was held**
    /// by the change that caused the move — not here. Two moves can be
    /// reported out of order (the report happens after the lock is released),
    /// and only a number taken at the moment of the change says which is newer.
    /// A number claimed here would be taken *after* the release, so a later
    /// move could claim a smaller number and look older than it is.
    fn notify_moved(&self, sequence: u64, previous: &str, session: &str) {
        if let Some(moved) = &self.moved {
            moved(self.id, sequence, previous, session);
        }
    }

    /// Claim the next move number for this hub.
    ///
    /// Called with the hub's lock held, so the number is claimed in the same
    /// critical section as the change that caused the move.
    fn claim_move_sequence(state: &mut HubState) -> u64 {
        state.move_sequence += 1;
        state.move_sequence
    }

    #[cfg(test)]
    pub fn bind(
        &self,
        session_id: impl Into<String>,
        working_dir: PathBuf,
        snapshot: SessionSnapshot,
        control: Arc<dyn LiveRuntimeControl>,
    ) -> Result<LiveBinding, HubError> {
        self.bind_with_provider(
            session_id,
            working_dir,
            String::new(),
            String::new(),
            snapshot,
            control,
        )
    }

    pub fn bind_with_provider(
        &self,
        session_id: impl Into<String>,
        working_dir: PathBuf,
        provider: impl Into<String>,
        provider_fingerprint: impl Into<String>,
        snapshot: SessionSnapshot,
        control: Arc<dyn LiveRuntimeControl>,
    ) -> Result<LiveBinding, HubError> {
        self.bind_initial(
            session_id,
            working_dir,
            provider,
            provider_fingerprint,
            snapshot,
            control,
            false,
        )
    }

    /// Bind a complete presentation view without waiting for turn completion.
    /// Build replay privately, then install it atomically so joiners never see
    /// a baseline without its in-flight turn and pending requests.
    pub fn bind_live_view(
        &self,
        view: atomcode_coding::runtime::RuntimeLiveView,
        provider: String,
        provider_fingerprint: String,
        control: Arc<dyn LiveRuntimeControl>,
    ) -> Result<LiveBinding, HubError> {
        self.install_live_view(None, view, provider, provider_fingerprint, control, || {})
    }

    /// A terminal host moves its shared view between runtimes it still owns.
    /// Replacing a running view does not stop that runtime or answer its requests.
    pub fn replace_live_view(
        &self,
        expected: &LiveBinding,
        view: atomcode_coding::runtime::RuntimeLiveView,
        provider: String,
        provider_fingerprint: String,
        control: Arc<dyn LiveRuntimeControl>,
    ) -> Result<LiveBinding, HubError> {
        self.install_live_view(
            Some(expected),
            view,
            provider,
            provider_fingerprint,
            control,
            || {},
        )
    }

    /// The infallible driver commit runs under the hub lock, before any
    /// remote reader or command can observe the replacement binding.
    pub fn replace_live_view_and(
        &self,
        expected: &LiveBinding,
        view: atomcode_coding::runtime::RuntimeLiveView,
        provider: String,
        provider_fingerprint: String,
        control: Arc<dyn LiveRuntimeControl>,
        commit: impl FnOnce(),
    ) -> Result<LiveBinding, HubError> {
        self.install_live_view(
            Some(expected),
            view,
            provider,
            provider_fingerprint,
            control,
            commit,
        )
    }

    fn install_live_view(
        &self,
        expected: Option<&LiveBinding>,
        view: atomcode_coding::runtime::RuntimeLiveView,
        provider: String,
        provider_fingerprint: String,
        control: Arc<dyn LiveRuntimeControl>,
        commit: impl FnOnce(),
    ) -> Result<LiveBinding, HubError> {
        let status = control.status();
        if status.generation != view.generation {
            return Err(HubError::StaleBinding);
        }
        let mode = view.mode;
        let staged = Self::new();
        let binding = staged.bind_initial(
            view.session_id,
            view.working_dir,
            provider,
            provider_fingerprint,
            (*view.snapshot).clone(),
            control.clone(),
            true,
        )?;
        {
            let mut state = staged
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.mode = mode;
            state.model = view.model;
        }
        // A person can open WebUI while a turn is already running. The committed
        // snapshot stops at the previous turn and `view.events` only carries what
        // the runtime emitted since it — so without the input that opened the
        // running turn, a fresh browser would see the work but not the prompt,
        // and every event would render under the previous assistant message.
        // Seed it first: replay starts with the turn's own input.
        if let Some(input) = view.pending_input.clone() {
            if matches!(
                status.phase,
                RuntimePhase::InTurn | RuntimePhase::WaitingApproval
            ) {
                let mut state = staged
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                staged.publish_view_locked(
                    &mut state,
                    LiveViewEvent::InputAccepted {
                        input,
                        client_input_id: None,
                        turn_id: None,
                    },
                    true,
                );
            }
        }
        for event in view.events {
            staged.publish(&binding, event)?;
        }
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(expected) = expected {
            let current = state.binding.as_ref().ok_or(HubError::Unbound)?;
            if current.identity.id != expected.id {
                return Err(HubError::StaleBinding);
            }
            if matches!(
                current.control.status().phase,
                RuntimePhase::WaitingApproval | RuntimePhase::Reconfiguring
            ) || state.pending_requests.values().any(|request| {
                !atomcode_capabilities::tools::request_user_input::is_continued_question(
                    &request.kind,
                    &request.payload,
                )
            }) {
                return Err(HubError::ActiveTurn);
            }
        } else if state.turn_active
            || state.binding.as_ref().is_some_and(|bound| {
                matches!(
                    bound.control.status().phase,
                    RuntimePhase::InTurn
                        | RuntimePhase::WaitingApproval
                        | RuntimePhase::Reconfiguring
                )
            })
        {
            return Err(HubError::ActiveTurn);
        }
        let current = control.status();
        if current.generation != view.generation
            || matches!(
                current.phase,
                RuntimePhase::Reconfiguring
                    | RuntimePhase::ShuttingDown
                    | RuntimePhase::Stopped
                    | RuntimePhase::Failed
            )
        {
            return Err(HubError::StaleBinding);
        }
        let mut next = staged
            .state
            .into_inner()
            .unwrap_or_else(|error| error.into_inner());
        next.next_binding_id = state.next_binding_id + 1;
        if let Some(bound) = next.binding.as_mut() {
            bound.identity.id = next.next_binding_id;
            // The binding now belongs to **this** hub, not to the staging one it
            // was built in: the staging hub is dropped, and the binding's
            // `hub_id` is what says which hub owns it — so a binding left
            // pointing at the staging hub would be unfindable, and a lookup by
            // it would find no hub at all.
            bound.identity.hub_id = self.id;
        }
        for event in &mut next.replay {
            event.cursor += state.next_cursor;
            event.binding_id = next.next_binding_id;
        }
        next.next_cursor += state.next_cursor;
        next.turn_active |= matches!(
            current.phase,
            RuntimePhase::InTurn | RuntimePhase::WaitingApproval
        );
        next.last_runtime_sequence = view.sequence;
        // The runtime's own account: it also knows what happened before `events`.
        next.withdrawn = view
            .withdrawn
            .into_iter()
            .filter(|(receipt, _)| queued_by_browser(receipt))
            .map(|(receipt, text)| (receipt, UserInput::from(text)))
            .collect();
        let binding = next
            .binding
            .as_ref()
            .expect("staged binding")
            .identity
            .clone();
        // The session this hub spoke for before the view was replaced. The
        // registry routes by session id, so it has to be told where the hub
        // went — reported from inside the hub, so a caller cannot forget.
        //
        // Read from **this hub's own binding**, not from the caller's
        // `expected`: the caller may be holding a binding that has since
        // moved to another session, and the hub's binding is the one that says
        // which session this hub actually speaks for.
        let previous_session = state
            .binding
            .as_ref()
            .map(|bound| bound.identity.session_id.clone());
        // The move number is claimed **here**, in the same critical section as
        // the change that caused the move. The report itself happens after the
        // lock is released, so two moves can reach the registry out of order —
        // and only a number taken at the moment of the change says which is
        // newer. The staging hub's own counter is not this hub's, so it does
        // not carry over.
        next.move_sequence = state.move_sequence;
        let sequence = Self::claim_move_sequence(&mut next);
        *state = next;
        commit();
        if let Some(previous) = expected {
            // Existing subscribers are scoped to the OLD binding. Tell them
            // where to reconnect; a new subscriber gets only the new baseline.
            state.next_cursor += 1;
            let _ = self.events.send(LiveObservation {
                observed_at: tokio::time::Instant::now(),
                binding_id: previous.id,
                generation: previous.generation,
                cursor: state.next_cursor,
                event: LiveViewEvent::Runtime(CodingRuntimeEvent::SessionChanged(
                    atomcode_coding::SessionChanged {
                        generation: atomcode_coding::RuntimeGeneration(binding.generation),
                        session_id: Some(binding.session_id.clone()),
                        working_dir: binding.working_dir.clone(),
                    },
                )),
                handed_over: true,
            });
        }
        // The registry is told **after** this hub's lock is released: the
        // registry's own lookups take the hub's lock, so calling back while
        // holding it would let two threads take the two locks in opposite
        // orders — the classic deadlock.
        drop(state);
        if let Some(previous_session) = previous_session {
            if previous_session != binding.session_id {
                self.notify_moved(sequence, &previous_session, &binding.session_id);
            }
        }
        Ok(binding)
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_initial(
        &self,
        session_id: impl Into<String>,
        working_dir: PathBuf,
        provider: impl Into<String>,
        provider_fingerprint: impl Into<String>,
        snapshot: SessionSnapshot,
        control: Arc<dyn LiveRuntimeControl>,
        allow_active: bool,
    ) -> Result<LiveBinding, HubError> {
        let status = control.status();
        match status.phase {
            RuntimePhase::Reconfiguring => return Err(HubError::ActiveTurn),
            RuntimePhase::InTurn | RuntimePhase::WaitingApproval if !allow_active => {
                return Err(HubError::ActiveTurn)
            }
            RuntimePhase::InTurn | RuntimePhase::WaitingApproval => {}
            RuntimePhase::ShuttingDown | RuntimePhase::Stopped | RuntimePhase::Failed => {
                return Err(HubError::RuntimeUnavailable);
            }
            RuntimePhase::Ready | RuntimePhase::AwaitingProvider => {}
        }
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.turn_active {
            return Err(HubError::ActiveTurn);
        }
        // The session this hub spoke for before the bind replaced it. A bind
        // for another session is a move, and the registry routes by session id —
        // so it has to be told, exactly like the other paths that change it.
        let previous_session = state
            .binding
            .as_ref()
            .map(|bound| bound.identity.session_id.clone());
        // The move number is claimed **here**, in the same critical section as
        // the bind that caused the move.
        let sequence = Self::claim_move_sequence(&mut state);
        state.next_binding_id += 1;
        let identity = LiveBinding {
            hub_id: self.id,
            id: state.next_binding_id,
            generation: status.generation,
            session_id: session_id.into(),
            working_dir,
            provider: provider.into(),
            provider_fingerprint: provider_fingerprint.into(),
        };
        let moved_to = identity.session_id.clone();
        state.binding = Some(BoundRuntime {
            identity: identity.clone(),
            control,
        });
        state.snapshot = Some(Arc::new(snapshot));
        state.mode = atomcode_coding::RuntimeMode::Build;
        state.model = None;
        state.pending_turn_model = None;
        state.snapshot_error = None;
        state.replay.clear();
        state.goal_progress = None;
        state.loop_progress = None;
        state.pending_requests.clear();
        state.pending_web_steers.clear();
        state.turn_active = false;
        state.last_runtime_sequence = None;
        // The registry is told **after** this hub's lock is released: the
        // registry's own lookups take a hub's lock, and the hub also calls back
        // into the registry when it moves sessions — holding both at once is
        // the classic deadlock.
        drop(state);
        if let Some(previous) = previous_session {
            if previous != moved_to {
                self.notify_moved(sequence, &previous, &moved_to);
            }
        }
        Ok(identity)
    }

    /// Whether anybody is watching this hub.
    ///
    /// A runtime whose hub still has subscribers is **not** idle, however long
    /// ago it was last asked for: a window may sit and read it for minutes.
    /// The broadcast channel counts its receivers.
    pub fn has_watchers(&self) -> bool {
        self.events.receiver_count() > 0
    }

    /// Whether its turn stands still until the person answers: an approval or a
    /// question. One the turn went on without does not count.
    pub fn waits_for_answer(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.pending_requests.values().any(|request| {
            !atomcode_capabilities::tools::request_user_input::is_continued_question(
                &request.kind,
                &request.payload,
            )
        })
    }

    /// Whether stopping this hub's runtime would cut something short: a turn,
    /// a goal or loop that is only between two of them, a compaction, a queue.
    pub fn work_in_progress(&self) -> bool {
        let between_turns = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.loop_progress.is_some()
                || state.goal_progress.as_ref().is_some_and(|goal| goal.active)
                || state.compacting()
                || state
                    .queued_echo
                    .values()
                    .any(|(_, origin)| *origin != QueueOrigin::Draft)
        };
        between_turns || self.turn_in_progress()
    }

    pub fn join(&self) -> Result<LiveJoin, HubError> {
        self.join_for_provider(None)
    }

    pub fn join_for_provider(
        &self,
        expected_session_id: Option<&str>,
    ) -> Result<LiveJoin, HubError> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let binding = state
            .binding
            .as_ref()
            .ok_or(HubError::Unbound)?
            .identity
            .clone();
        if expected_session_id.is_some_and(|expected| expected != binding.session_id) {
            return Err(HubError::StaleBinding);
        }
        if let Some(error) = &state.snapshot_error {
            return Err(HubError::SnapshotUnavailable(error.clone()));
        }
        let snapshot = state.snapshot.clone().ok_or(HubError::Unbound)?;
        let receiver = self.events.subscribe();
        Ok(LiveJoin {
            binding,
            snapshot,
            mode: state.mode,
            model: state.model.clone(),
            pending_turn_model: state.pending_turn_model.clone(),
            goal_progress: sampled_goal_progress(&state),
            loop_progress: sampled_loop_progress(&state),
            replay: state.replay.clone(),
            withdrawn: state.withdrawn.iter().cloned().collect(),
            receiver,
        })
    }

    pub fn binding(&self) -> Result<LiveBinding, HubError> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .binding
            .as_ref()
            .map(|bound| bound.identity.clone())
            .ok_or(HubError::Unbound)
    }

    /// Current runtime mode from the installed presentation view. `None`
    /// means no live runtime is bound and callers may use their configured default.
    pub fn current_mode(&self) -> Option<atomcode_coding::RuntimeMode> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.binding.as_ref().map(|_| state.mode)
    }

    pub fn unbind(&self, binding: &LiveBinding) -> Result<(), HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let current_binding_id = state
            .binding
            .as_ref()
            .map(|current| current.identity.id)
            .ok_or(HubError::Unbound)?;
        if current_binding_id != binding.id {
            return Err(HubError::StaleBinding);
        }
        if state.turn_active {
            return Err(HubError::ActiveTurn);
        }
        state.binding = None;
        state.snapshot = None;
        state.mode = atomcode_coding::RuntimeMode::Build;
        state.model = None;
        state.pending_turn_model = None;
        state.snapshot_error = None;
        state.replay.clear();
        state.goal_progress = None;
        state.loop_progress = None;
        state.pending_requests.clear();
        state.pending_web_steers.clear();
        state.queued_echo.clear();
        state.opening_sends.clear();
        state.withdrawn.clear();
        state.last_runtime_sequence = None;
        Ok(())
    }

    /// Unbind a runtime **that has already been shut down**, turn or no turn.
    ///
    /// [`unbind`](Self::unbind) refuses while `turn_active`, to protect a turn
    /// that is running. Once the runtime is shut down there is no turn left to
    /// protect, and a flag still set then only means the terminal event never
    /// reached the hub (forwarding stopped first) — refusing would leave the
    /// dead runtime bound and every later bind rejected. It is scoped to
    /// `binding`, never an unconditional reset: a successor that is already
    /// bound is left alone (`StaleBinding`).
    pub fn unbind_retired(&self, binding: &LiveBinding) -> Result<(), HubError> {
        self.detach(binding)
    }

    /// Revoke this binding's shared view while its runtime may keep running.
    /// This clears publication and remote control state, never cancels the
    /// runtime, and cannot revoke a successor binding.
    pub fn detach(&self, binding: &LiveBinding) -> Result<(), HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let current_binding_id = state
            .binding
            .as_ref()
            .map(|current| current.identity.id)
            .ok_or(HubError::Unbound)?;
        if current_binding_id != binding.id {
            return Err(HubError::StaleBinding);
        }
        state.binding = None;
        state.snapshot = None;
        state.mode = atomcode_coding::RuntimeMode::Build;
        state.model = None;
        state.pending_turn_model = None;
        state.snapshot_error = None;
        state.replay.clear();
        state.goal_progress = None;
        state.loop_progress = None;
        state.pending_requests.clear();
        state.pending_web_steers.clear();
        state.queued_echo.clear();
        state.opening_sends.clear();
        state.withdrawn.clear();
        state.last_runtime_sequence = None;
        state.turn_active = false;
        Ok(())
    }

    pub fn replace_snapshot(
        &self,
        binding: &LiveBinding,
        session_id: String,
        working_dir: PathBuf,
        snapshot: SessionSnapshot,
    ) -> Result<LiveBinding, HubError> {
        self.replace_snapshot_inner(binding, session_id, working_dir, snapshot, true)
    }

    pub fn commit_runtime_snapshot(
        &self,
        binding: &LiveBinding,
        session_id: String,
        working_dir: PathBuf,
        snapshot: SessionSnapshot,
    ) -> Result<LiveBinding, HubError> {
        self.replace_snapshot_inner(binding, session_id, working_dir, snapshot, false)
    }

    fn replace_snapshot_inner(
        &self,
        binding: &LiveBinding,
        session_id: String,
        working_dir: PathBuf,
        snapshot: SessionSnapshot,
        announce: bool,
    ) -> Result<LiveBinding, HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        // What the hub speaks for now, read before the binding is borrowed for
        // writing.
        let (previous_session, clear_model) = {
            let current = state.binding.as_ref().ok_or(HubError::Unbound)?;
            if current.identity.id != binding.id {
                return Err(HubError::StaleBinding);
            }
            (
                current.identity.session_id.clone(),
                current.identity.session_id != session_id
                    || current.identity.generation != current.control.status().generation,
            )
        };
        // The move number is claimed **here**, in the same critical section as
        // the rebind that caused the move.
        let sequence = Self::claim_move_sequence(&mut state);
        let current = state.binding.as_mut().ok_or(HubError::Unbound)?;
        current.identity.generation = current.control.status().generation;
        current.identity.session_id = session_id;
        current.identity.working_dir = working_dir;
        let identity = current.identity.clone();
        if clear_model {
            state.model = None;
            state.pending_turn_model = None;
        }
        state.snapshot = Some(Arc::new(snapshot));
        state.snapshot_error = None;
        state.replay.clear();
        state.goal_progress = None;
        state.loop_progress = None;
        state.pending_requests.clear();
        state.pending_web_steers.clear();
        state.turn_active = false;
        state.last_runtime_sequence = None;
        if announce {
            self.publish_view_locked(
                &mut state,
                LiveViewEvent::Runtime(CodingRuntimeEvent::SessionChanged(
                    atomcode_coding::SessionChanged {
                        generation: atomcode_coding::RuntimeGeneration(identity.generation),
                        session_id: Some(identity.session_id.clone()),
                        working_dir: identity.working_dir.clone(),
                    },
                )),
                false,
            );
        }
        // The registry is told **after** this hub's lock is released: the
        // registry's own lookups take the hub's lock, so calling back while
        // holding it would let two threads take the two locks in opposite
        // orders — the classic deadlock. The hub lock is released here.
        drop(state);
        if previous_session != identity.session_id {
            self.notify_moved(sequence, &previous_session, &identity.session_id);
        }
        Ok(identity)
    }

    pub fn submit(&self, input: UserInput) -> Result<(), HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        Self::dispatch_locked(&state, DriverCommand::Submit(input.clone()))?;
        if !state.turn_active {
            retain_session_requests(&mut state);
            state.pending_web_steers.clear();
        }
        state.turn_active = true;
        self.publish_view_locked(
            &mut state,
            LiveViewEvent::InputAccepted {
                input,
                client_input_id: None,
                turn_id: None,
            },
            true,
        );
        Ok(())
    }

    pub async fn submit_confirmed(&self, input: UserInput) -> Result<SubmitReceipt, HubError> {
        let echo = input.clone();
        self.submit_confirmed_with_echo(input, echo, None).await
    }

    fn remove_pending_web_steer(&self, client_input_id: Option<&str>) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        remove_pending_web_steer_locked(&mut state, client_input_id);
    }

    /// Like [`Self::submit_confirmed`], but the view echo — what every subscribed
    /// tab (and a synchronized TUI) DISPLAYS, and what late joiners replay — is
    /// `echo_input`, DISTINCT from the `runtime_input` fed to the model.
    ///
    /// The webui image path needs this: it submits the VL-PREPROCESSED caption as
    /// `runtime_input` (a text-only model 400s on the raw image bytes) while
    /// echoing the user's ORIGINAL text + image, so the live view shows what the
    /// user actually typed instead of the machine-generated caption overwriting it.
    pub async fn submit_confirmed_with_echo(
        &self,
        runtime_input: UserInput,
        echo_input: UserInput,
        client_input_id: Option<String>,
    ) -> Result<SubmitReceipt, HubError> {
        let (binding, _) = self.bound_handle()?;
        self.submit_confirmed_with_echo_for(&binding, runtime_input, echo_input, client_input_id)
            .await
    }

    /// Queue a browser's message to run after the current turn (issue #1909).
    /// With no turn running it is an ordinary submit, echoed as one; queued, it
    /// is echoed when a turn takes it.
    pub async fn enqueue_confirmed_with_echo_for(
        &self,
        binding: &LiveBinding,
        runtime_input: UserInput,
        echo_input: UserInput,
        client_input_id: String,
    ) -> Result<SubmitReceipt, HubError> {
        let handle = self.bound_handle_for(binding)?;
        {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(error) = &state.snapshot_error {
                return Err(HubError::SnapshotUnavailable(error.clone()));
            }
            let current = state.binding.as_ref().ok_or(HubError::Unbound)?;
            if current.identity.id != binding.id
                || current.identity.generation != binding.generation
            {
                return Err(HubError::StaleBinding);
            }
        }
        // Known before the runtime can answer under this receipt: a queued
        // message can be taken by the next turn before this call returns.
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .queued_echo
            .insert(
                client_input_id.clone(),
                (echo_input.clone(), QueueOrigin::Browser),
            );
        // Pinned to the generation the binding was checked at, as an ordinary
        // submit is: a session that replaced it meanwhile refuses the message
        // rather than queueing it as its own.
        let receipt = handle
            .enqueue_at_generation(binding.generation, client_input_id.clone(), runtime_input)
            .await;
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let receipt = match receipt {
            Ok(receipt) => receipt,
            Err(error) => {
                state.queued_echo.remove(&client_input_id);
                return Err(HubError::RuntimeRejected(error.to_string()));
            }
        };
        self.settle_enqueued_locked(&mut state, binding, receipt, echo_input, client_input_id)
    }

    /// The runtime's answer to a browser's queued message, once it is back.
    ///
    /// When it went out at once, whichever of this answer and the runtime's
    /// `Accepted` under the same receipt reaches the hub first opens the turn
    /// and echoes the message; the other does nothing. Opening the turn retires
    /// the requests and replay of the turn before, so it must not run again
    /// after `Accepted` did: by then the new turn's own replay and approvals
    /// may already be here.
    fn settle_enqueued_locked(
        &self,
        state: &mut HubState,
        binding: &LiveBinding,
        receipt: SubmitReceipt,
        echo_input: UserInput,
        client_input_id: String,
    ) -> Result<SubmitReceipt, HubError> {
        let receipt_generation = match receipt {
            SubmitReceipt::Started { generation, .. }
            | SubmitReceipt::Steered { generation, .. }
            | SubmitReceipt::Queued { generation, .. }
            | SubmitReceipt::NotSent { generation, .. } => generation,
        };
        let (current_binding_id, current_generation) = state
            .binding
            .as_ref()
            .map(|current| (current.identity.id, current.identity.generation))
            .ok_or(HubError::Unbound)?;
        if current_binding_id != binding.id {
            state.queued_echo.remove(&client_input_id);
            return Err(HubError::StaleBinding);
        }
        if current_generation != receipt_generation {
            state.queued_echo.remove(&client_input_id);
            return Err(HubError::RuntimeGenerationChanged {
                expected: receipt_generation,
                actual: current_generation,
            });
        }
        if matches!(receipt, SubmitReceipt::NotSent { .. }) {
            state.queued_echo.remove(&client_input_id);
            return Ok(receipt);
        }
        if matches!(receipt, SubmitReceipt::Queued { .. }) {
            return Ok(receipt);
        }
        if matches!(receipt, SubmitReceipt::Steered { .. }) {
            // Another send opened a turn first and this one became a steer. It
            // is not the model's until it is folded in, and a stop can still
            // withdraw it: left to its receipt's answer, `Accepted` at the fold
            // (echoed then) or `Rejected` (handed back to the tab that queued it).
            state.turn_active = true;
            return Ok(receipt);
        }
        // Went out now (a turn of its own, or a steer when another send opened
        // a turn first). Echoed once: by this answer, or already by the
        // runtime's `Accepted` under the same receipt if that came first.
        if let Some((input, _)) = state.queued_echo.remove(&client_input_id) {
            // Shown from here on, and not the model's yet: a hook may still be
            // judging it when the person stops the turn.
            state.opening_sends.insert(client_input_id.clone(), input);
            if matches!(receipt, SubmitReceipt::Started { .. }) {
                retain_session_requests(state);
            }
            state.turn_active = true;
            self.publish_view_locked(
                state,
                LiveViewEvent::InputAccepted {
                    input: echo_input,
                    client_input_id: Some(client_input_id),
                    turn_id: match receipt {
                        SubmitReceipt::Started { turn_id, .. } => Some(turn_id),
                        _ => None,
                    },
                },
                true,
            );
        }
        Ok(receipt)
    }

    /// 引导 or remove one queued message, from a browser.
    pub async fn queued_action(
        &self,
        client_input_id: String,
        action: atomcode_coding::QueuedAction,
    ) -> Result<bool, HubError> {
        let (_, handle) = self.bound_handle()?;
        let applied = handle
            .queued_action(client_input_id.clone(), action)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))?;
        if applied && action == atomcode_coding::QueuedAction::Remove {
            // Removed messages are never answered under their receipt.
            self.state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .queued_echo
                .remove(&client_input_id);
        }
        Ok(applied)
    }

    /// Preserve the binding captured before HTTP input preparation. Both the
    /// hub identity and the runtime generation must still match at admission.
    pub async fn submit_confirmed_with_echo_for(
        &self,
        binding: &LiveBinding,
        runtime_input: UserInput,
        echo_input: UserInput,
        client_input_id: Option<String>,
    ) -> Result<SubmitReceipt, HubError> {
        let handle = self.bound_handle_for(binding)?;
        let mut opening = None;
        let correlation_registered = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(error) = &state.snapshot_error {
                return Err(HubError::SnapshotUnavailable(error.clone()));
            }
            let current = state.binding.as_ref().ok_or(HubError::Unbound)?;
            if current.identity.id != binding.id
                || current.identity.generation != binding.generation
            {
                return Err(HubError::StaleBinding);
            }
            if let Some(client_input_id) = client_input_id.clone().filter(|_| state.turn_active) {
                state.pending_web_steers.push_back(PendingWebSteer {
                    runtime_input: runtime_input.clone(),
                    client_input_id,
                });
                true
            } else {
                // Opens a turn. Sent under the browser's id, so that a stop which
                // overtakes it is answered and the words can go back.
                opening = client_input_id.clone();
                if let Some(id) = opening.clone() {
                    state.opening_sends.insert(id, echo_input.clone());
                }
                false
            }
        };
        let submitted = match opening.clone() {
            Some(id) => {
                handle
                    .submit_tagged_at_generation(binding.generation, id, runtime_input)
                    .await
            }
            None => {
                handle
                    .submit_at_generation(binding.generation, runtime_input)
                    .await
            }
        };
        // Never reached the agent: the sender is told by this answer alone.
        if let (Some(id), Err(_) | Ok(SubmitReceipt::NotSent { .. })) = (&opening, &submitted) {
            self.state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .opening_sends
                .remove(id);
        }
        let receipt = submitted.map_err(|error| {
            if correlation_registered {
                self.remove_pending_web_steer(client_input_id.as_deref());
            }
            HubError::RuntimeRejected(error.to_string())
        })?;
        let receipt_generation = match receipt {
            SubmitReceipt::Started { generation, .. }
            | SubmitReceipt::Steered { generation, .. }
            | SubmitReceipt::Queued { generation, .. }
            | SubmitReceipt::NotSent { generation, .. } => generation,
        };
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let (current_binding_id, current_generation) = state
            .binding
            .as_ref()
            .map(|current| (current.identity.id, current.identity.generation))
            .ok_or(HubError::Unbound)?;
        if current_binding_id != binding.id {
            if correlation_registered {
                remove_pending_web_steer_locked(&mut state, client_input_id.as_deref());
            }
            return Err(HubError::StaleBinding);
        }
        if current_generation != receipt_generation {
            if correlation_registered {
                remove_pending_web_steer_locked(&mut state, client_input_id.as_deref());
            }
            return Err(HubError::RuntimeGenerationChanged {
                expected: receipt_generation,
                actual: current_generation,
            });
        }
        if matches!(receipt, SubmitReceipt::Started { .. }) {
            retain_session_requests(&mut state);
            if correlation_registered {
                remove_pending_web_steer_locked(&mut state, client_input_id.as_deref());
            }
        } else if matches!(receipt, SubmitReceipt::NotSent { .. }) && correlation_registered {
            // 这一句没进 agent:等着 fold 来认领它的人(网页端)不该再等下去。
            remove_pending_web_steer_locked(&mut state, client_input_id.as_deref());
        }
        state.turn_active = true;
        // 没送达的那句不进任何人的对话视图:`InputAccepted` 的意思是"别人的话被收下
        // 了",而回执的另一边(HTTP 的 `accepted:false`)已经说了实话 —— 别的驱动器
        // (CLI 适配器)也不回显。照发就是让每个视图都以为这句话送达了,而且它进
        // replay,连重连的标签页也会这样看。
        // Handed back before this answer arrived: there is nothing to show.
        let handed_back = opening
            .as_ref()
            .is_some_and(|id| state.withdrawn.iter().any(|(withdrawn, _)| withdrawn == id));
        if !handed_back && !matches!(receipt, SubmitReceipt::NotSent { .. }) {
            self.publish_view_locked(
                &mut state,
                LiveViewEvent::InputAccepted {
                    input: echo_input,
                    client_input_id,
                    turn_id: match &receipt {
                        SubmitReceipt::Started { turn_id, .. } => Some(*turn_id),
                        _ => None,
                    },
                },
                true,
            );
        }
        Ok(receipt)
    }

    /// Record an input already accepted through the bound runtime's local driver.
    /// Embedded drivers should prefer [`Self::submit`]; this seam exists for
    /// inputs whose acceptance and UI echo are owned atomically by the local UI.
    pub fn accept_local_input(&self, input: UserInput) -> Result<(), HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let binding = state.binding.as_ref().ok_or(HubError::Unbound)?;
        let status = binding.control.status();
        if status.generation != binding.identity.generation {
            return Err(HubError::RuntimeGenerationChanged {
                expected: binding.identity.generation,
                actual: status.generation,
            });
        }
        if !state.turn_active {
            state.pending_web_steers.clear();
        }
        state.turn_active = true;
        retain_session_requests(&mut state);
        self.publish_view_locked(
            &mut state,
            LiveViewEvent::InputAccepted {
                input,
                client_input_id: None,
                turn_id: None,
            },
            true,
        );
        Ok(())
    }

    pub fn dispatch(&self, command: DriverCommand) -> Result<(), HubError> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        Self::dispatch_locked(&state, command)
    }

    pub(crate) async fn start_goal(
        &self,
        expected: &LiveBinding,
        condition: String,
    ) -> Result<(), HubError> {
        self.bound_handle_for(expected)?
            .start_goal_at_generation(expected.generation, condition)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    pub(crate) async fn control_goal(
        &self,
        session_id: &str,
        control_id: uuid::Uuid,
        action: LiveGoalAction,
    ) -> Result<(), HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session_id {
            return Err(HubError::StaleBinding);
        }
        match action {
            LiveGoalAction::Pause => {
                handle
                    .pause_goal_at_generation(binding.generation, Some(control_id))
                    .await
            }
            LiveGoalAction::Remove => {
                handle
                    .stop_goal_at_generation(binding.generation, Some(control_id))
                    .await
            }
        }
        .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    pub async fn refresh_quota_wait(&self) -> Result<bool, HubError> {
        self.bound_handle()?
            .1
            .refresh_quota_wait()
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    pub async fn update_mode_bindings(
        &self,
        bindings: atomcode_config::mode_models::ModeModels,
    ) -> Result<(), HubError> {
        self.bound_handle()?
            .1
            .update_mode_bindings(bindings)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }
    pub async fn current_turn_model(
        &self,
    ) -> Result<Option<atomcode_coding::runtime::RunningModelIdentity>, HubError> {
        self.bound_handle()?
            .1
            .current_turn_model()
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    pub async fn model_selection(
        &self,
    ) -> Result<atomcode_config::mode_models::ModeSelection, HubError> {
        self.bound_handle()?
            .1
            .model_selection()
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    /// The configuration the runtime `expected` names is running on.
    pub async fn configuration(
        &self,
        expected: &LiveBinding,
    ) -> Result<atomcode_coding::CodingAgentConfig, HubError> {
        self.bound_handle_for(expected)?
            .configuration()
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    pub async fn mcp_session(
        &self,
        session: String,
        paused: Option<bool>,
    ) -> Result<bool, HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session {
            return Err(HubError::StaleBinding);
        }
        if let Some(paused) = paused {
            let changed = handle
                .set_mcp_paused(session.clone(), paused)
                .await
                .map_err(|e| HubError::RuntimeRejected(e.to_string()))?;
            self.commit_changed_snapshot(&binding, &handle, &changed)
                .await?;
        }
        let snapshot = handle
            .mcp_rows()
            .await
            .map_err(|e| HubError::RuntimeRejected(e.to_string()))?;
        if snapshot.session_id.as_deref() != Some(session.as_str()) {
            return Err(HubError::StaleBinding);
        }
        Ok(snapshot.paused)
    }

    pub(crate) async fn mcp_server_action(
        &self,
        session: &str,
        server: String,
        action: atomcode_coding::parts::McpAction,
    ) -> Result<(), HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session {
            return Err(HubError::StaleBinding);
        }
        let snapshot = handle
            .mcp_rows()
            .await
            .map_err(|e| HubError::RuntimeRejected(e.to_string()))?;
        if snapshot.session_id.as_deref() != Some(session)
            || !snapshot.rows.iter().any(|row| {
                row.name == server
                    && (action == atomcode_coding::parts::McpAction::Reconnect
                        || row.source == atomcode_capabilities::mcp::McpConfigSource::User)
            })
        {
            return Err(HubError::StaleBinding);
        }
        if snapshot.paused && action != atomcode_coding::parts::McpAction::Disable {
            return Err(HubError::McpPaused);
        }
        let handle = self.bound_handle_for(&binding)?;
        let changed = handle
            .mcp_act_with_change(server, action)
            .await
            .map_err(map_session_transition_error)?;
        if let Some(changed) = changed {
            self.commit_changed_snapshot(&binding, &handle, &changed)
                .await?;
            wait_mcp_ready_after_transition(&handle).await;
            Ok(())
        } else {
            self.bound_handle_for(&binding).map(|_| ())
        }
    }

    /// Whether this session's `server` is the one the user's own file defines,
    /// rather than a project's or a client's of the same name. A session with no
    /// live runtime has none.
    pub(crate) async fn has_user_mcp_server(&self, server: &str) -> bool {
        let Ok((_, handle)) = self.bound_handle() else {
            return false;
        };
        handle.mcp_rows().await.is_ok_and(|snapshot| {
            snapshot.rows.iter().any(|row| {
                row.name == server
                    && row.source == atomcode_capabilities::mcp::McpConfigSource::User
            })
        })
    }

    /// The user's file no longer defines `server` the way this session connected
    /// it: take it away here, a running turn included.
    pub(crate) async fn retire_mcp_server(&self, server: String) -> Result<(), HubError> {
        let (_, handle) = self.bound_handle()?;
        handle
            .mcp_act(server, atomcode_coding::parts::McpAction::Retire)
            .await
            .map_err(map_session_transition_error)
    }

    pub async fn quality(&self, session: String, args: String) -> Result<String, HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session {
            return Err(HubError::RuntimeRejected(
                t(Msg::WebQualityCommandTargetsDifferentSession).into(),
            ));
        }
        handle
            .quality_for_session(Some(session), args)
            .await
            .map_err(|e| HubError::RuntimeRejected(e.to_string()))
    }

    /// See [`crate::native_live::name_session`].
    pub async fn name_session(&self, session: &str, name: &str) -> Result<(), HubError> {
        self.bound_handle()?
            .1
            .name_session(session.to_owned(), name.to_owned())
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    pub async fn set_mode(&self, mode: atomcode_coding::RuntimeMode) -> Result<(), HubError> {
        self.bound_handle()?
            .1
            .set_mode(mode)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    pub async fn resolve_policy_intervention(
        &self,
        intervention_id: u64,
        action: PolicyRecoveryAction,
    ) -> Result<(), HubError> {
        self.bound_handle()?
            .1
            .resolve_policy_intervention(intervention_id, action)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    /// Whether the bound runtime is mid-turn, awaiting interaction or changing
    /// capabilities. Implicit reloads during message submission keep this guard;
    /// explicit selection uses `select_provider` and the runtime's safe patch.
    /// Unbound means there is no active work to protect.
    pub fn turn_in_progress(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.turn_active {
            return true;
        }
        let Some(bound) = state.binding.as_ref() else {
            return false;
        };
        matches!(
            bound.control.status().phase,
            RuntimePhase::InTurn | RuntimePhase::WaitingApproval | RuntimePhase::Reconfiguring
        )
    }

    pub async fn reload_provider(
        &self,
        expected: &LiveBinding,
        next: atomcode_coding::CodingAgentConfig,
        provider_fingerprint: String,
    ) -> Result<atomcode_coding::RuntimeGeneration, HubError> {
        // Message admission must not silently change a running turn's selection.
        // Explicit user selection has a separate safe path below.
        if self.turn_in_progress() {
            return Err(HubError::ActiveTurn);
        }
        self.select_provider(expected, next, provider_fingerprint)
            .await
    }

    /// Explicit selection uses the transactional harness patch. A running turn
    /// retains its captured provider; the new selection is for the next turn.
    pub async fn select_provider(
        &self,
        expected: &LiveBinding,
        next: atomcode_coding::CodingAgentConfig,
        provider_fingerprint: String,
    ) -> Result<atomcode_coding::RuntimeGeneration, HubError> {
        let handle = self.bound_handle_for(expected)?;
        let provider = next.provider_name.clone();
        let generation = handle
            .reassemble_provider(next)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))?;
        self.commit_reconfigure_generation(
            expected,
            generation,
            Some((provider, provider_fingerprint)),
        )?;
        Ok(generation)
    }

    pub async fn update_reasoning_effort(
        &self,
        expected: &LiveBinding,
        next: atomcode_coding::CodingAgentConfig,
        fingerprint: String,
    ) -> Result<(), HubError> {
        let handle = self.bound_handle_for(expected)?;
        let provider = next.provider_name.clone();
        let generation = handle
            .update_reasoning_effort(next)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))?;
        self.commit_reconfigure_generation(expected, generation, Some((provider, fingerprint)))
    }

    pub async fn resume_session_with_lease(
        &self,
        session_id: String,
        working_dir: PathBuf,
        lease: atomcode_capabilities::session::SessionLease,
    ) -> Result<atomcode_coding::SessionChanged, HubError> {
        let (binding, handle) = self.bound_handle()?;
        let changed = handle
            .resume_session_with_lease(session_id, working_dir, lease)
            .await
            .map_err(map_session_transition_error)?;
        // Commit FIRST, then wait for MCP: the runtime has already moved to the new
        // generation, and until the hub commits it still holds the old identity. A
        // submit in that window ran on the runtime while its caller was told
        // `RuntimeGenerationChanged`, and the commit then cleared an approval that
        // turn had raised. The caller still gets its answer only once the tools are
        // published (`wait_mcp_ready_after_transition`).
        self.commit_changed_snapshot(&binding, &handle, &changed)
            .await?;
        wait_mcp_ready_after_transition(&handle).await;
        Ok(changed)
    }

    /// Move an idle runtime to a fresh staged session. CodingRuntime owns the
    /// transition and releases the previous session lease before returning the
    /// terminal, which lets callers safely delete the old aggregate afterwards.
    pub async fn fork_session(
        &self,
        expected: &LiveBinding,
    ) -> Result<FreshSessionOutcome, HubError> {
        let handle = self.bound_handle_for(expected)?;
        let changed = handle
            .fork_session(&expected.session_id)
            .await
            .map_err(map_session_transition_error)?;
        let projection_error = self
            .commit_changed_snapshot(expected, &handle, &changed)
            .await
            .err();
        wait_mcp_ready_after_transition(&handle).await;
        Ok(FreshSessionOutcome {
            changed,
            projection_error,
        })
    }

    pub async fn fresh_session(
        &self,
        expected: &LiveBinding,
    ) -> Result<FreshSessionOutcome, HubError> {
        let handle = self.bound_handle_for(expected)?;
        let changed = handle
            .fresh_session()
            .await
            .map_err(map_session_transition_error)?;
        // Commit before waiting for MCP — see `resume_session_with_lease`.
        let projection_error = self
            .commit_changed_snapshot(expected, &handle, &changed)
            .await
            .err();
        wait_mcp_ready_after_transition(&handle).await;
        Ok(FreshSessionOutcome {
            changed,
            projection_error,
        })
    }

    pub async fn change_directory(
        &self,
        working_dir: PathBuf,
    ) -> Result<atomcode_coding::SessionChanged, HubError> {
        let (binding, handle) = self.bound_handle()?;
        let changed = handle
            .change_directory(working_dir)
            .await
            .map_err(map_session_transition_error)?;
        if session_change_is_noop(&binding, &changed) {
            return Ok(changed);
        }
        // Commit before waiting for MCP — see `resume_session_with_lease`.
        self.commit_changed_snapshot(&binding, &handle, &changed)
            .await?;
        wait_mcp_ready_after_transition(&handle).await;
        Ok(changed)
    }

    pub async fn reload_capabilities(&self) -> Result<atomcode_coding::SessionChanged, HubError> {
        self.reload_capabilities_for(None).await
    }

    pub(crate) async fn reload_capabilities_for(
        &self,
        expected: Option<&LiveBinding>,
    ) -> Result<atomcode_coding::SessionChanged, HubError> {
        let (binding, handle) = self.bound_handle()?;
        if expected.is_some_and(|target| target != &binding) {
            return Err(HubError::StaleBinding);
        }
        let changed = handle
            .reload_capabilities_with_plugin_skills(Some(crate::gather_plugin_skill_dirs_for(
                &binding.working_dir,
            )))
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))?;
        // A reload reconnects every server: returning before their tools are
        // published hands the next prompt a model with no MCP tools, which is what
        // `/mcp/reload` followed by an immediate question used to get. Commit
        // before waiting — see `resume_session_with_lease`.
        self.commit_changed_snapshot(&binding, &handle, &changed)
            .await?;
        wait_mcp_ready_after_transition(&handle).await;
        Ok(changed)
    }

    /// "Always allow" an MCP tool through the bound runtime, whose registry is the
    /// one the model's MCP calls go through.
    pub async fn approve_mcp_tool(
        &self,
        alias: String,
    ) -> Result<Option<atomcode_coding::McpToolApproval>, HubError> {
        let (_, handle) = self.bound_handle()?;
        handle
            .approve_mcp_tool(alias)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    /// The live runtime's MCP servers — the registry the model's tools come from,
    /// not the daemon's own — each with how many of its tools the model is offered
    /// right now, and the directory the runtime runs in.
    ///
    /// "Connected" alone cannot tell a server whose tools are in front of the model
    /// from one whose tools are not published yet (a session switch or reload
    /// rebuilds the tree and reconnects); the published count can.
    pub async fn mcp_servers(&self) -> Result<(PathBuf, Vec<LiveMcpServer>), HubError> {
        let (binding, handle) = self.bound_handle()?;
        let rejected =
            |error: atomcode_coding::RuntimeError| HubError::RuntimeRejected(error.to_string());
        let snapshot = handle.mcp_status().await.map_err(rejected)?;
        let mut servers = Vec::with_capacity(snapshot.servers.len());
        for (name, status) in snapshot.servers {
            let published_tools = handle
                .mcp_tools(name.clone())
                .await
                .map_err(rejected)?
                .tools
                .len();
            servers.push(LiveMcpServer {
                name,
                status,
                published_tools,
            });
        }
        Ok((binding.working_dir, servers))
    }

    pub fn publish_command_output(&self, text: String) -> Result<(), HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.binding.is_none() {
            return Err(HubError::Unbound);
        }
        self.publish_view_locked(&mut state, LiveViewEvent::CommandOutput(text), false);
        Ok(())
    }

    pub fn respond(&self, id: RequestId, value: serde_json::Value) -> Result<(), HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if !state.pending_requests.contains_key(&id) {
            return Err(HubError::UnknownRequest(id));
        }
        Self::dispatch_locked(&state, DriverCommand::Respond { id, value })?;
        self.resolve_request_locked(&mut state, id)?;
        Ok(())
    }

    pub async fn respond_confirmed(
        &self,
        id: RequestId,
        value: serde_json::Value,
    ) -> Result<(), HubError> {
        {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if !state.pending_requests.contains_key(&id) {
                return Err(HubError::UnknownRequest(id));
            }
        }
        let (binding, handle) = self.bound_handle()?;
        handle
            .respond(id, value)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))?;
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let current = state.binding.as_ref().ok_or(HubError::Unbound)?;
        if current.identity.id != binding.id {
            return Err(HubError::StaleBinding);
        }
        // The accepted response can immediately resume and finish the turn. Its
        // terminal event clears `pending_requests` concurrently while this async
        // method is reacquiring the hub lock. That is already a successful
        // resolution, not an UnknownRequest failure; publish the peer terminal
        // only while the request is still present in this generation.
        if current.identity.generation == binding.generation
            && state.pending_requests.contains_key(&id)
        {
            self.resolve_request_locked(&mut state, id)?;
        }
        Ok(())
    }

    /// Claim one exact approval before awaiting the runtime. Tokens are single use
    /// and survive replay, but never survive replacement of the pending request.
    pub async fn respond_approval_confirmed(
        &self,
        id: RequestId,
        token: &str,
        call_id: &str,
        value: serde_json::Value,
        persist: bool,
    ) -> Result<(), HubError> {
        let (binding, handle, tool) = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            let bound = state.binding.as_ref().ok_or(HubError::Unbound)?;
            let binding = bound.identity.clone();
            let handle = bound.control.handle().ok_or(HubError::RuntimeUnavailable)?;
            let pending = state
                .pending_requests
                .get_mut(&id)
                .ok_or(HubError::UnknownRequest(id))?;
            let tool = pending
                .claim_approval(token, call_id)
                .map_err(|()| HubError::UnknownRequest(id))?;
            (binding, handle, tool)
        };
        handle
            .respond_at_generation(binding.generation, id, value)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))?;
        let same_binding = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            let same = state
                .binding
                .as_ref()
                .is_some_and(|current| current.identity == binding);
            if same && state.pending_requests.contains_key(&id) {
                self.resolve_request_locked(&mut state, id)?;
            }
            same
        };
        if persist && same_binding {
            if let Some(tool) = tool.filter(|tool| tool.starts_with("mcp__")) {
                match handle
                    .approve_mcp_tool_at_generation(binding.generation, tool.clone())
                    .await
                {
                    Ok(approval) => crate::live_api::report_mcp_tool_approval(&tool, approval),
                    Err(error) => {
                        tracing::warn!(?error, "MCP approval persistence was not applied")
                    }
                }
            }
        }
        Ok(())
    }

    pub fn respond_pending_kind(
        &self,
        kind: &str,
        value: serde_json::Value,
    ) -> Result<RequestId, HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let id = state
            .pending_requests
            .iter()
            .find_map(|(id, pending)| (pending.kind == kind).then_some(*id))
            .ok_or(HubError::UnknownRequest(0))?;
        Self::dispatch_locked(&state, DriverCommand::Respond { id, value })?;
        self.resolve_request_locked(&mut state, id)?;
        Ok(id)
    }

    /// Whether this hub holds a pending request with this id.
    ///
    /// The answer to a pending request belongs to the hub that raised it, which
    /// is not necessarily the daemon's current session: a window on another
    /// session has questions of its own waiting.
    pub fn has_pending(&self, id: RequestId) -> bool {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.pending_requests.contains_key(&id)
    }

    /// Whether this hub holds a pending **approval** with this token.
    ///
    /// The token is the single-use credential of one approval request, so it
    /// names the request exactly — which is what makes it a safe way to find
    /// the hub that raised it. A request **id** would not: it is counted per
    /// runtime, so two sessions can hold the same number.
    pub fn has_pending_approval(&self, token: &str) -> bool {
        self.pending_approval(token).is_some()
    }

    /// The approval `token` was given out for, as the runtime raised it: its id and
    /// payload. Calls that run at the same time each wait for their own.
    pub fn pending_approval(&self, token: &str) -> Option<(RequestId, serde_json::Value)> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state
            .pending_requests
            .iter()
            .find(|(_, pending)| {
                pending.kind == atomcode_capabilities::tools::APPROVAL_KIND
                    && pending.approval_id.as_deref() == Some(token)
            })
            .map(|(id, pending)| (*id, pending.payload.clone()))
    }

    /// The pending request of `kind`, as the runtime raised it: its id and
    /// payload. `None` when nothing of that kind is waiting.
    pub fn pending_of_kind(&self, kind: &str) -> Option<(RequestId, serde_json::Value)> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state
            .pending_requests
            .iter()
            .find(|(_, pending)| pending.kind == kind)
            .map(|(id, pending)| (*id, pending.payload.clone()))
    }

    /// How many requests of `kind` are waiting for a person right now.
    ///
    /// The boundary this exists for: `pending_requests` holds requests the runtime
    /// is *blocked on*. A registered decider is not the same thing — that one lives
    /// for the whole turn. So this is the only honest source for "the agent is
    /// waiting for your approval", which a phone has to say out loud because the
    /// approval card is inside a screen nobody is looking at.
    pub fn pending_count_of_kind(&self, kind: &str) -> usize {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state
            .pending_requests
            .values()
            .filter(|pending| pending.kind == kind)
            .count()
    }

    pub fn cancel(&self) -> Result<(), HubError> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if !state.turn_active && !state.compacting() {
            return Err(HubError::NoActiveTurn);
        }
        Self::dispatch_locked(&state, DriverCommand::Cancel)
    }

    pub async fn stoppable_turn(
        &self,
        session: &str,
    ) -> Result<Option<(LiveBinding, u64)>, HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session {
            return Err(HubError::StaleBinding);
        }
        let turn = handle
            .stoppable_turn(binding.generation)
            .await
            .map_err(|e| HubError::RuntimeRejected(e.to_string()))?;
        self.bound_handle_for(&binding)?;
        Ok(turn.map(|turn| (binding, turn)))
    }

    pub async fn cancel_turn(
        &self,
        session: &str,
        binding_id: &str,
        generation: u64,
        turn: u64,
    ) -> Result<(), HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session
            || binding.receipt_id() != binding_id
            || binding.generation != generation
        {
            return Err(HubError::StaleBinding);
        }
        handle
            .cancel_turn(generation, turn)
            .await
            .map_err(|e| HubError::RuntimeRejected(e.to_string()))
    }

    pub async fn cancel_confirmed(&self, session: Option<&str>) -> Result<(), HubError> {
        let binding = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if !state.turn_active && !state.compacting() {
                return Err(HubError::NoActiveTurn);
            }
            if let Some(error) = &state.snapshot_error {
                return Err(HubError::SnapshotUnavailable(error.clone()));
            }
            let binding = &state.binding.as_ref().ok_or(HubError::Unbound)?.identity;
            if session.is_some_and(|session| session != binding.session_id) {
                return Err(HubError::StaleBinding);
            }
            binding.clone()
        };
        self.bound_handle_for(&binding)?
            .cancel()
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    pub fn publish(
        &self,
        binding: &LiveBinding,
        envelope: SequencedRuntimeEvent,
    ) -> Result<(), HubError> {
        let sequence = Some(envelope.sequence);
        self.publish_event(binding, envelope.generation, sequence, envelope.event)
    }

    /// `sequence` is the runtime's own number, or `None` for an event the host
    /// says itself: that one neither checks nor moves the watermark, or the
    /// runtime's next event would be dropped as already seen.
    fn publish_event(
        &self,
        binding: &LiveBinding,
        generation: u64,
        sequence: Option<u64>,
        event: CodingRuntimeEvent,
    ) -> Result<(), HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let current = state.binding.as_ref().ok_or(HubError::Unbound)?;
        if current.identity.id != binding.id {
            return Err(HubError::StaleBinding);
        }
        if generation < current.identity.generation {
            return Err(HubError::StaleEvent);
        }
        if let (Some(sequence), Some(last)) = (sequence, state.last_runtime_sequence) {
            if sequence <= last {
                return Err(HubError::StaleEvent);
            }
        }
        if generation > current.identity.generation {
            let carries_turn = matches!(
                &event,
                CodingRuntimeEvent::ProviderSelectionPending { current: Some(_) }
            );
            let current = state.binding.as_mut().expect("binding checked above");
            current.identity.generation = generation;
            if carries_turn {
                // A safe provider patch retains this agent, turn and requests.
                for observation in &mut state.replay {
                    observation.generation = generation;
                }
            } else {
                state.replay.clear();
                state.model = None;
                state.pending_turn_model = None;
                state.goal_progress = None;
                state.loop_progress = None;
                state.pending_requests.clear();
                state.pending_web_steers.clear();
                state.turn_active = false;
                state.snapshot_error = None;
            }
        }
        state.last_runtime_sequence = sequence.or(state.last_runtime_sequence);

        if let CodingRuntimeEvent::TurnInput(input) = event {
            // The same sequenced input reaches already connected browsers and
            // those attaching after the first tool has started.
            state.turn_active = true;
            self.publish_view_locked(
                &mut state,
                LiveViewEvent::InputAccepted {
                    input,
                    client_input_id: None,
                    turn_id: None,
                },
                true,
            );
            return Ok(());
        }
        if let CodingRuntimeEvent::ModeChanged { mode } = &event {
            state.mode = *mode;
        }
        if let CodingRuntimeEvent::RequestResolved { id, kind } = &event {
            // A terminal/TUI response bypasses the HTTP response route. Retire
            // its replay entry here too; the route may already have done so.
            if state
                .pending_requests
                .get(id)
                .is_some_and(|pending| pending.kind == *kind)
            {
                self.resolve_request_locked(&mut state, *id)?;
            }
            return Ok(());
        }
        // ProviderChanged may be observed both from the runtime event stream and
        // from the TUI's successful reload acknowledgement.  Treat an identical
        // projection as idempotent so the explicit acknowledgement path can make
        // delivery reliable without producing duplicate SSE events.
        if let CodingRuntimeEvent::ProviderChanged { provider, model } = &event {
            if state
                .binding
                .as_ref()
                .is_some_and(|current| current.identity.provider == *provider)
                && state.model.as_ref() == Some(model)
            {
                return Ok(());
            }
        }
        if let CodingRuntimeEvent::GoalChanged(progress) = &event {
            state.goal_sampled_at = Some(tokio::time::Instant::now());
            state.goal_progress =
                (progress.phase != atomcode_coding::GoalPhase::Ended).then(|| progress.clone());
        }
        if let CodingRuntimeEvent::LoopChanged(progress) = &event {
            state.loop_sampled_at = Some(tokio::time::Instant::now());
            state.loop_progress = progress.active.then(|| progress.clone());
        }
        let mapped_steer = match &event {
            CodingRuntimeEvent::SteerAcknowledged { inputs } => {
                let mut inputs = inputs
                    .iter()
                    .cloned()
                    .map(|input| atomcode_kernel::event::SteeredInput {
                        text: input.text,
                        images: input.images,
                    })
                    .collect::<Vec<_>>();
                let client_input_ids = correlate_web_steers_locked(&mut state, &inputs);
                redact_correlated_steer_images(&mut inputs, &client_input_ids);
                Some((inputs.len(), inputs, client_input_ids))
            }
            _ => None,
        };
        // Queued messages (issue #1909) reach the runtime without this hub, so
        // their echo and their hand-back are published from the runtime's own
        // answers under their receipts.
        let mut queue_views = Vec::new();
        match &event {
            CodingRuntimeEvent::QueueChanged { items, removed } => {
                // Deleted: never answered under its receipt.
                for receipt in removed {
                    state.queued_echo.remove(receipt);
                }
                for item in items {
                    let (_, origin) = state
                        .queued_echo
                        .entry(item.receipt.clone())
                        .or_insert_with(|| {
                            (
                                UserInput::from(item.text.clone()),
                                if queued_by_browser(&item.receipt) {
                                    QueueOrigin::Browser
                                } else {
                                    QueueOrigin::Other
                                },
                            )
                        });
                    // Also one that was queued a moment ago: a runtime on its
                    // way out keeps its queue as drafts.
                    if item.recovered {
                        *origin = QueueOrigin::Draft;
                    }
                }
            }
            CodingRuntimeEvent::Agent(AgentEvent::Accepted {
                command,
                turn,
                steered,
            }) => {
                state.opening_sends.remove(command);
                if let Some((input, origin)) = state.queued_echo.remove(command) {
                    // A turn this message opens starts here for the views, as
                    // an ordinary submit's does at its answer: this is the
                    // first the hub hears of it, ahead of anything the turn
                    // raises (`settle_enqueued_locked`).
                    if !*steered && turn.is_some() {
                        retain_session_requests(&mut state);
                    }
                    state.turn_active = true;
                    queue_views.push(LiveViewEvent::InputAccepted {
                        input,
                        client_input_id: (origin == QueueOrigin::Browser).then(|| command.clone()),
                        turn_id: if *steered { None } else { *turn },
                    });
                }
            }
            CodingRuntimeEvent::Agent(AgentEvent::Rejected { command, .. }) => {
                let shown = state.opening_sends.remove(command);
                if shown.is_some() {
                    // A page that joins now must not be shown it either.
                    state.replay.retain(|observation| {
                        !matches!(
                            &observation.event,
                            LiveViewEvent::InputAccepted { client_input_id: Some(id), .. }
                                if id == command
                        )
                    });
                }
                let queued = state.queued_echo.remove(command);
                let queued = queued.filter(|(_, origin)| *origin == QueueOrigin::Browser);
                if let Some(input) = shown.or(queued.map(|(input, _)| input)) {
                    if state.withdrawn.len() == WITHDRAWN_KEPT {
                        state.withdrawn.pop_front();
                    }
                    state.withdrawn.push_back((command.clone(), input.clone()));
                    queue_views.push(LiveViewEvent::QueueWithdrawn {
                        client_input_id: command.clone(),
                        input,
                    });
                }
            }
            _ => {}
        }
        // Manual compression can run between turns. Keep its progress for
        // late joiners without inventing a turn; a stop asks `compacting`.
        let starting = matches!(&event, CodingRuntimeEvent::CompactionStarted { .. });
        if starting
            || matches!(
                &event,
                CodingRuntimeEvent::CompactionFinished { .. }
                    | CodingRuntimeEvent::TurnFinished(_)
                    | CodingRuntimeEvent::RuntimeStopped(_)
            )
        {
            state.replay.retain(|observation| {
                !matches!(
                    observation.event,
                    LiveViewEvent::Runtime(CodingRuntimeEvent::CompactionStarted { .. })
                )
            });
        }
        let mut replay = state.turn_active || starting;
        if matches!(&event, CodingRuntimeEvent::QueueChanged { .. }) {
            // Only the latest list matters to a tab that reconnects, and it must
            // reach one that reconnects between two queued turns.
            state.replay.retain(|observation| {
                !matches!(
                    &observation.event,
                    LiveViewEvent::Runtime(CodingRuntimeEvent::QueueChanged { .. })
                )
            });
            replay = true;
        }
        if matches!(
            &event,
            CodingRuntimeEvent::GoalChanged(_) | CodingRuntimeEvent::LoopChanged(_)
        ) {
            // Latest controller state is seeded separately, with an aged retry
            // countdown. Replaying older samples would reset it on reconnect.
            state.replay.retain(|observation| {
                !matches!(
                    &observation.event,
                    LiveViewEvent::Runtime(
                        CodingRuntimeEvent::GoalChanged(_) | CodingRuntimeEvent::LoopChanged(_)
                    )
                )
            });
            replay = false;
        }
        if matches!(
            &event,
            CodingRuntimeEvent::TurnFinished(_) | CodingRuntimeEvent::RuntimeStopped(_)
        ) {
            state.pending_turn_model = None;
        }
        // The session this hub spoke for before it moves — see
        // `replace_snapshot_inner`: the registry routes by session id. The
        // move is **reported after this hub's lock is released**, or the
        // registry's own lookups (which take a hub's lock) would deadlock
        // against it.
        let mut moved_from: Option<String> = None;
        // The move number claimed with the change that caused the move — see
        // `claim_move_sequence`.
        let mut moved_sequence: Option<u64> = None;
        match &event {
            CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { .. }) => {
                // A new turn closes the prior driver-owned recovery window. A turn
                // started outside `submit`/`submit_confirmed` (embedded TUI / sync
                // mode drives the runtime handle directly, so those replay-clearing
                // paths never run) would otherwise carry a lingering policy
                // intervention into this turn's replay — a reconnecting client would
                // then see a stale credential-recovery contract. Drop only that
                // structured observation; ordinary replay is already empty here.
                state.replay.retain(|observation| {
                    !matches!(
                        &observation.event,
                        LiveViewEvent::Runtime(CodingRuntimeEvent::Agent(
                            AgentEvent::PolicyIntervention { .. }
                        ))
                    )
                });
                state.turn_active = true;
                replay = true;
            }
            CodingRuntimeEvent::Request(request) => {
                if !atomcode_coding::runtime::request_outlives_turn(&request.kind, &request.payload)
                {
                    state.turn_active = true;
                }
                state.pending_requests.insert(
                    request.id,
                    PendingRequest {
                        // A **fresh** token every time, even for a request id
                        // seen before: a reused runtime id must not be able to
                        // reuse an approval identity, or a stale answer — one
                        // given for the earlier request — would be accepted for
                        // this one.
                        approval_id: (request.kind == atomcode_capabilities::tools::APPROVAL_KIND)
                            .then(|| uuid::Uuid::new_v4().to_string()),
                        kind: request.kind.clone(),
                        payload: request.payload.clone(),
                    },
                );
                replay = true;
            }
            CodingRuntimeEvent::TurnFinished(TurnCompletion::Completed {
                reason,
                snapshot,
                stats,
                ..
            }) => {
                // A policy intervention is a terminal, driver-owned recovery
                // contract rather than in-flight transcript. Keep only that
                // structured event across the snapshot commit so a reconnect
                // can still present the safe choices. The next accepted input,
                // session transition, or runtime replacement clears replay.
                let terminal_intervention = match &event {
                    CodingRuntimeEvent::TurnFinished(TurnCompletion::Completed {
                        reason: atomcode_kernel::event::StopReason::PolicyDenied,
                        ..
                    }) => state
                        .replay
                        .iter()
                        .find(|observation| {
                            matches!(
                                &observation.event,
                                LiveViewEvent::Runtime(CodingRuntimeEvent::Agent(
                                    AgentEvent::PolicyIntervention { .. }
                                ))
                            )
                        })
                        .cloned(),
                    _ => None,
                };
                state.snapshot = Some(snapshot.clone());
                state.snapshot_error = None;
                retain_session_requests(&mut state);
                state.replay.extend(terminal_intervention);
                state.pending_web_steers.clear();
                state.turn_active = false;
                // The host's only view of a finished turn is this hook and `/health`;
                // record what it did while the snapshot is still at hand.
                crate::turn_outcome::record_completed(
                    *reason,
                    &snapshot,
                    state
                        .binding
                        .as_ref()
                        .map(|bound| bound.identity.session_id.as_str()),
                    stats.tool_call_count,
                    stats.duration,
                );
                if let Some(bound) = state.binding.as_ref() {
                    let session = &bound.identity;
                    crate::attention::turn_ended(
                        &session.working_dir,
                        &session.session_id,
                        *reason,
                    );
                }
                replay = false;
            }
            CodingRuntimeEvent::TurnFinished(TurnCompletion::SnapshotUnavailable {
                reason,
                error,
                stats,
                ..
            }) => {
                state.snapshot_error = Some(error.message.clone());
                state.pending_requests.clear();
                state.pending_web_steers.clear();
                state.turn_active = false;
                crate::turn_outcome::record_failed(
                    *reason,
                    Some(error.message.clone()),
                    state
                        .binding
                        .as_ref()
                        .map(|bound| bound.identity.session_id.as_str()),
                    stats.tool_call_count,
                    stats.duration,
                );
                replay = false;
            }
            CodingRuntimeEvent::UndoFinished(Ok(undone)) => {
                // Before it is told to the pages: they reconnect on hearing it,
                // and must find the conversation as it now stands.
                state.snapshot = Some(undone.snapshot.clone());
                state.snapshot_error = None;
                replay = false;
            }
            CodingRuntimeEvent::RuntimeStopped(_) => {
                // A stop with no turn in flight is not a finished turn — only report
                // one that was actually running.
                let was_active = state.turn_active;
                state.snapshot_error = Some(t(Msg::WebRuntimeStopped).into());
                state.pending_requests.clear();
                state.pending_web_steers.clear();
                state.turn_active = false;
                if was_active {
                    crate::turn_outcome::record_failed(
                        atomcode_kernel::event::StopReason::InternalError,
                        Some(t(Msg::WebRuntimeStopped).into()),
                        state
                            .binding
                            .as_ref()
                            .map(|bound| bound.identity.session_id.as_str()),
                        0,
                        std::time::Duration::ZERO,
                    );
                }
                replay = false;
            }
            CodingRuntimeEvent::PolicyInterventionResolved {
                intervention_id, ..
            }
            | CodingRuntimeEvent::PolicyInterventionCleared { intervention_id } => {
                state.replay.retain(|observation| {
                    !matches!(
                        &observation.event,
                        LiveViewEvent::Runtime(CodingRuntimeEvent::Agent(
                            AgentEvent::PolicyIntervention { intervention }
                        ))
                        if intervention.id == *intervention_id
                    )
                });
                replay = false;
            }
            CodingRuntimeEvent::SessionChanged(changed) => {
                let current = state.binding.as_mut().expect("binding checked above");
                let identity_changed = changed
                    .session_id
                    .as_ref()
                    .is_some_and(|session_id| session_id != &current.identity.session_id)
                    || changed.working_dir != current.identity.working_dir;
                // The session this hub spoke for before it moves — see
                // `replace_snapshot_inner`: the registry routes by session id.
                let previous_session = current.identity.session_id.clone();
                if let Some(session_id) = &changed.session_id {
                    current.identity.session_id = session_id.clone();
                }
                current.identity.working_dir = changed.working_dir.clone();
                if previous_session != current.identity.session_id {
                    moved_from = Some(previous_session);
                    // The move number is claimed **here**, in the same critical
                    // section as the change that caused the move.
                    moved_sequence = Some(Self::claim_move_sequence(&mut state));
                }
                if identity_changed {
                    // The identity changes before the owner can asynchronously fetch
                    // the replacement snapshot. Never pair it with the previous
                    // session's snapshot during that window.
                    state.model = None;
                    state.pending_turn_model = None;
                    state.snapshot_error = Some(t(Msg::WebSessionSnapshotPending).into());
                    state.replay.clear();
                    state.goal_progress = None;
                    state.loop_progress = None;
                    state.pending_requests.clear();
                    state.pending_web_steers.clear();
                    state.queued_echo.clear();
                    state.opening_sends.clear();
                    state.withdrawn.clear();
                    state.turn_active = false;
                }
            }
            CodingRuntimeEvent::Agent(AgentEvent::Described { description })
                if state
                    .binding
                    .as_ref()
                    .is_some_and(|current| current.identity.session_id == description.session) =>
            {
                state.model = description.model.clone();
            }
            CodingRuntimeEvent::WorkingDirectoryChanged(working_dir) => {
                let current = state.binding.as_mut().expect("binding checked above");
                current.identity.working_dir = working_dir.clone();
            }
            CodingRuntimeEvent::ProviderSelectionPending { current } => {
                state.pending_turn_model = current.clone();
            }
            CodingRuntimeEvent::ProviderChanged { provider, model } => {
                state.model = Some(model.clone());
                let current = state.binding.as_mut().expect("binding checked above");
                if current.identity.provider != *provider {
                    current.identity.provider_fingerprint.clear();
                }
                current.identity.provider = provider.clone();
            }
            _ => {}
        }
        // `SteerAcknowledged` is a driver-correlation event, not conversation
        // state. Publish only its transport projection below so browser clients
        // do not receive a duplicate/internal runtime event. Correlated image
        // bytes were removed above before this projection enters replay.
        if !matches!(&event, CodingRuntimeEvent::SteerAcknowledged { .. }) {
            self.publish_view_locked(&mut state, LiveViewEvent::Runtime(event), replay);
        }
        for view in queue_views {
            self.publish_view_locked(&mut state, view, true);
        }
        if let Some((count, inputs, client_input_ids)) = mapped_steer {
            self.publish_view_locked(
                &mut state,
                LiveViewEvent::Steered {
                    count,
                    inputs,
                    client_input_ids,
                },
                replay,
            );
        }
        // The registry is told **after** this hub's lock is released: the
        // registry's own lookups take a hub's lock, so calling back while
        // holding it would let two threads take the two locks in opposite
        // orders — the classic deadlock.
        //
        // The report happens **after** the view was published above, so a
        // reader that sees the new session in the registry also sees the
        // events that belong to it. Reported the other way round, a request
        // addressed to the new session could arrive in the window between the
        // registry's re-point and this hub's own state — and be answered by a
        // hub that does not yet know it speaks for that session.
        let moved_to = state
            .binding
            .as_ref()
            .map(|bound| bound.identity.session_id.clone());
        drop(state);
        if let (Some(previous), Some(session), Some(sequence)) =
            (moved_from, moved_to, moved_sequence)
        {
            if previous != session {
                self.notify_moved(sequence, &previous, &session);
            }
        }
        Ok(())
    }

    pub fn publish_unsequenced(
        &self,
        binding: &LiveBinding,
        event: CodingRuntimeEvent,
    ) -> Result<(), HubError> {
        let generation = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            let current = state.binding.as_ref().ok_or(HubError::Unbound)?;
            if current.identity.id != binding.id {
                return Err(HubError::StaleBinding);
            }
            current.control.status().generation
        };
        self.publish_event(binding, generation, None, event)
    }

    /// Seed controller-only state when an already-running embedded TUI is
    /// attached. This is deliberately outside the runtime sequence stream:
    /// assigning sequence 0 here could make the runtime's first real event
    /// (also sequence 0) look stale and drop it.
    pub fn seed_goal_progress(
        &self,
        binding: &LiveBinding,
        progress: atomcode_coding::GoalProgress,
    ) -> Result<(), HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let current = state.binding.as_ref().ok_or(HubError::Unbound)?;
        if current.identity.id != binding.id {
            return Err(HubError::StaleBinding);
        }
        state.goal_sampled_at = Some(tokio::time::Instant::now());
        state.goal_progress = Some(progress.clone());
        self.publish_view_locked(
            &mut state,
            LiveViewEvent::Runtime(CodingRuntimeEvent::GoalChanged(progress)),
            false,
        );
        Ok(())
    }

    fn dispatch_locked(state: &HubState, command: DriverCommand) -> Result<(), HubError> {
        let binding = state.binding.as_ref().ok_or(HubError::Unbound)?;
        let status = binding.control.status();
        if status.generation != binding.identity.generation {
            return Err(HubError::RuntimeGenerationChanged {
                expected: binding.identity.generation,
                actual: status.generation,
            });
        }
        binding
            .control
            .dispatch(command)
            .map_err(|_| HubError::RuntimeUnavailable)
    }

    pub async fn follow_up(
        &self,
        session: String,
        args: String,
    ) -> Result<serde_json::Value, HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session {
            return Err(HubError::RuntimeUnavailable);
        }
        let result = handle
            .follow_up(Some(session), args)
            .await
            .map_err(|e| HubError::RuntimeRejected(e.to_string()))?;
        self.bound_handle_for(&binding)?;
        Ok(result)
    }

    pub async fn persona(
        &self,
        session: String,
    ) -> Result<Option<atomcode_coding::runtime::RuntimePersonaInfo>, HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session {
            return Err(HubError::RuntimeUnavailable);
        }
        let context = handle
            .context_stats_with(true)
            .await
            .map_err(|e| HubError::RuntimeRejected(e.to_string()))?;
        self.bound_handle_for(&binding)?;
        Ok(context.persona)
    }

    pub(crate) fn plugin_command_target(
        &self,
        session: &str,
    ) -> Result<(atomcode_coding::RuntimeGeneration, CodingRuntimeHandle), HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session {
            return Err(HubError::StaleBinding);
        }
        Ok((
            atomcode_coding::RuntimeGeneration(binding.generation),
            handle,
        ))
    }

    pub async fn task_specs(
        &self,
        session: String,
        args: String,
    ) -> Result<serde_json::Value, HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session {
            return Err(HubError::RuntimeUnavailable);
        }
        handle
            .task_specs(session, args)
            .await
            .map_err(|e| HubError::RuntimeRejected(e.to_string()))
    }

    pub async fn import_patch(&self, session: String, bytes: Vec<u8>) -> Result<String, HubError> {
        let (binding, handle) = self.bound_handle()?;
        if binding.session_id != session {
            return Err(HubError::RuntimeUnavailable);
        }
        handle
            .import_patch(session, bytes)
            .await
            .map_err(|error| HubError::RuntimeRejected(error.to_string()))
    }

    fn bound_handle(&self) -> Result<(LiveBinding, CodingRuntimeHandle), HubError> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(error) = &state.snapshot_error {
            return Err(HubError::SnapshotUnavailable(error.clone()));
        }
        let binding = state.binding.as_ref().ok_or(HubError::Unbound)?;
        let status = binding.control.status();
        if status.generation != binding.identity.generation {
            return Err(HubError::RuntimeGenerationChanged {
                expected: binding.identity.generation,
                actual: status.generation,
            });
        }
        let handle = binding
            .control
            .handle()
            .ok_or(HubError::RuntimeUnavailable)?;
        Ok((binding.identity.clone(), handle))
    }

    fn bound_handle_for(&self, expected: &LiveBinding) -> Result<CodingRuntimeHandle, HubError> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let binding = state.binding.as_ref().ok_or(HubError::Unbound)?;
        if binding.identity.id != expected.id
            || binding.identity.generation != expected.generation
            || binding.identity.session_id != expected.session_id
            || binding.identity.working_dir != expected.working_dir
        {
            return Err(HubError::StaleBinding);
        }
        let status = binding.control.status();
        if status.generation != binding.identity.generation {
            return Err(HubError::RuntimeGenerationChanged {
                expected: binding.identity.generation,
                actual: status.generation,
            });
        }
        binding.control.handle().ok_or(HubError::RuntimeUnavailable)
    }

    fn commit_reconfigure_generation(
        &self,
        binding: &LiveBinding,
        generation: atomcode_coding::RuntimeGeneration,
        provider: Option<(String, String)>,
    ) -> Result<(), HubError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let current = state.binding.as_mut().ok_or(HubError::Unbound)?;
        if current.identity.id != binding.id
            || current.identity.session_id != binding.session_id
            || current.identity.working_dir != binding.working_dir
        {
            return Err(HubError::StaleBinding);
        }
        let actual = current.control.status().generation;
        if actual != generation.0 {
            return Err(HubError::RuntimeGenerationChanged {
                expected: generation.0,
                actual,
            });
        }
        if current.identity.generation > generation.0 {
            return Err(HubError::RuntimeGenerationChanged {
                expected: generation.0,
                actual: current.identity.generation,
            });
        }
        let carries_turn = provider.is_some()
            && matches!(
                current.control.status().phase,
                RuntimePhase::InTurn | RuntimePhase::WaitingApproval
            );
        if let Some((provider, fingerprint)) = provider {
            current.identity.provider = provider;
            current.identity.provider_fingerprint = fingerprint;
        }
        if current.identity.generation < generation.0 {
            current.identity.generation = generation.0;
            if carries_turn {
                for observation in &mut state.replay {
                    observation.generation = generation.0;
                }
            } else {
                state.replay.clear();
                state.model = None;
                state.pending_turn_model = None;
                state.goal_progress = None;
                state.loop_progress = None;
                state.pending_requests.clear();
                state.pending_web_steers.clear();
                state.turn_active = false;
                state.last_runtime_sequence = None;
            }
        }
        Ok(())
    }

    async fn commit_changed_snapshot(
        &self,
        binding: &LiveBinding,
        handle: &CodingRuntimeHandle,
        changed: &atomcode_coding::SessionChanged,
    ) -> Result<(), HubError> {
        let snapshot = handle
            .snapshot()
            .await
            .map_err(|error| HubError::SnapshotUnavailable(error.to_string()))?;
        let session_id = changed
            .session_id
            .clone()
            .ok_or_else(|| HubError::SnapshotUnavailable(t(Msg::WebRuntimeNoSessionId).into()))?;
        self.commit_runtime_snapshot(
            binding,
            session_id,
            changed.working_dir.clone(),
            snapshot.as_ref().clone(),
        )?;
        Ok(())
    }

    fn publish_view_locked(&self, state: &mut HubState, mut event: LiveViewEvent, replay: bool) {
        if let LiveViewEvent::Runtime(CodingRuntimeEvent::Request(request)) = &mut event {
            if let Some(token) = state
                .pending_requests
                .get(&request.id)
                .and_then(|p| p.approval_id.as_ref())
            {
                request.payload["approval_id"] = serde_json::json!(token);
            }
        }
        let Some(binding) = state.binding.as_ref() else {
            return;
        };
        state.next_cursor += 1;
        let observation = LiveObservation {
            observed_at: tokio::time::Instant::now(),
            binding_id: binding.identity.id,
            generation: binding.identity.generation,
            cursor: state.next_cursor,
            event,
            handed_over: false,
        };
        if replay && !continues_last(&mut state.replay, &observation) {
            state.replay.push(observation.clone());
        }
        let _ = self.events.send(observation);
    }

    /// Resolve one pending request after its response has been accepted by the
    /// runtime command boundary. Remove the original request from replay before
    /// broadcasting the terminal so a reconnect cannot resurrect a stale prompt.
    fn resolve_request_locked(&self, state: &mut HubState, id: RequestId) -> Result<(), HubError> {
        let kind = state
            .pending_requests
            .remove(&id)
            .ok_or(HubError::UnknownRequest(id))?
            .kind;
        state.replay.retain(|observation| {
            !matches!(
                &observation.event,
                LiveViewEvent::Runtime(CodingRuntimeEvent::Request(request))
                    if request.id == id
            )
        });
        self.publish_view_locked(
            state,
            LiveViewEvent::RequestResolved {
                request_id: id,
                kind,
            },
            false,
        );
        Ok(())
    }
}

/// After a session transition (resume / cd / fresh) rebuilds the capability
/// graph at a new generation, wait for that generation's MCP tools to publish
/// into the kernel catalog before returning — the same wait the initial bind
/// does (`native_live::bind_after_mcp_ready`).
///
/// Without it, a `/live/switch_session` (or `/cd`, or a fresh session) hands the
/// caller a runtime whose MCP tools the model cannot see yet, while
/// `/mcp/status` still reports the servers connected — the model then flails in
/// bash with no tools and no way for a front end to observe why.
///
/// Best-effort by design: [`wait_mcp_ready`] caps at `CONNECT_TIMEOUT` and
/// returns `Ok` on timeout (a stalled server must not fail the switch), and it
/// returns immediately when the tools are already published (the common
/// same-directory reuse). A generation/busy race is a non-fatal miss — the tools
/// still appear when ready; we simply did not get to block for them this once.
///
/// [`wait_mcp_ready`]: atomcode_coding::CodingRuntimeHandle::wait_mcp_ready
async fn wait_mcp_ready_after_transition(handle: &CodingRuntimeHandle) {
    let _ = handle
        .wait_mcp_ready(atomcode_capabilities::mcp::CONNECT_TIMEOUT)
        .await;
}

fn map_session_transition_error(error: atomcode_coding::RuntimeError) -> HubError {
    match error {
        atomcode_coding::RuntimeError::Busy => HubError::ActiveTurn,
        error => HubError::RuntimeRejected(error.to_string()),
    }
}

fn session_change_is_noop(
    binding: &LiveBinding,
    changed: &atomcode_coding::SessionChanged,
) -> bool {
    changed.generation.0 == binding.generation
        && changed.session_id.as_deref() == Some(binding.session_id.as_str())
        && changed.working_dir == binding.working_dir
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use atomcode_coding::{
        CodingRuntimeEvent, DriverCommand, GoalPhase, GoalProgress, RuntimePhase, RuntimeStatus,
        RuntimeUnavailable, SequencedRuntimeEvent, TurnCompletion, UserInput,
    };
    use atomcode_kernel::event::{AgentEvent, PolicyRecoveryAction};
    use atomcode_kernel::message::{Message, SessionSnapshot};

    use super::{
        correlate_web_steers_locked, map_session_transition_error, redact_correlated_steer_images,
        session_change_is_noop, HubError, HubState, LiveBinding, LiveRuntimeControl, LiveViewEvent,
        LiveViewHub, PendingRequest, PendingWebSteer, QueueOrigin,
    };

    #[test]
    fn recovered_drafts_are_replayed_on_each_join_without_holding_the_session_busy() {
        let hub = LiveViewHub::new();
        let (runtime, _) = control();
        let binding = hub.bind("s", "/s".into(), snapshot("s"), runtime).unwrap();
        let draft = atomcode_coding::QueuedPreview {
            recovered: true,
            receipt: "draft-one".into(),
            text: "unsent".into(),
            images: 1,
        };
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: binding.generation,
                sequence: 1,
                event: CodingRuntimeEvent::QueueChanged {
                    items: vec![draft.clone()],
                    removed: Vec::new(),
                },
            },
        )
        .unwrap();
        for _ in 0..2 {
            let join = hub.join().unwrap();
            assert!(join.replay.iter().any(|o| matches!(&o.event,
                LiveViewEvent::Runtime(CodingRuntimeEvent::QueueChanged { items, .. }) if items == std::slice::from_ref(&draft))));
            assert!(!hub.work_in_progress());
        }
    }

    /// A runtime on its way out keeps its queue as drafts. The page that queued
    /// one is told by the list; the words are not handed back to it as well,
    /// which would leave a second copy in its composer.
    #[test]
    fn a_browser_message_kept_as_a_draft_is_neither_work_nor_handed_back() {
        let hub = LiveViewHub::new();
        let (runtime, _) = control();
        let binding = hub.bind("s", "/s".into(), snapshot("s"), runtime).unwrap();
        let mut sequence = 0;
        let mut send = |event| {
            sequence += 1;
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: binding.generation,
                    sequence,
                    event,
                },
            )
            .unwrap();
        };
        let list = |recovered| CodingRuntimeEvent::QueueChanged {
            items: vec![atomcode_coding::QueuedPreview {
                recovered,
                receipt: "web-1".into(),
                text: "unsent".into(),
                images: 0,
            }],
            removed: Vec::new(),
        };
        send(list(false));
        assert!(hub.work_in_progress());
        send(list(true));
        assert!(!hub.work_in_progress());
        send(CodingRuntimeEvent::Agent(AgentEvent::Rejected {
            command: "web-1".into(),
            error: atomcode_kernel::event::CommandError::NotRunning,
        }));
        assert!(hub.join().unwrap().withdrawn.is_empty());
    }

    /// A browser's queued message that went out at once, when the runtime's
    /// `Accepted` reaches the hub before the enqueue call returns: the turn
    /// was opened and echoed there, and the late answer must neither echo it
    /// again nor retire what the new turn already raised.
    #[test]
    fn a_late_answer_to_a_queued_message_leaves_the_turn_it_opened_alone() {
        let hub = LiveViewHub::new();
        let (runtime, _) = control();
        let binding = hub.bind("s", "/s".into(), snapshot("s"), runtime).unwrap();
        let mut peer = hub.join().unwrap().receiver;
        hub.state.lock().unwrap().queued_echo.insert(
            "web-1".into(),
            (UserInput::from("go"), QueueOrigin::Browser),
        );
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: binding.generation,
                sequence: 1,
                event: CodingRuntimeEvent::Agent(AgentEvent::Accepted {
                    command: "web-1".into(),
                    turn: Some(2),
                    steered: false,
                }),
            },
        )
        .unwrap();
        // The new turn asks for an approval before the answer is back.
        hub.state.lock().unwrap().pending_requests.insert(
            7,
            PendingRequest {
                approval_id: None,
                kind: atomcode_capabilities::tools::APPROVAL_KIND.into(),
                payload: serde_json::json!({}),
            },
        );

        let mut state = hub.state.lock().unwrap();
        hub.settle_enqueued_locked(
            &mut state,
            &binding,
            atomcode_coding::SubmitReceipt::Started {
                generation: binding.generation,
                turn_id: 2,
            },
            UserInput::from("go"),
            "web-1".into(),
        )
        .unwrap();
        assert!(
            state.pending_requests.contains_key(&7),
            "the new turn's approval survives the late answer"
        );
        let replayed = state
            .replay
            .iter()
            .filter(|observation| matches!(observation.event, LiveViewEvent::InputAccepted { .. }))
            .count();
        assert_eq!(replayed, 1, "a reconnecting tab still sees the message");
        assert!(state.turn_active);
        drop(state);

        let mut echoes = 0;
        while let Ok(observation) = peer.try_recv() {
            if matches!(observation.event, LiveViewEvent::InputAccepted { .. }) {
                echoes += 1;
            }
        }
        assert_eq!(echoes, 1, "echoed once");
    }

    /// A queued message that became a steer (another send opened the turn
    /// first) is not echoed by its answer: a stop can still withdraw it before
    /// the fold, and then it goes back to the tab that queued it.
    #[test]
    fn a_queued_message_that_became_a_steer_can_still_be_handed_back() {
        let hub = LiveViewHub::new();
        let (runtime, _) = control();
        let binding = hub.bind("s", "/s".into(), snapshot("s"), runtime).unwrap();
        let mut peer = hub.join().unwrap().receiver;
        hub.state.lock().unwrap().queued_echo.insert(
            "web-1".into(),
            (UserInput::from("also this"), QueueOrigin::Browser),
        );
        {
            let mut state = hub.state.lock().unwrap();
            hub.settle_enqueued_locked(
                &mut state,
                &binding,
                atomcode_coding::SubmitReceipt::Steered {
                    generation: binding.generation,
                    turn_id: 4,
                },
                UserInput::from("also this"),
                "web-1".into(),
            )
            .unwrap();
            assert!(state.turn_active);
        }
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: binding.generation,
                sequence: 1,
                event: CodingRuntimeEvent::Agent(AgentEvent::Rejected {
                    command: "web-1".into(),
                    error: atomcode_kernel::event::CommandError::NotRunning,
                }),
            },
        )
        .unwrap();
        let mut echoed = 0;
        let mut withdrawn = Vec::new();
        while let Ok(observation) = peer.try_recv() {
            match observation.event {
                LiveViewEvent::InputAccepted { .. } => echoed += 1,
                LiveViewEvent::QueueWithdrawn {
                    client_input_id, ..
                } => withdrawn.push(client_input_id),
                _ => {}
            }
        }
        assert_eq!(echoed, 0, "not the model's yet");
        assert_eq!(withdrawn, ["web-1"]);
    }

    /// A page's message is shown when it is sent, while a hook may still be
    /// judging it. Stopped then, the model never had it: it goes back to the page
    /// and off every view. Taken by its turn, it stays.
    #[tokio::test]
    async fn a_message_stopped_before_the_model_had_it_goes_back_to_the_page() {
        let project = tempfile::tempdir().unwrap();
        let mut runtime =
            atomcode_coding::runtime::testkit::runtime_with_a_fake_agent(project.path(), None)
                .await;
        let hub = LiveViewHub::new();
        let control = Arc::new(RealControl {
            handle: runtime.handle.clone(),
        });
        let binding = hub
            .bind("s", project.path().into(), snapshot("s"), control)
            .unwrap();
        let mut peer = hub.join().unwrap().receiver;
        let mut sequence = 0;
        let mut pump = |event: CodingRuntimeEvent| {
            sequence += 1;
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: binding.generation,
                    sequence,
                    event,
                },
            )
            .unwrap();
        };
        let words = UserInput::from("judge me");
        hub.submit_confirmed_with_echo(words.clone(), words, Some("page-1".into()))
            .await
            .unwrap();
        let sent = runtime.commands.recv().await.unwrap();
        assert!(
            matches!(&sent, atomcode_kernel::event::AgentCommand::Tagged { id, .. } if id == "page-1"),
            "a stop can only answer for a message it can name: {sent:?}"
        );
        let shown = |replay: &[super::LiveObservation]| {
            let says = |o: &&super::LiveObservation| {
                matches!(o.event, LiveViewEvent::InputAccepted { .. })
            };
            replay.iter().filter(says).count()
        };
        assert_eq!(shown(&hub.join().unwrap().replay), 1);

        pump(CodingRuntimeEvent::Agent(AgentEvent::Rejected {
            command: "page-1".into(),
            error: atomcode_kernel::event::CommandError::NotRunning,
        }));
        let returning = hub.join().unwrap();
        assert_eq!(
            shown(&returning.replay),
            0,
            "a page joining now is not shown it"
        );
        assert!(
            matches!(&returning.withdrawn[..], [(id, input)] if id == "page-1" && input.text == "judge me")
        );
        let mut views = Vec::new();
        while let Ok(observation) = peer.try_recv() {
            match observation.event {
                LiveViewEvent::InputAccepted { .. } => views.push("shown".to_string()),
                LiveViewEvent::QueueWithdrawn {
                    client_input_id,
                    input,
                } => views.push(format!("{client_input_id} back: {}", input.text)),
                _ => {}
            }
        }
        assert_eq!(views, ["shown", "page-1 back: judge me"]);

        // The next one is let in. Nothing said about it later takes it back.
        hub.state.lock().unwrap().turn_active = false;
        let words = UserInput::from("let me in");
        hub.submit_confirmed_with_echo(words.clone(), words, Some("page-2".into()))
            .await
            .unwrap();
        pump(CodingRuntimeEvent::Agent(AgentEvent::Accepted {
            command: "page-2".into(),
            turn: Some(2),
            steered: false,
        }));
        assert!(hub.state.lock().unwrap().opening_sends.is_empty());
        assert_eq!(shown(&hub.join().unwrap().replay), 1);
        assert_eq!(hub.join().unwrap().withdrawn.len(), 1);
    }

    /// A queued message opening the next turn leaves the rest waiting: a tab
    /// that joins then still gets the list from the replay.
    #[test]
    fn a_tab_joining_after_a_queued_turn_began_still_sees_the_rest_waiting() {
        let hub = LiveViewHub::new();
        let (runtime, _) = control();
        let binding = hub.bind("s", "/s".into(), snapshot("s"), runtime).unwrap();
        hub.state
            .lock()
            .unwrap()
            .queued_echo
            .insert("web-a".into(), (UserInput::from("a"), QueueOrigin::Browser));
        let item = |receipt: &str| atomcode_coding::QueuedPreview {
            recovered: false,
            receipt: receipt.into(),
            text: receipt.into(),
            images: 0,
        };
        for (sequence, event) in [
            CodingRuntimeEvent::QueueChanged {
                items: vec![item("web-b"), item("web-c")],
                removed: Vec::new(),
            },
            CodingRuntimeEvent::Agent(AgentEvent::Accepted {
                command: "web-a".into(),
                turn: Some(3),
                steered: false,
            }),
        ]
        .into_iter()
        .enumerate()
        {
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: binding.generation,
                    sequence: sequence as u64 + 1,
                    event,
                },
            )
            .unwrap();
        }
        let waiting: Vec<Vec<String>> = hub
            .join()
            .unwrap()
            .replay
            .into_iter()
            .filter_map(|observation| match observation.event {
                LiveViewEvent::Runtime(CodingRuntimeEvent::QueueChanged { items, .. }) => {
                    Some(items.into_iter().map(|item| item.receipt).collect())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            waiting,
            vec![vec!["web-b".to_string(), "web-c".to_string()]]
        );
    }

    /// Issue #1909: a queued message reaches the runtime without the hub, so
    /// the hub echoes it when a turn takes it (whoever queued it) and hands it
    /// back to the browser that queued it when the runtime withdraws it.
    #[test]
    fn queued_messages_are_echoed_when_taken_and_handed_back_when_withdrawn() {
        let hub = LiveViewHub::new();
        let (runtime, _) = control();
        let binding = hub.bind("s", "/s".into(), snapshot("s"), runtime).unwrap();
        let mut peer = hub.join().unwrap().receiver;
        // A browser's own queued message (what `enqueue_confirmed_with_echo_for`
        // records before the runtime can answer under it).
        hub.state.lock().unwrap().queued_echo.insert(
            "web-1".into(),
            (UserInput::from("from the browser"), QueueOrigin::Browser),
        );
        let mut sequence = 0;
        let mut send = |event: CodingRuntimeEvent| {
            sequence += 1;
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: binding.generation,
                    sequence,
                    event,
                },
            )
            .unwrap();
        };
        send(CodingRuntimeEvent::QueueChanged {
            items: vec![
                atomcode_coding::QueuedPreview {
                    recovered: false,
                    receipt: "web-1".into(),
                    text: "from the browser".into(),
                    images: 0,
                },
                atomcode_coding::QueuedPreview {
                    recovered: false,
                    receipt: "tui-7".into(),
                    text: "from the terminal".into(),
                    images: 0,
                },
            ],
            removed: Vec::new(),
        });
        send(CodingRuntimeEvent::Agent(AgentEvent::Accepted {
            command: "tui-7".into(),
            turn: Some(4),
            steered: false,
        }));
        send(CodingRuntimeEvent::Agent(AgentEvent::Rejected {
            command: "web-1".into(),
            error: atomcode_kernel::event::CommandError::NotRunning,
        }));

        let mut echoed = Vec::new();
        let mut withdrawn = Vec::new();
        while let Ok(observation) = peer.try_recv() {
            match observation.event {
                LiveViewEvent::InputAccepted {
                    input,
                    client_input_id,
                    turn_id,
                } => echoed.push((input.text, client_input_id, turn_id)),
                LiveViewEvent::QueueWithdrawn {
                    client_input_id,
                    input,
                } => withdrawn.push((client_input_id, input.text)),
                _ => {}
            }
        }
        assert_eq!(
            echoed,
            vec![("from the terminal".to_string(), None, Some(4))],
            "the terminal's message is drawn when its turn takes it"
        );
        assert_eq!(
            withdrawn,
            vec![("web-1".to_string(), "from the browser".to_string())]
        );
        let returning = hub.join().unwrap().withdrawn;
        assert!(
            matches!(&returning[..], [(id, input)] if id == "web-1" && input.text == "from the browser"),
            "a page that was elsewhere still gets its words back"
        );
        assert!(hub.state.lock().unwrap().queued_echo.is_empty());

        // A deletion is never answered: the list's `removed` lets go of it.
        hub.state.lock().unwrap().queued_echo.insert(
            "web-2".into(),
            (UserInput::from("never mind"), QueueOrigin::Browser),
        );
        send(CodingRuntimeEvent::QueueChanged {
            items: Vec::new(),
            removed: vec!["web-2".into()],
        });
        assert!(hub.state.lock().unwrap().queued_echo.is_empty());
    }

    #[test]
    fn replacing_a_running_view_notifies_old_peers_and_rejects_old_events() {
        let hub = LiveViewHub::new();
        let (old, _) = control();
        let previous = hub
            .bind("old", "/old".into(), snapshot("old"), old.clone())
            .unwrap();
        let mut peer = hub.join().unwrap().receiver;
        old.status.lock().unwrap().phase = RuntimePhase::InTurn;
        let (incoming, _) = control();
        let view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
            1,
            "review".into(),
            "/review".into(),
            snapshot("review"),
        );
        let next = hub
            .replace_live_view(&previous, view, "p".into(), "f".into(), incoming)
            .unwrap();
        assert_ne!(next.id, previous.id);
        let notice = peer.try_recv().unwrap();
        assert_eq!(notice.binding_id, previous.id);
        assert!(
            matches!(notice.event, LiveViewEvent::Runtime(CodingRuntimeEvent::SessionChanged(changed))
            if changed.session_id.as_deref() == Some("review"))
        );
        assert_eq!(hub.join().unwrap().snapshot.messages[0].text, "review");
        assert_eq!(
            hub.publish(
                &previous,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence: 999,
                    event: CodingRuntimeEvent::Agent(AgentEvent::TextDelta("late old text".into())),
                }
            ),
            Err(HubError::StaleBinding)
        );
    }

    #[test]
    fn replacing_a_waiting_or_reconfiguring_view_leaves_it_intact() {
        for phase in [RuntimePhase::WaitingApproval, RuntimePhase::Reconfiguring] {
            let hub = LiveViewHub::new();
            let (old, _) = control();
            let previous = hub
                .bind("old", "/old".into(), snapshot("old"), old.clone())
                .unwrap();
            old.status.lock().unwrap().phase = phase;
            let (incoming, _) = control();
            let view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
                1,
                "review".into(),
                "/review".into(),
                snapshot("review"),
            );
            assert_eq!(
                hub.replace_live_view(&previous, view, "p".into(), "f".into(), incoming),
                Err(HubError::ActiveTurn)
            );
            assert_eq!(hub.binding().unwrap(), previous);
            assert_eq!(hub.join().unwrap().snapshot.messages[0].text, "old");
        }
    }

    #[test]
    fn a_published_request_blocks_handover_before_the_status_watch_catches_up() {
        let hub = LiveViewHub::new();
        let (old, _) = control();
        let previous = hub
            .bind("old", "/old".into(), snapshot("old"), old)
            .unwrap();
        hub.publish(
            &previous,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                    id: 42,
                    kind: "approval".into(),
                    payload: serde_json::json!({}),
                }),
            },
        )
        .unwrap();
        let (incoming, _) = control();
        let view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
            1,
            "review".into(),
            "/review".into(),
            snapshot("review"),
        );
        let mut committed = false;
        assert_eq!(
            hub.replace_live_view_and(&previous, view, "p".into(), "f".into(), incoming, || {
                committed = true
            }),
            Err(HubError::ActiveTurn)
        );
        assert!(!committed, "a refused handover never commits the driver");
        assert_eq!(hub.binding().unwrap(), previous);
    }

    #[test]
    fn a_live_view_binds_during_a_turn_and_keeps_requests_and_sequence_watermark() {
        let hub = LiveViewHub::new();
        let (previous, _) = control();
        hub.bind("previous", "/old".into(), snapshot("previous"), previous)
            .unwrap();
        let (control, _) = control();
        control.status.lock().unwrap().phase = RuntimePhase::WaitingApproval;
        assert!(matches!(
            hub.bind("s", "/one".into(), snapshot("history"), control.clone()),
            Err(HubError::ActiveTurn)
        ));
        let mut view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
            1,
            "s".into(),
            "/one".into(),
            snapshot("history"),
        );
        view.events = vec![
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 4,
                event: CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
            },
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 5,
                event: CodingRuntimeEvent::Agent(AgentEvent::TextDelta("partial".into())),
            },
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 6,
                event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                    id: 42,
                    kind: "approval".into(),
                    payload: serde_json::json!({"tool":"bash"}),
                }),
            },
        ];
        view.sequence = Some(6);
        let binding = hub
            .bind_live_view(
                view.clone(),
                "provider".into(),
                "fingerprint".into(),
                control.clone(),
            )
            .unwrap();
        assert_eq!(binding.id, 2);
        let joined = hub.join().unwrap();
        assert_eq!(joined.snapshot.messages[0].text, "history");
        assert_eq!(joined.replay.len(), 3);
        assert!(joined
            .replay
            .iter()
            .all(|event| event.binding_id == binding.id));
        assert!(hub.state.lock().unwrap().pending_requests.contains_key(&42));
        assert!(hub.state.lock().unwrap().turn_active);
        assert_eq!(
            hub.publish(&binding, view.events[2].clone()),
            Err(HubError::StaleEvent)
        );
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 7,
                event: CodingRuntimeEvent::Agent(AgentEvent::TextDelta("new".into())),
            },
        )
        .unwrap();
        assert_eq!(hub.join().unwrap().replay.len(), 4);
        assert!(matches!(
            hub.bind_live_view(view.clone(), "p".into(), "f".into(), control.clone()),
            Err(HubError::ActiveTurn)
        ));
        control.status.lock().unwrap().generation = 2;
        assert!(matches!(
            LiveViewHub::new().bind_live_view(view, "p".into(), "f".into(), control),
            Err(HubError::StaleBinding)
        ));
    }

    #[test]
    fn web_steer_correlation_uses_runtime_payload_and_returns_client_identity() {
        let runtime_input = UserInput {
            text: "look\n\n[图片内容（由 vl 识别）]\na cat".into(),
            images: Vec::new(),
        };
        let mut state = HubState::default();
        state.pending_web_steers.push_back(PendingWebSteer {
            runtime_input: runtime_input.clone(),
            client_input_id: "web-1".into(),
        });
        let folded = vec![atomcode_kernel::event::SteeredInput {
            text: runtime_input.text,
            images: runtime_input.images,
        }];

        assert_eq!(
            correlate_web_steers_locked(&mut state, &folded),
            vec![Some("web-1".into())]
        );
        assert!(state.pending_web_steers.is_empty());
    }

    #[test]
    fn queued_context_input_does_not_block_later_web_steer_correlation() {
        let mut state = HubState::default();
        for (text, id) in [("queued-next-turn", "web-1"), ("folded-now", "web-2")] {
            state.pending_web_steers.push_back(PendingWebSteer {
                runtime_input: UserInput::from(text),
                client_input_id: id.into(),
            });
        }

        let folded = vec![atomcode_kernel::event::SteeredInput {
            text: "folded-now".into(),
            images: Vec::new(),
        }];
        assert_eq!(
            correlate_web_steers_locked(&mut state, &folded),
            vec![Some("web-2".into())]
        );
        assert_eq!(state.pending_web_steers.len(), 1);
        assert_eq!(state.pending_web_steers[0].client_input_id, "web-1");
    }

    #[test]
    fn correlated_web_steer_drops_image_bytes_but_compatibility_input_keeps_them() {
        let image = atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: "large-base64".into(),
        };
        let mut inputs = vec![
            atomcode_kernel::event::SteeredInput {
                text: "owned".into(),
                images: vec![image.clone()],
            },
            atomcode_kernel::event::SteeredInput {
                text: "legacy".into(),
                images: vec![image.clone()],
            },
        ];

        redact_correlated_steer_images(&mut inputs, &[Some("web-1".into()), None]);

        assert!(inputs[0].images.is_empty());
        assert_eq!(inputs[1].images, vec![image]);
    }

    #[test]
    fn late_join_receives_goal_state_after_turn_replay_is_empty() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("one"), control)
            .unwrap();

        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::GoalChanged(GoalProgress {
                    control_id: uuid::Uuid::nil(),
                    report: Default::default(),
                    evaluation_ready: false,
                    active: true,
                    terminal: None,
                    phase: GoalPhase::Pursuing,
                    round: 0,
                    max_rounds: Some(3),
                    elapsed_secs: 12,
                    condition: "finish the task".into(),
                    last_reason: None,
                    recovery: None,
                }),
            },
        )
        .unwrap();

        let join = hub.join().unwrap();
        assert!(join.replay.is_empty());
        assert_eq!(join.goal_progress.unwrap().elapsed_secs, 12);
    }

    #[test]
    fn seeding_goal_does_not_consume_runtime_sequence_zero() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("one"), control)
            .unwrap();
        hub.seed_goal_progress(
            &binding,
            GoalProgress {
                control_id: uuid::Uuid::nil(),
                report: Default::default(),
                evaluation_ready: false,
                active: true,
                terminal: None,
                phase: GoalPhase::Pursuing,
                round: 0,
                max_rounds: None,
                elapsed_secs: 0,
                condition: "finish".into(),
                last_reason: None,
                recovery: None,
            },
        )
        .unwrap();

        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 0,
                event: CodingRuntimeEvent::GoalChanged(GoalProgress {
                    control_id: uuid::Uuid::nil(),
                    report: Default::default(),
                    evaluation_ready: false,
                    active: true,
                    terminal: None,
                    phase: GoalPhase::Pursuing,
                    round: 1,
                    max_rounds: None,
                    elapsed_secs: 1,
                    condition: "finish".into(),
                    last_reason: None,
                    recovery: None,
                }),
            },
        )
        .expect("the first runtime event must not be treated as stale");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn persona_inspection_rejects_another_view_without_rebinding() {
        let project = tempfile::tempdir().unwrap();
        let runtime =
            atomcode_coding::runtime::testkit::runtime_with_a_fake_agent(project.path(), None)
                .await;
        let hub = LiveViewHub::new();
        hub.bind(
            "session-a",
            project.path().to_path_buf(),
            snapshot("one"),
            Arc::new(RealControl {
                handle: runtime.handle.clone(),
            }),
        )
        .unwrap();
        let before = hub.binding().unwrap();
        assert!(matches!(
            hub.persona("session-b".into()).await,
            Err(HubError::RuntimeUnavailable)
        ));
        let after = hub.binding().unwrap();
        assert_eq!(before.id, after.id);
        assert_eq!(before.session_id, after.session_id);
        runtime.handle.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn quality_changes_reject_another_session_without_rebinding() {
        let project = tempfile::tempdir().unwrap();
        let runtime =
            atomcode_coding::runtime::testkit::runtime_with_a_fake_agent(project.path(), None)
                .await;
        let hub = LiveViewHub::new();
        hub.bind(
            "session-a",
            project.path().to_path_buf(),
            snapshot("one"),
            Arc::new(RealControl {
                handle: runtime.handle.clone(),
            }),
        )
        .unwrap();
        let before = hub.binding().unwrap();
        let result = hub.quality("session-b".into(), "off".into()).await;
        assert!(
            matches!(result, Err(HubError::RuntimeRejected(message)) if message.contains("different session"))
        );
        assert_eq!(hub.binding().unwrap().id, before.id);
        runtime.handle.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn mcp_session_pause_rejects_another_session_without_rebinding() {
        let project = tempfile::tempdir().unwrap();
        let runtime =
            atomcode_coding::runtime::testkit::runtime_with_a_fake_agent(project.path(), None)
                .await;
        let hub = LiveViewHub::new();
        hub.bind(
            "session-a",
            project.path().to_path_buf(),
            snapshot("one"),
            Arc::new(RealControl {
                handle: runtime.handle.clone(),
            }),
        )
        .unwrap();
        let before = hub.binding().unwrap();
        for paused in [None, Some(true), Some(false)] {
            assert_eq!(
                hub.mcp_session("session-b".into(), paused).await,
                Err(HubError::StaleBinding)
            );
            assert_eq!(hub.binding().unwrap().id, before.id);
        }
        use atomcode_coding::parts::McpAction;
        for action in [McpAction::Reconnect, McpAction::Enable, McpAction::Disable] {
            assert_eq!(
                hub.mcp_server_action("session-b", "docs".into(), action)
                    .await,
                Err(HubError::StaleBinding)
            );
            assert_eq!(hub.binding().unwrap().id, before.id);
        }
        runtime.handle.shutdown().await.unwrap();
    }

    #[derive(Clone)]
    struct FakeControl {
        status: Arc<Mutex<RuntimeStatus>>,
        commands: Arc<Mutex<Vec<DriverCommand>>>,
    }

    impl LiveRuntimeControl for FakeControl {
        fn status(&self) -> RuntimeStatus {
            *self.status.lock().unwrap()
        }

        fn dispatch(&self, command: DriverCommand) -> Result<(), RuntimeUnavailable> {
            self.commands.lock().unwrap().push(command);
            Ok(())
        }

        fn handle(&self) -> Option<atomcode_coding::CodingRuntimeHandle> {
            None
        }
    }

    fn control() -> (Arc<FakeControl>, Arc<Mutex<Vec<DriverCommand>>>) {
        let commands = Arc::new(Mutex::new(Vec::new()));
        (
            Arc::new(FakeControl {
                status: Arc::new(Mutex::new(RuntimeStatus {
                    generation: 1,
                    phase: RuntimePhase::Ready,
                })),
                commands: commands.clone(),
            }),
            commands,
        )
    }

    /// A control whose handle is a *real* runtime (the coding testkit's fake
    /// agent behind it), for the hub paths that need the runtime's own answers
    /// rather than a recorded command.
    struct RealControl {
        handle: atomcode_coding::CodingRuntimeHandle,
    }

    impl LiveRuntimeControl for RealControl {
        fn status(&self) -> RuntimeStatus {
            // The runtime's own reading, not a constant: the hub checks the
            // receipt's generation against this one, and a fresh owner is 0.
            atomcode_coding::CodingRuntimeHandle::status(&self.handle)
        }

        fn dispatch(&self, command: DriverCommand) -> Result<(), RuntimeUnavailable> {
            self.handle.dispatch(command)
        }

        fn handle(&self) -> Option<atomcode_coding::CodingRuntimeHandle> {
            Some(self.handle.clone())
        }
    }

    /// A submit the stop caught before anything was sent reaches no view as an
    /// accepted message.
    ///
    /// The hub is the one driver that could still say otherwise: its HTTP reply
    /// for such a submit is `accepted: false` (`live_api`), and every other
    /// driver — the CLI adapter — answers its receipt `NotRunning` without
    /// echoing. The view projection used to be published regardless, which put
    /// the words into every open conversation *and* into the replay a
    /// reconnecting tab reads.
    #[tokio::test]
    async fn a_submit_stopped_before_anything_was_sent_is_not_echoed_to_the_view() {
        let project = tempfile::tempdir().unwrap();
        let reading = Arc::new(atomcode_coding::runtime::testkit::ReadingThatNeverEnds::new());
        let runtime = atomcode_coding::runtime::testkit::runtime_with_a_fake_agent(
            project.path(),
            Some(reading.clone()),
        )
        .await;
        let hub = Arc::new(LiveViewHub::new());
        hub.bind(
            "session-1",
            project.path().to_path_buf(),
            snapshot("one"),
            Arc::new(RealControl {
                handle: runtime.handle.clone(),
            }),
        )
        .unwrap();
        let mut watch = hub.join().unwrap();

        // A turn is already running: that is the shape this reaches. The web's
        // own stop is gated on `turn_active`, so only a message that joins a
        // running turn can be stopped while its picture is being read.
        hub.accept_local_input(UserInput::from("already running"))
            .unwrap();
        while watch.receiver.try_recv().is_ok() {}

        let submitting = tokio::spawn({
            let hub = hub.clone();
            async move {
                let picture = UserInput {
                    text: "what is this".into(),
                    images: vec![atomcode_kernel::message::ImageContent {
                        media_type: "image/png".into(),
                        data: "x".into(),
                    }],
                };
                hub.submit_confirmed_with_echo(picture.clone(), picture, Some("web-1".into()))
                    .await
            }
        });
        // The picture is being read now — the window a stop has to land in.
        for _ in 0..200 {
            if reading.entered() > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(reading.entered(), 1, "the picture is being read");

        let binding = &watch.binding;
        let previous_process = format!("{}:{}", uuid::Uuid::nil(), binding.id);
        for (session, binding_id) in [
            ("session-1", previous_process),
            ("another-session", binding.receipt_id()),
        ] {
            assert!(matches!(
                hub.cancel_turn(session, &binding_id, binding.generation, 1)
                    .await,
                Err(HubError::StaleBinding)
            ));
        }
        assert!(matches!(
            hub.cancel_confirmed(Some("another-session")).await,
            Err(HubError::StaleBinding)
        ));
        hub.cancel_confirmed(Some("session-1"))
            .await
            .expect("the stop is taken");
        let receipt = submitting
            .await
            .expect("the submit task")
            .expect("the submit was taken");
        assert!(
            matches!(receipt, atomcode_coding::SubmitReceipt::NotSent { .. }),
            "nothing reached the agent, and the receipt has to say so: {receipt:?}"
        );

        let said: Vec<_> = std::iter::from_fn(|| watch.receiver.try_recv().ok())
            .map(|observation| observation.event)
            .collect();
        assert!(
            !said
                .iter()
                .any(|event| matches!(event, LiveViewEvent::InputAccepted { .. })),
            "a message that never went was echoed as accepted: {said:#?}"
        );
    }

    fn snapshot(text: &str) -> SessionSnapshot {
        SessionSnapshot::new(vec![Message::user(text)])
    }

    /// A hub that records every move it reports.
    ///
    /// The record is what the registry acts on: the hub tells it which
    /// session it now speaks for, and in which order the moves happened.
    fn recording_hub() -> (LiveViewHub, Arc<Mutex<Vec<(u64, u64, String, String)>>>) {
        let moves = Arc::new(Mutex::new(Vec::new()));
        let recorded = moves.clone();
        let hub = LiveViewHub::with_mover(Arc::new(move |hub_id, sequence, previous, session| {
            recorded.lock().unwrap().push((
                hub_id,
                sequence,
                previous.to_string(),
                session.to_string(),
            ));
        }));
        (hub, moves)
    }

    /// A rebind to another session tells the registry where the hub went.
    ///
    /// The registry routes by session id, so a hub that moved and stayed
    /// behind would leave every request about the new session unbound.
    #[test]
    fn a_rebind_to_another_session_reports_the_move() {
        let (hub, moves) = recording_hub();
        let (first, _) = control();
        hub.bind("a", "/work".into(), snapshot("a"), first).unwrap();
        let (next, _) = control();
        hub.bind_with_provider("b", "/work".into(), "p", "f", snapshot("b"), next)
            .unwrap();

        let moves = moves.lock().unwrap();
        assert_eq!(moves.len(), 1, "the rebind must report one move");
        let (hub_id, sequence, previous, session) = &moves[0];
        assert_eq!(*hub_id, hub.hub_id(), "the report names its own hub");
        assert_eq!(previous, "a");
        assert_eq!(session, "b");
        // The first bind already claimed number 1, so this move must claim a
        // later one — a number taken from a fresh counter would be 1 again,
        // and the registry could no longer tell the two reports apart.
        assert!(*sequence > 1, "the move number must follow the bind's");
    }

    /// A session change on a bound hub tells the registry where the hub went.
    ///
    /// This is the path a resume, a fork and a fresh session take.
    #[test]
    fn a_session_change_reports_the_move() {
        let (hub, moves) = recording_hub();
        let (first, _) = control();
        let binding = hub.bind("a", "/work".into(), snapshot("a"), first).unwrap();
        hub.replace_snapshot(&binding, "b".into(), "/work".into(), snapshot("b"))
            .unwrap();

        let moves = moves.lock().unwrap();
        assert_eq!(moves.len(), 1, "the session change must report one move");
        let (hub_id, sequence, previous, session) = &moves[0];
        assert_eq!(*hub_id, hub.hub_id());
        assert_eq!(previous, "a");
        assert_eq!(session, "b");
        assert!(*sequence > 1, "the move number must follow the bind's");
    }

    /// A view installed for another session tells the registry where the hub
    /// went.
    ///
    /// This is the path a terminal host takes when it hands its shared view
    /// to another runtime.
    #[test]
    fn a_view_installed_for_another_session_reports_the_move() {
        let (hub, moves) = recording_hub();
        let (first, _) = control();
        let binding = hub.bind("a", "/work".into(), snapshot("a"), first).unwrap();
        let view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
            1,
            "b".into(),
            "/work".into(),
            snapshot("b"),
        );
        let (next, _) = control();
        hub.replace_live_view(&binding, view, "p".into(), "f".into(), next)
            .unwrap();

        let moves = moves.lock().unwrap();
        assert_eq!(moves.len(), 1, "the install must report one move");
        let (hub_id, sequence, previous, session) = &moves[0];
        assert_eq!(*hub_id, hub.hub_id());
        assert_eq!(previous, "a");
        assert_eq!(session, "b");
        // The view is built in a **staging hub** with its own counter, so the
        // number must be carried over from this hub — a number taken from the
        // staging hub's counter would be 1 again, and the registry could no
        // longer tell which of two reports is the newer one.
        assert!(*sequence > 1, "the move number must follow the bind's");
    }

    /// Each move on a hub claims a later number than the one before it.
    ///
    /// The registry drops a report that is older than the one it already
    /// applied: two moves can be reported out of order, and only a number
    /// taken at the moment of the change says which is newer.
    #[test]
    fn each_move_on_a_hub_claims_a_later_number() {
        let (hub, moves) = recording_hub();
        let (control, _) = control();
        let binding = hub
            .bind("a", "/work".into(), snapshot("a"), control)
            .unwrap();
        hub.replace_snapshot(&binding, "b".into(), "/work".into(), snapshot("b"))
            .unwrap();
        hub.replace_snapshot(&binding, "c".into(), "/work".into(), snapshot("c"))
            .unwrap();

        let moves = moves.lock().unwrap();
        assert_eq!(moves.len(), 2, "both moves must be reported");
        assert!(
            moves[0].1 < moves[1].1,
            "move numbers must increase: {:?}",
            moves
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_prepared_message_does_not_follow_a_rebound_hub() {
        let project = tempfile::tempdir().unwrap();
        let mut runtime =
            atomcode_coding::runtime::testkit::runtime_with_a_fake_agent(project.path(), None)
                .await;
        let hub = LiveViewHub::new();
        let control = Arc::new(RealControl {
            handle: runtime.handle.clone(),
        });
        hub.bind("A", project.path().into(), snapshot("A"), control.clone())
            .unwrap();
        let captured = hub.join().unwrap().binding;
        // A projection failure discovered during preparation must still fail
        // closed, just like an ordinary confirmed submission.
        hub.state.lock().unwrap().snapshot_error = Some("projection failed".into());
        let input = UserInput::from("only for A");
        assert_eq!(
            hub.submit_confirmed_with_echo_for(&captured, input.clone(), input, None)
                .await,
            Err(HubError::SnapshotUnavailable("projection failed".into()))
        );
        hub.state.lock().unwrap().snapshot_error = None;
        // The HTTP handler is suspended preparing A's input; navigation wins.
        hub.bind("B", project.path().into(), snapshot("B"), control)
            .unwrap();
        let mut view = hub.join().unwrap();
        let input = UserInput::from("only for A");
        assert_eq!(
            hub.submit_confirmed_with_echo_for(
                &captured,
                input.clone(),
                input,
                Some("A-send".into())
            )
            .await,
            Err(HubError::StaleBinding)
        );
        assert!(
            runtime.commands.try_recv().is_err(),
            "no message reached the agent"
        );
        assert!(
            view.receiver.try_recv().is_err(),
            "no accepted echo reached B"
        );

        let input = UserInput::from("only for B");
        let receipt = hub
            .submit_confirmed_with_echo_for(
                &view.binding,
                input.clone(),
                input,
                Some("B-send".into()),
            )
            .await
            .unwrap();
        let atomcode_coding::SubmitReceipt::Started { turn_id, .. } = receipt else {
            panic!("the idle session must start a turn: {receipt:?}");
        };
        assert!(
            std::iter::from_fn(|| view.receiver.try_recv().ok()).any(|observation| {
                matches!(observation.event, LiveViewEvent::InputAccepted {
                client_input_id: Some(id),
                turn_id: Some(echoed),
                ..
            } if id == "B-send" && echoed == turn_id)
            })
        );
        let sent = runtime.commands.recv().await.unwrap();
        assert!(
            matches!(&sent, atomcode_kernel::event::AgentCommand::Tagged { id, .. } if id == "B-send"),
            "{sent:?}"
        );
        assert!(matches!(sent.untagged(),
            atomcode_kernel::event::AgentCommand::SendMessage { text, .. } if text == "only for B"));
        runtime.handle.shutdown().await.unwrap();
    }

    #[test]
    fn same_generation_and_identity_is_a_noop_session_change() {
        let binding = LiveBinding {
            hub_id: 1,
            id: 1,
            generation: 7,
            session_id: "session-1".into(),
            working_dir: PathBuf::from("/project"),
            provider: "test".into(),
            provider_fingerprint: "test".into(),
        };
        let unchanged = atomcode_coding::SessionChanged {
            generation: atomcode_coding::RuntimeGeneration(7),
            session_id: Some("session-1".into()),
            working_dir: PathBuf::from("/project"),
        };
        assert!(session_change_is_noop(&binding, &unchanged));

        let changed = atomcode_coding::SessionChanged {
            generation: atomcode_coding::RuntimeGeneration(8),
            ..unchanged
        };
        assert!(!session_change_is_noop(&binding, &changed));
    }

    #[test]
    fn unbound_controls_fail_explicitly() {
        let hub = LiveViewHub::new();
        let error = hub
            .submit(UserInput {
                text: "hello".into(),
                images: Vec::new(),
            })
            .unwrap_err();
        assert_eq!(error, HubError::Unbound);
    }

    /// `/health`'s `pending_approvals` is computed from this count. It has to
    /// count only the kind asked about, and reach zero when the entry clears —
    /// a stale "waiting" keeps telling the person to act on nothing.
    #[test]
    fn pending_requests_are_counted_by_kind_and_drop_to_zero() {
        let hub = LiveViewHub::new();
        {
            let mut state = hub.state.lock().unwrap_or_else(|error| error.into_inner());
            for (id, kind) in [(1u64, "approval"), (2, "approval"), (3, "other")] {
                state.pending_requests.insert(
                    id,
                    PendingRequest {
                        approval_id: None,
                        kind: kind.into(),
                        payload: serde_json::json!({}),
                    },
                );
            }
        }
        assert_eq!(hub.pending_count_of_kind("approval"), 2);
        assert_eq!(hub.pending_count_of_kind("other"), 1);
        assert_eq!(hub.pending_count_of_kind("absent"), 0);
        assert!(hub.waits_for_answer());

        hub.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending_requests
            .clear();
        assert_eq!(hub.pending_count_of_kind("approval"), 0);
        assert!(!hub.waits_for_answer());

        // A question the turn went on without holds nothing up.
        hub.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending_requests
            .insert(
                4,
                PendingRequest {
                    approval_id: None,
                    kind: atomcode_capabilities::tools::request_user_input::REQUEST_USER_INPUT_KIND
                        .into(),
                    payload: serde_json::json!({ "goal_question_pending": true }),
                },
            );
        assert!(!hub.waits_for_answer());
    }

    #[tokio::test]
    async fn confirmed_submit_requires_an_authoritative_runtime_handle() {
        let hub = LiveViewHub::new();
        let (control, commands) = control();
        hub.bind("session-1", PathBuf::from("/one"), snapshot("one"), control)
            .unwrap();

        let error = hub
            .submit_confirmed(UserInput::from("hello"))
            .await
            .unwrap_err();

        assert_eq!(error, HubError::RuntimeUnavailable);
        assert!(commands.lock().unwrap().is_empty());
        assert!(hub.join().unwrap().replay.is_empty());
    }

    #[test]
    fn stale_binding_and_sequence_are_rejected() {
        let hub = LiveViewHub::new();
        let (first_control, _) = control();
        let first = hub
            .bind(
                "session-1",
                PathBuf::from("/one"),
                snapshot("one"),
                first_control,
            )
            .unwrap();
        let (second_control, _) = control();
        let second = hub
            .bind(
                "session-2",
                PathBuf::from("/two"),
                snapshot("two"),
                second_control,
            )
            .unwrap();

        let stale = hub
            .publish(
                &first,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence: 1,
                    event: CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
                },
            )
            .unwrap_err();
        assert_eq!(stale, HubError::StaleBinding);

        hub.publish(
            &second,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 2,
                event: CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
            },
        )
        .unwrap();
        let duplicate = hub
            .publish(
                &second,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence: 2,
                    event: CodingRuntimeEvent::Agent(AgentEvent::TextDelta("late".into())),
                },
            )
            .unwrap_err();
        assert_eq!(duplicate, HubError::StaleEvent);
    }

    #[test]
    fn a_continued_goal_question_survives_normal_turns_until_its_reply_resolves() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        let payload = serde_json::json!({"goal_question_pending":true,"question":"Which account?"});
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                    id: 42,
                    kind: "request_user_input".into(),
                    payload: payload.clone(),
                }),
            },
        )
        .unwrap();
        assert!(
            !hub.state.lock().unwrap().turn_active,
            "an answerable card alone is not running work"
        );
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 2,
                event: CodingRuntimeEvent::TurnFinished(TurnCompletion::Completed {
                    turn_id: 1,
                    reason: atomcode_kernel::event::StopReason::Stopped,
                    snapshot: Arc::new(snapshot("done")),
                    stats: Default::default(),
                }),
            },
        )
        .unwrap();
        assert_eq!(
            hub.pending_of_kind("request_user_input"),
            Some((42, payload))
        );
        assert_eq!(hub.join().unwrap().replay.len(), 1);
        hub.accept_local_input(UserInput::from("do independent work"))
            .unwrap();
        assert!(
            hub.pending_of_kind("request_user_input").is_some(),
            "ordinary input lost the question"
        );
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 3,
                event: CodingRuntimeEvent::RequestResolved {
                    id: 42,
                    kind: "request_user_input".into(),
                },
            },
        )
        .unwrap();
        assert!(hub.pending_of_kind("request_user_input").is_none());
        assert!(!hub.join().unwrap().replay.iter().any(|event| matches!(
            &event.event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::Request(_))
        )));
    }

    /// Two calls that run together each wait for their own answer.
    #[test]
    fn an_approval_is_found_by_its_own_token() {
        let hub = LiveViewHub::new();
        let (control, _commands) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("one"), control)
            .unwrap();
        for id in 1..=8 {
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence: id,
                    event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                        id,
                        kind: "approval".into(),
                        payload: serde_json::json!({ "call_id": id.to_string() }),
                    }),
                },
            )
            .unwrap();
        }
        let tokens: Vec<_> = hub
            .state
            .lock()
            .unwrap()
            .pending_requests
            .iter()
            .map(|(id, pending)| (*id, pending.approval_id.clone().unwrap()))
            .collect();
        for (id, token) in tokens {
            let (found, payload) = hub.pending_approval(&token).unwrap();
            assert_eq!(
                (found, payload["call_id"].as_str()),
                (id, Some(&*id.to_string()))
            );
        }
        assert!(hub.pending_approval("another").is_none());
    }

    #[test]
    fn a_pending_request_is_read_back_as_the_runtime_raised_it() {
        let hub = LiveViewHub::new();
        let (control, _commands) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("one"), control)
            .unwrap();
        assert_eq!(hub.pending_of_kind("approval"), None);
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                    id: 42,
                    kind: "approval".into(),
                    payload: serde_json::json!({ "tool": "mcp__fs__read" }),
                }),
            },
        )
        .unwrap();
        assert_eq!(
            hub.pending_of_kind("approval"),
            Some((42, serde_json::json!({ "tool": "mcp__fs__read" })))
        );
        assert_eq!(hub.pending_of_kind("request_user_input"), None);
        let token = |hub: &LiveViewHub| {
            let replay = hub.join().unwrap().replay;
            replay
                .iter()
                .find_map(|item| match &item.event {
                    LiveViewEvent::Runtime(CodingRuntimeEvent::Request(request)) => request
                        .payload
                        .get("approval_id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                    _ => None,
                })
                .expect("approval replay has a token")
        };
        let first = token(&hub);
        assert_eq!(
            token(&hub),
            first,
            "reconnect keeps the same request identity"
        );
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 2,
                event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                    id: 42,
                    kind: "approval".into(),
                    payload: serde_json::json!({"tool":"mcp__fs__read"}),
                }),
            },
        )
        .unwrap();
        let newest = hub
            .state
            .lock()
            .unwrap()
            .pending_requests
            .get(&42)
            .unwrap()
            .approval_id
            .clone()
            .unwrap();
        assert_ne!(
            first, newest,
            "reused runtime IDs must not reuse approval identities"
        );
        hub.respond(42, serde_json::json!({ "decision": "allow" }))
            .unwrap();
        assert_eq!(
            hub.pending_of_kind("approval"),
            None,
            "an answered request is no longer something an answer can act on"
        );
    }

    #[test]
    fn terminal_answer_retires_only_its_request_and_reconnect_replay() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("one"), control)
            .unwrap();
        let kind = atomcode_capabilities::tools::request_user_input::REQUEST_USER_INPUT_KIND;
        for (sequence, id) in [(1, 42), (2, 43)] {
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence,
                    event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                        id,
                        kind: kind.into(),
                        payload: serde_json::json!({"question": "Pick one"}),
                    }),
                },
            )
            .unwrap();
        }
        let mut browser = hub.join().unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 3,
                event: CodingRuntimeEvent::RequestResolved {
                    id: 42,
                    kind: kind.into(),
                },
            },
        )
        .unwrap();
        assert!(matches!(
            browser.receiver.try_recv().unwrap().event,
            LiveViewEvent::RequestResolved { request_id: 42, .. }
        ));
        assert_eq!(hub.pending_of_kind(kind).unwrap().0, 43);
        let replay = hub.join().unwrap().replay;
        assert!(!replay.iter().any(|observation| matches!(&observation.event, LiveViewEvent::Runtime(CodingRuntimeEvent::Request(request)) if request.id == 42)));
        assert!(replay.iter().any(|observation| matches!(&observation.event, LiveViewEvent::Runtime(CodingRuntimeEvent::Request(request)) if request.id == 43)));
        // A duplicate or stale terminal must not dismiss the next question.
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 4,
                event: CodingRuntimeEvent::RequestResolved {
                    id: 42,
                    kind: kind.into(),
                },
            },
        )
        .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 5,
                event: CodingRuntimeEvent::RequestResolved {
                    id: 43,
                    kind: "another-kind".into(),
                },
            },
        )
        .unwrap();
        assert_eq!(
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: 0,
                    sequence: 6,
                    event: CodingRuntimeEvent::RequestResolved {
                        id: 43,
                        kind: kind.into()
                    }
                }
            ),
            Err(HubError::StaleEvent)
        );
        assert!(browser.receiver.try_recv().is_err());
        assert_eq!(hub.pending_of_kind(kind).unwrap().0, 43);
    }

    #[test]
    fn pending_request_is_correlated_and_consumed_once() {
        let hub = LiveViewHub::new();
        let (control, commands) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("one"), control)
            .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                    id: 42,
                    kind: "approval".into(),
                    payload: serde_json::json!({}),
                }),
            },
        )
        .unwrap();
        let mut live = hub.join().unwrap();
        assert!(live.replay.iter().any(|observation| matches!(
            &observation.event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::Request(request)) if request.id == 42
        )));

        assert_eq!(
            hub.respond(7, serde_json::Value::Null).unwrap_err(),
            HubError::UnknownRequest(7)
        );
        hub.respond(42, serde_json::json!({ "decision": "allow" }))
            .unwrap();
        assert_eq!(
            hub.respond(42, serde_json::Value::Null).unwrap_err(),
            HubError::UnknownRequest(42)
        );
        assert!(matches!(
            commands.lock().unwrap().as_slice(),
            [DriverCommand::Respond { id: 42, .. }]
        ));
        let resolved = live
            .receiver
            .try_recv()
            .expect("peer sees request terminal");
        assert!(matches!(
            resolved.event,
            LiveViewEvent::RequestResolved {
                request_id: 42,
                ref kind,
            } if kind == "approval"
        ));
        assert!(
            hub.join()
                .unwrap()
                .replay
                .iter()
                .all(|observation| !matches!(
                    &observation.event,
                    LiveViewEvent::Runtime(CodingRuntimeEvent::Request(request)) if request.id == 42
                )),
            "a reconnect must not replay an already-resolved request"
        );
    }

    #[test]
    fn a_page_that_joins_a_long_turn_gets_text_not_every_piece_of_it() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        let progress = |message: &str| AgentEvent::ToolProgress {
            call_id: "c".into(),
            message: message.into(),
        };
        let mut events = vec![AgentEvent::TurnStarted { turn: None }];
        events.extend((0..500).map(|_| AgentEvent::Reasoning("so ".into())));
        events.extend((0..500).map(|n| AgentEvent::TextDelta(format!("{n} "))));
        events.extend((0..500).map(|_| AgentEvent::ToolCallStreaming {
            index: 0,
            id: None,
            name: None,
            arguments: "{".into(),
        }));
        events.extend([progress("1 of 2"), progress("2 of 2")]);
        events.push(AgentEvent::TextDelta("done".into()));
        let mut live = hub.join().unwrap().receiver;
        let sent = events.len();
        for (sequence, event) in events.into_iter().enumerate() {
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence: sequence as u64 + 1,
                    event: CodingRuntimeEvent::Agent(event),
                },
            )
            .unwrap();
            // Who is watching sees each piece as it comes.
            assert!(live.try_recv().is_ok());
        }
        let replay = hub.join().unwrap().replay;
        assert_eq!(replay.len(), 5);
        assert_eq!(replay.last().unwrap().cursor, sent as u64);
        let agent = |at: usize| match &replay[at].event {
            LiveViewEvent::Runtime(CodingRuntimeEvent::Agent(event)) => event.clone(),
            other => panic!("{other:?}"),
        };
        assert!(matches!(agent(1), AgentEvent::Reasoning(text) if text == "so ".repeat(500)));
        assert!(matches!(agent(2), AgentEvent::TextDelta(text)
            if text.starts_with("0 1 2 ") && text.ends_with(" 499 ")));
        assert!(
            matches!(agent(3), AgentEvent::ToolProgress { message, .. } if message == "2 of 2")
        );
        assert!(matches!(agent(4), AgentEvent::TextDelta(text) if text == "done"));
    }

    #[test]
    fn terminal_snapshot_replaces_replay_atomically() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
            },
        )
        .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 2,
                event: CodingRuntimeEvent::Agent(AgentEvent::TextDelta("new".into())),
            },
        )
        .unwrap();
        let during = hub.join().unwrap();
        assert_eq!(during.snapshot.messages[0].text, "old");
        assert_eq!(during.replay.len(), 2);

        let committed = snapshot("committed");
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 3,
                event: CodingRuntimeEvent::TurnFinished(TurnCompletion::Completed {
                    turn_id: 1,
                    reason: atomcode_kernel::event::StopReason::Stopped,
                    snapshot: Arc::new(committed),
                    stats: Default::default(),
                }),
            },
        )
        .unwrap();
        let after = hub.join().unwrap();
        assert_eq!(after.snapshot.messages[0].text, "committed");
        assert!(after.replay.is_empty());
        assert!(matches!(
            during.replay[0].event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { .. }))
        ));
    }

    #[test]
    fn policy_terminal_keeps_only_safe_intervention_for_reconnect() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        let mut intervention =
            atomcode_kernel::event::PolicyIntervention::credential_shell_blocked();
        intervention.id = 42;
        for (sequence, event) in [
            (
                1,
                CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
            ),
            (
                2,
                CodingRuntimeEvent::Agent(AgentEvent::PolicyIntervention { intervention }),
            ),
        ] {
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence,
                    event,
                },
            )
            .unwrap();
        }
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 3,
                event: CodingRuntimeEvent::TurnFinished(TurnCompletion::Completed {
                    turn_id: 1,
                    reason: atomcode_kernel::event::StopReason::PolicyDenied,
                    snapshot: Arc::new(snapshot("committed")),
                    stats: Default::default(),
                }),
            },
        )
        .unwrap();

        let joined = hub.join().unwrap();
        assert_eq!(joined.replay.len(), 1);
        assert!(matches!(
            &joined.replay[0].event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::Agent(
                AgentEvent::PolicyIntervention { .. }
            ))
        ));

        hub.submit(UserInput {
            text: "continue safely".into(),
            images: Vec::new(),
        })
        .unwrap();
        assert!(hub
            .join()
            .unwrap()
            .replay
            .iter()
            .all(|observation| !matches!(
                &observation.event,
                LiveViewEvent::Runtime(CodingRuntimeEvent::Agent(
                    AgentEvent::PolicyIntervention { .. }
                ))
            )));
    }

    #[test]
    fn policy_resolution_clears_replay_and_is_broadcast_without_being_replayed() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        let mut intervention =
            atomcode_kernel::event::PolicyIntervention::credential_shell_blocked();
        intervention.id = 42;
        for (sequence, event) in [
            (
                1,
                CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
            ),
            (
                2,
                CodingRuntimeEvent::Agent(AgentEvent::PolicyIntervention { intervention }),
            ),
            (
                3,
                CodingRuntimeEvent::TurnFinished(TurnCompletion::Completed {
                    turn_id: 1,
                    reason: atomcode_kernel::event::StopReason::PolicyDenied,
                    snapshot: Arc::new(snapshot("committed")),
                    stats: Default::default(),
                }),
            ),
        ] {
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence,
                    event,
                },
            )
            .unwrap();
        }
        assert_eq!(hub.join().unwrap().replay.len(), 1);
        let mut listener = hub.join().unwrap().receiver;

        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 4,
                event: CodingRuntimeEvent::PolicyInterventionResolved {
                    intervention_id: 41,
                    action: PolicyRecoveryAction::SkipStep,
                },
            },
        )
        .unwrap();
        let _ = listener.try_recv().unwrap();
        assert_eq!(hub.join().unwrap().replay.len(), 1);

        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 5,
                event: CodingRuntimeEvent::PolicyInterventionResolved {
                    intervention_id: 42,
                    action: PolicyRecoveryAction::SkipStep,
                },
            },
        )
        .unwrap();

        let broadcast = listener.try_recv().unwrap();
        assert!(matches!(
            broadcast.event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::PolicyInterventionResolved {
                intervention_id: 42,
                action: PolicyRecoveryAction::SkipStep,
            })
        ));
        assert!(hub.join().unwrap().replay.is_empty());
    }

    #[test]
    fn a_new_turn_start_clears_a_lingering_policy_intervention() {
        // A turn started outside `submit` (embedded TUI / sync mode drives the
        // runtime handle directly) must not carry the prior turn's recovery
        // contract into this turn's replay — a reconnecting client would else
        // render a stale credential-recovery card for an unrelated turn.
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        for (sequence, event) in [
            (
                1,
                CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
            ),
            (
                2,
                CodingRuntimeEvent::Agent(AgentEvent::PolicyIntervention {
                    intervention:
                        atomcode_kernel::event::PolicyIntervention::credential_shell_blocked(),
                }),
            ),
            (
                3,
                CodingRuntimeEvent::TurnFinished(TurnCompletion::Completed {
                    turn_id: 1,
                    reason: atomcode_kernel::event::StopReason::PolicyDenied,
                    snapshot: Arc::new(snapshot("committed")),
                    stats: Default::default(),
                }),
            ),
        ] {
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence,
                    event,
                },
            )
            .unwrap();
        }
        assert_eq!(hub.join().unwrap().replay.len(), 1);

        // The next turn begins straight from the runtime (no `submit`).
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 4,
                event: CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
            },
        )
        .unwrap();

        assert!(hub
            .join()
            .unwrap()
            .replay
            .iter()
            .all(|observation| !matches!(
                &observation.event,
                LiveViewEvent::Runtime(CodingRuntimeEvent::Agent(
                    AgentEvent::PolicyIntervention { .. }
                ))
            )));
    }

    /// `/undo` in the terminal: a page connecting from then on gets the
    /// conversation it left, and one already there is told.
    #[test]
    fn an_undo_replaces_the_conversation_pages_are_given() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        let mut page = hub.join().unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 2,
                sequence: 1,
                event: CodingRuntimeEvent::UndoFinished(Ok(atomcode_coding::runtime::UndoResult {
                    generation: atomcode_coding::RuntimeGeneration(2),
                    snapshot: Arc::new(snapshot("kept")),
                    restored_prompt: "taken back".into(),
                    target_n: 2,
                    prompts_before: 2,
                })),
            },
        )
        .unwrap();

        assert!(matches!(
            page.receiver.try_recv().unwrap().event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::UndoFinished(Ok(_)))
        ));
        let joined = hub.join().unwrap();
        assert_eq!(joined.snapshot.messages, snapshot("kept").messages);
        assert!(joined.replay.is_empty(), "nothing tells it twice");
    }

    #[test]
    fn generation_advance_invalidates_pending_interactions() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                    id: 42,
                    kind: "approval".into(),
                    payload: serde_json::json!({}),
                }),
            },
        )
        .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 2,
                sequence: 2,
                event: CodingRuntimeEvent::Reconfigured {
                    operation: atomcode_coding::ReconfigureKind::Provider,
                },
            },
        )
        .unwrap();

        assert_eq!(hub.join().unwrap().binding.generation, 2);
        assert_eq!(
            hub.respond(42, serde_json::Value::Null).unwrap_err(),
            HubError::UnknownRequest(42)
        );
        assert_eq!(
            hub.publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence: 3,
                    event: CodingRuntimeEvent::Agent(AgentEvent::Warning("late".into())),
                },
            )
            .unwrap_err(),
            HubError::StaleEvent
        );
    }

    #[test]
    fn active_shared_views_can_be_revoked_and_reattached_without_cancelling() {
        for phase in [RuntimePhase::InTurn, RuntimePhase::WaitingApproval] {
            let hub = LiveViewHub::new();
            let (control, commands) = control();
            control.status.lock().unwrap().phase = phase;
            let mut view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
                1,
                "terminal".into(),
                "/one".into(),
                snapshot("history"),
            );
            view.events = vec![
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence: 1,
                    event: CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
                },
                SequencedRuntimeEvent {
                    generation: 1,
                    sequence: 2,
                    event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                        id: 42,
                        kind: "approval".into(),
                        payload: serde_json::json!({"tool":"bash"}),
                    }),
                },
            ];
            view.sequence = Some(2);
            let mut binding = hub
                .bind_live_view(view.clone(), "p".into(), "f".into(), control.clone())
                .unwrap();
            // logout, then stop, then restart while the same runtime is active.
            for _ in 0..3 {
                assert_eq!(hub.unbind(&binding).unwrap_err(), HubError::ActiveTurn);
                hub.detach(&binding).unwrap();
                assert!(matches!(hub.join(), Err(HubError::Unbound)));
                assert!(hub.respond(42, serde_json::Value::Null).is_err());
                let next = hub
                    .bind_live_view(view.clone(), "p".into(), "f".into(), control.clone())
                    .unwrap();
                assert_ne!(next.id, binding.id);
                assert_eq!(hub.detach(&binding).unwrap_err(), HubError::StaleBinding);
                assert_eq!(
                    hub.publish(
                        &binding,
                        SequencedRuntimeEvent {
                            generation: 1,
                            sequence: 3,
                            event: CodingRuntimeEvent::Agent(AgentEvent::TextDelta("late".into())),
                        }
                    )
                    .unwrap_err(),
                    HubError::StaleBinding
                );
                assert_eq!(hub.join().unwrap().binding, next);
                binding = next;
            }
            assert!(
                commands.lock().unwrap().is_empty(),
                "detach must not dispatch cancel or shutdown"
            );
            assert_eq!(control.status().phase, phase);
            hub.detach(&binding).unwrap();
        }
    }

    /// A runtime that has been shut down is unbound even when the hub still
    /// believes its turn is running — the flag outlived the runtime, e.g. the
    /// event forwarding stopped before the terminal event arrived.
    ///
    /// Replacing a runtime used `unbind` and ignored its refusal: the old
    /// runtime was already dead, the binding stayed, and every later bind hit
    /// `ActiveTurn` — a `/live?session_id=` that 404s until someone knows to
    /// call `/live/release`.
    #[test]
    fn a_retired_runtime_is_unbound_even_with_a_turn_flag_left_behind() {
        let hub = LiveViewHub::new();
        let (first, _) = control();
        let old = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), first)
            .unwrap();
        hub.submit(UserInput {
            text: "hello".into(),
            images: Vec::new(),
        })
        .unwrap();
        assert_eq!(hub.unbind(&old).unwrap_err(), HubError::ActiveTurn);

        hub.unbind_retired(&old).unwrap();
        let (second, _) = control();
        hub.bind("session-2", PathBuf::from("/two"), snapshot("new"), second)
            .expect("the replacement binds once the retired runtime is gone");
    }

    /// Retiring is scoped to the binding named: it never clears a successor.
    #[test]
    fn retiring_a_runtime_does_not_unbind_its_successor() {
        let hub = LiveViewHub::new();
        let (first, _) = control();
        let old = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), first)
            .unwrap();
        hub.unbind_retired(&old).unwrap();
        let (second, _) = control();
        let new = hub
            .bind("session-2", PathBuf::from("/two"), snapshot("new"), second)
            .unwrap();

        assert_eq!(
            hub.unbind_retired(&old).unwrap_err(),
            HubError::StaleBinding
        );
        assert_eq!(
            hub.join().unwrap().binding,
            new,
            "the successor stays bound"
        );
    }

    #[test]
    fn cancel_requires_an_active_turn() {
        let hub = LiveViewHub::new();
        let (control, commands) = control();
        hub.bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        assert_eq!(hub.cancel().unwrap_err(), HubError::NoActiveTurn);

        hub.submit(UserInput {
            text: "hello".into(),
            images: Vec::new(),
        })
        .unwrap();
        hub.cancel().unwrap();
        assert!(matches!(
            commands.lock().unwrap().as_slice(),
            [DriverCommand::Submit(_), DriverCommand::Cancel]
        ));
    }

    #[test]
    fn missing_terminal_snapshot_fails_join_closed() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::TurnFinished(TurnCompletion::SnapshotUnavailable {
                    turn_id: 1,
                    reason: atomcode_kernel::event::StopReason::ProviderError,
                    error: atomcode_coding::RuntimeSnapshotError {
                        message: "snapshot failed".into(),
                    },
                    stats: Default::default(),
                }),
            },
        )
        .unwrap();

        let error = match hub.join() {
            Ok(_) => panic!("join must fail without an authoritative terminal snapshot"),
            Err(error) => error,
        };
        assert_eq!(
            error,
            HubError::SnapshotUnavailable("snapshot failed".into())
        );
    }

    #[test]
    fn active_binding_cannot_be_replaced() {
        let hub = LiveViewHub::new();
        let (first_control, _) = control();
        hub.bind(
            "session-1",
            PathBuf::from("/one"),
            snapshot("old"),
            first_control,
        )
        .unwrap();
        hub.submit(UserInput {
            text: "running".into(),
            images: Vec::new(),
        })
        .unwrap();
        let (second_control, _) = control();

        let error = hub
            .bind(
                "session-2",
                PathBuf::from("/two"),
                snapshot("new"),
                second_control,
            )
            .unwrap_err();
        assert_eq!(error, HubError::ActiveTurn);
    }

    #[test]
    fn runtime_already_in_turn_cannot_be_bound_without_replay_state() {
        let hub = LiveViewHub::new();
        let control = Arc::new(FakeControl {
            status: Arc::new(Mutex::new(RuntimeStatus {
                generation: 1,
                phase: RuntimePhase::InTurn,
            })),
            commands: Arc::new(Mutex::new(Vec::new())),
        });

        assert_eq!(
            hub.bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
                .unwrap_err(),
            HubError::ActiveTurn
        );
    }

    #[test]
    fn unbind_is_scoped_to_the_current_binding() {
        let hub = LiveViewHub::new();
        let (first_control, _) = control();
        let first = hub
            .bind(
                "session-1",
                PathBuf::from("/one"),
                snapshot("one"),
                first_control,
            )
            .unwrap();
        let (second_control, _) = control();
        let second = hub
            .bind(
                "session-2",
                PathBuf::from("/two"),
                snapshot("two"),
                second_control,
            )
            .unwrap();

        assert_eq!(hub.unbind(&first).unwrap_err(), HubError::StaleBinding);
        hub.unbind(&second).unwrap();
        assert_eq!(
            hub.submit(UserInput {
                text: "orphan".into(),
                images: Vec::new(),
            })
            .unwrap_err(),
            HubError::Unbound
        );
    }

    #[test]
    fn turn_in_progress_reflects_runtime_phase_and_gates_provider_reload() {
        let hub = LiveViewHub::new();
        // Unbound: nothing to interrupt.
        assert!(!hub.turn_in_progress());

        let (control, _) = control();
        hub.bind(
            "session-1",
            PathBuf::from("/one"),
            snapshot("old"),
            control.clone(),
        )
        .unwrap();
        // Ready phase, no active turn → a provider reload is safe.
        assert!(!hub.turn_in_progress());

        // A running turn (InTurn phase) must gate the reload.
        control.status.lock().unwrap().phase = RuntimePhase::InTurn;
        assert!(hub.turn_in_progress());

        // Parked awaiting approval also counts as in-flight.
        control.status.lock().unwrap().phase = RuntimePhase::WaitingApproval;
        assert!(hub.turn_in_progress());

        // Already reconfiguring (e.g. a prior reload in flight): a second reload
        // must also be refused — mirrors bind_with_provider's active set.
        control.status.lock().unwrap().phase = RuntimePhase::Reconfiguring;
        assert!(hub.turn_in_progress());
    }

    #[test]
    fn next_turn_model_metadata_survives_join_without_dropping_approval() {
        let hub = LiveViewHub::new();
        let (control, commands) = control();
        let status = control.status.clone();
        let binding = hub
            .bind(
                "session-1",
                PathBuf::from("/one"),
                snapshot("base"),
                control,
            )
            .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                    id: 71,
                    kind: "approval".into(),
                    payload: serde_json::json!({}),
                }),
            },
        )
        .unwrap();
        hub.state
            .lock()
            .unwrap()
            .pending_web_steers
            .push_back(PendingWebSteer {
                runtime_input: UserInput::from("keep this steer"),
                client_input_id: "web-steer".into(),
            });
        let current = atomcode_coding::runtime::RunningModelIdentity {
            provider: "old".into(),
            model: "old-model".into(),
        };
        status.lock().unwrap().generation = 2;
        status.lock().unwrap().phase = RuntimePhase::WaitingApproval;
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 2,
                sequence: 2,
                event: CodingRuntimeEvent::ProviderSelectionPending {
                    current: Some(current.clone()),
                },
            },
        )
        .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 2,
                sequence: 3,
                event: CodingRuntimeEvent::ProviderChanged {
                    provider: "next".into(),
                    model: "next-model".into(),
                },
            },
        )
        .unwrap();
        assert_eq!(hub.join().unwrap().pending_turn_model, Some(current));
        assert_eq!(hub.join().unwrap().model.as_deref(), Some("next-model"));
        assert_eq!(hub.state.lock().unwrap().pending_requests.len(), 1);
        status.lock().unwrap().generation = 3;
        let before = hub.binding().unwrap();
        hub.commit_reconfigure_generation(
            &before,
            atomcode_coding::RuntimeGeneration(3),
            Some(("third".into(), "third-fingerprint".into())),
        )
        .unwrap();
        assert_eq!(hub.state.lock().unwrap().pending_requests.len(), 1);
        assert!(hub.turn_in_progress());
        // A slower acknowledgement must not roll back a newer model selection.
        assert!(matches!(
            hub.commit_reconfigure_generation(
                &binding,
                atomcode_coding::RuntimeGeneration(2),
                Some(("next".into(), "old-fingerprint".into()))
            ),
            Err(HubError::RuntimeGenerationChanged { .. })
        ));
        assert_eq!(hub.binding().unwrap().provider, "third");
        assert_eq!(hub.state.lock().unwrap().pending_web_steers.len(), 1);
        hub.respond(71, serde_json::Value::Null).unwrap();
        assert!(commands
            .lock()
            .unwrap()
            .iter()
            .any(|command| matches!(command, DriverCommand::Respond { id: 71, .. })));
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 3,
                sequence: 4,
                event: CodingRuntimeEvent::ProviderSelectionPending { current: None },
            },
        )
        .unwrap();
        assert!(hub.join().unwrap().pending_turn_model.is_none());
    }

    #[test]
    fn busy_session_transition_maps_to_active_turn() {
        assert_eq!(
            map_session_transition_error(atomcode_coding::RuntimeError::Busy),
            HubError::ActiveTurn
        );
        assert_eq!(
            map_session_transition_error(atomcode_coding::RuntimeError::Unavailable),
            HubError::RuntimeRejected(atomcode_coding::RuntimeError::Unavailable.to_string())
        );
    }

    #[tokio::test]
    async fn fresh_session_rejects_a_stale_expected_binding() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let current = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        let mut stale = current.clone();
        stale.session_id = "session-2".into();

        assert_eq!(hub.fresh_session(&stale).await, Err(HubError::StaleBinding));
        assert_eq!(hub.binding().unwrap(), current);
    }

    #[test]
    fn driver_commands_and_local_inputs_share_the_bound_runtime() {
        let hub = LiveViewHub::new();
        let (control, commands) = control();
        hub.bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();

        hub.dispatch(DriverCommand::SetMode(atomcode_coding::RuntimeMode::Plan))
            .unwrap();
        hub.accept_local_input(UserInput::from("typed in tui"))
            .unwrap();

        let join = hub.join().unwrap();
        assert!(matches!(
            commands.lock().unwrap().as_slice(),
            [DriverCommand::SetMode(atomcode_coding::RuntimeMode::Plan)]
        ));
        assert!(matches!(
            join.replay.as_slice(),
            [observation]
                if matches!(&observation.event, LiveViewEvent::InputAccepted { input, .. }
                    if input.text == "typed in tui")
        ));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn idle_compaction_replays_until_finished_without_starting_a_turn() {
        use atomcode_coding::runtime::{CompactionCompletion, CompactionOutcome};
        let hub = LiveViewHub::new();
        let (control, commands) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        let trigger = atomcode_kernel::message::CompactTrigger::Manual { focus: None };
        hub.publish_unsequenced(
            &binding,
            CodingRuntimeEvent::CompactionStarted {
                trigger: trigger.clone(),
            },
        )
        .unwrap();
        tokio::time::advance(std::time::Duration::from_secs(98)).await;
        let join = hub.join().unwrap();
        assert_eq!(join.replay.len(), 1);
        assert!(matches!(
            join.replay[0].event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::CompactionStarted { .. })
        ));
        assert_eq!(join.replay[0].observed_at.elapsed().as_secs(), 98);
        assert!(!hub.turn_in_progress());
        hub.cancel()
            .expect("a compaction between turns can be stopped");
        assert!(matches!(
            commands.lock().unwrap().as_slice(),
            [DriverCommand::Cancel]
        ));
        hub.publish_unsequenced(
            &binding,
            CodingRuntimeEvent::CompactionFinished {
                completion: CompactionCompletion::Completed(CompactionOutcome::from_kernel(
                    trigger, 1, 0, 100, 100, false, None,
                )),
            },
        )
        .unwrap();
        assert!(hub.join().unwrap().replay.is_empty());
        assert_eq!(hub.cancel().unwrap_err(), HubError::NoActiveTurn);
    }

    /// The host says a mode change of its own when a terminal session is
    /// shared; it must not use up the number of the runtime's next event.
    #[test]
    fn an_unsequenced_event_does_not_swallow_the_runtimes_next_one() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        let sequenced = |sequence| SequencedRuntimeEvent {
            generation: binding.generation,
            sequence,
            event: CodingRuntimeEvent::CompactionStarted {
                trigger: atomcode_kernel::message::CompactTrigger::Manual { focus: None },
            },
        };
        hub.publish(&binding, sequenced(19)).unwrap();
        hub.publish_unsequenced(
            &binding,
            CodingRuntimeEvent::ModeChanged {
                mode: atomcode_coding::RuntimeMode::Plan,
            },
        )
        .unwrap();
        hub.publish(&binding, sequenced(20)).unwrap();
        assert_eq!(
            hub.publish(&binding, sequenced(20)).unwrap_err(),
            HubError::StaleEvent,
            "the runtime's own numbers still deduplicate"
        );
    }

    #[test]
    fn dispatch_routes_manual_compact_to_bound_runtime() {
        let hub = LiveViewHub::new();
        let (control, commands) = control();
        hub.bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();

        hub.dispatch(DriverCommand::Compact(None)).unwrap();

        assert!(matches!(
            commands.lock().unwrap().as_slice(),
            [DriverCommand::Compact(None)]
        ));
    }

    #[test]
    fn dispatch_compact_without_runtime_is_unbound() {
        let hub = LiveViewHub::new();
        let error = hub.dispatch(DriverCommand::Compact(None)).unwrap_err();
        assert_eq!(error, HubError::Unbound);
    }

    #[test]
    fn session_change_fails_join_closed_until_matching_snapshot_is_committed() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();

        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::SessionChanged(atomcode_coding::SessionChanged {
                    generation: atomcode_coding::RuntimeGeneration(1),
                    session_id: Some("session-2".into()),
                    working_dir: PathBuf::from("/two"),
                }),
            },
        )
        .unwrap();

        assert_eq!(
            match hub.join() {
                Ok(_) => panic!("join must not expose the previous session snapshot"),
                Err(error) => error,
            },
            HubError::SnapshotUnavailable("session snapshot pending".into())
        );
        hub.commit_runtime_snapshot(
            &binding,
            "session-2".into(),
            PathBuf::from("/two"),
            snapshot("new"),
        )
        .unwrap();
        let join = hub.join().unwrap();
        assert_eq!(join.binding.session_id, "session-2");
        assert_eq!(join.binding.working_dir, PathBuf::from("/two"));
        assert_eq!(join.binding.generation, 1);
        assert_eq!(join.snapshot.messages[0].text, "new");
    }

    #[test]
    fn provider_join_rejects_a_stale_session_atomically() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        hub.bind(
            "session-1",
            PathBuf::from("/one"),
            snapshot("committed"),
            control,
        )
        .unwrap();

        assert_eq!(
            match hub.join_for_provider(Some("session-2")) {
                Ok(_) => panic!("a provider request must not switch sessions"),
                Err(error) => error,
            },
            HubError::StaleBinding,
        );
        assert_eq!(hub.binding().unwrap().session_id, "session-1");
    }

    #[test]
    fn reconfigure_event_for_same_session_keeps_committed_snapshot_available() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind(
                "session-1",
                PathBuf::from("/one"),
                snapshot("committed"),
                control.clone(),
            )
            .unwrap();

        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 2,
                sequence: 1,
                event: CodingRuntimeEvent::SessionChanged(atomcode_coding::SessionChanged {
                    generation: atomcode_coding::RuntimeGeneration(2),
                    session_id: Some("session-1".into()),
                    working_dir: PathBuf::from("/one"),
                }),
            },
        )
        .unwrap();

        let join = hub
            .join()
            .expect("same-session reconfigure keeps snapshot valid");
        assert_eq!(join.binding.generation, 2);
        assert_eq!(join.snapshot.messages[0].text, "committed");
    }

    #[test]
    fn confirmed_reconfigure_commits_generation_before_followup_commands() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind(
                "session-1",
                PathBuf::from("/one"),
                snapshot("committed"),
                control.clone(),
            )
            .unwrap();
        *control.status.lock().unwrap() = RuntimeStatus {
            generation: 2,
            phase: RuntimePhase::Ready,
        };

        hub.commit_reconfigure_generation(&binding, atomcode_coding::RuntimeGeneration(2), None)
            .unwrap();

        assert_eq!(hub.join().unwrap().binding.generation, 2);
    }

    #[test]
    fn provider_commit_rejects_a_binding_whose_session_changed() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind(
                "session-1",
                PathBuf::from("/one"),
                snapshot("committed"),
                control.clone(),
            )
            .unwrap();
        *control.status.lock().unwrap() = RuntimeStatus {
            generation: 2,
            phase: RuntimePhase::Ready,
        };
        hub.replace_snapshot(
            &binding,
            "session-2".into(),
            PathBuf::from("/two"),
            snapshot("new"),
        )
        .unwrap();

        assert_eq!(
            hub.commit_reconfigure_generation(
                &binding,
                atomcode_coding::RuntimeGeneration(2),
                Some(("provider-b".into(), "fingerprint-b".into())),
            )
            .unwrap_err(),
            HubError::StaleBinding,
        );
        assert_ne!(hub.binding().unwrap().provider, "provider-b");
    }

    #[test]
    fn confirmed_reconfigure_preserves_sequence_when_event_arrived_first() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind(
                "session-1",
                PathBuf::from("/one"),
                snapshot("committed"),
                control.clone(),
            )
            .unwrap();
        *control.status.lock().unwrap() = RuntimeStatus {
            generation: 2,
            phase: RuntimePhase::Ready,
        };
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 2,
                sequence: 2,
                event: CodingRuntimeEvent::ProviderChanged {
                    provider: "provider".into(),
                    model: "model".into(),
                },
            },
        )
        .unwrap();

        hub.commit_reconfigure_generation(&binding, atomcode_coding::RuntimeGeneration(2), None)
            .unwrap();

        let error = hub
            .publish(
                &binding,
                SequencedRuntimeEvent {
                    generation: 2,
                    sequence: 1,
                    event: CodingRuntimeEvent::ProviderChanged {
                        provider: "stale".into(),
                        model: "stale".into(),
                    },
                },
            )
            .unwrap_err();
        assert_eq!(error, HubError::StaleEvent);
    }

    #[test]
    fn same_provider_model_changes_are_delivered_and_late_joins_keep_the_live_name() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let mut view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
            1,
            "session-1".into(),
            PathBuf::from("/one"),
            snapshot("done"),
        );
        view.model = Some("lumen-alpha".into());
        let binding = hub
            .bind_live_view(view, "provider-a".into(), "fingerprint".into(), control)
            .unwrap();
        let mut receiver = hub.join().unwrap().receiver;
        assert_eq!(hub.join().unwrap().model.as_deref(), Some("lumen-alpha"));
        let changed = CodingRuntimeEvent::ProviderChanged {
            provider: "provider-a".into(),
            model: "second-model".into(),
        };
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: changed.clone(),
            },
        )
        .unwrap();
        assert!(
            matches!(receiver.try_recv().unwrap().event, LiveViewEvent::Runtime(CodingRuntimeEvent::ProviderChanged { model, .. }) if model == "second-model")
        );
        assert_eq!(hub.join().unwrap().model.as_deref(), Some("second-model"));
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 2,
                event: changed,
            },
        )
        .unwrap();
        assert!(
            receiver.try_recv().is_err(),
            "identical acknowledgement is still deduplicated"
        );
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 3,
                event: CodingRuntimeEvent::Agent(AgentEvent::Described {
                    description: atomcode_kernel::agent::AgentDescription {
                        session: "member".into(),
                        model: Some("member-model".into()),
                        ..Default::default()
                    }
                    .into(),
                }),
            },
        )
        .unwrap();
        assert_eq!(hub.join().unwrap().model.as_deref(), Some("second-model"));
        hub.replace_snapshot(
            &binding,
            "session-1".into(),
            PathBuf::from("/one"),
            snapshot("new base"),
        )
        .unwrap();
        assert_eq!(hub.join().unwrap().model.as_deref(), Some("second-model"));
        hub.detach(&hub.binding().unwrap()).unwrap();
        let (control, _) = self::control();
        hub.bind(
            "different",
            PathBuf::from("/two"),
            snapshot("empty"),
            control,
        )
        .unwrap();
        assert!(hub.join().unwrap().model.is_none());
    }

    #[test]
    fn late_join_uses_runtime_mode_after_idle_mode_change() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let mut view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
            1,
            "session-1".into(),
            PathBuf::from("/one"),
            snapshot("done"),
        );
        view.mode = atomcode_coding::RuntimeMode::Auto;
        let binding = hub
            .bind_live_view(view, "provider-a".into(), "fingerprint".into(), control)
            .unwrap();

        assert_eq!(hub.join().unwrap().mode, atomcode_coding::RuntimeMode::Auto);
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::ModeChanged {
                    mode: atomcode_coding::RuntimeMode::Plan,
                },
            },
        )
        .unwrap();

        let reconnected = hub.join().unwrap();
        assert_eq!(reconnected.mode, atomcode_coding::RuntimeMode::Plan);
        assert!(reconnected.replay.is_empty(), "idle mode is snapshot state");
    }

    #[test]
    fn provider_event_updates_the_bound_runtime_projection() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind_with_provider(
                "session-1",
                PathBuf::from("/one"),
                "provider-a",
                "fingerprint-a",
                snapshot("committed"),
                control,
            )
            .unwrap();

        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::ProviderChanged {
                    provider: "provider-b".into(),
                    model: "model-b".into(),
                },
            },
        )
        .unwrap();

        let projected = hub.binding().unwrap();
        assert_eq!(projected.provider, "provider-b");
        assert!(projected.provider_fingerprint.is_empty());
    }

    #[test]
    fn reasoning_effort_event_is_not_dropped_for_the_same_provider() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind_with_provider(
                "session-1",
                PathBuf::from("/one"),
                "provider-a",
                "fingerprint-a",
                snapshot("committed"),
                control,
            )
            .unwrap();
        let mut receiver = hub.join().unwrap().receiver;

        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::ReasoningEffortChanged {
                    provider: "provider-a".into(),
                    effort: Some(atomcode_kernel::provider::ReasoningEffort::High),
                    applicable: true,
                    transition: None,
                },
            },
        )
        .unwrap();

        let observation = receiver
            .try_recv()
            .expect("effort change must be broadcast");
        assert!(matches!(
            observation.event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::ReasoningEffortChanged {
                ref provider,
                effort: Some(atomcode_kernel::provider::ReasoningEffort::High),
                applicable: true,
                transition: None,
            }) if provider == "provider-a"
        ));
    }

    #[test]
    fn authoritative_rebind_replaces_snapshot_and_invalidates_old_requests() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("old"), control)
            .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::Request(atomcode_coding::RuntimeRequest {
                    id: 42,
                    kind: "approval".into(),
                    payload: serde_json::json!({}),
                }),
            },
        )
        .unwrap();

        hub.replace_snapshot(
            &binding,
            "session-2".into(),
            PathBuf::from("/two"),
            snapshot("new"),
        )
        .unwrap();

        let join = hub.join().unwrap();
        assert_eq!(join.binding.session_id, "session-2");
        assert_eq!(join.snapshot.messages[0].text, "new");
        assert!(join.replay.is_empty());
        assert_eq!(
            hub.respond(42, serde_json::Value::Null).unwrap_err(),
            HubError::UnknownRequest(42)
        );
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn late_join_ages_the_quota_countdown_without_replaying_old_goal_samples() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("session-1", PathBuf::from("/one"), snapshot("one"), control)
            .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { turn: None }),
            },
        )
        .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 2,
                event: CodingRuntimeEvent::GoalChanged(GoalProgress {
                    control_id: uuid::Uuid::nil(),
                    active: true,
                    terminal: None,
                    phase: GoalPhase::Pursuing,
                    round: 1,
                    max_rounds: None,
                    elapsed_secs: 1,
                    condition: "finish".into(),
                    last_reason: None,
                    recovery: Some(atomcode_coding::GoalRecoveryProgress {
                        kind: atomcode_coding::GoalRecoveryKind::Provider,
                        waiting_for_quota: true,
                        attempt: 1,
                        max_attempts: 12,
                        retry_in_secs: 30,
                    }),
                    report: Default::default(),
                    evaluation_ready: false,
                }),
            },
        )
        .unwrap();
        tokio::time::advance(std::time::Duration::from_millis(10800)).await;
        let join = hub.join().unwrap();
        let recovery = join.goal_progress.unwrap().recovery.unwrap();
        assert_eq!(recovery.retry_in_secs, 20);
        assert!(recovery.waiting_for_quota);
        assert!(!join.replay.iter().any(|observation| matches!(
            &observation.event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::GoalChanged(_))
        )));
        tokio::time::advance(std::time::Duration::from_secs(30)).await;
        assert_eq!(
            hub.join()
                .unwrap()
                .goal_progress
                .unwrap()
                .recovery
                .unwrap()
                .retry_in_secs,
            0
        );
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_loop_quota_wait_is_aged_and_retained_for_a_late_viewer() {
        let hub = LiveViewHub::new();
        let (control, _) = control();
        let binding = hub
            .bind("loop", PathBuf::from("/one"), snapshot("one"), control)
            .unwrap();
        hub.publish(
            &binding,
            SequencedRuntimeEvent {
                generation: 1,
                sequence: 1,
                event: CodingRuntimeEvent::LoopChanged(atomcode_coding::LoopProgress {
                    active: true,
                    round: 1,
                    elapsed_secs: 0,
                    label: "check".into(),
                    last_reason: None,
                    recovery: Some(atomcode_coding::GoalRecoveryProgress {
                        kind: atomcode_coding::GoalRecoveryKind::Provider,
                        waiting_for_quota: true,
                        attempt: 1,
                        max_attempts: 12,
                        retry_in_secs: 30,
                    }),
                }),
            },
        )
        .unwrap();
        tokio::time::advance(std::time::Duration::from_secs(10)).await;
        let join = hub.join().unwrap();
        assert_eq!(
            join.loop_progress.unwrap().recovery.unwrap().retry_in_secs,
            20
        );
        assert!(!join.replay.iter().any(|event| matches!(
            &event.event,
            LiveViewEvent::Runtime(CodingRuntimeEvent::LoopChanged(_))
        )));
    }

    /// A person opens WebUI while a turn is already running. The committed
    /// snapshot ends at the previous turn, so the prompt that started this one
    /// only lives in the live view — and it must replay *before* the work it
    /// caused. Without it the browser shows no prompt and files every later
    /// event under the previous assistant message.
    #[test]
    fn attaching_mid_turn_replays_the_input_that_opened_it() {
        let hub = LiveViewHub::new();
        let (control, _commands) = control();
        *control.status.lock().unwrap() = RuntimeStatus {
            generation: 1,
            phase: RuntimePhase::InTurn,
        };
        let mut view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
            1,
            "session-1".into(),
            PathBuf::from("/one"),
            snapshot("previous turn"),
        );
        view.pending_input = Some(UserInput::from("/skills atomcode-smoke-test"));

        let binding = hub
            .bind_live_view(view, "provider-a".into(), "fingerprint".into(), control)
            .unwrap();

        let join = hub.join().unwrap();
        assert_eq!(
            join.replay.len(),
            1,
            "only the running turn's input is seeded into replay"
        );
        match &join.replay[0].event {
            LiveViewEvent::InputAccepted { input, .. } => {
                assert_eq!(input.text, "/skills atomcode-smoke-test");
            }
            other => panic!("replay starts with the input that opened the turn, got {other:?}"),
        }
        hub.detach(&binding).unwrap();
    }

    /// Even if a stale input survives in a sampled view, an idle runtime
    /// must never replay it as a new prompt.
    #[test]
    fn an_idle_attach_does_not_replay_a_finished_prompt() {
        let hub = LiveViewHub::new();
        let (control, _commands) = control();
        let mut view = atomcode_coding::runtime::RuntimeLiveView::from_snapshot(
            1,
            "session-1".into(),
            PathBuf::from("/one"),
            snapshot("done"),
        );
        view.pending_input = Some(UserInput::from("an older prompt"));

        let binding = hub
            .bind_live_view(view, "provider-a".into(), "fingerprint".into(), control)
            .unwrap();

        assert!(
            hub.join().unwrap().replay.is_empty(),
            "an idle turn has nothing to replay"
        );
        hub.detach(&binding).unwrap();
    }
}
