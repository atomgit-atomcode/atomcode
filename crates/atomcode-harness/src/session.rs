//! The session log: an append-only stream of facts, and the projections derived
//! from it.
//!
//! # Model-visible is logged
//!
//! Everything that reaches a model request must be reconstructible from this
//! log. That is not a style preference — it is what makes resume, fork,
//! transcript, telemetry and compaction derivable rather than separately
//! maintained. A new kind of model-visible input therefore means a new
//! [`SessionEvent`] variant, never a side channel the loop reads and the log
//! never saw. [`assert_model_visible_is_logged`] states the invariant, and the
//! loop's tests hold it.
//!
//! # Why events instead of messages
//!
//! `Vec<Message>` cannot express what a UI and a compactor both need: the raw
//! chunks a renderer replays while a round streams (they leave once its message
//! settles it — `settle_transients`), the boundary a compactor cut at, the
//! provenance of an injected reminder. `derive_messages` projects the model's view *out* of the
//! log; the log keeps the rest.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use atomcode_kernel::message::{CompactionDiagnostic, Message};
use atomcode_kernel::provider::{LlmProvider, ReasoningEffort};
use atomcode_kernel::tool::ToolDef;

/// The vocabulary lives in the kernel (`docs/adr/0024` §6); re-exported whole so
/// every `crate::session::…` path keeps working.
pub use atomcode_kernel::session::*;

/// The append-only log.
///
/// The only writer is whoever holds the service; readers project. Appending
/// returns the assigned [`SeqNo`] so a caller can reference the exact fact it
/// just recorded (a compaction boundary, a persistence cursor).
pub struct SessionLog {
    // A reverse RPC may commit concurrently with the model loop. Keep sequence
    // allocation and synchronous persistence in the same order. Listeners may
    // commit derived facts recursively on the publishing thread.
    publication: parking_lot::ReentrantMutex<()>,
    header: SessionHeader,
    events: RwLock<Vec<LoggedEvent>>,
    next_seq: AtomicU64,
    turn: AtomicU64,
    /// What stamps a record with when it was committed.
    clock: Arc<dyn atomcode_kernel::clock::WallClock>,
    /// The last request's size as the provider measured it, beside this side's
    /// estimate of the same request. Not a fact: nothing model-visible, and a
    /// resumed log simply starts without one.
    prompt_anchor: Mutex<Option<PromptAnchor>>,
    /// The last successful, text-only prompt actually sent. This is request
    /// cache state, derived independently of and never written into the log.
    sent_prompt: Mutex<Option<SentPrompt>>,
    /// The summary that failed last, while it still counts. Not a fact either:
    /// it only keeps the same turn from waiting for the same failure again.
    failed_summary: Mutex<Option<FailedSummary>>,
}

struct FailedSummary {
    turn: u64,
    at: tokio::time::Instant,
    reason: CompactionDiagnostic,
}

/// How long a failed summary keeps the rest of its turn from asking for another.
/// A new turn asks at once.
const FAILED_SUMMARY_HOLD: std::time::Duration = std::time::Duration::from_secs(5 * 60);

#[derive(Clone)]
pub(crate) struct SentPrompt {
    pub provider: std::sync::Weak<dyn LlmProvider>,
    pub messages: Arc<Vec<Message>>,
    pub tools: Arc<[ToolDef]>,
    pub reasoning_effort: Option<ReasoningEffort>,
}

/// One request sized twice: by the provider (`measured`) and by the local
/// byte estimate (`estimated`), as sent through one `provider`.
///
/// While the history only grows, the next request is that one plus what was
/// appended since, so `measured + (estimate now − estimated)` sizes it with only
/// the appended part estimated. The estimate's error — CJK and JSON
/// undercounted, thinking the adapter drops overcounted, the system prompt and
/// tool schemas not counted at all — then stays with the measurement instead of
/// compounding over hundreds of rounds.
///
/// Only while it only grows: once a compaction, a stub, a rewrite or an undo
/// takes something out, what left is priced at the estimate's error, not the
/// provider's — a thinking-heavy history overcounted 2× would project its
/// remainder at nothing. [`SessionLog::prompt_anchor`] stops answering then,
/// until the next measured request sets a new one.
#[derive(Clone, Debug)]
pub struct PromptAnchor {
    /// The adapter the request went through. Weak, so a swapped-out provider's
    /// address is never reused for another while this compares against it: a
    /// new provider — another account, protocol or reasoning policy for the
    /// same model name — is a new wire format and is not projected.
    pub provider: std::sync::Weak<dyn atomcode_kernel::provider::LlmProvider>,
    pub measured: u64,
    pub estimated: u64,
    /// The last fact in the log when the measured request was assembled.
    pub through: SeqNo,
}

