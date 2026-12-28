//! The host: the four things no module may own.
//!
//! It holds the surface, the layout, focus, and the redraw cycle — and it knows
//! **no module by name**. Composition is: walk the region tree for rects, look
//! each leaf up in the registry, ask it to draw into its rect, check nothing
//! spilled. That last step is the pixel-level verdict on spatial
//! composability, and it runs in every frame in debug builds.

use std::sync::{Arc, Mutex, RwLock};

use atomcode_harness::session::{LoggedEvent, SessionEvent};

use crate::block::{BlockId, Slot, Stream};
use crate::caps::{Caps, Glyph};
use crate::frame::{Frame, Line, Rect, Span, Style};
use crate::module::{Height, Modules};
use crate::moment::{Moment, Notice};
use crate::region::Region;

/// How a kind of block is shown.
///
/// Three states, not two. `Folded` is a lid: one row standing in for the whole
/// block, which is the only "off" there used to be. `Hidden` draws nothing at
/// all — the block is still in the stream, still in the content hashes, still
/// saying exactly what it said; it is simply not on the screen.
///
/// The difference is a row. A reader who is not reading the working does not
/// want a `◐ 思考 7 行` lid between every call telling them how much working
/// there is that they are not reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Showing {
    /// Drawn in full.
    #[default]
    Open,
    /// One row standing in for the whole block.
    Folded,
    /// Not drawn at all.
    Hidden,
}

/// Whether a kind may be taken off the screen entirely.
///
/// Reasoning, and the environment's own injections — see
/// [`ENVIRONMENTAL_INJECTIONS`]. It is the working rather than the answer: the
/// two things on the stream that a person may reasonably want gone once they
/// have read them, and both open hidden for that reason. Everything else is
/// content: what was asked, what was answered, what a tool returned, what a
/// teammate reported. Putting a lid over those is a different decision, and
/// `ctrl-t` already makes it.
///
/// A predicate rather than a flag on the block, for the same reason [`CLICKABLE`]
/// is a list: it is about what the screen does, not about what the block is.
///
/// [`ENVIRONMENTAL_INJECTIONS`]: crate::content::ENVIRONMENTAL_INJECTIONS
fn hideable(kind: &str) -> bool {
    kind == "reasoning" || crate::content::ENVIRONMENTAL_INJECTIONS.contains(&kind)
}

/// Whether a block says what became of a turn rather than being content of one:
/// the welcome, and the marker a rewind leaves.
///
/// Those two are drawn even when the turn they sit in was taken back or
/// cancelled — they are the whole of what the screen has left to say about it.
/// Nothing else is, and that includes a call that refuses to fold: `always_open`
/// answers a question about *folding* (a write or an edit that must show its
/// diff, a question the person answered), and a turn the person took back must
/// not leave that diff on the screen. It used to be read as this predicate too,
/// which is how a taken-back edit came to draw its whole diff.
fn tells_of_the_turn(kind: &str) -> bool {
    matches!(kind, "welcome" | "rewound")
}

/// How much of the agent's steps the screen draws.
///
/// A third axis, and deliberately not a fourth [`Showing`]: that one says how
/// much of a *block* is drawn, this one says how a run of blocks is drawn
/// together. They multiply — a call can be folded (one row) and a run of them
/// merged (one lid for the lot) or not (one row each).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolOutput {
    /// The steps between two things the model said have a row each while they
    /// are being done. Once they are over they close into what they were for —
    /// the words the model said before them, or else the reason of the first
    /// one — and, under that, what they came to (`content::Tally`). A click
    /// lists them again.
    ///
    /// A row per step throughout was the default until 2026-12-28. A turn of
    /// forty steps was forty rows of grey around a few lines of answer, and
    /// looked the same finished as it had while it ran: what is worth watching
    /// happen is not worth reading afterwards.
    #[default]
    Group,
    /// Expanded, but only just: the first and last twenty rows of each call,
    /// a muted `已折叠 N 行，点击展开` between them. A call that fits is
    /// drawn whole; one that does not is previewed, and clicking it opens it
    /// in full.
    Head,
    /// One summary row per call, no merging. A run of four is four rows.
    Each,
}

/// Up to how many steps of no particular sort are named rather than counted.
const NAMED_STEPS: usize = 3;

/// How far the steps listed under a run's row are set in from it.
const NEST: u16 = 2;

/// What a click on the row that stands for a run of steps lands on. Not the kind
/// of the step it is drawn at: the row above an open list and the first step in
/// it are the same block, and fold different things.
const STEPS_ROW: &str = "steps";

/// How many rows of an expanded call [`ToolOutput::Head`] keeps at each end.
const HEAD_ROWS: usize = 20;

/// The row-count an expanded call draws in [`ToolOutput::Head`] once it is
/// long enough to fold: the head rows, the fold note, the tail rows.
const HEAD_TOTAL: usize = HEAD_ROWS * 2 + 1;

/// How many rows a call previewed at [`ToolOutput::Head`] draws.
fn head_rows(full: usize) -> usize {
    if full <= HEAD_TOTAL {
        full
    } else {
        HEAD_TOTAL
    }
}

/// The shape one tool call is drawn in. See [`Presentation::tool_show`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolShow {
    /// The whole call, commands and results.
    Full,
    /// The first and last [`HEAD_ROWS`] rows with a muted fold note between.
    Preview,
    /// One summary row.
    Folded,
}

/// Which blocks are shown how. Kept here, keyed by kind, rather than on the
/// block — which is what makes "folding does not change content" structural.
pub struct Presentation {
    /// How each kind is shown right now. A kind nobody has touched is `Open`.
    by_kind: Vec<(&'static str, Showing)>,
    /// How much of a tool call's output is drawn. Not in `by_kind`, because it
    /// is not a `Showing`: it says how a *run* of calls is drawn, where
    /// `by_kind` says how one block is. See [`ToolOutput`].
    tool_output: ToolOutput,
    /// Blocks folded or unfolded by hand, overriding the default for their
    /// kind.
    ///
    /// Per block, because a click is about *this* tool call. Folding every tool
    /// call in the transcript because one was clicked is a different gesture,
    /// and it already has a key (ctrl-t) — a click that did it would be a click
    /// that changed six other things the person was looking at.
    by_block: std::collections::HashMap<BlockId, bool>,
    /// Tool calls hand-opened to the full drawing while the mode is
    /// [`ToolOutput::Head`]. Head previews every call; this is the set that
    /// said "but this one, whole". Cleared with the rest of the per-block
    /// state on a mode change — a statement about one call does not survive
    /// into a mode that decides for every call.
    full_open: std::collections::HashSet<BlockId>,
    /// Tool calls collapsed automatically the moment they finished — the
    /// "expanded while running, one row once done" default. Separate from
    /// `by_block` (a hand fold) so it survives a mode change: `ctrl-t` clears the
    /// hand state, but the auto-fold is a property of the *default* view, so a
    /// full cycle of the modes comes back to exactly the same screen. Consulted
    /// only in [`ToolOutput::Group`] (the default); the compact modes decide for
    /// themselves. Cleared with the stream, and rebuilt as results re-arrive.
    auto_folded: std::collections::HashSet<BlockId>,
    /// Runs of steps opened by hand, by their first step: later steps join a run
    /// at its other end.
    open_runs: std::collections::HashSet<BlockId>,
    /// The turns a person **cancelled** and asked to have undone: their blocks
    /// are drawn as one dim line. Here rather than only on the moment because
    /// the row count keys on this struct's revision, and folding a turn changes
    /// what a frame counts.
    undone: std::collections::BTreeSet<u64>,
    /// The turns a **rewind** took back: their blocks are not drawn at all.
    ///
    /// A different answer from `undone`, for a different question. A cancelled
    /// turn is one somebody stopped halfway, and what it got done before they
    /// stopped is still worth reading — dim, because the model no longer sees
    /// it. A rewound turn is one they said should not have happened; leaving it
    /// on screen is leaving a conversation whose visible half disagrees with
    /// the model's. The `Rewound` block itself stays (it is `always_open`), so
    /// the history says what happened rather than quietly losing a stretch of
    /// itself.
    rewound: std::collections::BTreeSet<u64>,
    /// Bumped by every change above. See `host::row_index` for why the row
    /// count keys on this rather than being invalidated by hand: folding a
    /// kind, folding one block and hiding a kind all change what the frame
    /// counts, and a caller that forgot one of them would keep a count of a
    /// screen nobody is looking at.
    revision: u64,
    /// First and last affected block of the latest hand fold. A missed
    /// revision or any global presentation change forces a full reflow.
    local_fold: Option<(BlockId, BlockId)>,
}

impl Presentation {
    /// How the screen opens: reasoning and the environment's own injections
    /// away, tool calls shown in full.
    ///
    /// Both of the first two are the working rather than the answer, and a
    /// transcript is read for the answer. A tool call is the exception and is
    /// drawn whole, because *what was run* is part of that answer: someone
    /// glancing at a transcript wants to know that a file was read, not what
    /// the model was thinking while it read it.
    ///
    /// How much of a tool call is drawn is [`ToolOutput`]'s question, not this
    /// one's — `by_kind`'s entry for `tool_call` is here for the kinds' sake
    /// (it is what `is_hidden` reads) and no longer decides how the run is
    /// drawn.
    ///
    /// Reasoning and the environment's own injections both open off the screen,
    /// and both come back one step at a time: a one-row lid, then the whole
    /// thing, then away again — `ctrl-o` (or `alt-r`) for the first, `/showinject` for the
    /// second. The difference is the audience: a thought is the model working and
    /// a person may want to watch it arrive, while an injection is the harness
    /// talking to the model and nobody is reading `<system-reminder>` on purpose.
    /// Hiding it is the same decision either way.
    pub fn default_folds() -> Self {
        let mut by_kind: Vec<(&'static str, Showing)> = vec![
            ("reasoning", Showing::Hidden),
            (crate::content::ProcessNote::KIND, Showing::Folded),
            // Tool calls open by default, each shown in full (`● ReadFile(name)`
            // over `⎿ …`), the way the reference does it: expanding a call is how
            // a reader sees what actually ran, and a folded lid over a single call
            // hid its result behind a clip. A run can still be folded by hand.
            ("tool_call", Showing::Open),
            // A VL image caption folds to its one-row `● VL 识别…` summary: the
            // recognition is the model's crutch for a picture it cannot see, not
            // the conversation, so it stays out of the way until a click asks.
            ("vl_caption", Showing::Folded),
            ("review_assignment", Showing::Folded),
            ("provider_diagnostic", Showing::Folded),
            // A slash invocation is the visible request; its expanded SKILL.md
            // remains available under a compact `⎿ Skill: name` lid.
            ("skill", Showing::Folded),
            // A background job's report folds to `● 后台「…」的结果回来了`: the
            // conversation that started it answers right under it in its own
            // words, so the report itself is a click away, not said twice.
            ("injected:background", Showing::Folded),
            // A team member's report, on the same terms: `● scout 汇报回来了`,
            // the lead answers under it, and the report is a click away.
            ("injected:peer", Showing::Folded),
            // An answered question — an approval most of all — folds to
            // `● bash … → 允许一次`: the command was read in full while it was
            // being asked (an unanswered one never folds, `ChoiceBlock::
            // always_open`), and afterwards it is a record, a click away.
            ("choice", Showing::Folded),
            // An approval auto mode answered was nobody's choice to record on
            // screen: the call's own row says what ran (`content::AllowedByMode`).
            ("choice:auto", Showing::Hidden),
        ];
        by_kind.extend(
            crate::content::ENVIRONMENTAL_INJECTIONS
                .iter()
                .map(|kind| (*kind, Showing::Hidden)),
        );
        Self {
            by_kind,
            tool_output: ToolOutput::default(),
            by_block: std::collections::HashMap::new(),
            full_open: std::collections::HashSet::new(),
            auto_folded: std::collections::HashSet::new(),
            open_runs: std::collections::HashSet::new(),
            undone: std::collections::BTreeSet::new(),
            rewound: std::collections::BTreeSet::new(),
            revision: 0,
            local_fold: None,
        }
    }

    /// Whether this turn was cancelled and undone — drawn as one dim line.
    pub fn is_undone(&self, turn: u64) -> bool {
        self.undone.contains(&turn)
    }

    /// Whether a rewind took this turn back — not drawn at all.
    pub fn is_rewound(&self, turn: u64) -> bool {
        self.rewound.contains(&turn)
    }

    /// The turns that were taken back, each kind in its own set. `true` when
    /// either changed.
    fn set_undone(
        &mut self,
        turns: std::collections::BTreeSet<u64>,
        rewound: std::collections::BTreeSet<u64>,
    ) -> bool {
        if self.undone == turns && self.rewound == rewound {
            return false;
        }
        self.undone = turns;
        self.rewound = rewound;
        self.bump();
        true
    }

    /// Every change that alters what a frame would count goes through this.
    ///
    /// One place rather than a bump at each writer: the writers are `set`,
    /// `set_block`, `toggle` and `toggle_many`, and the last two call the first
    /// two — so bumping here covers every route by construction, including the
    /// next one somebody adds.
    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.local_fold = None;
    }

    fn bump_fold(&mut self, run: &[BlockId]) {
        self.bump();
        self.local_fold = run.first().copied().zip(run.last().copied());
    }

    fn fold_since(&self, revision: u64, stream: &Stream) -> Option<(usize, usize)> {
        if self.revision != revision.wrapping_add(1) {
            return None;
        }
        let (first, last) = self.local_fold?;
        let (first, last) = (stream.position_of(first)?, stream.position_of(last)?);
        Some((first.min(last), first.max(last)))
    }

    /// What the row count keys on. See `host::row_index`.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// How this kind is shown now.
    pub fn showing(&self, kind: &str) -> Showing {
        self.by_kind
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, s)| *s)
            .unwrap_or_default()
    }

    /// Put a kind in a named state, rather than stepping it on.
    ///
    /// Public for the reason [`set_tool_output`](Self::set_tool_output) is: a
    /// typed command may **name** the state it wants, and a toggle would make
    /// `/team show` mean "show" or "hide" depending on where it started. A
    /// person who cannot see the panel (or a keybinding file, or a second
    /// screen they just resumed onto) has no way to know where it started.
    pub fn show_as(&mut self, kind: &'static str, to: Showing) {
        if self.showing(kind) == to {
            return;
        }
        self.set(kind, to);
        // The same reason `toggle` does it: a per-block choice was made against
        // a different default and is no longer what anyone asked for.
        self.by_block.clear();
    }

    fn set(&mut self, kind: &'static str, to: Showing) {
        match self.by_kind.iter_mut().find(|(k, _)| *k == kind) {
            Some(entry) => entry.1 = to,
            None => self.by_kind.push((kind, to)),
        }
        self.bump();
    }

    pub fn is_folded(&self, kind: &str) -> bool {
        // A tool call's fold state is the mode's, not `by_kind`'s: the two
        // states of `Showing` cannot spell "one row each" apart from "one lid
        // for the run", and that distinction is the whole of [`ToolOutput`].
        // Head is not folded either — a preview is most of the drawing — so
        // only the two summary modes fold by default.
        if kind == "tool_call" {
            return self.tool_output == ToolOutput::Each;
        }
        self.showing(kind) == Showing::Folded
    }

    /// How much of one tool call the screen draws, the three shapes a call
    /// can take: whole, previewed at [`ToolOutput::Head`], or a one-row
    /// summary. Head spells its shape per call, because the whole point of the
    /// mode is that most calls are previewed and one the reader opens is
    /// whole.
    ///
    /// A hand fold (`by_block`) wins over everything: it is what a click said
    /// about *this* call.
    /// Whether a tool call recedes to its one-row summary by default.
    ///
    /// The paint ([`tool_show`]) and the row count ([`is_block_folded`]) both
    /// ask, through this one predicate, so the two cannot drift: a call measured
    /// as one row and drawn as many is the ghost/overlap class of bug. Only the
    /// default [`ToolOutput::Group`] view auto-folds; the compact modes decide for
    /// every call themselves. A hand fold/unfold in `by_block` sits on top and is
    /// checked by each caller first, so it is not consulted here.
    ///
    /// Every call of the stream is recorded here as it opens
    /// ([`Presentation::fold_by_default`]), not as its result lands: a lid is
    /// what a call is, and opening one is a move the reader makes by hand.
    ///
    /// [`tool_show`]: Self::tool_show
    /// [`is_block_folded`]: Self::is_block_folded
    fn auto_folds(&self, id: BlockId) -> bool {
        self.tool_output == ToolOutput::Group && self.auto_folded.contains(&id)
    }

    /// Whether a look at a background job is on the one row it shares with the
    /// others, which it is in every mode until someone opens them. The painter
    /// and the click both ask here.
    fn look_is_closed(&self, id: BlockId) -> bool {
        self.by_block.get(&id) != Some(&false) && !self.full_open.contains(&id)
    }

    fn tool_show(&self, id: BlockId) -> ToolShow {
        if self.by_block.get(&id).copied().unwrap_or(false) {
            return ToolShow::Folded;
        }
        // A call is one summary row in the default view — unless the reader has
        // spoken about it by hand (`by_block`: `unwrap_or(false)` above returns
        // only on a hand *fold*, so the guard here keeps a hand-*opened* call,
        // present with `false`, from being re-folded).
        if !self.by_block.contains_key(&id) && self.auto_folds(id) {
            return ToolShow::Folded;
        }
        match self.tool_output {
            ToolOutput::Group => ToolShow::Full,
            ToolOutput::Head => {
                if self.full_open.contains(&id) {
                    ToolShow::Full
                } else {
                    ToolShow::Preview
                }
            }
            ToolOutput::Each => ToolShow::Folded,
        }
    }

    /// Whether this call draws as a Head preview — the clipped form with the
    /// fold note — rather than whole or summarised. The row index and the
    /// painter both ask, so the count and the picture agree.
    fn previews(&self, id: BlockId, kind: &str) -> bool {
        kind == "tool_call" && self.tool_show(id) == ToolShow::Preview
    }

    /// How a run of tool calls is drawn. See [`ToolOutput`].
    pub fn tool_output(&self) -> ToolOutput {
        self.tool_output
    }

    /// Default spacing for tool images and merged runs. Individual calls
    /// use their actual fold and outcome (see [`SlotRows::blank_below`]).
    pub fn calls_apart(&self) -> bool {
        self.tool_output != ToolOutput::Each
    }

    /// Whether this kind draws nothing at all.
    pub fn is_hidden(&self, kind: &str) -> bool {
        self.showing(kind) == Showing::Hidden
    }

    /// Whether this block draws nothing: its kind is put away, or it is a step
    /// another part of the screen already tells of (see
    /// [`ToolCallBlock::is_told_elsewhere`](crate::content::ToolCallBlock::is_told_elsewhere)).
    /// The detailed view leaves nothing out — it is where a person looks for
    /// what the other ones do.
    pub fn leaves_out(&self, block: &crate::block::Block) -> bool {
        self.is_hidden(block.kind())
            || (self.tool_output != ToolOutput::Head
                && block
                    .content
                    .as_tool_call()
                    .is_some_and(|call| call.is_told_elsewhere()))
    }

    /// Whether one block is folded: what the person said about it, or failing
    /// that what its kind says.
    ///
    /// Hiding is not asked here. A block that draws nothing has no row to fold,
    /// and both the painter and the height check [`is_hidden`] before they get
    /// this far.
    ///
    /// [`is_hidden`]: Self::is_hidden
    pub fn is_block_folded(&self, id: BlockId, kind: &str) -> bool {
        if let Some(folded) = self.by_block.get(&id) {
            return *folded;
        }
        // A call is one row in the default view; a hand fold above already took
        // precedence (`by_block.get` returns for any entry).
        if kind == "tool_call" && self.auto_folds(id) {
            return true;
        }
        self.is_folded(kind)
    }

    /// Show more of every block of a kind, or put it away again. The keyboard
    /// gesture and the slash command, one implementation called once.
    ///
    /// The cycle is `Hidden → Folded → Open → Hidden` for a kind that may be
    /// hidden, and `Folded → Open → Folded` for one that may not: each press
    /// reveals one step more and the last puts it back where it started. That
    /// order is what makes a press on reasoning mean "show me" — the first
    /// thing it hands over is the lid, which says how much there is before
    /// anybody spends a screenful reading it.
    ///
    /// Per-block choices are dropped, because otherwise "unfold everything"
    /// would visibly not unfold everything.
    ///
    /// A tool call is the one kind with three states to step through rather
    /// than two, and they are its own: `Group → Head → Each → Group`. The first
    /// press opens everything, and the ones after it put it away a step at a
    /// time.
    pub fn toggle(&mut self, kind: &'static str) {
        if kind == "tool_call" {
            self.set_tool_output(match self.tool_output {
                ToolOutput::Group => ToolOutput::Head,
                ToolOutput::Head => ToolOutput::Each,
                ToolOutput::Each => ToolOutput::Group,
            });
            return;
        }
        let next = match self.showing(kind) {
            Showing::Hidden => Showing::Folded,
            Showing::Folded => Showing::Open,
            Showing::Open if hideable(kind) => Showing::Hidden,
            Showing::Open => Showing::Folded,
        };
        self.set(kind, next);
        self.by_block.clear();
    }

    /// How much of a tool call's output to draw, flatly.
    ///
    /// Flatly and not as a toggle, the way [`set_block`](Self::set_block) is: a
    /// slash command may name the state it wants, and a toggle would make
    /// `/tools group` mean something different depending on where it started.
    pub fn set_tool_output(&mut self, to: ToolOutput) {
        if self.tool_output == to {
            return;
        }
        self.tool_output = to;
        // The per-block choices go with it: a call folded by hand is a
        // statement about *that* call, and it would survive into a mode whose
        // whole point is to decide how every call is drawn. The Head mode's
        // hand-opened calls go too, for the same reason.
        self.by_block.clear();
        self.full_open.clear();
        self.open_runs.clear();
        // Answered approvals ride along (2026-09-30, the user's call): the mode
        // that opens every call opens them too, and every other mode folds
        // them. With the mouse handed back there is no click to open one, and
        // ctrl-t is the key already in hand for "show me what ran".
        self.set(
            "choice",
            if to == ToolOutput::Head {
                Showing::Open
            } else {
                Showing::Folded
            },
        );
        self.bump();
    }

    /// The same gesture over a group, each member stepped once.
    ///
    /// Each one steps on its own state rather than being set to the first
    /// member's: a group whose members have been driven apart by hand would
    /// otherwise snap them all to wherever the first one happened to be, which is
    /// the group gesture overruling the individual one rather than adding to it.
    pub fn toggle_many(&mut self, kinds: impl IntoIterator<Item = &'static str>) {
        for kind in kinds {
            self.toggle(kind);
        }
    }

    /// Say what a block is folded to, flatly.
    ///
    /// Flatly and not as a toggle, because a run of calls is set together: the
    /// host asks what the run is and writes the same answer to every member, and
    /// a per-block toggle would flip each one against its own state. The host is
    /// the only thing that folds one block, because a click has to know what a
    /// block's *run* is before it can mean anything — see `Host::toggle_block`.
    pub fn set_block(&mut self, id: BlockId, folded: bool) {
        self.by_block.insert(id, folded);
        self.bump_fold(&[id]);
    }

    /// Collapse a tool call to its one-row lid by default, from the moment it
    /// opens rather than the moment its result lands.
    ///
    /// It used to be the landing that folded it: a call was drawn expanded while
    /// it ran (so its command was in view) and receded once the result was in.
    /// What that bought was a shape that arrives and leaves inside one frame for
    /// a call that finishes in tens of milliseconds — expanded and collapsed
    /// again before either form could be read. The lid says the whole of what the
    /// expansion said, and says it throughout: the command, the `运行中` note
    /// while it runs, and the result once it lands (see
    /// `ToolCallBlock::summary`). Opening one is a click.
    ///
    /// `auto_folded` is the *default* layer, distinct from `by_block`. A hand
    /// fold/unfold sits on top and wins at paint time while it is present (both
    /// [`tool_show`] and [`is_block_folded`] check `by_block` first). So the call
    /// is recorded here regardless of what the reader has said by hand: while
    /// their choice stands it is overruled, but once a mode cycle clears
    /// `by_block` the call falls back to its one-row default rather than
    /// springing open — the "a full cycle comes back to the same screen" property
    /// that `auto_folded` exists to keep, held for hand-touched calls too.
    ///
    /// Recorded in every mode (it is only *read* in the default `Group` view; the
    /// compact modes decide for themselves), so a call that opened under another
    /// mode is still one row if the person later cycles to the default.
    ///
    /// [`tool_show`]: Self::tool_show
    /// [`is_block_folded`]: Self::is_block_folded
    ///
    /// Not a [`bump`](Self::bump): the call has only now opened, so nothing measured or
    /// drawn is of it yet, and a bump would have every block of the conversation
    /// measured again for each call the agent makes.
    pub fn fold_by_default(&mut self, id: BlockId) {
        self.auto_folded.insert(id);
    }
}

/// What a click can fold.
///
/// Narrow, for two different reasons — which is why this is a list and not a
/// predicate over "is it foldable".
///
/// Prose is out. Everything the model *says* is what the transcript is for, and
/// it is the largest surface on the screen, so a click that folded the answer
/// someone was reading away is the one gesture that can lose work. A click on
/// prose stays a no-op.
///
/// A thought, a tool call and a VL caption are in. All three are drawn as a
/// one-line lid over a detail — `· 思考 3 行`, `● ReadFile(a.rs) · ok`,
/// `● VL 识别图片成功，返回 N chars` — and a click on a lid has exactly one
/// meaning. Folding a thought was reachable only by ctrl-r, which moves *every*
/// thought in the transcript; the row itself answered nothing, so pointing at a
/// lid opens that lid and costs no other gesture. A press that moves is still a
/// selection, and ctrl-r still does them all at once.
///
/// The VL caption was the lid that answered nothing either way. It is folded by
/// default ([`Presentation::default_folds`]) and its row says `点击展开`, so it
/// advertises the gesture — but a recognition runs to thousands of characters,
/// and with nothing to point at it had no way onto the screen at all. The words
/// behind it are the VL helper's about a picture, not words a person wrote, so
/// opening it on a click is not the prose case above.
///
/// An answered question (`choice`) — an approval, most often — folds to
/// `● bash … → 允许一次` once answered, and the click is how the
/// whole command is read again.
///
/// A background job's report (`injected:background`) is the same lid: folded
/// by default to `● 后台「…」的结果回来了  点击展开`, with the conversation that
/// started the job answering under it — and, left out of this list, a row that
/// promised a click and answered none.
const CLICKABLE: [&str; 10] = [
    crate::content::ProcessNote::KIND,
    "provider_diagnostic",
    "tool_call",
    "reasoning",
    "vl_caption",
    "review_assignment",
    "skill",
    "injected:background",
    "injected:peer",
    "choice",
];

/// How many rows the slash menu may take, margin aside.
///
/// Well short of the screen, so it reads as something that rose out of the
/// prompt rather than as a second transcript. It is a **window** rather than a
/// truncation — [`crate::menu::Slash::window`] keeps the lit row inside it and
/// scrolls by the least it can — so the cap costs no reachability, which is
/// what it did when the list was drawn from the top and simply cut off.
const MENU_ROWS: u16 = 10;

/// Which foldable block, and what kind, owns a painted row.
///
/// `None` for a row that belongs to nobody — a blank, or a question not yet in
/// the stream — and `Some` for one a click can fold. Named because the concrete
/// type appears twice in one signature and once more as the accumulator beside
/// it, and `Vec<Option<(BlockId, &'static str)>>` three times over is a type a
/// reader has to re-derive each time instead of recognising.
type RowOwner = Option<(BlockId, &'static str)>;

/// Whether a blank row goes on the seam between two stacked blocks.
///
/// `upper` is the block nearer the top of the screen, `lower` the one under it.
/// The order is part of the signature because one of the rules is not symmetric:
/// both call sites pass the pair this way round even though the painter walks
/// the stream backwards.
///
/// A tool call is its own paragraph. Without a row between them the model's
/// prose runs straight into the `●` header and the two read as one wall — the
/// sentence and the thing that was run at the same level. One blank row is the
/// whole of the fix, and it goes on *both* sides of a call, because
/// `⎿ ok · 12 行` followed by the next sentence has the same problem the other
/// way round — hence the two-sided test below.
///
/// Folded calls are a row each and read as a list, whatever became of them; a
/// call that takes more than that — opened, previewed, or a change drawn as its
/// diff — is a paragraph, with air on both sides in every mode. The rule is the
/// shape, not the outcome: a step that grew blank rows when it failed or
/// reported progress moved everything under it each time.
///
/// The turn's closing summary is a separator — `✻ Done · 3 轮 · 2 工具` — and gets
/// a row of air on both sides unconditionally. It is the one row that is *about*
/// the transcript rather than part of it, and pressed against the prose above
/// and the next question below it stops reading as a boundary and starts
/// reading as one more line of the answer.
///
/// The user's message opens a paragraph downwards: the answer starts under a
/// blank rather than directly under the bar, where it would read as the first
/// line of what was asked rather than as a reply to it. Nothing is needed above
/// it, because what is normally there is the closing summary — which carries
/// its own margin.
///
/// One definition, consulted by both the painter and the height the scroll is
/// measured against — the two have to agree or the last rows of a long
/// transcript become unreachable.
fn blank_between(upper: &str, lower: &str, calls_apart: bool) -> bool {
    // A `!` command's closing line is the same separator, with the same air.
    if upper == "turn_end" || lower == "turn_end" || upper == "shell_end" || lower == "shell_end" {
        return true;
    }
    // Start the reply below a visible decision, folded or expanded.
    if lower == "assistant" && matches!(upper, "choice" | "choice:auto") {
        return true;
    }
    if lower == "web_sources" {
        return true;
    }
    // A user bar gets air on BOTH sides: after it (its answer starts fresh) and
    // before it (the bar is where a reader scans for "what did I ask", and it
    // should not butt up against the previous turn's last line or a compaction
    // notice — one blank row sets the question apart from what came before).
    if upper == "user" || lower == "user" {
        // A skill body belongs directly under the slash invocation, like a
        // tool result under its call; the `⎿` gutter already supplies the seam.
        if upper == "user" && lower == "skill" {
            return false;
        }
        return true;
    }
    // The recap under a turn, and a result that came back from elsewhere — a
    // background job, a member's report — are each their own paragraph: not
    // the turn above them and not the reply that follows. Pressed together
    // they read as one block of three different things (2026-10-09).
    let apart = |kind: &str| {
        matches!(
            kind,
            "recap" | "injected:background" | "injected:peer" | "provider_diagnostic"
        )
    };
    if apart(upper) || apart(lower) {
        return true;
    }
    // A `!` command's output hangs directly under the command, the way a tool's
    // result hangs under its call; the pair gets the user bar's air around it.
    if upper == "shell" && lower == "shell_output" {
        return false;
    }
    if upper == "shell" || lower == "shell" {
        return true;
    }
    // Pictures hang under the call and share its spacing before the next block.
    if lower == "tool_image" && matches!(upper, "tool_call" | "tool_image") {
        return false;
    }
    match (
        matches!(upper, "tool_call" | "tool_image"),
        lower == "tool_call",
    ) {
        (true, true) => calls_apart,
        (a, b) => a != b,
    }
}

/// What a block of this kind opens with, if it opens with anything.
///
/// A turn arrives as an interleaving of prose, tool calls and thoughts, and they
/// all used to begin in the same column: what the model *said* and what it *ran*
/// were told apart only by reading them. So the answer opens with a `●` and is
/// set in by the width of it, and a call starts in the column the answer's words
/// do — under them, with a mark of its own (`ToolCallBlock::mark`).
///
/// The mark is the colour of the words it opens rather than a colour of its own,
/// which is why it is uncoloured: body text states no colour by design (see
/// `theme`), and a mark that named one would come apart from its text the first
/// time the palette moved. It is `●` and not a new glyph because it is the same
/// mark — the screen says "here is a piece of this turn" in one shape.
///
/// The rule lives here, next to [`blank_between`], because a mark and a margin
/// are facts about how the screen shows a block and not about what the block
/// says: the same block at the same width is the same content wherever it is
/// drawn, and `content_hash` must not move because somebody changed the layout.
///
/// Users are out: their message is a full-width bar on purpose (see
/// `content::UserSaid`), and setting it in would eat the bar's whole point. A
/// thought is out too — it is chrome over the answer, and `· 思考 3 行` already
/// says what it is.
fn opener(kind: &str) -> Option<Span> {
    match kind {
        "assistant" => Some(Span::styled(
            format!("{} ", Caps::default().g(Glyph::ToolMark)),
            Style::new(),
        )),
        // Steps hang under the words that announced them, so what the model said
        // and what it did are told apart by the column before anything is read.
        "web_sources" | "tool_call" | "tool_image" => {
            opener("assistant").map(|mark| Span::raw(" ".repeat(mark.width())))
        }
        _ => None,
    }
}

/// How far a block of this kind is set in from the left edge, in cells.
///
/// The width of the [`opener`] and nothing else, so that "the words start where
/// the mark ends" is one fact rather than two that agree today.
fn inset(kind: &str) -> u16 {
    opener(kind).map_or(0, |mark| mark.width() as u16)
}

/// One row in from the left edge by the opener's width, never past `w`.
///
/// The opener goes on the first row that has anything on it rather than on row
/// zero: an answer may begin with a blank row of its own, and a `●` alone above
/// the answer is a mark pointing at nothing. The blank rows ahead of it still
/// take their width, invisibly, so the block stays a rectangle — which is why
/// the caller says which lead this row gets rather than leaving it to be worked
/// out here, where the rows above it are no longer in hand.
///
/// The cells carry no style, so they inherit the row's background rather than
/// naming one — the same reason [`blank_between`]'s row is [`Line::empty`].
fn set_in_row(line: &Line, lead: Span, w: u16) -> Line {
    let mut spans = Vec::with_capacity(line.spans.len() + 1);
    let inset = lead.width() as u16;
    spans.push(lead);
    spans.extend(line.spans.iter().cloned());
    // The caller rendered into `w - pad`, so this cut should never bite. It is
    // here anyway because the other half of the same promise is asserted by
    // `content_never_draws_wider_than_it_was_given`: content never exceeds the
    // width it was given, whatever the reason. Asked before cutting, because
    // `Line::truncate` copies unconditionally and this is a row of a frame.
    let mut out = Line::from_spans(spans);
    out.background = line.background;
    out.image = line.image.clone().map(|mut image| {
        image.rect.x = image.rect.x.saturating_add(inset);
        image
    });
    if out.width() > w as usize {
        out = out.truncate(w as usize);
    }
    out
}

/// Whether a row is one a person would call empty.
fn blank_row(line: &Line) -> bool {
    line.spans.iter().all(|s| s.text.trim().is_empty())
}

// How many rows the frames composed on this thread have copied into themselves.
//
// Test-only, and per-thread so a frame composed by one test is not counted
// against another. Whether a frame costs the screen or the block cannot be seen
// in what it draws — the same rows come out either way — only in the work it
// did, which is the same reason `block::LIVE_RESUMES` exists.
#[cfg(test)]
thread_local! {
    static COPIED_ROWS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// 关掉 `stream_lines` 的二分跳转，退回从最新一块逐格走动。
///
/// 等价性棘轮的两条腿之一 —— 见 `host::tests::the_jump_draws_what_the_walk_draws`。
#[cfg(test)]
pub(crate) static NO_JUMP: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Put the rows of a block that can land on the screen into the frame.
///
/// `lines` is the whole block, `rows` the window the scroll has left at — a
/// range into `lines`, already clamped to it by the caller. Only the window is
/// set in: a block may be taller than the whole rect, and the rows above it are
/// neither copied nor dropped, which is what keeps a frame's cost the screen's
/// rather than the block's.
///
/// Rows go in bottom-first: the buffer is filled from the foot of the screen up,
/// and is reversed once at the end.
fn window_into(
    out: &mut Vec<Line>,
    owner: &mut Vec<RowOwner>,
    lines: &[Line],
    rows: std::ops::Range<usize>,
    open: Option<Span>,
    w: u16,
    own: RowOwner,
) {
    let window = &lines[rows.clone()];
    #[cfg(test)]
    COPIED_ROWS.with(|n| n.set(n.get() + window.len() as u64));
    let Some(open) = open else {
        for line in window.iter().rev() {
            out.push(line.clone());
            owner.push(own);
        }
        return;
    };
    let blank = Span::styled(" ".repeat(open.width()), Style::new());
    // Which row of the window is the block's first with anything on it. Every
    // row before that one takes the margin and no mark, and a window that opens
    // below it takes the margin for all of its rows — the same rows in the same
    // order [`set_in_row`] would have been handed, block or no block.
    let marked = lines
        .iter()
        .position(|line| !blank_row(line))
        .filter(|at| *at >= rows.start)
        .map(|at| at - rows.start);
    for (i, line) in window.iter().enumerate().rev() {
        out.push(set_in_row(
            line,
            if marked == Some(i) {
                open.clone()
            } else {
                blank.clone()
            },
            w,
        ));
        owner.push(own);
    }
}

/// Whether a call may be shown behind the same lid as its neighbours.
///
/// What is out is a write or an edit, whose diff is the whole of what the row is
/// for, and what `always_open` refuses to fold: a question the person answered,
/// which is not one more step of the agent's work to be counted. A hidden block
/// is out too, but it is *transparent* rather than a divider — see [`run_from`].
///
/// A loaded skill is *in*, and it is the one this rule used to be written
/// around. With its body folded to a row, a run of calls can put that row behind
/// its lid in the compact modes. That is the trade the row's content asks for:
/// the skill is named on the summary row, and what recedes is a document the
/// agent fetched, not a change it made — see `Look::always_open`.
fn behind_a_lid(block: &crate::block::Block) -> bool {
    block.kind() == "tool_call"
        && !block.content.always_open()
        // A change is never one of a count, and nor is one refused: its
        // recovery hint is its own row.
        && !block.content.as_tool_call().is_some_and(|call| {
            call.changes_files()
                || call.loads_skill()
                || call.is_interrupted()
                || (call.name == "bash_poll" && call.idle_poll_job().is_none())
        })
}

/// Whether a block folds to the first rows of the change it made rather than to
/// a step. See `ToolCallBlock::excerpt_lines`.
fn has_excerpt(block: &crate::block::Block) -> bool {
    block
        .content
        .as_tool_call()
        .is_some_and(|call| call.has_excerpt())
}

/// Whether this slot is a call the screen actually draws, and so a member of a
/// run.
fn drawn_call(slots: &[crate::block::Slot], i: usize, pres: &Presentation) -> bool {
    !pres.leaves_out(slots[i].block()) && behind_a_lid(slots[i].block())
}

fn same_poll_run(a: &crate::block::Block, b: &crate::block::Block) -> bool {
    let Some(first) = a.content.as_tool_call() else {
        return false;
    };
    let Some(next) = b.content.as_tool_call() else {
        return false;
    };
    let job = first.idle_poll_job();
    job.is_some() && job == next.idle_poll_job() && a.at.turn == b.at.turn && first.dir == next.dir
}

/// Drawing and expansion use the same membership rule. Names only select
/// presentation; the runtime remains responsible for identity and permissions.
///
/// The default takes any steps side by side. A row for each takes only the same
/// step done over, which would say one thing several times.
fn same_tool_run(a: &crate::block::Block, b: &crate::block::Block, pres: &Presentation) -> bool {
    let (Some(first), Some(next)) = (a.content.as_tool_call(), b.content.as_tool_call()) else {
        return false;
    };
    if first.idle_poll_job().is_some() || next.idle_poll_job().is_some() {
        return same_poll_run(a, b);
    }
    a.at.turn == b.at.turn
        && match pres.tool_output {
            ToolOutput::Group => true,
            ToolOutput::Each => first.dir == next.dir && first.is_done_over_by(next),
            ToolOutput::Head => false,
        }
}

/// The run of drawn calls starting at `start`, and the slot the scan stopped on.
///
/// A block the reader cannot see is stepped over, not stopped at — a hidden
/// slot draws no rows, so it is not a seam in what was done: two calls with a
/// thought between them ran back to back, and the thought is not a reason to
/// spend a second `●` on them. Counting a hidden slot as the end of a run put
/// every call of a working session behind a lid of its own, because the model
/// thinks between calls — four calls that ran back to back, drawn as four rows
/// that each said `1`.
///
/// Anything the reader *can* see ends the run, and the model's own words
/// between two calls are the common one. A lid is drawn at the run's last
/// call, so a run drawn over its prose would put those words above the lid —
/// said, to all appearances, before any of the work the lid stands for. The
/// prose breaks the run precisely so it stays in the order it happened in.
fn run_from(
    slots: &[crate::block::Slot],
    start: usize,
    pres: &Presentation,
) -> (Vec<usize>, usize) {
    let mut members = vec![start];
    let mut j = start + 1;
    while j < slots.len() {
        if pres.leaves_out(slots[j].block()) {
            j += 1;
            continue;
        }
        if !behind_a_lid(slots[j].block()) {
            break;
        }
        if !same_tool_run(slots[start].block(), slots[j].block(), pres) {
            break;
        }
        members.push(j);
        j += 1;
    }
    (members, j)
}

/// Where the rows of a run go, at the slot they are drawn at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// In place of the step there: none is listed.
    Instead,
    /// Above it, the first one listed.
    Over,
    /// Under it: it is the run's first, and heads the run as itself. Its words
    /// would otherwise be on the screen twice, two rows apart.
    Under,
}

/// What says what a run of steps is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heading {
    /// The model's own words, right above it.
    Words,
    /// The reason of its first step, in this slot.
    Step(usize),
    /// Nothing does: the model gave neither.
    Missing,
}

/// The rows that stand for a run of steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lid {
    /// How many calls the run has. A count of *calls*, not the width of the
    /// span: a hidden block inside a run takes a slot and is not one of them.
    count: usize,
    /// What they came to.
    tally: crate::content::Tally,
    /// The calls are one step done over, drawn as that step and how many times.
    repeat: bool,
    heading: Heading,
    place: Place,
    /// The reader opened the run: every step is listed.
    open: bool,
    /// A click opens the run, rather than the step the row is drawn for.
    opens_run: bool,
}

impl Lid {
    /// One row for `count` calls that is still the step it is drawn at: looks at
    /// one background command, or one step done over.
    fn same_step(count: usize, repeat: bool) -> Self {
        Self {
            count,
            tally: Default::default(),
            repeat,
            heading: Heading::Missing,
            place: Place::Instead,
            open: false,
            opens_run: false,
        }
    }
}

/// The run a slot belongs to, when the run has a row of its own.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Run {
    /// The slot the row is drawn at: the first step listed, or the last of the
    /// run when none is. The other members that carry a run are not drawn.
    at: usize,
    lid: Lid,
}

/// Which slots a lid answers for.
///
/// A run of calls is one piece of work — four calls that each said nothing are
/// four rows of noise, and the transcript is read for what was done, not for
/// how many round trips it took. So a run of consecutive folded calls is drawn
/// as one lid: how many there were, the last command, and its result.
///
/// Ordinary runs merge only when folded. Unchanged background polls merge by
/// default in every mode, but both forms respect a call opened by the reader.
/// Membership and hand choices determine the drawing; no second history or
/// task state is kept in step.
#[derive(Default)]
struct Lids {
    /// One tag per stream slot, shared with the row index. A change to a
    /// merged run invalidates its members even if their content is frozen.
    tags: Vec<Measured>,
}

impl Lids {
    /// The row drawn at this slot for the run it is in.
    fn at(&self, i: usize) -> Option<Lid> {
        let run = self.tags.get(i)?.run?;
        (run.at == i).then_some(run.lid)
    }

    /// Whether this slot's rows were already painted by a lid.
    fn covers(&self, i: usize) -> bool {
        self.tags
            .get(i)
            .and_then(|tag| tag.run)
            .is_some_and(|r| r.at != i)
    }

    /// Whether this slot is a step listed under its run's row.
    fn nested(&self, i: usize) -> bool {
        self.tags.get(i).is_some_and(|tag| tag.nested)
    }

    fn set(&mut self, i: usize, run: Option<Run>, nested: bool, barrier: bool) {
        let tag = &mut self.tags[i];
        if tag.run != run || tag.nested != nested {
            tag.reusable = false;
            tag.run = run;
            tag.nested = nested;
        }
        tag.barrier = barrier;
    }

    /// Only the run immediately before a changed suffix can reach into it
    /// (or cease to be live). Hidden blocks are transparent. A visible
    /// non-call that stayed visible, e.g. a growing answer, still separates
    /// the same neighbours and need not revisit even that preceding run.
    fn update(
        &mut self,
        slots: &[crate::block::Slot],
        pres: &Presentation,
        activity: crate::moment::Activity,
        dirty: usize,
    ) -> usize {
        let mut from = dirty.min(slots.len());
        let still_separate = from < slots.len()
            && self.tags.get(from).is_some_and(|m| m.barrier)
            && !pres.leaves_out(slots[from].block())
            && !behind_a_lid(slots[from].block());
        if !still_separate {
            let end = from;
            for i in (0..end).rev() {
                let b = slots[i].block();
                if pres.leaves_out(b) {
                    continue;
                }
                if !behind_a_lid(b) || (from != end && !same_tool_run(b, slots[from].block(), pres))
                {
                    break;
                }
                from = i;
            }
        }
        self.tags.truncate(slots.len());
        self.tags
            .extend(slots[self.tags.len()..].iter().map(|slot| Measured {
                id: slot.block().id,
                run: None,
                nested: false,
                reusable: false,
                barrier: false,
            }));
        let mut i = from;
        while i < slots.len() {
            if !drawn_call(slots, i, pres) {
                self.set(i, None, false, !pres.leaves_out(slots[i].block()));
                i += 1;
                continue;
            }
            let (members, next) = run_from(slots, i, pres);
            let poll = slots[i]
                .block()
                .content
                .as_tool_call()
                .is_some_and(|c| c.idle_poll_job().is_some());
            // Being done: the turn is running and nothing visible follows. A
            // hidden slot contributes no rows, so it does not end that.
            //
            // By the *existence* of a later block and not by whether it draws
            // anything yet: an answer that is streaming comes and goes from one
            // frame to the next, and a run that opened and closed with it
            // flickered. Blocks only accumulate, so this never turns back.
            let live = activity == crate::moment::Activity::Working
                && !slots[next..].iter().any(|s| !pres.leaves_out(s.block()));
            let grouped = !poll && pres.tool_output == ToolOutput::Group;
            // While they are being done every step has a row, as it does where
            // steps are not grouped at all.
            let watched =
                grouped && live && !pres.open_runs.contains(&slots[members[0]].block().id);
            let parts = if watched {
                done_over(slots, members)
            } else {
                vec![members]
            };
            for (n, members) in parts.iter().enumerate() {
                let shown = if members.len() < 2 {
                    Shown::default()
                } else if grouped && !watched {
                    steps_shown(slots, members, pres)
                } else {
                    let folded = members.iter().all(|m| {
                        let id = slots[*m].block().id;
                        if poll {
                            pres.look_is_closed(id)
                        } else {
                            pres.is_block_folded(id, "tool_call")
                        }
                    });
                    Shown {
                        run: folded.then(|| Lid::same_step(members.len(), !poll)),
                        listed: Vec::new(),
                    }
                };
                let at = shown
                    .listed
                    .first()
                    .copied()
                    .unwrap_or(*members.last().expect("a run has a first member"));
                let under = shown.run.is_some_and(|lid| lid.place == Place::Under);
                // Also clear stale membership on hidden slots between calls.
                let mut calls = members.iter().copied().peekable();
                let end = parts.get(n + 1).map_or(next, |part| part[0]);
                for j in members[0]..end {
                    // A step listed under the row is drawn as itself.
                    let nested = shown.listed.contains(&j) && !(under && j == at);
                    let run = calls
                        .next_if_eq(&j)
                        .and(shown.run)
                        .map(|lid| Run { at, lid })
                        .filter(|_| j == at || !nested);
                    self.set(j, run, nested, false);
                }
            }
            i = next;
        }
        from
    }
}

/// How a run is drawn: the row that stands for it, and the steps listed under
/// that. Neither means each step is a row of its own and nothing is left out.
#[derive(Default)]
struct Shown {
    run: Option<Lid>,
    listed: Vec<usize>,
}

/// The call in a slot known to hold one.
fn call_at(slots: &[crate::block::Slot], m: usize) -> &crate::content::ToolCallBlock {
    slots[m]
        .block()
        .content
        .as_tool_call()
        .expect("a run is of calls")
}

/// A run cut into the stretches that are one step done over, most of them of one.
fn done_over(slots: &[crate::block::Slot], members: Vec<usize>) -> Vec<Vec<usize>> {
    let mut parts: Vec<Vec<usize>> = Vec::new();
    for m in members {
        let again = parts
            .last()
            .and_then(|part| part.last())
            .is_some_and(|&last| call_at(slots, last).is_done_over_by(call_at(slots, m)));
        match parts.last_mut().filter(|_| again) {
            Some(part) => part.push(m),
            None => parts.push(vec![m]),
        }
    }
    parts
}

/// Whether the model's own words are what is right above this slot. They say
/// what the steps under them are for, so those need no heading of their own.
fn words_above(slots: &[crate::block::Slot], first: usize, pres: &Presentation) -> bool {
    let turn = slots[first].block().at.turn;
    slots[..first]
        .iter()
        .rev()
        .map(|slot| slot.block())
        .find(|b| {
            // What draws nothing is not above anything, and a thought is chrome.
            let empty = b.kind() == "assistant" && b.content.growing_text().is_none();
            !pres.leaves_out(b) && b.kind() != "reasoning" && !empty
        })
        .is_some_and(|b| b.kind() == "assistant" && b.at.turn == turn)
}

/// What is drawn of a run of steps in the default view, once it is over.
///
/// All of it when the reader opened it. Otherwise the steps they opened one at a
/// time, and the ones that are not over. Everything else is the row's.
fn steps_shown(slots: &[crate::block::Slot], members: &[usize], pres: &Presentation) -> Shown {
    let call = |m: usize| call_at(slots, m);
    let mut tally = crate::content::Tally::default();
    for &m in members {
        tally.add(call(m));
    }
    let open = pres.open_runs.contains(&slots[members[0]].block().id);
    let listed: Vec<usize> = members
        .iter()
        .copied()
        .filter(|&m| {
            open || !pres.is_block_folded(slots[m].block().id, "tool_call") || call(m).is_running()
        })
        .collect();
    // One step done over is that step and how many times.
    let same = members
        .windows(2)
        .all(|pair| call(pair[0]).is_done_over_by(call(pair[1])));
    // `执行了 2 步` would say less than the two of them do.
    if !open && !same && members.len() <= NAMED_STEPS && tally.is_only_a_count() {
        return Shown::default();
    }
    // Nothing left for the row to stand for.
    if !open && listed.len() == members.len() {
        return Shown::default();
    }
    let heading = if words_above(slots, members[0], pres) {
        Heading::Words
    } else if call(members[0]).says_why() {
        Heading::Step(members[0])
    } else {
        Heading::Missing
    };
    let place = match listed.first() {
        None => Place::Instead,
        Some(&first) if heading == Heading::Step(first) => Place::Under,
        Some(_) => Place::Over,
    };
    Shown {
        run: Some(Lid {
            count: members.len(),
            tally,
            repeat: same && listed.is_empty(),
            heading,
            place,
            open,
            opens_run: true,
        }),
        listed,
    }
}

/// How many rows slot `i` contributes, in the terms the frame counts.
///
/// `None` when it draws nothing at all — off-screen by kind, behind a lid that
/// is not its last member, or an empty block. The distinction matters to the
/// walk as well as to the sum: a slot that draws no rows is not a neighbour
/// either, so the blank rows around it stay where they were.
fn lid_row(
    lids: &Lids,
    slots: &[crate::block::Slot],
    i: usize,
    ctx: &crate::block::RenderCtx,
    b: &crate::block::Block,
    pres: &Presentation,
) -> Option<SlotRows> {
    let kind = b.kind();
    if pres.leaves_out(b) {
        return None;
    }
    // A turn a rewind took back is not drawn at all: the person said it should
    // not have happened, and a screen still showing it is a conversation whose
    // visible half disagrees with the model's. What *did* happen is the
    // `Rewound` block — a marker rather than a turn's own content — which
    // survives this through [`tells_of_the_turn`].
    if pres.is_rewound(b.at.turn) && !tells_of_the_turn(kind) {
        return None;
    }
    // A block of a turn the person cancelled is one dim line, whatever its kind
    // does: what it said happened, and the model no longer sees it.
    let undone = pres.is_undone(b.at.turn) && !tells_of_the_turn(kind);
    let lid = lids.at(i);
    match lid {
        Some(lid) if lid.place == Place::Instead => {
            return Some(SlotRows {
                rows: lid_lines(slots, i, ctx, lid).len(),
                kind,
                compact_call: true,
                excerpt: false,
                lid: Some(lid),
                nested: false,
                preview: false,
                folded: false,
                undone,
            })
        }
        // Another row stands for this one.
        None if lids.covers(i) => return None,
        _ => {}
    }
    let nested = lids.nested(i);
    let own_ctx = set_in(ctx, nested);
    let mut own = if undone {
        SlotRows {
            // Asked of the content, not assumed: the count and the picture have
            // to be the same answer, and a folded block may draw two rows.
            rows: slots[i].summary_rows(&own_ctx).len(),
            kind,
            compact_call: false,
            excerpt: false,
            lid: None,
            nested: false,
            preview: false,
            folded: true,
            undone,
        }
    } else {
        own_row(slots, i, &own_ctx, b, pres)
    };
    own.nested = nested;
    if let Some(lid) = lid {
        own.rows += lid_lines(slots, i, ctx, lid).len();
        own.lid = Some(lid);
    }
    Some(own)
}

/// The room a slot has, which is less for a step listed under a row.
fn set_in(ctx: &crate::block::RenderCtx, nested: bool) -> crate::block::RenderCtx {
    crate::block::RenderCtx {
        width: ctx.width.saturating_sub(if nested { NEST } else { 0 }),
        ..*ctx
    }
}

/// The rows that stand for a run of steps at this slot.
fn lid_lines(
    slots: &[crate::block::Slot],
    i: usize,
    ctx: &crate::block::RenderCtx,
    lid: Lid,
) -> Arc<Vec<Line>> {
    if lid.repeat {
        return slots[i].repeated_rows(ctx, lid.count);
    }
    let polls = slots[i]
        .block()
        .content
        .as_tool_call()
        .and_then(|call| call.polls_line(lid.count, ctx.width));
    if let Some(polls) = polls {
        return Arc::new(vec![polls]);
    }
    let dot = lid.tally.dot();
    // In line with the words that head it, which have a mark already.
    let (heading, lead) = match lid.heading {
        Heading::Words => (None, Span::raw("")),
        Heading::Step(first) => {
            let room = Span::raw(" ".repeat(dot.width()));
            // Under the step itself, that step is the heading.
            let row = (lid.place != Place::Under)
                .then(|| call_at(slots, first).heading_line(dot, ctx.width));
            // Set apart from it, as it is from the model's own words.
            (Some(row.into_iter().chain([Line::empty()])), room)
        }
        Heading::Missing => (None, dot),
    };
    let counts = lid.tally.line(lead, lid.open, ctx.width);
    Arc::new(heading.into_iter().flatten().chain([counts]).collect())
}

/// What a slot draws of its own block.
fn own_row(
    slots: &[crate::block::Slot],
    i: usize,
    ctx: &crate::block::RenderCtx,
    b: &crate::block::Block,
    pres: &Presentation,
) -> SlotRows {
    let kind = b.kind();
    match () {
        // A call the Head mode previews: the full row count clipped to the
        // two ends plus the fold note. Measured through `rows_at` so the
        // clip and the painter's own drawing agree on where the ends fall.
        () if pres.previews(b.id, kind) => {
            let full = slots[i].rows_at(ctx).0;
            SlotRows {
                rows: head_rows(full),
                kind,
                compact_call: false,
                excerpt: false,
                lid: None,
                nested: false,
                folded: false,
                preview: full > HEAD_TOTAL,
                undone: false,
            }
        }
        () if !b.content.always_open() && pres.is_block_folded(b.id, kind) => {
            // Measured, not assumed — same reason as the undone branch above:
            // this is the number `stream_height` sums and the painter scrolls by.
            let change = slots[i].excerpt_rows(ctx);
            SlotRows {
                excerpt: change.is_some(),
                rows: change.unwrap_or_else(|| slots[i].summary_rows(ctx)).len(),
                kind,
                compact_call: kind == "tool_call" && !has_excerpt(b),
                lid: None,
                nested: false,
                folded: true,
                preview: false,
                undone: false,
            }
        }
        () => SlotRows {
            rows: slots[i].rows_at(ctx).0,
            kind,
            compact_call: kind == "tool_image" && !pres.calls_apart(),
            excerpt: false,
            lid: None,
            nested: false,
            folded: false,
            preview: false,
            undone: false,
        },
    }
}

/// The run of calls a block belongs to, itself included.
///
/// The same run `lids` would merge, asked from a block instead of from the
/// stream: one call alone for anything that is not a call, so a click on prose
/// or on a thought folds exactly what it landed on. Same membership rule — a
/// visible block stops the run, a hidden one is stepped over — because a lid
/// that says `4 个工具` and then hands over three of them is a lie about what
/// was behind it.
fn run_around(
    stream: &Stream,
    pres: &Presentation,
    id: crate::block::BlockId,
) -> Vec<crate::block::BlockId> {
    let slots = stream.slots();
    let Some(at) = stream.position_of(id) else {
        return vec![id];
    };
    if !behind_a_lid(slots[at].block()) {
        return vec![id];
    }
    // Back to the run's first call: over the members, and over the hidden slots
    // between them, stopping at the first thing that is neither.
    let mut start = at;
    let mut j = at;
    while j > 0 {
        j -= 1;
        if pres.leaves_out(slots[j].block()) {
            continue;
        }
        if !behind_a_lid(slots[j].block()) {
            break;
        }
        if !same_tool_run(slots[at].block(), slots[j].block(), pres) {
            break;
        }
        start = j;
    }
    let (members, _) = run_from(slots, start, pres);
    members.into_iter().map(|m| slots[m].block().id).collect()
}

/// One frame's split of a `Stream` region: the conversation's own rect, the
/// offset it is drawn at, and where each tail module landed.
///
/// The pane a `Stream` is given covers more than the blocks: the view modules
/// riding its tail draw inside it too, at the bottom, and the conversation's
/// rect is what is left once they have taken their rows. See
/// [`Host::pane_geometry`].
struct Pane {
    /// Scrollable viewport, including rolling tails but excluding held panels.
    scroll_rect: Rect,
    /// What the blocks are drawn into — the pane minus whatever tail rows the
    /// window still covers.
    block_rect: Rect,
    /// The offset `block_rect` is drawn at, which is `scroll` *less* the rows
    /// the tail took. Zero while any of the tail is still on screen.
    block_scroll: usize,
    /// Panels allocated below the transcript, in screen order.
    tail: Vec<(String, Rect)>,
}

/// Where the conversation's blocks are drawn on a screen of some size, and
/// which of their rows are in view — the geometry a selection is held in.
///
/// Rows are counted from the top of the conversation's rendered rows
/// (`total` of them); the window shows `[top(), top() + rect.h)`. Worked out
/// the way [`Host::compose`] draws the pane ([`Host::block_view`]), so a row
/// here and a row on screen are the same row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockView {
    pub rect: Rect,
    /// The blocks' own offset from the bottom (`Pane::block_scroll`).
    pub scroll: usize,
    pub total: usize,
}

impl BlockView {
    /// The first row in view.
    pub fn top(&self) -> usize {
        self.total
            .saturating_sub(self.scroll.saturating_add(self.rect.h as usize))
    }

    /// The last row there is, if there is one.
    pub fn last(&self) -> Option<usize> {
        self.total.checked_sub(1)
    }

    /// The conversation row drawn at screen row `y`; `None` outside the
    /// blocks' area or below the last row.
    pub fn row_at(&self, y: u16) -> Option<usize> {
        if y < self.rect.y || y >= self.rect.y.saturating_add(self.rect.h) {
            return None;
        }
        let row = self.top() + (y - self.rect.y) as usize;
        (row < self.total).then_some(row)
    }

    /// A screen column as a column of the blocks' area.
    pub fn col_at(&self, x: u16) -> u16 {
        x.saturating_sub(self.rect.x)
    }

    /// Where `(col, row)` is on screen, clamped into the visible rows: a point
    /// above the window lands at the start of the top row, one below at the end
    /// of the bottom row — so a selection reaching off screen is drawn up to the
    /// edge and no further.
    pub fn screen_of(&self, (col, row): (u16, usize)) -> (u16, u16) {
        let h = self.rect.h.max(1);
        let top = self.top();
        if row < top {
            (self.rect.x, self.rect.y)
        } else if row >= top + h as usize {
            (
                self.rect.x + self.rect.w.saturating_sub(1),
                self.rect.y + h - 1,
            )
        } else {
            (self.rect.x + col, self.rect.y + (row - top) as u16)
        }
    }
}

/// The cells a screen [`Selection`](crate::moment::Selection) can touch, as a
/// rect: the bounding box of its two ends.
///
/// The conversation's menu keeps off this so it does not hide the words it is
/// about; the projection that produces the selection is already recomputed
/// every frame, so a menu placed off this rides the words as they scroll.
fn selection_rect(sel: crate::moment::Selection) -> Rect {
    let x0 = sel.anchor.0.min(sel.head.0);
    let x1 = sel.anchor.0.max(sel.head.0);
    let y0 = sel.anchor.1.min(sel.head.1);
    let y1 = sel.anchor.1.max(sel.head.1);
    Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1)
}

/// Which block each row of the stream came from, and where the stream was.
///
/// Composing is where this is known and clicking is where it is needed, so the
/// frame leaves it behind. A click is answered from the picture that was
/// actually on screen rather than from a second, re-derived one — the two would
/// drift the moment anything scrolled between the paint and the press.
#[derive(Default)]
pub struct Hits {
    rect: Rect,
    /// One entry per row of `rect`, top to bottom.
    rows: Vec<Option<(crate::block::BlockId, &'static str)>>,
    /// The pinned prompt and the original transcript block it points to.
    prompt_header: Option<(Rect, BlockId)>,
    reasoning_toggle: Option<Rect>,
    /// Where the "back to the bottom" badge was, when it was up.
    jump: Option<Rect>,
    scrollbar: Option<crate::scrollbar::Bar>,
    turn_rail: Option<crate::turn_rail::Rail>,
    /// Where the composer was drawn, so a click in it can find a caret.
    field: Option<Rect>,
    /// Where the question panel was drawn, so a click on it can find an answer.
    ///
    /// The panel's own rect and not a per-row table: the rows inside it are the
    /// answers plus the prompt's wrapped lines, and which screen row is which
    /// answer is a fact about how the prompt wrapped — the panel already knows,
    /// and a second copy here would be a second wrapping.
    ask: Option<Rect>,
    /// Where the team panel was drawn, so a press or the pointer on a row finds
    /// the agent it switches to.
    team: Option<Rect>,
    todo: Option<Rect>,
    todo_total: usize,
    /// Where the settings panel was drawn, so a press or the pointer on a row
    /// finds the setting it changes.
    ///
    /// The rect the panel was **drawn** in, not one re-derived at the press: the
    /// panel rides the tail, so where it sits depends on how tall the modules
    /// below it turned out to be. The panel's own rect and not a per-row table,
    /// for the reason the question panel's is not one either — which screen row
    /// holds which setting is a fact about how the list was laid out at this
    /// width, and the panel already worked it out.
    settings: Option<Rect>,
    /// And the providers panel's, for the same reason.
    providers: Option<Rect>,
    /// And the plugins panel's, for the same reason.
    plugins: Option<Rect>,
    /// And the tools panel's.
    tools: Option<Rect>,
    /// And the MCP panel's.
    mcp: Option<Rect>,
    /// And the rewind panel's.
    rewind: Option<Rect>,
    /// And the resume panel's.
    resume: Option<Rect>,
    /// Where the bottom sheet was drawn — the wheel and the pointer ask.
    sheet: Option<Rect>,
    /// And the background panel's.
    bg: Option<Rect>,
    /// Where the slash menu was drawn, so a press or the pointer on a row finds
    /// the command it is on.
    ///
    /// The rect the panel was **drawn** in, not one re-derived at the press:
    /// the menu hangs off the field's top edge and its window scrolls with the
    /// cursor, so a second computation here is a whole list answering to the
    /// wrong rows. The same rule the ask panel follows.
    menu: Option<Rect>,
}

impl Hits {
    /// The block under a point, if the point is on one.
    pub fn at(&self, x: u16, y: u16) -> Option<(crate::block::BlockId, &'static str)> {
        if !self.rect.contains(x, y) {
            return None;
        }
        *self.rows.get((y - self.rect.y) as usize)?
    }

    /// Whether the point is on the badge. Checked first: it sits on top of a
    /// row of the stream, and the thing on top is the thing that was clicked.
    pub fn on_jump(&self, x: u16, y: u16) -> bool {
        self.jump.is_some_and(|r| r.contains(x, y))
    }

    /// Where the question panel was put, when it was up.
    pub fn ask_rect(&self) -> Option<Rect> {
        self.ask
    }
}

/// What a pointer press did to the open context menu.
///
/// Three outcomes rather than a bool, because "nothing was open" and "what was
/// open was not clicked" lead to different things: the first falls through to
/// the ordinary click handling, the second dismisses and *also* falls through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextClick {
    /// No menu was open.
    NotOpen,
    /// A menu was open and the press was not on it. The caller has already had
    /// it closed for them.
    Outside,
    /// The press chose an item, or dismissed the menu with nothing.
    Picked(crate::menu::Step),
}

/// Everything the screen is composed from.
pub struct Host {
    pub stream: RwLock<Stream>,
    /// Where the product keeps its data, as the launcher said
    /// (`Ports::dirs`). Set once when the screen starts; unset means a launcher
    /// that did not say — no image cache, no askpass, and `@` completion does
    /// not force-index our own project dir.
    pub dirs: std::sync::OnceLock<atomcode_capabilities::ProductDirs>,
    /// The directory the session on screen works in, as its host answered —
    /// `None` from a session switch until the answer comes. Not the process's:
    /// `/cd` starts a session somewhere else and leaves the process where it
    /// was launched. See [`Host::set_session_dir`].
    session_dir: RwLock<Option<Arc<str>>>,
    /// Slash commands, contributed by rows.
    pub commands: Arc<crate::command::Commands>,
    /// The slash menu — what to show while a command is being typed.
    ///
    /// Kept here rather than in the input module because it is two different
    /// concerns in one place: the host owns the command registry, and the menu
    /// is drawn *over* the layout rather than inside the field. A module that
    /// owned it would have to be told, and a module that draws it inside its
    /// own rect is a module that resizes the conversation when a slash is
    /// typed. Empty means nothing to suggest.
    ///
    /// A [`crate::menu::Slash`] and not a bare `Vec`: the list has a cursor
    /// now, and a cursor has to survive the redraws a keystroke causes. The
    /// host holds it for the same reason it holds the items — it is the thing
    /// that draws the panel, and what is pointed at is part of the picture.
    menu: RwLock<crate::menu::Slash>,
    /// The composer's context menu, when the secondary button opened one.
    ///
    /// Beside the slash menu and for the same reason: it is drawn *over* the
    /// layout rather than inside the field, so nothing is resized to make room
    /// for it. `None` means nothing is open.
    context_menu: RwLock<Option<crate::menu::Menu>>,
    /// At most one modal. Focus is arbitration, not composition.
    pub overlays: Arc<crate::overlay::Overlays>,
    /// Questions waiting for the person. Rendered as a live block at the foot
    /// of the stream, and given first refusal on every key while it is there.
    pub asks: Arc<crate::ask::Asks>,
    /// The password a running process is blocked on, while one is being asked
    /// for. Beside `asks` because it is the same kind of thing — something
    /// outside this screen waiting on the person — and apart from it because a
    /// password must never become a fact the way an answer does. It is typed on
    /// the composer's line and takes the keyboard from everything while it is
    /// there; see [`crate::secret`].
    pub secrets: Arc<crate::secret::Secrets>,
    /// The API key being typed into the providers panel's form, while one is.
    ///
    /// Here rather than on the form for the reason `crate::secret` keeps a
    /// password out of `Moment`: the panel lives in the moment, the moment is
    /// cloned once a frame and readable by every module, and a credential has
    /// no business travelling that road. The form carries its *length*, which
    /// is all the dots a panel draws need. It is lent to
    /// `crate::providers::key` for one press and emptied whenever a form is
    /// left — see [`Host::providers_key`].
    providers_secret: Mutex<String>,
    /// How many times each provider account's connection has been changed or
    /// deleted while this screen ran.
    ///
    /// On the host rather than on the panel: an add written after the panel
    /// closed is still checked against it, so an add aimed at a connection that
    /// has since been replaced — or an account since deleted, which the port
    /// would quietly re-create — is dropped instead of written.
    provider_generations: Mutex<std::collections::BTreeMap<String, u64>>,
    /// How many times the providers panel has been opened: each opening gets
    /// its own number (`Panel::instance`).
    provider_openings: std::sync::atomic::AtomicU64,
    /// Server rows whose add is in flight, by (account, model) — kept here
    /// rather than only on the panel, so a panel closed and opened again while
    /// a write is on its way still says 添加中… and does not send it twice.
    provider_adding: Mutex<std::collections::BTreeSet<(String, String)>>,
    /// The next token a pick out of the bottom sheet is stamped with
    /// ([`Host::sheet_key`], [`Host::settle_sheet_pick`]).
    sheet_picks: std::sync::atomic::AtomicU64,
    /// The mounted cell-grid bitmaps. The host holds the table; a row writes
    /// through `RastersSvc`, and every frame takes a snapshot of it into
    /// `Moment` for the modules to draw. See `docs/adr/0027`.
    pub rasters: Arc<crate::raster::Rasters>,
    /// The thumbnail of the composer picture the caret is at, and the picture
    /// it was made from: made once per picture, not on every frame. Holding the
    /// picture keeps its address from being reused by another one.
    attachment_preview: Mutex<
        Option<(
            Arc<atomcode_kernel::message::ImageContent>,
            Option<crate::image_preview::Thumbnail>,
        )>,
    >,
    pub modules: Arc<Modules>,
    pub layout: Arc<crate::layout::Layout>,
    pub moment: RwLock<Moment>,
    pub presentation: RwLock<Presentation>,
    /// Frames composed so far. Only counted, not kept — the surface keeps them
    /// when it is the headless one.
    painted: Mutex<u64>,
    /// What was on screen last, so a click can be answered from it.
    hits: Mutex<Hits>,
    /// The box the conversation had in the last frame.
    ///
    /// Both dimensions, and **the stream's own**, not the screen's: a block is
    /// measured at the width it is drawn at, and under a layout that does not
    /// give the stream the whole screen (`wide`) the two are not the same. The
    /// height is what the tail has to share with the conversation.
    ///
    /// Kept because `absorb` runs between frames and has to measure in the same
    /// terms the frame did.
    last_room: Mutex<Rect>,
    /// Serialises "hold the reading still while this changes".
    ///
    /// The facts arrive on the emitter's thread and the activity on the event
    /// loop's, so a turn ending can commit a fact and flip the activity at the
    /// same moment. Both change how much there is to read and both compensate
    /// for it, and two compensations for one change is a screen that jumps by
    /// the difference. One gate, held across measure-change-measure, is what
    /// makes the pair add up to one.
    pin_gate: Mutex<()>,
    /// Rows per slot, and how many have been laid down before each one.
    ///
    /// **This is the frame's row sum, asked once.** Two walks need it —
    /// `stream_height_in`, which bounds the scroll, and `stream_lines`, which
    /// fills the viewport — and both used to rebuild it from scratch on every
    /// call, which is why one wheel notch cost 17.7ms on a 1330-slot session
    /// (measured, debug, 2026-09-15): `scroll_limit` 4.1ms + `compose` 13.7ms,
    /// both O(slots) and both re-deriving the same arithmetic.
    ///
    /// All readers share one index. Stream writes mark the earliest changed
    /// slot, while the presentation revision, shape and locale guard reflow.
    row_index: Mutex<RowIndex>,
    drawn_rows: Mutex<crate::block::DrawnRows>,
    history_layout_rows: std::sync::atomic::AtomicUsize,
    /// The in-flow user bar shown while a picture is being recognised for a
    /// text-only model, before the message that carries it is logged.
    ///
    /// The person's words reach the screen the instant they submit — in the
    /// conversation flow, not the bottom strip — rather than only once the
    /// multi-second recognition finishes and the folded message is written. It is
    /// a live block on its own `echo` producer ([`Host::open_echo`]); when the
    /// real message lands from the log the transcript draws the permanent user
    /// line and this one is amended to nothing ([`Host::clear_echo`]), so replay,
    /// which never opens it, is unchanged and the two never both show.
    pending_echo: Mutex<Option<BlockId>>,
}

/// The producer id the pre-turn recognising echo writes under — its own, so
/// amending it away never touches a transcript block, and so `settle_all` on any
/// other producer leaves it alone.
const ECHO: &str = "echo";
/// The writer the `※ recap:` lines go out under ([`Host::show_recap`]).
const RECAP: &str = "recap";

/// A block amended to nothing: it draws no rows, and a slot that draws no rows is
/// not a neighbour, so the seams around where it was stay where they were
/// (`lid_row`, and the `rows > 0` guard in `row_index`). What the recognising
/// echo becomes once the real user line has arrived.
#[derive(Debug)]
struct Gone;

impl crate::block::Content for Gone {
    fn kind(&self) -> &'static str {
        ECHO
    }
    fn content_hash(&self) -> crate::block::ContentHash {
        crate::block::hash_of(&["echo-gone"])
    }
    fn lines(&self, _ctx: &crate::block::RenderCtx) -> Vec<crate::frame::Line> {
        Vec::new()
    }
}

/// The cached layout of the stream's rows, top to bottom.
///
/// Per slot, in slot order, with `None` for a slot that draws no rows. What
/// each entry holds is what a walk needs and what a walk would otherwise
/// recompute: how many rows the slot contributes, whether it is covered by a
/// merged lid (both the *last* slot of a run, which draws the lid, and its
/// earlier members, which draw nothing), and whether a blank row separates it
/// from the slot above.
struct RowIndex {
    #[cfg(test)]
    measurements: usize,
    /// Earliest measured slot, including hidden slots with no rows.
    loaded_start: usize,
    /// What the measurements below were taken under. A different width, a
    /// different terminal, or a different idea of which blocks are folded,
    /// changes the answer for *every* slot — so those invalidate the lot.
    width: u16,
    /// The other half of the width's key. Without it a block whose row count
    /// depends on what the terminal can draw would keep answering with the old
    /// count while the painter drew the new one — a scroll bound that does not
    /// match the picture, which is the "one number, two answers" failure this
    /// table exists to avoid. See [`crate::block::ShapeCaps`].
    caps: crate::block::ShapeCaps,
    /// And the language: a sentence of ours wraps where its words end.
    locale: crate::i18n::Locale,
    presentation: u64,
    /// Whether the turn was still running when this index was built. It is
    /// part of the key for the same reason the presentation revision is: a
    /// live run's lid draws the call in flight (two rows), and the turn
    /// ending collapses it to the count (one row). Only the final visible
    /// run can change this way, without any block or fold changing.
    activity: crate::moment::Activity,
    /// Group membership and measurement validity, one tag per stream slot.
    lids: Lids,
    #[cfg(test)]
    grouped_slots: usize,
    #[cfg(test)]
    summed_slots: usize,
    /// `rows[i]` — see [`SlotRows`], `None` for a slot that draws nothing.
    rows: Vec<Option<SlotRows>>,
    /// `before[i]` counts all rows ABOVE slot i, including the seam
    /// charged to the previous drawn slot. A hidden slot and the next
    /// visible one therefore have the same value. The newest-first walk's
    /// exact count is `total - before[i]` even across runs of empty slots.
    /// Changing the tail only updates that tail and the preceding seam.
    before: Vec<usize>,
    total: usize,
}

/// One slot's measurement, and what it was measured for.
///
/// The tag is what makes the index incremental, which is the difference between
/// this helping and this hurting. A streamed answer commits a fact per token,
/// and each of those settles nothing and changes one slot — so a rebuild that
/// re-measured all 1330 slots would cost more than the walk it replaced. With
/// the tag, a rebuild re-measures the slot that changed and reuses the rest.
struct Measured {
    run: Option<Run>,
    /// Listed under the row of the run it is in.
    nested: bool,
    /// The block this was measured for, so a slot reused for a different block
    /// is not mistaken for the same one.
    id: crate::block::BlockId,
    /// A settled measurement remains valid until its run or shape changes.
    reusable: bool,
    /// A visible non-member separates any runs on either side of this slot.
    barrier: bool,
}

/// What one slot contributes to the row count — and everything the painter
/// would otherwise have to ask the block for.
///
/// The `kind`, `lid` and `folded` fields are not part of the sum. They are here
/// because the walk that fills the viewport asks the block the same questions
/// this table already asked while building it: what kind it is, whether a lid
/// covers it, whether it is drawn folded. Asking the block again per slot per
/// frame is four virtual calls and several string comparisons each — 1488 times
/// a frame — and on this session that was most of the 21ms `compose` cost at
/// the top of the scroll (measured, debug, 2026-09-15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlotRows {
    /// Rows this slot draws. Zero means it is not a row of the transcript at
    /// all — hidden, or empty — and it is not a neighbour of anything either.
    rows: usize,
    /// The block's kind, kept so the walk does not call `kind()` again.
    kind: &'static str,
    /// A folded step: a row of a list, flush against the next one and against
    /// the words above it.
    compact_call: bool,
    /// Drawn as the first rows of the change it made.
    excerpt: bool,
    /// Its turn was taken back: drawn as one dim line.
    undone: bool,
    /// The row this slot draws for the run it is in, or `None`. Carried whole:
    /// the walk draws from this table, and what it puts on the screen has to be
    /// what was measured.
    lid: Option<Lid>,
    /// Set in under the row of its run ([`NEST`]).
    nested: bool,
    /// Whether this slot is drawn as a Head preview — `rows` is the clipped
    /// count and the painter has to clip the drawing the same way. `false`
    /// when the whole call fits, so no note is drawn for it.
    preview: bool,
    /// Whether it is drawn as a one-row summary.
    folded: bool,
}

impl SlotRows {
    fn blank_below(self, below: Option<Self>) -> bool {
        // Whatever the step above it takes, what a run came to is one row.
        let counts = self.lid.is_some_and(|lid| lid.place == Place::Under);
        // A run that has closed is a paragraph, not one more step of a list.
        // What is listed in it is, down to its last step.
        let in_run =
            |row: Self| row.nested || row.lid.is_some_and(|lid| lid.opens_run && !lid.repeat);
        below.is_some_and(|next| {
            let within = next.nested && next.lid.is_none();
            let list = (self.compact_call || counts) && next.compact_call;
            let flush = list && (within || !in_run(self) && !in_run(next));
            blank_between(self.kind, next.kind, !flush)
        })
    }
}

impl RowIndex {
    fn skip_from(&self, i: usize) -> usize {
        self.total - self.before[i]
    }

    fn first_at(&self, distance: usize) -> usize {
        self.before[1..].partition_point(|above| self.total - above >= distance)
    }

    /// Recompute just the changed suffix. The previous drawn block owns
    /// the joining blank. Delay writing that boundary (and any intervening
    /// hidden slots) until its next visible neighbour is known.
    fn sum_from(&mut self, first: usize) {
        let previous = (self.loaded_start..first)
            .rev()
            .find_map(|i| self.rows[i].filter(|r| r.rows > 0).map(|r| (i, r)));
        let (mut boundary, mut total, mut above) = match previous {
            Some((i, row)) => (i + 1, self.before[i] + row.rows, Some(row)),
            None => (self.loaded_start, 0, None),
        };
        #[cfg(test)]
        {
            self.summed_slots += self.rows.len() - boundary;
        }
        for i in first..self.rows.len() {
            let Some(row) = self.rows[i].filter(|r| r.rows > 0) else {
                continue;
            };
            total += usize::from(above.is_some_and(|prior| prior.blank_below(Some(row))));
            self.before[boundary..=i].fill(total);
            total += row.rows;
            above = Some(row);
            boundary = i + 1;
        }
        self.before[boundary..].fill(total);
        self.total = total;
    }

    fn measure(
        &mut self,
        slots: &[crate::block::Slot],
        i: usize,
        ctx: &crate::block::RenderCtx,
        pres: &Presentation,
    ) {
        let block = slots[i].block();
        let tag = &self.lids.tags[i];
        if tag.reusable && tag.id == block.id && slots[i].is_settled() {
            return;
        }
        #[cfg(test)]
        {
            self.measurements += 1;
        }
        let room = ctx.width.saturating_sub(inset(block.kind()));
        self.rows[i] = lid_row(
            &self.lids,
            slots,
            i,
            &crate::block::RenderCtx {
                width: room,
                ..*ctx
            },
            block,
            pres,
        );
        let tag = &mut self.lids.tags[i];
        tag.id = block.id;
        tag.reusable = slots[i].is_settled();
    }

    /// Where a newest-first walk may start, and the state it should start in.
    ///
    /// Returns `(start, skipped, below)`: the index to begin at, the rows a walk
    /// would have skipped by the time it got there, and the block
    /// below the window whose spacing it would be carrying.
    ///
    /// **The arithmetic.** `total - before[i]` is the rows at or after slot `i`,
    /// which falls as `i` rises — so it is sorted, and the boundary between
    /// "wholly below the window" and "at least partly in it" is a partition
    /// point. A slot `i` with `total - before[i] <= scroll` is *certainly*
    /// skipped by the walk: its own rows plus everything newer already fits in
    /// the scrolled-past region. That makes `m`, the first such index, a safe
    /// place to stop skipping — so the walk can begin one slot earlier and let
    /// the ordinary loop decide the boundary exactly.
    ///
    /// What this buys: the walk used to reach the viewport one slot at a time
    /// from the newest block. On a 1570-slot session that was 5.25 of the 5.37ms
    /// a frame cost at the top of the scroll (release; 20 of 20.4ms in debug),
    /// for a window 24 rows tall.
    fn jump_to(&self, scroll: usize) -> (usize, usize, Option<SlotRows>) {
        let n = self.rows.len();
        if n == 0 {
            return (0, 0, None);
        }
        // `skip_from` falls as the index rises, so "what a walk has passed by the
        // time it reaches here" is sorted and the boundary is a partition point:
        // the first slot a walk has already covered `scroll` rows before.
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.skip_from(mid) <= scroll {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        // One slot earlier than the first certainly-covered one, so the ordinary
        // loop decides the boundary exactly rather than this function guessing it.
        let start = lo.saturating_sub(1);
        let skipped = self.skip_from(start + 1);
        // What the walk would carry in `below`: the nearest slot above the
        // starting one that drew rows. A slot that draws nothing is not a
        // neighbour, so it is not an answer.
        let below =
            (start + 1..n).find_map(|i| self.rows.get(i).copied().flatten().filter(|e| e.rows > 0));
        (start, skipped, below)
    }
}

impl Host {
    /// Our own per-project dir's name, for the file index; empty when unset.
    pub fn project_dir_name(&self) -> &str {
        self.dirs
            .get()
            .map(|dirs| dirs.project_dir_name())
            .unwrap_or("")
    }

    pub fn new(modules: Arc<Modules>, layout: Region) -> Self {
        let layout_svc = Arc::new(crate::layout::Layout::new(layout));
        Self {
            stream: RwLock::new(Stream::new()),
            dirs: std::sync::OnceLock::new(),
            session_dir: RwLock::new(None),
            // Empty, like the module registry beside it. Command sets arrive as
            // rows (`crate::rows`); a Host that pre-filled this would make
            // `[[remove]] id = "tui-commands-session"` a lie.
            commands: Arc::new(crate::command::Commands::new()),
            menu: RwLock::new(crate::menu::Slash::default()),
            context_menu: RwLock::new(None),
            overlays: Arc::new(crate::overlay::Overlays::new()),
            asks: crate::ask::Asks::new(),
            secrets: crate::secret::Secrets::new(),
            providers_secret: Mutex::new(String::new()),
            provider_generations: Mutex::new(std::collections::BTreeMap::new()),
            provider_openings: std::sync::atomic::AtomicU64::new(0),
            provider_adding: Mutex::new(std::collections::BTreeSet::new()),
            sheet_picks: std::sync::atomic::AtomicU64::new(1),
            rasters: Arc::new(crate::raster::Rasters::new()),
            attachment_preview: Mutex::new(None),
            modules: modules.clone(),
            layout: layout_svc.clone(),
            moment: RwLock::new(Moment::default()),
            presentation: RwLock::new(Presentation::default_folds()),
            painted: Mutex::new(0),
            hits: Mutex::new(Hits::default()),
            last_room: Mutex::new(Rect::default()),
            pin_gate: Mutex::new(()),
            history_layout_rows: std::sync::atomic::AtomicUsize::new(usize::MAX),
            drawn_rows: Mutex::default(),
            row_index: Mutex::new(RowIndex {
                #[cfg(test)]
                measurements: 0,
                loaded_start: usize::MAX,
                width: 0,
                caps: crate::block::ShapeCaps::of(&crate::caps::Caps::default()),
                locale: crate::i18n::current_locale(),
                presentation: 0,
                activity: crate::moment::Activity::default(),
                lids: Lids::default(),
                #[cfg(test)]
                grouped_slots: 0,
                #[cfg(test)]
                summed_slots: 0,
                rows: Vec::new(),
                before: Vec::new(),
                total: 0,
            }),
            pending_echo: Mutex::new(None),
        }
    }

    /// Draw another session from here on (`docs/adr/0022` §6).
    ///
    /// Each session is a stream of its own, irreversible inside itself; moving
    /// to another is not a separator drawn into this one. So the stream, how its
    /// blocks are shown, the measurements taken of it and everything a module
    /// folded from it go, and the new session's facts start them over. The old
    /// stream is dropped rather than kept: the session it drew was replaced, and
    /// there is nothing to switch back to.
    /// Another session in place of this one: everything drawn goes, and what was
    /// waiting on this one — a question, the members — goes with it.
    pub fn switch_session(&self) {
        self.switch_view();
        // The outgoing session's directory is not the new one's: until its host
        // answers, nothing is drawn as if it were known.
        *self.session_dir.write().expect("dir poisoned") = None;
        // Nor are the `!` commands still waiting to ride the next message: they
        // ran for the session that left — after a `/cd`, in another directory —
        // and the next message goes to this one.
        self.moment
            .write()
            .expect("moment poisoned")
            .pending_context
            .clear();
        // A question brought up from a background session is not this session's:
        // it is taken back, unanswered, before the rest are refused — refusing it
        // would be deciding for somebody else's session.
        self.withdraw_any_bg_question();
        // A question belongs to a turn of the session that asked it.
        self.asks.refuse_all();
        let mut m = self.moment.write().expect("moment poisoned");
        m.members.clear();
        m.member_cwd = None;
        m.team_return = None;
        m.team_cursor = None;
        // The keyboard went with the panel: the new session's team is not up
        // yet, and a leftover `true` here would route the first keys of the new
        // conversation into a panel that is not drawn.
        m.team_keyboard = false;
        // A name belongs to the session that was named. Left behind it would be
        // the previous conversation's name over the new one's composer — and
        // over the window, which is worse, because a window is what a person
        // picks between.
        m.title = None;
        // The replacement session's mode is read from its host after switching.
        m.mode = None;
        // (`m.usage` is cleared by `switch_view`, which this calls — the one
        // view-switch choke point, also reached by `look_at`.)
    }

    /// Where the session on screen works, as its host answered: what the status
    /// row and the welcome show, and what a shell call is read against (a `cd`
    /// into it says nothing). The process's own directory is only the first
    /// guess — `/cd` moves the session, never the process.
    pub fn session_dir(&self) -> Option<Arc<str>> {
        self.session_dir.read().expect("dir poisoned").clone()
    }

    /// See [`Host::session_dir`]: set once the host has answered.
    pub fn set_session_dir(&self, dir: &str) {
        *self.session_dir.write().expect("dir poisoned") = Some(Arc::from(dir));
        self.moment.write().expect("moment poisoned").cwd = dir.to_string();
    }

    /// The screen, emptied to draw another agent of the same session — the lead
    /// or one of its members (`docs/adr/0023` §3). Their questions stay, and so
    /// does the team: only what was drawn from the one on screen goes.
    pub fn switch_view(&self) {
        *self.stream.write().expect("stream poisoned") = Stream::new();
        *self.presentation.write().expect("presentation poisoned") = Presentation::default_folds();
        *self.row_index.lock().expect("row index poisoned") = RowIndex {
            #[cfg(test)]
            measurements: 0,
            loaded_start: usize::MAX,
            width: 0,
            caps: crate::block::ShapeCaps::of(&crate::caps::Caps::default()),
            locale: crate::i18n::current_locale(),
            presentation: 0,
            activity: crate::moment::Activity::default(),
            lids: Lids::default(),
            #[cfg(test)]
            grouped_slots: 0,
            #[cfg(test)]
            summed_slots: 0,
            rows: Vec::new(),
            before: Vec::new(),
            total: 0,
        };
        for producer in self.modules.producers() {
            producer.reset();
        }
        for id in self.modules.view_ids() {
            if let Some(view) = self.modules.view(id) {
                view.reset();
            }
        }
        let mut m = self.moment.write().expect("moment poisoned");
        m.screen_epoch = m.screen_epoch.wrapping_add(1);
        m.mascot_started = None;
        m.welcome_since = None;
        m.mcp_panel = None;
        m.activity = crate::moment::Activity::Idle;
        m.scroll = crate::moment::ScrollPos::BOTTOM;
        m.selection = None;
        m.stream_selection = None;
        m.edge_scroll = None;
        m.turn_started = None;
        m.turn_started_unix_ms = None;
        m.generation = Default::default();
        m.last_turn_stop = None;
        m.quiet_since = None;
        m.provider_retry_started = None;
        m.steering.clear();
        // What a stop withdrew was taken off before this (`Host::take_stopped`);
        // the rest of the steers belong to the view being left. Lines `/queue`
        // put in the runtime's queue stay until their receipt is answered: a
        // session switch withdraws them *after* this, and the refusal has to
        // find the words to hand them back (issue #1909).
        m.queued.retain(|line| line.after_turn);
        m.withdrawn.clear();
        m.resend_withdrawn = false;
        m.stopping = false;
        m.turn_open = false;
        m.cancellation_pending = false;
        // The `正在识别图片` line belongs to a picture sent into the view being
        // left; carried across it would claim the arriving conversation is
        // recognising one it never saw. (Its own message fact clears it in the
        // common case, but that fact is dropped for an off-screen session, so
        // the switch is what takes it down here.)
        m.recognizing_image = false;
        // Same rule for a compaction running in the view being left: its summary
        // belongs to that session's log, and 正在压缩 over the arriving
        // conversation would claim it is the one waiting on a summary.
        m.compacting_since = None;
        // Both belong to the view being left, not the one arriving: the `已中断`
        // note is about a turn this session stopped, and `last_sent` is what to
        // hand back on the next Escape. Carried across a `/clear` or a member
        // switch they would draw a phantom note over — and resend a foreign
        // prompt into — a conversation that never saw either.
        m.interrupted = false;
        m.last_sent = None;
        m.todo_expanded = false;
        m.todo_offset = 0;
        m.retract = None;
        // A tip about the conversation being left (`已撤回`) is not about the
        // arriving one; copy and exit hints are about the screen and stay.
        if m.notice.as_ref().is_some_and(|notice| notice.about_view) {
            m.notice = None;
        }
        // The guess at what to say next was sampled from the conversation being
        // left. Carried across `/resume`, `/clear` or a member switch it sat in the
        // arriving session's empty composer, one Tab or → from being sent there.
        m.suggestion = None;
        // The Usage page's figures belong to the session that left: a stale
        // `fetched_at` inside the TTL would let the arriving view's reopen RIDE
        // them (the freshness contract re-asks only a stale/absent/failed page),
        // drawing the previous conversation's allowance over the new one's. This
        // is the ONE view-switch choke point — `switch_session` (`/cd`) calls it,
        // and `look_at` (member/background switch) calls it directly — so clearing
        // here covers both; a `switch_session`-only clear would leave the member
        // path riding the old figures.
        m.usage = None;
    }

    /// Which team panel row a screen point is on, when it is a row that switches
    /// — read off the rect the panel was drawn in, like [`Host::answer_row_at`].
    pub fn team_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").team.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        crate::modules::team::target_at_line(&m, (y - rect.y) as usize)
    }

    /// Whether `(x, y)` is on the team panel folded to its one line (every
    /// member idle, `modules::team::all_resting`). One row tall is how it is
    /// told: open, the panel is a header, the lead and at least one member.
    pub fn team_folded_at(&self, x: u16, y: u16) -> bool {
        self.hits
            .lock()
            .expect("hits poisoned")
            .team
            .is_some_and(|rect| rect.h == 1 && rect.contains(x, y))
    }

    /// A press on the task list. Folded, any of its rows opens it — the
    /// header that says `点击展开`, an item, and the `+N 更多` row, which is the
    /// one that most says there is more to see and was the one that did
    /// nothing. Open, only the header folds it again: the rows under it are
    /// what the wheel scrolls, and a press while reading one should not take
    /// the list away. The margin above the header is not the panel.
    pub fn toggle_todo_at(&self, x: u16, y: u16) -> bool {
        let Some(rect) = self.hits.lock().expect("hits poisoned").todo else {
            return false;
        };
        let header = rect.y + crate::modules::todo::top_margin(rect.h);
        let mut moment = self.moment.write().expect("moment poisoned");
        let hit = rect.contains(x, y)
            && if moment.todo_expanded {
                y == header
            } else {
                y >= header
            };
        if !hit {
            return false;
        }
        moment.todo_expanded = !moment.todo_expanded;
        moment.todo_offset = 0;
        true
    }

    pub fn todo_wheel(&self, x: u16, y: u16, by: i32) -> bool {
        let (rect, total) = {
            let hits = self.hits.lock().expect("hits poisoned");
            (hits.todo, hits.todo_total)
        };
        let Some(rect) = rect else {
            return false;
        };
        let mut moment = self.moment.write().expect("moment poisoned");
        if !rect.contains(x, y) || !moment.todo_expanded {
            return false;
        }
        let visible = usize::from(
            rect.h
                .saturating_sub(1 + crate::modules::todo::top_margin(rect.h)),
        );
        moment.todo_offset = moment
            .todo_offset
            .saturating_add_signed(by as isize)
            .min(total.saturating_sub(visible));
        true
    }

    /// Whether the team panel has the keyboard.
    ///
    /// Not "is a row lit": the pointer lights a row by being over it, and a
    /// panel that takes the keyboard because a mouse crossed it would eat what
    /// the person is typing. Only `Tab` sets this.
    ///
    /// And only while the panel still has rows to point at. Its rows can go
    /// out from under it — a member stopped, a background review finished while
    /// the person was on its row — and a keyboard left with a panel nobody draws
    /// swallowed every character typed after it, until an Esc nobody knew to
    /// press. The panel's own legend already asks the same question. The hold
    /// is given up rather than only ignored: a panel that comes back later —
    /// the next background task — must not come back holding the keyboard
    /// nobody handed it.
    pub fn team_focused(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if m.team_keyboard && crate::modules::team::targets(&m).is_empty() {
            m.team_keyboard = false;
            m.team_cursor = None;
        }
        m.team_keyboard
    }

    /// Whether plain Tab cycles the execution mode
    /// (`ui.mode_switch_key = "tab"`). Read live on each press, so a `/config`
    /// change takes effect without a restart — the same promise the setting's
    /// own `applies` makes.
    pub fn mode_switch_on_tab(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .mode_switch_on_tab()
    }

    /// Give the team panel the keyboard, pointing at the agent on screen. `false`
    /// when there is no team to switch between.
    pub fn focus_team(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if !crate::modules::team::running(&m) {
            return false;
        }
        m.team_collapsed = false;
        let targets = crate::modules::team::targets(&m);
        if targets.is_empty() {
            return false;
        }
        let here = targets.iter().position(|s| *s == m.viewing).unwrap_or(0);
        m.team_cursor = Some(here);
        m.team_keyboard = true;
        true
    }

    /// Point at `row` of the team panel, clamped to the rows there are.
    ///
    /// Says which row would be taken, and nothing more: a pointer that moves
    /// across the panel does not take the keyboard with it.
    pub fn point_team_at(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let last = crate::modules::team::targets(&m).len().saturating_sub(1);
        let row = row.min(last);
        if m.team_cursor == Some(row) {
            return false;
        }
        m.team_cursor = Some(row);
        true
    }

    /// The session the panel is pointing at: the row the arrows are on while it
    /// has the keyboard, the row under the pointer otherwise. `None` when it is
    /// pointing at nothing.
    pub fn team_target(&self) -> Option<String> {
        let m = self.moment.read().expect("moment poisoned");
        let cursor = m.team_cursor?;
        crate::modules::team::targets(&m).get(cursor).cloned()
    }

    /// Move the team panel's pointer by `delta` rows, clamped.
    pub fn move_team_by(&self, delta: i32) -> bool {
        let cur = self
            .moment
            .read()
            .expect("moment poisoned")
            .team_cursor
            .unwrap_or(0) as i32;
        self.point_team_at((cur + delta).max(0) as usize)
    }

    /// Hand the keyboard back to the composer. The row it was on stays lit if
    /// the pointer is still over it — pointing and typing are different things.
    pub fn unfocus_team(&self) {
        self.moment.write().expect("moment poisoned").team_keyboard = false;
    }

    /// Which turns the screen draws as taken back, and which of them a rewind
    /// took (those are not drawn at all). `true` when that changed, so the
    /// caller knows a frame is owed.
    pub fn mark_undone(
        &self,
        turns: std::collections::BTreeSet<u64>,
        rewound: std::collections::BTreeSet<u64>,
    ) -> bool {
        let changed = self
            .presentation
            .write()
            .expect("presentation poisoned")
            .set_undone(turns.clone(), rewound);
        if changed {
            let mut m = self.moment.write().expect("moment poisoned");
            m.undone = turns;
            // Both a model prediction and a todo suggestion refer to the old history.
            m.suggestion = None;
        }
        changed
    }

    /// Whether the latest turn on screen thought something that is off the
    /// screen right now.
    ///
    /// Reasoning opens hidden (`Presentation::default_folds`), and hidden means
    /// no lid either — so nothing on screen says there was any, and a person has
    /// no reason to look for the key that brings it back. This is the moment to
    /// tell them: a turn just ended, it did think, and they cannot see it.
    /// Only the latest turn, so an old session's reasoning does not raise it for
    /// a turn that had none.
    pub fn last_turn_reasoning_hidden(&self) -> bool {
        if self
            .presentation
            .read()
            .expect("presentation poisoned")
            .showing("reasoning")
            != Showing::Hidden
        {
            return false;
        }
        let stream = self.stream.read().expect("stream poisoned");
        let Some(last) = stream.slots().iter().map(|s| s.block().at.turn).max() else {
            return false;
        };
        last > 0
            && stream
                .slots()
                .iter()
                .any(|s| s.block().at.turn == last && s.block().kind() == "reasoning")
    }

    /// Show received thinking immediately, including live chunks. The return
    /// value asks the caller to explain an empty view while keeping it enabled
    /// for future chunks. Read presentation and stream without nested locks.
    pub fn toggle_reasoning(&self) -> bool {
        let opening = {
            let mut pres = self.presentation.write().expect("presentation poisoned");
            let opening = pres.showing("reasoning") != Showing::Open;
            pres.show_as(
                "reasoning",
                if opening {
                    Showing::Open
                } else {
                    Showing::Hidden
                },
            );
            opening
        };
        opening
            && !self
                .stream
                .read()
                .expect("stream poisoned")
                .slots()
                .iter()
                .any(|s| s.block().kind() == "reasoning")
    }

    /// Update one live call through its owning producer. Late/orphan activity
    /// is ignored and never becomes a notice or a persisted transcript fact.
    ///
    /// Pinned like any other row the conversation gains: the first note adds a
    /// row under a folded call, and unpinned it slid the text a scrolled-back
    /// reader was on.
    pub fn tool_progress(&self, call_id: &str, message: &str) -> bool {
        let mut taken = false;
        self.pinned(true, || {
            let mut stream = self.stream.write().expect("stream poisoned");
            taken = self.modules.producers().iter().any(|producer| {
                producer.tool_progress(call_id, message, &mut stream.writer(producer.id()))
            });
        });
        taken
    }

    /// Give each step that has been running for a while the rows that say what
    /// is running, and keep the time beside it. Called on the redraw beat.
    pub fn show_slow_calls(&self) -> bool {
        let (now, wall) = {
            let moment = self.moment.read().expect("moment poisoned");
            (moment.now, moment.unix_ms)
        };
        let mut shown = false;
        for producer in self.modules.producers() {
            for (call_id, secs) in producer.slow_calls(now, wall) {
                self.pinned(true, || {
                    let mut stream = self.stream.write().expect("stream poisoned");
                    let out = &mut stream.writer(producer.id());
                    shown |= producer.show_slow(&call_id, secs, out);
                });
            }
        }
        shown
    }

    /// Deliver one committed fact to every module, with no sequence number of
    /// its own — for a caller that has only the event. A producer that needs
    /// the number (an undo naming the turn it went back to) sees zero, which
    /// matches no fact.
    pub fn absorb(&self, fact: &SessionEvent) {
        self.absorb_logged(&LoggedEvent {
            seq: 0,
            at: 0,
            event: fact.clone(),
        });
    }

    /// Emit the first producer's presentation-only opening once per view.
    /// A paged bootstrap may render history before the agent is described;
    /// the opener still belongs above that history and all subsequent pages.
    /// It never enters the session log or model context.
    pub fn open_conversation(
        &self,
        at: crate::block::Coord,
        open: &crate::module::Opening,
    ) -> bool {
        let mut stream = self.stream.write().expect("stream poisoned");
        if stream.has_opening() {
            return false;
        }
        for producer in self.modules.producers() {
            if let Some(content) = producer.opening(at, open) {
                // Under the producer's own id: the block's `producer` field says
                // who made it, and it is what would have to settle it later.
                let mut opening = stream.history_buffer();
                opening.writer(producer.id()).emit(at, content);
                stream.prepend_opening(opening);
                drop(stream);
                self.forget_row_index();
                return true;
            }
        }
        false
    }

    /// Update the setup view without adding a transcript entry or moving history.
    pub(crate) fn refresh_opening(&self, opening: &crate::module::Opening) -> bool {
        let content = self
            .modules
            .producers()
            .iter()
            .find_map(|producer| producer.opening(crate::block::Coord::default(), opening));
        let changed = content.is_some_and(|content| {
            self.stream
                .write()
                .expect("stream poisoned")
                .replace_opening(content)
        });
        if changed {
            self.forget_row_index();
        }
        changed
    }

    /// Seed sidebars/producer indexes without presenting old transcript bodies.
    pub(crate) fn seed_history(&self, seed: &[atomcode_kernel::session::Committed]) {
        let before = self.stream.read().expect("stream poisoned").len();
        for event in seed {
            self.absorb_logged(&event.logged());
        }
        self.stream
            .write()
            .expect("stream poisoned")
            .discard_after(before);
        self.forget_row_index();
    }

    /// Old pages use an isolated transcript fold. Live producers, questions,
    /// editor state and sidebar counters are untouched.
    pub(crate) fn prepend_history(
        &self,
        seed: &[atomcode_kernel::session::Committed],
        events: &[atomcode_kernel::session::Committed],
    ) {
        let renderer = crate::modules::transcript::Transcript::default();
        let mut stream = self.stream.write().expect("stream poisoned");
        let mut older = stream.history_buffer();
        let dir = self.session_dir.read().expect("dir poisoned").clone();
        for event in seed {
            crate::module::Producer::absorb(
                &renderer,
                &event.logged(),
                &mut older.writer("transcript").in_dir(dir.clone()),
            );
        }
        older.discard_seed_blocks();
        for event in events {
            crate::module::Producer::absorb(
                &renderer,
                &event.logged(),
                &mut older.writer("transcript").in_dir(dir.clone()),
            );
        }
        older.writer("transcript").settle_all();
        let calls: Vec<_> = older
            .slots()
            .iter()
            .filter(|s| s.block().content.as_tool_call().is_some())
            .map(|s| s.block().id)
            .collect();
        stream.prepend_history(older);
        drop(stream);
        let mut presentation = self.presentation.write().expect("presentation poisoned");
        for id in calls {
            presentation.fold_by_default(id);
        }
        drop(presentation);
        self.forget_row_index();
    }

    /// Deliver one committed fact to every module, as the log carries it.
    ///
    /// Producers first, then views: a view that reacts to the same fact should
    /// see a screen whose stream already contains it.
    pub fn absorb_logged(&self, logged: &LoggedEvent) {
        let fact = &logged.event;
        {
            let mut m = self.moment.write().expect("moment poisoned");
            let now = m.now;
            m.generation.absorb(fact, now);
        }
        // Keep the committed start across replay, with a local fallback for
        // older records. Rendering subtracts only clocks injected by the host.
        match fact {
            SessionEvent::TurnStart { .. } => {
                let mut m = self.moment.write().expect("moment poisoned");
                // A new turn is a new thing on screen: an answer about the last
                // one (a take-back's receipt) must not land on it.
                m.screen_epoch = m.screen_epoch.wrapping_add(1);
                m.last_turn_stop = None;
                let now = m.now;
                m.provider_retry_started = None;
                m.turn_started = Some(now);
                m.turn_started_unix_ms = (logged.at > 0).then_some(logged.at);
                m.quiet_since = Some(now);
            }
            SessionEvent::TurnEnd { stop, .. } => {
                let mut m = self.moment.write().expect("moment poisoned");
                m.last_turn_stop = Some(*stop);
                m.turn_started = None;
                m.turn_started_unix_ms = None;
                m.quiet_since = None;
                m.provider_retry_started = None;
            }
            SessionEvent::Notice {
                notice: atomcode_harness::session::NoticeKind::ProviderRetry,
                ..
            } => {
                // Not a sign of life: a retry is the provider still saying
                // nothing, so the silence keeps counting and the live row's
                // `Esc 停止` stays up across it.
                let mut m = self.moment.write().expect("moment poisoned");
                let now = m.now;
                m.provider_retry_started.get_or_insert(now);
            }
            // The newest wins, which is the whole rule the fact carries. The window
            // title takes any name; the composer pill reads `user_set` to show only
            // a name the person chose (`/rename`), not an auto first-prompt guess.
            SessionEvent::Titled {
                title, user_set, ..
            } => {
                let mut m = self.moment.write().expect("moment poisoned");
                m.title = Some(title.clone());
                m.title_user_set = *user_set;
            }
            // What the model (or the person) produced for the turn in flight —
            // a chunk, a reply, a call, a result, an answer — is a sign of life;
            // the verb on the live row comes from the fact, how long it has been
            // since one came is this. A team member's report or note counts too:
            // the turn is hearing from somebody. Listed rather than "anything
            // else": the harness's own bookkeeping (a retry, its resume nudge,
            // the step and request headers of a continuation, usage of a
            // discarded reply, an empty truncated reply) is the provider still
            // saying nothing, and each of those restarting the count kept
            // `Esc 停止` off the row through a silence.
            SessionEvent::AssistantMessage {
                text,
                reasoning,
                tool_calls,
                ..
            } if text.is_empty() && reasoning.is_empty() && tool_calls.is_empty() => {}
            SessionEvent::UserMessage { .. }
            | SessionEvent::AssistantChunk { .. }
            | SessionEvent::AssistantMessage { .. }
            | SessionEvent::Injected {
                origin:
                    atomcode_harness::session::InjectionOrigin::Peer { .. }
                    | atomcode_harness::session::InjectionOrigin::PersonToMember { .. }
                    | atomcode_harness::session::InjectionOrigin::TeamNote { .. },
                ..
            }
            | SessionEvent::ToolStarted { .. }
            | SessionEvent::ToolResultLogged { .. }
            | SessionEvent::Asked { .. }
            | SessionEvent::Answered { .. }
            | SessionEvent::Compacted { .. } => {
                let mut m = self.moment.write().expect("moment poisoned");
                m.provider_retry_started = None;
                if m.turn_started.is_some() {
                    m.quiet_since = Some(m.now);
                }
            }
            _ => {}
        }

        // A request is the authority on the prompt it really sent, so its report
        // retires the fold record and the status row goes back to the measured
        // number. Here rather than in the status module because this is the one
        // place that sees both the fact and the reading: cleared on its own, a
        // frame could paint the pre-fold reading between the two and flash the
        // very number the fold had just taken down.
        if matches!(fact, SessionEvent::Usage { .. }) {
            self.moment
                .write()
                .expect("moment poisoned")
                .ctx_shrunk_since_reading = None;
        }

        // Pinned while the reader is holding a position: what the fact does to
        // the conversation is what moves the reading, and the reading has to
        // move with it or the same words slide out from under the same eyes. The
        // call's fold needs no pin of its own any more — it is a lid from the
        // moment it opens ([`Presentation::fold_by_default`]), so folding it is
        // not a height a fact changes. The pin stays for the other half: the
        // result landing on that lid can still change how many rows the lid
        // draws, since it carries the result (`summary_lines`).
        self.pinned(true, || {
            self.fold(logged);
        });
    }

    /// Fold one fact into every module, and into the few things the host keeps
    /// beside them.
    ///
    /// Split out of [`Host::absorb`] so that the pin can wrap it: the pin is
    /// "measure, change, measure again", and the change is this.
    fn fold(&self, logged: &LoggedEvent) {
        let fact = &logged.event;
        // What this fold appended, as the blocks themselves: a fact may open
        // several at once (one per tool call in a message), and each of them is a
        // one-row lid from here rather than from its result — see
        // [`Presentation::fold_by_default`].
        {
            let mut stream = self.stream.write().expect("stream poisoned");
            let before = stream.len();
            let dir = self.session_dir.read().expect("dir poisoned").clone();
            for p in self.modules.producers() {
                let mut w = stream.writer(p.id()).in_dir(dir.clone());
                p.absorb(logged, &mut w);
            }
            // Publish the defaults with the new slots, in the same lock
            // order as the painter. A reader must not consume the stream's
            // change marker while an opening call still has the wrong shape.
            let mut calls = stream.slots()[before..]
                .iter()
                .filter(|slot| slot.block().content.as_tool_call().is_some())
                .peekable();
            if calls.peek().is_some() {
                let mut pres = self.presentation.write().expect("presentation poisoned");
                for slot in calls {
                    pres.fold_by_default(slot.block().id);
                }
            }
        }
        for id in self.modules.view_ids() {
            if let Some(v) = self.modules.view(id) {
                v.absorb(fact);
            }
        }

        // What the person said is what an up-arrow goes back through. Folded
        // here because this is where facts land, and consecutive repeats are
        // dropped the way every shell drops them.
        if let SessionEvent::UserMessage { text, .. } = fact {
            if crate::content::review_assignment_title(text).is_some() {
                return;
            }
            // Recall the WORDS, not the picture. For a text-only model the runtime
            // folds a VL recognition into the message so the model can read it;
            // that is not what the person typed, and an up-arrow must not drop a
            // 997-char image description back into the composer.
            let typed = crate::content::split_vl_caption(text)
                .map(|(said, ..)| said)
                .unwrap_or_else(|| text.clone());
            // Nor the `!` commands that rode along — they were run, not typed.
            let typed = crate::shell::split_context(&typed).1.to_string();
            let mut m = self.moment.write().expect("moment poisoned");
            if !typed.trim().is_empty()
                && m.history.last().map(String::as_str) != Some(typed.as_str())
            {
                Arc::make_mut(&mut m.history).push(typed);
            }
        }
    }

    /// Tell the status line what the agent is doing.
    ///
    /// **Also pins the reading**, and that is the point of it living here
    /// rather than in the front end: `activity` is half of what the live line
    /// draws, and the other half is the turn — a fact that arrives through
    /// [`Host::absorb`]. Whichever of the two lands second is what changes the
    /// height, and which one that is is not settled anywhere. A pin in only one
    /// of the two routes would hold for half the moves, which is worse than not
    /// holding at all: the screen jumps on some turns and not others.
    ///
    /// `true` when it changed what the line would draw — the caller's business,
    /// because a frame for the same picture is a frame nobody needed.
    pub fn set_activity(&self, activity: crate::moment::Activity) -> bool {
        {
            let m = self.moment.read().expect("moment poisoned");
            // Fast path: nothing to change, no arm to spend, and no recognising
            // line to take down (a turn that ended before its first fact leaves
            // `activity` at Idle but the `正在识别图片` line still up).
            if m.activity == activity && !m.pending_working && !m.recognizing_image {
                return false;
            }
        }
        // Any explicit decision about what the line says supersedes a pending
        // arm — a turn that ends before its first fact (an immediate error) must
        // not leave the arm set to fire on the next turn's opening line.
        let mut visual_changed = false;
        self.pinned(true, || {
            let mut m = self.moment.write().expect("moment poisoned");
            m.pending_working = false;
            // The recognising line belongs to the gap before the turn; any real
            // activity decision is the turn arriving or ending, and ends it.
            visual_changed |= std::mem::take(&mut m.recognizing_image);
            if m.activity != activity {
                m.activity = activity;
                visual_changed = true;
            }
        });
        // A turn that ended before its first fact (an immediate error) takes the
        // recognising line down here rather than through `settle_working`; the
        // echo that stood in for the message goes with it.
        self.clear_echo();
        visual_changed
    }

    /// A picture is being recognised for a text-only model — raise the
    /// `正在识别图片` line now, before the turn that will carry the message even
    /// exists. Taken back down by [`Self::settle_working`] (the turn's first
    /// fact) or [`Self::set_activity`] (the turn ending first).
    pub fn start_recognizing(&self) -> bool {
        self.pinned(true, || {
            let mut m = self.moment.write().expect("moment poisoned");
            m.recognizing_image = true;
            // Stamp the start so the live line can show elapsed recognition time.
            m.recognizing_since = Some(m.now);
        });
        true
    }

    /// Recognition is over — the message it was reading is logged now. Takes the
    /// `正在识别图片` line down whether or not a turn start was armed, so a picture
    /// steered into a running turn (which arms nothing) still clears it. `false`
    /// when there was nothing up.
    pub fn stop_recognizing(&self) -> bool {
        if !self
            .moment
            .read()
            .expect("moment poisoned")
            .recognizing_image
        {
            return false;
        }
        self.pinned(true, || {
            self.moment
                .write()
                .expect("moment poisoned")
                .recognizing_image = false;
        });
        self.clear_echo();
        true
    }

    /// A compaction's summary started. Stamps the live strip so it can say
    /// 正在压缩 with a clock on it while the request waits.
    ///
    /// Pinned, like the recognising line, and for the same reason: the live row
    /// is content of the stream, and this raises it from nothing to the two rows
    /// ⌜live⌟ draws. That happens mid-turn as well as from idle for a
    /// `/compact` — `modules::live::doing` says so where it takes the line over
    /// — and in the idle case the row was not up before, so the height really
    /// does change. A reader scrolled back has to be moved by it.
    pub fn start_compacting(&self) -> bool {
        self.pinned(true, || {
            let mut m = self.moment.write().expect("moment poisoned");
            let now = m.now;
            m.compacting_since = Some(now);
        });
        true
    }

    /// The compaction is over, whichever way it ended — committed, refused, or
    /// interrupted by a stop. Takes the line down; `false` when nothing was up,
    /// which is the common case: a cheap fold never raises it at all.
    pub fn stop_compacting(&self) -> bool {
        if self
            .moment
            .read()
            .expect("moment poisoned")
            .compacting_since
            .is_none()
        {
            return false;
        }
        self.pinned(true, || {
            self.moment
                .write()
                .expect("moment poisoned")
                .compacting_since = None;
        });
        true
    }

    /// Put a `※ recap:` line at the foot of the conversation. The screen's
    /// alone — nothing writes it to the log — and settled as it is put there.
    pub fn show_recap(&self, text: String) {
        if text.trim().is_empty() {
            return;
        }
        let mut stream = self.stream.write().expect("stream poisoned");
        stream.writer(RECAP).emit(
            crate::block::Coord::default(),
            Arc::new(crate::content::RecapBlock(text)),
        );
    }

    /// Echo the message the person just submitted into the conversation, now,
    /// while its picture is being recognised for a text-only model — so their
    /// words are in the flow the instant they hit Enter, not held back the several
    /// seconds recognition takes.
    ///
    /// A live block on the [`ECHO`] producer: in the stream, so it sits in the
    /// conversation flow (not the bottom strip the `正在识别图片` line rides), and
    /// live, so [`Self::clear_echo`] can amend it to nothing once the real,
    /// logged user line arrives. `text` is exactly what the submit sent — the same
    /// words the transcript will later fold out of the message — so the echo and
    /// the permanent line show the same thing.
    pub fn open_echo(&self, text: String) {
        if text.is_empty() {
            return;
        }
        // Sweep any echo still up: a second image submitted before the first
        // finished recognising would otherwise leave the first one live forever,
        // a stale bar nothing takes down. One echo at a time.
        self.clear_echo();
        let id = {
            let mut stream = self.stream.write().expect("stream poisoned");
            stream.writer(ECHO).open(
                crate::block::Coord::default(),
                Arc::new(crate::content::UserSaid::new(text)),
            )
        };
        *self.pending_echo.lock().expect("echo poisoned") = Some(id);
    }

    /// Take the recognising echo down: the real user line is on screen now (or the
    /// send never became one), so the placeholder amends to nothing and settles.
    /// A no-op when there is no echo up, and on replay, which never opens one.
    pub fn clear_echo(&self) {
        let Some(id) = self.pending_echo.lock().expect("echo poisoned").take() else {
            return;
        };
        let mut stream = self.stream.write().expect("stream poisoned");
        let mut writer = stream.writer(ECHO);
        // Amend first (only a live block can be), then settle: the block stays,
        // drawing no rows, rather than lingering live to be swept at turn's end.
        writer.amend(id, Arc::new(Gone));
        writer.settle(id);
    }

    /// A turn has started: remember to raise the working line, but not yet —
    /// [`Self::settle_working`] does it once the turn's first fact is folded, so
    /// the spinner never appears above the message that started the turn
    /// (the "waiting for model, then my text shows up" ordering). Never lowers a
    /// line already up, so a steering message folding into a running turn is
    /// untouched.
    ///
    /// Also spends any `已中断` note: it belongs to the turn you stopped, and a
    /// turn is running again now. `Action::Submit` clears it for a typed send,
    /// but a turn that starts without one (a scheduled or resumed prompt) arrives
    /// here instead, and the stale note must not hang under a live turn. Draws a
    /// frame only when it actually took that note down — arming alone is
    /// invisible until the arm is spent.
    pub fn arm_working(&self) -> bool {
        let mut cleared = false;
        self.pinned(true, || {
            let mut m = self.moment.write().expect("moment poisoned");
            m.pending_working = true;
            cleared = m.interrupted;
            m.interrupted = false;
        });
        cleared
    }

    /// The turn's first fact is on screen now — raise the working line if a start
    /// was waiting on it. A no-op mid-turn (nothing armed) and for a turn whose
    /// line is already up.
    pub fn settle_working(&self) -> bool {
        if !self.moment.read().expect("moment poisoned").pending_working {
            return false;
        }
        self.pinned(true, || {
            let mut m = self.moment.write().expect("moment poisoned");
            m.pending_working = false;
            // The turn's first fact is here, so the pre-turn recognising line
            // hands over to the ordinary working line.
            m.recognizing_image = false;
            m.activity = crate::moment::Activity::Working;
        });
        // The turn's first fact — its own message — is on screen; the echo that
        // stood in for it while the picture was read hands over to it.
        self.clear_echo();
        true
    }

    /// Run `change` with the reader's place held, unconditionally.
    ///
    /// For a change the person made by pointing at something: the row they
    /// pointed at stays where it was, whether or not they are at the bottom.
    /// See [`Host::pinned`].
    pub fn held_while<F: FnOnce()>(&self, change: F) {
        self.pinned(false, change);
    }

    /// A click that folds or unfolds block `id`, pointed at on row `y` (column
    /// `x`): held like [`Host::held_while`] — and then, when it opened, moved
    /// just enough that what opened is on the screen.
    ///
    /// Holding the row alone is right for a block near the top and wrong for
    /// one near the bottom, which is where a person clicks most: the picture
    /// they just sent, the call that just ran. There the row stays put above
    /// the composer, everything it opened lands below the edge, and the only
    /// visible change is that `点击展开` went away — a click that reads as having
    /// done nothing. So the block's first row keeps its place only while what
    /// opened fits under it; past that the view follows the opening down until
    /// it fits or that row reaches the top, and it never goes past the top.
    pub fn held_open_while<F: FnOnce()>(&self, x: u16, y: u16, id: BlockId, change: F) {
        // Opening the thought being generated is watching live output, not
        // moving into history. Keep bottom-following only if the person was
        // already there; settled thoughts and a scrolled reader still pin.
        let at_bottom = self
            .moment
            .read()
            .expect("moment poisoned")
            .scroll
            .is_at_bottom();
        let follow_live = at_bottom && {
            let stream = self.stream.read().expect("stream poisoned");
            let pres = self.presentation.read().expect("presentation poisoned");
            stream.get(id).is_some_and(|slot| {
                slot.is_live()
                    && slot.block().kind() == "reasoning"
                    && pres.is_block_folded(id, "reasoning")
            })
        };
        if follow_live {
            change();
            return;
        }
        let room = *self.last_room.lock().expect("room poisoned");
        // Where the block starts on screen: the click may have landed on any of
        // its rows, and it is the first one that must stay in view.
        let on = self.block_at(x, y);
        let mut first = y;
        while first > room.y && self.block_at(x, first - 1) == on {
            first -= 1;
        }
        // Steps closed into one row open from the first of them, so that is the
        // one that takes the row they shared.
        let top = {
            let stream = self.stream.read().expect("stream poisoned");
            let pres = self.presentation.read().expect("presentation poisoned");
            let run = run_around(&stream, &pres, id);
            let looks = stream.get(id).is_some_and(|slot| {
                let call = slot.block().content.as_tool_call();
                call.is_some_and(|call| call.idle_poll_job().is_some())
            });
            match run.first() {
                Some(first)
                    if on.is_some_and(|(_, kind)| kind == STEPS_ROW)
                        || looks && pres.look_is_closed(id)
                        || pres.tool_output != ToolOutput::Group
                            && pres.is_block_folded(id, "tool_call") =>
                {
                    *first
                }
                _ => id,
            }
        };
        let grew = self.pinned_at(false, Some(top), change);
        if grew <= 0 || room.is_empty() || first < room.y || first >= room.bottom() {
            return;
        }
        let row = (first - room.y) as i64;
        let short = row + 1 + grew - room.h as i64;
        let mut down = short.clamp(0, row);
        // Opening a large block can make its prompt leave the viewport and
        // activate the header. Keep the opened lid below that reserved row.
        let mut projected = self.moment.read().expect("moment poisoned").clone();
        projected.scroll.0 = (projected.scroll.0 as i64 - down).max(0) as usize;
        let heights = self.tail_heights(room, &projected);
        let pane = Self::pane_geometry(room, projected.scroll.0, &heights);
        let reserved = i64::from(self.prompt_header(&pane, &projected).is_some());
        down = down.min((row - reserved).max(0));
        if down > 0 {
            let mut m = self.moment.write().expect("moment poisoned");
            m.scroll = crate::moment::ScrollPos((m.scroll.0 as i64 - down).max(0) as usize);
        }
    }

    /// Note words the person said that the model has not been handed yet.
    ///
    /// Called by the front end when a line is submitted during a turn. Goes
    /// through [`Host::set_steering`], so the row this adds is pinned against
    /// the reader's scroll like any other tail row — it takes a line off the
    /// conversation, and a reader studying history must not watch it slide.
    pub fn add_steering(&self, id: &str, text: &str) {
        self.add_line(id, text, false);
    }

    /// Note a line queued with `/queue` to run after the turn. Drawn from the
    /// runtime's list ([`Host::set_runtime_queue`]); kept with the steered
    /// lines so a stop hands it back the same way.
    pub fn add_queued_after_turn(&self, id: &str, text: &str) {
        self.add_line(id, text, true);
    }

    /// The runtime's queue changed. Lines this screen queued that left it
    /// (started, steered or removed, here or in another front end) stop
    /// waiting here too. A line a stop withdrew has already been moved to
    /// `withdrawn` by its `Rejected`, which the runtime sends first.
    ///
    /// A `/queue` line is not dropped for being missing from the list: a
    /// message leaving it is answered on the agent connection (`Accepted` /
    /// `Rejected`), which is not ordered with this event, and the refusal must
    /// still find the words to hand back. Only a deletion, which is never
    /// answered, lets go of it here (`removed`).
    pub fn set_runtime_queue(
        &self,
        items: Vec<atomcode_host_api::QueuedMessage>,
        removed: Vec<String>,
    ) {
        {
            let m = self.moment.read().expect("moment poisoned");
            if m.runtime_queue == items && removed.is_empty() {
                return;
            }
        }
        self.pinned(true, || {
            let mut m = self.moment.write().expect("moment poisoned");
            m.runtime_queue = items;
            m.queued
                .retain(|line| !(line.after_turn && removed.contains(&line.id)));
        });
    }

    /// Put words that did not go anywhere back in the composer, ahead of what
    /// is being typed — what a stop does with what it withdrew.
    pub fn restore_input(&self, text: &str) {
        let mut m = self.moment.write().expect("moment poisoned");
        let mut restored = text.to_string();
        if !m.input.is_empty() {
            restored.push('\n');
            restored.push_str(&m.input);
        }
        m.input = restored;
        m.caret = m.input.len();
        m.history_at = None;
        m.draft.clear();
    }

    fn add_line(&self, id: &str, text: &str, after_turn: bool) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let mut next = self
            .moment
            .read()
            .expect("moment poisoned")
            .steering
            .clone();
        if !next.is_empty() {
            next.push('\n');
        }
        next.push_str(text);
        {
            let mut m = self.moment.write().expect("moment poisoned");
            let seq = m.queued_seq;
            m.queued_seq += 1;
            m.queued.push(crate::moment::Queued {
                id: id.to_string(),
                text: text.to_string(),
                seq,
                after_turn,
            });
        }
        if after_turn {
            return;
        }
        self.set_steering(next);
    }

    /// The model has been handed everything waiting, so nothing is waiting.
    ///
    /// The whole point of the panel: it is up exactly while the person has said
    /// something and the model has not seen it. `AgentEvent::Accepted` is that
    /// moment — the turn that took a send answers under its receipt, at the
    /// boundary the inputs were folded at, which is when the transcript starts
    /// drawing them too. Clearing at the end of the turn instead would show every
    /// steering line twice.
    ///
    /// `/queue` lines stay: the runtime hands them out or back only after the
    /// turn has ended, under their own receipts (issue #1909).
    pub fn clear_steering(&self) {
        self.moment
            .write()
            .expect("moment poisoned")
            .queued
            .retain(|line| line.after_turn);
        self.set_steering(String::new());
    }

    /// The model has been handed the line sent under `id`, so it stops waiting.
    ///
    /// The runtime folds one message per step (`inbox().claim()`), so one
    /// acknowledgement names one of the lines queued, not all of them. Clearing
    /// the whole list here is what lost words: with A, B and C queued, A folded
    /// and took B and C off the list while they still sat in the inbox, so a stop
    /// that withdrew them found no queued line to claim, and only the last one
    /// came back.
    ///
    /// By receipt and not by text: the words can be rewritten on the way (an
    /// expanded paste, a picture recognised for a model that cannot see them),
    /// so pairing them back up by content took the *first* line saying something
    /// like it — which could be one still waiting, and could be the wrong one of
    /// two that say the same thing.
    ///
    /// `false` when `id` is not a queued line: some other send of this front end
    /// was taken (one this screen did not queue — a member's, a turn it did not
    /// start), and the panel does not change.
    pub fn claimed(&self, id: &str) -> bool {
        self.remove_queued(id).is_some()
    }

    /// Remove one accepted or rejected send by receipt, returning its own text.
    pub(crate) fn remove_queued(&self, id: &str) -> Option<String> {
        let (text, rest) = {
            let mut m = self.moment.write().expect("moment poisoned");
            let at = m.queued.iter().position(|queued| queued.id == id)?;
            let text = m.queued.remove(at).text;
            (text, waiting(&m.queued))
        };
        self.set_steering(rest);
        Some(text)
    }

    /// A queued line the runtime has withdrawn (`id` is the receipt it was sent
    /// under): off the panel, and kept to be handed back. `false` when `id` is
    /// not a queued line — then it is some other send, and its refusal is news.
    pub fn withdraw_queued(&self, id: &str) -> bool {
        let rest = {
            let mut m = self.moment.write().expect("moment poisoned");
            let Some(at) = m.queued.iter().position(|queued| queued.id == id) else {
                return false;
            };
            let line = m.queued.remove(at);
            // In the order they were typed, whatever order the refusals came
            // in (see `Moment::withdrawn`).
            let before = m.withdrawn.partition_point(|w| w.seq < line.seq);
            m.withdrawn.insert(before, line);
            waiting(&m.queued)
        };
        self.set_steering(rest);
        true
    }

    /// Everything a stop in progress is taking back, taken off the screen now:
    /// the lines already withdrawn, and — while the stop has yet to settle —
    /// the lines still listed, whose refusals are still to come. Oldest first.
    ///
    /// For leaving the view mid-stop. The turn's end, which settles a stop, is
    /// the view's own, and a screen showing another agent never sees it; so
    /// what the stop took back is handed over now rather than cleared with the
    /// view. The refusals still to come are remembered (`Moment::handed_back`)
    /// so they arrive as expected rather than as `没有送达`.
    pub fn take_stopped(&self) -> Vec<String> {
        let mut m = self.moment.write().expect("moment poisoned");
        let mut lines = std::mem::take(&mut m.withdrawn);
        if m.stopping {
            let pending = std::mem::take(&mut m.queued);
            for line in &pending {
                m.handed_back.insert(line.id.clone());
            }
            lines.extend(pending);
            lines.sort_by_key(|line| line.seq);
        }
        m.stopping = false;
        m.resend_withdrawn = false;
        let rest = waiting(&m.queued);
        drop(m);
        self.set_steering(rest);
        lines.into_iter().map(|line| line.text).collect()
    }

    /// Replace what is waiting, pinned. `false` when it did not change.
    fn set_steering(&self, text: String) -> bool {
        if self.moment.read().expect("moment poisoned").steering == text {
            return false;
        }
        self.pinned(true, || {
            self.moment.write().expect("moment poisoned").steering = text;
        });
        true
    }

    /// Whether a question is drawn as a panel riding the tail.
    ///
    /// One predicate, read by the two places that have to agree about it: where
    /// the question is drawn (the tail, or the foot of the stream) and what the
    /// composer does about it (steps aside, or stays). A second copy of this
    /// answer is a screen that hides the field for a panel that is not there.
    fn ask_panel_mounted(&self) -> bool {
        self.modules.view(crate::modules::ask::ID).is_some()
    }

    /// The light the window title carries: what is happening, or `None` when
    /// the person or the terminal has said not to show one.
    ///
    /// Here and not on [`crate::moment::Moment`] for one reason: the ask queue
    /// is this struct's, and a question is at its most urgent in the window
    /// between arriving and being drawn — which is exactly the window a light
    /// exists for. Everything else is folded off the moment, so the two cannot
    /// disagree about the turn.
    pub fn light(&self) -> Option<crate::text::Light> {
        let m = self.moment.read().expect("moment poisoned");
        if !m.status_dot_on() {
            return None;
        }
        Some(if self.asks.is_waiting() {
            crate::text::Light::Waiting
        } else {
            m.light()
        })
    }

    /// Bring `Moment::asking` in step with the queue, keeping the pointed-at row.
    ///
    /// The queue is the truth about whether a question is waiting; the moment is
    /// what a module renders from. They are two copies of one fact on purpose —
    /// a view module may not reach into the host — so this is where they are
    /// reconciled, and it is the only place that writes `asking`.
    ///
    /// The cursor survives the rewrite while the question is the same one: the
    /// loop syncs on every wake, and rebuilding the `Ask` from scratch each time
    /// would put the highlight back on the first answer under a pointer that had
    /// moved it.
    ///
    /// **True when a frame is owed.**
    pub fn sync_asking(&self) -> bool {
        // Without the panel, an approval still needs a sheet to track its
        // selection. Its sheet is drawn in the stream and leaves the composer up.
        let mounted = self.ask_panel_mounted();
        let waiting = self.asks.peek().filter(|(_, asked)| {
            mounted
                || asked
                    .first()
                    .is_some_and(crate::ask::Asked::is_tool_approval)
        });
        let mut m = self.moment.write().expect("moment poisoned");
        let (shown, cleared) = if mounted {
            let cleared = m.fallback_approval.take().is_some();
            (&mut m.asking, cleared)
        } else {
            let cleared = m.asking.take().is_some();
            (&mut m.fallback_approval, cleared)
        };
        match waiting {
            None => shown.take().is_some() || cleared,
            // The same request keeps its sheet — the lit row, the page, what
            // has been ticked and typed. Keyed on the request's id rather than
            // on its words: two questions worded alike are still two questions.
            Some((id, _)) if shown.as_ref().is_some_and(|had| had.id == id) => cleared,
            Some((id, asked)) => {
                let mut sheet = crate::moment::Ask::new(id, asked);
                let key = m
                    .settings
                    .rows()
                    .iter()
                    .find(|row| row.id == crate::settings::QUESTION_EDIT_KEY)
                    .map(|row| row.value.as_str())
                    .unwrap_or("ctrl+e");
                sheet.edit_key = crate::keymap::parse_question_edit_key(key)
                    .unwrap_or_else(|_| crate::surface::KeyPress::ctrl('e'));
                if mounted {
                    m.asking = Some(sheet);
                } else {
                    m.fallback_approval = Some(sheet);
                }
                true
            }
        }
    }

    /// Move the highlight to a row, by index. True when it moved.
    pub fn point_ask_at(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        m.asking.as_mut().is_some_and(|a| a.hover_at(row))
    }

    /// Give a key to the question panel, and say what it came to.
    pub fn ask_key(&self, press: crate::surface::KeyPress) -> Option<(u64, crate::ask::Step)> {
        let mut m = self.moment.write().expect("moment poisoned");
        let sheet = m
            .asking
            .as_mut()
            .filter(|sheet| !sheet.is_tool_approval())?;
        Some((sheet.id, sheet.key(press)))
    }

    pub(crate) fn approval_key(
        &self,
        presented: crate::ask::PresentedApproval,
        press: crate::surface::KeyPress,
    ) -> crate::ask::Step {
        let mut m = self.moment.write().expect("moment poisoned");
        let sheet = match m.asking.as_mut() {
            Some(sheet) => Some(sheet),
            None => m.fallback_approval.as_mut(),
        };
        let Some(sheet) =
            sheet.filter(|sheet| sheet.id == presented.id && sheet.is_tool_approval())
        else {
            return crate::ask::Step::Stay;
        };
        if press.key == crate::surface::Key::Enter
            && !presented
                .selected
                .is_some_and(|row| sheet.row_selected(row))
        {
            return crate::ask::Step::Stay;
        }
        sheet.key(press)
    }

    /// Decline approval request `id`, with no proof of what was drawn: declining
    /// is never consent. [`crate::ask::Step::Stay`] once it is no longer the one
    /// waiting.
    pub(crate) fn decline_approval(&self, id: u64) -> crate::ask::Step {
        match self.asks.peek() {
            Some((waiting, asked))
                if waiting == id && asked.iter().any(crate::ask::Asked::is_tool_approval) =>
            {
                crate::ask::Step::Deliver(vec![None; asked.len()])
            }
            _ => crate::ask::Step::Stay,
        }
    }

    pub(crate) fn click_ask(
        &self,
        row: usize,
        approval_on_screen: Option<u64>,
    ) -> Option<(u64, crate::ask::Step)> {
        let mut m = self.moment.write().expect("moment poisoned");
        let sheet = m.asking.as_mut()?;
        if sheet.option_edit().is_some()
            || (sheet.is_tool_approval() && approval_on_screen != Some(sheet.id))
        {
            return None;
        }
        sheet.point_at(row);
        Some((sheet.id, sheet.enter()))
    }

    /// Paste into the question panel's typing row. True when it took it.
    pub fn ask_paste(&self, text: &str) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        m.asking.as_mut().is_some_and(|a| a.type_text(text))
    }

    /// Ask for a password on the composer's line (`crate::secret`).
    ///
    /// The queue is the truth about whether one is being asked for; the moment
    /// is what the field draws from. Two copies of one thing on purpose — a
    /// view module may not reach into the host — so every route that changes
    /// one goes through here and changes the other, which is what keeps a field
    /// showing a prompt nobody is waiting on from being possible.
    pub fn ask_secret(&self, prompt: &str, reply: tokio::sync::oneshot::Sender<Option<String>>) {
        self.secrets.ask(prompt, reply);
        self.sync_secret();
    }

    pub(crate) fn try_ask_protected_secret(
        &self,
        prompt: &str,
        reply: tokio::sync::oneshot::Sender<Option<zeroize::Zeroizing<String>>>,
    ) -> Option<u64> {
        let id = self.secrets.try_ask_protected(prompt, reply);
        self.sync_secret();
        id
    }
    pub(crate) fn refuse_owned_secret(&self, id: u64) {
        self.secrets.refuse_owned(id);
        self.sync_secret();
    }

    /// Whether a password is being asked for. Read by the one place focus is
    /// decided, so that "who has the keyboard" and "what the field is showing"
    /// cannot be two different answers.
    pub fn secret_waiting(&self) -> bool {
        self.secrets.is_waiting()
    }

    /// Give a key to the password prompt. `true` when it closed.
    pub fn secret_key(&self, press: crate::surface::KeyPress) -> bool {
        let closed = self.secrets.key(press);
        self.sync_secret();
        closed
    }

    /// Paste into the password rather than into the draft. `true` when the
    /// prompt closed — a pasted newline is the enter that was not pressed.
    pub fn secret_paste(&self, text: &str) -> bool {
        let closed = self.secrets.paste(text);
        self.sync_secret();
        closed
    }

    /// Refuse a password still being asked for. For shutdown, and fail-closed:
    /// the `sudo` waiting on it would otherwise hold the turn open forever.
    pub fn refuse_secret(&self) {
        self.secrets.refuse();
        self.sync_secret();
    }

    /// Bring `Moment::secret` in step with the mailbox. The only place it is
    /// written, for the reason [`Host::sync_asking`] is the only place `asking`
    /// is.
    fn sync_secret(&self) {
        let asking = self.secrets.asking();
        let mut m = self.moment.write().expect("moment poisoned");
        m.secret = asking;
    }

    /// Whether the settings panel is up.
    ///
    /// Read by everything that has to agree about it: the keys' owner, and
    /// `asked_height`, which gives the composer's rows away. One question, so
    /// that a panel drawn over a composer cannot be a panel the arbitration
    /// does not know about.
    pub fn settings_open(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .settings_panel
            .is_some()
    }

    /// Pull the settings panel up, or put it away. True when it changed.
    ///
    /// Opening is idempotent rather than a toggle-by-accident: the panel keeps
    /// what was typed if it is already up, so a `/config` typed while it is open
    /// does not silently clear a search the person is in the middle of.
    pub fn toggle_settings(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.settings_panel.take() {
            Some(_) => true,
            None => {
                // The other panel goes away with it, for the reason
                // [`Host::toggle_providers`] gives: two panels a person works in
                // are two claims on one keyboard, and the one that is checked
                // second would take the composer's rows without ever seeing a
                // press. Its half-typed credential goes too.
                if m.providers_panel.take().is_some() {
                    self.providers_secret
                        .lock()
                        .expect("provider secret poisoned")
                        .clear();
                }
                m.plugins_panel = None;
                m.rewind_panel = None;
                m.mcp_panel = None;
                m.bg_panel = None;
                m.sheet = None;
                m.settings_panel = Some(crate::settings::Panel::new());
                true
            }
        }
    }

    /// Open the settings panel on `tab`, opening it if it is not already up.
    pub fn open_settings_on(&self, tab: crate::settings::Tab) {
        if !self.settings_open() {
            self.toggle_settings();
        }
        self.show_settings_tab(tab);
    }

    /// Open Config with the requested setting selected.
    pub fn open_settings_for(&self, id: &str) {
        if !self.settings_open() {
            self.toggle_settings();
        }
        let mut moment = self.moment.write().expect("moment poisoned");
        moment.settings_panel = Some(crate::settings::Panel {
            query: id.to_owned(),
            query_caret: id.len(),
            ..crate::settings::Panel::new()
        });
    }

    /// Put the settings panel away. True when it was up.
    pub fn close_settings(&self) -> bool {
        self.moment
            .write()
            .expect("moment poisoned")
            .settings_panel
            .take()
            .is_some()
    }

    /// Run one key against the settings panel.
    ///
    /// The branching lives in [`crate::settings::key`], which is pure and tested
    /// without a screen; this is the half that needs the moment — the rows the
    /// key acts on, and the panel it writes back.
    ///
    /// Returns the change to send over the seam, when the key was one that
    /// changes a setting. The caller owns the write: only it can reach the
    /// [`crate::settings::Settings`] port, and this type may not.
    /// Only [`crate::settings::Step::Set`] and
    /// [`crate::settings::Step::Reset`] ever come back here; the rest is the
    /// panel's own business and is settled above.
    pub fn settings_key(
        &self,
        press: crate::surface::KeyPress,
    ) -> (bool, Option<crate::settings::Step>) {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.settings.clone();
        let Some(panel) = m.settings_panel.as_mut() else {
            return (false, None);
        };
        let before = panel.clone();
        let step = crate::settings::key(&view, panel, press);
        let changed = *panel != before;
        match step {
            // The edit closes here rather than in the caller, so the panel that
            // is drawn is never one still holding a value that has already been
            // sent.
            step @ (crate::settings::Step::Set { .. } | crate::settings::Step::Reset { .. }) => {
                (true, Some(step))
            }
            crate::settings::Step::Close => {
                m.settings_panel = None;
                (true, None)
            }
            crate::settings::Step::Stay => (changed, None),
        }
    }

    /// Which answer a screen row belongs to, when it belongs to one.
    ///
    /// Read off the rect the panel was **drawn** in, so a click and the drawn
    /// highlight cannot disagree. The row is converted to an answer index here
    /// rather than by the caller for the same reason `menu::Menu::click` computes
    /// it from `Menu::rect`: two formulas for one layout is a panel whose rows
    /// answer to the wrong one.
    ///
    /// `None` means the point is not on an answer — beside the panel, on its
    /// prompt, above the first row — and the caller decides what that means.
    pub fn answer_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").ask.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let ask = m.asking.as_ref()?;
        let vp = crate::moment::Viewport::new(rect, &m);
        let geom = crate::modules::ask::geometry(ask, &vp);
        geom.answer_at((y - rect.y) as usize)
    }

    /// Which page tab is under this cell, when one is.
    ///
    /// Read off the rect the panel was **drawn** in, like every other hit test
    /// here, and answered only on the panel's **first row**: the tabs live there
    /// and nowhere else, so a press three rows down must not switch pages
    /// because the cell happens to line up with a tab's column.
    ///
    /// `None` when the panel is down, when the point is not on it, when it is
    /// not the header row, or when the cell is on the title or the gaps between
    /// tabs — those are not tabs, and a press on them is a press on the panel.
    pub fn settings_tab_at(&self, x: u16, y: u16) -> Option<crate::settings::Tab> {
        let rect = *self.hits.lock().expect("hits poisoned").settings.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        let row = crate::modules::settings::geometry(&m, &vp).header_row()?;
        if (y - rect.y) as usize != row {
            return None;
        }
        crate::modules::settings::tab_at((x - rect.x) as usize)
    }

    /// Which inner page is under the pointer, when the pointer is on the row
    /// that carries them.
    ///
    /// Read off the same layout the frame drew with, the way every other hit
    /// test on this panel is: the inner row moves with the page's chrome, and a
    /// hit test that assumed a fixed screen row would answer for whatever
    /// happened to be there instead.
    pub fn settings_stats_page_at(&self, x: u16, y: u16) -> Option<crate::settings::StatsPage> {
        let rect = *self.hits.lock().expect("hits poisoned").settings.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        let row = crate::modules::settings::geometry(&m, &vp).pages_row()?;
        if (y - rect.y) as usize != row {
            return None;
        }
        crate::modules::settings::stats_page_at((x - rect.x) as usize)
    }

    /// Show one of a page's inner pages. True when it changed.
    pub fn show_stats_page(&self, page: crate::settings::StatsPage) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.settings_panel.as_mut() else {
            return false;
        };
        if panel.stats == page {
            return false;
        }
        panel.stats = page;
        // A different page, read from its top — the same rule the arrows follow.
        panel.scroll = 0;
        true
    }

    /// Show a page. True when it changed.
    ///
    /// The same `Panel::show` the keyboard reaches, so a click and a tab press
    /// cannot come to mean different things — including the part where a page
    /// switch gives up a field with the keyboard, which is why this goes through
    /// the panel rather than setting the tab itself.
    pub fn show_settings_tab(&self, tab: crate::settings::Tab) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.settings_panel.as_mut() {
            Some(panel) => panel.show(tab),
            None => false,
        }
    }

    /// Point the settings panel at a row, by index. True when it moved.
    ///
    /// Clamped to the rows the *filtered* list has, because that is what
    /// `settings_row_at` returns an index into: a pointer on the last row of a
    /// search that matched two settings means the second of those two, not the
    /// second of the catalog.
    pub fn point_settings_at(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        // Both reads first, because the borrow of `settings_panel` has to end
        // before it can be borrowed mutably: with no panel up, or no row to
        // point at, there is nothing to move and the answer is `false`.
        let rows = match m.settings_panel.as_ref() {
            Some(panel) => m.settings.matching(&panel.query).len(),
            None => return false,
        };
        match m.settings_panel.as_mut() {
            Some(panel) => panel.point_at(row, rows),
            None => false,
        }
    }

    /// Which setting a screen row belongs to, when it belongs to one.
    ///
    /// The same rule as [`Host::answer_row_at`], and for the same reason: read
    /// off the rect the panel was **drawn** in, so a click and the drawn
    /// highlight cannot come from two different arrangements of one list. The
    /// panel's height depends on the current page and the available terminal
    /// rows, so the painted frame is the source for this hit test.
    ///
    /// `None` when the panel is not up, when the point is not on it, or when it
    /// is on a row that is not a setting — the search box, the blank above the
    /// list, the legend. An edit in progress answers `None` too: the keyboard is
    /// already in that field, and a press would only move the highlight out from
    /// under the person's hands.
    ///
    /// "The panel is not up" is not checked here, and that is deliberate rather
    /// than an omission: [`crate::modules::settings::geometry`] lays out no rows
    /// at all without a panel to lay out, so it already answers `None` for a
    /// rect left over from an older frame — and a second check here would be the
    /// same fact stated twice, which is how the two come to disagree. The
    /// criterion that pins it is `a_click_missing_the_panel_hits_nothing`.
    /// Scroll the settings panel under the pointer, and say whether it took it.
    ///
    /// Only when the pointer is actually over the panel: a wheel anywhere else belongs to
    /// the conversation, which is the thing people scroll all day. Answering
    /// every wheel event while the panel happened to be open would take the
    /// wheel away from the transcript the panel does not even cover.
    pub fn settings_wheel(&self, x: u16, y: u16, by: i32) -> bool {
        let over = self
            .hits
            .lock()
            .expect("hits poisoned")
            .settings
            .is_some_and(|rect| rect.contains(x, y));
        if !over {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let count = m
            .settings_panel
            .as_ref()
            .map_or(0, |panel| m.settings.matching(&panel.query).len());
        let Some(panel) = m.settings_panel.as_mut() else {
            return false;
        };
        if panel.tab == crate::settings::Tab::Config {
            // The status-row picker is a list of its own: the wheel walks it,
            // not the settings hidden under it.
            if let Some(editor) = panel.footer.as_mut() {
                let key = match by < 0 {
                    true => crate::surface::Key::Up,
                    false => crate::surface::Key::Down,
                };
                for _ in 0..by.unsigned_abs() {
                    editor.key(crate::surface::KeyPress::plain(key));
                }
                return true;
            }
            if panel.editing.is_none() && panel.keybindings.is_none() {
                panel.move_by(by, count);
                panel.pending_reset = None;
            }
            return true;
        }
        // Clamped at the top here and at the bottom where the rows are counted:
        // this side does not know how long the page is.
        panel.scroll = match by < 0 {
            true => panel.scroll.saturating_sub(by.unsigned_abs() as usize),
            false => panel.scroll.saturating_add(by as usize),
        };
        true
    }

    pub fn settings_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").settings.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        let geom = crate::modules::settings::geometry(&m, &vp);
        geom.setting_at((y - rect.y) as usize)
    }

    /// Whether the providers panel is up.
    pub fn providers_open(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .providers_panel
            .is_some()
    }

    /// Pull the providers panel up, or put it away. True when it changed.
    ///
    /// Opening it puts the settings panel away. They are the same kind of thing
    /// — a panel a person works their configuration in — and two of them up at
    /// once would be two claims on one keyboard: the key routing decides focus
    /// in one place (`docs/adr/0022`), and a second panel under the first would
    /// take its rows without ever seeing a press.
    ///
    /// Opening is idempotent rather than a toggle-by-accident, the same bargain
    /// [`Host::toggle_settings`] strikes: a `/provider` typed while it is open
    /// keeps what was typed into it.
    pub fn toggle_providers(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.providers_panel.take() {
            Some(_) => {
                self.providers_secret
                    .lock()
                    .expect("provider secret poisoned")
                    .clear();
                true
            }
            None => {
                // Nothing to draw it with is a refusal, not an empty panel: a
                // panel that is "up" while its module is unmounted would take
                // the composer's rows and every key and show neither.
                if !self.modules.has_view(crate::modules::providers::ID) {
                    return false;
                }
                m.settings_panel = None;
                m.plugins_panel = None;
                m.tools_panel = None;
                m.rewind_panel = None;
                m.mcp_panel = None;
                m.bg_panel = None;
                m.sheet = None;
                let mut panel = crate::providers::Panel::new();
                panel.instance = self
                    .provider_openings
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    + 1;
                m.providers_panel = Some(panel);
                true
            }
        }
    }

    /// Open the providers panel on its 模型 list, opening it if it is not
    /// already up. What `/model` lands on.
    ///
    /// Opening-if-closed rather than a toggle: `/model` means "show me the
    /// models", never "hide them if they happen to be up". Returns false only
    /// when there is nothing to draw the panel with — the same refusal
    /// [`Self::toggle_providers`] gives — so the caller can say so.
    pub fn open_providers_on_models(&self) -> bool {
        if !self.providers_open() && !self.toggle_providers() {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.providers.clone();
        if let Some(panel) = m.providers_panel.as_mut() {
            if panel.form.take().is_some() {
                self.providers_secret
                    .lock()
                    .expect("provider secret poisoned")
                    .clear();
            }
            panel.from_models = false;
            panel.show(crate::providers::Screen::Models);
            view.settle_cursor(panel);
        }
        true
    }

    /// Open the providers panel on the effort levels a model declares, opening
    /// the panel if it is not already up.
    ///
    /// What a model switch lands on when the model has levels to pick: the same
    /// panel, one layer down — the rows are drawn by the panel's own list
    /// (`Panel::efforts`), so this is a state to put it in, not a second
    /// surface to open. Returns false only when there is nothing to draw the
    /// panel with, the same refusal [`Self::toggle_providers`] gives.
    pub fn open_providers_for_effort(&self, model: String, levels: Vec<String>) -> bool {
        if !self.providers_open() && !self.toggle_providers() {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.providers_panel.as_mut() else {
            return false;
        };
        // 页签先落到模型页:`show` 会顺手清掉挑强度那一层,所以它必须在
        // `efforts` 之前跑 —— 否则手打 `/model <id>` 进来时页签停在账号页,
        // Esc 退一层会落到账号列表上。
        panel.show(crate::providers::Screen::Models);
        panel.efforts = Some(crate::providers::EffortPick { model, levels });
        panel.query.clear();
        panel.cursor = 0;
        true
    }

    /// Put the providers panel away. True when it was up.
    ///
    /// Forgets the key that was being typed into it, wherever the close came
    /// from: a credential that outlived the form it was typed into would be sent
    /// with whatever was saved next.
    pub fn close_providers(&self) -> bool {
        let gone = self
            .moment
            .write()
            .expect("moment poisoned")
            .providers_panel
            .take()
            .is_some();
        if gone {
            self.providers_secret
                .lock()
                .expect("provider secret poisoned")
                .clear();
        }
        gone
    }

    /// Put what the launcher read into the moment. True when it changed.
    pub fn show_providers(&self, view: crate::providers::ProvidersView) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if m.providers == view {
            return false;
        }
        // The models list sorts around the one in use, so a list read while the
        // panel is up can move every row; the cursor follows what it pointed at
        // rather than staying on a row number now holding another model.
        let before = std::mem::replace(&mut m.providers, view);
        let moment = &mut *m;
        if let Some(panel) = moment.providers_panel.as_mut() {
            crate::providers::follow_cursor(&before, &moment.providers, panel);
        }
        true
    }

    /// The request an unsaved Ollama connection's listing has to answer.
    pub fn provider_discovery_id(&self) -> Option<u64> {
        let m = self.moment.read().expect("moment poisoned");
        match m.providers_panel.as_ref()?.form.as_ref()? {
            crate::providers::Form::Account(form) => form.discovery.as_ref().map(|d| d.id),
            crate::providers::Form::Model(_) => None,
        }
    }

    /// The request `account`'s listing has to answer, while the panel waits
    /// for one.
    pub fn provider_listing_request(&self, account: &str) -> Option<u64> {
        let m = self.moment.read().expect("moment poisoned");
        m.providers_panel.as_ref()?.discovery_request(account)
    }

    pub fn provider_draft_discovered(
        &self,
        request: u64,
        listed: Result<Vec<crate::providers::Discovered>, String>,
    ) {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(crate::providers::Form::Account(form)) =
            m.providers_panel.as_mut().and_then(|p| p.form.as_mut())
        else {
            return;
        };
        if let Some(discovery) = form.discovery.as_mut().filter(|d| d.id == request) {
            discovery.result = Some(listed);
        }
    }

    /// A listing for `account` came back. Taken only when it answers the
    /// request the panel is waiting on: one asked for a connection since
    /// replaced must not fill the page of the new one. True when taken.
    pub fn providers_discovered(
        &self,
        account: &str,
        request: u64,
        listed: Result<Vec<crate::providers::Discovered>, String>,
    ) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.providers.clone();
        let Some(panel) = m.providers_panel.as_mut() else {
            return false;
        };
        panel.discovered(&view, account, request, listed)
    }

    /// Walk into a just-added account's page. The listing the connect form
    /// already fetched fills it when there is one; else the page asks, and the
    /// step to send for that is returned.
    pub fn enter_provider_detail(
        &self,
        account: &str,
        listed: Option<Vec<crate::providers::Discovered>>,
    ) -> Option<crate::providers::Step> {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.providers.clone();
        let panel = m.providers_panel.as_mut()?;
        panel.show(crate::providers::Screen::Detail(account.to_string()));
        let step = panel.start_discovery(account);
        let request = panel.discovery_request(account)?;
        let step = match listed {
            Some(listed) => {
                panel.discovered(&view, account, request, Ok(listed));
                None
            }
            None => Some(step),
        };
        view.settle_cursor(panel);
        // On a fresh page the first model to add is the row to be on.
        let listed = view.listed(panel);
        if let Some(at) = listed
            .iter()
            .position(|row| matches!(row, crate::providers::Listed::Available(_)))
        {
            panel.cursor = at;
        }
        step
    }

    /// The account's connection was saved (`deleted: false`) or it was deleted.
    /// Either way what was listed for it and every add in flight against it
    /// belong to the old connection: the generation moves, so a late add is
    /// dropped. A page left on a deleted account goes back to the list; a page
    /// on an edited one asks its endpoint again, and that step is returned.
    pub fn provider_account_changed(
        &self,
        account: &str,
        deleted: bool,
    ) -> Option<crate::providers::Step> {
        *self
            .provider_generations
            .lock()
            .expect("provider generations poisoned")
            .entry(account.to_string())
            .or_insert(0) += 1;
        // Adds in flight against the old connection are dropped when they land
        // (the generation moved): nothing of them is still on its way.
        self.provider_adding
            .lock()
            .expect("provider adding poisoned")
            .retain(|(a, _)| a != account);
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.providers.clone();
        let panel = m.providers_panel.as_mut()?;
        panel.forget_account(account);
        if panel.screen != crate::providers::Screen::Detail(account.to_string()) {
            return None;
        }
        if deleted {
            panel.show(crate::providers::Screen::Providers);
            view.settle_cursor(panel);
            return None;
        }
        Some(panel.start_discovery(account))
    }

    /// How many times `account`'s connection has changed: an add records it
    /// when it is sent and is dropped if it moved before the write.
    pub fn provider_generation(&self, account: &str) -> u64 {
        self.provider_generations
            .lock()
            .expect("provider generations poisoned")
            .get(account)
            .copied()
            .unwrap_or(0)
    }

    /// An add from a server row came back: clear its in-flight mark and, on a
    /// failure, leave why on the row. True when the panel had marked it.
    pub fn provider_add_settled(
        &self,
        account: &str,
        model: &str,
        outcome: Result<(), String>,
    ) -> bool {
        self.provider_adding
            .lock()
            .expect("provider adding poisoned")
            .remove(&(account.to_string(), model.to_string()));
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.providers_panel.as_mut() else {
            return false;
        };
        panel.add_settled(account, model, outcome)
    }

    /// Keep the panel's 「添加并使用」 in step: the person has no model to talk
    /// to — first run, or the one they had stopped answering after a sign-out —
    /// and no add holds the claim (`claim_free`). The host decides both; the
    /// panel only draws and keys by the answer.
    ///
    /// The adds in flight are put back on it too: a panel opened again while
    /// one is still being written has to say so, and refuse it a second time.
    pub fn sync_provider_auto_use(&self, claim_free: bool) -> bool {
        let adding = self
            .provider_adding
            .lock()
            .expect("provider adding poisoned")
            .clone();
        let mut m = self.moment.write().expect("moment poisoned");
        let recovering = m.model_setup_required || m.unready.is_some();
        let Some(panel) = m.providers_panel.as_mut() else {
            return false;
        };
        let want = recovering && claim_free;
        let moved = panel.auto_use != want || panel.adding != adding;
        panel.auto_use = want;
        panel.adding = adding;
        moved
    }

    /// Whether the person has no model to talk to: first run, or the one they
    /// had stopped answering (signed out, say).
    pub fn provider_recovering(&self) -> bool {
        let m = self.moment.read().expect("moment poisoned");
        m.model_setup_required || m.unready.is_some()
    }

    /// A server row's add was sent.
    pub fn provider_add_started(&self, account: &str, model: &str) {
        self.provider_adding
            .lock()
            .expect("provider adding poisoned")
            .insert((account.to_string(), model.to_string()));
    }

    /// The panel's opening number, while it is up.
    pub fn provider_instance(&self) -> Option<u64> {
        let m = self.moment.read().expect("moment poisoned");
        m.providers_panel.as_ref().map(|panel| panel.instance)
    }

    /// The panel is now waiting on this add-and-use.
    pub fn await_provider_switch(&self, request: u64, account: &str, model: &str) {
        let mut m = self.moment.write().expect("moment poisoned");
        if let Some(panel) = m.providers_panel.as_mut() {
            panel.awaiting_switch = Some((request, account.to_string(), model.to_string()));
            panel.switch_error = None;
        }
    }

    /// The add-and-use `request` ended without a switch to wait for.
    pub fn clear_provider_switch(&self, request: u64) {
        let mut m = self.moment.write().expect("moment poisoned");
        if let Some(panel) = m.providers_panel.as_mut() {
            if panel.awaiting_switch.as_ref().map(|a| a.0) == Some(request) {
                panel.awaiting_switch = None;
            }
        }
    }

    /// The answer to add-and-use `request` came back. It may close the panel
    /// (switched) or put the cursor on the added row with why (refused) only
    /// when the panel up is the very opening that sent it, still on that
    /// account's page and still waiting on it — any other panel, form or
    /// draft is left exactly as it is, and the answer is only said. True when
    /// the panel was the one.
    pub fn provider_switch_answer(
        &self,
        request: u64,
        instance: u64,
        account: &str,
        id: &str,
        refused: Option<&str>,
    ) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.providers.clone();
        let waiting = m.providers_panel.as_ref().is_some_and(|panel| {
            panel.instance == instance
                && panel.screen == crate::providers::Screen::Detail(account.to_string())
                && panel.awaiting_switch.as_ref().map(|a| a.0) == Some(request)
        });
        if !waiting {
            return false;
        }
        // Something opened on the page while it waited is the person at work —
        // a form, the reasoning levels of another model, a model card: the
        // answer stops being waited on and is only said, and what they are in
        // the middle of (half-typed fields and key included) stays as it is.
        let busy = |p: &crate::providers::Panel| {
            p.form.is_some() || p.efforts.is_some() || p.card.is_some()
        };
        if let Some(panel) = m.providers_panel.as_mut().filter(|p| busy(p)) {
            panel.awaiting_switch = None;
            if let Some(why) = refused {
                panel.switch_error = Some((id.to_string(), why.to_string()));
            }
            return false;
        }
        match refused {
            None => {
                m.providers_panel = None;
                self.providers_secret
                    .lock()
                    .expect("provider secret poisoned")
                    .clear();
            }
            Some(why) => {
                let Some(panel) = m.providers_panel.as_mut() else {
                    return false;
                };
                panel.awaiting_switch = None;
                panel.switch_error = Some((id.to_string(), why.to_string()));
                if let Some(at) = view.listed(panel).iter().position(|row| {
                    matches!(row, crate::providers::Listed::Configured(i)
                        if view.models().get(*i).is_some_and(|m| m.id == id))
                }) {
                    panel.cursor = at;
                }
            }
        }
        true
    }

    /// Whether a form is up over the providers panel.
    pub fn provider_form_open(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .providers_panel
            .as_ref()
            .is_some_and(|panel| panel.form.is_some())
    }

    /// Restore an unsuccessful write without asking the person to type again.
    pub fn restore_provider_form(&self, mut panel: crate::providers::Panel, key: Option<String>) {
        let count = key.as_deref().unwrap_or_default().chars().count();
        match panel.form.as_mut() {
            Some(crate::providers::Form::Account(form)) => form.key_len = count,
            Some(crate::providers::Form::Model(_)) | None => {}
        }
        let mut m = self.moment.write().expect("moment poisoned");
        if m.providers_panel.is_some() {
            m.providers_panel = Some(panel);
            *self
                .providers_secret
                .lock()
                .expect("provider secret poisoned") = key.unwrap_or_default();
        }
    }

    /// Run one key against the providers panel: the panel it writes back, and
    /// the write to send over the seam when the key asked for one.
    ///
    /// The key being typed is lent for the press and never leaves this method
    /// except inside the [`Step`](crate::providers::Step) that carries it to the
    /// port — which is the whole reason the string lives on the host rather than
    /// on the form.
    pub fn providers_key(
        &self,
        press: crate::surface::KeyPress,
    ) -> (bool, Option<crate::providers::Step>) {
        let (card_columns, card_height) = self
            .hits
            .lock()
            .expect("hits poisoned")
            .providers
            .map(|rect| (rect.w as usize, rect.h as usize))
            .unwrap_or((80, 21));
        let card_width = card_columns.saturating_sub(2).max(1);
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.providers.clone();
        let mut secret = self
            .providers_secret
            .lock()
            .expect("provider secret poisoned");
        let Some(panel) = m.providers_panel.as_mut() else {
            return (false, None);
        };
        if let Some(card) = &mut panel.card {
            card.clamp(&view, card_width, card_height);
        }
        let before = panel.clone();
        let step = crate::providers::key(&view, panel, &mut secret, press);
        if let Some(card) = &mut panel.card {
            card.clamp(&view, card_width, card_height);
        }
        let changed = *panel != before;
        match step {
            crate::providers::Step::Stay => (changed, None),
            crate::providers::Step::Close => {
                m.providers_panel = None;
                secret.clear();
                (true, None)
            }
            // A write, a switch or a delete: the panel has already put its form
            // away, so what is drawn next is never a form holding something that
            // has been sent.
            step => (true, Some(step)),
        }
    }

    /// The wheel over the providers panel walks its list.
    ///
    /// The cursor *is* the scroll here: the window is drawn around it
    /// (`crate::modules::providers::window`), so there is no second offset that
    /// could disagree with where the highlight is — which is the bug a panel
    /// with both a cursor and a scroll always eventually has.
    pub fn providers_wheel(&self, x: u16, y: u16, by: i32) -> bool {
        let over = self
            .hits
            .lock()
            .expect("hits poisoned")
            .providers
            .is_some_and(|rect| rect.contains(x, y));
        if !over {
            return false;
        }
        let (card_columns, card_height) = self
            .hits
            .lock()
            .expect("hits poisoned")
            .providers
            .map(|rect| (rect.w as usize, rect.h as usize))
            .unwrap_or((80, 21));
        let card_width = card_columns.saturating_sub(2).max(1);
        let mut m = self.moment.write().expect("moment poisoned");
        let card_view = m.providers.clone();
        if let Some(card) = m
            .providers_panel
            .as_mut()
            .and_then(|panel| panel.card.as_mut())
        {
            card.clamp(&card_view, card_width, card_height);
            card.scroll = if by < 0 {
                card.scroll.saturating_sub(by.unsigned_abs() as usize)
            } else {
                card.scroll.saturating_add(by as usize)
            };
            card.clamp(&card_view, card_width, card_height);
            return true;
        }

        let rows = match m.providers_panel.as_ref() {
            // A form has no list to walk, and a wheel over it must not scroll
            // the conversation behind it either — it is still the panel's.
            Some(panel) if panel.form.is_some() => return true,
            Some(panel) => m.providers.listed(panel).len(),
            None => return false,
        };
        let Some(panel) = m.providers_panel.as_mut() else {
            return false;
        };
        let want = match by < 0 {
            true => panel.cursor.saturating_sub(by.unsigned_abs() as usize),
            false => panel.cursor.saturating_add(by as usize),
        };
        panel.point_at(want, rows);
        true
    }

    /// Put a paste into whatever the providers panel has the keyboard on.
    ///
    /// The composer is not on screen while the panel is up, so a paste that fell
    /// through to it would be text typed into a field nobody can see — which is
    /// where it went until this existed.
    pub fn providers_paste(&self, text: &str) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let mut secret = self
            .providers_secret
            .lock()
            .expect("provider secret poisoned");
        let Some(panel) = m.providers_panel.as_mut() else {
            return false;
        };
        crate::providers::paste(panel, &mut secret, text)
    }

    /// Action buttons share the panel's rendered geometry and keyboard dispatch.
    pub fn providers_action_at(&self, x: u16, y: u16) -> Option<crate::surface::KeyPress> {
        let rect = self.hits.lock().expect("hits poisoned").providers?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        crate::modules::providers::action_at(&m, &vp, (x - rect.x) as usize, (y - rect.y) as usize)
    }

    /// Which listed row is under the pointer, when it is on one.
    ///
    /// Read off the rect the panel was **drawn** in, for the reason
    /// [`Host::settings_row_at`] is: the tail's split decides where the panel
    /// sits, and a formula that re-derived it would be a second layout to keep
    /// in step with the one on screen.
    pub fn providers_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self
            .hits
            .lock()
            .expect("hits poisoned")
            .providers
            .as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        crate::modules::providers::geometry(&m, &vp).listed_at((y - rect.y) as usize)
    }

    /// The listed row the panel's cursor is on, while no form is up.
    pub fn providers_cursor(&self) -> Option<usize> {
        let m = self.moment.read().expect("moment poisoned");
        m.providers_panel
            .as_ref()
            .filter(|panel| panel.form.is_none())
            .map(|panel| panel.cursor)
    }

    /// Point the panel at a listed row. True when it moved.
    pub fn point_providers_at(&self, row: usize) -> bool {
        let m = &mut *self.moment.write().expect("moment poisoned");
        let rows = match m.providers_panel.as_ref() {
            Some(panel) => m.providers.listed(panel).len(),
            None => return false,
        };
        match m.providers_panel.as_mut() {
            Some(panel) => panel.point_at(row, rows),
            None => false,
        }
    }

    // ---- the plugins panel -------------------------------------------------
    //
    // The same dozen methods the providers panel has, and deliberately the same
    // shape: three panels a person works in, one way of opening them, one way of
    // routing a key into them, one way of finding the row a click landed on. A
    // third panel that invented its own would be a third place to fix the next
    // thing any of them gets wrong.

    /// Whether the plugins panel is up.
    pub fn plugins_open(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .plugins_panel
            .is_some()
    }

    /// Pull the plugins panel up, or put it away. True when it changed.
    ///
    /// Opening it puts the other two away, for the reason
    /// [`Host::toggle_providers`] gives, and is idempotent: a `/plugin` typed
    /// while it is open keeps what was typed into it.
    pub fn toggle_plugins(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.plugins_panel.take() {
            Some(_) => true,
            None => {
                // Nothing to draw it with is a refusal, not an empty panel — the
                // same bargain `toggle_providers` strikes.
                if !self.modules.has_view(crate::modules::plugins::ID) {
                    return false;
                }
                m.settings_panel = None;
                if m.providers_panel.take().is_some() {
                    self.providers_secret
                        .lock()
                        .expect("provider secret poisoned")
                        .clear();
                }
                m.tools_panel = None;
                m.rewind_panel = None;
                m.mcp_panel = None;
                m.bg_panel = None;
                m.sheet = None;
                m.plugins_panel = Some(crate::plugins::Panel::new());
                true
            }
        }
    }

    /// Put the plugins panel away. True when it was up.
    pub fn close_plugins(&self) -> bool {
        self.moment
            .write()
            .expect("moment poisoned")
            .plugins_panel
            .take()
            .is_some()
    }

    /// Put what the launcher read into the moment. True when it changed.
    pub fn show_plugins(&self, view: crate::plugins::PluginsView) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if m.plugins == view {
            return false;
        }
        m.plugins = view;
        true
    }

    /// Say that a job is running, or that it is over.
    ///
    /// Set before the work is sent out and cleared when it lands, so the panel
    /// has something true to draw for the seconds a `git clone` takes — and so
    /// the keys that would start a second one are swallowed while the first is
    /// still going (`crate::plugins::key`).
    pub fn plugins_busy(&self, busy: Option<crate::plugins::Busy>) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.plugins_panel.as_mut() else {
            return false;
        };
        if panel.busy == busy {
            return false;
        }
        panel.busy = busy;
        true
    }

    /// Run one key against the plugins panel: the panel it writes back, and the
    /// work to send over the seam when the key asked for some.
    pub fn plugins_key(
        &self,
        press: crate::surface::KeyPress,
    ) -> (bool, Option<crate::plugins::Step>) {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.plugins.clone();
        let Some(panel) = m.plugins_panel.as_mut() else {
            return (false, None);
        };
        let before = panel.clone();
        let step = crate::plugins::key(&view, panel, press);
        let changed = *panel != before;
        match step {
            crate::plugins::Step::Stay => (changed, None),
            crate::plugins::Step::Close => {
                m.plugins_panel = None;
                (true, None)
            }
            step => (true, Some(step)),
        }
    }

    /// The wheel over the plugins panel walks its list.
    pub fn plugins_wheel(&self, x: u16, y: u16, by: i32) -> bool {
        let over = self
            .hits
            .lock()
            .expect("hits poisoned")
            .plugins
            .is_some_and(|rect| rect.contains(x, y));
        if !over {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = match m.plugins_panel.as_ref() {
            // A form or a running job has no list to walk, and the wheel is
            // still the panel's — it must not scroll the conversation behind it.
            Some(panel) if panel.form.is_some() || panel.busy.is_some() => return true,
            Some(panel) => m.plugins.listed(panel).len(),
            None => return false,
        };
        let Some(panel) = m.plugins_panel.as_mut() else {
            return false;
        };
        let want = match by < 0 {
            true => panel.cursor.saturating_sub(by.unsigned_abs() as usize),
            false => panel.cursor.saturating_add(by as usize),
        };
        panel.point_at(want, rows);
        true
    }

    /// Put a paste into whatever the plugins panel has the keyboard on.
    ///
    /// The composer is not on screen while the panel is up, so a paste that fell
    /// through to it would be text typed into a field nobody can see — and a
    /// marketplace URL is exactly the thing people paste.
    pub fn plugins_paste(&self, text: &str) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.plugins_panel.as_mut() else {
            return false;
        };
        crate::plugins::paste(panel, text)
    }

    /// Show a page, by index. True when it moved.
    pub fn show_plugins_tab(&self, tab: crate::plugins::Tab) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.plugins_panel.as_mut() {
            Some(panel) => panel.show(tab),
            None => false,
        }
    }

    /// Which page is under the pointer, when it is on the header row.
    pub fn plugins_tab_at(&self, x: u16, y: u16) -> Option<crate::plugins::Tab> {
        let rect = *self.hits.lock().expect("hits poisoned").plugins.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        let header = crate::modules::plugins::geometry(&m, &vp).header_row()?;
        if (y - rect.y) as usize != header {
            return None;
        }
        crate::modules::plugins::tab_at(&m, (x - rect.x) as usize)
    }

    /// Which listed row is under the pointer.
    pub fn plugins_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").plugins.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        crate::modules::plugins::geometry(&m, &vp).listed_at((y - rect.y) as usize)
    }

    /// Point the panel at a listed row. True when it moved.
    pub fn point_plugins_at(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = match m.plugins_panel.as_ref() {
            Some(panel) => m.plugins.listed(panel).len(),
            None => return false,
        };
        match m.plugins_panel.as_mut() {
            Some(panel) => panel.point_at(row, rows),
            None => false,
        }
    }

    // ---- the tools panel ---------------------------------------------------
    //
    // The fourth panel, and deliberately the same dozen methods: one way of
    // opening, one way of routing a key, one way of finding the row a click
    // landed on. A fourth panel that invented its own would be a fourth place
    // to fix the next thing any of them gets wrong.

    /// Whether the tools panel is up.
    pub fn tools_open(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .tools_panel
            .is_some()
    }

    /// Pull the tools panel up, or put it away. True when it changed.
    pub fn toggle_tools(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.tools_panel.take() {
            Some(_) => true,
            None => {
                if !self.modules.has_view(crate::modules::tools::ID) {
                    return false;
                }
                m.settings_panel = None;
                m.plugins_panel = None;
                if m.providers_panel.take().is_some() {
                    self.providers_secret
                        .lock()
                        .expect("provider secret poisoned")
                        .clear();
                }
                m.rewind_panel = None;
                m.mcp_panel = None;
                m.bg_panel = None;
                m.sheet = None;
                m.tools_panel = Some(crate::tools::Panel::new());
                true
            }
        }
    }

    /// Put the tools panel away. True when it was up.
    pub fn close_tools(&self) -> bool {
        self.moment
            .write()
            .expect("moment poisoned")
            .tools_panel
            .take()
            .is_some()
    }

    /// Put what the host answered into the moment. True when it changed.
    pub fn show_tools(&self, view: crate::tools::ToolsView) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if m.tools == view {
            return false;
        }
        m.tools = view;
        true
    }

    /// Say that a switch is on its way there and back, or that it landed.
    pub fn tools_busy(&self, busy: Option<crate::tools::Busy>) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.tools_panel.as_mut() else {
            return false;
        };
        if panel.busy == busy {
            return false;
        }
        panel.busy = busy;
        true
    }

    /// Say what the last key came to, when it came to something worth reading.
    pub fn tools_note(&self, note: Option<String>) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.tools_panel.as_mut() else {
            return false;
        };
        if panel.note == note {
            return false;
        }
        panel.note = note;
        true
    }

    /// Run one key against the tools panel: the panel it writes back, and the
    /// work to send over the seam when the key asked for some.
    pub fn tools_key(&self, press: crate::surface::KeyPress) -> (bool, Option<crate::tools::Step>) {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.tools.clone();
        let Some(panel) = m.tools_panel.as_mut() else {
            return (false, None);
        };
        let before = panel.clone();
        let step = crate::tools::key(&view, panel, press);
        let changed = *panel != before;
        match step {
            crate::tools::Step::Stay => (changed, None),
            crate::tools::Step::Close => {
                m.tools_panel = None;
                (true, None)
            }
            step => (true, Some(step)),
        }
    }

    /// The wheel over the tools panel walks its list.
    pub fn tools_wheel(&self, x: u16, y: u16, by: i32) -> bool {
        let over = self
            .hits
            .lock()
            .expect("hits poisoned")
            .tools
            .is_some_and(|rect| rect.contains(x, y));
        if !over {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = match m.tools_panel.as_ref() {
            // A switch in flight has no list to walk, and the wheel is still the
            // panel's — it must not scroll the conversation behind it.
            Some(panel) if panel.busy.is_some() => return true,
            Some(panel) => m.tools.listed(panel).len(),
            None => return false,
        };
        let Some(panel) = m.tools_panel.as_mut() else {
            return false;
        };
        let want = match by < 0 {
            true => panel.cursor.saturating_sub(by.unsigned_abs() as usize),
            false => panel.cursor.saturating_add(by as usize),
        };
        panel.point_at(want, rows);
        true
    }

    /// Put a paste into the tools panel's search box: a tool name is exactly
    /// the thing that arrives by paste, and the composer is not on screen.
    pub fn tools_paste(&self, text: &str) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.tools_panel.as_mut() else {
            return false;
        };
        crate::tools::paste(panel, text)
    }

    /// Which listed row is under the pointer.
    pub fn tools_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").tools.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        crate::modules::tools::geometry(&m, &vp).row_at((y - rect.y) as usize)
    }

    /// Point the panel at a listed row. True when it moved.
    pub fn point_tools_at(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = match m.tools_panel.as_ref() {
            Some(panel) => m.tools.listed(panel).len(),
            None => return false,
        };
        match m.tools_panel.as_mut() {
            Some(panel) => panel.point_at(row, rows),
            None => false,
        }
    }

    /// Whether the pointer is over the current-session MCP switch.
    pub fn mcp_switch_at(&self, x: u16, y: u16) -> bool {
        let rect = *self
            .hits
            .lock()
            .expect("hits poisoned")
            .mcp
            .as_ref()
            .unwrap_or(&crate::frame::Rect::sized(0, 0));
        if !rect.contains(x, y) {
            return false;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        crate::modules::mcp::geometry(&m, &vp).is_session_switch((y - rect.y) as usize)
    }

    /// Which row of the MCP panel is under the pointer.
    ///
    /// 列表层是**服务器**的第几行,详情层是**动作**的第几行——正是 `Panel::cursor`
    /// 在两级上各自的含义,所以 `point_mcp_at` 能把它直接交给 `point_at`。
    pub fn mcp_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").mcp.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        crate::modules::mcp::geometry(&m, &vp).row_at((y - rect.y) as usize)
    }

    /// Point the MCP panel at a row. True when it moved.
    ///
    /// 两级不是同一个索引空间:光标在列表层走服务器、在详情层走动作,所以夹的
    /// 上界要照当前这一级算。
    pub fn point_mcp_at(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = {
            let Some(panel) = m.mcp_panel.as_ref() else {
                return false;
            };
            // 有动作在外面跑着:指针不许挪光标,和键盘一致(`key` 在 busy 时只认
            // Esc)。挪了不会发出动作,但屏上的高亮和状态对不上。
            if panel.busy.is_some() {
                return false;
            }
            match panel.level {
                crate::mcp::Level::List => m.mcp.listed(panel).len(),
                crate::mcp::Level::Detail => {
                    let Some(detail) = m.mcp.detail_for(panel.detail_for.as_deref()) else {
                        return false;
                    };
                    panel.actions(detail).len()
                }
            }
        };
        match m.mcp_panel.as_mut() {
            Some(panel) => panel.point_at(row, rows),
            None => false,
        }
    }

    /// 一次点击,返回**要不要动手**(按 Enter)。
    ///
    /// 两次才算动手,而且必须**同级同行**——照 rewind 面板的办法:这一层下面的动作
    /// 里有停用、登出、取消信任,单击就执行太便宜了。而「同级同行」不是多余的严:
    /// 进出详情会让同一格底下换一套东西(列表第 8 行是第 3 台服务器,详情第 8 行是
    /// 第 1 个动作),只比行号的话,双击列表那一格、第二下正好落在一个**还没画出来**
    /// 的动作行上——那就是一条单击执行危险动作的路。
    pub fn mcp_click(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let (level, server, cap) = {
            let Some(panel) = m.mcp_panel.as_ref() else {
                return false;
            };
            // 有动作在外面跑着:指针不动手,和键盘一致。
            if panel.busy.is_some() {
                return false;
            }
            match panel.level {
                crate::mcp::Level::List => (panel.level, None, m.mcp.listed(panel).len()),
                crate::mcp::Level::Detail => {
                    let Some(detail) = m.mcp.detail_for(panel.detail_for.as_deref()) else {
                        return false;
                    };
                    // 哪一台是身份的一部分:A 的第 0 行和 B 的第 0 行不是同一个动作。
                    let server = Some(detail.name.clone());
                    (panel.level, server, panel.actions(detail).len())
                }
            }
        };
        let Some(panel) = m.mcp_panel.as_mut() else {
            return false;
        };
        let here = (level, server, row);
        let again = panel.clicked.as_ref() == Some(&here);
        panel.point_at(row, cap);
        // 要动手了:记下的那一下就算用掉了,不能给下一次单击当背书。
        panel.clicked = if again { None } else { Some(here) };
        again
    }

    // ---- the rewind panel ---------------------------------------------------
    //
    // The fifth panel, and deliberately the same dozen methods as the other
    // four. What is different is only what it is *for*: the other four change
    // what this build is, and this one takes back what it did.

    /// Whether the rewind panel is up.
    pub fn rewind_open(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .rewind_panel
            .is_some()
    }

    /// Pull the rewind panel up, or put it away. True when it changed.
    pub fn toggle_rewind(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.rewind_panel.take() {
            Some(_) => true,
            None => {
                // Nothing to draw it with is a refusal, not an empty panel — the
                // same bargain the other four strike.
                if !self.modules.has_view(crate::modules::rewind::ID) {
                    return false;
                }
                m.settings_panel = None;
                m.plugins_panel = None;
                m.tools_panel = None;
                if m.providers_panel.take().is_some() {
                    self.providers_secret
                        .lock()
                        .expect("provider secret poisoned")
                        .clear();
                }
                m.mcp_panel = None;
                m.bg_panel = None;
                m.sheet = None;
                m.rewind_panel = Some(crate::rewind::Panel::new());
                true
            }
        }
    }

    /// Put the rewind panel away. True when it was up.
    pub fn close_rewind(&self) -> bool {
        self.moment
            .write()
            .expect("moment poisoned")
            .rewind_panel
            .take()
            .is_some()
    }

    /// Put what the host answered into the moment, and rest the cursor on
    /// "(current)". True when it changed.
    ///
    /// **The cursor goes back to the bottom on every answer**, including the one
    /// that follows a rewind: the list it was pointing into is not the list that
    /// came back, and a cursor left at row 3 of a shorter list is a panel aimed
    /// at whatever slid under it.
    pub fn show_rewind(&self, view: crate::rewind::RewindView) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = view.rows();
        let mut changed = false;
        if m.rewind != view {
            m.rewind = view;
            changed = true;
        }
        if let Some(panel) = m.rewind_panel.as_mut() {
            let was = panel.cursor;
            panel.rest_at_current(rows);
            changed |= panel.cursor != was;
        }
        changed
    }

    /// Say that a rewind is on its way there and back, or that it landed.
    pub fn rewind_busy(&self, busy: Option<crate::rewind::Busy>) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.rewind_panel.as_mut() else {
            return false;
        };
        if panel.busy == busy {
            return false;
        }
        panel.busy = busy;
        true
    }

    /// Say what the last key came to, when it came to something worth reading.
    pub fn rewind_note(&self, note: Option<String>) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.rewind_panel.as_mut() else {
            return false;
        };
        if panel.note == note {
            return false;
        }
        panel.note = note;
        true
    }

    /// Run one key against the rewind panel: the panel it writes back, and the
    /// work to send over the seam when the key asked for some.
    pub fn rewind_key(
        &self,
        press: crate::surface::KeyPress,
    ) -> (bool, Option<crate::rewind::Step>) {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.rewind.clone();
        let Some(panel) = m.rewind_panel.as_mut() else {
            return (false, None);
        };
        let before = panel.clone();
        let step = crate::rewind::key(&view, panel, press);
        let changed = *panel != before;
        match step {
            crate::rewind::Step::Stay => (changed, None),
            crate::rewind::Step::Close => {
                m.rewind_panel = None;
                (true, None)
            }
            step => (true, Some(step)),
        }
    }

    /// The wheel over the rewind panel walks its list.
    pub fn rewind_wheel(&self, x: u16, y: u16, by: i32) -> bool {
        let over = self
            .hits
            .lock()
            .expect("hits poisoned")
            .rewind
            .is_some_and(|rect| rect.contains(x, y));
        if !over {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = match m.rewind_panel.as_ref() {
            // A rewind in flight has no list to walk, and the wheel is still the
            // panel's — it must not scroll the conversation behind it.
            Some(panel) if panel.busy.is_some() => return true,
            Some(_) => m.rewind.rows(),
            None => return false,
        };
        let Some(panel) = m.rewind_panel.as_mut() else {
            return false;
        };
        let want = match by < 0 {
            true => panel.cursor.saturating_sub(by.unsigned_abs() as usize),
            false => panel.cursor.saturating_add(by as usize),
        };
        panel.point_at(want, rows);
        true
    }

    /// Which row of the list is under the pointer — a turn, or "(current)".
    pub fn rewind_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").rewind.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        crate::modules::rewind::geometry(&m, &vp).row_at((y - rect.y) as usize)
    }

    /// Point the panel at a row. True when it moved.
    pub fn point_rewind_at(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = match m.rewind_panel.as_ref() {
            Some(_) => m.rewind.rows(),
            None => return false,
        };
        match m.rewind_panel.as_mut() {
            Some(panel) => panel.point_at(row, rows),
            None => false,
        }
    }

    // ---- the resume panel -----------------------------------------------------

    /// Whether the resume panel is up.
    pub fn resume_open(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .resume_panel
            .is_some()
    }

    /// Bring the resume panel up (idempotent), putting away any other panel a
    /// hand works in. `/resume` means "show me the sessions", never "hide them
    /// if they happen to be up" — so it opens rather than toggles. False only
    /// when there is nothing to draw it with (the module was not mounted).
    pub fn open_resume(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if m.resume_panel.is_some() {
            return true;
        }
        if !self.modules.has_view(crate::modules::resume::ID) {
            return false;
        }
        m.settings_panel = None;
        if m.providers_panel.take().is_some() {
            self.providers_secret
                .lock()
                .expect("provider secret poisoned")
                .clear();
        }
        m.plugins_panel = None;
        m.tools_panel = None;
        m.rewind_panel = None;
        m.mcp_panel = None;
        m.bg_panel = None;
        m.sheet = None;
        m.resume_preview = None;
        m.resume_panel = Some(crate::resume::Panel::new());
        true
    }

    /// Put the resume panel away. True when it was up.
    pub fn close_resume(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        m.resume_preview = None;
        m.resume_panel.take().is_some()
    }

    /// Put the sessions the host answered into the moment, and rest the cursor at
    /// the top: the list it was pointing into is not the list that came back.
    pub fn show_resume(&self, view: crate::resume::ResumeView) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let mut changed = false;
        if m.resume != view {
            m.resume = view;
            m.resume_preview = None;
            changed = true;
        }
        if let Some(panel) = m.resume_panel.as_mut() {
            if panel.cursor != 0 {
                panel.cursor = 0;
                changed = true;
            }
        }
        changed
    }

    /// The session the arrows are on, if the panel is up.
    pub fn resume_selected(&self) -> Option<String> {
        let m = self.moment.read().expect("moment poisoned");
        m.resume
            .selected(m.resume_panel.as_ref()?)
            .map(|s| s.id.clone())
    }

    /// Which session still needs its last words fetched, and mark it as being
    /// fetched.
    ///
    /// While the same row stays selected, key repeats reuse its pending
    /// request or answer.
    pub(crate) fn resume_preview_wanted(&self) -> Option<(String, u64)> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(selected) = m
            .resume_panel
            .as_ref()
            .and_then(|panel| m.resume.selected(panel))
        else {
            m.resume_preview = None;
            return None;
        };
        if m.resume_preview
            .as_ref()
            .is_some_and(|preview| preview.session == selected.id)
        {
            return None;
        }
        let id = selected.id.clone();
        let request = NEXT.fetch_add(1, Ordering::Relaxed);
        m.resume_preview = Some(crate::resume::Preview {
            session: id.clone(),
            request,
            lines: None,
        });
        Some((id, request))
    }

    fn current_resume_preview(m: &Moment, id: &str, request: u64) -> bool {
        m.resume_preview
            .as_ref()
            .is_some_and(|preview| preview.request == request && preview.session == id)
            && m.resume_panel
                .as_ref()
                .and_then(|panel| m.resume.selected(panel))
                .is_some_and(|selected| selected.id == id)
    }

    pub(crate) fn resume_preview_is_current(&self, id: &str, request: u64) -> bool {
        Self::current_resume_preview(&self.moment.read().expect("moment poisoned"), id, request)
    }

    /// An older request for the same row is stale too after leaving and returning.
    pub(crate) fn show_resume_preview(&self, id: &str, request: u64, lines: Vec<String>) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if !Self::current_resume_preview(&m, id, request) {
            return false;
        }
        m.resume_preview.as_mut().expect("current preview").lines = Some(lines);
        true
    }

    /// Take a session out of the list the panel is showing.
    ///
    /// Called when the host said it is gone. The screen does not ask for the
    /// list again: it was just told what changed, and a second answer to the
    /// same question is another chance for the two to disagree. The cursor
    /// stays where it is (clamped by the drawing), so the next Delete is aimed
    /// at the row that moved up — which is why arming is cleared here too.
    pub fn forget_resume(&self, id: &str) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        m.resume.remove(id);
        m.resume_preview = None;
        let rows = m.resume_panel.as_ref().map_or(0, |p| m.resume.rows(p));
        if let Some(panel) = m.resume_panel.as_mut() {
            if let Some(other) = panel.other_scope.as_mut() {
                other.remove(id);
            }
            panel.cursor = panel.cursor.min(rows.saturating_sub(1));
            panel.armed = None;
        }
        true
    }

    /// Run one key against the resume panel: the panel it writes back, and the
    /// session to resume when the key asked for one.
    pub fn resume_key(
        &self,
        press: crate::surface::KeyPress,
    ) -> (bool, Option<crate::resume::Step>) {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.resume.clone();
        let Some(panel) = m.resume_panel.as_mut() else {
            return (false, None);
        };
        let before = panel.clone();
        let step = crate::resume::key(&view, panel, press);
        let changed = *panel != before;
        match step {
            crate::resume::Step::ToggleScope => {
                let mut panel = m.resume_panel.take().expect("open picker");
                let needs_load = !panel.all_projects && panel.other_scope.is_none();
                let old =
                    std::mem::replace(&mut m.resume, panel.other_scope.take().unwrap_or_default());
                let cacheable = panel.loading.take().is_none() && panel.load_error.take().is_none();
                panel.other_scope = cacheable.then_some(old);
                panel.all_projects = !panel.all_projects;
                panel.cursor = 0;
                let request = needs_load.then(|| {
                    static NEXT: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(1);
                    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                });
                panel.loading = request;
                m.resume_panel = Some(panel);
                m.resume_preview = None;
                (true, request.map(crate::resume::Step::LoadAll))
            }
            crate::resume::Step::Stay => (changed, None),
            crate::resume::Step::Close => {
                m.resume_panel = None;
                m.resume_preview = None;
                (true, None)
            }
            step => (true, Some(step)),
        }
    }

    pub fn finish_resume_list(
        &self,
        request: u64,
        result: Result<crate::resume::ResumeView, String>,
    ) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.resume_panel.as_mut() else {
            return false;
        };
        if panel.loading != Some(request) {
            return false;
        }
        panel.loading = None;
        match result {
            Ok(view) => {
                m.resume = view;
            }
            Err(error) => panel.load_error = Some(error),
        }
        true
    }

    /// The wheel over the resume panel walks its list.
    pub fn resume_wheel(&self, x: u16, y: u16, by: i32) -> bool {
        let over = self
            .hits
            .lock()
            .expect("hits poisoned")
            .resume
            .is_some_and(|rect| rect.contains(x, y));
        if !over {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = match m.resume_panel.as_ref() {
            Some(panel) => m.resume.rows(panel),
            None => return false,
        };
        let Some(panel) = m.resume_panel.as_mut() else {
            return false;
        };
        let want = match by < 0 {
            true => panel.cursor.saturating_sub(by.unsigned_abs() as usize),
            false => panel.cursor.saturating_add(by as usize),
        };
        panel.point_at(want, rows);
        true
    }

    /// Which row of the list is under the pointer.
    pub fn resume_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").resume.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        crate::modules::resume::geometry(&m, &vp).listed_at((y - rect.y) as usize)
    }

    /// Point the panel at a row. True when it moved.
    pub fn point_resume_at(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let rows = match m.resume_panel.as_ref() {
            Some(panel) => m.resume.rows(panel),
            None => return false,
        };
        match m.resume_panel.as_mut() {
            Some(panel) => panel.point_at(row, rows),
            None => false,
        }
    }

    // ---- the bottom sheet: `/agents`, `/cd`, `/diff`, `/view` --------------------

    /// Whether the bottom sheet is up.
    pub fn sheet_open(&self) -> bool {
        self.moment.read().expect("moment poisoned").sheet.is_some()
    }

    /// Put a sheet up, putting away any other panel a hand works in. False only
    /// when there is nothing to draw it with (the module was not mounted).
    ///
    /// A sheet replaces whatever sheet was up — `/cd` stepping into a directory
    /// is a new list in the old one's place. What goes *behind* a page (Esc's
    /// way back) is decided by whoever opened it ([`crate::sheet::Sheet::back`]),
    /// not here.
    pub fn open_sheet(&self, mut sheet: crate::sheet::Sheet) -> bool {
        if !self.modules.has_view(crate::modules::sheet::ID) {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        m.settings_panel = None;
        if m.providers_panel.take().is_some() {
            self.providers_secret
                .lock()
                .expect("provider secret poisoned")
                .clear();
        }
        m.plugins_panel = None;
        m.tools_panel = None;
        m.rewind_panel = None;
        m.mcp_panel = None;
        m.resume_panel = None;
        m.bg_panel = None;
        sheet.set_diff_wrap(!m.clip_diff);
        m.sheet = Some(sheet);
        true
    }

    /// Put the sheet away. True when it was up.
    pub fn close_sheet(&self) -> bool {
        self.moment
            .write()
            .expect("moment poisoned")
            .sheet
            .take()
            .is_some()
    }

    /// How many rows of text the sheet drew last frame — what a page-down and
    /// "scroll to the end" are measured in (`crate::sheet::read_room`). Before
    /// the first frame, the most it ever draws.
    fn sheet_room(&self) -> usize {
        let height = self
            .hits
            .lock()
            .expect("hits poisoned")
            .sheet
            .map(|rect| rect.h);
        let m = self.moment.read().expect("moment poisoned");
        match (height, m.sheet.as_ref()) {
            (Some(height), Some(sheet)) => crate::sheet::room_for(sheet, height as usize),
            _ => crate::sheet::READ_ROWS,
        }
    }

    /// How wide the sheet was last drawn: a document page wraps to it, so how
    /// far it scrolls depends on it ([`crate::sheet::doc_width`]).
    fn sheet_width(&self) -> usize {
        self.hits
            .lock()
            .expect("hits poisoned")
            .sheet
            .map(|rect| rect.w as usize)
            .unwrap_or(crate::sheet::DOC_WIDTH)
    }

    /// Run one key against the sheet: whether anything changed, and what was
    /// picked — the command, and the token its answer has to bring back
    /// ([`Self::settle_sheet_pick`]).
    ///
    /// A second Enter while a pick is still being answered picks nothing: the
    /// command is already on its way, and running it twice is two answers to
    /// one question.
    pub fn sheet_key(&self, press: crate::surface::KeyPress) -> (bool, Option<(String, u64)>) {
        let room = self.sheet_room();
        let width = self.sheet_width();
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(sheet) = m.sheet.as_mut() else {
            return (false, None);
        };
        let before = sheet.clone();
        match crate::sheet::key_in(sheet, press, room, width) {
            crate::sheet::Step::Stay => {
                let changed = *sheet != before;
                (changed, None)
            }
            crate::sheet::Step::Close => {
                m.sheet = None;
                (true, None)
            }
            crate::sheet::Step::Chose(_) if sheet.pending.is_some() => (false, None),
            crate::sheet::Step::Chose(value) => {
                let token = self
                    .sheet_picks
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                sheet.pending = Some(token);
                (true, Some((value, token)))
            }
        }
    }

    /// A pick's command answered. `next` is the sheet it put up, if it put one
    /// up; `None` is anything else — `/look`, `/cd` into a directory, a
    /// refusal — which is the end of the list.
    ///
    /// Lands only on the sheet that is **still up and still waiting for this
    /// pick**: an answer that comes back after the person has put the list
    /// away, or opened something else, is not allowed to bring it back or to
    /// close what is there now. True when the screen changed.
    ///
    /// Text to read goes *over* the list it was picked from: Esc comes back to
    /// the list with the cursor on the row that was picked.
    pub fn settle_sheet_pick(&self, token: u64, next: Option<crate::sheet::Sheet>) -> bool {
        use crate::sheet::Page;
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(current) = m.sheet.as_mut() else {
            return false;
        };
        if current.pending != Some(token) {
            return false;
        }
        current.pending = None;
        m.sheet = match next {
            Some(mut next) => {
                next.set_diff_wrap(!m.clip_diff);
                let behind = m.sheet.take().map(|sheet| sheet.page);
                if let (Page::Read(_) | Page::Doc(_), None, Some(list @ Page::List(_))) =
                    (&next.page, &next.back, behind)
                {
                    if list.id() == next.page.id() {
                        next.back = Some(Box::new(list));
                    }
                }
                Some(next)
            }
            None => None,
        };
        true
    }

    /// The wheel over the sheet walks its list, or scrolls what is being read.
    pub fn sheet_wheel(&self, x: u16, y: u16, by: i32) -> bool {
        let over = self
            .hits
            .lock()
            .expect("hits poisoned")
            .sheet
            .is_some_and(|rect| rect.contains(x, y));
        if !over {
            return false;
        }
        let room = self.sheet_room();
        let width = self.sheet_width();
        let mut m = self.moment.write().expect("moment poisoned");
        match m.sheet.as_mut() {
            Some(sheet) => {
                crate::sheet::wheel_in(sheet, by, room, width);
                true
            }
            None => false,
        }
    }

    /// Which row of the sheet's list is under the pointer.
    pub fn sheet_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").sheet.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let vp = crate::moment::Viewport::new(rect, &m);
        crate::modules::sheet::geometry(&m, &vp).listed_at((y - rect.y) as usize)
    }

    /// Which page tab of a document sheet is under the pointer — the header
    /// row, read off the same ranges the header was drawn from.
    pub fn sheet_tab_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").sheet.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        let crate::sheet::Page::Doc(doc) = &m.sheet.as_ref()?.page else {
            return None;
        };
        crate::modules::sheet::doc_tab_at(doc, (y - rect.y) as usize, (x - rect.x) as usize)
    }

    /// Show a document sheet's page `tab`. True when it changed.
    pub fn show_sheet_tab(&self, tab: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.sheet.as_mut().map(|sheet| &mut sheet.page) {
            Some(crate::sheet::Page::Doc(doc)) => doc.show(tab),
            _ => false,
        }
    }

    /// Point the sheet's list at a row. True when it moved.
    pub fn point_sheet_at(&self, row: usize) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.sheet.as_mut().map(|sheet| &mut sheet.page) {
            Some(crate::sheet::Page::List(list)) => list.point_at(row),
            _ => false,
        }
    }

    // ---- the background panel ---------------------------------------------------

    /// Whether the background panel is up.
    pub fn bg_open(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .bg_panel
            .is_some()
    }

    /// Bring the background panel up, putting away any other panel a hand works
    /// in. Opened again while up, it takes the new `moved` — a second `/bg`
    /// moved another conversation, and Esc should go back to that one. False
    /// only when there is nothing to draw it with.
    pub fn open_bg(&self, moved: Option<String>) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if !self.modules.has_view(crate::modules::bg::ID) {
            return false;
        }
        m.settings_panel = None;
        if m.providers_panel.take().is_some() {
            self.providers_secret
                .lock()
                .expect("provider secret poisoned")
                .clear();
        }
        m.plugins_panel = None;
        m.tools_panel = None;
        m.rewind_panel = None;
        m.mcp_panel = None;
        m.resume_panel = None;
        m.sheet = None;
        let mut panel = crate::bg::Panel::new(moved);
        let view = m.bg.clone();
        panel.settle(&view, None);
        m.bg_panel = Some(panel);
        true
    }

    /// Bring the background panel up with its cursor on `session` — a press on
    /// a background row of the team panel. Esc just puts it away again: the
    /// session was not moved there, so there is nothing to go back to.
    pub fn open_bg_at(&self, session: &str) -> bool {
        if !self.open_bg(None) {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.bg.clone();
        let return_to = (!m.lead.is_empty()).then(|| m.lead.clone());
        if let Some(panel) = m.bg_panel.as_mut() {
            panel.aim = Some(session.to_string());
            panel.return_to = return_to;
            panel.settle(&view, None);
        }
        true
    }

    /// The source conversation carried by a background panel opened from the
    /// team strip. An ordinary `/bg` panel has no such breadcrumb.
    pub fn bg_return_to(&self) -> Option<String> {
        self.moment
            .read()
            .expect("moment poisoned")
            .bg_panel
            .as_ref()
            .and_then(|panel| panel.return_to.clone())
    }

    /// Whether the team panel lists any member — not only background work.
    pub fn team_has_members(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .members
            .iter()
            .any(|m| !m.gone)
    }

    /// Whether a team panel target is a background session rather than an
    /// agent the screen can switch to.
    pub fn team_target_is_background(&self, session: &str) -> bool {
        let m = self.moment.read().expect("moment poisoned");
        crate::modules::team::is_background(&m, session)
    }

    /// Whether this target is the `main` breadcrumb of a background session
    /// opened from the team strip.
    pub fn team_target_is_return(&self, session: &str) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .team_return
            .as_ref()
            .is_some_and(|back| back.session == session)
    }

    /// Put the background panel away. True when it was up.
    pub fn close_bg(&self) -> bool {
        self.moment
            .write()
            .expect("moment poisoned")
            .bg_panel
            .take()
            .is_some()
    }

    /// Put the list the host pushed into the moment. True when it changed.
    pub fn show_bg(&self, view: crate::bg::BgView) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if m.bg == view {
            return false;
        }
        let under = m
            .bg_panel
            .as_ref()
            .and_then(|panel| m.bg.at(panel.cursor))
            .map(|session| session.id.clone());
        m.bg = view.clone();
        if let Some(panel) = m.bg_panel.as_mut() {
            panel.settle(&view, under.as_deref());
        }
        true
    }

    /// 这块屏幕现在能不能接一条后台的问询：没有别的问询在等（前台优先），输入框也
    /// 是空的，键盘也不在别处 —— 人正在打字、或正在一个面板里操作时弹出一个问询，
    /// 他接下来敲的键（连回车、方向键、首字母）就成了对一个他没看过的问题的回答。
    pub fn bg_question_ready(&self) -> bool {
        !self.asks.is_waiting()
            && !self.keyboard_held_elsewhere()
            && self
                .moment
                .read()
                .expect("moment poisoned")
                .input
                .is_empty()
    }

    /// 键盘此刻是不是在一个问询之外的东西手里：密码框、modal、菜单、各个面板、反查、
    /// 团队面板 —— 主循环分键时排在问询前面或会吃掉字母的那些（`plugin.rs` 的键路由）。
    /// 一个地方列全，分键那边加了新的面板，这里跟着加一行。
    pub(crate) fn model_setup_required(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .model_setup_required
    }

    pub fn keyboard_held_elsewhere(&self) -> bool {
        self.model_setup_required()
            || self.secret_waiting()
            || self.overlays.is_open()
            || self.context_menu_open()
            || self.settings_open()
            || self.providers_open()
            || self.plugins_open()
            || self.tools_open()
            || self.mcp_open()
            || self.rewind_open()
            || self.resume_open()
            || self.sheet_open()
            || self.bg_open()
            || self.searching()
            || self.menu_open()
            || self.team_focused()
    }

    /// 要不要把一个后台会话的问询提上来 —— 提谁的。
    ///
    /// 只在 [`Host::bg_question_ready`] 时要（设计 §6），这里是唯一的闸：列表变了那条路
    /// 与主循环那条路都经过它。同一时刻只提一条，已经在取、或已经提上来的不再要第二次。
    pub fn bg_question_wanted(&self) -> Option<String> {
        if self.asks.is_waiting() {
            return None;
        }
        // 先于写锁读：各个面板的读者自己拿 moment 的读锁。
        let held = self.keyboard_held_elsewhere();
        let mut m = self.moment.write().expect("moment poisoned");
        if matches!(m.bg_asked, Some((_, None))) {
            // 正在取：不要第二次，但记下这次被挡掉了（`take_bg_repull`）。
            m.bg_repull = true;
            return None;
        }
        if held || !m.input.is_empty() || m.bg_asked.is_some() {
            return None;
        }
        let session = m.bg.sessions().iter().find(|s| s.waiting)?.id.clone();
        m.bg_asked = Some((session.clone(), None));
        Some(session)
    }

    /// 那条问询现在在屏幕上了：它在 `Asks` 里的 id，和那个会话自己那个请求的 id。
    ///
    /// `false` 是这一趟在路上已经被收回（列表变了）：调用方要把刚放上去的那条也收回。
    pub fn bg_question_shown(
        &self,
        session: &str,
        ask: u64,
        request: atomcode_kernel::event::RequestId,
    ) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.bg_asked.as_mut() {
            Some((shown, slot)) if shown == session => {
                *slot = Some((ask, request));
                // 提上来了：取的路上挡掉的那次变化由它答完之后的那一刻接着。
                m.bg_repull = false;
                true
            }
            _ => false,
        }
    }

    /// 提上来的那条已经不在队列里了（键、鼠标、流尾兜底答掉的）：放下它，记住答的
    /// 是哪一个请求。每帧在 `sync_asking` 旁边叫一次，同步地 —— 不放下，下一条就永远
    /// 提不上来。收回去的不经过这里（`withdraw_bg_question` 自己放下），也不算答过。
    pub fn settle_bg_question(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some((session, Some((ask, request)))) = m.bg_asked.clone() else {
            return false;
        };
        if self.asks.holds(ask) {
            return false;
        }
        m.bg_asked = None;
        m.bg_answered = Some((session, request));
        m.bg_answered_repulled = false;
        true
    }

    /// 记住这个会话的这个请求已经从这块屏幕答过了（画不出来、按拒绝回掉的那种也算）。
    pub fn bg_question_done(&self, session: &str, request: atomcode_kernel::event::RequestId) {
        let mut m = self.moment.write().expect("moment poisoned");
        m.bg_answered = Some((session.to_string(), request));
        m.bg_answered_repulled = false;
    }

    /// 取回来的这一条是不是刚在这块屏幕上答过的那一条 —— 答案还在路上，宿主报回来的
    /// 仍是它。是就别再摆一次。
    ///
    /// 同一个会话报回来的是**别的**请求：记着的那一条已经走了，忘掉它 —— 否则一个
    /// 以后碰巧复用的 id 会被永远挡住。
    pub fn bg_question_answered(
        &self,
        session: &str,
        request: atomcode_kernel::event::RequestId,
    ) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.bg_answered.as_ref() {
            Some((s, r)) if s == session && *r == request => true,
            Some((s, _)) if s == session => {
                m.bg_answered = None;
                false
            }
            _ => false,
        }
    }

    /// 那个会话没有挂着的请求了（宿主答 `NotFound`）：记着的那一条也就走了。
    pub fn bg_question_gone(&self, session: &str) {
        let mut m = self.moment.write().expect("moment poisoned");
        if m.bg_answered.as_ref().is_some_and(|(s, _)| s == session) {
            m.bg_answered = None;
        }
    }

    /// 为「刚答过、答案还在路上」再取一次 —— 每条答过的只取这一次。
    pub fn bg_answered_repull_once(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        !std::mem::replace(&mut m.bg_answered_repulled, true)
    }

    /// 取的路上有没有列表变化被挡掉 —— 取走这个记号。
    pub fn take_bg_repull(&self) -> bool {
        std::mem::take(&mut self.moment.write().expect("moment poisoned").bg_repull)
    }

    /// 这一趟没提上来：放下「在取」，并报出要不要替挡掉的那次变化再取一次。
    pub fn let_go_bg_question(&self, session: &str) -> bool {
        self.withdraw_bg_question(session);
        self.take_bg_repull()
    }

    /// 屏幕要换走或关掉了：提上来的（或正在取的）那条收回去，**不回答**。
    ///
    /// 必须在 `Asks::refuse_all` 之前：那一个是替人拒绝（`finish(vec![])`），用在这块
    /// 屏幕自己那个会话的问询上是对的 —— 那个回合跟着会话走了；用在后台会话的问询上
    /// 就是替人把别人的会话拒了。收回之后等着的那一头看到的是取消，什么都不送。
    pub fn withdraw_any_bg_question(&self) -> bool {
        let taken = self
            .moment
            .write()
            .expect("moment poisoned")
            .bg_asked
            .take();
        match taken {
            Some((_, Some((ask, _)))) => self.asks.withdraw(ask),
            Some((_, None)) => true,
            None => false,
        }
    }

    /// 那条问询不必再问了：从屏幕上收回去。
    ///
    /// 收回**不是**回答：`Asks::withdraw` 丢掉应答通道，等着的那个人看到的是取消
    /// （`crate::ask`）。屏幕只是不再问它 —— 谁也没替那个后台会话下结论。
    pub fn withdraw_bg_question(&self, session: &str) -> bool {
        let ask = {
            let mut m = self.moment.write().expect("moment poisoned");
            match m.bg_asked.take() {
                Some((shown, ask)) if shown == session => ask,
                Some(other) => {
                    m.bg_asked = Some(other);
                    return false;
                }
                None => return false,
            }
        };
        match ask {
            Some((id, _)) => self.asks.withdraw(id),
            // 还在取：没有可收的，把「在取」这件事忘掉就是全部。
            None => true,
        }
    }

    /// 提上来的那条问询还站得住吗：它来自的那个会话还在等人吗。
    ///
    /// 列表每次一变就问一遍。丢了、被换到前台、回合结束、被取消、失败 —— 这五种都推
    /// `BackgroundChanged`，所以这一个挂点就把设计 §7 那张表全罩住了。取的路上
    /// （`Some((session, None))`）也一样收：`withdraw_bg_question` 本就两种都接。
    pub fn drop_stale_bg_question(&self) -> bool {
        let session = {
            let m = self.moment.read().expect("moment poisoned");
            match m.bg_asked.as_ref() {
                Some((session, _)) => session.clone(),
                None => return false,
            }
        };
        let still_waiting = self
            .moment
            .read()
            .expect("moment poisoned")
            .bg
            .sessions()
            .iter()
            .any(|s| s.id == session && s.waiting);
        match still_waiting {
            true => false,
            false => self.withdraw_bg_question(&session),
        }
    }

    /// 那个后台会话在列表里怎么称呼：第几个、叫什么。提它的问询时要说得出是谁在问。
    pub fn bg_name(&self, session: &str) -> Option<(usize, String)> {
        let m = self.moment.read().expect("moment poisoned");
        let slot = m.bg.slot_of(session)?;
        let title =
            m.bg.sessions()
                .iter()
                .find(|s| s.id == session)?
                .title
                .clone();
        Some((slot, title))
    }

    /// Which session row of the background panel is under the pointer, in the
    /// panel's drawn order.
    pub fn bg_row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rect = *self.hits.lock().expect("hits poisoned").bg.as_ref()?;
        if !rect.contains(x, y) {
            return None;
        }
        let m = self.moment.read().expect("moment poisoned");
        m.bg_panel.as_ref()?;
        crate::modules::bg::geometry(&m, usize::from(rect.h)).session_at((y - rect.y) as usize)
    }

    /// A click on a row of the background panel: the first selects it, a
    /// second on the selected row opens it — the same step Enter takes.
    pub fn bg_click(&self, row: usize) -> Option<crate::bg::Step> {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.bg.clone();
        let panel = m.bg_panel.as_mut()?;
        match panel.click(&view, row) {
            crate::bg::Step::Stay => None,
            step => Some(step),
        }
    }

    /// The wheel over the background panel walks its list.
    pub fn bg_wheel(&self, x: u16, y: u16, by: i32) -> bool {
        let over = self
            .hits
            .lock()
            .expect("hits poisoned")
            .bg
            .is_some_and(|rect| rect.contains(x, y));
        if !over {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.bg.clone();
        match m.bg_panel.as_mut() {
            Some(panel) => {
                panel.wheel(&view, by);
                true
            }
            None => false,
        }
    }

    /// Run one key against the background panel: whether it changed, and what
    /// the key asked the screen to do.
    pub fn bg_key(&self, press: crate::surface::KeyPress) -> (bool, Option<crate::bg::Step>) {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.bg.clone();
        let Some(panel) = m.bg_panel.as_mut() else {
            return (false, None);
        };
        let before = panel.clone();
        let step = crate::bg::key(&view, panel, press);
        let changed = *panel != before;
        match step {
            crate::bg::Step::Stay => (changed, None),
            crate::bg::Step::Close => {
                m.bg_panel = None;
                m.sheet = None;
                (true, None)
            }
            step => (true, Some(step)),
        }
    }

    // ---- the MCP panel ------------------------------------------------------
    //
    // The same methods the panels above have — open, close, put an answer in,
    // say what is in flight, route one key — and the same bargain when there is
    // no module mounted to draw it with. No `row_at` and no wheel to go with
    // them: 设计 §8 leaves the mouse out of this panel on purpose, so there is
    // nothing here for a click to land on.

    /// Whether the MCP panel is up.
    pub fn mcp_open(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .mcp_panel
            .is_some()
    }

    /// Pull the MCP panel up, or put it away. True when it changed.
    pub fn toggle_mcp(&self) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        match m.mcp_panel.take() {
            Some(_) => true,
            None => {
                // Nothing to draw it with is a refusal, not an empty panel — the
                // same bargain the panels above strike.
                if !self.modules.has_view(crate::modules::mcp::ID) {
                    return false;
                }
                // 面板家族是互斥的:升起一块,别的落下去(同 [`Host::toggle_tools`])。
                m.settings_panel = None;
                m.plugins_panel = None;
                if m.providers_panel.take().is_some() {
                    self.providers_secret
                        .lock()
                        .expect("provider secret poisoned")
                        .clear();
                }
                m.rewind_panel = None;
                m.tools_panel = None;
                m.resume_panel = None;
                m.bg_panel = None;
                m.sheet = None;
                m.mcp_panel = Some(crate::mcp::Panel::new());
                true
            }
        }
    }

    /// The MCP panel, up (it is raised if it was down) and standing on
    /// `server`'s page, waiting for that page. False when there is nothing to
    /// draw it with. The page itself is fetched by the caller, as a press of
    /// Enter on that row would have it fetched.
    pub fn open_mcp_on(&self, server: &str) -> bool {
        if !self.mcp_open() && !self.toggle_mcp() {
            return false;
        }
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.mcp_panel.as_mut() else {
            return false;
        };
        panel.note = None;
        panel.level = crate::mcp::Level::Detail;
        panel.detail_for = Some(server.to_string());
        panel.list_at = 0;
        panel.cursor = 0;
        panel.clicked = None;
        true
    }

    /// Put the MCP panel away. True when it was up.
    pub fn close_mcp(&self) -> bool {
        self.moment
            .write()
            .expect("moment poisoned")
            .mcp_panel
            .take()
            .is_some()
    }

    /// At most one read and one sample per second. Navigation supersedes reads.
    pub(crate) fn begin_mcp_request(
        &self,
        force: bool,
        action: bool,
    ) -> Option<crate::mcp::Request> {
        let mut m = self.moment.write().expect("moment poisoned");
        let unsettled = m.mcp.unsettled()
            || m.mcp
                .detail()
                .is_some_and(|d| d.state == crate::mcp::McpState::Connecting);
        let now = m.now;
        let scope = (m.lead.clone(), m.viewing.clone(), m.cwd.clone());
        let panel = m.mcp_panel.as_mut()?;
        if !action && panel.busy.is_some() {
            return None;
        }
        if !force
            && (panel.pending
                || !unsettled
                || panel
                    .last_refresh
                    .is_some_and(|last| now.as_millis().saturating_sub(last.as_millis()) < 1_000))
        {
            return None;
        }
        panel.revision = panel.revision.wrapping_add(1);
        panel.pending = !action;
        panel.last_refresh = Some(now);
        Some(crate::mcp::Request {
            identity: panel.identity.clone(),
            revision: panel.revision,
            lead: scope.0,
            viewing: scope.1,
            cwd: scope.2,
            detail: (panel.level == crate::mcp::Level::Detail)
                .then(|| panel.detail_for.clone())
                .flatten(),
        })
    }

    pub(crate) fn mcp_needs_poll(&self) -> bool {
        let m = self.moment.read().expect("moment poisoned");
        m.mcp_panel.as_ref().is_some_and(|p| p.busy.is_none())
            && (m.mcp.unsettled()
                || m.mcp
                    .detail()
                    .is_some_and(|d| d.state == crate::mcp::McpState::Connecting))
    }

    pub(crate) fn mcp_read_done(&self, request: &crate::mcp::Request) {
        let mut m = self.moment.write().expect("moment poisoned");
        if let Some(panel) = m.mcp_panel.as_mut().filter(|panel| {
            std::sync::Arc::ptr_eq(&request.identity, &panel.identity)
                && request.revision == panel.revision
        }) {
            // Release this read's slot even if its view scope changed. Its
            // data is rejected separately, and the next scope may now retry.
            panel.pending = false;
        }
    }

    /// Apply under the scope-check lock so late replies cannot reach a new panel.
    pub(crate) fn mcp_answer(
        &self,
        request: &crate::mcp::Request,
        view: Option<crate::mcp::McpView>,
        detail: Option<crate::mcp::McpDetail>,
        error: Option<String>,
        action: bool,
    ) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if !request.matches(&m) {
            return false;
        }
        let mut panel = m.mcp_panel.take().expect("matched panel");
        let selected = m
            .mcp
            .listed(&panel)
            .get(panel.cursor)
            .map(|row| row.name.clone());
        if let Some(mut view) = view {
            if view.detail().is_none() {
                if let Some(old) = m
                    .mcp
                    .detail_for(panel.detail_for.as_deref())
                    .filter(|_| panel.level == crate::mcp::Level::Detail)
                {
                    let mut kept = old.clone();
                    if let Some(row) = view.rows().iter().find(|row| row.name == kept.name) {
                        kept.state = row.state.clone();
                        kept.tool_count = row.tool_count;
                    }
                    view = view.with_detail(kept);
                }
            }
            m.mcp = view;
        }
        if let Some(detail) = detail.filter(|detail| {
            panel.level == crate::mcp::Level::Detail
                && panel.detail_for.as_deref() == Some(detail.name.as_str())
        }) {
            m.mcp = std::mem::take(&mut m.mcp).with_detail(detail);
        }
        if panel.level == crate::mcp::Level::List {
            let listed = m.mcp.listed(&panel);
            panel.cursor = selected
                .and_then(|name| listed.iter().position(|row| row.name == name))
                .unwrap_or(panel.cursor)
                .min(listed.len().saturating_sub(1));
        } else if let Some(detail) = m.mcp.detail_for(panel.detail_for.as_deref()) {
            panel.cursor = panel
                .cursor
                .min(panel.actions(detail).len().saturating_sub(1));
        }
        if action {
            panel.busy = None;
        }
        panel.pending = false;
        if let Some(error) = error {
            panel.note = Some(error);
        }
        m.mcp_panel = Some(panel);
        true
    }

    /// Put what the port answered into the moment. True when it changed.
    pub fn show_mcp(&self, view: crate::mcp::McpView) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        // A list carries no page. While the panel stands on a server's page, that
        // server's page stays: a list read before the page was asked for, landing
        // after it, would otherwise blank a page that had arrived.
        let on = m
            .mcp_panel
            .as_ref()
            .filter(|p| p.level == crate::mcp::Level::Detail)
            .and_then(|p| p.detail_for.clone());
        let view = match (view.detail(), m.mcp.detail_for(on.as_deref())) {
            (None, Some(kept)) => view.with_detail(kept.clone()),
            _ => view,
        };
        if m.mcp == view {
            return false;
        }
        m.mcp = view;
        true
    }

    /// Attach a fetched detail to the rows the moment already holds.
    ///
    /// `OpenDetail` answers with a `McpDetail` while [`Host::show_mcp`] replaces
    /// the whole view, so there has to be a way to add one to what is already
    /// there without asking the host for the list again.
    pub fn mcp_detail(&self, detail: crate::mcp::McpDetail) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        // 只收**面板正在等的那一台**。一次慢往返回来时,人可能已经退到列表、把面板
        // 关了,或者早就换了别的一台;照单挂上去就是把别人的页面盖到当前这一页上,
        // 而这一页上的动作会打到那一台——停用、登出、取消信任都是破坏性的。
        let Some(panel) = m.mcp_panel.as_ref() else {
            return false;
        };
        if panel.level != crate::mcp::Level::Detail
            || panel.detail_for.as_deref() != Some(detail.name.as_str())
        {
            return false;
        }
        m.mcp = std::mem::take(&mut m.mcp).with_detail(detail);
        true
    }

    /// 面板是不是还停在**这一台**的详情页上。
    ///
    /// 动作回来的那一趟用它决定要不要再取一次详情:面板已经退到列表或关掉了,
    /// 这一趟就不该发——发了也没人看,还白搭一次往返。
    pub fn mcp_awaiting_detail(&self, server: &str) -> bool {
        let m = self.moment.read().expect("moment poisoned");
        m.mcp_panel.as_ref().is_some_and(|p| {
            p.level == crate::mcp::Level::Detail && p.detail_for.as_deref() == Some(server)
        })
    }

    /// Say that an action is on its way there and back, or that it landed.
    pub fn mcp_busy(&self, busy: Option<crate::mcp::Busy>) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.mcp_panel.as_mut() else {
            return false;
        };
        if panel.busy == busy {
            return false;
        }
        panel.busy = busy;
        true
    }

    /// Say which step a running action has got to, leaving the action's own name
    /// and whether it can be stopped alone — those were settled when the key
    /// that started it was pressed, and the one running it has no business
    /// restating them.
    ///
    /// Nothing running is not an error: a phase can be reported after the panel
    /// was closed or the trip already answered, and there is then nowhere to
    /// put it.
    pub fn mcp_phase(&self, phase: String) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.mcp_panel.as_mut() else {
            return false;
        };
        let Some(busy) = panel.busy.as_mut() else {
            return false;
        };
        if busy.phase.as_deref() == Some(phase.as_str()) {
            return false;
        }
        busy.phase = Some(phase);
        true
    }

    /// Say what the last key came to, when it came to something worth reading —
    /// the configuration guard's own words land here (设计 §6).
    pub fn mcp_note(&self, note: Option<String>) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.mcp_panel.as_mut() else {
            return false;
        };
        if panel.note == note {
            return false;
        }
        panel.note = note;
        true
    }

    /// Run one key against the MCP panel: the panel it writes back, and the work
    /// to send over the seam when the key asked for some.
    ///
    /// This is the seam [`Host::tools_key`] is: the panel's own `Stay` and
    /// `Close` are absorbed here, and `OpenDetail`/`Act` come back out because
    /// this layer has never heard of a host command (`docs/adr/0022` §3).
    pub fn mcp_key(&self, press: crate::surface::KeyPress) -> (bool, Option<crate::mcp::Step>) {
        let mut m = self.moment.write().expect("moment poisoned");
        let view = m.mcp.clone();
        let Some(panel) = m.mcp_panel.as_mut() else {
            return (false, None);
        };
        let before = panel.clone();
        let step = crate::mcp::key(&view, panel, press);
        // 指针指过的那一格,到这儿就作废,只要这一下做了两件事之一:
        //
        // - 把光标挪了地方:两只手共用一个光标,键盘动过它,鼠标上一次指着的那一格
        //   就不该再算「同一格」;
        // - 发出了一次动作(`busy` 从无到有):那一下就用掉了,不能给下一次单击当背书。
        //
        // 收在这一处,不写在 `detail_key` 的执行分支里:键盘的**每一次按键**都从这里
        // 过(鼠标点下去之后那一趟也走它,`run_mcp_key`),所以以后再加执行入口也不会漏。
        if panel.cursor != before.cursor || (before.busy.is_none() && panel.busy.is_some()) {
            panel.clicked = None;
        }
        if panel.level != before.level
            || panel.detail_for != before.detail_for
            || (before.busy.is_none() && panel.busy.is_some())
        {
            panel.revision = panel.revision.wrapping_add(1);
            panel.pending = false;
        }
        let changed = *panel != before;
        match step {
            crate::mcp::Step::Stay => (changed, None),
            crate::mcp::Step::Close => {
                m.mcp_panel = None;
                (true, None)
            }
            step => (true, Some(step)),
        }
    }

    /// Put a paste into the MCP panel's search box: a server name is exactly the
    /// thing that arrives by paste, and the composer is not on screen.
    pub fn mcp_paste(&self, text: &str) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        let Some(panel) = m.mcp_panel.as_mut() else {
            return false;
        };
        crate::mcp::paste(panel, text)
    }

    /// Run `change`, keeping the reader's place across whatever it did.
    ///
    /// **Measure, change, measure again** — one shape, because the arithmetic is
    /// the same on every route and there are three of them: a fact folded in
    /// ([`Host::absorb`]), the activity the event loop writes
    /// ([`Host::set_activity`]), and a click that folds a block. Three copies
    /// would drift, and the drift is invisible until someone is reading history
    /// while it happens.
    ///
    /// What it holds still is the *reading*: the offset is measured from the
    /// bottom of the conversation and the newest content lands at that bottom,
    /// so a reader who scrolled up to study something would watch it slide away
    /// by exactly as much as arrived. Moving the offset by what grew keeps the
    /// same lines under the same eyes.
    ///
    /// `only_when_held`: true for the routes where "at the bottom" means follow
    /// the output (the whole point there is to keep up).
    /// **False for a click**, which is different: the person
    /// pointed at a row, and the row has to stay where they pointed. A block
    /// that unfolds grows *upward* — its header is the first thing to leave —
    /// and that is exactly the most common case, done at the bottom.
    ///
    /// The gate is what makes the routes add up. A turn ending parts a fact on
    /// the emitter's thread and an activity on the event loop's, and if both
    /// measure the same change and both compensate for it, the offset moves
    /// twice for one screenful.
    ///
    /// Returns how many rows the conversation grew by (negative for shrank),
    /// or 0 when nothing was measured.
    fn pinned(&self, only_when_held: bool, change: impl FnOnce()) -> i64 {
        self.pinned_at(only_when_held, None, change)
    }

    /// [`Host::pinned`] on the first row of block `at`. Holding the distance from
    /// the end holds that row only if all that changed is under it, and a step
    /// that opens also gains a blank row above.
    fn pinned_at(&self, only_when_held: bool, at: Option<BlockId>, change: impl FnOnce()) -> i64 {
        let _gate = self.pin_gate.lock().expect("pin gate poisoned");
        let room = *self.last_room.lock().expect("room poisoned");
        if room.is_empty() {
            // No frame has been composed yet, so there is no "where the reader
            // is" to hold and nothing to measure against.
            change();
            return 0;
        }
        let before = self.moment.read().expect("moment poisoned").clone();
        let held = !only_when_held || before.scroll.0 > 0;
        let before_h = if held {
            self.stream_height_in(room, &before).0
        } else {
            0
        };
        let before_at = at.filter(|_| held).and_then(|id| self.rows_from(id));

        change();

        if !held {
            return 0;
        }
        // Measured again *after* the change, and against the moment as it is
        // now — a fresh read, not the snapshot. The snapshot is what the
        // *before* height was taken at, and reusing it here would measure the
        // same world twice and find no difference at all: this is exactly the
        // hole the click route fell through when the fold lived somewhere the
        // snapshot could not see it.
        let after = self.moment.read().expect("moment poisoned").clone();
        let after_h = self.stream_height_in(room, &after).0;
        let grew = match (before_at, at.and_then(|id| self.rows_from(id))) {
            (Some(before), Some(after)) => after as i64 - before as i64,
            _ => after_h as i64 - before_h as i64,
        };
        if grew == 0 {
            return 0;
        }
        // The last frame already removed the rail and the other regions.
        // Laying out this pane as a whole terminal subtracts them twice,
        // forcing two full-width reflows per chunk while reading history.
        let max = after_h.saturating_sub(self.stream_rows_in(room, &after) as usize) as i64;
        let mut m = self.moment.write().expect("moment poisoned");
        m.scroll = crate::moment::ScrollPos((m.scroll.0 as i64 + grew).clamp(0, max) as usize);
        grew
    }

    pub fn painted(&self) -> u64 {
        *self.painted.lock().expect("counter poisoned")
    }

    /// Replace the slash menu. Empty closes it.
    ///
    /// Set by whoever owns the command registry — the front end — because the
    /// menu's *contents* are a question about commands, not about the screen.
    /// Where it is drawn is this struct's business, not the caller's.
    ///
    /// **The cursor resets to the first row**, and that is the point: a list
    /// that narrowed under a typing hand has a different row 0 than it did a
    /// keystroke ago, and a cursor carried across that is pointing at whatever
    /// happens to be in that slot now. The requirement — a menu opens with its
    /// first row lit — is this line.
    pub fn set_menu(&self, items: Vec<crate::menu::Item>) {
        *self.menu.write().expect("menu poisoned") = crate::menu::Slash::new(items);
    }

    pub fn set_mention_menu(
        &self,
        items: Vec<crate::menu::Item>,
        tabs: Vec<crate::menu::Item>,
        active: usize,
    ) {
        *self.menu.write().expect("menu poisoned") =
            crate::menu::Slash::new(items).with_tabs(tabs, active);
    }

    pub fn menu_adjacent_tab(&self, delta: i32) -> Option<String> {
        self.menu.read().expect("menu poisoned").adjacent_tab(delta)
    }

    pub fn menu_select_value(&self, value: &str) {
        self.menu
            .write()
            .expect("menu poisoned")
            .select_value(value);
    }

    /// Whether the slash menu has anything to offer.
    pub fn menu_open(&self) -> bool {
        !self.menu.read().expect("menu poisoned").is_empty()
    }

    /// Whether a `Ctrl+R` reverse search is up.
    ///
    /// Asked before every other key route, because a search owns the keyboard
    /// while it is up — including the letters, which is what separates it from
    /// the slash menu ([`crate::menu::Slash::owns`]).
    pub fn searching(&self) -> bool {
        self.moment
            .read()
            .expect("moment poisoned")
            .search
            .is_some()
    }

    /// What the slash menu has lit, as it would be handed over.
    ///
    /// One reader for the return key, tab, and a click on a row, so completing
    /// and running cannot disagree about which command is meant. Nothing lit —
    /// the list is empty — is `None`, and the caller falls through to the
    /// ordinary keys.
    pub fn menu_selected(&self) -> Option<String> {
        self.menu
            .read()
            .expect("menu poisoned")
            .selected()
            .map(|i| i.value.clone())
    }

    /// Move the slash menu's cursor. Returns whether a frame is owed.
    pub fn menu_move_by(&self, delta: i32) -> bool {
        let mut menu = self.menu.write().expect("menu poisoned");
        if menu.is_empty() {
            return false;
        }
        menu.move_by(delta)
    }

    /// Close the slash menu, if it is open. Returns whether there was one.
    ///
    /// Closing is *not* clearing the registry — the next keystroke recomputes
    /// the list from what is typed, which is why the caller can put it away
    /// without anything having to put it back.
    pub fn close_menu(&self) -> bool {
        let mut menu = self.menu.write().expect("menu poisoned");
        let had = !menu.is_empty();
        *menu = crate::menu::Slash::default();
        had
    }

    /// The pointer moved over the slash menu: light the row it is over.
    ///
    /// `false` when the menu is closed or the pointer is not on it, so the
    /// caller can tell a move that changed the picture from one that did not.
    pub fn menu_hover(&self, x: u16, y: u16) -> bool {
        let rect = match self.hits.lock().expect("hits poisoned").menu {
            Some(rect) => rect,
            None => return false,
        };
        let mut menu = self.menu.write().expect("menu poisoned");
        if menu.is_empty() {
            return false;
        }
        let rows = (rect.h as usize).saturating_sub(1);
        menu.hover(x, y, rect, rows)
    }

    /// A pointer press against the slash menu.
    ///
    /// `Some(value)` when the press landed on a row — the caller completes or
    /// runs it, the same as if the return key had been pressed on that row.
    /// `None` when the menu is closed or the press was off it: a press beside
    /// the list is not the list's business, and only the caller knows what else
    /// is under the pointer.
    pub fn menu_click(&self, x: u16, y: u16) -> Option<String> {
        let rect = *self.hits.lock().expect("hits poisoned").menu.as_ref()?;
        let mut menu = self.menu.write().expect("menu poisoned");
        if menu.is_empty() {
            return None;
        }
        let rows = (rect.h as usize).saturating_sub(1);
        menu.click(x, y, rect, rows)
    }

    /// Open the composer's context menu at a cell. Empty items opens nothing.
    ///
    /// The host keeps the open menu because the host is what draws it — a
    /// module cannot draw outside its own rect, and this panel is deliberately
    /// drawn outside the field's. What is *in* it, and what picking an item
    /// means, stays with the caller.
    pub fn open_context_menu(&self, at: (u16, u16), items: Vec<crate::menu::Item>) {
        *self.context_menu.write().expect("menu poisoned") = crate::menu::Menu::new(at, items);
    }

    /// Open the conversation's context menu: the one raised over the selected
    /// words rather than over a box the pointer is in.
    ///
    /// A conversation selection is held by **what it covers**, and the view
    /// keeps moving under it while the model is still talking; a menu anchored
    /// to the screen cell the button went down on is left behind by the words it
    /// offers to act on. This one is anchored to the selection instead: placed
    /// beside it so it does not hide them, and re-derived from the live
    /// selection every frame ([`Host::compose`]) so it rides the words as they
    /// scroll. With nothing selected there is nothing to ride and it falls back
    /// to the cell, the same as the composer's.
    pub fn open_selection_menu(&self, at: (u16, u16), items: Vec<crate::menu::Item>) {
        let hold = self
            .moment
            .read()
            .expect("moment poisoned")
            .selection
            .filter(|s| !s.is_empty())
            .map(selection_rect);
        *self.context_menu.write().expect("menu poisoned") =
            crate::menu::Menu::new(at, items).map(|menu| match hold {
                Some(hold) => menu.holding(hold),
                None => menu.following(),
            });
    }

    /// Close it, if it is open. Returns whether there was one, so a caller can
    /// tell "closed it" from "there was nothing to close".
    pub fn close_context_menu(&self) -> bool {
        self.context_menu
            .write()
            .expect("menu poisoned")
            .take()
            .is_some()
    }

    pub fn context_menu_open(&self) -> bool {
        self.context_menu.read().expect("menu poisoned").is_some()
    }

    /// Say something on the reserved row above the field, for
    /// [`NOTICE_MS`](crate::moment::NOTICE_MS) and then no longer.
    ///
    /// The place for anything the screen has to report that is *about now*: a
    /// clipboard write, a refusal, a mode change. Deliberately not the stream —
    /// a block for "已复制" pushes the whole conversation up a row for a sentence
    /// nobody reads twice, and a block is for what happened, not for what has
    /// just become true. The row is already reserved for it, so saying this
    /// moves nothing.
    ///
    /// The expiry is stamped here, where the clock is, and travels with the text:
    /// the module that draws it compares two readings it was handed rather than
    /// asking a clock of its own (`docs/adr/0008`).
    ///
    /// `refused` is the same distinction `content::CommandSaid` draws — it could
    /// not be done — so "已复制" and "没有可复制的内容" never look alike.
    pub fn say(&self, text: impl Into<String>, refused: bool) {
        self.say_for(text, refused, crate::moment::NOTICE_MS);
    }

    /// [`Host::say`], held for `for_ms` instead of the usual three seconds — for
    /// a line that arrives on its own, seconds after whatever caused it, and so
    /// may land while a person is looking elsewhere.
    pub fn say_for(&self, text: impl Into<String>, refused: bool, for_ms: u64) {
        let mut m = self.moment.write().expect("moment poisoned");
        let now = m.now;
        m.notice = Some(Notice::for_ms(text, refused, now, for_ms));
    }

    /// A prompt typed here is on its way. Before its `TurnStart` comes back, so
    /// what belongs to the last turn is retired now rather than then:
    ///
    /// - `last_sent` is kept for an Escape that stops the next running turn to
    ///   hand back (see the `Escape` arm in `plugin.rs`);
    /// - the `已中断` note is stale the instant a new prompt is on its way;
    /// - a retraction still owed by the last stop is off: an undo goes back by
    ///   turns, and would take this one with it;
    /// - a take-back receipt still in flight is about the screen before this
    ///   send ([`Host::took_back`]): Esc is live before the turn opens, and a
    ///   stop in that gap must keep its own `已中断`.
    pub fn sending(&self, text: &str) {
        let mut m = self.moment.write().expect("moment poisoned");
        m.last_sent = Some(Arc::new(text.to_string()));
        m.interrupted = false;
        m.retract = None;
        m.screen_epoch = m.screen_epoch.wrapping_add(1);
    }

    /// What is on screen now, as [`Moment::screen_epoch`] reads it — for an
    /// async answer to carry and hand back to [`Host::took_back`].
    pub fn screen_epoch(&self) -> u64 {
        self.moment.read().expect("moment poisoned").screen_epoch
    }

    /// A stop's take-back went through: the turn is gone, so nothing says it was
    /// stopped, and a tip says for a moment what happened instead — without it
    /// the stop read as a key that did nothing. Only over what was on screen
    /// when the undo was asked (`epoch`): the answer is async, and after a
    /// switch, or a next turn in the same view, both the `已中断` note and the
    /// tip would be about something no longer there. `false` when it did not
    /// land.
    pub fn took_back(&self, epoch: u64) -> bool {
        let mut m = self.moment.write().expect("moment poisoned");
        if m.screen_epoch != epoch {
            return false;
        }
        m.interrupted = false;
        let now = m.now;
        m.notice = Some(
            Notice::for_ms(
                crate::i18n::t(crate::i18n::Msg::PromptRetracted),
                false,
                now,
                crate::moment::NOTICE_MS,
            )
            .about_view(),
        );
        true
    }

    /// Put a line in the conversation, the way a command's answer lands there.
    ///
    /// Not [`Host::say`], which is the tip row: that one fades after a few
    /// seconds, which is right for "saved" and wrong for the answer to something
    /// that took ten seconds and changed what this build can do. A person who
    /// looked away while a plugin installed has to be able to look back and read
    /// what happened.
    pub fn said(&self, text: impl Into<String>, refused: bool) {
        let mut stream = self.stream.write().expect("stream poisoned");
        let mut w = stream.writer("commands");
        w.emit(
            crate::block::Coord::default(),
            std::sync::Arc::new(crate::content::CommandSaid {
                text: text.into(),
                refused,
            }),
        );
    }

    /// Recall a submitted command without retaining credential arguments.
    pub(crate) fn remember_command(&self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let recalled = match line.split_once(char::is_whitespace) {
            Some((name, _))
                if self
                    .commands
                    .find(name.trim_start_matches('/'))
                    .is_some_and(|command| command.secret_args) =>
            {
                name
            }
            _ => line,
        };
        let mut moment = self.moment.write().expect("moment poisoned");
        if moment.history.last().map(String::as_str) != Some(recalled) {
            Arc::make_mut(&mut moment.history).push(recalled.to_owned());
        }
        moment.history_at = None;
        moment.draft.clear();
    }

    /// Put a command the person typed in the conversation, as the bar a sent
    /// message gets — the way `atomcode-tuix` echoes it. Without it the answer
    /// (`正在接 OpenRouter…`) stands under a question nobody can see.
    ///
    /// Only for what was typed or picked from the slash menu: a command a
    /// launcher runs on its own (`UserInterface::run_slash`), a key's
    /// (Shift+Tab) or a modal's pick was never words the person wrote.
    ///
    /// A command that takes a credential (`Command::secret_args`) is echoed
    /// with its argument masked: the key was typed to be used, not shown.
    pub fn echo_command(&self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let shown = match line.split_once(char::is_whitespace) {
            Some((name, args))
                if !args.trim().is_empty()
                    && self
                        .commands
                        .find(name.trim_start_matches('/'))
                        .is_some_and(|c| c.secret_args) =>
            {
                format!("{name} ******")
            }
            _ => line.to_string(),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        let mut stream = self.stream.write().expect("stream poisoned");
        stream.writer("commands").emit(
            crate::block::Coord::default(),
            std::sync::Arc::new(crate::content::UserSaid::at(shown, now)),
        );
    }

    /// Run a key against the open menu, returning the step it produced. `None`
    /// when nothing is open, so the caller falls through to the ordinary keys —
    /// focus is arbitration, and this is where the menu is given it or not.
    pub fn context_menu_key(&self, press: crate::surface::KeyPress) -> Option<crate::menu::Step> {
        let mut held = self.context_menu.write().expect("menu poisoned");
        let menu = held.as_mut()?;
        let step = menu.key(press);
        if !matches!(step, crate::menu::Step::Stay) {
            *held = None;
        }
        Some(step)
    }

    /// A pointer move over the open menu: point at the row it is over. `true`
    /// when that changed which row is pointed at, and so a frame is owed.
    ///
    /// A move that changes no row answers `false` for the reason the whole
    /// gesture is affordable: the terminal reports one of these per cell the
    /// pointer crosses, and painting a frame for each would trade a cheap
    /// highlight for a busy one.
    ///
    /// Nothing is open is not an error and not news: the pointer moves over the
    /// screen all the time.
    pub fn context_menu_hover(&self, x: u16, y: u16, size: (u16, u16)) -> bool {
        {
            let held = self.context_menu.read().expect("menu poisoned");
            if held
                .as_ref()
                .and_then(|menu| menu.hover_target(x, y, size.0, size.1))
                .is_none()
            {
                return false;
            }
        }
        let mut held = self.context_menu.write().expect("menu poisoned");
        let Some(menu) = held.as_mut() else {
            return false;
        };
        menu.hover(x, y, size.0, size.1)
    }

    /// A pointer press against the open menu. `NotOpen` when nothing is open;
    /// `Outside` when it was open but the press was elsewhere, which the caller
    /// treats as "dismiss, and let the press mean whatever it meant".
    ///
    /// The screen size is a parameter rather than a field because the surface is
    /// the authority on it and this struct has no business keeping a second
    /// copy that could disagree by a frame.
    pub fn context_menu_click(&self, x: u16, y: u16, size: (u16, u16)) -> ContextClick {
        let mut held = self.context_menu.write().expect("menu poisoned");
        let Some(menu) = held.as_mut() else {
            return ContextClick::NotOpen;
        };
        match menu.click(x, y, size.0, size.1) {
            Some(step) => {
                *held = None;
                ContextClick::Picked(step)
            }
            // A press anywhere else puts it away. The menu is a thing that was
            // raised over the screen, and the first press that is not for it is
            // someone done with it — leaving it up would mean a click on the
            // conversation both did its own thing and left a panel behind.
            None => {
                *held = None;
                ContextClick::Outside
            }
        }
    }

    /// How tall the slash menu would like to be, and at most what it may be.
    ///
    /// Capped well short of the screen so it reads as something that rose out
    /// of the prompt rather than as a second transcript. The cap is a **window**
    /// now rather than a truncation: the list scrolls with its cursor, so a cap
    /// costs no reachability — see [`crate::menu::Slash::window`].
    fn menu_rows(&self, menu: &crate::menu::Slash) -> u16 {
        menu.len().clamp(1, MENU_ROWS as usize) as u16 + menu.header_rows() as u16
    }

    /// Where the menu rises to, over the layout.
    ///
    /// Bottom-anchored to the input field's own top edge and one row taller
    /// than the list, so its first row is a blank margin against the field's
    /// top rule: the menu appears to grow *out of* the prompt. Every row above
    /// that top edge is drawn over whatever the layout put there, and nothing
    /// is given up for it — the rects of the stream, the composer and the
    /// status bar are unchanged by the menu being open.
    fn menu_rect(&self, frame: &Frame, screen: Rect, rows: u16) -> Option<Rect> {
        let field = frame.part(crate::modules::input::ID)?.rect;
        // One for the margin, and no more than fits above the field.
        let want = rows.saturating_add(1).min(field.y);
        if want == 0 {
            return None;
        }
        let x = field.x;
        let w = field.w.min(screen.w.saturating_sub(x));
        if w == 0 {
            return None;
        }
        let y = field.y - want;
        // `want` rows bottom-aligned in the rect, so the last of them is the
        // margin and the list itself hangs from there.
        Some(Rect::new(x, y, w, want))
    }

    /// The menu's rows, top to bottom in `rect`, with its margin last.
    ///
    /// The list's own rows come from [`crate::menu::Slash::render`], which is
    /// also what decides which row is lit and which row a cell is on — one
    /// layout, so the highlight and the pointer cannot disagree. What is left
    /// here is the margin, which is this panel's and not the list's.
    fn menu_lines(
        &self,
        rect: Rect,
        menu: &crate::menu::Slash,
        caps: crate::caps::Caps,
    ) -> Vec<Line> {
        let w = rect.w as usize;
        let room = (rect.h as usize).saturating_sub(1);
        let list = Rect::new(rect.x, rect.y, rect.w, room as u16);
        let mut out = menu.render_with_caps(list, room, caps);
        out.truncate(room);
        // The margin: one blank row of the panel's colour, so the list reads as
        // a surface lifted off the prompt rather than as text floating on it.
        let style = crate::theme::bg(crate::theme::Role::PanelBg)
            .under(crate::theme::fg(crate::theme::Role::PanelFg));
        if menu.header_rows() > 0 {
            out.push(
                Line::styled(
                    format!(
                        "{}{}",
                        crate::i18n::t(crate::i18n::Msg::MentionLegend),
                        " ".repeat(w)
                    ),
                    crate::theme::fg(crate::theme::Role::Muted),
                )
                .truncate(w),
            );
        } else {
            out.push(Line::styled(" ".repeat(w), style).truncate(w));
        }
        out
    }

    /// The tail, with its total held below the pane it has to fit in.
    ///
    /// The geometry hands each module its **visible** height and lets it lay
    /// itself out. That is right when the tail is smaller than the pane and
    /// wrong when it is not: a module taller than the pane is asked for the
    /// whole pane at several different offsets and draws the same picture every
    /// time, so the reader turns the wheel and the screen does not move while
    /// the badge counts up. Capping the total leaves at least one row for the
    /// conversation, which is what makes every scroll position distinct.
    ///
    /// The cap is here rather than inside the renderers because it has to be the
    /// *same* number in the geometry and in `stream_height`: two caps that
    /// disagreed would put the tail's own rows out of reach at the bottom of the
    /// scroll, which is the failure `stream_height` goes to lengths to avoid.
    ///
    /// Rationed **top-down**: the first id gives up its rows first, so the one
    /// against the bottom edge — the newest thing, and the one that answers "is
    /// it stuck?" — keeps its rows longest.
    ///
    /// This was written backwards once: the comment said the bottom kept its
    /// rows and the loop took them from the bottom first. On a long plan in a
    /// short terminal that meant the live line was the first thing to go, which
    /// is the worst of the two to lose — the task list has a `window` for
    /// running out of room, and the live line has nothing to fall back on.
    fn cap_tail(mut heights: Vec<(String, u16)>, pane_h: u16) -> Vec<(String, u16)> {
        // One row for the conversation, at least. A pane of one row cannot hold
        // a tail and a conversation both, and the conversation is what the
        // screen is for.
        let budget = u32::from(pane_h.saturating_sub(1));
        let mut total: u32 = heights.iter().map(|(_, h)| u32::from(*h)).sum();
        // Forward, not reversed: `heights` is in layout order, top to bottom.
        for (_, h) in heights.iter_mut() {
            if total <= budget {
                break;
            }
            let take = (total - budget).min(u32::from(*h));
            *h -= take as u16;
            total -= take;
        }
        heights
    }

    /// The pane a `Stream` was given, split between the conversation and the
    /// view modules riding at its tail.
    ///
    /// `scroll` is measured from the **bottom of the whole pane**, which is what
    /// makes the tail get out of the way first: its rows are the newest content
    /// there is, so they are what a reader scrolling back has already read. Only
    /// once the tail is gone does `block_scroll` leave zero and the conversation
    /// start moving.
    ///
    /// The arithmetic, with `B` block rows and `T` tail rows in a pane of `H`:
    ///
    /// ```text
    /// visible_tail = (T - scroll).clamp(0, H)
    /// block_scroll = (scroll - T).max(0)
    /// scroll_limit = (B + T) - H
    /// ```
    ///
    /// `tail` is empty for every layout that declares none, and then this is the
    /// identity: the whole pane is the block rect and `block_scroll == scroll`.
    ///
    /// **A panel a hand is working in does not scroll away** — a question, or
    /// one of [`HELD`]. The tail getting out of the way first is right for what
    /// has already been read — the live line, the todo list — and wrong for a
    /// panel still in use: the wheel used to spend its first notches rolling a
    /// question off the screen, conversation unmoved, and one notch over the
    /// conversation took a row from `/model`'s level list, which re-laid itself
    /// out in what was left and showed one level of three. So the first such
    /// panel, and whatever rides below it, holds the bottom of the pane, and the
    /// rest of the pane scrolls exactly as above. The limit is unchanged —
    /// `(B + T_rest) - (H - T_held)` is the same `(B + T) - H` — so nothing that
    /// bounds the scroll has to know.
    ///
    /// Browsers and the background input keep their rows on short terminals.
    /// Other held panels can roll away when fewer than [`HOLD_LEAVES`]
    /// transcript rows are available.
    fn pane_geometry(pane: Rect, scroll: usize, heights: &[(String, u16)]) -> Pane {
        let capped = Self::cap_tail(heights.to_vec(), pane.h);
        let held_from = capped.iter().position(|(id, h)| {
            *h > 0 && (HELD.contains(&id.as_str()) || BROWSE_PANELS.contains(&id.as_str()))
        });
        let Some(held_from) = held_from else {
            return Self::pane_geometry_capped(pane, scroll, &capped);
        };
        let (rolling, held) = capped.split_at(held_from);
        let held_h: u16 = held.iter().map(|(_, h)| *h).sum();
        // Browse panels and the background input stay accessible even when
        // the transcript only has a few rows left.
        let first = capped[held_from].0.as_str();
        if first != crate::modules::bg::ID
            && !BROWSE_PANELS.contains(&first)
            && pane.h.saturating_sub(held_h) < HOLD_LEAVES
        {
            return Self::pane_geometry_capped(pane, scroll, &capped);
        }
        let above = Rect::new(pane.x, pane.y, pane.w, pane.h.saturating_sub(held_h));
        let mut out = Self::pane_geometry_capped(above, scroll, rolling);
        let mut y = above.y + above.h;
        for (id, h) in held {
            if *h > 0 {
                out.tail
                    .push((id.clone(), Rect::new(pane.x, y, pane.w, *h)));
            }
            y += *h;
        }
        out
    }

    /// Follow the last transcript row when a browse panel and its context fit
    /// together. Longer conversations use the whole viewport.
    fn browse_pane_room(
        &self,
        mut room: Rect,
        heights: &[(String, u16)],
        moment: &Moment,
    ) -> (Rect, usize) {
        let scroll = moment.scroll.0;
        if !heights
            .iter()
            .any(|(id, height)| *height > 0 && BROWSE_PANELS.contains(&id.as_str()))
        {
            return (room, scroll);
        }
        let tail_rows = heights
            .iter()
            .map(|(_, height)| usize::from(*height))
            .sum::<usize>();
        if tail_rows >= usize::from(room.h) {
            return (room, scroll);
        }
        let mut rows = self.block_total_in(room.w, moment, usize::from(room.h));
        if !self.ask_panel_mounted() {
            rows = rows.saturating_add(self.fallback_ask_lines(room.w, usize::MAX, moment).len());
        }
        let needed = rows.max(1).saturating_add(tail_rows);
        if needed > usize::from(room.h) {
            return (room, scroll);
        }
        room.h = needed as u16;
        // An offset from before a resize or page switch must not hide
        // transcript rows that now all fit.
        (room, 0)
    }

    fn pane_geometry_capped(pane: Rect, scroll: usize, heights: &[(String, u16)]) -> Pane {
        // Everything below is in "distance from the bottom of the pane", which
        // is the coordinate `scroll` is already measured in: `d = 0` is the last
        // row of content. The window shows `[scroll, scroll + h)`.
        let top = scroll.saturating_add(pane.h as usize);
        let tail_full: usize = heights.iter().map(|(_, h)| *h as usize).sum();
        let visible_tail = tail_full.saturating_sub(scroll).min(pane.h as usize) as u16;

        // Walking bottom-up: the ids arrive top-to-bottom, so the last one is
        // the lowest on screen — the newest thing where the eye already is.
        let mut offset = 0usize;
        let mut tail: Vec<(String, Rect)> = Vec::new();
        for (id, h) in heights.iter().rev() {
            let (lo, hi) = (offset, offset + *h as usize);
            // The part of this module the window still covers. A module wholly
            // above the fold contributes nothing and is not placed; one caught
            // half-way keeps its visible rows and the rect is that much shorter,
            // which is the whole reason the module is asked for its own height
            // rather than for the band it would have had.
            let vis_lo = lo.max(scroll);
            let vis_hi = hi.min(top);
            if vis_hi > vis_lo {
                // `d = scroll` is the pane's bottom row, so a module ending at
                // `vis_hi` starts `vis_hi - scroll` rows above that bottom edge.
                let y = pane.y + pane.h - (vis_hi - scroll) as u16;
                tail.push((
                    id.clone(),
                    Rect::new(pane.x, y, pane.w, (vis_hi - vis_lo) as u16),
                ));
            }
            offset += *h as usize;
        }
        tail.reverse();

        Pane {
            scroll_rect: pane,
            block_rect: Rect::new(pane.x, pane.y, pane.w, pane.h.saturating_sub(visible_tail)),
            block_scroll: scroll.saturating_sub(tail_full),
            tail,
        }
    }

    /// Find the prompt belonging to the first visible block, not necessarily
    /// the newest turn. The header is chrome: it never enters the event log,
    /// row index, transcript export or selectable block coordinates.
    fn prompt_header(&self, pane: &Pane, moment: &Moment) -> Option<(BlockId, Line)> {
        let rect = pane.block_rect;
        if rect.h < 4 || rect.w < 16 {
            return None;
        }
        let stream = self.stream.read().expect("stream poisoned");
        let pres = self.presentation.read().expect("presentation poisoned");
        let ctx = crate::block::RenderCtx {
            width: rect.w,
            caps: crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff),
        };
        let index = self.row_index_window(
            &ctx,
            &stream,
            &pres,
            moment.activity,
            self.selection_layout_budget(
                rect.w,
                moment,
                pane.block_scroll,
                rect.h as usize,
                pres.revision(),
            ),
            moment.scroll.0 > 0 || moment.stream_selection.is_some(),
        );
        let distance = pane
            .block_scroll
            .saturating_add(rect.h as usize)
            .min(index.total);
        // The offsets are sorted: jump to the viewport rather than scanning
        // every block on every token in a long session.
        let first = index.first_at(distance);
        let first =
            (first..index.rows.len()).find(|i| index.rows[*i].is_some_and(|row| row.rows > 0))?;
        if stream.slots()[first].block().kind() == "user" {
            return None;
        }
        // A reserved row must not push the reading position into the next
        // prompt while still labeling it with the preceding turn.
        let reduced = index.first_at(distance.saturating_sub(1));
        if (reduced..index.rows.len())
            .find(|i| index.rows[*i].is_some_and(|row| row.rows > 0))
            .is_some_and(|i| stream.slots()[i].block().kind() == "user")
        {
            return None;
        }
        (0..first).rev().find_map(|i| {
            let block = stream.slots()[i].block();
            (block.kind() == "user" && !pres.is_hidden("user"))
                .then(|| {
                    block
                        .content
                        .prompt_header(rect.w)
                        .map(|line| (block.id, line))
                })
                .flatten()
        })
    }

    fn reserve_prompt_header(&self, pane: &mut Pane, moment: &Moment) -> Option<(BlockId, Line)> {
        let header = self.prompt_header(pane, moment)?;
        pane.block_rect.y += 1;
        pane.block_rect.h -= 1;
        pane.scroll_rect.y += 1;
        pane.scroll_rect.h = pane.scroll_rect.h.saturating_sub(1);
        Some(header)
    }

    /// Render the stream's tail into `rect`.
    ///
    /// Blocks are rendered newest-first until the rect is full, then reversed —
    /// so the cost is O(what fits), not O(the conversation) — and what is left
    /// over goes **below** the content rather than above it.
    ///
    /// That last part is a choice, and it is the one a terminal makes: a new
    /// shell prints at the top of the screen and grows downward, and
    /// `atomcode-tuix` does the same (its footer "sits directly below the last
    /// body row, not pinned to the screen bottom"). It used to be the other way
    /// round here — short content pushed to the foot of the pane — which put a
    /// session's opening block against the input box with the blank rows above
    /// it, reading as a screen *ending* rather than one that has just started.
    ///
    /// Turning the padding around does not turn the *scroll* around: with more
    /// content than room the rect is full and there is no padding either way,
    /// and under that threshold `scroll_limit` is zero (see
    /// [`Self::scroll_limit`]), so the reader is pinned to the bottom of
    /// nothing. The newest line stops being the last row on screen exactly when
    /// there is no screenful of conversation yet.
    ///
    /// `scroll` is passed rather than read: the caller is the one that knows how
    /// the pane was split (`pane_geometry` above gives it the blocks' own
    /// share), and a second read of `moment.scroll` here would be a second
    /// answer to a question someone already answered.
    fn stream_lines(
        &self,
        rect: Rect,
        scroll: usize,
        caps: crate::block::ShapeCaps,
        moment: &Moment,
    ) -> (Vec<Line>, Vec<RowOwner>) {
        let activity = moment.activity;
        let tick = moment.tick;
        let stream = self.stream.read().expect("stream poisoned");
        let pres = self.presentation.read().expect("presentation poisoned");
        let mut drawn = self.drawn_rows.lock().expect("drawn rows poisoned");
        drawn.begin_frame();
        let mut out: Vec<Line> = Vec::new();
        // Grown in lockstep with `out`, so a row and its owner cannot get out
        // of step — the alternative is two loops that agree until one changes.
        let mut owner: Vec<RowOwner> = Vec::new();
        let want = rect.h as usize;

        // A question in flight *used* to be drawn here, unconditionally. It is a
        // module riding the tail now ([`crate::modules::ask`]), which is where it
        // belongs for the same reason the live line and the steering bars are: it
        // is the newest thing on screen, it has no answer yet so it is not a
        // block, and it should take its room from the pane in the one place that
        // knows how to split one.
        //
        // Drawn here **only when that panel is not mounted** — `Moment::asking` is
        // what says so, and the tail places nothing for a module that is not
        // there. So this is now the fallback rather than a second copy: the plain
        // lines every screen can draw, for the screen that removed the row. That
        // is what makes the row a product's decision instead of a dependency of
        // the front end.
        if !self.ask_panel_mounted() {
            for line in self
                .fallback_ask_lines(rect.w, want, moment)
                .into_iter()
                .rev()
                .take(want)
            {
                out.push(line);
                owner.push(None); // a question is not a block yet
            }
        }
        // The same table `stream_height` summed, so the two cannot disagree
        // about how tall anything is. It carries the run table too, so the walk
        // below never builds `lids` of its own — that fold is O(slots) and the
        // index already paid for it.
        let index = self.row_index_window(
            &crate::block::RenderCtx {
                width: rect.w,
                caps,
            },
            &stream,
            &pres,
            activity,
            self.history_layout_budget(scroll, want),
            scroll > 0,
        );

        // **Start where the window starts.** Everything newer than this is
        // wholly inside the rows the reader has scrolled past, so stepping
        // through it one slot at a time only buys iterations: on a 1570-slot
        // session that was 5.25 of a 5.37ms frame at the top of the scroll
        // (release, 2026-09-15) for a window 24 rows tall. `jump_to` is a
        // partition point over the prefix sum the index already keeps.
        #[cfg(test)]
        let no_jump = crate::host::NO_JUMP.load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        let no_jump = false;
        let (start, mut skipped, mut below) = if no_jump {
            (
                stream.slots().len().saturating_sub(1),
                0usize,
                None::<SlotRows>,
            )
        } else {
            index.jump_to(scroll)
        };
        // Skipped only in the sense of "not walked": `start` is the slot the
        // window begins in, and the loop below decides the exact boundary from
        // here the same way it always did.
        let walked = stream.slots().len().saturating_sub(start + 1);

        for (i, slot) in stream.slots().iter().enumerate().rev().skip(walked) {
            // Everything this walk needs to decide *whether* to draw came out of
            // the index while it was built: a `None` is a slot the frame draws
            // nothing for — off-screen by kind, empty, or an earlier member of a
            // merged run whose lid the walk below reached first. Asking the
            // block again here was four virtual calls and several string
            // comparisons per slot per frame.
            let Some(entry) = index.rows.get(i).copied().flatten() else {
                continue;
            };
            let block = slot.block();
            let kind = entry.kind;
            let lid = entry.lid;
            // Two different questions. Reasoning and tool calls both fold — that
            // is what ctrl-r and ctrl-t are — but what a click may fold is
            // narrower than what folds: prose is out, because it is what the
            // transcript is for and most of the screen is things the model said.
            // Whether it *can* fold — a property of the content, not of whether
            // it happens to be folded right now. Conflating the two made an
            // already-folded block refuse a click that had just folded it: the
            // click worked once and then the row stopped answering.
            // A Head preview can still open even if the call refuses a one-row fold.
            let foldable =
                !block.content.always_open() || entry.preview || pres.full_open.contains(&block.id);
            // A block that carries a picture is clickable too — clicking its
            // attachment marker or result-image row opens the picture, even
            // though neither folds. Without this the row never enters
            // the hit map and `block_at` could never answer a click on it.
            let carries_image =
                !block.content.image_markers().is_empty() || block.content.result_image().is_some();
            let mut own = ((foldable && CLICKABLE.contains(&kind)) || carries_image)
                .then_some((block.id, kind));
            // The column this block leaves on the left, and the width that is
            // actually left to draw in. Every render below is asked for `room`,
            // never `rect.w` — content wrapped to the full width and then set in
            // would overflow, and the cut in `set_in_row` would eat its last
            // cells.
            let pad = inset(kind);
            let room = rect.w.saturating_sub(pad);
            // One ctx for this block, at the width it is drawn at and the
            // capabilities this frame was composed against. The same two values
            // `row_index` measured it under, so the count and the picture agree.
            let ctx = crate::block::RenderCtx { width: room, caps };
            // Dimmed as well as folded: it is still there to read, and it is no
            // longer what the model sees.
            let dim = |rows: Arc<Vec<Line>>| -> Arc<Vec<Line>> {
                let muted = |line: &Line| {
                    let width = line.width();
                    line.restyle(0, width, |_| crate::theme::fg(crate::theme::Role::Muted))
                };
                if entry.undone {
                    Arc::new(rows.iter().map(muted).collect())
                } else {
                    rows
                }
            };
            let beside = lid
                .filter(|lid| lid.place != Place::Instead)
                .map(|lid| (lid.place, dim(lid_lines(stream.slots(), i, &ctx, lid))));
            let ctx = set_in(&ctx, entry.nested);
            let room = ctx.width;
            let closed = lid.filter(|lid| lid.place == Place::Instead);
            let lines: Arc<Vec<Line>> = if let Some(lid) = closed {
                own = Some((block.id, if lid.opens_run { STEPS_ROW } else { kind }));
                dim(lid_lines(stream.slots(), i, &ctx, lid))
            } else if entry.undone {
                dim(slot.summary_rows(&ctx))
            } else if entry.excerpt {
                slot.excerpt_rows(&ctx).unwrap_or_default()
            } else if entry.folded {
                slot.summary_rows(&ctx)
            } else {
                // The count comes from the index — the same number
                // `stream_height` summed — rather than from a second measurement
                // behind the block's own write lock. That second measurement was
                // one lock acquisition per slot per frame, and on a 1458-slot
                // session it was most of the 13.7ms this path cost per wheel
                // notch (measured, debug, 2026-09-15).
                //
                // With the count in hand, a block entirely above the reader is
                // skipped in arithmetic instead of being rendered and thrown
                // away, which is what makes scrolling back through a long
                // conversation cost the screen rather than the session.
                let n = entry.rows;
                // Not a neighbour if it draws nothing — same as the draw path
                // below, which leaves `below` alone for an empty block.
                if n == 0 {
                    continue;
                }
                // A question in flight can already have filled the screen above
                // this point, in which case nothing below it can be drawn.
                if out.len() >= want {
                    break;
                }
                // `<=` because a block whose last row is the first off-screen one
                // is wholly above the reader. `skipped` never passes `scroll`:
                // each pass adds the block's rows *and the blank under it*, and
                // the guard proved both fit — counting only `n` let the seam
                // push `skipped` one past `scroll`, and the window then started
                // a row higher than the scroll said.
                let seam = usize::from(entry.blank_below(below));
                if n + seam <= scroll.saturating_sub(skipped) {
                    skipped += n + seam;
                    below = Some(entry);
                    continue;
                }
                // Rendered only now, because the count above proved the reader
                // can see this block — and rendering is the one part of this walk
                // that cannot come from a table. Still through `rows_at`, so a
                // growing answer extends its live cache in place.
                let mut lines = drawn.rows_of(slot, &ctx);
                if let Some(since) = moment.welcome_since.filter(|_| kind == "welcome") {
                    let elapsed = moment.now.0.saturating_sub(since.0);
                    block.content.animate_opening(
                        &ctx,
                        elapsed,
                        Arc::make_mut(&mut lines).as_mut_slice(),
                    );
                }
                // A Head preview clips the drawing to the two ends, with the
                // muted fold note between them — the row the index counted as
                // one of `head_rows`, so the count and the picture agree. The
                // note belongs to the block (a click on it opens the call in
                // full), and its pale background is what makes it read as a
                // seam in the call rather than as output.
                if entry.preview {
                    let mut clipped: Vec<Line> = lines[..HEAD_ROWS.min(lines.len())].to_vec();
                    let hidden = lines.len() - 2 * HEAD_ROWS;
                    // On the panel ground, so it reads as a seam in the call
                    // rather than as output; in the plain ink every `点击展开`
                    // takes (`content::tail_ink`), because a click on it
                    // opens the call and muted said so to nobody.
                    let note = Span::styled(
                        crate::i18n::t(crate::i18n::Msg::FoldedLines { hidden }).into_owned(),
                        crate::content::tail_ink()
                            .bg(crate::frame::Color::role(crate::theme::Role::PanelBg)),
                    );
                    clipped.push(Line::from_spans(vec![note]).truncate(room as usize));
                    clipped.extend(lines[lines.len() - HEAD_ROWS..].to_vec());
                    Arc::new(clipped)
                } else {
                    lines
                }
            };
            // A tool call still running blinks its `●` mark, so a live call reads
            // apart from a finished one at a glance. Presentation, not
            // content: the block draws a still mark (`RenderCtx` carries no phase,
            // by design), and the blink is laid on here — the same layer that dims
            // an undone block — where the injected tick legitimately lives. Half
            // of the cycle leaves the mark out; the other is the mark as drawn, so
            // a still frame (tick 0) has it, and a lid (its own liveness
            // indicator) is left alone.
            const PULSE_TICKS: u64 = 4; // ~440ms a phase at the ~110ms animation tick
            let lines = if lid.is_none_or(|lid| lid.place != Place::Instead)
                && !entry.undone
                && (tick / PULSE_TICKS) % 2 == 1
                && block.content.as_tool_call().is_some_and(|c| c.is_running())
            {
                let mut rows = (*lines).clone();
                if let Some(first) = rows.first_mut() {
                    // Restyling cuts the mark's one cell out as its own span.
                    let mut row = first.restyle(0, 1, |style| style);
                    if let Some(mark) = row.spans.first_mut() {
                        *mark = mark.recut(" ");
                    }
                    *first = row;
                }
                Arc::new(rows)
            } else {
                lines
            };
            if lines.is_empty() {
                continue;
            }
            // A lid's rows are a run's, not one block's, so `rows_at` cannot
            // measure them and the same skip is decided here instead — same
            // arithmetic, same reason.
            let n = lines.len() + beside.as_ref().map_or(0, |(_, rows)| rows.len());
            if out.len() >= want {
                break;
            }
            let blank = entry.blank_below(below);
            let seam = usize::from(blank);
            if n + seam <= scroll.saturating_sub(skipped) {
                skipped += n + seam;
                below = Some(entry);
                continue;
            }
            below = Some(entry);
            // The blank belongs to the seam between this block and the one
            // below it, so it goes into the buffer first: rows go in
            // bottom-to-top, and a row pushed before this block's own rows ends
            // up between the two. It belongs to nobody — a click there folds
            // nothing.
            if blank && out.len() < want {
                if skipped < scroll {
                    skipped += 1;
                } else {
                    out.push(Line::empty());
                    owner.push(None);
                }
            }
            // The margin is added as the rows go in, and only to the rows that go
            // in: the two renderers a block has — `lines` and the incremental
            // `render_settled` the live cache drives — are both reached above, so
            // one call covers a streaming answer and a settled one alike. Doing
            // it inside the block would mean doing it twice, and the two would
            // drift the moment one of them was missed.
            //
            // Rows counted from the bottom, because the scroll offset is: the
            // first `scroll - skipped` of them are above the window and are
            // stepped over, and of what is left the rect takes what it has room
            // for. Everything above that is not copied at all — a block can be
            // taller than the screen, and it is the screen the frame costs.
            let from_bottom = scroll.saturating_sub(skipped).min(n);
            let take = want.saturating_sub(out.len()).min(n - from_bottom);
            skipped += from_bottom;
            let (from, to) = (n - from_bottom - take, n - from_bottom);
            let lead = if entry.nested {
                Some(Span::raw(" ".repeat(usize::from(pad + NEST))))
            } else {
                opener(kind)
            };
            // Top to bottom: the step, and the rows of its run on the side of it
            // they belong.
            let mut parts = vec![(&lines, lead, own)];
            if let Some((place, rows)) = &beside {
                let run = (rows, opener(kind), Some((block.id, STEPS_ROW)));
                parts.insert(usize::from(*place == Place::Under), run);
            }
            let mut foot = n;
            for (rows, lead, own) in parts.into_iter().rev() {
                let head = foot - rows.len();
                let window = from.clamp(head, foot) - head..to.clamp(head, foot) - head;
                window_into(&mut out, &mut owner, rows, window, lead, rect.w, own);
                foot = head;
            }
            if out.len() >= want {
                break;
            }
        }
        out.reverse();
        owner.reverse();
        // What is left over is blank rows **under** the content, so the
        // conversation starts at the top of the pane and grows down into them.
        // See this function's own doc for why, and for why this is not the same
        // question as which end the *scroll* is measured from.
        let pad = want.saturating_sub(out.len());
        out.extend(vec![Line::empty(); pad]);
        owner.extend(vec![None; pad]);
        (out, owner)
    }

    /// Compose one frame.
    pub fn compose(&self, size: (u16, u16)) -> Frame {
        self.compose_with_approval(size).0
    }

    /// Show the picture the composer's caret is at, small, above the field.
    ///
    /// Only on a terminal that draws images: a panel of blank cells on one that
    /// cannot would hide the conversation for nothing. Only when it fits whole
    /// above the field and leaves the field's own width mostly free.
    fn place_attachment_preview(&self, frame: &mut Frame, moment: &Moment) {
        if !crate::terminal_image::supported(moment.caps.graphics) || moment.secret.is_some() {
            return;
        }
        let Some(field) = frame.part(crate::modules::input::ID).map(|part| part.rect) else {
            return;
        };
        let Some((marker, picture)) =
            crate::image_preview::marker_at_caret(&moment.input, moment.caret, &moment.attachments)
        else {
            return;
        };
        let thumb = {
            let mut cached = self
                .attachment_preview
                .lock()
                .expect("attachment preview poisoned");
            match cached.as_ref() {
                Some((made_from, thumb)) if Arc::ptr_eq(made_from, &picture) => thumb.clone(),
                _ => {
                    let thumb = crate::image_preview::thumbnail(&picture);
                    *cached = Some((picture, thumb.clone()));
                    thumb
                }
            }
        };
        let Some(thumb) = thumb else {
            return;
        };
        // A cell of padding all round; a third of the field's width at most,
        // and what is left above the field.
        let max_cols = (field.w / 3)
            .saturating_sub(2)
            .min(crate::image_preview::MAX_COLS);
        let max_rows = field
            .y
            .saturating_sub(2)
            .min(crate::image_preview::MAX_ROWS);
        let Some((cols, rows)) =
            crate::image_preview::cells(thumb.width, thumb.height, max_cols, max_rows)
        else {
            return;
        };
        if cols < 4 || rows < 2 {
            return;
        }
        let (w, h) = (cols + 2, rows + 2);
        let rect = Rect::new(field.right().saturating_sub(w + 1), field.y - h, w, h);
        let style = crate::theme::bg(crate::theme::Role::PanelBg)
            .under(crate::theme::fg(crate::theme::Role::PanelFg));
        let width = usize::from(w);
        // Which picture it is, on the top padding row when it fits: the text
        // may hold several markers and the panel shows the last.
        let label = format!(" {}", crate::attach::marker(marker));
        let top = if crate::width::str_width(&label) < width {
            let pad = width - crate::width::str_width(&label);
            format!("{label}{}", " ".repeat(pad))
        } else {
            " ".repeat(width)
        };
        let mut lines = vec![Line::styled(top, style)];
        lines.extend((0..=rows).map(|_| Line::styled(" ".repeat(width), style)));
        lines[1].image = Some(crate::terminal_image::Image {
            rect: Rect::new(1, 0, cols, rows),
            png: crate::terminal_image::Png::Shared(thumb.png),
        });
        frame.place("attachment-preview", rect, lines);
    }

    /// Every prompt, oldest first, and which one the reader is in: the one whose
    /// turn the top row belongs to, or the newest when the view is at the bottom.
    ///
    /// Asked of the row index, like the pinned prompt: the rows remembered for
    /// clicks name only the blocks a click acts on.
    fn prompts_and_reading(&self, stream: &Stream, moment: &Moment) -> (Vec<BlockId>, usize) {
        let slots = stream.slots();
        let pres = self.presentation.read().expect("presentation poisoned");
        let prompts = crate::turn_rail::prompts(slots, &pres);
        let ids = prompts.iter().map(|i| slots[*i].block().id).collect();
        let newest = prompts.len().saturating_sub(1);
        if moment.scroll.0 == 0 {
            return (ids, newest);
        }
        let room = *self.last_room.lock().expect("room poisoned");
        let pane = Self::pane_geometry(room, moment.scroll.0, &self.tail_heights(room, moment));
        let ctx = crate::block::RenderCtx {
            width: room.w,
            caps: crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff),
        };
        let index = self.row_index_window(
            &ctx,
            stream,
            &pres,
            moment.activity,
            self.history_layout_budget(moment.scroll.0, room.h as usize),
            true,
        );
        let top = pane
            .block_scroll
            .saturating_add(pane.block_rect.h as usize)
            .min(index.total);
        let from = index.first_at(top);
        let first = (from..index.rows.len())
            .find(|i| index.rows[*i].is_some_and(|row| row.rows > 0))
            .unwrap_or(slots.len());
        let current = prompts.partition_point(|p| *p <= first).saturating_sub(1);
        (ids, current)
    }

    /// Whether the person is busy with something the ticks must not interrupt:
    /// a question or approval, a password, a flow, a menu.
    ///
    /// The one answer for drawing, previewing and pressing, so a tick that is
    /// on screen always works and one that would not is not there.
    fn turn_rail_yields(&self, moment: &Moment) -> bool {
        moment.asking.is_some()
            || moment.fallback_approval.is_some()
            || moment.secret.is_some()
            || self.asks.is_waiting()
            || self.overlays.current().is_some()
            || self.menu_open()
            || self.context_menu_open()
    }

    /// The prompt ticks, and the preview when the pointer rests on one.
    fn place_turn_rail(&self, frame: &mut Frame, track: Rect, conversation: Rect, moment: &Moment) {
        if self.turn_rail_yields(moment) {
            return;
        }
        let stream = self.stream.read().expect("stream poisoned");
        let slots = stream.slots();
        let (ids, current) = self.prompts_and_reading(&stream, moment);
        let Some(rail) = crate::turn_rail::Rail::new(
            track,
            conversation.bottom(),
            &ids,
            current,
            moment.rail_pointer,
        ) else {
            return;
        };
        for (rect, line) in rail.rows(&moment.caps) {
            frame.place("turn-rail", rect, vec![line]);
        }
        if let Some((prompt, y)) = rail.hovered() {
            if let Some((rect, lines)) = crate::turn_rail::preview(
                slots,
                prompt,
                y,
                conversation,
                track.right(),
                &moment.caps,
            ) {
                frame.place("turn-preview", rect, lines);
            }
        }
        self.hits.lock().expect("hits poisoned").turn_rail = Some(rail);
    }

    pub(crate) fn turn_rail_shown(&self) -> bool {
        self.hits.lock().expect("hits poisoned").turn_rail.is_some()
    }

    /// The prompt whose painted tick is under a point.
    pub(crate) fn turn_rail_at(&self, x: u16, y: u16) -> Option<BlockId> {
        let id = {
            let hits = self.hits.lock().expect("hits poisoned");
            hits.turn_rail.as_ref()?.at(x, y)?
        };
        // Asked again: a question can arrive after the frame was painted.
        let moment = self.moment.read().expect("moment poisoned");
        (!self.turn_rail_yields(&moment)).then_some(id)
    }

    /// The scroll offset of the nearest prompt above (`back`) or below the
    /// reading position. Past the newest one is the bottom.
    pub(crate) fn step_prompt(&self, back: bool, moment: &Moment) -> Option<usize> {
        let (ids, current) = {
            let stream = self.stream.read().expect("stream poisoned");
            self.prompts_and_reading(&stream, moment)
        };
        let here = moment.scroll.0;
        // Several short turns can share the last screenful and so an offset;
        // a step has to move, so those are passed over.
        if back {
            ids.iter()
                .take(current + 1)
                .rev()
                .filter_map(|id| self.prompt_scroll(*id, moment))
                .find(|scroll| *scroll > here)
        } else {
            ids.iter()
                .skip(current)
                .filter_map(|id| self.prompt_scroll(*id, moment))
                .find(|scroll| *scroll < here)
                .or(Some(0))
        }
    }

    pub(crate) fn compose_with_approval(
        &self,
        size: (u16, u16),
    ) -> (Frame, Option<crate::ask::PresentedApproval>) {
        let (w, h) = size;
        let mut approval = None;
        let mut frame = Frame::new(w, h);
        {
            let mut hits = self.hits.lock().expect("hits poisoned");
            hits.scrollbar = None;
            hits.turn_rail = None;
            hits.prompt_header = None;
            hits.jump = None;
        }
        let mut moment = self.moment.read().expect("moment poisoned").clone();
        moment.reasoning_open = self
            .presentation
            .read()
            .expect("presentation poisoned")
            .showing("reasoning")
            == Showing::Open;
        // This frame's bitmaps, as a snapshot. Here because `View::render` cannot
        // reach a service — the module reads `viewport.moment.rasters`, the same
        // road `members` travels. One `Arc` bump per frame: the map is rebuilt on
        // a write, not on a draw.
        moment.rasters = self.rasters.view();
        // A wizard that is up, into the moment for the same reason the rasters
        // are: a module draws from the moment. Drawn in a box below otherwise.
        self.show_flow(&mut moment, size);
        // The shape half of what this terminal can draw, taken once from the
        // moment this frame was composed against and handed down. Built here
        // rather than read inside `rows_at` because `stream_height`'s contract is
        // that the caller may already hold the moment's write lock (two callers
        // in `plugin.rs` do), so nothing below may take it again.
        let caps = crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff);

        let layout = self.layout.tree();
        let modules = self.modules.clone();
        let pruned = layout.prune(&|id| modules.has_view(id));

        // Ask each module how much room it would like, then let the tree
        // decide. Requests, not seizures.
        let asked = |id: &str| -> u16 { asked_height(&modules, id, &moment, w) };
        for (region, rect) in pruned.layout_with(Rect::sized(w, h), &asked) {
            if rect.is_empty() {
                continue;
            }
            match region {
                Region::Stream { tail } => {
                    let region = rect;
                    let rect = crate::turn_rail::content_rect(rect, &moment);
                    // The pane is split before anything is drawn: the modules
                    // riding the tail take their rows off the bottom, and what
                    // is left is the conversation's. With no tail declared this
                    // is the identity — one rect, the offset unchanged — which
                    // is why every layout in this build still composes the same
                    // frame it did before the split existed.
                    let heights = self.tail_heights_of(&tail, rect, &moment);
                    let (pane_room, scroll) = self.browse_pane_room(rect, &heights, &moment);
                    moment.scroll.0 = scroll;
                    let mut pane = Self::pane_geometry(pane_room, scroll, &heights);
                    let conversation = pane.block_rect;
                    let header_rect =
                        Rect::new(pane.block_rect.x, pane.block_rect.y, pane.block_rect.w, 1);
                    let prompt_header =
                        self.reserve_prompt_header(&mut pane, &moment)
                            .map(|(id, line)| {
                                frame.place("stream.prompt", header_rect, vec![line]);
                                (header_rect, id)
                            });
                    // A selection held by what it covers is drawn where that is
                    // now — this frame's window onto it.
                    if let Some(sel) = moment.stream_selection {
                        let view = BlockView {
                            rect: pane.block_rect,
                            scroll: pane.block_scroll,
                            total: self.block_total(pane.block_rect.w, &moment),
                        };
                        moment.selection = Some(crate::moment::Selection {
                            anchor: view.screen_of(sel.anchor),
                            head: view.screen_of(sel.head),
                        });
                    }
                    let (lines, owners) =
                        self.stream_lines(pane.block_rect, pane.block_scroll, caps, &moment);
                    if let Some(sheet) = moment.fallback_approval.as_ref() {
                        if !self.ask_panel_mounted() {
                            approval =
                                crate::modules::ask::presented_approval(sheet, pane.block_rect);
                        }
                    }
                    *self.hits.lock().expect("hits poisoned") = Hits {
                        rect: pane.block_rect,
                        rows: owners,
                        prompt_header,
                        reasoning_toggle: None,
                        jump: None,
                        scrollbar: None,
                        turn_rail: None,
                        field: None,
                        ask: None,
                        team: None,
                        todo: None,
                        todo_total: 0,
                        settings: None,
                        providers: None,
                        plugins: None,
                        tools: None,
                        mcp: None,
                        rewind: None,
                        resume: None,
                        sheet: None,
                        bg: None,
                        menu: None,
                    };
                    *self.last_room.lock().expect("room poisoned") = pane_room;
                    frame.place("stream", pane.block_rect, lines);
                    // Asked first: how far the conversation scrolls takes a walk
                    // over the whole of it, and most screens have no bar.
                    let bar = (rect.right() < w
                        && crate::scrollbar::visible(&moment, tokio::time::Instant::now()))
                    .then(|| {
                        crate::scrollbar::Bar::new(
                            Rect::new(rect.right(), pane.scroll_rect.y, 1, pane.scroll_rect.h),
                            self.scroll_limit(size, &moment),
                            moment.scroll.0,
                            pane.scroll_rect.h,
                        )
                    })
                    .flatten();
                    if let Some(bar) = bar {
                        frame.place("conversation-scrollbar", bar.track, bar.lines(&moment.caps));
                        self.hits.lock().expect("hits poisoned").scrollbar = Some(bar);
                    }
                    // A tail module is placed under **its own id**, not a
                    // path: `named_twice` already refuses a tree that names one
                    // both as a tail id and as a leaf, so an id is unique in a
                    // frame and everything that finds a module by name —
                    // `part("live")`, the click handler, the tests — keeps
                    // working without knowing where the module sits. The rect is
                    // what the window covers: a module half scrolled out is
                    // asked for its visible height and lays itself out in it,
                    // rather than being sliced.
                    for (id, tail_rect) in &pane.tail {
                        let Some(view) = modules.view(id) else {
                            continue;
                        };
                        let vp = crate::moment::Viewport::new(*tail_rect, &moment);
                        let mut lines = view.render(&vp);
                        lines.truncate(tail_rect.h as usize);
                        // A click inside the question panel has to find the
                        // answer it landed on, and only the host knows where the
                        // panel was put. Recorded for the same reason the
                        // composer's rect is: the press is answered from the
                        // frame that is on screen, not from a formula that would
                        // have to reproduce the tail's split.
                        if id == crate::modules::ask::ID {
                            self.hits.lock().expect("hits poisoned").ask = Some(*tail_rect);
                            if let Some(sheet) = moment
                                .asking
                                .as_ref()
                                .filter(|sheet| sheet.is_tool_approval())
                            {
                                approval =
                                    crate::modules::ask::presented_approval(sheet, *tail_rect);
                            }
                        }
                        if id == crate::modules::todo::ID {
                            let mut hits = self.hits.lock().expect("hits poisoned");
                            hits.todo = Some(*tail_rect);
                            hits.todo_total = match view.height(&moment, tail_rect.w) {
                                Height::Hug(n) if moment.todo_expanded => {
                                    usize::from(n.saturating_sub(2))
                                }
                                _ => 0,
                            };
                        }
                        // Record the settings rect so a resized panel keeps its click targets.
                        if id == crate::modules::settings::ID {
                            self.hits.lock().expect("hits poisoned").settings = Some(*tail_rect);
                        }
                        // The other browse panels also use their painted rects.
                        if id == crate::modules::providers::ID {
                            self.hits.lock().expect("hits poisoned").providers = Some(*tail_rect);
                        }
                        // And the plugins panel, which rides the same tail.
                        if id == crate::modules::plugins::ID {
                            self.hits.lock().expect("hits poisoned").plugins = Some(*tail_rect);
                        }
                        // And the tools panel.
                        if id == crate::modules::tools::ID {
                            self.hits.lock().expect("hits poisoned").tools = Some(*tail_rect);
                        }
                        // And the MCP panel, which rides the same tail and is
                        // worked with the same pointer.
                        if id == crate::modules::mcp::ID {
                            self.hits.lock().expect("hits poisoned").mcp = Some(*tail_rect);
                        }
                        // And the rewind panel.
                        if id == crate::modules::rewind::ID {
                            self.hits.lock().expect("hits poisoned").rewind = Some(*tail_rect);
                        }
                        // And the resume panel, worked with the same pointer.
                        if id == crate::modules::resume::ID {
                            self.hits.lock().expect("hits poisoned").resume = Some(*tail_rect);
                        }
                        // And the bottom sheet (`/agents`, `/cd`, `/diff`, `/view`).
                        if id == crate::modules::sheet::ID {
                            self.hits.lock().expect("hits poisoned").sheet = Some(*tail_rect);
                        }
                        // And the background panel.
                        if id == crate::modules::bg::ID {
                            self.hits.lock().expect("hits poisoned").bg = Some(*tail_rect);
                        }
                        frame.place(id.clone(), *tail_rect, lines);
                    }
                    if let Some(track) = crate::turn_rail::track(region, pane_room, &moment) {
                        self.place_turn_rail(&mut frame, track, conversation, &moment);
                    }
                }
                Region::Module(id) => {
                    let Some(view) = modules.view(&id) else {
                        continue;
                    };
                    let vp = crate::moment::Viewport::new(rect, &moment);
                    let mut lines = view.render(&vp);
                    // Arbitration is the host's, so a module can request but
                    // never seize: too many lines are clipped, never allowed to
                    // push a neighbour off the screen.
                    let cap = match view.height(&moment, rect.w) {
                        Height::Fixed(n) => n.min(rect.h),
                        Height::Hug(n) => n.min(rect.h),
                        Height::Fill => rect.h,
                    } as usize;
                    lines.truncate(cap);
                    if id == crate::modules::input::ID {
                        frame.cursor = Some(crate::modules::input::caret(&moment, rect));
                        self.hits.lock().expect("hits poisoned").field = Some(rect);
                    }
                    if id == crate::modules::team::ID {
                        self.hits.lock().expect("hits poisoned").team = Some(rect);
                    }
                    if id == crate::modules::todo::ID {
                        let mut hits = self.hits.lock().expect("hits poisoned");
                        hits.todo = Some(rect);
                        hits.todo_total = match view.height(&moment, rect.w) {
                            Height::Hug(n) if moment.todo_expanded => {
                                usize::from(n.saturating_sub(2))
                            }
                            _ => 0,
                        };
                    }
                    frame.place(id, rect, lines);
                }
                _ => {}
            }
        }

        // The slash menu rises over the layout, out of the prompt. Drawn here,
        // after every region has its rect, so it composes as an overlay rather
        // than as a region: nothing above the field is resized to make room,
        // and the rows it covers are covered rather than taken away.
        //
        // Its rect is left behind in `hits` for the same reason the question
        // panel's is: a pointer has to be answered from the picture that was on
        // screen. The panel hangs off the field's top edge and its window
        // scrolls with the cursor, so re-deriving either at the press is a
        // second layout to keep in step with this one.
        let menu = self.menu.read().expect("menu poisoned").clone();
        if !menu.is_empty() {
            if let Some(rect) = self.menu_rect(&frame, Rect::sized(w, h), self.menu_rows(&menu)) {
                frame.place("menu", rect, self.menu_lines(rect, &menu, moment.caps));
                self.hits.lock().expect("hits poisoned").menu = Some(rect);
            }
        } else {
            // A `Ctrl+R` search's matches rise from the prompt the same way, in
            // the same place: the two are never up together (typing a search
            // query is not typing a command). Not left in `hits` — a click on a
            // match is not a gesture this list answers yet, and the slash
            // menu's slot would read one as a command.
            let moment = self.moment.read().expect("moment poisoned");
            if let Some(search) = moment.search.as_ref() {
                let rows = crate::search::list_rows(search) as u16;
                if rows > 0 {
                    if let Some(rect) = self.menu_rect(&frame, Rect::sized(w, h), rows) {
                        let room = (rect.h as usize).saturating_sub(1);
                        let mut lines = crate::search::list_lines(
                            &moment.history,
                            search,
                            rect.w as usize,
                            room,
                        );
                        let style = crate::theme::bg(crate::theme::Role::PanelBg)
                            .under(crate::theme::fg(crate::theme::Role::PanelFg));
                        let width = rect.w as usize;
                        // Top-aligned in the rect with its margin last, as the
                        // menu is: the list hangs off the field's top edge.
                        while lines.len() < room {
                            lines.insert(0, Line::styled(" ".repeat(width), style));
                        }
                        lines.push(Line::styled(" ".repeat(width), style));
                        frame.place("history-search", rect, lines);
                    }
                }
            }
        }

        // The picture about to be sent, over the conversation at the field's
        // top right — never over a menu or a search, which hang from the same
        // edge and are what the person is working with.
        if frame.part("menu").is_none() && frame.part("history-search").is_none() {
            self.place_attachment_preview(&mut frame, &moment);
        }

        // Reserve the right end of the composer's upper rule so the badge
        // stays by the input as the conversation's tail panels grow or shrink.
        if moment.scroll.0 > 0
            && moment.secret.is_none()
            && frame.part("stream").is_some_and(|part| part.rect.h > 0)
            && frame.part("menu").is_none()
            && frame.part("history-search").is_none()
        {
            let label = crate::i18n::t(crate::i18n::Msg::MoreBelow {
                arrow: moment.caps.g(crate::caps::Glyph::Down),
                lines: moment.scroll.0,
            })
            .into_owned();
            // Leave a cell at the terminal edge and some rule before the badge.
            let want = crate::width::str_width(&label);
            if let Some(input) = frame
                .parts
                .iter_mut()
                .find(|part| part.owner == crate::modules::input::ID)
            {
                let rect = input.rect;
                if let Some(rule) = input.lines.first_mut() {
                    if want + 3 <= usize::from(rect.w) {
                        let rule_width = usize::from(rect.w) - want - 1;
                        *rule = crate::modules::input::upper_rule(&moment, rule_width);
                        let badge = Rect::new(rect.x + rule_width as u16, rect.y, want as u16, 1);
                        let style = crate::theme::bg(crate::theme::Role::PanelBg)
                            .under(crate::theme::fg(crate::theme::Role::PanelFg));
                        frame.place("jump-to-bottom", badge, vec![Line::styled(label, style)]);
                        self.hits.lock().expect("hits poisoned").jump = Some(badge);
                    }
                }
            }
        }

        if let (Some(shown), Some(modal), Some(part)) = (
            moment.flow.as_ref(),
            self.overlays.current(),
            frame.part("flow"),
        ) {
            let room = part.rect.h.saturating_sub(3) as usize;
            modal.set_scroll_limit(shown.lines.len().saturating_sub(1).saturating_sub(room));
        }

        // A flow is at the foot of the screen, where the composer was: the
        // keys are its, not the field's, so nothing puts a caret there.
        if moment.flow.is_some() {
            frame.cursor = None;
        }
        // Without the panel that draws it at the foot of the screen, a flow is
        // drawn last, over everything, in a box of its own — still on screen,
        // still answering its keys.
        if let (None, Some(modal)) = (moment.flow.as_ref(), self.overlays.current()) {
            let rect = crate::overlay::modal_rect(Rect::sized(w, h), modal.size(), modal.rows());
            if !rect.is_empty() {
                let vp = crate::moment::Viewport::new(
                    Rect::new(
                        rect.x + 1,
                        rect.y + 1,
                        rect.w.saturating_sub(2),
                        rect.h.saturating_sub(2),
                    ),
                    &moment,
                );
                let mut body = modal.render(&vp);
                let hint = body.pop();
                let room = vp.rect.h.saturating_sub(1) as usize;
                modal.set_scroll_limit(body.len().saturating_sub(room));
                let mut body: Vec<_> = body
                    .into_iter()
                    .skip(modal.scroll_offset())
                    .take(room)
                    .collect();
                if vp.rect.h > 0 {
                    body.extend(hint);
                }
                frame.place(
                    modal.id(),
                    rect,
                    crate::overlay::framed(&modal.title(), body, rect, &moment.caps),
                );
                frame.cursor = None;
            }
        }

        // Last, over everything, including a modal: the selection is a
        // rectangle on the screen, and the screen is what was pointed at.
        if let Some(sel) = moment.selection {
            frame.highlight_for_caps(&sel, moment.caps);
        }

        // Last of all, and after the selection on purpose: the context menu is
        // a panel that was raised over the screen, so it wins every cell it
        // covers. Drawn before the highlight it would be recoloured by a
        // selection that runs under it — the menu's own rows came out striped
        // where a selection crossed them, which is what a menu covering what it
        // covers is not supposed to look like.
        if let Some(menu) = self.context_menu.write().expect("menu poisoned").as_mut() {
            // A menu that was raised over a selection is about *those words*,
            // which are held by what they cover: re-derive where they are now, so
            // the panel is drawn beside them this frame rather than beside where
            // they were when the button went down. A composer menu holds nothing
            // and keeps the cell it was asked for.
            if menu.follows {
                menu.hold = moment
                    .selection
                    .filter(|s| !s.is_empty())
                    .map(selection_rect);
            }
            let rect = menu.rect(w, h);
            if !rect.is_empty() {
                let vp = crate::moment::Viewport::new(rect, &moment);
                frame.place("context-menu", rect, menu.render(&vp));
            }
        }

        self.hits.lock().expect("hits poisoned").reasoning_toggle = frame
            .part(crate::modules::live::ID)
            .and_then(|part| crate::modules::live::reasoning_toggle_rect(part, &moment));
        crate::terminal_image::animate(&mut frame, moment.mascot_started, moment.now);

        debug_assert!(
            frame.containment_violations().is_empty(),
            "a module drew outside its rect: {:?}",
            frame.containment_violations()
        );
        *self.painted.lock().expect("counter poisoned") += 1;
        (frame, approval)
    }

    /// How many rows the conversation gets on a screen this size.
    ///
    /// The other half of a scroll bound. Scrolling back is limited by how much
    /// there is to read *minus what is already on screen*: without the second
    /// term the stream scrolls off its own top and the region goes blank, which
    /// reads as the conversation having been lost.
    pub fn stream_rows(&self, size: (u16, u16), moment: &Moment) -> u16 {
        self.stream_rows_in(self.stream_room(size, moment), moment)
    }

    fn stream_rows_in(&self, room: Rect, moment: &Moment) -> u16 {
        let heights = self.tail_heights(room, moment);
        let (room, scroll) = self.browse_pane_room(room, &heights, moment);
        let pane = Self::pane_geometry(room, scroll, &heights);
        room.h
            .saturating_sub(u16::from(self.prompt_header(&pane, moment).is_some()))
    }

    /// Keep the first visible block in view when wrapping or pane height changes.
    /// A zero offset follows incoming output and must stay at the bottom.
    pub(crate) fn reanchor_after_resize(&self, old: (u16, u16), new: (u16, u16)) {
        self.reanchor(old, new, |_| {});
    }

    /// The same for a change to the moment that moves the conversation's edge,
    /// such as the prompt ticks' gutter coming and going with the mouse.
    pub(crate) fn reanchor(
        &self,
        old: (u16, u16),
        new: (u16, u16),
        change: impl FnOnce(&mut Moment),
    ) {
        let mut m = self.moment.write().expect("moment poisoned");
        let before = if m.scroll.0 == 0 {
            None
        } else {
            self.block_view(old, &m)
        };
        change(&mut m);
        let Some(before) = before else {
            return;
        };
        let after = self.stream_room(new, &m);
        if before.rect.is_empty() || after.is_empty() {
            return;
        }
        // A question with no panel to ride holds the foot of the pane at every
        // scroll position, so its rows are not the conversation's on either side.
        let question = |width| {
            if self.ask_panel_mounted() {
                0
            } else {
                self.fallback_ask_lines(width, usize::MAX, &m).len()
            }
        };
        let (asked_before, asked_after) = (question(before.rect.w), question(after.w));
        let distance = before
            .scroll
            .saturating_add(usize::from(before.rect.h).saturating_sub(asked_before));
        let caps = crate::block::ShapeCaps::of(&m.caps).with_diff_wrap(!m.clip_diff);
        let target = {
            let stream = self.stream.read().expect("stream poisoned");
            let pres = self.presentation.read().expect("presentation poisoned");
            let measure = |width, budget| {
                self.row_index_window(
                    &crate::block::RenderCtx { width, caps },
                    &stream,
                    &pres,
                    m.activity,
                    budget,
                    true,
                )
            };
            let index = measure(before.rect.w, distance);
            let depth = distance.min(index.total);
            if depth == 0 {
                return;
            }
            let (slot, _, _) = index.jump_to(depth - 1);
            let Some(row) = index.rows[slot] else { return };
            let offset = index.skip_from(slot) - depth;
            drop(index);

            // With paged history a narrower pane can need more than one page
            // to reach the old block. Only extend the measured suffix as needed.
            let mut budget = self
                .history_layout_budget(m.scroll.0, after.h as usize)
                .max(1);
            loop {
                let index = measure(after.w, budget);
                if index.loaded_start <= slot {
                    let Some(next) = index.rows[slot] else { return };
                    // Approximate progress inside wrapped prose. A separating
                    // blank belongs to the preceding block, after its last row.
                    let within = (offset * next.rows + row.rows / 2) / row.rows;
                    break index.skip_from(slot).saturating_sub(within);
                }
                budget = budget.saturating_mul(2);
            }
        };
        let (total, tail) = self.stream_height_in(after, &m);
        let bottom = (target + tail + asked_after).min(total);
        // Whether the pane gives a row to the prompt header depends on where it
        // is scrolled to, so ask again from the position just worked out.
        for _ in 0..2 {
            let rows = usize::from(self.stream_rows(new, &m));
            m.scroll.0 = bottom.saturating_sub(rows);
        }
    }

    /// The box the conversation gets on a screen of `size`.
    ///
    /// **The only place a stream's size is worked out**, and it is a `Rect`
    /// rather than a pair of numbers because both dimensions matter and they
    /// are used for different things: the width is what every block is
    /// *measured* at, and the height is what the tail has to share with it.
    ///
    /// Taking the width from the screen instead is the mistake this exists to
    /// stop. Under `wide` the conversation is 65% of the screen, so a block
    /// measured at the full width wraps into fewer rows than the frame draws —
    /// and a reader scrolled back drifts by the difference, one chunk at a
    /// time.
    fn stream_room(&self, size: (u16, u16), moment: &Moment) -> Rect {
        let (w, h) = size;
        let modules = self.modules.clone();
        let pruned = self.layout.tree().prune(&|id| modules.has_view(id));
        let asked = |id: &str| -> u16 { asked_height(&modules, id, moment, w) };
        pruned
            .layout_with(Rect::sized(w, h), &asked)
            .into_iter()
            .find_map(|(region, rect)| {
                matches!(region, Region::Stream { .. })
                    .then(|| crate::turn_rail::content_rect(rect, moment))
            })
            .unwrap_or_else(|| Rect::sized(w, h))
    }

    /// How far back the stream can be scrolled, in rendered lines. Zero when
    /// everything there is to read is already on screen.
    /// The moment is an argument, not a field read: the caller is holding the
    /// write lock on it when it asks, and a `RwLock` does not forgive that.
    pub fn scroll_limit(&self, size: (u16, u16), moment: &Moment) -> usize {
        let room = self.stream_room(size, moment);
        self.stream_height_in(room, moment)
            .0
            .saturating_sub(self.stream_rows_in(room, moment) as usize)
    }

    /// How many rendered lines the stream currently holds, for scroll bounds.
    ///
    /// Every row the painter draws is counted here, and no others: the blanks
    /// between blocks, and — the same question asked the same way — a kind the
    /// reader has hidden, which the painter skips and this therefore skips too.
    /// Get one wrong in either direction and the scroll is measured against a
    /// screen that never existed: count a row nobody drew and the last few rows
    /// of a long transcript can never be scrolled to, because the limit is this
    /// number minus the height of the window; miss one that was drawn and the
    /// top goes out of reach the same way.
    ///
    /// [`stream_lines`]: Self::stream_lines
    ///
    /// The row index keeps the previous total and repairs the affected
    /// suffix when a chunk arrives while the reader is scrolled back.
    pub fn stream_height(&self, size: (u16, u16), moment: &Moment) -> usize {
        self.stream_height_in(self.stream_room(size, moment), moment)
            .0
    }

    /// Throw the index away, so the next ask rebuilds it from the stream.
    ///
    /// Used when the history layout setting changes and by the ratchet proving
    /// that incremental measurements agree with a fresh rebuild.
    fn forget_row_index(&self) {
        self.row_index
            .lock()
            .expect("row index poisoned")
            .before
            .clear();
    }

    /// The direct walk, kept as the ratchet's reference.
    ///
    /// This is what the frame used to do per call: for every slot, ask the
    /// presentation whether it is hidden, ask the run table whether a lid covers
    /// it, and measure the block. It is correct and it is O(slots) of locks and
    /// folds — which is why it cost 17.7ms a wheel notch on a 1330-slot session.
    ///
    /// Test-only rather than deleted, because "the index agrees with the walk"
    /// is the only statement that makes the index safe to trust, and a copy of
    /// the walk kept anywhere else would be a second answer rather than a
    /// yardstick.
    #[cfg(test)]
    fn rows_by_walk(
        &self,
        ctx: &crate::block::RenderCtx,
        slots: &[crate::block::Slot],
        pres: &Presentation,
    ) -> Vec<Option<SlotRows>> {
        let mut lids = Lids::default();
        lids.update(slots, pres, crate::moment::Activity::Working, 0);
        (0..slots.len())
            .map(|i| {
                let b = slots[i].block();
                let room = ctx.width.saturating_sub(inset(b.kind()));
                lid_row(
                    &lids,
                    slots,
                    i,
                    &crate::block::RenderCtx {
                        width: room,
                        ..*ctx
                    },
                    b,
                    pres,
                )
            })
            .collect()
    }

    /// Limit expensive block measurement, not the authoritative history.
    pub(crate) fn set_history_layout_rows(&self, rows: Option<usize>) {
        let rows = rows.filter(|rows| *rows > 0).unwrap_or(usize::MAX);
        if self
            .history_layout_rows
            .swap(rows, std::sync::atomic::Ordering::Relaxed)
            != rows
        {
            self.forget_row_index();
        }
    }

    fn history_layout_budget(&self, scroll: usize, height: usize) -> usize {
        let page = self
            .history_layout_rows
            .load(std::sync::atomic::Ordering::Relaxed);
        if page == usize::MAX {
            return page;
        }
        scroll
            .saturating_add(height)
            .checked_div(page)
            .unwrap_or(0)
            .saturating_add(1)
            .saturating_mul(page)
    }

    // Selection gestures measure the prefix once to establish absolute rows.
    // Keep that baseline across frames, but rebuild it after a reflow or a
    // presentation/activity change rather than projecting against a suffix.
    fn selection_layout_budget(
        &self,
        width: u16,
        moment: &Moment,
        scroll: usize,
        height: usize,
        presentation: u64,
    ) -> usize {
        if moment.stream_selection.is_some() {
            let idx = self.row_index.lock().expect("row index poisoned");
            if idx.loaded_start != 0
                || idx.before.is_empty()
                || idx.locale != crate::i18n::current_locale()
                || idx.width != width
                || idx.caps
                    != crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff)
                || idx.presentation != presentation
                || idx.activity != moment.activity
            {
                return usize::MAX;
            }
        }
        self.history_layout_budget(scroll, height)
    }

    #[cfg(test)]
    fn row_index<'a>(
        &'a self,
        ctx: &crate::block::RenderCtx,
        stream: &Stream,
        pres: &Presentation,
        activity: crate::moment::Activity,
    ) -> std::sync::MutexGuard<'a, RowIndex> {
        self.row_index_window(ctx, stream, pres, activity, usize::MAX, true)
    }

    /// One index for measurement, painting, hit testing and scrolling. The
    /// stream coalesces mutations until this lock is taken. With no new
    /// input a second reader only needs to check the requested history budget.
    fn row_index_window<'a>(
        &'a self,
        ctx: &crate::block::RenderCtx,
        stream: &Stream,
        pres: &Presentation,
        activity: crate::moment::Activity,
        budget: usize,
        retain_loaded: bool,
    ) -> std::sync::MutexGuard<'a, RowIndex> {
        let mut idx = self.row_index.lock().expect("row index poisoned");
        let slots = stream.slots();
        let n = slots.len();
        let dirty = stream.take_layout_change();
        let locale = crate::i18n::current_locale();
        let fold = pres.fold_since(idx.presentation, stream);
        let reflow = idx.before.is_empty()
            || idx.width != ctx.width
            || idx.caps != ctx.caps
            || idx.locale != locale
            || (idx.presentation != pres.revision() && fold.is_none());
        if reflow {
            idx.rows.clear();
            idx.before.clear();
            idx.lids.tags.clear();
            // A full reflow ends at the viewport in the common bottom-follow
            // case, so the newest rows are still warm for the painter. A
            // bounded window has to start at the end to discover its size.
            idx.loaded_start = if budget == usize::MAX { 0 } else { n };
            idx.total = 0;
            idx.width = ctx.width;
            idx.caps = ctx.caps;
            idx.locale = locale;
        }
        idx.presentation = pres.revision();
        let dirty = fold.map_or(dirty, |(first, _)| dirty.min(first));

        let old_len = idx.rows.len();
        let old_start = idx.loaded_start.min(n);
        let changed = reflow || dirty != usize::MAX || old_len != n || idx.activity != activity;
        // During resume a batch can push the entire measured page out of
        // view. A reader holding history keeps the prefix they already saw.
        let slide = !retain_loaded && old_len != n && budget != usize::MAX;
        if changed {
            idx.activity = activity;
            idx.rows.resize(n, None);
            idx.before.resize(n + 1, 0);
            let from = idx
                .lids
                .update(slots, pres, activity, dirty.min(old_len).min(n));
            #[cfg(test)]
            {
                idx.grouped_slots += n - from;
            }
            // Replacing the presentation-only opener preserves even its ID.
            if let Some(tag) = idx.lids.tags.get_mut(dirty) {
                tag.reusable = false;
            }
            if let Some((first, last)) = fold {
                for tag in idx.lids.tags.get_mut(first..=last).into_iter().flatten() {
                    tag.reusable = false;
                }
            }
            if slide {
                idx.loaded_start = n;
                idx.total = 0;
            } else {
                idx.loaded_start = old_start;
                let first = from.max(old_start);
                for i in first..n {
                    idx.measure(slots, i, ctx, pres);
                }
                idx.sum_from(first);
            }
        }

        if slide || (idx.total < budget && idx.loaded_start > 0) {
            let start = idx.loaded_start;
            let mut accumulated = idx.total;
            let mut below = idx.rows[start..]
                .iter()
                .flatten()
                .find(|r| r.rows > 0)
                .copied();
            for i in (0..start).rev() {
                if accumulated >= budget {
                    break;
                }
                idx.measure(slots, i, ctx, pres);
                idx.loaded_start = i;
                if let Some(row) = idx.rows[i].filter(|r| r.rows > 0) {
                    accumulated += row.rows + usize::from(row.blank_below(below));
                    below = Some(row);
                }
            }
            let loaded = idx.loaded_start;
            if loaded > old_start {
                idx.rows[old_start..loaded].fill(None);
                idx.before[old_start..loaded].fill(0);
                for tag in &mut idx.lids.tags[old_start..loaded] {
                    tag.reusable = false;
                }
            }
            idx.sum_from(loaded);
        }
        idx
    }

    /// The conversation's blocks on a screen of `size` with this moment's
    /// scroll — the same pane split [`Host::compose`] makes. `None` when the
    /// layout has no conversation.
    pub fn block_view(&self, size: (u16, u16), moment: &Moment) -> Option<BlockView> {
        let (w, h) = size;
        // The bottom panel a wizard draws into is as tall as what it says, and
        // that is filled in per frame (`show_flow`) — so laid out here the same
        // way, or the pane measured is not the pane drawn.
        let shown;
        let moment = if self.flow_in_panel() {
            let mut m = moment.clone();
            self.show_flow(&mut m, size);
            shown = m;
            &shown
        } else {
            moment
        };
        let modules = self.modules.clone();
        let pruned = self.layout.tree().prune(&|id| modules.has_view(id));
        let asked = |id: &str| -> u16 { asked_height(&modules, id, moment, w) };
        let (rect, tail) = pruned
            .layout_with(Rect::sized(w, h), &asked)
            .into_iter()
            .find_map(|(region, rect)| match region {
                Region::Stream { tail } => {
                    Some((crate::turn_rail::content_rect(rect, moment), tail))
                }
                _ => None,
            })?;
        let heights = self.tail_heights_of(&tail, rect, moment);
        let (pane_room, scroll) = self.browse_pane_room(rect, &heights, moment);
        let mut pane = Self::pane_geometry(pane_room, scroll, &heights);
        self.reserve_prompt_header(&mut pane, moment);
        Some(BlockView {
            rect: pane.block_rect,
            scroll: pane.block_scroll,
            total: self.block_total(pane.block_rect.w, moment),
        })
    }

    /// How many rows the conversation's blocks render to at `width` — the
    /// painter's own count ([`Host::row_index_window`]), tail not included.
    fn block_total(&self, width: u16, moment: &Moment) -> usize {
        self.block_total_in(width, moment, 0)
    }

    fn block_total_in(&self, width: u16, moment: &Moment, height: usize) -> usize {
        let caps = crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff);
        let stream = self.stream.read().expect("stream poisoned");
        let pres = self.presentation.read().expect("presentation poisoned");
        self.row_index_window(
            &crate::block::RenderCtx { width, caps },
            &stream,
            &pres,
            moment.activity,
            self.selection_layout_budget(width, moment, moment.scroll.0, height, pres.revision()),
            moment.scroll.0 > 0 || moment.stream_selection.is_some(),
        )
        .total
    }

    fn full_block_total(&self, width: u16, moment: &Moment) -> usize {
        let stream = self.stream.read().expect("stream poisoned");
        let pres = self.presentation.read().expect("presentation poisoned");
        let total = self
            .row_index_window(
                &crate::block::RenderCtx {
                    width,
                    caps: crate::block::ShapeCaps::of(&moment.caps)
                        .with_diff_wrap(!moment.clip_diff),
                },
                &stream,
                &pres,
                moment.activity,
                usize::MAX,
                true,
            )
            .total;
        total
    }

    /// Selections use stable absolute row numbers. Measure the remaining
    /// prefix once on an explicit selection gesture, before assigning those
    /// numbers, while preserving the geometry of the frame that was clicked.
    pub(crate) fn selection_view(&self, size: (u16, u16), moment: &Moment) -> Option<BlockView> {
        let mut view = self.block_view(size, moment)?;
        view.total = self.full_block_total(view.rect.w, moment);
        Some(view)
    }

    /// A stable reading copy: expand tools without changing the live screen's folds.
    pub fn reading_text(&self, moment: &Moment) -> String {
        let stream = self.stream.read().expect("stream poisoned");
        let pres = self.presentation.read().expect("presentation poisoned");
        let ctx = crate::block::RenderCtx {
            width: 120,
            caps: crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff),
        };
        let mut text = String::new();
        for slot in stream.slots() {
            let block = slot.block();
            let kind = block.kind();
            if (pres.is_rewound(block.at.turn) && !tells_of_the_turn(kind))
                || (kind != "tool_call" && pres.is_hidden(kind))
            {
                continue;
            }
            text.push_str(&block.content.reading_text(&ctx));
            text.push_str("\n\n");
        }
        text
    }

    /// Every row of the conversation's blocks at `width`, top to bottom — what
    /// `/raw` prints. The painter's own rows (`stream_lines`), so it reads as
    /// the screen does; drawn in slices because a rect is at most `u16` rows
    /// tall and a long session is not.
    pub fn transcript_lines(&self, width: u16, moment: &Moment) -> Vec<Line> {
        let total = self.full_block_total(width, moment);
        let caps = crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff);
        // A question in flight with no panel to ride is drawn under the
        // blocks in every window (`stream_lines`), taking rows the count above
        // does not know about; each slice asks for that much more room so the
        // blocks keep theirs, and the question is left off — it is not part of
        // the conversation yet.
        let asked = if self.ask_panel_mounted() {
            0
        } else {
            self.fallback_ask_lines(width, usize::MAX, moment).len()
        };
        let most = (u16::MAX as usize).saturating_sub(asked).max(1);
        let mut out = Vec::with_capacity(total);
        let mut start = 0usize;
        while start < total {
            let rows = (total - start).min(most);
            let (lines, _) = self.stream_lines(
                Rect::new(0, 0, width, (rows + asked).min(u16::MAX as usize) as u16),
                total - start - rows,
                caps,
                moment,
            );
            out.extend(lines.into_iter().take(rows));
            start += rows;
        }
        out
    }

    /// The text a conversation selection covers, rendered from the blocks
    /// themselves — rows scrolled off screen included — and cut by cells the
    /// way [`crate::frame::Frame::selected_text`] cuts a screen row, so a
    /// selection copies the same whether it fit on one screen or not.
    pub fn block_text(
        &self,
        size: (u16, u16),
        moment: &Moment,
        sel: &crate::moment::StreamSelection,
    ) -> String {
        if sel.is_empty() {
            return String::new();
        }
        let Some(view) = self.block_view(size, moment) else {
            return String::new();
        };
        let Some(end) = view.last() else {
            return String::new();
        };
        let ((first_col, first), (last_col, last)) = sel.ends();
        let last = last.min(end);
        let first = first.min(last);
        let rows = last - first + 1;
        let rect = Rect::new(
            view.rect.x,
            0,
            view.rect.w,
            rows.min(u16::MAX as usize) as u16,
        );
        let (lines, _) = self.stream_lines(
            rect,
            end - last,
            crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff),
            moment,
        );
        let width = view.rect.w;
        let mut out: Vec<String> = Vec::with_capacity(lines.len());
        for (i, line) in lines.iter().take(rows).enumerate() {
            let row = first + i;
            let a = if row == first { first_col } else { 0 };
            let b = if row == last {
                last_col.saturating_add(1).min(width)
            } else {
                width
            };
            if a >= b {
                out.push(String::new());
                continue;
            }
            let piece = line.selected_text(a as usize, b as usize);
            out.push(piece.trim_end().to_string());
        }
        out.join("\n")
    }

    /// Whether a flow that is up (the onboarding or pairing wizard) is drawn
    /// in its bottom panel rather than in a box over the screen.
    fn flow_in_panel(&self) -> bool {
        self.modules.has_view(crate::modules::flow::ID) && self.overlays.current().is_some()
    }

    /// A flow that is up, drawn into the moment at this width so the bottom
    /// panel that shows it (`modules::flow`) is as tall as what it says. A
    /// module draws from the moment, and the flow is live state the host keeps.
    /// Without that module mounted, it is drawn in a box over the screen
    /// instead (see [`Host::compose`]).
    fn show_flow(&self, moment: &mut Moment, (w, h): (u16, u16)) {
        if !self.modules.has_view(crate::modules::flow::ID) {
            return;
        }
        if let Some(modal) = self.overlays.current() {
            let lines = modal.render(&crate::moment::Viewport::new(Rect::sized(w, h), moment));
            moment.flow = Some(crate::overlay::Shown {
                id: modal.id().to_string(),
                scroll: modal.scroll_offset(),
                title: modal.title(),
                lines,
            });
        }
    }

    /// [`Host::stream_height`] for a caller that already knows the box.
    ///
    /// The frame worked it out to lay the regions out, and the pin is holding
    /// the one from the frame it is pinning against; asking again would be a
    /// second answer to a question both of them already have — and the two
    /// would disagree on the frame where the layout changed under them.
    ///
    /// Returns the total and the tail's share together, because the frame needs
    /// both: the total bounds the scroll, and the tail's share is what decides
    /// where the conversation ends and the tail begins. Two walks would agree
    /// until one of them changed.
    fn stream_height_in(&self, room: Rect, moment: &Moment) -> (usize, usize) {
        let width = room.w;
        let caps = crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff);
        let stream = self.stream.read().expect("stream poisoned");
        let pres = self.presentation.read().expect("presentation poisoned");
        // The sum, from the one place both this and the painter read it — see
        // [`Host::row_index_window`]. This used to walk every slot itself: a second
        // answer to a question the frame had already asked. On a 1458-slot
        // session the two walks cost 4.1ms here and 13.7ms in `stream_lines`,
        // per wheel notch (measured, debug, 2026-09-15).
        let total = self
            .row_index_window(
                &crate::block::RenderCtx { width, caps },
                &stream,
                &pres,
                moment.activity,
                self.selection_layout_budget(
                    width,
                    moment,
                    moment.scroll.0,
                    room.h as usize,
                    pres.revision(),
                ),
                moment.scroll.0 > 0 || moment.stream_selection.is_some(),
            )
            .total;
        // The tail is content too, so it counts towards what there is to read:
        // leaving it out would put its own rows out of reach at the bottom of
        // the scroll, which is exactly the failure the block walk goes to such
        // lengths to avoid one paragraph up.
        //
        // The same cap the geometry uses, and the same height it uses it at.
        // This is the one place that would otherwise count rows the frame
        // declined to draw, putting them out of reach at the bottom of the
        // scroll.
        let tail: usize = Self::cap_tail(self.tail_heights(room, moment), room.h)
            .iter()
            .map(|(_, h)| *h as usize)
            .sum();
        // The question drawn at the foot of the stream when no panel is mounted —
        // see `stream_lines`. Counted here for the reason the tail is: a row the
        // frame drew and this did not would be out of reach at the bottom of the
        // scroll, which is the whole failure `row_index` exists to prevent.
        let question = if self.ask_panel_mounted() {
            0
        } else {
            self.fallback_ask_lines(width, usize::MAX, moment).len()
        };
        (total + tail + question, tail)
    }

    fn fallback_ask_lines(&self, width: u16, height: usize, moment: &Moment) -> Vec<Line> {
        if let Some(sheet) = &moment.fallback_approval {
            return crate::modules::ask::render_sheet(sheet, moment, width, height);
        }
        self.asks
            .current()
            .filter(|asked| !asked.is_tool_approval())
            .map_or_else(Vec::new, |asked| {
                crate::block::Content::lines(
                    &fallback_question(&asked),
                    &crate::block::RenderCtx::bare(width),
                )
            })
    }

    /// The view modules riding the stream's tail, with the height each asks for
    /// in this pane — the declaration order of the layout, top to bottom.
    ///
    /// Empty when the layout declares no tail, which is every layout in this
    /// build until ADR 0020's Step 3: the pane is then the blocks' alone and the
    /// geometry is the identity.
    ///
    /// The height comes from [`ViewObject::height`](crate::module::ViewObject::height),
    /// which is a number the module computes rather than a render it does — a
    /// tail costs an arithmetic call per frame, not a second render of itself.
    fn tail_heights(&self, room: Rect, moment: &Moment) -> Vec<(String, u16)> {
        let ids = self.layout.tree().tail().to_vec();
        self.tail_heights_of(&ids, room, moment)
    }

    /// [`Host::tail_heights`] for a caller that already holds the ids.
    ///
    /// The frame has them — they came out of the `Region::Stream` it is
    /// composing. Reading the tree again would be a second answer, and the two
    /// can differ: a panel row mounting on another thread between the layout
    /// and the compose would have this frame draw the old arrangement's tail
    /// while the flex above placed the new one's.
    fn tail_heights_of(&self, ids: &[String], room: Rect, moment: &Moment) -> Vec<(String, u16)> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(view) = self.modules.view(id) else {
                // Not mounted: `prune` would have taken it off the tree, and a
                // tail id that is not mounted is not a row of anything.
                continue;
            };
            let mut h = match view.height(moment, room.w) {
                Height::Fixed(n) | Height::Hug(n) => n,
                Height::Fill => 1,
            };
            if id == crate::modules::todo::ID && !moment.todo_expanded && room.h <= 18 {
                h = h.min(crate::modules::todo::COMPACT_HEIGHT);
            }
            out.push((id.clone(), h));
        }
        out
    }

    /// The block under a point on the last painted frame, if it is one that
    /// can be folded.
    pub fn block_at(&self, x: u16, y: u16) -> Option<(BlockId, &'static str)> {
        self.hits.lock().expect("hits poisoned").at(x, y)
    }

    /// The `[Image #N]` numbers the block carries, for a click that landed on
    /// it — so clicking a sent message that has a screenshot opens the picture,
    /// the same gesture the composer supports for a marker still being typed.
    /// Empty for every block but a user message, and for one that carries none.
    pub fn image_markers_at(&self, id: BlockId) -> Vec<usize> {
        self.stream
            .read()
            .expect("stream poisoned")
            .get(id)
            .map(|slot| slot.block().content.image_markers())
            .unwrap_or_default()
    }

    pub fn result_image_at(&self, id: BlockId) -> Option<atomcode_kernel::message::ImageContent> {
        self.stream
            .read()
            .expect("stream poisoned")
            .get(id)
            .and_then(|slot| slot.block().content.result_image().cloned())
    }

    /// Fold or unfold what a click landed on.
    ///
    /// In the grouped mode a run of calls is drawn as one lid, so a click on it
    /// opens the whole run: a lid that says `4 个工具` and then hands over one of
    /// them would be a lie about what was behind it. The run is found by the
    /// block clicked, not by where the lid is drawn, so the same call answers the
    /// same way whether it is behind a lid or open on its own. In any other mode
    /// each call is drawn on its own row, and a click moves only the one clicked.
    ///
    /// One state for the whole run, both ways: folding any call of an open run
    /// puts the run away. Keeping them in step is what makes the merged form a
    /// consequence of the fold state rather than a second thing to maintain.
    ///
    /// In the Head mode a call has three shapes rather than two, and the click
    /// walks them: preview → full → folded → preview. The two per-call maps
    /// (`by_block`, `full_open`) are written so the next shape follows from the
    /// current one — a previewed call opens whole, a whole one folds, a folded
    /// one comes back as the preview the mode draws by default.
    pub fn toggle_block(&self, id: BlockId, kind: &str) {
        let stream = self.stream.read().expect("stream poisoned");
        let slots = stream.slots();
        // Read first and let the guard go: the run is asked of the state a click
        // was answered against, and the write below needs the lock to itself.
        // The whole run only where the run IS one thing on screen: the grouped
        // mode, which merges a run behind a lid. In every other mode each call
        // is drawn on its own row, and opening all of them because one was
        // clicked buried the one asked for among the rest — the person scrolled
        // through every call's output to reach it.
        if kind == STEPS_ROW {
            let mut pres = self.presentation.write().expect("presentation poisoned");
            let run = run_around(&stream, &pres, id);
            if !pres.open_runs.remove(&run[0]) {
                pres.open_runs.insert(run[0]);
            } else {
                // Put away with the rest of them: a step left standing open under
                // a row that was just closed is not what was asked for.
                for id in &run {
                    pres.by_block.remove(id);
                }
            }
            pres.bump_fold(&run);
            return;
        }
        if let Some(at) = stream.position_of(id) {
            let content = &slots[at].block().content;
            // Two shapes and not three in the detailed view: the first rows of a
            // change are what that view already shows of it.
            if kind == "tool_call"
                && (content.always_open()
                    || content.as_tool_call().is_some_and(|c| c.is_change())
                        && self
                            .presentation
                            .read()
                            .expect("presentation poisoned")
                            .tool_output
                            == ToolOutput::Head)
            {
                let mut pres = self.presentation.write().expect("presentation poisoned");
                if pres.tool_output == ToolOutput::Head {
                    if !pres.full_open.remove(&id) {
                        pres.full_open.insert(id);
                    }
                    pres.bump_fold(&[id]);
                }
                return;
            }
            // One thing on screen in every mode: looks at one job that found
            // nothing new, and one step done over.
            let idle = |c: &crate::content::ToolCallBlock| c.idle_poll_job().is_some();
            let one_row = slots[at].block().content.as_tool_call().is_some_and(idle)
                || self
                    .presentation
                    .read()
                    .expect("presentation poisoned")
                    .tool_output
                    != ToolOutput::Group;
            if kind == "tool_call" && one_row {
                let mut pres = self.presentation.write().expect("presentation poisoned");
                let run = run_around(&stream, &pres, id);
                if run.len() > 1 {
                    let expanded = run.iter().any(|id| {
                        pres.by_block.get(id) == Some(&false) || pres.full_open.contains(id)
                    });
                    for &id in &run {
                        pres.by_block.insert(id, expanded);
                        if !expanded && pres.tool_output == ToolOutput::Head {
                            pres.full_open.insert(id);
                        } else {
                            pres.full_open.remove(&id);
                        }
                    }
                    pres.bump_fold(&run);
                    return;
                }
            }
        }
        let show = self
            .presentation
            .read()
            .expect("presentation poisoned")
            .tool_show(id);
        let mut pres = self.presentation.write().expect("presentation poisoned");
        if kind == "tool_call" && pres.tool_output == ToolOutput::Head {
            match show {
                ToolShow::Preview => {
                    pres.by_block.remove(&id);
                    pres.full_open.insert(id);
                }
                ToolShow::Full => {
                    pres.full_open.remove(&id);
                    pres.by_block.insert(id, true);
                }
                ToolShow::Folded => {
                    pres.by_block.remove(&id);
                }
            }
            pres.bump_fold(&[id]);
            return;
        }
        // `is_block_folded` and not the raw choice: a call nobody has spoken
        // about follows its kind, and every kind but reasoning defaults to
        // folded.
        let folded = pres.is_block_folded(id, kind);
        // A provisional note can settle into an ordinary answer at the same id.
        // Closing it restores the default instead of pinning that answer shut.
        if kind == crate::content::ProcessNote::KIND && !folded {
            pres.by_block.remove(&id);
            pres.bump_fold(&[id]);
            return;
        }
        pres.set_block(id, !folded);
    }

    /// Resolve against the scrollbar actually painted, with overlays taking priority.
    pub(crate) fn scrollbar_at(&self, x: u16, y: u16) -> Option<crate::scrollbar::Bar> {
        if self.overlays.current().is_some() {
            return None;
        }
        let hits = self.hits.lock().expect("hits poisoned");
        if [
            hits.menu,
            hits.ask,
            hits.team,
            hits.settings,
            hits.providers,
            hits.plugins,
            hits.tools,
            hits.mcp,
            hits.rewind,
            hits.resume,
            hits.sheet,
            hits.bg,
        ]
        .into_iter()
        .flatten()
        .any(|r| r.contains(x, y))
        {
            return None;
        }
        hits.scrollbar.filter(|bar| bar.track.contains(x, y))
    }

    /// Locate the original message for the pinned header in the last frame.
    pub(crate) fn prompt_header_at(&self, x: u16, y: u16) -> Option<BlockId> {
        let (rect, id) = self.hits.lock().expect("hits poisoned").prompt_header?;
        rect.contains(x, y).then_some(id)
    }

    pub(crate) fn reasoning_toggle_at(&self, x: u16, y: u16) -> bool {
        self.hits
            .lock()
            .expect("hits poisoned")
            .reasoning_toggle
            .is_some_and(|rect| rect.contains(x, y))
    }

    /// How many rows of the conversation there are from `id`'s first row to the
    /// end. `None` before the first frame, and for a block that is not loaded.
    fn rows_from(&self, id: BlockId) -> Option<usize> {
        let room = *self.last_room.lock().expect("room poisoned");
        if room.is_empty() {
            return None;
        }
        let moment = self.moment.read().expect("moment poisoned").clone();
        let caps = crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff);
        let ctx = crate::block::RenderCtx {
            width: room.w,
            caps,
        };
        let stream = self.stream.read().expect("stream poisoned");
        let pres = self.presentation.read().expect("presentation poisoned");
        let at = stream.position_of(id)?;
        let index = self.row_index_window(
            &ctx,
            &stream,
            &pres,
            moment.activity,
            self.history_layout_budget(moment.scroll.0, room.h as usize),
            true,
        );
        (at >= index.loaded_start).then(|| index.skip_from(at))
    }

    /// Scroll offset that places the original prompt at the top of the pane.
    pub(crate) fn prompt_scroll(&self, id: BlockId, moment: &Moment) -> Option<usize> {
        let room = *self.last_room.lock().expect("room poisoned");
        let caps = crate::block::ShapeCaps::of(&moment.caps).with_diff_wrap(!moment.clip_diff);
        let ctx = crate::block::RenderCtx {
            width: room.w,
            caps,
        };
        let distance = {
            let stream = self.stream.read().expect("stream poisoned");
            let pres = self.presentation.read().expect("presentation poisoned");
            let at = stream.position_of(id)?;
            let index = self.row_index_window(
                &ctx,
                &stream,
                &pres,
                moment.activity,
                self.history_layout_budget(moment.scroll.0, room.h as usize),
                true,
            );
            // A long reply can leave its prompt outside the measured history
            // window. Load the older rows on the jump, without doing it on paint.
            let index = if at < index.loaded_start {
                drop(index);
                self.row_index_window(&ctx, &stream, &pres, moment.activity, usize::MAX, true)
            } else {
                index
            };
            index.rows[at].filter(|row| row.kind == "user" && row.rows > 0)?;
            index.skip_from(at)
        };

        let heights = self.tail_heights(room, moment);
        let at_bottom = Self::pane_geometry(room, 0, &heights);
        let question_rows = if self.ask_panel_mounted() {
            0
        } else {
            self.fallback_ask_lines(room.w, room.h as usize, moment)
                .len()
        };
        Some(
            distance
                .saturating_add(question_rows)
                .saturating_sub(at_bottom.block_rect.h as usize),
        )
    }

    /// Whether a point is on the "back to the bottom" badge.
    pub fn jump_at(&self, x: u16, y: u16) -> bool {
        self.hits.lock().expect("hits poisoned").on_jump(x, y)
    }

    /// Where the composer was drawn on the last frame, if it was.
    pub fn field_rect(&self) -> Option<Rect> {
        self.hits.lock().expect("hits poisoned").field
    }

    pub fn live_blocks(&self) -> usize {
        self.stream
            .read()
            .expect("stream poisoned")
            .slots()
            .iter()
            .filter(|s| matches!(s, Slot::Live(..)))
            .count()
    }
}

/// What one module asks for, vertically. Shared by `compose` and
/// [`Host::stream_rows`] so the rows a scroll is measured against are the same
/// rows that get painted.
/// The modules the composer is made of, and the ones a question displaces.
///
/// [`composer`] builds its tree from this list, so "what the composer is" and
/// "what a question makes room for" are one answer rather than two that agree
/// until a row is added to one of them. `live` is deliberately not a member: it
/// rides the tail and steps aside in its own `height`, where its own visibility
/// already lives.
pub const COMPOSER: &[&str] = &[crate::modules::tip::ID, crate::modules::input::ID];

fn asked_height(modules: &Modules, id: &str, moment: &Moment, width: u16) -> u16 {
    let asked = modules
        .view(id)
        .map(|v| match v.height(moment, width) {
            Height::Fixed(n) | Height::Hug(n) => n,
            Height::Fill => 1,
        })
        .unwrap_or(1);

    // A question waiting, or the settings panel up, takes the composer's place,
    // and the composer gives it up here rather than in its own `height`.
    //
    // `height` is a question about the *module* — how many rows does this prompt
    // field need for the text in it — and the field needs the same rows whether
    // or not a panel is up. What changes is what the screen does with them, and
    // that is arbitration: the host's, by the same rule that clips a module
    // asking for too much. A module that returned zero here because something
    // else on screen is asking would be a module whose own size depends on a
    // sibling, which is the thing the tail's `Hug` contract exists to keep out.
    //
    // The composer as a whole, not just the field: `tip`'s reserved row is part
    // of it, and a blank row left above a panel is the shadow of a box that is
    // not there.
    //
    // **One predicate, asked once.** Two `is_some()` checks here would agree
    // until a third panel was added and one of them was not, and the symptom
    // would be a composer drawn *under* a panel that covers it.
    if displaces_composer(moment) && COMPOSER.contains(&id) {
        return 0;
    }
    // The status line goes too while a panel is up: a panel is a place a hand
    // is working in — `/model`, `/provider`, `/settings`, `/mcp`, … — and the
    // line under it (model, cwd, context, cache) is about the conversation it
    // covers, read as one more row of the panel. Asked here for the same reason
    // the composer is: it is what the screen does with the row, not what the
    // row needs.
    if id == crate::modules::status::ID && (panel_is_up(moment) || moment.model_setup_required) {
        return 0;
    }
    asked
}

/// The question drawn at the foot of the stream when no ask panel is mounted.
///
/// One builder for the frame that draws it and the count that measures it
/// (`stream_lines` / `stream_height`), so the two cannot disagree about its
/// rows. A question brought up from a background session says which one here
/// too (「后台 [N] <title> 在问」, the words the panel puts on its header) —
/// without it a person reads someone else's question as their own.
pub(crate) fn fallback_question(asked: &crate::ask::Asked) -> crate::content::ChoiceBlock {
    let question = &asked.question;
    let recorded = crate::ask::recorded(question);
    crate::content::ChoiceBlock {
        question: match &asked.from_background {
            Some(bg) => format!("{bg} · {recorded}"),
            None => recorded,
        },
        options: question
            .options
            .iter()
            .map(|a| crate::ask::answer_label(&a.value, &a.label))
            .collect(),
        answer: None,
    }
}

/// Whether one of the panels a person works in is up.
///
/// Every one of them, listed once: a panel added to [`Moment`] and not here
/// would be the one panel that still has the status line under it.
pub fn panel_is_up(moment: &Moment) -> bool {
    moment.settings_panel.is_some()
        || moment.providers_panel.is_some()
        || moment.plugins_panel.is_some()
        || moment.tools_panel.is_some()
        || moment.rewind_panel.is_some()
        || moment.mcp_panel.is_some()
        || moment.resume_panel.is_some()
        || moment.bg_panel.is_some()
        || moment.sheet.is_some()
        || moment.flow.is_some()
}

/// Whether what is on screen stands in the composer's place.
///
/// The one question [`asked_height`] arbitrates on, named so that the two
/// things that can answer yes — a question, and a panel a person works in — are
/// listed in a single place. A caller that asked them separately would be a second
/// answer to one question, and the two would part company the day a third panel
/// was added.
pub fn displaces_composer(moment: &Moment) -> bool {
    // Nothing displaces it while a password is being asked for, and that is not
    // a courtesy: the password is typed **in the field**, so a panel that took
    // the composer's rows would take the prompt off the screen with them — and
    // the keys still go to it (focus is decided in one place, and a password a
    // blocked process is waiting on comes first there). A question and a `sudo`
    // can be up at once whenever two tools run in one batch; the panel keeps its
    // own rows, and both are on screen.
    if moment.secret.is_some() {
        return false;
    }
    // The background panel has a box of its own, where the keys go while it is
    // up; a second one under it would leave a person asking which one they are
    // typing into.
    moment.model_setup_required
        || moment.asking.is_some()
        || moment.settings_panel.is_some()
        || moment.providers_panel.is_some()
        || moment.bg_panel.is_some()
        // A sheet has its own search box and takes the keys while it is up —
        // the same reason as the background panel — and the text being read
        // wants the rows the composer would take.
        || moment.sheet.is_some()
        // And a flow (a wizard): its keys are its own, and a field under it
        // would be a second place that looks like it is being typed into.
        || moment.flow.is_some()
}

/// The view modules whose rows ride at the foot of the conversation.
///
/// **One list, in one place.** Every tree that builds a scroll region goes
/// through [`scroll_region`], and a tree that forgot one would not be caught by
/// the check that refuses a module named twice: naming it *nowhere* is not
/// naming it twice. So the list is added to once or not at all.
///
/// What belongs here is "what this turn is working through", which is worth
/// scrolling back for. What does not is the frame — the input box, the tip row,
/// the status line: those say where the session *is*, have no history, and must
/// not move out from under a hand reaching for them. See `docs/adr/0020`.
///
/// The steering panel is last, under the live line: it is the newest thing on
/// screen (words typed seconds ago, not yet sent) and the tail is laid out from
/// the bottom up, so last means closest to the composer the person just typed
/// into.
///
/// **`ask` sits between the live line and the steering bars**, and it is the one
/// member that is not about what the turn is doing: it is about what the turn is
/// waiting for. Below the live line, because "still moving" is context for the
/// answer; above the steering bars, because a question is what has to be dealt
/// with and words not yet sent are what happens next. While it is there it is
/// also the only thing on the tail that takes keys.
///
/// Browse panels use this budget and follow the visible conversation.
pub const TAIL: &[&str] = &[
    crate::modules::todo::ID,
    crate::modules::live::ID,
    crate::modules::settings::ID,
    crate::modules::providers::ID,
    crate::modules::plugins::ID,
    crate::modules::tools::ID,
    crate::modules::mcp::ID,
    crate::modules::rewind::ID,
    crate::modules::resume::ID,
    crate::modules::sheet::ID,
    crate::modules::flow::ID,
    crate::modules::bg::ID,
    crate::modules::ask::ID,
    crate::modules::steering::ID,
];

/// Browse panels whose height follows their current page or filter.
const BROWSE_PANELS: &[&str] = &[
    crate::modules::settings::ID,
    crate::modules::providers::ID,
    crate::modules::plugins::ID,
    crate::modules::tools::ID,
    crate::modules::mcp::ID,
];

/// Panels kept at the bottom while there is enough room to scroll conversation.
pub const HELD: &[&str] = &[
    crate::modules::rewind::ID,
    crate::modules::resume::ID,
    crate::modules::sheet::ID,
    crate::modules::flow::ID,
    crate::modules::bg::ID,
    crate::modules::ask::ID,
];

/// How many rows of conversation a held panel has to leave, or it rolls away
/// with the rest of the tail after all.
const HOLD_LEAVES: u16 = 5;

/// The conversation, with [`TAIL`] riding at its foot.
///
/// The only way a stream with a tail is built. `El::Stream`'s tail is a list
/// rather than child nodes because the engine must stay ignorant of scrolling
/// (ADR 0020), which leaves the host to split the pane — so this is the host's
/// notion of "the scrollable region", and the trees name it rather than each
/// writing `Region::stream().with_tail(...)` for themselves.
pub fn scroll_region() -> Region {
    Region::stream().with_tail(TAIL.iter().copied())
}

/// The frame: the live line, the reserved tip row, and the field.
///
/// One definition, because every arrangement that has an input has this above
/// it — the input box is where a person's eyes are, and the one thing that
/// answers "is it stuck?" belongs against it rather than in a panel beside the
/// conversation.
///
/// **None of these scroll.** The task list used to be a member here and is not
/// any more; it moved to [`TAIL`], where it scrolls with the conversation
/// instead of standing at the foot of the screen while a reader looks at
/// history. What is left is the part of the screen that is about *now*: moving
/// it would move the field, and the field is what a hand is already reaching
/// for.
///
/// **A question takes the composer's place.** While one is waiting there is
/// nothing to type beside it, so `tip` and `input` ask for no rows and the panel
/// riding the tail is what fills this space. Both are asked for by
/// `asked_height`, which is the one place that decides; the fields are unchanged
/// because the fields are what a screen has, not what a question does to it.
///
/// Written into the tree rather than claimed by each row's own `LayoutOp::Show`
/// the way the mascot claims its strip: `Show` has two sides, above the
/// conversation and below the status line, and both are the wrong side of the
/// input box.
///
/// The tip row is the deliberate exception to `Hug`-ness — it asks for its row
/// always, which is why a tip can never move the box out from under a hand
/// reaching for it. See `modules::tip`. The one exception to that exception is a
/// question, where no hand is reaching for the box.
pub fn composer() -> Region {
    use crate::el::Item;
    use crate::region::Dir;
    // From [`COMPOSER`], because the arbitration that gives these rows up for a
    // question reads the same list: two lists would agree until a row was added
    // to one of them, and the symptom would be a blank row left above a panel.
    let items = COMPOSER
        .iter()
        .map(|id| match *id {
            crate::modules::input::ID => Item::grow(Region::view(*id)),
            _ => Item::hug(Region::view(*id)),
        })
        .collect();
    Region::flex(Dir::Vertical, items)
}

/// The shipped layout: the conversation, a status bar, a prompt.
/// Stream, composer, status line — in that order, top to bottom.
///
/// The status line is *last*. `atomcode-tuix` puts it there and dims it: it is
/// the thing you glance at, and the top of the screen belongs to the
/// conversation. A reverse-video bar across the top is what an editor does.
pub fn default_layout() -> Region {
    use crate::region::{Constraint, Dir};
    Region::split(
        Dir::Vertical,
        Constraint::Fill,
        scroll_region(),
        Region::split(
            Dir::Vertical,
            Constraint::Fill,
            composer(),
            Region::view(crate::modules::status::ID),
        ),
    )
}

/// What the steering panel draws for `queued`: one line each, oldest first.
fn waiting(queued: &[crate::moment::Queued]) -> String {
    queued
        .iter()
        .filter(|queued| !queued.after_turn)
        .map(|queued| queued.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn failed_turn_light_survives_idle_and_replay_but_not_a_view_switch() {
        use crate::{moment::Activity, text::Light};
        use atomcode_kernel::event::StopReason;
        let h = host();
        for reason in [
            StopReason::ProviderError,
            StopReason::Timeout,
            StopReason::InternalError,
            StopReason::RepeatLoop,
            StopReason::PolicyDenied,
        ] {
            h.absorb(&SessionEvent::TurnEnd {
                turn: 1,
                stop: reason,
                error: None,
            });
            h.set_activity(Activity::Idle);
            assert_eq!(h.light(), Some(Light::Failed), "{reason:?}");
            h.switch_view();
            assert_eq!(h.light(), Some(Light::Idle));
            h.absorb(&SessionEvent::TurnEnd {
                turn: 1,
                stop: reason,
                error: None,
            });
            assert_eq!(h.light(), Some(Light::Failed));
            h.absorb(&SessionEvent::TurnStart { turn: 2 });
            h.set_activity(Activity::Working);
            assert_eq!(h.light(), Some(Light::Busy));
            h.absorb(&SessionEvent::TurnEnd {
                turn: 2,
                stop: StopReason::Stopped,
                error: None,
            });
            h.set_activity(Activity::Idle);
            assert_eq!(h.light(), Some(Light::Idle));
        }
    }

    #[test]
    fn switching_views_replays_the_original_committed_turn_start() {
        let h = host();
        let start = LoggedEvent {
            seq: 1,
            at: 9_000_000,
            event: SessionEvent::TurnStart { turn: 1 },
        };
        h.moment.write().unwrap().unix_ms = Some(10_000_000);
        h.absorb_logged(&start);
        assert_eq!(
            h.moment.read().unwrap().turn_started_unix_ms,
            Some(9_000_000)
        );
        h.switch_view();
        assert_eq!(h.moment.read().unwrap().turn_started_unix_ms, None);
        h.moment.write().unwrap().now = crate::moment::Timestamp::millis(60_000);
        h.absorb_logged(&start);
        assert_eq!(
            h.moment.read().unwrap().turn_started_unix_ms,
            Some(9_000_000)
        );
        h.absorb(&SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_kernel::event::StopReason::Stopped,
            error: None,
        });
        assert_eq!(h.moment.read().unwrap().turn_started_unix_ms, None);
    }

    #[test]
    fn live_chunks_measure_generation_and_turn_end_clears_it() {
        let h = host();
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.absorb(&SessionEvent::RequestHeader {
            turn: 1,
            round: 1,
            model: "m".into(),
            reason: atomcode_harness::session::HeaderReason::Append,
        });
        for at in [10_000, 12_000] {
            h.moment.write().unwrap().now = crate::moment::Timestamp::millis(at);
            h.absorb(&SessionEvent::AssistantChunk {
                turn: 1,
                round: 1,
                delta: "a".repeat(800),
                reasoning: true,
            });
        }
        assert_eq!(h.moment.read().unwrap().generation.rate(), Some(100));
        h.absorb(&SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_kernel::event::StopReason::Stopped,
            error: None,
        });
        assert_eq!(h.moment.read().unwrap().generation.tokens(), 0);
    }

    #[test]
    fn setting_in_a_code_row_preserves_its_paint_only_surface() {
        let row = Line::raw("  key: value")
            .with_background(crate::frame::Color::role(crate::theme::Role::PanelBg));
        let drawn = set_in_row(&row, Span::raw("  "), 40);
        assert_eq!(drawn.background, row.background);
        assert_eq!(drawn.plain(), "    key: value");
        assert_eq!(row.plain(), "  key: value");
    }

    use super::*;

    use crate::conformance;
    use crate::module::Mounted;
    use crate::modules::{input, status, transcript};

    fn host() -> Host {
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        Host::new(mods, default_layout())
    }

    #[test]
    fn resume_scope_load_retries_and_discards_late_results() {
        use crate::resume::{Panel, ResumeView, Session, Step};
        let h = host();
        h.moment.write().unwrap().resume_panel = Some(Panel::new());
        let tab = || {
            h.resume_key(crate::surface::KeyPress::plain(crate::surface::Key::Tab))
                .1
        };
        let Some(Step::LoadAll(first)) = tab() else {
            panic!("first request")
        };
        assert_eq!(tab(), None);
        let Some(Step::LoadAll(second)) = tab() else {
            panic!("second request")
        };
        assert!(!h.finish_resume_list(first, Ok(ResumeView::default())));
        assert!(h.finish_resume_list(second, Err("read failed".into())));
        assert_eq!(tab(), None);
        let Some(Step::LoadAll(third)) = tab() else {
            panic!("retry")
        };
        assert!(h.finish_resume_list(
            third,
            Ok(ResumeView::new(vec![Session {
                id: "remote".into(),
                ..Default::default()
            }]))
        ));
        assert_eq!(h.resume_selected().as_deref(), Some("remote"));
        assert_eq!(tab(), None);
        assert_eq!(h.resume_selected(), None);
        assert_eq!(tab(), None);
        assert_eq!(h.resume_selected().as_deref(), Some("remote"));
    }

    #[test]
    fn late_ollama_discovery_cannot_fill_a_draft_after_its_address_changed() {
        use crate::providers::{AccountDiscovery, AccountForm, Form, Panel, ProvidersView};
        let h = host();
        let mut form = AccountForm::add(&ProvidersView::default());
        form.discovery = Some(AccountDiscovery {
            id: 10,
            result: None,
        });
        h.moment.write().unwrap().providers_panel = Some(Panel {
            form: Some(Form::Account(form)),
            ..Panel::new()
        });
        h.provider_draft_discovered(9, Err("stale failure".into()));
        let result = || {
            let m = h.moment.read().unwrap();
            let Some(Form::Account(form)) = m.providers_panel.as_ref().unwrap().form.as_ref()
            else {
                panic!("draft");
            };
            form.discovery.as_ref().unwrap().result.clone()
        };
        assert_eq!(result(), None);
        h.provider_draft_discovered(10, Ok(vec![]));
        assert_eq!(result(), Some(Ok(vec![])));
        {
            let mut m = h.moment.write().unwrap();
            let Some(Form::Account(form)) = m.providers_panel.as_mut().unwrap().form.as_mut()
            else {
                panic!("draft");
            };
            form.endpoint = "http://localhost:12345".into();
            form.discovery = None;
        }
        h.provider_draft_discovered(10, Err("old address".into()));
        let m = h.moment.read().unwrap();
        let Some(Form::Account(form)) = m.providers_panel.as_ref().unwrap().form.as_ref() else {
            panic!("draft");
        };
        assert!(form.discovery.is_none());
    }

    fn picture(width: u32, height: u32) -> atomcode_kernel::message::ImageContent {
        use base64::Engine as _;
        let pixels = image::RgbImage::from_pixel(width, height, image::Rgb([30, 120, 200]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgb8(pixels)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    #[test]
    fn the_picture_at_the_caret_is_previewed_above_the_field() {
        let h = host();
        {
            let mut m = h.moment.write().unwrap();
            m.caps.graphics = crate::caps::Graphics::Kitty;
            let first = m.attachments.add(picture(40, 40));
            let second = m.attachments.add(picture(1600, 800));
            m.input = format!("{first} next to {second}");
            m.caret = m.input.len();
        }
        let frame = h.compose((120, 40));
        let panel = frame
            .part("attachment-preview")
            .expect("the picture about to be sent is shown");
        let field = frame.part(crate::modules::input::ID).unwrap().rect;
        assert_eq!(panel.rect.bottom(), field.y, "it hangs off the field's top");
        assert!(panel.rect.right() < field.right(), "at the right");
        assert!(
            panel.lines[0].plain().contains("[Image #2]"),
            "the marker at the caret, named: {:?}",
            panel.lines[0].plain()
        );
        let shown = crate::terminal_image::visible(&frame).expect("drawn");
        assert!(matches!(shown.png, crate::terminal_image::Png::Shared(_)));
        // 2:1 picture on cells twice as tall as wide: a quarter as many rows.
        assert_eq!(shown.rect.w, 4 * shown.rect.h);
        // Made once: the next frame draws the very same thumbnail, so the
        // terminal is not sent the picture again.
        let again = crate::terminal_image::visible(&h.compose((120, 40))).unwrap();
        assert_eq!(again, shown);

        // Typed on past it: the panel goes away.
        {
            let mut m = h.moment.write().unwrap();
            m.input.push(' ');
            m.caret = m.input.len();
        }
        let frame = h.compose((120, 40));
        assert!(frame.part("attachment-preview").is_none());
        assert!(crate::terminal_image::visible(&frame).is_none());

        // The caret moved back to just after the first marker: that picture,
        // label and drawing both, not the last one pasted.
        {
            let mut m = h.moment.write().unwrap();
            m.caret = m.input.find(" next").unwrap();
        }
        let frame = h.compose((120, 40));
        assert!(frame.part("attachment-preview").unwrap().lines[0]
            .plain()
            .contains("[Image #1]"));
        let moved = crate::terminal_image::visible(&frame).expect("drawn");
        assert_ne!(moved.png, shown.png, "the drawing follows the caret");
        // Square picture: twice as many columns as rows.
        assert_eq!(moved.rect.w, 2 * moved.rect.h);

        // The last marker deleted, the caret at the one left: that one.
        {
            let mut m = h.moment.write().unwrap();
            m.input = "[Image #1] only".into();
            m.caret = "[Image #1]".len();
        }
        let frame = h.compose((120, 40));
        assert!(frame.part("attachment-preview").unwrap().lines[0]
            .plain()
            .contains("[Image #1]"));

        // A terminal that cannot draw pictures is not covered with an empty panel.
        h.moment.write().unwrap().caps.graphics = crate::caps::Graphics::None;
        assert!(h.compose((120, 40)).part("attachment-preview").is_none());
    }

    #[test]
    fn the_preview_and_the_welcome_mascot_are_drawn_together() {
        let h = host();
        let block = crate::content::WelcomeBlock {
            cwd: "project".into(),
            model: None,
            version: "test",
            heading: "Tips".into(),
            tips: Vec::new(),
            brand: Arc::new(crate::content::Brand::default()),
            note: None,
            model_setup: None,
            season: None,
        };
        h.stream
            .write()
            .unwrap()
            .writer("welcome")
            .emit(crate::block::Coord::default(), Arc::new(block));
        {
            let mut m = h.moment.write().unwrap();
            m.caps.graphics = crate::caps::Graphics::Kitty;
            let marker = m.attachments.add(picture(300, 300));
            m.input = marker;
        }
        // Attaching a picture used to take the only picture slot from the
        // mascot, which vanished from the top of the screen.
        let frame = h.compose((120, 40));
        let shown = crate::terminal_image::all_visible(&frame);
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(shown[0].png.is(crate::terminal_image::MASCOT_PNG));
        assert!(matches!(
            shown[1].png,
            crate::terminal_image::Png::Shared(_)
        ));
        // Two kitty ids, or the second picture would replace the first.
        let caps = h.moment.read().unwrap().caps;
        let painted = crate::ansi::Lines::of(&frame, caps, None).full();
        assert_eq!(painted.matches("\x1b_Ga=T").count(), 2, "both are sent");
        assert!(painted.contains("i=1096044365,") && painted.contains("i=1096044366,"));
    }

    #[test]
    fn no_preview_without_a_picture_or_room() {
        let h = host();
        h.moment.write().unwrap().caps.graphics = crate::caps::Graphics::ITerm2;
        h.moment.write().unwrap().input = "just words".into();
        assert!(h.compose((120, 40)).part("attachment-preview").is_none());
        {
            let mut m = h.moment.write().unwrap();
            let marker = m.attachments.add(picture(100, 100));
            m.input = marker;
        }
        // Too narrow to leave the field its width.
        assert!(h.compose((12, 40)).part("attachment-preview").is_none());
        assert!(h.compose((120, 40)).part("attachment-preview").is_some());
    }

    #[test]
    fn the_welcome_image_survives_stream_composition_and_capability_changes() {
        let h = host();
        let block = crate::content::WelcomeBlock {
            cwd: "project".into(),
            model: None,
            version: "test",
            heading: "Tips".into(),
            tips: Vec::new(),
            brand: Arc::new(crate::content::Brand::default()),
            note: None,
            model_setup: None,
            season: None,
        };
        h.stream
            .write()
            .unwrap()
            .writer("welcome")
            .emit(crate::block::Coord::default(), Arc::new(block));
        {
            let mut m = h.moment.write().unwrap();
            m.caps.graphics = crate::caps::Graphics::ITerm2;
        }
        let frame = h.compose((80, 32));
        assert!(crate::terminal_image::visible(&frame).is_some());
        h.moment.write().unwrap().caps.graphics = crate::caps::Graphics::None;
        let fallback = h.compose((80, 32));
        assert!(crate::terminal_image::visible(&fallback).is_none());
        assert!(fallback.rows().join("\n").contains('▀'));
    }

    /// A command that takes a key is echoed with the key masked; any other
    /// command is echoed as typed. The key was typed to be used, and a line in
    /// the conversation stays in the scrollback and every screenshot of it.
    #[test]
    fn an_echoed_command_never_shows_a_key() {
        struct Keyed;
        #[async_trait::async_trait]
        impl crate::command::CommandSet for Keyed {
            fn id(&self) -> &'static str {
                "keyed"
            }
            fn commands(&self) -> Vec<crate::command::Command> {
                vec![
                    crate::command::Command::taking("connect", "[key]", "").taking_a_secret(),
                    crate::command::Command::taking("rename", "<name>", ""),
                ]
            }
            async fn run(
                &self,
                _: &str,
                _: &str,
                _: &atomcode_plexus::Context,
            ) -> crate::command::Outcome {
                crate::command::Outcome::Quiet
            }
        }
        let h = host();
        h.commands.add(Arc::new(Keyed)).unwrap();
        h.remember_command("/connect sk-or-v1-SECRET");
        h.remember_command("/rename my session");
        assert_eq!(
            *h.moment.read().unwrap().history,
            ["/connect", "/rename my session"]
        );
        h.echo_command("/connect sk-or-v1-SECRET");
        h.echo_command("/rename my session");
        use crate::block::Content as _;
        let echoed: Vec<crate::ContentHash> = h
            .stream
            .read()
            .unwrap()
            .slots()
            .iter()
            .map(|slot| slot.block().content.content_hash())
            .collect();
        let bar = |text: &str| crate::content::UserSaid::new(text.into()).content_hash();
        assert_eq!(
            echoed,
            vec![bar("/connect ******"), bar("/rename my session")]
        );
    }

    /// Issue #1909: a line queued with `/queue` stops waiting here when it
    /// leaves the runtime's queue (started, steered, or removed in another
    /// front end). Steered lines are not the runtime queue's to take.
    #[test]
    fn a_queued_line_leaves_with_the_runtime_queue_and_steers_stay() {
        let h = host();
        h.add_steering("tui-1", "steer");
        h.add_queued_after_turn("tui-2", "later");
        h.add_queued_after_turn("tui-3", "even later");
        assert_eq!(
            h.moment.read().unwrap().steering,
            "steer",
            "a queued line is not drawn with the steered ones"
        );
        let item = |receipt: &str, text: &str| atomcode_host_api::QueuedMessage {
            receipt: receipt.into(),
            text: text.into(),
            images: 0,
        };
        let ids = |h: &Host| -> Vec<String> {
            let m = h.moment.read().unwrap();
            m.queued.iter().map(|q| q.id.clone()).collect()
        };
        h.set_runtime_queue(
            vec![item("tui-2", "later"), item("tui-3", "even later")],
            Vec::new(),
        );
        // Off the list without a word of why: its answer (taken, or handed
        // back) is still to come on the other connection, so the words stay.
        h.set_runtime_queue(Vec::new(), Vec::new());
        assert_eq!(ids(&h), ["tui-1", "tui-2", "tui-3"]);
        // A turn's end clears the steers, not what waits for the turn's end.
        h.clear_steering();
        assert_eq!(ids(&h), ["tui-2", "tui-3"]);
        // Deleted: never answered, so let go of here.
        h.set_runtime_queue(Vec::new(), vec!["tui-2".into()]);
        assert_eq!(ids(&h), ["tui-3"]);

        // A stop withdraws it like a steered line, to be handed back.
        assert!(h.withdraw_queued("tui-3"));
        assert_eq!(h.moment.read().unwrap().withdrawn[0].text, "even later");
    }

    /// One fold takes only the line it folded off the queue, so the lines still
    /// in the inbox are still there for a stop to claim — the way queued words
    /// were lost behind `ctrl-x` / `esc`.
    #[test]
    fn a_fold_takes_only_its_own_line_off_the_queue() {
        let h = host();
        h.add_steering("tui-1", "a");
        h.add_steering("tui-2", "b");
        h.add_steering("tui-3", "c");

        assert!(h.claimed("tui-1"));
        let queued = |h: &Host| -> Vec<String> {
            let m = h.moment.read().unwrap();
            m.queued.iter().map(|q| q.text.clone()).collect()
        };
        assert_eq!(queued(&h), vec!["b", "c"], "one fold, one line off");
        assert_eq!(h.moment.read().unwrap().steering, "b\nc");

        // A send this screen never queued changes nothing.
        assert!(!h.claimed("elsewhere-1"), "not this panel's line");
        assert_eq!(queued(&h), vec!["b", "c"]);

        // The stop withdraws the two still waiting: both are claimed, the
        // folded one is not.
        assert!(h.withdraw_queued("tui-2"));
        assert!(h.withdraw_queued("tui-3"));
        assert!(
            !h.withdraw_queued("tui-1"),
            "a folded line is not withdrawn"
        );
        let withdrawn: Vec<String> = h
            .moment
            .read()
            .unwrap()
            .withdrawn
            .iter()
            .map(|w| w.text.clone())
            .collect();
        assert_eq!(withdrawn, vec!["b", "c"]);
    }

    /// The words cannot tell two sends apart — a person may type the same line
    /// twice — so the receipt is what pairs an acknowledgement with the line it
    /// is about. Matching by text took the *first* line that said it, whatever
    /// the turn had actually taken.
    #[test]
    fn two_lines_that_say_the_same_thing_are_told_apart_by_their_receipts() {
        let h = host();
        h.add_steering("tui-1", "same");
        h.add_steering("tui-2", "same");

        assert!(h.claimed("tui-2"), "the one the turn took, not the first");
        let queued: Vec<String> = h
            .moment
            .read()
            .unwrap()
            .queued
            .iter()
            .map(|q| q.id.clone())
            .collect();
        assert_eq!(queued, vec!["tui-1"], "the other is still waiting");
    }

    /// The call's mark and its colour: the first thing on the row naming the file.
    fn mark_of(h: &Host, tick: u64) -> (String, Option<crate::frame::Color>) {
        let caps = crate::block::ShapeCaps::of(&crate::caps::Caps::default());
        let (lines, _) = h.stream_lines(
            Rect::sized(80, 20),
            0,
            caps,
            &Moment {
                activity: crate::moment::Activity::Working,
                tick,
                ..Moment::default()
            },
        );
        let row = lines.iter().find(|l| l.plain().contains("a.rs")).unwrap();
        let mut spans = row.spans.iter().filter(|s| !s.text.trim().is_empty());
        let mark = spans.next().unwrap();
        (mark.text.trim().to_string(), mark.style.fg)
    }

    #[test]
    fn reading_expands_tools_without_changing_the_live_presentation() {
        let h = host();
        emit_call(
            &h,
            Some(crate::content::Outcome::Ok(
                "READ-TOOL-FIRST\nREAD-TOOL-LAST".into(),
            )),
        );
        let revision = h.presentation.read().unwrap().revision;
        let m = h.moment.read().unwrap().clone();
        let text = h.reading_text(&m);
        assert!(text.contains("READ-TOOL-FIRST") && text.contains("READ-TOOL-LAST"));
        assert_eq!(h.presentation.read().unwrap().revision, revision);
        h.presentation.write().unwrap().rewound.insert(0);
        assert!(!h.reading_text(&m).contains("READ-TOOL-FIRST"));
    }

    fn emit_call(h: &Host, outcome: Option<crate::content::Outcome>) {
        let call =
            crate::content::ToolCallBlock::pending("c1", "read_file", r#"{"file_path":"a.rs"}"#);
        let call = match outcome {
            Some(o) => call.with(o),
            None => call,
        };
        h.stream
            .write()
            .expect("stream poisoned")
            .writer("bench")
            .emit(crate::block::Coord::default(), Arc::new(call));
    }

    /// The recognising echo shows the just-sent message in the conversation flow
    /// while a picture is read, and leaves no trace once it hands over.
    ///
    /// Two halves. It has to appear — the whole point is the words not waiting on
    /// the several seconds recognition takes — and it has to vanish *cleanly* when
    /// the real user line arrives: an empty block that still counted as a
    /// neighbour would leave a blank row where it was.
    #[test]
    fn the_recognising_echo_shows_the_message_then_leaves_no_trace() {
        let lines_of = |h: &Host| -> Vec<String> {
            let caps = crate::block::ShapeCaps::of(&crate::caps::Caps::default());
            h.stream_lines(
                Rect::sized(80, 20),
                0,
                caps,
                &Moment {
                    activity: crate::moment::Activity::Working,
                    ..Moment::default()
                },
            )
            .0
            .iter()
            .map(|l| l.plain())
            .collect()
        };

        let h = host();
        let before = lines_of(&h);

        h.open_echo("[Image #1] 看看这个".into());
        let during = lines_of(&h);
        assert!(
            during.iter().any(|l| l.contains("看看这个")),
            "the message is in the conversation while recognising: {during:?}"
        );

        // Clearing it — as the real user line arriving does — leaves the stream
        // exactly as it was: no leftover row, no stray blank from a seam.
        h.clear_echo();
        let after = lines_of(&h);
        assert!(
            !after.iter().any(|l| l.contains("看看这个")),
            "the echo is gone once it has handed over: {after:?}"
        );
        assert_eq!(
            after, before,
            "and it leaves no trace — a slot drawing no rows is not a neighbour, \
             so the seams stay where they were"
        );

        // A second clear is a no-op, never a panic or a double-settle.
        h.clear_echo();

        // A second image submitted before the first finished recognising sweeps
        // the first echo — one bar, not a stale one left live under the new one.
        h.open_echo("第一张 [Image #1]".into());
        h.open_echo("第二张 [Image #2]".into());
        let two = lines_of(&h);
        assert!(
            two.iter().any(|l| l.contains("第二张")),
            "the newest submit is what shows: {two:?}"
        );
        assert!(
            !two.iter().any(|l| l.contains("第一张")),
            "the superseded echo is swept, not left live: {two:?}"
        );
        h.clear_echo();
        assert_eq!(lines_of(&h), before, "and both leave no trace");
    }

    /// A running tool call blinks its `●` mark, grey until it is known how the
    /// call went, so a live call reads apart from a finished one at a glance.
    ///
    /// The block itself draws a still mark — its render is phase-free by design
    /// (`RenderCtx` carries no tick) — and the host lays the blink on from the
    /// injected tick: half of the cycle has the mark, and the other only its room.
    #[test]
    fn a_running_tool_call_blinks_its_mark_between_ticks() {
        let h = host();
        emit_call(&h, None);
        let grey = Some(crate::frame::Color::role(crate::theme::Role::Muted));
        assert_eq!(mark_of(&h, 0), ("●".to_string(), grey));
        assert_ne!(mark_of(&h, 4).0, "●");
        let row = |tick| {
            h.moment.write().unwrap().tick = tick;
            let rows = stream_rows(&h, (80, 20));
            rows.into_iter().find(|r| r.contains("a.rs")).unwrap()
        };
        assert_eq!(row(4), row(0).replace('●', " "), "nothing moves");
    }

    /// A finished call does not blink: presentation only moves the mark of a
    /// call still in flight, so a landed one is the same colour at every tick.
    #[test]
    fn a_finished_tool_call_does_not_blink() {
        let h = host();
        emit_call(&h, Some(crate::content::Outcome::Ok("ok".into())));
        assert_eq!(
            mark_of(&h, 0),
            mark_of(&h, 4),
            "a finished call's mark is steady across ticks"
        );
    }

    /// Switching the view leaves no `已中断` note, `last_sent` prompt or guess at
    /// what to say next behind for the conversation that arrives: all belong to
    /// the one being left.
    #[test]
    fn a_view_switch_clears_the_interrupted_note_and_the_kept_prompt() {
        let h = host();
        {
            let mut m = h.moment.write().expect("moment poisoned");
            m.interrupted = true;
            m.last_sent = Some(Arc::new("fix the parser".into()));
            m.todo_expanded = true;
            m.todo_offset = 20;
            m.suggestion = Some("接着把登录那条补上".into());
        }
        h.switch_view();
        let m = h.moment.read().expect("moment poisoned");
        assert!(!m.interrupted, "the note does not follow the switch");
        assert_eq!(m.last_sent, None, "nor does the prompt to hand back");
        assert!(!m.todo_expanded, "the new view starts with a compact plan");
        assert_eq!(
            m.todo_offset, 0,
            "the old plan's scroll position is cleared"
        );
        assert_eq!(
            m.suggestion, None,
            "nor the guess sampled from the view left"
        );
    }

    /// A host with the providers panel's module mounted, as a launcher that
    /// filled the seam gives it.
    fn host_with_providers() -> Host {
        let mods = Arc::new(Modules::new());
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        mods.add_view(Arc::new(
            Mounted::<crate::modules::providers::Providers>::new(),
        ))
        .unwrap();
        Host::new(mods, default_layout())
    }

    /// Two panels a person works in are two claims on one keyboard: the routing
    /// checks them in order, so the second would take the composer's rows and
    /// never see a press. Opening either puts the other away.
    #[test]
    fn only_one_panel_a_person_works_in_is_ever_up() {
        let h = host_with_providers();
        assert!(h.toggle_providers());
        assert!(h.providers_open());
        assert!(h.toggle_settings());
        assert!(!h.providers_open(), "settings put the providers away");
        assert!(h.settings_open());
        assert!(h.toggle_providers());
        assert!(!h.settings_open(), "and the other way round");
        assert!(h.providers_open());
    }

    /// A panel with no module to draw it would take the composer's rows and
    /// every key and show neither, so it is refused instead of opened.
    #[test]
    fn a_screen_without_the_panels_module_refuses_to_open_it() {
        let h = host();
        assert!(!h.toggle_providers());
        assert!(!h.providers_open());
    }

    /// A host with the MCP panel's module mounted, as a launcher that filled the
    /// seam gives it.
    fn host_with_mcp() -> Host {
        let mods = Arc::new(Modules::new());
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<crate::modules::mcp::Mcp>::new()))
            .unwrap();
        Host::new(mods, default_layout())
    }

    /// The MCP panel is one of the family: raising it puts whoever else is up
    /// away, and one Escape from the list is what brings it down.
    #[test]
    fn the_mcp_panel_is_mutually_exclusive_with_the_others() {
        let h = host_with_mcp();
        assert!(!h.mcp_open());

        assert!(h.toggle_settings(), "something is up to displace");
        assert!(h.toggle_mcp(), "opening it is a change");
        assert!(h.mcp_open(), "it is up");
        // 面板是一件事的不同块:升起一块,别的就该落下去。
        assert!(!h.settings_open(), "the settings panel stepped aside");

        // 列表层一次 Esc 就是关掉,而且不欠外面任何活。
        let (changed, step) = h.mcp_key(crate::surface::KeyPress::plain(crate::surface::Key::Esc));
        assert!(changed, "a key that closed it is a change to the screen");
        assert!(step.is_none(), "closing is the panel's own business");
        assert!(!h.mcp_open());
    }

    /// A panel with no module to draw it is refused rather than opened empty —
    /// the contract `/mcp` reads when it tells the person why nothing came up.
    #[test]
    fn a_screen_without_the_mcp_module_refuses_to_open_it() {
        let h = host();
        assert!(!h.toggle_mcp());
        assert!(!h.mcp_open());
    }

    /// The recap and a result that came back from elsewhere stand apart from
    /// each other and from the reply that follows — the screenshot had all three
    /// pressed into one block.
    #[test]
    fn a_recap_and_a_returned_result_are_paragraphs_of_their_own() {
        assert!(blank_between("recap", "injected:background", false));
        assert!(blank_between("injected:background", "assistant", false));
        assert!(blank_between("assistant", "injected:peer", false));
        assert!(blank_between("turn_end", "recap", false));
        // Not a gap between everything.
        assert!(!blank_between("assistant", "assistant", false));
        assert!(!blank_between("assistant", "injected:memory", false));
    }

    #[test]
    fn web_sources_start_on_a_new_paragraph_in_the_reply_column() {
        use crate::i18n::{t, Msg};

        let h = host();
        let call = atomcode_kernel::tool::ToolCall {
            id: "search".into(),
            name: "web_search".into(),
            arguments: "{}".into(),
        };
        let reply = |round, text: &str, tool_calls| SessionEvent::AssistantMessage {
            turn: 1,
            round,
            text: text.into(),
            reasoning: String::new(),
            tool_calls,
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.absorb(&reply(1, "", vec![call]));
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "search".into(),
            content: "Title: Example page\nURL: https://example.com/page".into(),
            is_error: false,
            images: Vec::new(),
        });
        h.absorb(&reply(2, "Research summary", Vec::new()));
        h.absorb(&SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_harness::seams::StopReason::Stopped,
            error: None,
        });

        let rows = stream_rows(&h, (80, 24));
        let answer = rows
            .iter()
            .position(|r| r.contains("Research summary"))
            .unwrap();
        let pad = " ".repeat(words(&rows[answer]));
        assert!(rows[answer + 1].is_empty());
        let heading = t(Msg::TranscriptWebSources);
        assert_eq!(rows[answer + 2], format!("{pad}{heading}"));
        assert_eq!(rows[answer + 3], format!("{pad}- Example page"));
    }

    /// The question a person typed stands apart on BOTH sides — from what came
    /// before it (a previous turn's last line, a compaction notice) and from its
    /// own answer — so the `》` bar is easy to scan back to.
    #[test]
    fn a_user_bar_gets_a_blank_row_above_and_below_it() {
        assert!(
            blank_between("commands", "user", false),
            "a blank above the user bar"
        );
        assert!(blank_between("user", "tool_call", false), "and below it");
        // Unrelated neighbours still butt together — the rule is the user bar,
        // not a blank between everything.
        assert!(!blank_between("assistant", "assistant", true));
    }

    #[test]
    fn approval_and_reply_have_one_blank_row() {
        let h = host();
        let id = {
            let mut stream = h.stream.write().unwrap();
            let mut writer = stream.writer("asks");
            let id = writer.emit(
                crate::block::Coord::default(),
                Arc::new(crate::content::ChoiceBlock {
                    question: "write_file notes.md".into(),
                    options: vec!["总是允许".into()],
                    answer: Some("总是允许".into()),
                }),
            );
            writer.emit(
                crate::block::Coord::default(),
                Arc::new(crate::content::ModelSaid("\n已完成。".into())),
            );
            id
        };
        let size = (80, 24);
        let check = || {
            let rows = stream_rows(&h, size);
            let approval = rows.iter().position(|r| r.contains("→ 总是允许")).unwrap();
            assert!(rows[approval + 1].is_empty(), "{rows:?}");
            assert!(rows[approval + 2].contains("已完成。"), "{rows:?}");
        };
        check();
        h.toggle_block(id, "choice");
        check();
    }

    #[test]
    fn tool_pictures_share_the_calls_spacing() {
        for apart in [false, true] {
            assert!(!blank_between("tool_call", "tool_image", apart));
            assert!(!blank_between("tool_image", "tool_image", apart));
            assert_eq!(blank_between("tool_image", "tool_call", apart), apart);
            assert!(blank_between("tool_image", "assistant", apart));
        }
    }

    /// A `!` command and its output are one piece, like a call and its result:
    /// no blank between them, the user bar's air around the pair.
    #[test]
    fn a_bang_command_s_output_hangs_directly_under_it() {
        assert!(!blank_between("shell", "shell_output", false));
        assert!(blank_between("assistant", "shell", false), "air above");
        assert!(blank_between("shell_output", "user", false), "and below");
        assert!(
            blank_between("shell_output", "shell_end", false),
            "its `✻ Done` line stands apart, like a turn's"
        );
    }

    /// Two turns, the second with something long enough to take several rows.
    fn two_turns(h: &Host) {
        let facts = [
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::UserMessage {
                turn: 1,
                text: "the first thing".into(),
                images: Vec::new(),
            },
            SessionEvent::TurnStart { turn: 2 },
            SessionEvent::UserMessage {
                turn: 2,
                text: "the second thing".into(),
                images: Vec::new(),
            },
            SessionEvent::AssistantMessage {
                turn: 2,
                round: 1,
                text: "answer line one\nanswer line two\nanswer line three".into(),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            },
        ];
        for (i, fact) in facts.into_iter().enumerate() {
            h.absorb_logged(&LoggedEvent {
                seq: i as u64 + 1,
                at: 0,
                event: fact,
            });
        }
    }

    /// How long since the turn last did anything is stamped where the facts
    /// land — the one place that sees both the fact and the reading.
    ///
    /// Without it the row can only count the turn's own age, which keeps ticking
    /// whether or not anything is arriving: a stalled stream and a working model
    /// read the same.
    #[test]
    fn silence_is_measured_from_the_last_fact_of_the_turn() {
        let h = host();
        let at = |h: &Host, ms: u64| {
            h.moment.write().unwrap().now = crate::moment::Timestamp::millis(ms);
        };
        let quiet_since = |h: &Host| h.moment.read().unwrap().quiet_since;

        assert_eq!(quiet_since(&h), None, "no turn, nothing to measure");
        at(&h, 1_000);
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        assert_eq!(
            quiet_since(&h),
            Some(crate::moment::Timestamp::millis(1_000))
        );

        // A fact of the turn is a sign of life, whichever fact it is.
        at(&h, 9_000);
        h.absorb(&SessionEvent::AssistantChunk {
            turn: 1,
            round: 1,
            delta: "a".into(),
            reasoning: false,
        });
        assert_eq!(
            quiet_since(&h),
            Some(crate::moment::Timestamp::millis(9_000))
        );

        // And the measure goes with the turn.
        at(&h, 12_000);
        h.absorb(&SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_kernel::event::StopReason::Stopped,
            error: None,
        });
        assert_eq!(quiet_since(&h), None);
    }

    /// The working line ("正在等待模型") waits for the turn's first message, so it
    /// never paints a frame above the message that started the turn. The runtime
    /// logs `TurnStart` *before* the user's message, so arming on the turn start
    /// and then folding that structural fact must NOT raise the line — only the
    /// message that follows does.
    #[test]
    fn the_working_line_waits_for_the_turns_first_message() {
        use crate::moment::Activity;
        let h = host();
        assert_eq!(h.moment.read().unwrap().activity, Activity::Idle);

        assert!(!h.arm_working(), "arming draws no frame of its own");
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        assert_eq!(
            h.moment.read().unwrap().activity,
            Activity::Idle,
            "the spinner must not show before the message"
        );
        assert!(h.moment.read().unwrap().pending_working, "still armed");

        h.absorb(&SessionEvent::UserMessage {
            turn: 1,
            text: "3333333".into(),
            images: Vec::new(),
        });
        assert!(h.settle_working(), "the first message spends the arm");
        assert_eq!(h.moment.read().unwrap().activity, Activity::Working);
        assert!(!h.moment.read().unwrap().pending_working);
    }

    /// A turn that starts without a typed Submit (a scheduled or resumed prompt)
    /// arms through here, not through `Action::Submit` — so the stale `已中断`
    /// note from a turn you stopped earlier must be spent here, or it would hang
    /// under a turn that is now running.
    #[test]
    fn arming_a_turn_spends_a_stale_interrupted_note() {
        let h = host();
        h.moment.write().unwrap().interrupted = true;
        assert!(h.arm_working(), "taking the 已中断 note down draws a frame");
        assert!(!h.moment.read().unwrap().interrupted, "note spent");
        assert!(
            h.moment.read().unwrap().pending_working,
            "and the turn is armed"
        );
        assert!(
            !h.arm_working(),
            "arming with no note to take down is invisible"
        );
    }

    /// A turn that ends before any fact (an immediate error) must not leave the
    /// arm set to fire on the next turn's opening line.
    #[test]
    fn an_explicit_activity_spends_a_pending_arm() {
        use crate::moment::Activity;
        let h = host();
        h.arm_working();
        assert!(h.moment.read().unwrap().pending_working);
        h.set_activity(Activity::Idle); // a TurnComplete/Error before any fact
        assert!(
            !h.moment.read().unwrap().pending_working,
            "no arm left to fire on the next turn"
        );
        assert!(!h.settle_working(), "nothing armed to settle");
        assert_eq!(h.moment.read().unwrap().activity, Activity::Idle);
    }

    /// A fold fact does not touch the record the status row scales its reading
    /// by; the request that reports a prompt of its own does. Merged, one of the
    /// two would be applied to the other's number: a fold's ratio onto a reading
    /// that already includes it, or a scale that outlives the reading it fits.
    #[test]
    fn a_requests_report_retires_the_fold() {
        let h = host();
        h.moment
            .write()
            .expect("moment poisoned")
            .note_fold(1_000, 250);
        h.absorb(&SessionEvent::Compacted {
            turn: 1,
            through: 3,
            summary: "folded".into(),
            from: 1,
        });
        assert!(
            h.moment
                .read()
                .expect("moment poisoned")
                .ctx_shrunk_since_reading
                .is_some(),
            "the fold's own fact left the record alone"
        );

        h.absorb(&SessionEvent::Usage {
            turn: 1,
            round: 1,
            usage: atomcode_kernel::stream::TokenUsage {
                prompt: 900,
                completion: 5,
                cached: 0,
            },
        });
        assert_eq!(
            h.moment
                .read()
                .expect("moment poisoned")
                .ctx_shrunk_since_reading,
            None,
            "a request's own prompt supersedes the fold's estimate"
        );
    }

    /// A session's name is read off the log, and the newest one wins — the
    /// first-prompt guess, then a model's summary, then whatever somebody
    /// typed. Nothing else keeps a copy of it.
    #[test]
    fn the_newest_name_is_the_sessions_name() {
        let h = host();
        assert_eq!(h.moment.read().unwrap().title, None, "unnamed to start");
        h.absorb(&SessionEvent::Titled {
            turn: 1,
            title: "修解析器".into(),
            user_set: false,
        });
        assert_eq!(h.moment.read().unwrap().title.as_deref(), Some("修解析器"));
        assert!(
            !h.moment.read().unwrap().title_user_set,
            "an auto title is not user-set"
        );
        h.absorb(&SessionEvent::Titled {
            turn: 2,
            title: "重构配置".into(),
            user_set: true,
        });
        assert_eq!(
            h.moment.read().unwrap().title.as_deref(),
            Some("重构配置"),
            "the newest wins"
        );
        assert!(
            h.moment.read().unwrap().title_user_set,
            "a /rename is user-set"
        );
    }

    /// A turn the person **cancelled** stays on the screen as one dim line per
    /// block: they stopped it halfway, and what it got done before they stopped
    /// is still worth reading. The model no longer sees it, which is what the
    /// dimming says (`docs/adr/0024` §17).
    ///
    /// A turn a *rewind* took back is a different thing and is drawn
    /// differently — see
    /// [`a_rewound_turn_is_not_drawn_at_all`](Self::a_rewound_turn_is_not_drawn_at_all).
    #[test]
    fn a_cancelled_turn_is_drawn_as_one_dim_line_each() {
        let h = host();
        two_turns(&h);
        let size = (60u16, 24u16);
        let before = h.compose(size);
        let shown = |frame: &Frame| {
            frame
                .part("stream")
                .map(|part| {
                    part.lines
                        .iter()
                        .map(|line| line.plain())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        };
        let whole = shown(&before);
        assert!(
            whole.contains("answer line one") && whole.contains("answer line three"),
            "the answer is drawn whole while the turn stands:\n{whole}"
        );

        assert!(h.mark_undone(
            std::collections::BTreeSet::from([2]),
            std::collections::BTreeSet::new(),
        ));
        let after = h.compose(size);
        let text = shown(&after);
        assert!(
            text.contains("the first thing"),
            "the turn that stands is untouched:\n{text}"
        );
        assert!(
            !text.contains("answer line two") && !text.contains("answer line three"),
            "the taken-back turn is one line, not its whole answer:\n{text}"
        );
        assert!(
            text.contains("answer line one"),
            "and that line is its own words:\n{text}"
        );
        let part = after.part("stream").expect("the stream is drawn");
        let dim = crate::theme::fg(crate::theme::Role::Muted);
        let taken_back: Vec<&Line> = part
            .lines
            .iter()
            .filter(|line| line.plain().contains("the second thing"))
            .collect();
        assert!(!taken_back.is_empty(), "its prompt is still there");
        for line in taken_back {
            assert!(
                line.spans.iter().all(|span| span.style.fg == dim.fg),
                "drawn dim: {:?}",
                line.spans
            );
        }
        // Nothing changed: no second frame is owed.
        assert!(!h.mark_undone(
            std::collections::BTreeSet::from([2]),
            std::collections::BTreeSet::new(),
        ));
    }

    /// **The two kinds of "taken back" are counted apart.**
    ///
    /// The screen asks the log two questions — which turns are gone from what
    /// the model sees, and which of those the person *rewound past* — and
    /// draws the answers differently. One set for both would make a cancelled
    /// turn vanish along with a rewound one, and what a cancelled turn got
    /// done before it was stopped is exactly what a person looks at next.
    #[test]
    fn a_cancelled_turn_counts_as_undone_but_not_as_rewound() {
        use atomcode_kernel::session::{rewound_turns, undone_turns};
        let said = |turn: u64| SessionEvent::UserMessage {
            turn,
            text: format!("turn {turn}"),
            images: Vec::new(),
        };
        let facts = [
            SessionEvent::TurnStart { turn: 1 },
            said(1),
            SessionEvent::TurnStart { turn: 2 },
            said(2),
            // Stopped by hand, and asked to be left out of what the model sees.
            SessionEvent::Interrupted {
                turn: 2,
                undone: true,
            },
            SessionEvent::TurnStart { turn: 3 },
            said(3),
            // A rewind back to the start of turn 3 — seq 6, counting from one.
            SessionEvent::Rewound {
                turn: 3,
                to: 6,
                scope: atomcode_harness::session::RewindScope::Conversation,
            },
        ];
        let logged: Vec<_> = facts
            .iter()
            .enumerate()
            .map(|(i, fact)| crate::conformance::logged(i, fact))
            .collect();
        let undone = undone_turns(&logged);
        let rewound = rewound_turns(&logged);
        assert!(
            undone.contains(&2) && undone.contains(&3),
            "both are gone from what the model sees: {undone:?}"
        );
        assert_eq!(
            rewound,
            std::collections::BTreeSet::from([3]),
            "but only turn 3 was rewound past — a cancel is not a rewind: \
             {rewound:?}"
        );
    }

    /// **A turn a rewind took back is not drawn at all.**
    ///
    /// Going back is not the same gesture as stopping: a person who rewinds
    /// says that turn should not have happened, and a screen still showing it
    /// is a conversation whose visible half disagrees with what the model is
    /// being sent. The `Rewound` block stays, so the history says what
    /// happened rather than quietly losing a stretch of itself.
    #[test]
    fn a_rewound_turn_is_not_drawn_at_all() {
        let h = host();
        two_turns(&h);
        let size = (60u16, 24u16);
        let shown = |h: &Host| {
            h.compose(size)
                .part("stream")
                .map(|part| {
                    part.lines
                        .iter()
                        .map(|line| line.plain())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        };
        assert!(shown(&h).contains("the second thing"), "it is there first");

        assert!(h.mark_undone(
            std::collections::BTreeSet::from([2]),
            std::collections::BTreeSet::from([2]),
        ));
        let text = shown(&h);
        assert!(
            !text.contains("the second thing") && !text.contains("answer line one"),
            "nothing of the rewound turn is left on screen:\n{text}"
        );
        assert!(
            text.contains("the first thing"),
            "and the turn that stands is untouched:\n{text}"
        );
    }

    /// A call that refuses to fold is still a call.
    ///
    /// `always_open` answers a question about *folding* — a write or an edit shows
    /// its diff while open — and it used to stand in for this predicate as well.
    /// Read that way, a change the person had taken back stayed on the screen as
    /// a whole diff, in a conversation whose visible half then disagreed with the
    /// model's.
    /// A replace across files changed the workspace: among reads that fold into
    /// one run, its result — which files, how many replacements — stays on
    /// screen, the way an edit's diff does. Folded into the row of a run it
    /// was a set of changed files nobody could see.
    #[test]
    fn a_replace_across_files_is_never_folded_into_a_run() {
        let h = host();
        let call = |id: &str, name: &str, args: &str| atomcode_kernel::tool::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: args.into(),
        };
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![
                call("r1", "read_file", r#"{"file_path":"a.css"}"#),
                call(
                    "s1",
                    "search_replace",
                    r#"{"search":"btn-old","replace":"btn-new"}"#,
                ),
                call("r2", "read_file", r#"{"file_path":"b.css"}"#),
            ],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        for (id, content) in [
            ("r1", "a"),
            (
                "s1",
                "Replaced 'btn-old' → 'btn-new': 3 replacements across 2 files.\n  a.css (2 replacements)\n  b.css (1 replacements)",
            ),
            ("r2", "b"),
        ] {
            h.absorb(&SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: id.into(),
                content: content.into(),
                is_error: false,
                images: Vec::new(),
            });
        }
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 2,
            text: "改好了".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        let shown = h
            .compose((100, 40))
            .part("stream")
            .map(|part| {
                part.lines
                    .iter()
                    .map(|line| line.plain())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        assert!(
            shown.contains("a.css (2 replacements)") && shown.contains("b.css (1 replacements)"),
            "the files the replace changed are on screen:\n{shown}"
        );
    }

    #[test]
    fn a_call_that_refuses_to_fold_still_goes_when_its_turn_does() {
        let edited = || {
            let h = host();
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 2,
                round: 1,
                text: "改一处".into(),
                reasoning: String::new(),
                tool_calls: vec![atomcode_kernel::tool::ToolCall {
                    id: "e1".into(),
                    name: "edit_file".into(),
                    arguments: r#"{"file_path":"a.rs"}"#.into(),
                }],
                reasoning_blocks: Vec::new(),
                meta: None,
            });
            h.absorb(&SessionEvent::ToolResultLogged {
                turn: 2,
                round: 1,
                call_id: "e1".into(),
                content: "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old line\n+TAKEN_BACK_EDIT\n"
                    .into(),
                is_error: false,
                images: Vec::new(),
            });
            h
        };
        let shown = |h: &Host| {
            h.compose((80, 30))
                .part("stream")
                .map(|part| {
                    part.lines
                        .iter()
                        .map(|line| line.plain())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        };

        // Taken back: nothing of that turn is drawn, its diff least of all.
        let h = edited();
        assert!(
            shown(&h).contains("TAKEN_BACK_EDIT"),
            "the diff is up first"
        );
        assert!(h.mark_undone(
            std::collections::BTreeSet::from([2]),
            std::collections::BTreeSet::from([2]),
        ));
        let rewound = shown(&h);
        assert!(
            !rewound.contains("TAKEN_BACK_EDIT") && !rewound.contains("改一处"),
            "a turn the person took back leaves no diff, and no call either:\n{rewound}"
        );

        // Cancelled: the same call is one line, not a diff.
        let h = edited();
        assert!(h.mark_undone(
            std::collections::BTreeSet::from([2]),
            std::collections::BTreeSet::new(),
        ));
        let cancelled = shown(&h);
        assert!(
            !cancelled.contains("TAKEN_BACK_EDIT"),
            "a cancelled turn draws the call, never its change:\n{cancelled}"
        );
        assert!(
            cancelled.contains("EditFile"),
            "the dim line is still the call:\n{cancelled}"
        );
    }

    /// A block whose row count follows the terminal's capabilities.
    ///
    /// A real one, not a mock: the judgement below is about whether the row
    /// index re-measures when the terminal changes, and a block that drew the
    /// same either way would let a broken index pass.
    #[derive(Debug)]
    struct CapsSized;

    impl crate::block::Content for CapsSized {
        fn kind(&self) -> &'static str {
            "caps_sized"
        }
        fn content_hash(&self) -> crate::block::ContentHash {
            crate::block::hash_of(&["caps_sized"])
        }
        fn lines(&self, ctx: &crate::block::RenderCtx) -> Vec<Line> {
            let n = if ctx.caps.unicode { 3 } else { 1 };
            (0..n).map(|_| Line::raw("sized")).collect()
        }
    }

    #[test]
    fn the_row_index_is_keyed_on_capability_and_not_only_width() {
        // A row count is what the scroll bound is computed from. If the cache
        // key carried only the width, a block that changed height when the
        // terminal changed would keep reporting the old count while the painter
        // drew the new one — a scroll limit that disagrees with the picture.
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        let h = Host::new(mods, default_layout());
        h.stream
            .write()
            .unwrap()
            .writer("test")
            .emit(crate::block::Coord::default(), Arc::new(CapsSized));

        let size = (80u16, 24u16);
        let unicode = h.stream_height(size, &h.moment.read().unwrap().clone());
        h.moment.write().unwrap().caps.unicode = false;
        let ascii = h.stream_height(size, &h.moment.read().unwrap().clone());

        assert_eq!(
            (unicode, ascii),
            (3, 1),
            "after the terminal changed, the count must be re-measured — keying \
             on width alone leaves the second number at 3"
        );
    }

    /// A bitmap payload: every cell default-coloured, row 0 in `first`, the rest
    /// in `rest`.
    fn raster_payload(columns: u16, rows: u16, first: char, rest: char) -> String {
        use base64::Engine as _;
        let mut bytes = Vec::new();
        for row in 0..rows {
            for _ in 0..columns {
                let ch = if row == 0 { first } else { rest };
                bytes.extend_from_slice(&(ch as u32).to_le_bytes());
                bytes.extend_from_slice(&0x0100_0000u32.to_le_bytes());
                bytes.extend_from_slice(&0x0100_0000u32.to_le_bytes());
            }
        }
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    /// A host whose whole screen is one bitmap pane.
    fn host_with_raster(columns: u16, rows: u16) -> Host {
        let mods = Arc::new(Modules::new());
        mods.add_view(Arc::new(
            Mounted::<crate::modules::raster::RasterPane>::new(),
        ))
        .unwrap();
        let h = Host::new(mods, Region::view(crate::modules::raster::ID));
        h.rasters
            .mount(
                crate::modules::raster::ID,
                crate::modules::raster::KEY,
                crate::raster::Raster::decode(
                    columns,
                    rows,
                    &raster_payload(columns, rows, '\u{2588}', '\u{2588}'),
                )
                .expect("a valid payload"),
            )
            .expect("mount");
        h
    }

    #[test]
    fn an_unchanged_bitmap_encodes_no_row_and_a_write_encodes_only_its_own() {
        // `rows_encoded` counts the rows a frame had to *encode*, which equality
        // of the picture cannot show: re-encoding an unchanged row emits the same
        // bytes. So this is the only way to assert "only what moved is redrawn".
        let h = host_with_raster(6, 3);
        let size = (8u16, 4u16);
        let caps = crate::caps::Caps::default();

        // A first paint draws everything, and is the baseline.
        let a = crate::ansi::Lines::of(&h.compose(size), caps, None);
        let after_first = crate::ansi::rows_encoded();

        // Nothing moved: a frame composes the same picture, and encodes no row.
        let b = crate::ansi::Lines::of(&h.compose(size), caps, Some(&a));
        assert_eq!(
            crate::ansi::rows_encoded(),
            after_first,
            "an unchanged bitmap must not re-encode a single row"
        );
        assert!(
            b.patch_from(Some(&a)).is_empty(),
            "and there is no patch to send"
        );

        // One row of the bitmap changes: exactly one screen row is re-encoded.
        h.rasters
            .write(
                crate::modules::raster::ID,
                crate::modules::raster::KEY,
                &raster_payload(6, 3, '\u{2580}', '\u{2588}'),
            )
            .expect("a write of the mounted size");
        let c = crate::ansi::Lines::of(&h.compose(size), caps, Some(&b));
        assert_eq!(
            crate::ansi::rows_encoded() - after_first,
            1,
            "only the bitmap row that changed may be re-encoded"
        );
        assert!(
            !c.patch_from(Some(&b)).is_empty(),
            "and that row is what gets sent"
        );
    }

    #[test]
    fn a_bitmap_that_changes_nothing_needs_no_repaint_at_all() {
        // The other half of the claim: writing the *same* cells is not a change,
        // because the comparison is on the laid-out lines rather than on the
        // table's revision. Without this, a widget that repaints itself at 60Hz
        // with an identical frame would push the whole pane every time.
        let h = host_with_raster(4, 2);
        let size = (6u16, 3u16);
        let caps = crate::caps::Caps::default();
        let a = crate::ansi::Lines::of(&h.compose(size), caps, None);
        let before = crate::ansi::rows_encoded();
        h.rasters
            .write(
                crate::modules::raster::ID,
                crate::modules::raster::KEY,
                &raster_payload(4, 2, '\u{2588}', '\u{2588}'),
            )
            .expect("a write of the mounted size");
        let b = crate::ansi::Lines::of(&h.compose(size), caps, Some(&a));
        assert_eq!(
            crate::ansi::rows_encoded(),
            before,
            "the same cells must not cost a repaint"
        );
        assert!(b.patch_from(Some(&a)).is_empty());
    }

    /// A producer that opens with one line naming where we are.
    ///
    /// Counts its own asks, so a judgement can tell "the second producer was never
    /// consulted" from "it was consulted and said nothing".
    struct Opener {
        said: std::sync::atomic::AtomicU32,
    }

    impl crate::module::Producer for Opener {
        fn id(&self) -> &'static str {
            "opener"
        }
        fn absorb(
            &self,
            _logged: &atomcode_harness::session::LoggedEvent,
            _out: &mut crate::block::StreamWriter<'_>,
        ) {
        }
        fn opening(
            &self,
            _at: crate::block::Coord,
            open: &crate::module::Opening,
        ) -> Option<Arc<dyn crate::block::Content>> {
            self.said.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(Arc::new(crate::content::NoticeBlock {
                detail: format!("hello from {}", open.cwd),
            }))
        }
    }

    #[test]
    fn the_first_thing_a_conversation_says_happens_once_per_view() {
        let mods = Arc::new(Modules::new());
        let opener = Arc::new(Opener {
            said: std::sync::atomic::AtomicU32::new(0),
        });
        mods.add_producer(opener.clone()).unwrap();
        let h = Host::new(mods, default_layout());

        let open = crate::module::Opening {
            cwd: "~/proj".into(),
            ..Default::default()
        };
        assert!(
            h.open_conversation(crate::block::Coord::default(), &open),
            "an empty stream must be opened"
        );
        assert_eq!(h.stream.read().unwrap().len(), 1);

        assert!(
            !h.open_conversation(crate::block::Coord::default(), &open),
            "a stream with an opener must not open again"
        );
        assert_eq!(h.stream.read().unwrap().len(), 1, "still just the one");
        assert_eq!(
            opener.said.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the opening prefix already exists; the producer must not be asked twice"
        );
    }

    #[test]
    fn the_first_producer_with_something_to_say_wins_and_the_rest_are_not_asked() {
        // Only the first producer with an opening wins, including third-party
        // openers whose content is not the built-in welcome kind.
        struct Silent;
        impl crate::module::Producer for Silent {
            fn id(&self) -> &'static str {
                "silent"
            }
            fn absorb(
                &self,
                _logged: &atomcode_harness::session::LoggedEvent,
                _out: &mut crate::block::StreamWriter<'_>,
            ) {
            }
            // `opening` keeps its default: `None`.
        }
        struct Extra {
            said: std::sync::atomic::AtomicU32,
        }
        impl crate::module::Producer for Extra {
            fn id(&self) -> &'static str {
                "extra"
            }
            fn absorb(
                &self,
                _logged: &atomcode_harness::session::LoggedEvent,
                _out: &mut crate::block::StreamWriter<'_>,
            ) {
            }
            fn opening(
                &self,
                _at: crate::block::Coord,
                _open: &crate::module::Opening,
            ) -> Option<Arc<dyn crate::block::Content>> {
                self.said.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(Arc::new(crate::content::NoticeBlock {
                    detail: "second".into(),
                }))
            }
        }
        let mods = Arc::new(Modules::new());
        mods.add_producer(Arc::new(Silent)).unwrap();
        let silent_first = Arc::new(Opener {
            said: std::sync::atomic::AtomicU32::new(0),
        });
        mods.add_producer(silent_first.clone()).unwrap();
        let never = Arc::new(Extra {
            said: std::sync::atomic::AtomicU32::new(0),
        });
        mods.add_producer(never.clone()).unwrap();
        let h = Host::new(mods, default_layout());

        assert!(h.open_conversation(crate::block::Coord::default(), &Default::default()));
        assert_eq!(
            silent_first.said.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the first producer that can answer, did"
        );
        assert_eq!(
            never.said.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the third producer was asked even though the stream was already open"
        );
    }

    #[test]
    fn an_opening_block_lands_settled_because_it_is_not_still_growing() {
        let mods = Arc::new(Modules::new());
        mods.add_producer(Arc::new(Opener {
            said: std::sync::atomic::AtomicU32::new(0),
        }))
        .unwrap();
        let h = Host::new(mods, default_layout());
        h.open_conversation(crate::block::Coord::default(), &Default::default());
        let stream = h.stream.read().unwrap();
        assert!(
            stream.slots()[0].is_settled(),
            "an opening has no stage at which it is still growing"
        );
    }

    /// A tail module whose height follows `Moment::activity` and nothing else.
    ///
    /// The live line is the module this is really about, but it does not answer
    /// the question yet: `live::showing` still returns nothing while the reader
    /// is scrolled back, so its height does not move and a judgement about the
    /// activity route would pass against machinery that never ran. This is the
    /// instrument for the mechanism, and it keeps meaning something after the
    /// live line joins in (ADR 0020 Step 4).
    pub struct Peek;

    impl crate::module::View for Peek {
        type State = ();
        fn id() -> &'static str {
            "peek"
        }
        fn absorb(_: &mut (), _: &SessionEvent) {}
        fn render(_: &(), vp: &crate::moment::Viewport<'_>) -> Vec<Line> {
            (0..vp.rect.h).map(|_| Line::raw("peek")).collect()
        }
        fn height(_: &(), moment: &Moment, _: u16) -> Height {
            match moment.activity {
                crate::moment::Activity::Idle => Height::Hug(0),
                _ => Height::Hug(PEER_ROWS),
            }
        }
    }

    const PEER_ROWS: u16 = 2;

    #[test]
    fn a_withdrawn_option_edit_cannot_answer_the_replacement_request() {
        use crate::settings::{Applies, SettingKind, SettingRow, SettingsView, QUESTION_EDIT_KEY};
        let h = host();
        h.modules
            .add_view(Arc::new(Mounted::<crate::modules::ask::Ask>::new()))
            .unwrap();
        h.moment.write().unwrap().settings = SettingsView::new(vec![SettingRow {
            id: QUESTION_EDIT_KEY.into(),
            label: "Edit option".into(),
            value: "alt+e".into(),
            kind: SettingKind::Text,
            applies: Applies::Immediately,
        }]);
        let question = crate::ask::question_for(
            "request_user_input",
            &serde_json::json!({"header":"Plan", "question":"Which?", "mode":"single", "options":[{"label":"A"}]}),
            &[],
        )
        .unwrap();
        let (old, mut receiver) = h.asks.push_with_id(question.clone());
        h.sync_asking();
        let key = crate::keymap::parse_question_edit_key("alt+e").unwrap();
        h.ask_key(key);
        h.ask_paste(" first");
        assert!(!h.sync_asking(), "an unchanged request preserves its edit");
        assert_eq!(
            h.moment
                .read()
                .unwrap()
                .asking
                .as_ref()
                .unwrap()
                .option_edit()
                .unwrap()
                .text,
            "A first"
        );
        assert!(h.asks.withdraw(old));
        assert!(matches!(
            receiver.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        let (new, _receiver) = h.asks.push_with_id(question);
        h.sync_asking();
        assert!(h.asks.take_id(old).is_none());
        let m = h.moment.read().unwrap();
        let sheet = m.asking.as_ref().unwrap();
        assert_eq!(sheet.id, new);
        assert!(sheet.option_edit().is_none());
        assert_eq!(sheet.edit_key, key);
        assert!(sheet.drafts[0].replacements.iter().all(Option::is_none));
    }

    /// Declining an approval is never consent, so it does not wait on proof of
    /// what was drawn: a key that lost its receipt can still say no.
    #[test]
    fn an_approval_is_declined_without_a_receipt() {
        let h = host();
        let approval = crate::ask::question_for(
            "request_user_input",
            &serde_json::json!({"header":"Question", "question":"Allow?", "mode":"single",
                "options":[{"label":"allow", "description":"Allow once"}],
                "authorization_required": true}),
            &[],
        )
        .unwrap();
        let (id, _receiver) = h.asks.push_with_id(approval);
        h.sync_asking();
        assert_eq!(h.decline_approval(id + 1), crate::ask::Step::Stay);
        assert_eq!(
            h.decline_approval(id),
            crate::ask::Step::Deliver(vec![None])
        );
    }

    /// A question takes the field's rows without touching what is in it.
    ///
    /// The composer steps aside while a question is up (`asked_height`), and the
    /// half of that which is easy to get wrong is the other half: hiding a box is
    /// not clearing it. A person who had typed half a sentence and was interrupted
    /// by a question must find it still there afterwards.
    #[test]
    fn a_question_hides_the_field_without_losing_what_was_typed() {
        let h = host();
        {
            let mut m = h.moment.write().unwrap();
            m.input = "half a sentence".into();
            m.caret = m.input.len();
        }
        // No panel row in this tree, so nothing is expected to step aside.
        h.asks.push(atomcode_harness::seams::Question::plain(
            "Allow?",
            &["yes", "no"],
        ));
        h.sync_asking();
        assert!(
            h.moment.read().unwrap().asking.is_none(),
            "with no panel mounted the question belongs to the stream, not the moment"
        );
        assert_eq!(
            h.moment.read().unwrap().input,
            "half a sentence",
            "and the draft is where it was"
        );

        // With the row mounted, the question reaches the moment — and the draft
        // still survives it.
        h.modules
            .add_view(Arc::new(Mounted::<crate::modules::ask::Ask>::new()))
            .unwrap();
        assert!(h.sync_asking(), "the question arrives on the moment");
        assert!(h.moment.read().unwrap().asking.is_some());
        assert_eq!(
            h.moment.read().unwrap().input,
            "half a sentence",
            "stepping aside is not clearing"
        );

        // Answer it: the panel goes, and the draft is handed back with it.
        h.asks.take().unwrap().answer(Some("yes".into()));
        assert!(h.sync_asking(), "the question leaving is a change too");
        assert!(h.moment.read().unwrap().asking.is_none());
        assert_eq!(
            h.moment.read().unwrap().input,
            "half a sentence",
            "and it is handed back, not lost"
        );
    }

    /// The settings panel stands where the composer does, and gives it back.
    ///
    /// The same bargain a question strikes, and checked here for the same
    /// reason: `asked_height` is the one place that arbitrates, and a panel that
    /// is drawn over a composer without the arbitration knowing about it is a
    /// screen with two things on one row — which is what the settings panel
    /// would be if this were a `Show` op instead.
    ///
    /// Measured as a *displacement* rather than as a row count: what the field
    /// asks for is its own business and may change; what has to hold is that
    /// while the panel is up it asks for none, and afterwards for what it did
    /// before.
    /// The background panel stands where the composer does too: it has a box
    /// of its own, and the keys go to that one.
    #[test]
    fn the_background_panel_takes_the_composers_rows_and_hands_them_back() {
        let h = host();
        let w = 60u16;
        let rows = |id: &str| {
            let mods = h.modules.clone();
            let m = h.moment.read().unwrap().clone();
            crate::host::asked_height(&mods, id, &m, w)
        };
        let before = rows(crate::modules::input::ID);
        assert!(before > 0, "the field has rows to give");

        h.moment.write().unwrap().bg_panel = Some(crate::bg::Panel::new(None));
        assert_eq!(
            rows(crate::modules::input::ID),
            0,
            "the composer stood aside"
        );
        assert_eq!(
            rows(crate::modules::tip::ID),
            0,
            "the reserved row went too"
        );
        assert!(displaces_composer(&h.moment.read().unwrap()));

        h.moment.write().unwrap().bg_panel = None;
        assert_eq!(
            rows(crate::modules::input::ID),
            before,
            "and it is back as it was"
        );
    }

    /// The bottom sheet (`/agents`, `/cd`, `/diff`, `/view`) stands where the
    /// composer does, the way the background panel does: it has a search box
    /// of its own and the keys go there, and the text being read wants the rows.
    ///
    /// And it is one of the family: putting it up puts any other panel away,
    /// and a pick is handed back as the command the row stands for.
    #[test]
    fn the_sheet_takes_the_composers_rows_and_a_pick_is_a_command() {
        let h = host();
        h.modules
            .add_view(Arc::new(Mounted::<crate::modules::sheet::SheetView>::new()))
            .unwrap();
        let w = 60u16;
        let rows = |id: &str| {
            let mods = h.modules.clone();
            let m = h.moment.read().unwrap().clone();
            crate::host::asked_height(&mods, id, &m, w)
        };
        let before = rows(crate::modules::input::ID);
        assert!(before > 0, "the field has rows to give");
        h.moment.write().unwrap().bg_panel = Some(crate::bg::Panel::new(None));

        let list = crate::sheet::List::new(
            "agents",
            "",
            vec![
                crate::sheet::Row::new("/look a", "a"),
                crate::sheet::Row::new("/look b", "b"),
            ],
        );
        assert!(h.open_sheet(crate::sheet::Sheet::list(list)));
        assert!(
            h.moment.read().unwrap().bg_panel.is_none(),
            "one panel at a time"
        );
        assert_eq!(
            rows(crate::modules::input::ID),
            0,
            "the composer stood aside"
        );
        assert!(
            rows(crate::modules::sheet::ID) > 0,
            "and the sheet has the rows"
        );

        let key = |k| crate::surface::KeyPress::plain(k);
        assert_eq!(h.sheet_key(key(crate::surface::Key::Down)), (true, None));
        let (_, picked) = h.sheet_key(key(crate::surface::Key::Enter));
        let (value, token) = picked.expect("a pick");
        assert_eq!(value, "/look b");
        assert!(
            h.sheet_open(),
            "a pick leaves the list up until its command answers"
        );
        assert_eq!(
            h.sheet_key(key(crate::surface::Key::Enter)),
            (false, None),
            "a second Enter while it is answered runs nothing twice"
        );

        // The answer is text to read: it goes over the list, and the list —
        // cursor on the row picked — is behind it.
        let read = crate::sheet::Sheet::read(crate::sheet::Read::file("agents", Vec::new(), "x"));
        assert!(h.settle_sheet_pick(token, Some(read)));
        {
            let m = h.moment.read().unwrap();
            let sheet = m.sheet.as_ref().expect("up");
            assert!(matches!(sheet.page, crate::sheet::Page::Read(_)));
            match sheet.back.as_deref() {
                Some(crate::sheet::Page::List(list)) => assert_eq!(list.cursor, 1),
                other => panic!("the list is behind it: {other:?}"),
            }
        }
        // Esc: back to the list, then away.
        assert_eq!(h.sheet_key(key(crate::surface::Key::Esc)), (true, None));
        assert!(h.sheet_open(), "back on the list");

        // An answer for a pick the person walked away from lands nowhere: it
        // neither brings the sheet back nor closes what is up now.
        let (_, picked) = h.sheet_key(key(crate::surface::Key::Enter));
        let (_, late) = picked.expect("a pick");
        assert_eq!(h.sheet_key(key(crate::surface::Key::Esc)), (true, None));
        assert!(!h.sheet_open());
        assert!(!h.settle_sheet_pick(late, None));
        let other = crate::sheet::Sheet::list(crate::sheet::List::new("cd", "", Vec::new()));
        assert!(h.open_sheet(other));
        let stale = crate::sheet::Sheet::read(crate::sheet::Read::file("agents", Vec::new(), "x"));
        assert!(!h.settle_sheet_pick(late, Some(stale)));
        assert_eq!(
            h.moment.read().unwrap().sheet.as_ref().map(|s| s.page.id()),
            Some("cd"),
            "the sheet that is up now is untouched"
        );
        assert!(h.close_sheet());
        assert_eq!(
            rows(crate::modules::input::ID),
            before,
            "and it is back as it was"
        );
    }

    #[test]
    fn a_tall_pairing_flow_can_reach_its_last_row_in_a_short_terminal() {
        use crate::overlay::Overlay;
        let h = host();
        h.modules
            .add_view(Arc::new(Mounted::<crate::modules::flow::FlowView>::new()))
            .unwrap();
        let wizard = crate::wizard::Wizard::new(
            "pair",
            "Pair",
            vec![
                crate::wizard::StepDef::new("pair", "Phone", crate::wizard::StepKind::Note)
                    .saying((0..60).map(|n| format!("pair row {n}")).collect()),
            ],
            Box::new(|_| {}),
            "/done",
        );
        h.overlays.open(wizard.clone(), Box::new(|_| {}));
        let first = h.compose((80, 20));
        let hint = first.part("flow").unwrap().lines.last().unwrap().plain();
        assert!(!hint.is_empty());
        wizard.scroll(1000);
        let last = h.compose((80, 20));
        let lines = &last.part("flow").unwrap().lines;
        assert!(lines.iter().any(|l| l.plain().contains("pair row 59")));
        assert_eq!(lines.last().unwrap().plain(), hint);
        h.compose((80, 80));
        assert_eq!(wizard.scroll_offset(), 0);
    }

    /// A flow (the onboarding or pairing wizard) is drawn at the foot of the
    /// screen like the other working panels — where the composer was, with the
    /// status line gone — and not in a framed box over the conversation.
    #[test]
    fn a_wizard_is_drawn_at_the_foot_where_the_composer_was() {
        let h = host();
        h.modules
            .add_view(Arc::new(Mounted::<crate::modules::flow::FlowView>::new()))
            .unwrap();
        let wizard = crate::wizard::Wizard::new(
            "setup",
            "first-run",
            vec![crate::wizard::StepDef::new(
                "lang",
                "pick a language",
                crate::wizard::StepKind::Note,
            )
            .saying(vec!["one line of body".into()])],
            Box::new(|_| {}),
            "/done",
        );
        h.overlays.open(wizard, Box::new(|_| {}));

        let frame = h.compose((60, 30));
        let part = frame
            .part(crate::modules::flow::ID)
            .expect("the flow is drawn as a panel");
        let drawn: Vec<String> = part.lines.iter().map(|l| l.plain()).collect();
        assert!(drawn.iter().any(|l| l.contains("first-run")), "{drawn:?}");
        assert!(
            drawn.iter().any(|l| l.contains("one line of body")),
            "{drawn:?}"
        );
        assert!(
            frame.part("setup").is_none(),
            "no box over the conversation"
        );
        let m = h.moment.read().unwrap().clone();
        let mut shown = m.clone();
        shown.flow = Some(crate::overlay::Shown::default());
        assert!(displaces_composer(&shown) && panel_is_up(&shown));
        assert!(
            frame.cursor.is_none(),
            "no caret in a field that is not there"
        );
    }

    /// `/mcp login <server>` puts the MCP panel up on that server's page,
    /// waiting for it — whether the panel was down or up on another page —
    /// so the page that arrives is the one that is drawn.
    #[test]
    fn the_mcp_panel_can_be_put_up_on_one_servers_page() {
        let h = host_with_mcp();
        assert!(h.open_mcp_on("github"), "raised from down");
        let on = |h: &Host| {
            let m = h.moment.read().unwrap();
            let panel = m.mcp_panel.as_ref().expect("up");
            (panel.level, panel.detail_for.clone())
        };
        assert_eq!(on(&h), (crate::mcp::Level::Detail, Some("github".into())));
        assert!(h.open_mcp_on("figma"), "moved while up");
        assert_eq!(on(&h), (crate::mcp::Level::Detail, Some("figma".into())));
        assert!(h.mcp_open(), "and still up, not toggled away");
        // With nothing to draw it with, it is refused, not faked.
        assert!(!host().open_mcp_on("github"));
    }

    /// A list that lands after a server's page does not blank it: the page the
    /// panel stands on stays, whichever of the two reads came back last.
    #[test]
    fn a_list_landing_after_the_page_keeps_the_page() {
        let h = host_with_mcp();
        assert!(h.open_mcp_on("github"));
        let detail = crate::mcp::McpDetail {
            name: "github".into(),
            state: crate::mcp::McpState::Connected,
            source: "global".into(),
            transport: crate::mcp::Transport::Http {
                url: "https://example.test/mcp".into(),
            },
            auth: crate::mcp::Auth::None,
            tool_count: 1,
            config_path: None,
        };
        assert!(h.mcp_detail(detail.clone()));
        h.show_mcp(crate::mcp::McpView::new(Vec::new()));
        let m = h.moment.read().unwrap();
        assert_eq!(m.mcp.detail_for(Some("github")), Some(&detail));
    }

    /// Every panel a person works in takes the status line's row while it is
    /// up and gives it back when it closes — `/model` and `/provider` open the
    /// providers panel, and the line under it read as one more row of it.
    #[test]
    fn a_panel_takes_the_status_line_away_and_gives_it_back() {
        let h = host();
        let rows = || {
            let mods = h.modules.clone();
            let m = h.moment.read().unwrap().clone();
            crate::host::asked_height(&mods, crate::modules::status::ID, &m, 60)
        };
        let before = rows();
        assert_eq!(before, 1, "the status line has its row");

        let panels: [(&str, fn(&mut Moment, bool)); 9] = [
            ("settings", |m, up| {
                m.settings_panel = up.then(crate::settings::Panel::default)
            }),
            ("providers", |m, up| {
                m.providers_panel = up.then(crate::providers::Panel::new)
            }),
            ("plugins", |m, up| {
                m.plugins_panel = up.then(crate::plugins::Panel::default)
            }),
            ("tools", |m, up| {
                m.tools_panel = up.then(crate::tools::Panel::default)
            }),
            ("rewind", |m, up| {
                m.rewind_panel = up.then(crate::rewind::Panel::default)
            }),
            ("mcp", |m, up| {
                m.mcp_panel = up.then(crate::mcp::Panel::default)
            }),
            ("resume", |m, up| {
                m.resume_panel = up.then(crate::resume::Panel::default)
            }),
            ("bg", |m, up| {
                m.bg_panel = up.then(|| crate::bg::Panel::new(None))
            }),
            ("sheet", |m, up| {
                m.sheet = up.then(|| {
                    crate::sheet::Sheet::list(crate::sheet::List::new("agents", "", Vec::new()))
                })
            }),
        ];
        for (name, set) in panels {
            set(&mut h.moment.write().unwrap(), true);
            assert_eq!(rows(), 0, "the {name} panel left the status line up");
            set(&mut h.moment.write().unwrap(), false);
            assert_eq!(rows(), before, "closing the {name} panel lost the line");
        }
    }

    /// `/usage` lands on the Usage page: opening the panel if it is down, and
    /// moving it there — not closing it — if it is up on another page.
    #[test]
    fn usage_opens_the_settings_panel_on_its_usage_page() {
        use crate::settings::Tab;
        let h = host();
        let tab = || {
            h.moment
                .read()
                .unwrap()
                .settings_panel
                .as_ref()
                .map(|panel| panel.tab)
        };
        h.open_settings_on(Tab::Usage);
        assert_eq!(tab(), Some(Tab::Usage), "opened, on the page");

        h.show_settings_tab(Tab::Config);
        h.open_settings_on(Tab::Usage);
        assert_eq!(tab(), Some(Tab::Usage), "moved there, not put away");
    }

    #[test]
    fn the_settings_panel_takes_the_composers_rows_and_hands_them_back() {
        let h = host();
        let size = (60u16, 30u16);
        let w = size.0;

        let before = {
            let mods = h.modules.clone();
            let m = h.moment.read().unwrap().clone();
            crate::host::asked_height(&mods, crate::modules::input::ID, &m, w)
        };
        assert!(before > 0, "the field has rows to give");

        assert!(!h.settings_open(), "nothing is up to begin with");
        assert!(h.toggle_settings(), "and it opens");
        assert!(h.settings_open());

        let displaced = {
            let mods = h.modules.clone();
            let m = h.moment.read().unwrap().clone();
            crate::host::asked_height(&mods, crate::modules::input::ID, &m, w)
        };
        assert_eq!(displaced, 0, "the composer stood aside");
        assert!(
            displaces_composer(&h.moment.read().unwrap()),
            "and the arbitration agrees that something stands there"
        );

        // The tip row goes with it: the composer is a whole, and a blank row
        // left above a panel is the shadow of a box that is not there.
        let tip = {
            let mods = h.modules.clone();
            let m = h.moment.read().unwrap().clone();
            crate::host::asked_height(&mods, crate::modules::tip::ID, &m, w)
        };
        assert_eq!(tip, 0, "the reserved row went too");

        assert!(h.close_settings(), "put it away");
        let after = {
            let mods = h.modules.clone();
            let m = h.moment.read().unwrap().clone();
            crate::host::asked_height(&mods, crate::modules::input::ID, &m, w)
        };
        assert_eq!(after, before, "and the field is exactly as it was");
        assert!(!displaces_composer(&h.moment.read().unwrap()));
    }

    /// A password is asked on the composer's line, so nothing may take the line
    /// away while one is being asked — not even the two panels that otherwise
    /// stand there.
    ///
    /// The case is real rather than theoretical: two tools run in one batch, one
    /// asks for approval and the other hits a `sudo`. If the question kept the
    /// composer's rows the prompt would be off the screen while the keys still
    /// went to it — a person typing a password into nothing, with both the turn
    /// and the `sudo` waiting on them.
    #[tokio::test]
    async fn a_password_keeps_the_line_a_question_would_have_taken() {
        let h = host();
        h.modules
            .add_view(Arc::new(Mounted::<crate::modules::ask::Ask>::new()))
            .unwrap();
        let w = 60u16;
        let rows = |h: &Host| {
            let mods = h.modules.clone();
            let m = h.moment.read().unwrap().clone();
            crate::host::asked_height(&mods, crate::modules::input::ID, &m, w)
        };
        let before = rows(&h);
        assert!(before > 0, "the field has rows to give");

        h.asks.push(atomcode_harness::seams::Question::plain(
            "Allow?",
            &["yes", "no"],
        ));
        assert!(h.sync_asking());
        assert_eq!(rows(&h), 0, "the question stands where the composer does");

        let (reply, answered) = tokio::sync::oneshot::channel();
        h.ask_secret("[sudo] password for lichao:", reply);
        assert_eq!(rows(&h), before, "and gives the line back for the password");
        assert!(!displaces_composer(&h.moment.read().unwrap()));
        assert!(h.secret_waiting(), "which is where the keys are going");

        // Answered, the field is the question's business again.
        assert!(!h.secret_key(crate::surface::KeyPress::ch('p')));
        assert!(h.secret_key(crate::surface::KeyPress::plain(crate::surface::Key::Enter)));
        assert_eq!(answered.await.unwrap().as_deref(), Some("p"));
        assert_eq!(rows(&h), 0, "the question has the line back");
    }

    /// Shutdown refuses a password still being asked for, and says so through
    /// the same channel `sudo` is blocked on. Fail-closed: a refusal is `None`,
    /// never a blank password.
    #[tokio::test]
    async fn a_screen_going_away_refuses_the_password_it_was_asked_for() {
        let h = host();
        let (reply, answered) = tokio::sync::oneshot::channel();
        h.ask_secret("password:", reply);
        assert!(h.moment.read().unwrap().secret.is_some(), "on screen");
        h.refuse_secret();
        assert_eq!(answered.await.unwrap(), None);
        assert!(h.moment.read().unwrap().secret.is_none(), "and off it");
    }

    /// Opening the panel twice does not throw away what was typed in it.
    ///
    /// A toggle that rebuilt the panel each time would clear a search the person
    /// is in the middle of — `/config` typed twice being an easy accident, since
    /// the second one is what a person does when they are not sure it worked.
    #[test]
    fn asking_for_the_panel_again_does_not_clear_what_is_in_it() {
        let h = host();
        assert!(h.toggle_settings());
        {
            let mut m = h.moment.write().unwrap();
            let panel = m.settings_panel.as_mut().unwrap();
            panel.type_into_search('主');
        }
        assert!(h.settings_open());

        // The second `/config` closes it — a toggle is a toggle.
        assert!(h.toggle_settings());
        assert!(!h.settings_open(), "the second ask puts it away");
    }

    /// Closing the panel is what Escape does, and it changes nothing else.
    #[test]
    fn closing_the_panel_leaves_no_trace_in_the_composer() {
        let h = host();
        {
            let mut m = h.moment.write().unwrap();
            m.input = "half a sentence".into();
            m.caret = m.input.len();
        }
        h.toggle_settings();
        assert!(h.settings_open());

        let (changed, set) =
            h.settings_key(crate::surface::KeyPress::plain(crate::surface::Key::Esc));
        assert!(changed, "a key that closed it is a change to the screen");
        assert!(set.is_none(), "and not a setting to write");
        assert!(!h.settings_open(), "it is down");
        assert_eq!(
            h.moment.read().unwrap().input,
            "half a sentence",
            "standing aside is not clearing — the draft is where it was"
        );
    }

    /// A host with the settings panel mounted, and two settings in it.
    fn host_with_settings() -> Host {
        use crate::settings::{Applies, SettingKind, SettingRow, SettingsView};

        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(
            Mounted::<crate::modules::settings::Settings>::new(),
        ))
        .unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        let h = Host::new(mods, default_layout());
        {
            let row = |id: &str, label: &str, value: &str| SettingRow {
                id: id.into(),
                label: label.into(),
                value: value.into(),
                kind: SettingKind::Boolean,
                applies: Applies::Reload,
            };
            h.moment.write().unwrap().settings = SettingsView::new(vec![
                row("a.first", "第一", "true"),
                row("b.second", "第二", "true"),
            ]);
        }
        h
    }

    #[test]
    fn settings_follows_the_transcript_and_fits_the_current_page() {
        use crate::settings::Tab;

        let h = host_with_settings();
        h.absorb(&SessionEvent::UserMessage {
            turn: 1,
            text: "Just one prompt".into(),
            images: Vec::new(),
        });
        h.open_settings_on(Tab::Status);
        let id = crate::modules::settings::ID;
        let large = h.compose((100, 60));
        let status = large.part(id).expect("status panel");
        let transcript = large.part("stream").unwrap();
        assert!(transcript
            .lines
            .iter()
            .any(|line| line.plain().contains("Just one prompt")));
        assert_eq!(status.rect.y, transcript.rect.bottom());
        assert_eq!(status.rect.y as usize, transcript.lines.len());
        assert!(status.rect.y > 0);
        assert_eq!(usize::from(status.rect.h), status.lines.len());
        assert!(status.rect.bottom() < 60);
        {
            let moment = h.moment.read().unwrap().clone();
            assert_eq!(h.scroll_limit((100, 60), &moment), 0);
            assert_eq!(
                h.block_view((100, 60), &moment).unwrap().rect,
                transcript.rect
            );
        }

        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(20);
        h.show_settings_tab(Tab::Config);
        let config = h.compose((100, 60));
        assert_eq!(config.part(id).unwrap().rect.y, status.rect.y);
        assert!(config
            .part("stream")
            .unwrap()
            .lines
            .iter()
            .any(|line| line.plain().contains("Just one prompt")));

        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(0);
        h.show_settings_tab(Tab::Status);
        let small = h.compose((60, 6));
        let panel = small.part(id).expect("status remains on screen");
        assert_eq!(panel.rect.bottom(), 6);
        assert!(panel.rect.h < status.rect.h);
        assert!(panel.lines[0].plain().contains("Status"));

        h.close_settings();
        assert!(h.compose((100, 60)).part(id).is_none());
    }

    #[test]
    fn settings_shares_a_short_viewport_with_a_question() {
        let settings = crate::modules::settings::ID;
        let ask = crate::modules::ask::ID;
        let heights = [(settings.into(), u16::MAX), (ask.into(), 3)];
        let pane = Host::pane_geometry(Rect::sized(60, 6), 0, &heights);
        assert_eq!(
            pane.tail,
            vec![
                (settings.into(), Rect::new(0, 1, 60, 2)),
                (ask.into(), Rect::new(0, 3, 60, 3)),
            ]
        );
    }

    /// A press on the inner row of tabs shows the page under the pointer, and
    /// a press anywhere else on the panel does not.
    ///
    /// Read off the same layout the frame drew with, which is the rule every
    /// hit test on this panel keeps: the inner row moves with the page's
    /// chrome, so a test that assumed a fixed screen row would answer for
    /// whatever happened to be drawn there instead.
    #[test]
    fn a_press_on_the_inner_tabs_shows_the_page_under_the_pointer() {
        let h = host_with_settings();
        h.toggle_settings();
        {
            let mut m = h.moment.write().expect("moment poisoned");
            m.settings_panel
                .as_mut()
                .expect("a panel")
                .show(crate::settings::Tab::Stats);
        }
        let frame = h.compose((60, 30));
        let part = frame
            .part(crate::modules::settings::ID)
            .expect("the panel is drawn");
        let rect = part.rect;
        let drawn: Vec<String> = part.lines.iter().map(|l| l.plain()).collect();
        let row = drawn
            .iter()
            .position(|line| line.contains("Models"))
            .expect("the inner row is drawn");

        // Every cell of a label answers with that label's page, and the gaps
        // between them answer with nothing.
        let at = drawn[row].find("Models").expect("just found it");
        assert_eq!(
            h.settings_stats_page_at(rect.x + at as u16, rect.y + row as u16),
            Some(crate::settings::StatsPage::Models),
            "the cell under the pointer: {:?}",
            drawn[row]
        );
        assert!(
            h.settings_stats_page_at(rect.x, rect.y + row as u16)
                .is_none(),
            "and the indent before them is not a tab: {:?}",
            drawn[row]
        );
        // A row that is not the inner row is not the inner row, whatever column
        // the pointer is in.
        assert!(
            h.settings_stats_page_at(rect.x + at as u16, rect.y + row as u16 + 1)
                .is_none(),
            "the row below it is content"
        );

        assert!(h.show_stats_page(crate::settings::StatsPage::Models));
        assert_eq!(
            h.moment
                .read()
                .expect("moment poisoned")
                .settings_panel
                .as_ref()
                .expect("a panel")
                .stats,
            crate::settings::StatsPage::Models
        );
    }

    /// The wheel over a page that is read scrolls that page, and the wheel
    /// anywhere else is still the conversation's.
    ///
    /// Both halves matter. The panel's read-only pages can be longer than it
    /// is, so a wheel over one that scrolled the transcript *behind* it would
    /// be a wheel that does nothing a person can see — and a panel that
    /// answered every wheel event while it happened to be open would take the
    /// wheel away from the transcript it does not even cover.
    #[test]
    fn the_wheel_over_a_read_page_scrolls_it_and_elsewhere_does_not() {
        let h = host_with_settings();
        h.toggle_settings();
        {
            let mut m = h.moment.write().expect("moment poisoned");
            let panel = m.settings_panel.as_mut().expect("a panel");
            panel.show(crate::settings::Tab::Usage);
        }
        let frame = h.compose((60, 30));
        let rect = frame
            .part(crate::modules::settings::ID)
            .expect("the panel is drawn")
            .rect;

        assert!(
            h.settings_wheel(rect.x + 1, rect.y + 1, 3),
            "over the panel, the wheel is the panel's"
        );
        let after = h
            .moment
            .read()
            .expect("moment poisoned")
            .settings_panel
            .as_ref()
            .expect("a panel")
            .scroll;
        assert_eq!(after, 3, "and it moved the page");

        // The transcript above and the blank rows below both sit outside the panel.
        for y in [rect.y - 1, rect.bottom()] {
            assert!(!h.settings_wheel(rect.x + 1, y, 3));
        }

        // On Config the wheel moves the selection, which the viewport follows.
        {
            let mut m = h.moment.write().expect("moment poisoned");
            let panel = m.settings_panel.as_mut().expect("a panel");
            panel.show(crate::settings::Tab::Config);
        }
        assert!(
            h.settings_wheel(rect.x + 1, rect.y + 1, 3),
            "the configuration list consumes the wheel too"
        );
    }

    /// A click reads the row the frame drew: the pointed row is the one the
    /// pointer is over, and pressing takes it.
    ///
    /// The property is the question panel's, checked the same way: the row a
    /// press lands on is decided by the rect the panel was **drawn** in, so a
    /// click and the highlight cannot come from two arrangements of one list.
    #[test]
    fn a_click_on_a_setting_reads_the_row_the_frame_drew() {
        let h = host_with_settings();
        let size = (60u16, 30u16);
        h.toggle_settings();

        let frame = h.compose(size);
        let part = frame
            .part(crate::modules::settings::ID)
            .expect("the panel is drawn");
        let rect = part.rect;
        let drawn: Vec<String> = part.lines.iter().map(|l| l.plain()).collect();

        // Every drawn row that holds a setting answers with the index of the
        // setting it draws, and no row holds two.
        let mut seen: Vec<usize> = Vec::new();
        for (row, text) in drawn.iter().enumerate() {
            if let Some(i) = h.settings_row_at(rect.x + 1, rect.y + row as u16) {
                assert!(!seen.contains(&i), "row {row} answers {i}, already seen");
                seen.push(i);
                let wanted = if i == 0 { "第一" } else { "第二" };
                assert!(
                    text.contains(wanted),
                    "row {row} answers setting {i} but draws {text:?}"
                );
            }
        }
        assert_eq!(
            seen.len(),
            2,
            "both settings are reachable by click:\n{}",
            drawn.join("\n")
        );

        // And a press on one arms it.
        let row_of_second = drawn
            .iter()
            .position(|t| t.contains("第二"))
            .expect("the second row is drawn");
        assert_eq!(
            h.settings_row_at(rect.x + 1, rect.y + row_of_second as u16),
            Some(1)
        );
        assert!(h.point_settings_at(1), "the press moved the highlight");
        assert_eq!(
            h.moment
                .read()
                .unwrap()
                .settings_panel
                .as_ref()
                .unwrap()
                .cursor,
            1
        );
    }

    /// Nothing is drawn, nothing is clickable.
    ///
    /// The negative control for the criterion above. The interesting half is the
    /// *stale* rect: closing the panel leaves the last frame's rect in `hits`
    /// until the next `compose`, and a pointer press can arrive in between —
    /// which is exactly why `settings_row_at` asks whether a panel is up before
    /// it asks what row a point is on. Composing after the close would paper
    /// over that (the frame rebuilds `hits`), so this deliberately does not.
    #[test]
    fn a_click_missing_the_panel_hits_nothing() {
        let h = host_with_settings();
        let size = (60u16, 30u16);

        // Never opened: no rect has ever been recorded.
        assert_eq!(h.settings_row_at(1, 1), None);
        assert_eq!(h.settings_row_at(30, 15), None);

        // Opened and drawn: the point now lands on a setting. The row is read
        // off what was drawn rather than assumed from an offset — the panel's
        // own layout decides how many rows the search box takes, and a constant
        // here would be a second copy of that decision.
        h.toggle_settings();
        let frame = h.compose(size);
        let part = frame
            .part(crate::modules::settings::ID)
            .expect("the panel is drawn");
        let rect = part.rect;
        let first = part
            .lines
            .iter()
            .position(|l| l.plain().contains("第一"))
            .expect("the first setting is drawn");
        let on_a_setting = (rect.x + 1, rect.y + first as u16);
        assert!(
            h.settings_row_at(on_a_setting.0, on_a_setting.1).is_some(),
            "the point is on a setting while the panel is up"
        );

        // Closed, and **not composed**: the rect is still in `hits` and the
        // place it was drawn must not answer.
        assert!(h.close_settings());
        assert_eq!(
            h.settings_row_at(on_a_setting.0, on_a_setting.1),
            None,
            "the place it used to be is not a place it is"
        );

        // A compose does clear the rect — the other half of the same story, and
        // the reason the check above cannot be replaced by "compose first".
        assert!(h.compose(size).part(crate::modules::settings::ID).is_none());
        assert_eq!(h.settings_row_at(on_a_setting.0, on_a_setting.1), None);

        // And a point on the panel but not on a setting — the top margin above
        // the search box — is not a row either.
        h.toggle_settings();
        let frame = h.compose(size);
        let rect = frame.part(crate::modules::settings::ID).unwrap().rect;
        assert_eq!(
            h.settings_row_at(rect.x + 1, rect.y),
            None,
            "the top margin holds no setting"
        );
    }

    /// A press switches pages only on the header row.
    ///
    /// The tabs are drawn on the panel's first row and nowhere else, so a press
    /// lower down must not switch pages because the cell happens to line up with
    /// a tab's column. Checked at the column that *does* hold a tab, one row
    /// down — the point of the criterion is that the row is the answer, not the
    /// column.
    #[test]
    fn a_press_switches_pages_only_on_the_header_row() {
        let h = host_with_settings();
        let size = (60u16, 30u16);
        h.toggle_settings();
        let frame = h.compose(size);
        let part = frame
            .part(crate::modules::settings::ID)
            .expect("the panel is drawn");
        let rect = part.rect;

        // A column that holds a tab: found from the drawn row, so the test does
        // not carry its own copy of where the tabs are.
        let header = part.lines.first().expect("the header is drawn").plain();
        let col = header.find("Config").expect("the Config tab is on the row") + 1;

        assert_eq!(
            h.settings_tab_at(rect.x + col as u16, rect.y),
            Some(crate::settings::Tab::Config),
            "on the header row it is that tab"
        );

        // Every other row of the panel: the same column, and it is not a tab.
        for row in 1..part.lines.len().min(6) {
            assert_eq!(
                h.settings_tab_at(rect.x + col as u16, rect.y + row as u16),
                None,
                "row {row} of the panel is not the tab row"
            );
        }

        // And off the panel entirely — below it — is not either.
        assert_eq!(
            h.settings_tab_at(rect.x + col as u16, rect.y + rect.h),
            None,
            "below the panel is not the panel"
        );
        assert_eq!(h.settings_tab_at(0, 0), None, "nor is anywhere else");
    }

    /// A press on a tab shows that page, through the same call the keyboard uses.
    #[test]
    fn a_press_on_a_tab_shows_the_page() {
        let h = host_with_settings();
        h.toggle_settings();
        assert_eq!(
            h.moment
                .read()
                .unwrap()
                .settings_panel
                .as_ref()
                .unwrap()
                .tab,
            crate::settings::Tab::Config,
            "it opens on the settings"
        );

        assert!(h.show_settings_tab(crate::settings::Tab::Usage));
        assert_eq!(
            h.moment
                .read()
                .unwrap()
                .settings_panel
                .as_ref()
                .unwrap()
                .tab,
            crate::settings::Tab::Usage
        );
        assert!(
            !h.show_settings_tab(crate::settings::Tab::Usage),
            "and asking for the page that is already showing is not a change"
        );

        // With no panel up there is nothing to show, and it says so rather than
        // opening one behind the caller's back.
        h.close_settings();
        assert!(!h.show_settings_tab(crate::settings::Tab::Stats));
        assert!(!h.settings_open(), "no panel was opened by asking");
    }

    /// A question drawn at the foot of the stream is counted in the scroll.
    ///
    /// The fallback path: with no `tui-panel-ask` row mounted the question is
    /// plain lines below the conversation (`stream_lines`), and a row the painter
    /// draws but `stream_height_in` does not count is a row out of reach at the
    /// bottom of the scroll — the last thing the question has to be is unreachable.
    ///
    /// Checked as a *delta*: the same host, the same size, the only difference
    /// being that a question is waiting. An absolute number here would be a
    /// second copy of the block's height, and it would keep passing if the
    /// question stopped being counted and the fixture changed.
    #[test]
    fn a_question_at_the_foot_of_the_stream_is_counted_in_the_scroll() {
        let h = host();
        let size = (80u16, 24u16);
        let before = h.stream_height(size, &h.moment.read().unwrap().clone());

        // `pub(crate)`, and dropped on purpose: this asks what a *waiting*
        // question does to the geometry, not who is waiting on the answer.
        drop(h.asks.push(atomcode_harness::seams::Question::plain(
            "Allow?",
            &["yes", "no"],
        )));
        h.sync_asking();
        let after = h.stream_height(size, &h.moment.read().unwrap().clone());

        assert!(
            after > before,
            "the question is drawn but not counted: {before} -> {after}, so its rows \
             are out of reach at the bottom of the scroll"
        );

        // And it is reachable: what the scroll can reach plus what the window
        // shows must cover every row there is. Written as `>=` and not `==`: a
        // conversation shorter than its pane has no scroll at all, so the limit
        // saturates at zero and the sum exceeds the content — which is correct,
        // and exactly the case an equality here got wrong.
        let limit = h.scroll_limit(size, &h.moment.read().unwrap().clone());
        let rows = h.stream_rows(size, &h.moment.read().unwrap().clone()) as usize;
        assert!(
            after <= limit + rows,
            "the scroll cannot reach the last row of the question: {after} rows of \
             content, a window of {rows} and a limit of {limit}"
        );
    }

    /// A host whose tail is that module, with enough in the conversation to
    /// scroll back through.
    fn host_with_peek_tail() -> Host {
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<Peek>::new())).unwrap();
        mods.add_view(Arc::new(Mounted::<crate::modules::status::Status>::new()))
            .unwrap();
        Host::new(
            mods,
            Region::split(
                crate::region::Dir::Vertical,
                crate::region::Constraint::Fill,
                Region::stream().with_tail(["peek"]),
                Region::split(
                    crate::region::Dir::Vertical,
                    crate::region::Constraint::Fill,
                    Region::view(crate::modules::input::ID),
                    Region::view(crate::modules::status::ID),
                ),
            ),
        )
    }

    /// A conversation long enough to scroll back from the bottom.
    fn fed_and_scrollable(h: &Host) {
        for i in 0..30 {
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 1,
                round: i,
                text: format!("row {i}"),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
    }

    fn fed() -> Host {
        let h = host();
        for f in conformance::facts() {
            h.absorb(&f);
        }
        h
    }

    /// Every tree this build ships, by name.
    fn shipped_trees() -> Vec<(String, Region)> {
        vec![("default".to_string(), default_layout())]
    }

    #[test]
    fn the_layout_this_build_ships_names_no_module_twice() {
        // `default_layout()` is a tree that never passes through
        // `Layout::apply`, which is where a tail id that is also a leaf gets
        // refused. A shipped tree that named one twice would draw it twice on
        // every frame, and nothing else in the suite would notice — `compose`
        // would simply place it in both regions.
        for (name, tree) in shipped_trees() {
            assert_eq!(
                tree.named_twice(),
                None,
                "the {name} layout names one twice"
            );
        }
    }

    #[test]
    fn every_shipped_tree_rides_the_tail_exactly_once() {
        // The other direction, and the one `named_twice` cannot see: a tree that
        // names a tail module **nowhere** is not naming it twice, so dropping
        // the tail from a shipped tree would leave that arrangement quietly missing
        // its task list while every other check stayed green.
        //
        // "Exactly once" rather than "at least once" because the two faults are
        // guarded in the same breath: too few is this, too many is
        // `named_twice`, and a module named twice is also named once.
        for (name, tree) in shipped_trees() {
            let tail = tree.tail().to_vec();
            for id in TAIL {
                let rides = tail.iter().filter(|t| t == id).count();
                let leaves = tree.modules().iter().filter(|m| m == id).count() - rides;
                assert_eq!(
                    leaves, 0,
                    "`{id}` is a leaf of its own in the {name} layout as well as a tail id"
                );
                assert_eq!(
                    rides, 1,
                    "`{id}` rides the tail {rides} times in the {name} layout — every \
                     shipped tree has to carry `TAIL` exactly once, or that arrangement \
                     silently loses it"
                );
            }
        }
    }

    #[test]
    fn a_short_or_narrow_pane_folds_todos_to_the_current_item_and_remaining_count() {
        let h = host_with_real_todo();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "plan".into(),
                name: "todowrite".into(),
                arguments: serde_json::json!({"todos": [
                    {"content": "done", "status": "completed"},
                    {"content": "next", "status": "pending"},
                    {"content": "working", "status": "in_progress"},
                    {"content": "later", "status": "pending"},
                    {"content": "last", "status": "pending"}
                ]})
                .to_string(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        for size in [(80, 18), (48, 40)] {
            let frame = h.compose(size);
            let todo = frame.part("todo").unwrap();
            assert_eq!(todo.rect.h, 3);
            assert!(todo.lines[1].plain().contains("+3"));
            assert!(todo.lines[2].plain().contains("#3  working"));
            let m = h.moment.read().unwrap().clone();
            assert_eq!(h.stream_height_in(h.stream_room(size, &m), &m).1, 3);
            assert!(h.toggle_todo_at(todo.rect.x, todo.rect.y + 1));
            let opened = h.compose(size);
            let all = opened.part("todo").unwrap();
            assert_eq!(all.rect.h, 7);
            assert!(all.lines[2].plain().contains("#1  done"));
            assert!(all.lines[6].plain().contains("#5  last"));
            assert!(h.toggle_todo_at(all.rect.x, all.rect.y + 1));
        }
        assert_eq!(h.compose((80, 40)).part("todo").unwrap().rect.h, 6);
    }

    #[test]
    fn a_planned_todo_list_scrolls_with_the_conversation() {
        // The point of the whole change, and the one thing an assertion on
        // `part("todo")` cannot tell: a panel that is *placed* is placed whether
        // it is pinned to the foot of the screen or riding the conversation.
        // What says which one it is, is whether scrolling takes it away.
        let h = host_with_real_todo();
        for i in 0..40 {
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 1,
                round: i,
                text: format!("row {i}"),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 40,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "t1".into(),
                name: "todowrite".into(),
                arguments: serde_json::json!({
                    "todos": [ { "content": "only", "status": "in_progress" } ]
                })
                .to_string(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        let size = (80, 24);

        let at_bottom = h.compose(size);
        let todo = at_bottom
            .part("todo")
            .expect("the plan is up while the reader is at the bottom");
        // Inside the conversation's region, and above the frame's first row —
        // where the tail belongs. Which exact row is the tail's business, not
        // this judgement's: what it has to establish is that the plan is part
        // of the scrolling content rather than a band of its own.
        let stream_rect = at_bottom.part("stream").expect("the words").rect;
        assert!(
            todo.rect.y + todo.rect.h <= size.1,
            "the plan runs off the bottom of the screen: {todo:?}"
        );
        assert!(
            todo.rect.y >= stream_rect.y,
            "the plan is above the conversation rather than at its tail"
        );

        // Scrolled far enough back and it is gone — not moved, gone. A pinned
        // panel would still have a rect here.
        let plan_rows = todo.rect.h as usize;
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(plan_rows);
        let scrolled = h.compose(size);
        assert!(
            scrolled.part("todo").is_none(),
            "the plan is still on screen after scrolling past it: it is pinned, \
             not riding the conversation"
        );

        // And what it gave back went to the conversation.
        assert_eq!(
            scrolled.part("stream").expect("the words").rect.h as usize,
            at_bottom.part("stream").expect("the words").rect.h as usize + plan_rows,
            "the rows the tail gave up are the conversation's again"
        );

        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(1);
        let with_todo = h.compose(size);
        assert!(with_todo.part("todo").is_some());
        assert_eq!(
            with_todo.part("jump-to-bottom").unwrap().rect.y,
            scrolled.part("jump-to-bottom").unwrap().rect.y,
            "the badge stays by the input as the todo panel scrolls away"
        );
    }

    /// The shipped default layout, with the task list really mounted.
    ///
    /// `host()` has neither, and a tail judgement written against it is vacuous:
    /// no tail id resolves, the geometry is the identity, and every assertion
    /// passes against machinery that never ran. This is the fixture the tail
    /// checks have to start from.
    #[test]
    fn the_todo_header_toggles_and_its_wheel_is_bounded() {
        let h = host_with_real_todo();
        h.hits.lock().unwrap().todo = Some(Rect::new(2, 3, 60, 8));
        h.hits.lock().unwrap().todo_total = 20;
        assert!(!h.toggle_todo_at(3, 3), "the margin is not the header");
        assert!(h.toggle_todo_at(3, 4));
        assert!(h.moment.read().unwrap().todo_expanded);
        assert!(h.todo_wheel(3, 6, 100));
        assert_eq!(h.moment.read().unwrap().todo_offset, 14);
        assert!(h.todo_wheel(3, 6, -100));
        assert_eq!(h.moment.read().unwrap().todo_offset, 0);
        assert!(h.toggle_todo_at(3, 4));
        assert!(!h.todo_wheel(3, 6, 1));

        h.hits.lock().unwrap().todo = Some(Rect::new(2, 3, 60, 2));
        assert!(h.toggle_todo_at(3, 3), "no margin in two rows");
        assert!(h.todo_wheel(3, 4, 100));
        assert_eq!(h.moment.read().unwrap().todo_offset, 19);
        assert!(h.toggle_todo_at(3, 3));
    }

    /// Folded, the `+N 更多` row (and any item) opens the list; open, a press on
    /// an item is not a fold — only the header folds it.
    #[test]
    fn the_more_row_opens_the_folded_todo_list() {
        let h = host_with_real_todo();
        h.hits.lock().unwrap().todo = Some(Rect::new(2, 3, 60, 6));
        // Margin at 3, header at 4, three items at 5..=7, `+N 更多` at 8.
        assert!(h.toggle_todo_at(3, 8), "the more row opens it");
        assert!(h.moment.read().unwrap().todo_expanded);
        assert!(!h.toggle_todo_at(3, 6), "an item does not fold it");
        assert!(h.moment.read().unwrap().todo_expanded);
        assert!(h.toggle_todo_at(3, 4), "the header does");
        assert!(!h.moment.read().unwrap().todo_expanded);
        assert!(h.toggle_todo_at(3, 6), "folded, an item opens it too");
        assert!(!h.toggle_todo_at(3, 3), "the margin is not the panel");
    }

    fn host_with_real_todo() -> Host {
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<crate::modules::todo::Todo>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        Host::new(mods, default_layout())
    }

    /// The shipped default layout with **everything `TAIL` names** mounted.
    ///
    /// Built from `TAIL` rather than listed by hand: a fixture that named the
    /// modules itself would keep passing after `TAIL` grew, while the thing it
    /// is supposed to exercise stopped being the shipped arrangement.
    fn host_with_the_shipped_tail() -> Host {
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<crate::modules::todo::Todo>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<crate::modules::live::Live>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<crate::modules::tip::Tip>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        Host::new(mods, default_layout())
    }

    /// A step takes a blank row above it when it opens, and that row must not
    /// push the one the person pointed at: with room under it, it stays put.
    #[test]
    fn opening_a_call_leaves_the_row_that_was_clicked_where_it_was() {
        let h = host_with_a_long_call();
        for i in 0..12 {
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 1,
                round: 40 + i,
                text: format!("after {i}"),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
        let size = (80, 24);
        let y = anchor_row(&h.compose(size), "ReadFile(anchor-line)");
        let (id, kind) = h
            .block_at(10, y)
            .expect("the call's header is a fold target");
        let height = || h.stream_height(size, &h.moment.read().unwrap().clone());
        let folded = height();

        h.held_open_while(10, y, id, || h.toggle_block(id, kind));
        let frame = h.compose(size);
        assert!(height() > folded, "the click did not open it");
        assert_eq!(anchor_row(&frame, "ReadFile(anchor-line)"), y, "opened");

        h.held_open_while(10, y, id, || h.toggle_block(id, kind));
        let frame = h.compose(size);
        assert_eq!(height(), folded);
        assert_eq!(
            anchor_row(&frame, "ReadFile(anchor-line)"),
            y,
            "closed again"
        );
    }

    /// At the bottom there is no room under the step, so the view follows what
    /// opened: all of it is on screen, the row that was clicked first.
    #[test]
    fn a_call_opened_at_the_bottom_is_shown_whole() {
        let h = host_with_a_long_call();
        let size = (80, 24);
        let frame = h.compose(size);
        let bottom = frame.part("stream").unwrap().rect.bottom();
        let y = anchor_row(&frame, "ReadFile(anchor-line)");
        assert_eq!(y, bottom - 1, "the call is the last row");
        let (id, kind) = h.block_at(10, y).unwrap();
        h.held_open_while(10, y, id, || h.toggle_block(id, kind));
        let frame = h.compose(size);
        let header = anchor_row(&frame, "ReadFile(anchor-line)");
        let owns = |y: u16| h.block_at(10, y).map(|(at, _)| at) == Some(id);
        assert!((header..bottom).all(owns), "part of it is below the edge");
        assert!(h.moment.read().unwrap().scroll.is_at_bottom());
    }

    #[test]
    fn reasoning_can_be_enabled_before_any_output_and_streams_on_the_first_press() {
        let h = host();
        assert!(h.toggle_reasoning(), "empty view needs an explanation");
        assert_eq!(
            h.presentation.read().unwrap().showing("reasoning"),
            Showing::Open
        );
        for delta in ["LIVE-THOUGHT-ONE", " LIVE-THOUGHT-TWO"] {
            h.absorb(&SessionEvent::AssistantChunk {
                turn: 1,
                round: 1,
                delta: delta.into(),
                reasoning: true,
            });
        }
        let rows = h.compose((90, 24)).rows().join("\n");
        assert!(
            rows.contains("LIVE-THOUGHT-ONE LIVE-THOUGHT-TWO"),
            "live chunks need no final message: {rows}"
        );
        assert!(h.moment.read().unwrap().scroll.is_at_bottom());
        assert!(
            !h.toggle_reasoning(),
            "hiding has no missing-content notice"
        );
        assert!(!h
            .compose((90, 24))
            .rows()
            .join("\n")
            .contains("LIVE-THOUGHT-ONE"));
        assert!(
            !h.toggle_reasoning(),
            "received thinking opens without an empty notice"
        );
        assert!(h
            .compose((90, 24))
            .rows()
            .join("\n")
            .contains("LIVE-THOUGHT-TWO"));
    }

    #[test]
    fn opening_live_reasoning_at_bottom_keeps_following_new_thoughts() {
        let h = host();
        let size = (80, 24);
        h.presentation.write().unwrap().toggle("reasoning");
        let id = h.stream.write().unwrap().writer("model").open(
            crate::block::Coord::new(1, 1),
            Arc::new(crate::content::ModelThought("old thought\n\n".repeat(60))),
        );
        let frame = h.compose(size);
        let rect = frame.part("stream").unwrap().rect;
        let y = (rect.y..rect.bottom())
            .find(|y| h.block_at(2, *y).is_some_and(|(at, _)| at == id))
            .unwrap();
        h.held_open_while(2, y, id, || h.toggle_block(id, "reasoning"));
        assert!(h.moment.read().unwrap().scroll.is_at_bottom());
        h.stream.write().unwrap().writer("model").amend(
            id,
            Arc::new(crate::content::ModelThought(format!(
                "{}LATEST-THOUGHT",
                "old thought\n\n".repeat(80)
            ))),
        );
        assert!(h.compose(size).rows().join("\n").contains("LATEST-THOUGHT"));
        assert!(h.moment.read().unwrap().scroll.is_at_bottom());

        // A person deliberately reading above the bottom stays in reading mode.
        h.toggle_block(id, "reasoning");
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(1);
        h.held_open_while(2, y, id, || h.toggle_block(id, "reasoning"));
        assert!(!h.moment.read().unwrap().scroll.is_at_bottom());
    }

    /// Opened at the bottom, what opened is on the screen.
    ///
    /// The reported case: a picture just sent, its recognition folded to
    /// `● VL 识别图片成功 … 点击展开` right above the composer. The click opened it
    /// — and held the row where it was, so every line it opened landed below
    /// the edge and the only change on screen was `点击展开` going away. Now the
    /// view follows the opening down, as far as the row it starts on can go
    /// without leaving the top.
    #[test]
    fn a_block_opened_at_the_bottom_shows_what_it_opened() {
        let h = host();
        for turn in 1..12u64 {
            h.absorb(&SessionEvent::UserMessage {
                text: format!("问题 {turn}"),
                turn,
                images: Vec::new(),
            });
        }
        let short = "第一行识别\n第二行识别\n第三行识别";
        let long = format!("{short}\n{}", "更多识别\n".repeat(80));
        for (turn, caption) in [(12u64, short.to_string()), (13, long)] {
            let said = crate::i18n::product::t(crate::i18n::product::Msg::VisionRecognised {
                model: "glm5.3-flash",
                text: &caption,
            })
            .into_owned();
            h.absorb(&SessionEvent::UserMessage {
                text: format!("你认可吗？ [Image #1]\n\n{said}"),
                turn,
                images: Vec::new(),
            });
        }

        let size = (80, 24);
        let rows = h.compose(size).rows();
        let y = rows
            .iter()
            .rposition(|r| r.contains("点击展开"))
            .expect("the newest caption is folded on screen") as u16;
        let (id, kind) = h.block_at(2, y).expect("it answers a click");
        assert_eq!(kind, "vl_caption");

        h.held_open_while(2, y, id, || h.toggle_block(id, kind));
        let open = h.compose(size).rows();
        let shown = open.join("\n");
        assert!(
            shown.contains("第一行识别") && shown.contains("第三行识别"),
            "what the click opened is on the screen:\n{shown}"
        );
        assert!(
            shown.contains("VL 识别图片成功"),
            "and the row it opened from has not left the top:\n{shown}"
        );
        let head = open
            .iter()
            .position(|r| r.contains("VL 识别图片成功") && !r.contains("点击展开"))
            .expect("the opened head");
        assert!(
            (head as u16) < y,
            "it moved up to make room, rather than holding at row {y}:\n{shown}"
        );
    }

    #[test]
    fn resize_keeps_the_same_message_in_paged_history() {
        let h = host();
        h.set_history_layout_rows(Some(40));
        for i in 0..60 {
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 1,
                round: i,
                text: format!("MSG{i:02} {}", "abcdef ".repeat(40)),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(90);
        let visible = |size| stream_rows(&h, size).join("\n");
        let wide = (120, 24);
        let narrow = (48, 24);
        let tall = (48, 36);
        let initial = visible(wide);
        let marker = initial
            .split_whitespace()
            .find(|word| word.starts_with("MSG"))
            .unwrap();
        for (from, to) in [(wide, narrow), (narrow, tall), (tall, wide)] {
            h.reanchor_after_resize(from, to);
            let text = visible(to);
            assert!(text.contains(marker), "lost {marker}: {text}");
        }
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos::BOTTOM;
        h.reanchor_after_resize(wide, narrow);
        assert_eq!(h.moment.read().unwrap().scroll.0, 0);
        assert!(visible(narrow).contains("MSG59"));
    }

    /// Thirty turns of a prompt and a reply whose words are numbered, so the top
    /// row says exactly where the reader is.
    fn numbered_conversation(h: &Host) {
        for i in 0..30 {
            h.absorb(&SessionEvent::UserMessage {
                turn: i,
                text: format!("ask {i}"),
                images: Vec::new(),
            });
            h.absorb(&SessionEvent::AssistantMessage {
                turn: i,
                round: 0,
                text: (0..90)
                    .map(|w| format!("w{i:02}x{w:02}"))
                    .collect::<Vec<_>>()
                    .join(" "),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
    }

    /// The numbered words on screen, top to bottom.
    fn numbered_words(h: &Host, size: (u16, u16)) -> Vec<String> {
        stream_rows(h, size)
            .join(" ")
            .split_whitespace()
            .filter(|word| word.starts_with('w') && word.contains('x'))
            .map(str::to_string)
            .collect()
    }

    /// Dragging an edge resizes once per column. The row the prompt header takes
    /// comes and goes on the way, and must not cost the reader a line each time.
    #[test]
    fn dragging_the_edge_there_and_back_returns_to_the_same_line() {
        for back in [15, 64, 85] {
            let h = host();
            numbered_conversation(&h);
            let mut size = (120, 24);
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(back);
            let before = numbered_words(&h, size);
            for width in (60..120).rev().chain(61..=120) {
                let to = (width, 24);
                h.reanchor_after_resize(size, to);
                size = to;
                let _ = stream_rows(&h, size);
            }
            assert_eq!(numbered_words(&h, size), before, "scrolled back {back}");
        }
    }

    /// With no ask panel mounted the question sits at the foot of the pane, and
    /// is not part of what the reader has scrolled past.
    #[test]
    fn resize_keeps_the_reading_line_above_a_question_with_no_panel() {
        for back in [15, 43, 85, 134] {
            let h = host();
            numbered_conversation(&h);
            drop(h.asks.push(atomcode_harness::seams::Question::plain(
                format!("Allow this? {}", "because it matters ".repeat(12)),
                &["yes", "no"],
            )));
            assert!(!h.ask_panel_mounted());
            let (wide, narrow) = ((120, 30), (60, 30));
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(back);
            let before = numbered_words(&h, wide);
            h.reanchor_after_resize(wide, narrow);
            // The place inside a message is an estimate: within a row or two.
            let near = &before[..24];
            let top = numbered_words(&h, narrow)[0].clone();
            assert!(near.contains(&top), "{back}: {top} is not in {near:?}");
        }
    }

    /// The screen row the call's own header is drawn on.
    ///
    /// The header, not its result rows: the header is the row a click folds, so
    /// it is the row that has to stay put.
    fn anchor_row(frame: &Frame, needle: &str) -> u16 {
        let stream = frame.part("stream").expect("the conversation");
        for (i, line) in stream.lines.iter().enumerate() {
            if line.plain().contains(needle) {
                return stream.rect.y + i as u16;
            }
        }
        panic!(
            "no line containing {needle:?} on screen: {:#?}",
            stream.lines.iter().map(|l| l.plain()).collect::<Vec<_>>()
        )
    }

    /// A host whose conversation is short, with one foldable tool call in it.
    ///
    /// Short on purpose: the block that gets folded has to be on screen in the
    /// frame *before* the fold, or there is no row to hold in place and the
    /// judgement is about nothing.
    fn host_with_a_long_call() -> Host {
        let h = host();
        // Enough above it to scroll through: with a conversation that fits the
        // pane there is nowhere to scroll *to*, and the pin would be clamping
        // to a limit of zero — which is a correct answer and a pointless test.
        for i in 0..30 {
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 1,
                round: i,
                text: format!("lead-in {i}"),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 30,
            text: "before the call".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 31,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: serde_json::json!({ "path": "anchor-line" }).to_string(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        // Unfolded, the call draws several rows: the header, then its result.
        // Folding it back to one line is what moves everything below it.
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 31,
            call_id: "c1".into(),
            content: (0..6)
                .map(|n| format!("result row {n}"))
                .collect::<Vec<_>>()
                .join("\n"),
            is_error: false,
            images: Vec::new(),
        });
        h
    }

    #[test]
    fn the_frame_holds_still_while_the_conversation_scrolls() {
        // The line ADR 0020 draws, from the other side: the tail is what moves,
        // and the frame is what must not. `tip` and `input` are the reason that
        // line exists at all — the field is where a hand is already reaching,
        // and a row that pushed it down when a tip arrived would move it out
        // from under that hand (`modules/tip.rs`).
        //
        // Swept across the whole range, including past the end, because the
        // failure this guards is an off-by-one in the pane split rather than a
        // gross error.
        let h = host_with_the_shipped_tail();
        for i in 0..40 {
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 1,
                round: i,
                text: format!("row {i}"),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
        let size = (80, 24);
        let _ = h.compose(size);

        let resting = h.compose(size);
        let frame: Vec<(String, Rect)> =
            ["tip", crate::modules::input::ID, crate::modules::status::ID]
                .iter()
                .map(|id| {
                    (
                        id.to_string(),
                        resting
                            .part(id)
                            .unwrap_or_else(|| panic!("`{id}` is not on screen"))
                            .rect,
                    )
                })
                .collect();

        let limit = h.scroll_limit(size, &h.moment.read().unwrap().clone());
        for scroll in 0..=limit + 5 {
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(scroll);
            let frame_now = h.compose(size);
            for (id, want) in &frame {
                let got = frame_now
                    .part(id)
                    .unwrap_or_else(|| panic!("`{id}` left the screen at scroll {scroll}"))
                    .rect;
                assert_eq!(
                    got, *want,
                    "`{id}` moved at scroll {scroll}: {:?} was {:?}",
                    got, want
                );
            }
        }
    }

    #[test]
    fn the_sum_of_what_there_is_to_read_is_what_gets_drawn() {
        // The property the scroll bound rests on: `stream_height` has to agree
        // with the frame, or the bottom rows of the conversation cannot be
        // scrolled to. Now that the tail is part of the sum, "the frame" means
        // the blocks *and* the tail rows — and the cap has to be the same in
        // both, or the two disagree by whatever was capped away.
        //
        // Swept over scroll positions because the two are computed by different
        // walks: the sum counts rows, the frame decides which ones fit, and an
        // off-by-one shows up at the end of the range rather than the start.
        let h = host_with_the_shipped_tail();
        h.moment.write().unwrap().todo_expanded = true;
        for i in 0..40 {
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 1,
                round: i,
                text: format!("row {i}"),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
        // A plan **taller than the pane**, so the cap is actually in force.
        // A two-item plan would leave it idle and this judgement would pass
        // against a `stream_height` that had no cap at all — which is what the
        // first version of it did.
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 40,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "t1".into(),
                name: "todowrite".into(),
                arguments: serde_json::json!({
                    "todos": (0..40).map(|i| serde_json::json!({
                        "content": format!("item {i}"),
                        "status": if i == 0 { "in_progress" } else { "pending" },
                    })).collect::<Vec<_>>()
                })
                .to_string(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        });

        let size = (80, 24);
        let height = h.stream_height(size, &h.moment.read().unwrap().clone());
        let rows = h.stream_rows(size, &h.moment.read().unwrap().clone());
        let limit = h.scroll_limit(size, &h.moment.read().unwrap().clone());
        assert!(limit > 0, "the fixture has to be scrollable");

        // The cap has to be biting, or this judgement is about a code path the
        // fixture never reaches — which is how its first version passed against
        // a `stream_height` that had no cap at all.
        let uncapped: usize = h
            .tail_heights(Rect::sized(size.0, rows), &h.moment.read().unwrap().clone())
            .iter()
            .map(|(_, h)| *h as usize)
            .sum();
        assert!(
            uncapped > rows as usize,
            "the tail asks for {uncapped} rows of a {rows}-row pane: the cap is idle \
             here, so this judgement cannot see it"
        );

        // At the very bottom the frame draws the last `rows` of what there is:
        // the count and the drawing have to agree about how much that is. If
        // the sum counted rows the frame declined to draw, this is where the
        // difference lands — the tail's own rows would be out of reach.
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(0);
        let scrolled_to_top = {
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
            h.compose(size)
        };
        let drawn = scrolled_to_top
            .parts
            .iter()
            .filter(|p| p.owner == "stream" || TAIL.contains(&p.owner.as_str()))
            .map(|p| p.lines.len())
            .sum::<usize>();
        assert_eq!(
            drawn,
            rows as usize,
            "the frame drew {drawn} rows of a {rows}-row pane, but the sum says there              are {height} rows to read: what is at the top of the scroll would not be              reachable"
        );
    }

    #[test]
    fn the_tail_is_what_scrolls_and_the_frame_is_not() {
        // The line ADR 0020 draws. A module whose rows ride the tail scrolls; a
        // module in the frame has to stay where it is, because the frame holds
        // the field and the field is what a hand is reaching for.
        for (name, tree) in shipped_trees() {
            let tail = tree.tail();
            for frame_module in [
                crate::modules::input::ID,
                crate::modules::tip::ID,
                crate::modules::status::ID,
            ] {
                assert!(
                    !tail.contains(&frame_module.to_string()),
                    "`{frame_module}` must not scroll, and the {name} layout puts it in the tail"
                );
            }
            for riding in tail {
                assert!(
                    TAIL.contains(&riding.as_str()),
                    "`{riding}` rides the tail of the {name} layout but is not declared in TAIL"
                );
            }
        }
    }

    /// Content that counts how many times it was asked to render.
    ///
    /// The claim under test is about a cost, and a cost needs an instrument:
    /// nothing else about a frame can tell a block that was rendered from one
    /// that was skipped in arithmetic.
    #[derive(Debug)]
    struct Counted {
        lines: Vec<String>,
        asked: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::block::Content for Counted {
        fn kind(&self) -> &'static str {
            "assistant"
        }
        fn content_hash(&self) -> crate::block::ContentHash {
            crate::block::hash_of(&self.lines.iter().map(|l| l.as_str()).collect::<Vec<_>>())
        }
        fn lines(&self, _ctx: &crate::block::RenderCtx) -> Vec<crate::frame::Line> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.lines
                .iter()
                .map(|l| crate::frame::Line::raw(l.as_str()))
                .collect()
        }
    }

    /// A host holding `blocks` settled prose blocks, plus the counter they
    /// report to. Three rows each, so the arithmetic in the test is easy to
    /// follow against a twenty-row screen.
    fn counted(blocks: usize) -> (Host, Arc<std::sync::atomic::AtomicUsize>) {
        let h = host();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut s = h.stream.write().unwrap();
        let mut w = s.writer("bench");
        for i in 0..blocks {
            w.emit(
                crate::block::Coord::default(),
                Arc::new(Counted {
                    lines: vec![
                        format!("paragraph {i}"),
                        "second row".to_string(),
                        "third row".to_string(),
                    ],
                    asked: asked.clone(),
                }),
            );
        }
        // `drop(s)` is load-bearing and `drop(w)` was not: `RwLockWriteGuard` has
        // a `Drop`, so its borrow of the stream lasts to the end of the scope and
        // `h` could not be moved without it; `StreamWriter` has none, so its
        // borrow already ended at its last use above.
        drop(s);
        (h, asked)
    }

    #[test]
    fn the_first_frame_paints_the_rows_just_measured_even_after_a_long_history() {
        let (h, asked) = counted(350);
        let size = (80, 20);
        let first = stream_rows(&h, size);
        assert!(first.iter().any(|row| row.contains("paragraph 349")));
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 350);
        assert_eq!(stream_rows(&h, size), first);
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 350);
    }

    #[test]
    fn scrolling_back_renders_the_screen_and_not_the_session() {
        // 「翻上去特别卡」. The painter walks newest-first and skips `scroll` rows
        // to reach the viewport, so reaching it used to mean rendering every
        // block newer than the reader — the whole session, per frame. A settled
        // block knows its row count, so what is above the fold is now skipped in
        // arithmetic.
        //
        // The bar is that one screenful costs the same in a long session as in a
        // short one. A bound alone would pass for a cost that grows slowly.
        let cost_of_one_scrolled_frame = |blocks: usize| -> usize {
            let (h, asked) = counted(blocks);
            let size = (80, 20);
            let limit = h.scroll_limit(size, &h.moment.read().unwrap().clone());
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
            // Warm: the first paint after a jump to a new position measures what
            // it shows. Measure the steady state, which is what a wheel costs.
            let _ = h.compose(size);
            asked.store(0, std::sync::atomic::Ordering::SeqCst);
            let _ = h.compose(size);
            asked.load(std::sync::atomic::Ordering::SeqCst)
        };

        let short = cost_of_one_scrolled_frame(60);
        let long = cost_of_one_scrolled_frame(240);
        assert!(
            short <= 20 && long <= 20,
            "one screenful of a scrolled frame rendered {short} (60 blocks) and \
             {long} (240 blocks) blocks; the screen holds at most twenty rows"
        );
        assert_eq!(
            short, long,
            "a four-times-longer session made one scrolled frame cost more: what \
             is above the fold is still being rendered"
        );
    }

    #[test]
    fn a_pinned_live_tail_reuses_both_the_groups_and_the_row_sum() {
        let (h, _) = counted(1_500);
        let chunk = |delta: &str| SessionEvent::AssistantChunk {
            turn: 1,
            round: 1,
            reasoning: false,
            delta: delta.into(),
        };
        h.absorb(&chunk("first"));
        let size = (80, 20);
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(50);
        let held = stream_rows(&h, size);
        let counts = || {
            let idx = h.row_index.lock().unwrap();
            (
                idx.measurements,
                idx.grouped_slots,
                idx.summed_slots,
                idx.total,
            )
        };
        let (measured, grouped, summed, total) = counts();
        for _ in 0..4 {
            h.stream_height(size, &h.moment.read().unwrap().clone());
            assert_eq!(stream_rows(&h, size), held);
        }
        assert_eq!(counts(), (measured, grouped, summed, total));

        // Pinning asks for the height before and after the amendment and
        // may also ask for a scroll limit. Only the amendment costs a row.
        h.absorb(&chunk("\n\nsecond"));
        assert_eq!(stream_rows(&h, size), held);
        let (m, g, s, grown) = counts();
        assert_eq!((m - measured, g - grouped, s - summed), (1, 1, 1));
        assert!(grown > total);
        assert_eq!(h.moment.read().unwrap().scroll.0, 50 + grown - total);
        h.forget_row_index();
        assert_eq!(stream_rows(&h, size), held);
        assert_eq!(counts().3, grown);
    }

    #[test]
    fn a_paged_index_extends_and_repairs_only_the_affected_tool_run() {
        use crate::moment::Activity::{Idle, Working};
        let (h, _) = counted(600);
        // Two different steps: the same one done over is a row of its own kind.
        let emit = |file: &str| {
            let args = format!(r#"{{"file_path":"{file}"}}"#);
            let call = crate::content::ToolCallBlock::pending("c1", "read_file", &args)
                .with(crate::content::Outcome::Ok("ok".into()));
            h.stream
                .write()
                .unwrap()
                .writer("bench")
                .emit(crate::block::Coord::default(), Arc::new(call));
            let last = h.stream.read().unwrap().slots().last().unwrap().block().id;
            h.presentation.write().unwrap().fold_by_default(last);
        };
        let block = |kind: &'static str| {
            Arc::new(Kinded {
                kind,
                lines: vec!["row".into()],
            })
        };
        emit("a.rs");
        let middle = h
            .stream
            .write()
            .unwrap()
            .writer("bench")
            .open(crate::block::Coord::default(), block("reasoning"));
        emit("b.rs");
        let last = h.stream.read().unwrap().slots().last().unwrap().block().id;
        let inspect = |budget, activity| {
            let stream = h.stream.read().unwrap();
            let pres = h.presentation.read().unwrap();
            let idx = h.row_index_window(
                &crate::block::RenderCtx::bare(80),
                &stream,
                &pres,
                activity,
                budget,
                true,
            );
            // Independently charge every seam in the painter's reverse order,
            // including the hidden slot and the entire not-yet-loaded prefix.
            let mut below = None;
            let mut total = 0;
            for (i, row) in idx.rows.iter().enumerate().rev() {
                if let Some(row) = row.filter(|r| r.rows > 0) {
                    total += row.rows + usize::from(row.blank_below(below));
                    below = Some(row);
                }
                assert_eq!(idx.skip_from(i), total, "boundary {i}");
            }
            assert_eq!(idx.total, total);
            let lid = idx
                .rows
                .iter()
                .flatten()
                .find_map(|r| r.lid.map(|lid| (lid.count, lid.open)));
            (idx.loaded_start, idx.measurements, idx.grouped_slots, lid)
        };
        let (start, measured, grouped, lid) = inspect(12, Idle);
        assert!(start > 0);
        assert_eq!(lid, Some((2, false)));
        let (older, expanded, visits, _) = inspect(80, Idle);
        assert!(older < start && older > 0);
        assert_eq!(expanded - measured, start - older);
        assert_eq!(visits, grouped, "extending history must reuse its groups");

        h.toggle_block(last, STEPS_ROW);
        let (_, opened, visits, lid) = inspect(80, Idle);
        assert!(opened - expanded <= 3 && visits - grouped <= 3);
        assert_eq!(lid, Some((2, true)));
        h.toggle_block(last, STEPS_ROW);
        assert_eq!(inspect(80, Idle).3, Some((2, false)));
        // While they are being done, both are listed and there is no row.
        assert_eq!(inspect(80, Working).3, None);

        // Splitting a run and changing the activity in one read must
        // refresh both sides, even though neither call changed its content.
        assert!(h
            .stream
            .write()
            .unwrap()
            .writer("bench")
            .amend(middle, block("assistant")));
        assert_eq!(inspect(80, Working).3, None);
        assert!(h
            .stream
            .write()
            .unwrap()
            .writer("bench")
            .amend(middle, block("assistant")));
        assert_eq!(inspect(80, Idle).3, None);
        assert!(h
            .stream
            .write()
            .unwrap()
            .writer("bench")
            .amend(middle, block("reasoning")));
        assert_eq!(inspect(80, Working).3, None);
        let tail = h
            .stream
            .write()
            .unwrap()
            .writer("bench")
            .open(crate::block::Coord::default(), block("assistant"));
        assert_eq!(inspect(80, Working).3, Some((2, false)));
        assert!(h
            .stream
            .write()
            .unwrap()
            .writer("bench")
            .amend(tail, block("assistant")));
        assert_eq!(inspect(80, Idle).3, Some((2, false)));
        assert_eq!(inspect(usize::MAX, Working).0, 0);
    }

    #[test]
    fn selection_retains_history_measurements_and_rebuilds_after_reflow() {
        let (h, asked) = counted(1_500);
        let live = h.stream.write().unwrap().writer("selection-probe").open(
            crate::block::Coord::default(),
            Arc::new(Counted {
                lines: vec!["tail".into()],
                asked: asked.clone(),
            }),
        );
        h.set_history_layout_rows(Some(40));
        let size = (80, 24);
        h.compose(size);
        let mut moment = h.moment.read().unwrap().clone();
        let view = h.selection_view(size, &moment).unwrap();
        moment.stream_selection = Some(crate::moment::StreamSelection::at(0, view.top()));
        *h.moment.write().unwrap() = moment;
        h.compose(size);
        let before = h.row_index.lock().unwrap().measurements;
        h.open_selection_menu(
            (2, 4),
            vec![crate::menu::Item::new("copy-selected", "Copy")],
        );
        let timer = std::time::Instant::now();
        for _ in 0..10 {
            h.compose(size);
        }
        println!(
            "selected menu, 1500 history blocks: {:.3} ms/frame ({})",
            timer.elapsed().as_secs_f64() * 100.,
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
        );
        let after_idle = h.row_index.lock().unwrap().measurements;
        assert!(
            after_idle - before <= 60,
            "unchanged history was remeasured: {}",
            after_idle - before
        );
        h.stream.write().unwrap().writer("selection-probe").amend(
            live,
            Arc::new(Counted {
                lines: (0..12).map(|i| format!("tail {i}")).collect(),
                asked,
            }),
        );
        h.compose(size);
        assert!(
            h.row_index.lock().unwrap().measurements - after_idle <= 6,
            "streaming remeasured the historical prefix"
        );
        h.compose((40, 24));
        let idx = h.row_index.lock().unwrap();
        assert_eq!(
            idx.loaded_start, 0,
            "a reflow must not discard the selected prefix"
        );
        assert!(idx.measurements > before);
    }

    #[test]
    fn history_layout_measures_a_tail_and_scrolls_back_to_the_oldest_block() {
        let (h, asked) = counted(2_000);
        h.set_history_layout_rows(Some(80));
        let size = (80, 20);
        let _ = h.compose(size);
        assert!(
            asked.load(std::sync::atomic::Ordering::SeqCst) < 100,
            "initial layout formatted the whole history"
        );
        assert_eq!(h.stream.read().unwrap().slots().len(), 2_000);
        assert!(
            h.compose(size).part("stream.prompt").is_none(),
            "a history loading notice must not occupy the prompt header"
        );
        let first = h.row_index.lock().unwrap().loaded_start;
        assert!(first > 0);
        // Scroll against the currently known upper boundary. Each step must
        // bring in more history, even when blank seams alter the row count.
        for _ in 0..200 {
            let mut m = h.moment.read().unwrap().clone();
            m.scroll = crate::moment::ScrollPos(h.scroll_limit(size, &m));
            *h.moment.write().unwrap() = m;
            let _ = h.compose(size);
            if h.row_index.lock().unwrap().loaded_start == 0 {
                break;
            }
        }
        assert_eq!(
            h.row_index.lock().unwrap().loaded_start,
            0,
            "progressive history got stuck at the loaded boundary"
        );
        let mut m = h.moment.read().unwrap().clone();
        m.scroll = crate::moment::ScrollPos(h.scroll_limit(size, &m));
        *h.moment.write().unwrap() = m;
        let frame = h.compose(size);
        assert!(
            frame
                .part("stream")
                .unwrap()
                .lines
                .iter()
                .any(|line| line.plain().contains("paragraph 0")),
            "the oldest retained block must remain reachable"
        );
        // Resize at the bottom starts from a bounded tail again.
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos::BOTTOM;
        let _ = h.compose((60, 20));
        assert!(h.row_index.lock().unwrap().loaded_start > 0);
        h.set_history_layout_rows(None);
        let _ = h.compose((60, 20));
        assert_eq!(h.row_index.lock().unwrap().loaded_start, 0);
        h.switch_session();
        assert!(h.stream.read().unwrap().slots().is_empty());
        let _ = h.compose(size);
        assert_eq!(h.row_index.lock().unwrap().total, 0);
    }

    #[test]
    fn bounded_history_keeps_exports_and_selection_coordinates_complete() {
        let (h, _) = counted(200);
        h.set_history_layout_rows(Some(40));
        let _ = h.compose((80, 20));
        let m = h.moment.read().unwrap().clone();
        let before = h.block_view((80, 20), &m).unwrap();
        let selected = h.selection_view((80, 20), &m).unwrap();
        assert_eq!(before.rect, selected.rect);
        assert!(selected.total > before.total);
        assert_eq!(h.row_index.lock().unwrap().loaded_start, 0);
        h.forget_row_index();
        let exported = h
            .transcript_lines(80, &m)
            .iter()
            .map(Line::plain)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(exported.contains("paragraph 0\n"));
        assert!(exported.contains("paragraph 199\n"));
    }

    #[test]
    fn history_layout_stays_bounded_when_resume_arrives_in_batches() {
        let (h, _) = counted(10);
        h.set_history_layout_rows(Some(40));
        let _ = h.compose((80, 20));
        assert_eq!(h.row_index.lock().unwrap().loaded_start, 0);
        for batch in 0..10 {
            {
                let mut stream = h.stream.write().unwrap();
                let mut writer = stream.writer("bench");
                for item in 0..100 {
                    writer.emit(
                        crate::block::Coord::default(),
                        Arc::new(Kinded {
                            kind: "assistant",
                            lines: vec![format!("batch {batch} item {item}")],
                        }),
                    );
                }
            }
            let _ = h.compose((80, 20));
            let idx = h.row_index.lock().unwrap();
            assert!(idx.total < 50, "a replay batch retained the full prefix");
            assert!(idx.loaded_start > 0);
        }
    }

    #[test]
    fn incoming_blocks_keep_the_loaded_prefix_while_reading_older_history() {
        let (h, _) = counted(200);
        h.set_history_layout_rows(Some(40));
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(30);
        let _ = h.compose((80, 20));
        let (start, total) = {
            let idx = h.row_index.lock().unwrap();
            (idx.loaded_start, idx.total)
        };
        {
            let mut stream = h.stream.write().unwrap();
            stream.writer("bench").emit(
                crate::block::Coord::default(),
                Arc::new(Kinded {
                    kind: "assistant",
                    lines: vec!["new incoming block".into()],
                }),
            );
        }
        let _ = h.compose((80, 20));
        let idx = h.row_index.lock().unwrap();
        assert!(
            idx.loaded_start <= start,
            "incoming content retired the reader's prefix"
        );
        assert!(
            idx.total > total,
            "incoming rows must grow the existing coordinate space"
        );
    }

    /// 计时/等价性用的块，kind 可控。
    #[derive(Debug)]
    struct Kinded {
        kind: &'static str,
        lines: Vec<String>,
    }

    impl crate::block::Content for Kinded {
        fn kind(&self) -> &'static str {
            self.kind
        }
        fn content_hash(&self) -> crate::block::ContentHash {
            crate::block::hash_of(&self.lines.iter().map(|l| l.as_str()).collect::<Vec<_>>())
        }
        fn lines(&self, _ctx: &crate::block::RenderCtx) -> Vec<crate::frame::Line> {
            self.lines
                .iter()
                .map(|l| crate::frame::Line::raw(l.as_str()))
                .collect()
        }
    }

    /// **索引必须说出走动说出的话。**
    ///
    /// The row index is only safe to trust because of this test. It replaces a
    /// direct walk that computed, per slot, three things — is it hidden, does a
    /// lid cover it, how many rows does it measure — with a table kept across
    /// frames and re-used whenever it *looks* like nothing changed. "Looks like"
    /// is where a cache earns its reputation: the failure mode is not a wrong
    /// answer for the slot that changed, it is a stale answer for the slots
    /// around it, and it shows up as a scroll that cannot reach the bottom or a
    /// row that stopped being drawn.
    ///
    /// Two comparisons, because they fail differently:
    ///
    /// * **against the walk** — the arithmetic, which catches a `lid_row` that
    ///   drifted from the loop it replaced.
    /// * **against a forced rebuild** — the reuse, which catches an index that
    ///   kept a measurement the stream had since invalidated. This is the one a
    ///   walk comparison alone cannot see, because both sides would be the same
    ///   stale table.
    ///
    /// Driven through every change that can move a row count, because the
    /// revisions are only worth having if the mutations actually reach them:
    /// a streamed chunk, a settle, a kind folded, a kind hidden, one block
    /// folded by hand, and a resize.
    #[test]
    fn the_row_index_says_what_the_walk_says() {
        let h = host();
        let width = 80u16;
        let ctx = crate::block::RenderCtx::bare(width);
        let check = |label: &str| {
            let stream = h.stream.read().unwrap();
            let pres = h.presentation.read().unwrap();
            let slots = stream.slots();
            let walk = h.rows_by_walk(&ctx, slots, &pres);
            let kept = h
                .row_index(&ctx, &stream, &pres, crate::moment::Activity::Working)
                .rows
                .clone();
            h.forget_row_index();
            let fresh = h
                .row_index(&ctx, &stream, &pres, crate::moment::Activity::Working)
                .rows
                .clone();
            assert_eq!(
                kept, walk,
                "{label}: the kept index disagrees with a fresh walk — a reuse \
                 survived something that changed it"
            );
            assert_eq!(
                fresh, walk,
                "{label}: a from-scratch index disagrees with the walk — the \
                 arithmetic drifted from the loop it replaced"
            );
        };

        // A block of each kind the fold table has an opinion about, plus two
        // prose blocks so there is a seam to keep.
        {
            let mut s = h.stream.write().unwrap();
            let mut w = s.writer("bench");
            for (i, kind) in ["assistant", "reasoning", "tool_call", "assistant"]
                .into_iter()
                .enumerate()
            {
                w.emit(
                    crate::block::Coord::default(),
                    Arc::new(Kinded {
                        kind,
                        lines: vec![format!("{kind} {i}"), "second row".into()],
                    }),
                );
            }
        }
        check("initial");

        // A block still arriving: the count for this slot is not cacheable.
        let live = {
            let mut s = h.stream.write().unwrap();
            let mut w = s.writer("bench");
            w.open(
                crate::block::Coord::default(),
                Arc::new(Kinded {
                    kind: "assistant",
                    lines: vec!["growing".into()],
                }),
            )
        };
        check("open");

        // …amended, which is what a streamed chunk does — and which must NOT
        // invalidate the whole table, since it happens per token.
        {
            let mut s = h.stream.write().unwrap();
            let mut w = s.writer("bench");
            let widened: Vec<String> = (0..5).map(|i| format!("grown row {i}")).collect();
            assert!(w.amend(
                live,
                Arc::new(Kinded {
                    kind: "assistant",
                    lines: widened,
                })
            ));
        }
        check("amended");

        {
            let mut s = h.stream.write().unwrap();
            let mut w = s.writer("bench");
            assert!(w.settle(live));
        }
        check("settled");

        // The three presentation routes, each its own revision.
        h.presentation.write().unwrap().toggle("assistant");
        check("kind folded");
        h.presentation.write().unwrap().toggle("reasoning");
        check("kind unfolded");
        h.presentation.write().unwrap().set_block(live, true);
        check("block folded");

        // A different width answers a different question for every slot.
        let stream = h.stream.read().unwrap();
        let pres = h.presentation.read().unwrap();
        let narrow = 40u16;
        let narrow_ctx = crate::block::RenderCtx::bare(narrow);
        let walk = h.rows_by_walk(&narrow_ctx, stream.slots(), &pres);
        let kept = h
            .row_index(
                &narrow_ctx,
                &stream,
                &pres,
                crate::moment::Activity::Working,
            )
            .rows
            .clone();
        assert_eq!(kept, walk, "resize: the index was not re-measured");
    }

    #[test]
    fn zz_measure_after_index() {
        use std::time::Instant;
        let Ok(path) = std::env::var("ATOMCODE_PERF_LOG") else {
            return;
        };
        let h = host();
        use std::io::BufRead;
        for line in std::io::BufReader::new(std::fs::File::open(&path).unwrap()).lines() {
            let Ok(line) = line else { continue };
            if line.trim().is_empty() || line.contains("\"header\"") {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let Some(ev) = rec.get("event") else { continue };
            let Ok(fact) = serde_json::from_value::<SessionEvent>(ev.clone()) else {
                continue;
            };
            h.absorb(&fact);
        }
        let size = (80u16, 24u16);
        let m = h.moment.read().unwrap().clone();
        let t = Instant::now();
        let limit = h.scroll_limit(size, &m);
        let cold = t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        for _ in 0..10 {
            h.scroll_limit(size, &m);
        }
        let warm = t.elapsed().as_secs_f64() * 1000.0 / 10.0;
        println!(
            "\n槽位 {} / scroll_limit 冷 {cold:.3}ms 热 {warm:.3}ms",
            h.stream.read().unwrap().slots().len()
        );
        for (label, scroll) in [("底部", 0usize), ("中部", limit / 2), ("顶部", limit)] {
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(scroll);
            let _ = h.compose(size);
            let t = Instant::now();
            for _ in 0..10 {
                let _ = h.compose(size);
            }
            println!(
                "  compose @{label:<4} {:.3}ms/帧",
                t.elapsed().as_secs_f64() * 1000.0 / 10.0
            );
        }
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
        let t = Instant::now();
        for i in 0..10 {
            let mm = h.moment.read().unwrap().clone();
            let max = h.scroll_limit(size, &mm);
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(max.saturating_sub(i));
            let _ = h.compose(size);
        }
        println!(
            "  一格滚轮 {:.3}ms",
            t.elapsed().as_secs_f64() * 1000.0 / 10.0
        );
    }

    /// 真实日志下的帧成本。`ATOMCODE_PERF_LOG` 不给就跳过，所以它不是门，
    /// 是一把尺子 —— 只在有人要量的时候量。
    #[test]
    fn zz_measure_real_session() {
        use std::time::Instant;
        let Ok(path) = std::env::var("ATOMCODE_PERF_LOG") else {
            return;
        };
        let h = host();
        use std::io::BufRead;
        for line in std::io::BufReader::new(std::fs::File::open(&path).unwrap()).lines() {
            let Ok(line) = line else { continue };
            if line.trim().is_empty() || line.contains("\"header\"") {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let Some(ev) = rec.get("event") else { continue };
            let Ok(fact) = serde_json::from_value::<SessionEvent>(ev.clone()) else {
                continue;
            };
            h.absorb(&fact);
        }
        let size = (80u16, 24u16);
        let m = h.moment.read().unwrap().clone();
        let t = Instant::now();
        let limit = h.scroll_limit(size, &m);
        let cold = t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        for _ in 0..20 {
            h.scroll_limit(size, &m);
        }
        let warm = t.elapsed().as_secs_f64() * 1000.0 / 20.0;
        println!(
            "\n槽位 {} / scroll_limit: 冷 {cold:.3}ms, 热 {warm:.3}ms",
            h.stream.read().unwrap().slots().len()
        );
        for (label, scroll) in [("底部", 0usize), ("中部", limit / 2), ("顶部", limit)] {
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(scroll);
            let _ = h.compose(size);
            let t = Instant::now();
            for _ in 0..20 {
                let _ = h.compose(size);
            }
            println!(
                "  compose @{label:<4} {:.3}ms/帧",
                t.elapsed().as_secs_f64() * 1000.0 / 20.0
            );
        }
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
        let t = Instant::now();
        for i in 0..20 {
            let mm = h.moment.read().unwrap().clone();
            let max = h.scroll_limit(size, &mm);
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(max.saturating_sub(i));
            let _ = h.compose(size);
        }
        println!(
            "  一格滚轮 {:.3}ms",
            t.elapsed().as_secs_f64() * 1000.0 / 20.0
        );
    }

    /// **一把尺子，不是一道闸门。** 给它 `ATOMCODE_PERF_LOG=<真实会话的 jsonl>`
    /// 就把那份会话折进一个 host，量一格滚轮的真实成本；不给就立刻返回。
    ///
    /// 它存在的理由：这份 host 里其他每一条判断都是「画了什么」——而「一帧花了
    /// 多久」在画面上看不出来，同样的行两种做法都画得出来。`COPIED_ROWS` 与
    /// `block::LIVE_RESUMES` 是同一种东西，只是那两个数**调用次数**，这个数
    /// **时间**。
    ///
    /// ## 2026-09-15 的实测（用户报「滚动卡、CPU 99%」）
    ///
    /// 会话 1570 个槽位。**一格滚轮 = `scroll_limit` + `compose`**：
    ///
    /// ```text
    ///              debug    release
    /// 一格滚轮      20.7ms    5.5ms      ← 差 4 倍
    /// compose@顶部  20.4ms    5.3ms      ← 最坏：视口在最旧的内容处
    /// compose@底部   1.0ms    0.2ms
    /// scroll_limit   4.1ms    0.11ms
    /// ```
    ///
    /// **结论：那是构建配置，不是算法。** 用户跑的是 `./target/debug/atui`；
    /// 换 release 即缓解。所以量这里的东西必须说清用哪个构建，否则会把 debug
    /// 的放大倍数当成算法问题。
    ///
    /// 成本随**槽位数**走，不随日志大小走 —— 381774 个事件只折出 1570 个块
    /// （`assistant_chunk` 累积成一块），所以 427MB 的会话和 30MB 的会话在帧
    /// 成本上几乎一样。看日志大小估帧成本会估错一个数量级。
    ///
    /// ## 两处优化，都在树里
    ///
    /// **一、行数索引。** 「两条走动各自把整段会话的每块行数重算一遍」是对的猜
    /// 想。按 `(stream 版本, 呈现版本, 宽度)` 键控的前缀/后缀和，两条走动共读：
    ///
    /// ```text
    ///                接线前     接线后
    /// scroll_limit    2.04ms →  0.12ms    ← 17 倍
    /// compose@顶部     5.33ms →  5.37ms    ← 无差异，它慢在别处
    /// ```
    ///
    /// 收益最大的一处不在滚轮上：`pinned` 在读者往回滚着看历史时**每个 chunk 调
    /// 两次** `stream_height_in`，所以「边跑边回看大段历史」是 4.1ms → 0.24ms
    /// 每 chunk。
    ///
    /// 换来 2 处真回归（隐藏槽位被压成 0、已折叠块拒绝响应点击），都被既有测试
    /// 与棘轮 `the_row_index_says_what_the_walk_says` 抓到并修好。
    ///
    /// **二、`stream_lines` 的二分跳转。** 真正的成本在这里：它从最新一块**倒着
    /// 走到视口**，是 O(槽位)，1570 个槽位时为了一屏 24 行要迭代 1546 次。索引
    /// 里的后缀和（`RowIndex::skip_from`）让边界成了一个 partition point。
    ///
    /// ```text
    ///             索引后    跳转后     降幅
    /// 一格滚轮     5.54ms →  0.273ms   20×   （release）
    /// 一格滚轮    20.7ms  →  0.720ms   29×   （debug）
    /// compose@顶部 5.37ms →  0.144ms   37×
    /// ```
    ///
    /// 跳转必须自己算对两样东西：走动能累积多少（`skipped`）和它手里握着哪一块
    /// 的 kind（`below`）。**第一版在第二样上错了** —— 用前缀和反推，差一个空
    /// 行，视口低一行、最开始那句话被顶出屏幕。现在 `sum_from` 把空行计入
    /// 前一个可见块，使 `total - before[i]` 和倒序走动逐槽相等。棘轮
    /// `the_jump_draws_what_the_walk_draws` 把每个滚动位置都比一遍。
    ///
    /// ## 量这个必须核对对照物本身
    ///
    /// 第一次量「索引有没有用」时，我把「接线前」的备份和「接线后」相比，得出
    /// 「release 下收益为零」并据此撤掉了这份改动 —— 而**那个备份里已经带着接
    /// 线**，等于同一版本跟自己比。教训：性能对照要么干净重建，要么先确认两份
    /// 代码真的不同。
    ///
    /// 另外，**构建必须说清**：同一条路径 debug 比 release 慢约 4 倍，所以
    /// 「20ms 卡顿」在 release 下可能只是 5ms。用户报 CPU 99% 时跑的是
    /// `./target/debug/atui`。
    #[test]
    fn measure_the_frame_cost_of_a_real_session() {
        use std::time::Instant;
        let Ok(path) = std::env::var("ATOMCODE_PERF_LOG") else {
            // The normal case. A ruler nobody picked up says nothing and must
            // not fail — see the doc above for why this is not a gate.
            return;
        };
        let h = host();
        use std::io::BufRead;
        for line in
            std::io::BufReader::new(std::fs::File::open(&path).expect("open the log")).lines()
        {
            let Ok(line) = line else { continue };
            if line.trim().is_empty() || line.contains("\"header\"") {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let Some(ev) = rec.get("event") else { continue };
            let Ok(fact) = serde_json::from_value::<SessionEvent>(ev.clone()) else {
                continue;
            };
            h.absorb(&fact);
        }
        // A fixture that loaded nothing would print a flattering number.
        let slots = h.stream.read().unwrap().slots().len();
        assert!(
            slots > 0,
            "{path} folded into no blocks at all, so every figure below would be \
             the cost of an empty screen"
        );

        let size = (80u16, 24u16);
        let m = h.moment.read().unwrap().clone();
        let t = Instant::now();
        let limit = h.scroll_limit(size, &m);
        let cold = t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        for _ in 0..20 {
            h.scroll_limit(size, &m);
        }
        let warm = t.elapsed().as_secs_f64() * 1000.0 / 20.0;
        println!("\n槽位 {slots} / scroll_limit: 冷 {cold:.3}ms, 热 {warm:.3}ms");

        for (label, scroll) in [("底部", 0usize), ("中部", limit / 2), ("顶部", limit)] {
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(scroll);
            let _ = h.compose(size);
            let t = Instant::now();
            for _ in 0..20 {
                let _ = h.compose(size);
            }
            println!(
                "  compose @{label:<4} {:.3}ms/帧",
                t.elapsed().as_secs_f64() * 1000.0 / 20.0
            );
        }

        // One wheel notch, as the front end actually pays for it: bound the
        // scroll, then paint.
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
        let t = Instant::now();
        for i in 0..20 {
            let mm = h.moment.read().unwrap().clone();
            let max = h.scroll_limit(size, &mm);
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(max.saturating_sub(i));
            let _ = h.compose(size);
        }
        println!(
            "  一格滚轮 {:.3}ms",
            t.elapsed().as_secs_f64() * 1000.0 / 20.0
        );
    }

    /// **切到另一个会话要多久,以及这份时间花在哪。**
    ///
    /// `plugin.rs::look_at` 做的事是 `switch_view()` 加把该会话已知的每条事实
    /// 重新 `absorb_logged` 一遍,然后画一帧。这条标尺把它拆成三段量:`Plugin`
    /// 那侧的两份事实克隆(经 `Client::events` 与 `look_at` 的返回值)、重放、
    /// 重放后第一帧。按日志前缀量是因为只有它能分辨线性与二次。
    ///
    /// 2026-09-23 实测(debug,`~/.atomcode/sessions` 里最大的那份日志,5703 条
    /// 事实 / 2288 个槽位)。**这台机器是共享的,同一份代码两次跑能差一倍**,所以
    /// 数字只当量级看:
    ///
    /// ```text
    ///                            改前        改后
    /// 重放 5703 条事实          84.6ms  →  19.8ms   ← 二次项没了(见下)
    /// 同一份的曲线(事件数翻倍)  2.0 / 8.6 / 27.5 / 84.6
    ///                           → 1.7 / 3.3 / 7.6 / 19.8
    /// 首帧(重建行索引)      53–89ms  →  53–89ms   ← 没动:那一半要留住块
    /// 一份事实深拷贝             2.6ms               ← 两次,不是大头
    /// ```
    ///
    /// 改前「重放」随事件数超线性:4 倍输入涨 10.7 倍(而改后 4 倍输入涨 11.6 倍
    /// 的那次里,首帧占了大头 —— 逐个数字都要和同一次跑里的对照比才有意义)。
    /// 那份超线性来自两个全表扫描:`StreamWriter::settle`(每个 `emit` 都扫一遍,
    /// 而 transcript 每个块都 `emit`)与 `Host::fold_finished_call`(每个工具结果
    /// 扫一遍找它的调用块)。两处都改成了索引,见 `block.rs` 的 `position_of` 与
    /// `host.rs` 的 `call_blocks`;改完这两条曲线都贴着线性。第二处后来连索引一起
    /// 没了:调用一登场就是一行 lid(`Presentation::fold_by_default`),按结果去找
    /// 它的调用块这件事不再存在,`call_blocks` 已删除。
    ///
    /// **首帧没动,而且它是现在的大头。** 重放重建了每一个 `Slot`,于是每个块
    /// 自己的「量过多宽多少行」缓存都是空的,行索引只好把整段会话重渲染一遍
    /// —— 线性,但每块要过一次 markdown。要省掉它就得留住块,也就是按 0023 §3
    /// 「屏幕上每个会话一条流」把整屏按会话缓存下来,是另一件事。
    ///
    /// 这条标尺不是闸门(既有 `measure_the_frame_cost_of_a_real_session` 说了
    /// 为什么):没人喂它日志时它什么都不说,喂了也只打印数字,只断言「读进去的
    /// 不是空的」—— 一份量了个空屏的数字比没有数字更坏。
    #[test]
    fn measure_the_switch_replay_cost() {
        use std::time::Instant;
        let Ok(path) = std::env::var("ATOMCODE_PERF_LOG") else {
            return;
        };
        use std::io::BufRead;
        let mut facts = Vec::new();
        for line in std::io::BufReader::new(std::fs::File::open(&path).expect("open")).lines() {
            let Ok(line) = line else { continue };
            if line.trim().is_empty() || line.contains("\"header\"") {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let (Some(seq), Some(at)) = (rec["seq"].as_u64(), rec["at"].as_u64()) else {
                continue;
            };
            let Some(ev) = rec.get("event") else { continue };
            let Ok(event) = serde_json::from_value::<SessionEvent>(ev.clone()) else {
                continue;
            };
            facts.push(atomcode_harness::session::LoggedEvent { seq, at, event });
        }
        let total = facts.len();
        assert!(total > 0, "{path} carried no facts");
        // The front end's own per-switch cost: `Plugin::look_at` clones the
        // followed session's facts and `mark_undone` clones them again through
        // `Client::events`. Measured because it is the first suspect a person
        // reaches for, and the figure is what rules it out.
        let t = Instant::now();
        let clone = facts.clone();
        println!(
            "  深拷贝 {total} 条事实: {:.1}ms ({} 条)",
            t.elapsed().as_secs_f64() * 1000.0,
            clone.len()
        );
        let h = host();
        let size = (80u16, 24u16);
        for size_ in [total / 8, total / 4, total / 2, total] {
            // First paint a frame, so `last_room` is set and the pin takes the
            // same road it takes in the real loop.
            let _ = h.compose(size);
            let t_all = Instant::now();
            h.switch_view();
            let t = Instant::now();
            for f in &facts[..size_] {
                h.absorb_logged(f);
            }
            let replay = t.elapsed().as_secs_f64() * 1000.0;
            let t = Instant::now();
            let _ = h.compose(size);
            let paint = t.elapsed().as_secs_f64() * 1000.0;
            println!(
                "  {size_:>5} 事件 → {:>4} 槽位: 重放 {replay:>7.1}ms + 首帧 {paint:>7.1}ms = {:.1}ms",
                h.stream.read().unwrap().slots().len(),
                t_all.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    /// **跳转画出来的，必须和逐格走动画出来的一模一样。**
    ///
    /// `stream_lines` 从最新一块倒着走到视口。二分跳转让它直接落到视口所在
    /// 槽位 —— release 下把一帧从 5.37ms 压到 0.145ms，debug 下从 20.4ms 压到
    /// 0.39ms，1570 个槽位。省掉的正是那 1546 次「确定要跳过的槽位」的迭代。
    ///
    /// 代价是跳转必须自己算对两样东西：走动能累积多少（`skipped`），以及它手
    /// 里握着的是哪一块的 kind（`below`，块与块之间的空行归谁看它）。**第一版
    /// 就在第二样上错了** —— 用前缀和反推，差了一个空行，视口低一行、最开始那
    /// 句话被顶出屏幕。既有测试抓到了，但只有一条，覆盖的是一个位置。
    ///
    /// 所以这条棘轮把**每一个滚动位置**都比一遍：两个腿跑同一个 host，逐行比
    /// 对，连归属（`owner`，决定点击折叠哪一块）一起比。跳转只在某些位置生效
    /// 正是危险所在 —— 差异会藏在「恰好没被覆盖的那几个 scroll 值」上。
    #[test]
    fn the_jump_draws_what_the_walk_draws() {
        use std::sync::atomic::Ordering as O;
        // Both legs render localized chrome (the jump badge among it), so the
        // race is not the jump's arithmetic but the global locale being
        // flipped underneath by a parallel test — hold the lock for the run.
        let _locale = crate::i18n::test_lock();
        // A stream with everything the jump has to reason about: prose (seams
        // between blocks), reasoning (hidden by default → draws nothing and is
        // not a neighbour), tool calls (merged behind lids), and a kind folded to
        // one row.
        let h = host();
        {
            let mut s = h.stream.write().unwrap();
            let mut w = s.writer("bench");
            // Long enough to scroll well past a screenful, and mixed enough that
            // the jump has to reason about all three of its cases: prose (seams),
            // a kind that draws nothing, and tool calls merged behind lids.
            for i in 0..60usize {
                let kind = ["assistant", "reasoning", "tool_call", "assistant"][i % 4];
                let title = if kind == "tool_call" {
                    "read_file"
                } else {
                    "note"
                };
                w.emit(
                    crate::block::Coord::default(),
                    Arc::new(Kinded {
                        kind,
                        lines: (0..(2 + i % 4))
                            .map(|r| format!("{title} {i} row {r} 内容"))
                            .collect(),
                    }),
                );
            }
        }
        let size = (80u16, 24u16);
        let limit = h.scroll_limit(size, &h.moment.read().unwrap().clone());
        assert!(
            limit > 4,
            "the fixture must be scrollable, got limit {limit}"
        );

        // The whole frame, and the per-row attribution a click reads. The second
        // is not redundant: `below` is what the jump has to reconstruct, and it
        // decides both the seams on screen and which block a click on a row
        // folds — a jump that got the rows right and the neighbours wrong would
        // pass on the first and fail on the second.
        let snapshot = |scroll: usize| {
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(scroll);
            let frame = h.compose(size);
            let rows = h.hits.lock().unwrap().rows.clone();
            (frame, rows)
        };

        // Both legs, every position — and a few past the limit, because the front
        // end clamps but the walk should not care either way.
        for scroll in 0..=limit + 3 {
            crate::host::NO_JUMP.store(true, O::SeqCst);
            let walked = snapshot(scroll);
            crate::host::NO_JUMP.store(false, O::SeqCst);
            let jumped = snapshot(scroll);
            assert_eq!(
                walked.0, jumped.0,
                "at scroll {scroll} the jump drew a different screen than the \
                 walk — same host, so this is the jump's arithmetic and not the \
                 content's"
            );
            assert_eq!(
                walked.1, jumped.1,
                "at scroll {scroll} the jump attributed the rows differently, so \
                 a click would fold a different block"
            );
        }
    }

    /// A window of any height at any scroll is the slice of the whole stream
    /// that scroll names — the property selecting across screens copies by.
    ///
    /// The blank seam under a block skipped whole used to be counted *after*
    /// the guard that proved the block fit, so a window whose bottom row was a
    /// seam stepped over one row too many and began a row higher than its
    /// scroll said. Every scroll is checked, because the slip only showed at
    /// the positions that land on a seam.
    #[test]
    fn a_window_at_any_scroll_is_that_slice_of_the_stream() {
        let h = host();
        {
            let mut s = h.stream.write().unwrap();
            let mut w = s.writer("bench");
            for i in 0..12usize {
                w.emit(
                    crate::block::Coord::default(),
                    Arc::new(Kinded {
                        // A user line between answers is what puts seams in.
                        kind: ["user", "assistant", "assistant"][i % 3],
                        lines: (0..(1 + i % 3))
                            .map(|r| format!("note {i} row {r}"))
                            .collect(),
                    }),
                );
            }
        }
        let caps = crate::block::ShapeCaps::of(&crate::caps::Caps::default());
        let draw = |rows: u16, scroll: usize| -> Vec<String> {
            h.stream_lines(Rect::sized(80, rows), scroll, caps, &Moment::default())
                .0
                .iter()
                .map(|l| l.plain())
                .collect()
        };
        let whole = draw(400, 0);
        let total = whole.iter().rposition(|l| !l.is_empty()).unwrap() + 1;
        let whole = &whole[..total];
        assert!(
            whole.iter().any(String::is_empty),
            "the fixture must have seams to land on: {whole:?}"
        );
        for scroll in 0..total {
            let row = total - 1 - scroll;
            assert_eq!(
                draw(1, scroll),
                vec![whole[row].clone()],
                "one row at scroll {scroll} is row {row} of the stream"
            );
        }
    }

    #[test]
    fn a_settled_block_is_measured_once_per_width_not_once_per_call() {
        // The cheaper half of the same property, without scrolling: working out
        // how tall a settled block is is a measurement, not a question — and
        // `stream_height` is asked per chunk while the reader is scrolled back,
        // so a re-render here is the whole session re-rendered per chunk.
        //
        // Once per block is the most that can be owed: the first walk has to
        // measure what the screen never asked for, and nothing after it does.
        // Whether the block is still *drawn* every frame is a different
        // question, and not this one.
        let (h, asked) = counted(20);
        let _ = h.compose((80, 20));
        let orders = std::sync::atomic::Ordering::SeqCst;

        asked.store(0, orders);
        let first = h.stream_height((80, 24), &h.moment.read().unwrap().clone());
        assert!(first > 0);
        let measured = asked.load(orders);
        assert!(
            measured <= 20,
            "the first walk measured {measured} blocks for a 20-block session"
        );

        asked.store(0, orders);
        for _ in 0..5 {
            let _ = h.stream_height((80, 24), &h.moment.read().unwrap().clone());
        }
        assert_eq!(
            asked.load(orders),
            0,
            "asking again how tall settled blocks are rendered them again"
        );
    }

    // ---- pinning, when the thing that grew is a module rather than a block

    #[test]
    fn a_shift_in_what_the_tail_draws_is_pinned_too() {
        // The tail's height has more than one source, and they arrive by
        // different routes: a fact goes through `absorb`, while
        // `Moment::activity` is written by the event loop and never through
        // `absorb` at all. Which of the two lands first is not settled anywhere,
        // so a pin inside `absorb` alone holds for half the moves — the screen
        // jumps on some turns and not others, which is worse than not holding.
        //
        // This drives the route that does not go through `absorb`.
        let h = host_with_peek_tail();
        let size = (80, 24);
        fed_and_scrollable(&h);

        // First, at the bottom, the instrument itself: it is the thing whose
        // height moves, and if it cannot move this test judges nothing.
        let _ = h.compose(size);
        let rest = h.stream_height((80, 24), &h.moment.read().unwrap().clone());
        h.set_activity(crate::moment::Activity::Working);
        let working = h.stream_height((80, 24), &h.moment.read().unwrap().clone());
        assert_eq!(
            working,
            rest + PEER_ROWS as usize,
            "the instrument does not change the sum, so nothing here is being judged"
        );
        assert!(
            h.compose(size).part("peek").is_some(),
            "and it does not reach the screen"
        );

        // Now the claim: a reader holding a position is not moved by it. The
        // scroll is measured from the bottom of the pane, so the two new rows
        // have to be added to it or the same conversation slides down under
        // the same eyes.
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(5);
        let before = h.compose(size);
        let rows_before: Vec<String> = lines_of(&before, "stream");

        h.set_activity(crate::moment::Activity::Idle);
        let after = h.compose(size);

        assert_eq!(
            h.moment.read().unwrap().scroll.0,
            5 - PEER_ROWS as usize,
            "the tail went away and the reading was not moved to match"
        );
        assert_eq!(
            lines_of(&after, "stream"),
            rows_before,
            "the same rows have to stay under the same eyes"
        );

        // And back the other way, which is the half a one-directional pin
        // misses: the offset has to come *down* when the tail leaves.
        let back = h.compose(size);
        let rows_at_rest: Vec<String> = lines_of(&back, "stream");
        h.set_activity(crate::moment::Activity::Working);
        let grown = h.compose(size);
        assert_eq!(
            h.moment.read().unwrap().scroll.0,
            5 - PEER_ROWS as usize + PEER_ROWS as usize,
            "the tail came back without the reading being moved"
        );
        assert_eq!(
            lines_of(&grown, "stream"),
            rows_at_rest,
            "and the rows under the eyes are the ones that were there"
        );
    }

    #[test]
    fn a_progress_note_under_a_running_call_is_pinned_too() {
        // A sub-agent reports progress every few seconds. Its first note adds
        // rows under the folded call, and the reader who had scrolled back saw
        // the page slide by that much.
        let _locale = crate::i18n::test_lock();
        let size = (80, 24);
        for mode in [ToolOutput::Each, ToolOutput::Group] {
            let h = host();
            h.presentation.write().unwrap().set_tool_output(mode);
            h.absorb(&SessionEvent::TurnStart { turn: 1 });
            let say =
                |round: u32, text: String, call: Option<&str>| SessionEvent::AssistantMessage {
                    turn: 1,
                    round,
                    text,
                    reasoning: String::new(),
                    tool_calls: call
                        .map(|id| atomcode_kernel::tool::ToolCall {
                            id: id.into(),
                            name: "bash".into(),
                            arguments: r#"{"command":"cargo test"}"#.into(),
                        })
                        .into_iter()
                        .collect(),
                    reasoning_blocks: Vec::new(),
                    meta: None,
                };
            for round in 0..40 {
                h.absorb(&say(round, format!("paragraph {round}"), None));
            }
            for (round, id) in [(40, "a"), (41, "b"), (42, "c")] {
                h.absorb(&say(round, String::new(), Some(id)));
                if id != "c" {
                    h.absorb(&SessionEvent::ToolResultLogged {
                        turn: 1,
                        round,
                        call_id: id.into(),
                        content: "ok".into(),
                        is_error: false,
                        images: Vec::new(),
                    });
                }
            }
            let _ = h.compose(size);
            let height = || h.stream_height(size, &h.moment.read().unwrap().clone());
            let quiet = height();

            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(12);
            let rows_before = lines_of(&h.compose(size), "stream");
            assert!(h.tool_progress("c", "compiling"));
            let grew = height() - quiet;
            assert!(
                grew > 0,
                "{mode:?}: the note added no row, so nothing is judged"
            );
            assert_eq!(h.moment.read().unwrap().scroll.0, 12 + grew, "{mode:?}");
            assert_eq!(
                lines_of(&h.compose(size), "stream"),
                rows_before,
                "{mode:?}"
            );

            // Replacing the note adds no row, and at the bottom nothing is held.
            assert!(h.tool_progress("c", "linking"));
            assert_eq!(h.moment.read().unwrap().scroll.0, 12 + grew, "{mode:?}");
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos::BOTTOM;
            assert!(h.tool_progress("c", "running"));
            assert_eq!(h.moment.read().unwrap().scroll.0, 0, "{mode:?}");
        }
    }

    /// What `modules::live` asks for while its row is up: the blank row above
    /// and the words (`ROWS` there, which is private to that module).
    const ROWS_OF_THE_LIVE_LINE: u16 = 2;

    #[test]
    fn the_compaction_line_is_pinned_like_the_recognising_one() {
        // The live row rides the stream, so it *is* height — and a `/compact`
        // takes the row over from idle (`modules::live::doing`), where it was
        // not up at all. That is the case a "a compaction moves no content"
        // reading misses: mid-turn the row is already there, from idle it is
        // not. Two rows are still two rows, and unpinned they slide the
        // conversation down under a reader who is scrolled back.
        let h = host_with_the_shipped_tail();
        let size = (80, 24);
        fed_and_scrollable(&h);
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos::BOTTOM;
        let _ = h.compose(size);

        // The instrument first: with the line up the tail really is taller, so
        // what follows is a claim about a move that happened. Were it not, this
        // says so rather than passing on nothing.
        let down = h.stream_height(size, &h.moment.read().unwrap().clone());
        let _ = h.start_compacting();
        let up = h.stream_height(size, &h.moment.read().unwrap().clone());
        assert_eq!(
            up,
            down + ROWS_OF_THE_LIVE_LINE as usize,
            "the compaction line does not change the sum, so nothing here is being judged"
        );
        let _ = h.stop_compacting();

        // Now the claim. The scroll is measured from the bottom of the pane, so
        // the two new rows have to be added to it.
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(5);
        let _ = h.compose(size);
        let _ = h.start_compacting();
        assert_eq!(
            h.moment.read().unwrap().scroll.0,
            5 + ROWS_OF_THE_LIVE_LINE as usize,
            "the compaction line came up and the reading was not moved to match"
        );

        // And back the other way, the half a one-directional pin misses.
        let _ = h.stop_compacting();
        assert_eq!(
            h.moment.read().unwrap().scroll.0,
            5,
            "the line went away and the reading was left where it was"
        );
    }

    fn server_row(name: &str) -> crate::mcp::McpRow {
        crate::mcp::McpRow {
            name: name.to_string(),
            state: crate::mcp::McpState::Connected,
            source: "project".to_string(),
            tool_count: 1,
            config_path: None,
        }
    }

    #[test]
    fn mcp_polling_is_bounded_and_stops_when_connections_settle() {
        let h = host_with_mcp();
        let mut row = server_row("alpha");
        row.state = crate::mcp::McpState::Connecting;
        h.show_mcp(crate::mcp::McpView::new(vec![row]));
        assert!(!h.mcp_needs_poll(), "closed panels never poll");
        h.toggle_mcp();
        assert!(h.mcp_needs_poll());
        let first = h.begin_mcp_request(true, false).unwrap();
        h.moment.write().unwrap().now = crate::moment::Timestamp::millis(1_000);
        assert!(
            h.begin_mcp_request(false, false).is_none(),
            "one read at a time"
        );
        h.mcp_read_done(&first);
        let next = h.begin_mcp_request(false, false).unwrap();
        assert!(!h.mcp_answer(&first, None, None, Some("stale".into()), false));
        assert!(h.mcp_answer(
            &next,
            Some(crate::mcp::McpView::new(vec![server_row("alpha")])),
            None,
            None,
            false
        ));
        assert!(!h.mcp_needs_poll());
        assert!(h.begin_mcp_request(false, false).is_none());
        assert!(
            h.begin_mcp_request(true, false).is_some(),
            "manual refresh remains available"
        );
    }

    #[test]
    fn an_obsolete_mcp_scope_releases_its_own_read_slot() {
        let h = host_with_mcp();
        h.toggle_mcp();
        let read = h.begin_mcp_request(true, false).unwrap();
        h.moment.write().unwrap().cwd = "another project".into();
        assert!(!h.mcp_answer(&read, None, None, Some("old".into()), false));
        h.mcp_read_done(&read);
        assert!(!h.moment.read().unwrap().mcp_panel.as_ref().unwrap().pending);
    }

    #[test]
    fn mcp_replies_cannot_cross_panel_openings_or_view_switches() {
        let h = host_with_mcp();
        h.toggle_mcp();
        let old = h.begin_mcp_request(true, true).unwrap();
        h.toggle_mcp();
        h.toggle_mcp();
        h.mcp_busy(Some(crate::mcp::Busy::of(crate::mcp::Action::Disable)));
        assert!(!h.mcp_answer(
            &old,
            Some(crate::mcp::McpView::default()),
            None,
            Some("old error".into()),
            true
        ));
        assert!(h
            .moment
            .read()
            .unwrap()
            .mcp_panel
            .as_ref()
            .unwrap()
            .busy
            .is_some());
        let new = h.begin_mcp_request(true, true).unwrap();
        h.switch_view();
        assert!(!h.mcp_answer(&new, None, None, None, true));
        assert!(!h.mcp_open());
    }

    fn server_page(name: &str) -> crate::mcp::McpDetail {
        crate::mcp::McpDetail {
            name: name.to_string(),
            state: crate::mcp::McpState::Connected,
            source: "project".to_string(),
            transport: crate::mcp::Transport::Http {
                url: "https://example.invalid/mcp".to_string(),
            },
            auth: crate::mcp::Auth::None,
            tool_count: 1,
            config_path: None,
        }
    }

    /// 指针落在一台服务器上时,面板要指到那一台。
    ///
    /// 坐标不能算:面板骑在对话流尾部,画在第几行由它下面那些模块多高决定,所以
    /// 坐标只能从**这一帧**里问——和设置面板那条是同一个道理。
    #[test]
    fn a_click_on_a_server_reads_the_row_the_frame_drew() {
        let h = host_with_mcp();
        assert!(h.show_mcp(crate::mcp::McpView::new(vec![
            server_row("alpha"),
            server_row("beta"),
        ])));
        assert!(h.toggle_mcp());

        let frame = h.compose((80, 24));
        let part = frame
            .part(crate::modules::mcp::ID)
            .expect("the panel is drawn");
        let rect = part.rect;
        let drawn: Vec<String> = part.lines.iter().map(|l| l.plain()).collect();

        // 画出来的每一行服务器都答它自己的序号,而且两台都点得到。
        let mut seen: Vec<usize> = Vec::new();
        for (at, text) in drawn.iter().enumerate() {
            if let Some(i) = h.mcp_row_at(rect.x + 1, rect.y + at as u16) {
                assert!(!seen.contains(&i), "row {at} answers {i}, already seen");
                seen.push(i);
                let wanted = if i == 0 { "alpha" } else { "beta" };
                assert!(
                    text.contains(wanted),
                    "row {at} answers {i} but draws {text:?}"
                );
            }
        }
        assert_eq!(seen.len(), 2, "两台都点得到:\n{}", drawn.join("\n"));

        // 点第二台,光标就走过去。
        assert!(h.point_mcp_at(1));
        let m = h.moment.read().expect("moment poisoned");
        assert_eq!(
            m.mcp_panel.as_ref().expect("it is up").cursor,
            1,
            "指针把光标挪到点中的那一行"
        );
    }

    /// 换了级之后,同一个行号底下是**别的东西**——那一下不许动手。
    ///
    /// 这是鼠标最该有的一条,而且是这轮鼠标支持自己带出来的:单击就执行太便宜了
    /// (这一层下面的动作里有停用、登出、取消信任),所以两次才算;而「同一个格」
    /// 不能只比行号——列表第 8 行是第 3 台服务器,详情第 8 行是第 1 个动作,进出详情
    /// 会让同一格底下换一套东西。双击里落空的那一下,就是这样落到一个**第一下时还
    /// 没画出来**的动作行上的。
    ///
    /// 判据钉的是规则本身(换级之后同一行号也不再算「同一个格」),不靠布局算术:
    /// 那份算术会随服务器数量变化,靠它就成了碰运气的判据。
    #[test]
    fn a_click_after_the_level_changed_only_points() {
        let h = host_with_mcp();
        assert!(h.show_mcp(crate::mcp::McpView::new(vec![
            server_row("alpha"),
            server_row("beta"),
            server_row("gamma"),
        ])));
        assert!(h.toggle_mcp());

        // 第一下只指着。
        assert!(!h.mcp_click(0), "第一下只指着,不动手");
        // 第二下:同一级同一行,才算动手——而这一级下 Enter 的意思是「进详情」。
        assert!(h.mcp_click(0), "同一格再点一下,才按 Enter");
        let (_, step) = h.mcp_key(crate::surface::KeyPress::plain(crate::surface::Key::Enter));
        assert!(
            matches!(step, Some(crate::mcp::Step::OpenDetail { .. })),
            "这一级按下 Enter 是进详情,不是动作"
        );
        assert_eq!(
            h.moment
                .read()
                .expect("moment poisoned")
                .mcp_panel
                .as_ref()
                .expect("it is up")
                .level,
            crate::mcp::Level::Detail,
            "已经在详情页了"
        );

        // 详情到了,这一级下才真有动作可指(`mcp_click` 在详情没到时一律拒绝——那
        // 是防「拿别人的动作去打」的守卫)。
        assert!(
            h.mcp_detail(server_page("alpha")),
            "面板在等 alpha,这一份收下"
        );

        // 关键的一下:同一个行号,但底下已经是动作行了。只许指着。
        assert!(
            !h.mcp_click(0),
            "换了级,同一个行号底下是别的东西——这一下要是动手,双击的第二下就执行了动作"
        );
        // 盯着同一个动作再点一次,这才动手。
        assert!(h.mcp_click(0), "盯着同一个动作再点一次,才算动手");
    }

    /// 执行期间指针不许挪光标。
    ///
    /// 键盘在 busy 时只认 Esc;指针此前不受限,于是往返跑着的时候高亮会跟着指针走,
    /// 屏上的样子和状态对不上。不会发出动作,但一样是在骗人。
    #[test]
    fn the_pointer_does_not_move_the_panel_while_an_action_is_out() {
        let h = host_with_mcp();
        assert!(h.show_mcp(crate::mcp::McpView::new(vec![
            server_row("alpha"),
            server_row("beta"),
            server_row("gamma"),
        ])));
        assert!(h.toggle_mcp());

        assert!(h.point_mcp_at(2), "空着的时候指针走得动");
        assert!(h.mcp_busy(Some(crate::mcp::Busy::of(crate::mcp::Action::Login))));
        assert!(!h.point_mcp_at(1), "执行期间指针不许挪光标");
        assert!(!h.mcp_click(1), "也不许动手");
        let m = h.moment.read().expect("moment poisoned");
        assert_eq!(
            m.mcp_panel.as_ref().expect("it is up").cursor,
            2,
            "光标留在原处"
        );
    }

    /// 认证跑着的时候,面板那一行要说它在等什么。
    ///
    /// **真渲染一帧**:阶段是画在忙碌行上的,只看 `moment` 里那个字段会漏掉
    /// 「字段有了、那一行没跟着画出来」——那正是这一处要修的毛病本身(状态在,
    /// 屏上没有)。
    #[test]
    fn the_busy_row_says_which_step_a_sign_in_has_reached() {
        const PHASE: &str = "正在连接 mcp.linear.app…";
        let h = host_with_mcp();
        assert!(h.show_mcp(crate::mcp::McpView::new(vec![server_row("linear")])));
        assert!(h.toggle_mcp());
        assert!(h.mcp_busy(Some(crate::mcp::Busy::of(crate::mcp::Action::Login))));

        let drawn = |h: &Host| -> Vec<String> {
            h.compose((60, 20))
                .part(crate::modules::mcp::ID)
                .expect("the panel is drawn")
                .lines
                .iter()
                .map(|line| line.plain())
                .collect()
        };

        let before = drawn(&h);
        assert!(h.mcp_phase(PHASE.to_string()));
        let after = drawn(&h);
        let row = after
            .iter()
            .position(|line| line.contains(PHASE))
            .unwrap_or_else(|| panic!("阶段要画在面板上,屏上是这些: {after:?}"));
        assert_eq!(
            after[row].replace(PHASE, "").trim_end(),
            before[row].trim_end(),
            "阶段是**加在动作名之后**的,不是替掉它: {:?} → {:?}",
            before[row],
            after[row]
        );

        // 同一句话报两次不算变化,不欠一帧。
        assert!(!h.mcp_phase(PHASE.to_string()));
        // 收工之后没有地方放它:不是错误,但也不许留在屏上。
        assert!(h.mcp_busy(None));
        assert!(!h.mcp_phase("等待浏览器授权…".to_string()));
        assert!(
            !drawn(&h).iter().any(|line| line.contains("等待浏览器授权")),
            "没有活在外面跑的时候,阶段画不出来"
        );
    }

    /// 换了一台服务器之后,单击不许执行。
    ///
    /// 这是「只写不清」那个洞:`clicked` 若只记级别和行号,在 A 的详情页点过第 0 行
    /// (只指着),再用键盘换到 B,A 记下的那一下会替 B 的第 0 个动作背书——单击就执行。
    #[test]
    fn a_click_after_another_server_took_the_page_does_not_act() {
        let h = host_with_mcp();
        assert!(h.show_mcp(crate::mcp::McpView::new(vec![
            server_row("alpha"),
            server_row("beta"),
        ])));
        assert!(h.toggle_mcp());

        // 进 alpha 的详情:两下,第一下指着、第二下才是 Enter。
        assert!(!h.mcp_click(0), "第一下只指着");
        assert!(h.mcp_click(0), "同一格再点一下,才按 Enter");
        let (_, step) = h.mcp_key(crate::surface::KeyPress::plain(crate::surface::Key::Enter));
        assert!(matches!(step, Some(crate::mcp::Step::OpenDetail { .. })));
        assert!(h.mcp_detail(server_page("alpha")), "alpha 的详情到了");

        // 在 alpha 的详情页点一下第 0 个动作:只指着,执行不到。
        assert!(!h.mcp_click(0), "第一下只指着");
        assert_eq!(
            h.moment
                .read()
                .expect("moment poisoned")
                .mcp_panel
                .as_ref()
                .and_then(|p| p.clicked.clone()),
            Some((crate::mcp::Level::Detail, Some("alpha".to_string()), 0)),
            "指针此刻指着 alpha 的第 0 个动作"
        );

        // 退回列表,用**键盘**换到 beta,再进它的详情——键盘这一路不替指针背书。
        let _ = h.mcp_key(crate::surface::KeyPress::plain(crate::surface::Key::Esc));
        let _ = h.mcp_key(crate::surface::KeyPress::plain(crate::surface::Key::Down));
        let (_, step) = h.mcp_key(crate::surface::KeyPress::plain(crate::surface::Key::Enter));
        assert!(
            matches!(step, Some(crate::mcp::Step::OpenDetail { ref server }) if server == "beta"),
            "已经进了 beta 的详情"
        );
        assert!(h.mcp_detail(server_page("beta")), "beta 的详情到了");

        // 关键的一下:只许指着。它要是返回 true,B 的动作就被单击执行了。
        assert!(
            !h.mcp_click(0),
            "换了服务器,同一个行号底下是别人的动作——单击不许执行"
        );
        // 盯着 beta 的第 0 个动作再点一次,这才动手。
        assert!(h.mcp_click(0), "盯着同一个动作再点一次,才算动手");
    }

    /// 刚执行完的那一下不算「还指着」:要再点一次才算。
    ///
    /// 同一个洞的另一半:`clicked` 若在执行后留着,动作执行完、动作表跟着刷新
    /// (取消信任 → 信任),同一个行号底下已经是另一个动作了,而单击仍然会执行它。
    #[test]
    fn an_action_that_just_ran_has_to_be_pointed_at_again() {
        let h = host_with_mcp();
        assert!(h.show_mcp(crate::mcp::McpView::new(vec![
            server_row("alpha"),
            server_row("beta"),
        ])));
        assert!(h.toggle_mcp());

        // 进 alpha 的详情。
        assert!(!h.mcp_click(0), "第一下只指着");
        assert!(h.mcp_click(0), "第二下才按 Enter");
        let _ = h.mcp_key(crate::surface::KeyPress::plain(crate::surface::Key::Enter));
        assert!(h.mcp_detail(server_page("alpha")), "alpha 的详情到了");

        // 第 0 个动作:两下才动。
        assert!(!h.mcp_click(0), "第一下只指着");
        assert!(h.mcp_click(0), "第二下才动手");
        // 那一下用掉了。动作表跟着刷新之后,同一个行号底下已经是别的动作了。
        assert!(
            !h.mcp_click(0),
            "刚执行完,这一下只算指着——不然刷出来的新动作会被单击执行"
        );
        assert!(h.mcp_click(0), "再点一次才算动手");
    }

    /// 用键盘执行过动作之后,指针那一次也算用掉了。
    ///
    /// 上一条只走了鼠标执行那一趟;而「先用鼠标选中、再用键盘确认」是很自然的操作:
    /// 单击第 0 行(只选中)→ 按 Enter 执行 → 详情刷新成新的动作表 → 此时单击第 0 行
    /// 若还算「同一格」,单击一次就执行了刷出来的新动作。
    #[test]
    fn an_action_run_from_the_keyboard_also_spends_the_click() {
        let h = host_with_mcp();
        assert!(h.show_mcp(crate::mcp::McpView::new(vec![
            server_row("alpha"),
            server_row("beta"),
        ])));
        assert!(h.toggle_mcp());

        // 进 alpha 的详情:两下,第一下指着、第二下才是 Enter。
        assert!(!h.mcp_click(0), "第一下只指着");
        assert!(h.mcp_click(0), "同一格再点一下,才按 Enter");
        let _ = h.mcp_key(crate::surface::KeyPress::plain(crate::surface::Key::Enter));
        assert!(h.mcp_detail(server_page("alpha")), "alpha 的详情到了");

        // 鼠标只选中第 0 个动作。
        assert!(!h.mcp_click(0), "第一下只指着");
        // 键盘确认——「鼠标选、键盘确认」是很自然的操作。
        let (_, step) = h.mcp_key(crate::surface::KeyPress::plain(crate::surface::Key::Enter));
        assert!(
            matches!(step, Some(crate::mcp::Step::Act { .. })),
            "键盘把动作发出去了"
        );

        // 动作落地,详情刷新:同一台服务器、同一个行号,底下已经是别的动作了。
        assert!(h.mcp_busy(None));
        assert!(h.mcp_detail(server_page("alpha")));

        // 此刻单击第 0 行:只许指着——不然刷出来的新动作会被单击执行。
        assert!(!h.mcp_click(0), "键盘执行过那一次,指针的记录已经用掉了");
        assert!(h.mcp_click(0), "再点一次才算动手");
    }

    fn lines_of(frame: &Frame, part: &str) -> Vec<String> {
        frame
            .part(part)
            .unwrap_or_else(|| panic!("no `{part}` in the frame"))
            .lines
            .iter()
            .map(|l| l.plain())
            .collect()
    }

    /// A question in the tail holds the bottom of the pane at every scroll, the
    /// rest of the tail rolls away first as before, and the top of the
    /// conversation is reached at the same limit.
    #[test]
    fn a_question_in_the_tail_holds_the_bottom_while_the_rest_scrolls() {
        let pane = Rect::new(0, 0, 80, 20);
        let heights = vec![
            ("live".to_string(), 2u16),
            (crate::modules::ask::ID.to_string(), 6),
            ("steering".to_string(), 1),
        ];
        let blocks = 50usize;
        let limit = blocks + 9 - 20;
        for scroll in [0, 1, 2, 5, limit] {
            let p = Host::pane_geometry(pane, scroll, &heights);
            let at = |id: &str| p.tail.iter().find(|(i, _)| i == id).map(|(_, r)| *r);
            assert_eq!(
                at(crate::modules::ask::ID),
                Some(Rect::new(0, 13, 80, 6)),
                "{scroll}"
            );
            assert_eq!(at("steering"), Some(Rect::new(0, 19, 80, 1)), "{scroll}");
            // The live line rolls off first, and only then does the conversation move.
            let live = 2usize.saturating_sub(scroll) as u16;
            assert_eq!(
                at("live").map(|r| r.h),
                (live > 0).then_some(live),
                "{scroll}"
            );
            assert_eq!(
                p.scroll_rect,
                Rect::new(0, 0, 80, 13),
                "held panels are outside the track"
            );
            assert_eq!(p.block_rect.h, 13 - live, "{scroll}");
            assert_eq!(p.block_scroll, scroll.saturating_sub(2), "{scroll}");
        }
        // At the limit the conversation's first row is the window's first row.
        let p = Host::pane_geometry(pane, limit, &heights);
        assert_eq!(p.block_scroll + p.block_rect.h as usize, blocks);
    }

    /// A question that would leave the conversation fewer than
    /// [`HOLD_LEAVES`] rows is not held: holding it would leave a strip to read
    /// back through.
    #[test]
    fn a_tall_question_rolls_away_as_the_tail_always_did() {
        let pane = Rect::new(0, 0, 80, 20);
        let heights = vec![(crate::modules::ask::ID.to_string(), 16u16)];
        let p = Host::pane_geometry(pane, 16, &heights);
        assert!(p.tail.is_empty(), "{:?}", p.tail);
        assert_eq!(p.block_rect.h, 20);
        assert_eq!(p.block_scroll, 0);
    }

    #[test]
    fn a_short_background_panel_keeps_its_place_when_the_conversation_is_scrolled() {
        let heights = [(crate::modules::bg::ID.into(), 24)];
        let p = Host::pane_geometry(Rect::sized(80, 6), 50, &heights);
        assert_eq!(p.tail[0].1, Rect::new(0, 1, 80, 5));
        assert_eq!(p.block_rect.h, 1);
    }

    #[test]
    fn browse_panels_keep_their_rows_below_the_conversation_while_it_scrolls() {
        let pane = Rect::sized(80, 20);
        for &id in BROWSE_PANELS {
            let heights = vec![("live".into(), 1), (id.into(), 10)];
            for scroll in [0, 1, 3, 10] {
                let p = Host::pane_geometry(pane, scroll, &heights);
                let (_, rect) = p.tail.iter().find(|(panel, _)| panel == id).unwrap();
                assert_eq!(*rect, Rect::new(0, 10, 80, 10));
                assert!(p.block_rect.bottom() <= rect.y);
            }
        }
    }

    #[test]
    fn a_pin_that_would_leave_the_top_empty_is_pulled_back() {
        // The other side of the same coin: pinned past the new limit, the
        // scroll would sit above the oldest line — which reads as the
        // conversation having been lost, the failure `scroll_limit` exists to
        // prevent.
        let h = host_with_peek_tail();
        let size = (80, 24);
        fed_and_scrollable(&h);
        let _ = h.compose(size);

        // Right at the top, where there is no room left to give.
        let limit = h.scroll_limit(size, &h.moment.read().unwrap().clone());
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
        let _ = h.compose(size);

        // A tail arrives, which adds rows there is to read — this is the
        // direction that would push the offset past the top if nothing clamped
        // it.
        h.set_activity(crate::moment::Activity::Working);

        let now = h.moment.read().unwrap().clone();
        assert!(
            now.scroll.0 <= h.scroll_limit(size, &now),
            "scrolled to {} with only {} to read",
            now.scroll.0,
            h.scroll_limit(size, &now)
        );
    }

    // ---- the pane's split between the conversation and its tail ----------
    //
    // `pane_geometry` has no caller with a non-empty tail until ADR 0020's
    // Step 3, so these are the only thing standing between the arithmetic and
    // the day it is switched on. They are written against the numbers in the
    // plan, which were worked out on a 21-row pane: 100 rows of blocks, a 4-row
    // todo, a 2-row live line.

    fn pane_heights() -> Vec<(String, u16)> {
        vec![("todo".to_string(), 4), ("live".to_string(), 2)]
    }

    #[test]
    fn a_capped_tail_keeps_the_live_line_and_cuts_the_plan() {
        // **Who** gives up the rows, not just how many. `cap_tail` rations from
        // the top, so the plan loses rows and the line against the bottom keeps
        // its two — which is the right way round: the task list has a `window`
        // for running out of room (`+N 更多`), and the live line has nothing to
        // fall back on. It is the row that answers "is it stuck?".
        //
        // The loop used to go the other way while the comment said this, so a
        // long plan in a short terminal emptied the live line first.
        let pane_h = 19u16;
        let capped = Host::cap_tail(
            vec![("todo".to_string(), 40), ("live".to_string(), 2)],
            pane_h,
        );
        assert_eq!(
            capped[1].1, 2,
            "the live line was cut: {capped:?} — a turn in flight would have no row"
        );
        assert!(
            capped[0].1 + capped[1].1 < pane_h,
            "the cap left no room for the conversation: {capped:?}"
        );

        // Rationing is top-down and it stops as soon as it is under budget: the
        // module nearest the top gives up everything it has before the one below
        // it is touched. `todo` is the topmost, so with a plan that is enormous
        // and a third module declared below the live line, the plan absorbs the
        // whole cut and the other two keep every row.
        let three = Host::cap_tail(
            vec![
                ("todo".to_string(), 40),
                ("live".to_string(), 2),
                ("extra".to_string(), 8),
            ],
            pane_h,
        );
        assert_eq!(three[1].1, 2, "the live line was cut: {three:?}");
        assert_eq!(
            three[2].1, 8,
            "a module *below* the live line was cut before the live line was: {three:?}"
        );
        assert_eq!(three[0].1, 8, "the plan took the whole cut: {three:?}");
    }

    #[test]
    fn a_tail_taller_than_the_pane_still_scrolls() {
        // Handing the module its visible height means a module taller than the
        // pane is asked for the whole pane at several different offsets, and
        // lays itself out identically each time: the reader turns the wheel and
        // the picture does not move, while the badge counts up. That is the
        // shape of a frozen screen, and the cap is what stops it.
        let pane = Rect::sized(80, 19);
        // A plan far taller than the pane it has to fit in.
        let heights = vec![("todo".to_string(), 40u16), ("live".to_string(), 2)];

        let capped = Host::cap_tail(heights.clone(), pane.h);
        let total: u16 = capped.iter().map(|(_, h)| *h).sum();
        assert!(
            total < pane.h,
            "the tail took {total} rows of a {}-row pane, so nothing scrolls",
            pane.h
        );

        // And the scroll really does move the picture, one row per row.
        let mut previous: Option<u16> = None;
        for scroll in 0..total as usize {
            let p = Host::pane_geometry(pane, scroll, &capped);
            let drawn: u16 = p.tail.iter().map(|(_, r)| r.h).sum();
            assert!(
                previous.is_none_or(|before| drawn < before),
                "scroll {scroll} drew {drawn} tail rows, the same as before — frozen"
            );
            previous = Some(drawn);
        }
    }

    #[test]
    fn with_no_tail_the_split_is_the_identity() {
        // Every layout this build ships. If this stopped holding, nothing would
        // compose the way it did before the split existed — which is the whole
        // reason Step 2 is allowed to be behaviour-preserving.
        let pane = Rect::sized(80, 21);
        for scroll in [0usize, 1, 7, 1000] {
            let p = Host::pane_geometry(pane, scroll, &[]);
            assert_eq!(
                p.block_rect, pane,
                "scroll {scroll}: the pane is the blocks'"
            );
            assert_eq!(p.block_scroll, scroll, "scroll {scroll}: nothing took rows");
            assert!(p.tail.is_empty());
        }
    }

    #[test]
    fn the_tail_is_what_scrolls_away_first() {
        // The point of the whole exercise: scrolling back eats the tail off the
        // bottom before it touches the conversation's *offset*. Six tail rows,
        // so scroll 0 to 6 leaves `block_scroll` at zero — the blocks are not
        // moving up through the content, though they do move down the screen as
        // the rect they sit in grows (see the ADR: those are two different
        // statements and only one of them is true).
        let pane = Rect::sized(80, 21);
        for scroll in 0..=6usize {
            let p = Host::pane_geometry(pane, scroll, &pane_heights());
            assert_eq!(
                p.scroll_rect, pane,
                "rolling tails must not resize the track"
            );
            assert_eq!(p.block_scroll, 0, "scroll {scroll} moved the conversation");
            assert_eq!(
                p.block_rect.h,
                15 + scroll as u16,
                "scroll {scroll}: the rows the tail gave back did not go to the conversation"
            );
            assert_eq!(
                p.block_rect.h as usize + 6 - scroll,
                21,
                "scroll {scroll}: the pane stopped adding up"
            );
        }
        // And only then do the blocks start to move.
        let p = Host::pane_geometry(pane, 7, &pane_heights());
        assert_eq!(p.block_scroll, 1, "past the tail, the conversation scrolls");
        assert_eq!(
            p.block_rect.h, 21,
            "with the tail gone it has the whole pane"
        );
        assert!(p.tail.is_empty());
    }

    #[test]
    fn a_tail_module_scrolls_out_one_row_at_a_time() {
        // Not "disappears": four rows of todo lose a row at a time, and what is
        // left keeps its place against the bottom. This is what the live line's
        // whole-or-nothing `showing()` could not do.
        let pane = Rect::sized(80, 21);
        let h = |scroll: usize, id: &str| -> Option<Rect> {
            Host::pane_geometry(pane, scroll, &pane_heights())
                .tail
                .into_iter()
                .find(|(i, _)| i == id)
                .map(|(_, r)| r)
        };

        // At rest both are up, the last id lowest: live sits under todo.
        let todo = h(0, "todo").expect("todo is up");
        let live = h(0, "live").expect("live is up");
        assert_eq!(todo, Rect::new(0, 15, 80, 4), "todo, above the live line");
        assert_eq!(live, Rect::new(0, 19, 80, 2), "live, against the bottom");
        assert_eq!(live.bottom(), 21, "the newest thing is at the foot");

        // Scroll 1 takes the bottom row off `live` — and takes it off the
        // bottom *edge*, so what is left of live is the row still at y=20, not
        // a shrunken box floating above it. Which row of live that is does not
        // matter to the geometry: the module is handed a one-row rect and lays
        // itself out in it, which is why live keeps saying what it is doing
        // instead of going blank the moment it is clipped.
        assert_eq!(h(1, "live"), Some(Rect::new(0, 20, 80, 1)));
        assert_eq!(h(2, "live"), None, "two rows of live, two rows of scroll");

        // Then todo starts to go, from its bottom row up.
        assert_eq!(h(3, "todo"), Some(Rect::new(0, 18, 80, 3)), "one row gone");
        assert_eq!(h(6, "todo"), None, "and the rest with it");
    }

    #[test]
    fn a_tail_module_is_asked_for_the_rows_it_has_left() {
        // The rect handed to the module is its *visible* height, not its full
        // height clipped: `todo::window` and `live::render` both lay themselves
        // out differently when they have less room, and cutting a full-height
        // render is what would take away the row each of them keeps first.
        let pane = Rect::sized(80, 21);
        let p = Host::pane_geometry(pane, 3, &pane_heights());
        let todo = p.tail.iter().find(|(i, _)| i == "todo").expect("todo");
        assert_eq!(todo.1.h, 3, "asked for three rows, not given four and cut");
    }

    #[test]
    fn the_tail_counts_towards_what_there_is_to_read() {
        // Not counted, its own rows would be out of reach at the bottom of the
        // scroll — the same failure the block walk goes to lengths to avoid for
        // a reply that wraps wider than it is measured.
        //
        // The layout is swapped for one that really declares a tail, because
        // every layout this build ships declares none: the sum's tail term has
        // no other way to be exercised before Step 3 turns one on.
        let h = host();
        let moment = Moment::default();
        // Mounted, or `tail_heights` skips it: an id nobody answers for is not a
        // row of anything.
        h.modules
            .add_view(Arc::new(
                crate::module::Mounted::<crate::modules::todo::Todo>::new(),
            ))
            .unwrap();
        // A plan of two items, folded the way the real thing arrives: an
        // assistant message carrying the call. `todo` is a view module with no
        // producer, so this is what puts rows in it — not a block emit.
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "t1".into(),
                name: "todowrite".into(),
                arguments: serde_json::json!({
                    "todos": [
                        { "content": "first", "status": "in_progress" },
                        { "content": "second", "status": "pending" },
                    ]
                })
                .to_string(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        });

        // The same state, measured twice: only the declaration differs, so the
        // difference is the tail's own rows and nothing else. Comparing across
        // the `absorb` above would have compared two different conversations —
        // the message it folds is itself a block.
        let declared = |with_tail: bool| {
            let pane = |tail: Vec<&str>| {
                Region::split(
                    crate::region::Dir::Vertical,
                    crate::region::Constraint::Fill,
                    Region::stream().with_tail(tail),
                    Region::view(crate::modules::status::ID),
                )
            };
            h.layout.set(if with_tail {
                pane(vec!["todo"])
            } else {
                pane(Vec::new())
            });
            h.stream_height_in(h.stream_room((80, 24), &moment), &moment)
        };

        let without = declared(false);
        assert_eq!(without.1, 0, "nothing declared, so nothing is added");

        let with = declared(true);
        assert_eq!(
            with.1, 4,
            "a plan of two items is a margin, a header and two rows, and it counts"
        );
        assert_eq!(
            with.0,
            without.0 + 4,
            "the tail's rows are in the sum, not only beside it"
        );
        assert_eq!(
            h.stream_height((80, 24), &moment),
            with.0,
            "`stream_height` is the total, tail included"
        );
    }

    #[test]
    fn a_frame_copies_the_screen_not_the_block() {
        // One block taller than the rect, and a reader who can only see the
        // rect: only the rect is set in and copied. Asserted on the rows copied
        // rather than on the frame, because the same rows come out of a frame
        // that copied four hundred others on the way past.
        //
        // This is about the *block*, not the session — what is above the fold is
        // already skipped in arithmetic. A block bigger than the screen is the
        // same promise one level down: the rows it draws are the rect's, and the
        // rows it does not draw are nobody's cost.
        let h = host();
        {
            let mut s = h.stream.write().unwrap();
            s.writer("bench").emit(
                crate::block::Coord::default(),
                Arc::new(Counted {
                    lines: (0..400).map(|i| format!("row {i}")).collect(),
                    asked: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                }),
            );
        }
        let size = (80, 12);
        // Two frames: the first has to measure the block, the second is the
        // steady state a scroll or a tick pays for.
        let _ = h.compose(size);
        COPIED_ROWS.with(|rows| rows.set(0));
        let frame = h.compose(size);
        let drawn = frame.part("stream").expect("the conversation").lines.len();
        assert!(
            drawn > 0 && drawn < 400,
            "the block is taller than the rect: {drawn} rows were drawn"
        );
        let copied = COPIED_ROWS.with(|rows| rows.get());
        assert_eq!(
            copied, drawn as u64,
            "the frame copied {copied} rows into a {drawn}-row rect: rows it \
             could not draw were set in on the way, so a frame cost the block \
             rather than the screen"
        );
    }

    #[test]
    fn a_frame_has_a_status_bar_a_conversation_and_a_prompt() {
        let h = fed();
        // Tall enough for the whole conformance corpus: the point here is that
        // the three regions coexist and the stream holds real content, and at a
        // height the conversation does not fit, the oldest row — the user's own
        // question — is correctly the first thing to go.
        let f = h.compose((80, 40));
        assert!(f.part("status").is_some());
        assert!(f.part("stream").is_some());
        assert!(f.part("input").is_some());
        assert!(f.containment_violations().is_empty());
        let text = f.rows().join("\n");
        assert!(text.contains("fix the build"), "the user's words:\n{text}");
        assert!(text.contains("Fixed it"), "the model's answer");
        assert!(text.contains("查看文件"), "the tools it used:\n{text}");
    }

    #[test]
    fn a_step_is_set_in_a_row_under_the_words_that_announced_it() {
        // 「太挤了」: the words are what is read and the steps are what was done
        // about them, and pressed together the sentence reads as the step's own
        // caption. The step is set in, so with the blank row it still belongs to
        // the words above it.
        let h = fed();
        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        let prose = rows
            .iter()
            .position(|r| r.contains("看看那个目录"))
            .expect("the model's words are on screen");
        let call = rows
            .iter()
            .position(|r| r.contains("$ "))
            .expect("the call it asked for");
        assert_eq!(
            call,
            prose + 2,
            "one blank row between the words and the step: {:?}",
            &rows[prose..=call]
        );
        assert!(
            rows[call].starts_with("  ") && !rows[prose].starts_with(' '),
            "the step is not set in under the words: {:?}",
            &rows[prose..=call]
        );
    }

    #[test]
    fn folded_calls_are_adjacent_until_one_opens_or_fails() {
        let size = (80, 24);
        {
            let mode = ToolOutput::Each;
            let h = parallel_reads(false);
            h.presentation.write().unwrap().set_tool_output(mode);
            let frame = h.compose(size);
            let part = frame.part("stream").unwrap();
            assert!(part.lines[0].plain().contains("c1.rs"));
            assert!(part.lines[1].plain().contains("c2.rs"));
            let first = h.block_at(2, part.rect.y).unwrap();
            let second = h.block_at(2, part.rect.y + 1).unwrap();
            assert_ne!(first.0, second.0);
            let moment = Moment::default();
            assert_eq!(h.stream_height(size, &moment), 2);
            let caps = crate::block::ShapeCaps::of(&moment.caps);
            let (scrolled, owners) = h.stream_lines(Rect::sized(80, 1), 1, caps, &moment);
            assert!(scrolled[0].plain().contains("c1.rs"));
            assert_eq!(owners, [Some(first)]);

            h.toggle_block(first.0, first.1);
            let open = stream_rows(&h, size);
            assert!(
                open[1].contains("ok") && open[2].trim().is_empty() && open[3].contains("c2.rs"),
                "{open:?}"
            );
            assert_eq!(h.stream_height(size, &moment), 4);
            assert_eq!(h.block_at(2, part.rect.y + 2), None);
            assert_eq!(h.block_at(2, part.rect.y + 3), Some(second));
            h.toggle_block(first.0, first.1);
            assert_eq!(h.stream_height(size, &moment), 2);

            // A failure is one row like the rest and sits with them: its mark and
            // its cause say what it is.
            let h = fed();
            h.presentation.write().unwrap().set_tool_output(mode);
            let rows = stream_rows(&h, (80, 60));
            let failed = rows.iter().position(|r| r.contains("b.rs")).unwrap();
            assert!(
                rows[failed].contains("失败") && rows[failed - 1].contains("a.rs"),
                "{rows:?}"
            );
        }
    }

    /// One round of the log: what the model said, the calls it made, and what
    /// came back (`None` = still running).
    fn round(
        h: &Host,
        round: u32,
        text: &str,
        calls: &[(&str, &str, serde_json::Value, Option<(&str, bool)>)],
    ) {
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round,
            text: text.into(),
            reasoning: String::new(),
            tool_calls: calls
                .iter()
                .map(|(id, name, args, _)| atomcode_kernel::tool::ToolCall {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: args.to_string(),
                })
                .collect(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        for (id, _, _, result) in calls {
            if let Some((content, is_error)) = result {
                h.absorb(&SessionEvent::ToolResultLogged {
                    turn: 1,
                    round,
                    call_id: (*id).into(),
                    content: (*content).into(),
                    is_error: *is_error,
                    images: Vec::new(),
                });
            }
        }
    }

    fn written(h: &Host) -> Vec<String> {
        let mut rows = stream_rows(h, (100, 60));
        while rows.last().is_some_and(|r| r.trim().is_empty()) {
            rows.pop();
        }
        rows.iter().map(|r| r.trim_end().to_string()).collect()
    }

    const STARTED: &str = "Started background job bg-1. Collect output with bash_poll {}";

    #[test]
    fn a_background_command_and_the_looks_at_it_are_one_row() {
        let _locale = crate::i18n::test_lock();
        let start = serde_json::json!({"command": "npm run e2e", "intent": "跑端到端测试"});
        let poll = serde_json::json!({"job_id": "bg-1", "wait_ms": 1000});
        for (end, row) in [
            ("ok\nstatus: exited (code 0)", "  ● 跑端到端测试"),
            (
                "boom\nstatus: exited (code 1)",
                "  ● 跑端到端测试 · 退出码 1",
            ),
        ] {
            let h = host();
            round(
                &h,
                1,
                "",
                &[("a", "bash_start", start.clone(), Some((STARTED, false)))],
            );
            assert_eq!(written(&h), ["  ● 跑端到端测试 · 后台运行中"]);
            round(
                &h,
                2,
                "",
                &[(
                    "b",
                    "bash_poll",
                    poll.clone(),
                    Some(("status: running", false)),
                )],
            );
            assert_eq!(written(&h), ["  ● 跑端到端测试 · 后台运行中"]);
            round(
                &h,
                3,
                "",
                &[("c", "bash_poll", poll.clone(), Some((end, false)))],
            );
            assert_eq!(written(&h), [row]);
        }
    }

    #[test]
    fn a_background_command_that_was_stopped_says_so_on_the_row_that_started_it() {
        let _locale = crate::i18n::test_lock();
        let start = serde_json::json!({"command": "npm run dev", "intent": "起开发服务器"});
        let job = serde_json::json!({"job_id": "bg-1", "intent": "停掉它"});
        let asked = "Requested a stop for background job bg-1 (`npm run dev`). \
                     Poll it to check its status and collect output.";
        let late = "Background job bg-1 (`npm run dev`) could not be signalled \
                    (exited (code 1)). Poll it to collect its output.";
        let gone = "bash_kill: no background job 'bg-1'";
        let running = "● 起开发服务器 · 后台运行中";
        for (said, failed, now, polled, left) in [
            (
                asked,
                false,
                "— 起开发服务器 · 已停止",
                Some("bye\nstatus: killed"),
                "— 起开发服务器 · 已停止",
            ),
            // It had ended by itself, and the answer says how.
            (
                late,
                false,
                "● 起开发服务器 · 退出码 1",
                Some("status: exited (code 1)"),
                "● 起开发服务器 · 退出码 1",
            ),
            // Nothing was stopped, and the row goes on saying so.
            (gone, true, running, None, "● 起开发服务器 · 已转到后台"),
        ] {
            for poll in [None, polled] {
                let h = host();
                h.presentation
                    .write()
                    .unwrap()
                    .set_tool_output(ToolOutput::Each);
                let step = |n: u32, name: &str, args: &serde_json::Value, said: (&str, bool)| {
                    let call = (&*n.to_string(), name, args.clone(), Some(said));
                    round(&h, n, "", &[call]);
                };
                step(1, "bash_start", &start, (STARTED, false));
                assert_eq!(written(&h)[0].trim_start(), running);
                step(2, "bash_kill", &job, (said, failed));
                let rows = written(&h);
                assert_eq!(rows[0].trim_start(), now, "{rows:?}");
                assert!(rows[1].contains("停掉它"), "a step of its own: {rows:?}");
                // The poll it asks for is told on the same row.
                if let Some(end) = poll {
                    step(3, "bash_poll", &job, (end, false));
                    assert_eq!(written(&h), rows);
                }
                h.absorb(&SessionEvent::TurnEnd {
                    turn: 1,
                    stop: atomcode_kernel::event::StopReason::Stopped,
                    error: None,
                });
                assert_eq!(written(&h)[0].trim_start(), left);
            }
        }
    }

    #[test]
    fn a_look_at_a_background_command_that_failed_is_drawn() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        let start = serde_json::json!({"command": "npm run e2e", "intent": "跑端到端测试"});
        let poll = serde_json::json!({"job_id": "bg-1"});
        round(
            &h,
            1,
            "",
            &[("a", "bash_start", start, Some((STARTED, false)))],
        );
        round(
            &h,
            2,
            "",
            &[("b", "bash_poll", poll, Some(("no such job", true)))],
        );
        let rows = written(&h);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows[1].contains("no such job"), "{rows:?}");
    }

    #[test]
    fn a_task_list_update_is_drawn_only_when_it_failed_or_everything_is_asked_for() {
        let _locale = crate::i18n::test_lock();
        let update = serde_json::json!({"action":"update","id":1,"status":"completed","intent":"勾掉第一项"});
        let h = host();
        round(
            &h,
            1,
            "",
            &[("a", "todowrite", update.clone(), Some(("ok", false)))],
        );
        assert!(written(&h).is_empty(), "{:?}", written(&h));
        h.presentation
            .write()
            .unwrap()
            .set_tool_output(ToolOutput::Head);
        assert!(
            !written(&h).is_empty(),
            "the detailed view leaves nothing out"
        );

        let h = host();
        round(
            &h,
            1,
            "",
            &[("a", "todowrite", update, Some(("no item 1", true)))],
        );
        assert!(written(&h)[0].contains("no item 1"), "{:?}", written(&h));
    }

    #[test]
    fn the_same_step_done_over_is_one_row_until_it_is_opened() {
        let _locale = crate::i18n::test_lock();
        let status = serde_json::json!({"command": "git status", "intent": "看工作区"});
        let test = serde_json::json!({"command": "cargo test", "intent": "跑测试"});
        let h = host();
        h.presentation
            .write()
            .unwrap()
            .set_tool_output(ToolOutput::Each);
        round(
            &h,
            1,
            "",
            &[("a", "bash", status.clone(), Some(("clean", false)))],
        );
        round(
            &h,
            2,
            "",
            &[("b", "bash", status.clone(), Some(("clean", false)))],
        );
        round(
            &h,
            3,
            "",
            &[("c", "bash", test.clone(), Some(("2 failed", true)))],
        );
        round(
            &h,
            4,
            "",
            &[("d", "bash", test.clone(), Some(("ok", false)))],
        );
        round(&h, 5, "", &[("e", "bash", status, Some(("clean", false)))]);
        // The retry went differently and the last look is not next to the others,
        // so each of them is something new.
        assert_eq!(
            written(&h),
            [
                "  ● 看工作区 ×2",
                "  ● 跑测试 · 失败 · 2 failed",
                "  ● 跑测试",
                "  ● 看工作区",
            ]
        );
        let size = (100, 60);
        let top = h.compose(size).part("stream").unwrap().rect.y;
        let (id, kind) = h.block_at(4, top).unwrap();
        h.toggle_block(id, kind);
        let open = written(&h);
        assert_eq!(
            open.iter().filter(|r| r.contains("$ git status")).count(),
            2,
            "both are there to read: {open:?}"
        );
        h.presentation
            .write()
            .unwrap()
            .set_tool_output(ToolOutput::Head);
        assert!(
            !written(&h).iter().any(|r| r.contains('×')),
            "{:?}",
            written(&h)
        );
    }

    #[test]
    fn a_step_running_for_a_while_says_what_it_runs_without_moving_the_reader() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        for i in 0..30 {
            round(&h, i, &format!("paragraph {i}"), &[]);
        }
        let test = serde_json::json!({"command": "cargo test", "intent": "跑测试"});
        round(&h, 30, "", &[("a", "bash", test, None)]);
        let at = |ms| h.moment.write().unwrap().now = crate::moment::Timestamp::millis(ms);
        at(5_000);
        assert!(!h.show_slow_calls(), "it has only just been seen");
        at(5_900);
        assert!(!h.show_slow_calls());
        let size = (80, 12);
        let _ = h.compose(size);
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(9);
        let before = stream_rows(&h, size);
        at(6_000);
        assert!(h.show_slow_calls());
        assert_eq!(stream_rows(&h, size), before, "the page slid");
        assert!(!h.show_slow_calls(), "once is enough");
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos::BOTTOM;
        let rows = stream_rows(&h, size);
        assert!(
            rows.iter().any(|r| r.contains("⎿ $ cargo test")),
            "{rows:?}"
        );
        assert!(rows.iter().any(|r| r.contains("跑测试 · 1s")), "{rows:?}");
        at(8_200);
        assert!(h.show_slow_calls());
        let rows = stream_rows(&h, size);
        assert!(rows.iter().any(|r| r.contains("跑测试 · 3s")), "{rows:?}");
    }

    #[test]
    fn the_time_of_a_step_is_its_own_on_any_screen() {
        let _locale = crate::i18n::test_lock();
        let logged = |at, event| LoggedEvent { seq: 1, at, event };
        let call = SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "a".into(),
                name: "bash".into(),
                arguments: r#"{"command":"cargo test","intent":"跑测试"}"#.into(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        // Ten seconds on this screen's clock are ten on the log's.
        let at = |h: &Host, ms: u64| {
            let mut moment = h.moment.write().unwrap();
            moment.now = crate::moment::Timestamp::millis(ms);
            moment.unix_ms = Some(1_000_000 + ms);
            drop(moment);
            h.show_slow_calls();
        };
        let shown = |h: &Host| written(h).into_iter().find(|r| r.contains("跑测试"));

        // The person's answer is not the step's time.
        let h = host();
        h.absorb_logged(&logged(1_000_000, call.clone()));
        at(&h, 100);
        let question = atomcode_harness::seams::Question::plain("跑吗?", &["allow", "deny"]);
        h.absorb_logged(&logged(
            1_000_200,
            SessionEvent::Asked { turn: 1, question },
        ));
        at(&h, 200);
        at(&h, 60_000);
        assert_eq!(shown(&h).unwrap(), "  ● 跑测试");
        h.absorb_logged(&logged(
            1_060_000,
            SessionEvent::Answered {
                turn: 1,
                answer: Some("allow".into()),
                by: "person".into(),
                reason: None,
            },
        ));
        at(&h, 60_100);
        at(&h, 63_100);
        assert_eq!(shown(&h).unwrap(), "  ● 跑测试 · 3s");

        // A screen that comes to it later says how long it has really been.
        let h = host();
        h.absorb_logged(&logged(1_000_000, call));
        at(&h, 60_000);
        at(&h, 61_000);
        assert_eq!(shown(&h).unwrap(), "  ● 跑测试 · 1m01s");
    }

    /// Every window of the conversation is a window of the whole of it, whatever
    /// a run has listed and wherever its rows are cut.
    #[test]
    fn a_run_cut_by_the_edge_of_the_screen_draws_the_rows_it_would_draw_whole() {
        let _locale = crate::i18n::test_lock();
        let build = |words: &str| {
            let h = host();
            round(&h, 1, words, &[]);
            for n in 2..=6 {
                look(&h, n);
            }
            round(&h, 9, "完成。", &[]);
            let stream = h.stream.read().unwrap();
            let slots = stream.slots().iter().map(|s| s.block());
            let ids: Vec<_> = slots
                .filter(|b| b.kind() == "tool_call")
                .map(|b| b.id)
                .collect();
            drop(stream);
            (h, ids)
        };
        for words in ["", "先看看。"] {
            for state in 0..4 {
                let (h, ids) = build(words);
                if state & 1 == 1 {
                    h.toggle_block(ids[0], STEPS_ROW);
                }
                if state & 2 == 2 {
                    h.toggle_block(ids[0], "tool_call");
                }
                let whole = written(&h);
                let size = (100, 7);
                h.moment.write().unwrap().scroll = crate::moment::ScrollPos::BOTTOM;
                let room = stream_rows(&h, size).len();
                assert!(room < whole.len(), "nothing is cut: {whole:?}");
                for up in 0..=whole.len() - room {
                    h.moment.write().unwrap().scroll = crate::moment::ScrollPos(up);
                    let rows: Vec<_> = stream_rows(&h, size)
                        .iter()
                        .map(|r| r.trim_end().to_string())
                        .collect();
                    let end = whole.len() - up;
                    assert_eq!(rows, whole[end - room..end], "{words:?} {state} {up}");
                }
            }
        }
    }

    #[test]
    fn a_long_change_shows_its_first_rows_and_the_rest_on_a_click() {
        let _locale = crate::i18n::test_lock();
        let body = (1..=40)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let write = serde_json::json!({"file_path": "a.txt", "content": body, "intent": "写清单"});
        let h = host();
        round(
            &h,
            1,
            "",
            &[(
                "a",
                "write_file",
                write,
                Some(("Created a.txt (300 bytes, 40 lines)", false)),
            )],
        );
        let rows = written(&h);
        assert!(rows.iter().any(|r| r.contains("line 10")), "{rows:?}");
        assert!(!rows.iter().any(|r| r.contains("line 11")), "{rows:?}");
        assert!(rows.last().unwrap().contains("30"), "{rows:?}");
        let size = (100, 60);
        let top = h.compose(size).part("stream").unwrap().rect.y;
        let (id, kind) = h.block_at(6, top + rows.len() as u16 - 1).unwrap();
        h.toggle_block(id, kind);
        assert!(
            written(&h).iter().any(|r| r.contains("line 40")),
            "{:?}",
            written(&h)
        );
    }

    #[test]
    fn a_diff_still_has_space_on_both_sides_in_each_mode() {
        let h = host();
        h.presentation
            .write()
            .unwrap()
            .set_tool_output(ToolOutput::Each);
        emit_call(&h, Some(crate::content::Outcome::Ok("ok".into())));
        let write = crate::content::ToolCallBlock::pending(
            "w",
            "write_file",
            r#"{"file_path":"z.rs","content":"fn fresh() {}"}"#,
        )
        .with(crate::content::Outcome::Ok(
            "Created z.rs (13 bytes, 1 lines)".into(),
        ));
        h.stream
            .write()
            .unwrap()
            .writer("bench")
            .emit(crate::block::Coord::default(), Arc::new(write));
        emit_call(&h, Some(crate::content::Outcome::Ok("ok".into())));
        let rows = h.transcript_lines(80, &Moment::default());
        assert!(rows[0].plain().contains("a.rs") && rows[1].plain().trim().is_empty());
        assert!(rows[2].plain().contains("WriteFile"));
        let last = rows.len() - 1;
        assert!(rows[last - 2].plain().contains("fn fresh"));
        assert!(rows[last - 1].plain().trim().is_empty() && rows[last].plain().contains("a.rs"));
    }

    #[test]
    fn two_calls_in_a_row_stay_one_stretch_of_work() {
        // The other half of the same decision: a run of tools is one thought, so
        // nothing goes between them — not a blank row, and now not a row of their
        // own each either. The run is drawn as one lid, one row once it is over.
        let h = fed();
        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        let count = rows
            .iter()
            .position(|r| r.contains("查看文件 2 次"))
            .expect("the run's lid");
        assert!(
            !rows[count + 1..count + 3]
                .iter()
                .any(|r| r.contains("ReadFile")),
            "a call of the run is still drawn under the lid: {:?}",
            &rows[count..count + 3]
        );
    }

    #[test]
    fn a_run_of_folded_calls_is_one_lid_that_says_how_many() {
        // 「合并工具块」. A run of calls is one piece of work, and four rows that
        // each said nothing are four rows of noise. Once the run is over the lid
        // says how many there were — and nothing else: the commands were on
        // screen while they ran, and the folded form is how much work there
        // was, not the last command a second time.
        let h = fed();
        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        let count = rows
            .iter()
            .position(|r| r.contains("查看文件 2 次"))
            .expect("the lid does not say how many calls there were");
        assert!(
            !rows.iter().any(|r| r.contains("ReadFile(a.rs)")),
            "the first call is still on the screen, so nothing merged:\n{rows:#?}"
        );
        // The lid is one row, and it is the count's: no command and no result
        // of the last call ride under it.
        assert!(
            !rows[count + 1..count + 3]
                .iter()
                .any(|r| r.contains("ReadFile(b.rs)") || r.contains("失败")),
            "the last call is drawn under the count: {:?}",
            &rows[count..count + 3]
        );
    }

    #[test]
    fn clicking_the_row_of_a_run_lists_its_steps_and_clicking_one_opens_it() {
        // One row stands for several steps, so the click has to hand back all of
        // them — as the rows they are, not with every output poured out at once:
        // the reader is looking for one of them.
        let _locale = crate::i18n::test_lock();
        let h = fed();
        let size = (80, 40);
        let find = |what: &str| -> Option<(u16, (BlockId, &'static str))> {
            let frame = h.compose(size);
            let part = frame.part("stream").unwrap();
            let row = part.lines.iter().position(|l| l.plain().contains(what))?;
            let y = part.rect.y + row as u16;
            Some((y, h.block_at(6, y)?))
        };
        let (at, (id, kind)) = find("查看文件 2 次 · 1 步失败 ▸").expect("the run's row");
        assert!(find("ReadFile").is_none(), "its steps are behind it");

        h.held_open_while(6, at, id, || h.toggle_block(id, kind));
        let (row, _) = find("查看文件 2 次 · 1 步失败 ▾").expect("the row stays, to close it");
        assert_eq!(row, at, "and stays where it was clicked");
        let (first, (id, kind)) = find("ReadFile(a.rs)").expect("the first step");
        let (second, _) = find("ReadFile(b.rs)").expect("the second");
        assert_eq!((first, second), (at + 1, at + 2), "a row each");
        let rows = stream_rows(&h, size);
        let indent = |what: &str| {
            let row = rows.iter().find(|r| r.contains(what)).unwrap();
            row.len() - row.trim_start().len()
        };
        assert!(indent("a.rs") > indent("查看文件"), "set in under the row");

        h.held_open_while(6, first, id, || h.toggle_block(id, kind));
        let rows = stream_rows(&h, size);
        let head = rows.iter().position(|r| r.contains("ReadFile(a.rs)"));
        assert!(
            rows[head.unwrap() + 1].contains("fn main() {}"),
            "{rows:#?}"
        );
        let second = rows.iter().position(|r| r.contains("ReadFile(b.rs)"));
        assert!(
            !rows[second.unwrap() + 1].contains("no such file"),
            "only the step that was clicked: {rows:#?}"
        );

        let (_, (id, kind)) = find("查看文件 2 次").unwrap();
        h.toggle_block(id, kind);
        assert!(find("ReadFile").is_none(), "one click puts all of it away");
        assert!(find("查看文件 2 次 · 1 步失败 ▸").is_some());
    }

    #[test]
    fn only_consecutive_calls_share_a_lid() {
        // The corpus's turns are the seam: turn 1's two calls are one lid, and
        // turn 2's lone call is drawn as itself — a lid that swallowed it would
        // report three steps over two turns' work.
        let h = fed();
        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("查看文件 2 次")),
            "turn 1's two calls are not one lid:\n{rows:#?}"
        );
        assert!(
            rows.iter().filter(|r| r.contains('▸')).count() == 1,
            "a lid swallowed a call from another turn:\n{rows:#?}"
        );
        // The lone call is drawn as itself, with no count over it.
        assert!(
            rows.iter().any(|r| r.contains("$ ")),
            "the second turn's call is missing:\n{rows:#?}"
        );
    }

    #[test]
    fn prose_between_calls_ends_the_run_and_keeps_its_place() {
        // A lid is drawn at the run's last call, so a run drawn across the
        // model's own words would lift them above the lid — said, to all
        // appearances, before any of the work around them. The prose ends the
        // run precisely so it stays in the order it happened in: call, words,
        // call — each side its own lid.
        let h = fed();
        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        let prose = rows
            .iter()
            .position(|r| r.contains("Fixed it. 中文也要能画"))
            .expect("the model's words are on screen");
        let lids_before = rows[..prose]
            .iter()
            .filter(|r| r.contains("查看文件"))
            .count();
        let lids_after = rows[prose..]
            .iter()
            .filter(|r| r.contains("查看文件"))
            .count();
        assert!(
            lids_before > 0 && lids_after == 0,
            "the prose does not sit after the turn's only run: before={lids_before} \
             after={lids_after}\n{rows:#?}"
        );
    }

    #[test]
    fn a_clean_turn_ends_normally_while_the_live_line_waits_for_members() {
        use crate::block::RenderCtx;
        use crate::i18n::{t, Msg};
        use crate::modules::live;
        let h = host();
        h.modules
            .add_view(Arc::new(Mounted::<live::Live>::new()))
            .unwrap();
        {
            let mut moment = h.moment.write().unwrap();
            moment.lead = "lead".into();
            moment.viewing = "lead".into();
            moment.model = "test-model".into();
            moment.members = vec![crate::moment::MemberNow {
                activity: crate::moment::Activity::Working,
                session: "lead/member".into(),
                ..Default::default()
            }];
        }
        let finish = |h: &Host| {
            h.absorb(&SessionEvent::TurnStart { turn: 1 });
            h.absorb_logged(&LoggedEvent {
                seq: 2,
                at: 0,
                event: SessionEvent::TurnEnd {
                    turn: 1,
                    stop: atomcode_harness::seams::StopReason::Stopped,
                    error: None,
                },
            });
        };
        let endings = |h: &Host| {
            h.stream
                .read()
                .unwrap()
                .slots()
                .iter()
                .filter(|slot| slot.block().kind() == "turn_end")
                .flat_map(|slot| slot.block().content.lines(&RenderCtx::bare(160)))
                .collect::<Vec<_>>()
        };
        finish(&h);
        let replay = host();
        finish(&replay);
        let ending = endings(&h);
        assert_eq!(
            ending,
            endings(&replay),
            "same text and style as an ordinary turn"
        );
        assert!(ending.iter().any(|line| line.plain().contains("✻ Done")));

        let frame = h.compose((160, 24));
        let waiting = t(Msg::LiveWaitingForMember { n: 1 });
        let shows_waiting = |line: &Line| line.plain().contains(waiting.as_ref());
        assert!(frame.part("live").unwrap().lines.iter().any(shows_waiting));
        assert!(!frame
            .part("status")
            .unwrap()
            .lines
            .iter()
            .any(shows_waiting));
    }

    /// The step a run test does over and over: a file read, for a reason.
    fn look(h: &Host, n: u32) {
        let args =
            serde_json::json!({"file_path": format!("{n}.rs"), "intent": format!("看第{n}个")});
        let id = format!("c{n}");
        round(h, n, "", &[(&id, "read_file", args, Some(("ok", false)))]);
    }

    #[test]
    fn a_run_lists_every_step_while_it_is_being_done_and_closes_after() {
        // What is worth watching happen is not worth reading afterwards. While
        // the turn runs every step has a row; when it ends, or something is
        // said, what is left is what the steps were for and what they came to.
        let _locale = crate::i18n::test_lock();
        let h = host();
        h.set_activity(crate::moment::Activity::Working);
        let mut all = Vec::new();
        for n in 1..=9 {
            look(&h, n);
            all.push(format!("  ● 看第{n}个"));
            assert_eq!(written(&h), all, "a row more, and none of them moves");
        }
        h.set_activity(crate::moment::Activity::Idle);
        assert_eq!(written(&h), ["  ● 看第1个", "", "    查看文件 9 次 ▸"]);

        // The same when the model says something, with the turn still running.
        h.set_activity(crate::moment::Activity::Working);
        look(&h, 10);
        assert_eq!(written(&h).len(), 10);
        round(&h, 11, "原因找到了。", &[]);
        assert_eq!(
            written(&h),
            [
                "  ● 看第1个",
                "",
                "    查看文件 10 次 ▸",
                "",
                "● 原因找到了。"
            ]
        );
    }

    #[test]
    fn a_run_is_headed_by_what_was_said_before_it_or_by_its_first_step() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        let read = |id: &'static str, failed: bool| {
            let args = serde_json::json!({"file_path": id, "intent": format!("看 {id}")});
            (id, "read_file", args, Some(("no such file", failed)))
        };
        round(&h, 1, "先看两个。", &[read("a", false), read("b", false)]);
        let patch = serde_json::json!({"patch": "…", "intent": "改三个文件"});
        round(
            &h,
            2,
            "",
            &[
                ("p", "apply_patch", patch, Some(("3 files", false))),
                read("c", false),
                read("d", true),
            ],
        );
        assert_eq!(
            written(&h),
            [
                "● 先看两个。",
                "",
                "  查看文件 2 次 ▸",
                "",
                "  ● 改三个文件",
                "",
                "  ● 看 c",
                "",
                "    查看文件 2 次 · 1 步失败 ▸",
            ]
        );
        // The dot is the run's: red for the step behind it that failed.
        let frame = h.compose((100, 60));
        let part = frame.part("stream").unwrap();
        let dot = |what: &str| {
            let row = part.lines.iter().find(|l| l.plain().contains(what));
            let spans = &row.unwrap().spans;
            spans.iter().find(|s| s.text.contains('●')).unwrap().style
        };
        assert_eq!(
            dot("看 c"),
            crate::theme::fg(crate::theme::Role::Error),
            "its first step worked, but the run did not"
        );
    }

    #[test]
    fn opening_a_run_headed_by_its_first_step_says_that_step_once() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        for n in 1..=3 {
            look(&h, n);
        }
        let size = (100, 60);
        let closed = ["  ● 看第1个", "", "    查看文件 3 次 ▸"];
        let open = [
            "  ● 看第1个",
            "",
            "    查看文件 3 次 ▾",
            "    ● 看第2个",
            "    ● 看第3个",
        ];
        assert_eq!(written(&h), closed);
        let click = |row: u16| {
            let y = h.compose(size).part("stream").unwrap().rect.y + row;
            let (id, kind) = h.block_at(6, y).unwrap();
            h.held_open_while(6, y, id, || h.toggle_block(id, kind));
        };
        // Either row of a closed run opens it; the row with the arrow closes it.
        for row in [0, 2] {
            click(row);
            assert_eq!(written(&h), open);
            click(2);
            assert_eq!(written(&h), closed);
        }
        // Open, the heading is that step, and answers like the ones under it.
        click(0);
        click(0);
        let rows = written(&h);
        assert_eq!(rows[0], open[0]);
        assert!(rows[1].contains("ReadFile(1.rs)"), "{rows:?}");
        assert_eq!(rows[rows.len() - 4..], open[1..], "{rows:?}");
    }

    #[test]
    fn a_step_done_over_takes_one_row_while_the_run_goes_on() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        h.set_activity(crate::moment::Activity::Working);
        look(&h, 1);
        for n in 2..=4 {
            let args = serde_json::json!({"command": "make test", "intent": "运行测试"});
            let id = format!("t{n}");
            round(&h, n, "", &[(&id, "bash", args, Some(("ok", false)))]);
        }
        look(&h, 5);
        let rows = ["  ● 看第1个", "  ● 运行测试 ×3", "  ● 看第5个"];
        assert_eq!(written(&h), rows);
        // Opening it is about that step, and does not keep the run open.
        let y = h.compose((100, 60)).part("stream").unwrap().rect.y + 1;
        let (id, kind) = h.block_at(6, y).unwrap();
        assert_eq!(kind, "tool_call");
        h.toggle_block(id, kind);
        assert!(written(&h).iter().any(|r| r.contains("$ make test")));
        h.toggle_block(id, kind);
        assert_eq!(written(&h), rows);
        h.set_activity(crate::moment::Activity::Idle);
        assert_eq!(
            written(&h),
            ["  ● 看第1个", "", "    查看文件 2 次 · 运行命令 3 次 ▸"]
        );
    }

    #[test]
    fn a_step_still_running_is_never_behind_the_row_of_its_run() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        h.set_activity(crate::moment::Activity::Working);
        let args = |n: u32| serde_json::json!({"command": format!("make {n}"), "intent": format!("第{n}步")});
        round(&h, 1, "", &[("slow", "bash", args(0), None)]);
        h.moment.write().unwrap().now = crate::moment::Timestamp::millis(1);
        h.show_slow_calls();
        h.moment.write().unwrap().now = crate::moment::Timestamp::millis(3_000);
        assert!(h.show_slow_calls());
        for n in 1..=5 {
            let id = format!("c{n}");
            round(
                &h,
                n + 1,
                "",
                &[(&id, "bash", args(n), Some(("ok", false)))],
            );
        }
        assert_eq!(
            written(&h),
            [
                "  ● 第0步 · 2s",
                "    ⎿ $ make 0",
                "  ● 第1步",
                "  ● 第2步",
                "  ● 第3步",
                "  ● 第4步",
                "  ● 第5步",
            ]
        );
        // Words after it do not make it history.
        round(&h, 9, "先说一句。", &[]);
        assert_eq!(
            written(&h),
            [
                "  ● 第0步 · 2s",
                "    ⎿ $ make 0",
                "",
                "    运行命令 6 次 ▸",
                "",
                "● 先说一句。",
            ]
        );
    }

    #[test]
    fn a_command_left_in_the_background_stays_listed_when_its_run_closes() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        h.set_activity(crate::moment::Activity::Working);
        for n in 1..=3 {
            let args = serde_json::json!({"command": format!("serve {n}"), "intent": format!("启动服务{n}")});
            let id = format!("s{n}");
            let started = STARTED.replace("bg-1", &format!("bg-{n}"));
            round(
                &h,
                n,
                "",
                &[(&id, "bash_start", args, Some((&started, false)))],
            );
        }
        for n in 4..=9 {
            let args =
                serde_json::json!({"command": format!("make {n}"), "intent": format!("第{n}步")});
            let id = format!("c{n}");
            round(&h, n, "", &[(&id, "bash", args, Some(("ok", false)))]);
        }
        assert_eq!(written(&h).len(), 9, "each of them while they are done");
        round(&h, 10, "都好了。", &[]);
        assert_eq!(
            written(&h),
            [
                "  ● 启动服务1 · 后台运行中",
                "",
                "    运行命令 9 次 ▸",
                "    ● 启动服务2 · 后台运行中",
                "    ● 启动服务3 · 后台运行中",
                "",
                "● 都好了。",
            ]
        );
    }

    #[test]
    fn the_steps_of_a_turn_taken_back_are_one_dim_row() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        let read = |id: &'static str| {
            let args = serde_json::json!({"file_path": id, "intent": format!("看 {id}")});
            (id, "read_file", args, Some(("ok", false)))
        };
        round(&h, 1, "先看看。", &[read("a"), read("b"), read("c")]);
        h.presentation
            .write()
            .unwrap()
            .set_undone([1].into(), Default::default());
        assert_eq!(written(&h).last().unwrap(), "  查看文件 3 次 ▸");
        let frame = h.compose((100, 60));
        let part = frame.part("stream").unwrap();
        let row = part.lines.iter().find(|l| l.plain().contains("查看文件"));
        let muted = crate::theme::fg(crate::theme::Role::Muted);
        for span in &row.unwrap().spans {
            assert!(
                span.text.trim().is_empty() || span.style == muted,
                "{span:?}"
            );
        }
        let y = part.rect.y
            + part
                .lines
                .iter()
                .position(|l| l.plain().contains("查看文件"))
                .unwrap() as u16;
        let (id, kind) = h.block_at(6, y).unwrap();
        h.toggle_block(id, kind);
        assert_eq!(written(&h).iter().filter(|r| r.contains("看 ")).count(), 3);
    }

    #[test]
    fn a_step_opened_while_the_run_goes_on_stays_open() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        h.set_activity(crate::moment::Activity::Working);
        let step = |n: u32| {
            let args =
                serde_json::json!({"command": format!("make {n}"), "intent": format!("第{n}步")});
            let id = format!("c{n}");
            let said = format!("output {n}");
            round(&h, n, "", &[(&id, "bash", args, Some((&said, false)))]);
        };
        step(1);
        let size = (100, 60);
        let top = h.compose(size).part("stream").unwrap().rect.y;
        let (id, kind) = h.block_at(6, top).unwrap();
        h.toggle_block(id, kind);
        for n in 2..=9 {
            step(n);
        }
        h.set_activity(crate::moment::Activity::Idle);
        let rows = written(&h);
        assert_eq!(rows.first().unwrap(), "  ● 第1步", "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("output 1")), "{rows:?}");
        assert_eq!(rows.last().unwrap(), "    运行命令 9 次 ▸", "{rows:?}");
        assert!(!rows.iter().any(|r| r.contains("第2步")), "{rows:?}");
    }

    #[test]
    fn files_changed_by_a_patch_are_not_behind_the_row_of_a_run() {
        let _locale = crate::i18n::test_lock();
        let h = host();
        let read = |id: &'static str| {
            let args = serde_json::json!({"file_path": id, "intent": format!("看 {id}")});
            (id, "read_file", args, Some(("ok", false)))
        };
        let patch = serde_json::json!({"patch": "…", "intent": "改三个文件"});
        round(
            &h,
            1,
            "",
            &[
                read("a.rs"),
                read("b.rs"),
                ("p", "apply_patch", patch, Some(("3 files", false))),
                read("c.rs"),
                read("d.rs"),
            ],
        );
        assert_eq!(
            written(&h),
            [
                "  ● 看 a.rs",
                "",
                "    查看文件 2 次 ▸",
                "",
                "  ● 改三个文件",
                "",
                "  ● 看 c.rs",
                "",
                "    查看文件 2 次 ▸"
            ]
        );
    }

    /// Where the session works is the host's answer, not the process's: once
    /// it is in, the status row says it and a shell call's `cd` into it is left
    /// out. A switch to another session forgets it until that one's answer
    /// comes, so a `cd` is never hidden on the strength of the wrong directory.
    #[test]
    fn a_cd_into_the_sessions_own_directory_is_left_out_once_the_host_has_said_it() {
        let h = host();
        let bash = |id: &str| SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: id.into(),
                name: "bash".into(),
                arguments: format!(r#"{{"command":"cd /work/b && make {id}"}}"#),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        let rows = |h: &Host| -> String {
            h.compose((100, 40))
                .part("stream")
                .expect("the conversation")
                .lines
                .iter()
                .map(|l| l.plain())
                .collect::<Vec<_>>()
                .join("\n")
        };
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        // Not yet said: the `cd` stays.
        h.absorb(&bash("one"));
        assert!(
            rows(&h).contains("$ cd /work/b && make one"),
            "{}",
            rows(&h)
        );

        h.set_session_dir("/work/b");
        assert_eq!(h.moment.read().unwrap().cwd, "/work/b");
        h.absorb(&bash("two"));
        let drawn = rows(&h);
        assert!(drawn.contains("$ make two"), "{drawn}");
        assert!(!drawn.contains("cd /work/b && make two"), "{drawn}");

        // Another session: nothing is known about where it works yet.
        h.switch_session();
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.absorb(&bash("three"));
        assert!(
            rows(&h).contains("$ cd /work/b && make three"),
            "{}",
            rows(&h)
        );
    }

    /// A `!` command waiting to ride the next message ran for the session on
    /// screen; when another session takes its place — a `/cd`, a resume — the
    /// next message goes there, and the command does not go with it. And the
    /// words the person typed, not the command that rode along, are what ↑
    /// brings back.
    #[test]
    fn a_shell_command_does_not_ride_into_another_session() {
        let h = host();
        h.moment
            .write()
            .unwrap()
            .pending_context
            .push(crate::shell::as_context("rm -rf a.html", ""));
        h.switch_session();
        assert!(h.moment.read().unwrap().pending_context.is_empty());

        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.absorb(&SessionEvent::UserMessage {
            turn: 1,
            text: format!("{}\n\n看看", crate::shell::as_context("ls", "a")),
            images: Vec::new(),
        });
        assert_eq!(
            h.moment.read().unwrap().history.last().map(String::as_str),
            Some("看看")
        );
    }

    /// The Usage page's figures belong to the session that collected them: a
    /// `/cd` or resume takes a new session in, and the previous conversation's
    /// allowance must not ride into it. A stale `fetched_at` inside the TTL would
    /// let the next session's reopen RIDE the old figures (the freshness contract
    /// re-asks only a stale/absent/failed page), drawing one conversation's
    /// usage over another's — so `switch_session` clears the page outright.
    #[test]
    fn switching_session_clears_the_usage_page_so_another_session_does_not_ride_it() {
        let h = host();
        // A collected page with a fresh stamp — the exact shape the reopen
        // contract would otherwise ride.
        h.moment.write().unwrap().usage = Some(crate::settings::UsagePage {
            fetched_at: Some(tokio::time::Instant::now()),
            ..Default::default()
        });
        assert!(h.moment.read().unwrap().usage.is_some());
        h.switch_session();
        assert!(
            h.moment.read().unwrap().usage.is_none(),
            "a session switch must clear the Usage page, not carry it over"
        );
    }

    /// An approval auto mode answered draws nothing: nobody was asked, and
    /// `→ 允许一次` under every call read as a choice the person had made. The
    /// same approval answered by a person is still drawn.
    #[test]
    fn an_approval_auto_mode_answered_is_not_drawn_as_a_persons_choice() {
        let drawn = |by: &str| -> String {
            let h = host();
            h.absorb(&SessionEvent::TurnStart { turn: 1 });
            h.absorb(&SessionEvent::Asked {
                turn: 1,
                question: atomcode_harness::seams::Question {
                    prompt: "edit_file (outside the workspace) /x/y.rs".into(),
                    options: vec![atomcode_harness::seams::Answer::labelled(
                        atomcode_harness::seams::ANSWER_ALLOW,
                        "allow once",
                    )],
                    asker: None,
                    about: None,
                },
            });
            h.absorb(&SessionEvent::Answered {
                turn: 1,
                answer: Some(atomcode_harness::seams::ANSWER_ALLOW.into()),
                by: by.into(),
                reason: None,
            });
            h.compose((100, 30))
                .part("stream")
                .expect("the conversation")
                .lines
                .iter()
                .map(|l| l.plain())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let auto = drawn(atomcode_harness::seams::ANSWERED_BY_MODE);
        assert!(!auto.contains("outside the workspace"), "{auto}");
        let person = drawn("the person at the terminal");
        assert!(person.contains("outside the workspace"), "{person}");
        assert!(person.contains("→"), "{person}");
    }

    #[test]
    fn a_call_added_to_a_run_takes_the_lid_with_it() {
        // The row index keeps a settled slot's measurement across frames —
        // that is what makes scrolling cheap — and a lid's slot used to ride
        // that cache: the run grew, the lid moved to the new last call, and
        // the old slot kept drawing the lid it had been measured with. The
        // screen showed two rows, for two steps and for three, over one run. The index
        // reuses a run only while its geometry matches, so the lid must land on the new last
        // call alone — after a compose has already drawn the shorter run.
        let h = host();
        let call = |id: &str| SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: id.into(),
                name: "read_file".into(),
                arguments: format!(r#"{{"file_path":"{id}.rs"}}"#),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        let result = |id: &str| SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: id.into(),
            content: "ok".into(),
            is_error: false,
            images: Vec::new(),
        };
        h.absorb(&call("c1"));
        h.absorb(&result("c1"));
        h.absorb(&call("c2"));
        h.absorb(&result("c2"));
        let _ = h.compose((80, 40));

        let measured = h.row_index.lock().unwrap().measurements;
        for _ in 0..10 {
            h.compose((80, 40));
        }
        assert_eq!(
            h.row_index.lock().unwrap().measurements,
            measured,
            "an unchanged settled tool group must reuse its measured geometry"
        );

        // The run grows by one call — the exact mutation the reuse missed.
        h.absorb(&call("c3"));
        h.absorb(&result("c3"));

        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        let lids: Vec<&String> = rows.iter().filter(|r| r.contains("查看文件")).collect();
        assert_eq!(
            lids.len(),
            1,
            "the old lid outlived the run it stood for:\n{rows:#?}"
        );
        assert!(
            lids[0].contains("查看文件 3 次"),
            "the lid is not the run's new shape: {rows:?}"
        );
    }

    /// A thought between two calls does not end the run.
    ///
    /// The reader cannot see the thought: reasoning is hidden, so it draws no
    /// rows and is not a seam in what was done. Treating it as one — which is
    /// what the scan did, whatever its comment said — put *every* call of a
    /// working session behind a lid of its own: the model thinks before each
    /// call, so four calls that ran back to back were drawn as four rows that
    /// each said `1`.
    #[test]
    fn a_hidden_thought_between_two_calls_does_not_break_the_run() {
        let h = host();
        let call = |round: u32, id: &str| SessionEvent::AssistantMessage {
            turn: 1,
            round,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: id.into(),
                name: "bash".into(),
                arguments: r#"{"command":"ls"}"#.into(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        h.absorb(&call(1, "c1"));
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 31,
            call_id: "c1".into(),
            content: "a.rs".into(),
            is_error: false,
            images: Vec::new(),
        });
        // The working between the two calls, as it really arrives: a reasoning
        // chunk, then the message that made the call.
        h.absorb(&SessionEvent::AssistantChunk {
            turn: 1,
            round: 2,
            delta: "hmm".into(),
            reasoning: true,
        });
        h.absorb(&call(2, "c2"));
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 2,
            call_id: "c2".into(),
            content: "a.rs".into(),
            is_error: false,
            images: Vec::new(),
        });

        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        // The premise, or the test guards nothing: the thought is on no row.
        assert!(
            !rows.iter().any(|r| r.contains("思考")),
            "reasoning is on screen, so this is not the case under test:\n{rows:#?}"
        );
        let drawn: Vec<&String> = rows.iter().filter(|r| r.contains("$ ls")).collect();
        assert!(
            drawn.len() == 1 && drawn[0].contains("×2"),
            "the run was cut in two by a block nobody can see:\n{rows:#?}"
        );
    }

    #[test]
    fn the_tool_output_modes_step_in_a_cycle_of_three() {
        // `Group → Head → Each → Group`. The first press opens everything; the
        // last has to come back round, or a person who overshot could not get
        // back without restarting the screen.
        let h = fed();
        let mode = |h: &Host| h.presentation.read().unwrap().tool_output();
        assert_eq!(mode(&h), crate::host::ToolOutput::Group, "the default");
        h.presentation.write().unwrap().toggle("tool_call");
        assert_eq!(mode(&h), crate::host::ToolOutput::Head);
        h.presentation.write().unwrap().toggle("tool_call");
        assert_eq!(mode(&h), crate::host::ToolOutput::Each);
        h.presentation.write().unwrap().toggle("tool_call");
        assert_eq!(
            mode(&h),
            crate::host::ToolOutput::Group,
            "back to the start"
        );
    }

    #[test]
    fn head_previews_a_long_call_and_clicks_walk_the_three_shapes() {
        // The Head mode keeps most of a long call on screen — the first and
        // last twenty rows with a muted fold note between — and the click
        // walks preview → full → folded → preview, so a reader who opened a
        // call can still get back to the summary a further click away.
        let h = host();
        h.presentation
            .write()
            .unwrap()
            .set_tool_output(crate::host::ToolOutput::Head);
        let call = SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: r#"{"command":"seq 1 60"}"#.into(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        let result = SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "c1".into(),
            content: (1..=60)
                .map(|n| format!("row {n}"))
                .collect::<Vec<_>>()
                .join("\n"),
            is_error: false,
            images: Vec::new(),
        };
        h.absorb(&call);
        h.absorb(&result);

        let frame = h.compose((80, 80));
        let lines = &frame.part("stream").expect("the conversation").lines;
        let rows: Vec<String> = lines.iter().map(|l| l.plain()).collect();
        assert!(
            rows.iter()
                .any(|r| r.contains("已折叠") && r.contains("点击展开")),
            "the fold note is not on screen:\n{rows:#?}"
        );
        // And it says "click here" the way every folded row does: in the
        // terminal's own ink, not the muted grey that read as more of the
        // call's output.
        let note = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.text.contains("已折叠"))
            .expect("the fold note");
        assert_eq!(
            note.style.fg, None,
            "the fold note is in the terminal's own ink, not the muted grey"
        );
        assert!(
            rows.iter().any(|r| r.contains("row 60")),
            "the tail rows are not shown:\n{rows:#?}"
        );
        let clipped = rows.iter().filter(|r| r.contains("row ")).count();
        assert!(
            clipped < 60,
            "the call is drawn whole, not previewed: {clipped} rows"
        );

        // Click: preview → full. `row 40` — mid-body, folded away before —
        // appears.
        let id = {
            let stream = h.stream.read().unwrap();
            stream.slots()[0].block().id
        };
        h.toggle_block(id, "tool_call");
        let rows: Vec<String> = h
            .compose((80, 80))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("row 40")),
            "the call did not open whole on the click:\n{rows:#?}"
        );
        assert!(
            !rows.iter().any(|r| r.contains("已折叠")),
            "the fold note outlived the opened call:\n{rows:#?}"
        );

        // Click again: full → folded (one summary row).
        h.toggle_block(id, "tool_call");
        let rows: Vec<String> = h
            .compose((80, 80))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("seq 1 60")),
            "the summary row is gone:\n{rows:#?}"
        );
        assert!(
            !rows.iter().any(|r| r.contains("row 40")),
            "the call is still whole after the second click:\n{rows:#?}"
        );

        // Click a third time: folded → preview, the mode's default shape.
        h.toggle_block(id, "tool_call");
        let rows: Vec<String> = h
            .compose((80, 80))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("已折叠")),
            "the call did not come back as a preview:\n{rows:#?}"
        );
    }

    #[test]
    fn a_head_preview_of_a_write_opens_without_folding_away_the_diff() {
        let h = host();
        h.presentation
            .write()
            .unwrap()
            .set_tool_output(ToolOutput::Head);
        let source: String = (0..405).map(|n| format!("line-{n}\n")).collect();
        let write = crate::content::ToolCallBlock::pending(
            "c",
            "write_file",
            serde_json::json!({"file_path": "big.rs", "content": source}).to_string(),
        )
        .with(crate::content::Outcome::Ok(
            "Overwrote big.rs (was 1000 lines, now 405 lines, -595)\n\
             ⚠ WARNING: file shrank by 60%."
                .into(),
        ));
        h.stream
            .write()
            .unwrap()
            .writer("bench")
            .emit(crate::block::Coord::default(), Arc::new(write));
        let size = (80, 60);
        let frame = h.compose(size);
        let stream = frame.part("stream").unwrap();
        assert!(stream
            .lines
            .iter()
            .any(|l| l.plain().contains("WARNING: file shrank")));
        let seam = stream
            .lines
            .iter()
            .position(|l| l.plain().contains("点击展开"))
            .unwrap();
        let (id, kind) = h.block_at(2, stream.rect.y + seam as u16).unwrap();
        let rows = || {
            h.transcript_lines(80, &Moment::default())
                .into_iter()
                .map(|r| r.plain())
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(!rows().contains("line-212"));
        h.toggle_block(id, kind);
        assert!(rows().contains("line-212"));
        assert!(h.reading_text(&Moment::default()).contains(&source));
        h.toggle_block(id, kind);
        assert!(rows().contains("点击展开") && rows().contains("line-399"));
    }

    #[test]
    fn each_draws_one_row_a_call_and_merges_nothing() {
        // The mode that used to be unspellable. `Folded` meant both "one row
        // each" and "one lid for the run", so asking for the first got the
        // second. Two calls have to be two rows here, and no count anywhere.
        let h = fed();
        h.presentation
            .write()
            .unwrap()
            .set_tool_output(crate::host::ToolOutput::Each);
        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            !rows.iter().any(|r| r.contains("查看文件")),
            "a lid over the run, in the mode that is about drawing each call:\n{rows:#?}"
        );
        for subject in ["ReadFile(a.rs)", "ReadFile(b.rs)"] {
            assert!(
                rows.iter().any(|r| r.contains(subject)),
                "`{subject}` is not on a row of its own:\n{rows:#?}"
            );
        }
    }

    #[test]
    fn a_lid_does_not_count_a_page_with_nothing_to_read_as_a_failure() {
        let lid = |first: &str| {
            let h = host();
            for (id, content, is_error) in [("c1", first, true), ("c2", "ok", false)] {
                h.absorb(&SessionEvent::AssistantMessage {
                    turn: 1,
                    round: 1,
                    text: String::new(),
                    reasoning: String::new(),
                    tool_calls: vec![atomcode_kernel::tool::ToolCall {
                        id: id.into(),
                        name: "web_fetch".into(),
                        arguments: format!(r#"{{"url":"https://x.example/{id}"}}"#),
                    }],
                    reasoning_blocks: Vec::new(),
                    meta: None,
                });
                h.absorb(&SessionEvent::ToolResultLogged {
                    turn: 1,
                    round: 1,
                    call_id: id.into(),
                    content: content.into(),
                    is_error,
                    images: Vec::new(),
                });
            }
            h.compose((80, 40))
                .part("stream")
                .expect("the conversation")
                .lines
                .iter()
                .map(|l| l.plain())
                .find(|r| r.contains("查网页 2 次"))
                .expect("one row for both calls")
        };
        let unread = lid("web_fetch: page fetched but no readable text at https://x.example/c1.");
        assert!(!unread.contains("失败"), "{unread}");
        let broken = lid("web_fetch: HTTP 503 from https://x.example/c1");
        assert!(broken.contains("1 步失败"), "{broken}");
    }

    fn parallel_reads(first_fails: bool) -> Host {
        let h = host();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: ["c1", "c2"]
                .into_iter()
                .map(|id| atomcode_kernel::tool::ToolCall {
                    id: id.into(),
                    name: "read_file".into(),
                    arguments: format!(r#"{{"file_path":"{id}.rs"}}"#),
                })
                .collect(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        for (id, is_error) in [("c1", first_fails), ("c2", false)] {
            h.absorb(&SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: id.into(),
                content: if is_error { "boom" } else { "ok" }.into(),
                is_error,
                images: Vec::new(),
            });
        }
        h
    }

    #[test]
    fn the_row_of_a_run_says_how_many_of_its_steps_failed() {
        let _locale = crate::i18n::test_lock();
        let h = parallel_reads(true);
        h.set_activity(crate::moment::Activity::Working);
        let live = stream_rows(&h, (80, 40)).join("\n");
        assert!(
            live.contains("ReadFile(c1.rs) · 失败") && live.contains("ReadFile(c2.rs)"),
            "{live}"
        );

        h.set_activity(crate::moment::Activity::Idle);
        assert!(stream_rows(&h, (80, 40))
            .iter()
            .any(|r| r.contains("查看文件 2 次 · 1 步失败")));
        assert!(stream_rows(&h, (12, 40)).join("\n").contains("1 步失败"));
    }

    #[test]
    fn browser_and_generic_activity_runs_keep_turns_and_expansion_together() {
        let h = host();
        let calls = [
            (1, "mcp__browser-use__navigate"),
            (1, "mcp__browser-use__click"),
            (1, "mcp__external__screenshot"),
            (1, "mcp__external__click"),
            (1, "read_file"),
            (1, "mcp__browser-use-evil__click"),
            (2, "mcp__external__click"),
            (3, "mcp__external__click"),
        ];
        for (i, (turn, name)) in calls.into_iter().enumerate() {
            let id = format!("activity-{i}");
            h.absorb(&SessionEvent::AssistantMessage {
                turn,
                round: 1,
                text: String::new(),
                reasoning: String::new(),
                tool_calls: vec![atomcode_kernel::tool::ToolCall {
                    id: id.clone(),
                    name: name.into(),
                    arguments: "{}".into(),
                }],
                reasoning_blocks: Vec::new(),
                meta: None,
            });
            h.absorb(&SessionEvent::ToolResultLogged {
                turn,
                round: 1,
                call_id: id,
                content: format!("detail-{i}"),
                is_error: i == 0,
                images: Vec::new(),
            });
        }
        let stream = h.stream.read().unwrap();
        let slots = stream.slots();
        let pres = h.presentation.read().unwrap();
        let ids: Vec<_> = slots
            .iter()
            .filter(|slot| slot.block().content.as_tool_call().is_some())
            .map(|slot| slot.block().id)
            .collect();
        assert_eq!(ids.len(), 8);
        assert_eq!(run_around(&stream, &pres, ids[0]), ids[0..6]);
        assert_eq!(run_around(&stream, &pres, ids[4]), ids[0..6]);
        assert_eq!(run_around(&stream, &pres, ids[6]), vec![ids[6]]);
        assert_eq!(run_around(&stream, &pres, ids[7]), vec![ids[7]]);
        drop(pres);
        drop(stream);
        let rows = h.compose((100, 60)).rows().join("\n");
        assert!(
            rows.contains("查看文件 1 次 · 操作浏览器 2 次 · 其他 3 步 · 1 步失败"),
            "{rows}"
        );
        h.toggle_block(ids[5], STEPS_ROW);
        h.toggle_block(ids[0], "tool_call");
        h.toggle_block(ids[1], "tool_call");
        let expanded = h.compose((100, 80)).rows().join("\n");
        assert!(expanded.contains("detail-0"), "{expanded}");
        assert!(expanded.contains("detail-1"), "{expanded}");
        assert!(!expanded.contains("⎿ detail-5"), "{expanded}");
    }

    #[test]
    fn interrupted_mcp_actions_remain_individually_visible() {
        let h = host();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: ["first", "second"]
                .into_iter()
                .map(|id| atomcode_kernel::tool::ToolCall {
                    id: id.into(),
                    name: "mcp__external__click".into(),
                    arguments: "{}".into(),
                })
                .collect(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        h.absorb(&SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_harness::seams::StopReason::Cancelled,
            error: None,
        });
        let stream = h.stream.read().unwrap();
        let calls: Vec<_> = stream
            .slots()
            .iter()
            .map(|slot| slot.block())
            .filter(|block| block.content.as_tool_call().is_some())
            .collect();
        assert_eq!(calls.len(), 2);
        assert!(calls
            .iter()
            .all(|block| block.content.as_tool_call().unwrap().is_interrupted()));
        assert!(calls.iter().all(|block| !behind_a_lid(block)));
    }

    #[test]
    fn a_single_call_is_not_a_run_of_one() {
        // `运行命令 1 次` says less than the step does. The count only exists where
        // there is something to count.
        let h = fed();
        let rows = h.compose((80, 40)).rows().join("\n");
        assert!(
            rows.contains("$ ") && !rows.contains("运行命令"),
            "a count over a single call:\n{rows}"
        );
    }

    /// A call is its one-row lid from the moment it opens, and the result lands
    /// on that same row.
    ///
    /// It used to open expanded and recede once the result was in: `● ReadFile(a.rs)`
    /// over a `⎿ 运行中` gutter row, collapsing to one row on the result. For a
    /// call that finishes in tens of milliseconds that is a shape that arrives
    /// and leaves inside one frame — drawn and collapsed again before either form
    /// could be read, which is what a fast `bash` looked like. Judged as the two
    /// heights, because the flicker *is* a height that moves: nothing else here
    /// can see it.
    #[test]
    fn a_call_is_its_lid_from_the_moment_it_opens() {
        let h = host();
        let size = (64, 40);
        let call = SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: r#"{"file_path":"a.rs"}"#.into(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        };
        h.absorb(&call);
        let running = h.compose(size).rows();
        assert!(
            !running.iter().any(|r| r.contains('⎿')),
            "a running call is its one row, not an expanded block:\n{running:#?}"
        );
        assert!(
            running
                .iter()
                .any(|r| r.contains("ReadFile(a.rs)") && r.contains("运行中")),
            "and that row says what is running:\n{running:#?}"
        );
        let running_height = h.stream_height(size, &h.moment.read().unwrap().clone());

        // The result lands — on the row that was already there.
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "c1".into(),
            content: "fn main() {}".into(),
            is_error: false,
            images: Vec::new(),
        });
        let done = h.compose(size).rows();
        assert!(
            !done.iter().any(|r| r.contains('⎿')),
            "the result does not open the call up:\n{done:#?}"
        );
        assert!(
            done.iter()
                .any(|r| r.contains("ReadFile(a.rs)") && r.contains("fn main")),
            "it lands on the same row, which now carries it:\n{done:#?}"
        );
        assert_eq!(
            h.stream_height(size, &h.moment.read().unwrap().clone()),
            running_height,
            "and the row is the same height, which is the flicker this is about"
        );
    }

    /// A folded call the model explained draws the reason and nothing else, and
    /// the scroll counts that one row.
    ///
    /// The pair of facts is the point. The painter and `stream_height` are
    /// different walks over the same slots, and the count was a constant `1` while
    /// every folded block was one row; the moment one draws two, a constant there
    /// is the ghost-row class of bug this file keeps paying for — the terminal
    /// writes a row the arithmetic never reserved, and what comes after lands on
    /// top of it.
    ///
    /// Asserted as a delta on the same host, so it cannot be satisfied by a
    /// fixture that changed size: the only difference between the two measurements
    /// is which call it holds.
    #[test]
    fn a_folded_call_that_states_its_reason_is_counted_at_the_row_it_draws() {
        let explained =
            || host_with_one_call(r#"{"file_path":"a.rs","intent":"checking what main does"}"#);
        let silent = || host_with_one_call(r#"{"file_path":"a.rs"}"#);
        let size = (80u16, 24u16);
        let height = |h: &Host| h.stream_height(size, &h.moment.read().unwrap().clone());

        // The control first: with no reason the call is one row, which is what it
        // was before any of this existed.
        let h = silent();
        let quiet = h.compose(size).rows();
        assert_eq!(
            quiet.iter().filter(|r| r.contains("ReadFile")).count(),
            1,
            "an unexplained call still folds to one row:\n{quiet:#?}"
        );

        let h = explained();
        // The stream region, not `rows()`: `rows()` is the whole frame, and the
        // status bar and the input box are not part of the call.
        let frame = h.compose(size);
        let written: Vec<String> = frame
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .filter(|r| !r.trim().is_empty())
            .collect();
        assert_eq!(
            written.len(),
            1,
            "a folded call with a reason draws one row: {written:#?}"
        );
        assert!(
            written[0].contains("checking what main does"),
            "the reason is the first: {written:#?}"
        );

        // And the sum agrees with the picture. Asserted against the silent call
        // rather than as an absolute row count: a number here would be a second
        // copy of the block's height.
        //
        // A row the count misses is a row out of reach at the bottom of the
        // scroll — the thing this file's `stream_height` notes go on about.
        let quiet = silent();
        assert_eq!(
            height(&h),
            height(&quiet),
            "the reason takes the row the name had, and the sum says otherwise: {} \
             explained vs {} silent",
            height(&h),
            height(&quiet)
        );
    }

    /// What the person answered is not merged behind a run's lid: the lid says
    /// how much work the agent did, and a decision the person made is not work
    /// to be counted — it is the one row in the run they wrote.
    #[test]
    fn a_question_between_calls_is_not_behind_their_lid() {
        let h = host();
        let call = |id: &str, name: &str, arguments: &str| atomcode_kernel::tool::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        };
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![
                call("c1", "read_file", r#"{"path":"a.rs"}"#),
                call("c2", "read_file", r#"{"path":"b.rs"}"#),
                call(
                    "c3",
                    "request_user_input",
                    r#"{"question":"现在推吗?","options":[{"label":"推"}]}"#,
                ),
                call("c4", "read_file", r#"{"path":"c.rs"}"#),
            ],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        for (id, content) in [
            ("c1", "a"),
            ("c2", "b"),
            ("c3", r#"User selected: "推""#),
            ("c4", "c"),
        ] {
            h.absorb(&SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: id.into(),
                content: content.into(),
                is_error: false,
                images: Vec::new(),
            });
        }
        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("现在推吗? → 推")),
            "the answer is not on the screen:\n{rows:#?}"
        );
        assert!(
            rows.iter().any(|r| r.contains("查看文件 2 次")),
            "the calls before it are not their own lid:\n{rows:#?}"
        );
        assert!(
            !rows
                .iter()
                .any(|r| r.contains("查看文件 3 次") || r.contains("查看文件 4 次")),
            "a lid swallowed the question:\n{rows:#?}"
        );
    }

    #[test]
    fn an_edit_mismatch_is_short_by_default_and_opens_without_losing_detail() {
        let h = host();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "edit-mismatch".into(),
                name: "edit_file".into(),
                arguments: r#"{"file_path":"a.md"}"#.into(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1, round: 1, call_id: "edit-mismatch".into(),
            content: "edit_file: old_string not found in a.md. The file was NOT modified.\nCURRENT FILE DETAIL".into(),
            is_error: true, images: Vec::new(),
        });
        let shown = stream_rows(&h, (120, 40)).join("\n");
        assert!(shown.contains("原文未匹配"), "{shown}");
        assert!(!shown.contains("CURRENT FILE DETAIL"), "{shown}");
        let id = h
            .stream
            .read()
            .unwrap()
            .slots()
            .iter()
            .find(|slot| slot.block().content.as_tool_call().is_some())
            .unwrap()
            .block()
            .id;
        h.presentation.write().unwrap().set_block(id, false);
        let shown = stream_rows(&h, (120, 40)).join("\n");
        assert!(shown.contains("CURRENT FILE DETAIL"), "{shown}");
    }

    #[test]
    fn prompt_header_follows_the_visible_turn_and_is_not_transcript_content() {
        let h = host();
        h.set_history_layout_rows(Some(10));
        let say = |turn, text: &str| {
            h.absorb(&SessionEvent::UserMessage {
                turn,
                text: text.into(),
                images: Vec::new(),
            })
        };
        let answer = |turn| {
            h.absorb(&SessionEvent::AssistantMessage {
                turn,
                round: 1,
                text: (0..40).map(|n| format!("answer {n}\n")).collect(),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            })
        };
        say(1, "First question");
        answer(1);
        let shell_context = crate::shell::as_context("ls", &"command output ".repeat(100));
        say(
            2,
            &format!("{shell_context}\n\nSecond question\nwith long details"),
        );
        answer(2);
        let frame = h.compose((40, 15));
        let header = frame
            .part("stream.prompt")
            .expect("long turn pins its prompt");
        assert_eq!(header.lines.len(), 1);
        assert!(header.lines[0].plain().contains("Second question"));
        assert!(!header.lines[0].plain().contains("<bash-"));
        assert!(
            h.row_index.lock().unwrap().loaded_start > 0,
            "the input header remains available even outside the measured history tail"
        );
        assert!(h.compose((15, 15)).part("stream.prompt").is_none());
        assert!(h.compose((40, 3)).part("stream.prompt").is_none());
        let moment = h.moment.read().unwrap().clone();
        let view = h.block_view((40, 15), &moment).unwrap();
        assert_eq!(frame.part("stream").unwrap().rect, view.rect);
        let exported = h
            .transcript_lines(40, &moment)
            .iter()
            .map(Line::plain)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(exported.matches("Second question").count(), 1);
        // Scroll through the second prompt to the preceding answer.
        h.moment.write().unwrap().scroll.0 = 55;
        let frame = h.compose((40, 15));
        assert!(frame.part("stream.prompt").unwrap().lines[0]
            .plain()
            .contains("First question"));
        let limit = h.scroll_limit((40, 15), &h.moment.read().unwrap());
        h.moment.write().unwrap().scroll.0 = limit;
        assert!(h.compose((40, 15)).part("stream.prompt").is_none());
    }

    /// A host holding exactly one finished tool call, folded, with the given
    /// arguments.
    fn host_with_one_call(arguments: &str) -> Host {
        let h = host();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: arguments.into(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "c1".into(),
            content: "fn main() {}".into(),
            is_error: false,
            images: Vec::new(),
        });
        h
    }

    /// `auto_folded` is the *default* layer under the hand fold, so it survives a
    /// mode cycle. A call the reader folds by hand must therefore come back to its
    /// one-row default — not spring open — once a full
    /// `Group → Head → Each → Group` cycle has cleared the hand state. If
    /// `fold_by_default` skipped hand-touched calls, the call would be in neither
    /// `by_block` nor `auto_folded` after the cycle and draw expanded, breaking the
    /// "a full cycle comes back to the same screen" invariant.
    #[test]
    fn a_hand_folded_call_keeps_its_default_after_a_mode_cycle() {
        let mut p = Presentation::default_folds();
        let id = BlockId(7);

        // The reader folds it by hand while the default layer already holds it.
        p.set_block(id, true);
        p.fold_by_default(id);
        assert!(
            p.is_block_folded(id, "tool_call"),
            "the hand fold folds it while it stands"
        );

        // A full cycle of the modes, ending back at the default. The first step's
        // `set_tool_output` clears `by_block`.
        for _ in 0..3 {
            p.toggle("tool_call");
        }
        assert_eq!(
            p.tool_output(),
            ToolOutput::Group,
            "back at the default view"
        );
        assert!(
            p.is_block_folded(id, "tool_call"),
            "the finished call falls back to its one-row default, not expanded"
        );
    }

    #[test]
    fn the_users_message_opens_a_paragraph_the_answer_starts_under() {
        // What you asked is the row you scan for. With the reply's first row
        // directly under the bar, the bar reads as the opening line of the
        // answer — the same collapse as prose running into a `●` header.
        //
        // `now break it` is the case that pins both halves at once: the turn
        // above it ends in a closing summary (whose own margin is the row above
        // the bar), and the model's prose begins under the bar.
        let h = fed();
        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        let asked = rows
            .iter()
            .position(|r| r.contains("now break it"))
            .expect("what was asked");
        assert!(
            rows[asked + 1].trim().is_empty(),
            "the answer starts on the bar instead of under it: {:?}",
            &rows[asked..asked + 3]
        );
        assert!(
            rows[asked + 2].contains("看看那个目录"),
            "and the row after the blank is the model's: {:?}",
            &rows[asked..asked + 3]
        );
    }

    /// How far `row` starts from the left edge, in cells.
    fn leading(row: &str) -> usize {
        row.len() - row.trim_start().len()
    }

    /// The column a row's *words* start in, past the mark that opens it.
    ///
    /// An answer opens with the same `●` a call does, so "the answer is set in"
    /// and "the answer lines up with its result" are two different numbers on
    /// one row. This is the second: `● Looking.` has its words in column two,
    /// and so does `  ⎿ 20 行`, which is the pair that has to agree.
    fn words(row: &str) -> usize {
        let mark = format!("{} ", Caps::default().g(Glyph::ToolMark));
        if row.starts_with(&mark) {
            crate::width::str_width(&mark)
        } else {
            leading(row)
        }
    }

    /// The rows the conversation drew, newest last.
    fn stream_rows(h: &Host, size: (u16, u16)) -> Vec<String> {
        h.compose(size)
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect()
    }

    #[test]
    fn the_work_hangs_from_the_reply_that_asked_for_it() {
        // A turn is prose, calls and notices stacked in one column, and they
        // used to be told apart only by being read. The reply opens with the
        // same `●` a call does, which puts its words in the column a call's
        // result hangs in — the eye finds what the model *said* in the same
        // shape it finds what the model *ran*, and neither is mistaken for the
        // other.
        //
        // The other half is the assertion that keeps this from becoming "mark
        // everything": the notice and the user's own bar stay flush left. A rule
        // applied by kind has to be checked on the kinds it excludes, or it is
        // indistinguishable from a rule applied to nothing.
        // A window tall enough to hold the whole corpus. The assertion is that
        // four kinds of row line up *with each other*, so it can only be made
        // where all four are on screen at once — and the corpus is longer than
        // a real terminal, because it is every awkward shape a module might
        // fold. When the corpus outgrows this, the row that fell off the top is
        // the user's bar and its `.expect` says so; the fix is a taller window,
        // not a shorter corpus.
        let h = fed();
        // Finished calls are behind the row of their run; open one by hand so a
        // step listed under that row is on screen as well.
        let call_id = {
            let stream = h.stream.read().expect("stream poisoned");
            stream
                .slots()
                .iter()
                .find_map(|s| s.block().content.as_tool_call().map(|_| s.block().id))
                .expect("a tool call in the corpus")
        };
        h.presentation
            .write()
            .expect("presentation poisoned")
            .set_block(call_id, false);
        let rows = stream_rows(&h, (64, 120));
        let prose = rows
            .iter()
            .find(|r| r.contains("Fixed it"))
            .expect("the model's reply");
        assert!(
            prose.starts_with(&format!("{} ", Caps::default().g(Glyph::ToolMark))),
            "the reply does not open with a mark: {prose:?}"
        );
        // Against the tool call's own gutter rather than against `2`: what is
        // being claimed is that the two line up, and a bare number here would
        // keep passing if both moved apart together.
        let run = rows
            .iter()
            .find(|r| r.contains("查看文件"))
            .expect("the row of the steps the reply came from");
        let set_in = leading(run);
        assert_eq!(
            words(prose),
            set_in,
            "the work does not hang from the reply's words: {prose:?} vs {run:?}"
        );
        let step = rows
            .iter()
            .find(|r| r.contains("ReadFile(a.rs)"))
            .expect("the step opened by hand");
        assert_eq!(
            leading(step),
            set_in + NEST as usize,
            "the step does not hang from its run: {step:?}"
        );
        assert!(
            words(prose) > 0,
            "the reply's words start at the margin, so nothing is set in: {prose:?}"
        );

        let call = rows
            .iter()
            .find(|r| r.contains("cd /Users"))
            .expect("a tool call");
        // The work is set in under the reply, folded or open: the margin belongs
        // to what the model says.
        assert!(leading(call) >= set_in, "the call sits elsewhere: {call:?}");

        let notice = rows
            .iter()
            .find(|r| r.contains("rate limited"))
            .expect("a notice");
        assert_eq!(leading(notice), 0, "the notice was set in too: {notice:?}");

        let bar = rows
            .iter()
            .find(|r| r.contains("fix the build"))
            .expect("what was asked");
        assert_eq!(
            leading(bar),
            0,
            "the user's bar was set in, which eats its point: {bar:?}"
        );
    }

    #[test]
    fn a_reply_sits_in_the_same_column_while_it_streams_and_once_it_is_done() {
        // A reply has two renderers, and the mark and its margin have to be in
        // neither of them. While the answer is arriving it is drawn by the live
        // cache, which parses the text itself (`markdown::render_settled`) so
        // that a frame costs the new text rather than the whole answer; once the
        // turn ends the same block is settled and drawn by `Content::lines`. A
        // margin put inside the block — the obvious place, and the first one I
        // wrote — reaches the second and not the first, and the prose then jumps
        // two cells sideways at the exact moment the answer lands.
        //
        // `set_in` is called where both renderers return, which is what this
        // asserts. It is also why the mark is not `ModelSaid`'s business.
        let facts = conformance::facts();
        // Through the last chunk: the text block is open and still growing.
        let streaming = host();
        for f in &facts[..6] {
            streaming.absorb(f);
        }
        // …and one fact further, which is the message that settles it.
        let done = host();
        for f in &facts[..8] {
            done.absorb(f);
        }

        let live = stream_rows(&streaming, (64, 30));
        let settled = stream_rows(&done, (64, 30));
        let arriving = live
            .iter()
            .find(|r| r.contains("Looking."))
            .expect("the answer as it arrives");
        let landed = settled
            .iter()
            .find(|r| r.contains("Looking."))
            .expect("the same answer once it is done");

        assert!(
            arriving.starts_with(&format!("{} ", Caps::default().g(Glyph::ToolMark))),
            "a streaming reply does not open with a mark: {arriving:?}"
        );
        assert!(
            words(arriving) > 0,
            "a streaming reply's words start at the margin: {arriving:?}"
        );
        assert_eq!(
            arriving, landed,
            "the reply moved when it settled: {arriving:?} became {landed:?}"
        );
    }

    #[test]
    fn the_mark_opens_the_reply_once_and_the_rows_under_it_line_up() {
        // The mark is the *block's* — it says "here is a piece of this turn" —
        // so it goes on the block once. On every row it would read as a list of
        // separate things; on none of the rows after the first, the
        // continuation drifts a column left. So this is a test of the shape and
        // not only of the first row.
        let h = host();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: "第一行很长很长很长很长很长很长很长很长\n第二行".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        let rows = stream_rows(&h, (40, 20));
        let mark = format!("{} ", Caps::default().g(Glyph::ToolMark));
        let first = rows
            .iter()
            .find(|r| !r.trim().is_empty())
            .expect("the reply");
        assert!(
            first.starts_with(&mark),
            "the reply does not open with a mark: {first:?}"
        );
        assert_eq!(
            rows.iter().filter(|r| r.contains(&mark)).count(),
            1,
            "the mark belongs to the block, not to each of its rows: {rows:?}"
        );
        // `words` is the mark's width on the first row and the leading blanks on
        // the rest, so one equality says both halves of "it lines up".
        let column = crate::width::str_width(&mark);
        for row in rows.iter().filter(|r| !r.trim().is_empty()) {
            assert_eq!(
                words(row),
                column,
                "a row of the reply is not in the reply's column: {row:?}"
            );
        }
    }

    #[test]
    fn the_reply_leaves_exactly_the_room_its_mark_takes() {
        // Two numbers have to be the same one: the width the answer is rendered
        // into, and the width the mark it opens with actually occupies. If the
        // renderer is handed *more* room than the mark takes, the row the mark
        // is prepended to is one cell too wide and its last character is cut
        // off — the failure is silent, because a truncated character is not a
        // crash and the arithmetic on both sides still agrees with itself.
        //
        // `inset` is what makes them one fact, and this is what says so. The
        // assertion is against the glyph rather than against `inset`, so an
        // `inset` that stopped reading the mark would be caught rather than
        // agreeing with itself.
        let mark = format!("{} ", Caps::default().g(Glyph::ToolMark));
        assert_eq!(
            inset("assistant"),
            crate::width::str_width(&mark) as u16,
            "the reply is set in by something other than the mark it draws"
        );

        // And the consequence: a reply that fills its room exactly keeps every
        // character, rather than losing the one the mark's second cell eats.
        const W: u16 = 40;
        let room = (W - inset("assistant")) as usize;
        let text = "字".repeat(room / 2);
        let h = host();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: text.clone(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        let drawn: String = stream_rows(&h, (W, 20))
            .iter()
            .map(|r| {
                r.trim_start_matches(' ')
                    .trim_start_matches(&mark)
                    .to_string()
            })
            .filter(|r| !r.trim().is_empty())
            .collect();
        assert_eq!(
            drawn.matches('字').count(),
            text.matches('字').count(),
            "the reply lost characters to the width it was drawn at: {drawn:?}"
        );
        for row in stream_rows(&h, (W, 20)) {
            assert!(
                crate::width::str_width(&row) <= W as usize,
                "a row was drawn wider than the screen: {row:?}"
            );
        }
    }

    #[test]
    fn a_wrapped_reply_is_measured_at_the_width_it_is_drawn_at() {
        // The scroll bound is "what there is to read, minus what is already on
        // screen", so it and the frame have to be the same number. A reply that
        // is measured at the full width and drawn narrower by the mark's two
        // cells wraps into more rows than were counted — and the difference is
        // exactly the rows at the top of the reply that the limit then says do
        // not exist.
        //
        // The length *is* the test. Two cells of wrap is the whole difference
        // between the widths, so a fixture that wraps the same either way would
        // pass against the bug. These are full-width characters because the
        // arithmetic has to be exact: 320 cells is eight rows of 40 and nine of
        // 38, which is the one row that tells the two widths apart.
        const CELLS: usize = 320;
        let h = host();
        let long = "这".repeat(CELLS / 2);
        assert_eq!(
            crate::width::str_width(&long),
            CELLS,
            "the fixture is not the width this test's arithmetic is written against"
        );
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: long,
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        // What the painter actually draws, counted off a screen tall enough to
        // hold the whole reply — so this is the frame's number, not the sum's.
        let drawn = stream_rows(&h, (40, 40))
            .iter()
            .filter(|r| !r.trim().is_empty())
            .count();
        assert!(
            drawn > 8,
            "the fixture wraps into {drawn} rows; this test needs more than the \
             eight a 40-cell measure gives it"
        );
        assert_eq!(
            h.stream_height((40, 24), &Moment::default()),
            drawn,
            "the sum says there are {} rows to read and the frame drew {drawn}: \
             the reply was measured at the full 40 cells instead of the 38 it \
             is set in by, and the rows that difference makes are the rows at \
             the top of it that cannot be scrolled to",
            h.stream_height((40, 24), &Moment::default()),
        );

        // And the consequence, rather than only the arithmetic: scrolled as far
        // back as the bound allows, the oldest row of the reply is on screen —
        // with the mark on it, which is the row that says the wrap started where
        // it was measured rather than a row below it.
        let size = (40, 8);
        let limit = h.scroll_limit(size, &Moment::default());
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
        let rows = stream_rows(&h, size);
        assert!(
            rows[0].starts_with(&format!("{} 这", Caps::default().g(Glyph::ToolMark))),
            "scrolled all the way back and the reply is not what is on screen: {:?}",
            &rows[..3]
        );
    }

    /// What a turn cost is on the line that closes it, not behind a click
    /// (2026-12-27, the user's call).
    #[test]
    fn a_clean_turn_says_its_whole_cost_without_a_click() {
        let h = fed();
        let rows = stream_rows(&h, (110, 60));
        let done = rows.iter().find(|r| r.contains("✻ Done")).unwrap();
        for want in ["1 轮", "2 工具", "880 tokens", "本轮缓存 33%"] {
            assert!(done.contains(want), "{want} missing from {done:?}");
        }
        assert!(!done.contains("点击展开"), "{done:?}");
    }

    #[test]
    fn the_closing_summary_has_a_row_of_air_on_both_sides() {
        // The summary is the one row that is *about* the transcript: pressed
        // against the prose above and the next question below, it reads as one
        // more line of the answer instead of a boundary between two turns.
        let h = fed();
        let rows: Vec<String> = h
            .compose((80, 40))
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        let summary = rows
            .iter()
            // The first clean turn's closing summary: its outcome rotates through
            // `DONE_LABELS`, and index 0 is `Done`. A left-aligned line now, no ─.
            .position(|r| r.contains("Done"))
            .expect("the first turn's closing summary");
        // The prose it closes, a blank, the summary, a blank, the next question.
        assert!(
            rows[summary - 2].contains("Fixed it") && rows[summary + 2].contains("now break it"),
            "the summary is not between the two turns: {:?}",
            &rows[summary - 2..=summary + 2]
        );
        assert!(
            rows[summary - 1].trim().is_empty(),
            "no blank between the prose and the summary: {:?}",
            &rows[summary - 2..=summary]
        );
        assert!(
            rows[summary + 1].trim().is_empty(),
            "no blank between the summary and the next question: {:?}",
            &rows[summary..=summary + 2]
        );
    }

    #[test]
    fn the_blanks_are_rows_the_scroll_can_reach() {
        // A blank the painter drew and the height forgot is a row of the
        // transcript that scrolling can never arrive at — the top of a long
        // conversation would stop a few rows short.
        let h = fed();
        let size = (80, 12);
        let m = Moment::default();
        let limit = h.scroll_limit(size, &m);
        assert!(limit > 0, "the conversation does not fit in 12 rows");
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
        let rows: Vec<String> = h
            .compose(size)
            .part("stream")
            .expect("the conversation")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("fix the build")),
            "scrolled to the limit and the first thing said is not there: {rows:?}"
        );
    }

    #[test]
    fn the_live_line_stands_against_the_field_and_only_while_a_turn_runs() {
        use crate::modules::live;
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<live::Live>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        let h = Host::new(mods, default_layout());

        // Between turns: no row at all, so the conversation keeps it. A line
        // standing there saying "空闲" would be chrome where the words go.
        let at_rest = h.compose((60, 12));
        assert!(at_rest.part("live").is_none(), "nothing to say, no row");
        let field_at_rest = at_rest.part("input").expect("the field").rect;

        // A turn opens, and the clock is already running: the reading the host
        // stamps the opening with is the one the line subtracts from.
        h.moment.write().unwrap().now = crate::moment::Timestamp::millis(8_000);
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        {
            let mut m = h.moment.write().unwrap();
            m.activity = crate::moment::Activity::Working;
            m.now = crate::moment::Timestamp::millis(21_000);
        }
        let running = h.compose((60, 12));
        let line = running.part("live").expect("the live line");
        let field = running.part("input").expect("the field").rect;
        assert_eq!(
            line.rect.y + line.rect.h,
            field.y,
            "against the field, not adrift in the screen"
        );
        // The composer is anchored to the bottom, so the rows it grows into come
        // off the conversation above it: the field does not move, and the stream
        // hands over the live line and the blank row above it — which is what
        // keeps it off the words above. Under the line there is nothing of this
        // module's to give back: the composer's reserved row is what separates
        // it from the field's rule, and it is there in either case.
        assert_eq!(field, field_at_rest, "the field does not move");
        assert_eq!(
            running.part("stream").expect("the conversation").rect.h,
            at_rest.part("stream").expect("the conversation").rect.h - 2,
            "and what it costs is the line and the row above it"
        );
        let said: String = line.lines.iter().map(|l| l.plain()).collect();
        assert!(said.contains("正在等待模型"), "{said}");
        assert!(
            said.contains("13s"),
            "stamped where facts land, drawn from what the host injected: {said}"
        );

        // `[[remove]] id = "tui-panel-live"`: the row is gone from the tree as
        // well as from the registry, and the composer closes up rather than
        // leaving the blank row it was reserving.
        h.modules.remove_view("live");
        let removed = h.compose((60, 12));
        assert!(removed.part("live").is_none());
        assert_eq!(
            removed.part("input").expect("the field").rect,
            field_at_rest,
            "a composer of one is the field"
        );
    }

    #[test]
    fn a_scrolled_up_reader_watches_the_live_line_leave_like_content() {
        // This used to assert that the line *vanished* the moment the reader
        // left the bottom — a module reading `moment.scroll` and withdrawing.
        // It rides the stream's tail now, so what happens is what happens to
        // any content: scrolling moves it up, and one screen takes it away.
        //
        // The half that must NOT change is the second one here: the field does
        // not move. That is the `tip`/`input` invariant, and it is why neither
        // of those is in `TAIL`.
        use crate::modules::live;
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<live::Live>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        let h = Host::new(mods, default_layout());

        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        {
            let mut m = h.moment.write().unwrap();
            m.activity = crate::moment::Activity::Working;
            m.now = crate::moment::Timestamp::millis(4_000);
        }
        let size = (60, 12);
        let at_bottom = h.compose(size);
        let line = at_bottom
            .part("live")
            .expect("the line is up while the reader is at the bottom")
            .rect;
        let field = at_bottom.part("input").expect("the field").rect;
        assert_eq!(line.h, 2, "the words and their blank row");

        // One row back and it is *shorter*, not gone: it is still on screen,
        // just clipped at the bottom edge like any other content at the fold.
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(1);
        let one_back = h.compose(size);
        assert_eq!(
            one_back.part("live").expect("still up").rect.h,
            1,
            "reading one row back does not delete the line"
        );

        // Past its own height and it has scrolled away — because the content
        // moved, not because the line decided to withdraw.
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(2);
        let past = h.compose(size);
        assert!(
            past.part("live").is_none(),
            "scrolled past it, so it is off the screen"
        );

        // And the frame held still throughout, which is the point of keeping
        // these two out of the tail.
        assert_eq!(
            past.part("input").expect("the field").rect,
            field,
            "the box does not move for it"
        );
        assert_eq!(
            past.part("stream").expect("the conversation").rect.h,
            at_bottom.part("stream").expect("the conversation").rect.h + 2,
            "and the line and its blank row are the words' again"
        );
    }

    #[test]
    fn the_reserved_row_is_kept_and_a_tip_can_never_move_the_box() {
        use crate::modules::{live, tip};
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<live::Live>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<tip::Tip>::new())).unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        let h = Host::new(mods, default_layout());

        // The deliberate opposite of the live line: this row is there between
        // turns as well. That is what the module exists for — a tip that pushed
        // the box down as it appeared would move the field out from under a
        // hand already on its way to it.
        let idle = h.compose((60, 12));
        let tip_row = idle.part("tip").expect("the reserved row");
        let field = idle.part("input").expect("the field").rect;
        assert_eq!(tip_row.rect.h, 1, "one row, asked for unconditionally");
        assert_eq!(
            tip_row.rect.y + tip_row.rect.h,
            field.y,
            "directly above the field, not adrift"
        );
        assert!(
            tip_row.lines.iter().all(|l| l.plain().trim().is_empty()),
            "blank until something writes one: {:?}",
            tip_row.lines.iter().map(|l| l.plain()).collect::<Vec<_>>()
        );

        // A turn in flight takes its rows off the conversation above, not from
        // here: the live line and this row do not compete for the same row, and
        // the field sits still either way.
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.moment.write().unwrap().activity = crate::moment::Activity::Working;
        let running = h.compose((60, 12));
        assert!(running.part("live").is_some(), "the line is up this turn");
        assert_eq!(
            running.part("input").expect("the field").rect,
            field,
            "the box does not move when a tip's neighbours come and go"
        );
        assert_eq!(
            running.part("tip").expect("the row").rect.y + 1,
            field.y,
            "and the row is still the one against the field"
        );

        // `[[remove]] id = "tui-panel-tip"`: the composer closes up, and the row
        // goes back to the conversation rather than being left as a blank line.
        h.modules.remove_view("tip");
        let removed = h.compose((60, 12));
        assert!(removed.part("tip").is_none());
        assert_eq!(
            removed.part("input").expect("the field").rect,
            field,
            "the field does not move"
        );
        assert_eq!(
            removed.part("stream").expect("the conversation").rect.h,
            running.part("stream").expect("the conversation").rect.h + 1,
            "and the row is handed back to the words"
        );
    }

    #[test]
    fn a_tip_is_said_for_a_moment_and_moves_nothing() {
        // What the reserved row is for. Saying something is not an event in the
        // conversation — the whole reason it is not a block is that a block for
        // "已复制" pushed every row of the conversation up one.
        use crate::modules::{live, tip};
        use crate::moment::{Timestamp, NOTICE_MS};
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<live::Live>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<tip::Tip>::new())).unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        let h = Host::new(mods, default_layout());

        let resting = h.compose((60, 12));
        let field = resting.part("input").expect("the field").rect;
        let stream = resting.part("stream").expect("the words").rect;

        // The clock is the host's: the expiry is stamped from the reading the
        // frame is drawn from, and the module that draws it is handed the
        // result rather than asking a clock of its own.
        h.moment.write().unwrap().now = Timestamp::millis(1_000);
        h.say("已复制到剪贴板", false);
        let said = h.compose((60, 12));

        let tip: String = said
            .part("tip")
            .expect("the reserved row")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(tip.contains("已复制到剪贴板"), "the row says it: {tip:?}");
        assert_eq!(
            said.part("input").expect("the field").rect,
            field,
            "saying something does not move the field"
        );
        assert_eq!(
            said.part("stream").expect("the words").rect,
            stream,
            "and takes no row from the conversation"
        );
        assert!(
            said.part("stream")
                .expect("the words")
                .lines
                .iter()
                .all(|l| !l.plain().contains("已复制")),
            "and the conversation is not told at all"
        );

        // The reading the loop reaches three seconds later: gone, with nobody
        // having had to clear it.
        h.moment.write().unwrap().now = Timestamp::millis(1_000 + NOTICE_MS);
        let after = h.compose((60, 12));
        assert!(
            after
                .part("tip")
                .expect("the row is still reserved")
                .lines
                .iter()
                .all(|l| l.plain().trim().is_empty()),
            "a tip expires on its own"
        );
        assert_eq!(
            after.part("input").expect("the field").rect,
            field,
            "and nothing moved when it did"
        );
    }

    #[test]
    fn a_click_lands_on_the_block_that_was_painted_there() {
        // The click is answered from the frame that was actually on screen, not
        // from a re-derived one: the two would drift the moment anything
        // scrolled between the paint and the press.
        let h = fed();
        let size = (80, 24);
        let frame = h.compose(size);
        let stream = frame.part("stream").expect("a conversation");

        // Every row that shows a foldable block answers, and answers with that
        // block; the chrome around it answers with nothing.
        let hit_rows: Vec<u16> = (stream.rect.y..stream.rect.bottom())
            .filter(|&y| h.block_at(2, y).is_some())
            .collect();
        assert!(!hit_rows.is_empty(), "no foldable block on screen");
        assert_eq!(h.block_at(2, stream.rect.bottom() + 1), None, "the prompt");

        // Clicking one folds exactly it, and clicking again gives it back.
        // A tool call, specifically: a one-line reasoning block looks the same
        // folded as open, so it would prove nothing either way.
        let (id, kind) = hit_rows
            .iter()
            .filter_map(|&y| h.block_at(2, y))
            .find(|(_, kind)| *kind == "tool_call")
            .expect("a tool call on screen");
        let before = h.compose(size).rows().join("\n");
        h.toggle_block(id, kind);
        let folded = h.compose(size).rows().join("\n");
        assert_ne!(before, folded, "clicking a block changed nothing");
        h.toggle_block(id, kind);
        assert_eq!(h.compose(size).rows().join("\n"), before, "not an inverse");
    }

    #[test]
    fn what_was_said_is_folded_from_the_log_not_kept_beside_it() {
        // Folded here rather than appended at submit, so a resumed session can
        // arrow back through what was said before the resume — the log is the
        // only thing that survives, and a second copy would drift from it.
        let h = fed();
        let history = h.moment.read().unwrap().history.clone();
        assert_eq!(*history, vec!["fix the build", "now break it"]);

        // Consecutive repeats collapse, the way every shell collapses them.
        h.absorb(&SessionEvent::UserMessage {
            text: "now break it".into(),
            turn: 9,
            images: Vec::new(),
        });
        h.absorb(&SessionEvent::UserMessage {
            text: "   ".into(),
            turn: 10,
            images: Vec::new(),
        });
        assert_eq!(h.moment.read().unwrap().history, history, "{history:?}");
    }

    #[test]
    fn retry_clock_is_reset_on_a_new_turn() {
        use atomcode_harness::session::{NoticeKind, RetryAttempt};
        let h = host();
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.moment.write().unwrap().now = crate::moment::Timestamp::millis(1000);
        h.absorb(&SessionEvent::Notice {
            turn: 1,
            notice: NoticeKind::ProviderRetry,
            detail: "timeout".into(),
            retry: Some(RetryAttempt {
                attempt: 1,
                max_attempts: 2,
                backoff_secs: 3,
            }),
        });
        assert_eq!(
            h.moment.read().unwrap().provider_retry_started,
            Some(crate::moment::Timestamp::millis(1000))
        );
        // A later retry does not restart the clock; output ends it.
        let retry = SessionEvent::Notice {
            turn: 1,
            notice: NoticeKind::ProviderRetry,
            detail: "timeout".into(),
            retry: None,
        };
        h.moment.write().unwrap().now = crate::moment::Timestamp::millis(9000);
        h.absorb(&retry);
        assert_eq!(
            h.moment.read().unwrap().provider_retry_started,
            Some(crate::moment::Timestamp::millis(1000))
        );
        h.absorb(&SessionEvent::AssistantChunk {
            turn: 1,
            round: 1,
            delta: "hi".into(),
            reasoning: false,
        });
        assert_eq!(h.moment.read().unwrap().provider_retry_started, None);
        h.absorb(&retry);
        h.absorb(&SessionEvent::TurnStart { turn: 2 });
        assert_eq!(h.moment.read().unwrap().provider_retry_started, None);
    }

    /// A retry is the provider still silent, not a sign of life: through the
    /// host's own entry, it leaves the silence counting from the last real fact,
    /// so the live row's `Esc 停止` does not drop for another 8s at each retry.
    #[test]
    fn a_retry_does_not_restart_the_silence() {
        use atomcode_harness::session::{NoticeKind, RetryAttempt};
        let h = host();
        let at = |ms: u64| h.moment.write().unwrap().now = crate::moment::Timestamp::millis(ms);
        at(0);
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.absorb(&SessionEvent::RequestHeader {
            turn: 1,
            round: 1,
            model: "m".into(),
            reason: atomcode_harness::session::HeaderReason::Series,
        });
        for (ms, attempt) in [(12_000, 1), (20_000, 2)] {
            at(ms);
            h.absorb(&SessionEvent::Notice {
                turn: 1,
                notice: NoticeKind::ProviderRetry,
                detail: "timeout".into(),
                retry: Some(RetryAttempt {
                    attempt,
                    max_attempts: 3,
                    backoff_secs: 3,
                }),
            });
            assert_eq!(
                h.moment.read().unwrap().quiet_since,
                Some(crate::moment::Timestamp::millis(0)),
                "retry {attempt} at {ms}ms"
            );
        }
        // Nor is the harness's own resume nudge after a stream recovery.
        at(20_500);
        h.absorb(&SessionEvent::Injected {
            turn: 1,
            text: "continue".into(),
            origin: atomcode_harness::session::InjectionOrigin::Continuation,
        });
        assert_eq!(
            h.moment.read().unwrap().quiet_since,
            Some(crate::moment::Timestamp::millis(0)),
            "the continuation nudge is not the model"
        );
        // Nor a truncated reply that came back empty, nor the next round its
        // continuation opens: a new step and request, with nothing from the
        // model in between.
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        h.absorb(&SessionEvent::StepStart { turn: 1, step: 2 });
        h.absorb(&SessionEvent::RequestHeader {
            turn: 1,
            round: 2,
            model: "m".into(),
            reason: atomcode_harness::session::HeaderReason::Append,
        });
        assert_eq!(
            h.moment.read().unwrap().quiet_since,
            Some(crate::moment::Timestamp::millis(0)),
            "an empty reply and a continuation's step and request are not the model either"
        );
        // A team member reporting in is somebody speaking to the turn.
        at(20_800);
        h.absorb(&SessionEvent::Injected {
            turn: 1,
            text: "done".into(),
            origin: atomcode_harness::session::InjectionOrigin::Peer {
                from: "lead~scout".into(),
                source_turn: None,
                outside: false,
            },
        });
        assert_eq!(
            h.moment.read().unwrap().quiet_since,
            Some(crate::moment::Timestamp::millis(20_800))
        );
        // What does arrive still counts.
        at(21_000);
        h.absorb(&SessionEvent::AssistantChunk {
            turn: 1,
            round: 1,
            delta: "a".into(),
            reasoning: false,
        });
        assert_eq!(
            h.moment.read().unwrap().quiet_since,
            Some(crate::moment::Timestamp::millis(21_000))
        );
    }

    /// A take-back answered after the screen moved on — another view, or a next
    /// turn in this one — lands nowhere: neither the tip nor clearing `已中断`
    /// touches what is there now. The switch
    /// bumps the epoch before it knows the new session's id, so a receipt in
    /// the middle of a `/clear` or `/resume` is caught too.
    #[test]
    fn a_take_back_answered_after_the_screen_moved_on_touches_nothing() {
        let h = host();
        let epoch = h.screen_epoch();
        h.switch_view();
        // The arriving conversation's own stopped turn.
        h.moment.write().unwrap().interrupted = true;
        assert!(!h.took_back(epoch));
        let m = h.moment.read().unwrap();
        assert!(m.interrupted, "the other conversation's note stays");
        assert_eq!(m.notice, None);
        drop(m);

        // Same view, but the person sent and stopped a next turn before the
        // receipt was handled: the receipt is about the turn before, and the
        // `已中断` on screen is the new one's.
        let epoch = h.screen_epoch();
        h.absorb(&SessionEvent::TurnStart { turn: 2 });
        h.moment.write().unwrap().interrupted = true;
        assert!(!h.took_back(epoch));
        let m = h.moment.read().unwrap();
        assert!(m.interrupted, "the next turn's note stays");
        assert_eq!(m.notice, None);
        drop(m);

        // Same view, the next prompt sent but its `TurnStart` not back yet, and
        // Esc already pressed in that gap: the receipt is still about before.
        let epoch = h.screen_epoch();
        h.sending("next");
        h.moment.write().unwrap().interrupted = true;
        assert!(!h.took_back(epoch));
        let m = h.moment.read().unwrap();
        assert!(m.interrupted, "the stop in the gap keeps its note");
        assert_eq!(m.notice, None);
        drop(m);

        // Answered over what it was asked about, it lands.
        let epoch = h.screen_epoch();
        assert!(h.took_back(epoch));
        let m = h.moment.read().unwrap();
        assert!(!m.interrupted);
        assert!(m.notice.as_ref().is_some_and(|n| n.about_view));
    }

    /// A tip about the conversation on screen (`已撤回`) leaves with it; one
    /// about the screen itself (a copy hint) does not.
    #[test]
    fn a_switch_takes_down_only_a_tip_about_the_conversation_left() {
        use crate::moment::{Notice, Timestamp};
        let h = host();
        let now = Timestamp::millis(1_000);
        h.moment.write().unwrap().now = now;
        h.moment.write().unwrap().notice =
            Some(Notice::for_ms("已撤回，可修改后重发", false, now, 3_000).about_view());
        h.switch_view();
        assert_eq!(h.moment.read().unwrap().notice, None);

        h.say("已复制", false);
        h.switch_view();
        assert_eq!(
            h.moment
                .read()
                .unwrap()
                .notice
                .as_ref()
                .map(|n| n.text.as_str()),
            Some("已复制")
        );
    }

    #[test]
    fn history_recalls_the_words_not_the_folded_vl_caption() {
        // A picture sent to a text-only model logs the person's words PLUS the VL
        // recognition the runtime folds in so the model can read it. An up-arrow
        // must bring back the words, not a 997-char image description.
        let h = host();
        let said = crate::i18n::product::t(crate::i18n::product::Msg::VisionRecognised {
            model: "qwen-vl",
            text: "a very long recognised description of a screenshot",
        })
        .into_owned();
        h.absorb(&SessionEvent::UserMessage {
            text: format!("[Image #1] 看看这是啥？\n\n{said}"),
            turn: 1,
            images: Vec::new(),
        });
        assert_eq!(
            *h.moment.read().unwrap().history,
            vec!["[Image #1] 看看这是啥？".to_string()],
            "recall the typed words, not the folded caption"
        );
    }

    #[test]
    fn the_lids_answer_a_click_and_prose_does_not() {
        // Two decisions, deliberately different. Prose is not a click target:
        // it is the largest surface on the screen, and folding away the answer
        // someone was reading is the one gesture that can lose work. A lid — a
        // thought, a tool call, a VL caption — is a one-line stand-in for a
        // detail, and a click on a lid has one meaning.
        //
        // A lid, specifically — not a hidden block. Reasoning opens off the
        // screen now, so this asks for its lid first: a click can only land on
        // something that has a row to land on.
        let h = fed();
        let size = (80, 40);
        h.presentation.write().unwrap().toggle("reasoning");
        let frame = h.compose(size);
        let rect = frame.part("stream").unwrap().rect;
        let kinds: Vec<&str> = (rect.y..rect.bottom())
            .filter_map(|y| h.block_at(2, y))
            .map(|(_, kind)| kind)
            .collect();
        assert!(!kinds.is_empty(), "nothing is clickable at all");
        assert!(
            kinds.iter().all(|k| matches!(
                *k,
                "tool_call"
                    | STEPS_ROW
                    | "reasoning"
                    | "vl_caption"
                    | "injected:background"
                    | "injected:peer"
                    | "choice"
            )),
            "these answer a click too: {kinds:?}"
        );
        assert!(
            kinds.contains(&"reasoning"),
            "a thought is a lid: {kinds:?}"
        );
        assert!(
            kinds.contains(&"tool_call"),
            "a tool call is a lid: {kinds:?}"
        );
    }

    fn process_message(reasoning: &str, text: &str) -> SessionEvent {
        SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: text.into(),
            reasoning: reasoning.into(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "cmd".into(),
                name: "bash".into(),
                arguments: r#"{"command":"pwd","intent":"检查目录"}"#.into(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        }
    }

    fn stream_process(h: &Host, reasoning: &str, text: &str) {
        // The switch can fall at a token boundary, including a standalone space.
        for (reasoning, delta) in [(true, reasoning), (false, " "), (false, text)] {
            h.absorb(&SessionEvent::AssistantChunk {
                turn: 1,
                round: 1,
                reasoning,
                delta: delta.into(),
            });
        }
    }

    fn click_process_note(h: &Host) {
        let frame = h.compose((100, 60));
        let part = frame.part("stream").unwrap();
        let row = part
            .lines
            .iter()
            .position(|l| l.plain().contains("过程说明"))
            .unwrap();
        let y = part.rect.y + row as u16;
        let (id, kind) = h.block_at(6, y).expect("the note answers a click");
        assert_eq!(kind, crate::content::ProcessNote::KIND);
        h.held_open_while(6, y, id, || h.toggle_block(id, kind));
    }

    #[test]
    fn process_note_is_one_clickable_row_live_and_on_replay() {
        let _locale = crate::i18n::test_lock();
        let thought = "idea ".repeat(230) + "word";
        let body = format!("continues **MARKER**\n\n{}", "detail ".repeat(170));
        let h = host();
        stream_process(&h, &thought, &body);
        let folded = written(&h).join("\n");
        assert_eq!(folded.matches("过程说明").count(), 1);
        assert!(!folded.contains("MARKER"));
        click_process_note(&h);
        let expanded = written(&h).join("\n");
        assert!(expanded.contains("MARKER") && !expanded.contains("**MARKER**"));
        h.absorb(&SessionEvent::AssistantChunk {
            turn: 1,
            round: 1,
            reasoning: false,
            delta: "\n\nTAIL".into(),
        });
        assert!(written(&h).join("\n").contains("TAIL"));
        let message = process_message(&thought, &format!(" {body}\n\nTAIL"));
        h.absorb(&message);
        assert!(written(&h).join("\n").contains("TAIL"));
        click_process_note(&h);
        let replay = host();
        replay.absorb(&message);
        for view in [&h, &replay] {
            round(view, 2, "最终回答", &[]);
            let rows = written(view).join("\n");
            assert_eq!(rows.matches("过程说明").count(), 1);
            assert!(!rows.contains("MARKER"));
            assert!(
                rows.contains("检查目录") && rows.contains("最终回答"),
                "{rows}"
            );
            click_process_note(view);
            assert!(written(view).join("\n").contains("TAIL"));
        }
    }

    #[test]
    fn provisional_process_note_never_hides_a_final_or_interrupted_answer() {
        let _locale = crate::i18n::test_lock();
        let thought = "x".repeat(1200);
        let body = format!("answer\n\n{}\n\nVISIBLE", "detail ".repeat(170));
        for interrupted in [false, true] {
            let h = host();
            stream_process(&h, &thought, &body);
            click_process_note(&h);
            click_process_note(&h);
            let text = format!(" {body}");
            if interrupted {
                h.absorb(&SessionEvent::PartialReply {
                    turn: 1,
                    round: 1,
                    text,
                    reasoning: thought.clone(),
                });
            } else {
                let mut message = process_message(&thought, &text);
                if let SessionEvent::AssistantMessage { tool_calls, .. } = &mut message {
                    tool_calls.clear();
                }
                h.absorb(&message);
            }
            let rows = written(&h).join("\n");
            assert!(
                rows.contains("VISIBLE") && !rows.contains("过程说明"),
                "{rows}"
            );
        }
    }

    #[test]
    fn ordinary_progress_is_not_a_process_note() {
        let _locale = crate::i18n::test_lock();
        let thought = "x".repeat(1200);
        let long = "detail ".repeat(170);
        for (reasoning, text) in [
            (&thought[..], " checking now".into()),
            (&thought, format!("Checking now. {long}")),
            (&thought, format!("    code {long}")),
            ("short", format!(" checking now {long}")),
            (&format!("{thought}."), format!(" checking now {long}")),
        ] {
            let h = host();
            h.absorb(&process_message(reasoning, &text));
            let rows = written(&h).join("\n");
            assert!(!rows.contains("过程说明"));
            assert!(rows.contains(text.split_whitespace().next().unwrap()));
        }
    }

    #[test]
    fn clicking_a_thought_opens_that_thought() {
        // The gesture that used to be missing: ctrl-r moves every thought in the
        // transcript at once, and the lid — the thing being pointed at —
        // answered nothing. Clicking the lid opens the lid.
        //
        // Reasoning opens off the screen, so the lid is asked for first: one
        // press of ctrl-r, which is the state that has a row to point at.
        let h = fed();
        let size = (80, 40);
        h.presentation.write().unwrap().toggle("reasoning");
        let folded = h.compose(size).rows().join("\n");
        assert!(folded.contains("思考"), "folded to a summary:\n{folded}");
        assert!(!folded.contains("hmm"), "the words are hidden, not gone");

        let rect = h.compose(size).part("stream").unwrap().rect;
        let (id, kind) = (rect.y..rect.bottom())
            .filter_map(|y| h.block_at(2, y))
            .find(|(_, kind)| *kind == "reasoning")
            .expect("the folded thought answers a click");
        h.toggle_block(id, kind);
        let open = h.compose(size).rows().join("\n");
        assert!(
            open.contains("hmm"),
            "the click showed the working:\n{open}"
        );

        h.toggle_block(id, kind);
        assert_eq!(
            h.compose(size).rows().join("\n"),
            folded,
            "clicking it again is the inverse"
        );
    }

    /// The lid that answered nothing either way.
    ///
    /// `default_folds` folds a VL caption and its row says `点击展开`, but the
    /// kind was not in [`CLICKABLE`], so the row never entered the hit map and a
    /// recognition of a few thousand characters — the reported
    /// `● VL 识别图片成功，返回 2257 chars  qwen3.8-27b  点击展开` — had no way onto
    /// the screen at all.
    #[test]
    fn a_provider_error_is_concise_until_its_details_are_clicked() {
        let h = host();
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.absorb(&SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_harness::seams::StopReason::ProviderError,
            error: Some("HTTP 503: litellm.original-diagnostic".into()),
        });
        let size = (100, 40);
        let folded = h.compose(size).rows().join("\n");
        assert!(folded.contains("503"), "{folded}");
        assert!(!folded.contains("litellm.original-diagnostic"), "{folded}");
        let rect = h.compose(size).part("stream").unwrap().rect;
        let (id, kind) = (rect.y..rect.bottom())
            .filter_map(|y| h.block_at(2, y))
            .find(|(_, kind)| *kind == "provider_diagnostic")
            .expect("provider details answer clicks");
        h.toggle_block(id, kind);
        assert!(h
            .compose(size)
            .rows()
            .join("\n")
            .contains("litellm.original-diagnostic"));
        h.toggle_block(id, kind);
        assert_eq!(h.compose(size).rows().join("\n"), folded);
    }

    #[test]
    fn a_system_proxy_failure_shows_recovery_before_expanding_details() {
        let h = host();
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.absorb(&SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_harness::seams::StopReason::ProviderError,
            error: Some("could not refresh system proxy settings: ProxyServer: settings are incomplete or changing (OS error 2).".into()),
        });
        let size = (160, 40);
        let folded = h.compose(size).rows().join("\n");
        assert!(folded.contains("/proxy no_proxy"), "{folded}");
        assert!(!folded.contains("OS error 2"), "{folded}");

        let rect = h.compose(size).part("stream").unwrap().rect;
        let (id, kind) = (rect.y..rect.bottom())
            .filter_map(|y| h.block_at(2, y))
            .find(|(_, kind)| *kind == "provider_diagnostic")
            .expect("the proxy failure has expandable diagnostics");
        h.toggle_block(id, kind);
        assert!(h.compose(size).rows().join("\n").contains("OS error 2"));
    }

    #[test]
    fn clicking_a_vl_caption_opens_the_recognition() {
        let h = host();
        let caption = "一层是登录界面\n二层是报错弹窗\n三层是网络面板";
        let said = crate::i18n::product::t(crate::i18n::product::Msg::VisionRecognised {
            model: "qwen3.8-27b",
            text: caption,
        })
        .into_owned();
        h.absorb(&SessionEvent::UserMessage {
            text: format!("[Image #1] 看看这是啥？\n\n{said}"),
            turn: 1,
            images: Vec::new(),
        });

        let size = (80, 40);
        let folded = h.compose(size).rows().join("\n");
        assert!(
            folded.contains("点击展开"),
            "folded to a summary:\n{folded}"
        );
        assert!(
            folded.contains("qwen3.8-27b"),
            "the row names the model that read the picture:\n{folded}"
        );
        assert!(
            !folded.contains("三层是网络面板"),
            "the recognition is folded away:\n{folded}"
        );

        let rect = h.compose(size).part("stream").unwrap().rect;
        let (id, kind) = (rect.y..rect.bottom())
            .filter_map(|y| h.block_at(2, y))
            .find(|(_, kind)| *kind == "vl_caption")
            .expect("the folded caption answers a click");
        h.toggle_block(id, kind);
        let open = h.compose(size).rows().join("\n");
        assert!(
            open.contains("三层是网络面板"),
            "the click showed the recognition:\n{open}"
        );
        assert!(
            !open.contains("点击展开"),
            "and an open block does not advertise the gesture:\n{open}"
        );

        h.toggle_block(id, kind);
        assert_eq!(
            h.compose(size).rows().join("\n"),
            folded,
            "clicking it again is the inverse"
        );
    }

    #[test]
    fn clicking_a_slash_skill_opens_and_closes_its_instructions() {
        let h = host();
        h.absorb(&SessionEvent::TurnStart { turn: 1 });
        h.absorb(&SessionEvent::Injected {
            turn: 1,
            text: "# THE-SKILL-BODY\n\nFollow these instructions.".into(),
            origin: atomcode_kernel::session::InjectionOrigin::Skill {
                name: "review".into(),
            },
        });
        h.absorb(&SessionEvent::UserMessage {
            turn: 1,
            text: "/review this patch".into(),
            images: Vec::new(),
        });

        let size = (80, 40);
        let folded = h.compose(size).rows().join("\n");
        assert!(folded.contains("/review this patch"), "{folded}");
        assert!(folded.contains("⎿ Skill: review"), "{folded}");
        assert!(folded.contains("点击展开"), "{folded}");
        assert!(!folded.contains("THE-SKILL-BODY"), "{folded}");

        let rect = h.compose(size).part("stream").unwrap().rect;
        let (id, kind) = (rect.y..rect.bottom())
            .filter_map(|y| h.block_at(2, y))
            .find(|(_, kind)| *kind == "skill")
            .expect("the folded skill answers a click");
        h.toggle_block(id, kind);
        let open = h.compose(size).rows().join("\n");
        assert!(open.contains("THE-SKILL-BODY"), "{open}");
        assert!(open.contains("点击收起"), "{open}");

        h.toggle_block(id, kind);
        assert_eq!(h.compose(size).rows().join("\n"), folded);
    }

    /// A background job's report is folded to its one line, which says
    /// `点击展开` — and a click has to do what it says: open the report, and a
    /// second click fold it back. It was a row that answered nothing, the same
    /// way the VL caption once was.
    #[test]
    fn clicking_a_background_result_opens_the_report() {
        let h = host();
        h.absorb(&SessionEvent::Injected {
            turn: 1,
            text: "后台「审查」的结果回来了:\n\nTHE-REPORT-ITSELF".into(),
            origin: atomcode_kernel::session::InjectionOrigin::Peer {
                from: "elsewhere".into(),
                outside: true,
                source_turn: None,
            },
        });

        let size = (80, 40);
        let folded = h.compose(size).rows().join("\n");
        assert!(folded.contains("点击展开"), "folded to its line:\n{folded}");
        assert!(!folded.contains("THE-REPORT-ITSELF"), "{folded}");

        let rect = h.compose(size).part("stream").unwrap().rect;
        let (id, kind) = (rect.y..rect.bottom())
            .filter_map(|y| h.block_at(2, y))
            .find(|(_, kind)| *kind == "injected:background")
            .expect("the folded report answers a click");
        h.toggle_block(id, kind);
        let open = h.compose(size).rows().join("\n");
        assert!(
            open.contains("THE-REPORT-ITSELF"),
            "the click opened it:\n{open}"
        );
        assert!(!open.contains("点击展开"), "{open}");

        h.toggle_block(id, kind);
        assert_eq!(
            h.compose(size).rows().join("\n"),
            folded,
            "clicking it again folds it back"
        );
    }

    /// An approval is read whole while it is asked, and afterwards folds to
    /// `● bash … → 允许一次`; a click opens the whole command again.
    #[test]
    fn an_answered_approval_folds_and_a_click_opens_it() {
        let h = host();
        let card = |answer: Option<&str>, marker: &str| crate::content::ChoiceBlock {
            question: format!("bash  git commit -F - <<'EOF'\n{marker}\nEOF"),
            options: vec!["允许一次".into(), "拒绝".into()],
            answer: answer.map(str::to_string),
        };
        {
            let mut stream = h.stream.write().unwrap();
            let mut w = stream.writer("asks");
            w.emit(
                crate::block::Coord::default(),
                Arc::new(card(Some("允许一次"), "ANSWERED-BODY")),
            );
            w.open(
                crate::block::Coord::default(),
                Arc::new(card(None, "ASKING-BODY")),
            );
        }
        let size = (80, 40);
        let shown = h.compose(size).rows().join("\n");
        assert!(
            shown.contains("ASKING-BODY"),
            "one being asked is whole:\n{shown}"
        );
        assert!(
            !shown.contains("ANSWERED-BODY"),
            "an answered one folds:\n{shown}"
        );
        assert!(shown.contains("● bash"), "{shown}");
        assert!(shown.contains("→ 允许一次"), "{shown}");
        assert!(!shown.contains("点击展开"), "no click hint on it:\n{shown}");

        let rect = h.compose(size).part("stream").unwrap().rect;
        let (id, kind) = (rect.y..rect.bottom())
            .filter_map(|y| h.block_at(2, y))
            .find(|(_, kind)| *kind == "choice")
            .expect("the folded approval answers a click");
        h.toggle_block(id, kind);
        let open = h.compose(size).rows().join("\n");
        assert!(
            open.contains("ANSWERED-BODY"),
            "the click opened it:\n{open}"
        );

        h.toggle_block(id, kind);
        assert_eq!(
            h.compose(size).rows().join("\n"),
            shown,
            "clicking it again folds it back"
        );
    }

    /// ctrl-t's opening step opens answered approvals along with the calls, and
    /// the next step folds them again — the way to read one with no click to
    /// reach it (the mouse handed back).
    #[test]
    fn ctrl_t_opens_answered_approvals_with_the_calls() {
        let h = host();
        {
            let mut stream = h.stream.write().unwrap();
            stream.writer("asks").emit(
                crate::block::Coord::default(),
                Arc::new(crate::content::ChoiceBlock {
                    question: "bash  git commit -F - <<'EOF'\nTHE-BODY\nEOF".into(),
                    options: vec!["允许一次".into()],
                    answer: Some("允许一次".into()),
                }),
            );
        }
        let size = (80, 40);
        let folded = h.compose(size).rows().join("\n");
        assert!(!folded.contains("THE-BODY"), "folded by default:\n{folded}");

        h.presentation.write().unwrap().toggle("tool_call");
        let open = h.compose(size).rows().join("\n");
        assert!(open.contains("THE-BODY"), "ctrl-t opened it:\n{open}");

        h.presentation.write().unwrap().toggle("tool_call");
        let again = h.compose(size).rows().join("\n");
        assert!(
            !again.contains("THE-BODY"),
            "the next step folds it:\n{again}"
        );
    }

    /// A write or an edit refuses the fold every other call takes.
    ///
    /// A file changed, and while the call is open it draws that change as a diff
    /// (`ToolCallBlock::diff_view`) — which is what the row is for. Folded it was
    /// the call and never its result: `● …` over one `⎿ EditFile(path)` line.
    ///
    /// Both calls are the same age on the same screen, and neither is folded by
    /// hand: every call is a lid from the moment it opens, which is the state the
    /// comparison needs.
    #[test]
    fn an_edit_refuses_the_fold_a_read_takes() {
        let h = host();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: "改一处,再读一个".into(),
            reasoning: String::new(),
            tool_calls: vec![
                atomcode_kernel::tool::ToolCall {
                    id: "e1".into(),
                    name: "edit_file".into(),
                    arguments: r#"{"file_path":"a.rs"}"#.into(),
                },
                atomcode_kernel::tool::ToolCall {
                    id: "r1".into(),
                    name: "read_file".into(),
                    arguments: r#"{"file_path":"b.rs"}"#.into(),
                },
            ],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "e1".into(),
            content: "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-fn main() {}\n+fn main() { }\n".into(),
            is_error: false,
            images: Vec::new(),
        });
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "r1".into(),
            // Two lines, so the folded form can only say how many there are: a
            // one-line result rides the summary itself (`· …`), which would make
            // the assertion below prove nothing.
            content: "first line\nSECOND_LINE_MARKER\n".into(),
            is_error: false,
            images: Vec::new(),
        });

        let calls = {
            let stream = h.stream.read().expect("stream poisoned");
            stream
                .slots()
                .iter()
                .filter(|slot| slot.block().kind() == "tool_call")
                .count()
        };
        assert_eq!(calls, 2, "two calls to judge");

        let screen = h.compose((90, 40)).rows().join("\n");
        assert!(
            screen.contains("fn main() { }"),
            "the edit's diff is drawn:\n{screen}"
        );
        assert!(
            !screen.contains("SECOND_LINE_MARKER"),
            "and the read receded to its summary:\n{screen}"
        );
    }

    #[test]
    fn a_loaded_skill_takes_the_fold_a_read_takes() {
        // It used to refuse the fold, in the same sentence as a write and an
        // edit: loading a skill was read as "a change in how the agent will
        // behave", and collapsing it as hiding "the most consequential thing
        // that happened". What the screen has to keep is that a skill was loaded
        // and *which one*, and that is on the row. What folds away is the
        // fetched body — the same shape of thing as a `read_file` result, which
        // has always folded.
        //
        // For the same reason it is not one of a count: `其他 1 步` would not say
        // which skill.
        let h = host();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: "加载一个技能,再读一个".into(),
            reasoning: String::new(),
            tool_calls: vec![
                atomcode_kernel::tool::ToolCall {
                    id: "s1".into(),
                    name: "use_skill".into(),
                    arguments: r#"{"name":"ponytail"}"#.into(),
                },
                atomcode_kernel::tool::ToolCall {
                    id: "r1".into(),
                    name: "read_file".into(),
                    arguments: r#"{"file_path":"b.rs"}"#.into(),
                },
            ],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "s1".into(),
            // Two lines, so the folded form can only say how many there are: a
            // one-line body rides the summary itself, which would prove less.
            content: "# Ponytail\nSKILL_BODY_MARKER\n".into(),
            is_error: false,
            images: Vec::new(),
        });
        h.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "r1".into(),
            content: "first line\nSECOND_LINE_MARKER\n".into(),
            is_error: false,
            images: Vec::new(),
        });

        let screen = h.compose((90, 40)).rows().join("\n");
        assert!(
            !screen.contains("SKILL_BODY_MARKER"),
            "the skill's body receded to its row:\n{screen}"
        );
        assert!(
            !screen.contains("SECOND_LINE_MARKER"),
            "and so did the read's:\n{screen}"
        );
        assert!(
            screen.contains("ponytail"),
            "and the row still says which skill was loaded:\n{screen}"
        );
    }

    #[test]
    fn a_block_that_cannot_be_clicked_still_folds_by_key() {
        // 「能折叠」and「能点击」are two questions, and writing them as one
        // predicate once broke ctrl-r: making a kind unclickable silently made
        // it unfoldable too. Prose is the standing example — never a click
        // target, still foldable by key.
        assert!(
            !CLICKABLE.contains(&"assistant"),
            "prose is not a click target"
        );
        let h = fed();
        // A one-line answer would prove nothing: folded and open would render
        // the same row. The block has to be long enough that folding it is a
        // difference anyone could see.
        let answer = (1..=8)
            .map(|n| format!("第 {n} 行:一段足够长的回答,折叠起来和不折叠不是同一屏"))
            .collect::<Vec<_>>()
            .join("\n");
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 12,
            round: 0,
            text: answer,
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        let open = h.compose((80, 40)).rows().join("\n");
        assert!(open.contains("第 8 行"), "the whole answer is up:\n{open}");
        h.presentation.write().unwrap().toggle("assistant");
        let folded = h.compose((80, 40)).rows().join("\n");
        assert_ne!(open, folded, "prose stopped folding by key");
        assert!(
            !folded.contains("第 8 行"),
            "folded means hidden:\n{folded}"
        );
    }

    #[test]
    fn new_output_does_not_slide_the_view_out_from_under_a_reader() {
        // The complaint this answers: while the model is producing, the reader
        // scrolls up to study something and it walks off the top, because the
        // offset is measured from a bottom that keeps moving.
        let h = fed();
        let size = (80, 16);
        let _ = h.compose(size); // the width has to be known to measure growth
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(4);
        let read = |f: &crate::frame::Frame| {
            f.part("stream")
                .unwrap()
                .lines
                .iter()
                .map(|l| l.plain())
                .collect::<Vec<_>>()
        };
        let held = read(&h.compose(size));

        for n in 0..3 {
            h.absorb(&SessionEvent::AssistantChunk {
                delta: format!("more output, line {n}\n"),
                reasoning: false,
                turn: 9,
                round: 0,
            });
        }
        assert_eq!(
            read(&h.compose(size)),
            held,
            "the screen moved while it was being read"
        );

        // And following resumes the moment the reader asks for it.
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos::BOTTOM;
        let following = read(&h.compose(size));
        assert_ne!(following, held);
        assert!(
            following.iter().any(|l| l.contains("line 2")),
            "the newest output is on screen: {following:?}"
        );
    }

    #[test]
    fn being_held_back_says_so_and_the_badge_is_the_way_out() {
        let h = fed();
        let size = (80, 16);
        let _ = h.compose(size);
        assert!(
            h.compose(size).part("jump-to-bottom").is_none(),
            "nothing to say while following"
        );

        {
            let mut moment = h.moment.write().unwrap();
            moment.scroll = crate::moment::ScrollPos(7);
            moment.title = Some("Working session".into());
            moment.title_user_set = true;
        }
        let frame = h.compose(size);
        let badge = frame.part("jump-to-bottom").expect("no badge");
        let text = badge.lines[0].plain();
        assert!(text.contains('7'), "it says how far behind: {text:?}");

        let input = frame.part(crate::modules::input::ID).unwrap();
        assert_eq!(badge.rect.y, input.rect.y);
        assert_eq!(badge.rect.right() + 1, input.rect.right());
        assert!(frame.rows()[usize::from(badge.rect.y)].contains("Working session"));
        assert!(h.jump_at(badge.rect.x, badge.rect.y));
        assert!(!h.jump_at(badge.rect.x.saturating_sub(1), badge.rect.y));
        assert!(frame.containment_violations().is_empty());
    }

    /// A step has a row of its own once it is listed, so a click opens the call it
    /// landed on and leaves its neighbours as they were —
    /// opening all of them buried the one asked for among the rest.
    #[test]
    fn a_click_opens_only_the_call_it_landed_on() {
        let h = fed();
        let _ = h.compose((80, 40));
        let calls: Vec<_> = {
            let stream = h.stream.read().unwrap();
            stream
                .slots()
                .iter()
                .filter(|s| s.block().kind() == "tool_call")
                .map(|s| s.block().id)
                .collect()
        };
        assert!(calls.len() >= 2, "need two calls in a row");
        let folded = |id| {
            h.presentation
                .read()
                .unwrap()
                .is_block_folded(id, "tool_call")
        };
        let (clicked, neighbour) = (calls[0], calls[1]);
        let (was, neighbour_was) = (folded(clicked), folded(neighbour));

        h.toggle_block(clicked, "tool_call");

        assert_eq!(
            folded(clicked),
            !was,
            "the call that was clicked did not move"
        );
        assert_eq!(
            folded(neighbour),
            neighbour_was,
            "its neighbour moved with it"
        );
    }

    #[test]
    fn a_few_steps_with_no_sort_of_their_own_are_named_rather_than_counted() {
        let shown = |names: &[&str]| {
            let h = host();
            for &name in names {
                let call = crate::content::ToolCallBlock::pending(name, name, "{}")
                    .with(crate::content::Outcome::Ok("ok".into()));
                h.stream
                    .write()
                    .unwrap()
                    .writer("bench")
                    .emit(crate::block::Coord::default(), Arc::new(call));
                let last = h.stream.read().unwrap().slots().last().unwrap().block().id;
                h.presentation.write().unwrap().fold_by_default(last);
            }
            h.compose((80, 30)).rows().join("\n")
        };
        let few = shown(&["list_skills", "describe_self"]);
        assert!(!few.contains("2 步"), "{few}");
        assert!(few.contains("技能"), "{few}");
        assert!(few.contains("DescribeSelf"), "{few}");
        let many = shown(&["list_skills", "describe_self", "recall", "remember"]);
        assert!(many.contains("执行了 4 步"), "{many}");
        let mixed = shown(&["list_skills", "read_symbol"]);
        assert!(mixed.contains("查看文件 1 次 · 其他 1 步"), "{mixed}");
    }

    #[test]
    fn opening_one_run_leaves_the_others_closed() {
        // The pointing gesture is the narrow one: ctrl-t moves every step in the
        // transcript, and a click must not. What it moves is the run under it,
        // whichever of its steps the row was drawn at.
        let _locale = crate::i18n::test_lock();
        let h = host();
        let read = |id: &'static str| {
            let args = serde_json::json!({"file_path": id, "intent": format!("看 {id}")});
            (id, "read_file", args, Some(("ok", false)))
        };
        round(&h, 1, "先看两个。", &[read("a"), read("b")]);
        round(&h, 2, "再看两个。", &[read("c"), read("d")]);
        let ids: Vec<_> = {
            let stream = h.stream.read().unwrap();
            let calls = stream.slots().iter().map(|s| s.block());
            calls
                .filter(|b| b.kind() == "tool_call")
                .map(|b| b.id)
                .collect()
        };
        for step in [ids[0], ids[1]] {
            h.toggle_block(step, STEPS_ROW);
            assert_eq!(
                written(&h),
                [
                    "● 先看两个。",
                    "",
                    "  查看文件 2 次 ▾",
                    "    ● 看 a",
                    "    ● 看 b",
                    "",
                    "● 再看两个。",
                    "",
                    "  查看文件 2 次 ▸",
                ]
            );
            h.toggle_block(step, STEPS_ROW);
            assert_eq!(written(&h)[2..5], ["  查看文件 2 次 ▸", "", "● 再看两个。"]);
        }
    }

    #[test]
    fn the_stream_gets_the_rows_the_chrome_does_not() {
        let h = fed();
        let m = Moment::default();
        let rows = h.stream_rows((80, 24), &m);
        assert!(
            rows > 0 && rows < 24,
            "status and prompt take their share: {rows}"
        );
        assert_eq!(
            h.compose((80, 24)).part("stream").unwrap().rect.h,
            rows,
            "the rows a scroll is measured against are the rows that get painted"
        );
    }

    #[test]
    fn scrolling_stops_at_the_oldest_line_not_past_it() {
        let h = fed();
        // A screen tall enough to hold the whole conversation has nowhere to go.
        let m = Moment::default();
        assert_eq!(h.scroll_limit((80, 200), &m), 0, "nothing above the fold");

        // A short one can go back exactly as far as there is more to read.
        let size = (80, 12);
        let limit = h.scroll_limit(size, &m);
        assert!(limit > 0, "the conversation does not fit in 12 rows");
        assert_eq!(
            limit,
            h.stream_height(size, &m) - h.stream_rows(size, &m) as usize,
            "what there is to read, minus what is already on screen"
        );

        // At the limit the oldest line is on screen. One line further used to
        // be reachable, and it emptied the region.
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
        let text = h.compose(size).rows().join("\n");
        assert!(
            !text.trim().is_empty(),
            "scrolled to the top, not into nothing"
        );
    }

    #[test]
    fn a_tail_taller_than_the_pane_still_leaves_the_top_of_the_scroll_reachable() {
        // The other half of the same property, now that the tail is part of the
        // sum. The cap in `cap_tail` has to be the *same* number in
        // `stream_height` and in the geometry: if the sum counted tail rows the
        // pane never drew, the last rows of the conversation would sit exactly
        // that far above the top of the scroll — reachable by the number and
        // not by the wheel.
        //
        // `scrolling_stops_at_the_oldest_line_not_past_it` above states the
        // arithmetic; this is what it looks like when it is wrong. The tail is
        // deliberately taller than the pane so the cap is in force: with a
        // short tail the two walks agree whether or not either caps.
        let h = host_with_the_shipped_tail();
        h.moment.write().unwrap().todo_expanded = true;
        // One row per fact, so the oldest line is easy to name.
        for i in 0..40 {
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 1,
                round: i,
                text: format!("marker-{i}"),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 40,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "t1".into(),
                name: "todowrite".into(),
                arguments: serde_json::json!({
                    "todos": (0..40).map(|i| serde_json::json!({
                        "content": format!("item {i}"),
                        "status": if i == 0 { "in_progress" } else { "pending" },
                    })).collect::<Vec<_>>()
                })
                .to_string(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        });

        let size = (80, 16);
        let m = h.moment.read().unwrap().clone();
        let rows = h.stream_rows(size, &m) as usize;
        let uncapped: usize = h
            .tail_heights(h.stream_room(size, &m), &m)
            .iter()
            .map(|(_, h)| *h as usize)
            .sum();
        assert!(
            uncapped > rows,
            "the tail asks for {uncapped} rows of a {rows}-row pane: the cap is idle \
             and this judgement cannot see it"
        );

        let limit = h.scroll_limit(size, &m);
        h.moment.write().unwrap().scroll = crate::moment::ScrollPos(limit);
        let text = h.compose(size).rows().join("\n");
        assert!(
            text.contains("marker-0"),
            "scrolled all the way back and the oldest line is not on screen — the \
             scroll bound counts rows the frame never drew:\n{text}"
        );
    }

    #[test]
    fn nothing_ever_draws_outside_its_rect_at_any_size() {
        let h = fed();
        for w in [1u16, 2, 10, 40, 200] {
            for ht in [1u16, 2, 5, 24, 60] {
                let f = h.compose((w, ht));
                assert!(
                    f.containment_violations().is_empty(),
                    "{w}×{ht}: {:?}",
                    f.containment_violations()
                );
                assert_eq!(f.rows().len(), ht as usize);
            }
        }
    }

    #[test]
    fn the_newest_line_is_the_last_one_drawn() {
        // With more to read than fits, the pane is full and there is no slack
        // anywhere, so this is about the order the walk fills the rows in — the
        // *padding* question (which end the slack goes) is the judgement below,
        // and the two are separate on purpose: a pane that cannot fill itself is
        // the only place they could be confused.
        let h = fed();
        // Assert on the stream's own part rather than on the whole screen: how
        // many rows the prompt happens to take is the input module's business.
        let frame = h.compose((80, 24));
        let stream = frame.part("stream").expect("the stream is placed");
        let last = stream
            .lines
            .iter()
            .rev()
            .find(|l| !l.plain().trim().is_empty())
            .expect("something was said");
        // The corpus's turn 2 ends on an unanswered question and a self-cancel;
        // the cancel now draws no separator (it closes on the composer), so the
        // last line on screen is that turn's refused question card.
        assert!(
            last.plain().contains("拒绝"),
            "the newest line is the last one on screen: {:?}",
            last.plain()
        );
    }

    #[test]
    fn a_conversation_shorter_than_its_pane_starts_at_the_top_of_it() {
        // The padding goes **below** the content. It did not, and nothing said
        // so: a session's opening block sat against the composer with the blank
        // rows above it, which reads as a screen ending rather than one that has
        // just started — and the whole suite stayed green through it, because
        // every judgement here was about *what* was drawn and none about where
        // the slack went.
        let h = host();
        h.absorb(&SessionEvent::AssistantMessage {
            turn: 1,
            round: 0,
            text: "the one thing said".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        let frame = h.compose((80, 24));
        let stream = frame.part("stream").expect("the conversation");
        assert!(
            stream.rect.h > 4,
            "the fixture has to leave room to spare, or there is no slack to \\
             place and this judgement is about nothing: {:?}",
            stream.rect
        );

        let rows: Vec<String> = stream.lines.iter().map(|l| l.plain()).collect();
        let first = rows
            .iter()
            .position(|l| !l.trim().is_empty())
            .expect("something was said");
        assert_eq!(
            first, 0,
            "the conversation starts at the top of its pane, not against the \\
             composer: {rows:?}"
        );
        assert!(
            rows[0].contains("the one thing said"),
            "and it is the thing that was said: {rows:?}"
        );
        assert!(
            rows.last().is_some_and(|l| l.trim().is_empty()),
            "with the room left over underneath it, where the next line will \\
             land: {rows:?}"
        );

        // The control, and the half that keeps the change from being read
        // backwards: with more than a screenful there is no slack at all, so
        // moving the padding cannot have moved anything. Without this, "the
        // padding moved" and "the scroll was reversed" look the same from the
        // short case above.
        let full = fed();
        let frame = full.compose((80, 24));
        let stream = frame.part("stream").expect("the conversation");
        let trailing = stream
            .lines
            .iter()
            .rev()
            .take_while(|l| l.plain().trim().is_empty())
            .count();
        assert_eq!(
            trailing,
            0,
            "a pane with more to show than fits has no slack to place, so the \\
             newest row is the last row: {:?}",
            stream.lines.iter().map(|l| l.plain()).collect::<Vec<_>>()
        );
    }

    /// Hidden reasoning in the turn that just ended is what the one-time
    /// "ctrl-o shows it" line is said for — and only that: once reasoning is
    /// on the screen, or the latest turn did not think, there is nothing to
    /// point at.
    #[test]
    fn hidden_reasoning_in_the_last_turn_is_noticed_and_only_then() {
        assert!(!host().last_turn_reasoning_hidden(), "an empty screen");

        // The conformance log's first turn thinks; its second does not.
        let first_turn = || {
            let h = host();
            for f in conformance::facts()
                .into_iter()
                .take_while(|f| !matches!(f, SessionEvent::TurnStart { turn: 2 }))
            {
                h.absorb(&f);
            }
            h
        };

        let h = first_turn();
        assert!(
            h.last_turn_reasoning_hidden(),
            "turn 1 thought, off the screen"
        );

        h.presentation.write().unwrap().toggle("reasoning");
        assert!(
            !h.last_turn_reasoning_hidden(),
            "a lid is on screen: the key has been found"
        );

        assert!(
            !fed().last_turn_reasoning_hidden(),
            "the latest turn did not think; turn 1's reasoning is old news"
        );
    }

    #[test]
    fn reasoning_is_off_the_screen_by_default_and_the_key_brings_it_back() {
        // The reasoning channel is the working, not the answer. A lid between
        // every call — `◐ 思考 7 行` — is a row spent telling someone who is not
        // reading the working how much working there is that they are not
        // reading. So it opens off the screen, and ctrl-o (or `/reasoning`)
        // brings it back: a lid, then the whole thought, then away again.
        let h = fed();
        let away = h.compose((80, 40)).rows().join("\n");
        assert!(!away.contains("思考"), "a lid is on screen:\n{away}");
        assert!(!away.contains("hmm"), "and the words with it");

        let hashes_before: Vec<_> = h
            .stream
            .read()
            .unwrap()
            .settled_hashes()
            .into_iter()
            .collect();
        h.presentation.write().unwrap().toggle("reasoning");
        let lid = h.compose((80, 40)).rows().join("\n");
        assert!(
            lid.contains("思考"),
            "the key did not bring it back:\n{lid}"
        );
        assert!(!lid.contains("hmm"), "and did not spend the screen yet");

        h.presentation.write().unwrap().toggle("reasoning");
        let open = h.compose((80, 40)).rows().join("\n");
        assert!(open.contains("hmm"), "expanding shows them");
        assert_eq!(
            h.stream.read().unwrap().settled_hashes(),
            hashes_before,
            "presentation changed; content did not"
        );

        // And round again. A key that can bring this back is only half a key if
        // it cannot put it away: reasoning is the one kind a reader may take off
        // the screen, and this is the only way back to that.
        h.presentation.write().unwrap().toggle("reasoning");
        assert_eq!(
            h.compose((80, 40)).rows().join("\n"),
            away,
            "the cycle does not come back round"
        );
    }

    #[test]
    fn a_hidden_kind_is_a_row_the_scroll_does_not_count() {
        // The blanks test with the sign flipped, and the same failure behind it:
        // the painter skipping a block is only half of that decision. If the
        // height goes on counting rows of a block nobody drew, the top of the
        // transcript sits one row further away than the screen has rows, and
        // scrolling to the limit walks the first thing said off the top.
        let h = fed();
        let size = (80, 12);
        let at_limit = |h: &Host| -> Vec<String> {
            let m = Moment::default();
            h.moment.write().unwrap().scroll = crate::moment::ScrollPos(h.scroll_limit(size, &m));
            h.compose(size)
                .part("stream")
                .expect("the conversation")
                .lines
                .iter()
                .map(|l| l.plain())
                .collect()
        };

        let away = at_limit(&h);
        assert!(
            away.iter().any(|r| r.contains("fix the build")),
            "hidden: scrolled to the limit and the first thing said is gone: {away:?}"
        );

        // And the same with it back on screen. The count has to be the painter's
        // in either state — one of the two is otherwise measured against a
        // screen that is not the one in front of anybody.
        h.presentation.write().unwrap().toggle("reasoning");
        let lid = at_limit(&h);
        assert!(
            lid.iter().any(|r| r.contains("fix the build")),
            "shown: scrolled to the limit and the first thing said is gone: {lid:?}"
        );
    }

    #[test]
    fn a_hidden_nudge_can_be_read_without_hiding_the_budget_stop() {
        let h = host();
        let original = "Tools are disabled for this closing request.";
        h.absorb(&SessionEvent::Injected {
            turn: 1,
            origin: atomcode_harness::session::InjectionOrigin::InternalNudge,
            text: original.into(),
        });
        h.absorb(&SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_harness::seams::StopReason::MaxRounds,
            error: None,
        });
        let screen = || stream_rows(&h, (80, 24)).join("\n");
        let hidden = screen();
        assert!(!hidden.contains(original) && !hidden.contains("[nudge]"));
        assert!(hidden.contains(&*crate::i18n::t(crate::i18n::Msg::StopMaxRounds)));
        let toggle = || h.presentation.write().unwrap().toggle("injected:nudge");
        toggle();
        assert!(screen().contains("[nudge]") && !screen().contains(original));
        toggle();
        assert!(screen().contains(original));
        toggle();
        assert_eq!(screen(), hidden);
    }

    #[test]
    fn the_environments_own_injections_are_off_the_screen_and_a_peers_is_not() {
        // The corpus carries both, and they arrive as the same `SessionEvent` with
        // a different `origin`. That is the pair this test exists for: if the two
        // were keyed alike, hiding the reminder would hide the report, and the
        // team's answer would be gone from the transcript with nothing saying so.
        let h = fed();
        let screen = h.compose((80, 40)).rows().join("\n");

        assert!(
            !screen.contains("system-reminder") && !screen.contains("[reminder]"),
            "the reminder is on screen:\n{screen}"
        );
        // The report is on screen as its head — who came back — folded the way
        // a background result is; the words are one click away, not gone.
        assert!(
            screen.contains("scout 汇报回来了") && !screen.contains("[scout]"),
            "a teammate's report is an answer, and it is gone:\n{screen}"
        );
        h.presentation.write().unwrap().toggle("injected:peer");
        let open = h.compose((80, 40)).rows().join("\n");
        assert!(
            open.contains("sessions are made in agent.rs"),
            "opened, the report is there in full:\n{open}"
        );
        h.presentation.write().unwrap().toggle("injected:peer");

        // And back, one step at a time — the hidable cycle, same as reasoning: a
        // lid naming the kind, then the text, then away again. The group gesture
        // is `/showinject` with no argument.
        h.presentation
            .write()
            .unwrap()
            .toggle_many(crate::content::ENVIRONMENTAL_INJECTIONS.to_vec());
        let lid = h.compose((80, 40)).rows().join("\n");
        assert!(
            lid.contains("[reminder]"),
            "the group gesture did not put a lid on it:\n{lid}"
        );
        assert!(
            !lid.contains("keep going"),
            "a lid spends a row, not the text:\n{lid}"
        );
        assert!(
            !lid.contains("[memory]") && !lid.contains("[continuation]"),
            "a kind with nothing on screen grew a lid:\n{lid}"
        );

        h.presentation
            .write()
            .unwrap()
            .toggle_many(crate::content::ENVIRONMENTAL_INJECTIONS.to_vec());
        let open = h.compose((80, 40)).rows().join("\n");
        assert!(
            open.contains("keep going"),
            "expanding shows what it said:\n{open}"
        );

        // Round again, back to where the screen started.
        h.presentation
            .write()
            .unwrap()
            .toggle_many(crate::content::ENVIRONMENTAL_INJECTIONS.to_vec());
        assert_eq!(
            h.compose((80, 40)).rows().join("\n"),
            screen,
            "the cycle does not come back round"
        );
    }

    #[test]
    fn the_slash_menu_floats_over_the_layout_and_moves_nothing() {
        // 「上拉，盖在上面，不改变其它组件的大小」. The menu is drawn as a part
        // after the layout has been resolved, so opening it must not move a
        // single rect: the conversation keeps its rows, the field keeps its
        // height, the status bar stays put. It covers what is above the field
        // instead of taking room from it.
        let h = fed();
        let size = (80, 24);
        let before = h.compose(size);
        let stream = before.part("stream").expect("the conversation").rect;
        let field = before.part("input").expect("the field").rect;
        let status = before.part("status").expect("the status line").rect;

        h.set_menu(vec![
            crate::menu::Item::new("help", "help").about("看命令"),
            crate::menu::Item::new("compact", "compact").about("压缩上下文"),
        ]);
        let after = h.compose(size);

        let menu = after.part("menu").expect("the menu is on screen");
        assert_eq!(
            after.part("stream").unwrap().rect,
            stream,
            "the conversation was resized to make room for the menu"
        );
        assert_eq!(
            after.part("input").unwrap().rect,
            field,
            "the field was resized to make room for the menu"
        );
        assert_eq!(after.part("status").unwrap().rect, status);
        assert_eq!(
            menu.rect.w, field.w,
            "the menu lines up with the field it rose out of"
        );
        assert_eq!(
            menu.rect.bottom(),
            field.y,
            "the menu sits directly against the field's top rule, its margin row included"
        );
        assert!(
            menu.rect.y < field.y,
            "the menu rose into the space above the field"
        );
        let drawn = &menu.lines;
        assert!(
            drawn.iter().any(|l| l.plain().contains("/help")),
            "the menu's own contents are drawn: {drawn:?}"
        );
        // The point of it being a panel rather than a list of words: every row
        // is filled to the rect with a panel background, so what it covers is
        // covered. A row of text spans that stopped at the last word would let
        // the conversation show through on the right.
        //
        // Two backgrounds are legitimate and no third one is: the plain panel,
        // and the one step brighter patch that says "this is the row a return
        // would take". The margin row at the foot is the plain one.
        let plain = Some(crate::frame::Color::role(crate::theme::Role::PanelBg));
        let lit = Some(crate::frame::Color::role(crate::theme::Role::PanelSelBg));
        for (i, line) in drawn.iter().enumerate() {
            assert_eq!(
                line.width(),
                menu.rect.w as usize,
                "menu row {i} does not fill the panel: {line:?}"
            );
            let want = if i == 0 { lit } else { plain };
            let bg = menu
                .lines
                .iter()
                .map(|l| l.spans.iter().map(|s| s.style.bg).collect::<Vec<_>>())
                .nth(i)
                .unwrap();
            assert!(
                line.spans.iter().all(|s| s.style.bg == want),
                "menu row {i} has cells with the wrong background ({bg:?}): {line:?}"
            );
        }

        h.set_menu(Vec::new());
        assert!(
            h.compose(size).part("menu").is_none(),
            "closing the menu takes its part away"
        );
    }

    /// A menu of `n` commands, as the composer's row would build it.
    fn menu_of(n: usize) -> Vec<crate::menu::Item> {
        (0..n)
            .map(|i| crate::menu::Item::new(format!("cmd{i}"), format!("cmd{i}")).about("does it"))
            .collect()
    }

    #[test]
    fn the_slash_menu_opens_with_its_first_row_lit() {
        // The requirement, at the level the host owns it: whatever narrowed the
        // list, the picture that comes out has row 0 highlighted. A cursor
        // carried across a narrowing would be pointing at whatever happens to
        // be in that slot now.
        let h = fed();
        let size = (80, 24);
        h.set_menu(menu_of(3));
        let frame = h.compose(size);
        let menu = frame.part("menu").expect("the menu is on screen");
        let lit = bright_rows(&menu.lines);
        assert_eq!(
            lit,
            vec![0],
            "the first row is the one that should be lit: {:?}",
            menu.lines.iter().map(|l| l.plain()).collect::<Vec<_>>()
        );

        // Narrowing recomputes the list, and the cursor starts over: the row
        // that was lit is not the same command once the list has changed.
        h.set_menu(menu_of(2));
        let menu = h.compose(size).part("menu").expect("still open").clone();
        assert_eq!(bright_rows(&menu.lines), vec![0]);
    }

    /// Which rows of a drawn panel are the brighter one.
    fn bright_rows(lines: &[Line]) -> Vec<usize> {
        let bright = Some(crate::frame::Color::role(crate::theme::Role::PanelSelBg));
        lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.spans.first().is_some_and(|s| s.style.bg == bright))
            .map(|(i, _)| i)
            .collect()
    }

    #[test]
    fn moving_the_menu_cursor_moves_the_highlight_and_not_the_panel() {
        // Up/down walk the list; the panel stays where it grew out of. This is
        // the difference between a list and a thing that slides.
        let h = fed();
        let size = (80, 24);
        h.set_menu(menu_of(4));
        let before = h.compose(size).part("menu").expect("open").rect;

        assert!(h.menu_move_by(1), "there is a row below the first");
        let menu = h.compose(size).part("menu").expect("open").clone();
        assert_eq!(bright_rows(&menu.lines), vec![1]);
        assert_eq!(menu.rect, before, "the panel moved with the cursor");

        assert!(h.menu_move_by(-1));
        let menu = h.compose(size).part("menu").expect("open").clone();
        assert_eq!(bright_rows(&menu.lines), vec![0]);
        assert!(!h.menu_move_by(-1), "and there is nothing above the first");
    }

    #[test]
    fn a_long_list_is_a_window_that_follows_the_cursor_rather_than_a_cut_off_one() {
        // The bug this fixes: the panel is capped at ten rows, and the list was
        // drawn from the top, so command eleven was unreachable — visible
        // nowhere and selectable nowhere. The window scrolls with the cursor, so
        // the cap costs no reachability.
        let h = fed();
        let size = (80, 24);
        h.set_menu(menu_of(15));
        let menu = h.compose(size).part("menu").expect("open").clone();
        // The last row of the panel is the margin, so the list has ten rows.
        assert_eq!(
            menu.lines.len(),
            11,
            "the panel is the window plus its margin"
        );

        for _ in 0..14 {
            assert!(h.menu_move_by(1));
        }
        let menu = h.compose(size).part("menu").expect("open").clone();
        let drawn: Vec<String> = menu.lines.iter().map(|l| l.plain()).collect();
        assert!(
            drawn.iter().any(|l| l.contains("/cmd14")),
            "the last command is on screen: {drawn:?}"
        );
        assert!(
            !drawn.iter().any(|l| l.contains("/cmd0 ")),
            "and the window moved off the top: {drawn:?}"
        );
        assert_eq!(
            bright_rows(&menu.lines),
            vec![9],
            "the lit row is the last of the window"
        );
    }

    #[test]
    fn a_press_on_the_slash_menu_hands_back_the_row_it_was_drawn_on() {
        // Answered from the frame that was painted, not from a second layout:
        // the row a press lands on has to be the row that was under it.
        let h = fed();
        let size = (80, 24);
        h.set_menu(menu_of(4));
        let menu = h.compose(size).part("menu").expect("open").clone();
        let rect = menu.rect;
        // The second row of the list — the margin is the last row of the panel.
        let y = rect.y + 1;
        assert_eq!(
            h.menu_click(rect.x + 3, y).as_deref(),
            Some("cmd1"),
            "the press picked the row it was drawn on"
        );
        // And it is the highlight that moved, not just the return value.
        let menu = h.compose(size).part("menu").expect("open").clone();
        assert_eq!(bright_rows(&menu.lines), vec![1]);
    }

    #[test]
    fn a_press_beside_the_slash_menu_is_not_its_business() {
        let h = fed();
        let size = (80, 24);
        h.set_menu(menu_of(4));
        h.compose(size);
        assert_eq!(h.menu_click(0, 0), None, "the corner is not a menu row");
        assert_eq!(
            h.menu_selected().as_deref(),
            Some("cmd0"),
            "and nothing moved"
        );
    }

    #[test]
    fn the_pointer_lights_the_row_it_is_over_on_the_slash_menu() {
        let h = fed();
        let size = (80, 24);
        h.set_menu(menu_of(4));
        let menu = h.compose(size).part("menu").expect("open").clone();
        let rect = menu.rect;
        assert!(
            h.menu_hover(rect.x + 3, rect.y + 2),
            "the third row is a row the pointer moved onto"
        );
        assert_eq!(h.menu_selected().as_deref(), Some("cmd2"));
        assert!(
            !h.menu_hover(rect.x + 3, rect.y + 2),
            "a move inside the row it is already on is not news"
        );
        assert!(
            !h.menu_hover(0, 0),
            "and a move off the panel is not either"
        );
        assert_eq!(h.menu_selected().as_deref(), Some("cmd2"));
    }

    #[test]
    fn the_context_menu_floats_over_the_layout_and_moves_nothing() {
        // The same rule the slash menu follows, and for the same reason: a
        // panel that resizes the conversation as it appears is worse than none.
        // It also has to sit *under the pointer*, which is the difference
        // between this one and the slash menu.
        let h = fed();
        let size = (80, 24);
        let before = h.compose(size);
        let stream = before.part("stream").expect("the conversation").rect;
        let field = before.part("input").expect("the field").rect;

        h.open_context_menu(
            (6, field.y + 1),
            vec![
                crate::menu::Item::new("copy", "复制全文"),
                crate::menu::Item::new("paste", "粘贴"),
            ],
        );
        let after = h.compose(size);

        assert_eq!(
            after.part("stream").unwrap().rect,
            stream,
            "the conversation was resized to make room for the menu"
        );
        assert_eq!(
            after.part("input").unwrap().rect,
            field,
            "the field was resized to make room for the menu"
        );
        let menu = after.part("context-menu").expect("the menu is on screen");
        assert_eq!(menu.rect.x, 6, "it opens at the cell it was asked for");
        assert_eq!(
            menu.rect.y + 1,
            field.y + 1,
            "its first item sits under the pointer, its frame one row above"
        );
        let drawn: Vec<String> = menu.lines.iter().map(|l| l.plain()).collect();
        assert!(
            drawn.iter().any(|l| l.contains("复制全文")),
            "the menu's own items are drawn: {drawn:?}"
        );

        assert!(h.close_context_menu(), "closing says there was one");
        assert!(
            h.compose(size).part("context-menu").is_none(),
            "closing the menu takes its part away"
        );
        assert!(
            !h.close_context_menu(),
            "closing again says there was nothing to close"
        );
    }

    #[test]
    fn the_context_menu_takes_its_own_keys_and_gives_them_back_when_it_closes() {
        use crate::surface::KeyPress;
        let h = fed();
        assert!(
            h.context_menu_key(KeyPress::plain(crate::surface::Key::Down))
                .is_none(),
            "with nothing open the menu claims no keys"
        );

        h.open_context_menu(
            (0, 0),
            vec![
                crate::menu::Item::new("copy", "复制全文"),
                crate::menu::Item::new("send", "发送"),
            ],
        );
        let step = h
            .context_menu_key(KeyPress::plain(crate::surface::Key::Down))
            .expect("an open menu claims the key");
        assert_eq!(step, crate::menu::Step::Stay, "moving keeps it open");
        assert!(h.context_menu_open());

        let step = h
            .context_menu_key(KeyPress::plain(crate::surface::Key::Enter))
            .expect("still open");
        assert_eq!(step, crate::menu::Step::Picked("send".into()));
        assert!(
            !h.context_menu_open(),
            "picking an item closes the menu — it does not stay up over the answer"
        );

        // And the keyboard is the screen's again, not the closed menu's.
        h.open_context_menu((0, 0), vec![crate::menu::Item::new("copy", "复制全文")]);
        assert_eq!(
            h.context_menu_key(KeyPress::plain(crate::surface::Key::Esc)),
            Some(crate::menu::Step::Dismissed)
        );
        assert!(!h.context_menu_open());
    }

    #[test]
    fn a_press_outside_the_context_menu_closes_it_without_choosing() {
        use crate::host::ContextClick;
        let h = fed();
        let field = h.compose((80, 24)).part("input").unwrap().rect;
        h.open_context_menu(
            (6, field.y),
            vec![crate::menu::Item::new("copy", "复制全文")],
        );

        // Far from the menu: the caller is told it was not a choice, and the
        // menu has been put away so the press can mean whatever it meant.
        assert_eq!(
            h.context_menu_click(0, 0, (80, 24)),
            ContextClick::Outside,
            "a press elsewhere is not a choice off the menu"
        );
        assert!(!h.context_menu_open());

        // With nothing open, the menu has no opinion about the pointer at all.
        assert_eq!(h.context_menu_click(0, 0, (80, 24)), ContextClick::NotOpen);
    }

    #[test]
    fn a_press_on_a_row_picks_that_row() {
        use crate::host::ContextClick;
        let h = fed();
        let field = h.compose((80, 24)).part("input").unwrap().rect;
        h.open_context_menu(
            (6, field.y),
            vec![
                crate::menu::Item::new("copy", "复制全文"),
                crate::menu::Item::new("send", "发送"),
            ],
        );
        let rect = h.compose((80, 24)).part("context-menu").expect("open").rect;
        assert_eq!(
            h.context_menu_click(rect.x, rect.y + 2, (80, 24)),
            ContextClick::Picked(crate::menu::Step::Picked("send".into())),
            "the row under the pointer is the row that is chosen"
        );
        assert!(!h.context_menu_open());
    }

    #[test]
    fn a_selection_menu_keeps_off_the_words_and_rides_them_when_they_scroll() {
        // #1630 in one test. The panel raised over a selection is *about* those
        // words: it must not cover them, and it must follow them as the view
        // moves under them — the screen cell the button went down on is left
        // behind the moment the conversation scrolls.
        let h = fed();
        let size = (80, 24);
        // Long enough that the view has somewhere to move to.
        for i in 0..40 {
            h.absorb(&SessionEvent::AssistantMessage {
                turn: 1,
                round: i,
                text: format!("row {i}"),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
        }
        let (row, width) = {
            let view = h
                .block_view(size, &h.moment.read().expect("moment poisoned"))
                .expect("a view onto the conversation");
            // A row in the middle of the window, so scrolling keeps it on screen
            // and there is room below it for the panel both before and after.
            (view.top() + view.rect.h as usize / 2, view.rect.w)
        };
        {
            let mut m = h.moment.write().expect("moment poisoned");
            m.stream_selection = Some(crate::moment::StreamSelection {
                anchor: (0, row),
                head: (6.min(width.saturating_sub(1)), row),
                extended: false,
            });
            m.scroll = crate::moment::ScrollPos::BOTTOM;
        }
        h.open_selection_menu(
            (2, 4),
            vec![
                crate::menu::Item::new("copy-selected", "复制选中"),
                crate::menu::Item::new("paste", "粘贴"),
            ],
        );

        let words = |h: &Host| -> Rect {
            let m = h.moment.read().expect("moment poisoned");
            let sel = m.stream_selection.expect("a selection");
            let view = h
                .block_view(size, &m)
                .expect("a view onto the conversation");
            selection_rect(crate::moment::Selection {
                anchor: view.screen_of(sel.anchor),
                head: view.screen_of(sel.head),
            })
        };
        let overlaps = |a: Rect, b: Rect| {
            a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
        };

        let before = words(&h);
        let menu = h.compose(size).part("context-menu").expect("open").rect;
        assert!(
            !overlaps(menu, before),
            "the menu covers the words it is about: {menu:?} vs {before:?}"
        );
        let gap = menu.y as i32 - before.y as i32;

        // The view moves under the words, as streaming does while a person is
        // reading. The words move up the screen.
        h.moment.write().expect("moment poisoned").scroll = crate::moment::ScrollPos(3);
        let after = words(&h);
        assert_ne!(
            before, after,
            "the words did not move; nothing is under test"
        );
        let menu_after = h.compose(size).part("context-menu").expect("open").rect;
        assert!(
            !overlaps(menu_after, after),
            "the menu covers the words after a scroll: {menu_after:?} vs {after:?}"
        );
        assert_eq!(
            menu_after.y as i32 - after.y as i32,
            gap,
            "the menu did not move with the words — it was left at the old cell"
        );
    }

    #[test]
    fn an_unmounted_module_leaves_the_others_alone() {
        let h = fed();
        let with = h.compose((80, 24));
        h.modules.remove_view("status");
        let without = h.compose((80, 24));
        assert!(without.part("status").is_none());
        assert!(without.part("input").is_some(), "the rest still draws");
        assert!(with.rows().len() == without.rows().len());
    }

    #[test]
    fn a_module_mounted_mid_conversation_appears_on_the_next_frame() {
        let h = fed();
        assert!(h.compose((80, 24)).part("mascot").is_none());
        h.modules
            .add_view(Arc::new(Mounted::<status::Mascot>::new()))
            .unwrap();
        h.layout.set(Region::split(
            crate::region::Dir::Vertical,
            crate::region::Constraint::Cells(1),
            Region::view("mascot"),
            default_layout(),
        ));
        assert!(
            h.compose((80, 24)).part("mascot").is_some(),
            "the registry is read fresh, not snapshotted"
        );
    }

    #[test]
    fn a_panel_a_person_opened_has_somewhere_on_the_frame_to_be_drawn() {
        // The failure this guards is silent and total, which is why it needed a
        // person at a real terminal to find it: a panel module can be mounted,
        // accepted by `Host::toggle_mcp`'s `has_view` check, and have its state
        // open — the other panels even step aside — while `TAIL` never names
        // it. Then the layout tree has no rect for it, `render` is never
        // called, and the screen shows nothing at all; the keys still route to
        // the panel (`Wake::Input`'s arms ask `mcp_open()`), so the person sees
        // a screen that has stopped answering until Escape clears the state.
        //
        // No assertion on `moment.mcp_panel` can see that: the state is
        // exactly right. Only a composed frame can, so this one mounts the
        // module **by hand** rather than off `TAIL` — a fixture built from
        // `TAIL` would go on passing while the shipped arrangement lost the
        // panel, which is the whole trap.
        let h = fed();
        h.modules
            .add_view(Arc::new(Mounted::<crate::modules::mcp::Mcp>::new()))
            .unwrap();
        assert!(h.toggle_mcp(), "the panel opens");
        assert!(
            h.compose((80, 24)).part(crate::modules::mcp::ID).is_some(),
            "a panel that is open has to be somewhere on the frame"
        );
    }

    /// 一个在等人的后台会话，照面板要的样子。
    fn waiting_bg(session: &str) -> crate::bg::BgView {
        crate::bg::BgView::from_host(vec![atomcode_host_api::BackgroundSession {
            session: session.into(),
            title: Some("review".into()),
            state: atomcode_host_api::BackgroundState::Waiting,
            created_at: 1,
            last: Some("Allow?".into()),
            stats: None,
            origin: None,
        }])
    }

    /// The keyboard does not stay with a team panel whose rows went: the
    /// background review the person was pointing at finished. Typing goes back
    /// to the composer, and the next panel to appear does not take it.
    #[test]
    fn the_keyboard_comes_back_when_the_panel_s_rows_go() {
        let h = host();
        let review = |state| {
            crate::bg::BgView::from_host(vec![atomcode_host_api::BackgroundSession {
                session: "review".into(),
                title: Some("code-review".into()),
                state,
                created_at: 1,
                last: None,
                stats: None,
                origin: Some("lead".into()),
            }])
        };
        use atomcode_host_api::BackgroundState as S;
        h.moment.write().unwrap().lead = "lead".into();
        h.show_bg(review(S::Running));
        h.moment.write().unwrap().team_collapsed = true;
        assert!(crate::modules::team::targets(&h.moment.read().unwrap()).is_empty());
        assert!(h.focus_team());
        assert!(!h.moment.read().unwrap().team_collapsed);
        assert!(h.team_focused());
        h.show_bg(review(S::Done));
        assert!(!h.team_focused(), "nothing left to point at");
        h.show_bg(review(S::Running));
        assert!(
            !h.team_focused(),
            "a panel that came back was not handed it"
        );
    }

    /// A press on a background row of the team panel opens `/bg` with the
    /// cursor on that session — not the first one — and nothing to go back to.
    #[test]
    fn a_background_row_opens_the_panel_at_its_session() {
        let mods = Arc::new(Modules::new());
        mods.add_view(Arc::new(Mounted::<crate::modules::bg::Bg>::new()))
            .unwrap();
        let h = Host::new(mods, default_layout());
        let session = |id: &str, state| atomcode_host_api::BackgroundSession {
            session: id.into(),
            title: Some(id.into()),
            state,
            created_at: 1,
            last: None,
            stats: None,
            origin: Some("lead".into()),
        };
        use atomcode_host_api::BackgroundState as S;
        h.moment.write().unwrap().lead = "lead".into();
        assert!(h.show_bg(crate::bg::BgView::from_host(vec![
            session("first", S::Running),
            session("review", S::Running),
        ])));
        assert!(h.team_target_is_background("review"));
        assert!(!h.team_target_is_background("lead"));
        assert!(h.open_bg_at("review"));
        let m = h.moment.read().unwrap();
        let panel = m.bg_panel.as_ref().expect("the panel is up");
        assert_eq!(m.bg.at(panel.cursor).map(|s| s.id.as_str()), Some("review"));
        assert_eq!(panel.moved, None, "Esc only puts it away");
        assert_eq!(
            panel.return_to.as_deref(),
            Some("lead"),
            "opening from the team strip carries its way back"
        );
    }

    /// 屏幕上有别的问题在等，后台的就先不提 —— 前台优先。
    #[test]
    fn a_background_question_stays_out_while_the_screen_has_one() {
        let h = host();
        assert!(h.show_bg(waiting_bg("b")));
        drop(h.asks.push(atomcode_harness::seams::Question::plain(
            "Allow?",
            &["yes", "no"],
        )));
        assert_eq!(h.bg_question_wanted(), None, "前台有问询，后台的排队");

        // 前台那个答掉、队列空了，才轮到它。
        h.asks.refuse_all();
        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
        assert_eq!(h.bg_question_wanted(), None, "已经在取，不再要第二次");
    }

    /// 提上来的是哪一条要记得住，才收得回去；收回去是取消，不是回答。
    #[tokio::test]
    async fn the_question_that_came_up_can_be_taken_back() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
        let (id, answer) = h
            .asks
            .push_with_id(atomcode_harness::seams::Question::plain(
                "Allow?",
                &["yes", "no"],
            ));
        assert!(h.bg_question_shown("b", id, 7));
        assert_eq!(h.bg_name("b").map(|(slot, _)| slot), Some(1));

        assert!(h.withdraw_bg_question("b"), "收得回去");
        assert!(answer.await.is_err(), "收回是取消，谁也不当它答过了");
        assert_eq!(
            h.bg_question_wanted().as_deref(),
            Some("b"),
            "收回去可以再提"
        );
        assert!(!h.withdraw_bg_question("z"), "不是它就没有可收的");
    }

    /// 它不再等了（被丢了、被换到前台、回合结束、被取消、失败），屏幕就把它收回去。
    #[tokio::test]
    async fn a_question_whose_session_stopped_waiting_is_taken_back() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
        let (id, answer) = h
            .asks
            .push_with_id(atomcode_harness::seams::Question::plain(
                "Allow?",
                &["yes", "no"],
            ));
        assert!(h.bg_question_shown("b", id, 7));

        // 列表变了：它不在后台了。
        assert!(h.show_bg(crate::bg::BgView::new(Vec::new())));
        assert!(h.drop_stale_bg_question(), "收回去");
        assert!(answer.await.is_err(), "收回是取消，不是拒绝");
        assert!(!h.drop_stale_bg_question(), "已经没有了，第二次无事");

        // 换成另一个还在等的会话：它在等，凭什么收。
        h.show_bg(waiting_bg("c"));
        assert_eq!(h.bg_question_wanted().as_deref(), Some("c"));
        assert!(!h.drop_stale_bg_question());
    }

    /// 回合结束、被取消、失败最常见的样子：会话没有从列表里消失，只是不再
    /// `waiting` 了（宿主把它标成 `Done`/`Cancelled`/`Failed`/`Running`）。
    /// 收回不看它还在不在列表里，只看它还等不等人。
    #[tokio::test]
    async fn a_session_still_listed_but_no_longer_waiting_is_taken_back() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
        let (id, answer) = h
            .asks
            .push_with_id(atomcode_harness::seams::Question::plain(
                "Allow?",
                &["yes", "no"],
            ));
        assert!(h.bg_question_shown("b", id, 7));

        // 还在列表里，同一个 id —— 只是回合已经结束，不再 waiting。
        assert!(h.show_bg(crate::bg::BgView::from_host(vec![
            atomcode_host_api::BackgroundSession {
                session: "b".into(),
                title: Some("review".into()),
                state: atomcode_host_api::BackgroundState::Done,
                created_at: 1,
                last: Some("done".into()),
                stats: None,
                origin: None,
            },
        ])));
        assert!(h.drop_stale_bg_question(), "还在列表里也收回去");
        assert!(answer.await.is_err(), "收回是取消，不是拒绝");
        assert!(
            !h.bg_question_answered("b", 7),
            "收回去的不算答过，不该被记成已答"
        );
        assert!(!h.settle_bg_question(), "已经收回了，没有可放下的");
    }

    /// 人在打字时不提:弹出来的面板会把他接下来敲的键(连回车)当成回答。
    #[test]
    fn a_background_question_waits_while_the_composer_has_text() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        h.moment.write().unwrap().input = "half a".into();
        assert!(!h.bg_question_ready());
        assert_eq!(h.bg_question_wanted(), None, "输入框有字,不提");
        h.moment.write().unwrap().input.clear();
        assert!(h.bg_question_ready());
        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
    }

    /// 没挂问询面板时,流尾那条兜底问题也要说清是哪个后台会话在问;自己那段对话的
    /// 问题照旧只有问题本身。
    #[test]
    fn the_fallback_question_says_which_background_session_asks() {
        let mut asked: crate::ask::Asked =
            atomcode_harness::seams::Question::plain("Allow?", &["yes", "no"]).into();
        assert_eq!(fallback_question(&asked).question, "Allow?");
        asked.from_background = Some("后台 [1] review 在问".into());
        let block = fallback_question(&asked);
        assert_eq!(block.question, "后台 [1] review 在问 · Allow?");
        assert_eq!(block.options.len(), 2);
    }

    /// 人在后台面板里(打新任务、回复、方向键挑行)时不提:键路由里问询一出来就抢走
    /// 所有键,首字母就成了回答。面板收起的那一刻才算能接。
    #[test]
    fn a_background_question_waits_while_the_background_panel_is_up() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        h.moment.write().unwrap().bg_panel = Some(crate::bg::Panel::new(None));
        assert!(h.keyboard_held_elsewhere());
        assert!(!h.bg_question_ready());
        assert_eq!(h.bg_question_wanted(), None, "后台面板开着,不提");
        assert!(h.close_bg());
        assert!(!h.keyboard_held_elsewhere());
        assert!(h.bg_question_ready());
        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
    }

    /// 提上来的那条答掉(这里走鼠标那条路)之后,每帧的对账把它放下,并记住答的是
    /// 哪一个请求:下一条提得上来,而那一个在答案送到之前再被取回时认得出来。
    #[test]
    fn an_answered_background_question_is_let_go_and_remembered() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
        let (ask, _answer) = h
            .asks
            .push_with_id(atomcode_harness::seams::Question::plain(
                "Allow?",
                &["yes", "no"],
            ));
        assert!(h.bg_question_shown("b", ask, 7));
        assert!(!h.settle_bg_question(), "还在屏幕上,不放");
        assert_eq!(h.bg_question_wanted(), None);

        h.asks.take_id(ask).expect("front").finish(vec![None]);
        assert!(h.settle_bg_question(), "答掉了,放下");
        assert!(!h.settle_bg_question(), "只放一次");
        assert!(h.bg_question_answered("b", 7), "记得答的是它");
        assert!(!h.bg_question_answered("b", 8), "别的请求不算");
        assert!(!h.bg_question_answered("c", 7), "别的会话不算");
        assert_eq!(
            h.bg_question_wanted().as_deref(),
            Some("b"),
            "放下之后可以再要"
        );
    }

    /// 换会话时提上来的那条后台问询被**收回**,不是被替人拒绝:等着的那一头看到的是
    /// 取消(`Err`),不是 `Ok(None)` —— 后者会被当成一次拒绝送回那个后台会话。
    #[tokio::test]
    async fn switching_sessions_takes_a_background_question_back_unanswered() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        h.bg_question_wanted();
        let (ask, answer) = h
            .asks
            .push_with_id(atomcode_harness::seams::Question::plain(
                "Allow?",
                &["yes", "no"],
            ));
        assert!(h.bg_question_shown("b", ask, 7));
        // 前台自己那条照旧是拒绝。
        let mine = h.asks.push(atomcode_harness::seams::Question::plain(
            "Mine?",
            &["yes", "no"],
        ));
        h.switch_session();
        assert!(answer.await.is_err(), "收回,不是回答");
        assert_eq!(mine.await.ok(), Some(None), "自己那条是拒绝");
        assert!(!h.settle_bg_question(), "收回去的不算答过");
        assert!(!h.bg_question_answered("b", 7));
    }

    /// 正在取的时候被挡掉的那次列表变化不丢:这一趟没提上来,就报出要再取一次。
    #[test]
    fn a_change_turned_away_while_fetching_asks_for_another_pull() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
        assert!(!h.let_go_bg_question("b"), "没有被挡掉的,不再取");

        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
        assert_eq!(h.bg_question_wanted(), None, "正在取");
        assert!(h.let_go_bg_question("b"), "挡掉过一次,再取");
        assert!(!h.take_bg_repull(), "只报一次");

        // 提上来了就不必替它再取:答完那一刻接着。
        assert_eq!(h.bg_question_wanted().as_deref(), Some("b"));
        assert_eq!(h.bg_question_wanted(), None);
        let (ask, _answer) = h
            .asks
            .push_with_id(atomcode_harness::seams::Question::plain("Allow?", &["yes"]));
        assert!(h.bg_question_shown("b", ask, 7));
        assert!(!h.take_bg_repull());
    }

    /// 在取的时候换走:收回「在取」,取回来的那一趟就放不上去。
    #[test]
    fn a_fetch_in_flight_is_superseded_by_a_switch() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        h.bg_question_wanted();
        assert!(h.withdraw_any_bg_question());
        assert!(!h.bg_question_shown("b", 1, 7), "这一趟已经被收回");
        assert!(!h.withdraw_any_bg_question(), "没有可收的");
    }

    /// 记着的那条答过的:同一会话报回别的请求或不在等了,就忘掉它;为它再取只取一次。
    #[test]
    fn the_answered_request_is_forgotten_once_it_is_gone() {
        let h = host();
        h.bg_question_done("b", 7);
        assert!(h.bg_answered_repull_once());
        assert!(!h.bg_answered_repull_once(), "只取这一次");
        assert!(h.bg_question_answered("b", 7));
        assert!(!h.bg_question_answered("c", 8), "别的会话不碰它");
        assert!(h.bg_question_answered("b", 7));
        assert!(!h.bg_question_answered("b", 8), "同一会话报回了别的请求");
        assert!(!h.bg_question_answered("b", 7), "记着的那条已经忘了");

        h.bg_question_done("b", 9);
        assert!(h.bg_answered_repull_once(), "新记下的一条重新算");
        h.bg_question_gone("c");
        assert!(h.bg_question_answered("b", 9), "别的会话不在等,不碰它");
        h.bg_question_gone("b");
        assert!(!h.bg_question_answered("b", 9));
    }

    /// 收回去的不算答过:下一次取回来还是它,照样提。
    #[test]
    fn a_withdrawn_background_question_is_not_remembered_as_answered() {
        let h = host();
        h.show_bg(waiting_bg("b"));
        h.bg_question_wanted();
        let (ask, _answer) = h
            .asks
            .push_with_id(atomcode_harness::seams::Question::plain(
                "Allow?",
                &["yes", "no"],
            ));
        h.bg_question_shown("b", ask, 7);
        assert!(h.withdraw_bg_question("b"));
        assert!(!h.settle_bg_question());
        assert!(!h.bg_question_answered("b", 7));
    }
    fn emit_poll(
        h: &Host,
        id: &str,
        job: &str,
        outcome: crate::content::Outcome,
        turn: u64,
        dir: &str,
    ) {
        let mut call = crate::content::ToolCallBlock::pending(
            id,
            "bash_poll",
            serde_json::json!({"job_id": job, "intent": format!("waiting-{id}")}).to_string(),
        )
        .with(outcome);
        call.dir = Some(dir.into());
        h.stream.write().unwrap().writer("poll-test").emit(
            crate::block::Coord {
                turn,
                ..Default::default()
            },
            Arc::new(call),
        );
    }

    #[test]
    fn unchanged_polls_merge_and_expand_without_losing_records_in_every_mode() {
        for mode in [ToolOutput::Head, ToolOutput::Each, ToolOutput::Group] {
            let h = host();
            h.presentation.write().unwrap().set_tool_output(mode);
            for id in ["p1", "p2", "p3"] {
                emit_poll(
                    &h,
                    id,
                    "bg-1",
                    crate::content::Outcome::Ok("status: running".into()),
                    1,
                    "/project",
                );
            }
            let rows = h.compose((110, 40)).rows().join("\n");
            assert_eq!(rows.matches("已检查 3 次").count(), 1, "{mode:?}: {rows}");
            assert!(!rows.contains("waiting-p1"), "repeated intents are hidden");
            let stream = h.stream.read().unwrap();
            assert_eq!(
                stream.slots().len(),
                3,
                "presentation must retain every record"
            );
            let id = stream.slots().last().unwrap().block().id;
            drop(stream);
            h.toggle_block(id, "tool_call");
            let rows = h.compose((110, 40)).rows().join("\n");
            assert!(
                !rows.contains("已检查 3 次"),
                "the lid must open: {mode:?}: {rows}"
            );
            for intent in ["waiting-p1", "waiting-p2", "waiting-p3"] {
                assert!(
                    rows.contains(intent),
                    "all calls must open: {mode:?}: {rows}"
                );
            }
            h.toggle_block(id, "tool_call");
            assert!(h
                .compose((110, 40))
                .rows()
                .join("\n")
                .contains("已检查 3 次"));
        }
    }

    /// The looks open from the first of them, so that one takes the row that was
    /// clicked, and none of what opened is above it.
    #[test]
    fn opening_the_row_of_several_looks_puts_the_first_where_it_was() {
        for mode in [ToolOutput::Head, ToolOutput::Each, ToolOutput::Group] {
            let h = host();
            h.presentation.write().unwrap().set_tool_output(mode);
            for turn in 1..12u64 {
                h.absorb(&SessionEvent::UserMessage {
                    text: format!("问题 {turn}"),
                    turn,
                    images: Vec::new(),
                });
            }
            for id in ["p1", "p2", "p3"] {
                emit_poll(
                    &h,
                    id,
                    "bg-1",
                    crate::content::Outcome::Ok("status: running".into()),
                    12,
                    "/project",
                );
            }
            for turn in 13..40u64 {
                h.absorb(&SessionEvent::UserMessage {
                    text: format!("问题 {turn}"),
                    turn,
                    images: Vec::new(),
                });
            }
            let size = (110, 30);
            let row = |what: &str| {
                let rows = h.compose(size).rows();
                rows.iter().position(|r| r.contains(what)).map(|y| y as u16)
            };
            row("问题");
            for _ in 0..200 {
                if row("已检查 3 次").is_some_and(|y| (5..10).contains(&y)) {
                    break;
                }
                h.moment.write().unwrap().scroll.0 += 1;
            }
            let at = row("已检查 3 次").expect("the row they share");
            let (id, kind) = h.block_at(6, at).expect("it answers a click");
            h.held_open_while(6, at, id, || h.toggle_block(id, kind));
            assert_eq!(row("waiting-p1"), Some(at), "{mode:?}");
        }
    }

    #[test]
    fn polls_do_not_merge_across_jobs_turns_directories_or_other_work() {
        for (job, turn, dir) in [
            ("bg-2", 1, "/project"),
            ("bg-1", 2, "/project"),
            ("bg-1", 1, "/elsewhere"),
        ] {
            let h = host();
            emit_poll(
                &h,
                "p1",
                "bg-1",
                crate::content::Outcome::Ok("status: running".into()),
                1,
                "/project",
            );
            emit_poll(
                &h,
                "p2",
                job,
                crate::content::Outcome::Ok("status: running".into()),
                turn,
                dir,
            );
            assert!(!h
                .compose((110, 40))
                .rows()
                .join("\n")
                .contains("已检查 2 次"));
        }
        let h = host();
        emit_poll(
            &h,
            "p1",
            "bg-1",
            crate::content::Outcome::Ok("status: running".into()),
            1,
            "/project",
        );
        emit_call(
            &h,
            Some(crate::content::Outcome::Ok("important output".into())),
        );
        emit_poll(
            &h,
            "p2",
            "bg-1",
            crate::content::Outcome::Ok("status: running".into()),
            1,
            "/project",
        );
        let rows = h.compose((110, 40)).rows().join("\n");
        assert!(!rows.contains("已检查 2 次"));
        assert!(
            rows.contains("important output"),
            "intervening work remains visible: {rows}"
        );
    }

    #[test]
    fn a_new_unchanged_poll_moves_the_count_without_leaving_a_stale_lid() {
        let h = host();
        for id in ["p1", "p2"] {
            emit_poll(
                &h,
                id,
                "bg-1",
                crate::content::Outcome::Ok("status: running".into()),
                1,
                "/project",
            );
        }
        assert!(h
            .compose((110, 40))
            .rows()
            .join("\n")
            .contains("已检查 2 次"));
        emit_poll(
            &h,
            "p3",
            "bg-1",
            crate::content::Outcome::Ok("status: running".into()),
            1,
            "/project",
        );
        let rows = h.compose((110, 40)).rows().join("\n");
        assert_eq!(rows.matches("已检查 3 次").count(), 1);
        assert!(
            !rows.contains("已检查 2 次"),
            "cached earlier lid must disappear: {rows}"
        );
    }

    #[test]
    fn meaningful_poll_results_remain_independent_even_in_group_mode() {
        for outcome in [
            crate::content::Outcome::Ok("new output\nstatus: running".into()),
            crate::content::Outcome::Ok("status: exited (code 0)".into()),
            crate::content::Outcome::Failed("job missing".into()),
            crate::content::Outcome::Pending,
        ] {
            let h = host();
            for id in ["p1", "p2"] {
                emit_poll(
                    &h,
                    id,
                    "bg-1",
                    crate::content::Outcome::Ok("status: running".into()),
                    1,
                    "/project",
                );
            }
            emit_poll(&h, "changed", "bg-1", outcome, 1, "/project");
            let rows = h.compose((110, 40)).rows().join("\n");
            assert!(rows.contains("已检查 2 次"), "{rows}");
            assert!(
                rows.contains("waiting-changed"),
                "new state cannot disappear into the lid: {rows}"
            );
        }
    }
}

#[cfg(test)]
mod demo {
    //! Not an assertion — a way to look at a real frame. `cargo test -p
    //! atomcode-tui --lib demo -- --nocapture` prints what a person would see.
    use super::*;
    use crate::conformance;
    use crate::module::Mounted;
    use crate::modules::{input, live, status, transcript};

    #[test]
    fn print_a_frame() {
        let mods = Arc::new(Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<live::Live>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        let h = Host::new(mods, default_layout());
        for f in conformance::facts() {
            h.absorb(&f);
        }
        // A realistic answer: prose, a list, and code. Built from a slice so
        // the source indentation of this file cannot leak into the fixture.
        let answer = [
            "找到了 **两处**问题:",
            "",
            "1. `parse` 没有检查空输入",
            "2. 重试没有上界",
            "",
            "```rust",
            "fn parse(s: &str) -> Result<Cfg> {",
            "    if s.is_empty() { return Err(Empty); }",
            "}",
            "```",
            "",
            "要我改吗?",
        ]
        .join("\n");
        h.absorb(&atomcode_harness::session::SessionEvent::AssistantMessage {
            turn: 2,
            round: 1,
            text: answer,
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        // A turn in flight, so the live line is in the picture: three seconds
        // and one tool call into the next thing the model was asked to do.
        h.moment.write().unwrap().now = crate::moment::Timestamp::millis(12_000);
        h.absorb(&atomcode_harness::session::SessionEvent::TurnStart { turn: 3 });
        h.absorb(&atomcode_harness::session::SessionEvent::AssistantMessage {
            turn: 3,
            round: 1,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                id: "c4".into(),
                name: "bash".into(),
                arguments: r#"{"command":"cargo test -p atomcode-tui"}"#.into(),
            }],
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        // A real reading off the wire, so the figures in the frame are the shape
        // they take on a long turn: a context of tens of thousands of tokens
        // almost all served from cache, and the output of one round.
        h.absorb(&atomcode_harness::session::SessionEvent::Usage {
            turn: 3,
            round: 1,
            usage: atomcode_kernel::stream::TokenUsage {
                prompt: 57_252,
                completion: 1_107,
                cached: 56_192,
            },
        });
        {
            let mut m = h.moment.write().unwrap();
            m.input = "接下来呢".into();
            m.activity = crate::moment::Activity::Working;
            m.now = crate::moment::Timestamp::millis(15_000);
        }
        let frame = h.compose((78, 20));
        println!("\n┌{}┐", "─".repeat(78));
        for row in frame.rows() {
            // Every row is exactly the screen's width in *cells*. Asserting it
            // here as well as printing it: a demo that quietly drifted from the
            // real geometry would be worse than no demo.
            assert_eq!(
                crate::width::str_width(&row),
                78,
                "row is {} cells, not 78: {row:?}",
                crate::width::str_width(&row)
            );
            println!("│{row}│");
        }
        println!("└{}┘\n", "─".repeat(78));
    }
}
