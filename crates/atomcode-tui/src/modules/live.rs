//! The live line: what this turn is doing, for how long, and for how much.
//!
//! One row above the composer, drawn only while a turn is in flight and the
//! reader is at the bottom — with a blank row above it, so it is welded neither
//! to the words above nor to the field's rule: the reserved row the composer
//! keeps under it (`modules::tip`) is blank and there either way, so it does not
//! need a margin of its own. It answers a question the conversation cannot: a
//! block that has not arrived yet is not on screen, and the status line says
//! where the session is, not what it is doing this second — so a turn that is
//! thinking, or waiting on a model that has gone quiet, looks like a turn that
//! has finished.
//!
//! Two sources, and the split is the point:
//!
//! * **What it is doing** is folded from the log, like every other module's
//!   state, so a live session, a replay and a resumed one cannot disagree.
//! * **How long it has been doing it** uses the goal's runtime sample when
//!   active, otherwise the turn's committed start time. The host injects the
//!   current clock; legacy records without a timestamp use a local reading.
//!   Rendering never reads a clock, keeping the test loop deterministic.
//!
//! Nothing is invented. A figure with no fact behind it is left out rather than
//! printed as zero: no reading yet means no number, not `0 tok`.
//!
//! Input shows the latest request's context size. Output and cache reuse cover
//! the whole turn; throughput shows the current or latest generation. Cache reuse weights every
//! request's cached tokens by its input tokens; this measures reuse across the
//! turn, rather than pretending the repeated inputs are a larger context.
//! `耗时` is the goal's cumulative wall time, or the current ordinary turn's.
//!
//! Its place on screen is written once, by `host::composer`, rather than claimed
//! with `LayoutOp::Show` the way the mascot and the team strip claim theirs: it
//! is part of the composer, and `Show`'s two sides — above the conversation or
//! below the status bar — are both wrong for a row whose whole job is to sit
//! against the input box.
//!
//! **It goes away while the reader is scrolled up.** That is [`showing`]'s second
//! question, and it is not the same one [`doing`] asks. A row nailed to the foot
//! of the screen is a claim about *now* drawn over words somebody chose to look
//! at instead, and "still running" is not worth a row of their conversation. It
//! comes back at the bottom — which is where it is read from anyway, because that
//! is where the turn's output arrives.

use std::collections::HashMap;

use crate::i18n::{t, Msg};
use atomcode_harness::session::SessionEvent;

use crate::caps::Glyph;
use crate::el::El;
use crate::frame::{Line, Placed, Rect, Style};
use crate::module::{Height, View};
use crate::moment::{Activity, Moment, Viewport};
use crate::text::compact_duration;
use crate::theme::{self, Role};
use crate::width;

pub const ID: &str = "live";

/// What the turn in flight is doing, as the facts so far say.
///
/// Ordered by nothing but which fact moved it: a request opens it, chunks say
/// whether reasoning or prose is coming back, calls say it is running tools, and
/// the last result coming home means the next thing to arrive is the model's
/// answer to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// A request is out and nothing has come back yet.
    #[default]
    Waiting,
    /// Reasoning is streaming.
    Thinking,
    /// The answer is streaming.
    Writing,
    /// Calls are out and their results are not all back.
    Tools,
}

#[derive(Default)]
pub struct State {
    /// The turn in flight — `None` between turns. Opened by `TurnStart` and
    /// closed by `TurnEnd`, so the line is about what is happening rather than
    /// about the last thing that happened.
    turn: Option<u64>,
    phase: Phase,
    /// Calls issued and not yet answered.
    pending: HashMap<String, u32>,
    /// Output tokens this turn's own readings reported.
    ///
    /// Summed over provider receipts, as with the input and cache counters below.
    output: u64,
    /// All input and cached tokens reported in this turn, for weighted reuse.
    cache_prompt: u64,
    cached: u64,
}

pub struct Live;

impl View for Live {
    type State = State;

    fn id() -> &'static str {
        ID
    }

    fn absorb(state: &mut State, fact: &SessionEvent) {
        match fact {
            // A turn is a budget, and this line is about *this* one. Resetting
            // here is what stops the last turn's step and figures from being
            // read as this turn's.
            SessionEvent::TurnStart { turn } => {
                *state = State {
                    turn: Some(*turn),
                    ..State::default()
                };
            }
            SessionEvent::TurnEnd { .. } => state.turn = None,

            SessionEvent::RequestHeader { .. } => {
                state.phase = Phase::Waiting;
            }
            SessionEvent::Notice {
                notice: atomcode_harness::session::NoticeKind::ProviderRetry,
                ..
            } => {
                state.phase = Phase::Waiting;
            }
            SessionEvent::AssistantChunk { reasoning, .. } => {
                state.phase = if *reasoning {
                    Phase::Thinking
                } else {
                    Phase::Writing
                };
            }
            SessionEvent::AssistantMessage {
                turn,
                round,
                tool_calls,
                ..
            } if state.turn == Some(*turn) => {
                if !tool_calls.is_empty() {
                    state
                        .pending
                        .extend(tool_calls.iter().map(|call| (call.id.clone(), *round)));
                    state.phase = Phase::Tools;
                }
            }
            SessionEvent::ToolExecutionFinished {
                turn,
                round,
                call_id,
                ..
            }
            | SessionEvent::ToolResultLogged {
                turn,
                round,
                call_id,
                ..
            } if state.turn == Some(*turn) => {
                if state.pending.get(call_id) == Some(round) {
                    state.pending.remove(call_id);
                }
                if state.pending.is_empty() && state.phase == Phase::Tools {
                    state.phase = Phase::Waiting;
                }
            }

            // Guarded by the turn, not taken on trust: a reading that arrived
            // after the next turn opened would otherwise land on its line, and
            // nobody reading that number could tell whose work it was.
            SessionEvent::Usage { turn, usage, .. } if state.turn == Some(*turn) => {
                state.output = state.output.saturating_add(u64::from(usage.completion));
                state.cache_prompt = state.cache_prompt.saturating_add(u64::from(usage.prompt));
                state.cached = state.cached.saturating_add(u64::from(usage.cached));
            }
            _ => {}
        }
    }

    /// The whole line, or nothing at all.
    fn render(state: &State, vp: &Viewport<'_>) -> Vec<Line> {
        let w = vp.rect.w;
        if w == 0 || vp.rect.h == 0 {
            return Vec::new();
        }
        let Some(words) = showing(state, vp.moment) else {
            // A stopped turn closes here as a standalone status, aligned with
            // the conversation rather than nested under its last tool call.
            let mut out = Vec::new();
            let note = u16::from(stopped_note(vp.moment));
            if note > 0 {
                let note = format!(
                    "{} {}",
                    vp.moment.caps.g(Glyph::Sparkle),
                    t(Msg::ComposerInterrupted)
                );
                out.extend(El::row(vec![El::styled(note, theme::fg(Role::Muted))]).lay(w));
            }
            out.extend(match waiting_on_background(state, vp.moment) {
                Some(words) => {
                    // `✻ 等待 1 个后台任务完成`: no spinner and no figures — nothing
                    // here is running, the line only says results are on their
                    // way. The terminal's own foreground, as the result line
                    // they arrive as is (`InjectedBlock`).
                    let head = format!("{} {words}", vp.moment.caps.g(Glyph::Sparkle));
                    let mut out = Vec::with_capacity(ROWS as usize);
                    // The margin only where there is room for it beside the
                    // note above: a short rect keeps the words and drops the
                    // blank row, rather than the other way round.
                    if vp.rect.h >= ROWS + note {
                        out.extend((0..MARGIN).map(|_| Line::empty()));
                    }
                    out.extend(El::row(vec![El::styled(head, Style::new())]).lay(w));
                    out
                }
                None => Vec::new(),
            });
            return out;
        };

        let muted = theme::fg(Role::Muted);
        let frame = vp.moment.caps.spinner(vp.moment.tick);
        let sep = format!(" {} ", vp.moment.caps.g(Glyph::Separator));

        let mut head = format!("{frame} {words}");
        if words == reasoning_status(vp.moment) && width::str_width(&head) > w as usize {
            head = format!("{frame} {}", t(Msg::LiveThinking));
        }
        let mut used = width::str_width(&head);
        let mut row: Vec<El> = vec![El::styled(head, style_of(vp.moment))];

        // The words and the clock first, then the figures — and nothing is cut
        // in half. A part that does not fit is left out whole: a timer clipped
        // to `1` reads as a second, and `↓ 8` reads as a number nobody
        // measured, so which figure fits is decided before drawing rather than
        // by the last cell of the row.
        // The figures ride in one parenthesised group after the words:
        // `待完成 1 个工具 （耗时 8m54s · ↑ 78.2k · ↓ 8.0k …）`. The open comes
        // before the first figure that fits, the close after the last — and the
        // close's width is reserved on every step, so a figure is never taken in
        // and then left with no room to close the group behind it.
        let open = " （";
        let close = "）";
        let close_w = width::str_width(close);
        let mut opened = false;
        for part in parts(state, vp.moment) {
            let lead = if opened { sep.as_str() } else { open };
            let need = width::str_width(lead) + width::str_width(&part) + close_w;
            if used + need > w as usize {
                break;
            }
            used += width::str_width(lead) + width::str_width(&part);
            row.push(El::styled(lead.to_string(), muted));
            row.push(El::styled(part, muted));
            opened = true;
        }
        if opened {
            // The close needs no more room: its width was reserved in every
            // step's `need` above, which is the whole reason a figure is never
            // taken in without space to close the group behind it.
            row.push(El::styled(close.to_string(), muted));
        }

        // The margin, only when the rect can hold it: at a height that cannot
        // seat the blank row as well as the words, the words win and the line
        // closes back onto its neighbours. The host clips to `height`, so
        // emitting a blank row it would keep in place of the words is the one
        // way this could draw a live line that says nothing.
        //
        // Above the words only. Under them is the reserved row the composer
        // keeps (`modules::tip`) — blank, and there whether or not this line is
        // mounted — so a margin below would be a second row of nothing between
        // the words and the field's rule, and the two rows would disagree the
        // day a tip is written into one of them.
        let margin = if vp.rect.h >= ROWS {
            MARGIN as usize
        } else {
            0
        };
        let mut out: Vec<Line> = Vec::with_capacity(ROWS as usize);
        for _ in 0..margin {
            out.push(Line::empty());
        }
        out.extend(El::row(row).lay(w));
        out
    }

    /// The line and its margin while a turn is in flight and the reader is at
    /// the bottom; nothing at all otherwise.
    ///
    /// `Hug(0)` is what hands the row back to the conversation — between turns,
    /// and for as long as somebody is scrolled up into it — and [`showing`] is
    /// what answers, the same predicate `render` draws from: the two disagreeing
    /// is either a blank row of chrome above the composer or a line drawn outside
    /// the rect it asked nothing for.
    ///
    /// Hiding *against* the scroll rather than travelling with the words is the
    /// deliberate half. This module's rect is the composer's, and a row that drew
    /// itself into the stream's scroll would be drawing outside it — the stream's
    /// rows are the host's to count against the offset. So the line steps aside
    /// and comes back, instead of following content it does not own.
    fn height(state: &State, moment: &Moment, _width: u16) -> Height {
        // A question on screen is what the person is dealing with, and this line
        // is a claim about what the agent is doing — context for an answer, not
        // an answer. It steps aside rather than sharing the foot of the screen
        // with the panel: two things talking about the same turn, one of them
        // asking to be read, is a screen with no obvious place to look.
        //
        // Asked here and not in the host's arbitration because this line's whole
        // visibility already lives in this function: `showing` decides it from
        // the turn and the activity, and a second opinion elsewhere would be a
        // second answer to "is this line up".
        if moment.asking.is_some() {
            return Height::Hug(0);
        }
        if showing(state, moment).is_some() {
            return Height::Hug(ROWS);
        }
        // Between turns: the stopped note, then the background line under it.
        let note = u16::from(stopped_note(moment));
        let waiting = if waiting_on_background(state, moment).is_some() {
            ROWS
        } else {
            0
        };
        Height::Hug(note + waiting)
    }

    /// The spinner needs frames, and so does the clock: a timer that only moves
    /// when a fact arrives freezes in exactly the case this line exists for — a
    /// model that has gone quiet. Only while the line is up.
    fn tick(state: &State, moment: &Moment) -> Option<std::time::Duration> {
        showing(state, moment).map(|_| crate::module::SPINNER_FRAME)
    }
}

