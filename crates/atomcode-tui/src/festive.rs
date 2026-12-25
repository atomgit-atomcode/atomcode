//! The holiday decoration: fireworks at New Year, lanterns at Spring Festival.
//!
//! Four rows, on the welcome block and at the head of the settings panel's
//! Status, Usage and Stats pages, on the dates in [`WINDOWS`] and nowhere else.
//! It is ornament, so it always gives way: no room means only the greeting, or
//! nothing, and `[ui] festive = false` turns it off.
//!
//! What the terminal cannot draw is drawn plainer, never left as boxes:
//!
//! * no decorative Unicode, or no colour: the fireworks are `\|/` instead of
//!   braille, in three rows;
//! * only the basic glyphs (`Caps::basic_glyphs`): the same fireworks, and the
//!   lanterns drawn without `▀`, which those fonts lack;
//! * no block characters, colour or cell background: a lantern is its character
//!   on a red patch, or in brackets, hanging from a rule. A patch is a painted
//!   space, the tassel two quotes, and the rule comes from
//!   [`crate::caps::Glyph`];
//! * a language whose machine may have no Chinese font: the lantern is blank
//!   (`Msg::FestiveLantern`).
//!
//! Pure in its arguments, like everything that draws: the date and the time
//! since it came up are handed in.

use crate::frame::{Color, Line, Span, Style};
use crate::i18n::{t, Msg};
use crate::theme::{self, Role};
use crate::width;

/// Named in the `ui` row's `festive`, and by `--festive`, as `newyear` and
/// `spring`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Season {
    /// 元旦: fireworks.
    NewYear,
    /// 春节: lanterns.
    Spring,
}

/// `(year, month, day)`, first and last day both included.
type Day = (i32, u32, u32);

/// When each decoration is up, by the calendar on the person's own machine. The
/// greetings name the year, so a row for another year needs new words too. The
/// browser keeps the same dates in `webui/src/lib/festive.ts`.
const WINDOWS: [(Season, Day, Day); 2] = [
    (Season::NewYear, (2027, 1, 1), (2027, 1, 10)),
    (Season::Spring, (2027, 2, 1), (2027, 2, 21)),
];

fn season_on(day: Day) -> Option<Season> {
    WINDOWS
        .iter()
        .find(|(_, from, to)| (*from..=*to).contains(&day))
        .map(|(season, ..)| *season)
}

/// The decoration in force at `unix_ms`, in local time.
pub fn season_at(unix_ms: u64) -> Option<Season> {
    use chrono::{Datelike as _, TimeZone as _};
    let at = chrono::Local
        .timestamp_millis_opt(i64::try_from(unix_ms).ok()?)
        .single()?;
    season_on((at.year(), at.month(), at.day()))
}

/// A single pass. Settings play it once, the welcome allows a few repeats.
const PLAY_MS: u64 = 2_400;
const FRAME_MS: u64 = 100;

/// Until the next frame of an animation `elapsed` ms old; `None` once it is
/// over, so a page left open asks for no timer.
pub fn next_frame(elapsed: u64) -> Option<std::time::Duration> {
    (elapsed < PLAY_MS).then(|| std::time::Duration::from_millis(FRAME_MS))
}

// Keep the settled frame between passes. Only the lanterns need a dimming
// interval before the next pass. Never schedule a fourth pass or a final fade.
const WELCOME_ROUNDS: u64 = 3;
const DIM_MS: u64 = 1_000;
const CYCLE_MS: u64 = PLAY_MS + 1_000 + DIM_MS;
const WELCOME_END_MS: u64 = (WELCOME_ROUNDS - 1) * CYCLE_MS + PLAY_MS;

/// Drawing and wakeups use the same clock, so a late frame skips missed work.
pub fn welcome_frame(season: Season, elapsed: u64) -> (u64, Option<std::time::Duration>) {
    if elapsed >= WELCOME_END_MS {
        return (PLAY_MS, None);
    }
    let phase = elapsed % CYCLE_MS;
    if phase < PLAY_MS {
        return (phase, next_frame(phase));
    }
    let remaining = CYCLE_MS - phase;
    let dim = if season == Season::Spring { DIM_MS } else { 0 };
    if remaining > dim {
        return (
            PLAY_MS,
            Some(std::time::Duration::from_millis(remaining - dim)),
        );
    }
    // Reverse the stagger so the lanterns go dark one by one.
    (
        remaining * PLAY_MS / DIM_MS,
        Some(std::time::Duration::from_millis(FRAME_MS)),
    )
}

