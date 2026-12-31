//! The turn driver — a plugin like any other.
//!
//! It resolves `llm`, `tools`, `system-prompt` and `sessions` by name, and it
//! dispatches `agent/request` and `tools/execute` as waterfalls. What it does
//! **not** contain is a single branch for approval, argument repair, output
//! capping, persistence, tracing or telemetry: those are listeners other rows
//! install. Deleting this row and providing `agent-loop` from a different plugin
//! replaces the loop without touching anything else in the tree.
//!
//! Everything the model will see is appended to the session log *before* the
//! request is assembled, and the request is assembled *from* the log
//! ([`SessionLog::derive_messages`]). There is no second list.

use atomcode_config::i18n::{t, Msg};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use atomcode_kernel::message::{Message, ReasoningBlock};
use atomcode_kernel::provider::{ChatOptions, LlmProvider, ToolChoice};
use atomcode_kernel::stream::StreamEvent;
use atomcode_kernel::tool::{ToolCall, ToolDef, ToolResult};
use atomcode_plexus::{Context, Plugin};
use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::{Agent, MessageOrigin};
use crate::events::{
    AgentRequest, AssistantChunk, AssistantMessage, Chunk, ModelRequest, ModelResponse, PreStep,
    RequestError, StepDecision, ToolBatch, ToolExec, ToolResultEvent, ToolsExecuteBatch, TurnEnd,
    TurnFinishing, TurnProgress, TurnStart, TurnStarted, TurnStopping,
};
use crate::seams::{
    AgentLoop, AgentLoopSvc, LlmSvc, StopReason, SystemPromptSvc, ToolsSvc, TurnOutcome,
};
use crate::session::{HeaderReason, InjectionOrigin, LoggedEvent, SeqNo, SessionEvent, SessionLog};

#[derive(Debug, Deserialize)]
struct LoopRow {
    /// Optional runaway fuse (0 disables it), independent of turn policy.
    /// A positive value bounds trees without a stopping listener.
    #[serde(default = "default_max_rounds")]
    max_rounds: u32,
    #[serde(default)]
    working_dir: Option<String>,
    /// Check, every round, that nothing reached the model without being logged.
    /// On by default: the invariant is cheap and the failure it catches (a side
    /// channel into the prompt) is invisible otherwise.
    #[serde(default = "default_true")]
    verify_log_invariant: bool,
    /// When a person cancels a turn, take the turn's prompt and partial work out
    /// of what the model sees next (a note of the interruption stays). Off keeps
    /// them, with a cancelled result for any call that never ran.
    #[serde(default)]
    undo_cancelled: bool,
    /// How long a stream may go without content progress — first content included
    /// when stream_first_content_ms is omitted —
    /// before the request is abandoned as stalled. `0` waits as long as the
    /// provider does. A stall is retryable: what happens next is the retry
    /// policy's, and a turn that runs out of retries ends as timed out.
    #[serde(default)]
    stream_idle_ms: u64,
    /// First content budget; omitted keeps the old single-budget behavior.
    #[serde(default)]
    stream_first_content_ms: Option<u64>,
}

impl Default for LoopRow {
    fn default() -> Self {
        Self {
            max_rounds: default_max_rounds(),
            working_dir: None,
            verify_log_invariant: true,
            undo_cancelled: false,
            stream_idle_ms: 0,
            stream_first_content_ms: None,
        }
    }
}

/// The code a stalled stream's error carries, so the loop can tell a turn that
/// timed out from one the provider failed.
pub use atomcode_kernel::stream::STREAM_IDLE_TIMEOUT_CODE as STREAM_IDLE_CODE;

fn default_max_rounds() -> u32 {
    100
}

fn default_true() -> bool {
    true
}

struct PluginAgentLoop {
    /// The loop's own context: how it reaches services and fires events. Cloned
    /// from the fiber's, so anything it registers still unloads with the row.
    ctx: Context,
    working_dir: PathBuf,
    max_rounds: u32,
    verify_log_invariant: bool,
    undo_cancelled: bool,
    stream_idle: Option<std::time::Duration>,
    stream_first_content: Option<std::time::Duration>,
}

impl PluginAgentLoop {
    /// Commit one fact: append, broadcast, advance projections.
    ///
    /// The single write path. A plugin that wants to react to session state
    /// listens to `session/event`; it never has to be called by the loop.
    fn commit(&self, session: &SessionLog, event: SessionEvent) -> SeqNo {
        let mut timing = crate::diagnostics::PhaseTiming::start(match &event {
            SessionEvent::UserMessage { .. } => "user_message_commit",
            SessionEvent::RequestHeader { .. } => "request_header_commit",
            _ => "session_commit",
        });
        let seq = crate::session::commit(&self.ctx, session, event);
        timing.returned();
        seq
    }

    /// Assemble what the model sees this round: the system prompt from the
    /// fragment registry, the conversation from the log.
    fn assemble(&self, session: &SessionLog, ctx: &Context) -> (Vec<Message>, Vec<ToolDef>) {
        let mut timing = crate::diagnostics::PhaseTiming::start("request_assemble");
        let mut messages = Vec::new();
        if let Some(prompts) = ctx.service::<SystemPromptSvc>() {
            let system = prompts.render();
            if !system.is_empty() {
                messages.push(Message::system(system));
            }
        }
        messages.extend(session.derive_messages());
        let tools = ctx
            .service::<ToolsSvc>()
            .map(|t| t.defs())
            .unwrap_or_default();
        dump_request(session, &messages, &tools);
        timing.returned();
        (messages, tools)
    }

    /// One model call, wrapped in the `agent/request` waterfall. Listeners see
    /// the assembled request and may rewrite it, wrap the answer, or return one
    /// of their own without ever reaching the provider.
    #[tracing::instrument(
        name = "agent_request", skip_all,
        fields(session_id = %session.id(), parent_session_id = session.header().parent.as_deref().unwrap_or(""), inherited_events = session.header().inherited, turn, round)
    )]
    async fn request(
        &self,
        provider: Arc<dyn LlmProvider>,
        session: Arc<SessionLog>,
        agent_ctx: &Context,
        turn: u64,
        round: u32,
        mut req: ModelRequest,
    ) -> Result<ModelResponse, RequestError> {
        let provider = if let Some((snapshot, effort)) = provider.request_snapshot() {
            req.options.reasoning_effort = req.options.reasoning_effort.or(effort);
            snapshot
        } else {
            provider
        };
        let ctx = agent_ctx.clone();
        let text_only = req.options.tool_choice == ToolChoice::None;
        let request_started = std::time::Instant::now();
        let mut timing = crate::diagnostics::PhaseTiming::start("request_pipeline");
        let diagnostic_session = session.clone();
        let loop_retried = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let result = agent_ctx
            .waterfall::<AgentRequest, _>(&mut req, move |req| {
                tracing::debug!(
                    phase = "before_provider",
                    turn,
                    round,
                    elapsed_ms = request_started.elapsed().as_millis() as u64,
                    process_id = std::process::id(),
                    "request preparation timing"
                );
                let provider = provider.clone();
                let ctx = ctx.clone();
                let session = session.clone();
                // Pictures are judged here, on exactly what is sent: a row may
                // have rebuilt the request from the log since `image-budget` ran.
                req.images.unviewable = !provider.supports_vision();
                let messages =
                    super::image_budget::copy_for_send(&mut req.messages, &mut req.images);
                let tools = if text_only {
                    Vec::new()
                } else {
                    req.tools.clone()
                };
                let mut options = req.options.clone();
                // A request hook may adjust normal options, but cannot turn a
                // budget-closing request back into a tool request.
                if text_only {
                    options.tool_choice = ToolChoice::None;
                }
                let idle = self.stream_idle;
                let first_content = self.stream_first_content;
                let loop_retried = loop_retried.clone();
                Box::pin(async move {
                    let retained_bytes = session
                        .read_events(|events| {
                            atomcode_kernel::session::retention::validate_request(events, &messages)
                        })
                        .map_err(RequestError::message)?;
                    if retained_bytes > super::spec::allowance(provider.context_window()) {
                        return Err(RequestError::message(t(Msg::SpecTooLargeForModel)));
                    }
                    let remember = options.tool_choice == ToolChoice::Auto
                        && messages.iter().all(|message| message.images.is_empty());
                    let effort = options.reasoning_effort;
                    let result = stream_once(
                        &*provider,
                        &ctx,
                        &session,
                        turn,
                        round,
                        &messages,
                        &tools,
                        options,
                        idle,
                        first_content,
                        &loop_retried,
                    )
                    .await;
                    if remember && result.is_ok() {
                        session.remember_sent_prompt(crate::session::SentPrompt {
                            provider: Arc::downgrade(&provider),
                            messages: Arc::new(messages),
                            tools: tools.into(),
                            reasoning_effort: effort,
                        });
                    }
                    result
                }) as BoxFuture<'_, Result<ModelResponse, RequestError>>
            })
            .await;
        timing.returned();
        let response = match &result {
            Ok(response) => Some(response),
            Err(error) => error.partial.as_deref(),
        };
        let usage = response
            .and_then(|response| response.usage)
            .unwrap_or_default();
        tracing::info!(
            outcome = if result.is_ok() { "ok" } else { "error" },
            usage_reported = response.is_some_and(|response| response.usage.is_some()),
            prompt_tokens = usage.prompt,
            cached_tokens = usage.cached,
            completion_tokens = usage.completion,
            elapsed_ms = request_started.elapsed().as_millis() as u64,
            log_through = diagnostic_session.last_seq(),
            "agent request completed"
        );
        result
    }

    /// One round's tool calls, wrapped in the `tools/execute-batch` waterfall.
    ///
    /// The terminal runs them one at a time. Overlapping them is a listener's
    /// job (`tool-exec-parallel`), so a tree with no scheduler mounted still
    /// works — just serially. That is the difference between a default and a
    /// hole.
    async fn execute_batch(
        &self,
        agent_ctx: &Context,
        agent: &Agent,
        calls: Vec<ToolCall>,
        turn: u64,
        step: u32,
    ) -> Vec<ToolResult> {
        let mut batch = ToolBatch {
            calls,
            turn,
            step,
            // An agent given a world of its own works there; the row's
            // directory is the default for the ones that were not.
            working_dir: agent
                .cwd()
                .cloned()
                .unwrap_or_else(|| self.working_dir.clone()),
            cancel: agent.cancel_token(),
        };
        let ctx = agent_ctx.clone();
        agent_ctx
            .waterfall::<ToolsExecuteBatch, _>(&mut batch, move |batch| {
                let ctx = ctx.clone();
                let cancel = batch.cancel.clone();
                let working_dir = batch.working_dir.clone();
                let turn = batch.turn;
                let step = batch.step;
                let calls = batch.calls.clone();
                Box::pin(async move {
                    let mut out = Vec::with_capacity(calls.len());
                    for call in calls {
                        // The same guarantee the parallel scheduler makes: a
                        // call that had not started when the turn was cancelled
                        // never starts. Without it, `/stop` during a four-call
                        // round still runs all four.
                        if cancel.is_cancelled() {
                            out.push(crate::exec::error_result(
                                &call.id,
                                "(cancelled before it started)",
                            ));
                            continue;
                        }
                        out.push(
                            crate::exec::execute_one(
                                &ctx,
                                cancel.clone(),
                                working_dir.clone(),
                                ToolExec {
                                    call,
                                    turn,
                                    round: step,
                                    authorization: crate::events::Authorization::No,
                                    working_dir: working_dir.clone(),
                                },
                            )
                            .await,
                        );
                    }
                    out
                }) as BoxFuture<'_, Vec<ToolResult>>
            })
            .await
    }
}

