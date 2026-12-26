//! History compaction written by the utility model.
//!
//! `compaction-tail` (in `loop_policy.rs`) folds the history away by *listing*
//! what happened, model-free. That is the right default — a compactor that needs
//! a model call cannot run when the provider is the thing that is failing — but a
//! written summary carries far more of the session's substance for the same
//! number of tokens.
//!
//! This row is the other half of the same seam. It folds the *same* span (the
//! boundary is `settled_span`, shared with the model-free strategy so the two
//! cannot disagree about what was compacted) and asks `llm-utility` to rewrite
//! the digest as a summary. Every way the model can fail to help — no utility
//! provider mounted, the call errors, it times out, it answers nothing — falls
//! back to the model-free text, so a compaction always produces a summary.
//!
//! Opt-in, by patch: one `[[remove]]` of `compaction-tail` and one `[[insert]]`
//! of `compaction-summary` (plus a provider for `llm-utility`). One seam has one
//! provider, so this replaces that row rather than joining it.
//!
//! Also here, for any strategy to use: the first rung of an overflow — long tool
//! output shown as a stub — and [`decide_with_strategy`], which runs a kernel
//! [`CompactionStrategy`] against the log, so a policy written for a
//! conversation of messages decides a tree's compaction unchanged.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use atomcode_kernel::message::{CompactTrigger, CompactionStrategy, CompactionView, Message, Role};
use atomcode_kernel::provider::ChatOptions;
use atomcode_kernel::stream::StreamEvent;
use atomcode_plexus::{Context, Plugin};
use futures::StreamExt;
use serde_json::Value;

use crate::seams::{Compaction, CompactionAsk, CompactionDecision, CompactionSvc, LlmUtilitySvc};
use crate::session::{LoggedEvent, Provenance, RewrittenText, SessionEvent, SessionLog};

use super::loop_policy;

fn parse<T: for<'de> serde::Deserialize<'de> + Default>(config: &Value) -> Result<T, String> {
    if config.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))
}

const SUMMARY_SYSTEM: &str = "You compress the earlier part of an engineering session into a \
short handover note for whoever continues it. Keep what a continuation needs: what was asked, \
decisions made, files and commands that mattered, and anything still unresolved. When the notes \
open with an earlier summary, update it: keep what is still true and fold in what came after. \
Drop pleasantries and repetition. Write plainly, in the language of the session, with no preamble \
and no closing offer to help.";

/// A model-written summary, with the model-free list as its floor.
struct SummarisingCompaction {
    ctx: Context,
    keep_turns: u64,
    max_tokens: u32,
    timeout: Duration,
}

impl SummarisingCompaction {
    /// Ask the utility model to summarize `digest`. `None` on any failure, so the
    /// caller falls back — a summary is never worth failing a turn over.
    async fn ask(&self, digest: &str) -> Option<String> {
        // Resolved per call, so a patch that swaps the utility model applies to
        // the next compaction without remounting this row.
        let provider = self.ctx.service::<LlmUtilitySvc>()?;
        let prompt = vec![
            Message::system(SUMMARY_SYSTEM),
            Message::user(digest.to_string()),
        ];
        let options = ChatOptions {
            max_tokens: Some(self.max_tokens),
            ..ChatOptions::default()
        };
        let call = async {
            let mut stream = provider.chat_stream(&prompt, &[], &options).await.ok()?;
            let mut out = String::new();
            while let Some(event) = stream.next().await {
                if let StreamEvent::TextDelta(text) = event {
                    out.push_str(&text);
                }
            }
            let trimmed = out.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        tokio::time::timeout(self.timeout, call)
            .await
            .ok()
            .flatten()
    }
}

#[async_trait]
impl Compaction for SummarisingCompaction {
    fn describe(&self) -> String {
        format!(
            "keep the last {} turn(s), summarize the rest with the utility model",
            self.keep_turns
        )
    }

    fn calls_model(&self, log: &SessionLog, ask: &CompactionAsk) -> bool {
        self.ctx.service::<LlmUtilitySvc>().is_some()
            && stub_on_overflow(log, ask).is_none()
            && loop_policy::settled_span(log, self.keep_turns).is_some()
    }