/// What the terminal can draw, as far as the decoration cares.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub unicode: bool,
    /// Without `unicode`: block characters still draw, all but `▀`
    /// ([`crate::caps::console_safe`]).
    pub basic_glyphs: bool,
    pub colors: crate::caps::Colors,
    pub cell_background: bool,
    /// What the lanterns hang from, as this terminal writes a rule.
    pub string: &'static str,
}

impl Look {
    /// Whether the four-row picture can be drawn, in colour: braille for a
    /// firework; for a lantern, block characters and two colours to a cell.
    fn full(&self, season: Season) -> bool {
        self.colors != crate::caps::Colors::None
            && match season {
                Season::NewYear => self.unicode,
                Season::Spring => (self.unicode || self.basic_glyphs) && self.cell_background,
            }
    }
}

impl From<&crate::caps::Caps> for Look {
    fn from(caps: &crate::caps::Caps) -> Self {
        Self {
            unicode: caps.unicode,
            basic_glyphs: caps.basic_glyphs,
            colors: caps.colors,
            cell_background: caps.cell_background,
            string: caps.g(crate::caps::Glyph::Horizontal),
        }
    }
}

impl From<&crate::block::ShapeCaps> for Look {
    fn from(caps: &crate::block::ShapeCaps) -> Self {
        Self {
            unicode: caps.unicode,
            basic_glyphs: caps.basic_glyphs,
            colors: caps.colors,
            cell_background: caps.cell_background,
            string: caps.g(crate::caps::Glyph::Horizontal),
        }
    }
}

/// How tall the picture is, and the plainer one ([`Look::full`]).
const ROWS: usize = 4;
const PLAIN_ROWS: usize = 3;
/// At most this many ornaments on each side of the greeting: the decoration
/// stays the same small thing on a wide screen.
const PER_SIDE: usize = 3;
/// Clear cells on each side of the greeting.
const AIR: usize = 3;

pub fn greeting(season: Season) -> String {
    match season {
        Season::NewYear => t(Msg::FestiveNewYear),
        Season::Spring => t(Msg::FestiveSpring),
    }
    .into_owned()
}

/// The decoration at `width` cells, `elapsed` ms after it came up (`None`: the
/// finished picture). The greeting alone where the picture does not
/// fit; nothing where the greeting does not fit either.
pub fn rows(season: Season, width: usize, look: Look, elapsed: Option<u64>) -> Vec<Line> {
    let words = greeting(season);
    let words_w = width::str_width(&words);
    if words_w > width {
        return Vec::new();
    }
    let full = look.full(season);
    // How wide one ornament is, and the gap to the next.
    let (cells, gap) = match (season, full) {
        (Season::NewYear, true) => (BURST_CELLS, 1),
        (Season::NewYear, false) => (PLAIN_BURST_CELLS, 1),
        (Season::Spring, true) => (LANTERN_CELLS, 3),
        (Season::Spring, false) => (PLAIN_LANTERN_CELLS, 3),
    };
    let side = |n: usize| n * (cells + gap) - gap;
    let fits = (1..=PER_SIDE)
        .rev()
        .find(|&n| 2 * (side(n) + AIR) + words_w <= width);
    let Some(n) = fits else {
        return vec![Line::styled(words, greeting_ink())];
    };

    let elapsed = elapsed.unwrap_or(PLAY_MS);
    let mut out = vec![Line::empty(); if full { ROWS } else { PLAIN_ROWS }];
    // Between ornaments there is sky, or the rule plain lanterns hang from.
    let between = |row: usize, cells: usize| match (row, season, full) {
        (0, Season::Spring, false) => rule(cells, look),
        _ => Span::raw(" ".repeat(cells)),
    };
    for i in 0..2 * n {
        for (at, row) in out.iter_mut().enumerate() {
            if i == n && at == 1 {
                row.push(Span::raw(" ".repeat(AIR)));
                row.push(Span::styled(words.clone(), greeting_ink()));
                row.push(Span::raw(" ".repeat(AIR)));
            } else if i == n {
                row.push(between(at, words_w + 2 * AIR));
            } else if i > 0 {
                row.push(between(at, gap));
            }
        }
        // Left to right, the last one with time to finish.
        let since = elapsed.checked_sub(i as u64 * (PLAY_MS - 900) / (2 * n) as u64);
        let lit = since.is_some_and(|ms| ms >= 200);
        let part = match (season, full) {
            (Season::NewYear, true) => burst(i, since),
            (Season::NewYear, false) => plain_burst(i, since),
            (Season::Spring, true) => lantern(lit, look.unicode),
            (Season::Spring, false) => plain_lantern(lit, look),
        };
        for (row, spans) in out.iter_mut().zip(part) {
            for span in spans {
                row.push(span);
            }
        }
    }
    out
}