/// The blank row above the line while a turn is in flight — the padding that
/// keeps it off the prose.
///
/// Above only: under the line is the composer's [reserved row](super::tip),
/// which is blank and is there whether or not this line is mounted. A margin
/// below would be a second row of nothing between the words and the field's
/// rule, and the two would disagree the day a tip is written into the copy that
/// is not this module's.
///
/// The margin is the module's rather than the composer's, and the reason is the
/// one the composer's own comment gives: a `gap` on that flex is counted between
/// its children whether or not this one is mounted, so between turns the
/// composer would be standing on a blank row — the chrome this module exists to
/// not be. Asked for here, the blank row arrives and leaves with the line it
/// belongs to, in `height`, from the same predicate `render` draws from.
const MARGIN: u16 = 1;

/// What the line asks for in total: the blank row above and the words.
const ROWS: u16 = 1 + MARGIN;

/// The words this row is showing, or `None` when it is not on screen at all.
///
/// Two questions, and they are different ones. [`doing`] asks whether there is
/// anything to say. This asks whether anybody is looking at the place it would be
/// said in: a reader who has scrolled up is reading something else, and a row
/// nailed to the foot of their screen while those words slide under it is chrome
/// arguing with the conversation. So the line leaves with the words it belongs to
/// and comes back at the bottom — where it is read from anyway, because that is
/// where a turn's output arrives.
///
/// Both `render` and `height` ask *here*, which is the whole reason this is a
/// function rather than a condition written twice: the two disagreeing is either
/// a blank row of chrome above the composer or a line drawn where nothing was
/// asked for.
/// What the line says, or nothing.
///
/// **One question, and it is not about the screen.** This used to ask a second
/// one — whether the reader was at the bottom — and hand the row back while they
/// were not. That was a module deciding where it goes, which is the host's
/// business, and it is why the live line had a rule the task list beside it did
/// not. The row rides the stream's tail now: scrolling takes it away because it
/// is *content*, and content moves, rather than because the line looked at
/// `moment.scroll` and withdrew. See `docs/adr/0020`.
fn showing(state: &State, moment: &Moment) -> Option<String> {
    doing(state, moment)
}

fn reasoning_status(moment: &Moment) -> std::borrow::Cow<'static, str> {
    t(if moment.reasoning_open {
        Msg::LiveThinkingExpanded
    } else {
        Msg::LiveThinkingReceiving
    })
}

/// The status text only, excluding its margin, figures and any blank cells.
pub(crate) fn reasoning_toggle_rect(part: &Placed, moment: &Moment) -> Option<Rect> {
    let spinner = moment.caps.spinner(moment.tick);
    let head = format!("{spinner} {}", reasoning_status(moment));
    let width = width::str_width(&head);
    if width > part.rect.w as usize {
        return None;
    }
    let row = part
        .lines
        .iter()
        .position(|line| line.plain().starts_with(&head))?;
    Some(Rect::new(
        part.rect.x,
        part.rect.y + row as u16,
        width as u16,
        1,
    ))
}

/// Whether the turn the person stopped is closed with the dim
/// `✻ 已中断 · 接下来做什么？` line: they stopped it themselves (Escape — not a
/// cancel the runtime made, such as a model switch), and it is idle now, so the
/// line does not sit under a turn still landing. It stays until the next
/// prompt is sent (`moment.interrupted`, cleared in `Action::Submit`). Not
/// while a password is being asked — a "what next?" over a masked field the
/// person is answering is two prompts at once. `render` and `height` both ask
/// this, so the row reserved and the row drawn cannot disagree.
pub(crate) fn stopped_note(moment: &Moment) -> bool {
    moment.interrupted && moment.activity == Activity::Idle && moment.secret.is_none()
}

/// Between turns, while work this conversation started runs out of view:
/// `等待 N 个后台任务完成`. Its results come back into this conversation, so the
/// line says there is something still on its way — the gap a person otherwise
/// reads as "it forgot".
///
/// Only when nothing else is: a turn in flight has its own line, and a
/// background session that is *waiting* or has *stopped* has its own tip.
fn waiting_on_background(state: &State, moment: &Moment) -> Option<String> {
    if doing(state, moment).is_some() || moment.activity != Activity::Idle {
        return None;
    }
    let n = moment.working_members();
    if n > 0 {
        return Some(t(Msg::LiveWaitingForMember { n }).into_owned());
    }
    match moment.bg.working_for(&moment.lead) {
        0 => None,
        n => Some(t(Msg::LiveWaitingForBackground { n }).into_owned()),
    }
}

