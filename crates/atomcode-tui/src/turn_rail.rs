//! One tick per prompt, down the right edge of the conversation: a press jumps
//! to that prompt, and the pointer resting on a tick previews the turn.
//!
//! The conversation gives up a fixed gutter for it ([`GUTTER`]), so the resting
//! ticks never touch the text. What the pointer raises — the longer ticks and
//! the preview — is drawn over the conversation and goes away with the pointer.
//!
//! Ticks are box-drawing dashes, which join into one line where `-` leaves gaps.
//! A terminal that cannot draw them gets ASCII from the same downgrade as every
//! other rule on the screen.
use crate::block::{BlockId, Slot};
use crate::caps::{Caps, Glyph};
use crate::frame::{Line, Rect, Span};
use crate::host::Presentation;
use crate::moment::{Moment, ScrollbarMode};
use crate::theme::{bg, fg, Role};

/// Columns the conversation gives up: a blank one, then the ticks.
const GUTTER: u16 = REST + 1;
/// A tick nobody points at.
const REST: u16 = 2;
/// Narrower than this, the columns are worth more to the text.
const MIN_WIDTH: u16 = 60;
/// How far the tick under the pointer reaches.
const REACH: u16 = 6;
/// A long session shows a stretch of its prompts, not a full column of them:
/// half the rows, within these bounds.
const TICKS: std::ops::RangeInclusive<usize> = 8..=20;
const PREVIEW_WIDTH: u16 = 60;
const REPLY_ROWS: usize = 3;
/// A pointer that leaves the window through its right edge is never reported
/// as gone, so a preview nobody moves over puts itself away.
pub(crate) const PREVIEW_FOR: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether the conversation keeps the gutter free.
///
/// Decided by the setting, the mouse and the width, and not by how many prompts
/// there are: a gutter that appeared with the second prompt would rewrap
/// everything already on screen. The scrollbar uses the same edge, so a person
/// who asked for one keeps it instead.
fn reserved(width: u16, moment: &Moment) -> bool {
    moment.turn_rail
        && moment.pointer_owned
        && moment.scrollbar_mode == ScrollbarMode::Hidden
        && width >= MIN_WIDTH
}

/// The conversation's own columns inside the stream region.
pub(crate) fn content_rect(rect: Rect, moment: &Moment) -> Rect {
    if reserved(rect.w, moment) {
        Rect {
            w: rect.w - GUTTER,
            ..rect
        }
    } else {
        crate::scrollbar::content_rect(rect)
    }
}

/// Where the ticks may go, when they are to be drawn at all.
///
/// A terminal can accept mouse mode and still never send an event. Until one
/// has arrived the ticks would be marks that do nothing, so they wait for it.
pub(crate) fn track(region: Rect, rows: Rect, moment: &Moment) -> Option<Rect> {
    (reserved(region.w, moment) && moment.pointer_seen && rows.h > 0)
        .then(|| Rect::new(region.right() - 1, rows.y, 1, rows.h))
}

/// The prompts that are on screen somewhere, oldest first, as slot indexes.
pub(crate) fn prompts(slots: &[Slot], pres: &Presentation) -> Vec<usize> {
    if pres.is_hidden("user") {
        return Vec::new();
    }
    (0..slots.len())
        .filter(|i| {
            let block = slots[*i].block();
            block.kind() == "user" && !pres.is_rewound(block.at.turn)
        })
        .collect()
}

/// The rail as it was painted, which is what the pointer is answered from.
#[derive(Clone, Debug)]
pub(crate) struct Rail {
    track: Rect,
    /// First row below the conversation. Panels are drawn there, so a tick
    /// keeps to the edge however close the pointer is.
    floor: u16,
    /// Screen row of the first tick; the rest follow one per row.
    top: u16,
    ticks: Vec<BlockId>,
    current: usize,
    hovered: Option<usize>,
    /// Whether there are prompts before the first tick, and after the last.
    more: (bool, bool),
}