/// Recovery checkpoints are incremental, so a long reply is written at most
/// twice (checkpoint plus completed message), never as quadratic full snapshots.
struct ReplyCheckpointBuffer<'a> {
    ctx: &'a Context,
    session: &'a SessionLog,
    turn: u64,
    round: u32,
    text: String,
    reasoning: String,
    deadline: tokio::time::Instant,
}

impl<'a> ReplyCheckpointBuffer<'a> {
    fn new(ctx: &'a Context, session: &'a SessionLog, turn: u64, round: u32) -> Self {
        crate::session::commit_reply_checkpoint_reset(ctx, session, turn, round, true);
        Self {
            ctx,
            session,
            turn,
            round,
            text: String::new(),
            reasoning: String::new(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(1),
        }
    }

    fn pending(&self) -> bool {
        !self.text.is_empty() || !self.reasoning.is_empty()
    }

    fn observe(&mut self, event: &StreamEvent) {
        match event {
            StreamEvent::TextDelta(text) => self.text.push_str(text),
            StreamEvent::Reasoning(text) => self.reasoning.push_str(text),
            _ => return,
        }
        if self.text.len() + self.reasoning.len() >= 16 * 1024 {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.pending() {
            crate::session::commit(
                self.ctx,
                self.session,
                SessionEvent::ReplyCheckpoint {
                    turn: self.turn,
                    round: self.round,
                    text: std::mem::take(&mut self.text),
                    reasoning: std::mem::take(&mut self.reasoning),
                    reset: false,
                    provider_call: false,
                },
            );
        }
        self.deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    }
}

/// Drive one provider stream to completion, logging chunks as they arrive.
///
/// Chunks are logged verbatim, not re-rendered from the finished message: a
/// replay or a live UI has to be able to reproduce what actually streamed.
#[allow(clippy::too_many_arguments)]
#[tracing::instrument(
    name = "llm_call",
    skip_all,
    fields(purpose = "main_reply", turn, round, session_id = %session.id(), request_id = session.next_request_id())
)]
async fn stream_once(
    provider: &dyn LlmProvider,
    ctx: &Context,
    session: &SessionLog,
    turn: u64,
    round: u32,
    messages: &[Message],
    tools: &[ToolDef],
    options: ChatOptions,
    idle: Option<std::time::Duration>,
    first_content: Option<std::time::Duration>,
    loop_retried: &std::sync::atomic::AtomicBool,
) -> Result<ModelResponse, RequestError> {
    use atomcode_kernel::reasoning_loop::REASONING_LOOP_CODE;
    loop {
        let started = tokio::time::Instant::now();
        let result = stream_attempt(
            provider,
            ctx,
            session,
            turn,
            round,
            messages,
            tools,
            options.clone(),
            idle,
            first_content,
        )
        .await;
        let discarded = match result {
            Ok(response) => return Ok(response),
            Err(StreamAttemptError::Request(error)) => {
                // Every reissue waits out the whole first-content deadline
                // again, so what silence costs is bounded across attempts.
                let silent = error.code.as_deref() == Some(STREAM_IDLE_CODE)
                    && error.partial.is_none()
                    && !error.unexecuted_tool_output;
                if let Some(budget) = options.request_recovery.as_ref().filter(|_| silent) {
                    let limit = first_content.map_or(SILENT_WAIT_LIMIT, |first| {
                        SILENT_WAIT_LIMIT.max(first.saturating_mul(2))
                    });
                    budget.record_silent_wait(started.elapsed(), limit);
                }
                return Err(error);
            }
            Err(StreamAttemptError::ReasoningLoop(partial)) => partial,
        };
        // Typed detector output, never a provider-supplied code or a generic
        // partial failure. No text, tool or signed block can reach this arm.
        crate::session::commit(
            ctx,
            session,
            SessionEvent::ReasoningDiscarded { turn, round },
        );
        // A failed reasoning-loop attempt must never be revived after a crash.
        crate::session::commit_reply_checkpoint_reset(ctx, session, turn, round, false);
        if let Some(usage) = discarded.usage {
            crate::session::commit(ctx, session, SessionEvent::Usage { turn, round, usage });
        }
        if options.request_recovery.as_ref().is_some_and(|b| {
            let state = b.snapshot();
            state.attempts >= state.max_attempts
        }) {
            return Err(RequestError {
                code: Some(atomcode_kernel::provider::REQUEST_RECOVERY_EXHAUSTED_CODE.into()),
                ..RequestError::message(t(Msg::ReasoningLoopStopped))
            });
        }
        if loop_retried.swap(true, std::sync::atomic::Ordering::SeqCst) {
            // Said by the turn's end, which carries this message.
            return Err(RequestError {
                code: Some(REASONING_LOOP_CODE.into()),
                ..RequestError::message(t(Msg::ReasoningLoopStopped))
            });
        }
        crate::session::commit(
            ctx,
            session,
            SessionEvent::Notice {
                turn,
                notice: crate::session::NoticeKind::ProviderRetry,
                detail: t(Msg::ReasoningLoopRetry).into_owned(),
                retry: None,
            },
        );
        // The caller races this entire operation with cancellation. Each actual
        // attempt still charges options.request_recovery inside stream_attempt.
        tokio::task::yield_now().await;
    }
}

/// How long one request may go without any content, over all its attempts: two
/// default first-content deadlines, or two of the configured one when longer.
const SILENT_WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(20 * 60);

enum StreamAttemptError {
    Request(RequestError),
    ReasoningLoop(ModelResponse),
}
impl From<RequestError> for StreamAttemptError {
    fn from(error: RequestError) -> Self {
        Self::Request(error)
    }
}

