//! ACP session event delivery and prompt completion shared by v1 and v2.

use atomcode_config::i18n::{t, Msg};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use agent_client_protocol::{Client, ConnectionTo, RequestCancellation};
use atomcode_capabilities::tools::request_user_input::REQUEST_USER_INPUT_KIND;
use atomcode_capabilities::tools::todo::{apply_todo_action, parse_todos, TodoItem};
use atomcode_coding::{CodingRuntimeHandle, RuntimeError, SubmitReceipt, UserInput};
use atomcode_host_api::HostEvent;
use atomcode_kernel::event::{AgentCommand, AgentEvent, CommandError, StopReason};
use atomcode_kernel::message::ImageContent;
use atomcode_kernel::tool::ToolCall;
use tokio::sync::{mpsc, oneshot, watch, Mutex};

use crate::acp::sessions::{derive_title, next_message_id, Sessions};

/// The per-protocol surface a prompt turn needs from its chain.
///
/// Implementations are cheap per-turn value structs: v1 holds its
/// `ConnectionTo<Client>` + v1 `SessionId` + the deferred `Responder`; v2 holds
/// the same trio in v2 types. The driver calls these methods in the shared
/// event loop; everything chain-specific lives here.
#[async_trait::async_trait]
pub(crate) trait TurnWire: Send {
    fn set_working_dir(&mut self, cwd: std::path::PathBuf);

    fn request_wire(&self) -> Self;
    fn clear_requests(&mut self) {}
    /// Publish the protocol's session-level end update, if it uses one.
    fn session_finished(
        &self,
        outcome: &Outcome,
        msg_id: &str,
        autonomous: bool,
    ) -> Result<(), agent_client_protocol::Error>;

    fn mode_changed(
        &self,
        mode: atomcode_coding::RuntimeMode,
        catalog: &[agent_client_protocol::schema::v1::SessionConfigOption],
    ) -> Result<(), agent_client_protocol::Error>;

    /// Announce pending before starting the asynchronous permission request.
    fn announce_approval(
        &mut self,
        payload: &serde_json::Value,
    ) -> Result<(), agent_client_protocol::Error>;

    /// The chain's own `session/update` value type (v1 vs v2 schema).
    type Update: Send;

    /// Send one update to the client, wrapped in the chain's session
    /// notification type. Failures propagate (a dead transport tears the
    /// connection — reserved for genuine transport death, per the loops' rule).
    fn notify(&self, update: Self::Update) -> Result<(), agent_client_protocol::Error>;

    /// The optional `running` state update the chain emits when the turn
    /// starts (v2: `state_update(running)`; v1: none — its response is the
    /// ack).
    fn running_update(&self) -> Option<Self::Update>;

    /// Intercept a local slash command before the kernel submission. Returns
    /// `true` when the command was handled: the chain replied via its own
    /// notification/response (using `msg_id` for any chunk) and the turn ends
    /// without a kernel round-trip. Returns `false` when the prompt must reach
    /// the kernel whole (not a slash command, an unknown `/…`, or attachment
    /// prompts — a local handler would silently drop attachments).
    /// Both chains execute the command table they advertise; each renders the
    /// reply in its own wire shape (v1 answers the responder, v2 emits a chunk
    /// plus the `idle` transition).
    async fn try_slash(
        &mut self,
        text: &str,
        has_attachments: bool,
        msg_id: &str,
    ) -> Result<bool, agent_client_protocol::Error>;

    /// Map one neutral kernel `AgentEvent` to a wire update (or skip it).
    /// `msg_id` is the current LLM round's message id (a plain string; the
    /// chain wraps it as its own `MessageId` / optional id).
    fn translate(&self, ev: &AgentEvent, msg_id: &str) -> Option<Self::Update>;

    /// Handle a kernel approval request end to end: announce the tool call as
    /// `pending` (chain-specific shape), then auto-allow or round-trip
    /// `session/request_permission`, fail-closed to deny on any error. Never
    /// propagates a permission-round-trip failure (the turn keeps going);
    /// only genuine transport failures during the announcement propagate.
    async fn handle_approval_request(
        &mut self,
        commands: &mpsc::UnboundedSender<AgentCommand>,
        req_id: u64,
        payload: serde_json::Value,
        auto_approve: bool,
    ) -> Result<(), agent_client_protocol::Error>;

    /// Handle a kernel `request_user_input` request: map to the chain's
    /// `elicitation/create` round-trip (form), answered fail-closed. Never
    /// propagates an error (same rule as approval).
    async fn handle_user_input_request(
        &mut self,
        commands: &mpsc::UnboundedSender<AgentCommand>,
        req_id: u64,
        payload: serde_json::Value,
        form_supported: bool,
    );

    /// Transition a tool call that the approval round-trip already announced
    /// as `pending` to `in_progress`, returning the update to emit. Chains
    /// whose tool updates are upserts (v2) return `None` and let the generic
    /// `translate` create the record; v1's pending announcement needs an
    /// explicit `tool_call_update(in_progress)` instead of a duplicate
    /// `tool_call` record.
    fn on_tool_started(&mut self, call: &ToolCall) -> Option<Self::Update>;

