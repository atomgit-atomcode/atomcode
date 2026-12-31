//! The turn's extension points, as typed events.
//!
//! ```text
//! turn/start
//!   loop:
//!     assemble system prompt + tool schemas from the registries
//!     agent/request     (waterfall)  wrap, rewrite, cache, or replace the model call
//!       assistant/chunk (emit)       live stream, for whoever renders
//!     assistant/message (emit)
//!     for each tool call:
//!       tools/execute   (waterfall)  gate, repair args, run, transform the result
//!         approval/requested (emit)  the driver was asked, and the call waits
//!       tool/result     (emit)
//!     no tool calls -> stop
//! turn/end
//! ```
//!
//! The loop dispatches these; it does not know who listens. Approval, argument
//! repair, output capping, tracing and wire logging are all listeners — and
//! removing their rows from the config removes their behaviour, with no branch
//! left behind in the loop.

use std::sync::Mutex;

use atomcode_kernel::message::{Message, ReasoningBlock};
use atomcode_kernel::provider::ChatOptions;
use atomcode_kernel::stream::TokenUsage;
use atomcode_kernel::tool::{ToolCall, ToolDef, ToolResult};
use atomcode_plexus::plexus_event;

use crate::seams::{StopReason, TurnOutcome};
use crate::session::Committed;

/// Session vocabulary, so the kernel's (`docs/adr/0024` §6).
pub use atomcode_kernel::session::RateLimitPause;

/// Everything that goes on the wire for one model call. A listener may rewrite
/// any of it before delegating.
#[derive(Clone, Debug)]
pub struct ModelRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDef>,
    pub options: ChatOptions,
    /// 1-based turn number within the session.
    pub turn: u64,
    /// 1-based index of this call within the turn.
    pub round: u32,
    /// This round answers a nudge the harness wrote rather than anything the
    /// person sent. A recovery policy reads it to know that "no content" is an
    /// answer here — the model has nothing to add — and not a provider failing.
    pub answering_a_nudge: bool,
    /// Reasoning-only stops already retried in this turn to omit from this
    /// request, including if a later listener reprojects it from the log.
    pub omitted_reasoning_rounds: Vec<u32>,
    /// Bare 400s (see [`RequestError::is_empty_bad_request`]) this request was
    /// already resent after. `llm-retry` counts them; `compaction-overflow`
    /// takes another one as an overflow it was not told about.
    pub empty_bad_requests: u32,
    /// What may be done with this request's pictures — and, once it is sent,
    /// what was. The loop applies it to the messages it actually sends, after
    /// every row has had its say (a row may rebuild the request from the log),
    /// so a picture is judged where it leaves this host.
    pub images: ImageLimits,
}

/// The pictures a request may carry. `image-budget` sets the limits per
/// attempt; the loop applies them to what it sends and fills in `sent`.
#[derive(Clone, Debug, Default)]
pub struct ImageLimits {
    /// Encoded image bytes the request may carry; `None`: no limit.
    pub max_bytes: Option<usize>,
    /// Pictures the request may carry, the newest kept; `None`: no limit.
    pub max_count: Option<usize>,
    /// Send no pictures at all: the provider refused this request's.
    pub none: bool,
    /// Send no pictures at all: the model does not view any. The loop sets it
    /// from the provider it is about to call.
    pub unviewable: bool,
    /// Pictures and encoded bytes the request was sent with.
    pub sent: usize,
    pub sent_bytes: usize,
}

/// Attempt-local evidence from the request/execution boundary, not inferred
/// from error text or from the mere presence of a partial tool call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolDispatchProof {
    #[default]
    Unknown,
    /// No local call collected in this failed attempt reached ToolExec.
    NotDispatched,
}

/// A host-owned operation exhausted its total time budget.
pub const HOST_DEADLINE_CODE: &str = "host_deadline";

