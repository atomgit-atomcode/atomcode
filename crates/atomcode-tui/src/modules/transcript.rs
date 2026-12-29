//! The conversation, as an irreversible stream of blocks.
//!
//! One producer, six kinds of block. The awkward part is that a tool call is
//! **one block from two facts** — the call arrives with the assistant message
//! and the result arrives later, possibly out of order relative to its
//! siblings. Correlating them by `call_id` is what keeps the transcript one
//! row per call instead of two.

use crate::i18n::{t, Msg};
use atomcode_i18n::product::{t as pt, Msg as PMsg};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use atomcode_harness::seams::Question;
use atomcode_harness::session::{InjectionOrigin, SessionEvent};

use crate::block::{BlockId, Content, Coord, StreamWriter};
use crate::content::{
    About, ChoiceBlock, CommandSaid, InjectedBlock, ModelSaid, ModelThought, NoticeBlock, Outcome,
    ProcessNote, SkillBlock, ToolCallBlock, ToolImage, TurnEndBlock, TurnStats, UserSaid,
};
use crate::module::Producer;
mod sources;
use sources::Sources;

pub const ID: &str = "transcript";

// A presentation threshold in characters, independent of UTF-8 byte length.
fn long_passage(text: &str) -> bool {
    const MIN_CHARS: usize = 1024;
    text.chars().nth(MIN_CHARS - 1).is_some()
}

// Unmarked text can continue a long thought mid-sentence or start its next
// paragraph. A space or a line break alone is not evidence of reasoning.
// Keep indented code and Markdown headings out of this presentation hint.
fn possible_continuation(thought: &str, text: &str) -> bool {
    let paragraph = text.trim_start_matches(['\r', '\n']);
    let first = paragraph.strip_prefix(' ').unwrap_or(paragraph);
    first.len() < text.len()
        && first.starts_with(char::is_alphanumeric)
        && thought.ends_with(char::is_alphanumeric)
        && long_passage(thought)
}

struct Streaming {
    id: BlockId,
    at: Coord,
    text: String,
}

#[derive(Default)]
struct Open {
    /// Number tool pictures in log order across calls and turns, rebuilt on replay.
    tool_images: usize,
    retry_block: Option<BlockId>,
    retry_details: String,
    /// The assistant text block currently accumulating chunks.
    text: Option<Streaming>,
    /// The reasoning block currently accumulating chunks.
    thought: Option<Streaming>,
    /// Tool calls waiting for their result, by `call_id`.
    calls: HashMap<String, (BlockId, ToolCallBlock)>,
    /// The question on the screen waiting for an answer, with the question
    /// itself: the answer says `allow`, and only the question can say what was
    /// being allowed. One at a time — a person answers one thing at a time.
    asked: Option<(BlockId, Question)>,
    /// What the turn in flight has cost so far, folded from its own `Usage` and
    /// `StepEnd` facts and handed to the block that closes it.
    ///
    /// Folded here, by the producer that owns the turn's blocks, rather than
    /// read off the status module: a producer folds its own facts, so live,
    /// replay and resume cannot disagree about what a turn cost — the same
    /// reason every other block is built here.
    stats: TurnStats,
    summaries: u64,
    /// When the turn opened, on the log's own clock (`LoggedEvent::at`, in ms).
    /// The difference to the `TurnEnd` reading is the turn's duration — the log
    /// records no elapsed of its own, so it is folded from the two timestamps
    /// the same way the two front ends do it. `None` between turns.
    started_at: Option<u64>,
    /// The task list as the turns so far left it, so a turn that ends on its
    /// own can say whether it left work open. Fed the same facts the panel is.
    plan: crate::modules::todo::Plan,
    /// What each background job was started for, by its id.
    jobs: HashMap<String, String>,
    /// Whether the turn in flight made a call to the task list. A turn that
    /// never touched it — a question about something else, answered — is not
    /// stopping on the list's open items, which an earlier turn left there.
    touched_plan: bool,
    /// The last thing the turn in flight said, for whether it stopped on a
    /// question to the person.
    last_reply: String,
    sources: Sources,
    /// Expanded slash-invoked skills arrive before their compact user message
    /// in the authoritative log. Hold them long enough to draw them under that
    /// invocation, where a tool result would appear.
    skills: Vec<(String, String)>,
    /// A compact view index, rebuilt on replay. It never grants permissions.
    skill_uses: Vec<(atomcode_harness::session::SeqNo, u64, String)>,
    skill_notices: Vec<String>,
    /// Where the injections just folded began, while nothing else came since.
    ahead: Option<atomcode_harness::session::SeqNo>,
}

impl Open {
    /// Settle what the model said in this round, as a note when it was more of its thought.
    fn finish_text(&mut self, at: Coord, text: &str, is_note: bool, out: &mut StreamWriter<'_>) {
        let said = |text: &str| -> Arc<dyn Content> {
            let said = ModelSaid(text.to_owned());
            if is_note {
                Arc::new(ProcessNote(said))
            } else {
                Arc::new(said)
            }
        };
        if let Some(previous) = self.text.take_if(|s| s.at != at) {
            out.settle(previous.id);
        }
        if let Some(live) = self.text.take() {
            // The harness can also cut a repeated tail after streaming it.
            if is_note || live.text != text {
                out.amend(live.id, said(text));
            }
            out.settle(live.id);
        } else if !text.is_empty() {
            out.emit(at, said(text));
        }
    }

    /// What this conversation says of a call that only names a job or a task by number.
    fn about(&self, call: &atomcode_kernel::tool::ToolCall) -> Option<About> {
        if atomcode_capabilities::tools::todo::is_todo_call(&call.name) {
            return self.plan.progress_as_of(&call.id);
        }
        if !matches!(call.name.as_str(), "bash_poll" | "bash_kill") {
            return None;
        }
        let args: serde_json::Value = serde_json::from_str(&call.arguments).ok()?;
        let title = self.jobs.get(args.get("job_id")?.as_str()?)?;
        Some(About::Job(title.clone()))
    }

    fn note_reply(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.sources.note_reply(text);
            text.clone_into(&mut self.last_reply);
        }
    }

    fn note_skill(
        &mut self,
        seq: atomcode_harness::session::SeqNo,
        turn: u64,
        name: &str,
        text: &str,
    ) {
        let mut names = Vec::new();
        for skill in name.split(" · ") {
            let previous = self
                .skill_uses
                .iter()
                .rev()
                .find_map(|(_, used, name)| (name == skill && *used != turn).then_some(*used));
            if !skill.starts_with("[command] ") {
                self.skill_uses.push((seq, turn, skill.into()));
            }
            // A bounded history seed carries names without bodies.
            if text.is_empty() {
                continue;
            }
            if !names.contains(&skill) {
                names.push(skill);
            }
            if let Some(turn) = previous {
                let notice = crate::i18n::product::t(crate::i18n::product::Msg::CmdSkillReload {
                    name: skill,
                    turn,
                })
                .into_owned();
                if !self.skill_notices.contains(&notice) {
                    self.skill_notices.push(notice);
                }
            }
        }
        if !text.is_empty() {
            self.skills.push((names.join(" · "), text.into()));
        }
    }
}

/// Turns session facts into what a person reads.
#[derive(Default)]
pub struct Transcript {
    open: Mutex<Open>,
    /// Which turn each `TurnStart` opened, by its sequence number: what an undo
    /// names the turn it went back to by (`docs/adr/0024` §17). First in each is
    /// where the injections right ahead of the start begin: in a log converted
    /// from a snapshot, an undo goes back to one of those.
    turns: Mutex<
        Vec<(
            std::ops::RangeInclusive<atomcode_harness::session::SeqNo>,
            u64,
        )>,
    >,
    /// How many turns have ended cleanly, so far — the index into `DONE_LABELS`
    /// the next clean stop uses. Advanced only on a clean stop and only here, so
    /// the rotation is the same on live, replay and resume (it re-folds the same
    /// facts in the same order). Reset with the stream.
    done_seq: Mutex<usize>,
    /// What an undo of a stopped-before-answering turn is read against — see
    /// [`Unanswered`].
    unanswered: Mutex<Unanswered>,
}

/// Turns the person stopped before the model said anything, as far as the facts
/// so far tell.
///
/// Esc on such a turn hands the words back to the composer and takes the turn
/// back (`plugin::try_retract`). The undo draws nothing: the turn goes the way
/// every taken-back turn goes, and the `已回到第 N 轮之前` line an undo normally
/// leaves would be a trace of a message the person has in their hands again, in
/// a conversation that, as far as they are concerned, never had it. Read off
/// the log, so a resumed session draws the same thing.
#[derive(Default)]
struct Unanswered {
    /// Turns something of the model's reached the person in.
    answered: std::collections::HashSet<u64>,
    /// Turns the person stopped.
    stopped: std::collections::HashSet<u64>,
    /// The last turn anybody said anything in.
    last_said: Option<u64>,
}

impl Unanswered {
    fn absorb(&mut self, fact: &SessionEvent) {
        match fact {
            SessionEvent::UserMessage { turn, .. } => self.last_said = Some(*turn),
            SessionEvent::PartialReply { text, .. } if text.trim().is_empty() => {}
            SessionEvent::AssistantMessage { turn, .. }
            | SessionEvent::PartialReply { turn, .. }
            | SessionEvent::ToolStarted { turn, .. }
            | SessionEvent::Asked { turn, .. } => {
                self.answered.insert(*turn);
                self.last_said = Some(*turn);
            }
            SessionEvent::Interrupted { turn, .. } => {
                self.stopped.insert(*turn);
            }
            _ => {}
        }
    }

    /// Whether an undo back to before `turn` takes back only a turn the person
    /// stopped before anything came back — the last one anybody said anything in.
    fn only_a_stopped_prompt(&self, turn: u64) -> bool {
        self.last_said == Some(turn)
            && self.stopped.contains(&turn)
            && !self.answered.contains(&turn)
    }
}

/// The card a question draws, before or after it is answered.
///
/// One function for both, because both are the same card: an amendment has to
/// leave the question and the options exactly where they were, and two builders
/// that agree until one changes is how a card ends up rewriting itself when it
/// is answered.
fn card_for(question: &Question, answer: Option<String>) -> ChoiceBlock {
    ChoiceBlock {
        question: crate::ask::recorded(question),
        options: question
            .options
            .iter()
            .map(|a| crate::ask::answer_label(&a.value, &a.label))
            .collect(),
        answer,
    }
}

impl Transcript {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

/// What an injected block says about where it came from.
///
/// Team notes name their role; messages from outside this tree also name the
/// sending session so independent terminal sessions can be distinguished.
/// Keep this readable rather than dumping the origin's debug representation.
fn origin_label(origin: &InjectionOrigin) -> String {
    match origin {
        // A sender outside this tree may be a background job reporting back
        // or another independent terminal session. Both retain their source
        // identity rather than being labelled as the team's lead.
        InjectionOrigin::Peer {
            outside: true,
            from,
            ..
        } => t(Msg::InjectedFromSession { from }).into_owned(),
        // On a member's screen this is its lead assigning or steering the work.
        // Reports in the other direction use the result presentation below,
        // whose heading already names the member.
        InjectionOrigin::Peer { .. } => t(Msg::InjectedFromLead).into_owned(),
        InjectionOrigin::Memory => "memory".into(),
        InjectionOrigin::Reminder => "reminder".into(),
        InjectionOrigin::Extension {
            namespace, source, ..
        } => source["kind"]
            .as_str()
            .map_or_else(|| namespace.clone(), |kind| format!("{namespace}/{kind}")),
        InjectionOrigin::Skill { name } => format!("skill:{name}"),
        InjectionOrigin::Continuation => "continuation".into(),
        InjectionOrigin::InternalNudge => "nudge".into(),
        InjectionOrigin::CompactionSummary => pt(PMsg::TuiCompactionSummary).into(),
        InjectionOrigin::PersonToMember { member } => format!("you → {member}"),
        InjectionOrigin::TeamNote { member } => pt(PMsg::TuiAbout {
            member: &member.to_string(),
        })
        .into_owned(),
    }
}

/// What an injected block is filed under, for the screen.
///
/// One kind per origin, and not the same string as the label above, because the
/// two answer to different readers. The label is read by a person; this is keyed
/// by [`Presentation`], which decides what opens on screen. Keeping them apart
/// is what lets `/showinject reminder` name a thing without also naming the text
/// that appears next to it — labels are prose, and prose is free to change.
///
/// [`Presentation`]: crate::host::Presentation
pub(crate) fn origin_kind(origin: &InjectionOrigin) -> &'static str {
    match origin {
        // A job run elsewhere reporting back is its own kind: it folds to the
        // one line that says it finished, which a teammate's note does not.
        InjectionOrigin::Peer { outside: true, .. } => "injected:background",
        InjectionOrigin::Peer { .. } => "injected:peer",
        InjectionOrigin::Memory => "injected:memory",
        InjectionOrigin::Reminder | InjectionOrigin::Extension { .. } => "injected:reminder",
        InjectionOrigin::Skill { .. } => "injected:skill",
        InjectionOrigin::Continuation => "injected:continuation",
        InjectionOrigin::InternalNudge => "injected:nudge",
        InjectionOrigin::CompactionSummary => "injected:compaction",
        InjectionOrigin::PersonToMember { .. } => "injected:to-member",
        InjectionOrigin::TeamNote { .. } => "injected:team-note",
    }
}