/// The rule plain lanterns hang from.
fn rule(cells: usize, look: Look) -> Span {
    Span::styled(look.string.repeat(cells), ink(GOLD))
}

/// Gold, from the scheme: the one part that has to be readable on any ground.
fn greeting_ink() -> Style {
    theme::fg(Role::Warning).bold()
}

fn ink(index: u8) -> Style {
    Style::new().fg(Color::picture(index))
}

// The pictures' own colours, as 256-indices (`Color::Picture`). Middling ones,
// so they show on a dark ground and on a light one.
const GOLD: u8 = 178;
const RED: u8 = 160;
const RED_OUT: u8 = 52;
const GLOW: u8 = 220;
const GOLD_OUT: u8 = 94;
const SPARKS: [u8; 5] = [178, 39, 141, 203, 36];

const LANTERN_CELLS: usize = 6;

/// A lantern: a round red body between two gold rims, and the tassel. Two
/// pixels to a cell, one above the other, like the mascot. Without `▀`
/// (`upper`) the top rim is a `▄` with its colours swapped, and the bottom
/// corners, which would need the ground's own colour, are left open.
fn lantern(lit: bool, upper: bool) -> Vec<Vec<Span>> {
    let (red, word, gold) = if lit {
        (RED, GLOW, GOLD)
    } else {
        (RED_OUT, GOLD_OUT, GOLD_OUT)
    };
    let on_red = |fg: u8| ink(fg).bg(Color::picture(red));
    let rim = |half: &str, style: Style| Span::styled(half.repeat(LANTERN_CELLS - 2), style);
    let shoulder = |half: &'static str| Span::styled(half, ink(red));
    let (top, corner) = if upper {
        (rim("▀", on_red(gold)), shoulder("▀"))
    } else {
        (rim("▄", ink(red).bg(Color::picture(gold))), Span::raw(" "))
    };
    vec![
        vec![shoulder("▄"), top, shoulder("▄")],
        vec![Span::styled(
            format!("  {}  ", t(Msg::FestiveLantern)),
            on_red(word).bold(),
        )],
        vec![corner.clone(), rim("▄", on_red(gold)), corner],
        vec![
            Span::raw("  "),
            Span::styled("''", ink(gold)),
            Span::raw("  "),
        ],
    ]
}

const PLAIN_LANTERN_CELLS: usize = 4;

/// The same lantern where a cell cannot hold two pixels: the rule, the body, the
/// tassel.
fn plain_lantern(lit: bool, look: Look) -> Vec<Vec<Span>> {
    let (red, word, gold) = if lit {
        (RED, GLOW, GOLD)
    } else {
        (RED_OUT, GOLD_OUT, GOLD_OUT)
    };
    let on_it = t(Msg::FestiveLantern);
    let body = if look.cell_background && look.colors != crate::caps::Colors::None {
        Span::styled(
            format!(" {on_it} "),
            ink(word).bg(Color::picture(red)).bold(),
        )
    } else {
        Span::styled(format!("({on_it})"), ink(red).bold())
    };
    vec![
        vec![rule(PLAIN_LANTERN_CELLS, look)],
        vec![body],
        vec![
            Span::raw(" "),
            Span::styled("''", ink(gold)),
            Span::raw(" "),
        ],
    ]
}

const BURST_CELLS: usize = 8;
/// Braille: two dots across and four down in each cell.
const DOTS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