/// Why a model request failed, with the structure a recovery policy needs.
///
/// The provider already classifies its own failures — `retryable`, an HTTP
/// status, a structured code, a real `Retry-After`. Flattening that to a string
/// at the seam would force every recovery plugin to re-derive it by matching on
/// message text, which is exactly how a rate-limit handler ends up mistaking a
/// 400 for a 429.
#[derive(Clone, Debug)]
pub struct RequestError {
    /// A host policy refused completion; no provider failure occurred.
    pub policy_denied: bool,
    pub message: String,
    /// The provider's own verdict on whether trying again could help.
    pub retryable: bool,
    pub http_status: Option<u16>,
    /// Structured provider code (`context_length_exceeded`, …), when given.
    pub code: Option<String>,
    /// From a real `Retry-After` header. Authoritative — preferred over any
    /// backoff a client would otherwise guess.
    pub retry_after: Option<std::time::Duration>,
    /// The history no longer fits. Compacting and retrying is the only thing
    /// that helps, and retrying without compacting is guaranteed to fail again.
    pub context_overflow: bool,
    /// The provider answered with no content, no tool calls and no reasoning.
    /// Distinct from an error: nothing failed, the turn simply cannot proceed
    /// on it. A reasoning-only answer is not this; see
    /// [`ModelResponse::ended_in_reasoning`].
    pub empty_response: bool,
    /// A rate-limit policy decided this 429 is a pause, not a failure: the turn
    /// ends cleanly as rate-limited and the person is told when it resets.
    pub rate_limit_pause: Option<RateLimitPause>,
    /// What the stream had already produced when it broke.
    ///
    /// A stream that fails after emitting real work is not the same failure as
    /// one that never opened: the tokens were paid for, the tool calls may
    /// already describe work worth keeping, and discarding them means the retry
    /// starts from nothing. Carried here so a recovery policy can preserve it.
    pub partial: Option<Box<ModelResponse>>,
    /// The failed stream contains tool calls or argument fragments. This flag
    /// alone does not prove whether a custom request row dispatched them.
    pub unexecuted_tool_output: bool,
    pub tool_dispatch: ToolDispatchProof,
}

impl RequestError {
    pub fn message(text: impl Into<String>) -> Self {
        Self {
            message: text.into(),
            retryable: false,
            http_status: None,
            code: None,
            retry_after: None,
            context_overflow: false,
            empty_response: false,
            rate_limit_pause: None,
            partial: None,
            unexecuted_tool_output: false,
            tool_dispatch: ToolDispatchProof::Unknown,
            policy_denied: false,
        }
    }

    /// Carry the provider's own classification across the seam intact.
    pub fn from_provider(error: &atomcode_kernel::stream::ProviderError) -> Self {
        Self {
            message: error.message.clone(),
            retryable: error.retryable,
            http_status: error.http_status,
            code: error.code.clone(),
            retry_after: error.retry_after_secs.map(std::time::Duration::from_secs),
            context_overflow: error.is_context_overflow(),
            empty_response: false,
            rate_limit_pause: None,
            partial: None,
            unexecuted_tool_output: false,
            tool_dispatch: ToolDispatchProof::Unknown,
            policy_denied: false,
        }
    }

    /// Attach what the stream had produced before it broke.
    pub fn with_partial(mut self, partial: ModelResponse) -> Self {
        self.unexecuted_tool_output |= !partial.tool_calls.is_empty();
        if !partial.text.is_empty()
            || !partial.tool_calls.is_empty()
            || !partial.reasoning.is_empty()
            || !partial.reasoning_blocks.is_empty()
        {
            self.partial = Some(Box::new(partial));
        }
        self
    }

    pub fn empty() -> Self {
        Self {
            empty_response: true,
            retryable: true,
            ..Self::message("the provider returned no content and no tool calls")
        }
    }

    /// [`Self::empty`], naming what whoever runs the endpoint needs to find the
    /// request. The status is the 2xx every opened stream had: kept in the text
    /// only, because `http_status` means the provider refused.
    pub fn empty_from(requested_model: &str, response: &ModelResponse) -> Self {
        let mut error = Self::empty();
        let model = response
            .provider_model
            .as_deref()
            .unwrap_or(requested_model);
        error.message.push_str(" (HTTP 2xx");
        if !model.is_empty() {
            error.message.push_str(&format!("; model: {model}"));
        }
        if let Some(id) = &response.provider_response_id {
            error.message.push_str(&format!("; request ID: {id}"));
        }
        error.message.push(')');
        error
    }