impl Producer for Transcript {
    fn id(&self) -> &'static str {
        ID
    }

    fn tool_progress(&self, call_id: &str, message: &str, out: &mut StreamWriter<'_>) -> bool {
        let mut open = self.open.lock().expect("transcript poisoned");
        let Some((id, block)) = open.calls.get_mut(call_id) else {
            return false;
        };
        if !matches!(block.outcome, Outcome::Pending) || block.progress.as_deref() == Some(message)
        {
            return false;
        }
        block.progress = Some(message.to_owned());
        out.amend(*id, Arc::new(block.with(Outcome::Pending)))
    }

    fn reset(&self) {
        *self.open.lock().expect("transcript poisoned") = Open::default();
        self.turns.lock().expect("transcript poisoned").clear();
        *self.done_seq.lock().expect("transcript poisoned") = 0;
        *self.unanswered.lock().expect("transcript poisoned") = Unanswered::default();
    }

    fn absorb(&self, logged: &atomcode_harness::session::LoggedEvent, out: &mut StreamWriter<'_>) {
        let fact = &logged.event;
        let mut open = self.open.lock().expect("transcript poisoned");
        let at = Coord::new(fact.turn(), 0);
        open.plan.absorb(fact);
        let ahead = open.ahead.take();
        if matches!(fact, SessionEvent::Injected { .. }) {
            open.ahead = ahead.or(Some(logged.seq));
        }
        // Request headers can repeat across attempts. A successful response or
        // new turn ends the group; timestamps come from the log for replay.
        match fact {
            SessionEvent::TurnStart { .. }
            | SessionEvent::AssistantMessage { .. }
            | SessionEvent::TurnEnd { .. }
            | SessionEvent::Interrupted { .. } => {
                if let Some(id) = open.retry_block.take() {
                    // Settle this request's group, keeping its diagnostics
                    // available through /errors after completion.
                    out.amend(
                        id,
                        Arc::new(crate::provider_notice::RetryBlock {
                            detail: open.retry_details.clone(),
                        }),
                    );
                    out.settle(id);
                }
                open.retry_details.clear();
            }
            _ => {}
        }

        // Read before this fact is folded in, so a `Rewound` is judged by the
        // turns before it.
        let silent_undo = match fact {
            SessionEvent::Rewound { to, scope, .. } if scope.takes_back_conversation() => self
                .turns
                .lock()
                .expect("transcript poisoned")
                .iter()
                .find(|(at, _)| at.contains(to))
                .is_some_and(|(_, turn)| {
                    self.unanswered
                        .lock()
                        .expect("transcript poisoned")
                        .only_a_stopped_prompt(*turn)
                }),
            _ => false,
        };
        self.unanswered
            .lock()
            .expect("transcript poisoned")
            .absorb(fact);
        if let SessionEvent::Interrupted { turn, undone: true } = fact {
            open.skill_uses
                .retain(|(_, used_turn, _)| used_turn != turn);
            open.skills.clear();
            open.skill_notices.clear();
        }
        match fact {
            // Where the turns start, so an undo can say which one it went back
            // to; and the undo itself, as a line in the stream that says so.
            SessionEvent::TurnStart { turn } => {
                self.turns
                    .lock()
                    .expect("transcript poisoned")
                    .push((ahead.unwrap_or(logged.seq)..=logged.seq, *turn));
                // Where the turn's clock starts, for the duration its summary
                // reports. Read off the fact rather than a clock, so replay is
                // deterministic.
                open.stats.files = None;
                open.started_at = Some(logged.at);
                open.touched_plan = false;
                open.last_reply.clear();
                open.sources = Sources::default();
            }
            SessionEvent::Rewound { to, scope, .. } => {
                if scope.takes_back_conversation() {
                    open.skill_uses.retain(|(seq, _, _)| seq < to);
                    open.skills.clear();
                    open.skill_notices.clear();
                    open.sources = Sources::default();
                }
                let to_turn = self
                    .turns
                    .lock()
                    .expect("transcript poisoned")
                    .iter()
                    .find(|(at, _)| at.contains(to))
                    .map(|(_, turn)| *turn);
                // The turns taken back take their part of the plan with them,
                // as the panel's projection does.
                if let Some(turn) = to_turn.filter(|_| scope.takes_back_conversation()) {
                    open.plan.retract_from(turn);
                }
                if silent_undo {
                    return;
                }
                out.emit(
                    at,
                    Arc::new(crate::content::RewoundBlock {
                        to_turn,
                        scope: *scope,
                    }),
                );
            }
            SessionEvent::UserMessage { text, .. } => {
                // A picture the runtime captioned for a text-only model folds the
                // whole recognition into the message so the model reads it. Split
                // it back out: the person's words stay a user line, the VL
                // recognition becomes its own block, folded to one row and opened
                // on a click — not a wall of text under every screenshot.
                if let Some(title) = crate::content::review_assignment_title(text) {
                    out.emit(
                        at,
                        Arc::new(crate::content::InjectedBlock {
                            kind: "review_assignment",
                            origin: title.to_owned(),
                            text: text.clone(),
                            result: false,
                        }),
                    );
                } else if let Some((said, model, caption)) = crate::content::split_vl_caption(text)
                {
                    if !said.is_empty() {
                        out.emit(at, Arc::new(UserSaid::at(said, logged.at)));
                    }
                    out.emit(
                        at,
                        Arc::new(crate::content::VlCaptionBlock {
                            model,
                            text: caption,
                        }),
                    );
                } else {
                    out.emit(at, Arc::new(UserSaid::at(text.clone(), logged.at)));
                }
                let command = text.split_whitespace().next().unwrap_or("");
                let acknowledgement = if command.eq_ignore_ascii_case("/init") {
                    Some(t(Msg::TranscriptInitAcknowledgement))
                } else if command.eq_ignore_ascii_case("/worklog") {
                    Some(t(Msg::TranscriptWorklogAcknowledgement))
                } else {
                    None
                };
                if let Some(text) = acknowledgement {
                    out.emit(
                        at,
                        Arc::new(CommandSaid {
                            text: text.into_owned(),
                            refused: false,
                        }),
                    );
                }
                if !open.skills.is_empty() {
                    let mut names: Vec<&str> = Vec::new();
                    for name in open.skills.iter().flat_map(|(names, _)| names.split(" · ")) {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                    // What was loaded, then what of it an earlier turn had.
                    let started = t(Msg::TranscriptSkillsStarted {
                        names: &names.join(" · "),
                    })
                    .into_owned();
                    let mut said = vec![started];
                    said.append(&mut open.skill_notices);
                    out.emit(
                        at,
                        Arc::new(CommandSaid {
                            text: said.join("\n"),
                            refused: false,
                        }),
                    );
                }
                for (name, text) in open.skills.drain(..) {
                    out.emit(at, Arc::new(SkillBlock { name, text }));
                }
            }

            // Chunks accumulate into one live block rather than one block per
            // token: the model said one thing, and the transcript should show
            // one thing being said.
            SessionEvent::ReasoningDiscarded { .. } => {
                if let Some(Streaming { id, .. }) = open.thought.take() {
                    out.amend(
                        id,
                        Arc::new(ModelThought(t(Msg::ReasoningDiscarded).into_owned())),
                    );
                    out.settle(id);
                }
            }
            SessionEvent::AssistantChunk {
                delta,
                reasoning,
                turn,
                round,
                ..
            } => {
                let at = Coord::new(*turn, *round);
                if delta.is_empty() {
                    return;
                }
                let slot = if *reasoning {
                    &mut open.thought
                } else {
                    &mut open.text
                };
                let content = |text: &str| -> Arc<dyn Content> {
                    if *reasoning {
                        Arc::new(ModelThought(text.to_owned()))
                    } else {
                        // Whatever it looks like: whether it is the answer shows only
                        // when it is over, and an answer has to be seen being written.
                        Arc::new(ModelSaid(text.to_owned()))
                    }
                };
                if let Some(previous) = slot.take_if(|s| s.at != at) {
                    out.settle(previous.id);
                }
                match slot {
                    Some(live) => {
                        live.text.push_str(delta);
                        // Append in place while the block still owns its
                        // content. A rebuild is the fallback: a frame (or any
                        // other holder) may have taken a handle since the last
                        // fold, and then only a new Arc can change it.
                        if !out.append(live.id, delta) {
                            out.amend(live.id, content(&live.text));
                        }
                    }
                    None => {
                        *slot = Some(Streaming {
                            id: out.open(at, content(delta)),
                            at,
                            text: delta.clone(),
                        });
                    }
                }
            }

            // The message settles whatever was streaming and opens a block per
            // call. Calls are opened *here*, before they run, so a person sees
            // what was asked for in the order it was asked for.
            SessionEvent::AssistantMessage {
                text,
                reasoning,
                tool_calls,
                turn,
                round,
                ..
            } => {
                let at = Coord::new(*turn, *round);
                if tool_calls
                    .iter()
                    .any(|c| atomcode_capabilities::tools::todo::is_todo_call(&c.name))
                {
                    open.touched_plan = true;
                }
                open.note_reply(text);
                match open.thought.take() {
                    Some(live) => {
                        out.settle(live.id);
                    }
                    None if !reasoning.is_empty() => {
                        out.emit(at, Arc::new(ModelThought(reasoning.clone())));
                    }
                    None => {}
                }
                // The completed message decides both live and replay. Keep
                // short progress reports and every final reply in plain sight.
                let is_note = !tool_calls.is_empty()
                    && possible_continuation(reasoning, text)
                    && long_passage(text);
                open.finish_text(at, text, is_note, out);
                for call in tool_calls {
                    let mut block = ToolCallBlock::pending(&call.id, &call.name, &call.arguments)
                        .told(open.about(call));
                    if let Some(dir) = out.dir() {
                        block = block.ran_in(dir);
                    }
                    let id = out.open(at, Arc::new(block.with(Outcome::Pending)));
                    open.calls.insert(call.id.clone(), (id, block));
                }
            }

            // What a stopped reply had said. Live, the chunks already drew it
            // and it only settles; replayed from a log that keeps no chunks, it
            // is the only record of the words the person read.
            SessionEvent::PartialReply {
                text,
                reasoning,
                turn,
                round,
            } => {
                let at = Coord::new(*turn, *round);
                open.note_reply(text);
                match open.thought.take() {
                    Some(live) => {
                        out.settle(live.id);
                    }
                    None if !reasoning.is_empty() => {
                        out.emit(at, Arc::new(ModelThought(reasoning.clone())));
                    }
                    None => {}
                }
                open.finish_text(at, text, false, out);
            }

            SessionEvent::ToolExecutionFinished {
                call_id, is_error, ..
            } => {
                if let Some((id, block)) = open.calls.get_mut(call_id) {
                    let outcome = if *is_error {
                        Outcome::Failed(String::new())
                    } else {
                        Outcome::Ok(String::new())
                    };
                    *block = block.with(outcome);
                    out.amend(*id, Arc::new(block.clone()));
                }
            }

            SessionEvent::ToolResultLogged {
                call_id,
                content,
                is_error,
                images,
                ..
            } => {
                let Open { calls, sources, .. } = &mut *open;
                if let Some((_, block)) = calls.get(call_id) {
                    sources.collect(&block.name, &block.args, content, *is_error);
                }
                let named = open
                    .calls
                    .get(call_id)
                    .filter(|_| !*is_error)
                    .and_then(|(_, block)| named_todo_update(block, call_id, content, &open.plan));
                let outcome = if *is_error {
                    Outcome::Failed(content.clone())
                } else {
                    Outcome::Ok(named.unwrap_or_else(|| content.clone()))
                };
                match open.calls.remove(call_id) {
                    Some((id, block)) => {
                        let block = block.with(outcome);
                        if let Some((job, title)) = block.background_job() {
                            open.jobs.insert(job.to_owned(), title);
                        }
                        out.amend(id, Arc::new(block));
                        out.settle(id);
                    }
                    // A result with no call: the log is out of shape, but a
                    // person should still see what came back.
                    None => {
                        let orphan = ToolCallBlock::pending(call_id, "(unpaired)", "{}");
                        out.emit(at, Arc::new(orphan.with(outcome)));
                    }
                }
                for image in images {
                    open.tool_images += 1;
                    out.emit(
                        at,
                        Arc::new(ToolImage {
                            image: image.clone(),
                            ordinal: open.tool_images,
                        }),
                    );
                }
            }

            SessionEvent::Notice {
                notice,
                detail,
                retry,
                ..
            } => {
                if let (atomcode_harness::session::NoticeKind::ProviderRetry, Some(retry)) =
                    (notice, retry)
                {
                    if !open.retry_details.is_empty() {
                        open.retry_details.push('\n');
                    }
                    open.retry_details
                        .push_str(&t(Msg::TranscriptProviderRetry {
                            reason: detail,
                            seconds: retry.backoff_secs,
                            attempt: retry.attempt,
                            max: retry.max_attempts,
                        }));
                    let block = Arc::new(crate::provider_notice::RetryBlock {
                        detail: open.retry_details.clone(),
                    });
                    if let Some(id) = open.retry_block {
                        out.amend(id, block);
                    } else {
                        open.retry_block = Some(out.open(at, block));
                    }
                    return;
                }
                // The runtime writes its rate-limit wait as an English sentence
                // (`host_rows::RateLimitCoding`); said here in the person's
                // language, as the classic screen says it. A provider retry
                // carries its numbers apart from the provider's error, so it is
                // said the same way. Older retries without structured counters
                // keep their raw text in details without inventing retry numbers.
                let raw_detail = detail.clone();
                // Already a finished sentence about what happens next, not an
                // error to sum up.
                if matches!(notice, atomcode_harness::session::NoticeKind::ProviderRetry)
                    && retry.is_none()
                    && crate::provider_notice::continues_by_itself(detail)
                {
                    out.emit(at, Arc::new(NoticeBlock { detail: raw_detail }));
                    return;
                }
                let detail = match (notice, retry) {
                    (atomcode_harness::session::NoticeKind::RateLimited, _) => {
                        rate_limit_wait(detail).unwrap_or_else(|| detail.clone())
                    }
                    (atomcode_harness::session::NoticeKind::ProviderRetry, Some(retry)) => {
                        t(Msg::TranscriptProviderRetry {
                            reason: &crate::provider_notice::reason(detail),
                            seconds: retry.backoff_secs,
                            attempt: retry.attempt,
                            max: retry.max_attempts,
                        })
                        .into_owned()
                    }
                    (atomcode_harness::session::NoticeKind::ProviderRetry, None) => {
                        crate::provider_notice::reason(detail)
                    }
                    _ => detail.clone(),
                };
                let detail =
                    if matches!(notice, atomcode_harness::session::NoticeKind::ProviderRetry) {
                        format!("{detail} · {}", t(Msg::ProviderRetryDetailsHint))
                    } else {
                        detail
                    };
                let summary = Arc::new(NoticeBlock { detail });
                if matches!(notice, atomcode_harness::session::NoticeKind::ProviderRetry) {
                    out.emit(
                        at,
                        Arc::new(crate::provider_notice::DiagnosticBlock {
                            summary,
                            detail: raw_detail,
                        }),
                    );
                } else {
                    out.emit(at, summary);
                }
            }

            // ---- things the harness did that change what the model sees -----
            //
            // Summary folds and dropped history warrant a notice; routine
            // tool-output rewrites stay in the event log without UI noise.
            SessionEvent::Compacted { .. }
                if atomcode_harness::session::is_context_summary(fact) =>
            {
                open.summaries += 1;
                out.emit(
                    at,
                    Arc::new(NoticeBlock {
                        detail: atomcode_i18n::product::t(
                            atomcode_i18n::product::Msg::ContextSummaryRecorded {
                                count: open.summaries,
                            },
                        )
                        .into_owned(),
                    }),
                );
            }
            // Tool-output cleanup is bookkeeping, not a summary of the conversation.
            // Keep the fact in the log without adding a transcript notice.
            SessionEvent::MessagesRewritten { .. } => {}
            SessionEvent::ToolResultsStubbed { through, .. } => {
                out.emit(
                    at,
                    Arc::new(NoticeBlock {
                        detail: t(Msg::TranscriptDropped { through: *through }).into_owned(),
                    }),
                );
            }
            SessionEvent::RateLimitPaused { pause, .. } => {
                out.emit(
                    at,
                    Arc::new(NoticeBlock {
                        detail: rate_limit_pause(pause),
                    }),
                );
            }
            // A member of this session's team stopped for good
            // (`docs/adr/0024` §13). The team panel says so while it is
            // mounted; the conversation should say it too, because a lead whose
            // member is gone is reading a conversation that will not continue.
            SessionEvent::Stopped { .. } => {
                out.emit(
                    at,
                    Arc::new(NoticeBlock {
                        detail: t(Msg::TranscriptMemberEnded).into_owned(),
                    }),
                );
            }

            SessionEvent::Injected { turn, text, origin } => {
                // The log commits model context before the user message it
                // accompanies. Keep that authority and only reorder its visual
                // projection: `/name args`, then a folded, inspectable body.
                if let InjectionOrigin::Skill { name } = origin {
                    open.note_skill(logged.seq, *turn, name, text);
                    return;
                }
                // A member's report is drawn the way a background result is: a
                // head that says who came back, and the report under it, folded
                // until a click (`Presentation::default_folds`). Raw, it was the
                // whole report — often a hundred lines with its own headings —
                // standing open in the lead's conversation with no lid.
                let (text, result) = match origin {
                    InjectionOrigin::Peer { outside: true, .. } => (text.clone(), true),
                    InjectionOrigin::Peer { from, .. } => {
                        let name = from.rsplit('/').next().unwrap_or(from);
                        let body = crate::content::member_report_body(name, text);
                        // The head keeps what the team's own turn-end line said
                        // that matters to a person: a member that was cancelled
                        // or broke off did not report, and must not read as if
                        // it had.
                        let head = match crate::content::member_turn_end(name, text) {
                            None | Some("Stopped") => t(Msg::MemberReportedBack { name }),
                            Some("Cancelled") => t(Msg::MemberTurnCancelled { name }),
                            Some(why) => t(Msg::MemberTurnEndedEarly { name, why }),
                        };
                        (format!("{head}\n{body}"), true)
                    }
                    _ => (text.clone(), false),
                };
                out.emit(
                    at,
                    Arc::new(InjectedBlock {
                        kind: origin_kind(origin),
                        origin: if matches!(origin, InjectionOrigin::Memory) {
                            text.lines()
                                .find(|line| {
                                    line.starts_with(
                                        atomcode_capabilities::memory::context::WARNING_PREFIX,
                                    ) || (line.starts_with("[... ")
                                        && line.contains("older memory ")
                                        && line.contains("omitted to fit the budget; run /memory"))
                                })
                                .map(|_| {
                                    atomcode_i18n::product::t(
                                        atomcode_i18n::product::Msg::MemoryInjectionIncomplete,
                                    )
                                    .into_owned()
                                })
                                .unwrap_or_else(|| origin_label(origin))
                        } else {
                            origin_label(origin)
                        },
                        text,
                        result,
                    }),
                );
            }

            // A question was put. Opened rather than settled, because it has no
            // answer yet — the same shape as a tool call, and for the same
            // reason: the card is what the person is deciding about, and it is
            // already in the conversation rather than only in a panel that
            // would have to be mounted to show it.
            SessionEvent::Asked { question, .. } => {
                let id = out.open(at, Arc::new(card_for(question, None)));
                open.asked = Some((id, question.clone()));
            }

            // And it was closed — with an answer or without one. Amended in
            // place, so the words the person was deciding between stay where
            // they were and only the answer is filled in.
            SessionEvent::Answered { answer, by, .. } => {
                let by_mode = by == atomcode_harness::seams::ANSWERED_BY_MODE;
                let said = match (answer, &open.asked) {
                    // The label the asker gave the value it sent back, so the
                    // word on the card is the word the card offered.
                    (Some(value), Some((_, asked))) => crate::ask::answer_label(
                        value,
                        &asked
                            .options
                            .iter()
                            .find(|a| &a.value == value)
                            .map(|a| a.label.clone())
                            .unwrap_or_else(|| value.clone()),
                    ),
                    (Some(value), None) => value.clone(),
                    // No answer is a refusal. Written the same way whether a
                    // person declined or the turn was cancelled out from under
                    // the question: both are "nobody said yes".
                    //
                    // `by` is deliberately not drawn. It is in the log because a
                    // record of who allowed what is worth having once two
                    // clients can answer; a card that read "拒绝 · the person at
                    // the terminal" would be the log leaking onto the screen.
                    (None, _) => {
                        crate::ask::answer_label(atomcode_harness::seams::ANSWER_DENY, "declined")
                    }
                };
                match open.asked.take() {
                    Some((id, asked)) if by_mode => {
                        let card = card_for(&asked, Some(said));
                        out.amend(id, Arc::new(crate::content::AllowedByMode(card)));
                        out.settle(id);
                    }
                    Some((id, asked)) => {
                        out.amend(id, Arc::new(card_for(&asked, Some(said))));
                        out.settle(id);
                    }
                    // Nothing was asked on screen and nobody answered: nothing
                    // to draw.
                    None if by_mode => {}
                    // An answer with no question in front of it: the log is out
                    // of shape, but a person should still see what was decided.
                    None => {
                        out.emit(
                            at,
                            Arc::new(ChoiceBlock {
                                question: "(unpaired)".into(),
                                options: Vec::new(),
                                answer: Some(said),
                            }),
                        );
                    }
                }
            }

            SessionEvent::ExtensionFact { .. } => {
                if let Some(observation) =
                    atomcode_capabilities::session::events::TurnFiles::from_event(fact)
                {
                    open.stats.files =
                        Some(crate::content::FileTotals::from_observation(observation));
                }
            }
            SessionEvent::TurnEnd { stop, error, .. } => {
                // Anything still open never got its answer. Saying so is the
                // honest ending: a call that was cut is not a call that failed.
                if let Some(live) = open.text.take() {
                    out.settle(live.id);
                }
                if let Some(live) = open.thought.take() {
                    out.settle(live.id);
                }
                // A question the turn ended on top of is a refusal by the seam's
                // own contract — every caller reads a missing answer as one —
                // so the card settles saying that rather than staying lit as
                // though someone were still deciding.
                if let Some((id, asked)) = open.asked.take() {
                    out.amend(
                        id,
                        Arc::new(card_for(
                            &asked,
                            Some(crate::ask::answer_label(
                                atomcode_harness::seams::ANSWER_DENY,
                                "declined",
                            )),
                        )),
                    );
                    out.settle(id);
                }
                for (_, (id, block)) in open.calls.drain() {
                    out.amend(id, Arc::new(block.with(Outcome::Interrupted)));
                    out.settle(id);
                }
                if let Some(sources) = std::mem::take(&mut open.sources).without_mentioned_links() {
                    out.emit(at, Arc::new(sources));
                }
                // The turn's duration: the gap between this reading and the one
                // stamped at `TurnStart`, both on the log's own clock. A turn
                // with no recorded start (a log that predates the stamp) reports
                // none rather than a nonsense figure.
                let start = open.started_at.take();
                // Taken, not read: a turn's cost is spent when the turn ends,
                // and the next `TurnStart` would otherwise be the only thing
                // standing between one turn's figures and the next turn's line.
                let mut stats = std::mem::take(&mut open.stats);
                stats.elapsed_ms = start.map(|s| logged.at.saturating_sub(s)).unwrap_or(0);
                // Asked only of a turn the model ended on its own (every other
                // stop already says it was cut short), that worked the list this
                // turn, and that did not end on a question to the person — the
                // same conditions the runtime nudges under, so a turn that asked
                // the person something, or was about something else, closes as
                // a finish rather than `— 停下`.
                let open_items = if matches!(stop, atomcode_harness::seams::StopReason::Stopped)
                    && open.touched_plan
                    && !atomcode_capabilities::tools::todo::ends_on_a_question(&open.last_reply)
                {
                    open.plan.open_items()
                } else {
                    0
                };
                // A clean stop takes the next rotation slot and advances it; every
                // other outcome leaves the rotation where it is (its label is
                // ignored) so the celebratory verbs are not burned on failures —
                // nor on a stop that left the list open.
                let done_index = {
                    let mut seq = self.done_seq.lock().expect("transcript poisoned");
                    let idx = *seq;
                    if matches!(stop, atomcode_harness::seams::StopReason::Stopped)
                        && open_items == 0
                    {
                        *seq += 1;
                    }
                    idx
                };
                let block = TurnEndBlock {
                    // The typed reason, not a rendering of it: how the turn
                    // ended is what the block draws, and a `{:?}` here would
                    // put a Rust identifier on the screen (see
                    // `content::turn_end_note`).
                    stop: *stop,
                    error: if matches!(stop, atomcode_harness::seams::StopReason::ProviderError) {
                        error.as_deref().map(crate::provider_notice::advice)
                    } else {
                        error.clone()
                    },
                    stats,
                    done_index,
                    open_items,
                    ended_at: crate::content::clock_of(logged.at),
                };
                if matches!(stop, atomcode_harness::seams::StopReason::ProviderError) {
                    if let Some(detail) = error {
                        out.emit(
                            at,
                            Arc::new(crate::provider_notice::DiagnosticBlock {
                                summary: Arc::new(block),
                                detail: detail.clone(),
                            }),
                        );
                    } else {
                        out.emit(at, Arc::new(block));
                    }
                } else {
                    out.emit(at, Arc::new(block));
                }
            }

            // What the turn cost, in the two facts that carry it. `step` and
            // `round` are one counter in the loop, so the steps are read off
            // the same number the requests are numbered with.
            SessionEvent::StepEnd {
                step, tool_calls, ..
            } => {
                open.stats.steps = *step;
                // Each step reports the calls it ran; the turn's tool count is
                // their sum. Unlike `steps` (a running counter read verbatim),
                // this one adds up across the turn.
                open.stats.tools = open.stats.tools.saturating_add(*tool_calls);
            }

            // A round's usage, merged by the loop into one figure per round.
            SessionEvent::Usage { usage, .. } => {
                // Summed, both: the line closing the turn says what it cost and
                // how much of that the cache served, and every request is billed
                // in full — the prefix it re-sends is cheap only when it hits.
                // The last reading alone said `99% cached` for a turn that missed
                // the cache outright twice (see `TurnStats`).
                open.stats.prompt += u64::from(usage.prompt);
                open.stats.cached += u64::from(usage.cached);
                // Output is the one figure that does add up: each round
                // generated its own, and the loop has already folded whatever
                // the provider re-sent within a round.
                open.stats.completion += u64::from(usage.completion);
            }

            // Turn and step boundaries are coordinates, not blocks; request
            // headers are the status module's business.
            _ => {}
        }
    }
}