    async fn compact(&self, log: &SessionLog, ask: &CompactionAsk) -> Option<CompactionDecision> {
        if let Some(stubbed) = stub_on_overflow(log, ask) {
            return Some(stubbed);
        }
        let span = loop_policy::settled_span(log, self.keep_turns)?;
        let summary = match self.ask(&span.digest()).await {
            Some(written) => format!("=== EARLIER IN THIS SESSION ===\n{written}\n"),
            // The floor. Same text the model-free row would have produced, so a
            // provider that is down degrades the *quality* of the summary and
            // nothing else.
            None => loop_policy::listed_summary(&span),
        };
        Some(CompactionDecision::fold(span.through, summary))
    }
}

#[derive(Debug, serde::Deserialize)]
struct SummaryRow {
    #[serde(default = "default_keep")]
    keep_turns: u64,
    #[serde(default = "default_tokens")]
    max_tokens: u32,
    #[serde(default = "default_timeout")]
    timeout_secs: u64,
    /// When to compact, shared with the model-free row so swapping the strategy
    /// does not change the pressure that triggers it.
    #[serde(default = "default_threshold")]
    threshold: f32,
    /// What the first request of a resumed session does about its stored
    /// history, shared with the model-free row for the same reason. Read from
    /// `[compaction].resume_policy`.
    #[serde(default = "default_resume_policy")]
    resume_policy: String,
}

fn default_resume_policy() -> String {
    "prompt".to_string()
}

fn default_keep() -> u64 {
    2
}
fn default_tokens() -> u32 {
    1024
}
fn default_timeout() -> u64 {
    60
}
fn default_threshold() -> f32 {
    0.75
}

impl Default for SummaryRow {
    fn default() -> Self {
        Self {
            keep_turns: default_keep(),
            max_tokens: default_tokens(),
            timeout_secs: default_timeout(),
            threshold: default_threshold(),
            resume_policy: default_resume_policy(),
        }
    }
}

pub struct CompactionSummaryPlugin;

#[async_trait]
impl Plugin for CompactionSummaryPlugin {
    fn name(&self) -> &'static str {
        "compaction-summary"
    }
    fn uses(&self) -> &'static [&'static str] {
        // `compaction` because it fills that slot; `llm` for the context window
        // the trigger measures against; `llm-utility` for the summary itself;
        // `agent-notice-sink` for what the trigger says about a resumed session.
        &["compaction", "llm", "llm-utility", "agent-notice-sink"]
    }
    fn provides(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    fn description(&self) -> &'static str {
        "history compaction summarized by the utility model, falling back to the model-free list"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: SummaryRow = parse(config)?;
        let _ = ctx
            .provide::<CompactionSvc>(Arc::new(SummarisingCompaction {
                ctx: ctx.clone(),
                keep_turns: row.keep_turns,
                max_tokens: row.max_tokens,
                timeout: Duration::from_secs(row.timeout_secs),
            }))
            .map_err(|e| e.to_string())?;
        // The same trigger the model-free row mounts. Without it a swapped-in
        // strategy would be one that never fires.
        loop_policy::mount_compaction_trigger_with_policy(
            ctx,
            row.threshold,
            None,
            loop_policy::ResumePolicy::parse(&row.resume_policy),
        );
        Ok(())
    }
}

// ---- the first rung of an overflow --------------------------------------

/// Tool output at or below this many bytes is left as it is.
const WORTH_STUBBING: usize = 500;

