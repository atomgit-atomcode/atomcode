//! The driver-protocol front end: this harness, behind the handle AtomCode's
//! shipped UIs already speak.
//!
//! `atomcode-tuix`, the daemon and the WebUI all drive an agent through one
//! channel pair — [`AgentCommand`] in, [`AgentEvent`] out. That pair is a
//! *protocol*, not an implementation: nothing in it says who runs the turn. So
//! it is a front end like any other, filling the `ui` slot, differing only in
//! that the thing on the other end is a program which already knows how to
//! render a conversation.
//!
//! # It is a projection, not a wrapper
//!
//! The harness stays the source of truth. It runs its own loop, writes its own
//! log, and decides approvals through its own seams; this row reads those facts
//! and says them in another vocabulary. The two directions share nothing:
//!
//! ```text
//!   session log ──(fold)──> AgentEvent  ──> the driver
//!   the driver  ──────────> AgentCommand ──> inbox / cancel / compaction
//! ```
//!
//! Which is why the outward half is a fold over committed events rather than a
//! set of calls sprinkled through the loop: a replayed session and a live one
//! produce the same screen, because they are the same events.
//!
//! # One conversation
//!
//! Every listener above a delegating agent sees the child's facts too — that is
//! what one-way realm visibility means. A driver rendering one conversation
//! must not receive two, so the fold is filtered to the log this handle speaks
//! for. The subagent's transcript stays where it belongs: in the subagent.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use atomcode_capabilities::tools::approval::{ApprovalRequest, PermissionDecision, APPROVAL_KIND};
use atomcode_capabilities::tools::request_user_input::{
    UserInputMode, UserInputOption, UserInputRequest, UserInputResponse, REQUEST_USER_INPUT_KIND,
};
use atomcode_kernel::agent::AgentHandle;
use atomcode_kernel::event::{AgentCommand, AgentEvent, RequestId, ToolBatchCall};
use atomcode_kernel::message::{CompactTrigger, Message, MessageMeta, SessionSnapshot};
use atomcode_kernel::tool::{RiskLevel, Tool};
use atomcode_plexus::{Context, Plugin};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::agent::{Agent, MessageOrigin};
use crate::events::{AgentInfo, InboxInserted, SessionEventCommitted};
use crate::seams::{
    AgentHandleSource, AgentHandleSvc, AgentLoopSvc, AgentsSvc, ApprovalPolicy, CompactionSvc,
    Decision, LlmSvc, SessionSvc, ToolBox, ToolsSvc, UiSvc, UserInterface, UserQuestions,
    UserQuestionsSvc,
};
use crate::session::{Committed, SessionEvent};

// ---- outward: session facts, as a driver's events -----------------------

/// A tool batch the last assistant message opened.
struct OpenBatch {
    id: String,
    total: usize,
    ok: usize,
    started: Instant,
}

/// The fold that turns committed facts into driver events.
///
/// Stateful, because two of the driver's events describe a *span* rather than a
/// moment: a batch opens when an assistant message asks for several calls and
/// closes when the step that ran them ends. Everything else is a straight
/// rename.
struct Projector {
    terminal_error: Option<(u64, crate::events::RequestError)>,
    /// Resolved live, so a tool mounted mid-session is classified correctly.
    tools: Option<Arc<ToolBox>>,
    ctx_window: u32,
    batch: Option<OpenBatch>,
    last_prompt_tokens: u32,
    /// Whether this turn has already asked the model something. What opened
    /// the turn arrives before that; anything the person says after it was
    /// folded into a turn already running, which is steering.
    stepped_this_turn: bool,
    /// The round now running answers a nudge the harness wrote. What the model
    /// says back is not shown: it is answering a note the person never sent. What
    /// it DOES still is — the calls it makes and their results project as always.
    internal_round: crate::session::InternalRound,
    /// The last round a `Usage` was reported for. A round the provider reported
    /// no usage for is still a round, and a driver counting rounds by `Usage`
    /// must hear of it.
    usage_round: Option<(u64, u32)>,
    /// A `/compact` is committing its own compaction, and reports it itself —
    /// with the trigger it had, the numbers it measured and the snapshot. The
    /// fold's generic report of the same commit would be a second, auto-labelled
    /// one.
    manual_compaction: Arc<std::sync::atomic::AtomicBool>,
    /// A compaction that calls a model was reported started and has not been
    /// reported finished. A driver holds work back while one is running, so a
    /// start is always closed — by the compaction's own facts, or, if it
    /// committed none, by the first thing that happens next.
    compacting: Option<CompactTrigger>,
    /// The conversation the facts belong to, for measuring what a compaction
    /// changed. The facts alone cannot say: a cut names a boundary, not a size.
    /// `None` for a replay, which reports no sizes.
    log: Option<Arc<crate::session::SessionLog>>,
    /// The arguments the model asked for, by call id, from the assistant message
    /// that proposed them.
    ///
    /// `SessionEvent::ToolStarted` records the call as the tool receives it; the
    /// coding product strips its display-only `intent` argument before any gate
    /// or the tool reads it. The transcript a person reads is built from
    /// `AssistantMessage.tool_calls`, so a live row and a reloaded one must draw
    /// the same call: the projection restores the model's own bytes onto the
    /// driver-facing `ToolStarted` unless the actual Bash command changed.
    asked_arguments: HashMap<String, String>,
}

struct TerminalMetadata {
    session: String,
    projector: Arc<Mutex<Projector>>,
}
#[async_trait]
impl atomcode_plexus::Listener<crate::events::TurnFinishing> for TerminalMetadata {
    async fn call(&self, outcome: &crate::seams::TurnOutcome) -> Option<()> {
        if outcome.session_id == self.session {
            self.projector
                .lock()
                .expect("projector poisoned")
                .terminal_error = outcome.provider_error.clone().map(|e| (outcome.turn, e));
        }
        None
    }
}

fn measure_compaction_context(messages: &[Message]) -> (usize, usize) {
    (
        messages.len(),
        messages.iter().map(Message::compaction_size).sum(),
    )
}

impl Projector {
    /// Message counts and estimated context sizes before and after the
    /// compaction fact at `seq`. Zeros when there is no log to measure.
    fn measure(&self, seq: crate::session::SeqNo) -> (usize, usize, usize, usize) {
        let Some(log) = self.log.as_ref() else {
            return (0, 0, 0, 0);
        };
        let events = log.events();
        let before: Vec<_> = events.iter().filter(|e| e.seq < seq).cloned().collect();
        let after: Vec<_> = events.iter().filter(|e| e.seq <= seq).cloned().collect();
        let (count_before, bytes_before) =
            measure_compaction_context(&crate::session::derive_messages(&before));
        let (count_after, bytes_after) =
            measure_compaction_context(&crate::session::derive_messages(&after));
        (count_before, bytes_before, count_after, bytes_after)
    }

    // `mounted()` lived here: a guess at whether a named tool would actually
    // dispatch, so an unmounted one was not announced as started. The guess is
    // gone because the question is now answered rather than predicted —
    // `SessionEvent::ToolStarted` is committed past the catalog lookup, so a
    // tool nobody mounted commits nothing and there is nothing to suppress.

    fn parallel_safe(&self, name: &str, arguments: &str) -> bool {
        self.tools
            .as_ref()
            .and_then(|t| t.get(name))
            .map(|t: Arc<dyn Tool>| t.parallel_safe(arguments))
            // Unknown tool: it is about to fail anyway, and claiming a call the
            // catalog does not have is parallel-safe would be a guess about
            // side effects nobody can back up.
            .unwrap_or(false)
    }

    fn project(&mut self, event: &SessionEvent) -> Vec<AgentEvent> {
        self.project_at(0, event)
    }

    /// [`project`](Self::project), for a fact whose sequence number is known.
    fn project_at(&mut self, seq: crate::session::SeqNo, event: &SessionEvent) -> Vec<AgentEvent> {
        let closes = matches!(
            event,
            SessionEvent::Compacted { .. } | SessionEvent::MessagesRewritten { .. }
        );
        let mut out = Vec::new();
        if !closes {
            if let Some(trigger) = self.compacting.take() {
                out.push(AgentEvent::Compacted {
                    diagnostic: None,
                    trigger,
                    epoch: 0,
                    removed: 0,
                    bytes_before: 0,
                    bytes_after: 0,
                    committed: false,
                    snapshot: None,
                });
            }
        }
        out.extend(self.project_fact(seq, event));
        out
    }

