//! The irreversible stream: blocks, their one-way lifecycle, and the only
//! handle that can write to it.
//!
//! What a person sees only ever grows. A block opens `Live`, may be amended
//! while it is, and settles exactly once. After that its **content** is frozen
//! — the type system says so, not a comment: there is no way to obtain
//! `&mut` to a settled block from any public API.
//!
//! **Content is frozen; presentation is not.** Folding a block, hiding it, or
//! rewrapping it at a new width are all the same content shown differently, and
//! `content_hash` is the instrument that tells the two apart. Presentation
//! lives in the host, keyed by [`BlockId`] — not on the block — so "folding
//! does not change content" is structural rather than a matter of discipline.
//!
//! Ordering is by **emission**, not by completion. Parallel tool calls leave
//! several blocks `Live` at once, and the third may settle after the fifth;
//! their positions never move. See `docs/adr/0004`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

use crate::frame::{Line, Style};

/// Stable identity for a block, for presentation and for folding targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(pub u64);

impl std::fmt::Display for BlockId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "b{}", self.0)
    }
}

/// Where a block sits in the conversation.
///
/// `turn` and `step` are **coordinates on blocks**, not blocks of their own:
/// every logged fact already carries them, so grouping and folding by turn need
/// no span blocks and no open/close pairing. See `docs/adr/0005`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Coord {
    pub turn: u64,
    pub step: u32,
}

impl Coord {
    pub const fn new(turn: u64, step: u32) -> Self {
        Self { turn, step }
    }
}

/// A content fingerprint. The instrument for "settled content never changes".
///
/// It covers the *semantic* content, never the rendered bytes — so rewrapping
/// at a new width, folding, or a theme change must leave it identical, while
/// any change to what the block says must not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentHash(pub u64);

impl std::fmt::Display for ContentHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

/// Compute a hash from anything that can be written as bytes. Implementations
/// use this so they do not each invent a hashing scheme.
pub fn hash_of(parts: &[&str]) -> ContentHash {
    // FNV-1a: stable across runs and platforms, which matters because the hash
    // appears in assertions. `DefaultHasher` promises neither.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for b in part.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    ContentHash(h)
}

/// The terminal capabilities and display policy a block may see: **only the
/// bits that decide shape or existence.**
///
/// No `palette`. Colour is not a block's to decide — a block writes
/// `Color::Role(Role)` and [`crate::ansi::encode_with`] resolves it on the way
/// out, which is what `frame.rs:143-149` says and why: a block has no idea
/// whether the terminal is light or dark, and threading that answer through
/// every `lines` would mean every one of them could get it wrong. There is a
/// second, sharper reason here: `Palette` is *measured* by `measure_palette()`
/// and therefore changes with the terminal's theme, so a cache key carrying it
/// would mean **one theme change invalidates every settled block's render**.
///
/// When a bit is added to [`crate::caps::Caps`], ask whether it decides shape:
/// yes, add it here (and to the caches, which key on this); no, leave it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapeCaps {
    /// Display policy that changes diff row geometry, independent of hardware.
    pub wrap_diff: bool,
    pub unicode: bool,
    /// See [`crate::caps::Caps::basic_glyphs`].
    pub basic_glyphs: bool,
    pub colors: crate::caps::Colors,
    /// Whether a cell's background colour paints.
    ///
    /// A *shape* bit, not a colour one, which is why it belongs here: the one
    /// thing a block does differently when it is false is draw **less** — half of
    /// a two-pixel-per-cell glyph is exactly the part that would be missing. See
    /// [`crate::caps::Caps::cell_background`].
    pub cell_background: bool,
    /// Image support changes the welcome block's reserved dimensions.
    pub graphics: crate::caps::Graphics,
}

impl ShapeCaps {
    /// The shape half of what the terminal was measured to be.
    pub fn of(caps: &crate::caps::Caps) -> Self {
        Self {
            unicode: caps.unicode,
            wrap_diff: true,
            basic_glyphs: caps.basic_glyphs,
            colors: caps.colors,
            cell_background: caps.cell_background,
            graphics: caps.graphics,
        }
    }

    pub fn with_diff_wrap(mut self, enabled: bool) -> Self {
        self.wrap_diff = enabled;
        self
    }

    /// A decorative glyph as *this* terminal writes it.
    ///
    /// The same table as [`crate::caps::Caps::g`], see the docs there. A block
    /// that writes a decorative character must come through here rather than
    /// spell it out — `gates/tui-layers.sh` counts literal ones above the
    /// shield layer.
    pub fn g(&self, glyph: crate::caps::Glyph) -> &'static str {
        crate::caps::glyph_for(self.unicode, self.basic_glyphs, glyph)
    }
}

/// Everything rendering one block needs.
///
/// Two things, both enumerated: the width, and the capabilities that decide
/// shape. **Not a `Moment`** — that would drag in the composer's text, the
/// scroll position and the animation phase, and none of those may influence
/// what a block draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderCtx {
    pub width: u16,
    pub caps: ShapeCaps,
}

impl RenderCtx {
    /// Width only, with shape capabilities of a fully capable terminal.
    ///
    /// For tests and for the `Content` implementations that do not care about
    /// shape. The default is not a quiet downgrade: `Caps::default()` is what a
    /// modern terminal does (`caps.rs`).
    pub fn bare(width: u16) -> Self {
        Self {
            width,
            caps: ShapeCaps::of(&crate::caps::Caps::default()),
        }
    }
}

/// What a block says, as a semantic value rather than pre-rendered lines.
///
/// Pre-rendering would freeze the width, and then a resize could not rewrap
/// without changing the content — which the freeze rule forbids. Keeping it
/// semantic is what lets presentation stay mutable while content does not.
pub trait Content: Send + Sync + std::fmt::Debug {
    /// A short machine name for the kind of block this is (`"user"`,
    /// `"tool_call"`, …). Folding targets can name it.
    fn kind(&self) -> &'static str;

    /// The freeze instrument. Must depend on what the block *says* and on
    /// nothing else — not on width, theme, fold state, or wall-clock.
    fn content_hash(&self) -> ContentHash;

    /// Render at a width, on a terminal with these capabilities. Called every
    /// frame; must be pure.
    ///
    /// The capabilities are here for one thing only: a block whose *existence
    /// or shape* depends on what the terminal can draw. Glyphs that merely need
    /// downgrading do not need this — [`crate::ansi::write_line`] swaps those on
    /// the way out, one column in and one column out, so alignment survives.
    /// See `docs/adr/0025`.
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line>;

    /// Optional paint-only opening animation. The settled lines remain the
    /// source of row counts and scrollback, so the geometry must stay fixed.
    fn animate_opening(&self, _ctx: &RenderCtx, _elapsed: u64, _lines: &mut [Line]) {}