async fn stream_attempt(
    provider: &dyn LlmProvider,
    ctx: &Context,
    session: &SessionLog,
    turn: u64,
    round: u32,
    messages: &[Message],
    tools: &[ToolDef],
    options: ChatOptions,
    idle: Option<std::time::Duration>,
    first_content: Option<std::time::Duration>,
) -> Result<ModelResponse, StreamAttemptError> {
    if let Some(budget) = &options.request_recovery {
        let state = budget.try_attempt().map_err(|limit| RequestError {
            retryable: true,
            code: Some(atomcode_kernel::provider::REQUEST_RECOVERY_EXHAUSTED_CODE.into()),
            ..RequestError::message(limit.to_string())
        })?;
        tracing::info!(
            turn,
            round,
            attempt = state.attempts,
            max_attempts = state.max_attempts,
            reserved_wait_ms = state.reserved_wait.as_millis() as u64,
            "shared provider attempt started"
        );
    }
    let mut options = options;
    options.rate_limit_retry_owner = atomcode_kernel::provider::RateLimitRetryOwner::Kernel;
    if let Some(requests) = ctx
        .service::<crate::seams::TurnRequestsSvc>()
        .filter(|requests| requests.session == session.id())
    {
        if !requests.admit(turn, round) {
            return Err(RequestError {
                policy_denied: true,
                code: Some("turn_request_budget".into()),
                ..RequestError::message(atomcode_config::i18n::t(
                    atomcode_config::i18n::Msg::TeamMemberBudgetSpent,
                ))
            }
            .into());
        }
    }
    let mut checkpoint = ReplyCheckpointBuffer::new(ctx, session, turn, round);
    let mut stream = provider
        .chat_stream(messages, tools, &options)
        .await
        .map_err(|e| RequestError::from_provider(&e))?;
    let mut out = ModelResponse::default();
    let mut reasoning_block_text = String::new();
    let mut saw_tool_stream = false;
    let mut guard = atomcode_kernel::reasoning_loop::ReasoningLoopDetector::new(
        options.reasoning_loop_guard.clone().unwrap_or_default(),
    );
    // The same switch as the reasoning guard: a host that turned loop
    // detection off gets every reply whole.
    let mut reply_loop = options
        .reasoning_loop_guard
        .as_ref()
        .map_or(true, |guard| guard.enabled)
        .then(super::reply_loop::ReplyLoopDetector::new);
    let mut watchdog = atomcode_capabilities::provider::StreamWatchdog::new(first_content, idle);
    loop {
        let next = tokio::select! {
            result = watchdog.next(&mut stream) => result,
            _ = tokio::time::sleep_until(checkpoint.deadline), if checkpoint.pending() => {
                checkpoint.flush();
                continue;
            }
        };
        let next = match next {
            Ok(next) => next,
            // Silence is not an answer. Retryable, and carrying what already
            // streamed, so recovery can keep it.
            Err(_) => {
                let budget_ms = watchdog.budget().unwrap().as_millis();
                tracing::warn!(
                    phase = watchdog.phase(),
                    budget_ms = budget_ms as u64,
                    silent_ms = watchdog.silent_for().as_millis() as u64,
                    turn,
                    round,
                    saw_tool_stream,
                    text_chars = out.text.chars().count(),
                    reasoning_chars = out.reasoning.chars().count(),
                    "harness content deadline exceeded"
                );
                return Err(RequestError {
                    retryable: !saw_tool_stream,
                    unexecuted_tool_output: saw_tool_stream,
                    // ToolExec is downstream of a successful AgentRequest. No
                    // call from this failed collection attempt was dispatched.
                    tool_dispatch: crate::events::ToolDispatchProof::NotDispatched,
                    code: Some(STREAM_IDLE_CODE.into()),
                    ..RequestError::message(format!(
                        "stream idle timeout ({}): no content for {}ms",
                        watchdog.phase(),
                        budget_ms
                    ))
                }
                .with_partial(out)
                .into());
            }
        };
        let Some(event) = next else { break };
        watchdog.observe(&event);
        if guard.observe(&event) {
            return Err(StreamAttemptError::ReasoningLoop(out));
        }
        checkpoint.observe(&event);
        match event {
            StreamEvent::TextDelta(text) => {
                // Through the one write path like every other fact. A chunk
                // that is appended and not broadcast is in memory and nowhere
                // else: persistence never stores it, so a resumed session has
                // no stream to replay.
                crate::session::commit(
                    ctx,
                    session,
                    SessionEvent::AssistantChunk {
                        turn,
                        round,
                        delta: text.clone(),
                        reasoning: false,
                    },
                );
                ctx.emit::<AssistantChunk>(&Chunk {
                    text: text.clone(),
                    reasoning: false,
                });
                out.text.push_str(&text);
                // A reply printing the same few lines over and over would do
                // so until its output budget runs out, minutes later, and then
                // be asked to continue. Stopped here instead, keeping what it
                // said before it started repeating. Not once a tool call has
                // begun streaming: cutting would leave that call half-written.
                if let Some(cut) = reply_loop
                    .as_mut()
                    .filter(|_| !saw_tool_stream)
                    .and_then(|detector| detector.push(&text))
                {
                    let streamed = out.text.chars().count();
                    out.text.truncate(cut);
                    out.text.truncate(out.text.trim_end().len());
                    tracing::warn!(
                        turn,
                        round,
                        streamed_chars = streamed,
                        kept_chars = out.text.chars().count(),
                        "reply repetition stopped"
                    );
                    crate::session::commit(
                        ctx,
                        session,
                        SessionEvent::Notice {
                            turn,
                            notice: crate::session::NoticeKind::OutputLeftCutOff,
                            detail: atomcode_config::i18n::t(
                                // The turn ends there: a background job's completion
                                // still starts the next one.
                                atomcode_config::i18n::Msg::ReplyLoopStopped,
                            )
                            .into_owned(),
                            retry: None,
                        },
                    );
                    return Ok(out);
                }
            }
            StreamEvent::Reasoning(text) => {
                crate::session::commit(
                    ctx,
                    session,
                    SessionEvent::AssistantChunk {
                        turn,
                        round,
                        delta: text.clone(),
                        reasoning: true,
                    },
                );
                ctx.emit::<AssistantChunk>(&Chunk {
                    text: text.clone(),
                    reasoning: true,
                });
                out.reasoning.push_str(&text);
                reasoning_block_text.push_str(&text);
            }
            StreamEvent::ToolCall(call) => {
                // Complete calls are not a first-token observation. Their
                // fragments, if provided, have already been forwarded.
                saw_tool_stream = true;
                out.tool_calls.push(call);
            }
            StreamEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => {
                saw_tool_stream = true;
                ctx.emit::<crate::events::ToolCallChunk>(&crate::events::ToolChunk {
                    session: session.id().into(),
                    index,
                    id,
                    name,
                    arguments,
                });
            }
            StreamEvent::ReasoningSignature { opaque, provider } => {
                out.reasoning_blocks.push(ReasoningBlock {
                    text: std::mem::take(&mut reasoning_block_text),
                    opaque: Some(opaque),
                    provider: Some(provider),
                });
            }
            StreamEvent::ResponseId(id) => out.provider_response_id = Some(id),
            StreamEvent::ResponseModel(model) => out.provider_model = Some(model),
            StreamEvent::Usage(usage) => out
                .usage
                .get_or_insert_with(Default::default)
                .merge_max(usage),
            // Hand back what was already produced: the tokens were paid for,
            // and a retry that starts from nothing repeats work the model has
            // already done.
            StreamEvent::Error(err) => {
                let mut error = RequestError::from_provider(&err).with_partial(out);
                error.unexecuted_tool_output |= saw_tool_stream;
                error.tool_dispatch = crate::events::ToolDispatchProof::NotDispatched;
                if saw_tool_stream {
                    error.retryable = false;
                }
                return Err(error.into());
            }
            StreamEvent::Done { truncated } => out.truncated = truncated,
            _ => {}
        }
    }
    // A truncated response is not empty even when it looks it: the model was
    // cut off, which is a different situation with a different recovery.
    if out.truncated {
        return Ok(out);
    }

    // A response with neither text nor tool calls cannot advance the turn.
    if out.text.trim().is_empty() && out.tool_calls.is_empty() {
        // Reasoning alone is an answer that stopped short, not a provider that
        // failed: handed on as such, so truncation recovery can ask the model
        // to act on it. Retrying it blind discards the reasoning and repeats it.
        if !out.reasoning.trim().is_empty() || !out.reasoning_blocks.is_empty() {
            out.ended_in_reasoning = true;
            return Ok(out);
        }
        // Nothing at all: a typed failure so a retry policy can decide, rather
        // than silently producing an empty assistant message.
        return Err(RequestError::empty_from(provider.model_name(), &out).into());
    }
    Ok(out)
}

#[async_trait]
impl AgentLoop for PluginAgentLoop {
    async fn drive(&self, agent: &Agent) -> TurnOutcome {
        // The whole turn runs as this agent, so a listener registered at the
        // top of the tree still resolves this agent's log and world.
        crate::agent::as_agent(agent.ctx().clone(), self.drive_as(agent)).await
    }
}