    fn project_fact(
        &mut self,
        seq: crate::session::SeqNo,
        event: &SessionEvent,
    ) -> Vec<AgentEvent> {
        self.internal_round.observe(event);
        match event {
            SessionEvent::ReasoningDiscarded { .. } => vec![AgentEvent::ReasoningDiscarded],
            SessionEvent::TurnStart { turn } => {
                self.terminal_error = None;
                self.stepped_this_turn = false;
                vec![AgentEvent::TurnStarted { turn: Some(*turn) }]
            }

            SessionEvent::AssistantChunk {
                turn, round, delta, reasoning,
            } => {
                // Suppress the verification reply, not the closing answer
                // requested by an in-step budget notice.
                if self.internal_round.origin(*turn, *round).is_some() {
                    Vec::new()
                } else if *reasoning {
                    vec![AgentEvent::Reasoning(delta.clone())]
                } else {
                    vec![AgentEvent::TextDelta(delta.clone())]
                }
            }

            // The assistant message is committed before its tools run, so the
            // started events land ahead of every result — the ordering a
            // grouped UI block depends on.
            SessionEvent::AssistantMessage {
                turn,
                round,
                tool_calls,
                ..
            } => {
                let mut out = Vec::new();
                // What the model asked for is what a screen draws; a call whose
                // tool receives a stripped copy still says its reason here.
                self.asked_arguments = tool_calls
                    .iter()
                    .map(|call| (call.id.clone(), call.arguments.clone()))
                    .collect();
                // The provider said nothing about tokens this round. The round
                // happened all the same: report it, with what is known — no
                // counts, and the context as last measured.
                if self.usage_round != Some((*turn, *round)) {
                    self.usage_round = Some((*turn, *round));
                    out.push(AgentEvent::Usage(MessageMeta {
                        ctx_window: self.ctx_window,
                        used_tokens: self.last_prompt_tokens,
                        utilization: if self.ctx_window == 0 {
                            0.0
                        } else {
                            self.last_prompt_tokens as f32 / self.ctx_window as f32
                        },
                        round: *round,
                        turn_id: *turn,
                        request_id: *round as u64,
                        ..Default::default()
                    }));
                }
                if tool_calls.len() >= 2 {
                    let id = format!("batch-{turn}-{round}");
                    out.push(AgentEvent::ToolBatchStarted {
                        batch_id: id.clone(),
                        calls: tool_calls
                            .iter()
                            .map(|c| ToolBatchCall {
                                id: c.id.clone(),
                                name: c.name.clone(),
                                arguments: c.arguments.clone(),
                                parallel_safe: self.parallel_safe(&c.name, &c.arguments),
                            })
                            .collect(),
                    });
                    self.batch = Some(OpenBatch {
                        id,
                        total: tool_calls.len(),
                        ok: 0,
                        started: Instant::now(),
                    });
                }
                // No `ToolStarted` here. This fact says the model ASKED, and
                // it is committed before approval, plan mode, the workspace
                // gates or a user's hook have had a say — so announcing a start
                // from it showed every refused call as one that began and
                // instantly failed, and showed a write as under way before the
                // person was asked to allow it. `SessionEvent::ToolStarted`,
                // committed where the call actually runs, is the fact for that.
                out
            }

            SessionEvent::ToolStarted { call, .. } => {
                let mut call = call.clone();
                if let Some(arguments) = self.asked_arguments.remove(&call.id) {
                    if !crate::exec::bash_command_changed(&arguments, &call) {
                        call.arguments = arguments;
                    }
                }
                vec![AgentEvent::ToolStarted { call }]
            }

            SessionEvent::ToolResultLogged {
                call_id,
                content,
                is_error,
                images,
                ..
            } => {
                if let Some(batch) = self.batch.as_mut() {
                    if !*is_error {
                        batch.ok += 1;
                    }
                }
                vec![AgentEvent::ToolResult {
                    result: atomcode_kernel::tool::ToolResult {
                        call_id: call_id.clone(),
                        content: content.clone(),
                        is_error: *is_error,
                        images: images.clone(),
                    },
                }]
            }

            SessionEvent::StepEnd { .. } => {
                match self.batch.take() {
                    Some(batch) => vec![AgentEvent::ToolBatchCompleted {
                        batch_id: batch.id,
                        ok: batch.ok,
                        total: batch.total,
                        elapsed_ms: batch.started.elapsed().as_millis() as u64,
                    }],
                    None => Vec::new(),
                }
            }

            SessionEvent::Usage { turn, round, usage } => {
                // Zero is a provider that left the figure out: the context is as
                // last measured, as in a round without a report.
                if usage.prompt > 0 {
                    self.last_prompt_tokens = usage.prompt;
                }
                self.usage_round = Some((*turn, *round));
                vec![AgentEvent::Usage(MessageMeta {
                    tokens: *usage,
                    ctx_window: self.ctx_window,
                    used_tokens: self.last_prompt_tokens,
                    utilization: if self.ctx_window == 0 {
                        0.0
                    } else {
                        self.last_prompt_tokens as f32 / self.ctx_window as f32
                    },
                    round: *round,
                    turn_id: *turn,
                    request_id: *round as u64,
                    ..Default::default()
                })]
            }
            SessionEvent::Compacted { .. } | SessionEvent::MessagesRewritten { .. }
                if self
                    .manual_compaction
                    .load(std::sync::atomic::Ordering::SeqCst) =>
            {
                self.compacting = None;
                Vec::new()
            }
            // Pressure or an overflow compacted: a fold, or tool output shown
            // shorter in place. Reported as the kernel reported both.
            SessionEvent::Compacted { .. } | SessionEvent::MessagesRewritten { .. } => {
                let trigger = self.compacting.take().unwrap_or(CompactTrigger::Auto {
                    utilization: if self.ctx_window == 0 {
                        0.0
                    } else {
                        self.last_prompt_tokens as f32 / self.ctx_window as f32
                    },
                });
                let (count_before, bytes_before, count_after, bytes_after) = self.measure(seq);
                vec![AgentEvent::Compacted {
                    diagnostic: None,
                    trigger,
                    epoch: 0,
                    removed: count_before.saturating_sub(count_after),
                    bytes_before,
                    bytes_after,
                    committed: true,
                    snapshot: None,
                }]
            }

            // Advisory: the turn continues. A driver renders it as a note, not
            // as a failure — a rate-limit wait is not an error.
            // Typed, not flattened. The protocol has a dedicated event for each
            // of these and a driver renders them differently — a rate limit
            // wants a countdown, a retry wants an attempt counter. Sending them
            // all as `Warning(String)` hands the driver prose to parse, and
            // parsing prose is how a UI ends up wrong in a language nobody
            // tested.
            SessionEvent::Notice {
                notice,
                detail,
                retry,
                ..
            } => {
                // Shrinking the history to fit is the harness's own work: it is
                // on record, and no driver has anything to do about it.
                if matches!(notice, crate::session::NoticeKind::OverflowCompacted) {
                    return Vec::new();
                }
                vec![match notice {
                    crate::session::NoticeKind::RateLimited => AgentEvent::RateLimited {
                        reset_at_display: detail.clone(),
                        reset_label: detail.clone(),
                        secs_until_reset: retry.as_ref().map(|retry| retry.backoff_secs),
                        auto_resuming: true,
                        server_message: Some(detail.clone()),
                    },
                    // `reason` is the provider's own error; the numbers are the
                    // numbers. A log from before they were kept apart has a
                    // finished English sentence and no numbers — shown as it
                    // was written rather than wrapped in a second "retrying".
                    crate::session::NoticeKind::ProviderRetry => match retry {
                        Some(retry) => AgentEvent::ProviderRetry {
                            attempt: retry.attempt,
                            max_attempts: retry.max_attempts,
                            backoff_secs: retry.backoff_secs,
                            reason: detail.clone(),
                        },
                        None => AgentEvent::Warning(detail.clone()),
                    },
                    crate::session::NoticeKind::StreamRecovered => AgentEvent::StreamRecovery {
                        attempt: 0,
                        max_attempts: 0,
                        recovered: true,
                    },
                    crate::session::NoticeKind::OutputTruncated => match retry {
                        Some(retry) => AgentEvent::OutputTruncationRecovery {
                            attempt: retry.attempt,
                            max_attempts: retry.max_attempts,
                            reason: Some(detail.clone()),
                        },
                        None => AgentEvent::Warning(detail.clone()),
                    },
                    // A warning in the kernel protocol too: nothing is being
                    // recovered, the person is being told to ask for the rest.
                    crate::session::NoticeKind::OutputLeftCutOff => {
                        AgentEvent::Warning(detail.clone())
                    }
                    // A summary is being written and the request waits on it. The
                    // start a driver shows a spinner for; the compaction's own
                    // facts close it.
                    crate::session::NoticeKind::Compacting => {
                        let trigger = CompactTrigger::Auto {
                            utilization: if self.ctx_window == 0 {
                                0.0
                            } else {
                                self.last_prompt_tokens as f32 / self.ctx_window as f32
                            },
                        };
                        self.compacting = Some(trigger.clone());
                        AgentEvent::CompactionStarted { trigger }
                    }
                    crate::session::NoticeKind::OverflowCompacted
                    | crate::session::NoticeKind::CompactionDegraded
                    | crate::session::NoticeKind::ConfigSkipped
                    | crate::session::NoticeKind::MemberNotRestored
                    | crate::session::NoticeKind::SessionInterrupted
                    | crate::session::NoticeKind::ResumedContextHeavy => {
                        AgentEvent::Warning(detail.clone())
                    }
                }]
            }

            SessionEvent::RateLimitPaused { pause, .. } => vec![AgentEvent::RateLimited {
                reset_at_display: pause.reset_at_display.clone(),
                reset_label: pause.reset_label.clone(),
                secs_until_reset: pause.secs_until_reset,
                auto_resuming: false,
                server_message: pause.server_message.clone(),
            }],
            SessionEvent::PolicyIntervention { intervention, .. } => {
                vec![AgentEvent::PolicyIntervention {
                    intervention: intervention.clone(),
                }]
            }

            SessionEvent::TurnEnd { turn, stop, error } => {
                let mut out = Vec::new();
                let metadata = self.terminal_error.take()
                    .filter(|(id, failure)| id == turn && (error.as_deref() == Some(failure.message.as_str()) || (*stop == crate::seams::StopReason::RateLimited && error.is_none())))
                    .map(|(_, failure)| failure);
                if let Some(message) = error {
                    out.push(AgentEvent::Error {
                        message: message.clone(),
                        http_status: metadata.as_ref().and_then(|e| e.http_status),
                        code: metadata.as_ref().and_then(|e| e.code.clone()),
                        retryable: metadata.as_ref().map(|e| e.retryable),
                        // 这就是那次收尾的错误(`TurnEnd::error` 的同一句话):画了回合
                        // 结尾的前端不必再画这一条,否则同一段文字会出现两次。
                        retry_after_secs: metadata.as_ref().and_then(|e| e.retry_after.map(|d| d.as_secs())),
                        ends_turn: true,
                    });
                }
                if matches!(stop, crate::seams::StopReason::Cancelled) {
                    out.push(AgentEvent::Cancelled);
                }
                out.push(AgentEvent::TurnComplete {
                    provider_failure: metadata.map(|e| atomcode_kernel::event::ProviderFailure {
                        retryable: e.retryable, http_status: e.http_status, code: e.code,
                        retry_after_secs: e.retry_after.map(|d| d.as_secs()),
                    }),
                    turn: Some(*turn),
                    reason: *stop,
                });
                out
            }

            // Deliberately silent. A user message is what the driver just sent,
            // an injection is context the kernel protocol also hides from
            // user-facing projections, and step/request boundaries are the
            // harness's own bookkeeping.
            //
            // Listed rather than swept up by a wildcard: a new fact should not
            // be able to become invisible to every driver by default. Adding
            // one stops compiling here until someone decides what it looks
            // like on a screen.
            // A user message that arrives once the turn has already asked the
            // model something is steering: the person typed while the model was
            // answering and the loop folded it in. The behaviour was already
            // right — one turn, not two — but the driver was never told, so a UI
            // could not say "your message was folded into this turn".
            //
            // The test is the step, not the count. "The first user message of a
            // turn is what the driver just sent" holds only for a turn a user
            // message opened; a turn opened by the HARNESS — a `/goal` round's
            // continuation, a `/loop` wake — takes the person's first word
            // mid-flight, and calling that one the opener left every driver
            // silent about a fold it could see in the log. The opener is
            // committed before this turn's first `StepStart`; a fold lands
            // between one step and the next.
            SessionEvent::UserMessage { turn, text, images } => {
                if !self.stepped_this_turn {
                    Vec::new()
                } else {
                    vec![AgentEvent::Steered {
                        turn: Some(*turn),
                        count: 1,
                        inputs: vec![atomcode_kernel::event::SteeredInput {
                            text: text.clone(),
                            images: images.clone(),
                        }],
                    }]
                }
            }
            // Model-visible context the person did not type. Dropping it here
            // was the bug this variant exists to fix: the fact reached the log
            // and the model's request and stopped, so a team member's report was
            // invisible to the person it was being reported to.
            SessionEvent::Injected { text, origin, .. } => {
                // The person's compact `/skill …` message is the presentation;
                // the expanded body remains in the log for the model and resume.
                if matches!(origin, crate::session::InjectionOrigin::Skill { .. }) {
                    return Vec::new();
                }
                use crate::session::InjectionOrigin as In;
                use atomcode_kernel::event::ContextSource as Out;
                vec![AgentEvent::ContextAdded {
                    text: text.clone(),
                    source: match origin {
                        In::Peer { from, .. } => Out::Peer { from: from.clone() },
                        In::Memory => Out::Memory,
                        In::Reminder | In::Extension { .. } => Out::Reminder,
                        In::Skill { .. } => unreachable!("handled above"),
                        In::Continuation => Out::Continuation,
                        In::InternalNudge => Out::Continuation,
                        In::CompactionSummary => Out::CompactionSummary,
                        In::PersonToMember { member } => Out::PersonToMember {
                            member: member.clone(),
                        },
                        In::TeamNote { member } => Out::TeamNote {
                            member: member.clone(),
                        },
                    },
                }]
            }

            SessionEvent::StepStart { turn, step } => {
                self.stepped_this_turn = true;
                if let Some(origin) = self.internal_round.origin(*turn, *step) {
                    return vec![AgentEvent::InternalContinuation { origin: origin.into() }];
                }
                Vec::new()
            }

            SessionEvent::RequestHeader { .. }
            | SessionEvent::Titled { .. }
            // The ladder that stubbed says so itself, as a notice; the fact is
            // for the log and the next request, not for the screen.
            | SessionEvent::ToolResultsStubbed { .. }
            // A question was put, and answered: a card in the log, drawn by the
            // front end that asked for it out of the same fold as every other
            // block. The kernel protocol has no vocabulary for a question, and
            // the answer the model sees travels its own way — as the tool's
            // result.
            | SessionEvent::Asked { .. }
            | SessionEvent::Answered { .. }
            // The driver already knows: it sent the cancel, and the turn's end
            // says `Cancelled`. What changed is the model's view, which is the
            // log's business.
            | SessionEvent::Interrupted { .. } => Vec::new(),
            // `SessionEvent` is the kernel's and `non_exhaustive` (`docs/adr/0024`
            // §6), so this match can no longer refuse to compile when a fact is
            // added. The list above stays explicit on purpose: every fact the
            // harness knows is decided here, by name. A fact added later is
            // silent until someone adds it to the list.
            _ => Vec::new(),
        }
    }
}

// ---- inward: asking the driver ------------------------------------------

/// Questions waiting on an answer: who asked (the asking agent's session) and
/// where the answer goes.
type Pending = HashMap<RequestId, (Option<String>, oneshot::Sender<Value>)>;

/// The half that asks. Fills both the `approval` and `user-questions` seams,
/// because a driver that can render a prompt can answer either.
struct Asker {
    /// The row's own realm. Held for the one thing the asking half does that is
    /// not a round-trip: writing the question and its answer into the session's
    /// log, so a driver that was not attached when it happened can still find
    /// out what was decided.
    ctx: Context,
    /// Dropped on shutdown. The asker outlives the pump — it is a service in
    /// the tree — so a sender it held forever would keep the event channel
    /// open forever, and a driver reading to the end would never reach one.
    events: Mutex<Option<mpsc::UnboundedSender<AgentEvent>>>,
    /// Every question still waiting, with the session of the agent that asked
    /// it: cancelling one agent refuses its questions and nobody else's
    /// (`docs/adr/0023` §6).
    pending: Mutex<Pending>,
    next_id: AtomicU64,
    /// Calls the driver said to stop asking about, as `{tool}::{scope}`.
    ///
    /// The SCOPE, not the exact argument bytes. "Always allow" is a statement
    /// about a set of calls, and which set is the gate's to decide — that is
    /// what [`Tool::always_grant_scope`] is for: a write grants its directory, a
    /// bash command grants that command, a tool with nothing to say grants
    /// itself tool-wide. Keying on the bytes quietly narrowed every one of those
    /// to "this one call", so a person who answered "always allow writes here"
    /// was asked again about the very next file in the same directory.
    ///
    /// Same key shape as `policy_rows::AskingPolicy`, deliberately: two
    /// implementations of one seam that remember different things are two
    /// different products.
    granted: Mutex<HashSet<String>>,
    timeout: Duration,
}