/// The runtime's rate-limit wait (`rate limited; retrying in 95s`), in the
/// person's language. `None` for any other wording, which is then shown as it
/// was written rather than guessed at.
fn rate_limit_wait(detail: &str) -> Option<String> {
    let secs = detail
        .strip_prefix("rate limited; retrying in ")?
        .strip_suffix('s')?
        .parse::<u64>()
        .ok()?;
    Some(t(Msg::TranscriptRateLimitWaiting { secs }).into_owned())
}

/// An incremental todo update's result with the task's name in it.
///
/// The tool answers `#5 → completed`: the number is all the call carried, and on
/// its own it says nothing — "#5" is only meaningful beside the list, and the
/// list is a panel that may be gone by the time anyone reads the row. The plan
/// this transcript already keeps knows what #5 is, so the row becomes
/// `#5 <task> → completed`, the way the classic screen draws it
/// (`enrich_todo_detail`). `None` for anything else, and for a number the plan
/// has no task for — the tool's own words stand then.
fn named_todo_update(
    block: &ToolCallBlock,
    call_id: &str,
    result: &str,
    plan: &crate::modules::todo::Plan,
) -> Option<String> {
    if !matches!(block.name.as_str(), "todo" | "todowrite") {
        return None;
    }
    let args: serde_json::Value = serde_json::from_str(&block.args).ok()?;
    if args.get("action").and_then(|a| a.as_str()) != Some("update") {
        return None;
    }
    let id = args.get("id").and_then(|x| x.as_u64())?;
    let head = format!("#{id}");
    let rest = result.trim().strip_prefix(&head)?;
    let title = plan.title_as_of(call_id, id)?;
    let title = if crate::width::str_width(&title) > TODO_TITLE_CELLS {
        format!(
            "{}…",
            crate::width::take_width(&title, TODO_TITLE_CELLS.saturating_sub(1))
        )
    } else {
        title
    };
    Some(format!("{head} {title}{rest}"))
}