/// On an overflow, show long tool output as a compact stub.
///
/// The cheapest thing that shrinks a request without losing what was asked or
/// decided — and the only thing that helps a turn that overflowed on its own
/// output, which has nothing *settled* for a fold to take. `None` for any other
/// trigger, or when every long result already is a stub.
pub fn stub_on_overflow(log: &SessionLog, ask: &CompactionAsk) -> Option<CompactionDecision> {
    if !matches!(ask.trigger, CompactTrigger::Overflow { .. }) {
        return None;
    }
    let traced = log.read_events(crate::session::derive_traced);
    let names: std::collections::HashMap<&str, &str> = traced
        .iter()
        .flat_map(|t| t.message.tool_calls.iter())
        .map(|call| (call.id.as_str(), call.name.as_str()))
        .collect();
    // What came after the model's last message it has not read yet. Folding that
    // makes it ask again, so it goes only when nothing else is left to fold.
    let unseen = traced
        .iter()
        .rposition(|t| t.message.role == Role::Assistant)
        .map_or(traced.len(), |i| i + 1);
    let (seen, unseen) = traced.split_at(unseen);
    let rewrites: Vec<RewrittenText> = [seen, unseen]
        .into_iter()
        .map(|part| stubs(part, &names))
        .find(|rewrites| !rewrites.is_empty())?;
    Some(CompactionDecision {
        rewrites,
        ..CompactionDecision::default()
    })
}

fn stubs(
    traced: &[crate::session::TracedMessage],
    names: &std::collections::HashMap<&str, &str>,
) -> Vec<RewrittenText> {
    traced
        .iter()
        .filter(|t| t.message.role == Role::Tool && t.message.text.len() > WORTH_STUBBING)
        .filter_map(|t| {
            let Provenance::Event(seq) = t.source else {
                return None;
            };
            let text = atomcode_capabilities::compaction::build_compact_stub(
                t.message
                    .tool_call_id
                    .as_deref()
                    .and_then(|id| names.get(id).copied())
                    .unwrap_or("tool"),
                &t.message.text,
                !t.message.is_error,
            );
            // A no-op would keep returning this rung instead of letting
            // the compactor proceed to folding the settled history.
            (text.len() < t.message.text.len()).then_some(RewrittenText { seq, text })
        })
        .collect()
}

// ---- a kernel strategy, deciding against the log ------------------------

/// The conversation a kernel strategy is shown, and where each message came from.
struct StrategyView {
    messages: Vec<Message>,
    sources: Vec<Provenance>,
    /// The protected head: through the first real request.
    floor: usize,
    parent: Option<atomcode_kernel::message::ParentPromptContext>,
}

impl StrategyView {
    /// The projection, laid out the way a kernel conversation keeps it.
    ///
    /// A strategy protects the first request and looks for the summary it wrote
    /// last just below it, as a synthetic user message. The log projects that
    /// summary as a note at the head, so it moves under the first request. `None`
    /// when nothing was ever asked.
    fn of(events: &[LoggedEvent], sent: Option<crate::session::SentPrompt>) -> Option<Self> {
        use atomcode_kernel::message::{ParentPromptContext, ParentPromptReplay};
        let traced = crate::session::derive_traced(events);
        let parent = sent.and_then(|sent| {
            let system_messages = sent
                .messages
                .iter()
                .take_while(|message| message.role == Role::System && !message.synthetic)
                .count();
            let matched = traced
                .iter()
                .zip(&sent.messages[system_messages..])
                .take_while(|(projected, sent)| &projected.message == *sent)
                .count();
            // The strategy moves summary notes under the first user message,
            // while the wire projection keeps their original positions. A
            // cut agrees with the wire prefix if every moved note is included.
            let through_summaries = traced
                .iter()
                .rposition(|message| matches!(message.source, Provenance::Summary(_)))
                .map_or(0, |index| index + 1);
            (matched > 0 && matched >= through_summaries).then_some(ParentPromptContext {
                tools: sent.tools,
                replay: Some(ParentPromptReplay {
                    messages: sent.messages,
                    system_messages,
                    history: through_summaries..=matched,
                    reasoning_effort: sent.reasoning_effort,
                }),
            })
        });
        let (summaries, rest): (Vec<_>, Vec<_>) = traced
            .into_iter()
            .partition(|t| matches!(t.source, Provenance::Summary(_)));
        // The first request is the person's — or, in a team member's log, the
        // lead's first delegation: another agent's message, projected as a
        // note, but the work this conversation is for. Whichever came first: a
        // person speaking to a member later must not protect all before it.
        let first = rest.iter().position(|t| {
            t.message.role == Role::User
                && (!t.message.synthetic
                    || matches!(t.source, Provenance::Derived(seq) if is_peer(events, seq)))
        })?;
        let mut ordered = Vec::with_capacity(rest.len() + summaries.len());
        let mut rest = rest.into_iter();
        ordered.extend(rest.by_ref().take(first + 1));
        ordered.extend(summaries.into_iter().map(|mut summary| {
            summary.message.role = Role::User;
            summary
        }));
        ordered.extend(rest);
        let (messages, sources): (Vec<_>, Vec<_>) =
            ordered.into_iter().map(|t| (t.message, t.source)).unzip();
        // Through the first request — what `Conversation::sacred_floor` keeps,
        // for a request it would not count as one too.
        let floor = first + 1;
        Some(Self {
            messages,
            sources,
            floor,
            parent,
        })
    }