impl Asker {
    fn new(ctx: Context, events: mpsc::UnboundedSender<AgentEvent>, timeout: Duration) -> Self {
        Self {
            ctx,
            events: Mutex::new(Some(events)),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            granted: Mutex::new(HashSet::new()),
            timeout,
        }
    }

    /// Send the driver an event outside any round trip, while it is connected.
    fn emit(&self, event: AgentEvent) {
        if let Some(events) = self.events.lock().expect("events poisoned").as_ref() {
            let _ = events.send(event);
        }
    }

    /// Deliver an answer. `false` means nobody was waiting for it.
    fn answer(&self, id: RequestId, value: Value) -> bool {
        let waiting = self.pending.lock().expect("pending poisoned").remove(&id);
        match waiting {
            Some((_, tx)) => tx.send(value).is_ok(),
            None => false,
        }
    }

    /// Shut the asking half down: no more questions, and every one still
    /// waiting is refused. A caller blocked on an answer that is never coming
    /// would hold the turn open forever.
    fn close(&self) {
        self.events.lock().expect("events poisoned").take();
        self.refuse_all();
    }

    /// Every pending question, refused at once.
    fn refuse_all(&self) {
        let waiting: Vec<_> = self
            .pending
            .lock()
            .expect("pending poisoned")
            .drain()
            .collect();
        for (_, (_, tx)) in waiting {
            let _ = tx.send(Value::Null);
        }
    }

    /// Every question `session`'s agent is waiting on, refused.
    fn refuse_asked_by(&self, session: &str) {
        let waiting: Vec<_> = {
            let mut pending = self.pending.lock().expect("pending poisoned");
            let ids: Vec<RequestId> = pending
                .iter()
                .filter(|(_, (asker, _))| asker.as_deref() == Some(session))
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| pending.remove(&id))
                .collect()
        };
        for (_, tx) in waiting {
            let _ = tx.send(Value::Null);
        }
    }

    /// Whether Auto mode answers this approval without showing it to anyone.
    ///
    /// The coding runtime answers it at its own boundary, by this same rule: a
    /// request that needs the person's explicit word is shown even in Auto.
    fn settled_by_mode(&self, payload: &Value) -> bool {
        payload["requires_explicit_approval"] != true
            && self
                .ctx
                .service::<crate::seams::ModesSvc>()
                .is_some_and(|modes| modes.auto.load(Ordering::Acquire))
    }

    /// One round-trip. `None` means no answer arrived, which every caller must
    /// read as a refusal — never as consent.
    async fn request(&self, kind: &str, mut payload: Value) -> Option<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        // Whose turn is asking: a question is refused when that agent is
        // stopped, not when some other one is.
        let asking = crate::agent::current();
        if kind == REQUEST_USER_INPUT_KIND {
            if let Some(member) = asking.as_ref().and_then(crate::agent::current_member_name) {
                if let Some(object) = payload.as_object_mut() {
                    object.insert("asking_member".into(), Value::String(member));
                }
            }
        }
        let asker = asking
            .as_ref()
            .and_then(|ctx| ctx.service::<SessionSvc>())
            .map(|log| log.id().to_string());
        // A turn that is being stopped does not get to ask. The sweep on
        // `Stopping` (`mount_handle`) refuses the questions already waiting;
        // one asked after it — a hook that finished after the stop, then the
        // approval behind it — waited for an answer from a person who had
        // already said stop, and the turn with it.
        let stopping = asking
            .as_ref()
            .zip(asker.as_deref())
            .and_then(|(ctx, session)| {
                ctx.service::<crate::seams::AgentsSvc>()?
                    .by_session(session)
                    .map(|agent| agent.cancel_token())
            });
        if stopping.as_ref().is_some_and(|token| token.is_cancelled()) {
            return None;
        }
        self.pending
            .lock()
            .expect("pending poisoned")
            .insert(id, (asker, tx));
        let editor = (kind == APPROVAL_KIND)
            .then(|| crate::exec::command_editor(&payload))
            .flatten();
        if editor.is_some() {
            payload["can_edit_command"] = true.into();
        }
        let includes_review = kind == APPROVAL_KIND && crate::exec::add_review_reason(&mut payload);
        let one_time_review = includes_review && payload["requires_explicit_approval"] == true;
        let announced = (kind == APPROVAL_KIND && !self.settled_by_mode(&payload))
            .then(|| serde_json::from_value::<ApprovalRequest>(payload.clone()).ok())
            .flatten();
        let sent = match self.events.lock().expect("events poisoned").as_ref() {
            Some(events) => events.send(AgentEvent::Request {
                id,
                kind: kind.to_string(),
                payload,
            }),
            None => Err(mpsc::error::SendError(AgentEvent::TurnStarted {
                turn: None,
            })),
        };
        // Nobody on the other end: a refusal, not a wait.
        if sent.is_err() {
            self.pending.lock().expect("pending poisoned").remove(&id);
            return None;
        }
        // Dropping a reverse-RPC task or timing out must also retire its
        // driver prompt. A normal answer already removed the entry.
        struct Outstanding<'a>(&'a Asker, RequestId);
        impl Drop for Outstanding<'_> {
            fn drop(&mut self) {
                if self
                    .0
                    .pending
                    .lock()
                    .expect("pending poisoned")
                    .remove(&self.1)
                    .is_some()
                {
                    self.0.emit(AgentEvent::RequestWithdrawn { id: self.1 });
                }
            }
        }
        let _outstanding = Outstanding(self, id);
        // Said once the driver has it, from the asking agent's own context, so
        // whoever supervises that agent hears it.
        if let Some(request) = &announced {
            asking
                .as_ref()
                .unwrap_or(&self.ctx)
                .emit::<crate::events::ApprovalRequested>(request);
        }
        // Zero is "wait for the answer": a person at the terminal is not auto-denied
        // for stepping away, which is what a host with nobody bounded asks for.
        let wait = async {
            if self.timeout.is_zero() {
                rx.await.ok()
            } else {
                tokio::time::timeout(self.timeout, rx)
                    .await
                    .ok()
                    .and_then(Result::ok)
            }
        };
        // And a stop that lands while this waits ends the wait, including one
        // that fired between the sweep and this question's arrival.
        let answered = match stopping {
            Some(token) => tokio::select! {
                answered = wait => answered,
                _ = token.cancelled() => None,
            },
            None => wait.await,
        };
        match answered {
            Some(mut value) => {
                if kind == APPROVAL_KIND && value["decision"] == "edit_command" {
                    if let (Some(editor), Some(command)) = (editor, value["command"].as_str()) {
                        if atomcode_capabilities::tools::approval::editable_command(command) {
                            if editor.set(command.to_owned()).is_ok() {
                                // PermissionDecision treats this as a refusal. Preserve
                                // the distinction from a denial in the question log.
                                return Some(serde_json::json!({"decision":"edit_command"}));
                            }
                        }
                    }
                    // Never forward a grant along with an edit.
                    return Some(serde_json::json!({"decision":"deny"}));
                }
                if one_time_review {
                    use atomcode_capabilities::tools::PermissionDecision;
                    value = match PermissionDecision::from_value(&value) {
                        PermissionDecision::AllowOnce | PermissionDecision::AllowAlways => {
                            serde_json::json!({"decision":"allow"})
                        }
                        _ => serde_json::json!({"decision":"deny"}),
                    };
                }
                if includes_review {
                    crate::exec::record_review_answer(&value);
                }
                Some(value)
            }
            None => None,
        }
    }
}

#[async_trait]
impl ApprovalPolicy for Asker {
    async fn decide(
        &self,
        call: &atomcode_kernel::tool::ToolCall,
        tool: &Arc<dyn Tool>,
    ) -> Decision {
        if matches!(tool.risk(&call.arguments), RiskLevel::Safe) {
            return Decision::Allow;
        }
        // `NEVER_GRANT` is a gate saying "this one may never be remembered" — a
        // write to a credential file, or a hook whose whole point was to stop
        // and ask every time. Then there is nothing to look up and nothing to
        // record, whatever the driver answers. NOT the empty scope, which
        // several tools already use to mean the opposite: a tool-wide grant.
        let scope = tool.always_grant_scope(&call.arguments);
        let one_call = crate::exec::requires_one_call_review(call);
        let grantable = !one_call && scope != crate::seams::NEVER_GRANT;
        let key = atomcode_kernel::tool::grant_key(tool.name(), &scope, tool.as_ref());
        // A host that keeps the session's grants past this tree (the coding
        // runtime rebuilds it on undo) provides them; otherwise they live here.
        let kept = self.ctx.service::<crate::seams::GrantsSvc>();
        let remembered = match &kept {
            Some(store) => store.is_granted(&key),
            None => self.granted.lock().expect("grants poisoned").contains(&key),
        };
        // The session-wide "allow all bash" blanket, offered and honoured on this
        // driver path too (daemon / ACP / webui). `allow_all_group` is `None` for a
        // sensitive target, so the blanket is never offered for — nor able to cover —
        // the floor. Kept in the SAME store as the per-key grants (the host's
        // `GrantsSvc` when present, so it survives an undo rebuild the way per-key
        // grants do), under a reserved `{group}::*` key that no `{tool}::{scope}`
        // grant can collide with. Same shape as `policy_rows::AskingPolicy`.
        let group = if one_call {
            None
        } else {
            tool.allow_all_group(&call.arguments)
        };
        if let Some(g) = &group {
            let blanket = format!("{g}::*");
            let granted = match &kept {
                Some(store) => store.is_granted(&blanket),
                None => self
                    .granted
                    .lock()
                    .expect("grants poisoned")
                    .contains(&blanket),
            };
            if granted {
                return Decision::Allow;
            }
        }
        if grantable && remembered {
            return Decision::Allow;
        }
        let mut question = crate::seams::Question::approval(
            tool.name(),
            &call.arguments,
            grantable.then_some(scope.as_str()),
            crate::agent::current_member_name(&self.ctx),
            group.as_deref(),
        );
        // Written down around the round-trip, not instead of it: what goes over
        // the wire stays the driver's own `ApprovalRequest`/`PermissionDecision`
        // contract — the one every shipped front end already speaks — and the
        // question above is the record of it. A session a client can rejoin is
        // the point; a new wire shape for it would be a different change.
        // Auto mode: nobody is asked, and the record says so — the question and
        // `ANSWERED_BY_MODE`'s allow, written back to back, so a screen folds
        // the pair as one and never draws a card that nobody will answer. Read
        // here, from the mode itself, rather than from anything an answer
        // carries: an answer's say-so about who gave it is a driver's to forge.
        let auto = self
            .ctx
            .service::<crate::seams::ModesSvc>()
            .is_some_and(|modes| modes.auto.load(std::sync::atomic::Ordering::Acquire));
        // A call-scoped review must record the actual answer, even in Auto.
        if auto && !one_call {
            crate::agent::record_asked(&self.ctx, &question);
            crate::agent::record_answered_by(
                &self.ctx,
                Some(crate::seams::ANSWER_ALLOW.to_string()),
                true,
            );
            return Decision::Allow;
        }
        let project_store = self.ctx.service::<crate::seams::ProjectRuleStoreSvc>();
        let proposal = if grantable && group.is_some() {
            match &project_store {
                Some(store) => store.propose(call).await,
                None => None,
            }
        } else {
            None
        };
        let explanation = project_store.as_ref().map(|store| store.explanation(call));
        if let Some(reason) = &explanation {
            question.prompt.push_str(&format!("\n{reason}"));
        }
        if let Some(proposal) = &proposal {
            question.prompt.push_str(&format!("\nSave exact rule: {}\nFile: {}\nSaved rules apply after reload or in a new session; this call is approved once.", proposal.rule, proposal.file));
            question.options.push(crate::seams::Answer::labelled(
                "allow_project",
                "Approve and save exact project rule",
            ));
        }
        crate::agent::record_asked(&self.ctx, &question);
        let request = ApprovalRequest {
            call_id: call.id.clone(),
            tool: call.name.clone(),
            // The exact bytes that will execute. Approving a rendering of a
            // call and running a different one is the whole failure this
            // contract exists to prevent.
            args: call.arguments.clone(),
            // Preserve the enforcing policy's explanation across driver projections.
            reason: explanation,
            // Whether the driver may show the fourth "allow all bash" button for
            // this call. `Some` group ⇔ a non-sensitive bash; a sensitive one is
            // `None` here, so the floor is drawn before the wire, not on it.
            allow_all_bash: group.is_some(),
        };
        let mut payload = serde_json::to_value(&request).unwrap_or(Value::Null);
        if let Some(proposal) = &proposal {
            payload["project_rule"] = serde_json::to_value(proposal).unwrap_or(Value::Null);
        }
        let answer = self.request(APPROVAL_KIND, payload).await;
        // A missing answer parses as deny, which is the point: `from_value`
        // fails closed on `Null`.
        let answer = answer.unwrap_or(Value::Null);
        if answer.get("save_project_rule").and_then(Value::as_bool) == Some(true) {
            let result = match (
                &project_store,
                &proposal,
                answer.get("decision").and_then(Value::as_str),
            ) {
                (Some(store), Some(proposal), Some("allow")) => store.save(call, proposal).await,
                _ => Err("this approval did not offer saving a project rule".into()),
            };
            if let Err(error) = result {
                crate::agent::record_answered(&self.ctx, Some(crate::seams::ANSWER_DENY.into()));
                return Decision::Deny(format!(
                    "Project rule was not saved; command not approved: {error}"
                ));
            }
            crate::agent::record_answered(&self.ctx, Some("allow_project".into()));
            return Decision::Allow;
        }
        let decision = PermissionDecision::from_value(&answer);
        // A blanket is only a blanket when it was offered (`group` is `Some`). An
        // `AllowAlwaysAll` echoed for a call that never offered it — a sensitive
        // target, or any non-bash tool — is NOT quietly downgraded to a per-tool
        // "always"; it is a refusal, the way `AskingPolicy` treats an unoffered
        // answer. Consent is only ever the words that were offered for it.
        let blanket = match (decision, &group) {
            (PermissionDecision::AllowAlwaysAll, Some(g)) => Some(g.clone()),
            _ => None,
        };
        let value = match decision {
            PermissionDecision::Deny if answer["decision"] == "edit_command" => "edit_command",
            PermissionDecision::AllowOnce => crate::seams::ANSWER_ALLOW,
            PermissionDecision::AllowAlwaysAll if blanket.is_some() => {
                crate::seams::ANSWER_ALWAYS_ALL
            }
            // A per-key "yes, and every one like it".
            PermissionDecision::AllowAlways => crate::seams::ANSWER_ALWAYS,
            // Deny, or an unoffered blanket → a refusal.
            PermissionDecision::AllowAlwaysAll | PermissionDecision::Deny => {
                crate::seams::ANSWER_DENY
            }
        };
        // The answer as a value the log can hold, not the decision: `allow` is
        // what the person chose, and what the policy makes of it is this row's
        // business. Logging the decision would write this row's vocabulary into
        // a record that outlives it.
        crate::agent::record_answered(&self.ctx, Some(value.to_string()));
        match decision {
            PermissionDecision::AllowOnce => Decision::Allow,
            // The blanket: remember the GROUP under its reserved `{group}::*` key,
            // not this one call's per-key scope, so every later non-sensitive call
            // in the group runs without asking — in the same store as per-key grants.
            PermissionDecision::AllowAlwaysAll if blanket.is_some() => {
                let g = blanket.expect("checked is_some");
                let bk = format!("{g}::*");
                match &kept {
                    Some(store) => store.grant(&bk),
                    None => {
                        self.granted.lock().expect("grants poisoned").insert(bk);
                    }
                }
                Decision::Allow
            }
            PermissionDecision::AllowAlways => {
                // An "always" for something un-grantable is honoured as an
                // allow-once rather than refused: the person did say yes. It is
                // simply not remembered, which is the whole meaning of
                // `NEVER_GRANT`.
                if grantable {
                    match &kept {
                        Some(store) => store.grant(&key),
                        None => {
                            self.granted.lock().expect("grants poisoned").insert(key);
                        }
                    }
                }
                Decision::Allow
            }
            // Deny, or an unoffered blanket answer.
            PermissionDecision::AllowAlwaysAll | PermissionDecision::Deny => {
                Decision::Deny(format!("`{}` was not approved", tool.name()))
            }
        }
    }
}