/// The most of a task's name an update row carries: the row is a line in the
/// transcript, and the full name is in the plan.
const TODO_TITLE_CELLS: usize = 80;

/// Why a rate-limited turn stopped, as the classic screen says it.
///
/// A CodingPlan window carries window data (a reset time and/or a label); a 429
/// from anywhere else carries neither and must not be dressed up as the plan's
/// quota — it gets the provider's own reason instead. Either way the time left
/// is said when known, and never a dangling "until" with nothing after it.
fn rate_limit_pause(pause: &atomcode_harness::events::RateLimitPause) -> String {
    let left = pause.secs_until_reset.map(wait_left);
    let plan = !pause.reset_at_display.is_empty() || !pause.reset_label.is_empty();
    if plan {
        let mut said = t(Msg::TranscriptWindowExhausted {
            until: &pause.reset_at_display,
            left: left.as_deref(),
        })
        .into_owned();
        // What the other end said about it, when it said anything: kept from
        // before, though the classic screen leaves it out for a plan window.
        if let Some(message) = pause.server_message.as_deref().map(str::trim) {
            if !message.is_empty() {
                said.push_str(&format!(" · {message}"));
            }
        }
        said
    } else {
        t(Msg::TranscriptRateLimitedElsewhere {
            reason: pause
                .server_message
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty()),
            left: left.as_deref(),
        })
        .into_owned()
    }
}

