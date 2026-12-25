//! The prompt line: what is being typed, and what the keys do right now.
//!
//! The text itself lives in `Moment`, not here — it is not a fact until it is
//! sent, and a module that kept its own copy would be a second home for it.

use crate::i18n::{t, Msg};
use atomcode_harness::session::SessionEvent;

use crate::frame::{Line, Span, Style};
use crate::module::{Height, View};
use crate::moment::{Activity, Viewport};
use crate::theme::{self, Role};
use crate::width;

pub const ID: &str = "input";

#[derive(Default)]
pub struct State {
    /// Whether anything has been said yet, so the first prompt can be helpful
    /// and later ones can get out of the way.
    pub spoke: bool,
}

/// What the rule says when a password is being asked, or `None` when it is the
/// ordinary composer.
///
/// While a password is being asked the field is not the composer, so the rule
/// says what the keys do now rather than where a draft came from — the draft is
/// still in the buffer, and is not what is on the line. It is the one place the
/// two ways out are written down: the prompt itself is the asking program's
/// words and says nothing about esc. Centred, because it is one instruction
/// about the whole field rather than two facts about its shoulders.
fn secret_caption(moment: &crate::moment::Moment) -> Option<String> {
    moment
        .secret
        .is_some()
        .then(|| t(Msg::InputAnswerKeys).into_owned())
}

/// The input's upper rule lays out its captions in the available width.
pub(crate) fn upper_rule(moment: &crate::moment::Moment, w: usize) -> Line {
    let muted = theme::fg(Role::Muted);
    if let Some(keys) = secret_caption(moment) {
        return crate::el::captioned_rule(&keys, w, muted, muted);
    }

    let edge = if shell_draft(moment) {
        theme::fg(Role::Brand)
    } else {
        muted
    };
    let history = history_caption(moment);
    let name = moment
        .title
        .as_deref()
        .filter(|name| !name.is_empty() && moment.title_user_set);
    crate::el::flanked_rule(
        history.as_deref(),
        name,
        w,
        edge,
        muted,
        theme::fg(Role::Border).reverse(),
    )
}

/// 输入行里那句暗字建议写什么。`None` = 不画。
///
/// 它和内联的 ghost 画在同一个位置、同一身暗字,只写那句话本身,不带键名,
/// 也不带任何前缀符号。两者不会同时出现:ghost 只在行里已经打了字时才有
/// (`text::ghost`),这一句只在行空着时才有。没有模型建议时，渲染层才补上占位。
///
/// 只在编辑区空着、没有回合在跑、也不是在问密码的时候画:它是一个猜测,
/// 猜测不该盖住人正在写的东西,也不该在人等着回答的时候冒出来。
fn suggested(moment: &crate::moment::Moment) -> Option<String> {
    let text = moment.suggestion.as_deref()?.trim();
    if text.is_empty()
        || !moment.input.is_empty()
        || moment.secret.is_some()
        || moment.activity != Activity::Idle
    {
        return None;
    }
    Some(t(Msg::ComposerSuggested { text }).into_owned())
}

/// Where in the history the field is being browsed from, for the left shoulder
/// of the rule — or `None` when nobody is arrowing through it, which is
/// otherwise unanswerable from the screen (browsing looked exactly like having
/// typed the same words yourself). 1-based and counted from the newest, the
/// direction a person arrows: the first press is 1, not `history.len()`.
///
/// A free function so it can be judged without a terminal.
fn history_caption(moment: &crate::moment::Moment) -> Option<String> {
    let total = moment.history.len();
    // A search says where it is in the same place, and instead: two counters on
    // one shoulder would be two answers to "which one am I looking at". While
    // one is up the composer holds a *hit*, not a browsing position, and
    // `crate::search` keeps `history_at` at `None` to make that so.
    //
    // Counted over the MATCHES, not the history: "1/99" said where the hit sat
    // among everything ever said, whatever was typed, and nothing about how many
    // lines the word was in — which is the one number a search is asked for.
    if let Some(search) = moment.search.as_ref() {
        if search.query.is_empty() {
            return Some(t(Msg::InputSearchPrompt).into_owned());
        }
        let query = ellipsize(&search.query, SEARCH_QUERY_CELLS);
        return Some(match search.at() {
            Some(_) => t(Msg::InputSearchNth {
                query: &query,
                nth: search.sel + 1,
                total: search.matches.len(),
            })
            .into_owned(),
            None => t(Msg::InputSearchNone { query: &query }).into_owned(),
        });
    }
    moment.history_at.map(|at| {
        let nth = total.saturating_sub(at);
        t(Msg::InputHistoryNth { nth, total }).into_owned()
    })
}

/// The most of a search query the shoulder will show.
///
/// A query is typed, so it has no bound of its own — and this caption shares a
/// rule with the session name. A long one is cut rather than allowed to push
/// the name off: what a person needs to see here is the last few characters
/// they typed, and they can see the whole of it in the hit below.
const SEARCH_QUERY_CELLS: usize = 24;

/// `text`, cut to `cells` with a trailing ellipsis when it did not fit.
///
/// Measured in cells rather than characters, because a query can be pasted and
/// a CJK query is twice as wide as it is long.
fn ellipsize(text: &str, cells: usize) -> String {
    if crate::width::str_width(text) <= cells {
        return text.to_string();
    }
    let kept = crate::width::take_width(text, cells.saturating_sub(1));
    format!("{kept}…")
}

/// Rows the rules above and below the field eat, and cells the prompt eats.
/// Named because `render`, `height` and `caret` must all agree about them, and
/// three magic numbers would eventually not.
const RULE: usize = 1;
const RULES: usize = 2;
const PROMPT: usize = 2;

/// The most rows the composer will take, however much is put into it.
///
/// It grows with what is typed or pasted, and stops here — a thirty-line paste
/// must not swallow the conversation it is about. Past this it scrolls, keeping
/// the caret in view.
const MAX_ROWS: usize = 10;

/// How many rows of typed text fit in a rect this tall.
fn typed_room(h: u16) -> usize {
    (h as usize).saturating_sub(RULES).clamp(1, MAX_ROWS)
}

/// The typed text as it is drawn, and where the caret lands in it.
///
/// **One walk, so the two answers cannot disagree.** They used to share only an
/// arithmetic identity: `render` called `width::wrap`, and `caret` computed
/// `cells / body`. That was already wrong whenever a word wrapped early, and
/// wrong for every row the moment a newline could reach the buffer — which is
/// exactly what bracketed paste made possible.
///
/// Hard wrapping, deliberately, and not [`width::wrap`]: the caret has to sit
/// on the character it is next to, and a word that jumps to the next row moves
/// every column after it. Word wrapping is right for prose in the transcript
/// and wrong for a field being edited.
fn lay(input: &str, caret: usize, body: usize) -> (Vec<String>, (usize, usize), Vec<usize>) {
    use unicode_segmentation::UnicodeSegmentation;

    let body = body.max(1);
    let caret = caret.min(input.len());
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    let mut used = 0usize;
    let mut at = (0usize, 0usize);
    let mut offset = 0usize;
    // Where each drawn row begins in the buffer. Moving the caret up a row is
    // the inverse of this walk, and doing it in a second walk is how `render`
    // and `caret` came to disagree in the first place.
    let mut starts = vec![0usize];

    for (n, logical) in input.split('\n').enumerate() {
        if n > 0 {
            rows.push(std::mem::take(&mut row));
            used = 0;
            offset += 1; // the newline itself
            starts.push(offset);
            if offset <= caret {
                at = (rows.len(), 0);
            }
        }
        for g in logical.graphemes(true) {
            let gw = width::str_width(g);
            // Wider than the whole field: it cannot be shown at this width by
            // any means. It stays in the buffer and the caret still counts it.
            if gw > body {
                offset += g.len();
                if offset <= caret {
                    at = (rows.len(), used);
                }
                continue;
            }
            if used + gw > body {
                rows.push(std::mem::take(&mut row));
                used = 0;
                starts.push(offset);
            }
            row.push_str(g);
            used += gw;
            offset += g.len();
            if offset <= caret {
                at = (rows.len(), used);
            }
        }
    }
    rows.push(row);

    // A caret sitting just past the last cell of a full row belongs at the
    // start of the next one — otherwise it is drawn one column outside the
    // field, which on the last row is one column outside the screen.
    if at.1 >= body {
        at = (at.0 + 1, 0);
        if at.0 >= rows.len() {
            rows.push(String::new());
            starts.push(input.len());
        }
    }
    (rows, at, starts)
}