#[async_trait]
impl UserQuestions for Asker {
    fn describe(&self) -> String {
        "the connected driver".into()
    }

    async fn ask(&self, question: &crate::seams::Question) -> Option<String> {
        match self.ask_reply(question, None).await {
            crate::seams::QuestionReply::Answered(answer) => Some(answer),
            _ => None,
        }
    }

    async fn ask_reply(
        &self,
        question: &crate::seams::Question,
        call_id: Option<&str>,
    ) -> crate::seams::QuestionReply {
        use crate::seams::QuestionReply;
        // Drivers return the label, so put the stable value there and
        // keep the human-readable wording in the description.
        let mut payload = build_question_payload(
            question.asker.as_deref(),
            &question.prompt,
            question
                .options
                .iter()
                .map(|answer| UserInputOption {
                    label: answer.value.clone(),
                    description: Some(answer.label.clone()),
                })
                .collect(),
        );
        if let Some(call_id) = call_id {
            if let Some(object) = payload.as_object_mut() {
                object.insert("question_call_id".into(), Value::String(call_id.into()));
            }
        }
        if question.about.is_some() {
            if let Some(object) = payload.as_object_mut() {
                object.insert("authorization_required".into(), Value::Bool(true));
            }
        }
        let answer = self.request(REQUEST_USER_INPUT_KIND, payload).await;
        let Some(answer) = answer else {
            return QuestionReply::Unanswered;
        };
        if let Some(error) = answer.get("question_error").and_then(Value::as_str) {
            return QuestionReply::Failed(error.into());
        }
        if let Some(pending) =
            atomcode_capabilities::tools::request_user_input::PendingUserQuestion::read(&answer)
        {
            return QuestionReply::Pending(pending);
        }
        let Ok(response) = serde_json::from_value::<UserInputResponse>(answer) else {
            return QuestionReply::Unanswered;
        };
        if response.declined {
            return QuestionReply::Unanswered;
        }
        match response
            .text
            .or_else(|| response.selected.into_iter().next())
        {
            Some(answer) => QuestionReply::Answered(answer),
            None => QuestionReply::Unanswered,
        }
    }
}

/// The half of a driver that holds the questions.
///
/// The pump needs exactly three things from it: to route an answer that came
/// back over the wire, to refuse everything pending when the person cancels
/// (a tool blocked on an approval nobody will now give never reaches a point
/// where it can observe the cancel), and to close on shutdown. The handle's own
/// [`Asker`] asks over the event channel; a screen asks by drawing. Both fit.
pub trait Answers: Send + Sync {
    /// Deliver an answer. `false` means nobody was waiting for it.
    fn answer(&self, id: RequestId, value: Value) -> bool;
    /// Every pending question, refused at once.
    fn refuse_all(&self);
    /// Every question the agent of `session` is waiting on, refused — and only
    /// those: stopping one agent must not refuse another's approval.
    fn refuse_asked_by(&self, session: &str);
    /// No more questions; whatever is still waiting is refused.
    fn close(&self);
}

impl Answers for Asker {
    fn answer(&self, id: RequestId, value: Value) -> bool {
        Asker::answer(self, id, value)
    }
    fn refuse_all(&self) {
        Asker::refuse_all(self)
    }
    fn refuse_asked_by(&self, session: &str) {
        Asker::refuse_asked_by(self, session)
    }
    fn close(&self) {
        Asker::close(self)
    }
}

/// For an agent driven by a pump that holds no questions of its own — a team
/// member, a delegated child. Their questions reach the person through the
/// tree's own asker, which refuses them when the agent stops.
pub struct NoAnswers;

impl Answers for NoAnswers {
    fn answer(&self, _id: RequestId, _value: Value) -> bool {
        false
    }
    fn refuse_all(&self) {}
    fn refuse_asked_by(&self, _session: &str) {}
    fn close(&self) {}
}

// ---- a person's reach into the team ----------------------------------------

/// Receipts of messages a connection sent to team members.
///
/// A member claims such a message in its own realm, which only the tree sees,
/// so the receipt is watched for there and sent back on the connection that
/// asked for it (`docs/adr/0021` §7).
#[derive(Default)]
pub struct Forwarded {
    waiting: Mutex<HashSet<atomcode_kernel::event::CommandId>>,
}