    fn kernel_view(&self, ask: &CompactionAsk) -> CompactionView<'_> {
        CompactionView {
            messages: &self.messages,
            trigger: ask.trigger.clone(),
            ctx_window: ask.window,
            used_tokens: ask.used_tokens,
            utilization: if ask.window == 0 {
                0.0
            } else {
                ask.used_tokens as f32 / ask.window as f32
            },
            sacred_floor: self.floor,
            parent: self.parent.clone(),
        }
    }
}

/// Whether the fact at `seq` is another agent's message.
/// What a person is told when the summary failed and only tool output was cut.
fn degraded_text(
    messages: &[Message],
    rewrites: &[(usize, String)],
    reason: atomcode_kernel::message::CompactionDiagnostic,
) -> String {
    let before: usize = messages.iter().map(Message::compaction_size).sum();
    let saved: usize = rewrites
        .iter()
        .filter_map(|(index, text)| {
            let old = messages.get(*index)?.text.len();
            Some(old.saturating_sub(text.len()))
        })
        .sum();
    atomcode_config::i18n::format_compaction_diagnostic(
        reason.code(),
        before,
        before.saturating_sub(saved),
        true,
    )
}

fn is_peer(events: &[LoggedEvent], seq: crate::session::SeqNo) -> bool {
    events
        .binary_search_by_key(&seq, |logged| logged.seq)
        .is_ok_and(|index| {
            matches!(
                events[index].event,
                SessionEvent::Injected {
                    origin: atomcode_kernel::session::InjectionOrigin::Peer { .. },
                    ..
                }
            )
        })
}

/// Whether `strategy` would write a summary for this ask — the slow path.
pub fn strategy_would_summarize(
    strategy: &dyn CompactionStrategy,
    log: &SessionLog,
    ask: &CompactionAsk,
) -> bool {
    log.read_events(|events| StrategyView::of(events, None))
        .is_some_and(|view| strategy.will_summarize(&view.kernel_view(ask)))
}

/// Run a kernel compaction strategy against the log, and say what it decided in
/// the log's terms.
///
/// The kernel applied a strategy's plan under invariants it owned; the same
/// invariants hold here, against what the model would see:
///
/// - the protected head is never drained or rewritten;
/// - a cut never leaves a tool result whose call it removed;
/// - a plan that does not leave the conversation strictly smaller is refused,
///   so a summary longer than what it replaces never lands.
///
/// An explicitly model-free drain is folded under the list rather than dropped.
/// A configured summarizer failure retains history and carries a diagnostic.
pub async fn decide_with_strategy(
    strategy: &dyn CompactionStrategy,
    log: &SessionLog,
    ask: &CompactionAsk,
) -> Option<CompactionDecision> {
    attempt_with_strategy(strategy, log, ask).await.decision
}

/// Same invariant-checked decision, retaining display-only diagnostics on refusal.
pub async fn attempt_with_strategy(
    strategy: &dyn CompactionStrategy,
    log: &SessionLog,
    ask: &CompactionAsk,
) -> crate::seams::CompactionAttempt {
    attempt_with_sent_prompt(strategy, log, ask, None).await
}

