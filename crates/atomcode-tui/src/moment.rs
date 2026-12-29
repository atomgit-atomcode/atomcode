//! The ambient state: everything a module needs that the log cannot explain.
//!
//! Deliberately a closed struct rather than a bag. The log is the source of
//! truth for what happened; this is the short list of things that are true
//! *now* and are not facts — terminal size, who has focus, the half-typed line,
//! the scroll position, the time. Enumerating them is what stops
//! non-derivable state from growing quietly: adding a field here is a visible
//! act, and every one of them has to be settable by a test.

use crate::i18n::{t, Msg};
use std::sync::Arc;

use crate::frame::Rect;

/// Injected time. Never `Instant::now()` inside a render — see `docs/adr/0008`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(pub u64);

impl Timestamp {
    /// Milliseconds since the session started, as the host counts them.
    pub const fn millis(ms: u64) -> Self {
        Self(ms)
    }
    pub const fn as_millis(self) -> u64 {
        self.0
    }
}

/// What the agent is doing, as the screen needs to know it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Idle,
    Working,
    Stopping,
}

/// Another agent running under this one: a team member, a delegated task.
///
/// Live truth from the agent registry, never a fact in this log — a member is
/// created, starts a turn and is stopped without this conversation committing
/// anything, which is exactly the kind of state [`Moment`] is for. What the
/// screen may show of a member is that it exists, what it is doing, and what
/// it has told this agent (docs/adr/0016): its own conversation is its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemberNow {
    /// The name the lead gave it — the last segment of its session id.
    pub name: String,
    pub activity: Activity,
    /// Which turn it is on, in its own log.
    pub turn: u64,
    /// Its session id: what switching the screen to it addresses.
    pub session: String,
    /// Gone from the team — stopped — and still there to be looked at: its log
    /// is kept (`docs/adr/0023` §5).
    pub gone: bool,
    /// What to list it as when its name is a minted id: a subagent's short
    /// description.
    pub label: Option<String>,
    /// How long it has worked — running while it does, frozen once idle.
    /// `None` until it has started.
    pub elapsed: Option<std::time::Duration>,
    /// Its context size, from its newest reply. `0` until it has replied.
    pub tokens: u32,
}

/// How far the stream is scrolled from the bottom, in rendered lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollPos(pub usize);

impl ScrollPos {
    pub const BOTTOM: ScrollPos = ScrollPos(0);
    pub fn is_at_bottom(self) -> bool {
        self.0 == 0
    }
}

/// A selection on screen, in cells.
///
/// Anchored where the button went down, headed where the pointer is now.
/// Line-wise rather than rectangular, because that is what every terminal does
/// and what reading a wrapped paragraph needs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (u16, u16),
    pub head: (u16, u16),
}

impl Selection {
    pub fn at(x: u16, y: u16) -> Self {
        Self {
            anchor: (x, y),
            head: (x, y),
        }
    }

    /// Nothing covered yet — a press that has not become a drag.
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// The two ends in reading order. Dragging upward selects the same text as
    /// dragging downward over it.
    fn ends(&self) -> ((u16, u16), (u16, u16)) {
        let (a, h) = (self.anchor, self.head);
        if (a.1, a.0) <= (h.1, h.0) {
            (a, h)
        } else {
            (h, a)
        }
    }

    /// The half-open cell range this row contributes, if it is in the
    /// selection at all. The head's own cell is included: a person who dragged
    /// over a character selected it.
    pub fn on_row(&self, y: u16, width: u16) -> Option<(u16, u16)> {
        let ((sx, sy), (ex, ey)) = self.ends();
        if y < sy || y > ey {
            return None;
        }
        let start = if y == sy { sx } else { 0 };
        let end = if y == ey { (ex + 1).min(width) } else { width };
        (start < end).then_some((start, end))
    }
}

/// A selection in the conversation, held by **what it covers** rather than by
/// where that is on screen: `(column, row)`, the row counted from the top of
/// the conversation's rendered rows and the column from the left of the blocks'
/// area. A screen selection stops meaning anything the moment the view
/// scrolls; this one keeps covering the same text, which is what lets a drag
/// carry on past the edge of the screen (the view scrolls under it) and lets
/// the wheel move the view without losing what was picked.
///
/// The painter still draws a [`Selection`] in cells: this one is projected onto
/// the screen each frame ([`crate::host::BlockView::screen_of`]), clamped to the
/// visible rows, and copied from the conversation's own rows, on screen or off
/// ([`crate::host::Host::block_text`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamSelection {
    pub anchor: (u16, usize),
    pub head: (u16, usize),
    /// A click — plain, or with shift — has already carried this selection on.
    /// The plain-click extension past the edge of the screen is a one-time
    /// gesture ("and the rest of it, down to here", for terminals that keep
    /// shift-click for themselves), so the next plain click means what a click
    /// always means and puts the selection away; without this the end left off
    /// screen kept every later click extending, and the selection could not be
    /// cleared. Shift-click still extends, as often as it is pressed — and
    /// after it, too, a plain click puts the selection away, as a native one
    /// does.
    pub extended: bool,
}

impl StreamSelection {
    pub fn at(col: u16, row: usize) -> Self {
        Self {
            anchor: (col, row),
            head: (col, row),
            extended: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// The two ends in reading order.
    pub fn ends(&self) -> ((u16, usize), (u16, usize)) {
        let (a, h) = (self.anchor, self.head);
        if (a.1, a.0) <= (h.1, h.0) {
            (a, h)
        } else {
            (h, a)
        }
    }
}

/// How long a [`Notice`] is shown for, in milliseconds.
///
/// Three seconds: long enough to read a short line without hunting for it, short
/// enough that it is gone before it becomes something to clear. It is a constant
/// rather than a per-call argument because a tip that lasted longer in one place
/// than another would be a second lifetime nobody chose.
pub const NOTICE_MS: u64 = 3_000;

/// How long the `再按 Ctrl+C 退出` hint below the box stays up — and, because the
/// second press only quits while it shows, how long the two-press exit window is.
///
/// Shorter than [`NOTICE_MS`]: an exit is armed by an accidental keystroke as
/// often as a deliberate one, so the window a stray second press could land in is
/// kept tight. Two seconds is long enough to press again on purpose, short enough
/// that a wandering hand is not left one keystroke from quitting.
pub const QUIT_HINT_MS: u64 = 2_000;

/// How long after one Escape a second one still means "open the rewind panel",
/// in milliseconds.
///
/// Shorter than [`QUIT_HINT_MS`], and for the opposite reason: the two-press
/// exit *says* it is armed, so its window can be generous. This one says
/// nothing — it is a double-tap, the way a double-click is — so the window has
/// to be short enough that two unrelated presses a second apart are two
/// presses, not a gesture. 1s is a comfortable "consecutive" window and still
/// well under the pause that means "I stopped, then decided something else".
pub const ESC_AGAIN_MS: u64 = 1_000;

/// Something the screen has to say for a moment and then stop saying.
///
/// Transient by construction: the reading it stops at travels with the text, so
/// drawing one is still a pure function of injected state — `render` compares
/// two numbers it was handed rather than reading a clock, which is the rule the
/// whole crate is built on (docs/adr/0008). An expiry the module had to compute
/// itself would be a second clock in the tree, and the live line would drift
/// from the tip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    /// On the same clock as [`Moment::now`]. Drawn while `now < until`, gone
    /// from `until` on.
    pub until: Timestamp,
    /// It could not be done. Shown differently, for the same reason
    /// `content::CommandSaid` distinguishes them: "here is your answer" and "I
    /// could not do that" must never look the same.
    pub refused: bool,
    /// Which side of the input box this belongs to. A copy/paste hint sits in the
    /// reserved tip row *above* the field (right-aligned); the `再按 Ctrl+C 退出`
    /// hint sits *below* it, over the status line, the way `atomcode-tuix` and
    /// Claude Code place their exit prompt. The two never show at once, but they
    /// are drawn by different modules — so the module reads this rather than the
    /// wording to decide whether the line is its to draw.
    pub below: bool,
    /// It is about the conversation on screen, so leaving that conversation
    /// takes it down (see [`Notice::about_view`]).
    pub about_view: bool,
}

impl Notice {
    /// One that has `for_ms` of the session's own clock left to live.
    pub fn for_ms(text: impl Into<String>, refused: bool, now: Timestamp, for_ms: u64) -> Self {
        Self {
            text: text.into(),
            until: Timestamp::millis(now.0.saturating_add(for_ms)),
            refused,
            below: false,
            about_view: false,
        }
    }

    /// The same notice, scoped to the conversation on screen: a switch to
    /// another one (`/clear`, `/resume`, a member) clears it rather than
    /// letting it read as said about the arriving one.
    pub fn about_view(mut self) -> Self {
        self.about_view = true;
        self
    }

    /// The same notice, drawn below the box rather than in the tip row above.
    pub fn below(mut self) -> Self {
        self.below = true;
        self
    }

    /// Whether it still has something to say at `now`.
    pub fn is_live(&self, now: Timestamp) -> bool {
        now < self.until
    }
}

/// A paste of at least this many lines folds into a `[Pasted #N …]` marker.
/// The same threshold `atomcode-tuix` uses, so the two screens fold the same
/// pastes.
pub const PASTE_FOLD_LINES: usize = 5;
/// …or at least this many characters (a long single-line paste — a URL, a
/// token — that `+1 lines` would misdescribe).
pub const PASTE_FOLD_CHARS: usize = 400;
/// How long after folding a paste a *second* paste of the same block counts as
/// "expand it in place" rather than a fresh paste.
pub const DOUBLE_PASTE_EXPAND_MS: u64 = 1_000;

/// The paste just folded into a `[Pasted #N …]` marker, kept so a second paste
/// of the same block can expand it in place (the "paste again to see it all"
/// gesture).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentFoldedPaste {
    /// Which paste this is: `[Pasted #id …]`, at index `id - 1` in `pastes`.
    pub id: usize,
    /// Byte offset where the marker starts in `input`.
    pub start: usize,
    /// The exact marker text, so an edited marker is not taken for an untouched
    /// one.
    pub placeholder: String,
    /// When it was folded, against [`Moment::now`].
    pub at: Timestamp,
}