impl Forwarded {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Listen on `tree` for the claims — and for a fold a stop overtook —
    /// answering on `events`.
    pub fn listen(
        self: &Arc<Self>,
        tree: &Context,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> Vec<atomcode_plexus::Disposable> {
        let forwarded = self.clone();
        let accepted = events.clone();
        let claimed = tree.on_emit::<crate::events::InputClaimed>(
            move |input: &crate::events::ClaimedInput| {
                if forwarded.take(&input.receipt) {
                    let _ = accepted.send(AgentEvent::Accepted {
                        command: input.receipt.clone(),
                        turn: Some(input.turn),
                        steered: input.steered,
                    });
                }
            },
        );
        let forwarded = self.clone();
        let withdrawn = tree.on_emit::<crate::events::InputWithdrawn>(
            move |input: &crate::events::ClaimedInput| {
                if forwarded.take(&input.receipt) {
                    let _ = events.send(AgentEvent::Rejected {
                        command: input.receipt.clone(),
                        error: atomcode_kernel::event::CommandError::NotRunning,
                    });
                }
            },
        );
        vec![claimed, withdrawn]
    }

    /// `receipt` was one of this connection's, and is answered now.
    fn take(&self, receipt: &atomcode_kernel::event::CommandId) -> bool {
        self.waiting
            .lock()
            .expect("forwarded poisoned")
            .remove(receipt)
    }
}

/// A command a person addressed to a team member (`docs/adr/0023` §4, §8):
/// a message, taken as the person's; a cancel of its turn; a compaction between
/// its turns.
///
/// `Ok(Some(turn))` is taken now; `Ok(None)` is taken when the member claims
/// it, and the receipt comes through `forwarded`. Only an agent delegated from
/// another is reachable this way — another conversation in the same tree is
/// not the sender's to steer.
pub fn command_member(
    ctx: &Context,
    session: &str,
    command: AgentCommand,
    receipt: Option<&atomcode_kernel::event::CommandId>,
    forwarded: &Forwarded,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> Result<Option<Option<u64>>, atomcode_kernel::event::CommandError> {
    use atomcode_kernel::event::CommandError;
    let target = crate::feed::Feed::find(ctx, session)
        .filter(|target| target.parent().is_some())
        .ok_or(CommandError::NotFound)?;
    match command {
        AgentCommand::SendMessage { text, images } => {
            if let Some(id) = receipt {
                forwarded
                    .waiting
                    .lock()
                    .expect("forwarded poisoned")
                    .insert(id.clone());
            }
            target.send_receipted(text, MessageOrigin::User, images, receipt.cloned());
            Ok(None)
        }
        // Only its turn — and what was queued behind it, for the same reason
        // as the lead's (`Agent::stand_down`).
        AgentCommand::Cancel => {
            let running = target.status() != crate::agent::AgentStatus::Idle;
            let compacting = target.compacting();
            // Answered the way the lead's are: what this connection sent and
            // the stop withdrew is refused `NotRunning`, so the sender can hand
            // it back. Dropped in silence, a person who stopped a member lost
            // every line queued behind its turn.
            for command in target.stand_down().receipts {
                if forwarded.take(&command) {
                    let _ = events.send(AgentEvent::Rejected {
                        command,
                        error: CommandError::NotRunning,
                    });
                }
            }
            target.interrupt();
            if running {
                Ok(Some(Some(target.session().current_turn())))
            } else if compacting {
                Ok(Some(None))
            } else {
                Err(CommandError::NotRunning)
            }
        }
        // Between its turns, never under one; off the caller's loop, since a
        // summary is a model call.
        AgentCommand::Compact { focus } => {
            let Some(compacting) = target.begin_compaction() else {
                let name = session.rsplit('/').next().unwrap_or(session);
                return Err(CommandError::Busy {
                    reason: atomcode_config::i18n::t(
                        atomcode_config::i18n::Msg::TeamMemberBusyToCompact { name },
                    )
                    .into_owned(),
                });
            };
            let events = events.clone();
            let member = target.ctx().clone();
            tokio::spawn(async move {
                let reporting = std::sync::atomic::AtomicBool::new(false);
                compact(&member, &events, focus, &reporting, compacting.stop()).await;
            });
            Ok(Some(None))
        }
        _ => Err(CommandError::Unsupported),
    }
}

/// The catalog command `name`, for the agent behind `session`, when it is on
/// offer for it (`docs/adr/0021` §10).
pub fn catalog_command(
    ctx: &Context,
    session: &str,
    name: &str,
) -> Result<
    (Arc<Agent>, Arc<dyn crate::commands::CatalogCommand>),
    atomcode_kernel::event::CommandError,
> {
    let target = crate::feed::Feed::find(ctx, session)
        .ok_or(atomcode_kernel::event::CommandError::NotFound)?;
    let command = ctx
        .service::<crate::seams::CommandsSvc>()
        .and_then(|catalog| catalog.find(name, &target))
        .ok_or(atomcode_kernel::event::CommandError::NotFound)?;
    Ok((target, command))
}

/// Run it where it cannot hold anything up, and say what it produced as
/// `Invoked`.
pub fn run_catalog_command(
    target: Arc<Agent>,
    command: Arc<dyn crate::commands::CatalogCommand>,
    id: atomcode_kernel::event::CommandId,
    args: String,
    images: Vec<atomcode_kernel::message::ImageContent>,
    events: mpsc::UnboundedSender<AgentEvent>,
) {
    tokio::spawn(async move {
        let agent = target.clone();
        let result = command.run_with_images(target, &args, images).await;
        let failed = result.is_err();
        let output = result.unwrap_or_else(|e| e);
        // Asked here because here is where it can be answered: the command has
        // run, and whatever it queued is in this agent's inbox now. A caller
        // deciding "is a turn coming" cannot see that — the field's own doc
        // says what goes wrong when it guesses.
        let queued = agent.inbox().has_waking_input();
        let _ = events.send(AgentEvent::Invoked {
            id,
            output,
            queued,
            failed: Some(failed),
        });
    });
}

// ---- the pump -----------------------------------------------------------

/// Wait on the turn in flight, or forever when there is none.
/// The conversation as the model has it, for a driver to persist.
///
/// The system prompt is prepended, even though it lives in the prompt registry
/// rather than in the log. A snapshot is "what the model saw", and a driver that
/// persists one and resumes from it would otherwise come back with the system
/// message gone. A differential run against `atomcode-coding` caught exactly
/// that: it produced `user, assistant` where the reference produced
/// `system, …, user, assistant`.
///
/// One coalesced system message rather than the reference's several: the stack
/// already coalesces consecutive system messages on the wire, because some
/// providers only honour the first.
fn send_snapshot(ctx: &Context, events: &mpsc::UnboundedSender<AgentEvent>) {
    let Some(log) = ctx.service::<SessionSvc>() else {
        return;
    };
    let mut messages = Vec::new();
    if let Some(prompts) = ctx.service::<crate::seams::SystemPromptSvc>() {
        let system = prompts.render();
        if !system.is_empty() {
            messages.push(atomcode_kernel::message::Message::system(system));
        }
    }
    messages.extend(log.read_events(crate::session::derive_messages_with_meta));
    let _ = events.send(AgentEvent::Snapshot {
        snapshot: SessionSnapshot::new(messages),
    });
}

async fn finished(turn: &mut Option<tokio::task::JoinHandle<()>>) {
    match turn {
        Some(handle) => {
            let _ = handle.await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Whether a message waits for a turn, and no compaction on another connection
/// ([`command_member`]) is in its way — the inbox wakes again when that ends.
///
/// The inbox first: such a compaction looks there before it starts
/// ([`Agent::begin_compaction`]), so one of the two sees the other.
fn may_open_turn(agent: &Agent) -> bool {
    agent.inbox().has_waking_input() && !agent.compacting()
}

fn spawn_turn(
    driver: Arc<dyn crate::seams::AgentLoop>,
    agent: Arc<Agent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        driver.drive(&agent).await;
    })
}

/// Start a compaction beside the pump rather than inside it, and hand back the
/// stop that reaches it.
///
/// Inside, the pump read no commands while the summary was in flight: the one
/// command that could have stopped it could not even be taken off the channel.
fn spawn_compaction(
    ctx: &Context,
    events: &mpsc::UnboundedSender<AgentEvent>,
    focus: Option<String>,
    reporting: &Arc<std::sync::atomic::AtomicBool>,
    stop: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let ctx = ctx.clone();
    let events = events.clone();
    let reporting = reporting.clone();
    let token = stop.clone();
    tokio::spawn(async move { compact(&ctx, &events, focus, &reporting, &token).await })
}

/// What the pump woke up for.
enum Woke {
    Command(Option<AgentCommand>),
    TurnDone,
    /// The compaction running between turns finished — or was stopped.
    CompactionDone,
    /// Something reached the inbox from somewhere other than a command — a
    /// peer, a timer, a goal controller.
    Inbox,
}

/// Translate commands until the driver hangs up.
///
/// Turns run on their own task so a cancel — or a second message, which folds
/// into the turn already running — is processed while the model is streaming.
/// A pump that blocked on the turn could not deliver the one command whose
/// entire purpose is to interrupt it.
#[allow(clippy::too_many_arguments)]
async fn pump(
    ctx: Context,
    agent: Arc<Agent>,
    asker: Arc<dyn Answers>,
    events: mpsc::UnboundedSender<AgentEvent>,
    mut commands: mpsc::UnboundedReceiver<AgentCommand>,
    manual_compaction: Arc<std::sync::atomic::AtomicBool>,
    feed: Arc<crate::feed::Feed>,
    owns_answers: bool,
) {
    let Ok(driver) = ctx.require::<AgentLoopSvc>() else {
        let _ = events.send(AgentEvent::Error {
            message: "no `agent-loop` is mounted; nothing can run a turn".into(),
            http_status: None,
            code: None,
            retryable: Some(false),
            // 连回合都跑不起来:不会有哪次收尾再说它一遍。
            retry_after_secs: None,
            ends_turn: false,
        });
        return;
    };
    // A message this pump forwarded to a team member is claimed in the
    // member's realm, which only the tree sees; its receipt still comes back
    // on this connection.
    let forwarded = Forwarded::new();
    let claimed_elsewhere = forwarded.listen(&ctx, events.clone());
    // Snapshots and compactions act on this agent's log, which lives in its
    // realm; the tree's context would not find it.
    let ctx = agent.ctx().clone();
    // Work that arrives without a command still has to run. The listener is
    // on the agent's own context; a child's inbox event reaches here too
    // (visibility is upward), so it is filtered to this agent.
    let (woke_tx, mut woke_rx) = mpsc::unbounded_channel::<()>();
    let me = agent.id();
    let wake = ctx.on_emit::<InboxInserted>(move |info: &AgentInfo| {
        if info.id == me {
            let _ = woke_tx.send(());
        }
    });
    // A message a driver asked a receipt for is accepted when a turn claims it
    // — not when it is queued, because only then is it known whether it starts
    // a turn or joins the one running (`docs/adr/0021` §7).
    let receipts = events.clone();
    let claimed =
        ctx.on_emit::<crate::events::InputClaimed>(move |input: &crate::events::ClaimedInput| {
            if input.agent == me {
                let _ = receipts.send(AgentEvent::Accepted {
                    command: input.receipt.clone(),
                    turn: Some(input.turn),
                    steered: input.steered,
                });
            }
        });
    // A fold the stop overtook is answered like what the stop withdrew from
    // the inbox (`AgentCommand::Cancel` below).
    let refusals = events.clone();
    let withdrawn =
        ctx.on_emit::<crate::events::InputWithdrawn>(move |input: &crate::events::ClaimedInput| {
            if input.agent == me {
                let _ = refusals.send(AgentEvent::Rejected {
                    command: input.receipt.clone(),
                    error: atomcode_kernel::event::CommandError::NotRunning,
                });
            }
        });
    // Anything that landed before the listener existed: this task is spawned
    // at mount and a message can reach the inbox before it runs. Listener
    // first, then the look — so nothing falls between them.
    let mut turn: Option<tokio::task::JoinHandle<()>> = if agent.inbox().has_waking_input() {
        Some(spawn_turn(driver.clone(), agent.clone()))
    } else {
        None
    };
    // Snapshot requests that arrived while a turn was running.
    //
    // A driver asks for a snapshot to persist the conversation; answering it
    // from a log the running turn has not finished appending to hands back a
    // conversation that never existed. The reference engine answers after the
    // turn, and a differential run caught this: it replied instantly with
    // `messages=0` where the reference replied with `messages=4`.
    let mut snapshots_waiting = 0usize;
    let mut compactions_waiting: Vec<Option<String>> = Vec::new();
    // The compaction running between turns, and the stop that reaches it.
    let mut compacting: Option<tokio::task::JoinHandle<()>> = None;
    let mut compaction_stop: Option<CancellationToken> = None;

    loop {
        let woke = tokio::select! {
            command = commands.recv() => Woke::Command(command),
            _ = finished(&mut turn) => Woke::TurnDone,
            _ = finished(&mut compacting) => Woke::CompactionDone,
            _ = woke_rx.recv() => Woke::Inbox,
        };

        let command = match woke {
            Woke::TurnDone => {
                turn = None;
                // A stop held for the turn that just ended is not the next one's.
                agent.settle_cancel();
                // What was queued behind the turn runs next, in order: a
                // compaction first (it rewrites what a snapshot would describe),
                // then the snapshots, then whatever is in the inbox. Each waits
                // on the one before through this loop rather than inside it, so
                // the pump keeps reading commands — including the stop.
                if !compactions_waiting.is_empty() {
                    let focus = compactions_waiting.remove(0);
                    let stop = CancellationToken::new();
                    compacting = Some(spawn_compaction(
                        &ctx,
                        &events,
                        focus,
                        &manual_compaction,
                        stop.clone(),
                    ));
                    compaction_stop = Some(stop);
                    continue;
                }
                for _ in 0..std::mem::take(&mut snapshots_waiting) {
                    send_snapshot(&ctx, &events);
                }
                // A message that arrived after the loop decided it was done
                // starts the next turn rather than waiting for one.
                if may_open_turn(&agent) {
                    turn = Some(spawn_turn(driver.clone(), agent.clone()));
                }
                continue;
            }
            // The same three, one step further along.
            Woke::CompactionDone => {
                compacting = None;
                compaction_stop = None;
                if !compactions_waiting.is_empty() {
                    let focus = compactions_waiting.remove(0);
                    let stop = CancellationToken::new();
                    compacting = Some(spawn_compaction(
                        &ctx,
                        &events,
                        focus,
                        &manual_compaction,
                        stop.clone(),
                    ));
                    compaction_stop = Some(stop);
                    continue;
                }
                for _ in 0..std::mem::take(&mut snapshots_waiting) {
                    send_snapshot(&ctx, &events);
                }
                if turn.is_none() && may_open_turn(&agent) {
                    turn = Some(spawn_turn(driver.clone(), agent.clone()));
                }
                continue;
            }
            // The same rule as after a turn: a message starts one, an
            // injection alone waits for one. A command's own message arrives
            // here as well, harmlessly — the turn it started is already running.
            Woke::Inbox => {
                if turn.is_none() && compacting.is_none() && may_open_turn(&agent) {
                    turn = Some(spawn_turn(driver.clone(), agent.clone()));
                }
                continue;
            }
            // The driver hung up: stop, and stop the turn with it.
            Woke::Command(None) => break,
            Woke::Command(Some(command)) => command,
        };

        // A tagged command is the command it carries, plus an id the driver wants
        // echoed on its receipt. Messages are receipted when a turn claims them;
        // everything else is answered here, on the spot.
        let (receipt, command) = match command {
            AgentCommand::Tagged { id, command } => (Some(id), command.untagged()),
            // A catalog command carries its own receipt.
            AgentCommand::Invoke { ref id, .. } => (Some(id.clone()), command),
            other => (None, other),
        };
        // An address: the command inside is for the agent it names, receipt and
        // all. Addressed to the agent this pump drives, it is just the command.
        let (receipt, command) = match command {
            AgentCommand::To { session, command } => {
                let (receipt, inner) = match *command {
                    AgentCommand::Tagged { id, command } => (Some(id), command.untagged()),
                    other => (receipt, other.untagged()),
                };
                if session == agent.session_id() {
                    (receipt, inner)
                } else {
                    (
                        receipt,
                        AgentCommand::To {
                            session,
                            command: Box::new(inner),
                        },
                    )
                }
            }
            other => (receipt, other),
        };
        let accept = |turn: Option<u64>| {
            if let Some(id) = &receipt {
                let _ = events.send(AgentEvent::Accepted {
                    command: id.clone(),
                    turn,
                    steered: false,
                });
            }
        };
        let reject = |error: atomcode_kernel::event::CommandError| {
            if let Some(id) = &receipt {
                let _ = events.send(AgentEvent::Rejected {
                    command: id.clone(),
                    error,
                });
            }
        };

        match command {
            AgentCommand::SendMessage { text, images } => {
                agent.send_receipted(text, MessageOrigin::User, images, receipt.clone());
            }
            // Context first, then the prompt: one command, one turn. The
            // context is model-visible and logged as the harness's, so a
            // transcript never shows the user saying it.
            AgentCommand::SendMessageWithContext {
                text,
                images,
                context,
            } => {
                agent.send_contextual(
                    text,
                    MessageOrigin::User,
                    images,
                    receipt.clone(),
                    (context, crate::session::InjectionOrigin::Continuation),
                );
            }
            AgentCommand::SendSyntheticMessage { text } => {
                agent.send_receipted(text, MessageOrigin::Harness, Vec::new(), receipt.clone());
            }
            // A job this conversation started elsewhere, reporting back. It wakes
            // like any other message and is logged as the sender's — the person
            // never said it, and a transcript that cannot tell the two apart shows
            // them saying things they never said.
            AgentCommand::PeerNote { from, text } => {
                agent.send_receipted(
                    text,
                    MessageOrigin::PeerSession(from),
                    Vec::new(),
                    receipt.clone(),
                );
            }
            AgentCommand::Respond { id, value } => {
                if asker.answer(id, value) {
                    accept(None);
                } else {
                    reject(atomcode_kernel::event::CommandError::StaleQuestion);
                }
                continue;
            }
            AgentCommand::Cancel => {
                // What was waiting behind the turn goes with it: left in the
                // inbox, it opened the next turn the instant this one ended, and
                // a person who pressed stop watched the agent carry on. That
                // includes a message sent just before the stop that no turn has
                // taken yet — enter then esc.
                let withdrawn = agent.stand_down();
                for command in &withdrawn.receipts {
                    let _ = events.send(AgentEvent::Rejected {
                        command: command.clone(),
                        error: atomcode_kernel::event::CommandError::NotRunning,
                    });
                }
                if turn.is_some() {
                    accept(Some(agent.session().current_turn()));
                } else if withdrawn.messages > 0 || compaction_stop.is_some() {
                    accept(None);
                } else {
                    reject(atomcode_kernel::event::CommandError::NotRunning);
                }
                // Between turns there may be no turn to stop and a summary in
                // flight all the same — `/compact`, then a change of mind. It is
                // stopped, and what was queued behind it is dropped with it: the
                // person asked for the work to end, not to go on one item later.
                if let Some(stop) = &compaction_stop {
                    stop.cancel();
                }
                for focus in std::mem::take(&mut compactions_waiting) {
                    let _ = events.send(AgentEvent::CompactionFailed {
                        trigger: CompactTrigger::Manual { focus },
                        error: atomcode_kernel::checkpoint::CompactionCheckpointError::stopped(),
                    });
                }
                // The driver's cancel is a person's: the turn's end records it.
                // For the turn this pump started, whether or not it has opened
                // yet — one spawned a moment ago still reads as idle.
                if turn.is_some() {
                    agent.interrupt_started();
                } else {
                    agent.interrupt();
                }
                // And release anything parked on an answer. Cancelling is
                // cooperative: a tool blocked on an approval nobody will now
                // give never reaches a point where it can observe the token,
                // so the turn hangs until the driver gives up. The shutdown
                // path already did both in this order and said why; the cancel
                // path only did the first half, and a liveness scenario in the
                // differential rig sat on it for the full twenty seconds.
                //
                // A pending approval becomes a refusal, which is the right
                // reading: the person asked to stop, not to proceed. This
                // agent's questions only — a teammate's approval is not the
                // person's to withdraw by stopping someone else.
                asker.refuse_asked_by(agent.session_id());
                continue;
            }
            AgentCommand::Snapshot => {
                accept(None);
                // Queued while a turn — or a compaction — is in flight; answered
                // the moment it ends. Answering now would describe a
                // conversation that is still being written.
                if turn.is_some() || compacting.is_some() {
                    snapshots_waiting += 1;
                } else {
                    send_snapshot(&ctx, &events);
                }
                continue;
            }
            AgentCommand::Compact { focus } => {
                accept(None);
                // Behind the turn, like a snapshot and for the same reason:
                // rewriting the conversation while a round is mid-flight
                // compacts a history the turn is still appending to. Behind a
                // compaction too — two summaries of one conversation, written at
                // once, are two different conversations.
                if turn.is_some() || compacting.is_some() {
                    compactions_waiting.push(focus);
                } else {
                    let stop = CancellationToken::new();
                    compacting = Some(spawn_compaction(
                        &ctx,
                        &events,
                        focus,
                        &manual_compaction,
                        stop.clone(),
                    ));
                    compaction_stop = Some(stop);
                }
                continue;
            }
            AgentCommand::Subscribe { session, from } => {
                // Its own session, or one it can reach by id — a team member's,
                // or a member's that is gone, from its kept log.
                match crate::feed::Feed::find(&ctx, &session) {
                    Some(target) => {
                        accept(None);
                        feed.subscribe(&ctx, &target, from);
                    }
                    None => match feed.replay_kept(&ctx, &session, from).await {
                        Ok(()) => accept(None),
                        Err(error) => reject(error),
                    },
                }
                continue;
            }
            AgentCommand::Unsubscribe { session } => {
                feed.unsubscribe(&session);
                accept(None);
                continue;
            }
            // A command from the catalog, against this agent or one it can
            // reach by id. Accepted once it is known to exist for that agent;
            // what it produced follows as `Invoked`, so a command that takes a
            // while — a member winding down — does not hold this pump up.
            AgentCommand::Invoke {
                id,
                session,
                name,
                args,
                images,
            } => {
                match catalog_command(&ctx, &session, &name) {
                    Ok((target, command)) => {
                        accept(None);
                        run_catalog_command(target, command, id, args, images, events.clone());
                    }
                    Err(error) => reject(error),
                }
                continue;
            }
            // For a team member, through the connection the person has
            // (`docs/adr/0023` §4, §8): the same three things they can do to
            // the agent this pump drives.
            AgentCommand::To { session, command } => {
                let cancelling = matches!(*command, AgentCommand::Cancel);
                match command_member(
                    &ctx,
                    &session,
                    *command,
                    receipt.as_ref(),
                    &forwarded,
                    &events,
                ) {
                    Ok(Some(turn)) => accept(turn),
                    Ok(None) => {}
                    Err(error) => reject(error),
                }
                // Its questions go with its turn — held here, where the tree's
                // are.
                if cancelling {
                    asker.refuse_asked_by(&session);
                }
                continue;
            }
            AgentCommand::Shutdown => {
                accept(None);
                break;
            }
            // `#[non_exhaustive]`: a command this harness has no answer for is
            // refused rather than guessed at.
            _ => {
                reject(atomcode_kernel::event::CommandError::Unsupported);
                continue;
            }
        }

        // Everything that falls through here queued work. A turn already
        // running claims it at its next step — that is what steering is — so a
        // second one must not be started; nor is one started over a compaction,
        // which is rewriting the history the turn would read. `CompactionDone`
        // picks it up, and a compaction on another connection wakes the inbox when
        // it ends.
        if turn.is_none() && compacting.is_none() && !agent.compacting() {
            turn = Some(spawn_turn(driver.clone(), agent.clone()));
        }
    }

    // On the way out: stop the turn, then release anything blocked on an answer
    // that is never coming. The other order deadlocks — a tool waiting on
    // approval never observes the cancel.
    agent.cancel();
    if let Some(stop) = &compaction_stop {
        stop.cancel();
    }
    if owns_answers {
        asker.close();
    } else {
        asker.refuse_asked_by(agent.session_id());
    }
    wake.dispose();
    claimed.dispose();
    withdrawn.dispose();
    for listening in claimed_elsewhere {
        listening.dispose();
    }
    if let Some(mut handle) = turn.take() {
        // Bounded, then taken. Stopping is cooperative, and a tool that does not
        // observe its cancel would otherwise hold this task open for as long as
        // it likes — while whoever is stopping *us* gives up and aborts this
        // task, leaving the turn itself running: still calling tools, still
        // writing to a session nobody owns any more, possibly over an undo or a
        // restore that has already happened. The grace is for the cooperative
        // ending, which is the ordinary one.
        if tokio::time::timeout(TURN_STOP_GRACE, &mut handle)
            .await
            .is_err()
        {
            handle.abort();
        }
    }
}

/// How long a turn gets to end itself once its agent has been told to stop.
///
/// Shorter than the five seconds a runtime owner waits for this pump, so the
/// pump is the one that decides what happens to the turn.
const TURN_STOP_GRACE: Duration = Duration::from_secs(2);

async fn compact(
    ctx: &Context,
    events: &mpsc::UnboundedSender<AgentEvent>,
    focus: Option<String>,
    reporting: &std::sync::atomic::AtomicBool,
    stop: &CancellationToken,
) {
    let trigger = CompactTrigger::Manual {
        focus: focus.clone(),
    };
    let _ = events.send(AgentEvent::CompactionStarted {
        trigger: trigger.clone(),
    });
    let (Some(log), Some(compaction)) =
        (ctx.service::<SessionSvc>(), ctx.service::<CompactionSvc>())
    else {
        // Refused, not failed: nothing is mounted that could compact, and the
        // history is byte-identical.
        let _ = events.send(AgentEvent::Compacted {
            diagnostic: None,
            trigger,
            epoch: 0,
            removed: 0,
            bytes_before: 0,
            bytes_after: 0,
            committed: false,
            snapshot: None,
        });
        return;
    };
    // Measured on what the model sees, which is what a driver reports and what
    // its token estimate is computed from — not on the log, which compaction
    // never shrinks.
    let (count_before, bytes_before) = measure_compaction_context(&log.derive_messages());
    let ask = crate::seams::CompactionAsk {
        history_limit: None,
        trigger: trigger.clone(),
        // The window the automatic trigger measures against, so a fold asked for
        // by hand keeps no more than an automatic one would.
        window: ctx
            .service::<LlmSvc>()
            .map(|p| p.compaction_window())
            .unwrap_or(0),
        used_tokens: log.last_prompt_tokens(),
    };
    // A summary is a model call, and it is the one piece of work between turns
    // that a person can be left waiting on: stopping has to reach it, or a
    // `/compact` they changed their mind about holds the screen at 正在停止 for
    // a whole round-trip. Nothing is applied on a stop — the history is
    // byte-identical, which is what makes abandoning it safe.
    let decision = tokio::select! {
        biased;
        _ = stop.cancelled() => {
            let _ = events.send(AgentEvent::CompactionFailed {
                trigger,
                error: atomcode_kernel::checkpoint::CompactionCheckpointError::stopped(),
            });
            return;
        }
        decided = compaction.compact_attempt(&log, &ask) => decided,
    };
    let diagnostic = decision.diagnostic;
    let committed = match decision.decision {
        Some(decision) => {
            reporting.store(true, std::sync::atomic::Ordering::SeqCst);
            crate::session::apply_compaction(ctx, &log, decision);
            reporting.store(false, std::sync::atomic::Ordering::SeqCst);
            true
        }
        None => false,
    };
    let after = log.derive_messages();
    let (count_after, bytes_after) = measure_compaction_context(&after);
    let _ = events.send(AgentEvent::Compacted {
        diagnostic,
        trigger,
        epoch: 0,
        removed: count_before.saturating_sub(count_after),
        bytes_before,
        bytes_after,
        committed,
        // The conversation as a snapshot holds it: with the system prompt at its
        // head, the way `send_snapshot` answers.
        snapshot: committed.then(|| {
            let mut messages = Vec::new();
            if let Some(prompts) = ctx.service::<crate::seams::SystemPromptSvc>() {
                let system = prompts.render();
                if !system.is_empty() {
                    messages.push(atomcode_kernel::message::Message::system(system));
                }
            }
            messages.extend(crate::session::derive_messages_with_meta(&log.events()));
            SessionSnapshot::new(messages)
        }),
    });
}

// ---- what a running tool reaches ------------------------------------------

/// The driven agent's tools talk to its driver: progress as `ToolProgress`, a
/// question as a `Request` answered like any other.
///
/// Both go through the asker, never through a sender of its own: the asker gives
/// its sender up when the pump stops, and a service holding another one would
/// keep the driver's event stream open for as long as the tree lives.
struct HandleToolDriver {
    session: String,
    asker: Arc<Asker>,
}

impl crate::seams::ToolDriver for HandleToolDriver {
    fn progress(&self, session: &str, call_id: &str) -> atomcode_kernel::tool::ProgressSink {
        if session != self.session {
            return atomcode_kernel::tool::ProgressSink::noop();
        }
        let asker = self.asker.clone();
        let id = call_id.to_string();
        let edit_asker = asker.clone();
        let edit_id = id.clone();
        atomcode_kernel::tool::ProgressSink::with_source_id(
            call_id.to_string(),
            Arc::new(move |message| {
                asker.emit(AgentEvent::ToolProgress {
                    call_id: id.clone(),
                    message,
                });
            }),
        )
        .with_file_edits(Arc::new(move |edit| {
            edit_asker.emit(AgentEvent::ToolFileEdited {
                call_id: edit_id.clone(),
                edit,
            });
        }))
    }

    fn requester(&self, session: &str) -> Option<atomcode_kernel::request::Requester> {
        if session != self.session {
            return None;
        }
        let asker = self.asker.clone();
        Some(atomcode_kernel::request::Requester::from_fn(Arc::new(
            move |kind, payload| {
                let asker = asker.clone();
                Box::pin(async move { asker.request(&kind, payload).await.unwrap_or(Value::Null) })
            },
        )))
    }
}

// ---- the row ------------------------------------------------------------

struct HandleFrontEnd {
    handle: Mutex<Option<AgentHandle>>,
    /// Fires when the pump stops, so `run` returns at the same moment the
    /// handle's task does without either of them owning the join handle.
    done: Mutex<Option<oneshot::Receiver<()>>>,
    initial: Mutex<Option<mpsc::UnboundedSender<AgentCommand>>>,
}

impl AgentHandleSource for HandleFrontEnd {
    fn take(&self) -> Option<AgentHandle> {
        self.handle.lock().expect("handle poisoned").take()
    }
}

#[async_trait]
impl UserInterface for HandleFrontEnd {
    fn describe(&self) -> String {
        "a driver on the other end of an AgentHandle".into()
    }

    async fn run(&self, _ctx: &Context, initial: Option<String>) -> Result<(), String> {
        if let (Some(text), Some(commands)) = (
            initial,
            self.initial.lock().expect("commands poisoned").take(),
        ) {
            let _ = commands.send(AgentCommand::SendMessage {
                text,
                images: Vec::new(),
            });
        }
        let done = self
            .done
            .lock()
            .expect("done poisoned")
            .take()
            .ok_or("this front end can only be run once")?;
        let _ = done.await;
        Ok(())
    }
}

/// One driver's channel pair, made before anything that needs a sending end.
///
/// Whoever asks questions over the wire needs `events` before the pump exists,
/// and the pump needs the receiving ends — so the pair is made first and handed
/// over whole.
pub struct Wire {
    pub commands: mpsc::UnboundedSender<AgentCommand>,
    pub events: mpsc::UnboundedSender<AgentEvent>,
    opening_inputs: bool,
    command_rx: mpsc::UnboundedReceiver<AgentCommand>,
    event_rx: mpsc::UnboundedReceiver<AgentEvent>,
}

pub fn wire() -> Wire {
    let (commands, command_rx) = mpsc::unbounded_channel::<AgentCommand>();
    let (events, event_rx) = mpsc::unbounded_channel::<AgentEvent>();
    Wire {
        commands,
        events,
        opening_inputs: false,
        command_rx,
        event_rx,
    }
}

/// A driver running: the handle to speak through, and the moment it hangs up.
pub struct Driven {
    pub handle: AgentHandle,
    /// The agent behind the handle, for a front end that lives in the same
    /// process and wants its log or its realm without going through the wire.
    pub agent: Arc<Agent>,
    /// Resolves once the pump has stopped: the turn is over and the asker is
    /// closed. What a front end waits on before it returns.
    pub done: oneshot::Receiver<()>,
}

/// Create one agent and drive it through the handle protocol.
///
/// This is the whole of what a driver-protocol front end does, addressable on
/// its own so that a front end living *in* the tree (the full-screen TUI) and
/// one on the far end of a channel (a daemon, a test) run the same pump: the
/// same steering, the same cancel that releases the asker, the same compaction
/// and snapshot ordering behind the turn. A second driver written beside this
/// one drifted on exactly those points, which is why there is no second one.
///
/// `answers` is whoever holds the questions — the handle's own [`Asker`], or a
/// screen that draws them.
pub async fn spawn(
    ctx: &Context,
    wire: Wire,
    answers: Arc<dyn Answers>,
    req: crate::agent::CreateAgent,
) -> Result<Driven, String> {
    // One agent, created here rather than on the first message, so the
    // registry and any `agent/created` observer see it before the driver
    // can send anything. Its log comes with it.
    let agents = ctx.require::<AgentsSvc>().map_err(|e| e.to_string())?;
    let agent = agents.create(ctx, req).await?;
    Ok(attach(ctx, agent, wire, answers, true))
}

/// Drive an agent that already exists — a team member, a delegated child —
/// through the same pump a front end's agent runs on (`docs/adr/0023` §6).
///
/// Its questions are the tree's asker's to hold: stopping it refuses the ones it
/// asked, and nobody else's. The agent keeps a way to reach the pump
/// ([`Agent::command`]) for as long as the returned handle is held; dropping
/// the handle stops the pump, which stops a turn in flight.
pub fn drive(ctx: &Context, agent: Arc<Agent>) -> Driven {
    let mut driven = attach(ctx, agent, wire(), Arc::new(NoAnswers), false);
    // Nothing reads what this pump says — the person follows a member through
    // its facts, on their own connection — so it is not kept for the member's
    // whole life.
    driven.handle.events.close();
    driven
}

fn attach(
    ctx: &Context,
    agent: Arc<Agent>,
    wire: Wire,
    answers: Arc<dyn Answers>,
    owns_answers: bool,
) -> Driven {
    let Wire {
        commands,
        events,
        opening_inputs,
        command_rx,
        event_rx,
    } = wire;

    agent.attach_commands(&commands);
    let session_id = agent.session_id().to_string();
    let manual_compaction = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let projector = Arc::new(Mutex::new(Projector {
        terminal_error: None,
        tools: ctx.service::<ToolsSvc>(),
        ctx_window: ctx
            .service::<LlmSvc>()
            .map(|p| p.context_window())
            .unwrap_or(0),
        batch: None,
        last_prompt_tokens: 0,
        stepped_this_turn: false,
        internal_round: Default::default(),
        usage_round: None,
        manual_compaction: manual_compaction.clone(),
        compacting: None,
        log: Some(agent.session()),
        asked_arguments: HashMap::new(),
    }));

    let terminal_metadata =
        ctx.on_parallel::<crate::events::TurnFinishing>(Arc::new(TerminalMetadata {
            session: session_id.clone(),
            projector: projector.clone(),
        }));
    let out = events.clone();
    let fold = projector.clone();
    // Sessions a driver subscribed to, pushed as they happen. Attached before
    // the projection below, so a subscribed fact reaches the driver ahead of
    // what it is projected into.
    let feed = crate::feed::Feed::new(events.clone());
    let feeding = feed.attach(ctx);
    let stream = ctx.on_emit::<SessionEventCommitted>(move |committed: &Committed| {
        // One handle, one conversation. A delegated child commits to its
        // own log and this listener is above both.
        if committed.session != session_id {
            return;
        }
        let mut projector = fold.lock().expect("projector poisoned");
        // A catalog command can put a message directly in this agent's
        // inbox. A driver sharing the turn needs the actual opening input
        // in order, ahead of the first response, even when it didn't send it.
        // Steers already have their own projection. Never echo injections.
        if opening_inputs
            && !projector.stepped_this_turn
            && matches!(committed.event, SessionEvent::UserMessage { .. })
        {
            let _ = out.send(AgentEvent::Fact(Box::new(committed.clone())));
        }
        // Nor does it hear any other way what the session is called: the name is
        // committed in the background, or by a front end beside it.
        if opening_inputs && matches!(committed.event, SessionEvent::Titled { .. }) {
            let _ = out.send(AgentEvent::Fact(Box::new(committed.clone())));
        }
        let projected = projector.project_at(committed.seq, &committed.event);
        drop(projector);
        for event in projected {
            let _ = out.send(event);
        }
    });

    let tool_session = agent.session_id().to_string();
    let tool_out = events.clone();
    let tool_stream =
        ctx.on_emit::<crate::events::ToolCallChunk>(move |chunk: &crate::events::ToolChunk| {
            if chunk.session == tool_session {
                let _ = tool_out.send(AgentEvent::ToolCallStreaming {
                    index: chunk.index,
                    id: chunk.id.clone(),
                    name: chunk.name.clone(),
                    arguments: chunk.arguments.clone(),
                });
            }
        });

    let (done_tx, done_rx) = oneshot::channel();
    let pump_ctx = ctx.clone();
    let pump_agent = agent.clone();
    let task = tokio::spawn(async move {
        pump(
            pump_ctx,
            pump_agent.clone(),
            answers,
            events,
            command_rx,
            manual_compaction,
            feed,
            owns_answers,
        )
        .await;
        pump_agent.detach_commands();
        // The listener holds a clone of the sender; revoking it is what
        // lets the event channel close, so a driver reading to the end sees
        // the end. Dropping only the local handles would hang it forever.
        stream.dispose();
        tool_stream.dispose();
        terminal_metadata.dispose();
        for listener in feeding {
            listener.dispose();
        }
        let _ = done_tx.send(());
    });

    Driven {
        handle: AgentHandle {
            commands,
            events: event_rx,
            task,
        },
        done: done_rx,
        agent,
    }
}

#[derive(Debug, Deserialize)]
struct HandleRow {
    /// Subscribe to just the user fact opening each turn on this handle.
    #[serde(default)]
    opening_inputs: bool,
    /// How long a question waits before it is treated as unanswered. A driver
    /// that has gone away must not hold a turn open forever.
    #[serde(default = "default_ask_timeout")]
    ask_timeout_secs: u64,
}

fn default_ask_timeout() -> u64 {
    300
}

impl Default for HandleRow {
    fn default() -> Self {
        Self {
            opening_inputs: false,
            ask_timeout_secs: default_ask_timeout(),
        }
    }
}

pub struct AgentHandlePlugin;

#[async_trait]
impl Plugin for AgentHandlePlugin {
    fn name(&self) -> &'static str {
        "ui-handle"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["agents", "agent-loop"]
    }
    fn uses(&self) -> &'static [&'static str] {
        // `approval` because the gate resolves the policy per call rather than
        // capturing it — the same reason the static approval row declares it.
        &[
            "tools",
            "llm",
            "compaction",
            "approval",
            "session-defaults",
            "grants",
            "commands",
        ]
    }
    fn provides(&self) -> &'static [&'static str] {
        // A driver renders prompts and answers them, so it fills the asking
        // seams too — and the standalone rows that would otherwise claim them
        // must stand down. `agent-notice-sink` is the non-persisted display
        // path: the driver's own event channel, so a once-only hint reaches the
        // connected driver without touching the session log.
        &[
            "ui",
            "agent-handle",
            "user-questions",
            "approval",
            "tool-driver",
            "agent-notice-sink",
        ]
    }
    fn description(&self) -> &'static str {
        "drive this harness through the AgentHandle protocol the shipped UIs speak"
    }

    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        mount_handle(ctx, config, true).await
    }
}