    /// Readable source for the terminal reader. Blocks with original prose or
    /// tool output override this to avoid copying width-clipped screen rows.
    fn reading_text(&self, ctx: &RenderCtx) -> String {
        self.lines(ctx)
            .into_iter()
            .map(|line| line.plain().trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Presentation-only context for a user prompt that has scrolled above the view.
    fn prompt_header(&self, _width: u16) -> Option<Line> {
        None
    }

    /// When a person said this (ms since the epoch), `0` when it is unknown or
    /// not something a person said.
    fn said_at(&self) -> u64 {
        0
    }

    /// The text this block is growing, when it can only ever grow.
    ///
    /// A streaming answer is one block whose text is appended to and never
    /// edited, and it is re-rendered every frame — so the honest way to make a
    /// frame cost the *new* text rather than the whole answer is to know that
    /// the text only extends. `None` for every other block: the cache this
    /// feeds is only correct for that shape, and a block that edits itself would
    /// silently keep stale lines.
    fn growing_text(&self) -> Option<&str> {
        None
    }

    /// The raw text a live block is growing, before display trimming.
    ///
    /// The live cache trims outer blank lines itself and extends that trim by
    /// the appended suffix, so it needs the untrimmed text. Defaults to
    /// [`Self::growing_text`] for content whose growing text needs no trim.
    fn growing_raw(&self) -> Option<&str> {
        self.growing_text()
    }

    /// Append to this block's text without rebuilding it.
    ///
    /// The default refuses. A content that only ever grows (a streamed answer
    /// or reasoning) overrides this to push the delta onto its own text, so a
    /// producer does not copy the whole reply for every delta. Return `false`
    /// when the content cannot grow this way; the caller then replaces it.
    fn append(&mut self, _delta: &str) -> bool {
        false
    }

    /// Refuse to be folded.
    ///
    /// For the rare block whose whole point is that it happened — a skill being
    /// loaded changes how the agent behaves, and a one-line summary of that is
    /// a one-line summary of the most important thing on the screen.
    fn always_open(&self) -> bool {
        false
    }

    /// The `[Image #N]` attachment numbers this block shows, in order — empty
    /// for almost everything. A front end turns a click on a block that carries
    /// a picture into "open image N", the same gesture the composer supports for
    /// a marker still being typed. Only a block that renders user-typed text
    /// (where a `[Image #N]` marker can appear) overrides this.
    fn image_markers(&self) -> Vec<usize> {
        Vec::new()
    }

    /// A result picture opened by the reader; never a composer attachment.
    fn result_image(&self) -> Option<&atomcode_kernel::message::ImageContent> {
        None
    }

    /// One line standing in for the whole block when it is folded.
    fn summary(&self, ctx: &RenderCtx) -> Line {
        self.lines(ctx).into_iter().next().unwrap_or_default()
    }

    /// The block's folded form, as rows.
    ///
    /// One row for every block but a tool call: a call the model explained keeps
    /// BOTH of its rows when it folds, so the folded screen says the same two
    /// things the open one does and differs only by the result it left out —
    /// see `ToolCallBlock::summary_lines`.
    ///
    /// The default derives from [`summary`](Self::summary) rather than from
    /// `lines`, so a block that folds to something other than its first rendered
    /// row keeps doing so; overriding `summary` alone is therefore complete for
    /// every block that folds to one row. This is the accessor a folder should
    /// ask, and the row count and the picture must come from the same one.
    fn summary_lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        vec![self.summary(ctx)]
    }

    /// This block as a tool call, when it is one.
    ///
    /// The screen draws a run of folded calls as a single lid — `● 4 个工具`
    /// followed by the last command and its result — and drawing that is the
    /// host's job, not the block's. So the host needs the call itself rather
    /// than only its kind. A named accessor instead of a downcast: one case,
    /// stated, and impossible to get wrong at the call site.
    fn as_tool_call(&self) -> Option<&crate::content::ToolCallBlock> {
        None
    }
}

/// One entry in the stream.
#[derive(Debug)]
pub struct Block {
    pub id: BlockId,
    pub at: Coord,
    /// Which row produced it. A producer can be unloaded; its blocks stay.
    pub producer: &'static str,
    pub content: Arc<dyn Content>,
}

impl Block {
    pub fn kind(&self) -> &'static str {
        self.content.kind()
    }
    pub fn content_hash(&self) -> ContentHash {
        self.content.content_hash()
    }
}

/// A block's position in its one-way lifecycle.
#[derive(Debug)]
pub enum Slot {
    /// Still being produced. Its content may still change.
    Live(Block, LiveCache),
    /// Content frozen. Only presentation can change from here.
    Settled(Settled),
}

/// A live block's last render, so the next frame renders only what is new.
///
/// A live block renders every frame. An append keeps the settled line boundary.
/// The cache reuses those rows and renders only the new tail.
/// An amend checks the prefix before it reuses the rows.
/// This cache ends with its block, like [`Settled`]'s row count.
#[derive(Debug, Default)]
pub struct LiveCache(RwLock<LiveCacheState>);

#[derive(Debug, Default)]
struct LiveCacheState {
    render: Option<CachedRender>,
    /// An `amend` can replace the text. Check its prefix before reusing rows.
    amended: bool,
}

/// How many times a live re-render resumed from the cache. Test-only: whether a
/// frame rendered one line or the whole answer cannot be seen in its output,
/// only in the work it did.
#[cfg(test)]
pub(crate) static LIVE_RESUMES: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
struct CachedRender {
    /// Width, shape and locale invalidate the entire cursor together.
    /// Palette roles are resolved later (see [`ShapeCaps`]).
    key: MeasuredUnder,
    /// The raw text from the last render. A valid extension appends its suffix.
    /// An edit rebuilds the cache.
    raw: String,
    /// The display view within `raw`: outer blank lines trimmed.
    trim: GrowingTrim,
    /// The rows this render produced, shared with whoever is drawing them.
    ///
    /// A handle rather than a copy: a frame wants a screenful of a block that
    /// may be hundreds of rows tall, so handing the rows over and letting the
    /// frame take the window it can show keeps a frame's cost the screen's
    /// rather than the answer's. The next render mutates these in place when
    /// this is the only handle left — which it is once the frame that took the
    /// last one has been painted and dropped — and copies when it is not.
    lines: Arc<Vec<Line>>,
    /// Byte offset in the display view, and line count in `lines`, up to which
    /// nothing can change. See [`crate::markdown::render_settled`].
    settled: usize,
    settled_lines: usize,
    /// The code block `settled` is inside of.
    open: Option<crate::markdown::OpenFence>,
    table: crate::markdown::TableCache,
    plain: crate::markdown::PlainWrap,
}

impl CachedRender {
    fn new(text: &str, key: MeasuredUnder) -> Self {
        let mut render = Self {
            key,
            raw: String::with_capacity(text.len()),
            trim: GrowingTrim::default(),
            lines: Arc::new(Vec::new()),
            settled: 0,
            settled_lines: 0,
            open: None,
            table: Default::default(),
            plain: Default::default(),
        };
        render.extend(text);
        render
    }

    fn extend(&mut self, delta: &str) {
        let previous_end = self.trim.end;
        self.raw.push_str(delta);
        self.trim.extend(delta);
        // An unchanged display view can keep its rows even while a caller
        // still holds them. Trailing blank lines become visible with later text.
        if self.trim.end == previous_end {
            return;
        }
        let shown = self
            .raw
            .get(self.trim.range())
            .expect("display trim follows UTF-8 character boundaries");
        let tail = shown
            .get(self.settled..)
            .expect("settled boundary remains in the growing display text");
        if self.open.is_none() {
            if let Some((rows, resume)) = self.plain.extend(tail, self.key.0) {
                let lines = Arc::make_mut(&mut self.lines);
                lines.truncate(if resume {
                    lines.len().saturating_sub(1)
                } else {
                    self.settled_lines
                });
                lines.extend(rows);
                return;
            }
            // A failed plain cursor is already reset; clear any handled state
            // explicitly so the Markdown path never shares its offsets.
            self.plain = Default::default();
        }
        let rendered = crate::markdown::render_cached(
            tail,
            self.key.0,
            Style::new(),
            self.open.take(),
            &mut self.table,
        );
        let lines = Arc::make_mut(&mut self.lines);
        lines.truncate(self.settled_lines + rendered.reused_lines);
        lines.extend(rendered.lines);
        self.settled += rendered.settled;
        self.settled_lines += rendered.settled_lines;
        self.open = rendered.open;
    }
}

/// The display view of a growing text: outer blank lines trimmed.
///
/// The live cache keeps this in step with the text as it is appended. A frame
/// then reads the new suffix instead of rescanning the whole reply. It mirrors
/// [`crate::content::ModelSaid`]'s `display_text`, which the settled render
/// uses.
#[derive(Clone, Copy, Debug, Default)]
struct GrowingTrim {
    /// Length of the text this state describes.
    len: usize,
    /// Start of the first non-blank line, once one has arrived.
    start: Option<usize>,
    /// End of the last non-blank line, excluding its line ending.
    end: usize,
    /// Start of the line the text currently ends in.
    line_start: usize,
    /// Whether the current last line's content so far is non-blank.
    last_line_nonblank: bool,
    /// Whether the text currently ends with `\n`.
    ends_with_newline: bool,
}

impl GrowingTrim {
    /// Extend the view by `delta`, which the caller has already appended to the
    /// text this state describes.
    fn extend(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let old_len = self.len;
        let mut offset = 0usize;
        let mut first = true;
        for raw_line in delta.split_inclusive('\n') {
            let seg_start = old_len + offset;
            offset += raw_line.len();
            let has_newline = raw_line.ends_with('\n');
            let content = raw_line.trim_end_matches(['\r', '\n']);
            let continues = first && !self.ends_with_newline;
            let line_nonblank = if continues {
                self.last_line_nonblank || !raw_line.trim().is_empty()
            } else {
                !raw_line.trim().is_empty()
            };
            let line_start = if continues {
                self.line_start
            } else {
                seg_start
            };
            if line_nonblank {
                self.start.get_or_insert(line_start);
                // A delta that adds only line-ending characters to a line that
                // was already non-blank does not move its content end. The
                // combined line's trailing `\r`/`\n` are trimmed, including a
                // `\r` the previous delta left at the end. This keeps the
                // incremental view equal to `display_text` when a delta
                // boundary splits a CRLF.
                self.end = if content.is_empty() {
                    self.end
                } else {
                    seg_start + content.len()
                };
            }
            if has_newline {
                self.line_start = seg_start + raw_line.len();
                self.last_line_nonblank = false;
            } else {
                self.line_start = line_start;
                self.last_line_nonblank = line_nonblank;
            }
            self.ends_with_newline = has_newline;
            first = false;
        }
        self.len = old_len + delta.len();
    }