impl PluginAgentLoop {
    #[tracing::instrument(name = "turn_pipeline", level = "debug", skip_all, fields(session_id = agent.session().id()))]
    async fn drive_as(&self, agent: &Agent) -> TurnOutcome {
        // The agent's own context, so anything scoped to this agent — an
        // overridden tool catalog, an agent-local policy — is what resolves.
        let ctx = agent.ctx().clone();
        let session = agent.session();
        let Some(provider) = ctx.service::<LlmSvc>() else {
            return failed("no llm provider");
        };

        // Nothing waking in the inbox: no turn, no log entry, no cost. An
        // injection alone must never open a turn.
        if !agent.inbox().has_waking_input() {
            return TurnOutcome {
                stop: StopReason::Stopped,
                ..Default::default()
            };
        }

        // Opening the turn is what mints its cancellation token. Asking an
        // agent to stop must not outlive the turn it stopped.
        let turn_stop = agent.begin_turn();
        let mut requested_terminals = Vec::new();
        // Stopped before it opened, and what it would have answered went with
        // the stop (`Agent::stand_down`): there is no turn to log.
        if agent.cancelled() && !agent.inbox().has_waking_input() {
            agent.end_turn();
            return TurnOutcome {
                stop: StopReason::Cancelled,
                ..Default::default()
            };
        }
        tracing::debug!(
            phase = "turn_begin",
            process_id = std::process::id(),
            "request preparation timing"
        );
        let turn = session.next_turn();
        self.commit(&session, SessionEvent::TurnStart { turn });
        let mut outcome = TurnOutcome {
            session_id: session.id().to_string(),
            turn,
            ..Default::default()
        };
        let started_at = std::time::Instant::now();
        let mut used_tokens = 0u32;
        let mut step: u32 = 0;
        let mut closing: Option<StopReason> = None;
        let requests = ctx
            .service::<crate::seams::TurnRequestsSvc>()
            .filter(|r| r.session == session.id());

        loop {
            // Claim one message plus whatever context queued alongside it. On
            // later passes this is what folds a mid-turn message into the turn
            // already running instead of making it wait for the next one.
            let mut claimed = if closing.is_some() {
                crate::agent::Claimed::default()
            } else {
                agent.inbox().claim_for_step(step > 0)
            };
            if closing.is_none() && claimed.message.is_none() {
                if let Some(terminal) =
                    agent
                        .inbox()
                        .claim_requested(&mut claimed, step > 0, turn_stop.clone())
                {
                    requested_terminals.push(terminal);
                }
            }
            // The receipt is answered once the turn has kept the message, not
            // here: a stop can still overtake it (below).
            let answering = match (&claimed.receipt, claimed.message.is_some()) {
                (Some(receipt), true) => Some(crate::events::ClaimedInput {
                    agent: agent.id(),
                    receipt: receipt.clone(),
                    turn,
                    steered: step > 0,
                }),
                _ => None,
            };
            let folding = step > 0;
            let taken = claimed
                .message
                .as_ref()
                .map(|text| (text.clone(), claimed.origin.clone()));
            let mut decision = StepDecision {
                session_id: session.id().to_string(),
                cancel: turn_stop.clone(),
                appended: vec![],
                turn,
                step: step + 1,
                message: claimed.message,
                origin: claimed.origin,
                images: claimed.images,
                injections: claimed.injections,
                rejected: None,
                withdrawn: false,
                starts_request_series: step == 0,
            };

            {
                let mut timing = crate::diagnostics::PhaseTiming::start("pre_step");
                decision = self
                    .ctx
                    .waterfall::<PreStep, _>(&mut decision, |d| {
                        let d = d.clone();
                        Box::pin(async move { d })
                    })
                    .await;
                timing.returned();
            }

            // A fold the person's stop overtook. `stand_down` withdrew what was
            // still in the inbox when the stop landed; this one was already out
            // of it, held by `PreStep` (recognising a picture takes seconds).
            // Committed anyway it joined a turn that ends before asking anything
            // — in the conversation, never answered, never handed back. So it is
            // withdrawn like the rest: not logged, its receipt refused, a peer's
            // report kept as a note and its context kept for the next turn.
            //
            // The message that opens a turn is committed even then, so a stop
            // leaves it in the conversation to be taken back — unless a listener
            // gave up on it because of the stop: a hook that never got to say
            // whether these words may go to the model has not said they may.
            let overtaken = (folding || decision.withdrawn) && agent.cancelled();
            if let (Some((text, origin)), true) = (&taken, overtaken) {
                if let Some(input) = &answering {
                    agent.ctx().emit::<crate::events::InputWithdrawn>(input);
                }
                for (context, from) in std::mem::take(&mut decision.injections) {
                    // What the checkout looked like for this input goes with
                    // it: the next one gets an observation of its own.
                    if !atomcode_capabilities::worktree_status::is_start_reminder(&context) {
                        agent.note(context, from);
                    }
                }
                if let Some(peer) = origin.peer_fact(&ctx, false) {
                    agent.note(text.clone(), peer);
                }
                outcome.stop = StopReason::Cancelled;
                break;
            }
            if let Some(input) = &answering {
                agent.ctx().emit::<crate::events::InputClaimed>(input);
            }

            {
                if let Some(reason) = decision.rejected.clone() {
                    // The attempt is a fact even though nothing was sent: a
                    // turn that was refused must be visible in the log.
                    outcome.stop = StopReason::PromptRejected;
                    outcome.error = Some(reason);
                    break;
                }
                if decision.is_empty() && step == 0 {
                    // A first claim rewritten to nothing closes the turn rather
                    // than sending a request with no new input.
                    outcome.stop = StopReason::Stopped;
                    break;
                }
            }

            // Announced once the first input is known, and before anything is
            // committed: a listener that injects context on turn start (memory,
            // a reminder) must land ahead of the message it accompanies.
            if step == 0 {
                self.ctx.emit::<TurnStart>(&TurnStarted {
                    prompt: decision.message.clone().unwrap_or_default(),
                    turn,
                });
                // Whatever that listener queued is claimed now rather than next
                // step, so first-turn context reaches the first request.
                let late = agent.inbox().claim_injections();
                for (text, origin) in late {
                    decision.injections.push((text, origin));
                }
            }

            // Everything the model will see enters the log before the request
            // is assembled — never alongside it.
            for (text, origin) in &decision.injections {
                self.commit(
                    &session,
                    SessionEvent::Injected {
                        turn,
                        text: text.clone(),
                        origin: origin.clone(),
                    },
                );
            }
            // A round answering a nudge the harness wrote may legitimately have
            // nothing to add: the model read the note, did not need a tool, and
            // has already answered the person. An ordinary round with no content
            // is a provider that failed; this one is a turn that is finished.
            let answering_a_nudge =
                matches!(decision.origin, MessageOrigin::Internal) && decision.message.is_some();
            if let Some(text) = &decision.message {
                // The same wake, two provenances. A continuation the harness
                // scheduled is model-visible like anything else and is logged
                // as the harness's, so a replayed transcript never attributes
                // it to the user.
                let event = match decision.origin {
                    MessageOrigin::User => SessionEvent::UserMessage {
                        turn,
                        text: text.clone(),
                        images: decision.images.clone(),
                    },
                    MessageOrigin::Harness => SessionEvent::Injected {
                        turn,
                        text: text.clone(),
                        origin: InjectionOrigin::Continuation,
                    },
                    MessageOrigin::Internal => SessionEvent::Injected {
                        turn,
                        text: text.clone(),
                        origin: InjectionOrigin::InternalNudge,
                    },
                    peer @ (MessageOrigin::Peer(_)
                    | MessageOrigin::TeamMessage { .. }
                    | MessageOrigin::PeerSession(_)) => SessionEvent::Injected {
                        turn,
                        text: text.clone(),
                        origin: peer.peer_fact(&ctx, true).expect("peer message"),
                    },
                };
                self.commit(&session, event);
            }

            for (text, origin) in decision.appended {
                self.commit(&session, SessionEvent::Injected { turn, text, origin });
            }

            step += 1;
            outcome.steps = step;
            outcome.rounds = step;
            self.commit(&session, SessionEvent::StepStart { turn, step });

            if let Some(stop) = closing {
                if let Some(meter) = &requests {
                    meter.allow_closing(turn, step, stop == StopReason::StoppedByPolicy);
                }
                let notice = if stop == StopReason::StoppedByPolicy {
                    "The provider request budget for this member turn was reached. Tools are disabled for this closing request. Summarize verified progress and identify unfinished work.".to_owned()
                } else {
                    format!("The configured round budget has been reached after {} rounds. Tools are disabled for this closing request only; a later user request may resume work. Respond with text only: explain that the round limit was reached, summarize verified progress, list unfinished work and suggest next steps. Do not claim unfinished work is complete.", step - 1)
                };
                self.commit(
                    &session,
                    SessionEvent::Injected {
                        turn,
                        text: notice,
                        origin: InjectionOrigin::InternalNudge,
                    },
                );
            }
            if let Some(dispatch) = ctx.service::<crate::seams::ToolDispatchSvc>() {
                dispatch.prepare_step(&ctx).await;
            }
            let (messages, mut tools) = self.assemble(&session, &ctx);
            let mut options = ChatOptions::default();
            if closing.is_some() {
                tools.clear();
                options.tool_choice = ToolChoice::None;
            }

            if self.verify_log_invariant {
                if let Err(unexplained) =
                    crate::session::assert_model_visible_is_logged(&session, &messages)
                {
                    outcome.stop = StopReason::InvariantViolated;
                    outcome.error = Some(format!(
                        "model-visible content is not in the session log: {}",
                        unexplained.join("; ")
                    ));
                    break;
                }
            }

            self.commit(
                &session,
                SessionEvent::RequestHeader {
                    turn,
                    round: step,
                    model: provider.model_name().to_string(),
                    reason: if decision.starts_request_series {
                        HeaderReason::Series
                    } else {
                        HeaderReason::Append
                    },
                },
            );

            // Race the request against the stop button.
            //
            // Checking `cancelled()` between rounds is not enough: a model
            // answer takes seconds, and a cancel that only lands after it does
            // means a person who pressed stop waits for the whole reply. The
            // events are identical either way — they just arrive late — so this
            // is invisible to an event-stream comparison and was caught by
            // timing a cancel against `atomcode-coding`, which aborts promptly.
            let asked = self.request(
                provider.clone(),
                session.clone(),
                &ctx,
                turn,
                step,
                ModelRequest {
                    messages,
                    tools,
                    options,
                    turn,
                    round: step,
                    answering_a_nudge,
                    omitted_reasoning_rounds: Vec::new(),
                    empty_bad_requests: 0,
                    images: Default::default(),
                },
            );
            let cancel = agent.cancel_token();
            let request_started = std::time::Instant::now();
            let response = match tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    outcome.stop = StopReason::Cancelled;
                    break;
                }
                answered = asked => answered,
            } {
                Ok(response) => response,
                Err(error) if error.empty_response && answering_a_nudge => {
                    // Nothing to add to a note nobody asked for: the turn ends
                    // where it already was.
                    outcome.stop = StopReason::Stopped;
                    break;
                }
                Err(error) => {
                    if error.policy_denied && error.code.as_deref() == Some("turn_request_budget") {
                        outcome.stop = StopReason::StoppedByPolicy;
                        outcome.error = Some(error.message);
                        break;
                    }
                    if error.policy_denied {
                        outcome.stop = StopReason::PolicyDenied;
                        outcome.error = Some(error.message);
                        break;
                    }
                    if let Some(pause) = error.rate_limit_pause.clone() {
                        outcome.provider_error = Some(error.clone());
                        // Not a failure: the turn stops cleanly and says when to
                        // come back.
                        self.commit(&session, SessionEvent::RateLimitPaused { turn, pause });
                        outcome.stop = StopReason::RateLimited;
                        break;
                    }
                    outcome.stop = if matches!(
                        error.code.as_deref(),
                        Some(
                            STREAM_IDLE_CODE
                                | atomcode_kernel::stream::OPEN_TIMEOUT_CODE
                                | crate::events::HOST_DEADLINE_CODE
                        )
                    ) {
                        StopReason::Timeout
                    } else {
                        StopReason::ProviderError
                    };
                    outcome.error = Some(error.to_string());
                    outcome.provider_error = Some(error);
                    break;
                }
            };