/// A request size projected from a [`PromptAnchor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Projection {
    /// Measured plus the estimated change.
    pub size: u64,
    /// The part of `size` only estimated — what an error margin is for.
    pub unmeasured: u64,
}

impl PromptAnchor {
    /// The size of a request through `provider` that estimates at
    /// `estimated`, or `None` when this anchor was measured through another.
    pub fn project(
        &self,
        provider: &Arc<dyn atomcode_kernel::provider::LlmProvider>,
        estimated: u64,
    ) -> Option<Projection> {
        if !std::ptr::addr_eq(self.provider.as_ptr(), Arc::as_ptr(provider)) {
            return None;
        }
        Some(Projection {
            size: self
                .measured
                .saturating_add(estimated)
                .saturating_sub(self.estimated),
            unmeasured: estimated.saturating_sub(self.estimated),
        })
    }
}

/// Whether `event` takes something out of what the model is shown, rather
/// than adding to it.
fn removes_history(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::Compacted { .. }
            | SessionEvent::ToolResultsStubbed { .. }
            | SessionEvent::MessagesRewritten { .. }
            | SessionEvent::Rewound { .. }
            | SessionEvent::Interrupted { undone: true, .. }
    )
}

impl SessionLog {
    /// Serialize a conditional append with other publishers, including rewind.
    /// The closure may call `commit` on this log before releasing the hold.
    pub fn with_publication<T>(&self, publish: impl FnOnce() -> T) -> T {
        let _hold = self.publication.lock();
        publish()
    }

    pub fn new(id: impl Into<String>) -> Self {
        Self::with_header(SessionHeader::new(id))
    }

    pub fn with_header(header: SessionHeader) -> Self {
        Self::with_clock(header, Arc::new(atomcode_kernel::clock::SystemWallClock))
    }

    /// A log whose records are stamped by `clock`.
    pub fn with_clock(
        header: SessionHeader,
        clock: Arc<dyn atomcode_kernel::clock::WallClock>,
    ) -> Self {
        Self {
            publication: Default::default(),
            header,
            events: RwLock::new(Vec::new()),
            next_seq: AtomicU64::new(1),
            turn: AtomicU64::new(0),
            clock,
            prompt_anchor: Mutex::new(None),
            sent_prompt: Mutex::new(None),
            failed_summary: Mutex::new(None),
        }
    }

    /// Record how the last summary request went: `None` when it was written.
    pub(crate) fn note_summary(&self, failed: Option<CompactionDiagnostic>) {
        *self
            .failed_summary
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = failed.map(|reason| FailedSummary {
            turn: self.current_turn(),
            at: tokio::time::Instant::now(),
            reason,
        });
    }

    /// Why a summary failed earlier in this turn, while that is recent enough
    /// not to ask for another.
    pub fn failed_summary(&self) -> Option<CompactionDiagnostic> {
        self.failed_summary
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .filter(|f| f.turn == self.current_turn() && f.at.elapsed() < FAILED_SUMMARY_HOLD)
            .map(|f| f.reason)
    }

    /// Forget a failed summary that is at least `age` old. True when one was
    /// holding the next request back.
    pub(crate) fn release_failed_summary(&self, age: std::time::Duration) -> bool {
        let held = self.failed_summary().is_some();
        let mut failed = self
            .failed_summary
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let old = held && failed.as_ref().is_some_and(|f| f.at.elapsed() >= age);
        if old {
            *failed = None;
        }
        old
    }

    pub(crate) fn remember_sent_prompt(&self, prompt: SentPrompt) {
        *self.sent_prompt.lock().expect("sent prompt poisoned") = Some(prompt);
    }

    pub(crate) fn sent_prompt(&self, provider: &Arc<dyn LlmProvider>) -> Option<SentPrompt> {
        self.sent_prompt
            .lock()
            .expect("sent prompt poisoned")
            .as_ref()
            .filter(|prompt| std::ptr::addr_eq(prompt.provider.as_ptr(), Arc::as_ptr(provider)))
            .cloned()
    }