/// The same decision, with access to the last prompt sent through the exact
/// adapter doing the summary. Both automatic and manual compaction use it.
pub async fn attempt_with_sent_prompt(
    strategy: &dyn CompactionStrategy,
    log: &SessionLog,
    ask: &CompactionAsk,
    provider: Option<&Arc<dyn atomcode_kernel::provider::LlmProvider>>,
) -> crate::seams::CompactionAttempt {
    use crate::seams::CompactionAttempt;
    use atomcode_kernel::message::CompactionDiagnostic;
    let events = log.events();
    let sent = provider.and_then(|provider| log.sent_prompt(provider));
    let Some(view) = StrategyView::of(&events, sent) else {
        // Nothing in the log reads as a request to keep at the head, so no
        // strategy can be shown the conversation. Said, because it looks
        // exactly like a conversation with nothing to compact.
        tracing::warn!(
            session_id = log.id(),
            events = events.len(),
            "compaction skipped: no request to keep at the head of the conversation"
        );
        return CompactionAttempt::default();
    };
    let held = log.failed_summary();
    let plan = strategy.plan(&view.kernel_view(ask)).await;
    let diagnostic = plan.diagnostic;
    match diagnostic {
        Some(CompactionDiagnostic::NotSmaller) => {}
        // A strategy told to hold back repeats the old reason; that is not a new
        // failure, and must not keep extending the hold.
        Some(reason) if held != Some(reason) => log.note_summary(Some(reason)),
        Some(_) => {}
        None if plan.summary.is_some() => log.note_summary(None),
        None => {}
    }

    let len = view.messages.len();
    let floor = view.floor.min(len);
    let drain_from = plan.drain_from.max(floor).min(len);
    let drain_to = plan.drain_to.min(len).max(drain_from);
    let mut decision = CompactionDecision {
        note: match (plan.resume_note, diagnostic) {
            // The strategy's own wording is for a model and in one language.
            (Some(_), Some(reason)) => Some(degraded_text(&view.messages, &plan.rewrites, reason)),
            (note, _) => note,
        },
        ..CompactionDecision::default()
    };

    if drain_to > drain_from {
        let seqs = |range: std::ops::Range<usize>| {
            view.sources[range]
                .iter()
                .filter(|source| !matches!(source, Provenance::Summary(_)))
                .map(Provenance::seq)
                .collect::<Vec<_>>()
        };
        let from = seqs(0..drain_from).into_iter().max().unwrap_or(0);
        let through = match seqs(drain_to..len).into_iter().min() {
            Some(first_kept) => first_kept - 1,
            None => events.last().map(|e| e.seq).unwrap_or(0),
        };
        if let Some(through) = keep_calls_with_results(&view, from, through) {
            decision.from = from;
            decision.through = through;
            decision.summary = plan.summary.unwrap_or_else(|| {
                // The summaries go back to the note they are in the log, so the
                // list carries a model-free one too — it has no sentinel to be
                // recognized by.
                let drained: Vec<Message> = (drain_from..drain_to)
                    .map(|index| {
                        let mut message = view.messages[index].clone();
                        if matches!(view.sources[index], Provenance::Summary(_)) {
                            message.role = Role::System;
                        }
                        message
                    })
                    .collect();
                loop_policy::listed_summary(&loop_policy::CompactedSpan::from_messages(
                    through, &drained,
                ))
            });
        }
    }

    for (index, text) in plan.rewrites {
        if index < floor || index >= len || (drain_from..drain_to).contains(&index) {
            continue;
        }
        if let Provenance::Event(seq) = view.sources[index] {
            if seq > decision.from && seq <= decision.through {
                continue;
            }
            decision.rewrites.push(RewrittenText { seq, text });
        }
    }

    if decision.is_empty() {
        return CompactionAttempt {
            decision: None,
            diagnostic,
        };
    }
    let before = context_size(&crate::session::derive_messages(&events));
    let projected = crate::session::derive_messages(&with_decision(events, &decision));
    // The kernel owns visibility (including retention and rewinds). Refuse
    // an unexpected orphan even if the planning view could not predict it.
    if decision.through != 0 {
        let mut called = std::collections::HashSet::new();
        for message in &projected {
            called.extend(message.tool_calls.iter().map(|call| call.id.as_str()));
            if message.role == Role::Tool
                && message
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|id| !called.contains(id))
            {
                return CompactionAttempt {
                    decision: None,
                    diagnostic,
                };
            }
        }
    }
    // Source-order mapping and pairing protection can move the cut. Refuse
    // a lossy fallback if the actual log projection still cannot be sent.
    if decision.through != 0 && diagnostic == Some(CompactionDiagnostic::SummaryIncomplete) {
        if let Some(limit) = ask.history_limit {
            let replay = provider.is_none_or(|p| p.replays_reasoning());
            let size: u64 = projected
                .iter()
                .map(|m| u64::from(m.estimate_wire_tokens(replay)))
                .sum();
            if size >= u64::from(limit) {
                return CompactionAttempt {
                    decision: None,
                    diagnostic,
                };
            }
        }
    }
    if context_size(&projected) < before {
        CompactionAttempt {
            decision: Some(decision),
            diagnostic,
        }
    } else {
        CompactionAttempt {
            decision: None,
            diagnostic: diagnostic.or(Some(CompactionDiagnostic::NotSmaller)),
        }
    }
}