    /// The display view within the text: outer blank lines trimmed.
    fn range(&self) -> std::ops::Range<usize> {
        match self.start {
            Some(start) => start..self.end.max(start),
            None => 0..0,
        }
    }
}

/// Counts live with the immutable block. Actual rows share a finite budget
/// across the stream, including prepended history. A block may outlive its
/// rendered rows by hours without retaining a copy of the expanded answer.
#[derive(Debug)]
pub struct Settled {
    block: Arc<Block>,
    rows: RwLock<Option<(MeasuredUnder, usize)>>,
    pending: Arc<Mutex<RowPool>>,
}

type MeasuredUnder = (u16, ShapeCaps, crate::i18n::Locale);

impl RenderCtx {
    fn measured_under(&self) -> MeasuredUnder {
        (self.width, self.caps, crate::i18n::current_locale())
    }
}

impl Settled {
    fn new(block: Arc<Block>, pending: &Arc<Mutex<RowPool>>) -> Self {
        Self {
            block,
            rows: RwLock::new(None),
            pending: Arc::clone(pending),
        }
    }

    pub fn block(&self) -> &Block {
        &self.block
    }

    fn measure(&self, key: MeasuredUnder, lines: Arc<Vec<Line>>) {
        *self.rows.write().expect("rows poisoned") = Some((key, lines.len()));
        let entry = StoredRows::new(self, key, View::Full, lines);
        self.pending
            .lock()
            .expect("pending rows poisoned")
            .keep(entry);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Full,
    Folded,
    Excerpt,
    Repeated { count: usize },
    Group { count: usize, failed: usize },
}

struct StoredRows {
    // Immutable block identity is the version. A weak handle prevents address
    // reuse without keeping discarded content (including tool output) alive.
    block: Weak<Block>,
    key: MeasuredUnder,
    view: View,
    lines: Arc<Vec<Line>>,
    bytes: usize,
}

impl StoredRows {
    fn new(s: &Settled, key: MeasuredUnder, view: View, lines: Arc<Vec<Line>>) -> Self {
        // Charge capacities, including long OSC 8 targets and images. Shared
        // buffers may be counted more than once. Do this only on insertion.
        let mut bytes = lines.capacity() * size_of::<Line>();
        'budget: for line in lines.iter() {
            if bytes > RowPool::MAX_BYTES {
                break;
            }
            bytes += line.spans.capacity() * size_of::<crate::frame::Span>();
            if let Some(image) = &line.image {
                bytes = bytes.saturating_add(image.png.bytes().len());
            }
            for span in &line.spans {
                bytes = bytes
                    .saturating_add(span.text.capacity())
                    .saturating_add(span.link.as_ref().map_or(0, |url| url.len()));
                if bytes > RowPool::MAX_BYTES {
                    break 'budget;
                }
            }
        }
        Self {
            block: Arc::downgrade(&s.block),
            key,
            view,
            lines,
            bytes,
        }
    }

    fn matches(&self, s: &Settled, key: MeasuredUnder, view: View) -> bool {
        self.block.as_ptr() == Arc::as_ptr(&s.block) && self.key == key && self.view == view
    }
}

/// One bounded queue for measurement → paint and static tool summaries,
/// and one per visible frame (current and previous). Never store animations.
#[derive(Default)]
struct RowPool {
    entries: VecDeque<StoredRows>,
    bytes: usize,
}

impl std::fmt::Debug for RowPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowPool")
            .field("blocks", &self.entries.len())
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl RowPool {
    const MAX_BLOCKS: usize = 128;
    const MAX_BYTES: usize = 8 * 1024 * 1024;

    fn keep(&mut self, rows: StoredRows) {
        if rows.bytes > Self::MAX_BYTES {
            return;
        }
        while self.entries.len() >= Self::MAX_BLOCKS || self.bytes + rows.bytes > Self::MAX_BYTES {
            self.bytes -= self.entries.pop_front().expect("nonempty row pool").bytes;
        }
        self.bytes += rows.bytes;
        self.entries.push_back(rows);
    }

    fn take(&mut self, s: &Settled, key: MeasuredUnder, view: View) -> Option<StoredRows> {
        let i = self
            .entries
            .iter()
            .position(|entry| entry.matches(s, key, view))?;
        let entry = self.entries.remove(i)?;
        self.bytes -= entry.bytes;
        Some(entry)
    }
}

/// The last frame hands visible rows to the next. A first draw can instead
/// pick up the rows produced by the index or by the last live render.
#[derive(Default)]
pub(crate) struct DrawnRows {
    last: RowPool,
    now: RowPool,
}

impl DrawnRows {
    pub(crate) fn begin_frame(&mut self) {
        std::mem::swap(&mut self.last, &mut self.now);
        self.now.entries.clear();
        self.now.bytes = 0;
    }

    pub(crate) fn rows_of(&mut self, slot: &Slot, ctx: &RenderCtx) -> Arc<Vec<Line>> {
        let Slot::Settled(s) = slot else {
            return slot.rows_at(ctx).1.expect("live slots return their rows");
        };
        let key = ctx.measured_under();
        let kept = self.last.take(s, key, View::Full).or_else(|| {
            s.pending
                .lock()
                .expect("pending rows poisoned")
                .take(s, key, View::Full)
        });
        let entry = kept.unwrap_or_else(|| {
            let lines = Arc::new(s.block.content.lines(ctx));
            *s.rows.write().expect("rows poisoned") = Some((key, lines.len()));
            StoredRows::new(s, key, View::Full, lines)
        });
        let lines = Arc::clone(&entry.lines);
        self.now.keep(entry);
        lines
    }
}

impl Slot {
    fn freeze(&mut self, producer: &'static str, pending: &Arc<Mutex<RowPool>>) -> bool {
        let Slot::Live(b, cache) = self else {
            return false;
        };
        if b.producer != producer {
            return false;
        }
        let settled = Settled::new(
            Arc::new(Block {
                id: b.id,
                at: b.at,
                producer: b.producer,
                content: Arc::clone(&b.content),
            }),
            pending,
        );
        // A final event can correct a streamed reply, or append a chunk that
        // never reached the screen. Check the actual source once at freeze.
        if let Some(render) = cache
            .0
            .get_mut()
            .expect("live cache poisoned")
            .render
            .take()
        {
            if b.content.growing_raw() == Some(render.raw.as_str()) {
                settled.measure(render.key, render.lines);
            }
        }
        *self = Slot::Settled(settled);
        true
    }

    pub(crate) fn summary_rows(&self, ctx: &RenderCtx) -> Arc<Vec<Line>> {
        self.tool_rows(ctx, View::Folded, || {
            self.block().content.summary_lines(ctx)
        })
    }

    /// The first rows of a finished change; `None` for anything else.
    pub(crate) fn excerpt_rows(&self, ctx: &RenderCtx) -> Option<Arc<Vec<Line>>> {
        let call = self.block().content.as_tool_call()?;
        call.has_excerpt()
            .then(|| self.tool_rows(ctx, View::Excerpt, || call.excerpt_lines(ctx)))
    }

    /// One step done `count` times over, this being the last of them.
    pub(crate) fn repeated_rows(&self, ctx: &RenderCtx, count: usize) -> Arc<Vec<Line>> {
        let Some(call) = self.block().content.as_tool_call() else {
            return Arc::default();
        };
        self.tool_rows(ctx, View::Repeated { count }, || {
            call.repeated_lines(count, ctx)
        })
    }

    /// The lid belongs to the last call, but its failure count describes
    /// the entire run. While live it shows the latest activity instead.
    pub(crate) fn group_rows(
        &self,
        ctx: &RenderCtx,
        count: usize,
        failed: usize,
        live: bool,
    ) -> Arc<Vec<Line>> {
        let Some(call) = self.block().content.as_tool_call() else {
            return Arc::default();
        };
        let render =
            || crate::content::ToolCallBlock::group_lines(call, count, failed, live, ctx.width);
        if live {
            return Arc::new(render());
        }
        self.tool_rows(ctx, View::Group { count, failed }, render)
    }