/// One firework, `since` ms after it was let off (`None`: not yet).
fn burst(which: usize, since: Option<u64>) -> Vec<Vec<Span>> {
    const RISE_MS: f32 = 300.0;
    const OPEN_MS: f32 = 500.0;
    const REACH: f32 = 7.6;
    let (cx, cy) = (BURST_CELLS as f32 - 0.5, (ROWS * 4) as f32 / 2.0 - 0.5);
    let mut mask = [[0u8; BURST_CELLS]; ROWS];
    let mut dot = |x: f32, y: f32| {
        let (x, y) = (x.round(), y.round());
        if x >= 0.0 && y >= 0.0 {
            let (x, y) = (x as usize, y as usize);
            if x < BURST_CELLS * 2 && y < ROWS * 4 {
                mask[y / 4][x / 2] |= DOTS[y % 4][x % 2];
            }
        }
    };
    if let Some(ms) = since.map(|ms| ms as f32) {
        if ms < RISE_MS {
            let bottom = (ROWS * 4 - 1) as f32;
            let y = bottom - (bottom - cy) * ms / RISE_MS;
            dot(cx, y);
            dot(cx, y + 1.0);
        } else {
            let left = 1.0 - ((ms - RISE_MS) / OPEN_MS).min(1.0);
            let reach = REACH * (1.0 - left * left * left);
            dot(cx, cy);
            for ray in 0..12 {
                let (sin, cos) = (ray as f32 * std::f32::consts::TAU / 12.0).sin_cos();
                let mut at = 1.6;
                while at <= reach {
                    dot(cx + cos * at, cy + sin * at);
                    at += 1.3;
                }
            }
        }
    }
    let core = SPARKS[which % SPARKS.len()];
    let tip = SPARKS[(which + 2) % SPARKS.len()];
    mask.iter()
        .map(|row| {
            row.iter()
                .enumerate()
                .map(|(cell, dots)| match *dots {
                    0 => Span::raw(" "),
                    dots => {
                        let outer = cell == 0 || cell + 1 == BURST_CELLS;
                        let glyph = char::from_u32(0x2800 + u32::from(dots)).unwrap_or(' ');
                        Span::styled(glyph.to_string(), ink(if outer { tip } else { core }))
                    }
                })
                .collect()
        })
        .collect()
}

const PLAIN_BURST_CELLS: usize = 7;