    /// The last measured request, while everything since only added to the
    /// history. See [`PromptAnchor`].
    pub fn prompt_anchor(&self) -> Option<PromptAnchor> {
        let anchor = self
            .prompt_anchor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()?;
        let removed = self
            .events
            .read()
            .expect("session log poisoned")
            .iter()
            .rev()
            .take_while(|logged| logged.seq > anchor.through)
            .any(|logged| removes_history(&logged.event));
        (!removed).then_some(anchor)
    }

    /// Replace the anchor; `None` forgets it, after which a size is estimated whole.
    pub fn set_prompt_anchor(&self, anchor: Option<PromptAnchor>) {
        *self.prompt_anchor.lock().unwrap_or_else(|p| p.into_inner()) = anchor;
    }

    pub fn id(&self) -> &str {
        &self.header.id
    }

    pub fn header(&self) -> &SessionHeader {
        &self.header
    }

    /// The session's name: the last `Titled` fact among its *own* events. A
    /// title inherited from a parent is the parent's, so a fork has none until
    /// it is named.
    pub fn title(&self) -> Option<String> {
        self.events
            .read()
            .expect("session log poisoned")
            .iter()
            .skip(self.header.inherited)
            .rev()
            .find_map(|e| match &e.event {
                SessionEvent::Titled { title, .. } => Some(title.clone()),
                _ => None,
            })
    }