/// The `agent-notice-sink` provider: the driver's own event channel.
struct DriverNoticeSink {
    asker: Arc<Asker>,
}

impl crate::seams::AgentNoticeSink for DriverNoticeSink {
    fn describe(&self) -> String {
        "the driver's event channel, for non-persisted display notices".into()
    }
    fn hint(&self, session: &str, detail: String) {
        // One handle, one conversation: the events carry no session, so a
        // member's or a delegated child's hint would read as the lead's.
        let delegated = self
            .asker
            .ctx
            .service::<AgentsSvc>()
            .and_then(|agents| agents.by_session(session))
            .is_some_and(|agent| agent.parent().is_some());
        if !delegated {
            self.asker.emit(AgentEvent::Hint(detail));
        }
    }
}

/// `ui-handle-questions`: the same handle, for a tree whose own rows decide
/// approvals.
///
/// A front end outside the App still has to be asked the questions — they
/// only reach it over the handle — but whether a call needs asking about is the
/// tree's policy, not the connection's. A tree that runs a never-asks policy, or
/// one that turns approvals into questions (`approval-interactive`), keeps that
/// row and mounts this one; `ui-handle` would claim the `approval` seam and
/// fail to start beside it.
pub struct QuestionsHandlePlugin;

#[async_trait]
impl Plugin for QuestionsHandlePlugin {
    fn name(&self) -> &'static str {
        "ui-handle-questions"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["agents", "agent-loop"]
    }
    fn uses(&self) -> &'static [&'static str] {
        &["tools", "llm", "compaction", "session-defaults", "commands"]
    }
    fn provides(&self) -> &'static [&'static str] {
        // `agent-notice-sink` because this row shares `mount_handle` with
        // `ui-handle`, which fills that seam unconditionally — declaring it
        // here keeps the audit honest (ProvidedButNotDeclared) and the capability
        // map complete for a tree mounted on this row.
        &[
            "ui",
            "agent-handle",
            "user-questions",
            "tool-driver",
            "agent-notice-sink",
        ]
    }
    fn description(&self) -> &'static str {
        "the AgentHandle protocol, asking the driver questions; approvals are the tree's own rows"
    }

    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        mount_handle(ctx, config, false).await
    }
}