    fn notify_tool_progress(
        &self,
        call_id: String,
        message: &str,
        _shell: bool,
        _first: bool,
        _display_delta: (&str, bool),
        msg_id: &str,
    ) -> Result<(), agent_client_protocol::Error> {
        let event = AgentEvent::ToolProgress {
            call_id,
            message: message.to_owned(),
        };
        if let Some(update) = self.translate(&event, msg_id) {
            self.notify(update)?;
        }
        Ok(())
    }

    fn tool_result(
        &mut self,
        result: &atomcode_kernel::tool::ToolResult,
        edits: Vec<atomcode_kernel::tool::ToolFileEdit>,
        shell_output: bool,
    ) -> Self::Update;

    /// Build the plan / plan_update from the session's derived todos.
    fn plan_update(&self, todos: &[TodoItem], native_id: &str) -> Self::Update;

    /// Build the `session_info_update` carrying the auto-derived session title.
    fn session_info_update(&self, title: &str) -> Self::Update;

    /// Terminal response for a prompt on an unknown session:
    /// v1 answers the deferred responder with an internal error; v2 emits
    /// idle(`other`). No message id exists yet — the session lookup precedes
    /// id allocation.
    fn unknown_session(&mut self) -> Result<(), agent_client_protocol::Error>;

    /// Terminal response when the kernel agent died before/during submit:
    /// v1 answers the responder with an internal error; v2 emits a message
    /// chunk `msg_id` + idle(`other`).
    fn kernel_dead(&mut self, msg_id: &str) -> Result<(), agent_client_protocol::Error>;

    /// v1 finishes the prompt through its deferred JSON-RPC response. v2
    /// already acknowledged the request and finishes via session updates.
    fn respond_prompt(&mut self, _outcome: Outcome) -> Result<(), agent_client_protocol::Error> {
        Ok(())
    }
}

/// ACP owns prompt admission and presentation. The runtime owns execution,
/// approvals, cancellation, and the numbered terminal for each accepted turn.
pub(crate) struct SessionTurns {
    runtime: CodingRuntimeHandle,
    prompts: mpsc::UnboundedSender<Prompt>,
    start: Mutex<Option<EventStreams>>,
    serial: Mutex<()>,
    closed: watch::Sender<PumpState>,
    /// The session's last published state, for an answer given beside the pump.
    running: AtomicBool,
}

struct EventStreams {
    prompts: mpsc::UnboundedReceiver<Prompt>,
    host: mpsc::UnboundedReceiver<HostEvent>,
    initial: VecDeque<AgentEvent>,
    restored: bool,
}

impl SessionTurns {
    pub(crate) fn new(
        runtime: CodingRuntimeHandle,
        host: mpsc::UnboundedReceiver<HostEvent>,
        initial: VecDeque<AgentEvent>,
        restored: bool,
    ) -> Self {
        let (prompts, receiver) = mpsc::unbounded_channel();
        Self {
            runtime,
            prompts,
            start: Mutex::new(Some(EventStreams {
                prompts: receiver,
                host,
                initial,
                restored,
            })),
            serial: Mutex::new(()),
            closed: watch::channel(PumpState::Open).0,
            running: AtomicBool::new(false),
        }
    }

    pub(super) async fn runtime_mode(
        &self,
    ) -> Result<atomcode_coding::RuntimeMode, agent_client_protocol::Error> {
        self.runtime.mode().await.map_err(|error| {
            agent_client_protocol::util::internal_error(format!(
                "cannot read runtime mode: {error}"
            ))
        })
    }

    pub(super) async fn snapshot(
        &self,
    ) -> Result<Arc<atomcode_kernel::message::SessionSnapshot>, atomcode_coding::RuntimeError> {
        self.runtime.snapshot().await
    }