/// The same firework in characters every terminal has.
fn plain_burst(which: usize, since: Option<u64>) -> Vec<Vec<Span>> {
    let rows = match since {
        None => ["       ", "       ", "       "],
        Some(0..=299) => ["       ", "       ", "   .   "],
        Some(300..=549) => ["       ", "   *   ", "       "],
        Some(_) => ["  \\|/  ", " --*-- ", "  /|\\  "],
    };
    rows.iter()
        .map(|row| vec![Span::styled(*row, ink(SPARKS[which % SPARKS.len()]))])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: Look = Look {
        unicode: true,
        basic_glyphs: false,
        colors: crate::caps::Colors::True,
        cell_background: true,
        string: "-",
    };

    #[test]
    fn it_is_up_on_its_own_dates_and_no_others() {
        for (day, want) in [
            ((2026, 12, 31), None),
            ((2027, 1, 1), Some(Season::NewYear)),
            ((2027, 1, 10), Some(Season::NewYear)),
            ((2027, 1, 11), None),
            ((2027, 1, 31), None),
            ((2027, 2, 1), Some(Season::Spring)),
            ((2027, 2, 21), Some(Season::Spring)),
            ((2027, 2, 22), None),
            ((2028, 1, 1), None),
        ] {
            assert_eq!(season_on(day), want, "{day:?}");
        }
    }

    #[test]
    fn it_never_outgrows_its_width_or_four_rows() {
        let _locale = crate::i18n::test_lock();
        for season in [Season::NewYear, Season::Spring] {
            for width in 0..=200 {
                for elapsed in [None, Some(0), Some(700), Some(1_500)] {
                    let drawn = rows(season, width, FULL, elapsed);
                    assert!(drawn.len() <= ROWS);
                    assert!(drawn.iter().all(|row| row.width() <= width));
                    // Every row of the picture is one width, so nothing shears.
                    assert!(drawn.windows(2).all(|two| two[0].width() == two[1].width()));
                    // The animation moves inside its place, never the page.
                    assert_eq!(drawn.len(), rows(season, width, FULL, None).len());
                }
            }
            assert_eq!(rows(season, 80, FULL, None).len(), ROWS);
            assert!(
                rows(season, 200, FULL, None)[0].width() <= 80,
                "stays small"
            );
        }
    }

    /// Every weaker terminal gets the picture, in what it has: nothing on the
    /// screen but ASCII and the words of the language in force.
    #[test]
    fn a_weaker_terminal_gets_a_plainer_picture_and_no_boxes() {
        let _locale = crate::i18n::test_lock();
        for season in [Season::NewYear, Season::Spring] {
            let words = format!("{}{}", greeting(season), t(Msg::FestiveLantern));
            for colors in [crate::caps::Colors::None, crate::caps::Colors::Ansi16] {
                for cell_background in [true, false] {
                    let look = Look {
                        unicode: false,
                        basic_glyphs: false,
                        colors,
                        cell_background,
                        string: "-",
                    };
                    for elapsed in [None, Some(0), Some(400), Some(1_200)] {
                        let drawn = rows(season, 100, look, elapsed);
                        assert_eq!(drawn.len(), PLAIN_ROWS);
                        assert!(drawn.windows(2).all(|w| w[0].width() == w[1].width()));
                        for ch in drawn
                            .iter()
                            .flat_map(|row| row.plain().chars().collect::<Vec<_>>())
                        {
                            assert!(ch.is_ascii() || words.contains(ch), "{ch:?}");
                        }
                    }
                }
            }
        }
    }

    /// A font with only the basic glyphs (PuTTY, an unnamed SSH client, a classic
    /// Windows console) gets the round lantern, in characters it has.
    #[test]
    fn a_basic_font_gets_the_round_lantern_in_glyphs_it_has() {
        let _locale = crate::i18n::test_lock();
        let look = Look {
            unicode: false,
            basic_glyphs: true,
            ..FULL
        };
        let words = format!("{}{}", greeting(Season::Spring), t(Msg::FestiveLantern));
        for elapsed in [None, Some(0), Some(1_200)] {
            let drawn = rows(Season::Spring, 100, look, elapsed);
            assert_eq!(drawn.len(), ROWS);
            assert!(drawn.windows(2).all(|w| w[0].width() == w[1].width()));
            assert!(drawn[0].plain().contains('▄'));
            for ch in drawn
                .iter()
                .flat_map(|row| row.plain().chars().collect::<Vec<_>>())
            {
                let safe = ch.is_ascii() || crate::caps::console_safe(ch);
                assert!(safe || words.contains(ch), "{ch:?}");
            }
        }
        assert_eq!(rows(Season::NewYear, 100, look, None).len(), PLAIN_ROWS);
        let flat = Look {
            cell_background: false,
            ..look
        };
        assert_eq!(rows(Season::Spring, 100, flat, None).len(), PLAIN_ROWS);
    }

    #[test]
    fn welcome_plays_three_times_then_releases_its_timer() {
        for season in [Season::NewYear, Season::Spring] {
            for start in [0, CYCLE_MS, 2 * CYCLE_MS] {
                assert_eq!(welcome_frame(season, start), (0, next_frame(0)));
                assert_eq!(welcome_frame(season, start + 600).0, 600);
            }
            let (held, pause) = welcome_frame(season, PLAY_MS);
            assert_eq!(held, PLAY_MS);
            assert!(pause.unwrap().as_millis() >= 1000);
            for elapsed in [WELCOME_END_MS, 3 * CYCLE_MS, u64::MAX] {
                assert_eq!(welcome_frame(season, elapsed), (PLAY_MS, None));
            }
        }
        assert_eq!(welcome_frame(Season::Spring, CYCLE_MS - 500).0, PLAY_MS / 2);
        assert_eq!(welcome_frame(Season::NewYear, CYCLE_MS - 500).0, PLAY_MS);
    }

    #[test]
    fn settings_play_once_and_then_ask_for_no_timer() {
        let _locale = crate::i18n::test_lock();
        for season in [Season::NewYear, Season::Spring] {
            let done = rows(season, 100, FULL, None);
            assert_ne!(rows(season, 100, FULL, Some(0)), done);
            assert_eq!(rows(season, 100, FULL, Some(PLAY_MS)), done);
        }
        assert!(next_frame(0).is_some());
        assert!(next_frame(PLAY_MS).is_none());
    }
}