/// Split one drawn row of the composer at its `[Image #N]` markers, drawing each
/// marker in the theme accent so an attached image reads as one coloured chip
/// rather than ten plain characters.
///
/// Scans the row itself rather than mapping the whole field's spans through the
/// wrap, so a marker split across a wrap boundary is simply left plain (harmless)
/// instead of risking an off-by-one into the non-ASCII text a person typed.
#[allow(
    clippy::string_slice,
    reason = "marker spans are ASCII `[` / `]` edges found in `row` itself; every cut is a char boundary"
)]
fn image_chip_segments(row: &str) -> Vec<crate::el::El> {
    use crate::el::El;
    let spans = crate::attach::marker_spans(row);
    if spans.is_empty() {
        return vec![El::raw(row.to_string())];
    }
    let chip = theme::fg(Role::Accent);
    let mut out = Vec::new();
    let mut cursor = 0;
    // Every cut is a marker edge (ASCII `[` / `]`) or a prior one, so it lands on
    // a char boundary even when the text between markers is Chinese.
    for span in spans {
        if span.start > cursor {
            out.push(El::raw(row[cursor..span.start].to_string()));
        }
        out.push(El::styled(row[span.start..span.end].to_string(), chip));
        cursor = span.end;
    }
    if cursor < row.len() {
        out.push(El::raw(row[cursor..].to_string()));
    }
    out
}

/// What the field is showing, and where the caret sits in it.
///
/// Usually the line being typed. While a password is being asked
/// (`crate::secret`), the asking program's own words followed by one mask glyph
/// per character — and the caret at the end of them, because a mask has nothing
/// in it to move a caret through. **The password never reaches here**: what
/// arrives is a count, and the draft is left where it is, untouched, to come
/// back when the prompt closes.
///
/// One function, because everything that measures this field has to measure the
/// same one: `render` draws it, `caret` puts the cursor in it, `height` asks how
/// many rows it needs, and a click resolves against it.
fn shown(moment: &crate::moment::Moment) -> (std::borrow::Cow<'_, str>, usize) {
    use std::borrow::Cow;
    match &moment.secret {
        Some(asking) => {
            let line = asking.line(&moment.caps);
            let caret = line.len();
            (Cow::Owned(line), caret)
        }
        None => (Cow::Borrowed(moment.input.as_str()), moment.caret),
    }
}

/// Where the caret sits in the drawn text: its row, its column, and how many
/// rows there are.
///
/// What the host needs to decide whether an up-arrow is "one row up" or "the
/// previous thing I said": inside the text it moves, at the edge it hands over.
pub fn caret_row(input: &str, caret: usize, width: u16) -> (usize, usize, usize) {
    let (rows, (row, col), _) = lay(
        input,
        caret,
        draft_width(width, crate::shell::in_shell_mode(input)),
    );
    (row, col, rows.len())
}

/// The byte offset the caret lands on when it moves to `(row, col)`.
///
/// The inverse of the same walk that drew the rows, so moving up and then down
/// again returns to where it started — as long as nothing was typed in between,
/// which is exactly the guarantee a person expects from an arrow key.
pub fn offset_at(input: &str, row: usize, col: usize, width: u16) -> usize {
    use unicode_segmentation::UnicodeSegmentation;

    let body = draft_width(width, crate::shell::in_shell_mode(input));
    let (rows, _, starts) = lay(input, 0, body);
    let row = row.min(rows.len().saturating_sub(1));
    let start = starts.get(row).copied().unwrap_or(0).min(input.len());
    let mut drawn = width::take_width(&rows[row], col).len();
    // Walked through the buffer rather than added to `start`: what `lay` could
    // not draw is in the one and not in the other.
    let mut at = start;
    for g in input.get(start..).unwrap_or_default().graphemes(true) {
        if drawn == 0 {
            break;
        }
        if width::str_width(g) <= body {
            drawn = drawn.saturating_sub(g.len());
        }
        at += g.len();
    }
    at
}

/// The byte offset a click at a screen cell lands on.
///
/// The same window `render` drew: the field scrolls, so the row under the
/// pointer is not the row of the text. Forgiving at the edges on purpose — a
/// click past the end of a line means the end of that line, and a click on the
/// rules means the nearest row. Refusing those would make the field feel like
/// it has invisible dead zones.
pub fn offset_at_cell(
    moment: &crate::moment::Moment,
    rect: crate::frame::Rect,
    x: u16,
    y: u16,
) -> Option<usize> {
    if !rect.contains(x, y) {
        return None;
    }
    // A click cannot put the caret in a mask: there is one place to type while a
    // password is being asked, and it is the end. Nothing moves, rather than the
    // caret landing somewhere the keys would ignore.
    if moment.secret.is_some() {
        return None;
    }
    let shell = shell_draft(moment);
    let prompt = prompt_width(shell);
    let body = draft_width(layout_width(moment, rect.w), shell);
    let (rows, (caret_row, caret_col), _) = lay(&moment.input, moment.caret, body);
    let room = typed_room(rect.h);
    let first = caret_row.saturating_sub(room.saturating_sub(1));
    let shown = room.min(rows.len().saturating_sub(first)).max(1);

    let within = (y.saturating_sub(rect.y) as usize).saturating_sub(RULE);
    let row = first + within.min(shown - 1);
    let col = (x.saturating_sub(rect.x) as usize).saturating_sub(prompt);
    let col = if plain_caret(moment) && row == caret_row && col > caret_col {
        col - 1
    } else {
        col
    };
    Some(offset_at(
        &moment.input,
        row,
        col,
        layout_width(moment, rect.w),
    ))
}

/// A selection starting on a composer text row stays inside the composer,
/// even when the pointer moves onto neighbouring UI. Exclude its prompt too.
pub fn selection_without_prompt(
    moment: &crate::moment::Moment,
    rect: crate::frame::Rect,
    mut selection: crate::moment::Selection,
) -> crate::moment::Selection {
    let shell = shell_draft(moment);
    let prompt = prompt_width(shell) as u16;
    if moment.secret.is_some() || rect.w <= prompt {
        return selection;
    }
    let (rows, (caret_row, _), _) = lay(
        &moment.input,
        moment.caret,
        draft_width(layout_width(moment, rect.w), shell),
    );
    let room = typed_room(rect.h);
    let first = caret_row.saturating_sub(room.saturating_sub(1));
    let shown = room.min(rows.len().saturating_sub(first)).max(1);
    let top = rect.y + RULE as u16;
    let bottom = top + shown as u16;
    if selection.anchor.0 < rect.x
        || selection.anchor.0 >= rect.right()
        || selection.anchor.1 < top
        || selection.anchor.1 >= bottom
    {
        return selection;
    }
    selection.head = if selection.head.1 < top {
        (rect.x, top)
    } else if selection.head.1 >= bottom {
        (rect.right() - 1, bottom - 1)
    } else {
        (
            selection.head.0.clamp(rect.x, rect.right() - 1),
            selection.head.1,
        )
    };
    if selection_range(moment, rect, selection).is_some() {
        let left = rect.x + prompt;
        let original = selection;
        selection.anchor.0 = selection.anchor.0.max(left);
        selection.head.0 = selection.head.0.max(left);
        // Equal endpoints mean a click rather than a selection. Use adjacent
        // padding for a one-cell draft, only if it covers the same text.
        if selection.is_empty() {
            selection.head.0 = selection.head.0.saturating_add(1);
            if selection_range(moment, rect, selection) != selection_range(moment, rect, original) {
                return original;
            }
        }
    }
    selection
}

/// The selected bytes on composer text rows, excluding the prompt and row padding.
pub fn selection_range(
    moment: &crate::moment::Moment,
    rect: crate::frame::Rect,
    selection: crate::moment::Selection,
) -> Option<std::ops::Range<usize>> {
    use unicode_segmentation::UnicodeSegmentation;

    if selection.is_empty() || moment.secret.is_some() {
        return None;
    }
    let shell = shell_draft(moment);
    let body = draft_width(layout_width(moment, rect.w), shell);
    if moment
        .input
        .split('\n')
        .flat_map(|line| line.graphemes(true))
        .any(|g| width::str_width(g) > body)
    {
        return None;
    }
    let (rows, (caret_row, caret_col), starts) = lay(&moment.input, moment.caret, body);
    let room = typed_room(rect.h);
    let first = caret_row.saturating_sub(room.saturating_sub(1));
    let shown = room.min(rows.len().saturating_sub(first)).max(1);
    let text_top = rect.y + RULE as u16;
    let text_bottom = text_top + shown as u16;
    let text_left = rect.x + prompt_width(shell) as u16;
    let valid =
        |(x, y): (u16, u16)| x >= rect.x && x < rect.right() && y >= text_top && y < text_bottom;
    if !valid(selection.anchor) || !valid(selection.head) {
        return None;
    }

    let (start, end) =
        if (selection.anchor.1, selection.anchor.0) <= (selection.head.1, selection.head.0) {
            (selection.anchor, selection.head)
        } else {
            (selection.head, selection.anchor)
        };
    let offset = |(x, y): (u16, u16), after: bool| {
        let row = first + usize::from(y - text_top);
        // A selection may include the decorative prompt. Its cells map to
        // the row start, without selecting the first grapheme themselves.
        if x < text_left {
            return starts[row];
        }
        let mut col = usize::from(x - text_left);
        if plain_caret(moment) && row == caret_row {
            // Both edges of the decoration map to the same byte boundary.
            if col == caret_col {
                return starts[row] + width::take_width(&rows[row], col).len();
            }
            if col > caret_col {
                col -= 1;
            }
        }
        let line = &rows[row];
        let at = starts[row] + width::take_width(line, col).len();
        if !after || col >= width::str_width(line) {
            return at;
        }
        #[allow(
            clippy::string_slice,
            reason = "`at - starts[row]` is the length of a `take_width` prefix of `line`"
        )]
        let rest = &line[at - starts[row]..];
        rest.graphemes(true).next().map_or(at, |g| at + g.len())
    };
    let mut range = offset(start, false)..offset(end, true);
    if range.is_empty() {
        return None;
    }
    for marker in crate::attach::marker_spans(&moment.input) {
        if marker.start < range.end && range.start < marker.end {
            range.start = range.start.min(marker.start);
            range.end = range.end.max(marker.end);
        }
    }
    Some(range)
}