/// `\r\n` and lone `\r` to `\n`. Most terminals separate the lines of a
/// bracketed paste with CR, and without this a twenty-line paste reads as one
/// line to `str::lines()` (so it would never fold) and the model would get
/// CR-only separators.
fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Put every `[Pasted #N …]` marker in `text` back to its body from `pastes`
/// (index `N - 1`). A malformed or out-of-range marker is left exactly as
/// written. Called at submit: the model gets the whole paste, while the composer
/// and the history keep the terse marker.
#[allow(
    clippy::string_slice,
    reason = "`start` / `end` come from `find` of an ASCII marker and of `]` (one byte) in the same string, so `..=end` and `end + 1` are char boundaries"
)]
pub fn expand_pastes(text: &str, pastes: &[String]) -> String {
    if pastes.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("[Pasted #") {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let Some(end) = tail.find(']') else {
            // An unterminated marker is not a marker — keep the rest verbatim.
            out.push_str(tail);
            return out;
        };
        let header = &tail[..=end];
        let id = header
            .strip_prefix("[Pasted #")
            .and_then(|body| body.split_whitespace().next())
            .and_then(|token| token.parse::<usize>().ok());
        match id {
            Some(id) if id >= 1 && id <= pastes.len() => out.push_str(&pastes[id - 1]),
            _ => out.push_str(header),
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

/// How much of an allowance window is gone, for the status row.
///
/// The window **nearest its limit**, not all of them: the one that will stop
/// the work first is the only one a glance can act on, and the rest are on the
/// usage page for whoever wants them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowance {
    /// What the host calls this window — "5 小时", "每周".
    pub label: String,
    /// Whole percent spent, 0..=100.
    pub percent: u8,
    /// When it comes back, in the host's own words — "19:41". Empty when the
    /// host did not say, and the row then falls back to the countdown below
    /// rather than saying nothing about when.
    pub resets_at: String,
    /// When it comes back, on [`Moment::now`]'s clock, for a host that reports a
    /// countdown without a clock time. The same fallback `/usage` and the
    /// settings page use, so the row and the page say the same thing about the
    /// same window.
    ///
    /// A deadline, not the host's seconds: the figure is fetched at turn end and
    /// then drawn for as long as the screen sits idle. Kept as seconds, "3 小时后
    /// 重置" read the same for hours — and still after the window had reset.
    pub resets_by: Option<Timestamp>,
}

impl Allowance {
    /// The window nearest its limit, out of what the host answered.
    ///
    /// Pure, and over the contract's own type, so "which window matters" can be
    /// judged without a host or a network. A window the host cannot put a
    /// number on is skipped rather than counted as zero — saying "0% used"
    /// because nobody knew would be inventing an answer.
    ///
    /// `now` is when the host answered, on [`Moment::now`]'s clock: a countdown
    /// is turned into the moment it runs out.
    pub fn nearest(windows: &[atomcode_host_api::UsageWindow], now: Timestamp) -> Option<Self> {
        Self::all(windows, now)
            .into_iter()
            .max_by_key(|w| w.percent)
    }

    /// Every window the host could put a number on, in its order. The same
    /// rule as [`Allowance::nearest`]: one with no number is left out rather
    /// than shown as `0%`.
    pub fn all(windows: &[atomcode_host_api::UsageWindow], now: Timestamp) -> Vec<Self> {
        windows
            .iter()
            .filter_map(|w| {
                w.used_percent.map(|percent| Self {
                    label: w.label.clone(),
                    percent: percent.min(100),
                    resets_at: w.resets_at.clone(),
                    resets_by: (w.resets_in_seconds > 0).then(|| {
                        Timestamp::millis(
                            now.as_millis()
                                .saturating_add((w.resets_in_seconds as u64).saturating_mul(1000)),
                        )
                    }),
                })
            })
            .collect()
    }

    /// The window that has actually run out, out of what the host answered.
    ///
    /// The host's own flag first; a percentage of 100 is the fallback, for a host
    /// that reports a spent window without flagging it. Neither ⇒ nothing: a
    /// window nobody could put a number on is not an exhausted one, and saying it
    /// was would send somebody looking for a wall they have not hit.
    pub fn exhausted(
        windows: &[atomcode_host_api::UsageWindow],
    ) -> Option<&atomcode_host_api::UsageWindow> {
        windows
            .iter()
            .filter(|w| w.exhausted || w.used_percent.is_some_and(|percent| percent >= 100))
            .max_by_key(|w| w.used_percent.unwrap_or(100))
    }
}

/// One line said while a turn was running and not yet handed to the model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Queued {
    /// The receipt it was sent under — what ties it to the runtime's answer.
    pub id: String,
    /// As sent, `[Image #N]` markers included.
    pub text: String,
    /// Its place in the order lines were typed ([`Moment::queued_seq`]).
    pub seq: u64,
    /// Queued with `/queue` to run after the turn, rather than steered into it.
    /// Drawn from [`Moment::runtime_queue`] (the runtime's own list, which also
    /// has what other front ends queued), and kept here only so a stop that
    /// hands it back finds it like any steered line.
    pub after_turn: bool,
}

/// A stop that handed the prompt back, and whether that prompt is still owed
/// a retraction.
///
/// Handing the words back to the composer alone left them twice over: in the
/// field, and in the conversation above it — on screen and in what the model is
/// shown, so sending them again asked the same thing twice. When the model had
/// not answered anything yet, the stop takes the message back the way `/undo`
/// does. Decided only once the turn is over by both roads it ends on: the
/// runtime's `TurnComplete` (the runtime is idle, so an undo is not `Busy`) and
/// the log's `TurnEnd` (the facts the decision reads are all in).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Retract {
    /// The words handed back — the retraction is only for the turn they opened.
    pub text: String,
    /// The turn the stop ended, once the log's `TurnEnd` (cancelled) names it.
    pub turn: Option<u64>,
    /// Whether `TurnComplete` has arrived.
    pub ended: bool,
}

/// The one-hop breadcrumb kept while a background session opened from the
/// team strip is on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamReturn {
    /// The originating conversation to resume when `main` is chosen.
    pub session: String,
    /// The background row's human title (`code-review`, for example).
    pub current_label: String,
}

/// Visibility policy for the conversation scrollbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrollbarMode {
    Auto,
    Always,
    #[default]
    Hidden,
}

/// The non-derivable half of what a module renders from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldGoalEnd {
    pub session: String,
    pub condition: String,
    pub met: bool,
    pub elapsed_ms: Option<u64>,
    pub usage: Option<atomcode_host_api::TokenTotals>,
}

