//! One tick per prompt, down the right edge of the conversation: a press jumps
//! to that prompt, and the pointer resting on a tick previews the turn.
//!
//! The conversation gives up a fixed gutter for it ([`GUTTER`]), so the resting
//! ticks never touch the text. What the pointer raises — the longer ticks and
//! the preview — is drawn over the conversation and goes away with the pointer.
//!
//! Ticks are ASCII on purpose. A box-drawing dash is missing from some Windows
//! console fonts and takes two cells in some CJK terminals, and this column is
//! the last one on the screen.
use crate::block::{BlockId, Slot};
use crate::frame::{Line, Rect, Span};
use crate::host::Presentation;
use crate::moment::{Moment, ScrollbarMode};
use crate::theme::{bg, fg, Role};

/// Columns the conversation gives up: a blank one, then the ticks.
const GUTTER: u16 = 2;
/// Narrower than this, the columns are worth more to the text.
const MIN_WIDTH: u16 = 60;
/// How far the tick under the pointer reaches.
const REACH: u16 = 4;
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
}

impl Rail {
    /// `prompts` are all of them, `current` the one being read. More prompts
    /// than rows show the stretch around the current one: two sharing a row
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
        let shown = prompts.len().min(track.h as usize);
        let from = current.saturating_sub(shown / 2).min(prompts.len() - shown);
        let mut rail = Self {
            track,
            floor,
            top: track.y + (track.h - shown as u16) / 2,
            ticks: prompts[from..from + shown].to_vec(),
            current: current - from,
            hovered: None,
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
        if self.top + i as u16 >= self.floor {
            return 1;
        }
        hovered.map_or(1, |h| {
            (REACH as usize).saturating_sub(h.abs_diff(i)).max(1) as u16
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
    pub(crate) fn rows(&self, caps: &crate::caps::Caps) -> Vec<(Rect, Line)> {
        let plain = caps.colors == crate::caps::Colors::None;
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
                // Without colour the current one has to differ in shape.
                let mark = if plain && i == self.current { "=" } else { "-" };
                (
                    Rect::new(self.track.right() - len, self.top + i as u16, len, 1),
                    Line::styled(mark.repeat(len as usize), fg(role)),
                )
            })
            .collect()
    }
}

/// The preview of a turn: its prompt, then how its last reply opens.
///
/// `area` is the conversation's own rows, so it never covers a panel below.
pub(crate) fn preview(
    slots: &[Slot],
    prompt: BlockId,
    y: u16,
    area: Rect,
    edge: u16,
) -> Option<(Rect, Vec<Line>)> {
    let right = edge.checked_sub(REACH + 1)?;
    let w = PREVIEW_WIDTH.min(right.checked_sub(area.x)?);
    if w < 24 || area.h < 2 {
        return None;
    }
    let at = slots.iter().rposition(|s| s.block().id == prompt)?;
    let title = slots[at].block().content.prompt_header(w)?;
    let reply = slots[at + 1..]
        .iter()
        .map(Slot::block)
        .take_while(|b| b.kind() != "user")
        .filter(|b| b.kind() == "assistant")
        .last()
        .and_then(|b| b.content.growing_text())
        .map(|text| reply_rows(text, w as usize - 4))
        .unwrap_or_default();

    let ground = bg(Role::PanelBg).under(fg(Role::Muted));
    let mut lines = vec![title];
    for row in reply {
        let pad = (w as usize).saturating_sub(crate::width::str_width(&row) + 2);
        lines.push(Line::from_spans(vec![Span::styled(
            format!("  {row}{}", " ".repeat(pad)),
            ground,
        )]));
    }
    lines.truncate(area.h as usize);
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
    fn more_prompts_than_rows_show_the_stretch_around_the_current_one() {
        let track = Rect::new(79, 0, 1, 10);
        let rail = Rail::new(track, 10, &ids(100), 50, None).unwrap();
        assert_eq!(rail.ticks.len(), 10);
        assert_eq!(rail.ticks[rail.current], BlockId(50));
        for (current, first) in [(0, 0), (99, 90)] {
            let rail = Rail::new(track, 10, &ids(100), current, None).unwrap();
            assert_eq!(rail.at(79, 0), Some(BlockId(first)));
            assert_eq!(rail.ticks[rail.current], BlockId(current as u64));
        }
        assert!(Rail::new(track, 10, &ids(1), 0, None).is_none());
    }

    #[test]
    fn ticks_are_ascii_and_grow_towards_the_pointer() {
        let rail = Rail::new(Rect::new(79, 0, 1, 9), 9, &ids(9), 0, Some((79, 4))).unwrap();
        let rows = rail.rows(&crate::caps::Caps::default());
        let widths: Vec<u16> = rows.iter().map(|(r, _)| r.w).collect();
        assert_eq!(widths, [1, 1, 2, 3, 4, 3, 2, 1, 1]);
        for (rect, line) in &rows {
            assert_eq!(rect.right(), 80);
            assert!(line.plain().is_ascii());
            assert_eq!(line.width(), rect.w as usize);
        }
        // Every cell left of the gutter is a target exactly when it is drawn on.
        for (rect, _) in &rows {
            for x in 70..78 {
                assert_eq!(rail.at(x, rect.y).is_some(), rect.contains(x, rect.y));
            }
        }
        // A tick beside a panel stays at the edge, drawn and pressed.
        let low = Rail::new(Rect::new(79, 0, 1, 9), 4, &ids(9), 0, Some((79, 4))).unwrap();
        assert_eq!(low.rows(&crate::caps::Caps::default())[4].0.w, 1);
        assert!(low.at(77, 4).is_none());
        let idle = Rail::new(Rect::new(79, 0, 1, 9), 9, &ids(9), 0, None).unwrap();
        assert!(idle.at(76, 4).is_none());
        assert!(idle.at(78, 4).is_some());
    }

    #[test]
    fn a_reply_is_previewed_as_text_and_says_when_there_is_more() {
        let rows = reply_rows("# Done\n\n**v1** is `out`\n```sh\n- a\n- b\n", 40);
        assert_eq!(rows, ["Done", "v1 is out", "- a..."]);
        assert_eq!(reply_rows("short", 40), ["short"]);
        assert!(crate::width::str_width(&reply_rows(&"发布".repeat(50), 20)[0]) <= 20);
    }
}