/// The width available for a conversation draft after its prompt.
pub fn body_width(width: u16) -> usize {
    draft_width(width, false)
}

fn plain_caret(moment: &crate::moment::Moment) -> bool {
    !moment.caps.native_cursor && moment.caps.colors == crate::caps::Colors::None
}

/// Reserve the same cell on every row so moving the plain caret never
/// reflows the draft. The host uses this width for vertical movement too.
pub(crate) fn layout_width(moment: &crate::moment::Moment, width: u16) -> u16 {
    width.saturating_sub(u16::from(plain_caret(moment)))
}

/// Shared by rendering, caret positioning, and movement between rows.
fn draft_width(width: u16, shell: bool) -> usize {
    (width as usize).saturating_sub(prompt_width(shell)).max(1)
}

fn prompt_width(shell: bool) -> usize {
    if shell {
        0
    } else {
        PROMPT
    }
}

fn shell_draft(moment: &crate::moment::Moment) -> bool {
    moment.secret.is_none() && crate::shell::in_shell_mode(&moment.input)
}

pub struct Input;

impl View for Input {
    type State = State;

    fn id() -> &'static str {
        ID
    }

    fn absorb(state: &mut State, fact: &SessionEvent) {
        if matches!(fact, SessionEvent::UserMessage { .. }) {
            state.spoke = true;
        }
    }

    /// A rule, the prompt, a rule. Two lines, not four.
    ///
    /// The composer is *enclosed* rather than merely separated from the
    /// transcript above it: with one rule the field ran into the status line
    /// and there was nothing to say where typing stopped. Two full-width rules
    /// draw the box without drawing a box — no corners, no verticals, so
    /// nothing has to line up and the field can grow a row without the frame
    /// needing to know.
    ///
    /// (This departs from `atomcode-tuix`, which uses one rule. The two front
    /// ends now differ here on purpose.)
    fn render(_state: &State, vp: &Viewport<'_>) -> Vec<Line> {
        use crate::el::El;

        let w = vp.rect.w;
        if w == 0 || vp.rect.h == 0 {
            return Vec::new();
        }
        // Idle: the accent, ready. Working: the terminal's own foreground (white
        // on dark) — a running turn is not a warning, so it is no longer the
        // warning yellow. The spinner and live line still say "busy".
        // A leading `!` replaces the prompt and colours both rules, so the field reads
        // "this runs here, not in the agent" before Enter is pressed. Derived from
        // the line each frame, so it arms and reverts with the `!`, as tuix's
        // does. Never over a password: what is on the line then is not a draft.
        let shell = shell_draft(vp.moment);
        let arrow = theme::fg(if vp.moment.activity == Activity::Working {
            Role::Secondary
        } else {
            Role::Accent
        })
        .bold();
        let edge = theme::fg(if shell { Role::Brand } else { Role::Muted });

        let rule = || El::text(crate::el::plain_rule(w as usize, edge));
        let mut rows = vec![El::text(upper_rule(vp.moment, w as usize))];

        // The typed text wraps rather than scrolling sideways, and the field
        // grows to hold it. Past `MAX_ROWS` it scrolls instead, keeping the
        // caret in view — `caret` below windows it the same way, from the same
        // walk, so the cursor cannot land off the text.
        let prompt = format!("{} ", vp.moment.caps.g(crate::caps::Glyph::Prompt));
        let body = draft_width(layout_width(vp.moment, w), shell);
        let (text, at) = shown(vp.moment);
        let (typed, (caret_row, caret_col), _) = lay(&text, at, body);
        let room = typed_room(vp.rect.h);
        let first = caret_row.saturating_sub(room.saturating_sub(1));
        for (i, piece) in typed.iter().skip(first).take(room).enumerate() {
            // The prompt marks the first row *on screen*, not the first row of
            // the text. Marking the text's first row meant a field scrolled
            // past it had no prompt anywhere — ten rows of bare text between
            // two rules, which does not read as somewhere you can type.
            let mut row = Vec::new();
            if !shell {
                let lead = if i == 0 { prompt.clone() } else { "  ".into() };
                row.push(El::styled(lead, arrow));
            }
            // The typed text is the terminal's own foreground — what you are
            // composing is the one thing on this screen you are actively working
            // on, so it reads at full strength, not dimmed.
            if plain_caret(vp.moment) && i + first == caret_row {
                // A reversed space is invisible without SGR. Split the displayed
                // row (including any password mask), never the input buffer.
                let prefix = width::take_width(piece, caret_col);
                let (_, suffix) = piece.split_at(prefix.len());
                row.push(El::text(Line::from_spans(vec![
                    Span::raw(prefix),
                    Span::raw("|").decoration(),
                    Span::raw(suffix),
                ])));
            } else {
                // In shell mode only the `!` takes the colour; the command after it
                // stays the terminal's foreground, so it reads as what it is.
                let piece: &str = match (shell && i + first == 0, piece.strip_prefix('!')) {
                    (true, Some(rest)) => {
                        row.push(El::styled("!".to_string(), theme::fg(Role::Brand).bold()));
                        rest
                    }
                    _ => piece,
                };
                // An attached image reads as one coloured chip, not ten plain
                // characters — the codex effect, and the visual half of the "a marker
                // is one atomic unit" behaviour the editing keys already enforce.
                row.extend(image_chip_segments(piece));
            }
            // The rest of something already said, dim, on the last row of what
            // is typed — pressing right or Tab takes it. Only there, because that is
            // where the caret is when a completion means anything. Never while
            // a password is being asked: what is on the line is not the draft,
            // and a completion of the draft drawn after the mask would offer to
            // finish something nobody is typing.
            if i + first == typed.len().saturating_sub(1) && vp.moment.secret.is_none() {
                if let Some(rest) = vp.moment.completion() {
                    row.push(El::styled(rest.to_string(), theme::fg(Role::Muted)));
                }
                // 猜你接下来要说的那一句也写在这儿:同一行、同一身暗字,因为它是同一
                // 类东西 —— 不是人打的字,按一下(→ 或 Tab)就进来。它只在空行上成立
                // (`suggested` 自己判断),而空行正是这个光标所在的那一行。
                if let Some(words) = suggested(vp.moment) {
                    row.push(El::styled(words, theme::fg(Role::Muted)));
                } else if vp.moment.input.is_empty()
                    && vp.moment.search.is_none()
                    && vp.moment.history_at.is_none()
                {
                    // Leave one empty cell for the cursor. Over the first
                    // wide glyph of a hint, terminals can draw a two-cell
                    // cursor when unfocused and a thin one when focused, and a
                    // painted caret would cover only half of the glyph.
                    let hint = t(Msg::ComposerPlaceholder);
                    row.push(El::raw(" "));
                    row.push(El::styled(
                        width::take_width(&hint, body.saturating_sub(1)),
                        theme::fg(Role::Muted),
                    ));
                }
            }
            rows.push(El::row(row));
        }

        rows.push(rule());

        // A turn you stopped yourself is closed at the foot of the conversation,
        // under the last thing it did (`live::stopped_note`), not here: under
        // the box it read as part of the composer rather than as how the turn
        // ended.
        //
        // 也许接下来可以说的一句话不走这里了:它画在输入行里,和补全同一个位置 ——
        // 见上面那段(它是同一类东西:不是人打的字,按一下就进来)。

        // The slash menu is not drawn here any more. It used to hang below this
        // rule and be counted in `height`, which meant opening it pushed the
        // conversation up — a discovery surface that resizes the thing beside
        // it as it appears. It is now a floating part the host stacks over the
        // layout: it rises out of the prompt and covers what is above it, and
        // nothing else on screen moves. See `Host::menu_rect`.
        let mut lines = El::col(rows).lay(w);
        if paints_caret(&vp.moment.caps) {
            let visual_row = RULE + (caret_row - first);
            let cursor_col = prompt_width(shell) + caret_col;
            if let Some(line) = lines.get_mut(visual_row) {
                paint_caret(line, cursor_col, w as usize);
            }
        }
        lines
    }

    /// The rule, the typed text, and nothing else.
    ///
    /// Asked from the moment rather than from state, because the text is not
    /// this module's state — it lives in `Moment`. Asking from state alone is
    /// what pinned the composer at one row: a pasted stack trace went into the
    /// buffer whole and was sent whole, but only its first line was ever drawn.
    fn height(_state: &State, moment: &crate::moment::Moment, width: u16) -> Height {
        let body = draft_width(layout_width(moment, width), shell_draft(moment));
        let (text, at) = shown(moment);
        let typed = lay(&text, at, body).0.len().min(MAX_ROWS);
        // The guess at what to say next adds no row: it is drawn inside the
        // field, on the row the caret is already on.
        Height::Hug((RULES + typed.max(1)) as u16)
    }
}