    pub fn is_rate_limited(&self) -> bool {
        self.http_status == Some(429)
    }

    /// Auth and bad-request failures never improve on a retry; burning a budget
    /// on them costs time and, on a paid endpoint, money.
    pub fn is_fatal(&self) -> bool {
        matches!(self.http_status, Some(400 | 401 | 403 | 404))
            && !self.context_overflow
            && !self.is_empty_bad_request()
    }

    /// A 400 with nothing in it: retried once, then treated as an overflow.
    pub fn is_empty_bad_request(&self) -> bool {
        self.http_status == Some(400)
            && self.code.as_deref() == Some(atomcode_kernel::stream::EMPTY_BAD_REQUEST_CODE)
    }
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ModelResponse {
    pub text: String,
    pub reasoning: String,
    /// Completed provider-bound thinking blocks, replayed with their signature.
    pub reasoning_blocks: Vec<ReasoningBlock>,
    pub provider_response_id: Option<String>,
    pub provider_model: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<TokenUsage>,
    /// The provider cut the response at its output-token limit
    /// (`finish_reason=length`). What was produced is real but unfinished, and
    /// anything still streaming when it was cut — a tool call's arguments in
    /// particular — is incomplete and unsafe to act on.
    pub truncated: bool,
    /// The provider ended the response normally after reasoning alone: no
    /// text, no tool call. Not empty — the reasoning is real and was paid for —
    /// but the turn cannot advance on it, and replaying the same request only
    /// reasons the same way again. Seen when an upstream gateway closes a long
    /// request at its own wall-clock limit and reports a plain `stop`.
    pub ended_in_reasoning: bool,
    /// What the harness says back to this response — "you were cut off, go on". The
    /// loop logs it right after the response: logged from inside the request it came
    /// before the answer it is about, and the model read it as said about an older one.
    pub note_after: Option<String>,
}

/// A round's tool calls, on their way to being scheduled.
#[derive(Clone, Debug)]
pub struct ToolBatch {
    pub calls: Vec<ToolCall>,
    pub turn: u64,
    pub step: u32,
    /// Where the tools run. Carried here so a scheduling listener is
    /// self-contained instead of reaching back into the loop.
    pub working_dir: std::path::PathBuf,
    /// The agent's token, so a listener can skip calls that had not started
    /// when the turn was cancelled.
    pub cancel: tokio_util::sync::CancellationToken,
}

/// One tool call on its way to execution. The dispatcher repairs the execution
/// copy before policy preparation and before entering the waterfall.
#[derive(Clone, Debug)]
pub struct ToolExec {
    pub call: ToolCall,
    pub turn: u64,
    pub round: u32,
    /// How far this call has been authorized, and by whom.
    ///
    /// This is how cooperating waterfall listeners settle one decision between
    /// them: an upstream listener marks the shared object and delegates, rather
    /// than short-circuiting and taking the downstream transforms with it.
    ///
    /// It says WHO because the answer differs by gate. A convenience gate exists
    /// to stop asking twice, so any settled answer will do. A security boundary
    /// exists because the person asked to be stopped, and only that same person
    /// can lift it — see [`Authorization::by_person`].
    pub authorization: Authorization,
    /// Where the call runs: the calling agent's own world when it has one, the
    /// loop's directory otherwise. What a relative path in the arguments means.
    pub working_dir: std::path::PathBuf,
}

/// Who settled a tool call, for a gate deciding whether that answer is good
/// enough for the question it asks.
///
/// This was a `bool` until 2026-09-16, and the bug that split it is worth
/// remembering: a `[permissions] allow` rule someone wrote to stop being asked
/// about `curl` marked the call exactly as a person's live "yes" does, so the
/// strict credential shell read it as consent and let a token leave the machine.
/// Convenience and consent are not the same authority, and a `bool` could not
/// tell a gate which one it was holding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Authorization {
    /// Nobody has settled this call yet.
    #[default]
    No,
    /// Settled without asking anyone: a `[permissions] allow` rule, a
    /// `PreToolUse` hook's `allow`, or a gate that judged the call benign on its
    /// own (a write inside the workspace, a read inside the workspace).
    ///
    /// Enough to skip a prompt. Never enough to lift a boundary — all three are
    /// things a person set up once, not an answer to this call.
    Presumed,
    /// A person answered yes to THIS call: an approval prompt they just
    /// answered, a plan-mode grant, or a grant they stored earlier for this
    /// same scope.
    ByPerson,
}