/// See [`Moment::caret_goal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaretGoal {
    pub col: usize,
    /// Where the caret was left, and the width it was laid out at: a caret
    /// moved since, or a resized field, makes the column mean nothing.
    pub caret: usize,
    pub width: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moment {
    /// Running shell jobs reported by the same host that answers `/work`.
    pub running_shell_jobs: usize,
    pub activity: Activity,
    /// A turn has started but its opening line is not on screen yet. The working
    /// status ("正在等待模型") waits on this: it is armed when the turn starts and
    /// spent when the turn's first fact (the person's own message, normally)
    /// lands, so the spinner never paints a frame ahead of the message that
    /// started the turn. Screen state, not a fact — it never leaves this struct.
    pub pending_working: bool,
    /// The line being typed. Not a fact until it is sent.
    pub input: String,
    /// Byte offset of the caret within `input`.
    pub caret: usize,
    /// The column a run of up/down is keeping, so passing a short row does not
    /// lose it. Good only while the caret is where that move left it.
    pub caret_goal: Option<CaretGoal>,
    pub focus: Option<String>,
    /// What this session is called, from the newest `Titled` fact.
    ///
    /// A name changes — the first-prompt guess, then a model's summary, then
    /// whatever somebody typed — so it is read off the log rather than kept as
    /// a header field, and the newest wins. `None` until the session has one.
    pub title: Option<String>,
    /// Whether [`title`](Self::title) was set by the PERSON (via `/rename` /
    /// `/title`) rather than auto-generated from the first prompt. The window
    /// title still carries any name; the name PILL on the input rule shows only a
    /// user-chosen one, so an auto-guess does not pin a chip to the composer.
    pub title_user_set: bool,
    /// 也许接下来会说的一句话,宿主在一个回合**自己结束**之后给的
    /// (`HostEvent::Suggested`)。
    ///
    /// **不是会话里的一条事实**:没人说过它,它是一个猜测。所以它只在编辑区
    /// 空着、而且没有回合在跑的时候画出来,提交之后就作废 —— 一句针对已经
    /// 过去的那个回合的建议,比没有建议更坏。
    pub suggestion: Option<String>,
    pub scroll: ScrollPos,
    pub scrollbar_mode: ScrollbarMode,
    /// Inverted so a default screen wraps diffs without a launcher override.
    pub clip_diff: bool,
    pub scrollbar_until: Option<tokio::time::Instant>,
    pub scrollbar_dragging: bool,
    /// The setting: one tick per prompt at the conversation's right edge.
    pub turn_rail: bool,
    /// Whether the mouse is ours right now, copied from the surface.
    pub pointer_owned: bool,
    /// Whether the terminal has sent a mouse event since it became ours.
    pub pointer_seen: bool,
    /// Where the pointer rests on the prompt ticks, and until when that counts.
    pub rail_pointer: Option<(u16, u16)>,
    pub rail_until: Option<tokio::time::Instant>,
    /// What the pointer has selected, if anything. Screen state, not a fact —
    /// which is exactly what this struct is for.
    pub selection: Option<Selection>,
    /// The selection in the conversation, by what it covers — set when a drag
    /// starts on the conversation's rows. While it is up, [`Self::selection`]
    /// is its projection onto the screen. See [`StreamSelection`].
    pub stream_selection: Option<StreamSelection>,
    /// Where the pointer is while a drag holds it at the conversation's top or
    /// bottom edge: the view keeps scrolling under it on a timer, because the
    /// terminal reports a drag only when the pointer moves.
    pub edge_scroll: Option<(u16, u16)>,
    /// Everything the person has said this session, oldest first.
    ///
    /// Folded from the log rather than appended at submit, so a resumed session
    /// can arrow back through what was said before it was resumed — the log is
    /// the only thing that survives, and a second copy would drift from it.
    /// Shared behind an `Arc` because a sent line can carry a whole pasted
    /// document, and every frame's snapshot of this state clones the list.
    pub history: Arc<Vec<String>>,
    /// Which entry is being shown, when arrowing through them. `None` means
    /// what is in the field is the person's own draft.
    pub history_at: Option<usize>,
    /// The completion from history is held back until the next character is
    /// typed. Set by deleting: what was just deleted is what the person does
    /// not want, and a completion drawing it straight back — a whole earlier
    /// line cut back to its first words, its tail reappearing dim after them —
    /// reads as text that will not go away. See [`Moment::completion`].
    pub completion_held: bool,
    /// The draft that was set aside to go browsing, so leaving the history
    /// gives it back rather than losing it.
    pub draft: String,
    /// The `Ctrl+R` reverse search, while one is up. `None` the rest of the
    /// time, which is most of it.
    ///
    /// Here rather than in [`crate::search`] as a static for the reason
    /// everything else on this struct is here: the screen is drawn from one
    /// value, so what is typed into the search and what the composer shows
    /// cannot come to disagree.
    pub search: Option<crate::search::Search>,
    /// Pictures the composer is holding, waiting for the message that carries
    /// them. Not a fact until it is sent: a screenshot attached and then
    /// deleted is a gesture, not a thing that happened.
    pub attachments: crate::attach::Attachments,
    /// The bodies of the big blocks folded into `[Pasted #N …]` markers in
    /// [`input`](Self::input), in marker order (index 0 = paste #1). The
    /// composer shows the terse marker; `expand_pastes` puts the body back at
    /// submit, so the model gets the whole paste. Screen state, cleared when the
    /// draft is sent or dropped. Shared behind an `Arc` for the same reason
    /// [`history`](Self::history) is: a frame's snapshot must not copy the
    /// pasted bodies it does not draw.
    pub pastes: Arc<Vec<String>>,
    /// The paste that was JUST folded, for the "paste it again to expand it"
    /// gesture: a second paste of the same block within a short window, with its
    /// marker still untouched at the caret, swaps the marker back for the body
    /// in place. `None` once anything else is typed.
    pub recent_folded_paste: Option<RecentFoldedPaste>,
    /// Logical frame counter. Animation phase comes from here, never from a
    /// clock read inside `render` — that would make the whole test loop
    /// non-deterministic while leaving it green.
    pub tick: u64,
    /// Click-triggered mascot playback; UI-only, never persisted as a fact.
    pub mascot_started: Option<Timestamp>,
    /// Separate from the settings panel, which can open during playback.
    pub welcome_since: Option<Timestamp>,
    /// When the panel came up with the holiday decoration on it, for the
    /// decoration's one-time animation ([`Moment::settle_festive`]).
    pub festive_since: Option<Timestamp>,
    /// The decoration asked for by name for this launch (`--festive`), to look
    /// at it out of season. It is up whatever the date and the setting say.
    pub festive_preview: Option<crate::festive::Season>,
    /// Injected wall time, for anything that needs a real interval (a
    /// countdown). Still injected: tests set it, `render` never reads a clock.
    pub now: Timestamp,
    /// Unix milliseconds, read by the host with each `now`; absent in synthetic
    /// hosts.
    pub unix_ms: Option<u64>,
    /// Local fallback for records without a committed wall-clock timestamp.
    pub turn_started: Option<Timestamp>,
    /// The current turn's committed start, retained by log replay across views.
    pub turn_started_unix_ms: Option<u64>,
    /// Current streamed generation estimate, stamped only by the live host.
    pub generation: crate::generation::Generation,
    /// When something last arrived for the turn in flight, on the same clock as
    /// [`Moment::now`]. `None` between turns.
    ///
    /// A turn's elapsed time says how long it has been going; this says how long
    /// it has been since it last did anything, which is the difference between a
    /// model that is slow and one that has gone quiet. The inter-token budget is
    /// minutes long and a stalled stream is recovered from silently, so without
    /// this the screen has nothing to distinguish the two.
    pub quiet_since: Option<Timestamp>,
    /// UI clock reading when the retries in progress began: the first one
    /// announced since the turn last showed a sign of life.
    pub provider_retry_started: Option<Timestamp>,
    /// The lead session's working directory.
    pub cwd: String,
    /// Display snapshot only. The execution policy always consults the store.
    pub project_trusted: Option<bool>,
    /// What the status row shows and in what colours (`[ui.footer]`), read
    /// from the settings rows at start and after every `/config` write.
    pub footer: crate::footer::Footer,
    /// The directory shown in the status bar for a member with its own checkout.
    pub member_cwd: Option<String>,
    /// The model the screen agent runs on, from its description — known before
    /// the first turn (which is when the folded status `model` is still empty).
    /// The footer prefers the folded model when it has one and falls back to
    /// this, so a fresh session names the real model instead of the brand. `""`
    /// until the agent has been described.
    pub model: String,
    /// The mounted model's context window, in tokens — the denominator the
    /// status row shows the used-token count against (`49.0k/512k tok`). `0` when
    /// unknown (no model, or a provider that reports none), which the row draws as
    /// a bare `49.0k tok`. Injected from the agent's description, not folded from
    /// the log: the window is the agent's, not a fact the conversation records.
    pub ctx_window: u32,
    /// How hard the agent is asked to think, from its description. `None` is no
    /// opinion — the endpoint's own default stands — which is what a session
    /// that never ran `/effort` has, and the row says nothing about it then
    /// rather than inventing a level nothing was configured with.
    ///
    /// Travels the road [`Moment::ctx_window`] does, and for the same reason:
    /// the thinking level is the agent's, not a fact the conversation records.
    pub effort: Option<atomcode_kernel::provider::ReasoningEffort>,
    /// Frame snapshot of the transcript's reasoning visibility.
    pub reasoning_open: bool,
    /// What the last fold left, as the compaction measured it: the model's view
    /// in bytes when the reading the row holds was measured, and now. A
    /// compaction is not a request, so nothing else can say the context just
    /// shrank — the status row scales its reading by this until the provider
    /// reports a fresh one.
    ///
    /// Injected from the compaction's own event rather than folded from the log:
    /// the log records the fold, not its size. Set through [`Moment::note_fold`]
    /// and dropped by [`crate::host::Host::absorb_logged`] on a request's own
    /// report — see `modules::status` for the ratio it carries.
    pub ctx_shrunk_since_reading: Option<(usize, usize)>,
    /// The agents running under this one, as the registry has them now.
    /// Empty for a screen that never delegates, which is most of them.
    pub members: Vec<MemberNow>,
    /// What the terminal can draw. Injected for the same reason as the clock:
    /// a module that read `TERM` would be right on the developer's machine and
    /// silently wrong on the user's. The surface detects once; everything above
    /// is handed the answer.
    pub caps: crate::caps::Caps,
    /// What a row by the field is saying for a moment, if anything — the tip row
    /// above it for a copy/paste hint, or the status line below it for the exit
    /// hint (see [`Notice::below`]).
    ///
    /// Here rather than in the tip module's folded state because it is exactly
    /// what this struct is for: it is true of *now* and is not a fact — nothing
    /// in the log is a tip, and copying text to the clipboard commits nothing.
    /// It carries its own expiry so the module draws it without a clock.
    pub notice: Option<Notice>,
    /// Whether Ctrl+C on an idle line has been pressed once and is one more press
    /// away from quitting. Screen state, not a fact: it is armed by that first
    /// press (which also clears the line) and disarmed by any other action, so an
    /// accidental press followed by real work never leaves the terminal a
    /// keystroke from exit. It only quits while the paired `再按 Ctrl+C 退出` hint
    /// — a `below` [`Notice`] on [`Moment::notice`] — is still up; see
    /// [`Moment::cancel_idle`] and [`Moment::exit_hint_live`].
    pub quit_armed: bool,
    /// Empty-composer Ctrl+D confirmation; independent of Ctrl+C.
    pub eof_armed: bool,
    /// When the last Escape was pressed, while a second one would still mean
    /// "open the rewind panel".
    ///
    /// Screen state and not a fact, the same as [`Moment::quit_armed`] — and a
    /// reading rather than a flag, because this gesture says nothing on screen:
    /// the person who double-taps Esc gets the panel, and the person who pressed
    /// it once and went back to work must not find a panel under their next
    /// stray press. The clock is the only thing that can tell those two apart.
    /// Any other action drops it (`plugin.rs`'s `act`); see
    /// [`Moment::escape_again`].
    pub esc_armed: Option<Timestamp>,
    /// The last prompt this session sent to the model, kept so an Escape that
    /// stops a running turn can hand it back to the composer — you interrupt,
    /// the words you sent are in the field again (caret at the end), ready to
    /// edit and resend. Only the model-bound text (not a slash command), and
    /// only restored when the field is empty at the moment of the stop, so an
    /// Escape never overwrites something you had already started typing.
    pub last_sent: Option<Arc<String>>,
    /// A prompt an Escape handed back to the composer, waiting to be taken out
    /// of the conversation too — see [`Retract`]. `None` once decided either way.
    pub retract: Option<Retract>,
    /// Whether the last turn ended because you stopped it. Drives the dim
    /// `✻ 已中断 · …` line at the conversation's foot, and is cleared the moment the next
    /// turn starts — screen state, not a fact, the same as the rest here.
    pub interrupted: bool,
    /// The clipboard as last looked at, and whether a picture there is being
    /// offered. See `crate::clip_hint` for the rules.
    pub clip: crate::clip_hint::ClipHint,
    /// The offer is up: the composer's upper rule says a picture is on the
    /// clipboard and which key takes it. Kept apart from [`clip`](Self::clip)
    /// so a frame is drawn from a flag, not from a clock.
    pub clipboard_hint: bool,
    /// A picture is being turned into text by the VL helper for a non-vision
    /// model, and the turn's first fact has not arrived yet. Drives the live
    /// line's `正在识别图片` while that recognition runs — otherwise the screen is
    /// blank for the seconds it takes. Screen state, cleared the moment the turn
    /// materialises or ends.
    pub recognizing_image: bool,
    /// When [`recognizing_image`](Self::recognizing_image) was raised, on the
    /// same injected clock as [`now`](Self::now) — so the live line can show how
    /// long recognition has been running (a picture-recognition can be slow, and
    /// a stalled one and a working one look identical without a clock). Set at
    /// start; read only while `recognizing_image` is true, so a stale value after
    /// it clears is harmless (the next start overwrites it).
    pub recognizing_since: Option<Timestamp>,
    /// A compaction's summary is being written, and the request waits on it.
    ///
    /// Only the SLOW tier announces this: a cheap fold of tool output is instant
    /// and model-free, and deliberately says nothing (`will_summarize` in the
    /// kernel). So this being `None` does not mean "nothing is folding" — it
    /// means nothing is taking long enough to watch.
    ///
    /// Set from `CompactionStarted`; cleared by any way a compaction can end
    /// (`Compacted`, `CompactionFailed`), by a stop, and by leaving the session.
    /// Read only while `Some`, so a stale value is harmless.
    ///
    /// This is the reading, not a promise about progress: the summary is written
    /// inside the kernel and reports nothing until it is done, so a figure beside
    /// it could only be a frozen leftover from the pre-compaction generation —
    /// the ticking clock is the liveness proof.
    pub compacting_since: Option<Timestamp>,
    /// The mounted cell-grid bitmaps, **as of the frame this moment was taken
    /// for**.
    ///
    /// A snapshot rather than a handle: the rasters in it are immutable, so two
    /// renders against one `Moment` see one picture — the promise `caps` and
    /// `cwd` keep, and the reason a bitmap cannot tear mid-frame.
    ///
    /// It arrives through `Moment` because it has to: `View::render` takes
    /// `&State` and a `&Viewport`, so a module cannot reach a service or a
    /// shared table of its own (`module.rs` says why at length). The host puts
    /// the frame's snapshot here and the module reads it — the same road
    /// `Moment::members` travels. See `docs/adr/0027` decision ①.
    pub rasters: crate::raster::RastersView,
    /// What the person has said while a turn was running, and the model has not
    /// been handed yet — oldest first, joined by newlines.
    ///
    /// Not in the log, and that is not an implementation detail: a message typed
    /// mid-turn is folded in at the next *round* boundary, so until then no
    /// `UserMessage` fact exists to fold. The words are in the agent's inbox and
    /// nowhere else, which is exactly what this struct is for. The front end
    /// appends on submit and clears on `AgentEvent::Accepted` — the turn's own
    /// answer, naming the send it took; see `modules::steering`.
    pub steering: String,
    /// The same words as [`steering`](Self::steering), **one entry per
    /// message** — the receipt id it was sent under, and the text as sent
    /// (`[Image #N]` markers included).
    ///
    /// The panel draws `queued` to preserve message boundaries; `steering` is
    /// the joined text used to track display changes. The id is what ties a
    /// line to the runtime's answer about it: a stop withdraws what is still
    /// waiting and answers each withdrawn send `Rejected { NotRunning }`, and
    /// only a line named by such an answer is one the model will never get. The
    /// other direction: the turn that took a line answers `Accepted` under this
    /// same id, and that is what takes it off the panel. Kept and cleared with
    /// `steering`.
    pub queued: Vec<Queued>,
    /// What the runtime holds to run after the current turn, oldest first —
    /// from every front end, not only this one (`HostEvent::QueueChanged`).
    pub runtime_queue: Vec<atomcode_host_api::QueuedMessage>,
    /// The ticket the next queued line takes: its place in the order lines
    /// were typed, which is the order they are handed back or sent again in.
    pub queued_seq: u64,
    /// Lines the runtime withdrew, oldest first, waiting for the turn to be
    /// over so they can be handed back — or, after `Ctrl+X`, sent again.
    ///
    /// Only what was withdrawn: a stop that lost the race to the turn's own
    /// end withdrew nothing, the lines went on to the model, and giving them
    /// back as well would say them twice.
    ///
    /// Oldest first by ticket, not by arrival: a fold the stop overtook (the
    /// runtime had already taken it out of the inbox) is refused after the ones
    /// still in the inbox, though it was typed before them.
    pub withdrawn: Vec<Queued>,
    /// What was last handed back to the head of the composer. Lines withdrawn
    /// after their turn ended (`/queue`, issue #1909) are each refused and
    /// handed back on their own, oldest first; the next one goes after this
    /// rather than ahead of it, so they keep the order they were queued in.
    pub handed_back_head: String,
    /// The stop in progress was `Ctrl+X`: what it withdraws goes out again,
    /// each as its own message, rather than back to the composer. `esc` and
    /// `ctrl-c` set it false, and the stop's settling clears it whether or not
    /// anything was withdrawn — so it never outlives the stop that set it and
    /// turns a later, internal cancel into a resend.
    pub resend_withdrawn: bool,
    /// A stop was asked for and its turn has not settled yet: the lines queued
    /// behind it are on their way back (withdrawn, then settled), not on their
    /// way to the model. What a switch of view must not drop.
    pub stopping: bool,
    /// Receipts of lines already handed back while the refusal that names them
    /// was still to come — the view they were queued in was left mid-stop.
    /// The refusal, when it arrives, is expected rather than news.
    pub handed_back: std::collections::BTreeSet<String>,
    /// The lead's turn has started on this screen and not yet ended, by its
    /// turn events. While it has, its end is still coming and is where a stop
    /// settles; the agent's status going idle is not.
    pub turn_open: bool,
    /// Last terminal outcome of the displayed conversation; cleared at its next turn.
    pub last_turn_stop: Option<atomcode_kernel::event::StopReason>,
    /// The kernel acknowledged cancellation; runtime persistence has not yet
    /// reported its terminal. An idle kernel status cannot close this gap.
    pub cancellation_pending: bool,
    /// 人自己跑过的 `!` 命令与它们的输出,等着跟下一条消息一起给模型。
    ///
    /// 攒着而不是当场发:跑一条 `!git status` 不是在对模型说话,不该因此开
    /// 一个回合。但接下来那句「按上面那个报错改一下」指的就是它 —— 模型没
    /// 见过的话,那句话就是空的。
    pub pending_context: Vec<String>,
    /// The question on screen, if one is waiting, and which of its answers is
    /// pointed at.
    ///
    /// Here for the reason [`Moment::steering`] is: a question is not a fact
    /// until it is answered — the log records the answer, not the asking — and
    /// a module that folded "is a question waiting?" from facts would be folding
    /// something that is not in them. See `modules::ask`.
    pub asking: Option<Ask>,
    /// A tool approval rendered in the stream when the panel row is absent.
    pub(crate) fallback_approval: Option<Ask>,
    /// The password a running process is blocked on, if one is being asked for:
    /// the asking program's own words, and how many characters have been typed.
    ///
    /// **Never the characters.** This struct is cloned once a frame and read by
    /// anything that draws, so a password in it would be a copy of the password
    /// per frame; the buffer stays in [`crate::secret::Secrets`], which the host
    /// mirrors from. Here for the reason [`Moment::asking`] is — a password is
    /// not a fact, the log records nothing about it, and a module may not reach
    /// a service to ask.
    ///
    /// While it is `Some` the composer draws it in place of the draft, and the
    /// draft is left alone: see [`crate::modules::input`].
    pub secret: Option<crate::secret::Asking>,
    /// What the session is doing on its own, as the host last said.
    ///
    /// Pushed, not polled: the host announces it when a round lands, so a line
    /// that draws from this moves on its own. Here rather than folded from the
    /// log for the reason [`Moment::asking`] is — a goal's round counter is not
    /// a fact about the conversation, it is the state of something running
    /// beside it. `None` is "not driving itself".
    pub autonomy: Option<atomcode_host_api::Running>,
    /// Latest runtime samples and local receipt times, retained per session so
    /// changing views cannot overwrite another session's cumulative clock.
    pub autonomy_samples:
        std::collections::HashMap<String, (atomcode_host_api::Running, Timestamp)>,
    /// The allowance window nearest its limit, as of the last check.
    ///
    /// Polled rather than pushed, and that is forced: an allowance moves on the
    /// account's clock, not on anything this session does, so there is nothing
    /// to subscribe to. The check fires after a turn ends, and on the idle
    /// beat while a badge is actually on the row, held to no more often than
    /// [`crate::plugin::ALLOWANCE_EVERY`] — a question asked on the account
    /// costs a round trip. The throttle is reset — the next ask fires at
    /// once — by the model/_provider switch (`AgentEvent::Described`'s
    /// refresh: the cached figure is dropped as no longer about this
    /// provider), and one immediate recheck is allowed while the row's 100%
    /// badge signals an early reset.
    ///
    /// Kept whatever the figure is, so the decision about *when it is worth
    /// saying* stays in the drawing, where it can be judged without a network
    /// (`crate::modules::status`). `None` is "never got an answer" — a host
    /// that meters nothing, or a check that has not happened yet.
    pub allowance: Option<Allowance>,
    /// Every window the same answer reported, in the host's order — what the
    /// status row's `quota` field lists. Empty for the same reasons
    /// [`Moment::allowance`] is `None`.
    pub quota: Vec<Allowance>,
    /// How much this session may do without asking, as the host last said.
    ///
    /// Here for the reason [`Moment::autonomy`] is: an execution mode is not a
    /// fact about the conversation — the log records what happened, and a run
    /// under one mode looks the same as a run under another — so a module could
    /// not fold it and might not reach a service. The screen asks once when it
    /// connects (`HostCommand::Mode`) and follows `HostEvent::ModeChanged` from
    /// then on.
    ///
    /// `None` is **"the host has not said"**, and it is a different state from
    /// any mode: a host whose tree governs no execution mode has none to report,
    /// and a front end that drew `ask` for it would be reporting a policy
    /// nobody configured. `Some(Mode::Ask)` is the other thing — a host that
    /// said the session really is asking.
    pub mode: Option<atomcode_host_api::Mode>,
    /// The session this screen follows: the lead, when there is a team.
    pub lead: String,
    /// The session on screen — the lead, or one of its members the person
    /// switched to (`docs/adr/0023` §3). Everything drawn is this one's.
    pub viewing: String,
    /// Bumped whenever what is on screen becomes something else: every switch
    /// (`Host::switch_view`, under the same lock that clears the view) and every
    /// turn opening. An async answer about what was on screen carries the
    /// reading from then and lands only if it still matches — `viewing` alone
    /// cannot say, since a switch clears the old view before it learns the new
    /// session's id, and a next turn in the same view keeps it.
    pub screen_epoch: u64,
    /// Navigation back to the conversation that opened this background
    /// session through the team strip. This is deliberately presentation
    /// state: both conversations remain ordinary top-level sessions and the
    /// actual switch in either direction still goes through `/resume`.
    pub team_return: Option<TeamReturn>,
    /// The turns an undo, a rewind or an interruption took back
    /// (`docs/adr/0024` §17). What they said stays on screen — the stream is not
    /// reversible — drawn as one dim line each.
    pub undone: std::collections::BTreeSet<u64>,
    /// The team panel's pointed-at row: which row the arrows are on while the
    /// panel has the keyboard, and which row the pointer is over regardless.
    ///
    /// An index into `modules::team::targets`. Pointing at a row is what a
    /// pointer does merely by being there, so this is **not** the keyboard: an
    /// ordinary move of the mouse across a panel that is always on screen would
    /// then take the composer's keys away, and the person would be typing into
    /// nothing. Who has the keyboard is [`Moment::team_keyboard`].
    pub team_cursor: Option<usize>,
    /// Whether the team panel has the keyboard (`docs/adr/0023` §3).
    ///
    /// Its own field rather than "there is a cursor", because only one thing
    /// hands the panel the keys — `Tab`, pressed on purpose. The pointer lights
    /// a row and stops there; a stored fact (a question waiting, below) can take
    /// the keyboard without being asked for, but a mouse move is not that.
    pub team_keyboard: bool,
    /// Local disclosure state; folding keeps the team header and hides member rows.
    pub team_collapsed: bool,
    /// Local disclosure state for the task panel; plans start compact.
    pub todo_expanded: bool,
    pub todo_offset: usize,
    /// The settings, **as of the frame this moment was taken for**.
    ///
    /// A snapshot rather than a handle, for the reason [`Moment::rasters`] is
    /// one: `View::render` takes `&State` and a `&Viewport` and may not reach a
    /// service, so data a module did not fold from a fact has to arrive through
    /// here. Settings are not facts — nothing in the log records them — so this
    /// is the only road they can travel. See `crate::settings`.
    pub settings: crate::settings::SettingsView,
    /// The settings panel, while it is up: what is typed in its search box, the
    /// row the arrows are on, and the edit in progress.
    ///
    /// Here rather than in the module's folded state for the reason
    /// [`Moment::asking`] is: the panel is not a fact in the log, it is what
    /// *this screen* is doing right now, and a module can neither hold it nor be
    /// reached from outside to be told about it. `None` is a panel that is not
    /// up — the open flag and the state in one field, so a panel that is drawn
    /// and a panel that takes keys cannot disagree.
    pub settings_panel: Option<crate::settings::Panel>,
    /// The providers, as the launcher last read them.
    ///
    /// Here for the reason [`Moment::settings`] is: a provider is not a fact in
    /// the log — nothing about a configuration file is — and `View::render` may
    /// not reach a service, so this is the only road the list can travel. See
    /// `crate::providers`.
    pub providers: crate::providers::ProvidersView,
    /// The providers panel, while it is up: which list, what is typed in its
    /// search box, the row the arrows are on, and the form in progress.
    ///
    /// **Never the API key being typed into that form.** The panel carries how
    /// many characters there are; the characters are the host's, for the reason
    /// [`Moment::secret`] gives — this struct is cloned once a frame and every
    /// module can read it.
    pub providers_panel: Option<crate::providers::Panel>,
    /// The plugins and marketplaces, as the launcher last read them.
    ///
    /// Here for the reason [`Moment::providers`] is: what is on disk under
    /// `plugins/` is not a fact in the log, and `View::render` may not read a
    /// file — so the list travels this road or none. See `crate::plugins`.
    pub plugins: crate::plugins::PluginsView,
    /// The plugins panel, while it is up: which page, what is typed in its
    /// search box, the row the arrows are on, the form in progress, and the job
    /// that is still running out there.
    pub plugins_panel: Option<crate::plugins::Panel>,
    /// The tool catalog, as the host last answered it.
    ///
    /// Here for the same reason the two above are: what the model can call is a
    /// fact of the running tree, not of the log, and `View::render` may not ask
    /// the tree anything — so it travels this road or none. See `crate::tools`.
    pub tools: crate::tools::ToolsView,
    /// The tools panel, while it is up: what is typed in its search box, the
    /// row the arrows are on, what it has to say about the last key, and the
    /// switch that is still on its way there and back.
    pub tools_panel: Option<crate::tools::Panel>,
    /// The turns this session can go back to, as the host last answered it.
    ///
    /// Here for the same reason the four above are: which turns can be rewound
    /// is a fact of the running tree (and of a workspace checkpoint on disk),
    /// not of the log, and `View::render` may not ask the tree anything — so it
    /// travels this road or none. See `crate::rewind`.
    pub rewind: crate::rewind::RewindView,
    /// The rewind panel, while it is up: which turn the arrows are on, which
    /// step it is at, and the rewind that is still on its way there and back.
    pub rewind_panel: Option<crate::rewind::Panel>,
    /// The MCP servers this tree has, as the host last answered it.
    ///
    /// Here for the reason [`Moment::tools`] is: which servers exist, and whether
    /// this project is trusted, is a fact of the running tree — not of the log —
    /// and `View::render` may not ask the tree anything, so it travels this road
    /// or none. See `crate::mcp`.
    pub mcp: crate::mcp::McpView,
    /// The MCP panel, while it is up: which of the two levels it is at, which
    /// server or action the arrows are on, what it has to say about the last key,
    /// and the action that is still on its way there and back.
    pub mcp_panel: Option<crate::mcp::Panel>,
    /// The sessions that can be resumed, as the host last answered `/resume`.
    /// Here for the same reason `rewind` is: which sessions exist is a fact of
    /// the on-disk catalog, not of the log, and `View::render` may not read it —
    /// so it travels this road (filled by the `/resume` command's own trip). See
    /// `crate::resume`.
    pub resume: crate::resume::ResumeView,
    /// The resume panel, while it is up: which session row the arrows are on and
    /// what is typed in its search box.
    pub resume_panel: Option<crate::resume::Panel>,
    /// 选中会话的预览。预览请求等待或读取时，内容为空。
    pub resume_preview: Option<crate::resume::Preview>,
    /// 从后台提上来的那条问询：哪个会话问的，以及它在 `Asks` 里的 id。
    ///
    /// `Some((session, None))` 是**正在取**（事实还在路上），`Some((session, Some((ask,
    /// request))))` 是已经在屏幕上：`ask` 是它在 `Asks` 里的 id，`request` 是那个后台
    /// 会话自己那个请求的 id。两件事共用一条状态，就没有「在屏幕上但不知道是哪一条」
    /// 的中间态。
    pub bg_asked: Option<(String, Option<(u64, atomcode_kernel::event::RequestId)>)>,
    /// 最近一条在这块屏幕上答掉的后台问询：哪个会话、它那个请求的 id。
    ///
    /// 答案送出去到那个会话真的收到之间有一段路；这段路上再取一次，宿主报回来的还是
    /// 同一个请求。认得出它，才不会把刚答过的问题再摆一次（`Host::bg_question_answered`）。
    pub bg_answered: Option<(String, atomcode_kernel::event::RequestId)>,
    /// 那条答过的已经为「答案还在路上」再取过一次了：只取这一次，不对着一个迟迟不走
    /// 的请求一直取下去。每次记下新的 `bg_answered` 时放回 `false`。
    pub bg_answered_repulled: bool,
    /// 取的路上有一次列表变化被 `bg_question_wanted` 挡掉了（正在取，不要第二次）。
    /// 这一趟没提上来就得替它再取一次，否则那次变化就丢了。
    pub bg_repull: bool,
    /// 鼠标交还给终端了(ctrl+g,或 `[ui] mouse = false`)。状态行为它常挂一个
    /// 标记:这时滚轮会被终端转成方向键,滚动要用 pgup/pgdn —— 滚轮出怪事时,
    /// 原因得就在眼前,而不是在很久以前滚上去的那一句提示里。
    pub mouse_handed_back: bool,
    /// A frozen goal end held until its lead's view is back on screen.
    /// It must not be written into a member's conversation.
    pub held_goal_end: Option<HeldGoalEnd>,
    /// 开屏时问到的「现在发不出回合」的原因(没有可用 provider、登录过期……),
    /// 输入框上方显示恢复提示，模型可用时清空。
    pub unready: Option<String>,
    pub(crate) model_setup_required: bool,
    /// 有更新的版本时状态行那一句(启动器给的原话,`None` 是没有或没问到)。
    pub update: Option<String>,
    /// The installation changed while this process stayed alive. Shown above the
    /// composer, independently of the remote-version nudge on the status row.
    pub restart_hint: Option<String>,
    /// 底部那张单子(`/agents`、`/cd`、`/diff`、`/view`),`None` 是没升着。
    pub sheet: Option<crate::sheet::Sheet>,
    /// 一个多步的流程(引导、配对的向导),这一帧画出来的样子。宿主合成每一帧时
    /// 从开着的那个 overlay 画进来(`Host::compose`),`crate::modules::flow` 把它
    /// 画在底下 —— 和别的面板一样占住输入框的位置,而不是盖在对话上的一个框。
    pub flow: Option<crate::overlay::Shown>,
    /// The sessions kept running in the background, as the host last pushed
    /// them (`HostEvent::BackgroundChanged`). A fact of the host's, not of the
    /// log, so it travels this road — see `crate::bg`.
    pub bg: crate::bg::BgView,
    /// The background panel, while it is up.
    pub bg_panel: Option<crate::bg::Panel>,
    /// Quitting was asked about and the person said yes: background sessions
    /// still running are to be stopped, and the next quit goes through.
    pub bg_quit_confirmed: bool,
    /// The "N background sessions are still running" question is up.
    pub bg_quit_asking: bool,
    /// What the Usage page draws, as the host last answered it.
    ///
    /// Asked for rather than pushed: an allowance window changes on the
    /// server's clock, not on anything this screen does, so it is fetched when
    /// the page is opened, when somebody moves onto it, and again at the end of
    /// a turn while it is the page on screen (`Tui::refresh_usage_if_visible`)
    /// — the figures on it are what a turn just spent. `None` is "not asked
    /// yet" and draws as such — an empty list means the host does not meter,
    /// which is a different thing and says so.
    pub usage: Option<crate::settings::UsagePage>,
    /// What the Status page draws. `None` until the host has answered — which
    /// the page says, rather than drawing an empty form.
    pub status: Option<crate::settings::StatusPage>,
}