/// Only reverse a cell if the terminal hides the native cursor and supports
/// SGR. Keep positioning the native cursor for input method candidates.
fn paints_caret(caps: &crate::caps::Caps) -> bool {
    !caps.native_cursor && caps.colors != crate::caps::Colors::None
}

/// Paint the caret as a reversed cell in the row we drew.
///
/// A reverse-video cell travels with the frame, so the insertion point stays
/// visible on a terminal that hides its own cursor. The whole grapheme at the
/// caret is reversed, so a wide character or emoji keeps its two cells and the
/// cursor never splits it; past the last drawn cell one reversed space is
/// reserved, which is why the line still stays within the field.
fn paint_caret(line: &mut Line, col: usize, max_width: usize) {
    use unicode_segmentation::UnicodeSegmentation;

    if col >= max_width {
        return;
    }
    let mut used = 0usize;
    for g in line.plain().graphemes(true) {
        let w = width::str_width(g);
        if used == col && w > 0 {
            *line = line.restyle(col, col + w, |style| style.reverse());
            return;
        }
        if used > col {
            break;
        }
        used += w;
    }
    if used <= col {
        if col > used {
            line.push(Span::raw(" ".repeat(col - used)));
        }
        line.push(Span::styled(" ", Style::new().reverse()));
    }
}

/// Where the caret should sit — from the same walk and the same window
/// `render` used, so it cannot drift off the character it belongs to.
pub fn caret(moment: &crate::moment::Moment, rect: crate::frame::Rect) -> (u16, u16) {
    let shell = shell_draft(moment);
    let body = draft_width(layout_width(moment, rect.w), shell);
    let (text, at) = shown(moment);
    let (_, (row, col), _) = lay(&text, at, body);
    let room = typed_room(rect.h);
    let first = row.saturating_sub(room.saturating_sub(1));
    // The rule above takes one row. Shell drafts start at the left edge.
    (
        rect.x + prompt_width(shell) as u16 + col as u16,
        rect.y + RULE as u16 + (row - first) as u16,
    )
}