impl Authorization {
    /// Someone settled it — enough for a gate that only exists to avoid asking
    /// the same question twice.
    pub fn settled(self) -> bool {
        !matches!(self, Authorization::No)
    }

    /// The person themselves settled it — the only answer that may lift a
    /// security boundary. A gate that guards one asks this, never
    /// [`settled`](Self::settled).
    pub fn by_person(self) -> bool {
        matches!(self, Authorization::ByPerson)
    }
}

/// What one step was given, before it becomes model-visible history.
#[derive(Clone, Debug)]
pub struct StepDecision {
    pub session_id: String,
    pub cancel: tokio_util::sync::CancellationToken,
    /// Context to commit after the claimed message if this step enters.
    pub appended: Vec<(String, crate::session::InjectionOrigin)>,
    pub turn: u64,
    /// 1-based index of this step within the turn.
    pub step: u32,
    /// The message this step answers, if the inbox had one.
    pub message: Option<String>,
    /// Who asked for it. A listener that rewrites the message keeps the
    /// provenance unless it means to change who is speaking.
    pub origin: crate::agent::MessageOrigin,
    /// Attachments the message carried.
    pub images: Vec<atomcode_kernel::message::ImageContent>,
    /// Context claimed alongside it.
    pub injections: Vec<(String, crate::session::InjectionOrigin)>,
    /// Set by a listener to refuse this input. The turn ends without a step.
    pub rejected: Option<String>,
    /// Set by a listener the person's stop (`cancel`) overtook while it was
    /// still deciding about `message`. Nobody has said the words may go in, so
    /// they are withdrawn like the ones the stop found waiting: not logged,
    /// their receipt refused.
    pub withdrawn: bool,
    /// Start a fresh model message series rather than appending to the existing
    /// prefix. A listener that invalidates history (a compactor, a model swap)
    /// sets it so the request header records the break.
    pub starts_request_series: bool,
}

impl StepDecision {
    /// Nothing to say to the model. A first claim that ends up empty closes the
    /// turn rather than sending a request with no new input.
    pub fn is_empty(&self) -> bool {
        self.message.is_none() && self.injections.is_empty() && self.appended.is_empty()
    }
}

/// A newly created agent.
#[derive(Clone, Debug)]
pub struct AgentInfo {
    pub id: crate::agent::AgentId,
}

/// Where a turn stands, offered to whoever decides whether it continues.
#[derive(Clone, Debug)]
pub struct TurnProgress {
    pub turn: u64,
    /// Steps completed so far this turn.
    pub rounds: u32,
    pub tool_calls: u32,
    /// Prompt tokens the last request reported, `0` when unknown.
    pub used_tokens: u32,
    /// Wall-clock since the turn opened.
    pub elapsed: std::time::Duration,
    /// Whether the turn would take another round: tools ran, the answer was cut
    /// off, or work is waiting. A budget stops a turn that wants more; a turn
    /// ending on its own at the budget has finished, not been cut off.
    pub continuing: bool,
}

#[derive(Clone, Debug)]
pub struct TurnStarted {
    pub prompt: String,
    pub turn: u64,
}

#[derive(Clone, Debug)]
pub struct Chunk {
    pub text: String,
    pub reasoning: bool,
}