            if let Some(usage) = response.usage {
                used_tokens = usage.prompt;
                self.commit(
                    &session,
                    SessionEvent::Usage {
                        turn,
                        round: step,
                        usage,
                    },
                );
            }
            // Nothing to add to an internal note, but the provider's usage is
            // still a paid receipt and must be kept before suppressing the reply.
            if response.ended_in_reasoning && !response.truncated && answering_a_nudge {
                outcome.stop = StopReason::Stopped;
                break;
            }
            let meta = response_meta(
                &session,
                provider.as_ref(),
                &response,
                turn,
                step,
                request_started.elapsed(),
            );
            self.commit(
                &session,
                SessionEvent::AssistantMessage {
                    turn,
                    round: step,
                    text: response.text.clone(),
                    reasoning: response.reasoning.clone(),
                    tool_calls: response.tool_calls.clone(),
                    reasoning_blocks: response.reasoning_blocks.clone(),
                    meta: Some(meta),
                },
            );
            if let Some(text) = response.note_after.clone() {
                self.commit(
                    &session,
                    SessionEvent::Injected {
                        turn,
                        text,
                        origin: InjectionOrigin::Continuation,
                    },
                );
            }
            self.ctx.emit::<AssistantMessage>(&Message::assistant(
                response.text.clone(),
                response.tool_calls.clone(),
            ));
            if !response.text.is_empty() {
                outcome.text = response.text.clone();
            }

            let tool_count = response.tool_calls.len() as u32;
            outcome.tool_calls += tool_count;
            // No calls, nothing to schedule: dispatching an empty batch would
            // make every listener reason about a round that did not happen.
            let mut receipts = crate::result_presentation::Batch::default();
            let results = if closing.is_some() {
                response.tool_calls.into_iter().map(|call| ToolResult {
                    call_id: call.id,
                    content: "Tool not executed: the round budget was reached; this request is text-only.".into(),
                    is_error: true,
                    images: Vec::new(),
                }).collect()
            } else if tool_count == 0 {
                Vec::new()
            } else {
                let calls = response.tool_calls;
                let (results, pending) = crate::result_presentation::Batch::new(&calls)
                    .run(self.execute_batch(&ctx, agent, calls, turn, step))
                    .await;
                receipts = pending;
                results
            };
            // Side effects were already applied concurrently; the log is written
            // in emission order so the transcript matches what the model asked
            // for, not what happened to finish first.
            receipts.check_pairing(&results);
            for result in results {
                let seq = self.commit(
                    &session,
                    SessionEvent::ToolResultLogged {
                        turn,
                        round: step,
                        call_id: result.call_id.clone(),
                        content: result.content.clone(),
                        is_error: result.is_error,
                        images: result.images.clone(),
                    },
                );
                if !agent.cancelled() {
                    if let Some(fact) = receipts.finish(&result, session.id(), turn, seq) {
                        self.commit(&session, fact);
                    }
                }
                self.ctx.emit::<ToolResultEvent>(&result);
            }
            self.commit(
                &session,
                SessionEvent::StepEnd {
                    turn,
                    step,
                    tool_calls: tool_count,
                },
            );

            // Give the runtime a turn of its own before deciding to continue.
            // Cancellation is cooperative, which means someone has to be able
            // to *deliver* it: a round that resolves entirely from memory — a
            // cached response, a replayed fixture, a tool that hits nothing —
            // never yields, so on a single-threaded runtime the task holding
            // the stop button is never scheduled and the turn runs to the end
            // regardless. One yield per round makes the guarantee the loop
            // already claims independent of what the provider happens to do.
            tokio::task::yield_now().await;
            if agent.cancelled() {
                outcome.stop = StopReason::Cancelled;
                break;
            }

            if let Some(stop) = closing.take() {
                outcome.stop = stop;
                break;
            }
            let owes_a_request = tool_count > 0 || response.truncated;
            // Asked on the agent's own context: a delegated agent's budget is a
            // listener on its realm, which the tree cannot see — asked on the
            // tree, a child's round cap never answered. Visibility runs upward,
            // so the tree's own listeners still do.
            let policy_stop = agent
                .ctx()
                .serial::<TurnStopping>(&TurnProgress {
                    turn,
                    rounds: step,
                    tool_calls: outcome.tool_calls,
                    used_tokens,
                    elapsed: started_at.elapsed(),
                    continuing: owes_a_request || agent.inbox().has_steering_input(),
                })
                .await;
            if let Some(stop) = policy_stop {
                if stop == StopReason::MaxRounds && owes_a_request {
                    closing = Some(stop);
                    continue;
                }
                outcome.stop = stop;
                break;
            }
            if requests.as_ref().is_some_and(|r| r.exhausted(turn)) {
                if owes_a_request {
                    closing = Some(StopReason::StoppedByPolicy);
                    continue;
                }
                // Leave newly arrived work in the inbox for a fresh turn.
                outcome.stop = StopReason::Stopped;
                break;
            }

            // The turn continues while anything is owed: tools produced results
            // the model has not seen, someone put more work in the inbox, or
            // the answer was cut off at the output limit and the recovery row
            // has asked the model to resume.
            //
            // Truncation used to end the turn here, which made the
            // `truncation-recovery` row half a feature: it injected the coaching
            // text and nothing ever asked for the rest. The person got half a
            // sentence. That row still owns the *policy* — when it stops
            // nudging it clears the flag, and this condition goes false — so the
            // continuation cap stays in one place.
            if !owes_a_request && !agent.inbox().has_steering_input() {
                outcome.stop = StopReason::Stopped;
                break;
            }

            if self.max_rounds > 0 && step >= self.max_rounds {
                outcome.stop = StopReason::RunawayFuse;
                break;
            }
        }

        if outcome.stop == StopReason::Cancelled && agent.take_interrupted() {
            if let Some(partial) = session.read_events(|events| partial_reply(events, turn)) {
                self.commit(&session, partial);
            }
            self.commit(
                &session,
                SessionEvent::Interrupted {
                    turn,
                    undone: self.undo_cancelled,
                },
            );
        }
        self.ctx.parallel::<TurnFinishing>(&outcome).await;
        self.commit(
            &session,
            SessionEvent::TurnEnd {
                turn,
                stop: outcome.stop,
                error: outcome.error.clone(),
            },
        );
        self.ctx.emit::<TurnEnd>(&outcome);
        // Idle under a fresh token even after a cancel: the turn that was
        // stopping has stopped, and an agent left cancelled between turns is
        // one every later turn ends before its first request.
        agent.end_turn();
        for terminal in requested_terminals {
            let _ = terminal.send(outcome.stop);
        }
        outcome
    }
}