/// A question on screen: which page and row are lit, and what has been ticked
/// and typed so far.
///
/// The cursor lives here rather than in the module's folded state because the
/// highlight has exactly one owner: the row the up/down arrows are on and the
/// row the pointer is over are the same row. Kept in two places, a panel ends
/// up pointing at two rows at once — and the row a click would take has to be
/// the row that is lit, or the light is a lie. What the keys do to it is
/// [`crate::ask`]'s, where the answers are made.
pub use crate::ask::Sheet as Ask;

impl Moment {
    /// Whether a panel that takes the keys before a waiting question is up — the
    /// ones `plugin.rs` dispatches to ahead of it. The background panel is not:
    /// it hands the keys over when a question comes.
    pub(crate) fn panel_has_the_keys(&self) -> bool {
        self.settings_panel.is_some()
            || self.providers_panel.is_some()
            || self.plugins_panel.is_some()
            || self.tools_panel.is_some()
            || self.mcp_panel.is_some()
            || self.rewind_panel.is_some()
            || self.resume_panel.is_some()
            || self.sheet.is_some()
    }

    /// Record that the model's view shrank, as a compaction measured it.
    ///
    /// One decision can arrive as several of these — the in-place rewrites, then
    /// the cut — and each reports its own step (`handle.rs::project_at` measures
    /// what the log said at that fact), so the base is kept and only the size
    /// moves. The ratio left behind is the whole decision's rather than its last
    /// step's, which is the ratio the runtime keeps as it walks the same events.
    pub fn note_fold(&mut self, bytes_before: usize, bytes_after: usize) {
        let base = self
            .ctx_shrunk_since_reading
            .map_or(bytes_before, |(base, _)| base);
        self.ctx_shrunk_since_reading = (bytes_after < base).then_some((base, bytes_after));
    }
    pub fn working(mut self) -> Self {
        self.activity = Activity::Working;
        self
    }
    pub fn typing(mut self, text: impl Into<String>) -> Self {
        self.input = text.into();
        self.caret = self.input.len();
        self
    }
    /// A password being asked for, with `typed` characters in it. What the host
    /// mirrors from [`crate::secret::Secrets`] — the words and a count, never
    /// the characters — so a test draws the same field a `sudo` produces.
    pub fn asking_password(mut self, prompt: impl Into<String>, typed: usize) -> Self {
        self.secret = Some(crate::secret::Asking {
            prompt: prompt.into(),
            typed,
        });
        self
    }
    /// Current work owned by the lead, without duplicating registry state.
    pub fn working_members(&self) -> usize {
        if self.viewing != self.lead {
            return 0;
        }
        self.members
            .iter()
            .filter(|member| !member.gone && member.activity == Activity::Working)
            .count()
    }