    fn tool_rows(
        &self,
        ctx: &RenderCtx,
        view: View,
        render: impl FnOnce() -> Vec<Line>,
    ) -> Arc<Vec<Line>> {
        // A running note includes live progress. Only cache frozen tools.
        // Dimmed undo rows and the pulse are applied later, to the frame.
        let Slot::Settled(s) = self else {
            return Arc::new(render());
        };
        if s.block
            .content
            .as_tool_call()
            .is_none_or(|call| call.is_running())
        {
            return Arc::new(render());
        }
        let key = ctx.measured_under();
        if let Some(rows) = s
            .pending
            .lock()
            .expect("pending rows poisoned")
            .entries
            .iter()
            .rev()
            .find(|entry| entry.matches(s, key, view))
        {
            return Arc::clone(&rows.lines);
        }
        let lines = Arc::new(render());
        let entry = StoredRows::new(s, key, view, Arc::clone(&lines));
        s.pending.lock().expect("pending rows poisoned").keep(entry);
        lines
    }

    pub fn block(&self) -> &Block {
        match self {
            Slot::Live(b, _) => b,
            Slot::Settled(s) => s.block(),
        }
    }
    pub fn is_live(&self) -> bool {
        matches!(self, Slot::Live(..))
    }
    pub fn is_settled(&self) -> bool {
        matches!(self, Slot::Settled(_))
    }

    /// How many rows this block draws at `width` — and the rows themselves
    /// when rendering them was the only way to find out.
    ///
    /// A settled block answers from its last measurement, because settling means
    /// its content cannot have changed; a live block is rendered every time,
    /// because it can have. The rows come back on a miss so that a caller which
    /// is about to draw them does not render the same block twice — the whole
    /// point being that the scroller and the painter ask one question and get
    /// one answer.
    ///
    /// They come back as a shared handle, not a copy. A block can be taller than
    /// the screen and a frame can only show a screenful of it, so the caller
    /// takes the window it has room for out of these rather than paying to
    /// duplicate rows it will drop. Held by the caller only for as long as it is
    /// drawing, which is what lets the next render extend them in place.
    pub fn rows_at(&self, ctx: &RenderCtx) -> (usize, Option<Arc<Vec<Line>>>) {
        match self {
            Slot::Live(b, cache) => {
                let Some(text) = b.content.growing_raw() else {
                    let lines = b.content.lines(ctx);
                    return (lines.len(), Some(Arc::new(lines)));
                };
                let key = ctx.measured_under();
                let mut cached = cache.0.write().expect("live cache poisoned");
                let amended = cached.amended;
                let rendered = cached
                    .render
                    .take()
                    .filter(|render| render.key == key)
                    .and_then(|mut render| {
                        // Only an amend can replace the prefix. Appends already
                        // preserve it, so they just read the new byte range.
                        let delta = if amended {
                            text.strip_prefix(render.raw.as_str())?
                        } else {
                            text.get(render.raw.len()..)?
                        };
                        #[cfg(test)]
                        LIVE_RESUMES.fetch_add(1, Ordering::Relaxed);
                        render.extend(delta);
                        Some(render)
                    })
                    .unwrap_or_else(|| CachedRender::new(text, key));
                let lines = Arc::clone(&rendered.lines);
                // Keep at most one bounded incremental render per live answer.
                // Oversized answers still draw in full and settle normally.
                cached.render = (rendered.raw.len() <= 4 * 1024 * 1024
                    && rendered.lines.len() <= 16_384)
                    .then_some(rendered);
                cached.amended = false;
                let n = lines.len();
                (n, Some(lines))
            }
            Slot::Settled(s) => {
                let key = ctx.measured_under();
                if let Some((_, n)) = s
                    .rows
                    .read()
                    .expect("rows poisoned")
                    .filter(|(before, _)| *before == key)
                {
                    return (n, None);
                }
                let lines = Arc::new(s.block.content.lines(ctx));
                s.measure(key, Arc::clone(&lines));
                (lines.len(), Some(lines))
            }
        }
    }
}

/// The sequence a person reads. Live blocks append; settled historical pages
/// may be prepended without changing existing block identities.
///
/// Block identities are assigned on `open` and never change. Several slots may be `Live`
/// at once (parallel tool calls) and they may settle in any order.
#[derive(Debug, Default)]
pub struct Stream {
    slots: Vec<Slot>,
    pending: Arc<Mutex<RowPool>>,
    /// Earliest slot touched since the host took its last layout. Starts at
    /// zero for a fresh stream. The host has one RowIndex, shared by all
    /// readers, so a burst of writes needs only this one bounded marker.
    layout_from: AtomicUsize,
    next_id: AtomicU64,
    positions: Option<std::collections::HashMap<BlockId, usize>>,
    opening: Option<BlockId>,
}

impl Stream {
    pub fn new() -> Self {
        Self::default()
    }

    /// An isolated historical renderer allocates above existing IDs, so live
    /// producers can keep amending their original blocks after a prepend.
    pub(crate) fn history_buffer(&self) -> Self {
        Self {
            slots: Vec::new(),
            pending: Arc::clone(&self.pending),
            layout_from: AtomicUsize::new(0),
            next_id: AtomicU64::new(self.next_id.load(Ordering::SeqCst)),
            positions: Some(Default::default()),
            opening: None,
        }
    }

    pub(crate) fn has_opening(&self) -> bool {
        self.opening.is_some()
    }

    /// One presentation-only opener per view, even if history arrived first.
    pub(crate) fn prepend_opening(&mut self, opening: Self) {
        assert!(self.opening.is_none());
        assert_eq!(opening.slots.len(), 1);
        let id = opening.slots[0].block().id;
        self.prepend_history(opening);
        self.opening = Some(id);
    }

    /// Replace the presentation-only opener. Its position and ID remain stable
    /// while its settled row cache is replaced along with its contents.
    pub(crate) fn replace_opening(&mut self, content: Arc<dyn Content>) -> bool {
        let Some(index) = self.opening.and_then(|id| self.position_of(id)) else {
            return false;
        };
        let previous = self.slots[index].block();
        self.layout_from.fetch_min(index, Ordering::Relaxed);
        self.slots[index] = Slot::Settled(Settled::new(
            Arc::new(Block {
                id: previous.id,
                at: previous.at,
                producer: previous.producer,
                content,
            }),
            &self.pending,
        ));
        true
    }

    /// Insert read-only history below the opener, preserving live block IDs.
    pub(crate) fn prepend_history(&mut self, mut older: Self) {
        assert!(older.slots.iter().all(Slot::is_settled));
        self.next_id
            .fetch_max(older.next_id.load(Ordering::SeqCst), Ordering::SeqCst);
        let prefix = self
            .opening
            .and_then(|id| self.position_of(id))
            .map_or(0, |i| i + 1);
        let mut tail = self.slots.split_off(prefix);
        self.layout_from.fetch_min(prefix, Ordering::Relaxed);
        self.slots.append(&mut older.slots);
        self.slots.append(&mut tail);
        self.positions = Some(
            self.slots
                .iter()
                .enumerate()
                .map(|(i, s)| (s.block().id, i))
                .collect(),
        );
    }

    pub(crate) fn discard_seed_blocks(&mut self) {
        self.discard_after(0);
    }

    pub(crate) fn discard_after(&mut self, count: usize) {
        if self
            .opening
            .and_then(|id| self.position_of(id))
            .is_some_and(|i| i >= count)
        {
            self.opening = None;
        }
        self.slots.truncate(count);
        self.layout_from.fetch_min(count, Ordering::Relaxed);
        self.positions = Some(
            self.slots
                .iter()
                .enumerate()
                .map(|(i, s)| (s.block().id, i))
                .collect(),
        );
    }