plexus_event!(
    /// Every fact appended to a session log, broadcast as it commits.
    /// Persistence, telemetry, transcripts and UIs are all listeners here —
    /// none of them is wired into the loop. The payload names its session,
    /// because a listener above two logs receives facts from both.
    SessionEventCommitted,
    "session/event",
    Emit,
    Committed
);
plexus_event!(TurnStart, "turn/start", Emit, TurnStarted);
plexus_event!(
    /// The turn is over and not yet recorded as over — awaited.
    ///
    /// `turn/end` fires after `TurnEnd` is committed, and committing it is what
    /// tells a driver the turn finished. A listener whose work must be done
    /// before anyone acts on that — a store writing the turn durably, so that an
    /// undo issued the moment the driver sees the end reads the new state, or a
    /// fail-closed check that looks for a failed write — has no moment there:
    /// `turn/end` is synchronous, and a spawned write races the driver.
    ///
    /// Every listener runs, concurrently, and the turn waits for all of them.
    /// Nothing here can change the outcome; it is the last await before the
    /// boundary is committed.
    TurnFinishing,
    "turn/finishing",
    Parallel,
    TurnOutcome
);
plexus_event!(TurnEnd, "turn/end", Emit, TurnOutcome);
/// Ephemeral model tool output; never a persisted fact or executable call.
#[derive(Clone, Debug)]
pub struct ToolChunk {
    pub session: String,
    pub index: u32,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments: String,
}
plexus_event!(ToolCallChunk, "assistant/tool-chunk", Emit, ToolChunk);
plexus_event!(AssistantChunk, "assistant/chunk", Emit, Chunk);
plexus_event!(AssistantMessage, "assistant/message", Emit, Message);
plexus_event!(ToolResultEvent, "tool/result", Emit, ToolResult);

plexus_event!(
    /// An approval has been handed to the driver and the turn is waiting on it.
    ///
    /// Observation only: nothing a listener does answers the question. Not
    /// emitted for a call a grant or Auto mode already settled, so hearing it
    /// means the driver was really asked. The payload is the request the driver
    /// got, arguments included, exactly as they will run.
    ApprovalRequested,
    "approval/requested",
    Emit,
    atomcode_capabilities::tools::ApprovalRequest
);

/// Ephemeral signal from the delegated-write guard, not a persisted fact.
/// Deliberately carries no paths, tool arguments or raw refusal text.
#[derive(Clone, Debug)]
pub struct DelegatedWriteRefusal {
    pub session: String,
    pub turn: u64,
}
plexus_event!(
    DelegatedWriteRefused,
    "delegation/write-refused",
    Emit,
    DelegatedWriteRefusal
);

plexus_event!(
    /// Around the model call. Delegating runs the provider; returning without
    /// delegating replaces the response entirely (a cache hit, a canned reply, a
    /// replay fixture).
    AgentRequest, "agent/request", Waterfall, ModelRequest => Result<ModelResponse, RequestError>
);

plexus_event!(
    /// Decides what the model sees this step.
    ///
    /// Listeners receive the input just claimed from the agent's inbox and may
    /// rewrite it, add to it, or reject it outright. A rejection on the first
    /// claim closes the turn with no step at all — and the attempt is still
    /// logged, because a turn that was refused is a fact about the session.
    PreStep, "agent/pre-step", Waterfall, StepDecision => StepDecision
);

plexus_event!(
    /// An agent was created. A UI, a scheduler or a supervisor listens here
    /// rather than being told by whoever created it.
    AgentCreated,
    "agent/created",
    Emit,
    AgentInfo
);

/// An agent that changed status or left the registry, with what a listener
/// needs to place it without looking it up — a removed one can no longer be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentChange {
    pub id: crate::agent::AgentId,
    pub session: String,
    pub parent: Option<String>,
    pub status: crate::agent::AgentStatus,
}

plexus_event!(
    /// An agent's status moved. Emitted on the agent's own context, in the order
    /// the moves happened, and only for a real move.
    AgentStatusChanged,
    "agent/status",
    Emit,
    AgentChange
);

plexus_event!(
    /// An agent left the registry. Emitted on its own context after what was
    /// mounted for it alone is torn down; `status` is what it had then.
    AgentRemoved,
    "agent/removed",
    Emit,
    AgentChange
);

plexus_event!(
    /// A mounted agent's command descriptors changed.
    AgentCommandsChanged,
    "agent/commands-changed",
    Emit,
    AgentInfo
);