    /// Set who is running under this agent.
    pub fn with_members(mut self, members: Vec<MemberNow>) -> Self {
        self.members = members;
        self
    }
    /// Set the session this screen follows. Separate from [`Moment::viewing`],
    /// which is which of them is drawn: a team panel has a lead whether or not
    /// the lead is the one on screen.
    pub fn with_lead(mut self, lead: impl Into<String>) -> Self {
        self.lead = lead.into();
        self
    }
    pub fn at_tick(mut self, tick: u64) -> Self {
        self.tick = tick;
        self
    }
    /// Say something for a moment, at `now`. The same call the host makes, so a
    /// test exercises the real expiry rather than one it wrote itself.
    pub fn with_notice(mut self, text: impl Into<String>, refused: bool, now: Timestamp) -> Self {
        self.now = now;
        self.notice = Some(Notice::for_ms(text, refused, now, NOTICE_MS));
        self
    }

    /// Whether the `再按 Ctrl+C 退出` hint is on screen right now — a below-the-box
    /// notice that has not yet expired. The status line reads this to know whether
    /// to give its row to the hint, and [`cancel_idle`](Self::cancel_idle) reads
    /// it to know whether a second press is the one that quits.
    pub fn exit_hint_live(&self) -> bool {
        self.notice
            .as_ref()
            .is_some_and(|n| n.below && n.is_live(self.now))
    }

    /// What this session is doing, as the light the window title carries.
    ///
    /// Folded from the fields that already say what a turn is doing, rather than
    /// from a counter of its own: a second "is this busy" that can disagree with
    /// the live line is worse than no light at all.
    ///
    /// **A question outranks a turn.** They can both be true — the model asked
    /// and is waiting — and the one worth a red dot is the one a person can do
    /// something about. What is here is what a *module* can see of that: the
    /// question on screen and the password being typed. The ask queue itself is
    /// [`crate::host::Host`]'s, and a question that has not been drawn yet is
    /// folded in by [`crate::host::Host::light`], which is the one the title
    /// uses.
    pub fn light(&self) -> crate::text::Light {
        use crate::text::Light;
        if self.asking.is_some() || self.secret.is_some() {
            return Light::Waiting;
        }
        // `Stopping` is a turn still in flight — the flag it is landing. Busy,
        // so the dot does not go quiet while the thing it is stopping is still
        // running.
        if self.turn_in_flight() {
            return Light::Busy;
        }
        let goal_paused = self.viewing == self.lead
            && self.autonomy.as_ref().is_some_and(|running| {
                running.kind == "goal" && running.paused.is_some() && !running.recovering
            });
        if goal_paused
            || self.last_turn_stop.is_some_and(|reason| {
                !matches!(
                    reason,
                    atomcode_kernel::event::StopReason::Stopped
                        | atomcode_kernel::event::StopReason::Cancelled
                )
            })
        {
            Light::Failed
        } else {
            Light::Idle
        }
    }

    /// Whether this screen is allowed to put a light in the window title.
    ///
    /// **One gate, and it is the person's.** An earlier draft also required
    /// `caps.unicode`, on the reasoning that a dot a terminal draws as a tofu
    /// box is worse than no dot. That was the wrong bit: `Caps::unicode`
    /// answers "can this terminal draw *decorative* Unicode" — box drawing,
    /// `✓`, `▸` — which is a question about the cell grid. A title is not
    /// drawn on the grid at all; the tab bar and the window manager draw it,
    /// and whether *they* have an emoji font is something this program is
    /// never told.
    ///
    /// Warp is where that conflation showed: it sets `TERM=dumb` for its shell
    /// integration, so `Caps::detect` reads the terminal as ASCII — while the
    /// very same terminal draws `┏━┓` panels and renders the dot perfectly.
    /// The light was configured on and silently withheld.
    ///
    /// The escape hatch for a tab bar that really does show tofu is the
    /// setting itself, which is what it is documented for.
    pub fn status_dot_on(&self) -> bool {
        self.settings
            .rows()
            .iter()
            .find(|row| row.id == crate::settings::STATUS_DOT)
            .is_none_or(|row| row.value == "true")
    }

    /// Whether a turn the person was away from, or that ran long, is followed
    /// by a `※ recap:` line (`ui.recap`). On for no row at all, on the terms
    /// [`Moment::status_dot_on`] keeps.
    pub fn recap_on(&self) -> bool {
        self.settings
            .rows()
            .iter()
            .find(|row| row.id == crate::settings::RECAP)
            .is_none_or(|row| row.value == "true")
    }

    /// The holiday decoration in force now (`crate::festive`): its dates, unless
    /// `ui.festive` is off. A host with no wall clock has none. One asked for by
    /// name ([`Moment::festive_preview`]) wins over both.
    pub fn season(&self) -> Option<crate::festive::Season> {
        if self.festive_preview.is_some() {
            return self.festive_preview;
        }
        let on = self
            .settings
            .rows()
            .iter()
            .find(|row| row.id == crate::settings::FESTIVE)
            .is_none_or(|row| row.value == "true");
        crate::festive::season_at(self.unix_ms.filter(|_| on)?)
    }

    /// Stop welcome playback at the first turn, including replayed history.
    pub fn next_welcome_frame(&self) -> Option<std::time::Duration> {
        let since = self.welcome_since?;
        if self.turn_in_flight() || self.turn_started.is_some() || self.last_turn_stop.is_some() {
            return None;
        }
        crate::festive::welcome_frame(self.season()?, self.now.0.saturating_sub(since.0)).1
    }

    /// Start the panel's decoration when a page that has one comes up, and forget
    /// it when the panel leaves those pages. Read off what is on screen, once a
    /// frame, so every way onto a page is covered without being named.
    pub fn settle_festive(&mut self) {
        if self.next_welcome_frame().is_none() {
            self.welcome_since = None;
        }
        let up = self
            .settings_panel
            .as_ref()
            .is_some_and(|panel| panel.tab.festive())
            && self.season().is_some();
        self.festive_since = up.then(|| self.festive_since.unwrap_or(self.now));
    }

    /// Whether plain Tab cycles the execution mode, rather than reserving itself
    /// for the completion menu (`ui.mode_switch_key = "tab"`).
    ///
    /// `false` for no row at all, on the same terms [`Moment::status_dot_on`]
    /// keeps: a launcher with no settings port gets this build's default, which
    /// is `shift_tab` — the chord every terminal but the phone can send.
    pub fn mode_switch_on_tab(&self) -> bool {
        self.settings
            .rows()
            .iter()
            .find(|row| row.id == crate::settings::MODE_SWITCH_KEY)
            .is_some_and(|row| row.value == "tab")
    }

    /// The light for the window title: what is happening, or `None` when the
    /// person or the terminal has said not to show one.
    pub fn status_dot(&self) -> Option<crate::text::Light> {
        self.status_dot_on().then(|| self.light())
    }

    /// End a pending two-press exit: drop the latch and, with it, the hint below
    /// the box. Called for every action other than a repeat Cancel, so an
    /// accidental first press followed by real work never leaves the terminal one
    /// keystroke from exit — and never leaves the hint up while the work goes on.
    /// A copy/paste notice (`below == false`) is left where it is.
    pub fn disarm_quit(&mut self) {
        self.quit_armed = false;
        self.eof_armed = false;
        if self.notice.as_ref().is_some_and(|n| n.below) {
            self.notice = None;
        }
    }

    /// Arm the double-tap: one Escape has been dealt with, and a second one
    /// within [`ESC_AGAIN_MS`] opens the rewind panel.
    pub fn arm_escape(&mut self) {
        self.esc_armed = Some(self.now);
    }

    /// Drop it. Called for every action other than an Escape, so a press
    /// followed by real work never leaves the next Escape opening a panel
    /// nobody asked for.
    pub fn disarm_escape(&mut self) {
        self.esc_armed = None;
    }

    /// Whether this Escape is the second of a double-tap — the one that pulls
    /// the rewind panel up.
    ///
    /// Read against the injected clock, never `Instant::now()` (`docs/adr/0008`):
    /// the reading is whatever the frame before this press was painted from,
    /// which is exactly the resolution a gesture made of two presses needs.
    pub fn escape_again(&self) -> bool {
        self.esc_armed
            .is_some_and(|at| self.now.as_millis().saturating_sub(at.as_millis()) <= ESC_AGAIN_MS)
    }

    /// Whether a turn is running right now — the question Escape, Ctrl+C and a
    /// steering Submit all ask before they act. `activity` alone is not the whole
    /// answer: a turn that has just started reads `Idle` until its first fact
    /// raises the working line (see `Host::arm_working`), and in that window a
    /// turn is very much in flight. `pending_working` closes that gap, so a stop
    /// gesture the instant after a send still stops.
    /// The rest of an earlier line that starts with what is typed, as drawn
    /// dim after the caret and taken by → or Tab. `None` while it is held back after a
    /// deletion ([`Moment::completion_held`]). The one question both the
    /// drawing and the key ask, so the key never takes a completion nobody can
    /// see.
    pub fn completion(&self) -> Option<&str> {
        if self.completion_held {
            return None;
        }
        crate::text::ghost(
            &self.input,
            self.history.as_slice(),
            self.history_at.is_some(),
        )
    }

    /// Read a session's cumulative goal clock from its last runtime sample.
    /// Used both by the live row and to freeze the goal's ending caption.
    pub fn goal_elapsed_ms(&self, session: &str) -> Option<u64> {
        let (running, since) = self.autonomy_samples.get(session)?;
        if running.kind != "goal" || (running.paused.is_some() && !running.recovering) {
            return None;
        }
        Some(
            running
                .elapsed_secs
                .saturating_mul(1_000)
                .saturating_add(self.now.as_millis().saturating_sub(since.as_millis())),
        )
    }