    /// Everything, in display order (including any historical prefix).
    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    /// Called only while holding both the stream read lock and the host's
    /// row-index lock. The locks order reads and writes, not this marker.
    pub(crate) fn take_layout_change(&self) -> usize {
        self.layout_from.swap(usize::MAX, Ordering::Relaxed)
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Where `id` sits, or `None` if this stream never handed that id out.
    ///
    /// **The lookup is O(1), and that is the point.** Ids are handed out one
    /// per [`StreamWriter::open`] from a counter that starts at 1 and never
    /// reuses a number, and ordinary live appends keep every slot — so a block's position *is*
    /// its id minus one. Scanning for it instead turned every `settle` into a
    /// pass over the whole conversation, which is quadratic over a replay: the
    /// transcript settles a block per `emit`, so a session with a few thousand
    /// facts paid a few million slot visits. That was most of the cost of
    /// switching to another session (`plugin.rs::look_at` replays the log).
    ///
    /// Historical prepends and discarded seed blocks use an ID-to-position
    /// map instead, preserving O(1) lookup when display order changes.
    /// Kept as one checked accessor rather than `id.0 - 1` at each call site:
    /// a stream that ever gained a hole, a reused id or a second source of
    /// slots would answer `None` here rather than read the wrong block, and the
    /// position is what the counter and the vec have to agree about.
    pub(crate) fn position_of(&self, id: BlockId) -> Option<usize> {
        let at = match &self.positions {
            Some(positions) => *positions.get(&id)?,
            None => usize::try_from(id.0.checked_sub(1)?).ok()?,
        };
        self.slots
            .get(at)
            .is_some_and(|slot| slot.block().id == id)
            .then_some(at)
    }

    /// The slot `id` names, when it is `Live` and `producer`'s to change.
    ///
    /// The same rule [`StreamWriter::amend`] documents: a settled block, a
    /// stranger's block and a block that does not exist are all `None`.
    fn live_at(&mut self, id: BlockId, producer: &'static str) -> Option<&mut Slot> {
        let at = self.position_of(id)?;
        match &self.slots[at] {
            Slot::Live(block, _) if block.producer == producer => {
                // Both append and amend go through this mutable access.
                self.layout_from.fetch_min(at, Ordering::Relaxed);
                Some(&mut self.slots[at])
            }
            _ => None,
        }
    }

    pub fn get(&self, id: BlockId) -> Option<&Slot> {
        self.position_of(id).map(|at| &self.slots[at])
    }

    /// The settled prefix's fingerprints, in order. The value the freeze
    /// property is stated over.
    pub fn settled_hashes(&self) -> Vec<(BlockId, ContentHash)> {
        self.slots
            .iter()
            .filter(|s| s.is_settled())
            .map(|s| (s.block().id, s.block().content_hash()))
            .collect()
    }

    /// A writer for one producer. The **only** way to change a stream, and it
    /// cannot reach a settled block.
    pub fn writer(&mut self, producer: &'static str) -> StreamWriter<'_> {
        StreamWriter {
            stream: self,
            producer,
            dir: None,
        }
    }
}

/// The capability a producer is given.
///
/// Deliberately narrow: open, amend the block *this producer* still has open,
/// settle it. There is no method that yields a settled block mutably, so
/// "settled content never changes" is enforced by reachability rather than by
/// review.
pub struct StreamWriter<'a> {
    stream: &'a mut Stream,
    producer: &'static str,
    /// The directory the session works in, as the host answered it — `None`
    /// until it has (see [`StreamWriter::dir`]).
    dir: Option<Arc<str>>,
}

impl StreamWriter<'_> {
    /// The same writer, for a session the host says works in `dir`.
    pub fn in_dir(mut self, dir: Option<Arc<str>>) -> Self {
        self.dir = dir;
        self
    }

    /// Where the session this fact belongs to works, when the host has said.
    ///
    /// Data, like everything else a producer is given: the host's answer,
    /// handed over, never looked up. `None` while the question is out — a
    /// producer that wants it must draw something correct without it.
    pub fn dir(&self) -> Option<&str> {
        self.dir.as_deref()
    }

    /// Append a new block, `Live`.
    pub fn open(&mut self, at: Coord, content: Arc<dyn Content>) -> BlockId {
        let id = BlockId(self.stream.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        if let Some(positions) = &mut self.stream.positions {
            positions.insert(id, self.stream.slots.len());
        }
        self.stream
            .layout_from
            .fetch_min(self.stream.slots.len(), Ordering::Relaxed);
        self.stream.slots.push(Slot::Live(
            Block {
                id,
                at,
                producer: self.producer,
                content,
            },
            LiveCache::default(),
        ));
        id
    }

    /// Append a block that is finished the moment it is made.
    pub fn emit(&mut self, at: Coord, content: Arc<dyn Content>) -> BlockId {
        let id = self.open(at, content);
        self.settle(id);
        id
    }

    /// Replace the content of a block that is still `Live` and belongs to this
    /// producer. `false` if it has settled, does not exist, or is someone
    /// else's — never a panic, and never a silent write to a frozen block.
    pub fn amend(&mut self, id: BlockId, content: Arc<dyn Content>) -> bool {
        let Some(Slot::Live(block, cache)) = self.stream.live_at(id, self.producer) else {
            return false;
        };
        cache.0.write().expect("live cache poisoned").amended = true;
        block.content = content;
        true
    }

    /// Append a delta to a live block's own text, when this writer owns the
    /// content.
    ///
    /// `false` when the block settled or vanished (not ours), when its content
    /// cannot grow by appending, or when a frame still holds a handle to it.
    /// The caller then rebuilds the content and calls [`Self::amend`].
    pub fn append(&mut self, id: BlockId, delta: &str) -> bool {
        let Some(Slot::Live(block, _)) = self.stream.live_at(id, self.producer) else {
            return false;
        };
        match Arc::get_mut(&mut block.content) {
            Some(content) => content.append(delta),
            None => false,
        }
    }

    /// Freeze a block. Idempotent, and a no-op for someone else's.
    pub fn settle(&mut self, id: BlockId) -> bool {
        let Some(at) = self.stream.position_of(id) else {
            return false;
        };
        let frozen = self.stream.slots[at].freeze(self.producer, &self.stream.pending);
        if frozen {
            self.stream.layout_from.fetch_min(at, Ordering::Relaxed);
        }
        frozen
    }

    /// Settle everything this producer still has open. For the end of a turn.
    pub fn settle_all(&mut self) {
        for (at, slot) in self.stream.slots.iter_mut().enumerate() {
            if slot.freeze(self.producer, &self.stream.pending) {
                self.stream.layout_from.fetch_min(at, Ordering::Relaxed);
            }
        }
    }

    /// The ids this producer still has open, oldest first.
    pub fn live(&self) -> Vec<BlockId> {
        self.stream
            .slots
            .iter()
            .filter_map(|s| match s {
                Slot::Live(b, _) if b.producer == self.producer => Some(b.id),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Text(&'static str);

    impl Content for Text {
        fn kind(&self) -> &'static str {
            "text"
        }
        fn content_hash(&self) -> ContentHash {
            hash_of(&[self.0])
        }
        fn lines(&self, _ctx: &RenderCtx) -> Vec<Line> {
            vec![Line::raw(self.0)]
        }
    }

    fn text(s: &'static str) -> Arc<dyn Content> {
        Arc::new(Text(s))
    }

    #[test]
    fn history_prepend_keeps_live_ids_amendable_and_new_ids_unique() {
        let mut stream = Stream::new();
        let live = stream.writer("live").open(Coord::default(), text("live"));
        let mut older = stream.history_buffer();
        let old = older.writer("history").emit(Coord::default(), text("old"));
        older.writer("history").settle_all();
        stream.prepend_history(older);
        assert_eq!(stream.slots()[0].block().id, old);
        assert_eq!(stream.slots()[1].block().id, live);
        stream.writer("live").amend(live, text("continued"));
        stream.writer("live").settle(live);
        let new = stream.writer("live").emit(Coord::default(), text("new"));
        assert_ne!(new, old);
        assert_ne!(new, live);
        assert!(stream.get(old).unwrap().is_settled());
        assert!(stream.get(live).unwrap().is_settled());
        assert_eq!(
            stream.get(live).unwrap().block().content.content_hash(),
            text("continued").content_hash()
        );
        assert_eq!(stream.get(new).unwrap().block().id, new);
    }

    /// A block that draws two rows on a terminal that does Unicode, one otherwise.
    ///
    /// Deliberately a *real* capability-dependent block rather than a mock: a
    /// judgement about the cache key has to fail when the key does not carry the
    /// capability, and a block that drew the same either way would let it pass.
    #[derive(Debug)]
    struct TwoRowsWhenUnicode;

    impl Content for TwoRowsWhenUnicode {
        fn kind(&self) -> &'static str {
            "two_rows"
        }
        fn content_hash(&self) -> ContentHash {
            // Shape is not in the hash: same class as width, see `Content`.
            hash_of(&["two_rows"])
        }
        fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
            let n = if ctx.caps.unicode { 2 } else { 1 };
            (0..n).map(|_| Line::raw("x")).collect()
        }
    }

    fn shape(unicode: bool) -> ShapeCaps {
        ShapeCaps {
            unicode,
            wrap_diff: true,
            basic_glyphs: false,
            colors: crate::caps::Colors::Ansi256,
            cell_background: true,
            graphics: crate::caps::Graphics::None,
        }
    }

    #[test]
    fn a_change_of_terminal_capability_is_not_a_cache_hit() {
        let mut s = Stream::new();
        let mut w = s.writer("test");
        let id = w.emit(Coord::default(), Arc::new(TwoRowsWhenUnicode));
        w.settle_all();

        let unicode = RenderCtx {
            width: 40,
            caps: shape(true),
        };
        let ascii = RenderCtx {
            width: 40,
            caps: shape(false),
        };

        let slot = s.get(id).expect("the block");
        assert_eq!(slot.rows_at(&unicode).0, 2);
        assert_eq!(
            slot.rows_at(&ascii).0,
            1,
            "the same width with different capabilities must render again rather \
             than hit the cached row count — otherwise a terminal that changed \
             under us keeps the old answer, and it looks fine"
        );
        // Back again, so neither number was reached by accident.
        assert_eq!(slot.rows_at(&unicode).0, 2);
    }

    #[test]
    fn the_same_key_is_a_cache_hit_and_a_resize_is_not() {
        // The negative control for the judgement above. Without it, "render every
        // time" would satisfy that one too.
        let mut s = Stream::new();
        let mut w = s.writer("test");
        let id = w.emit(Coord::default(), Arc::new(TwoRowsWhenUnicode));
        w.settle_all();

        let ctx = RenderCtx {
            width: 40,
            caps: shape(true),
        };
        let slot = s.get(id).expect("the block");
        assert_eq!(slot.rows_at(&ctx).0, 2);
        assert_eq!(
            slot.rows_at(&ctx).1,
            None,
            "a settled block at the same width and the same capabilities must \
             answer from what it measured"
        );
        assert!(
            slot.rows_at(&RenderCtx { width: 41, ..ctx }).1.is_some(),
            "a resize is a different question and must render again"
        );
    }

    /// A frame draws what the one before it drew without rendering it again, and what
    /// left the screen is let go.
    #[test]
    fn a_frame_keeps_the_rows_of_what_is_still_on_screen() {
        #[derive(Debug)]
        struct Counted(Arc<std::sync::atomic::AtomicUsize>);
        impl Content for Counted {
            fn kind(&self) -> &'static str {
                "counted"
            }
            fn content_hash(&self) -> ContentHash {
                TwoRowsWhenUnicode.content_hash()
            }
            fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
                self.0.fetch_add(1, Ordering::SeqCst);
                TwoRowsWhenUnicode.lines(ctx)
            }
        }
        let renders = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut s = Stream::new();
        let mut w = s.writer("test");
        let id = w.emit(Coord::default(), Arc::new(Counted(renders.clone())));
        w.settle_all();
        let slot = s.get(id).expect("the block");
        let ctx = RenderCtx {
            width: 40,
            caps: shape(true),
        };
        // The host index asks for just the height before the first draw.
        assert_eq!(slot.rows_at(&ctx).0, 2);
        assert_eq!(renders.load(Ordering::SeqCst), 1);
        let mut drawn = DrawnRows::default();
        let mut frame = |ctx: Option<RenderCtx>| {
            drawn.begin_frame();
            if let Some(ctx) = ctx {
                assert_eq!(drawn.rows_of(slot, &ctx).len(), slot.rows_at(&ctx).0);
            }
            renders.load(Ordering::SeqCst)
        };
        assert_eq!(frame(Some(ctx)), 1);
        assert_eq!(frame(Some(ctx)), 1);
        assert_eq!(frame(Some(ctx)), 1, "still the same rows");
        assert_eq!(frame(Some(RenderCtx { width: 41, ..ctx })), 2, "resized");
        assert_eq!(frame(None), 2);
        assert!(frame(Some(ctx)) > 2, "scrolled away and back");
    }