/// A description being put together. Each row that implements part of an agent
/// writes that part; see [`DescribeAgent`].
pub struct Describing {
    pub description: Mutex<atomcode_kernel::agent::AgentDescription>,
}

plexus_event!(
    /// An agent is being described to a front end (`docs/adr/0022` §5).
    ///
    /// Emitted on the agent's own context, so a row that gave this agent
    /// something — a role, a thinking level — hears it from the agent's realm
    /// and one that serves every agent hears it from above. A listener writes
    /// only what it implements and matches `description.session` when what it
    /// knows is about one agent. Registration order decides between two
    /// writers, so a session-wide default fills a field only if it is still
    /// empty and a per-agent one overwrites.
    DescribeAgent,
    "agent/describe",
    Emit,
    Describing
);

/// A message whose command asked for a receipt was taken by a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedInput {
    pub agent: crate::agent::AgentId,
    /// The driver's id for the command that sent the message.
    pub receipt: atomcode_kernel::event::CommandId,
    /// The turn that answers it.
    pub turn: u64,
    /// It joined that turn while it was running, rather than starting it.
    pub steered: bool,
}

plexus_event!(
    /// A turn took a message a driver wants a receipt for (`docs/adr/0021` §7).
    ///
    /// Emitted once the turn has kept the message — claimed, past `PreStep`,
    /// and about to enter the log — because that is the first moment anyone
    /// knows whether it starts a turn or joins the one running, and whether it
    /// joins it at all: a fold a stop overtook is [`InputWithdrawn`] instead.
    /// Emitted on the agent's own context, like [`InboxInserted`].
    InputClaimed,
    "agent/inbox/claimed",
    Emit,
    ClaimedInput
);

plexus_event!(
    /// A message a turn had claimed to fold in, given up because the person
    /// stopped the turn before it reached the log.
    ///
    /// The same answer [`crate::agent::Agent::stand_down`] gives what is still
    /// waiting in the inbox, for the one message that was already out of it:
    /// claimed at a step boundary, then held by `PreStep` (a picture being
    /// recognised can take seconds) while the stop landed. Committed anyway, it
    /// went into a turn that was over before it was asked anything — in the
    /// conversation, never answered, and never handed back. The driver answers
    /// its receipt `Rejected { NotRunning }`, exactly as for the rest.
    InputWithdrawn,
    "agent/inbox/withdrawn",
    Emit,
    ClaimedInput
);

plexus_event!(
    /// Something reached an agent's inbox.
    ///
    /// What wakes a driver whose agent is idle. Before this, a turn began only
    /// on a driver's command or because the previous turn left work queued —
    /// so a message from a peer, a timer or a goal controller sat in the inbox
    /// until a person happened to type. Emitted on the agent's own context, so
    /// its driver hears it and so does anything supervising from above.
    InboxInserted,
    "agent/inbox/inserted",
    Emit,
    AgentInfo
);

plexus_event!(
    /// Asked at the end of every round: should the turn stop here?
    ///
    /// The first listener with an opinion wins. This is how a round budget, a
    /// wall-clock deadline or a cost ceiling becomes a row instead of a branch
    /// in the loop — remove every listener and only the loop's own runaway fuse
    /// remains.
    TurnStopping, "agent/turn-stopping", Serial, TurnProgress => StopReason
);

plexus_event!(
    /// Around a whole round's worth of tool calls.
    ///
    /// Separate from `tools/execute` because it answers a different question:
    /// that one is "may this call run, and what does it return", this one is
    /// "how are these calls scheduled against each other". The loop's own
    /// terminal runs them one at a time; a listener can overlap them, cap them,
    /// or ship them elsewhere — and removing every listener leaves working
    /// serial execution rather than a hole.
    ToolsExecuteBatch, "tools/execute-batch", Waterfall, ToolBatch => Vec<ToolResult>
);

plexus_event!(
    /// Around one tool execution. Denying is *returning a result* rather than
    /// raising: the model must see why its call did not run, and history must
    /// stay pairable.
    ToolsExecute, "tools/execute", Waterfall, ToolExec => ToolResult
);