/// What the turn's unfinished step had streamed, as one fact: the chunks of a
/// round that never got its `AssistantMessage`. `None` when nothing arrived.
fn partial_reply(events: &[LoggedEvent], turn: u64) -> Option<SessionEvent> {
    let finished: std::collections::HashSet<u32> = events
        .iter()
        .filter_map(|logged| match &logged.event {
            SessionEvent::AssistantMessage { turn: t, round, .. } if *t == turn => Some(*round),
            _ => None,
        })
        .collect();
    let (mut round, mut text, mut reasoning) = (0, String::new(), String::new());
    for logged in events {
        if let SessionEvent::ReasoningDiscarded { turn: t, round: r } = &logged.event {
            if *t == turn && *r == round && !finished.contains(r) {
                reasoning.clear();
            }
        }
        if let SessionEvent::AssistantChunk {
            turn: t,
            round: r,
            delta,
            reasoning: is_reasoning,
        } = &logged.event
        {
            if *t != turn || finished.contains(r) {
                continue;
            }
            round = *r;
            if *is_reasoning {
                reasoning.push_str(delta);
            } else {
                text.push_str(delta);
            }
        }
    }
    (!text.is_empty() || !reasoning.is_empty()).then_some(SessionEvent::PartialReply {
        turn,
        round,
        text,
        reasoning,
    })
}

/// The stats a stored message carries about the response that produced it.
///
/// `request_id` continues the session's own sequence — one past the highest id
/// any logged response already holds — rather than restarting per process, so a
/// session resumed from a store that kept those ids does not mint duplicates.
pub(super) fn response_meta(
    session: &SessionLog,
    provider: &dyn LlmProvider,
    response: &ModelResponse,
    turn: u64,
    round: u32,
    elapsed: std::time::Duration,
) -> atomcode_kernel::message::MessageMeta {
    let request_id = session.next_request_id();
    let tokens = response.usage.unwrap_or_default();
    let ctx_window = provider.context_window();
    let used_tokens = tokens.prompt;
    atomcode_kernel::message::MessageMeta {
        tokens,
        provider_response_id: response.provider_response_id.clone(),
        provider_model: response.provider_model.clone(),
        elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        ctx_window,
        used_tokens,
        utilization: if ctx_window == 0 {
            0.0
        } else {
            used_tokens as f32 / ctx_window as f32
        },
        round,
        turn_id: turn,
        request_id,
        session_id: Some(session.id().to_string()),
        finish_reason: if !response.tool_calls.is_empty() {
            "tool_calls"
        } else if response.truncated && !response.ended_in_reasoning {
            "length"
        } else {
            "stop"
        }
        .to_string(),
        ..Default::default()
    }
}

fn failed(message: &str) -> TurnOutcome {
    TurnOutcome {
        stop: StopReason::ProviderError,
        error: Some(message.to_string()),
        ..Default::default()
    }
}

/// Append this request's shape to `$ATOMCODE_DUMP_REQUEST`, one JSON line per
/// call. Off unless that variable is set, so nothing changes for anyone else.
///
/// It exists to answer one question the log cannot: **what did the resumed
/// process actually send?** The request is `system prompt + derive_messages`,
/// and both halves are visible here — the second is a pure function of the log,
/// so a resumed request that differs from the live one can only differ because
/// the *log the process holds* differs. The `events`/`max_seq` fields say which
/// log that was; the per-message hashes say what came out of it. Comparing two
/// dumps finds the first message that changed.
///
/// Deliberately a side channel rather than a log fact: it is a debugging
/// instrument, it must not enter the session, and a `build_request_body` that
/// grew a diagnostic would be a wire change.
fn dump_request(session: &SessionLog, messages: &[Message], tools: &[ToolDef]) {
    // The name and the resolution live in `model_source`; this only consumes.
    let Some(path) = crate::model_source::request_dump_path() else {
        return;
    };
    use std::hash::{Hash, Hasher};
    let digest = |s: &str| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.hash(&mut h);
        format!("{:016x}", h.finish())
    };
    let (event_count, max_seq) = session.read_events(|events| {
        (
            events.len(),
            events.iter().map(|e| e.seq).max().unwrap_or(0),
        )
    });
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let mut out = format!(
        "{{\"ts\":{ms},\"session\":{:?},\"events\":{},\"max_seq\":{},\"n_msgs\":{},\"total_chars\":{},\
         \"tool_defs\":{},\"msgs\":[",
        session.id(),
        event_count,
        max_seq,
        messages.len(),
        messages.iter().map(|m| m.text.len()).sum::<usize>(),
        tools.len(),
    );
    for (i, m) in messages.iter().enumerate() {
        let r = m.reasoning.as_deref().unwrap_or("");
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"i\":{i},\"role\":{:?},\"len\":{},\"h\":\"{}\",\"rlen\":{},\"rh\":\"{}\",\"calls\":{}}}",
            format!("{:?}", m.role),
            m.text.len(),
            digest(&m.text),
            r.len(),
            digest(r),
            m.tool_calls.len(),
        ));
    }
    out.push_str("]}\n");

    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let _ = f.write_all(out.as_bytes());
    }
}

pub struct AgentLoopPlugin;