/// What the line says is happening, or `None` when nothing is.
///
/// Two sources, both needed. The log says *what* a turn is doing; the agent's
/// live status says *whether it is still doing it*. The second one earns its
/// place in the case the log cannot report: a resumed session whose process died
/// inside a call leaves a turn open with nothing running, and the facts alone
/// would have this row ticking away at a turn that ended with the process. Every
/// other row shows a record of something that happened; this one is a claim
/// about now, so it asks whoever owns now.
fn doing(state: &State, moment: &Moment) -> Option<String> {
    // A compaction's summary is being written, and the request is waiting on it.
    // It takes the line over wherever it happens — mid-turn or from idle for a
    // `/compact` — because the ordinary verb would be a lie: nothing is being
    // thought, and the tools are not running. The same takeover the other front
    // end settled on.
    if moment.compacting_since.is_some() {
        return Some(t(Msg::LiveCompacting).into_owned());
    }
    // No turn yet: the only thing to say is that a picture is being recognised
    // for a text-only model (the message that opens the turn is not logged until
    // that finishes). Once the turn DOES exist, its own status wins — a lingering
    // flag must never keep saying 正在识别图片 over the model's writing output.
    //
    // The elapsed clock rides the parenthesised figures group like the turn's own
    // does (`parts`), so 正在识别图片 （耗时 2s） reads exactly like 正在思考
    // （耗时 1s） — one style, not a bare ` · 2s`.
    // The event log can close before the runtime finishes cancellation and
    // snapshot persistence. Stopping is a live claim, not a historical turn.
    if moment.activity == Activity::Stopping {
        return Some(t(Msg::LiveStopping).into_owned());
    }
    if state.turn.is_none() {
        if goal_elapsed(moment).is_some()
            && moment
                .autonomy_samples
                .get(&moment.viewing)
                .is_some_and(|(running, _)| running.recovering)
        {
            return Some(t(Msg::LiveWaiting).into_owned());
        }
        if moment.recognizing_image {
            return Some(t(Msg::LiveRecognizingImage).into_owned());
        }
        return (moment.turn_open && moment.activity == Activity::Working)
            .then(|| t(Msg::LiveWaiting).into_owned());
    }
    match moment.activity {
        Activity::Idle => None,
        Activity::Stopping => Some(t(Msg::LiveStopping).into_owned()),
        Activity::Working => {
            let verb = match state.phase {
                // A brief retry stays unsaid
                // (`docs/plans/2026-11-16-response-header-timeout.md`); one that
                // goes on is, or an outage reads as a slow model.
                Phase::Waiting if retrying_for(moment) >= RETRY_HINT_AFTER_MS => {
                    t(Msg::ProviderRetryProlonged)
                }
                Phase::Waiting if quiet_for(moment) >= WAIT_HINT_AFTER_MS => {
                    t(Msg::LiveWaitingLong)
                }
                Phase::Waiting => t(Msg::LiveWaiting),
                Phase::Thinking => reasoning_status(moment),
                Phase::Writing => t(Msg::LiveWriting),
                // `max(1)`: `Tools` is only set with calls outstanding, so a
                // zero here would be a fold that lost one — and "running 0
                // tools" is a sentence with no meaning.
                Phase::Tools => t(Msg::LivePendingTools {
                    n: (state.pending.len() as u32).max(1),
                }),
            }
            .into_owned();
            Some(verb)
        }
    }
}

/// How long nothing has arrived before the waiting line says Esc stops it.
const WAIT_HINT_AFTER_MS: u64 = 8_000;

/// How long retries have gone on before the waiting line says so.
const RETRY_HINT_AFTER_MS: u64 = 10_000;

/// Time since the first retry of the ones in progress; 0 when there is none.
fn retrying_for(moment: &Moment) -> u64 {
    moment.provider_retry_started.map_or(0, |since| {
        moment.now.as_millis().saturating_sub(since.as_millis())
    })
}

/// Time since the turn in flight last showed a sign of life; 0 when unknown.
fn quiet_for(moment: &Moment) -> u64 {
    moment.quiet_since.map_or(0, |since| {
        moment.now.as_millis().saturating_sub(since.as_millis())
    })
}

/// The figures, most important first.
///
/// The order is what a person does with them: the clock answers "is it stuck",
/// the two token counts answer "is it getting anywhere", the cache share answers
/// "is the context being re-sent or re-read". Decode speed sits between the
/// token counts and the cache share. On a narrow screen, the trailing figures
/// are dropped whole.
///
/// Input is the latest context size; output and cache reuse cover the whole
/// turn. Speed covers the turn's decode windows (first output to end of each
/// request) and holds through tools and first-output waits. Elapsed time
/// includes waiting and tools; speed does not.
fn parts(state: &State, moment: &Moment) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Compacting keeps the cumulative goal clock, or its own phase clock for
    // an ordinary turn. Every other figure here
    // describes the request that is NOT running — the generation the summary is
    // replacing — so drawing them beside it would report work that stopped.
    if let Some(since) = moment.compacting_since {
        let ms = goal_elapsed(moment)
            .unwrap_or_else(|| moment.now.as_millis().saturating_sub(since.as_millis()));
        out.push(
            t(Msg::LiveElapsed {
                took: &compact_duration(ms),
            })
            .into_owned(),
        );
        if goal_elapsed(moment).is_some() {
            append_usage(&mut out, state, moment);
        }
        return out;
    }
    // Recognising, before any turn: its own clock, shown the same 耗时 way the
    // turn's is. There is no turn to read figures off, so this is the whole group.
    if state.turn.is_none() {
        if let Some(ms) = goal_elapsed(moment) {
            out.push(
                t(Msg::LiveElapsed {
                    took: &compact_duration(ms),
                })
                .into_owned(),
            );
            append_usage(&mut out, state, moment);
            return out;
        }
        if moment.recognizing_image {
            if let Some(since) = moment.recognizing_since {
                let ms = moment.now.as_millis().saturating_sub(since.as_millis());
                out.push(
                    t(Msg::LiveElapsed {
                        took: &compact_duration(ms),
                    })
                    .into_owned(),
                );
            }
        }
        return out;
    }
    if let Some(ms) = elapsed(state, moment) {
        out.push(
            t(Msg::LiveElapsed {
                took: &compact_duration(ms),
            })
            .into_owned(),
        );
    }
    append_usage(&mut out, state, moment);
    out
}

fn append_usage(out: &mut Vec<String>, state: &State, moment: &Moment) {
    let (input, output, cached) = if goal_elapsed(moment).is_some() {
        // Never label one turn's usage as whole-goal usage for old checkpoints.
        moment
            .autonomy_samples
            .get(&moment.viewing)
            .and_then(|(running, _)| running.usage.as_ref())
            .map_or((0, 0, 0), |usage| (usage.input, usage.output, usage.cached))
    } else {
        (state.cache_prompt, state.output, state.cached)
    };
    let mut figures = crate::content::usage_parts(input, output, cached);
    if moment.compacting_since.is_none() {
        if let Some(rate) = moment.generation.rate() {
            // usage_parts emits input, output, then optional cache share.
            let before_cache = usize::from(input > 0) + usize::from(output > 0);
            figures.insert(before_cache, t(Msg::LiveSpeed { rate }).into_owned());
        }
    }
    out.extend(figures);
}

/// Runtime's cumulative goal sample, advanced only by injected host time.
/// A member must never inherit its lead's goal clock (or vice versa).
fn goal_elapsed(moment: &Moment) -> Option<u64> {
    moment.goal_elapsed_ms(&moment.viewing)
}

/// Goal time spans automatic turns; ordinary time belongs to the current turn.
/// Committed timestamps survive view reconstruction; legacy records retain the
/// existing local fallback rather than inventing an earlier start.
fn elapsed(state: &State, moment: &Moment) -> Option<u64> {
    if let Some(ms) = goal_elapsed(moment) {
        return Some(ms);
    }
    state.turn?;
    if let (Some(now), Some(started)) = (moment.unix_ms, moment.turn_started_unix_ms) {
        return Some(now.saturating_sub(started));
    }
    let started = moment.turn_started?;
    Some(moment.now.as_millis().saturating_sub(started.as_millis()))
}