async fn mount_handle(ctx: &Context, config: &Value, approvals: bool) -> Result<(), String> {
    let row: HandleRow = if config.is_null() {
        HandleRow::default()
    } else {
        serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
    };

    let mut wire = wire();
    wire.opening_inputs = row.opening_inputs;
    let asker = Arc::new(Asker::new(
        ctx.clone(),
        wire.events.clone(),
        Duration::from_secs(row.ask_timeout_secs),
    ));
    // Any agent in the tree asks through this asker. Stopping one — a person's
    // cancel, a parent's cancel reaching a delegated child — or removing it
    // refuses what it is waiting on: a tool parked on an approval nobody will
    // now give never observes the cancel, and its turn would hang.
    let refusing = asker.clone();
    let _ = ctx.on_emit::<crate::events::AgentStatusChanged>(
        move |change: &crate::events::AgentChange| {
            if change.status == crate::agent::AgentStatus::Stopping {
                refusing.refuse_asked_by(&change.session);
            }
        },
    );
    let refusing = asker.clone();
    let _ =
        ctx.on_emit::<crate::events::AgentRemoved>(move |change: &crate::events::AgentChange| {
            refusing.refuse_asked_by(&change.session);
        });
    // The asking seams, filled before anything mounts on top of them: a
    // consumer that resolves `approval` during its own `apply` must find it
    // already there.
    let _ = ctx
        .provide::<UserQuestionsSvc>(asker.clone())
        .map_err(|e| e.to_string())?;
    // The non-persisted display seam, filled alongside the asking seams: the
    // driver's own event channel, so a once-only hint reaches the connected
    // driver without touching the session log (and without coupling a display
    // fact to the session format version).
    let _ = ctx
        .provide::<crate::seams::AgentNoticeSinkSvc>(Arc::new(DriverNoticeSink {
            asker: asker.clone(),
        }))
        .map_err(|e| e.to_string())?;
    if approvals {
        let _ = ctx
            .provide::<crate::seams::ApprovalSvc>(asker.clone())
            .map_err(|e| e.to_string())?;
        // Filling the slot is not gating. Every `approval` provider registers
        // the gate that consults it, and one that forgot would leave a tree
        // where the policy exists, resolves, and is never asked.
        let _ = ctx.on_before_waterfall::<crate::events::ToolsExecute>(
            Arc::new(super::policy::ApprovalGate { ctx: ctx.clone() }),
            false,
        );
    }

    let initial = wire.commands.clone();
    let Driven {
        handle,
        done,
        agent,
    } = spawn(
        ctx,
        wire,
        asker.clone(),
        crate::agent::CreateAgent::root(ctx),
    )
    .await?;
    let _ = ctx
        .provide::<crate::seams::ToolDriverSvc>(Arc::new(HandleToolDriver {
            session: agent.session_id().to_string(),
            asker,
        }))
        .map_err(|e| e.to_string())?;

    let front = Arc::new(HandleFrontEnd {
        handle: Mutex::new(Some(handle)),
        done: Mutex::new(Some(done)),
        initial: Mutex::new(Some(initial)),
    });
    let _ = ctx
        .provide::<AgentHandleSvc>(front.clone())
        .map_err(|e| e.to_string())?;
    let _ = ctx.provide::<UiSvc>(front).map_err(|e| e.to_string())?;
    Ok(())
}