    /// Claim the next turn number.
    ///
    /// Deliberately does *not* append `TurnStart`. Appending directly bypasses
    /// whoever broadcasts committed events, so the boundary would exist in
    /// memory and be missing from every consumer that learns by listening —
    /// persistence, projections, a UI. The caller commits it through the same
    /// path as every other fact.
    pub fn next_turn(&self) -> u64 {
        self.turn.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_turn(&self) -> u64 {
        self.turn.load(Ordering::SeqCst)
    }

    /// Whether an earlier turn than `turn` is in the conversation. The first
    /// turn of a conversation is not always number 1: a message stopped or
    /// refused while a hook was still judging it uses up a number and leaves
    /// nothing, and so does a turn that was taken back.
    pub fn begun_before(&self, turn: u64) -> bool {
        self.read_events(|events| {
            atomcode_kernel::session::retained_events(events).any(|logged| {
                logged.event.turn() < turn
                    && matches!(
                        logged.event,
                        SessionEvent::UserMessage { .. } | SessionEvent::AssistantMessage { .. }
                    )
            })
        })
    }

    /// Read-only identity of the current committed turn, without cloning tool
    /// results/images or inventing a second invocation counter.
    pub fn current_turn_start(&self) -> Option<(u64, SeqNo)> {
        self.events
            .read()
            .ok()?
            .iter()
            .rev()
            .find_map(|logged| match logged.event {
                SessionEvent::TurnStart { turn, .. } => Some((turn, logged.seq)),
                _ => None,
            })
    }

    /// Append without telling anyone.
    ///
    /// Almost always the wrong call. A fact that is appended and not broadcast
    /// exists in memory and reaches nothing that learns by listening —
    /// persistence, projections, a UI — so it is silently missing from a
    /// resumed session. Use [`commit`](crate::session::commit) unless you are
    /// restoring a log that was already broadcast once.
    pub fn append(&self, event: SessionEvent) -> SeqNo {
        self.record(event).0
    }

    /// Append, and say both the sequence number and the commit time assigned.
    pub fn record(&self, event: SessionEvent) -> (SeqNo, u64) {
        let at = self.clock.now_ms();
        let mut events = self.events.write().expect("session log poisoned");
        // Under the lock, so the order of sequence numbers is the order of the
        // records.
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        events.push(LoggedEvent { seq, at, event });
        // A round's chunks go once its message (or the turn) is in: the session
        // file never kept them, and in memory they were most of a long session.
        settle_transients(&mut events);
        (seq, at)
    }

    /// Most recent assistant text from the specified turn, even if it ended in failure.
    pub fn latest_assistant_text(&self, turn: u64) -> Option<String> {
        self.events
            .read()
            .expect("session log poisoned")
            .iter()
            .rev()
            .take_while(|e| !matches!(e.event, SessionEvent::TurnStart { turn: t } if t == turn))
            .find_map(|e| match &e.event {
                SessionEvent::AssistantMessage { turn: t, text, .. }
                    if *t == turn && !text.trim().is_empty() =>
                {
                    Some(text.clone())
                }
                _ => None,
            })
    }

    /// Latest durable human message for a turn, without cloning tool payloads
    /// or the rest of the log. Peer/internal injections are deliberately absent.
    pub fn latest_user_text(&self, turn: u64) -> Option<String> {
        self.events
            .read()
            .expect("session log poisoned")
            .iter()
            .rev()
            .find_map(|logged| match &logged.event {
                SessionEvent::UserMessage {
                    turn: found, text, ..
                } if *found == turn => Some(text.clone()),
                _ => None,
            })
    }

    /// Prompt tokens of the last request, without copying the log: what the
    /// provider reported for it (`Usage`), or — for a session seeded from a
    /// stored conversation, which carries no usage facts — what the stored
    /// answer recorded on its message (`used_tokens`, skipped when zero). The
    /// newest of those sources wins.
    ///
    /// The compaction trigger reads this before every request; cloning the whole
    /// event log for one number is the wrong trade on a long session.
    ///
    /// `0`, not known, once history was taken out since: an undo or a compaction leaves
    /// a smaller request, and by the old number the next one would be compacted again.
    pub fn last_prompt_tokens(&self) -> u32 {
        self.events
            .read()
            .expect("session log poisoned")
            .iter()
            .rev()
            .take_while(|logged| !removes_history(&logged.event))
            .find_map(|logged| match &logged.event {
                SessionEvent::Usage { usage, .. } => Some(usage.prompt),
                SessionEvent::AssistantMessage {
                    meta: Some(meta), ..
                } if meta.used_tokens > 0 => Some(meta.used_tokens),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// What the conversation takes of the window now, for showing to a person
    /// ([`atomcode_kernel::session::context_tokens`]). Not what a compaction is
    /// triggered by: that is [`Self::last_prompt_tokens`], a measurement or nothing.
    pub fn context_tokens(&self) -> u32 {
        self.read_events(atomcode_kernel::session::context_tokens)
    }

    /// What the last compaction made of [`context_tokens`](Self::context_tokens)
    /// ([`atomcode_kernel::session::compaction_sizes`]).
    pub fn compaction_sizes(&self) -> Option<(u32, u32)> {
        self.read_events(atomcode_kernel::session::compaction_sizes)
    }

    /// Inspect the suffix after a committed sequence, without copying the prefix.
    pub fn read_after<T>(&self, seq: SeqNo, read: impl FnOnce(&[LoggedEvent]) -> T) -> T {
        let events = self.events.read().expect("session log poisoned");
        read(&events[events.partition_point(|e| e.seq <= seq)..])
    }

    pub fn events(&self) -> Vec<LoggedEvent> {
        self.events.read().expect("session log poisoned").clone()
    }

    /// Read the committed facts in place. Keep the callback synchronous and
    /// short, and avoid calling other methods that lock this log from it.
    pub fn read_events<R>(&self, read: impl FnOnce(&[LoggedEvent]) -> R) -> R {
        read(&self.events.read().expect("session log poisoned"))
    }

    /// Inspect committed facts without cloning message and tool payloads.
    pub(crate) fn contains_event(&self, predicate: impl Fn(&SessionEvent) -> bool) -> bool {
        self.events
            .read()
            .expect("session log poisoned")
            .iter()
            .rev()
            .any(|entry| predicate(&entry.event))
    }

    /// Last committed fact, without copying the event payloads.
    pub fn last_seq(&self) -> SeqNo {
        self.events
            .read()
            .expect("session log poisoned")
            .last()
            .map(|e| e.seq)
            .unwrap_or(0)
    }

    /// Ordinal of the next logged response. Scanning metadata does not copy
    /// the (potentially large) stored tool payloads.
    pub(crate) fn next_request_id(&self) -> u64 {
        self.events
            .read()
            .expect("session log poisoned")
            .iter()
            .filter_map(|logged| match &logged.event {
                SessionEvent::AssistantMessage {
                    meta: Some(meta), ..
                } => Some(meta.request_id),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// Events after `cursor`, for an incremental consumer (persistence, a UI
    /// that already rendered a prefix).
    ///
    /// Facts are kept in sequence order, so the tail is found by bisection:
    /// every commit advances the projections through here, and a scan of the
    /// whole log per fact grows with the session.
    pub fn since(&self, cursor: SeqNo) -> Vec<LoggedEvent> {
        let events = self.events.read().expect("session log poisoned");
        let start = events.partition_point(|e| e.seq <= cursor);
        events[start..].to_vec()
    }

    pub fn len(&self) -> usize {
        self.events.read().expect("session log poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Rebuild the log from persisted events (resume). Sequence numbers and the
    /// turn counter are restored from the data, not re-minted, so references
    /// taken before the restart stay valid.
    pub fn restore(&self, events: Vec<LoggedEvent>) {
        let max_seq = events.iter().map(|e| e.seq).max().unwrap_or(0);
        let max_turn = events.iter().map(|e| e.event.turn()).max().unwrap_or(0);
        *self.events.write().expect("session log poisoned") = events;
        self.next_seq.store(max_seq + 1, Ordering::SeqCst);
        self.turn.store(max_turn, Ordering::SeqCst);
    }

    /// Project the model's view of the conversation.
    ///
    /// This is the single place the log becomes a prompt. A consumer that needs
    /// "what the model saw" calls this rather than keeping a parallel list.
    pub fn derive_messages(&self) -> Vec<Message> {
        self.read_events(derive_messages)
    }
}

/// The runtime invariant: every model-visible message can be traced to a logged
/// event. Returns the offending messages rather than panicking, so a caller can
/// decide whether to fail the turn or report.
///
/// This is the check that keeps a side channel from quietly growing: if a plugin
/// starts appending straight to the request, this stops agreeing.
pub fn assert_model_visible_is_logged(
    log: &SessionLog,
    sent: &[Message],
) -> Result<(), Vec<String>> {
    let derived = log.derive_messages();
    let mut unexplained = Vec::new();
    for message in sent {
        // The system prompt is assembled, not logged: it is a pure function of
        // the mounted plugins and is reconstructible from the config tree.
        if message.role == atomcode_kernel::message::Role::System && !message.synthetic {
            continue;
        }
        if !derived
            .iter()
            .any(|d| d.role == message.role && d.text == message.text)
        {
            unexplained.push(format!(
                "{:?}: {}",
                message.role,
                truncate(&message.text, 80)
            ));
        }
    }
    if unexplained.is_empty() {
        Ok(())
    } else {
        Err(unexplained)
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect::<String>() + "…"
}

/// Commit one fact: append it, broadcast it, advance the projections.
///
/// The single write path, and the reason it is a free function rather than a
/// method on the log: the log cannot broadcast (it has no context), and every
/// caller that reached for `append` instead ended up with a fact that survived
/// in memory and vanished on resume. Turn boundaries, memory injections,
/// compaction cuts and truncation nudges were each lost that way.
pub fn commit(ctx: &atomcode_plexus::Context, log: &SessionLog, event: SessionEvent) -> SeqNo {
    let _publication = log.publication.lock();
    let (seq, at) = log.record(event.clone());
    ctx.emit::<crate::events::SessionEventCommitted>(&Committed {
        session: log.id().to_string(),
        seq,
        at,
        event,
    });
    if let Some(projections) = ctx.service::<crate::seams::SessionProjectionsSvc>() {
        projections.advance(log);
    }
    seq
}

/// The log position the namer started from and the priority of its result.
pub enum TitleRequest {
    FirstPrompt(SeqNo),
    Retitle(SeqNo),
}

/// Whether a title asked for before `event` was committed no longer describes
/// the session: the person named it meanwhile, or took back what the title was
/// made from. `retitle`: the title was to describe the newest prompt too.
fn outdates_title(event: &SessionEvent, retitle: bool) -> bool {
    match event {
        SessionEvent::Titled { user_set: true, .. }
        | SessionEvent::Interrupted { undone: true, .. } => true,
        SessionEvent::UserMessage { .. } => retitle,
        SessionEvent::Rewound { scope, .. } => scope.takes_back_conversation(),
        _ => false,
    }
}

/// Whether a title made from the prompt at `asked_at` can still name the
/// session `events` is the log of — what a title that comes back after its
/// tree has ended is checked against ([`crate::seams::LateTitles`]).
pub fn first_title_still_fits(events: &[LoggedEvent], asked_at: SeqNo) -> bool {
    events.iter().all(|entry| {
        !matches!(entry.event, SessionEvent::Titled { .. })
            && (entry.seq <= asked_at || !outdates_title(&entry.event, false))
    }) && events.iter().any(|entry| entry.seq == asked_at)
}

/// Commit the name the person chose. A screen may pin it as theirs, and no
/// generated title replaces it.
pub fn commit_chosen_title(ctx: &atomcode_plexus::Context, log: &SessionLog, title: String) {
    commit(
        ctx,
        log,
        SessionEvent::Titled {
            turn: log.current_turn(),
            title,
            user_set: true,
        },
    );
}

/// Check and commit under the same reentrant publication lock as /rename.
/// Both kinds of request expire on a retraction. Only an explicit retitle
/// depends on the latest prompt and can supersede an existing name.
pub fn commit_generated_title(
    ctx: &atomcode_plexus::Context,
    log: &SessionLog,
    title: String,
    request: TitleRequest,
) -> bool {
    let _publication = log.publication.lock();
    let (seq, user_set) = match request {
        TitleRequest::FirstPrompt(_) if log.title().is_some() => return false,
        TitleRequest::FirstPrompt(seq) => (seq, false),
        TitleRequest::Retitle(seq) => (seq, true),
    };
    let stale = log.read_after(seq, |events| {
        events
            .iter()
            .any(|entry| outdates_title(&entry.event, user_set))
    });
    if stale {
        return false;
    }
    commit(
        ctx,
        log,
        SessionEvent::Titled {
            turn: log.current_turn(),
            title,
            user_set,
        },
    );
    true
}

/// Commit a recovery checkpoint's `reset` marker, unless the log already ends
/// with one that says the same thing.
///
/// Recovery reads these facts to find where an interrupted turn's partial reply
/// begins: a `reset` starts a new segment, the checkpoints after it carry the
/// text. Two resets with nothing between them are the same statement, and a
/// long session had tens of thousands of them — one per provider attempt — each
/// a resident fact, a line on disk and a copy in every front end. Skipping the
/// duplicate changes nothing a reader can observe: the log still ends with a
/// reset for this turn and round, written by the same kind of caller.
pub fn commit_reply_checkpoint_reset(
    ctx: &atomcode_plexus::Context,
    log: &SessionLog,
    turn: u64,
    round: u32,
    provider_call: bool,
) -> SeqNo {
    let already = log.read_events(|events| {
        matches!(
            events.last().map(|logged| &logged.event),
            Some(SessionEvent::ReplyCheckpoint {
                turn: logged_turn,
                round: logged_round,
                text,
                reasoning,
                reset: true,
                provider_call: logged_provider_call,
            }) if *logged_turn == turn
                && *logged_round == round
                && *logged_provider_call == provider_call
                && text.is_empty()
                && reasoning.is_empty()
        )
    });
    if already {
        return log.last_seq();
    }
    commit(
        ctx,
        log,
        SessionEvent::ReplyCheckpoint {
            turn,
            round,
            text: String::new(),
            reasoning: String::new(),
            reset: true,
            provider_call,
        },
    )
}

/// What a compaction decision made in `turn` is written down as.
pub fn compaction_facts(
    turn: u64,
    decision: crate::seams::CompactionDecision,
) -> Vec<SessionEvent> {
    let mut facts = Vec::new();
    if !decision.rewrites.is_empty() {
        facts.push(SessionEvent::MessagesRewritten {
            turn,
            texts: decision.rewrites,
        });
    }
    if decision.through != 0 {
        facts.push(SessionEvent::Compacted {
            turn,
            through: decision.through,
            summary: decision.summary,
            from: decision.from,
        });
    }
    if let Some(detail) = decision.note {
        facts.push(SessionEvent::Notice {
            turn,
            notice: NoticeKind::CompactionDegraded,
            detail,
            retry: None,
        });
    }
    facts
}

/// Apply a compaction decision: record what the model sees in other words, cut
/// the history at `through`, and tell the person anything they should know.
///
/// Four callers arrive at a decision by different routes — a usage threshold,
/// an overflow retry, an `AgentHandle` request, a `/compact` command — and each
/// has to turn it into the same facts. The
/// [`Compaction`](crate::seams::Compaction) seam deliberately cannot do it for
/// them: it takes a log and no context, so a policy stays a pure decision that
/// can be tested off the tree. This is where that one translation lives, so
/// there is no fifth spelling of it.
///
/// The rewrites land before the cut: a consumer that reacts to the cut (the
/// native store) then sees both.
pub fn apply_compaction(
    ctx: &atomcode_plexus::Context,
    log: &SessionLog,
    decision: crate::seams::CompactionDecision,
) -> SeqNo {
    let turn = log.current_turn();
    let rewrites = decision.rewrites.len();
    let summary_text_bytes = decision.summary.len();
    let folded_through = decision.through;
    let mut last = 0;
    for fact in compaction_facts(turn, decision) {
        let notice = matches!(fact, SessionEvent::Notice { .. });
        let seq = commit(ctx, log, fact);
        if !notice {
            last = seq;
        }
    }
    if last != 0 {
        tracing::info!(
            session_id = log.id(),
            turn,
            log_through = last,
            rewrites,
            summary_text_bytes,
            folded_through,
            "context compaction facts committed"
        );
    }
    last
}

// ---- projections --------------------------------------------------------

/// A unit that folds committed events into one typed state.
///
/// Registered by whoever owns the state, read by anyone through
/// [`SessionProjections::state_of`]. Consumers get a shared, incrementally
/// maintained view instead of each re-scanning the log.
pub trait ProjectionUnit: Send + Sync {
    /// Stable key consumers read by.
    fn key(&self) -> &'static str;
    /// Fold one event into the state. Must be pure and order-dependent only on
    /// the log, so a replay produces the same state.
    fn fold(&self, state: &mut serde_json::Value, event: &SessionEvent);
}

/// The projection registry.
#[derive(Default)]
pub struct SessionProjections {
    units: RwLock<Vec<Arc<dyn ProjectionUnit>>>,
    states: RwLock<BTreeMap<&'static str, serde_json::Value>>,
    cursor: AtomicU64,
}

impl SessionProjections {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, unit: Arc<dyn ProjectionUnit>) {
        let key = unit.key();
        self.states
            .write()
            .expect("projections poisoned")
            .entry(key)
            .or_insert(serde_json::Value::Null);
        self.units.write().expect("projections poisoned").push(unit);
    }

    pub fn unregister(&self, key: &str) {
        self.units
            .write()
            .expect("projections poisoned")
            .retain(|u| u.key() != key);
        self.states
            .write()
            .expect("projections poisoned")
            .retain(|k, _| *k != key);
    }

    /// Fold everything the registry has not seen yet.
    pub fn advance(&self, log: &SessionLog) {
        let cursor = self.cursor.load(Ordering::SeqCst);
        let pending = log.since(cursor);
        if pending.is_empty() {
            return;
        }
        let units = self.units.read().expect("projections poisoned").clone();
        let mut states = self.states.write().expect("projections poisoned");
        for logged in &pending {
            for unit in &units {
                let state = states.entry(unit.key()).or_insert(serde_json::Value::Null);
                unit.fold(state, &logged.event);
            }
        }
        self.cursor.store(
            pending.last().map(|e| e.seq).unwrap_or(cursor),
            Ordering::SeqCst,
        );
    }

    pub fn state_of(&self, key: &str) -> Option<serde_json::Value> {
        self.states
            .read()
            .expect("projections poisoned")
            .get(key)
            .cloned()
    }

    /// Every projected state, for a client that renders the whole session view.
    pub fn snapshot(&self) -> BTreeMap<String, serde_json::Value> {
        self.states
            .read()
            .expect("projections poisoned")
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    pub fn keys(&self) -> Vec<&'static str> {
        self.states
            .read()
            .expect("projections poisoned")
            .keys()
            .copied()
            .collect()
    }
}

#[cfg(test)]
mod prompt_anchor_tests {
    use super::*;
    use atomcode_kernel::provider::{ChatOptions, LlmProvider};
    use atomcode_kernel::stream::{ProviderError, StreamEvent};
    use atomcode_kernel::tool::ToolDef;
    use futures::stream::BoxStream;

    struct Named;

    #[async_trait::async_trait]
    impl LlmProvider for Named {
        fn model_name(&self) -> &str {
            "m"
        }
        async fn chat_stream(
            &self,
            _: &[Message],
            _: &[ToolDef],
            _: &ChatOptions,
        ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
            unreachable!("never sent")
        }
    }

    fn provider() -> Arc<dyn LlmProvider> {
        Arc::new(Named)
    }

    fn anchor(through: &Arc<dyn LlmProvider>, seq: SeqNo) -> PromptAnchor {
        PromptAnchor {
            provider: Arc::downgrade(through),
            measured: 400_000,
            estimated: 850_000,
            through: seq,
        }
    }

    #[test]
    fn only_what_was_appended_since_the_measurement_is_estimated() {
        let p = provider();
        assert_eq!(
            anchor(&p, 0).project(&p, 852_000),
            Some(Projection {
                size: 402_000,
                unmeasured: 2_000
            })
        );
    }

    /// Same model name, another adapter: another account, protocol or
    /// reasoning policy encodes the same history differently.
    #[test]
    fn another_provider_is_not_projected() {
        let (p, q) = (provider(), provider());
        assert_eq!(anchor(&p, 0).project(&q, 852_000), None);
    }

    /// The estimate overcounted this history 2×; pricing what a compaction
    /// removed at that rate would project the remainder at nothing.
    #[test]
    fn a_history_something_was_taken_out_of_is_not_projected() {
        let log = SessionLog::new("s");
        let p = provider();
        let through = log.last_seq();
        log.set_prompt_anchor(Some(anchor(&p, through)));
        log.append(SessionEvent::UserMessage {
            turn: 1,
            text: "more".into(),
            images: vec![],
        });
        assert!(log.prompt_anchor().is_some(), "an append keeps the anchor");
        log.append(SessionEvent::Compacted {
            turn: 1,
            through: 1,
            summary: "s".into(),
            from: 0,
        });
        assert!(log.prompt_anchor().is_none(), "a compaction ends it");
    }
}

#[cfg(test)]
mod transient_retention_tests {
    use super::*;
    use atomcode_kernel::event::StopReason;

    /// The provider measured a request that is not the next one any more.
    #[test]
    fn prompt_tokens_are_not_known_after_history_was_taken_out() {
        let usage = |prompt| SessionEvent::Usage {
            turn: 1,
            round: 1,
            usage: atomcode_kernel::stream::TokenUsage {
                prompt,
                ..Default::default()
            },
        };
        let log = SessionLog::new("s");
        assert_eq!(log.last_prompt_tokens(), 0);
        log.append(usage(180_000));
        assert_eq!(log.last_prompt_tokens(), 180_000);
        log.append(SessionEvent::Compacted {
            turn: 1,
            through: 1,
            summary: "short".into(),
            from: 0,
        });
        assert_eq!(log.last_prompt_tokens(), 0);
        log.append(usage(20_000));
        assert_eq!(log.last_prompt_tokens(), 20_000);
    }

    fn message(turn: u64, round: u32) -> SessionEvent {
        SessionEvent::AssistantMessage {
            turn,
            round,
            text: "done".into(),
            reasoning: String::new(),
            tool_calls: vec![],
            reasoning_blocks: vec![],
            meta: None,
        }
    }

    fn chunk(turn: u64, round: u32) -> SessionEvent {
        SessionEvent::AssistantChunk {
            turn,
            round,
            delta: "字".into(),
            reasoning: false,
        }
    }

    /// The memory a long session holds is its facts, not every delta that ever
    /// streamed: the log is no longer after 100 rounds of 1 000 chunks than a
    /// resumed one, which never had them.
    #[test]
    fn a_long_stream_leaves_only_its_facts_in_memory() {
        let log = SessionLog::new("long-stream");
        log.append(SessionEvent::TurnStart { turn: 1 });
        for round in 1..=100 {
            for _ in 0..1_000 {
                log.append(chunk(1, round));
            }
            log.append(message(1, round));
        }
        log.append(SessionEvent::TurnEnd {
            turn: 1,
            stop: StopReason::Stopped,
            error: None,
        });

        let events = log.events();
        assert_eq!(events.len(), 1 + 100 + 1);
        assert!(events.windows(2).all(|w| w[0].seq < w[1].seq));
        assert_eq!(log.last_seq(), 1 + 100 * 1_001 + 1);
    }

    /// Only the round the message closes loses its chunks: one still streaming
    /// is what a live view and a cancel read from.
    #[test]
    fn the_round_still_streaming_keeps_its_chunks() {
        let log = SessionLog::new("streaming");
        log.append(SessionEvent::TurnStart { turn: 1 });
        log.append(chunk(1, 1));
        log.append(SessionEvent::ReasoningDiscarded { turn: 1, round: 1 });
        log.append(chunk(1, 2));
        log.append(message(1, 1));

        let kept: Vec<_> = log
            .events()
            .into_iter()
            .filter(|e| e.event.is_transient())
            .map(|e| e.event)
            .collect();
        assert_eq!(kept, vec![chunk(1, 2)]);
    }

    /// An incremental reader by sequence number sees every fact once, however
    /// many chunks left between two reads.
    #[test]
    fn a_reader_since_a_sequence_number_misses_nothing() {
        let log = SessionLog::new("cursor");
        log.append(SessionEvent::TurnStart { turn: 1 });
        log.append(chunk(1, 1));
        let cursor = log.last_seq();
        log.append(chunk(1, 1));
        let message_seq = log.append(message(1, 1));
        let since: Vec<_> = log.since(cursor).into_iter().map(|e| e.seq).collect();
        assert_eq!(since, vec![message_seq]);
    }
}