/// The words carry the state's colour; the figures stay quiet.
fn style_of(moment: &Moment) -> Style {
    match moment.activity {
        Activity::Stopping => theme::fg(Role::Error),
        // Work in flight is the warning gold, for identifiability: the terminal's
        // own white blended into the quiet figures beside it and the line was easy
        // to miss, so the running words carry the gold that makes "it is still
        // going" read at a glance. Stopping stays the error red — a state worth the
        // alarm colour.
        _ => theme::fg(Role::Warning),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Rect;
    use crate::moment::Timestamp;
    use atomcode_harness::seams::StopReason;
    use atomcode_harness::session::HeaderReason;
    use atomcode_kernel::stream::TokenUsage;
    use atomcode_kernel::tool::ToolCall;

    crate::tui_conformance!(view Live as live_conformance);

    /// A screen mid-turn, `ms` into it.
    fn working(state: &State, ms: u64) -> Vec<String> {
        let mut moment = Moment::default().working().at_tick(0);
        moment.now = Timestamp::millis(ms);
        moment.turn_started = Some(Timestamp::millis(0));
        draw(state, &moment, 80, 1)
    }

    fn draw(state: &State, moment: &Moment, w: u16, h: u16) -> Vec<String> {
        let vp = Viewport::new(Rect::sized(w, h), moment);
        Live::render(state, &vp).iter().map(|l| l.plain()).collect()
    }

    /// The `已中断` line is up only while idle — never under a turn still
    /// running or landing — and never over a password being answered.
    #[test]
    fn idle_lead_waits_for_live_members_only() {
        let state = State::default();
        let mut moment = Moment::default();
        moment.lead = "lead".into();
        moment.viewing = "lead".into();
        moment.members = vec![crate::moment::MemberNow {
            activity: Activity::Working,
            session: "lead/member".into(),
            ..Default::default()
        }];
        let expected = t(Msg::LiveWaitingForMember { n: 1 }).into_owned();
        assert_eq!(
            waiting_on_background(&state, &moment),
            Some(expected.clone())
        );
        assert!(draw(&state, &moment, 100, ROWS)
            .iter()
            .any(|line| line.contains(&expected)));
        moment.activity = Activity::Working;
        assert!(waiting_on_background(&state, &moment).is_none());
        moment.activity = Activity::Stopping;
        assert!(waiting_on_background(&state, &moment).is_none());
        moment.activity = Activity::Idle;
        moment.viewing = "lead/member".into();
        assert!(waiting_on_background(&state, &moment).is_none());
        moment.viewing = "lead".into();
        moment.members[0].gone = true;
        assert!(waiting_on_background(&state, &moment).is_none());
        moment.members[0].gone = false;
        moment.members[0].activity = Activity::Idle;
        assert!(waiting_on_background(&state, &moment).is_none());
    }

    #[test]
    fn the_stopped_note_shows_only_idle_and_not_over_a_password() {
        let mut m = Moment::default();
        assert!(!stopped_note(&m), "nothing was stopped, no note");

        m.interrupted = true;
        assert!(stopped_note(&m), "stopped and idle: the note is up");

        for busy in [Activity::Working, Activity::Stopping] {
            m.activity = busy;
            assert!(!stopped_note(&m), "no note under a turn that is {busy:?}");
        }
        m.activity = Activity::Idle;

        m.secret = Some(crate::secret::Asking::default());
        assert!(!stopped_note(&m), "no note while a password is asked");
        m.secret = None;
        assert!(stopped_note(&m), "and back once the password is answered");
    }

    /// A stopped turn is closed at the foot of the conversation — this tail
    /// row, aligned with the conversation rather than nested as a tool result,
    /// and the row is counted in the height it asks for.
    #[test]
    fn a_stopped_turn_is_closed_under_the_conversation() {
        let mut m = Moment::default();
        m.interrupted = true;
        let state = State::default();
        let drawn = line_at(&state, &m, 80);
        assert!(
            drawn.starts_with(&format!(
                "{} {}",
                m.caps.g(Glyph::Sparkle),
                t(Msg::ComposerInterrupted)
            )),
            "standalone status without a tool-result gutter: {drawn:?}"
        );
        assert_eq!(Live::height(&state, &m, 80), Height::Hug(1));
    }

    /// The line, or an empty string when there is none.
    fn line_at(state: &State, moment: &Moment, w: u16) -> String {
        draw(state, moment, w, 1).join("")
    }

    /// Between turns, work this conversation started that is still running out
    /// of view gets one line — `✻ 等待 N 个后台任务完成` — and nothing else does:
    /// someone else's background work, one that is waiting on a person, or a
    /// turn in flight.
    #[test]
    fn idle_with_our_background_work_running_says_it_is_waiting() {
        use crate::bg::{BgView, Group, Session};
        let session = |id: &str, group: Group, origin: Option<&str>| Session {
            id: id.into(),
            title: id.into(),
            group,
            last: None,
            waiting: group == Group::NeedsInput,
            failed: false,
            origin: origin.map(Into::into),
            stats: None,
        };
        let mut moment = Moment::default().at_tick(0);
        moment.lead = "me".into();
        moment.bg = BgView::new(vec![
            session("review", Group::Working, Some("me")),
            session("theirs", Group::Working, Some("other")),
            session("asking", Group::NeedsInput, Some("me")),
            session("moved", Group::Working, None),
        ]);
        let idle = State::default();

        assert_eq!(Live::height(&idle, &moment, 80), Height::Hug(ROWS));
        let drawn = draw(&idle, &moment, 80, ROWS);
        assert_eq!(
            drawn.last().map(String::as_str),
            Some(
                format!(
                    "{} {}",
                    moment.caps.g(Glyph::Sparkle),
                    t(Msg::LiveWaitingForBackground { n: 1 })
                )
                .as_str()
            )
        );

        // Nothing of ours running: no line.
        moment.bg = BgView::new(vec![session("theirs", Group::Working, Some("other"))]);
        assert_eq!(Live::height(&idle, &moment, 80), Height::Hug(0));

        // A turn in flight has its own line, and this one does not ride on it.
        moment.bg = BgView::new(vec![session("review", Group::Working, Some("me"))]);
        let busy = fold(&a_turn()[..1]);
        let moment = moment.working();
        assert!(
            !line_at(&busy, &moment, 80).contains(&*t(Msg::LiveWaitingForBackground { n: 1 })),
            "{}",
            line_at(&busy, &moment, 80)
        );
    }

    fn fold(facts: &[SessionEvent]) -> State {
        let mut state = State::default();
        for fact in facts {
            Live::absorb(&mut state, fact);
        }
        state
    }

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "read_file".into(),
            arguments: r#"{"file_path":"a.rs"}"#.into(),
        }
    }

    /// One turn, as the log writes it: a request, reasoning, an answer with two
    /// calls, a reading, both results, and the step that closes it.
    fn a_turn() -> Vec<SessionEvent> {
        vec![
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::StepStart { turn: 1, step: 1 },
            SessionEvent::RequestHeader {
                turn: 1,
                round: 1,
                model: "replay".into(),
                reason: HeaderReason::Series,
            },
            SessionEvent::AssistantChunk {
                turn: 1,
                round: 1,
                delta: "hmm".into(),
                reasoning: true,
            },
            SessionEvent::AssistantChunk {
                turn: 1,
                round: 1,
                delta: "Look".into(),
                reasoning: false,
            },
            SessionEvent::AssistantMessage {
                turn: 1,
                round: 1,
                text: "Looking.".into(),
                reasoning: "hmm".into(),
                tool_calls: vec![call("c1"), call("c2")],
                reasoning_blocks: Vec::new(),
                meta: None,
            },
            SessionEvent::Usage {
                turn: 1,
                round: 1,
                usage: TokenUsage {
                    prompt: 1200,
                    completion: 80,
                    cached: 400,
                },
            },
            SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "c1".into(),
                content: "fn main() {}".into(),
                is_error: false,
                images: Vec::new(),
            },
            SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "c2".into(),
                content: "no such file".into(),
                is_error: true,
                images: Vec::new(),
            },
            SessionEvent::StepEnd {
                turn: 1,
                step: 1,
                tool_calls: 2,
            },
        ]
    }

    #[test]
    fn nothing_is_drawn_between_turns() {
        // The row goes back to the conversation: a line saying "空闲" is chrome,
        // and the status line already says where this session is.
        let mut state = fold(&a_turn());
        assert!(
            !working(&state, 0).is_empty(),
            "a turn in flight has a line"
        );

        Live::absorb(
            &mut state,
            &SessionEvent::TurnEnd {
                turn: 1,
                stop: StopReason::Stopped,
                error: None,
            },
        );
        assert!(working(&state, 0).is_empty(), "and a finished one does not");
        assert_eq!(
            Live::height(&state, &Moment::default().working(), 80),
            Height::Hug(0),
            "the row is handed back, not left blank"
        );
    }

    #[test]
    fn the_margin_arrives_with_the_line_and_leaves_with_it() {
        // `ROWS` is the module's answer, and this is what makes it the module's
        // business: the blank row is drawn exactly when the words are, so the
        // composer never stands on one between turns.
        let state = fold(&a_turn());
        let mut moment = Moment::default().working().at_tick(0);
        moment.now = Timestamp::millis(3_000);
        moment.turn_started = Some(Timestamp::millis(0));

        let rows = draw(&state, &moment, 80, 2);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0], "", "a blank row above, not welded to the prose");
        assert!(
            rows[1].contains("正在等待模型"),
            "and the words last: what is under them is the composer's reserved \
             row, not this module's margin, so there is no row of its own to \
             give back below: {rows:?}"
        );

        // A rect that cannot seat the margin keeps the words and drops the
        // blank row. The host clips to `height`, so asking for a blank row
        // first would leave a live line that says nothing.
        let short = draw(&state, &moment, 80, 1);
        assert_eq!(short.len(), 1, "{short:?}");
        assert!(short[0].contains("正在等待模型"), "{short:?}");

        // And the height it asks for is the rect it then fills: the row above
        // and the words while a turn is in flight, none otherwise.
        assert_eq!(
            Live::height(&state, &moment, 80),
            Height::Hug(2),
            "the margin is asked for, not seized"
        );
    }

    #[test]
    fn where_the_reader_is_scrolled_to_is_not_this_modules_business() {
        // The line used to withdraw when the reader left the bottom — a module
        // reading `moment.scroll` to decide whether it exists. It rides the
        // stream's tail now, so the scrolling is the host's, and the module has
        // one question left: is there anything to say.
        //
        // Asserted by holding everything *but* the scroll still and sweeping it.
        // A module that peeked at the offset would show up as a height that
        // changed with it.
        let state = fold(&a_turn());
        let mut moment = Moment::default().working().at_tick(0);
        moment.now = Timestamp::millis(3_000);
        moment.turn_started = Some(Timestamp::millis(0));

        let at_bottom = Live::height(&state, &moment, 80);
        assert_eq!(
            at_bottom,
            Height::Hug(ROWS),
            "a turn in flight has something to say"
        );

        for offset in [1usize, 2, 7, 1_000] {
            moment.scroll = crate::moment::ScrollPos(offset);
            assert_eq!(
                Live::height(&state, &moment, 80),
                at_bottom,
                "scroll {offset} changed what this line asks for — it is reading \
                 the offset again"
            );
            assert_eq!(
                draw(&state, &moment, 80, ROWS).len(),
                ROWS as usize,
                "scroll {offset}: and it still draws the rows it asked for"
            );
        }

        // Between turns there is nothing to say, at any offset.
        let idle = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::TurnEnd {
                turn: 1,
                stop: StopReason::Stopped,
                error: None,
            },
        ]);
        for offset in [0usize, 1, 3, 500] {
            let mut m = moment.clone();
            m.scroll = crate::moment::ScrollPos(offset);
            assert_eq!(
                Live::height(&idle, &m, 80),
                Height::Hug(0),
                "no turn, no row — regardless of where the reader is ({offset})"
            );
        }
    }

    #[test]
    fn a_turn_that_opened_before_this_screen_never_claims_a_timer() {
        // Attached mid-turn: the facts are there and the opening reading is
        // not. Zero would be a duration nobody measured, so there is none.
        let state = fold(&a_turn());
        let mut moment = Moment::default().working();
        moment.now = Timestamp::millis(9_000);
        moment.turn_started = None;
        let line = line_at(&state, &moment, 80);
        assert!(line.contains("正在等待模型"), "{line}");
        assert!(
            !line.contains("9s"),
            "no second reading to subtract:\n{line}"
        );
    }

    /// Waiting does not add silence warnings to the normal activity label.
    #[test]
    fn streaming_status_does_not_warn_about_silence() {
        let state = fold(&a_turn()[..4]);
        let mut moment = Moment::default().working().at_tick(0);
        moment.now = Timestamp::millis(10_000);
        moment.quiet_since = Some(Timestamp::millis(9_000));
        let receiving = doing(&state, &moment).unwrap();
        assert_eq!(receiving, t(Msg::LiveThinkingReceiving));
        moment.now = Timestamp::millis(40_000);
        let quiet = doing(&state, &moment).unwrap();
        assert!(quiet == receiving, "{quiet}");
        assert!(!quiet.contains("没有新内容"));
    }

    #[test]
    fn a_retry_is_named_only_once_it_goes_on() {
        use atomcode_harness::session::{NoticeKind, RetryAttempt};
        let mut state = fold(&a_turn()[..4]);
        let notice = |attempt, backoff_secs| SessionEvent::Notice {
            turn: 1,
            notice: NoticeKind::ProviderRetry,
            detail: "timeout".into(),
            retry: Some(RetryAttempt {
                attempt,
                max_attempts: 2,
                backoff_secs,
            }),
        };
        Live::absorb(&mut state, &notice(1, 3));
        let mut moment = Moment::default().working().at_tick(0);
        moment.provider_retry_started = Some(Timestamp::millis(10_000));
        // A brief retry is not said; a long silence only adds the way out.
        // The silence runs from the last real fact, not from the retry (the
        // host leaves `quiet_since` alone on one: `a_retry_does_not_restart_the_silence`).
        moment.quiet_since = Some(Timestamp::millis(4_000));
        for (ms, expected) in [
            (10_500, Msg::LiveWaiting),
            (11_999, Msg::LiveWaiting),
            (12_000, Msg::LiveWaitingLong),
            (19_999, Msg::LiveWaitingLong),
            (20_000, Msg::ProviderRetryProlonged),
            (300_000, Msg::ProviderRetryProlonged),
        ] {
            moment.now = Timestamp::millis(ms);
            assert_eq!(doing(&state, &moment).unwrap(), t(expected), "at {ms}ms");
        }
        Live::absorb(&mut state, &notice(2, 6));
        assert_eq!(
            doing(&state, &moment).unwrap(),
            t(Msg::ProviderRetryProlonged)
        );
        Live::absorb(&mut state, &a_turn()[3]);
        assert_eq!(
            doing(&state, &moment).unwrap(),
            t(Msg::LiveThinkingReceiving)
        );
        Live::absorb(
            &mut state,
            &SessionEvent::TurnEnd {
                turn: 1,
                stop: StopReason::Stopped,
                error: None,
            },
        );
        assert!(doing(&state, &moment).is_none());
    }

    #[test]
    fn a_long_wait_keeps_the_clock_and_progress_while_the_footer_stays_quiet() {
        use crate::modules::status::{Status, WORKING_FRAMES};

        let _locale = crate::i18n::test_lock();
        let facts = a_turn();
        let state = fold(&facts);
        let mut status = crate::modules::status::State::default();
        for fact in &facts {
            Status::absorb(&mut status, fact);
        }
        let mut moment = Moment {
            turn_open: true,
            now: Timestamp::millis(12_000),
            quiet_since: Some(Timestamp::millis(0)),
            turn_started: Some(Timestamp::millis(0)),
            ..Moment::default().working()
        };
        moment.caps.unicode = true;
        let live = line_at(&state, &moment, 120);
        let waiting = t(Msg::LiveWaitingLong);
        let elapsed = t(Msg::LiveElapsed { took: "12s" });
        assert!(
            live.contains(waiting.as_ref()) && live.contains(elapsed.as_ref()),
            "{live}"
        );
        assert!(live.contains("↑ 1.2K") && live.contains("↓ 80"), "{live}");
        let footer =
            |m: &Moment| Status::render(&status, &Viewport::new(Rect::sized(120, 1), m)).remove(0);
        let line = footer(&moment);
        assert!(!line.plain().contains(waiting.as_ref()));
        assert!(!line.plain().contains(elapsed.as_ref()));
        let cat_style = |line: &Line| {
            line.spans
                .iter()
                .find(|s| s.text == WORKING_FRAMES[0])
                .unwrap()
                .style
        };
        assert_eq!(cat_style(&line), theme::fg(Role::Muted));
        moment.scroll = crate::moment::ScrollPos(10);
        assert_eq!(cat_style(&footer(&moment)), theme::fg(Role::Warning));
        moment.scroll = crate::moment::ScrollPos::BOTTOM;
        moment.footer = crate::footer::Footer::read("activity,model", "activity=accent").0;
        assert_eq!(cat_style(&footer(&moment)), theme::fg(Role::Accent));
    }

    #[test]
    fn a_quiet_turn_keeps_normal_status_and_elapsed_clock() {
        let state = fold(&[
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::StepStart { turn: 1, step: 1 },
            SessionEvent::RequestHeader {
                turn: 1,
                round: 1,
                model: "replay".into(),
                reason: HeaderReason::Series,
            },
        ]);
        let quiet = |ms: u64| {
            let mut moment = Moment::default().working().at_tick(0);
            moment.now = Timestamp::millis(ms);
            moment.turn_started = Some(Timestamp::millis(0));
            moment.quiet_since = Some(Timestamp::millis(0));
            line_at(&state, &moment, 80)
        };
        // The control: still inside the window, so the row says only what it
        // always said.
        let busy = quiet(20_000);
        assert!(busy.contains("正在等待模型"), "{busy}");
        assert!(!busy.contains("没有新内容"), "not yet worth saying: {busy}");

        let brief = quiet(7_999);
        assert!(!brief.contains("Esc"), "a short wait adds nothing: {brief}");

        let stalled = quiet(95_000);
        assert!(
            !stalled.contains("没有新内容") && stalled.contains("正在等待模型"),
            "waiting should stay quiet: {stalled}"
        );
        assert!(
            stalled.contains("Esc 停止"),
            "a long silence says how to stop: {stalled}"
        );

        // Something arriving resets it: 95s into the turn, 2s since the last
        // chunk, and the row is back to plain working.
        let mut moving = Moment::default().working().at_tick(0);
        moving.now = Timestamp::millis(95_000);
        moving.turn_started = Some(Timestamp::millis(0));
        moving.quiet_since = Some(Timestamp::millis(93_000));
        let line = line_at(&state, &moving, 80);
        assert!(!line.contains("没有新内容"), "{line}");
        assert!(
            !line.contains("Esc"),
            "a sign of life takes the hint away: {line}"
        );
    }

    #[test]
    fn the_clock_is_a_difference_of_two_injected_readings() {
        let state = fold(&a_turn());
        assert!(working(&state, 13_000)[0].contains("13s"));
        // A reading that is not later than the turn's opening — a restarted
        // host, a wrapped counter — reads as zero rather than as a duration
        // nobody measured, and never panics.
        assert!(working(&state, 0)[0].contains("0s"));
    }

    #[test]
    fn a_duration_is_said_the_way_a_person_says_it() {
        assert_eq!(compact_duration(0), "0s");
        assert_eq!(compact_duration(13_400), "13s", "seconds, not milliseconds");
        assert_eq!(compact_duration(59_999), "59s");
        assert_eq!(compact_duration(65_000), "1m05s");
        assert_eq!(compact_duration(3_723_000), "1h02m");
    }

    #[test]
    fn a_closed_log_does_not_hide_runtime_cancellation() {
        let state = State::default();
        let mut moment = Moment::default().at_tick(0);
        moment.turn_open = true;
        moment.activity = Activity::Stopping;
        assert!(draw(&state, &moment, 80, 2).join(" ").contains("正在停止"));
        moment.activity = Activity::Working;
        assert!(draw(&state, &moment, 80, 2)
            .join(" ")
            .contains("正在等待模型"));
        moment.turn_open = false;
        moment.activity = Activity::Idle;
        assert!(showing(&state, &moment).is_none());
    }

    #[test]
    fn the_line_says_recognizing_before_the_turn_exists() {
        // A picture going to a text-only model is recognised before the turn's
        // message is logged, so there is no turn yet — the line must still speak,
        // or the screen is blank for the seconds that recognition takes.
        let state = State::default();
        let mut moment = Moment::default().at_tick(0);
        moment.now = Timestamp::millis(0);
        moment.recognizing_image = true;
        let line = draw(&state, &moment, 80, 1);
        assert!(
            line.iter().any(|l| l.contains("正在识别图片")),
            "recognising is said before any turn: {line:?}"
        );
        // Cleared, the line has nothing to say (no turn either).
        moment.recognizing_image = false;
        let blank = draw(&state, &moment, 80, 1);
        assert!(
            !blank.iter().any(|l| l.contains("正在识别图片")),
            "gone once recognition ends: {blank:?}"
        );
    }

    /// **The compaction line takes over, with its own clock.**
    ///
    /// It has to win over the ordinary verb: while a summary is being written
    /// nothing is being thought and no tool is running, so 正在思考 beside a
    /// paused request would be a lie. It wins mid-turn too — the turn's own
    /// figures describe the request that is not running, so none of them belong
    /// next to it.
    #[test]
    fn the_compaction_line_takes_over_with_its_own_clock() {
        let mut state = State::default();
        // A turn is open, as it is for an auto-compaction: the line must still
        // hand over.
        state.turn = Some(1);
        state.cache_prompt = 300_000;
        let mut moment = Moment::default().at_tick(0);
        moment.activity = Activity::Working;
        moment.turn_started = Some(Timestamp::millis(0));
        moment.compacting_since = Some(Timestamp::millis(1_000));
        moment.now = Timestamp::millis(5_000);

        let line = draw(&state, &moment, 80, 1);
        let drawn = line.join(" ");
        assert!(drawn.contains("正在压缩"), "{line:?}");
        assert!(drawn.contains("耗时 4s"), "its own clock: {line:?}");
        assert!(
            !drawn.contains("正在思考") && !drawn.contains("↑ "),
            "the paused request's verb and figures stay out: {line:?}"
        );

        // Over → the ordinary line is back, from the same state: the turn's own
        // clock rather than the compaction's.
        moment.compacting_since = None;
        let after = draw(&state, &moment, 80, 1).join(" ");
        assert!(!after.contains("正在压缩"), "{after:?}");
        assert!(
            after.contains("耗时 5s"),
            "the turn's clock is back: {after:?}"
        );
    }

    #[test]
    fn the_recognizing_line_shows_elapsed_time() {
        // A slow recognition and a stalled one look identical without a clock, so
        // the line carries how long it has been running (feedback: 一直识别中).
        let state = State::default();
        let mut moment = Moment::default().at_tick(0);
        moment.recognizing_image = true;
        moment.recognizing_since = Some(Timestamp::millis(0));
        moment.now = Timestamp::millis(12_000);
        let line = draw(&state, &moment, 80, 1);
        assert!(
            line.iter()
                .any(|l| l.contains("正在识别图片") && l.contains("耗时 12s")),
            "the recognizing line shows elapsed time the same 耗时 way 正在思考 \
             does — parenthesised, not a bare ` · 12s`: {line:?}"
        );
        // No start stamp → just the words, never a panic or a bogus duration.
        moment.recognizing_since = None;
        let plain = draw(&state, &moment, 80, 1);
        assert!(
            plain.iter().any(|l| l.contains("正在识别图片")),
            "still speaks without a stamp: {plain:?}"
        );
    }

    #[test]
    fn the_line_says_what_the_turn_is_doing_now() {
        // Each fact moves it, in the order a turn produces them. The line is
        // read at a glance, so the words are the assertion — a phase that does
        // not change the words is a phase nobody can see.
        let mut state = State::default();
        Live::absorb(&mut state, &SessionEvent::TurnStart { turn: 1 });
        assert!(
            working(&state, 0)[0].contains("正在等待模型"),
            "a request is out and nothing has come back"
        );

        let turn = a_turn();
        Live::absorb(&mut state, &turn[3]); // reasoning
        assert!(working(&state, 0)[0].contains("正在思考"));
        Live::absorb(&mut state, &turn[4]); // prose
        assert!(working(&state, 0)[0].contains("正在回复"));
        Live::absorb(&mut state, &turn[5]); // two calls out
        assert!(working(&state, 0)[0].contains("待完成 2 个工具"));
        Live::absorb(
            &mut state,
            &SessionEvent::ToolExecutionFinished {
                turn: 1,
                round: 1,
                call_id: "c2".into(),
                is_error: true,
            },
        );
        assert!(working(&state, 0)[0].contains("待完成 1 个工具"));
        Live::absorb(&mut state, &turn[8]); // the same call's durable result
        assert!(working(&state, 0)[0].contains("待完成 1 个工具"));
        Live::absorb(&mut state, &turn[7]); // the last one back
        assert!(
            working(&state, 0)[0].contains("正在等待模型"),
            "with the results in, what it waits on is the model"
        );
    }

    #[test]
    fn the_figures_count_this_turn_and_only_this_turn() {
        let mut state = fold(&a_turn());
        assert!(working(&state, 0)[0].contains("↓ 80"));

        // A second turn opens its own budget: those 80 were the last one's.
        Live::absorb(&mut state, &SessionEvent::TurnStart { turn: 2 });
        let told = working(&state, 0)[0].clone();
        for gone in ["出", "入", "缓存"] {
            assert!(
                !told.contains(gone),
                "a fresh turn has spent nothing: {told}"
            );
        }
    }

    /// Input, output and weighted cache reuse cover every request in the turn.
    #[test]
    fn input_output_and_cache_reuse_cover_the_turn() {
        let mut state = fold(&a_turn());
        assert!(working(&state, 0)[0].contains("↑ 1.2K"));
        assert!(working(&state, 0)[0].contains("缓存 33.33%"));

        Live::absorb(
            &mut state,
            &SessionEvent::Usage {
                turn: 1,
                round: 2,
                usage: TokenUsage {
                    prompt: 2_000,
                    completion: 20,
                    cached: 1_500,
                },
            },
        );
        let said = working(&state, 0)[0].clone();
        assert!(
            said.contains("↑ 3.2K"),
            "all input receipts in this turn: {said}"
        );
        assert!(said.contains("↓ 100"), "the output adds up: {said}");
        assert!(
            said.contains("缓存 59.38%"),
            "weighted reuse is (400 + 1500) / (1200 + 2000): {said}"
        );
    }

    #[test]
    fn cumulative_cache_reuse_does_not_saturate_at_one_request_counter_width() {
        let mut state = State::default();
        Live::absorb(&mut state, &SessionEvent::TurnStart { turn: 1 });
        for round in 1..=3 {
            Live::absorb(
                &mut state,
                &SessionEvent::Usage {
                    turn: 1,
                    round,
                    usage: TokenUsage {
                        prompt: 2_000_000_000,
                        cached: 1_000_000_000,
                        completion: 1,
                    },
                },
            );
        }
        let said = working(&state, 0)[0].clone();
        assert!(said.contains("缓存 50.00%"), "{said}");
    }

    /// A provider that says nothing about caching has not told us the context
    /// was uncached: the share is left out rather than printed as zero. Same rule
    /// as the status line's dropped zero counter.
    #[test]
    fn a_provider_that_reports_no_caching_gets_no_share_on_the_line() {
        let mut state = State::default();
        Live::absorb(&mut state, &SessionEvent::TurnStart { turn: 1 });
        Live::absorb(
            &mut state,
            &SessionEvent::Usage {
                turn: 1,
                round: 1,
                usage: TokenUsage {
                    prompt: 900,
                    completion: 12,
                    cached: 0,
                },
            },
        );
        let said = working(&state, 0)[0].clone();
        assert!(said.contains("↑ 900"), "{said}");
        assert!(said.contains("↓ 12"), "{said}");
        assert!(!said.contains("缓存") && !said.contains('%'), "{said}");
    }

    #[test]
    fn a_reading_for_the_turn_that_just_ended_does_not_land_on_the_next_one() {
        // The log is ordered, so this should not happen — which is exactly why
        // it is checked rather than assumed. The number it would land on is
        // about work the new turn did not do, and no reader could tell.
        let mut state = fold(&a_turn());
        Live::absorb(
            &mut state,
            &SessionEvent::TurnEnd {
                turn: 1,
                stop: StopReason::Stopped,
                error: None,
            },
        );
        Live::absorb(&mut state, &SessionEvent::TurnStart { turn: 2 });
        Live::absorb(
            &mut state,
            &SessionEvent::Usage {
                turn: 1,
                round: 2,
                usage: TokenUsage {
                    prompt: 2000,
                    completion: 999,
                    cached: 0,
                },
            },
        );
        let told = working(&state, 0)[0].clone();
        assert!(
            !told.contains("999"),
            "turn 1's output on turn 2's line: {told}"
        );
        assert!(
            !told.contains("入") && !told.contains("缓存"),
            "and neither does the context it sent: {told}"
        );
    }

    #[test]
    fn a_session_that_is_stopping_says_so_and_still_says_how_long() {
        // The words come from the handle, the clock from the log's turn: both
        // are true, and neither is dropped for the other.
        let state = fold(&a_turn());
        let mut moment = Moment::default().at_tick(0);
        moment.activity = Activity::Stopping;
        moment.now = Timestamp::millis(4_000);
        moment.turn_started = Some(Timestamp::millis(0));
        let line = line_at(&state, &moment, 80);
        assert!(line.contains("正在停止"), "{line}");
        assert!(line.contains("4s"), "{line}");
    }

    #[test]
    fn the_figures_go_before_the_words_do() {
        // The line exists to answer "is it stuck", so at a width where it all
        // does not fit, what goes is a figure — and the part that is left is
        // still the part that was looked for.
        let state = fold(&a_turn());
        let mut moment = Moment::default().working().at_tick(0);
        moment.now = Timestamp::millis(12_000);
        moment.turn_started = Some(Timestamp::millis(0));

        let roomy = line_at(&state, &moment, 60);
        for want in ["耗时 12s", "↑ 1.2K", "↓ 80", "缓存 33.33%"] {
            assert!(roomy.contains(want), "{want} missing from {roomy}");
        }

        // Room for the words and the clock, not for the next figure. `⠋ 正在等待模型`
        // is 14 cells; the parenthesised group opens with ` （` (3) and its `）` (2)
        // is reserved from the first figure on, so `耗时 12s` (8) takes it to 27, and
        // the separator and next figure would put it past that.
        let narrow = line_at(&state, &moment, 27);
        assert!(narrow.contains("正在等待模型"), "the words stay: {narrow}");
        assert!(
            narrow.contains("耗时 12s"),
            "and so does the clock: {narrow}"
        );
        assert!(!narrow.contains("入"), "the figure is dropped: {narrow}");
        assert!(!narrow.contains("1.2K"), "whole, not halved: {narrow}");

        // Narrower than the words alone: nothing to do but clip them.
        let nothing_fits = line_at(&state, &moment, 3);
        assert!(!nothing_fits.is_empty(), "still the words: {nothing_fits}");
        assert!(width::str_width(&nothing_fits) <= 3);
    }

    /// The clock is a figure like the rest, so at a width where it does not fit
    /// it goes whole rather than as a bare number — `12` would read as a
    /// measurement somebody made, and the words are the part that must survive.
    #[test]
    fn the_clock_goes_whole_when_the_row_cannot_hold_it() {
        let state = fold(&a_turn());
        let mut moment = Moment::default().working().at_tick(0);
        moment.now = Timestamp::millis(12_000);
        moment.turn_started = Some(Timestamp::millis(0));
        let line = line_at(&state, &moment, 20);
        assert!(line.contains("正在等待模型"), "{line}");
        assert!(!line.contains("12"), "no half figure: {line}");
        assert!(!line.contains("耗时"), "{line}");
    }

    #[test]
    fn live_generation_adds_only_speed_to_the_existing_figures() {
        let mut state = fold(&a_turn());
        state.output = 20_100;
        state.cache_prompt = 150_700;
        state.cached = 145_413;
        let mut moment = Moment::default().working();
        moment.turn_started = Some(Timestamp::millis(0));
        moment.now = Timestamp::millis(12_000);
        moment.generation.absorb(
            &SessionEvent::RequestHeader {
                turn: 1,
                round: 1,
                model: "m".into(),
                reason: atomcode_harness::session::HeaderReason::Append,
            },
            Timestamp::millis(0),
        );
        for at in [10_000, 12_000] {
            moment.generation.absorb(
                &SessionEvent::AssistantChunk {
                    turn: 1,
                    round: 1,
                    delta: "a".repeat(800),
                    reasoning: true,
                },
                Timestamp::millis(at),
            );
        }
        let line = line_at(&state, &moment, 180);
        assert!(
            line.contains("↑ 150.7K · ↓ 20.1K · 100 tok/s · 缓存 96.49%"),
            "{line}"
        );
        assert!(!line.contains("均速"), "{line}");
        assert!(!line.contains('≈'), "{line}");
        assert!(!line.contains("第"), "{line}");
        let narrow = line_at(&state, &moment, 20);
        assert!(width::str_width(&narrow) <= 20);
        assert!(!narrow.contains("tok/s"), "drop whole figures: {narrow}");

        // Finished speed remains visible while waiting for the next first token.
        for event in [
            SessionEvent::Usage {
                turn: 1,
                round: 1,
                usage: TokenUsage {
                    prompt: 100,
                    completion: 400,
                    cached: 50,
                },
            },
            SessionEvent::RequestHeader {
                turn: 1,
                round: 2,
                model: "m".into(),
                reason: HeaderReason::Append,
            },
        ] {
            moment.generation.absorb(&event, moment.now);
            Live::absorb(&mut state, &event);
        }
        moment.now = Timestamp::millis(120_000);
        let waiting = line_at(&state, &moment, 180);
        assert!(waiting.contains("正在等待模型"), "{waiting}");
        assert!(waiting.contains("100 tok/s"), "{waiting}");
        assert!(
            waiting.find("100 tok/s").unwrap() < waiting.find("缓存").unwrap(),
            "{waiting}"
        );
        assert!(
            !waiting.contains("上轮") && !waiting.contains('约'),
            "{waiting}"
        );
        assert!(!waiting.contains("均速"), "{waiting}");
    }

    #[test]
    fn request_count_is_not_shown_on_the_live_line() {
        let mut state = fold(&a_turn());
        assert!(
            !working(&state, 0)[0].contains("第"),
            "the turn opening is the first step: there is nothing to count"
        );
        Live::absorb(&mut state, &SessionEvent::StepStart { turn: 1, step: 2 });
        assert!(!working(&state, 0)[0].contains("第 2 步"));
    }

    #[test]
    fn the_line_is_what_the_status_says_it_is_doing() {
        // Idle is the one that matters: it is what an interrupted session's log
        // looks like, and the line must not stand there waiting for a model
        // that answered before the process died.
        let state = fold(&a_turn());
        let mut moment = Moment::default().working();
        moment.activity = Activity::Idle;
        assert!(line_at(&state, &moment, 80).is_empty());
    }

    #[test]
    fn it_is_never_wider_than_its_rect_nor_different_twice() {
        // The shared suite renders every module at rest, and folded — with the
        // agent idle, which is a line this module does not draw. So the widths
        // this line is actually read at are checked here, mid-turn, with
        // figures: a part that does not fit is left out whole, and a part that
        // is not left out must not run past the rect.
        let state = fold(&a_turn());
        let mut moment = Moment::default().working();
        moment.now = Timestamp::millis(754_000);
        moment.turn_started = Some(Timestamp::millis(0));
        for w in [0u16, 1, 2, 3, 7, 14, 21, 40, 200] {
            let vp = Viewport::new(Rect::sized(w, 1), &moment);
            let lines = Live::render(&state, &vp);
            for line in &lines {
                assert!(
                    line.width() <= w as usize,
                    "{} cells at width {w}: {:?}",
                    line.width(),
                    line.plain()
                );
            }
            assert_eq!(Live::render(&state, &vp), lines, "not deterministic at {w}");
        }
    }
    #[test]
    fn goal_usage_uses_runtime_totals_across_turns_and_between_turns() {
        let mut state = fold(&a_turn());
        let mut moment = Moment::default().working();
        moment.viewing = "lead".into();
        let running = atomcode_host_api::Running {
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            recovering: false,
            waiting_for_quota: false,
            what: "finish".into(),
            round: 2,
            of: None,
            elapsed_secs: 60,
            paused: None,
            usage: Some(atomcode_host_api::TokenTotals {
                input: 10_000,
                output: 500,
                cached: 7_000,
            }),
        };
        moment
            .autonomy_samples
            .insert("lead".into(), (running, moment.now));
        for turn in [Some(1), Some(2), None] {
            state.turn = turn;
            let said = parts(&state, &moment).join(" · ");
            assert!(said.contains("↑ 10.0K"), "{said}");
            assert!(said.contains("↓ 500"), "{said}");
            assert!(said.contains("缓存 70.00%"), "{said}");
            assert!(!said.contains("1.2K"), "not the local turn: {said}");
        }
        moment.autonomy_samples.get_mut("lead").unwrap().0.usage = None;
        state.turn = Some(1);
        assert!(
            !parts(&state, &moment).join(" · ").contains("↑"),
            "unknown checkpoint history is not a single-turn total"
        );
    }

    #[test]
    fn goal_elapsed_spans_turns_and_input_and_is_scoped_to_its_session() {
        let mut state = fold(&a_turn());
        let moment = std::sync::RwLock::new(Moment {
            lead: "lead".into(),
            viewing: "lead".into(),
            now: Timestamp::millis(10_000),
            turn_started: Some(Timestamp::millis(9_000)),
            ..Moment::default().working()
        });
        let running = atomcode_host_api::Running {
            usage: None,
            kind: "goal".into(),
            what: "finish".into(),
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            round: 1,
            of: None,
            elapsed_secs: 3_600,
            paused: None,
        };
        crate::plugin::took_autonomy(&moment, "lead", Some(running));
        let mut m = moment.write().unwrap();
        m.now = Timestamp::millis(30_000);
        assert_eq!(elapsed(&state, &m), Some(3_620_000));
        Live::absorb(&mut state, &SessionEvent::TurnStart { turn: 2 });
        m.turn_started = Some(m.now);
        assert_eq!(
            elapsed(&state, &m),
            Some(3_620_000),
            "automatic continuation does not reset goal time"
        );
        m.input = "another instruction".into();
        assert_eq!(elapsed(&state, &m), Some(3_620_000));
        let mut next = m.autonomy.clone().unwrap();
        next.round = 2;
        next.elapsed_secs = 3_620;
        drop(m);
        crate::plugin::took_autonomy(&moment, "lead", Some(next));
        let mut m = moment.write().unwrap();
        assert_eq!(
            elapsed(&state, &m),
            Some(3_620_000),
            "fresh runtime sample keeps the cumulative value"
        );
        m.viewing = "member".into();
        assert_eq!(elapsed(&state, &m), Some(0), "member uses its own turn");
        m.viewing = "lead".into();
        assert_eq!(
            elapsed(&state, &m),
            Some(3_620_000),
            "view reconstruction keeps the goal sample"
        );
        m.compacting_since = Some(m.now);
        assert_eq!(parts(&state, &m), vec!["耗时 1h00m"]);
        m.compacting_since = None;
        state.turn = None;
        let mut recovery = m.autonomy.clone().unwrap();
        recovery.recovering = true;
        drop(m);
        crate::plugin::took_autonomy(&moment, "lead", Some(recovery));
        let m = moment.write().unwrap();
        assert!(line_at(&state, &m, 160).contains("耗时 1h00m"));
        assert_eq!(
            parts(&state, &m),
            vec!["耗时 1h00m"],
            "goal evaluation/recovery between turns retains elapsed"
        );
        drop(m);
        crate::plugin::took_autonomy(&moment, "lead", None);
        assert_eq!(elapsed(&state, &moment.read().unwrap()), None);
    }

    #[test]
    fn paused_goals_and_loops_use_the_ordinary_turn_clock() {
        let state = fold(&a_turn());
        let m = Moment {
            viewing: "lead".into(),
            now: Timestamp::millis(10_000),
            turn_started: Some(Timestamp::millis(2_000)),
            autonomy_samples: std::collections::HashMap::from([(
                "lead".into(),
                (
                    atomcode_host_api::Running {
                        usage: None,
                        kind: "goal".into(),
                        what: "finish".into(),
                        recovering: false,
                        waiting_for_quota: false,
                        retry_in_secs: None,
                        goal_stage: None,
                        goal_detail: None,
                        round: 1,
                        of: None,
                        elapsed_secs: 3_600,
                        paused: Some("paused".into()),
                    },
                    Timestamp::millis(0),
                ),
            )]),
            ..Moment::default()
        };
        assert_eq!(elapsed(&state, &m), Some(8_000));
        let mut m = m;
        // The host also uses `paused` to describe automatic recovery waits;
        // those still belong to the active goal's cumulative wall time.
        m.autonomy_samples.get_mut("lead").unwrap().0.recovering = true;
        assert_eq!(elapsed(&state, &m), Some(3_610_000));
        m.autonomy_samples.get_mut("lead").unwrap().0.paused = None;
        m.autonomy_samples.get_mut("lead").unwrap().0.kind = "loop".into();
        assert_eq!(elapsed(&state, &m), Some(8_000));
    }

    #[test]
    fn ordinary_elapsed_uses_committed_start_and_legacy_local_fallback() {
        let state = fold(&a_turn());
        let mut m = Moment {
            now: Timestamp::millis(50_000),
            turn_started: Some(Timestamp::millis(49_000)),
            unix_ms: Some(10_000_000),
            turn_started_unix_ms: Some(9_000_000),
            ..Moment::default()
        };
        assert_eq!(elapsed(&state, &m), Some(1_000_000));
        m.turn_started_unix_ms = None;
        assert_eq!(elapsed(&state, &m), Some(1_000));
    }
    #[test]
    fn lead_and_member_goal_clocks_survive_each_others_progress_and_end() {
        let moment = std::sync::RwLock::new(Moment {
            lead: "lead".into(),
            viewing: "lead".into(),
            now: Timestamp::millis(1_000),
            ..Moment::default()
        });
        let lead = atomcode_host_api::Running {
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            usage: None,
            kind: "goal".into(),
            what: "lead task".into(),
            recovering: false,
            waiting_for_quota: false,
            round: 1,
            of: None,
            elapsed_secs: 100,
            paused: None,
        };
        let mut member = lead.clone();
        member.what = "member task".into();
        member.elapsed_secs = 200;
        crate::plugin::took_autonomy(&moment, "lead", Some(lead.clone()));
        moment.write().unwrap().viewing = "member".into();
        crate::plugin::took_autonomy(&moment, "member", Some(member.clone()));
        moment.write().unwrap().now = Timestamp::millis(11_000);
        assert_eq!(goal_elapsed(&moment.read().unwrap()), Some(210_000));
        moment.write().unwrap().viewing = "lead".into();
        assert_eq!(goal_elapsed(&moment.read().unwrap()), Some(110_000));
        crate::plugin::took_autonomy(&moment, "lead", Some(lead));
        assert_eq!(
            goal_elapsed(&moment.read().unwrap()),
            Some(110_000),
            "duplicate progress cannot reset elapsed"
        );
        member.paused = Some("waiting".into());
        crate::plugin::took_autonomy(&moment, "member", Some(member));
        assert_eq!(goal_elapsed(&moment.read().unwrap()), Some(110_000));
        moment.write().unwrap().viewing = "member".into();
        assert_eq!(
            goal_elapsed(&moment.read().unwrap()),
            None,
            "background pause is observed after switching"
        );
        moment.write().unwrap().viewing = "lead".into();
        crate::plugin::took_autonomy(&moment, "member", None);
        assert_eq!(
            goal_elapsed(&moment.read().unwrap()),
            Some(110_000),
            "one session ending cannot clear another's clock"
        );
    }
    #[test]
    fn missing_sampling_hides_speed_and_keeps_elapsed_time() {
        let state = fold(&a_turn());
        let mut moment = Moment::default().working();
        moment.now = Timestamp::millis(62_000);
        moment.turn_started = Some(Timestamp::millis(0));
        let line = line_at(&state, &moment, 180);
        assert!(!line.contains("tok/s"), "{line}");
        assert!(line.contains("耗时 1m02s"), "{line}");
    }
}