impl Rail {
    /// `prompts` are all of them, `current` the one being read. More prompts
    /// than ticks show the stretch around the current one: two sharing a row
    /// could not be pressed apart.
    pub(crate) fn new(
        track: Rect,
        floor: u16,
        prompts: &[BlockId],
        current: usize,
        pointer: Option<(u16, u16)>,
    ) -> Option<Self> {
        if prompts.len() < 2 || track.h == 0 {
            return None;
        }
        let rows = track.h as usize;
        let shown = (rows / 2)
            .clamp(*TICKS.start(), *TICKS.end())
            .min(rows)
            .min(prompts.len());
        let from = current.saturating_sub(shown / 2).min(prompts.len() - shown);
        let mut rail = Self {
            track,
            floor,
            top: track.y + (track.h - shown as u16) / 2,
            ticks: prompts[from..from + shown].to_vec(),
            current: current - from,
            hovered: None,
            more: (from > 0, from + shown < prompts.len()),
        };
        rail.hovered = pointer.and_then(|(x, y)| {
            let i = rail.row_of(y)?;
            rail.reaches(x, rail.width(i, Some(i))).then_some(i)
        });
        Some(rail)
    }

    fn row_of(&self, y: u16) -> Option<usize> {
        let at = y.checked_sub(self.top)? as usize;
        (at < self.ticks.len()).then_some(at)
    }

    /// How many cells tick `i` takes with the pointer on `hovered`. Drawing and
    /// pressing both ask here, so text beside a short tick stays text.
    fn width(&self, i: usize, hovered: Option<usize>) -> u16 {
        // The end the session goes on past is cut short.
        let cut = (i == 0 && self.more.0) || (i + 1 == self.ticks.len() && self.more.1);
        let rest = if cut { 1 } else { REST };
        if self.top + i as u16 >= self.floor {
            return rest;
        }
        hovered.map_or(rest, |h| {
            (REACH as usize)
                .saturating_sub(h.abs_diff(i))
                .max(rest as usize) as u16
        })
    }

    /// Whether a column is on a tick this wide. The blank gutter column counts
    /// too: it is never text, and one cell is a small thing to hit.
    fn reaches(&self, x: u16, width: u16) -> bool {
        let right = self.track.right();
        (right.saturating_sub(width.max(GUTTER))..right).contains(&x)
    }

    /// The prompt whose tick is under the pointer.
    pub(crate) fn at(&self, x: u16, y: u16) -> Option<BlockId> {
        let i = self.row_of(y)?;
        self.reaches(x, self.width(i, self.hovered))
            .then(|| self.ticks[i])
    }

    pub(crate) fn hovered(&self) -> Option<(BlockId, u16)> {
        self.hovered.map(|i| (self.ticks[i], self.top + i as u16))
    }

    /// Every tick, one row each, right-aligned to the edge.
    pub(crate) fn rows(&self, caps: &Caps) -> Vec<(Rect, Line)> {
        self.ticks
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let len = self.width(i, self.hovered);
                let role = if self.hovered == Some(i) || i == self.current {
                    Role::Accent
                } else {
                    Role::Muted
                };
                // The pointed-at tick has the same colour, and a terminal may
                // have none, so the current one differs in shape. In ASCII both
                // dashes would come out the same.
                let mark = match (i == self.current, caps.unicode || caps.basic_glyphs) {
                    (false, _) => caps.g(Glyph::Horizontal),
                    (true, true) => "━",
                    (true, false) => "=",
                };
                (
                    Rect::new(self.track.right() - len, self.top + i as u16, len, 1),
                    Line::styled(mark.repeat(len as usize), fg(role)),
                )
            })
            .collect()
    }
}