    #[test]
    fn both_freeze_paths_hand_the_last_live_render_to_the_painter() {
        let ctx = RenderCtx::bare(45);
        let text = "  \n# Heading\n\n```rust\nlet n = 1;\n```\n\n".to_owned()
            + &"中文 [link](https://example.org)\n".repeat(400);
        for all in [false, true] {
            let mut stream = Stream::new();
            let id = stream.writer("model").open(Coord::default(), grew(&text));
            let live = stream.get(id).unwrap().rows_at(&ctx).1.unwrap();
            if all {
                stream.writer("model").settle_all();
            } else {
                assert!(stream.writer("model").settle(id));
            }
            let slot = stream.get(id).unwrap();
            assert_eq!(slot.rows_at(&ctx), (live.len(), None));
            let mut drawn = DrawnRows::default();
            let painted = drawn.rows_of(slot, &ctx);
            assert!(Arc::ptr_eq(&painted, &live));
            assert_eq!(*painted, slot.block().content.lines(&ctx));
        }
    }

    #[test]
    fn live_wrap_and_table_cursors_reset_on_edit_shape_or_locale_change() {
        use crate::i18n::{set_locale, test_lock, Locale};
        let _locale = test_lock();
        set_locale(Locale::En);
        let mut stream = Stream::new();
        let ctx = RenderCtx::bare(35);
        let id = stream
            .writer("model")
            .open(Coord::default(), grew("intro\n"));
        let render = |stream: &Stream, ctx: &RenderCtx| {
            let slot = stream.get(id).unwrap();
            let rows = slot.rows_at(ctx).1.unwrap();
            assert_eq!(*rows, slot.block().content.lines(ctx));
            rows
        };
        let _ = render(&stream, &ctx);
        let prose = "长文".repeat(120);
        for delta in [
            prose.as_str(),
            "abc",
            " **bold**",
            "\n\n| head | col |\n|---|---|\n| x |",
            " y |\n| 123 | 456 |",
            "\n| xx | yy |",
        ] {
            assert!(stream.writer("model").append(id, delta));
            render(&stream, &ctx);
        }
        let before = render(&stream, &ctx);
        let other = RenderCtx {
            caps: shape(false),
            ..ctx
        };
        let changed = render(&stream, &other);
        assert!(!Arc::ptr_eq(&before, &changed));
        set_locale(Locale::ZhCn);
        let translated = render(&stream, &other);
        assert!(!Arc::ptr_eq(&changed, &translated));
        let edited = grew("| head | col |\n|---|---|\n| z | y |\n| 123 | 456 |");
        assert!(stream.writer("model").amend(id, edited));
        render(&stream, &other);
        assert!(stream.writer("model").settle(id));
        let slot = stream.get(id).unwrap();
        let narrow = RenderCtx::bare(10);
        assert_eq!(
            *DrawnRows::default().rows_of(slot, &narrow),
            slot.block().content.lines(&narrow)
        );
    }

    #[test]
    fn unpainted_edits_or_appends_cannot_freeze_old_rows() {
        let ctx = RenderCtx::bare(48);
        for replace in [false, true] {
            let mut stream = Stream::new();
            let id = stream.writer("model").open(Coord::default(), grew("first"));
            let live = stream.get(id).unwrap().rows_at(&ctx).1.unwrap();
            let mut writer = stream.writer("model");
            if replace {
                assert!(writer.amend(id, grew("other")));
            } else {
                assert!(writer.append(id, "\nsecond"));
            }
            assert!(writer.settle(id));
            let slot = stream.get(id).unwrap();
            let measured = slot.rows_at(&ctx).1.unwrap();
            let painted = DrawnRows::default().rows_of(slot, &ctx);
            assert!(!Arc::ptr_eq(&live, &painted));
            assert!(Arc::ptr_eq(&measured, &painted));
            assert_eq!(*painted, slot.block().content.lines(&ctx));
        }
    }