/// The projection, addressable on its own.
///
/// A caller that already has a session's events — a resumed log, a stored
/// transcript, a test — replays them into the same driver events a live turn
/// produces, because it is the same fold.
pub fn replay(events: &[SessionEvent], ctx_window: u32) -> Vec<AgentEvent> {
    let mut projector = Projector {
        terminal_error: None,
        tools: None,
        ctx_window,
        batch: None,
        last_prompt_tokens: 0,
        stepped_this_turn: false,
        internal_round: Default::default(),
        usage_round: None,
        manual_compaction: Default::default(),
        compacting: None,
        log: None,
        asked_arguments: HashMap::new(),
    };
    events
        .iter()
        .flat_map(|event| projector.project(event))
        .collect()
}

/// Ask a driver a question through a handle's protocol, for a caller that has
/// the handle rather than the context.
pub fn question_payload(question: &str, options: &[String]) -> Value {
    build_question_payload(
        None,
        question,
        options
            .iter()
            .map(|label| UserInputOption {
                label: label.clone(),
                description: None,
            })
            .collect(),
    )
}

fn build_question_payload(
    asker: Option<&str>,
    question: &str,
    options: Vec<UserInputOption>,
) -> Value {
    json!(UserInputRequest {
        header: match asker {
            Some(who) => format!("Question · {who}"),
            None => "Question".into(),
        },
        question: question.into(),
        mode: if options.is_empty() {
            UserInputMode::Text
        } else {
            UserInputMode::Single
        },
        options,
        custom: true,
    })
}

#[test]
fn question_payload_keeps_wire_modes_and_return_values() {
    assert_eq!(
        question_payload("why?", &[]),
        json!({
            "header":"Question","question":"why?","mode":"text","options":[],"custom":true
        })
    );
    assert_eq!(
        question_payload("pick", &["yes".into()]),
        json!({
            "header":"Question","question":"pick","mode":"single","options":[{"label":"yes"}],"custom":true
        })
    );
    let named = build_question_payload(
        Some("reviewer"),
        "pick",
        vec![UserInputOption {
            label: "yes".into(),
            description: Some("Approve".into()),
        }],
    );
    assert_eq!(named["header"], "Question · reviewer");
    assert_eq!(
        named["options"],
        json!([{"label":"yes","description":"Approve"}])
    );
}

#[cfg(test)]
mod compaction_tests {
    use super::*;

    /// A compaction whose summary never comes back — the shape of a slow model
    /// call, which is what a `/compact` is.
    struct NeverSummarises;

    #[async_trait]
    impl crate::seams::Compaction for NeverSummarises {
        fn describe(&self) -> String {
            "never answers".into()
        }
        async fn compact(
            &self,
            _log: &crate::session::SessionLog,
            _ask: &crate::seams::CompactionAsk,
        ) -> Option<crate::seams::CompactionDecision> {
            std::future::pending().await
        }
    }

    fn realm(
        session: &str,
        compaction: impl crate::seams::Compaction + 'static,
    ) -> (atomcode_plexus::App, Context) {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::empty(),
        );
        let ctx = app.context();
        let _ = ctx
            .provide::<SessionSvc>(Arc::new(crate::session::SessionLog::new(session)))
            .unwrap();
        let _ = ctx
            .provide::<crate::seams::CompactionSvc>(Arc::new(compaction))
            .unwrap();
        (app, ctx)
    }

    #[tokio::test]
    async fn compacted_events_report_context_relief_when_a_summary_replaces_an_image() {
        use crate::seams::{Compaction, CompactionAsk, CompactionDecision};
        use crate::session::SessionLog;

        struct SummarizesImage;

        #[async_trait]
        impl Compaction for SummarizesImage {
            fn describe(&self) -> String {
                "summarizes the second message".into()
            }

            async fn compact(
                &self,
                _log: &SessionLog,
                _ask: &CompactionAsk,
            ) -> Option<CompactionDecision> {
                Some(CompactionDecision {
                    from: 1,
                    through: 2,
                    summary: "The image shows a settings page.".into(),
                    ..Default::default()
                })
            }
        }

        let (_app, ctx) = realm("lead", SummarizesImage);
        let log = ctx.service::<SessionSvc>().unwrap();
        log.append(SessionEvent::UserMessage {
            turn: 1,
            text: "keep this task".into(),
            images: Vec::new(),
        });
        log.append(SessionEvent::UserMessage {
            turn: 2,
            text: String::new(),
            images: vec![atomcode_kernel::message::ImageContent {
                media_type: "image/png".into(),
                data: "QUJD".into(),
            }],
        });

        let (events, mut heard) = mpsc::unbounded_channel();
        let reporting = std::sync::atomic::AtomicBool::new(false);
        compact(&ctx, &events, None, &reporting, &CancellationToken::new()).await;
        let manual = std::iter::from_fn(|| heard.try_recv().ok())
            .find_map(committed_context_sizes)
            .expect("manual compaction must report its context sizes");
        assert!(manual.1 < manual.0, "{manual:?}");

        let facts = log.events();
        let fact = facts.last().unwrap();
        assert!(matches!(fact.event, SessionEvent::Compacted { .. }));
        let mut projector = Projector {
            terminal_error: None,
            tools: None,
            ctx_window: 0,
            batch: None,
            last_prompt_tokens: 0,
            stepped_this_turn: false,
            internal_round: Default::default(),
            usage_round: None,
            manual_compaction: Default::default(),
            compacting: None,
            log: Some(log),
            asked_arguments: HashMap::new(),
        };
        let projected = projector
            .project_at(fact.seq, &fact.event)
            .into_iter()
            .find_map(committed_context_sizes)
            .expect("the projected compaction must report its context sizes");
        assert_eq!(projected, manual);
    }

    fn committed_context_sizes(event: AgentEvent) -> Option<(usize, usize)> {
        match event {
            AgentEvent::Compacted {
                bytes_before,
                bytes_after,
                committed: true,
                ..
            } => Some((bytes_before, bytes_after)),
            _ => None,
        }
    }

    /// A summary the person stopped ends, and says so.
    ///
    /// The negative control is the same call without the stop: it is still
    /// waiting when the test gives up, which is what a person used to watch —
    /// `/compact`, a change of mind, and 正在停止 for the length of a model
    /// round-trip (and, before the pump ran this beside itself, a pump that
    /// could not even read the stop off its channel).
    #[tokio::test]
    async fn a_summary_the_person_stopped_ends_and_says_so() {
        let (_app, ctx) = realm("lead", NeverSummarises);
        let reporting = std::sync::atomic::AtomicBool::new(false);

        let (events, mut heard) = mpsc::unbounded_channel();
        let running = CancellationToken::new();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(200),
                compact(&ctx, &events, None, &reporting, &running),
            )
            .await
            .is_err(),
            "the control: a summary nobody stopped is still being written"
        );

        let (events, mut heard_after) = mpsc::unbounded_channel();
        let stopped = CancellationToken::new();
        stopped.cancel();
        tokio::time::timeout(
            Duration::from_secs(2),
            compact(&ctx, &events, None, &reporting, &stopped),
        )
        .await
        .expect("a stopped summary must not keep the caller waiting");

        assert!(matches!(
            heard.try_recv(),
            Ok(AgentEvent::CompactionStarted { .. })
        ));
        assert!(matches!(
            heard_after.try_recv(),
            Ok(AgentEvent::CompactionStarted { .. })
        ));
        assert!(
            matches!(
                heard_after.try_recv(),
                Ok(AgentEvent::CompactionFailed { .. })
            ),
            "a compaction that did not happen is said, not silently dropped"
        );
    }
}

#[cfg(test)]
mod asking_tests {
    use super::*;

    fn realm_of(ctx: &Context, session: &str) -> Context {
        let realm = ctx.isolate();
        let _ = realm
            .provide::<SessionSvc>(Arc::new(crate::session::SessionLog::new(session)))
            .unwrap();
        realm
    }

    /// Stopping one agent refuses the questions it asked and nobody else's
    /// (`docs/adr/0023` §6): a teammate's approval is not withdrawn by
    /// stopping someone else.
    #[tokio::test]
    async fn stopping_one_agent_refuses_only_its_own_questions() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::empty(),
        );
        let ctx = app.context();
        let (events, _rx) = mpsc::unbounded_channel();
        let asker = Arc::new(Asker::new(ctx.clone(), events, Duration::ZERO));

        let ask = |session: &str| {
            let asker = asker.clone();
            let realm = realm_of(&ctx, session);
            tokio::spawn(crate::agent::as_agent(realm, async move {
                asker.request("approval", Value::Null).await
            }))
        };
        let lead = ask("lead");
        let member = ask("lead/scout");
        for _ in 0..100 {
            if asker.pending.lock().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(asker.pending.lock().unwrap().len(), 2);

        asker.refuse_asked_by("lead/scout");
        // A refusal is a null answer, which every caller reads as "no".
        assert_eq!(
            member.await.unwrap(),
            Some(Value::Null),
            "the stopped agent's question"
        );
        assert!(!lead.is_finished(), "the other agent is still asking");

        let id = *asker.pending.lock().unwrap().keys().next().unwrap();
        assert!(asker.answer(id, json!("allow")));
        assert_eq!(lead.await.unwrap(), Some(json!("allow")));
    }
    /// `approval/requested` is said when a person is really asked: not for an
    /// approval Auto mode settles, and still for one that needs the person's
    /// explicit word. Other kinds of question are not approvals.
    #[tokio::test]
    async fn an_approval_is_announced_only_when_someone_is_asked() {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::empty(),
        );
        let ctx = app.context();
        let modes = crate::seams::Modes::default();
        let auto = modes.auto.clone();
        let _modes = ctx
            .provide::<crate::seams::ModesSvc>(Arc::new(modes))
            .unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let sink = heard.clone();
        let _listener =
            ctx.on_emit::<crate::events::ApprovalRequested>(move |request: &ApprovalRequest| {
                sink.lock().unwrap().push(request.call_id.clone());
            });
        let (events, mut driver) = mpsc::unbounded_channel();
        let asker = Arc::new(Asker::new(ctx.clone(), events, Duration::ZERO));
        let answering = asker.clone();
        tokio::spawn(async move {
            while let Some(event) = driver.recv().await {
                if let AgentEvent::Request { id, .. } = event {
                    answering.answer(id, json!({"decision": "allow"}));
                }
            }
        });
        let ask = |id: &str| json!({"call_id": id, "tool": "bash", "args": "{}"});

        asker.request(APPROVAL_KIND, ask("asked")).await;
        asker
            .request(REQUEST_USER_INPUT_KIND, ask("question"))
            .await;
        auto.store(true, Ordering::Release);
        asker.request(APPROVAL_KIND, ask("auto")).await;
        let mut explicit = ask("explicit");
        explicit["requires_explicit_approval"] = true.into();
        asker.request(APPROVAL_KIND, explicit).await;

        assert_eq!(*heard.lock().unwrap(), ["asked", "explicit"]);
    }
}