#[cfg(test)]
mod tests {
    //! Slicing is allowed in here: every index is a byte offset a test computed
    //! from its own ASCII fixture, and the point of the assertion is usually
    //! that offset. Production code says why each slice is safe instead; this
    //! is the one place where "the test wrote the string" is the whole reason.
    #![allow(
        clippy::string_slice,
        reason = "byte offsets over the test's own fixtures"
    )]

    use super::*;
    use crate::caps::{Caps, Glyph};
    use crate::frame::Rect;
    use crate::moment::Moment;

    crate::tui_conformance!(view Input as input_conformance);

    fn draw(state: &State, moment: &Moment, w: u16, h: u16) -> Vec<String> {
        let vp = Viewport::new(Rect::sized(w, h), moment);
        Input::render(state, &vp)
            .iter()
            .map(|l| l.plain())
            .collect()
    }

    fn cell_reversed(line: &Line, col: usize) -> bool {
        let mut at = 0usize;
        for span in &line.spans {
            let end = at + span.width();
            if col >= at && col < end {
                return span.style.reverse;
            }
            at = end;
        }
        false
    }

    fn reversed_cells(line: &Line) -> usize {
        line.spans
            .iter()
            .filter(|span| span.style.reverse)
            .map(|span| span.width())
            .sum()
    }

    fn reversed_run_width(line: &Line, col: usize) -> usize {
        let mut at = 0usize;
        let mut run = 0usize;
        let mut stopped = false;
        for span in &line.spans {
            let width = span.width();
            let (lo, hi) = (at, at + width);
            at = hi;
            if hi <= col {
                continue;
            }
            if lo < col {
                continue;
            }
            if span.style.reverse && !stopped {
                run += width;
            } else {
                stopped = true;
            }
        }
        run
    }

    /// A moment on a terminal that positions its cursor but never shows it —
    /// HarmonyOS's Terminal (#1908).
    fn hidden_cursor(mut moment: Moment) -> Moment {
        moment.caps.native_cursor = false;
        moment
    }

    #[test]
    fn a_terminal_that_shows_its_cursor_gets_no_second_painted_one() {
        let state = State::default();
        let rect = Rect::sized(60, 6);
        for text in ["", "abc", "宽🙂"] {
            let mut moment = Moment::default().typing(text);
            for caret in (0..=text.len()).filter(|c| text.is_char_boundary(*c)) {
                moment.caret = caret;
                let lines = Input::render(&state, &Viewport::new(rect, &moment));
                for line in &lines {
                    assert_eq!(reversed_cells(line), 0, "{text:?}@{caret}: {line:?}");
                }
            }
        }
    }

    #[test]
    fn plain_caret_marks_the_insertion_point_without_changing_or_copying_the_draft() {
        let rect = Rect::sized(40, 5);
        for text in ["", "abc", "a宽🙂b", "!echo", "a|b"] {
            let mut m = hidden_cursor(Moment::default().typing(text));
            m.caps.colors = crate::caps::Colors::None;
            let lead = prompt_width(shell_draft(&m));
            for at in (0..=text.len()).filter(|at| text.is_char_boundary(*at)) {
                m.caret = at;
                let lines = Input::render(&State::default(), &Viewport::new(rect, &m));
                let (x, y) = caret(&m, rect);
                let line = &lines[y as usize];
                let (left, right) = text.split_at(at);
                assert_eq!(x as usize, lead + width::str_width(left));
                let plain = line.plain();
                let prompt = width::take_width(&plain, lead);
                assert!(
                    plain.starts_with(&format!("{prompt}{left}|{right}")),
                    "{plain:?}"
                );
                assert_eq!(
                    line.selected_text(lead, lead + width::str_width(text) + 1),
                    text
                );
                assert_eq!(offset_at_cell(&m, rect, x, y), Some(at));
                assert_eq!(offset_at_cell(&m, rect, x + 1, y), Some(at));
                assert_eq!(m.input, text);
            }
        }
    }

    #[test]
    fn plain_caret_wraps_and_selection_ignores_its_cell() {
        let rect = Rect::sized(7, 4);
        let mut m = hidden_cursor(Moment::default().typing("abcd宽xy"));
        m.caps.colors = crate::caps::Colors::None;
        m.caret = 4;
        let lines = draw(&State::default(), &m, rect.w, rect.h);
        assert_eq!(caret(&m, rect), (2, 2));
        assert_eq!(lines[2], "  |宽xy");
        assert!(lines.iter().all(|line| width::str_width(line) <= 7));
        assert_eq!(offset_at_cell(&m, rect, 5, 2), Some(7));
        let selection = crate::moment::Selection {
            anchor: (2, 2),
            head: (5, 2),
        };
        assert_eq!(selection_range(&m, rect, selection), Some(4..8));
        m.caret = m.input.len();
        assert_eq!(caret(&m, rect), (2, 2));
        assert_eq!(draw(&State::default(), &m, rect.w, rect.h)[2], "  |");
    }

    #[test]
    fn plain_caret_follows_the_mask_and_never_exposes_the_waiting_draft() {
        let mut m = hidden_cursor(
            Moment::default()
                .typing("draft")
                .asking_password("Password:", 3),
        );
        m.caps.colors = crate::caps::Colors::None;
        let rect = Rect::sized(40, 4);
        let (x, y) = caret(&m, rect);
        let lines = draw(&State::default(), &m, rect.w, rect.h);
        let field = &lines[y as usize];
        assert!(field.ends_with(&format!("{}|", m.caps.g(Glyph::Bullet).repeat(3))));
        assert_eq!(width::str_width(field), x as usize + 1);
        assert!(!field.contains("draft"));
        assert_eq!(offset_at_cell(&m, rect, x, y), None);
    }

    #[test]
    fn plain_terminal_with_native_cursor_keeps_the_full_width() {
        let mut m = Moment::default().typing("abcd");
        m.caps.colors = crate::caps::Colors::None;
        m.caret = 4;
        assert_eq!(caret(&m, Rect::sized(7, 4)), (6, 1));
        assert!(draw(&State::default(), &m, 7, 4)[1].ends_with("abcd"));
    }

    #[test]
    fn the_composer_paints_its_own_caret_where_the_terminal_hides_its_cursor() {
        let state = State::default();
        let rect = Rect::sized(60, 6);
        for text in ["", "ffcc", "宽字符 mixed with 🙂"] {
            let mut moment = hidden_cursor(Moment::default().typing(text));
            for caret in (0..=text.len()).filter(|c| text.is_char_boundary(*c)) {
                moment.caret = caret;
                let lines = Input::render(&state, &Viewport::new(rect, &moment));
                let (x, y) = super::caret(&moment, rect);
                let line = &lines[y as usize];
                assert!(
                    cell_reversed(line, x as usize),
                    "no painted caret for {text:?}@{caret}: {line:?}"
                );
                assert!(
                    width::str_width(&line.plain()) <= rect.w as usize,
                    "{text:?}@{caret} drew past the field: {line:?}"
                );
            }
        }
    }

    #[test]
    fn the_painted_caret_covers_a_wide_grapheme_and_never_splits_it() {
        let state = State::default();
        let rect = Rect::sized(60, 6);
        let mut moment = hidden_cursor(Moment::default().typing("a宽🙂b"));

        for (caret, cells) in [("a".len(), 2), ("a宽".len(), 2)] {
            moment.caret = caret;
            let lines = Input::render(&state, &Viewport::new(rect, &moment));
            let (x, y) = super::caret(&moment, rect);
            let line = &lines[y as usize];
            assert_eq!(
                reversed_run_width(line, x as usize),
                cells,
                "the caret must cover the whole wide grapheme at byte {caret}: {line:?}"
            );
            assert_eq!(reversed_cells(line), cells, "{line:?}");
        }
    }

    #[test]
    fn moving_the_caret_leaves_no_reversed_cell_behind() {
        let state = State::default();
        let rect = Rect::sized(60, 4);
        let mut moment = hidden_cursor(Moment::default().typing("abc"));
        moment.caret = moment.input.len();
        let lines = Input::render(&state, &Viewport::new(rect, &moment));
        let old = super::caret(&moment, rect);
        let old_line = &lines[old.1 as usize];
        assert!(cell_reversed(old_line, old.0 as usize), "{old_line:?}");
        assert_eq!(reversed_cells(old_line), 1, "{old_line:?}");

        moment.caret = 0;
        let lines = Input::render(&state, &Viewport::new(rect, &moment));
        let new = super::caret(&moment, rect);
        let new_line = &lines[new.1 as usize];
        assert!(cell_reversed(new_line, new.0 as usize), "{new_line:?}");
        assert!(
            !cell_reversed(new_line, old.0 as usize),
            "the old caret cell stayed painted: {new_line:?}"
        );
        assert_eq!(reversed_cells(new_line), 1, "{new_line:?}");
    }

    #[test]
    fn a_caret_after_a_full_row_moves_to_the_next_row_with_its_own_cell() {
        let state = State::default();
        let rect = Rect::sized(20, 4); // body width 18
        let mut moment = hidden_cursor(Moment::default().typing("x".repeat(18)));
        moment.caret = moment.input.len();
        let lines = Input::render(&state, &Viewport::new(rect, &moment));
        let (x, y) = super::caret(&moment, rect);
        assert_eq!((x, y), (2, 2), "the caret wraps onto the next text row");
        let line = &lines[y as usize];
        assert!(cell_reversed(line, x as usize), "{line:?}");
        assert!(
            width::str_width(&line.plain()) <= rect.w as usize,
            "{line:?}"
        );
    }

    #[test]
    fn empty_composer_shows_a_placeholder_until_there_is_a_suggestion_or_input() {
        let state = State::default();
        let mut moment = Moment::default();
        let placeholder = t(Msg::ComposerPlaceholder);
        let rect = Rect::sized(60, 3);
        let (x, y) = caret(&moment, rect);
        let rows = draw(&state, &moment, rect.w, rect.h);
        let row = &rows[y as usize];
        let through_caret = width::take_width(row, x as usize + 1);
        assert_eq!(width::str_width(&through_caret), x as usize + 1);
        assert!(through_caret.ends_with(' '), "cursor cell in {row:?}");
        assert!(row[through_caret.len()..].starts_with(placeholder.as_ref()));
        assert!(moment.input.is_empty() && moment.suggestion.is_none());

        moment.suggestion = Some("Review this change".into());
        let row = &draw(&state, &moment, 60, 3)[1];
        assert!(row.contains("Review this change"));
        assert!(!row.contains(placeholder.as_ref()));

        moment.input = "My draft".into();
        let row = &draw(&state, &moment, 60, 3)[1];
        assert!(row.contains("My draft"));
        assert!(!row.contains(placeholder.as_ref()));
    }

    #[test]
    fn a_shell_draft_uses_the_bang_as_its_only_prompt() {
        let mut moment = Moment {
            input: "!echo".into(),
            caret: 5,
            ..Moment::default()
        };
        let rect = Rect::sized(7, 3);
        let state = State::default();
        assert_eq!(draw(&state, &moment, rect.w, rect.h)[1].trim_end(), "!echo");
        assert_eq!(caret(&moment, rect), (5, 1));
        assert_eq!(offset_at_cell(&moment, rect, 1, 1), Some(1));
        let selection = crate::moment::Selection {
            anchor: (0, 1),
            head: (1, 1),
        };
        assert_eq!(selection_range(&moment, rect, selection), Some(0..2));

        moment.input = "echo".into();
        moment.caret = 4;
        assert!(draw(&state, &moment, rect.w, rect.h)[1].starts_with(moment.caps.g(Glyph::Prompt)));
        assert_eq!(caret(&moment, rect), (6, 1));
    }

    /// A search counts over what it matched: "搜索 'cargo' 2/3" is the second of
    /// three matches. It used to be counted over the whole history — "1/99"
    /// whatever was typed — which said nothing about how many lines had the
    /// word in them. Just opened, nothing is typed and nothing counted.
    #[test]
    fn a_search_counts_its_matches_not_the_history() {
        let mut m = Moment {
            history: std::sync::Arc::new(
                (0..99)
                    .map(|i| {
                        if i % 30 == 0 {
                            format!("cargo {i}")
                        } else {
                            format!("x {i}")
                        }
                    })
                    .collect(),
            ),
            ..Moment::default()
        };
        crate::search::begin(&mut m);
        assert_eq!(
            history_caption(&m).as_deref(),
            Some("搜索历史 · 输入关键字")
        );
        for c in "cargo".chars() {
            crate::search::key(
                &mut m,
                crate::surface::KeyPress::plain(crate::surface::Key::Char(c)),
            );
        }
        assert_eq!(history_caption(&m).as_deref(), Some("搜索 'cargo' 1/4"));
        crate::search::key(
            &mut m,
            crate::surface::KeyPress::plain(crate::surface::Key::Up),
        );
        assert_eq!(history_caption(&m).as_deref(), Some("搜索 'cargo' 2/4"));
    }

    /// The upper rule carries the history position on the left and the session's
    /// name on the right, the way the reference does it.
    ///
    /// Both were unanswerable from the screen before: the name appeared nowhere
    /// but the terminal's title bar, and browsing the history looked exactly like
    /// having typed the same words again. The history is counted from the newest
    /// and 1-based, because that is the direction a person arrows — the first
    /// press is 1.
    #[test]
    fn the_upper_rule_carries_the_history_on_the_left_and_the_name_on_the_right() {
        let mut m = Moment::default();
        assert_eq!(
            history_caption(&m),
            None,
            "nothing arrowed, no left caption"
        );

        // An AUTO-generated name (first-prompt guess) does NOT pin a pill to the
        // composer: the rule stays bare until the person names the session.
        m.title = Some("修解析器".into());
        m.title_user_set = false;
        let auto = draw(&State::default(), &m, 40, 3);
        assert!(
            !auto[0].contains("修解析器"),
            "an auto title must not show a name pill:\n{auto:?}"
        );

        // A name the PERSON gave (via /rename) rides the right shoulder.
        m.title_user_set = true;
        let named = draw(&State::default(), &m, 40, 3);
        assert!(
            named[0].contains("修解析器"),
            "a user-set name is on the rule:\n{named:?}"
        );

        m.history = std::sync::Arc::new(vec!["one".into(), "two".into(), "three".into()]);
        m.history_at = Some(2); // the first press back: the newest entry
        assert_eq!(history_caption(&m).as_deref(), Some("历史 1/3"));
        m.history_at = Some(0); // the oldest
        assert_eq!(history_caption(&m).as_deref(), Some("历史 3/3"));

        // Both reach the rule, and the history sits to the left of the name.
        let out = draw(&State::default(), &m, 40, 3);
        let left = out[0].find("3/3").expect("the history position");
        let right = out[0].find("修解析器").expect("the session name");
        assert!(
            left < right,
            "history on the left, name on the right:\n{out:?}"
        );

        // Too narrow for either shoulder: the boundary survives, the words go.
        let narrow = draw(&State::default(), &m, 12, 3);
        assert!(
            !narrow[0].contains("历史") && !narrow[0].contains("修"),
            "{narrow:?}"
        );
        assert_eq!(
            narrow[0].chars().count(),
            12,
            "still a full-width rule: {narrow:?}"
        );
    }

    /// A running goal needs one stable glanceable fact, not its condition and
    /// internal round counter repeated in the footer. It temporarily owns the
    /// tip row above the composer in accent colour; the rename pill remains
    /// visible on the input rule throughout.
    #[test]
    fn an_active_goal_is_above_the_composer_without_hiding_rename() {
        let mut m = Moment {
            title: Some("修解析器".into()),
            title_user_set: true,
            autonomy: Some(atomcode_host_api::Running {
                usage: None,
                recovering: false,
                waiting_for_quota: false,
                retry_in_secs: None,
                goal_stage: None,
                goal_detail: None,
                kind: "goal".into(),
                what: "分析当前项目死代码".into(),
                round: 0,
                of: Some(240),
                elapsed_secs: 14,
                paused: None,
            }),
            ..Moment::default()
        };
        let rendered = Input::render(&State::default(), &Viewport::new(Rect::sized(60, 3), &m));
        assert!(
            rendered[0].plain().contains("修解析器"),
            "rename remains on the input rule"
        );
        let tip = crate::modules::tip::Tip::render(
            &crate::modules::tip::State,
            &Viewport::new(Rect::sized(60, 1), &m),
        );
        let top = &tip[0];
        let plain = top.plain();
        assert!(plain.contains("Goal active"), "{plain:?}");
        assert!(!plain.contains("分析当前项目死代码"), "{plain:?}");
        assert!(!plain.contains("0/240"), "{plain:?}");
        assert!(
            !plain.contains("修解析器"),
            "the goal has its own row: {plain:?}"
        );
        let badge = top
            .spans
            .iter()
            .find(|span| span.text.contains("Goal active"))
            .expect("goal badge");
        assert_eq!(badge.style.fg, theme::fg(Role::Accent).fg, "{top:?}");

        m.autonomy = None;
        let after = draw(&State::default(), &m, 60, 3);
        assert!(after[0].contains("修解析器"), "{after:?}");
        assert!(!after[0].contains("/goal"), "{after:?}");
    }

    #[test]
    fn a_paused_goal_never_claims_to_be_active() {
        let m = Moment {
            autonomy: Some(atomcode_host_api::Running {
                usage: None,
                recovering: false,
                waiting_for_quota: false,
                retry_in_secs: None,
                goal_stage: None,
                goal_detail: None,
                kind: "goal".into(),
                what: "ship it".into(),
                round: 2,
                of: Some(12),
                elapsed_secs: 5,
                paused: Some("waiting".into()),
            }),
            ..Moment::default()
        };
        let rendered = crate::modules::tip::Tip::render(
            &crate::modules::tip::State,
            &Viewport::new(Rect::sized(40, 1), &m),
        );
        let top = &rendered[0];
        assert!(top.plain().contains("Goal paused"), "{top:?}");
        assert!(!top.plain().contains("active"), "{top:?}");
        let badge = top
            .spans
            .iter()
            .find(|span| span.text.contains("Goal paused"))
            .expect("paused badge");
        assert_eq!(badge.style.fg, theme::fg(Role::Warning).fg, "{top:?}");
    }

    /// The clipboard's offer is the tip row's, one row above this one — a rule
    /// that names a key beside the field reads as chrome about the box, and it
    /// cost the session's name its shoulder while it was up
    /// (`modules::tip` judges the offer itself).
    #[test]
    fn the_upper_rule_never_carries_the_clipboard_offer() {
        let mut m = Moment {
            clipboard_hint: true,
            ..Moment::default()
        };
        let out = draw(&State::default(), &m, 60, 3);
        assert!(!out[0].contains("剪贴板"), "{out:?}");

        // And the name it used to displace is on its shoulder while the offer is
        // up: the two no longer compete for one place.
        m.title = Some("修解析器".into());
        m.title_user_set = true;
        let named = draw(&State::default(), &m, 60, 3);
        assert!(named[0].contains("修解析器"), "{named:?}");
    }

    #[test]
    fn two_rules_enclose_the_composer_without_drawing_a_box() {
        // A rule above *and* below. With only the one above, the field ran into
        // the status line and nothing said where typing stopped. Two full-width
        // rules close it without corners or verticals — so nothing has to line
        // up, and the field can grow a row without the frame knowing.
        let out = draw(&State::default(), &Moment::default(), 40, 3);
        let caps = Caps::default();
        let rule = caps.g(Glyph::Horizontal).repeat(40);
        assert_eq!(out.first(), Some(&rule), "{out:?}");
        assert_eq!(out.last(), Some(&rule), "{out:?}");
        assert!(
            out[1].starts_with(caps.g(Glyph::Prompt)),
            "the prompt sits between them: {out:?}"
        );
        for corner in [Glyph::TopLeft, Glyph::BottomRight, Glyph::Vertical] {
            assert!(
                !out.iter().any(|l| l.contains(caps.g(corner))),
                "{corner:?} — two lines, not four: {out:?}"
            );
        }
    }

    #[test]
    fn a_turn_in_progress_shows_in_the_prompt_itself() {
        // The composer has no hint line any more — the status line below says
        // what is happening. What is left here is the prompt's own colour, so
        // it has to actually change.
        let idle = Moment::default();
        let vp_idle = Viewport::new(Rect::sized(40, 3), &idle);
        let working = Moment::default().working();
        let vp_busy = Viewport::new(Rect::sized(40, 3), &working);
        let colour = |vp: &Viewport<'_>| Input::render(&State::default(), vp)[1].spans[0].style.fg;
        assert_ne!(
            colour(&vp_idle),
            colour(&vp_busy),
            "a busy prompt must look different from an idle one"
        );
    }

    /// A leading `!` turns the box: the rules, the prompt and the `!` take the
    /// product's colour, the command after it keeps the default ink, and the
    /// line still reads exactly as typed. Without the `!`, none of it.
    #[test]
    fn a_leading_bang_turns_the_box_and_only_the_bang_is_coloured() {
        let draw_it =
            |m: &Moment| Input::render(&State::default(), &Viewport::new(Rect::sized(40, 3), m));
        let brand = theme::fg(Role::Brand).fg;

        let shell = Moment::default().typing("!git status");
        let out = draw_it(&shell);
        let row = &out[1];
        let plain: String = row.spans.iter().map(|s| s.text.as_str()).collect();
        assert!(plain.ends_with("!git status"), "reads as typed: {plain:?}");
        assert_eq!(row.spans[0].style.fg, brand, "the prompt: {row:?}");
        let bang = row
            .spans
            .iter()
            .find(|s| s.text == "!")
            .expect("the `!` on its own");
        assert_eq!(bang.style.fg, brand, "{row:?}");
        let command = row
            .spans
            .iter()
            .find(|s| s.text.contains("git status"))
            .expect("the command");
        assert_eq!(
            command.style.fg, None,
            "the command keeps the default ink: {row:?}"
        );
        for rule in [&out[0], &out[2]] {
            assert_eq!(rule.spans[0].style.fg, brand, "both rules: {rule:?}");
        }

        let plain_out = draw_it(&Moment::default().typing("git status"));
        assert_ne!(plain_out[1].spans[0].style.fg, brand, "{plain_out:?}");
        assert_ne!(plain_out[0].spans[0].style.fg, brand, "{plain_out:?}");
    }

    /// The typed text is the terminal's own foreground — full strength, not
    /// dimmed: what you are actively composing is not chrome.
    #[test]
    fn the_typed_text_is_the_default_ink() {
        let m = Moment::default().typing("hello");
        let row = &Input::render(&State::default(), &Viewport::new(Rect::sized(40, 3), &m))[1];
        // spans[0] is the prompt marker; the typed text follows it.
        let text = row
            .spans
            .iter()
            .find(|s| s.text.contains("hello"))
            .expect("the typed text is on the first body row");
        assert_eq!(
            text.style.fg, None,
            "the typed text uses the default ink: {row:?}"
        );
    }

    /// An attached image reads as one coloured chip: the whole `[Image #N]` is a
    /// single span in the theme accent, and the text around it keeps the default
    /// ink — the codex effect, and the visual half of "a marker is atomic".
    #[test]
    fn an_image_marker_is_a_coloured_chip() {
        let m = Moment::default().typing("[Image #1] hi");
        let row = &Input::render(&State::default(), &Viewport::new(Rect::sized(40, 3), &m))[1];
        let chip = row
            .spans
            .iter()
            .find(|s| s.text == "[Image #1]")
            .expect("the whole marker is one span");
        assert_eq!(
            chip.style.fg,
            theme::fg(Role::Accent).fg,
            "the marker is the theme accent, not default ink: {row:?}"
        );
        let after = row
            .spans
            .iter()
            .find(|s| s.text.contains("hi"))
            .expect("the trailing text is drawn");
        assert_eq!(after.style.fg, None, "ordinary text keeps the default ink");
    }

    #[test]
    fn a_long_line_wraps_instead_of_scrolling_out_of_sight() {
        let m = Moment::default().typing("x".repeat(50));
        let out = draw(&State::default(), &m, 20, 6);
        assert!(
            out.len() >= 4,
            "50 chars at body 18 needs 3 rows plus the rule: {out:?}"
        );
        assert!(out.iter().all(|l| width::str_width(l) <= 20));
    }

    #[test]
    fn every_row_is_within_the_width() {
        // Misaligned chrome is the most visible way a TUI looks broken, and the
        // arithmetic that produces it is easy to get wrong once and never
        // notice — CJK, a wide glyph, an off-by-one.
        for w in [8u16, 12, 20, 41, 60, 80] {
            let m = Moment::default().typing("宽字符 mixed with ascii");
            for line in draw(&State::default(), &m, w, 5) {
                assert!(width::str_width(&line) <= w as usize, "w={w}: {line:?}");
            }
        }
    }

    #[test]
    fn the_field_keeps_its_height_whether_or_not_a_menu_is_open() {
        // The menu is drawn over the layout, not inside this module, so opening
        // it must not change how tall the field asks to be — that request is
        // what used to push the conversation up when a slash was typed.
        let state = State::default();
        let m = Moment::default();
        assert!(matches!(Input::height(&state, &m, 40), Height::Hug(3)));
        assert!(matches!(Input::height(&state, &m, 40), Height::Hug(3)));
    }

    #[test]
    fn the_composer_grows_with_what_is_put_into_it() {
        // The gap bracketed paste opened: the text went into the buffer whole
        // and was sent whole, but the field asked for one row, so only the
        // first line of a pasted stack trace was ever drawn.
        let state = State::default();
        let one = Moment::default().typing("one line");
        assert!(matches!(Input::height(&state, &one, 40), Height::Hug(3)));

        let pasted = Moment::default().typing("line one\nline two\nline three");
        let Height::Hug(n) = Input::height(&state, &pasted, 40) else {
            panic!("the composer hugs its content");
        };
        assert_eq!(n as usize, RULES + 3, "the two rules plus three typed rows");

        let out = draw(&state, &pasted, 40, n);
        assert!(out[1].contains("line one"), "{out:?}");
        assert!(out[3].contains("line three"), "{out:?}");
    }

    #[test]
    fn a_paste_longer_than_the_cap_scrolls_instead_of_eating_the_screen() {
        let state = State::default();
        let long = (1..=30)
            .map(|n| format!("row {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let m = Moment::default().typing(long.clone());
        let Height::Hug(n) = Input::height(&state, &m, 40) else {
            panic!("hug");
        };
        assert_eq!(n as usize, RULES + MAX_ROWS, "capped, not unbounded");

        // The caret is at the end, so the tail is what is shown.
        let mut at_end = m.clone();
        at_end.caret = long.len();
        let out = draw(&state, &at_end, 40, n);
        assert!(out[out.len() - 2].contains("row 30"), "{out:?}");
        assert!(!out.iter().any(|l| l.contains("row 1 ")), "{out:?}");

        // And with the caret at the top, the head is.
        let mut at_start = m.clone();
        at_start.caret = 0;
        let out = draw(&state, &at_start, 40, n);
        assert!(out[1].contains("row 1"), "{out:?}");
    }

    #[test]
    fn the_floor_of_the_field_is_one_row_however_short_the_rect_is() {
        // The cap is pinned above (`capped, not unbounded`); the floor was not.
        // It is the half that a height at or below the two rules runs into: the
        // rules come off first, the subtraction saturates to zero, and a room of
        // zero rows is a composer with nowhere to type — worse than a cramped
        // one, because the caret has no cell to land on.
        for h in 0..=(RULES as u16 + 1) {
            assert_eq!(
                typed_room(h),
                1,
                "at height {h} the field got {} rows",
                typed_room(h)
            );
        }
        // One row past the rules is already two, so the floor is a floor and not
        // a thumb on the scale.
        assert_eq!(typed_room(RULES as u16 + 2), 2);
    }

    #[test]
    fn the_caret_lands_on_the_character_it_is_next_to_at_any_offset() {
        // The property the shared walk exists for, checked over every caret
        // position rather than the two that were tried by hand. `render` and
        // `caret` disagreeing is a cursor sitting on the wrong character —
        // which is what `cells / body` did the moment a newline could appear.
        let rect = Rect::new(0, 5, 24, 8);
        let body = body_width(24);
        for text in [
            "short",
            "a much longer line that has to wrap more than once at this width",
            "one\ntwo\nthree",
            "宽字符 mixed 中文 and ascii\nsecond line",
            "trailing newline\n",
            "",
        ] {
            for caret in 0..=text.len() {
                if !text.is_char_boundary(caret) {
                    continue;
                }
                let mut m = Moment::default().typing(text);
                m.caret = caret;
                let (rows, (row, col), _) = lay(text, caret, body);
                let (x, y) = super::caret(&m, rect);
                assert!(
                    col < body,
                    "{text:?}@{caret}: column {col} is outside the field"
                );
                assert!(
                    row < rows.len(),
                    "{text:?}@{caret}: row {row} of {}",
                    rows.len()
                );
                assert!(
                    x >= rect.x + PROMPT as u16 && x < rect.x + rect.w,
                    "{text:?}@{caret}: x={x} outside {rect:?}"
                );
                assert!(
                    y >= rect.y + RULE as u16 && y < rect.y + rect.h,
                    "{text:?}@{caret}: y={y} outside {rect:?}"
                );
            }
        }
    }

    #[test]
    fn a_click_puts_the_caret_where_it_landed() {
        let rect = Rect::new(0, 5, 30, 5); // two rules, three typed rows
        let m = Moment::default().typing("hello\nsecond line\nthird");
        let at = |x, y| offset_at_cell(&m, rect, x, y).expect("inside the field");

        // Row 0 of the text is one below the top rule; the prompt eats two
        // cells, so its first character is at x = 2.
        assert_eq!(at(2, 6), 0, "the very start");
        assert_eq!(&m.input[..at(5, 6)], "hel");
        assert_eq!(&m.input[..at(2, 7)], "hello\n", "the second row");
        // x=6 is column 4 inside the field (the prompt eats two), so four
        // characters of the second row.
        assert_eq!(&m.input[..at(6, 7)], "hello\nseco");

        // Forgiving at the edges: past the end of a line is the end of it, and
        // the rules are the nearest row. Dead zones inside a text field are
        // worse than a caret that lands one cell off.
        assert_eq!(at(29, 6), 5, "past the end of `hello`");
        assert_eq!(at(2, 5), 0, "the top rule");
        assert_eq!(at(2, 9), m.input.len() - "third".len(), "the bottom rule");
        assert_eq!(offset_at_cell(&m, rect, 2, 20), None, "outside is outside");
    }

    #[test]
    fn a_click_follows_the_window_when_the_field_has_scrolled() {
        // The row under the pointer is not the row of the text once the field
        // scrolls — clicking the top visible line has to mean *that* line.
        let rect = Rect::new(0, 0, 30, RULES as u16 + 2);
        let text: String = (1..=9).map(|n| format!("line {n}\n")).collect();
        let mut m = Moment::default().typing(text.clone());
        m.caret = text.len(); // at the end, so the tail is what is shown
        let hit = offset_at_cell(&m, rect, 2, 1).expect("inside");
        assert!(
            text[hit..].starts_with("line 9"),
            "clicked the top visible row and got {:?}",
            &text[hit..hit + 8.min(text.len() - hit)]
        );
    }

    #[test]
    fn a_composer_selection_is_a_half_open_text_range() {
        let rect = Rect::new(0, 5, 30, 3);
        let m = Moment::default().typing("ab中cd");
        let forward = crate::moment::Selection {
            anchor: (3, 6), // `b`
            head: (4, 6),   // first cell of `中`
        };
        let backward = crate::moment::Selection {
            anchor: forward.head,
            head: forward.anchor,
        };
        for selection in [forward, backward] {
            let range = selection_range(&m, rect, selection).expect("inside the composer");
            assert_eq!(&m.input[range], "b中");
        }
        for (anchor, head) in [((0, 6), (29, 6)), ((29, 6), (0, 6))] {
            let selection = crate::moment::Selection { anchor, head };
            let range = selection_range(&m, rect, selection).expect("prompt and text");
            assert_eq!(&m.input[range], "ab中cd");
            let clipped = selection_without_prompt(&m, rect, selection);
            assert!(clipped.anchor.0 >= PROMPT as u16);
            assert!(clipped.head.0 >= PROMPT as u16);
        }
        for head in [(100, 6), (100, 10), (0, 10)] {
            let clipped = selection_without_prompt(
                &m,
                rect,
                crate::moment::Selection {
                    anchor: (4, 6),
                    head,
                },
            );
            assert_eq!(clipped.head, (29, 6));
            let range = selection_range(&m, rect, clipped).expect("clamped to composer");
            assert_eq!(&m.input[range], "中cd");
        }
        let above = selection_without_prompt(
            &m,
            rect,
            crate::moment::Selection {
                anchor: (4, 6),
                head: (0, 0),
            },
        );
        assert_eq!(above.head, (2, 6));
        assert_eq!(&m.input[selection_range(&m, rect, above).unwrap()], "ab中");
        for selection in [
            crate::moment::Selection {
                anchor: (0, 9),
                head: (20, 9),
            },
            crate::moment::Selection {
                anchor: (0, 4),
                head: (20, 6),
            },
        ] {
            assert_eq!(
                selection_without_prompt(&m, rect, selection),
                selection,
                "selections starting outside the composer stay unrestricted"
            );
        }
        let second_cell = crate::moment::Selection {
            anchor: (4, 6),
            head: (5, 6),
        };
        let range = selection_range(&m, rect, second_cell).expect("wide character");
        assert_eq!(&m.input[range], "中");

        let multiline = Moment::default().typing("one\ntwo");
        let multiline_rect = Rect::new(0, 5, 30, 4);
        let line_padding = crate::moment::Selection {
            anchor: (2, 6),
            head: (20, 6),
        };
        let range = selection_range(&multiline, multiline_rect, line_padding).expect("first line");
        assert_eq!(
            &multiline.input[range], "one",
            "padding does not select newline"
        );

        let crossing = crate::moment::Selection {
            anchor: forward.anchor,
            head: (4, 4),
        };
        assert_eq!(selection_range(&m, rect, crossing), None);

        for decoration in [
            crate::moment::Selection {
                anchor: (0, 6),
                head: (1, 6),
            },
            crate::moment::Selection {
                anchor: (2, 5),
                head: (3, 5),
            },
        ] {
            assert_eq!(selection_range(&m, rect, decoration), None);
        }

        let narrow = Rect::new(0, 5, (PROMPT + 1) as u16, 4);
        let hidden = Moment::default().typing("中");
        let overwide = crate::moment::Selection {
            anchor: (PROMPT as u16, 6),
            head: (PROMPT as u16, 7),
        };
        assert_eq!(selection_range(&hidden, narrow, overwide), None);

        let marker = Moment::default().typing("a [Image #1] b");
        let inside_marker = crate::moment::Selection {
            anchor: (5, 6),
            head: (6, 6),
        };
        let range = selection_range(&marker, rect, inside_marker).expect("marker selection");
        assert_eq!(&marker.input[range], "[Image #1]");
    }

    /// A character wider than the whole field is not drawn but stays in the
    /// buffer. Counting only what was drawn put the caret inside it, and the next
    /// key to cut the draft there took the screen down.
    #[test]
    fn a_character_too_wide_to_draw_still_counts_in_the_offset() {
        // Two cells of prompt leave one for the text.
        for text in ["中a文b", "a中\n文b", "中文"] {
            for row in 0..4 {
                for col in 0..3 {
                    let at = offset_at(text, row, col, 3);
                    assert!(text.is_char_boundary(at), "{text:?} {row}:{col} gave {at}");
                }
            }
        }
        assert_eq!(offset_at("中a文b", 0, 1, 3), "中a".len());
        assert_eq!(offset_at("中a文b", 1, 1, 3), "中a文b".len());
    }

    #[test]
    fn moving_by_rows_is_the_exact_inverse_of_drawing_them() {
        // Down then up has to land where it started, or an arrow key is a
        // guess. Both directions go through the same walk that drew the rows,
        // which is the only reason this holds for wrapped and CJK text too.
        for text in [
            "one\ntwo\nthree",
            "a much longer line that wraps more than once at this width",
            "宽字符 中文 mixed\nsecond line here",
        ] {
            for caret in (0..=text.len()).filter(|c| text.is_char_boundary(*c)) {
                let (row, col, rows) = caret_row(text, caret, 24);
                if row + 1 >= rows {
                    continue;
                }
                let down = offset_at(text, row + 1, col, 24);
                let (r2, _, _) = caret_row(text, down, 24);
                assert_eq!(r2, row + 1, "{text:?}@{caret} did not move down a row");
                let back = offset_at(text, row, col, 24);
                assert_eq!(back, caret, "{text:?}@{caret}: down then up moved it");
            }
        }
    }

    #[test]
    fn the_edges_of_the_text_are_where_the_arrows_hand_over() {
        // The whole rule in one place: inside the text the arrows move, at its
        // edge they belong to the history instead.
        let one = "single line";
        let (row, _, rows) = caret_row(one, 3, 40);
        assert_eq!((row, rows), (0, 1), "one row is both edges at once");

        let three = "one\ntwo\nthree";
        assert_eq!(caret_row(three, 0, 40).0, 0, "top");
        assert_eq!(caret_row(three, 5, 40).0, 1, "middle: neither edge");
        let (row, _, rows) = caret_row(three, three.len(), 40);
        assert_eq!(row + 1, rows, "bottom");
    }

    #[test]
    fn wrapping_is_hard_so_a_column_means_the_same_thing_in_both_answers() {
        // Word wrapping is right for prose and wrong for a field being edited:
        // a word jumping to the next row moves every column after it, and the
        // caret would follow the arithmetic rather than the character.
        let (rows, _, _) = lay("aaa bbb ccc", 0, 4);
        assert_eq!(rows, vec!["aaa ", "bbb ", "ccc"], "broken at the edge");
        // Two cells each, so a three-cell field holds one per row — a wide
        // character is never halved to fill the gap.
        let (rows, at, _) = lay("中文中文", 0, 3);
        assert_eq!(rows, vec!["中", "文", "中", "文"], "never mid-character");
        assert_eq!(at, (0, 0));
    }

    /// A password `sudo` asks for is asked **on the line**, the way
    /// `atomcode-tuix` asks it: the program's own words, then one mask glyph per
    /// character, in the field — not in a box of its own.
    ///
    /// And the draft is still there underneath. A person mid-sentence when a
    /// tool call hits a `sudo` gets their sentence back; a field that had thrown
    /// it away to borrow the line would be the worse bug of the two.
    #[test]
    fn a_password_is_asked_on_the_line_and_the_draft_waits_under_it() {
        let caps = Caps::default();
        let m = Moment::default()
            .typing("把这个改好")
            .asking_password("[sudo] password for lichao:", 6);
        let out = draw(&State::default(), &m, 60, 4);

        let field = &out[1];
        assert!(
            field.starts_with(&format!(
                "{} [sudo] password for lichao: ",
                caps.g(Glyph::Prompt)
            )),
            "the asking program's own words, on the line: {field:?}"
        );
        assert_eq!(
            field.matches(caps.g(Glyph::Bullet)).count(),
            6,
            "one mask glyph per character typed: {field:?}"
        );
        assert!(
            !out.iter().any(|row| row.contains("把这个改好")),
            "the draft is not on the line while the password is: {out:?}"
        );
        // …and is untouched in the buffer, to come back when the prompt closes.
        assert_eq!(m.input, "把这个改好");

        // The rule says what the keys do now — the two ways out, which the
        // program's own prompt says nothing about.
        assert!(
            out[0].contains("enter 送出") && out[0].contains("esc 不给"),
            "the way out rides the rule: {out:?}"
        );
        // And says what the field is: the line alone is the asking program's
        // words on the composer, which was read as a prompt that had escaped
        // into the input box rather than somewhere to type a password.
        assert!(out[0].contains("密码"), "the rule names the field: {out:?}");

        // The caret sits after the last mask glyph, which is the only place
        // there is to type. `PROMPT` cells for the `❯ `, one row for the rule.
        let rect = Rect::new(0, 7, 60, 4);
        let cells = width::str_width(&format!("[sudo] password for lichao: {}", "•".repeat(6)));
        assert_eq!(caret(&m, rect), ((PROMPT + cells) as u16, 8));
        // And a click cannot put it anywhere else: there is nothing in a mask
        // to put a caret into.
        assert_eq!(offset_at_cell(&m, rect, 5, 8), None);
    }

    /// The composer keeps its own words when nothing is being asked — the other
    /// half of the judgement above, so a field that showed the prompt always
    /// (or never) fails one of them.
    #[test]
    fn with_no_password_being_asked_the_line_is_the_draft() {
        let m = Moment::default().typing("把这个改好");
        let out = draw(&State::default(), &m, 60, 4);
        assert!(out[1].contains("把这个改好"), "{out:?}");
        assert!(!out[0].contains("esc 不给"), "{out:?}");
    }

    #[test]
    fn the_caret_follows_the_same_wrapping_the_text_used() {
        // Four rows: two rules and two of typed text, which is what 20 cells
        // need at this width.
        let rect = Rect::new(0, 10, 20, 4);
        let m = Moment::default().typing("x".repeat(20));
        let (x, y) = caret(&m, rect);
        // width 20 − 2 prompt = 18 body cells, so 20 typed cells wrap to row 2
        // column 3: x = 0 + 2 prompt + 2, y = 10 + 1 rule + 1 row.
        assert_eq!((x, y), (4, 12));

        // And in a field too short for both, the caret's row is the one shown.
        let (_, y) = caret(&m, Rect::new(0, 10, 20, 3));
        assert_eq!(y, 11, "scrolled to the caret, still inside the rules");
    }
}