    #[test]
    fn folded_tool_rows_follow_progress_outcome_shape_language_and_run() {
        use crate::content::{Outcome, ToolCallBlock};
        use crate::i18n::{set_locale, test_lock, Locale};
        let _locale = test_lock();
        set_locale(Locale::ZhCn);
        let mut stream = Stream::new();
        let ctx = RenderCtx::bare(80);
        let mut call =
            ToolCallBlock::pending("c", "bash", r#"{"command":"cargo fmt","intent":"check"}"#);
        let id = stream
            .writer("tools")
            .open(Coord::default(), Arc::new(call.clone()));
        for progress in ["working on a", "working on b"] {
            call.progress = Some(progress.into());
            assert!(stream.writer("tools").amend(id, Arc::new(call.clone())));
            let slot = stream.get(id).unwrap();
            let rows = slot.summary_rows(&ctx);
            assert_eq!(*rows, call.summary_lines(&ctx));
            assert!(rows.iter().any(|r| r.plain().contains(progress)));
            assert!(!Arc::ptr_eq(&rows, &slot.summary_rows(&ctx)));
        }
        let done = call.with(Outcome::Failed("bad command".into()));
        let mut writer = stream.writer("tools");
        assert!(writer.amend(id, Arc::new(done.clone())));
        assert!(writer.settle(id));
        let slot = stream.get(id).unwrap();
        let zh = slot.summary_rows(&ctx);
        assert_eq!(*zh, done.summary_lines(&ctx));
        assert!(Arc::ptr_eq(&zh, &slot.summary_rows(&ctx)));
        for changed in [
            RenderCtx::bare(16),
            RenderCtx {
                caps: shape(false),
                ..ctx
            },
        ] {
            let rows = slot.summary_rows(&changed);
            assert!(!Arc::ptr_eq(&zh, &rows));
            assert_eq!(*rows, done.summary_lines(&changed));
        }
        set_locale(Locale::En);
        let en = slot.summary_rows(&ctx);
        assert_ne!(zh, en);
        assert_eq!(*en, done.summary_lines(&ctx));
        assert_eq!(*DrawnRows::default().rows_of(slot, &ctx), done.lines(&ctx));
        for (count, failed, live) in [(2, 1, false), (3, 1, false), (3, 2, false), (3, 2, true)] {
            let lid = slot.group_rows(&ctx, count, failed, live);
            assert_eq!(
                *lid,
                ToolCallBlock::group_lines(&done, count, failed, live, ctx.width)
            );
            assert_eq!(
                Arc::ptr_eq(&lid, &slot.group_rows(&ctx, count, failed, live)),
                !live
            );
        }
    }

    #[test]
    fn pending_rows_are_bounded_even_across_history_pages_and_large_links() {
        let mut stream = Stream::new();
        let ctx = RenderCtx::bare(40);
        let first = stream.writer("p").emit(Coord::default(), text("first"));
        let rows = stream.get(first).unwrap().rows_at(&ctx).1.unwrap();
        let weak = Arc::downgrade(&rows);
        drop(rows);
        let mut older = stream.history_buffer();
        for _ in 0..RowPool::MAX_BLOCKS {
            let id = older.writer("p").emit(Coord::default(), text("older"));
            older.get(id).unwrap().rows_at(&ctx);
        }
        stream.prepend_history(older);
        assert!(weak.upgrade().is_none());
        let slot = stream.get(first).unwrap();
        assert_eq!(slot.rows_at(&ctx), (1, None), "the count survives eviction");
        assert_eq!(
            *DrawnRows::default().rows_of(slot, &ctx),
            vec![Line::raw("first")]
        );
        let Slot::Settled(s) = slot else {
            unreachable!()
        };
        let link = crate::frame::Span::linked("x", Style::new(), "x".repeat(RowPool::MAX_BYTES));
        let large = Arc::new(vec![Line::from_spans(vec![link])]);
        let mut pool = RowPool::default();
        pool.keep(StoredRows::new(s, ctx.measured_under(), View::Full, large));
        assert!(pool.entries.is_empty());
    }

    #[test]
    fn a_settled_block_cannot_be_amended() {
        let mut s = Stream::new();
        let mut w = s.writer("p");
        let id = w.open(Coord::new(1, 1), text("draft"));
        assert!(w.amend(id, text("better")), "live blocks take amendments");
        assert!(w.settle(id));
        assert!(
            !w.amend(id, text("sneaky")),
            "a settled block must refuse, not silently accept"
        );
        assert_eq!(
            s.get(id)
                .unwrap()
                .block()
                .content
                .lines(&crate::block::RenderCtx::bare(80))[0]
                .plain(),
            "better"
        );
    }

    #[test]
    fn another_producer_cannot_touch_my_block() {
        let mut s = Stream::new();
        let id = s.writer("mine").open(Coord::new(1, 1), text("a"));
        let mut theirs = s.writer("theirs");
        assert!(!theirs.amend(id, text("b")));
        assert!(!theirs.settle(id));
    }

    #[test]
    fn positions_follow_emission_not_settlement() {
        let mut s = Stream::new();
        let mut w = s.writer("p");
        let a = w.open(Coord::new(1, 1), text("first"));
        let b = w.open(Coord::new(1, 1), text("second"));
        let c = w.open(Coord::new(1, 1), text("third"));
        // Settle out of order, as parallel tools do.
        w.settle(c);
        w.settle(a);
        w.settle(b);
        let order: Vec<_> = s.slots().iter().map(|s| s.block().id).collect();
        assert_eq!(order, vec![a, b, c], "emission order is frozen");
    }

    /// **按 id 找块,找到的必须是那个块 —— 而捷径给出的答案必须和扫描一样。**
    ///
    /// `get` / `amend` / `settle` 从「扫全表」改成「位置就是 id 减一」。这条捷径
    /// 依赖两件只有这里知道的事:`open` 每调用一次就从 1 起的计数器里取一个号,
    /// 以及没有任何东西删槽位。所以这里把两件事都量出来:每个槽位的位置必须等于
    /// 它自己 block 的 id 减一;每个 id(包括**没发出去过的**)经捷径得到的块,必须
    /// 和线性扫描得到的是同一个。
    ///
    /// 阴性对照是后半句里那些超出流长度的 id:一个只按 `id - 1` 下标取值、不做
    /// 校验的实现会在这些 id 上答出别的块或撒谎答有 —— 那正是「便宜的那个」会
    /// 安静改错块的那类 bug。
    #[test]
    fn the_shortcut_finds_the_block_a_scan_would_find() {
        let mut s = Stream::new();
        // One writer at a time — a `StreamWriter` holds the stream mutably, so
        // the interleaving is written as a sequence rather than as two handles.
        // Two producers, interleaved, with some settled and some still open:
        // a stream whose live set has holes in it.
        let a = s.writer("calls").open(Coord::new(1, 1), text("call a"));
        s.writer("notes").emit(Coord::new(1, 1), text("a note"));
        let b = s.writer("calls").open(Coord::new(1, 1), text("call b"));
        s.writer("notes")
            .emit(Coord::new(1, 2), text("another note"));
        let c = s.writer("calls").open(Coord::new(1, 2), text("call c"));
        assert!(s.writer("calls").amend(a, text("call a, amended")));
        assert!(s.writer("calls").settle(b));

        // The invariant the shortcut is built on, checked rather than assumed.
        for (at, slot) in s.slots().iter().enumerate() {
            assert_eq!(
                Stream::position_of(&s, slot.block().id),
                Some(at),
                "a slot's position must be its block's id minus one"
            );
        }

        // Every id the stream handed out, and three it did not.
        for n in 1..=(s.len() as u64 + 3) {
            let id = BlockId(n);
            let scanned = s
                .slots()
                .iter()
                .find(|slot| slot.block().id == id)
                .map(|slot| slot.block().id);
            assert_eq!(
                s.get(id).map(|slot| slot.block().id),
                scanned,
                "b{n} resolved to a different block than a scan of the same stream"
            );
        }

        // And the amendment landed on `a`, not on the neighbour the id could
        // have been confused with.
        let said = |id: BlockId| {
            s.get(id)
                .expect("the block")
                .block()
                .content
                .lines(&crate::block::RenderCtx::bare(80))[0]
                .plain()
        };
        assert_eq!(said(a), "call a, amended");
        assert!(s.get(b).expect("the block").is_settled(), "b settled");
        assert_eq!(said(c), "call c");
    }

    #[test]
    fn several_blocks_are_live_at_once() {
        let mut s = Stream::new();
        let mut w = s.writer("p");
        w.open(Coord::new(1, 1), text("a"));
        w.open(Coord::new(1, 1), text("b"));
        assert_eq!(w.live().len(), 2, "parallel calls leave several open");
        w.settle_all();
        assert!(s.slots().iter().all(|s| s.is_settled()));
    }

    #[test]
    fn the_settled_prefix_only_grows() {
        let mut s = Stream::new();
        let mut w = s.writer("p");
        w.emit(Coord::new(1, 1), text("one"));
        let before = s.settled_hashes();
        let mut w = s.writer("p");
        w.emit(Coord::new(1, 2), text("two"));
        let after = s.settled_hashes();
        assert_eq!(&after[..before.len()], &before[..], "prefix is stable");
        assert_eq!(after.len(), before.len() + 1);
    }

    #[test]
    fn the_hash_is_stable_across_runs_not_just_within_one() {
        // A `DefaultHasher` would make this test pass and CI fail.
        assert_eq!(hash_of(&["hello"]), hash_of(&["hello"]));
        assert_ne!(hash_of(&["hello"]), hash_of(&["hell", "o"]));
    }

    // ---- the live render cache -------------------------------------------

    use crate::content::ModelSaid;
    use std::sync::atomic::Ordering as At;

    /// The resume count is process-global, so tests that read it must not run
    /// beside each other.
    static LIVE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn live_alone() -> std::sync::MutexGuard<'static, ()> {
        LIVE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn grew(text: &str) -> Arc<dyn Content> {
        Arc::new(ModelSaid(text.to_string()))
    }

    fn resumes() -> u64 {
        LIVE_RESUMES.load(At::Relaxed)
    }

    #[test]
    fn blank_streamed_messages_take_no_rows_then_grow_without_outer_padding() {
        let _alone = live_alone();
        let mut stream = Stream::new();
        let id = stream.writer("model").open(Coord::new(1, 1), grew("\n\n"));
        let ctx = RenderCtx::bare(80);
        assert_eq!(stream.get(id).unwrap().rows_at(&ctx).0, 0);
        for text in ["\n\nhello", "\n\nhello\n\n", "\n\nhello\n\nworld\n"] {
            stream.writer("model").amend(id, grew(text));
            let (rows, lines) = stream.get(id).unwrap().rows_at(&ctx);
            let expected = ModelSaid(text.into()).lines(&ctx);
            assert_eq!(rows, expected.len());
            assert_eq!(*lines.unwrap(), expected);
        }
    }

    #[test]
    fn a_growing_block_renders_only_the_new_tail() {
        let _alone = live_alone();
        let mut s = Stream::new();
        let id = {
            let mut w = s.writer("model");
            w.open(Coord::new(1, 1), grew("first line\n\n"))
        };

        // The first render has nothing to resume from, and is the whole text.
        LIVE_RESUMES.store(0, At::Relaxed);
        let (n1, l1) = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(30));
        assert_eq!(resumes(), 0, "nothing was rendered to resume from");
        assert_eq!(
            *l1.unwrap(),
            crate::markdown::render("first line", 30, Style::new())
        );

        // A word appended: the second render resumes, and still describes the
        // whole answer.
        {
            let mut w = s.writer("model");
            w.amend(id, grew("first line\n\nsecond paragraph, still going\n"));
        }
        LIVE_RESUMES.store(0, At::Relaxed);
        let (n2, l2) = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(30));
        assert_eq!(resumes(), 1, "the growing render resumed from the cache");
        assert_eq!(
            *l2.unwrap(),
            crate::markdown::render(
                "first line\n\nsecond paragraph, still going",
                30,
                Style::new()
            )
        );
        assert!(n2 > n1, "the block got taller");
    }

    #[test]
    fn text_that_was_not_extended_is_not_reused() {
        // The cache is safe only because a streaming answer is append-only. An
        // edit that is not an extension must fall back to a full render, or the
        // kept lines would describe something the block no longer says.
        let _alone = live_alone();
        let mut s = Stream::new();
        let id = {
            let mut w = s.writer("model");
            w.open(Coord::new(1, 1), grew("first answer\n"))
        };
        let _ = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(30));

        {
            let mut w = s.writer("model");
            w.amend(id, grew("a completely different answer\n"));
        }
        LIVE_RESUMES.store(0, At::Relaxed);
        let (_, lines) = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(30));
        assert_eq!(resumes(), 0, "an edit is not an append");
        assert_eq!(
            *lines.unwrap(),
            crate::markdown::render("a completely different answer", 30, Style::new())
        );
    }

    #[test]
    fn two_amends_without_a_render_recheck_the_cached_prefix() {
        let _alone = live_alone();
        let ctx = RenderCtx::bare(30);
        for (first, last) in [("first answer\n", "another answer\n"), ("é\n", "αβ\n")] {
            let mut stream = Stream::new();
            let id = stream.writer("model").open(Coord::new(1, 1), grew(first));
            stream.get(id).unwrap().rows_at(&ctx);

            stream.writer("model").amend(id, grew("intermediate\n"));
            stream.writer("model").amend(id, grew(last));

            LIVE_RESUMES.store(0, At::Relaxed);
            let (_, lines) = stream.get(id).unwrap().rows_at(&ctx);
            assert_eq!(resumes(), 0, "a replacement cannot reuse old rows");
            assert_eq!(
                *lines.unwrap(),
                crate::markdown::render(last.trim_end(), 30, Style::new())
            );
        }
    }

    #[test]
    fn the_rows_a_frame_drew_are_extended_in_place_not_copied_out() {
        // The cost this exists for. A frame wants a screenful of a block that
        // may be hundreds of rows tall, so the cache hands the rows over instead
        // of copying them out — and the next render extends that same buffer.
        // Copying them out would put the whole answer back into every frame,
        // which is what the incremental render was for. Not visible in a frame's
        // output, so it is asserted on the render that followed.
        let _alone = live_alone();
        let mut s = Stream::new();
        let id = {
            let mut w = s.writer("model");
            w.open(Coord::new(1, 1), grew("first line\n\n"))
        };

        let first = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(30))
            .1
            .expect("a first render");
        let rows = first.len();
        let home = Arc::as_ptr(&first) as usize;
        // The frame that took these has been painted and dropped by now, which
        // is what leaves this the only handle on them.
        drop(first);

        {
            let mut w = s.writer("model");
            w.amend(id, grew("first line\n\nsecond paragraph, still going\n"));
        }
        let second = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(30))
            .1
            .expect("a second render");
        assert!(second.len() > rows, "the block got taller");
        assert_eq!(
            Arc::as_ptr(&second) as usize,
            home,
            "the rows came back in a new buffer: the frame's rows were copied \
             out of the cache, so the answer was re-materialised for the frame \
             instead of being extended in place"
        );
    }

    #[test]
    fn an_appended_delta_resumes_without_rebuilding_the_raw_text() {
        let _alone = live_alone();
        let mut s = Stream::new();
        let id = s
            .writer("model")
            .open(Coord::new(1, 1), grew("first line\n"));
        let first = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(30))
            .1
            .expect("a first render");
        let home = Arc::as_ptr(&first) as usize;
        drop(first);

        LIVE_RESUMES.store(0, At::Relaxed);
        assert!(s.writer("model").append(id, "second line\n"));
        let second = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(30))
            .1
            .expect("a second render");
        assert_eq!(resumes(), 1, "the append resumed from the cache");
        assert_eq!(
            Arc::as_ptr(&second) as usize,
            home,
            "the rows were extended in place"
        );
    }

    #[test]
    fn unchanged_display_text_keeps_the_same_rows_until_visible_text_arrives() {
        let _alone = live_alone();
        let mut stream = Stream::new();
        let ctx = RenderCtx::bare(30);
        let id = stream.writer("model").open(Coord::new(1, 1), grew("前文"));
        let (_, first) = stream.get(id).unwrap().rows_at(&ctx);
        let first = first.unwrap();

        for delta in ["", "\r", "\n", "\n"] {
            assert!(stream.writer("model").append(id, delta));
            let (_, same) = stream.get(id).unwrap().rows_at(&ctx);
            assert!(Arc::ptr_eq(&first, &same.unwrap()));
        }

        assert!(stream.writer("model").append(id, "后文"));
        let (_, next) = stream.get(id).unwrap().rows_at(&ctx);
        assert_eq!(
            *next.unwrap(),
            crate::markdown::render("前文\r\n\n后文", 30, Style::new())
        );
        assert_eq!(*first, crate::markdown::render("前文", 30, Style::new()));
    }

    #[test]
    fn a_resize_starts_the_render_over() {
        let _alone = live_alone();
        let mut s = Stream::new();
        let id = {
            let mut w = s.writer("model");
            w.open(
                Coord::new(1, 1),
                grew("a line long enough to wrap differently\n"),
            )
        };
        let _ = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(30));

        LIVE_RESUMES.store(0, At::Relaxed);
        let (_, lines) = s
            .get(id)
            .unwrap()
            .rows_at(&crate::block::RenderCtx::bare(12));
        assert_eq!(resumes(), 0, "another width is another render");
        assert_eq!(
            *lines.unwrap(),
            crate::markdown::render("a line long enough to wrap differently", 12, Style::new())
        );
    }
}