#[async_trait]
impl Plugin for AgentLoopPlugin {
    fn name(&self) -> &'static str {
        "agent-loop"
    }
    fn inject(&self) -> &'static [&'static str] {
        // `system-prompt` and `session-projections` are deliberately absent: a
        // harness without them still runs, it just sends no system message and
        // folds no state. Injecting them would make optional contributors hard
        // dependencies.
        &["llm", "tools"]
    }
    fn uses(&self) -> &'static [&'static str] {
        // Resolved per round, and the turn runs without them: no system message
        // when there is no registry, no folded state when nothing projects, no
        // progress line or question for a tool when no front end drives it.
        &[
            "system-prompt",
            "session-projections",
            "tool-driver",
            "call-review",
            "stream-recovery-progress",
            "tool-args-repair",
        ]
    }
    fn provides(&self) -> &'static [&'static str] {
        &["agent-loop"]
    }
    fn description(&self) -> &'static str {
        "the default turn driver: assemble from the log, request, execute tools, repeat"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: LoopRow = if config.is_null() {
            LoopRow::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let working_dir = row
            .working_dir
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let driver = PluginAgentLoop {
            ctx: ctx.clone(),
            working_dir,
            max_rounds: row.max_rounds,
            verify_log_invariant: row.verify_log_invariant,
            undo_cancelled: row.undo_cancelled,
            stream_first_content: row
                .stream_first_content_ms
                .or(Some(row.stream_idle_ms))
                .filter(|ms| *ms > 0)
                .map(std::time::Duration::from_millis),
            stream_idle: (row.stream_idle_ms > 0)
                .then(|| std::time::Duration::from_millis(row.stream_idle_ms)),
        };
        let _ = ctx
            .provide::<AgentLoopSvc>(Arc::new(driver))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod content_deadline_tests {
    use super::*;
    use std::time::Duration;

    struct TimedProvider(Vec<(u64, StreamEvent)>);
    #[async_trait]
    impl LlmProvider for TimedProvider {
        fn model_name(&self) -> &str {
            "timed"
        }
        async fn chat_stream(
            &self,
            _: &[Message],
            _: &[ToolDef],
            _: &ChatOptions,
        ) -> Result<
            futures::stream::BoxStream<'static, StreamEvent>,
            atomcode_kernel::stream::ProviderError,
        > {
            let events = self.0.clone().into_iter();
            Ok(Box::pin(futures::stream::unfold(
                events,
                |mut events| async move {
                    let (seconds, event) = events.next()?;
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                    Some((event, events))
                },
            )))
        }
    }
    async fn run(provider: &TimedProvider) -> Result<ModelResponse, RequestError> {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let log = SessionLog::new("deadline-test");
        stream_once(
            provider,
            &ctx,
            &log,
            1,
            0,
            &[],
            &[],
            ChatOptions::default(),
            Some(Duration::from_secs(120)),
            Some(Duration::from_secs(600)),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn streamed_progress_is_checkpointed_during_silence_before_a_turn_finishes() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let log = SessionLog::new("crash-test");
        let provider = TimedProvider(vec![
            (0, StreamEvent::TextDelta("已检查文件".into())),
            (60, StreamEvent::TextDelta("later".into())),
        ]);
        let retried = std::sync::atomic::AtomicBool::new(false);
        let request = stream_once(
            &provider,
            &ctx,
            &log,
            1,
            1,
            &[],
            &[],
            ChatOptions::default(),
            Some(Duration::from_secs(120)),
            None,
            &retried,
        );
        tokio::pin!(request);
        tokio::select! {
            result = &mut request => panic!("request ended prematurely: {result:?}"),
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
        assert!(log.events().iter().any(|event| matches!(&event.event,
            SessionEvent::ReplyCheckpoint { text, reset: false, .. } if text == "已检查文件")));
        assert!(
            log.derive_messages().is_empty(),
            "preview data never enters a live request"
        );
        // Dropping the request models a runtime disappearing without TurnEnd.
    }

    /// A reply that keeps printing the same few lines, as a model does that
    /// means to end its reply and cannot.
    fn cycling_reply(lead: &str) -> Vec<(u64, StreamEvent)> {
        let lines = [
            "No tool calls. End.\n\n",
            "Final.\n\n",
            "Producing.\n\n",
            "（等审计完成通知续上后再提交；无独立动作。）\n\n",
            "Done.\n\n",
            "I'll write the minimal line now.\n\n",
            "No tool calls. End turn.\n\n",
        ];
        let mut events = vec![(0, StreamEvent::TextDelta(format!("{lead}\n\n")))];
        events.extend((0..4000).map(|i| {
            (
                0,
                StreamEvent::TextDelta(lines[(i * 5 + i / 7) % lines.len()].into()),
            )
        }));
        events.push((0, StreamEvent::Done { truncated: true }));
        events
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_reply_that_keeps_repeating_itself_is_stopped_and_kept_without_the_repeats() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let log = SessionLog::new("reply-loop");
        let lead = "审计已在后台运行，完成后我会提交修改。";
        let out = stream_once(
            &TimedProvider(cycling_reply(lead)),
            &ctx,
            &log,
            1,
            0,
            &[],
            &[],
            ChatOptions::default(),
            None,
            None,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await
        .expect("a stopped repetition is an answer, not a failure");
        assert_eq!(out.text, lead, "the repeats are not kept");
        assert!(
            !out.truncated,
            "stopped before the output limit, so nothing asks to continue it"
        );
        assert!(log.events().iter().any(|event| matches!(&event.event,
            SessionEvent::Notice { detail, .. } if detail.contains("repeating itself"))));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_host_that_turned_the_loop_guard_off_gets_the_whole_reply() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let log = SessionLog::new("reply-loop-off");
        let options = ChatOptions {
            reasoning_loop_guard: Some(atomcode_kernel::reasoning_loop::ReasoningLoopConfig {
                enabled: false,
                ..Default::default()
            }),
            ..ChatOptions::default()
        };
        let out = stream_once(
            &TimedProvider(cycling_reply("开始。")),
            &ctx,
            &log,
            1,
            0,
            &[],
            &[],
            options,
            None,
            None,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await
        .unwrap();
        assert!(out.truncated, "nothing stopped it before the output limit");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn repetition_after_a_tool_call_began_is_left_to_the_output_limit() {
        let mut events = vec![(
            0,
            StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call-1".into()),
                name: Some("bash".into()),
                arguments: "{".into(),
            },
        )];
        events.extend(cycling_reply("开始。"));
        let out = run(&TimedProvider(events)).await.unwrap();
        assert!(out.truncated, "a half-streamed call is not cut short here");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn first_content_after_two_minutes_is_not_abandoned() {
        let out = run(&TimedProvider(vec![(
            200,
            StreamEvent::TextDelta("late answer".into()),
        )]))
        .await
        .unwrap();
        assert_eq!(out.text, "late answer");
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn metadata_cannot_extend_first_content_forever() {
        let started = tokio::time::Instant::now();
        let error = run(&TimedProvider(vec![
            (
                100,
                StreamEvent::Usage(Default::default())
            );
            10
        ]))
        .await
        .unwrap_err();
        assert_eq!(error.code.as_deref(), Some(STREAM_IDLE_CODE));
        assert_eq!(started.elapsed(), Duration::from_secs(600));
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn idle_silence_is_bounded_and_partial_output_is_kept() {
        let started = tokio::time::Instant::now();
        let error = run(&TimedProvider(vec![
            (1, StreamEvent::TextDelta("saved".into())),
            (100, StreamEvent::Usage(Default::default())),
            (100, StreamEvent::TextDelta("too late".into())),
        ]))
        .await
        .unwrap_err();
        assert_eq!(started.elapsed(), Duration::from_secs(121));
        assert_eq!(error.partial.unwrap().text, "saved");
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_partial_response_keeps_completed_signatures_and_provider_identity() {
        let partial = run(&TimedProvider(vec![
            (0, StreamEvent::ResponseId("partial-id".into())),
            (0, StreamEvent::ResponseModel("actual-model".into())),
            (
                0,
                StreamEvent::ReasoningSignature {
                    opaque: "redacted-signature".into(),
                    provider: "signed-provider".into(),
                },
            ),
            (200, StreamEvent::TextDelta("too late".into())),
        ]))
        .await
        .unwrap_err()
        .partial
        .expect("a redacted signed block is partial content");
        assert!(partial.reasoning.is_empty());
        assert_eq!(partial.reasoning_blocks.len(), 1);
        assert_eq!(
            partial.reasoning_blocks[0].opaque.as_deref(),
            Some("redacted-signature")
        );
        assert_eq!(partial.provider_response_id.as_deref(), Some("partial-id"));
        assert_eq!(partial.provider_model.as_deref(), Some("actual-model"));

        let partial = run(&TimedProvider(vec![
            (0, StreamEvent::Reasoning("completed".into())),
            (
                0,
                StreamEvent::ReasoningSignature {
                    opaque: "signature".into(),
                    provider: "signed-provider".into(),
                },
            ),
            (0, StreamEvent::Reasoning("unfinished".into())),
            (200, StreamEvent::TextDelta("too late".into())),
        ]))
        .await
        .unwrap_err()
        .partial
        .unwrap();
        assert_eq!(partial.reasoning, "completedunfinished");
        assert_eq!(partial.reasoning_blocks.len(), 1);
        assert_eq!(partial.reasoning_blocks[0].text, "completed");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_stalled_tool_fragment_is_not_marked_safe_to_replay() {
        let error = run(&TimedProvider(vec![
            (
                1,
                StreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call".into()),
                    name: Some("write_file".into()),
                    arguments: "{".into(),
                },
            ),
            (200, StreamEvent::TextDelta("too late".into())),
        ]))
        .await
        .unwrap_err();
        assert!(error.unexecuted_tool_output);
        assert_eq!(
            error.tool_dispatch,
            crate::events::ToolDispatchProof::NotDispatched
        );
        assert!(!error.retryable);
        assert!(
            error.partial.is_none(),
            "an incomplete fragment is not a completed response"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn cancelling_a_first_content_wait_does_not_wait_for_its_deadline() {
        let provider = TimedProvider(vec![(500, StreamEvent::TextDelta("late".into()))]);
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(10)) => {},
            _ = run(&provider) => panic!("the response must still be pending"),
        }
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn tool_fragments_are_live_observations_not_prose_or_persisted_facts() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let log = SessionLog::new("tool-observation");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let capture = seen.clone();
        let _listener =
            ctx.on_emit::<crate::events::ToolCallChunk>(move |chunk: &crate::events::ToolChunk| {
                capture.lock().unwrap().push(chunk.clone())
            });
        let provider = TimedProvider(vec![
            (
                60,
                StreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("c".into()),
                    name: Some("read_file".into()),
                    arguments: "{".into(),
                },
            ),
            (
                2,
                StreamEvent::ToolCallDelta {
                    index: 0,
                    id: None,
                    name: None,
                    arguments: "}".into(),
                },
            ),
            (
                0,
                StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                    id: "c".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }),
            ),
        ]);
        let out = stream_once(
            &provider,
            &ctx,
            &log,
            1,
            0,
            &[],
            &[],
            ChatOptions::default(),
            Some(Duration::from_secs(120)),
            Some(Duration::from_secs(600)),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await
        .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            2,
            "the completed call must not duplicate streamed output"
        );
        assert!(seen.iter().all(|c| c.session == "tool-observation"));
        assert_eq!(seen[0].arguments, "{");
        assert_eq!(seen[1].arguments, "}");
        assert!(out.text.is_empty() && out.reasoning.is_empty());
        assert_eq!(out.tool_calls.len(), 1);
        assert!(
            log.events().iter().all(|event| matches!(&event.event,
                SessionEvent::ReplyCheckpoint { text, reasoning, reset: true, .. }
                    if text.is_empty() && reasoning.is_empty())),
            "only an empty attempt boundary may be persisted, never tool argument fragments"
        );
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn completed_only_calls_do_not_invent_a_first_token_observation() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = seen.clone();
        let _listener =
            ctx.on_emit::<crate::events::ToolCallChunk>(move |_: &crate::events::ToolChunk| {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            });
        let provider = TimedProvider(vec![(
            60,
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: "c".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }),
        )]);
        let out = stream_once(
            &provider,
            &ctx,
            &SessionLog::new("nonstreaming"),
            1,
            0,
            &[],
            &[],
            ChatOptions::default(),
            Some(Duration::from_secs(120)),
            Some(Duration::from_secs(600)),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await
        .unwrap();
        assert_eq!(out.tool_calls.len(), 1);
        assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_progressing_response_outlives_its_spent_recovery_wait_allowance() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let budget =
            atomcode_kernel::provider::RequestRecoveryBudget::new(2, Duration::from_secs(1));
        budget.try_attempt().unwrap(); // a failed original OPEN
        budget.reserve_wait(Duration::from_secs(1)).unwrap();
        let options = ChatOptions {
            request_recovery: Some(budget.clone()),
            ..Default::default()
        };
        let provider = TimedProvider(vec![
            (60, StreamEvent::TextDelta("a".into())),
            (240, StreamEvent::TextDelta("b".into())),
            (240, StreamEvent::TextDelta("c".into())),
            (240, StreamEvent::TextDelta("d".into())),
            (0, StreamEvent::Done { truncated: false }),
        ]);
        let began = tokio::time::Instant::now();
        let response = stream_once(
            &provider,
            &app.context(),
            &SessionLog::new("progressing-recovery"),
            1,
            1,
            &[],
            &[],
            options,
            Some(Duration::from_secs(300)),
            Some(Duration::from_secs(600)),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await
        .unwrap();
        assert_eq!(response.text, "abcd");
        assert_eq!(began.elapsed(), Duration::from_secs(780));
        assert_eq!(budget.snapshot().attempts, 2);
    }
    /// Two whole first-content deadlines are the most a request waits for a
    /// service that accepts it and then says nothing.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn repeated_silence_spends_the_request_allowance() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let attempt = |budget: &atomcode_kernel::provider::RequestRecoveryBudget,
                       first: u64,
                       events: Vec<(u64, StreamEvent)>| {
            let options = ChatOptions {
                request_recovery: Some(budget.clone()),
                ..Default::default()
            };
            let context = app.context();
            async move {
                stream_once(
                    &TimedProvider(events),
                    &context,
                    &SessionLog::new("silent"),
                    1,
                    1,
                    &[],
                    &[],
                    options,
                    Some(Duration::from_secs(300)),
                    Some(Duration::from_secs(first)),
                    &std::sync::atomic::AtomicBool::new(false),
                )
                .await
                .unwrap_err()
            }
        };
        let late = || vec![(7200, StreamEvent::TextDelta("late".into()))];
        let new =
            || atomcode_kernel::provider::RequestRecoveryBudget::new(6, Duration::from_secs(300));
        // The default deadline, then a longer configured one: one resend each.
        for first in [600, 1800] {
            let budget = new();
            attempt(&budget, first, late()).await;
            budget.reserve_wait(Duration::from_secs(3)).unwrap();
            attempt(&budget, first, late()).await;
            assert!(budget.reserve_wait(Duration::from_secs(6)).is_err());
        }
        // A short deadline keeps every attempt it had.
        let budget = new();
        for _ in 0..5 {
            attempt(&budget, 30, late()).await;
            budget.reserve_wait(Duration::from_secs(3)).unwrap();
        }
        // A reply that broke off partway is not silence.
        let budget = new();
        let broken = vec![
            (1, StreamEvent::TextDelta("a".into())),
            (7200, StreamEvent::TextDelta("b".into())),
        ];
        attempt(&budget, 600, broken).await;
        assert_eq!(budget.snapshot().silent_wait, Duration::ZERO);
    }
    fn repeating_reasoning() -> Vec<StreamEvent> {
        (0..100)
            .map(|_| {
                StreamEvent::Reasoning(
                    "重新检查这个假设后，又回到完全相同的分析，没有新的事实与进展。".into(),
                )
            })
            .collect()
    }
    async fn guarded(
        provider: &dyn LlmProvider,
        options: ChatOptions,
        retried: &std::sync::atomic::AtomicBool,
    ) -> (Result<ModelResponse, RequestError>, Arc<SessionLog>) {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let log = Arc::new(SessionLog::new("loop-test"));
        let result = stream_once(
            provider,
            &app.context(),
            &log,
            1,
            1,
            &[],
            &[],
            options,
            None,
            None,
            retried,
        )
        .await;
        (result, log)
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn exact_loop_is_discarded_and_resampled_once() {
        let provider = atomcode_kernel::testkit::RecordingProvider::new(vec![
            repeating_reasoning(),
            vec![
                StreamEvent::TextDelta("success".into()),
                StreamEvent::Done { truncated: false },
            ],
        ]);
        let calls = provider.calls();
        let (result, log) = guarded(
            &provider,
            Default::default(),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await;
        let response = result.unwrap();
        assert_eq!(response.text, "success");
        assert!(response.reasoning.is_empty());
        assert_eq!(calls.lock().unwrap().len(), 2);
        assert_eq!(
            log.events()
                .iter()
                .filter(|e| matches!(e.event, SessionEvent::ReasoningDiscarded { .. }))
                .count(),
            1
        );
        assert!(
            log.derive_messages().is_empty(),
            "a failed response is never model-visible"
        );
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn member_resampling_uses_the_same_turn_allowance() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let log = SessionLog::new("member");
        let meter = Arc::new(crate::seams::TurnRequests::new(log.id().into(), 1));
        let ctx = app.context();
        let _held = ctx
            .provide::<crate::seams::TurnRequestsSvc>(meter.clone())
            .unwrap();
        let provider =
            atomcode_kernel::testkit::RecordingProvider::new(vec![repeating_reasoning()]);
        let calls = provider.calls();
        let outcome = stream_once(
            &provider,
            &ctx,
            &log,
            1,
            1,
            &[],
            &[],
            ChatOptions::default(),
            None,
            None,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await;
        assert_eq!(
            outcome.unwrap_err().code.as_deref(),
            Some("turn_request_budget")
        );
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(meter.count(1), 1);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn loop_exhaustion_is_not_generic_partial_recovery() {
        let provider = atomcode_kernel::testkit::RecordingProvider::new(vec![
            repeating_reasoning(),
            repeating_reasoning(),
        ]);
        let calls = provider.calls();
        let (result, log) = guarded(
            &provider,
            Default::default(),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await;
        let error = result.unwrap_err();
        assert!(!error.retryable && error.partial.is_none() && !error.empty_response);
        assert_eq!(
            error.code.as_deref(),
            Some(atomcode_kernel::reasoning_loop::REASONING_LOOP_CODE)
        );
        assert_eq!(calls.lock().unwrap().len(), 2);
        assert_eq!(
            log.events()
                .iter()
                .filter(|e| matches!(e.event, SessionEvent::ReasoningDiscarded { .. }))
                .count(),
            2
        );
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn resampling_obeys_the_shared_provider_attempt_limit() {
        let provider =
            atomcode_kernel::testkit::RecordingProvider::new(vec![repeating_reasoning()]);
        let budget =
            atomcode_kernel::provider::RequestRecoveryBudget::new(1, Duration::from_secs(10));
        let (result, _) = guarded(
            &provider,
            ChatOptions {
                request_recovery: Some(budget.clone()),
                ..Default::default()
            },
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await;
        assert_eq!(
            result.unwrap_err().code.as_deref(),
            Some(atomcode_kernel::provider::REQUEST_RECOVERY_EXHAUSTED_CODE)
        );
        assert_eq!(budget.snapshot().attempts, 1);
        assert_eq!(provider.calls().lock().unwrap().len(), 1);
    }
    #[test]
    fn cancellation_never_revives_discarded_reasoning_as_a_partial_reply() {
        let log = SessionLog::new("discard-cancel");
        log.append(SessionEvent::AssistantChunk {
            turn: 1,
            round: 1,
            delta: "bad loop".into(),
            reasoning: true,
        });
        log.append(SessionEvent::ReasoningDiscarded { turn: 1, round: 1 });
        assert!(partial_reply(&log.events(), 1).is_none());
        log.append(SessionEvent::AssistantChunk {
            turn: 1,
            round: 1,
            delta: "fresh unfinished reasoning".into(),
            reasoning: true,
        });
        match partial_reply(&log.events(), 1).unwrap() {
            SessionEvent::PartialReply { reasoning, .. } => {
                assert_eq!(reasoning, "fresh unfinished reasoning")
            }
            _ => panic!("expected partial reply"),
        }
    }

    /// A round's chunks leave memory once its message is in, yet a later round
    /// cut off mid-stream still has every chunk it needs to become the
    /// `PartialReply` a cancel commits — that is decided before `TurnEnd`.
    #[test]
    fn a_cancel_after_settled_rounds_still_finds_its_partial_reply() {
        let log = SessionLog::new("settled-then-cancelled");
        log.append(SessionEvent::TurnStart { turn: 1 });
        for word in ["读", "文件"] {
            log.append(SessionEvent::AssistantChunk {
                turn: 1,
                round: 1,
                delta: word.into(),
                reasoning: false,
            });
        }
        log.append(SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: "读文件".into(),
            reasoning: String::new(),
            tool_calls: vec![],
            reasoning_blocks: vec![],
            meta: None,
        });
        for word in ["改到", "一半"] {
            log.append(SessionEvent::AssistantChunk {
                turn: 1,
                round: 2,
                delta: word.into(),
                reasoning: false,
            });
        }

        assert!(
            log.events()
                .iter()
                .all(|e| !matches!(e.event, SessionEvent::AssistantChunk { round: 1, .. })),
            "the settled round keeps no chunks"
        );
        match partial_reply(&log.events(), 1).unwrap() {
            SessionEvent::PartialReply { text, .. } => assert_eq!(text, "改到一半"),
            other => panic!("expected partial reply, got {other:?}"),
        }

        log.append(SessionEvent::TurnEnd {
            turn: 1,
            stop: StopReason::Cancelled,
            error: None,
        });
        assert!(log.events().iter().all(|e| !e.event.is_transient()));
    }
}