    pub fn goal_recovering(&self) -> bool {
        self.viewing == self.lead
            && self
                .autonomy
                .as_ref()
                .is_some_and(|running| running.kind == "goal" && running.recovering)
    }

    /// The goal is being judged right now: between turns, with a request out.
    /// Waiting to try again, or for quota, is not — nothing runs then, and the
    /// tip row counts it down.
    pub fn goal_evaluating(&self) -> bool {
        self.goal_recovering()
            && self.autonomy.as_ref().is_some_and(|running| {
                running.goal_stage == Some(atomcode_host_api::GoalStage::Evaluating)
                    && !running.waiting_for_quota
                    && running.retry_in_secs.unwrap_or(0) == 0
            })
    }

    pub fn turn_in_flight(&self) -> bool {
        self.activity != Activity::Idle || self.pending_working || self.goal_recovering()
    }

    /// Put this project's older history in front of what this session has said,
    /// and move everything that points into the list by as much. `true` when
    /// anything was actually added.
    ///
    /// `older` is oldest-first, the same order [`history`](Self::history) is in.
    /// Lines already present are dropped rather than duplicated: this session's
    /// own lines are in the project's logs too, and a history that showed the
    /// last thing twice would make Up feel broken.
    ///
    /// **One method rather than three statements at the call site**, and that is
    /// the whole point of it: the list grows at the *front*, so every index into
    /// it is wrong afterwards — the browsing position and the search's hit both.
    /// Two of those were once two lines next to each other, which is a shape
    /// where adding a third index means remembering to come back here. Nobody
    /// remembers. Now the arithmetic and the indices live together and a
    /// judgement can hold them to it.
    pub fn history_grew_older(&mut self, older: Vec<String>) -> bool {
        let already: std::collections::HashSet<&String> = self.history.iter().collect();
        let mut older: Vec<String> = older
            .into_iter()
            .filter(|line| !already.contains(line))
            .collect();
        if older.is_empty() {
            return false;
        }
        let grew = older.len();
        if let Some(at) = self.history_at.as_mut() {
            *at += grew;
        }
        if let Some(search) = self.search.as_mut() {
            search.shift_by(grew);
        }
        older.append(Arc::make_mut(&mut self.history));
        self.history = Arc::new(older);
        true
    }

    /// Insert a pasted block at the caret. A block past the fold threshold
    /// ([`PASTE_FOLD_LINES`]/[`PASTE_FOLD_CHARS`]) folds into a `[Pasted #N …]`
    /// marker — the body kept in [`pastes`](Self::pastes), the composer left
    /// terse — while a *second* paste of the same block, its marker untouched at
    /// the caret and within [`DOUBLE_PASTE_EXPAND_MS`], expands it in place
    /// instead. A small paste goes in raw.
    ///
    /// A complete short single line ending in one newline (`"abc\n"`,
    /// `"/quit\n"`, up to [`crate::surface::SINGLE_LINE_ENTER_MAX_CHARS`]
    /// non-newline characters) lands **without** that trailing newline, so a
    /// pasted `"/quit\n"` keeps its completion menu and a committed IME
    /// candidate (`"好\n"`, `"你好\n"`) lands as clean text. Over the cap, a
    /// lone `"\n"`, and `insert_paste_continuation` chunks keep theirs:
    /// stripping there would glue a slow link's next line onto this one, or
    /// lose a newline a capped paste needs back.
    ///
    /// `now` is threaded in (not read from a clock) so the double-paste window
    /// stays testable, the same as everything else that needs the wall time.
    pub fn insert_paste(&mut self, text: &str, now: Timestamp) {
        self.insert_paste_inner(text, now, false);
    }

    /// Insert a continuation chunk of a paste split at [`crate::surface::BURST_CAP`].
    /// Unlike [`Self::insert_paste`], this chunk is explicitly marked as a
    /// continuation, so a trailing newline on a single-line or lone-`\n` tail
    /// is never stripped regardless of clock source or frame delay between chunks.
    pub(crate) fn insert_paste_continuation(&mut self, text: &str, now: Timestamp) {
        self.insert_paste_inner(text, now, true);
    }

    fn insert_paste_inner(&mut self, text: &str, now: Timestamp, continued: bool) {
        let mut text = normalize_newlines(text);
        let line_count = text.lines().count().max(1);
        // Only strip a trailing newline on a complete, standalone single-line
        // paste: not an explicit continuation chunk of a >BURST_CAP paste, not a
        // lone "\n" whose preservation avoids silent data loss, and only within
        // the length cap `crate::surface::is_paste_burst` uses — a line long
        // enough that slow delivery kept it a paste over there must keep its
        // newline here too, or the next chunk's line is glued onto this one.
        // The cap alone already excludes a chunk at BURST_CAP (8192 chars), and
        // the scans sit behind the cheap guards so only a strip candidate pays.
        // The count stops one past the cap: a megabyte single line must not
        // pay a full scan just to learn it is over the limit.
        if !continued
            && line_count <= 1
            && text.ends_with('\n')
            && text != "\n"
            && text
                .chars()
                .filter(|c| *c != '\n')
                .take(crate::surface::SINGLE_LINE_ENTER_MAX_CHARS + 1)
                .count()
                <= crate::surface::SINGLE_LINE_ENTER_MAX_CHARS
        {
            text.pop();
        }
        if text.is_empty() {
            self.recent_folded_paste = None;
            return;
        }
        // A continuation chunk of a split >BURST_CAP paste is never a second
        // "paste again to expand" gesture: running expand on a continuation chunk
        // would replace the previous chunk's marker and silently discard this chunk.
        if !continued && self.expand_recent_folded_paste(&text, now) {
            return;
        }
        self.recent_folded_paste = None;
        let char_count = text.chars().count();
        let at = crate::text::snap(&self.input, self.caret);
        if line_count >= PASTE_FOLD_LINES || char_count >= PASTE_FOLD_CHARS {
            let id = self.pastes.len() + 1;
            // A single long line uses `{N} chars`; `+1 lines` would misdescribe a
            // 600-char URL. Multi-line uses `+{M} lines`, what a code block reads as.
            let placeholder = if line_count <= 1 {
                format!("[Pasted #{id} {char_count} chars]")
            } else {
                format!("[Pasted #{id} +{line_count} lines]")
            };
            Arc::make_mut(&mut self.pastes).push(text);
            self.input.insert_str(at, &placeholder);
            self.caret = at + placeholder.len();
            self.recent_folded_paste = Some(RecentFoldedPaste {
                id,
                start: at,
                placeholder,
                at: now,
            });
        } else {
            self.input.insert_str(at, &text);
            self.caret = at + text.len();
        }
    }

    /// Attach `image` and drop its `[Image #N]` marker in at the caret. The
    /// marker is part of the sentence, so it lands where the caret is rather than
    /// appended, and a space is added before it when the caret sits on a word.
    ///
    /// The one place a picture joins the composer — a clipboard chord and a
    /// pasted image-file path both come through here, so numbering and caret
    /// handling can never drift between them.
    pub fn insert_image(&mut self, image: atomcode_kernel::message::ImageContent) {
        let label = self.attachments.add(image);
        let at = crate::text::snap(&self.input, self.caret);
        #[allow(clippy::string_slice, reason = "`at` comes from `snap`")]
        let head = &self.input[..at];
        let gap = if !head.is_empty() && !head.ends_with(char::is_whitespace) {
            " "
        } else {
            ""
        };
        let inserted = format!("{gap}{label}");
        self.input.insert_str(at, &inserted);
        self.caret = at + inserted.len();
    }

    /// The "paste again to expand it" gesture: a second paste of the block that
    /// was just folded, its marker still whole at the caret and within the
    /// window, swaps the marker back for the body. `true` when it did.
    fn expand_recent_folded_paste(&mut self, incoming: &str, now: Timestamp) -> bool {
        let Some(recent) = self.recent_folded_paste.clone() else {
            return false;
        };
        let within =
            now.as_millis().saturating_sub(recent.at.as_millis()) <= DOUBLE_PASTE_EXPAND_MS;
        let end = recent.start + recent.placeholder.len();
        let untouched = self.caret == end
            && self
                .input
                .get(recent.start..end)
                .is_some_and(|current| current == recent.placeholder);
        // Only the newest paste can un-fold this way, and only if its body is
        // exactly what came in again — an edited registry or a different block
        // is a fresh paste, not an expansion.
        let backing = recent.id == self.pastes.len()
            && self
                .pastes
                .get(recent.id.saturating_sub(1))
                .is_some_and(|body| body == incoming);
        if !within || !untouched || !backing {
            return false;
        }
        self.input.replace_range(recent.start..end, incoming);
        self.caret = recent.start + incoming.len();
        Arc::make_mut(&mut self.pastes).pop();
        self.recent_folded_paste = None;
        self.history_at = None;
        true
    }

    /// The offer of a picture on the clipboard, naming the key that takes it
    /// *here* — which the shield knows and this does not (`Caps::paste_image`).
    /// `None` while there is no offer.
    ///
    /// The words live with the flag that raises them, so the row that draws the
    /// offer does not have to know what raises it: it is the tip row's line, the
    /// same one a notice rides, one row above the composer.
    pub fn clipboard_caption(&self) -> Option<String> {
        if !self.clipboard_hint || self.secret.is_some() {
            return None;
        }
        Some(
            t(match self.caps.paste_image {
                crate::caps::PasteImage::CtrlV => Msg::InputClipboardImage,
                crate::caps::PasteImage::Mac => Msg::InputClipboardImageMac,
                crate::caps::PasteImage::CtrlAltVOrCommand => Msg::InputClipboardImageAltOrCommand,
            })
            .into_owned(),
        )
    }

    /// Drop the folded-paste bookkeeping — after the draft is sent, or dropped.
    pub fn clear_pastes(&mut self) {
        Arc::make_mut(&mut self.pastes).clear();
        self.recent_folded_paste = None;
    }

    /// Discard only the composer state; never change turn or stop state.
    pub fn clear_composer(&mut self) {
        self.disarm_quit();
        self.input.clear();
        self.caret = 0;
        self.clear_pastes();
        self.attachments.clear();
        self.history_at = None;
        self.search = None;
        self.draft.clear();
    }

    /// Apply a Ctrl+C on an idle line. Returns `true` when it is the second press
    /// that quits, `false` when it is the first that arms.
    ///
    /// The first press clears the field and shows the hint below the box; a second
    /// press while that hint is up quits; once the hint has expired the next press
    /// is a fresh first press again.
    pub fn cancel_idle(&mut self) -> bool {
        // A second press quits only while it is still *armed* and the hint is
        // still up: `quit_armed` is dropped by any other action (in `act`), and
        // the hint expires on its own, so either an intervening keystroke or a
        // two-second pause turns the next press back into a fresh first one.
        if self.quit_armed && self.exit_hint_live() {
            return true;
        }
        self.input.clear();
        self.caret = 0;
        // Emptying the field also leaves history browsing: the shoulder badge
        // (`历史 N/M`) is drawn from `history_at`, so a cleared field left with a
        // stale browsing position keeps a count for words that are no longer
        // there. Drop the set-aside draft and the folded-paste side-tables too —
        // the field is going to nothing, not back to what was being edited, and
        // orphaned paste bodies would otherwise linger. `search` is torn down
        // upstream before Ctrl+C reaches here (an unhandled key ends the search
        // in `crate::search::key`), so nulling it is belt-and-suspenders.
        self.history_at = None;
        self.search = None;
        self.draft.clear();
        self.clear_pastes();
        self.quit_armed = true;
        self.notice =
            Some(Notice::for_ms(t(Msg::MomentQuitAgain), false, self.now, QUIT_HINT_MS).below());
        false
    }
}

/// What one module is given to draw into.
///
/// Carries the rect and the ambient state, and nothing else — no `Context`, no
/// services, no IO. A module that needs data must fold it from facts, which is
/// what makes "screen-visible is logged" true rather than aspirational.
#[derive(Clone, Copy, Debug)]
pub struct Viewport<'a> {
    pub rect: Rect,
    pub moment: &'a Moment,
}