#[cfg(test)]
mod growing_trim_tests {
    use super::GrowingTrim;
    use crate::content::ModelSaid;

    fn check(pieces: &[&str]) {
        let text: String = pieces.concat();
        let mut trim = GrowingTrim::default();
        for piece in pieces {
            trim.extend(piece);
        }
        let range = trim.range();
        let got = text.get(range).expect("valid display trim");
        let said = ModelSaid(text.clone());
        let want = said.display_text();
        assert_eq!(got, want, "pieces={pieces:?} text={text:?}");
    }

    #[test]
    fn matches_display_text_when_trimmed_in_pieces() {
        for pieces in [
            vec![""],
            vec!["abc"],
            vec!["\n \r\nabc\n\n \t\n"],
            vec!["abc", "def"],
            vec!["abc\n", "def"],
            vec!["\n\n", "abc"],
            vec!["abc\r", "def\n\n"],
            vec!["line1\n", "\n", "  \n", "line2\n"],
            vec!["   ", "  x", "\n\n  "],
            // A delta boundary that splits a CRLF: the incremental trim must
            // match `display_text`, which trims the whole combined line.
            vec!["ab\r", "\n"],
            vec!["a\r\r", "\n"],
            vec!["ab\r", "\r\n"],
            vec!["ab\r", "xyz\n"],
            vec!["ab\r", "\nxyz"],
        ] {
            check(&pieces);
        }
    }
}