    pub(crate) async fn shutdown(&self) {
        let _ = self.runtime.shutdown().await;
        self.closed.send_replace(PumpState::Shutdown);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PumpState {
    Open,
    Disconnected,
    Shutdown,
}

struct PumpClosed(watch::Sender<PumpState>);

impl Drop for PumpClosed {
    fn drop(&mut self) {
        self.0.send_if_modified(|state| {
            if *state != PumpState::Open {
                return false;
            }
            *state = PumpState::Disconnected;
            true
        });
    }
}

enum PromptInput {
    Message(UserInput),
    Invoke(AgentCommand),
}

struct Prompt {
    id: String,
    input: PromptInput,
    cancellation: RequestCancellation,
    title: Option<String>,
    done: oneshot::Sender<Outcome>,
}

pub(crate) struct Outcome {
    pub reason: StopReason,
    pub error: Option<String>,
}

impl Outcome {
    fn stopped(reason: StopReason) -> Self {
        Self {
            reason,
            error: None,
        }
    }

    fn failed(error: impl ToString) -> Self {
        Self {
            reason: StopReason::ProviderError,
            error: Some(error.to_string()),
        }
    }
}

struct WaitingPrompt {
    id: String,
    title: Option<String>,
    cancellation: Option<RequestCancellation>,
    done: oneshot::Sender<Outcome>,
    /// The runtime's receipt may arrive after events for the turn.
    turn: Option<u64>,
    early_terminals: HashMap<u64, Outcome>,
    /// Catalog commands that queue model work have no submit receipt.
    /// Track an opening after this invocation, independently of the terminal.
    invoked_turn: Option<u64>,
    invoking: bool,
    /// What the command changes in the plan, once it has succeeded.
    todo_edit: Option<String>,
    queued: bool,
}

/// `args` of a `todowrite` call that succeeded, laid over the plan.
fn follow_todo(todos: &mut Vec<TodoItem>, args: &str) {
    match parse_todos(args) {
        Ok(replacement) => *todos = replacement,
        Err(_) => apply_todo_action(todos, args),
    }
}

impl WaitingPrompt {
    fn terminal(&mut self, turn: u64, outcome: Outcome) -> Option<Outcome> {
        if self.turn == Some(turn) {
            return Some(outcome);
        }
        if self.turn.is_none() && (!self.invoking || self.invoked_turn == Some(turn)) {
            self.early_terminals.insert(turn, outcome);
        }
        None
    }

    fn claim(&mut self, turn: u64) -> Option<Outcome> {
        self.turn = Some(turn);
        self.early_terminals.remove(&turn)
    }
}

/// Start the sole event reader after the session is announced (including
/// replay, on load). Both ACP generations use the same reader and receipts.
pub(crate) async fn start_session_events<W: TurnWire + Send + 'static>(
    cx: &ConnectionTo<Client>,
    sessions: &Sessions,
    sid: &str,
    mut wire: W,
    auto_approve: bool,
    msg_ids: Arc<AtomicU64>,
    elicitation_form: Arc<AtomicBool>,
) -> Result<(), agent_client_protocol::Error> {
    let (turns, commands, events, catalog) = {
        let map = sessions.lock().await;
        // The client may close the session as soon as its setup RPC resolves.
        let Some(state) = map.get(sid) else {
            return Ok(());
        };
        wire.set_working_dir(state.cwd.clone());
        let turns = state
            .turns
            .as_ref()
            .expect("registered ACP session")
            .clone();
        (
            turns,
            state.commands.clone(),
            state.events.clone(),
            state.catalog.clone(),
        )
    };
    let Some(streams) = turns.start.lock().await.take() else {
        return Ok(());
    };
    let sid = sid.to_owned();
    let sessions = Arc::downgrade(sessions);
    // Dropping the task on EOF also wakes any prompt still awaiting a terminal.
    let closed = PumpClosed(turns.closed.clone());
    cx.spawn(async move {
        let _closed = closed;
        let mut events = events.lock().await;
        pump_events(
            wire,
            &mut events,
            streams,
            turns,
            commands,
            catalog,
            sessions,
            &sid,
            auto_approve,
            &msg_ids,
            &elicitation_form,
        )
        .await
    })
}

#[allow(clippy::too_many_arguments)]
async fn pump_events<W: TurnWire + Send + 'static>(
    mut wire: W,
    events: &mut mpsc::UnboundedReceiver<AgentEvent>,
    streams: EventStreams,
    turns: Arc<SessionTurns>,
    commands: mpsc::UnboundedSender<AgentCommand>,
    catalog: Arc<Mutex<Vec<atomcode_kernel::agent::CommandDescription>>>,
    sessions: std::sync::Weak<Mutex<HashMap<String, super::sessions::SessionState>>>,
    sid: &str,
    auto_approve: bool,
    msg_ids: &AtomicU64,
    elicitation_form: &AtomicBool,
) -> Result<(), agent_client_protocol::Error> {
    let EventStreams {
        mut prompts,
        mut host,
        mut initial,
        restored,
    } = streams;
    let mut closed = turns.closed.subscribe();
    let mut waiting: Option<WaitingPrompt> = None;
    let mut submission = None;
    let mut requests = tokio::task::JoinSet::new();
    // Those the end of the turn withdraws; a plugin's session-wide approval stays open.
    let mut turn_requests: Vec<tokio::task::AbortHandle> = Vec::new();
    let mut last_error = None;
    let mut persistence_failure = None;
    let mut goal_ended = None;
    let mut host_open = true;
    let mut active_turn = None;
    let mut running = false;
    let mut msg_id = next_message_id(msg_ids);
    let mut todo_started: HashMap<String, String> = HashMap::new();
    let mut tool_progress: HashMap<String, String> = HashMap::new();
    let mut shell_calls = std::collections::HashSet::new();
    let mut file_edits: HashMap<String, Vec<atomcode_kernel::tool::ToolFileEdit>> = HashMap::new();

    if restored {
        if let Some(sessions) = sessions.upgrade() {
            if let Some(state) = sessions.lock().await.get(sid) {
                if let Some(title) = &state.title {
                    wire.notify(wire.session_info_update(title))?;
                }
                if !state.todos.is_empty() {
                    wire.notify(wire.plan_update(&state.todos, &state.native_id))?;
                }
            }
        }
    }

    loop {
        turns.running.store(running, Ordering::Release);
        let outcome = tokio::select! {
            biased;
            _ = async { let _ = closed.wait_for(|state| *state != PumpState::Open).await; } => break,
            event = host.recv(), if host_open => {
                match event {
                    Some(HostEvent::PersistenceFailed { message, .. }) => {
                        persistence_failure = Some(message);
                    }
                    Some(HostEvent::GoalEnded { condition, met, .. }) => {
                        goal_ended = Some(super::sessions::goal_ended_words(&condition, met));
                    }
                    Some(HostEvent::ModeChanged { session, mode }) => {
                        if let Some(sessions) = sessions.upgrade() {
                            if let Some(state) = sessions.lock().await.get_mut(sid) {
                                let mode = super::options::mode_from_host(mode);
                                if state.native_id == session && super::options::record_mode(state, mode) {
                                    wire.mode_changed(mode, &state.config_options)?;
                                }
                            }
                        }
                    }
                    Some(_) => {}
                    None => host_open = false,
                }
                None
            }
            result = requests.join_next(), if !requests.is_empty() => {
                if let Some(Ok(result)) = result {
                    result?;
                }
                None
            }
            result = async { submission.as_mut().expect("pending submission").await }, if submission.is_some() => {
                submission = None;
                let prompt = waiting.as_mut().expect("submission has a prompt");
                match result {
                    Ok(SubmitReceipt::Started { turn_id, .. } | SubmitReceipt::Steered { turn_id, .. }) => {
                        prompt.claim(turn_id)
                    }
                    Ok(SubmitReceipt::NotSent { .. }) | Err(RuntimeError::Cancelled) => {
                        Some(Outcome::stopped(StopReason::Cancelled))
                    }
                    // ACP only submits; it never asks the runtime to queue
                    // (issue #1909), so a prompt that did not start or steer a
                    // turn has nothing to claim.
                    Ok(SubmitReceipt::Queued { .. }) => {
                        Some(Outcome::failed("the runtime queued a prompt that was submitted"))
                    }
                    Err(error) => Some(Outcome::failed(error)),
                }
            }
            _ = async {
                if let Some(cancellation) = waiting.as_ref().and_then(|prompt| prompt.cancellation.as_ref()) {
                    cancellation.cancelled().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                waiting.as_mut().expect("only active prompts can cancel").cancellation = None;
                let _ = commands.send(AgentCommand::Cancel);
                None
            }
            event = async {
                match initial.pop_front() {
                    Some(event) => Some(event),
                    None => events.recv().await,
                }
            } => match event {
                None => break,
                Some(AgentEvent::TurnStarted { turn }) => {
                    let new_turn = turn != active_turn;
                    msg_id = next_message_id(msg_ids);
                    last_error = None;
                    if new_turn {
                        active_turn = turn;
                    }
                    if !running {
                        if let Some(update) = wire.running_update() {
                            wire.notify(update)?;
                        }
                        running = true;
                    }
                    if let (Some(prompt), Some(turn), true) = (&mut waiting, turn, new_turn) {
                        if prompt.invoking && prompt.invoked_turn.is_none() {
                            prompt.invoked_turn = Some(turn);
                            if prompt.queued {
                                prompt.claim(turn)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                Some(AgentEvent::TurnComplete { turn, reason, .. }) => {
                    // The runtime withdraws its old requests on the terminal.
                    if active_turn == turn {
                        for request in turn_requests.drain(..) {
                            request.abort();
                        }
                        wire.clear_requests();
                        todo_started.clear();
                        tool_progress.clear();
                        shell_calls.clear();
                        file_edits.clear();
                        active_turn = None;
                    }
                    if let Some(words) = goal_ended.take() {
                        let said = AgentEvent::TextDelta(format!("\n\n{words}\n"));
                        if let Some(update) = wire.translate(&said, &msg_id) {
                            wire.notify(update)?;
                        }
                    }
                    let error = fold_persistence_failure(last_error.take(), persistence_failure.take());
                    let outcome = Outcome { reason, error };
                    match (&mut waiting, turn) {
                        (Some(prompt), Some(turn)) => prompt.terminal(turn, outcome),
                        (None, _) if running && active_turn.is_none() => {
                            wire.session_finished(&outcome, &msg_id, true)?;
                            running = false;
                            None
                        }
                        _ => None,
                    }
                }
                Some(AgentEvent::Error { message, retryable, .. }) => {
                    // Only a model request says whether trying again can help.
                    last_error = Some(if retryable.is_some() {
                        atomcode_i18n::provider_error::advice_with_original(&message)
                    } else {
                        message
                    });
                    None
                }
                Some(AgentEvent::Rejected { command, error }) if waiting.as_ref().is_some_and(|prompt| prompt.id == command) => {
                    Some(match error {
                        CommandError::NotRunning => Outcome::stopped(StopReason::Cancelled),
                        error => Outcome::failed(atomcode_tui::commands::refusal_words(&error)),
                    })
                }
                Some(event @ AgentEvent::Invoked { .. }) => {
                    let AgentEvent::Invoked { id, queued, failed, .. } = &event else { unreachable!() };
                    if let Some(update) = wire.translate(&event, &msg_id) {
                        wire.notify(update)?;
                    }
                    if let Some(prompt) = waiting.as_mut().filter(|prompt| prompt.invoking && prompt.id == *id) {
                        // The person's own edit of the plan is no tool call to follow.
                        if let Some(args) = prompt.todo_edit.take().filter(|_| *failed == Some(false)) {
                            if let Some(sessions) = sessions.upgrade() {
                                if let Some(state) = sessions.lock().await.get_mut(sid) {
                                    follow_todo(&mut state.todos, &args);
                                    wire.notify(wire.plan_update(&state.todos, &state.native_id))?;
                                }
                            }
                        }
                        if *queued {
                            prompt.queued = true;
                            prompt.invoked_turn.and_then(|turn| prompt.claim(turn))
                        } else {
                            Some(Outcome::stopped(StopReason::Stopped))
                        }
                    } else {
                        None
                    }
                }
                Some(AgentEvent::Described { description }) => {
                    *catalog.lock().await = description.commands;
                    None
                }
                Some(AgentEvent::Request { id, kind, payload }) => {
                    if kind == "approval" || kind == REQUEST_USER_INPUT_KIND {
                        if kind == "approval" {
                            if let Err(error) = wire.announce_approval(&payload) {
                                let _ = commands.send(AgentCommand::Respond {
                                    id,
                                    value: serde_json::json!({"decision": "deny"}),
                                });
                                return Err(error);
                            }
                        }
                        let mut request_wire = wire.request_wire();
                        let commands = commands.clone();
                        let form_supported = elicitation_form.load(Ordering::Relaxed);
                        let outlives = atomcode_coding::runtime::request_outlives_turn(&kind, &payload);
                        let request = requests.spawn(async move {
                            if kind == "approval" {
                                let auto_approve = auto_approve && payload["requires_explicit_approval"] != true;
                                request_wire.handle_approval_request(&commands, id, payload, auto_approve).await
                            } else {
                                request_wire.handle_user_input_request(&commands, id, payload, form_supported).await;
                                Ok(())
                            }
                        });
                        if !outlives {
                            turn_requests.push(request);
                        }
                    } else {
                        let _ = commands.send(AgentCommand::Respond {
                            id,
                            value: serde_json::Value::Null,
                        });
                    }
                    None
                }
                Some(AgentEvent::ToolFileEdited { call_id, edit }) => {
                    let edits = file_edits.entry(call_id).or_default();
                    if edits.len() < 8 {
                        edits.push(edit);
                    }
                    None
                }
                Some(AgentEvent::ToolProgress { call_id, message }) => {
                    let progress = tool_progress.entry(call_id.clone()).or_default();
                    let existing_len = progress.len();
                    let first = existing_len == 0;
                    let shell = shell_calls.contains(&call_id);
                    let line_start = first || progress.ends_with('\n');
                    let visible_bytes = MAX_TOOL_PROGRESS_BYTES.saturating_sub(existing_len);
                    let visible_delta = &message[..message.floor_char_boundary(message.len().min(visible_bytes))];
                    append_progress(progress, &message, !shell);
                    wire.notify_tool_progress(call_id, progress, shell, first, (visible_delta, line_start), &msg_id)?;
                    None
                }
                Some(event @ (AgentEvent::CompactionStarted { .. }
                    | AgentEvent::Compacted { .. }
                    | AgentEvent::CompactionFailed { .. })) => {
                    // A compaction notice owns its own chunk id. The active
                    // model round keeps its id across this status update.
                    if let Some(update) = wire.translate(&event, &next_message_id(msg_ids)) {
                        wire.notify(update)?;
                    }
                    None
                }
                Some(event) => {
                    if let Some(notice) = runtime_notice(&event) {
                        let status_id = next_message_id(msg_ids);
                        if let Some(update) = wire.translate(&AgentEvent::Reasoning(notice), &status_id) {
                            wire.notify(update)?;
                        }
                    }
                    let mut shell_output = false;
                    match &event {
                        AgentEvent::ToolStarted { call } if matches!(call.name.as_str(), "todowrite" | "todo") => {
                            todo_started.insert(call.id.clone(), call.arguments.clone());
                        }
                        AgentEvent::ToolStarted { call } if matches!(call.name.as_str(), "bash" | "pwsh" | "powershell") => {
                            shell_calls.insert(call.id.clone());
                        }
                        AgentEvent::ToolResult { result } => {
                            let progress = tool_progress.remove(&result.call_id);
                            shell_output = shell_calls.remove(&result.call_id) && progress.is_some();
                            if let Some(args) = todo_started.remove(&result.call_id) {
                                if !result.is_error {
                                    if let Some(sessions) = sessions.upgrade() {
                                        if let Some(state) = sessions.lock().await.get_mut(sid) {
                                            follow_todo(&mut state.todos, &args);
                                            wire.notify(wire.plan_update(&state.todos, &state.native_id))?;
                                        }
                                    }
                                }
                            }
                        }
                        AgentEvent::Usage(meta) => {
                            msg_id = next_message_id(msg_ids);
                            if let Some(sessions) = sessions.upgrade() {
                                if let Some(state) = sessions.lock().await.get_mut(sid) {
                                    state.usage.0 = state.usage.0.saturating_add(u64::from(meta.tokens.prompt));
                                    state.usage.1 = state.usage.1.saturating_add(u64::from(meta.tokens.completion));
                                }
                            }
                        }
                        _ => {}
                    }
                    let update = match &event {
                        AgentEvent::ToolResult { result } => {
                            let edits = file_edits.remove(&result.call_id).unwrap_or_default();
                            Some(wire.tool_result(result, edits, shell_output))
                        }
                        AgentEvent::ToolStarted { call } => wire.on_tool_started(call).or_else(|| wire.translate(&event, &msg_id)),
                        _ => wire.translate(&event, &msg_id),
                    };
                    if let Some(update) = update {
                        wire.notify(update)?;
                    }
                    None
                }
            },
            prompt = prompts.recv(), if waiting.is_none() => {
                let Some(Prompt { id, input, cancellation, title, done }) = prompt else { break };
                if cancellation.is_cancelled() {
                    let outcome = Outcome::stopped(StopReason::Cancelled);
                    wire.session_finished(&outcome, &msg_id, false)?;
                    let _ = done.send(outcome);
                    if running {
                        if let Some(update) = wire.running_update() {
                            wire.notify(update)?;
                        }
                    }
                    continue;
                }
                if !running {
                    if let Some(update) = wire.running_update() {
                        wire.notify(update)?;
                    }
                    running = true;
                }
                let invoking = matches!(input, PromptInput::Invoke(_));
                let todo_edit = match &input {
                    PromptInput::Invoke(AgentCommand::Invoke { name, args, .. }) if name == "todo" => {
                        crate::acp::commands::todo_edit(args)
                    }
                    _ => None,
                };
                waiting = Some(WaitingPrompt {
                    id: id.clone(),
                    cancellation: Some(cancellation),
                    title,
                    done,
                    turn: None,
                    early_terminals: HashMap::new(),
                    invoked_turn: None,
                    invoking,
                    todo_edit,
                    queued: false,
                });
                match input {
                    PromptInput::Invoke(command) => {
                        commands.send(command).err().map(|_| Outcome::failed("acp: runtime command stream closed"))
                    }
                    PromptInput::Message(input) => {
                        let runtime = turns.runtime.clone();
                        submission = Some(Box::pin(async move {
                            crate::host::submit_acp_prompt(&runtime, id, input).await
                        }));
                        None
                    }
                }
            }
        };
        if let Some(outcome) = outcome {
            let prompt = waiting.take().expect("outcome belongs to a waiting prompt");
            submission = None;
            if let (Some(title), Some(sessions)) = (prompt.title, sessions.upgrade()) {
                let mut map = sessions.lock().await;
                if let Some(state) = map.get_mut(sid).filter(|state| state.title.is_none()) {
                    state.title = Some(title.clone());
                    let _ = wire.notify(wire.session_info_update(&title));
                }
            }
            wire.session_finished(&outcome, &msg_id, false)?;
            let _ = prompt.done.send(outcome);
            running = active_turn.is_some();
            if running {
                if let Some(update) = wire.running_update() {
                    wire.notify(update)?;
                }
            }
        }
    }
    Ok(())
}

/// Keep a bounded tail of transient output, since ACP replaces a call's
/// content array on each update.
const MAX_TOOL_PROGRESS_BYTES: usize = 16 * 1024;

fn append_progress(progress: &mut String, message: &str, separate: bool) {
    if separate && !progress.is_empty() {
        progress.push('\n');
    }
    let start = message.ceil_char_boundary(message.len().saturating_sub(MAX_TOOL_PROGRESS_BYTES));
    progress.push_str(&message[start..]);
    let overflow = progress.len().saturating_sub(MAX_TOOL_PROGRESS_BYTES);
    if overflow > 0 {
        progress.drain(..progress.ceil_char_boundary(overflow));
    }
}

fn runtime_notice(event: &AgentEvent) -> Option<String> {
    match event {
        AgentEvent::ProviderRetry {
            attempt,
            max_attempts,
            backoff_secs,
            ..
        } => Some(
            t(Msg::AcpRetrying {
                seconds: &backoff_secs.to_string(),
                attempt: &attempt.to_string(),
                of: &max_attempts.to_string(),
            })
            .into_owned(),
        ),
        AgentEvent::RateLimited {
            auto_resuming: true,
            secs_until_reset,
            ..
        } => Some(match secs_until_reset {
            Some(seconds) => t(Msg::AcpRateLimitedFor {
                seconds: &seconds.to_string(),
            })
            .into_owned(),
            None => t(Msg::AcpRateLimited).into_owned(),
        }),
        _ => None,
    }
}

/// Serialize ACP prompt requests per session. The event reader continues to
/// run between prompts and while a prompt waits for its own terminal.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_turn<W: TurnWire>(
    wire: &mut W,
    sessions: &Sessions,
    sid: &str,
    text: String,
    images: Vec<ImageContent>,
    has_attachments: bool,
    msg_ids: &AtomicU64,
    cancellation: RequestCancellation,
) -> Result<(), agent_client_protocol::Error> {
    let (turns, catalog, native) = {
        let map = sessions.lock().await;
        match map
            .get(sid)
            .and_then(|state| state.turns.as_ref().map(|turns| (state, turns)))
        {
            Some((state, turns)) => (
                turns.clone(),
                state.catalog.clone(),
                state.native_id.clone(),
            ),
            None => return wire.unknown_session(),
        }
    };
    let msg_id = next_message_id(msg_ids);
    if *turns.closed.borrow() != PumpState::Open {
        return wire.kernel_dead(&msg_id);
    }
    if !cancellation.is_cancelled() && wire.try_slash(&text, has_attachments, &msg_id).await? {
        // The local answer ended with `idle`, which is not so while a turn runs.
        if turns.running.load(Ordering::Acquire) {
            if let Some(update) = wire.running_update() {
                wire.notify(update)?;
            }
        }
        return Ok(());
    }
    let _serial = turns.serial.lock().await;
    if *turns.closed.borrow() != PumpState::Open {
        return wire.kernel_dead(&msg_id);
    }

    let invoked = {
        let names = catalog.lock().await;
        crate::acp::commands::parse_catalog_command(&text, &names)
            .filter(|(name, _)| {
                !has_attachments
                    || (!images.is_empty()
                        && names
                            .iter()
                            .any(|command| command.name == *name && command.accepts_images))
            })
            .map(|(name, args)| (name, args.to_string()))
    };
    let id = format!("acp-{msg_id}");
    let title = if invoked.is_none() {
        derive_title(&text)
    } else {
        None
    };
    let input = match invoked {
        Some((name, args)) => PromptInput::Invoke(AgentCommand::Invoke {
            id: id.clone(),
            session: native,
            name,
            args,
            images,
        }),
        None => PromptInput::Message(UserInput { text, images }),
    };
    let (done, finished) = oneshot::channel();
    if turns
        .prompts
        .send(Prompt {
            id,
            input,
            cancellation,
            title,
            done,
        })
        .is_err()
    {
        return wire.kernel_dead(&msg_id);
    }
    match finished.await {
        Ok(outcome) => wire.respond_prompt(outcome),
        Err(_) if *turns.closed.borrow() == PumpState::Shutdown => {
            let outcome = Outcome::stopped(StopReason::Cancelled);
            wire.session_finished(&outcome, &msg_id, false)?;
            wire.respond_prompt(outcome)
        }
        Err(_) => wire.kernel_dead(&msg_id),
    }
}

/// Fold "the turn finished but its record did not" into what the turn reports.
///
/// It used to be a variant of the terminal, and the v1 chain turned it into a
/// protocol error: a turn that had run, produced output and stopped normally
/// was reported to the client as a failure. Under the contract the terminal
/// carries a reason and nothing else — the turn did finish — and the store's
/// trouble arrives separately (`HostEvent::PersistenceFailed`). So it is said
/// rather than thrown: the client hears its normal stop reason, and the text
/// tells the person their turn was not written down.
fn fold_persistence_failure(
    last_error: Option<String>,
    persisted: Option<String>,
) -> Option<String> {
    match persisted {
        None => last_error,
        Some(why) => {
            let said = atomcode_config::i18n::t(atomcode_config::i18n::Msg::TurnNotStoredCli {
                why: &why,
            });
            Some(match last_error {
                Some(had) => format!("{had}\n{said}"),
                None => said.into_owned(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fold_persistence_failure;

    #[test]
    fn transient_tool_output_keeps_a_utf8_tail() {
        let mut output = String::new();
        super::append_progress(&mut output, "starting", true);
        super::append_progress(&mut output, "working", true);
        assert_eq!(output, "starting\nworking");
        super::append_progress(&mut output, &"编".repeat(10_000), false);
        assert!(output.len() <= 16 * 1024);
        assert!(output.ends_with("编"));
        assert!(!output.contains("starting"));

        let event = super::AgentEvent::ToolProgress {
            call_id: "step".into(),
            message: "first\nsecond".into(),
        };
        let v1 = super::super::translate::event_to_update(&event, None).unwrap();
        let v2 = super::super::v2::event_to_update(&event, "message").unwrap();
        for update in [
            serde_json::to_value(v1).unwrap(),
            serde_json::to_value(v2).unwrap(),
        ] {
            assert_eq!(update["sessionUpdate"], "tool_call_update");
            assert_eq!(update["toolCallId"], "step");
            assert_eq!(update["content"][0]["content"]["text"], "first\nsecond");
        }
    }

    #[test]
    fn a_compaction_notice_explains_the_context_drop_it_caused() {
        use atomcode_kernel::message::CompactTrigger;
        use serde_json::json;

        let started = super::AgentEvent::CompactionStarted {
            trigger: CompactTrigger::Manual { focus: None },
        };
        let committed = super::AgentEvent::Compacted {
            diagnostic: None,
            trigger: CompactTrigger::Auto { utilization: 0.8 },
            epoch: 2,
            removed: 7,
            bytes_before: 4096,
            bytes_after: 1024,
            committed: true,
            snapshot: None,
        };
        // A refused compaction never claims a shrink it did not make.
        let refused = super::AgentEvent::Compacted {
            diagnostic: None,
            trigger: CompactTrigger::Overflow { attempt: 0 },
            epoch: 1,
            removed: 0,
            bytes_before: 4096,
            bytes_after: 4096,
            committed: false,
            snapshot: None,
        };
        let failed = super::AgentEvent::CompactionFailed {
            trigger: CompactTrigger::Manual { focus: None },
            error: atomcode_kernel::checkpoint::CompactionCheckpointError::new("disk full"),
        };
        let stopped = super::AgentEvent::CompactionFailed {
            trigger: CompactTrigger::Manual { focus: None },
            error: atomcode_kernel::checkpoint::CompactionCheckpointError::stopped(),
        };
        for (event, text, facts) in [
            (
                stopped,
                "已停止压缩，对话没有改动。",
                json!({"phase": "failed", "trigger": "manual", "committed": false, "stopped": true}),
            ),
            (
                started,
                "正在压缩对话上下文（手动请求）。",
                json!({"phase": "started", "trigger": "manual"}),
            ),
            (
                committed,
                "对话上下文已压缩：移除 7 条消息，4096 → 1024 字节。",
                json!({"phase": "finished", "trigger": "auto", "committed": true, "removed": 7, "bytesBefore": 4096, "bytesAfter": 1024}),
            ),
            (
                refused,
                "压缩结束，对话没有变化。",
                json!({"phase": "finished", "trigger": "overflow", "committed": false, "removed": 0, "bytesBefore": 4096, "bytesAfter": 4096}),
            ),
            (
                failed,
                "压缩对话失败。",
                json!({"phase": "failed", "trigger": "manual", "committed": false}),
            ),
        ] {
            let expected = json!({
                "sessionUpdate": "agent_thought_chunk",
                "messageId": "compact-message",
                "content": {"type": "text", "text": text},
                "_meta": {"atomcode.compaction": facts},
            });
            assert_eq!(
                serde_json::to_value(
                    crate::acp::translate::event_to_update(&event, Some("compact-message"))
                        .unwrap()
                )
                .unwrap(),
                expected
            );
            assert_eq!(
                serde_json::to_value(
                    crate::acp::v2::event_to_update(&event, "compact-message").unwrap()
                )
                .unwrap(),
                expected
            );
        }
    }

    #[test]
    fn retry_notice_contains_timing_without_provider_diagnostics() {
        let event = super::AgentEvent::ProviderRetry {
            attempt: 2,
            max_attempts: 3,
            backoff_secs: 8,
            reason: "private provider diagnostic".into(),
        };
        assert_eq!(
            super::runtime_notice(&event).as_deref(),
            Some("8 秒后重试模型服务（第 2 次，共 3 次）。")
        );
    }

    /// A turn that ran and a turn that was written down are two facts.
    ///
    /// Before 6.3 the second one made the first one a protocol error — a client
    /// was told the prompt failed when it had not. Now the turn keeps its own
    /// terminal and the store's trouble is said alongside whatever else went
    /// wrong, never instead of it.
    #[test]
    fn a_turn_that_was_not_written_down_still_finished() {
        use atomcode_config::i18n::{t, Msg};
        // The sentence comes from the table, so this asserts the *composition*
        // and not one language's wording — the same test then holds whichever
        // language the process is in.
        let said = t(Msg::TurnNotStoredCli {
            why: "磁盘满了"
        })
        .into_owned();

        assert_eq!(fold_persistence_failure(None, None), None);
        // Nothing else went wrong: the person still hears about the store.
        assert_eq!(
            fold_persistence_failure(None, Some("磁盘满了".into())).as_deref(),
            Some(said.as_str())
        );
        // Something else did: both, in that order — the turn's own trouble
        // first, because that is what the person was watching.
        let both = fold_persistence_failure(Some("模型断了".into()), Some("磁盘满了".into()));
        assert_eq!(both.as_deref(), Some(format!("模型断了\n{said}").as_str()));
    }
}