/// How long until a window reopens, the way the classic screen writes it:
/// `2h11m`, `45m`, `30s`.
fn wait_left(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outside_peer_is_labelled_with_its_session_identity() {
        let label = origin_label(&InjectionOrigin::Peer {
            from: "other-instance:session".into(),
            outside: true,
            source_turn: None,
        });
        assert!(label.contains("other-instance:session"));
        assert_eq!(
            label,
            t(Msg::InjectedFromSession {
                from: "other-instance:session"
            })
        );
    }

    #[test]
    fn work_sent_to_a_member_is_labelled_as_coming_from_main() {
        let label = origin_label(&InjectionOrigin::Peer {
            from: "lead-1".into(),
            outside: false,
            source_turn: None,
        });
        assert_eq!(label, t(Msg::InjectedFromLead));
        assert_ne!(
            label, "peer",
            "an implementation term is not an input label"
        );
    }

    /// The runtime's English wait sentence is said in the person's language;
    /// any other wording is left alone rather than guessed at.
    #[test]
    fn a_rate_limit_wait_is_said_in_the_persons_language() {
        assert_eq!(
            rate_limit_wait("rate limited; retrying in 95s"),
            Some(t(Msg::TranscriptRateLimitWaiting { secs: 95 }).into_owned())
        );
        assert_eq!(rate_limit_wait("something else happened"), None);
        assert_eq!(rate_limit_wait("rate limited; retrying in soon"), None);
    }

    /// A plan window says when it reopens and how long is left; a 429 from
    /// anywhere else says the provider's reason and is never dressed up as the
    /// plan's quota; neither leaves a dangling "until" when the time is missing.
    #[test]
    fn a_rate_limit_pause_says_what_it_is_and_how_long() {
        use atomcode_harness::events::RateLimitPause;
        let plan = RateLimitPause {
            reset_at_display: "18:09".into(),
            reset_label: "5h".into(),
            secs_until_reset: Some(2 * 3600 + 11 * 60),
            server_message: None,
        };
        assert_eq!(
            rate_limit_pause(&plan),
            t(Msg::TranscriptWindowExhausted {
                until: "18:09",
                left: Some("2h11m")
            })
            .into_owned()
        );

        let plan_no_time = RateLimitPause {
            reset_label: "5h".into(),
            ..RateLimitPause::default()
        };
        assert_eq!(
            rate_limit_pause(&plan_no_time),
            t(Msg::TranscriptWindowExhausted {
                until: "",
                left: None
            })
            .into_owned()
        );

        let elsewhere = RateLimitPause {
            secs_until_reset: Some(90),
            server_message: Some("  余额不足，请充值  ".into()),
            ..RateLimitPause::default()
        };
        assert_eq!(
            rate_limit_pause(&elsewhere),
            t(Msg::TranscriptRateLimitedElsewhere {
                reason: Some("余额不足，请充值"),
                left: Some("1m")
            })
            .into_owned()
        );

        let bare = rate_limit_pause(&RateLimitPause::default());
        assert_eq!(
            bare,
            t(Msg::TranscriptRateLimitedElsewhere {
                reason: None,
                left: None
            })
            .into_owned()
        );
        assert!(
            !bare.trim_end().ends_with("等到") && !bare.trim_end().ends_with("until"),
            "{bare}"
        );
    }

    #[test]
    fn the_time_left_reads_as_the_classic_screen_writes_it() {
        assert_eq!(wait_left(2 * 3600 + 11 * 60 + 5), "2h11m");
        assert_eq!(wait_left(45 * 60), "45m");
        assert_eq!(wait_left(30), "30s");
    }
    use crate::block::{Slot, Stream};
    use crate::conformance;

    fn fold(facts: &[SessionEvent]) -> Stream {
        let mut s = Stream::new();
        let t = Transcript::default();
        for (i, f) in facts.iter().enumerate() {
            let mut w = s.writer(ID);
            t.absorb(&conformance::logged(i, f), &mut w);
        }
        s
    }

    #[test]
    fn web_sources_follow_the_reply_and_skip_links_already_present() {
        let message = |round, text: &str, tool_calls| SessionEvent::AssistantMessage {
            turn: 1,
            round,
            text: text.into(),
            reasoning: String::new(),
            tool_calls,
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        let stream = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            message(1, "见 https://example.com/earlier，然后继续。", vec![atomcode_kernel::tool::ToolCall {
                id: "search".into(), name: "web_search".into(), arguments: "{}".into()
            }]),
            SessionEvent::ToolResultLogged {
                turn: 1, round: 1, call_id: "search".into(), is_error: false, images: Vec::new(),
                content: "Title: Already linked\nURL: https://example.com/cited\n\nTitle: Earlier\nURL: https://example.com/earlier\n\nTitle: Additional reading\nURL: https://example.org/read".into(),
            },
            message(2, "See [the cited page](https://example.com/cited).", vec![]),
            SessionEvent::TurnEnd {
                turn: 1, stop: atomcode_harness::seams::StopReason::Stopped, error: None,
            },
        ]);
        let blocks = stream.slots();
        let index = blocks
            .iter()
            .position(|slot| slot.block().kind() == "web_sources")
            .unwrap();
        assert_eq!(blocks[index - 1].block().kind(), "assistant");
        let lines = blocks[index]
            .block()
            .content
            .lines(&crate::block::RenderCtx::bare(80));
        assert_eq!(lines[1].plain(), "- Additional reading");
        assert!(lines[1]
            .spans
            .iter()
            .any(|span| span.link.as_deref() == Some("https://example.org/read")));
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn a_finished_call_changes_its_marker_before_the_batch_returns() {
        let mut facts = vec![
            SessionEvent::AssistantMessage {
                turn: 1,
                round: 1,
                text: String::new(),
                reasoning: String::new(),
                tool_calls: ["slow", "fast"]
                    .into_iter()
                    .map(|name| atomcode_kernel::tool::ToolCall {
                        id: name.into(),
                        name: name.into(),
                        arguments: "{}".into(),
                    })
                    .collect(),
                reasoning_blocks: Vec::new(),
                meta: None,
            },
            SessionEvent::ToolExecutionFinished {
                turn: 1,
                round: 1,
                call_id: "fast".into(),
                is_error: false,
            },
        ];
        let tool_text = |facts: &[SessionEvent]| {
            let ctx = crate::block::RenderCtx::bare(80);
            fold(facts)
                .slots()
                .iter()
                .filter_map(|slot| slot.block().content.as_tool_call())
                .map(|tool| crate::block::Content::reading_text(tool, &ctx))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let pending = tool_text(&facts);
        assert!(pending.contains("⋯ slow"), "{pending}");
        assert!(pending.contains("✓ fast"), "{pending}");

        facts.push(SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "fast".into(),
            content: "result from the fast tool".into(),
            is_error: false,
            images: Vec::new(),
        });
        let settled = tool_text(&facts);
        assert_eq!(settled.matches("✓ fast").count(), 1, "{settled}");
        assert!(settled.contains("result from the fast tool"), "{settled}");
    }

    #[test]
    fn tool_pictures_keep_count_across_calls_and_turns() {
        let result = |turn, id: &str| SessionEvent::ToolResultLogged {
            turn,
            round: 1,
            call_id: id.into(),
            content: String::new(),
            is_error: false,
            images: vec![atomcode_kernel::message::ImageContent {
                media_type: "image/png".into(),
                data: id.into(),
            }],
        };
        let stream = fold(&[
            result(1, "a"),
            result(1, "b"),
            SessionEvent::TurnStart { turn: 2 },
            result(2, "c"),
        ]);
        let ctx = crate::block::RenderCtx::bare(80);
        let labels: Vec<_> = stream
            .slots()
            .iter()
            .filter(|s| s.block().kind() == "tool_image")
            .map(|s| s.block().content.lines(&ctx)[0].plain())
            .collect();
        assert_eq!(labels.len(), 3);
        for (i, label) in labels.iter().enumerate() {
            assert!(label.starts_with("  "), "{label}");
            assert!(
                label.ends_with(t(Msg::ToolImage { ordinal: i + 1 }).as_ref()),
                "{label}"
            );
        }
    }

    #[test]
    fn tool_result_pictures_replay_in_order_even_when_failed_or_unpaired() {
        let image = |data: &str| atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: data.into(),
        };
        let facts = [SessionEvent::ToolResultLogged {
            turn: 2,
            round: 3,
            call_id: "missing".into(),
            content: "failed with pictures".into(),
            is_error: true,
            images: vec![image("first-bytes"), image("second-bytes")],
        }];
        let first = fold(&facts);
        let replay = fold(&facts);
        let signature = |s: &Stream| {
            s.slots()
                .iter()
                .map(|slot| {
                    let b = slot.block();
                    (
                        b.kind(),
                        b.content_hash(),
                        b.content.reading_text(&crate::block::RenderCtx::bare(80)),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(signature(&first), signature(&replay));
        let kinds: Vec<_> = first.slots().iter().map(|s| s.block().kind()).collect();
        assert_eq!(kinds, ["tool_call", "tool_image", "tool_image"]);
        let images: Vec<_> = first
            .slots()
            .iter()
            .filter_map(|s| s.block().content.result_image())
            .collect();
        assert_eq!(
            images
                .iter()
                .map(|image| image.data.as_str())
                .collect::<Vec<_>>(),
            ["first-bytes", "second-bytes"]
        );
        assert!(!signature(&first)
            .iter()
            .any(|(_, _, text)| text.contains("first-bytes") || text.contains("second-bytes")));
    }

    #[test]
    fn incomplete_memory_is_visible_even_when_the_injection_is_folded() {
        // Asserted in this binary's Chinese: moving the process-wide locale
        // to English here was seen by tests reading it unlocked.
        let _locale = atomcode_i18n::test_lock();
        for text in [
            "=== MEMORY ===\nMemory warning: 48 entries omitted to fit the budget; run /memory to review.\n- kept",
            "=== MEMORY ===\n- kept\n[... 48 older memory entries omitted to fit the budget; run /memory to review]",
        ] {
            let stream = fold(&[SessionEvent::Injected { turn: 1, text: text.into(), origin: InjectionOrigin::Memory }]);
            let summary = stream.slots()[0].block().content.summary(&crate::block::RenderCtx::bare(100)).plain();
            assert!(summary.contains("记忆未完整加载"), "{summary}");
            assert!(summary.contains("/memory"), "{summary}");
            let body = stream.slots()[0].block().content.lines(&crate::block::RenderCtx::bare(300))
                .iter().map(|line| line.plain()).collect::<Vec<_>>().join("\n");
            assert!(body.contains("omitted"), "{body}");
            assert!(body.contains("48"), "{body}");
        }
    }

    /// Every line of every block, joined — for judging that something was said
    /// at all, rather than where.
    fn said(s: &Stream) -> String {
        s.slots()
            .iter()
            .flat_map(|x| {
                crate::block::Content::lines(
                    &*x.block().content,
                    &crate::block::RenderCtx::bare(80),
                )
            })
            .map(|l| l.plain())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Summary folds and dropped results remain visible; routine tool-output
    /// rewrites do not add bookkeeping notices to the conversation.
    #[test]
    fn summary_folds_are_visible_but_tool_output_cleanup_is_silent() {
        use atomcode_harness::session::RewrittenText;
        // Asserts the Chinese wording, so it must not race a parallel test
        // flipping the process-global locale — same class as the conformance
        // criteria; hold the lock for the draw.
        let _locale = crate::i18n::test_lock();
        let s = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::Compacted {
                turn: 1,
                through: 7,
                from: 1,
                summary: "早先说过的事".into(),
            },
            SessionEvent::MessagesRewritten {
                turn: 1,
                texts: vec![
                    RewrittenText {
                        seq: 3,
                        text: "…".into(),
                    },
                    RewrittenText {
                        seq: 5,
                        text: "…".into(),
                    },
                ],
            },
            SessionEvent::ToolResultsStubbed {
                turn: 1,
                through: 9,
            },
        ]);
        let drawn = said(&s);
        assert!(
            drawn.contains("上下文已摘要") && drawn.contains("第 1 次"),
            "a committed summary has a numbered notice:\n{drawn}"
        );
        assert!(
            !drawn.contains("工具输出被就地换短"),
            "routine cleanup stays silent:\n{drawn}"
        );
        assert!(
            drawn.contains("#9") && drawn.contains("没有再发给模型"),
            "and where results stopped being sent:\n{drawn}"
        );
    }

    /// A retry is said once, in the person's language, around the provider's
    /// own error; a retry logged before its numbers were kept apart is shown as
    /// it was written.
    #[test]
    fn a_provider_retry_says_the_error_and_when_it_tries_again() {
        use atomcode_harness::session::{NoticeKind, RetryAttempt};
        let s = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::Notice {
                turn: 1,
                notice: NoticeKind::ProviderRetry,
                detail: "connection refused".into(),
                retry: Some(RetryAttempt {
                    attempt: 1,
                    max_attempts: 2,
                    backoff_secs: 3,
                }),
            },
            SessionEvent::Notice {
                turn: 1,
                notice: NoticeKind::ProviderRetry,
                detail: "gateway reset; retrying in 6s (2/2)".into(),
                retry: None,
            },
        ]);
        let drawn = said(&s);
        assert!(
            drawn.contains("connection refused"),
            "raw diagnostics remain available: {drawn}"
        );
        let folded = s
            .slots()
            .iter()
            .flat_map(|slot| {
                slot.block()
                    .content
                    .summary_lines(&crate::block::RenderCtx::bare(100))
            })
            .map(|line| line.plain())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !folded.contains("connection refused"),
            "routine structured retries are folded away: {folded}"
        );
        assert!(
            drawn.contains("gateway reset; retrying in 6s (2/2)"),
            "{drawn}"
        );
    }

    #[test]
    fn repeated_failures_keep_one_quiet_expandable_group() {
        use atomcode_harness::session::{HeaderReason, NoticeKind, RetryAttempt};
        let t = Transcript::default();
        let mut s = Stream::new();
        let mut events = vec![
            (0, SessionEvent::TurnStart { turn: 1 }),
            (
                0,
                SessionEvent::RequestHeader {
                    turn: 1,
                    round: 1,
                    model: "model".into(),
                    reason: HeaderReason::Append,
                },
            ),
        ];
        for (attempt, at) in [(1, 10_000), (2, 30_000), (3, 65_000), (4, 90_000)] {
            events.push((
                at,
                SessionEvent::Notice {
                    turn: 1,
                    notice: NoticeKind::ProviderRetry,
                    detail: format!("original-{attempt}"),
                    retry: Some(RetryAttempt {
                        attempt,
                        max_attempts: 5,
                        backoff_secs: 3,
                    }),
                },
            ));
        }
        for (i, (at, event)) in events.iter().enumerate() {
            let mut logged = conformance::logged(i, event);
            logged.at = *at;
            t.absorb(&logged, &mut s.writer(ID));
            if i == 3 {
                assert!(s.slots().iter().all(|slot| slot
                    .block()
                    .content
                    .summary_lines(&crate::block::RenderCtx::bare(100))
                    .is_empty()));
            }
        }
        let groups: Vec<_> = s
            .slots()
            .iter()
            .filter(|slot| slot.block().content.kind() == "provider_diagnostic")
            .collect();
        assert_eq!(groups.len(), 1);
        let hint = groups[0]
            .block()
            .content
            .summary_lines(&crate::block::RenderCtx::bare(100))
            .iter()
            .map(|line| line.plain())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(hint.is_empty(), "{hint}");
        let details = said(&s);
        for n in 1..=4 {
            assert!(details.contains(&format!("original-{n}")));
        }
        let response = conformance::logged(
            9,
            &SessionEvent::AssistantMessage {
                turn: 1,
                round: 1,
                text: "recovered".into(),
                reasoning: String::new(),
                tool_calls: vec![],
                reasoning_blocks: vec![],
                meta: None,
            },
        );
        t.absorb(&response, &mut s.writer(ID));
        assert!(
            s.slots()
                .iter()
                .filter(|slot| slot.block().content.kind() == "provider_diagnostic")
                .all(|slot| slot
                    .block()
                    .content
                    .summary_lines(&crate::block::RenderCtx::bare(100))
                    .is_empty()),
            "a completed request must not still claim it is retrying"
        );
        assert!(
            said(&s).contains("original-4"),
            "successful recovery keeps diagnostics"
        );
        // A new request after a completed response starts a fresh quiet group.
        let next = conformance::logged(10, &SessionEvent::TurnStart { turn: 2 });
        t.absorb(&next, &mut s.writer(ID));
        let mut retry = conformance::logged(
            11,
            &SessionEvent::Notice {
                turn: 2,
                notice: NoticeKind::ProviderRetry,
                detail: "new-request".into(),
                retry: Some(RetryAttempt {
                    attempt: 1,
                    max_attempts: 5,
                    backoff_secs: 3,
                }),
            },
        );
        retry.at = 200_000;
        t.absorb(&retry, &mut s.writer(ID));
        let groups: Vec<_> = s
            .slots()
            .iter()
            .filter(|slot| slot.block().content.kind() == "provider_diagnostic")
            .collect();
        assert_eq!(groups.len(), 2);
        assert!(groups[1]
            .block()
            .content
            .summary_lines(&crate::block::RenderCtx::bare(100))
            .is_empty());
    }

    /// A pause is on screen with the time it ends, because the screen is
    /// otherwise a conversation that simply stopped (A6).
    #[test]
    fn being_rate_limited_says_so_and_says_until_when() {
        use atomcode_harness::session::RateLimitPause;
        let s = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::RateLimitPaused {
                turn: 1,
                pause: RateLimitPause {
                    reset_at_display: "14:30".into(),
                    reset_label: "14:30".into(),
                    secs_until_reset: Some(600),
                    server_message: Some("配额用完了".into()),
                },
            },
        ]);
        let drawn = said(&s);
        let window = t(Msg::TranscriptWindowExhausted {
            until: "14:30",
            left: Some("10m"),
        })
        .into_owned();
        // The head of the sentence — what happened, until when, how long is
        // left — fits one row; the rest wraps.
        let head = window.split(" · ").next().expect("a head");
        assert!(
            drawn.contains(head),
            "it says what happened, until when and how long is left:\n{drawn}"
        );
        assert!(
            drawn.contains("配额用完了"),
            "and what the other end said about it:\n{drawn}"
        );
    }

    /// A member that stopped for good says so in its own conversation (A8): the
    /// team panel is a panel a screen may not have mounted, and the log is what
    /// every screen reads.
    #[test]
    fn a_member_that_stopped_says_so_in_its_own_conversation() {
        let s = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::Stopped { turn: 1 },
        ]);
        assert!(
            said(&s).contains("已经结束"),
            "the stop is on screen:\n{}",
            said(&s)
        );
    }

    fn kinds(s: &Stream) -> Vec<&'static str> {
        s.slots().iter().map(|x| x.block().kind()).collect()
    }

    #[test]
    fn a_skill_body_is_inspectable_but_not_a_second_user_block() {
        let stream = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::Injected {
                turn: 1,
                text: "# very long SKILL.md body".into(),
                origin: InjectionOrigin::Skill {
                    name: "review".into(),
                },
            },
            SessionEvent::UserMessage {
                turn: 1,
                text: "/review this patch".into(),
                images: Vec::new(),
            },
        ]);
        let shown = said(&stream);
        assert!(shown.contains("/review this patch"), "{shown}");
        assert!(shown.contains("⎿ Skill: review"), "{shown}");
        assert_eq!(kinds(&stream), vec!["user", "command", "skill"]);
        assert!(shown.contains("按 review 开始"), "{shown}");
        let skill = stream.slots()[2].block();
        let folded = skill
            .content
            .summary(&crate::block::RenderCtx::bare(80))
            .plain();
        assert!(folded.contains("⎿ Skill: review"), "{folded}");
        assert!(!folded.contains("SKILL.md body"), "{folded}");
        assert!(shown.contains("SKILL.md body"), "{shown}");
        let narrow = skill.content.lines(&crate::block::RenderCtx::bare(12));
        assert!(narrow.iter().all(|line| line.width() <= 12));
        assert!(narrow.iter().any(|line| line.plain().contains("review")));
    }

    #[test]
    fn a_seeded_skill_only_names_the_reload_once_and_keeps_the_new_body() {
        let _locale = crate::i18n::test_lock();
        let skill = |turn, text: &str| SessionEvent::Injected {
            turn,
            text: text.into(),
            origin: InjectionOrigin::Skill {
                name: "review".into(),
            },
        };
        let stream = fold(&[
            skill(1, ""),
            skill(2, "new instructions"),
            SessionEvent::UserMessage {
                turn: 2,
                text: "/review".into(),
                images: Vec::new(),
            },
        ]);
        let shown = said(&stream);
        assert_eq!(kinds(&stream), ["user", "command", "skill"]);
        let started = t(Msg::TranscriptSkillsStarted { names: "review" });
        assert_eq!(shown.matches(started.as_ref()).count(), 1, "{shown}");
        assert_eq!(shown.matches("Skill: review").count(), 1, "{shown}");
        let reload = crate::i18n::product::t(crate::i18n::product::Msg::CmdSkillReload {
            name: "review",
            turn: 1,
        });
        assert!(shown.contains(reload.as_ref()), "{shown}");
        assert!(shown.contains("new instructions"), "{shown}");
        let folded = stream.slots()[2]
            .block()
            .content
            .summary(&crate::block::RenderCtx::bare(80))
            .plain();
        assert!(
            folded.contains("⎿ Skill") && !folded.contains("new instructions"),
            "{folded}"
        );
    }

    #[test]
    fn repeated_skills_have_fact_derived_notices_and_rewind_removes_the_history() {
        use atomcode_harness::session::RewindScope;
        // Asserted in this binary's Chinese, without moving the locale.
        let _locale = crate::i18n::test_lock();
        let skill = |turn, name: &str| SessionEvent::Injected {
            turn,
            text: "body".into(),
            origin: InjectionOrigin::Skill { name: name.into() },
        };
        let user = |turn| SessionEvent::UserMessage {
            turn,
            text: "/skills review task".into(),
            images: Vec::new(),
        };
        let last_load = |facts: &[SessionEvent]| {
            let stream = fold(facts);
            stream
                .slots()
                .iter()
                .rev()
                .take_while(|slot| slot.block().kind() != "user")
                .flat_map(|slot| {
                    slot.block()
                        .content
                        .lines(&crate::block::RenderCtx::bare(200))
                })
                .map(|line| line.plain())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut facts = vec![
            SessionEvent::TurnStart { turn: 1 },
            skill(1, "review"),
            user(1),
            SessionEvent::TurnStart { turn: 2 },
            skill(2, "review · plan · plan"),
            user(2),
        ];
        let notice = crate::i18n::product::t(crate::i18n::product::Msg::CmdSkillReload {
            name: "review",
            turn: 1,
        });
        let loaded = last_load(&facts);
        assert!(loaded.contains(notice.as_ref()), "{loaded}");
        assert!(loaded.contains("Skill: review · plan "), "{loaded}");
        let started = t(Msg::TranscriptSkillsStarted {
            names: "review · plan",
        });
        assert!(loaded.contains(started.as_ref()), "{loaded}");
        facts.push(SessionEvent::Rewound {
            turn: 2,
            to: 1,
            scope: RewindScope::Conversation,
        });
        facts.extend([
            SessionEvent::TurnStart { turn: 3 },
            skill(3, "review"),
            user(3),
        ]);
        let after_rewind = last_load(&facts);
        assert!(after_rewind.contains("Skill: review"), "{after_rewind}");
        assert!(!after_rewind.contains("再次注入"));
        // A custom command with the same name never establishes skill history.
        let after_command = last_load(&[
            SessionEvent::TurnStart { turn: 1 },
            skill(1, "[command] review"),
            user(1),
            SessionEvent::TurnStart { turn: 2 },
            skill(2, "review"),
            user(2),
        ]);
        assert!(after_command.contains("Skill: review"), "{after_command}");
        assert!(!after_command.contains("再次注入"));
    }

    #[test]
    fn built_in_command_acknowledgements_follow_the_invocation_before_the_reply() {
        for invocation in ["/init", "/worklog", "/worklog yesterday"] {
            let stream = fold(&[
                SessionEvent::TurnStart { turn: 1 },
                SessionEvent::UserMessage {
                    turn: 1,
                    text: invocation.into(),
                    images: Vec::new(),
                },
                SessionEvent::AssistantChunk {
                    turn: 1,
                    round: 1,
                    delta: "answer".into(),
                    reasoning: false,
                },
            ]);
            assert_eq!(
                kinds(&stream),
                vec!["user", "command", "assistant"],
                "{invocation}"
            );
        }
    }

    /// Esc before the model said anything takes the turn back, and the undo that
    /// does it leaves no line: the person has the words in the composer again,
    /// and a `已回到第 N 轮之前` for a message nobody answered is a trace of
    /// something that, for them, was never sent. An undo of a turn the model
    /// did answer still says so.
    #[test]
    fn taking_back_a_prompt_stopped_before_any_answer_leaves_no_line() {
        use atomcode_harness::session::RewindScope;
        let said = |turn: u64, text: &str| SessionEvent::UserMessage {
            turn,
            text: text.into(),
            images: Vec::new(),
        };
        let ended = |turn: u64| SessionEvent::TurnEnd {
            turn,
            stop: atomcode_kernel::event::StopReason::Cancelled,
            error: None,
        };
        let undo = SessionEvent::Rewound {
            turn: 2,
            to: 3,
            scope: RewindScope::Conversation,
        };
        let stopped = [
            SessionEvent::TurnStart { turn: 1 },
            said(1, "the first thing"),
            SessionEvent::TurnStart { turn: 2 },
            said(2, "你好"),
            SessionEvent::Interrupted {
                turn: 2,
                undone: false,
            },
            ended(2),
            undo.clone(),
        ];
        assert!(
            !kinds(&fold(&stopped)).contains(&"rewound"),
            "{:?}",
            kinds(&fold(&stopped))
        );

        let answered = [
            SessionEvent::TurnStart { turn: 1 },
            said(1, "the first thing"),
            SessionEvent::TurnStart { turn: 2 },
            said(2, "你好"),
            SessionEvent::PartialReply {
                turn: 2,
                round: 1,
                text: "你好!".into(),
                reasoning: String::new(),
            },
            SessionEvent::Interrupted {
                turn: 2,
                undone: false,
            },
            ended(2),
            undo,
        ];
        assert!(kinds(&fold(&answered)).contains(&"rewound"));
    }

    /// An undo is a line in the conversation, and it says which turn the session
    /// went back to and how far the undo reached (`docs/adr/0024` §17).
    ///
    /// The turn number is the transcript's to work out: the fact names the
    /// sequence number it rewound to, because that is what the log can be
    /// truncated by — and a person reads turns, not sequence numbers.
    #[test]
    fn an_undo_says_which_turn_it_went_back_to_and_how_far_it_reached() {
        use atomcode_harness::session::RewindScope;
        let said = |turn: u64, text: &str| SessionEvent::UserMessage {
            turn,
            text: text.into(),
            images: Vec::new(),
        };
        // Turn 2 opens at seq 3 — `conformance::logged` numbers from one.
        let facts = [
            SessionEvent::TurnStart { turn: 1 },
            said(1, "the first thing"),
            SessionEvent::TurnStart { turn: 2 },
            said(2, "the second thing"),
            SessionEvent::Rewound {
                turn: 2,
                to: 3,
                scope: RewindScope::Both,
            },
        ];
        let s = fold(&facts);
        let line = |s: &Stream| -> String {
            s.slots()
                .iter()
                .filter(|x| x.block().kind() == "rewound")
                .map(|x| {
                    crate::block::Content::lines(
                        &*x.block().content,
                        &crate::block::RenderCtx::bare(60),
                    )
                    .iter()
                    .map(|l| l.plain())
                    .collect::<Vec<_>>()
                    .join("\n")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let drawn = line(&s);
        assert!(
            drawn.contains("第 2 轮"),
            "the turn it went back to, not the sequence number it was logged \
             against:\n{drawn}"
        );
        assert!(
            drawn.contains("对话与工作区"),
            "and how far it reached:\n{drawn}"
        );

        // In a log converted from a snapshot, what was given for a turn is ahead
        // of its start, and the undo goes back to there.
        let mut converted = facts.to_vec();
        converted.insert(
            2,
            SessionEvent::Injected {
                turn: 1,
                text: "given for the second".into(),
                origin: atomcode_harness::session::InjectionOrigin::Continuation,
            },
        );
        let drawn = line(&fold(&converted));
        assert!(drawn.contains("第 2 轮"), "{drawn}");

        // A `to` that names no turn start — an undo whose turn the screen never
        // saw, which is what a resumed session can hand it — still draws a line.
        // Losing the undo entirely would leave a conversation that silently
        // disagrees with the model's.
        let mut earlier = facts.to_vec();
        earlier[4] = SessionEvent::Rewound {
            turn: 2,
            to: 99,
            scope: RewindScope::Conversation,
        };
        let drawn = line(&fold(&earlier));
        assert!(
            drawn.contains("更早的一轮") && drawn.contains("对话"),
            "an undo the screen cannot date is still an undo:\n{drawn}"
        );
    }

    #[test]
    fn an_answered_question_is_one_settled_card_in_the_conversation() {
        let s = fold(&conformance::facts());
        // The whole card, not just its summary line: what was asked, the answers
        // that were offered, and which one was taken. A card that lost its
        // options would still read as an answer — with no way to tell what the
        // person was choosing between.
        let cards: Vec<String> = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "choice")
            .map(|x| {
                assert!(
                    x.is_settled(),
                    "a card is settled once it is closed: nothing about it is \
                     still being decided"
                );
                crate::block::Content::lines(
                    &*x.block().content,
                    &crate::block::RenderCtx::bare(80),
                )
                .iter()
                .map(|l| l.plain())
                .collect::<Vec<_>>()
                .join("\n")
            })
            .collect();
        // Three ways a question ends, and all three are on the screen: answered,
        // closed with nothing, and the turn ending on top of one. The third is
        // the one a fold can get wrong without anyone noticing — it arrives
        // with no answer of its own.
        assert_eq!(cards.len(), 3, "one card per question: {cards:?}");
        // What was asked, with the call's own subject. The screen used to compose
        // this itself, out of the question it happened to be holding — which is
        // exactly why a remount lost it.
        assert!(
            cards[0].contains("write_file") && cards[0].contains("notes.md"),
            "the call under review is on the card:\n{}",
            cards[0]
        );
        assert!(
            cards[0].contains("允许一次"),
            "and the answer that was taken, in the words the card offered it in:\n{}",
            cards[0]
        );
        // Closed with no answer: a refusal, not silence and not consent.
        assert!(
            cards[1].contains("拒绝") && cards[1].contains("Allow `bash` to run?"),
            "a question closed with nothing still says what it was:\n{}",
            cards[1]
        );
        // And the one the turn ended on top of. It never got an answer of its
        // own, and the seam's contract is that a missing answer is a refusal —
        // so the card must not keep saying the person has not decided yet.
        assert!(
            cards[2].contains("拒绝") && cards[2].contains("telemetry"),
            "a question a finished turn left behind settles as a refusal:\n{}",
            cards[2]
        );
    }

    crate::tui_conformance!(producer || Transcript::new() as Arc<dyn Producer>, as transcript_conformance);

    #[test]
    fn chunks_become_one_growing_block_not_one_block_each() {
        let s = fold(&conformance::facts()[..7]);
        let text: Vec<_> = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "assistant")
            .collect();
        assert_eq!(text.len(), 1, "one thing said, one block");
        assert!(text[0].is_live(), "still being said");
        assert_eq!(
            text[0]
                .block()
                .content
                .lines(&crate::block::RenderCtx::bare(80))[0]
                .plain(),
            "Looking."
        );
    }

    #[test]
    fn a_tool_call_is_one_block_that_later_learns_its_result() {
        let s = fold(&conformance::facts());
        let calls: Vec<_> = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "tool_call")
            .collect();
        // One block per call, not one per fact: the call and its result are
        // two facts that have to land in the same block. The corpus has three
        // calls, so six facts must fold into three blocks.
        let in_corpus = conformance::facts()
            .iter()
            .filter_map(|f| match f {
                atomcode_harness::session::SessionEvent::AssistantMessage {
                    tool_calls, ..
                } => Some(tool_calls.len()),
                _ => None,
            })
            .sum::<usize>();
        assert_eq!(
            calls.len(),
            in_corpus,
            "one block per call, not one per fact"
        );
        assert!(calls.iter().all(|c| c.is_settled()));
        // The outcome is in the words on the result line, not in the header
        // glyph — the header is `●` for every call, the way tuix draws it. That
        // is also a better thing to assert: it does not depend on colour, and a
        // person reading a colourless terminal is reading the same words.
        let rendered: Vec<Vec<String>> = calls
            .iter()
            .map(|c| {
                c.block()
                    .content
                    .lines(&crate::block::RenderCtx::bare(60))
                    .iter()
                    .map(|l| l.plain())
                    .collect()
            })
            .collect();
        assert!(rendered[0][0].contains("a.rs"), "{rendered:?}");
        assert!(!rendered[0][1].contains("失败"), "{rendered:?}");
        assert!(
            rendered[1][1].contains("失败"),
            "the failing one says so: {rendered:?}"
        );
    }

    #[test]
    fn turn_file_summary_uses_only_the_checkpoint_and_does_not_leak_to_the_next_turn() {
        use atomcode_capabilities::session::{events::TurnFiles, FileChangeSummary};
        let end = |turn| SessionEvent::TurnEnd {
            turn,
            stop: atomcode_harness::seams::StopReason::Stopped,
            error: None,
        };
        let s = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            TurnFiles::Measured {
                files: vec![
                    FileChangeSummary {
                        path: "a".into(),
                        additions: 8,
                        deletions: 3,
                        binary: false,
                    },
                    FileChangeSummary {
                        path: "b".into(),
                        additions: 0,
                        deletions: 0,
                        binary: true,
                    },
                ],
            }
            .into_event("s", 1),
            end(1),
            SessionEvent::TurnStart { turn: 2 },
            TurnFiles::Measured { files: vec![] }.into_event("s", 2),
            end(2),
            SessionEvent::TurnStart { turn: 3 },
            TurnFiles::Unavailable.into_event("s", 3),
            end(3),
            SessionEvent::TurnStart { turn: 4 },
            end(4),
            SessionEvent::TurnStart { turn: 5 },
            TurnFiles::Summarized(atomcode_capabilities::session::rewind::RewindTotals {
                count: 25000,
                additions: 7,
                deletions: 6,
                binary: 5,
            })
            .into_event("s", 5),
            end(5),
        ]);
        let lines: Vec<String> = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "turn_end")
            .map(|x| {
                x.block()
                    .content
                    .lines(&crate::block::RenderCtx::bare(100))
                    .iter()
                    .map(|l| l.plain())
                    .collect()
            })
            .collect();
        assert!(
            lines[0].contains("2 个文件 +8 -3") && lines[0].contains("1 个二进制"),
            "{lines:?}"
        );
        assert!(!lines[1].contains("文件"));
        assert!(lines[2].contains("文件变更统计不可用"));
        assert!(!lines[3].contains("文件"));
        assert!(
            lines[4].contains("25000 个文件 +7 -6") && lines[4].contains("5 个二进制"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_turn_that_reported_usage_closes_with_what_it_cost() {
        // The corpus' turn 1: one step, two tool calls, one request reporting
        // 1200 tokens of context of which 400 were cached, and 80 tokens out —
        // so a billable cost of `80 + (1200 - 400) = 880` tokens and a 33% hit
        // rate, in tuix's `轮 · 工具 · dur · tokens · cached` shape.
        let s = fold(&conformance::facts());
        let ends: Vec<Vec<String>> = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "turn_end")
            .map(|x| {
                x.block()
                    .content
                    .lines(&crate::block::RenderCtx::bare(60))
                    .iter()
                    .map(|l| l.plain())
                    .collect()
            })
            .collect();
        assert_eq!(ends.len(), 2, "two turns end in the corpus: {ends:?}");
        // All of it, on whichever row: at this width the figures can take the
        // row under the outcome.
        let said = ends[0].join("\n");
        for want in ["1 轮", "2 工具", "880 tokens", "本轮缓存 33%"] {
            assert!(said.contains(want), "{want} missing from {:?}", ends[0]);
        }
        // Turn 2 was a self-cancel: it draws no separator in the transcript now —
        // it closes on the composer instead.
        assert!(ends[1].is_empty(), "a cancel draws nothing: {:?}", ends[1]);
    }

    /// A turn's hit rate and cost are over every request it sent, not its last.
    ///
    /// The 14 requests of a real turn (session `ffd4eacc`): the 5th and 12th
    /// missed the cache outright, and the last hit 99.6%. The line closed on
    /// `13.11K tokens · 99% cached` — the last request's — while the footer,
    /// summing the same requests, said 66%. Summed, the two agree.
    /// Summed past `u32::MAX`, the figures stay true. Two requests of three
    /// billion each, two billion of each cached: 66% cached. A saturating `u32`
    /// stopped the input at 4.29 billion while the cache went on to four, and
    /// the line said 93%.
    #[test]
    fn a_turn_s_sums_do_not_stop_at_u32() {
        use atomcode_kernel::stream::TokenUsage;
        let reading = |round| SessionEvent::Usage {
            turn: 1,
            round,
            usage: TokenUsage {
                prompt: 3_000_000_000,
                completion: 0,
                cached: 2_000_000_000,
            },
        };
        let s = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            reading(1),
            reading(2),
            SessionEvent::TurnEnd {
                turn: 1,
                stop: atomcode_harness::seams::StopReason::Stopped,
                error: None,
            },
        ]);
        let said: String = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "turn_end")
            .flat_map(|x| {
                x.block()
                    .content
                    .lines(&crate::block::RenderCtx::bare(120))
                    .into_iter()
                    .map(|l| l.plain())
            })
            .collect();
        assert!(said.contains("66%") && !said.contains("93%"), "{said}");
        assert!(said.contains("2000.00M tokens"), "{said}");
    }

    #[test]
    fn a_turn_s_cache_rate_is_over_every_request_not_its_last() {
        use atomcode_kernel::stream::TokenUsage;
        let readings: [(u32, u32, u32); 14] = [
            (36338, 256, 16896),
            (37353, 325, 35328),
            (38064, 455, 36352),
            (43694, 712, 43520),
            (54473, 189, 0),
            (54367, 58, 35200),
            (54448, 717, 35200),
            (88297, 215, 37376),
            (88455, 363, 87552),
            (89144, 886, 54272),
            (104592, 778, 88576),
            (138095, 716, 0),
            (173341, 85, 137728),
            (173171, 6732, 172544),
        ];
        let mut facts = vec![SessionEvent::TurnStart { turn: 1 }];
        for (round, (prompt, completion, cached)) in readings.iter().enumerate() {
            facts.push(SessionEvent::Usage {
                turn: 1,
                round: round as u32 + 1,
                usage: TokenUsage {
                    prompt: *prompt,
                    completion: *completion,
                    cached: *cached,
                },
            });
        }
        facts.push(SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_harness::seams::StopReason::Stopped,
            error: None,
        });
        let s = fold(&facts);
        let said: String = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "turn_end")
            .flat_map(|x| {
                x.block()
                    .content
                    .lines(&crate::block::RenderCtx::bare(120))
                    .into_iter()
                    .map(|l| l.plain())
            })
            .collect::<Vec<_>>()
            .join("\n");
        // 780,544 of 1,173,832 sent were cached: 66%. Billable: the 393,288
        // that missed plus 12,487 generated.
        assert!(said.contains("66%"), "the turn's own rate: {said}");
        assert!(!said.contains("99%"), "not its last request's: {said}");
        assert!(said.contains("405.77K tokens"), "what it cost: {said}");
    }

    /// A turn's cost belongs to that turn. The corpus ends turn 1 and then
    /// starts turn 2 without either reporting usage, which is exactly the case
    /// where a fold that leaked would put turn 1's 1200 tokens on turn 2's line.
    #[test]
    fn one_turns_cost_never_lands_on_the_next_turns_line() {
        let mut facts = conformance::facts();
        // Give turn 2 a clean, figureless end.
        facts.push(SessionEvent::TurnEnd {
            turn: 2,
            stop: atomcode_harness::seams::StopReason::Stopped,
            error: None,
        });
        let s = fold(&facts);
        // A self-cancel draws no line now, so read the first line of each
        // turn-end block that draws one — the corpus's cancelled turn-2 end is
        // skipped, the clean one we pushed is not.
        let ends: Vec<String> = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "turn_end")
            .filter_map(|x| {
                x.block()
                    .content
                    .lines(&crate::block::RenderCtx::bare(60))
                    .first()
                    .map(|l| l.plain())
            })
            .collect();
        let last = ends.last().expect("a turn-end that draws a line");
        // Turn 1 took `DONE_LABELS[0]` (`Done`); turn 2's Cancelled end did not
        // advance the rotation, so this clean turn-2 end is `DONE_LABELS[1]`.
        assert!(last.contains("Nailed it"), "{last:?}");
        for leaked in ["1200", "880", "tokens", "轮", "缓存"] {
            assert!(!last.contains(leaked), "{leaked} leaked into {last:?}");
        }
    }

    /// The rows of a conversation in which each of `calls` is made on its own: the tool, its
    /// arguments, and what came back with whether that is an error.
    fn rows_of(calls: &[(&str, serde_json::Value, Option<(&str, bool)>)]) -> Vec<String> {
        let mut events = Vec::new();
        for (n, (tool, args, result)) in calls.iter().enumerate() {
            let (round, call_id) = (n as u32 + 1, format!("c{n}"));
            events.push(SessionEvent::AssistantMessage {
                turn: 1,
                round,
                text: String::new(),
                reasoning: String::new(),
                tool_calls: vec![atomcode_kernel::tool::ToolCall {
                    id: call_id.clone(),
                    name: (*tool).into(),
                    arguments: args.to_string(),
                }],
                reasoning_blocks: Vec::new(),
                meta: None,
            });
            if let Some((content, is_error)) = result {
                events.push(SessionEvent::ToolResultLogged {
                    turn: 1,
                    round,
                    call_id,
                    content: (*content).into(),
                    is_error: *is_error,
                    images: Vec::new(),
                });
            }
        }
        let stream = fold(&events);
        let ctx = crate::block::RenderCtx::bare(100);
        let calls = stream.slots().iter().filter_map(|slot| {
            let block = slot.block();
            let rows = || block.content.summary_lines(&ctx);
            (block.kind() == "tool_call").then(|| rows().iter().map(|l| l.plain()).collect())
        });
        calls.collect()
    }

    #[test]
    fn a_call_about_a_background_job_says_which_one_and_how_it_is() {
        let _locale = crate::i18n::test_lock();
        use serde_json::json;
        let receipt = |id: &str| {
            format!("Started background job {id}. Collect output with bash_poll {{}} once it has finished")
        };
        let (one, two) = (receipt("bg-1"), receipt("bg-2"));
        let poll = |id: &str| json!({"job_id": id, "timeout": 300000, "wait_ms": 300000});
        let said = rows_of(&[
            (
                "bash_start",
                json!({"command": "make", "intent": "编译"}),
                Some((&one, false)),
            ),
            // One that ran out of time in the foreground goes on as a job as well.
            ("bash", json!({"command": "make test"}), Some((&two, false))),
            ("bash_poll", poll("bg-1"), Some(("status: running", false))),
            (
                "bash_poll",
                poll("bg-1"),
                Some(("a\nb\nstatus: running", false)),
            ),
            (
                "bash_poll",
                poll("bg-1"),
                Some(("a\nb\nc\nstatus: exited (code 0)", false)),
            ),
            (
                "bash_poll",
                poll("bg-2"),
                Some(("a\nb\nstatus: exited (code 2)", false)),
            ),
            ("bash_poll", poll("bg-2"), Some(("status: killed", false))),
            ("bash_poll", poll("bg-2"), None),
            (
                "bash_kill",
                json!({"job_id": "bg-2"}),
                Some(("Requested a stop", false)),
            ),
            // Started in a conversation this one does not have.
            (
                "bash_poll",
                poll("bg-9"),
                Some(("status: exited (code 0)", false)),
            ),
        ]);
        assert_eq!(
            said[1..],
            [
                "● $ make test · 后台运行",
                "● 等待后台任务：编译",
                "● 后台任务仍在运行：编译 · 2 行",
                "● 后台任务完成：编译 · 3 行",
                "● 后台任务失败：make test · 退出码 2",
                "● 后台任务已停止：make test",
                "● 等待后台任务：make test · 运行中",
                "● 停止后台任务：make test",
                "● 后台任务完成：bg-9",
            ]
        );
    }

    #[test]
    fn a_todo_update_says_how_far_the_list_is() {
        let _locale = crate::i18n::test_lock();
        use serde_json::json;
        let update = |id: u64, status: &str| json!({"action": "update", "id": id, "status": status, "intent": "x"});
        let said = rows_of(&[
            (
                "todowrite",
                json!({"todos": [{"content": "对比", "status": "in_progress"}, {"content": "修复", "status": "pending"}]}),
                Some(("ok", false)),
            ),
            ("todowrite", update(1, "completed"), Some(("ok", false))),
            (
                "todowrite",
                update(7, "completed"),
                Some(("no task 7", true)),
            ),
            ("todowrite", update(2, "in_progress"), Some(("ok", false))),
            ("todowrite", update(2, "completed"), Some(("ok", false))),
            (
                "todowrite",
                json!({"todos": [], "intent": "清空"}),
                Some(("ok", false)),
            ),
        ]);
        assert_eq!(said[0], "● 待办 0/2：对比");
        assert_eq!(said[1], "● 待办 1/2，已完成：对比");
        assert!(said[2].contains("no task 7"), "{said:?}");
        assert_eq!(said[3], "● 待办 1/2：修复");
        assert_eq!(said[4], "● 待办 2/2 已完成");
    }

    /// An incremental update names its task: `#2 → completed` alone says nothing once the
    /// panel is gone. So does the text that is copied from it, `#2 <task> → completed`. A
    /// number the plan has no task for keeps the tool's own words.
    #[test]
    fn a_todo_update_names_its_task() {
        let _locale = crate::i18n::test_lock();
        let call = |id: &str, args: &str| SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: id.into(),
                name: "todowrite".into(),
                arguments: args.into(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        let result = |id: &str, content: &str| SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: id.into(),
            content: content.into(),
            is_error: false,
            images: Vec::new(),
        };
        let facts = vec![
            SessionEvent::TurnStart { turn: 1 },
            call(
                "c1",
                r#"{"todos":[{"content":"write the migration","status":"completed"},
                    {"content":"run the tests","status":"in_progress"},
                    {"content":"wire it into CI","status":"pending"}]}"#,
            ),
            result("c1", "3 tasks"),
            call("c2", r#"{"action":"update","id":2,"status":"completed"}"#),
            result("c2", "#2 → completed"),
            call("c3", r#"{"action":"update","id":9,"status":"completed"}"#),
            result("c3", "#9 → completed"),
        ];
        let text = said(&fold(&facts));
        assert!(
            text.contains("待办 2/3，已完成：run the tests"),
            "the update names its task:\n{text}"
        );
        let copied: Vec<String> = fold(&facts)
            .slots()
            .iter()
            .map(|slot| {
                slot.block()
                    .content
                    .reading_text(&crate::block::RenderCtx::bare(80))
            })
            .collect();
        assert!(
            copied.concat().contains("#2 run the tests → completed"),
            "{copied:?}"
        );
        assert!(
            text.contains("#9 → completed"),
            "no task for the number: the tool's words stand:\n{text}"
        );

        // One reply that updates #2 and then replans: the update was written
        // against the old list, and its row names the old #2.
        let facts = vec![
            SessionEvent::TurnStart { turn: 1 },
            call(
                "c1",
                r#"{"todos":[{"content":"old one","status":"completed"},
                    {"content":"old two","status":"in_progress"}]}"#,
            ),
            result("c1", "2 tasks"),
            SessionEvent::AssistantMessage {
                turn: 1,
                round: 2,
                text: String::new(),
                reasoning: String::new(),
                tool_calls: vec![
                    atomcode_kernel::tool::ToolCall {
                        id: "c2".into(),
                        name: "todowrite".into(),
                        arguments: r#"{"action":"update","id":2,"status":"completed"}"#.into(),
                    },
                    atomcode_kernel::tool::ToolCall {
                        id: "c3".into(),
                        name: "todowrite".into(),
                        arguments: r#"{"todos":[{"content":"new one","status":"pending"},
                            {"content":"new two","status":"pending"}]}"#
                            .into(),
                    },
                ],
                reasoning_blocks: Vec::new(),
                meta: None,
            },
            result("c2", "#2 → completed"),
            result("c3", "2 tasks"),
        ];
        let text = said(&fold(&facts));
        assert!(
            text.contains("待办 2/2 已完成"),
            "the list it was written against, not the replan after it:\n{text}"
        );
    }

    /// A turn the model ended on its own says so, not "done", while the task list
    /// it kept still has open items — and says how many, so the person knows
    /// work is left. Reported against 5.1.0: a 45-minute turn ended on "运行测试："
    /// with no call, and the line read `✓ Served` over a list that was not done.
    ///
    /// The count follows the plan through an undo the way the panel does: the
    /// turn that finished the list is taken back, and the list is open again.
    #[test]
    fn a_turn_that_stops_with_the_list_open_says_so_instead_of_done() {
        use atomcode_harness::seams::StopReason;
        use atomcode_harness::session::RewindScope;
        let plan = |turn: u64, id: &str, todos: &str| SessionEvent::AssistantMessage {
            turn,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: id.into(),
                name: "todowrite".into(),
                arguments: format!(r#"{{"todos":{todos}}}"#),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        let end = |turn: u64| SessionEvent::TurnEnd {
            turn,
            stop: StopReason::Stopped,
            error: None,
        };
        let facts = vec![
            SessionEvent::TurnStart { turn: 1 },
            plan(
                1,
                "c1",
                r#"[{"content":"write the migration","status":"completed"},
                    {"content":"run the tests","status":"in_progress"},
                    {"content":"wire it into CI","status":"pending"}]"#,
            ),
            end(1),
            // `conformance::logged` numbers from one: this `TurnStart` is seq 4.
            SessionEvent::TurnStart { turn: 2 },
            plan(
                2,
                "c2",
                r#"[{"content":"write the migration","status":"completed"},
                    {"content":"run the tests","status":"completed"},
                    {"content":"wire it into CI","status":"completed"}]"#,
            ),
            end(2),
            SessionEvent::TurnStart { turn: 3 },
            SessionEvent::Rewound {
                turn: 3,
                to: 4,
                scope: RewindScope::Conversation,
            },
            // The turn after the undo works the list again (an update, not a
            // new plan), so it is a turn that stopped on the list.
            SessionEvent::AssistantMessage {
                turn: 3,
                round: 1,
                text: String::new(),
                reasoning: String::new(),
                tool_calls: vec![atomcode_kernel::tool::ToolCall {
                    id: "c3".into(),
                    name: "todowrite".into(),
                    arguments: r#"{"action":"update","id":2,"status":"in_progress"}"#.into(),
                }],
                reasoning_blocks: Vec::new(),
                meta: None,
            },
            end(3),
        ];
        let s = fold(&facts);
        let ends: Vec<String> = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "turn_end")
            .filter_map(|x| {
                x.block()
                    .content
                    .lines(&crate::block::RenderCtx::bare(120))
                    .first()
                    .map(|l| l.plain())
            })
            .collect();
        assert_eq!(ends.len(), 3, "{ends:?}");
        assert!(ends[0].contains("停下"), "{:?}", ends[0]);
        assert!(!ends[0].contains("Done"), "{:?}", ends[0]);
        // The open stop did not spend a rotation slot: the first clean finish is `Done`.
        assert!(ends[1].contains("Done"), "{:?}", ends[1]);
        assert!(
            ends[2].contains("停下"),
            "undo reopens the list: {:?}",
            ends[2]
        );
    }

    /// Two stops that leave the list open and are not the model walking away
    /// from it, so the line closes as a finish, not `— 停下`: a reply
    /// that ends on a question (the person owes an answer), and a later turn
    /// that never touched the list (a question about something else, answered).
    /// The same two conditions keep the runtime from nudging those stops.
    #[test]
    fn a_question_or_an_unrelated_turn_is_not_called_stopped_with_work_open() {
        use atomcode_harness::seams::StopReason;
        let reply = |turn: u64, text: &str, calls: Vec<atomcode_kernel::tool::ToolCall>| {
            SessionEvent::AssistantMessage {
                turn,
                round: 1,
                text: text.into(),
                reasoning: String::new(),
                tool_calls: calls,
                reasoning_blocks: Vec::new(),
                meta: None,
            }
        };
        let plan = atomcode_kernel::tool::ToolCall {
            id: "c1".into(),
            name: "todowrite".into(),
            arguments: r#"{"todos":[{"content":"write the migration","status":"completed"},
                {"content":"wire it into CI","status":"pending"}]}"#
                .into(),
        };
        let end = |turn: u64| SessionEvent::TurnEnd {
            turn,
            stop: StopReason::Stopped,
            error: None,
        };
        let facts = vec![
            SessionEvent::TurnStart { turn: 1 },
            reply(1, "", vec![plan]),
            reply(1, "迁移写好了。\n要我接着改 CI 配置吗？", Vec::new()),
            end(1),
            SessionEvent::TurnStart { turn: 2 },
            reply(2, "foo 把配置读进来,再交给 loader。", Vec::new()),
            end(2),
        ];
        let s = fold(&facts);
        let ends: Vec<String> = s
            .slots()
            .iter()
            .filter(|x| x.block().kind() == "turn_end")
            .filter_map(|x| {
                x.block()
                    .content
                    .lines(&crate::block::RenderCtx::bare(120))
                    .first()
                    .map(|l| l.plain())
            })
            .collect();
        assert_eq!(ends.len(), 2, "{ends:?}");
        for end in &ends {
            assert!(!end.contains("停下"), "{end:?}");
        }
    }

    /// The line that closes a turn says when it ended, read off the `TurnEnd`
    /// fact's own stamp — so a resumed or replayed session shows when its turns
    /// really ended, not when they were drawn again.
    #[test]
    fn a_turns_closing_line_says_when_it_ended() {
        let at = 1_790_000_000_000_u64;
        let stamped = |seq: u64, event: SessionEvent| atomcode_harness::session::LoggedEvent {
            seq,
            at,
            event,
        };
        let mut s = Stream::new();
        let t = Transcript::default();
        for (i, fact) in [
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::TurnEnd {
                turn: 1,
                stop: atomcode_harness::seams::StopReason::Stopped,
                error: None,
            },
        ]
        .into_iter()
        .enumerate()
        {
            let mut w = s.writer(ID);
            t.absorb(&stamped(i as u64 + 1, fact), &mut w);
        }
        let clock = crate::content::clock_of(at).expect("a real stamp reads as a time");
        assert!(said(&s).contains(&clock), "{} lacks {clock}", said(&s));
    }

    #[test]
    fn calls_appear_in_the_order_they_were_asked_for() {
        let s = fold(&conformance::facts());
        let ids: Vec<String> = s
            .slots()
            .iter()
            .filter_map(|x| match x {
                Slot::Settled(s) if s.block().kind() == "tool_call" => {
                    Some(s.block().content.lines(&crate::block::RenderCtx::bare(80))[0].plain())
                }
                _ => None,
            })
            .collect();
        assert!(ids[0].contains("a.rs") && ids[1].contains("b.rs"));
    }

    #[test]
    fn a_turn_cut_short_marks_its_call_interrupted_not_failed() {
        let mut facts = conformance::facts()[..8].to_vec(); // through the calls
        facts.push(SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_harness::seams::StopReason::Cancelled,
            error: None,
        });
        let s = fold(&facts);
        let line = s
            .slots()
            .iter()
            .find(|x| x.block().kind() == "tool_call")
            .unwrap()
            .block()
            .content
            .lines(&crate::block::RenderCtx::bare(60))[1]
            .plain();
        assert!(
            line.contains("已中断") && !line.contains("失败"),
            "a cut turn interrupts its calls, it does not fail them: {line}"
        );
        assert!(
            s.slots().iter().all(|x| x.is_settled()),
            "a turn that ended leaves nothing open"
        );
    }

    #[test]
    fn the_final_reply_replaces_a_streamed_repetition_in_the_same_block() {
        let chunk = |delta: &str| SessionEvent::AssistantChunk {
            turn: 1,
            round: 2,
            delta: delta.into(),
            reasoning: false,
        };
        let notice = SessionEvent::Notice {
            turn: 1,
            notice: atomcode_harness::session::NoticeKind::OutputLeftCutOff,
            detail: "Repetition stopped".into(),
            retry: None,
        };
        let message = SessionEvent::AssistantMessage {
            turn: 1,
            round: 2,
            text: "Done.".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        let mut stream = Stream::new();
        let transcript = Transcript::default();
        let ctx = crate::block::RenderCtx::bare(80);
        for (i, fact) in [chunk("Done."), chunk("\nDone.\nDone."), notice]
            .iter()
            .enumerate()
        {
            transcript.absorb(&conformance::logged(i, fact), &mut stream.writer(ID));
        }
        let live = &stream.slots()[0];
        let id = live.block().id;
        assert!(live.is_live());
        assert_eq!(live.rows_at(&ctx).0, 3);
        assert_eq!(
            live.block().content.reading_text(&ctx),
            "Done.\nDone.\nDone."
        );

        transcript.absorb(&conformance::logged(3, &message), &mut stream.writer(ID));
        assert_eq!(kinds(&stream), ["assistant", "notice"]);
        let settled = &stream.slots()[0];
        assert!(settled.is_settled());
        assert_eq!(settled.block().id, id);
        assert_eq!(settled.block().content.reading_text(&ctx), "Done.");
        assert_eq!(settled.rows_at(&ctx).0, 1);
        assert!(said(&stream).contains("Repetition stopped"));
        assert_eq!(
            settled.block().content_hash(),
            fold(&[message]).slots()[0].block().content_hash()
        );
    }

    #[test]
    fn a_final_reply_does_not_replace_another_rounds_text() {
        for (turn, round) in [(1, 2), (2, 1)] {
            let stream = fold(&[
                SessionEvent::AssistantChunk {
                    turn: 1,
                    round: 1,
                    delta: "Earlier".into(),
                    reasoning: false,
                },
                SessionEvent::AssistantMessage {
                    turn,
                    round,
                    text: "Later".into(),
                    reasoning: String::new(),
                    tool_calls: Vec::new(),
                    reasoning_blocks: Vec::new(),
                    meta: None,
                },
            ]);
            assert_eq!(said(&stream), "Earlier\nLater");
            assert!(stream.slots().iter().all(Slot::is_settled));
        }
    }

    /// A reply the person stopped: live, the chunks drew it and the fact only
    /// settles it — one block, not two; replayed from a log that keeps no
    /// chunks, the fact is what draws it.
    #[test]
    fn a_stopped_reply_is_drawn_once_live_and_again_on_replay() {
        let partial = SessionEvent::PartialReply {
            turn: 1,
            round: 1,
            text: "I was saying".into(),
            reasoning: "thinking".into(),
        };
        let said = |s: &Stream| -> Vec<String> {
            s.slots()
                .iter()
                .filter(|x| x.block().kind() == "assistant")
                .map(|x| x.block().content.lines(&crate::block::RenderCtx::bare(80))[0].plain())
                .collect()
        };

        let live = fold(&[
            SessionEvent::AssistantChunk {
                turn: 1,
                round: 1,
                delta: "I was saying".into(),
                reasoning: false,
            },
            partial.clone(),
        ]);
        assert_eq!(said(&live), vec!["I was saying".to_string()]);
        assert!(live.slots().iter().all(|x| !x.is_live()), "settled");

        let replayed = fold(&[partial]);
        assert_eq!(said(&replayed), vec!["I was saying".to_string()]);
        assert!(kinds(&replayed).contains(&"reasoning"));
    }

    #[test]
    fn every_kind_of_fact_reaches_the_screen_or_is_deliberately_silent() {
        let s = fold(&conformance::facts());
        let k = kinds(&s);
        for want in [
            "user",
            "assistant",
            "reasoning",
            "tool_call",
            "notice",
            "choice",
            "injected:reminder",
            "injected:peer",
            "turn_end",
        ] {
            assert!(k.contains(&want), "`{want}` never appeared: {k:?}");
        }

        // In the stream is not the same as on the screen, and the difference is
        // the whole point of keying an injection by its origin: both of these are
        // facts, both are in the content hashes, and only one of them is painted.
        // Asserted here, next to the kinds, because a block that stopped being
        // produced at all would otherwise pass the presentation test by simply
        // never arriving.
        let p = crate::host::Presentation::default_folds();
        assert!(
            p.is_hidden("injected:reminder"),
            "the environment's own reminder is on screen by default"
        );
        assert!(
            !p.is_hidden("injected:peer"),
            "a teammate's report is not the environment talking to itself"
        );
    }
    #[test]
    fn discarded_reasoning_is_marked_and_not_combined_with_the_retry() {
        let stream = fold(&[
            SessionEvent::AssistantChunk {
                turn: 1,
                round: 1,
                delta: "bad repeated prefix".into(),
                reasoning: true,
            },
            SessionEvent::ReasoningDiscarded { turn: 1, round: 1 },
            SessionEvent::AssistantChunk {
                turn: 1,
                round: 1,
                delta: "fresh reasoning".into(),
                reasoning: true,
            },
        ]);
        let shown = said(&stream);
        assert!(!shown.contains("bad repeated prefix"));
        assert!(shown.contains("已丢弃"));
        assert!(shown.contains("fresh reasoning"));
    }
}