/// The preview of a turn: its prompt and when it was sent, then how its last
/// reply opens.
///
/// Boxed in the accent. The ground alone does not set it apart: a prompt in the
/// conversation it covers is a bar of that same ground.
///
/// `area` is the conversation's own rows, so it never covers a panel below.
pub(crate) fn preview(
    slots: &[Slot],
    prompt: BlockId,
    y: u16,
    area: Rect,
    edge: u16,
    caps: &Caps,
) -> Option<(Rect, Vec<Line>)> {
    let right = edge.checked_sub(REACH + 1)?;
    let w = PREVIEW_WIDTH.min(right.checked_sub(area.x)?);
    if w < 24 || area.h < 3 {
        return None;
    }
    let at = slots.iter().rposition(|s| s.block().id == prompt)?;
    let inner = w as usize - 2;
    let title = slots[at].block().content.prompt_header(w - 2)?;
    let reply = slots[at + 1..]
        .iter()
        .map(Slot::block)
        .take_while(|b| b.kind() != "user")
        .filter(|b| b.kind() == "assistant")
        .last()
        .and_then(|b| b.content.growing_text())
        .map(|text| reply_rows(text, inner - 4))
        .unwrap_or_default();

    let ground = bg(Role::PanelBg);
    // Grey, like the resting ticks: the box only has to be told from the page, and
    // the accent is left to the prompt it is about. `Role::Border` is a hue.
    let edge = ground.under(fg(Role::Muted));
    let dash = caps.g(Glyph::Horizontal);
    let rule = |left, right| {
        let (left, right) = (caps.g(left), caps.g(right));
        Line::styled(format!("{left}{}{right}", dash.repeat(inner)), edge)
    };
    let boxed = |spans: Vec<Span>| {
        let used: usize = spans.iter().map(Span::width).sum();
        let mut row = vec![Span::styled(caps.g(Glyph::Vertical), edge)];
        row.extend(spans);
        row.push(Span::styled(" ".repeat(inner.saturating_sub(used)), ground));
        row.push(Span::styled(caps.g(Glyph::Vertical), edge));
        Line::from_spans(row)
    };
    // The time sits on the border, where it takes nothing from the text. The
    // date joins it for a prompt from another day.
    let top = match crate::content::clock_of_with_date(slots[at].block().content.said_at()) {
        Some(when) => {
            let when = format!(" {when} ");
            let lead = inner.saturating_sub(crate::width::str_width(&when) + 1);
            Line::from_spans(vec![
                Span::styled(
                    format!("{}{}", caps.g(Glyph::TopLeft), dash.repeat(lead)),
                    edge,
                ),
                Span::styled(when, ground.under(fg(Role::PanelFg))),
                Span::styled(format!("{dash}{}", caps.g(Glyph::TopRight)), edge),
            ])
        }
        None => rule(Glyph::TopLeft, Glyph::TopRight),
    };
    let mut lines = vec![top];
    lines.push(boxed(
        title
            .spans
            .into_iter()
            .map(|s| Span::styled(s.text, s.style.bold()))
            .collect(),
    ));
    let text = ground.under(fg(Role::PanelFg));
    for row in reply.into_iter().take(area.h as usize - 3) {
        lines.push(boxed(vec![Span::styled(format!("  {row}"), text)]));
    }
    lines.push(rule(Glyph::BottomLeft, Glyph::BottomRight));
    let h = lines.len() as u16;
    let y = y.saturating_sub(1).clamp(area.y, area.bottom() - h);
    Some((Rect::new(right - w, y, w, h), lines))
}