/// Where a cut can go without leaving a result whose call it removed. `None`
/// when no cut above `from` can.
fn keep_calls_with_results(
    view: &StrategyView,
    from: crate::session::SeqNo,
    mut through: crate::session::SeqNo,
) -> Option<crate::session::SeqNo> {
    // The projection delays notes and image carriers, never tool results.
    // Pair each real result with the latest visible call (IDs can be reused).
    // Cancellation placeholders are derived afresh from surviving calls.
    let mut calls = std::collections::HashMap::new();
    let mut pairs = Vec::new();
    for (message, source) in view.messages.iter().zip(&view.sources) {
        let Provenance::Event(seq) = *source else {
            continue;
        };
        for call in &message.tool_calls {
            calls.insert(call.id.as_str(), seq);
        }
        if message.role == Role::Tool {
            if let Some(id) = message.tool_call_id.as_deref() {
                pairs.push((seq, calls.get(id).copied()));
            }
        }
    }
    // Moving left can only expose earlier results. One reverse sweep
    // handles cascading cuts without cloning and reprojecting each trial.
    for (result, call) in pairs.into_iter().rev() {
        if result <= through {
            break;
        }
        let call = call?;
        if call > from && call <= through {
            through = call - 1;
        }
    }
    (through > from).then_some(through)
}

/// Consume the private planning snapshot, never the live log.
fn with_decision(mut events: Vec<LoggedEvent>, decision: &CompactionDecision) -> Vec<LoggedEvent> {
    let mut seq = events.last().map(|e| e.seq).unwrap_or(0);
    if !decision.rewrites.is_empty() {
        seq += 1;
        events.push(LoggedEvent {
            seq,
            at: 0,
            event: SessionEvent::MessagesRewritten {
                turn: 0,
                texts: decision.rewrites.clone(),
            },
        });
    }
    if decision.through != 0 {
        seq += 1;
        events.push(LoggedEvent {
            seq,
            at: 0,
            event: SessionEvent::Compacted {
                turn: 0,
                through: decision.through,
                summary: decision.summary.clone(),
                from: decision.from,
            },
        });
    }
    events
}

fn context_size(messages: &[Message]) -> usize {
    messages.iter().map(Message::compaction_size).sum()
}

#[cfg(test)]
mod cut_tests {
    use super::*;

    #[test]
    fn retreat_cascades_and_uses_the_latest_call_with_a_reused_id() {
        let call = |id: &str| {
            Message::assistant(
                "",
                vec![atomcode_kernel::tool::ToolCall {
                    id: id.into(),
                    name: "bash".into(),
                    arguments: "{}".into(),
                }],
            )
        };
        let result = |id: &str| Message::tool_result(id, "ok", false);
        let view = StrategyView {
            messages: vec![
                call("a"),
                result("a"),
                call("a"),
                call("b"),
                result("a"),
                result("b"),
            ],
            sources: (1..=6).map(Provenance::Event).collect(),
            floor: 0,
            parent: None,
        };
        assert_eq!(keep_calls_with_results(&view, 1, 5), Some(2));
        assert_eq!(keep_calls_with_results(&view, 2, 5), None);
        assert_eq!(keep_calls_with_results(&view, 1, 6), Some(6));
    }
}