impl<'a> Viewport<'a> {
    pub fn new(rect: Rect, moment: &'a Moment) -> Self {
        Self { rect, moment }
    }
    pub fn width(&self) -> u16 {
        self.rect.w
    }
    pub fn height(&self) -> u16 {
        self.rect.h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn welcome_timer_stops_at_the_first_turn_or_after_three_passes() {
        let mut m = Moment {
            festive_preview: Some(crate::festive::Season::NewYear),
            welcome_since: Some(Timestamp::millis(0)),
            now: Timestamp::millis(4500),
            ..Moment::default()
        };
        m.settle_festive();
        assert!(m.next_welcome_frame().is_some());
        m.pending_working = true;
        m.settle_festive();
        m.pending_working = false;
        assert!(m.welcome_since.is_none());
        m.welcome_since = Some(Timestamp::millis(0));
        m.now = Timestamp::millis(11200);
        m.settle_festive();
        assert!(m.welcome_since.is_none());
    }

    /// A stop gesture (Escape / Ctrl+C) and a steering Submit all ask
    /// `turn_in_flight`, and a turn is in flight the instant it is armed — before
    /// its first fact raises the working line, when `activity` still reads `Idle`.
    /// Without the `pending_working` half, an Escape in that window would find
    /// nothing to stop.
    #[test]
    fn a_turn_is_in_flight_the_instant_it_is_armed() {
        let mut m = Moment::default();
        assert!(!m.turn_in_flight(), "idle, nothing armed");
        m.pending_working = true;
        assert!(
            m.turn_in_flight(),
            "armed but not yet Working is still a running turn"
        );
        m.pending_working = false;
        m.activity = Activity::Working;
        assert!(m.turn_in_flight());
        m.activity = Activity::Stopping;
        assert!(m.turn_in_flight());
    }

    #[test]
    fn goal_evaluation_and_cooldown_remain_stoppable_only_from_the_lead() {
        let mut m = Moment::default();
        m.autonomy = Some(atomcode_host_api::Running {
            usage: None,
            kind: "goal".into(),
            recovering: true,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            what: "finish".into(),
            round: 1,
            of: None,
            elapsed_secs: 0,
            paused: Some("evaluating".into()),
        });
        assert_eq!(m.activity, Activity::Idle);
        assert!(m.turn_in_flight());
        m.last_turn_stop = Some(atomcode_kernel::event::StopReason::ProviderError);
        assert_eq!(
            m.light(),
            crate::text::Light::Busy,
            "automatic recovery stays yellow"
        );
        m.autonomy.as_mut().unwrap().recovering = false;
        assert_eq!(
            m.light(),
            crate::text::Light::Failed,
            "a real pause needs attention"
        );
        assert!(!m.turn_in_flight(), "a paused goal is not busy");
        m.autonomy.as_mut().unwrap().recovering = true;
        m.viewing = "member".into();
        assert!(
            !m.turn_in_flight(),
            "lead recovery must not cancel a viewed member"
        );
    }

    #[test]
    fn ctrl_c_while_browsing_history_clears_the_badge_state() {
        // Arrow-up put a recalled line in the field and a `历史 N/M` badge on the
        // shoulder; a first Ctrl+C empties the field and must leave browsing too,
        // or the badge lingers over an empty composer (the reported bug).
        let mut m = Moment {
            history: Arc::new(vec!["one".into(), "two".into(), "three".into()]),
            draft: "half-typed".into(),
            ..Default::default()
        };
        // A folded paste from before browsing must not survive an empty field.
        m.insert_paste(&big(200), Timestamp::millis(0));
        assert!(
            !m.pastes.is_empty(),
            "the big paste folded into a side-table"
        );
        // Then arrow-up into the history (set the browsing position last so the
        // paste above cannot be what clears it).
        m.history_at = Some(1);
        assert!(!m.cancel_idle(), "first press arms, does not quit");
        assert_eq!(m.input, "");
        assert_eq!(m.history_at, None, "history browsing is left");
        assert!(m.search.is_none());
        assert_eq!(m.draft, "", "the set-aside draft is dropped, not restored");
        assert!(
            m.pastes.is_empty(),
            "folded-paste bookkeeping is dropped too"
        );
        assert!(m.recent_folded_paste.is_none());
    }

    fn big(lines: usize) -> String {
        (0..lines)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_small_paste_goes_in_raw() {
        let mut m = Moment::default();
        m.insert_paste("hi there", Timestamp::millis(0));
        assert_eq!(m.input, "hi there");
        assert!(m.pastes.is_empty(), "nothing folded");
        assert_eq!(m.caret, "hi there".len());
    }

    #[test]
    fn a_single_line_paste_strips_its_trailing_newline() {
        let mut m = Moment::default();
        m.insert_paste("/quit\n", Timestamp::millis(0));
        assert_eq!(m.input, "/quit");
        assert_eq!(m.caret, "/quit".len());

        let mut m = Moment::default();
        m.insert_paste("abc\r\n", Timestamp::millis(0));
        assert_eq!(m.input, "abc");
        assert_eq!(m.caret, "abc".len());

        // A lone "\n" is preserved rather than silently dropped.
        let mut m = Moment::default();
        m.insert_paste("\n", Timestamp::millis(0));
        assert_eq!(m.input, "\n");
        assert_eq!(m.caret, 1);
    }

    /// The strip's length cap is closed: exactly `SINGLE_LINE_ENTER_MAX_CHARS`
    /// non-newline characters is the last shape that loses its newline, one
    /// more keeps it (long-form in `a_long_single_line_paste_keeps_its_trailing_newline`).
    #[test]
    fn the_trailing_newline_strip_ends_at_its_char_cap() {
        let cap = crate::surface::SINGLE_LINE_ENTER_MAX_CHARS;
        let mut m = Moment::default();
        m.insert_paste(&format!("{}\n", "a".repeat(cap)), Timestamp::millis(0));
        assert_eq!(m.input, "a".repeat(cap), "at the cap still strips");

        let over = format!("{}\n", "a".repeat(cap + 1));
        let mut m = Moment::default();
        m.insert_paste(&over, Timestamp::millis(0));
        assert_eq!(m.input, over, "past the cap keeps the newline");
    }

    /// What a committed IME candidate becomes: the trailing Enter's newline is
    /// the one stripped, so the candidate lands as clean text — `"好\n"` a
    /// JetBrains single-candidate commit, `"你好\n"` its multi-character form,
    /// `"a\n"` the ASCII shape of the same commit.
    #[test]
    fn an_ime_candidate_paste_lands_without_its_trailing_newline() {
        for (text, landed) in [("好\n", "好"), ("你好\n", "你好"), ("a\n", "a")] {
            let mut m = Moment::default();
            m.insert_paste(text, Timestamp::millis(0));
            assert_eq!(m.input, landed, "{text:?}");
            assert_eq!(m.caret, landed.len());
        }
    }

    #[test]
    fn a_capped_multiline_paste_preserves_trailing_newline_across_chunks() {
        let cap = crate::surface::BURST_CAP;
        let prefix = "x".repeat(cap);

        // Case 1: 8192 chars + "\n" (lone newline continuation chunk), even across clock jump/delay.
        let mut m = Moment::default();
        m.insert_paste(&prefix, Timestamp::millis(1000));
        m.insert_paste_continuation("\n", Timestamp::millis(5));
        assert_eq!(
            expand_pastes(&m.input, m.pastes.as_slice()),
            format!("{prefix}\n"),
            "lone newline continuation chunk must not be dropped even if now < prev"
        );

        // Case 2: 8192 chars + "abc\n" (single-line trailing newline continuation chunk), even after long delay.
        let mut m = Moment::default();
        m.insert_paste(&prefix, Timestamp::millis(0));
        m.insert_paste_continuation("abc\n", Timestamp::millis(5_000));
        assert_eq!(
            expand_pastes(&m.input, m.pastes.as_slice()),
            format!("{prefix}abc\n"),
            "explicit continuation chunk must keep its trailing newline regardless of clock"
        );

        // Case 3: standalone single-line paste after a capped paste still strips trailing newline,
        // even if `now` is frozen at the exact same timestamp (no cross-clock false continuation).
        let mut m = Moment::default();
        m.insert_paste(&prefix, Timestamp::millis(0));
        m.insert_paste("/quit\n", Timestamp::millis(0));
        assert_eq!(
            expand_pastes(&m.input, m.pastes.as_slice()),
            format!("{prefix}/quit"),
            "standalone single-line paste must not be misclassified as continuation"
        );

        // Case 4: identical 8192-char continuation chunk within DOUBLE_PASTE_EXPAND_MS
        // must NOT trigger "paste again to expand" and silently drop the second chunk.
        let mut m = Moment::default();
        m.insert_paste(&prefix, Timestamp::millis(0));
        m.insert_paste_continuation(&prefix, Timestamp::millis(5));
        assert_eq!(
            expand_pastes(&m.input, m.pastes.as_slice()),
            format!("{prefix}{prefix}"),
            "identical continuation chunk must not trigger double-paste expand and lose 8192 chars"
        );
    }

    #[test]
    fn a_multi_line_paste_keeps_its_trailing_newline() {
        let mut m = Moment::default();
        m.insert_paste("one\ntwo\n", Timestamp::millis(0));
        assert_eq!(m.input, "one\ntwo\n");
        assert_eq!(m.caret, "one\ntwo\n".len());
    }

    #[test]
    fn a_long_single_line_paste_keeps_its_trailing_newline() {
        let cap = crate::surface::SINGLE_LINE_ENTER_MAX_CHARS;
        let long = format!("{}\n", "a".repeat(cap + 1));
        let mut m = Moment::default();
        m.insert_paste(&long, Timestamp::millis(0));
        assert_eq!(
            m.input, long,
            "a line over SINGLE_LINE_ENTER_MAX_CHARS keeps its newline, the same \
             threshold is_paste_burst uses to keep it a paste"
        );

        // The slow-link split: a long first line lands with its newline, then the
        // next line arrives later. The newline between them must survive — without
        // the cap it was stripped and the two lines were glued into one.
        let mut m = Moment::default();
        m.insert_paste(&long, Timestamp::millis(0));
        m.insert_paste("second line", Timestamp::millis(60));
        assert_eq!(
            m.input,
            format!("{long}second line"),
            "the newline between slow-link paste chunks must survive"
        );
    }

    /// One compaction can arrive as several steps — the tool output stubbed in
    /// place, then the cut — and each reports only its own. The base stays the
    /// reading's, so the row scales by the whole decision rather than its last
    /// step, which is what the runtime does as it walks the same events.
    #[test]
    fn a_decision_that_arrives_as_steps_keeps_the_whole_decision_s_ratio() {
        let mut m = Moment::default();
        m.note_fold(1_000, 400);
        m.note_fold(400, 100);
        assert_eq!(
            m.ctx_shrunk_since_reading,
            Some((1_000, 100)),
            "the last step's ratio alone would read as a quarter of the shrink"
        );

        // A request reported its own prompt in between: the next fold starts from
        // its own before-size rather than the one before it.
        m.ctx_shrunk_since_reading = None;
        m.note_fold(900, 300);
        assert_eq!(m.ctx_shrunk_since_reading, Some((900, 300)));

        // A step that leaves the view no smaller than the reading says nothing.
        let mut m = Moment::default();
        m.note_fold(300, 320);
        assert_eq!(m.ctx_shrunk_since_reading, None);
    }

    #[test]
    fn older_history_goes_in_front_and_takes_every_index_with_it() {
        let mut m = Moment {
            history: Arc::new(vec!["mine one".into(), "mine two".into()]),
            // browsing the newest of this session's two
            history_at: Some(1),
            ..Default::default()
        };
        assert!(m.history_grew_older(vec!["older one".into(), "older two".into()]));
        assert_eq!(
            *m.history,
            vec!["older one", "older two", "mine one", "mine two"],
            "the project's older lines go in FRONT: the list is oldest-first"
        );
        assert_eq!(
            m.history_at,
            Some(3),
            "and what was being browsed is still what is being browsed"
        );
    }

    #[test]
    fn a_line_this_session_already_said_is_not_listed_twice() {
        let mut m = Moment {
            history: Arc::new(vec!["cargo fmt".into()]),
            ..Default::default()
        };
        assert!(m.history_grew_older(vec!["git log".into(), "cargo fmt".into()]));
        assert_eq!(*m.history, vec!["git log", "cargo fmt"]);
        // And an answer that adds nothing says so, so the caller can skip the
        // repaint rather than redraw the same list.
        assert!(!m.history_grew_older(vec!["cargo fmt".into()]));
    }

    #[test]
    fn a_multi_line_paste_folds_to_a_lines_marker() {
        let mut m = Moment::default();
        let body = big(PASTE_FOLD_LINES);
        m.insert_paste(&body, Timestamp::millis(0));
        assert_eq!(m.input, format!("[Pasted #1 +{PASTE_FOLD_LINES} lines]"));
        assert_eq!(*m.pastes, vec![body.clone()]);
        // And submit puts the whole thing back.
        assert_eq!(expand_pastes(&m.input, m.pastes.as_slice()), body);
    }

    // Same copy-on-write contract for the other payloads a frame snapshot
    // shares: a render must keep the pastes, history and last prompt it was
    // taken with, while the live state keeps growing.
    #[test]
    fn a_frame_snapshot_keeps_the_pastes_and_history_it_was_taken_with() {
        let mut live = Moment::default();
        let body = big(PASTE_FOLD_LINES);
        live.insert_paste(&body, Timestamp::millis(0));
        live.history = Arc::new(vec!["first".into()]);
        live.last_sent = Some(Arc::new("sent".into()));
        let snapshot = live.clone();

        // A later, different block is a second paste, not the expand gesture.
        live.insert_paste(
            &format!("{body}\nsecond line"),
            Timestamp::millis(DOUBLE_PASTE_EXPAND_MS + 1),
        );
        Arc::make_mut(&mut live.history).push("second".into());
        live.last_sent = Some(Arc::new("sent again".into()));

        assert_eq!(*snapshot.pastes, vec![body], "the snapshot keeps its paste");
        assert_eq!(*snapshot.history, vec!["first".to_string()]);
        assert_eq!(
            snapshot.last_sent.as_deref().map(String::as_str),
            Some("sent")
        );
        assert_eq!(live.pastes.len(), 2, "the live state still grew");
        assert_eq!(live.history.len(), 2);
    }

    #[test]
    fn a_long_single_line_paste_folds_to_a_chars_marker() {
        let mut m = Moment::default();
        let url = "x".repeat(PASTE_FOLD_CHARS);
        m.insert_paste(&url, Timestamp::millis(0));
        assert_eq!(m.input, format!("[Pasted #1 {PASTE_FOLD_CHARS} chars]"));
        assert_eq!(expand_pastes(&m.input, m.pastes.as_slice()), url);
    }

    #[test]
    fn crlf_pastes_normalise_and_count_their_lines() {
        let mut m = Moment::default();
        // Five CR-separated lines must count as five (fold), not one.
        let body = "a\r\nb\r\nc\r\nd\r\ne";
        m.insert_paste(body, Timestamp::millis(0));
        assert_eq!(m.input, "[Pasted #1 +5 lines]");
        assert_eq!(
            expand_pastes(&m.input, m.pastes.as_slice()),
            "a\nb\nc\nd\ne"
        );
    }

    #[test]
    fn expand_puts_several_pastes_back_and_leaves_prose_alone() {
        let pastes = vec!["FIRST".to_string(), "SECOND".to_string()];
        assert_eq!(
            expand_pastes(
                "see [Pasted #1 +9 lines] and [Pasted #2 +2 lines] ok",
                &pastes
            ),
            "see FIRST and SECOND ok"
        );
        // An out-of-range or malformed marker is left exactly as written.
        assert_eq!(
            expand_pastes("[Pasted #9 +1 lines]", &pastes),
            "[Pasted #9 +1 lines]"
        );
        assert_eq!(expand_pastes("nothing here", &pastes), "nothing here");
    }

    #[test]
    fn pasting_the_same_block_again_expands_it_in_place() {
        let mut m = Moment::default();
        let body = big(6);
        m.insert_paste(&body, Timestamp::millis(0));
        assert_eq!(m.input, "[Pasted #1 +6 lines]");
        // Second paste of the same block, marker untouched, within the window.
        m.insert_paste(&body, Timestamp::millis(500));
        assert_eq!(m.input, body, "the marker was swapped for the body");
        assert!(m.pastes.is_empty(), "the folded body was taken back");
        assert!(m.recent_folded_paste.is_none());
    }

    #[test]
    fn a_second_paste_after_the_window_folds_again_instead_of_expanding() {
        let mut m = Moment::default();
        let body = big(6);
        m.insert_paste(&body, Timestamp::millis(0));
        // Same block, but too late — a fresh paste, folded as #2.
        m.insert_paste(&body, Timestamp::millis(DOUBLE_PASTE_EXPAND_MS + 1));
        assert_eq!(m.input, "[Pasted #1 +6 lines][Pasted #2 +6 lines]");
        assert_eq!(m.pastes.len(), 2);
    }

    #[test]
    fn a_second_paste_after_typing_does_not_expand_the_marker() {
        let mut m = Moment::default();
        let body = big(6);
        m.insert_paste(&body, Timestamp::millis(0));
        // A keystroke moved the caret off the marker's end — the double-paste
        // gesture is off, so the same block folds again.
        m.caret = 0;
        m.insert_paste(&body, Timestamp::millis(100));
        assert!(m.input.contains("[Pasted #2 +6 lines]"), "{}", m.input);
        assert_eq!(m.pastes.len(), 2);
    }

    #[test]
    fn a_moment_is_constructible_without_a_terminal() {
        let m = Moment::default().working().typing("hal").at_tick(7);
        assert_eq!(m.activity, Activity::Working);
        assert_eq!(m.input, "hal");
        assert_eq!(m.caret, 3);
        assert_eq!(m.tick, 7);
        assert!(m.scroll.is_at_bottom());
    }

    /// The light follows what the turn is doing, and a stop still counts as a
    /// turn: the flag has landed on something that is still running.
    #[test]
    fn the_light_follows_the_turn() {
        use crate::text::Light;
        assert_eq!(Moment::default().light(), Light::Idle);
        assert_eq!(Moment::default().working().light(), Light::Busy);
        let stopping = Moment {
            activity: Activity::Stopping,
            ..Moment::default()
        };
        assert_eq!(stopping.light(), Light::Busy);
    }

    /// A question outranks a turn, because it is the one a person can act on —
    /// and every kind of question counts, including a password a process is
    /// blocked on.
    #[test]
    fn a_question_outranks_a_turn_in_flight() {
        use crate::text::Light;
        let mut asking = Moment::default().working();
        asking.asking = Some(Ask::one(atomcode_harness::seams::Question::plain(
            "which one",
            &["a", "b"],
        )));
        assert_eq!(asking.light(), Light::Waiting);
        assert_eq!(
            Moment::default()
                .working()
                .asking_password("sudo password", 0)
                .light(),
            Light::Waiting
        );
    }

    /// The setting is the gate, and the terminal's `unicode` bit is not.
    ///
    /// The regression this pins: an earlier draft also required
    /// `caps.unicode`, which reads "can this terminal draw *decorative*
    /// Unicode" off `TERM`. Warp sets `TERM=dumb`, so the light was withheld on
    /// the one terminal it was reported missing on — while that same terminal
    /// drew box-drawing panels fine. A title is drawn by the tab bar, not on
    /// the cell grid, so the grid's capability bit has no say in it.
    #[test]
    fn the_light_is_governed_by_the_setting_and_not_by_the_terminals_grid() {
        use crate::settings::STATUS_DOT;
        use crate::text::Light;
        let mut m = Moment::default().working();
        assert_eq!(m.status_dot(), Some(Light::Busy), "on by default");

        // A terminal the grid says is ASCII — Warp, `TERM=dumb` — still gets
        // the light, because the tab bar is not the grid.
        m.caps.unicode = false;
        assert!(
            m.status_dot_on(),
            "an ASCII-grid terminal must not lose the title light"
        );
        assert_eq!(m.status_dot(), Some(Light::Busy));

        // The person's answer is the one that counts, both ways.
        m.caps.unicode = true;
        m.settings = crate::settings::SettingsView::new(vec![crate::settings::SettingRow {
            id: STATUS_DOT.to_string(),
            label: "终端状态图标".to_string(),
            value: "false".to_string(),
            kind: crate::settings::SettingKind::Boolean,
            applies: crate::settings::Applies::Immediately,
        }]);
        assert!(!m.status_dot_on(), "the person turned it off");
        assert_eq!(m.status_dot(), None);

        // A launcher that provided no settings port at all is not a "no": the
        // row is absent, so this build's default (on) stands.
        let mut bare = Moment::default().working();
        bare.settings = crate::settings::SettingsView::default();
        assert!(bare.status_dot_on());
    }

    #[test]
    fn cancel_when_idle_clears_the_line_and_arms_the_exit_hint() {
        // The first Ctrl+C on an idle line never quits: it empties the field
        // (whatever was in it) and puts the "再按退出" hint below the box.
        let mut m = Moment::default().typing("half a thought");
        m.now = Timestamp::millis(1_000);
        let quit = m.cancel_idle();
        assert!(!quit, "the first press does not quit");
        assert_eq!(m.input, "", "the line is cleared");
        assert_eq!(m.caret, 0);
        assert!(m.quit_armed, "and armed for the next press");
        assert!(m.exit_hint_live(), "the exit hint is showing");
    }

    #[test]
    fn a_second_cancel_while_the_hint_shows_quits() {
        let mut m = Moment::default().typing("x");
        m.now = Timestamp::millis(1_000);
        assert!(!m.cancel_idle());
        // One reading before the 2s window closes: still armed and hinting.
        m.now = Timestamp::millis(1_000 + QUIT_HINT_MS - 1);
        assert!(m.cancel_idle(), "a second press while the hint shows quits");
    }

    #[test]
    fn a_second_cancel_after_the_hint_expires_re_arms_rather_than_quitting() {
        let mut m = Moment {
            now: Timestamp::millis(1_000),
            ..Default::default()
        };
        assert!(!m.cancel_idle());
        // The window has closed: two seconds later the hint is gone.
        m.now = Timestamp::millis(1_000 + QUIT_HINT_MS);
        let quit = m.cancel_idle();
        assert!(!quit, "an expired hint is a fresh first press, not an exit");
        assert!(m.exit_hint_live(), "and the hint shows again");
    }

    #[test]
    fn work_between_the_two_presses_cancels_the_pending_exit() {
        // `act` drops `quit_armed` on any action other than a repeat Cancel; with
        // it false the still-live hint alone must not be enough to quit.
        let mut m = Moment {
            now: Timestamp::millis(1_000),
            ..Default::default()
        };
        assert!(!m.cancel_idle());
        m.quit_armed = false; // stand-in for "typed something"
        m.now = Timestamp::millis(1_500); // the hint is still live
        assert!(
            !m.cancel_idle(),
            "real work between presses disarms the exit"
        );
    }

    /// Two Escapes inside the window are one gesture: the second one is what
    /// pulls the rewind panel up.
    #[test]
    fn a_second_escape_inside_the_window_is_the_gesture() {
        let mut m = Moment {
            now: Timestamp::millis(1_000),
            ..Moment::default()
        };
        assert!(!m.escape_again(), "一下不是手势");
        m.arm_escape();
        m.now = Timestamp::millis(1_000 + ESC_AGAIN_MS);
        assert!(m.escape_again(), "窗口之内的第二下就是那个手势");
    }

    /// Past the window it is a fresh first tap. The gesture says nothing on
    /// screen, so a pause has to be the thing that ends it — otherwise an Esc
    /// pressed a minute ago would still be half a gesture.
    #[test]
    fn a_second_escape_after_the_window_is_a_fresh_first_tap() {
        let mut m = Moment {
            now: Timestamp::millis(1_000),
            ..Moment::default()
        };
        m.arm_escape();
        m.now = Timestamp::millis(1_001 + ESC_AGAIN_MS);
        assert!(!m.escape_again(), "停顿之后,下一下又是第一下");
    }

    /// Anything else between them ends it too — that is what `act` calls when
    /// the action is not an Escape.
    #[test]
    fn work_between_two_escapes_ends_the_gesture() {
        let mut m = Moment {
            now: Timestamp::millis(1_000),
            ..Moment::default()
        };
        m.arm_escape();
        m.disarm_escape();
        assert!(!m.escape_again());
    }

    #[test]
    fn disarming_drops_both_the_latch_and_the_exit_hint() {
        // Any other action ends the pending exit: the latch clears and the hint
        // below the box goes with it, rather than hanging on for its two seconds
        // while the person is already doing something else.
        let mut m = Moment {
            now: Timestamp::millis(0),
            ..Default::default()
        };
        m.cancel_idle();
        assert!(m.exit_hint_live());
        m.disarm_quit();
        assert!(!m.quit_armed);
        assert!(!m.exit_hint_live(), "the hint goes when the latch does");
    }

    #[test]
    fn disarming_leaves_a_copy_hint_alone() {
        // A copy/paste notice is not the exit hint; disarming the quit latch must
        // not take it off the tip row above the box.
        let mut m = Moment::default().with_notice("已复制", false, Timestamp::millis(0));
        m.disarm_quit();
        assert!(
            m.notice.is_some(),
            "the copy hint is not the latch's to clear"
        );
    }

    #[test]
    fn a_plain_notice_is_not_the_exit_hint() {
        // The copy/paste hint rides the same field but belongs above the box; it
        // must never read as one press from exit.
        let m = Moment::default().with_notice("已复制", false, Timestamp::millis(0));
        assert!(!m.exit_hint_live(), "a copy hint is not the exit hint");
    }
}

#[cfg(test)]
mod recap_setting_tests {
    use super::*;

    #[test]
    fn a_recap_is_on_unless_the_setting_says_off() {
        let m = Moment::default();
        assert!(m.recap_on(), "no row: this build's default, on");
    }
}