/// The first rows of a reply as plain text. Only its opening is looked at, so
/// a long answer costs no more than a short one.
fn reply_rows(text: &str, width: usize) -> Vec<String> {
    let head: String = text.chars().take(2048).collect();
    let cut = head.len() < text.len();
    let clean = crate::text::for_buffer(&head);
    let mut rows = clean
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("```") && l.chars().any(char::is_alphanumeric))
        .map(|l| {
            l.trim_start_matches('#')
                .trim_start()
                .replace("**", "")
                .replace('`', "")
        });
    let mut out: Vec<String> = rows.by_ref().take(REPLY_ROWS).collect();
    let more = cut || rows.next().is_some();
    let last = out.len().saturating_sub(1);
    for (i, row) in out.iter_mut().enumerate() {
        if crate::width::str_width(row) > width || (more && i == last) {
            *row = format!(
                "{}...",
                crate::width::take_width(row, width.saturating_sub(3))
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: u64) -> Vec<BlockId> {
        (0..n).map(BlockId).collect()
    }

    #[test]
    fn a_long_session_shows_the_stretch_around_the_current_prompt() {
        let track = Rect::new(79, 0, 1, 60);
        let ends = |r: &Rail| {
            let rows = r.rows(&crate::caps::Caps::default());
            (rows[0].0.w, rows[rows.len() - 1].0.w)
        };
        for (current, first, cut) in [(500, 490, (1, 1)), (0, 0, (2, 1)), (999, 980, (1, 2))] {
            let rail = Rail::new(track, 60, &ids(1000), current, None).unwrap();
            assert_eq!(rail.ticks.len(), 20, "however tall the screen");
            assert_eq!(rail.ticks[rail.current], BlockId(current as u64));
            assert_eq!(rail.at(79, 20), Some(BlockId(first)), "centred");
            assert_eq!(ends(&rail), cut, "a short end says there is more");
        }
        let small = |h| Rail::new(Rect::new(79, 0, 1, h), h, &ids(1000), 0, None).unwrap();
        assert_eq!(small(30).ticks.len(), 15, "half the rows");
        assert_eq!(small(5).ticks.len(), 5, "never more than there are");
        let all = Rail::new(track, 60, &ids(5), 0, None).unwrap();
        assert_eq!(ends(&all), (REST, REST));
        assert!(Rail::new(track, 60, &ids(1), 0, None).is_none());
    }

    #[test]
    fn ticks_grow_towards_the_pointer() {
        let caps = crate::caps::Caps::default();
        let rail = Rail::new(Rect::new(79, 0, 1, 8), 8, &ids(8), 0, Some((79, 4))).unwrap();
        let rows = rail.rows(&caps);
        let widths: Vec<u16> = rows.iter().map(|(r, _)| r.w).collect();
        assert_eq!(widths, [2, 3, 4, 5, 6, 5, 4, 3]);
        for (rect, line) in &rows {
            assert_eq!(rect.right(), 80);
            assert_eq!(line.width(), rect.w as usize);
        }
        // Every cell left of the gutter is a target exactly when it is drawn on.
        for (rect, _) in &rows {
            for x in 70..77 {
                assert_eq!(rail.at(x, rect.y).is_some(), rect.contains(x, rect.y));
            }
        }
        // A tick beside a panel stays at the edge, drawn and pressed.
        let low = Rail::new(Rect::new(79, 0, 1, 8), 4, &ids(8), 0, Some((79, 4))).unwrap();
        assert_eq!(low.rows(&caps)[4].0.w, REST);
        assert!(low.at(76, 4).is_none());
        let idle = Rail::new(Rect::new(79, 0, 1, 8), 8, &ids(8), 0, None).unwrap();
        assert!(idle.at(76, 4).is_none());
        assert!(idle.at(77, 4).is_some());
        // The current tick differs in shape, also once it is downgraded.
        let ascii = crate::caps::Caps {
            unicode: false,
            basic_glyphs: false,
            ..caps
        };
        let marks: Vec<String> = idle.rows(&ascii)[..2]
            .iter()
            .map(|(_, l)| crate::caps::downgrade(&l.plain(), false).into_owned())
            .collect();
        assert_eq!(marks, ["==", "--"]);
    }

    #[test]
    fn a_reply_is_previewed_as_text_and_says_when_there_is_more() {
        let rows = reply_rows("# Done\n\n**v1** is `out`\n```sh\n- a\n- b\n", 40);
        assert_eq!(rows, ["Done", "v1 is out", "- a..."]);
        assert_eq!(reply_rows("short", 40), ["short"]);
        assert!(crate::width::str_width(&reply_rows(&"发布".repeat(50), 20)[0]) <= 20);
    }
}
