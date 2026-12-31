//! Settings displayed below the conversation.
//!
//! Each page asks for the rows it draws. Short terminals show a window into
//! longer pages, with the current tab and scroll position accessible in place.
//!
//! What lives here is the *drawing*: the list, the search box, the caret, the
//! legend. What a setting *is* arrives as data ([`crate::settings::SettingsView`]),
//! and changing one goes back over [`crate::settings::Settings`]. This module
//! knows neither the configuration file nor the schema — that is the launcher's
//! (`docs/adr/0022` §3).
//!
//! Nothing folds. The log records what was changed, never that a search box had
//! four characters in it, so there is no fact to fold: the panel's state is in
//! [`crate::moment::Moment`], where "what this screen is doing now" belongs.

use crate::frame::{Line, Span, Style};
use crate::i18n::{t, Msg};
use crate::module::{Height, View};
use crate::modules::chrome::{self, box_edge, edit_line, pad_to, panel_edge, search_line};
use crate::moment::{Moment, Viewport};
use crate::settings::{Panel, SettingKind, SettingsView, Tab};
use crate::theme::{self, Role};
use crate::width;

pub const ID: &str = "settings";

/// Cells a row's own furniture takes: the pointer and its gap.
use chrome::LEAD;

/// The narrowest the label column is drawn before a value is put right after it.
use chrome::LABEL_MIN;

/// The widest, so one long label does not push every value off the edge.
use chrome::LABEL_MAX;

/// Nothing folds — see this module's own doc for why.
#[derive(Default)]
pub struct State;

pub struct Settings;

impl View for Settings {
    type State = State;

    fn id() -> &'static str {
        ID
    }

    fn absorb(_state: &mut State, _fact: &atomcode_harness::session::SessionEvent) {}

    fn render(_state: &State, vp: &Viewport<'_>) -> Vec<Line> {
        let Some(panel) = vp.moment.settings_panel.as_ref() else {
            return Vec::new();
        };
        let w = vp.rect.w as usize;
        if w == 0 || vp.rect.h == 0 {
            return Vec::new();
        }
        let rows = layout(
            &vp.moment.settings,
            panel,
            vp.moment.usage.as_ref(),
            vp.moment.status.as_ref(),
            festive(vp.moment, w),
            w,
            vp.rect.h as usize,
        );
        rows.into_iter()
            .map(|row| match row {
                Row::Header => header_line(panel.tab, w, vp.moment.caps),
                Row::Rule => panel_edge(w, vp.moment.caps),
                Row::Usage { line } => match line {
                    UsageLine::Head(text) => Line::styled(
                        width::take_width(&format!("  {text}"), w),
                        theme::fg(Role::Brand).bold(),
                    ),
                    UsageLine::Bar {
                        share,
                        about,
                        spent,
                    } => usage_bar(share, &about, spent, w, vp.moment.caps),
                    UsageLine::Heat { label, cells } => heat_row(&label, &cells, w),
                    UsageLine::HeatKey { less, more } => heat_key(&less, &more, w),
                    UsageLine::File {
                        present,
                        label,
                        path,
                        same_as,
                    } => file_line(
                        present,
                        &label,
                        &path,
                        same_as.as_deref(),
                        w,
                        vp.moment.caps,
                    ),
                    UsageLine::Columns { text } => {
                        Line::styled(width::take_width(&format!("  {text}"), w), Style::new())
                    }
                    UsageLine::Note(text) => Line::styled(
                        width::take_width(&format!("  {text}"), w),
                        theme::fg(Role::Muted),
                    ),
                    UsageLine::ChartRow { axis, dots, ink } => {
                        chart_row(&axis, &dots, &ink, w, vp.moment.caps)
                    }
                    UsageLine::ChartDates { gutter, text } => Line::styled(
                        width::take_width(&format!("  {} {text}", " ".repeat(gutter)), w),
                        theme::fg(Role::Muted),
                    ),
                    UsageLine::Cols { text, head, mark } => table_row(&text, head, mark, w),
                    UsageLine::Gap => Line::empty(),
                },
                Row::Blank => Line::empty(),
                Row::Scroll { above, below } => scroll_note(above, below, w, vp.moment.caps),
                Row::Pages { at } => pages_line(at, w),
                Row::BoxTop => box_edge(w, vp.moment.caps, true),
                Row::Search { caret } => search_line(&panel.query, caret, w, vp.moment.caps),
                Row::BoxBottom => box_edge(w, vp.moment.caps, false),
                Row::Setting { index } => {
                    setting_line(&vp.moment.settings, panel, index, w, vp.moment.caps)
                }
                Row::Editing {
                    label,
                    value,
                    caret,
                } => edit_line(&label, &value, caret, w, vp.moment.caps),
                Row::Footer(line) | Row::Festive(line) => {
                    let mut line = line;
                    line.spans.insert(0, Span::raw("  "));
                    line.truncate(w)
                }
                Row::Keybinding(text) => Line::styled(
                    width::take_width(&format!("  {text}"), w),
                    theme::fg(Role::Accent),
                ),
                Row::KeybindingEdit { value, caret } => {
                    let prefix = " ".repeat(2.min(w.saturating_sub(1)));
                    let room = w.saturating_sub(prefix.len());
                    let mut spans = vec![Span::raw(prefix)];
                    spans.extend(chrome::caret_spans(
                        &value,
                        caret,
                        theme::fg(Role::Accent),
                        room,
                        vp.moment.caps,
                    ));
                    Line::from_spans(spans)
                }
                Row::Nothing => Line::styled(
                    width::take_width(&t(Msg::SettingsNoMatch), w),
                    theme::fg(Role::Muted),
                ),
                Row::Legend => Line::styled(
                    format!("  {}", crate::widget::keys(&legend(panel), vp.moment.caps)),
                    theme::fg(Role::Muted),
                )
                .truncate(w),
            })
            .collect()
    }

    fn height(_state: &State, moment: &Moment, width: u16) -> Height {
        let Some(panel) = moment.settings_panel.as_ref().filter(|_| width > 0) else {
            return Height::Hug(0);
        };
        let rows = rows_for(
            &moment.settings,
            panel,
            moment.usage.as_ref(),
            moment.status.as_ref(),
            festive(moment, width as usize),
        );
        Height::Hug(rows.len().min(u16::MAX as usize) as u16)
    }
}

/// One row of the panel, before it is drawn.
///
/// The whole layout, and the only one: `render` walks it to draw, [`geometry`]
/// walks it to say which row is which setting, and `height` counts it. A click
/// that landed on one setting and a highlight drawn on another is the failure
/// this shape rules out by construction rather than by keeping two formulas in
/// step.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    Keybinding(String),
    /// A line of the status-row field or colour picker, already styled.
    Footer(Line),
    /// A row of the holiday decoration, already drawn.
    Festive(Line),
    KeybindingEdit {
        value: String,
        caret: usize,
    },
    /// The panel's name and its pages, on one row: `设置  Config  Status …`.
    ///
    /// One row, not two. The name and the pages answer the same question —
    /// which panel, and which page of it — and stacking them costs a row of
    /// screen to say what a person reads as one line anyway.
    Header,
    /// A straight rule across the panel.
    Rule,
    /// One line of the Usage page, already worded and measured.
    ///
    /// Carries the text rather than an index: these pages are prose, marks and
    /// bars, with no cursor and nothing to filter, and one row per line is what
    /// [`window`] and [`fit`] already understand.
    Usage {
        line: UsageLine,
    },
    /// A margin row, above the box or above the list.
    /// The Stats tab's own row of pages, under the panel's.
    Pages {
        at: crate::settings::StatsPage,
    },
    /// How much of a scrolled page is out of sight, above and below.
    ///
    /// A row of its own rather than a mark on the rule, because it is the only
    /// thing on this panel that is *about* the panel rather than about what is
    /// in it, and it has to be able to say a number. The panel used to answer
    /// this by silently dropping rows — including its own closing rule, which
    /// is how a page that overflowed came to look like a page that had no
    /// bottom.
    Scroll {
        above: usize,
        below: usize,
    },

    Blank,
    /// The search box's top edge.
    BoxTop,
    /// What is typed into the search box. `caret` is the gap to draw, or `None`
    /// while a row's field has the keyboard instead — a caret blinking in a box
    /// nobody is typing into is a lie about where the next character goes.
    ///
    /// The box is drawn as a frame rather than as a bare line, which is what
    /// makes it *look* like something that takes keys: the panel opens with the
    /// keyboard already in it (see [`crate::settings::Panel`]), and a person
    /// should be able to see that without being told.
    Search {
        caret: Option<usize>,
    },
    /// The search box's bottom edge.
    BoxBottom,
    /// A setting, by index into the *filtered* rows.
    Setting {
        index: usize,
    },
    /// The row being typed into, drawn as a field in the place the row was.
    ///
    /// Carries its label too: a field that replaced its row entirely would take
    /// the only word saying *which* setting is being changed off the screen, and
    /// a value being typed with nothing naming it is a value nobody can check.
    Editing {
        label: String,
        value: String,
        caret: usize,
    },
    /// The filtered list is empty.
    Nothing,
    Legend,
}

/// Where the border of the panel and of the search box stands.
///
/// **One number, one place.** The corners of the box, its walls, and the pointer
/// on every row below it are the same column — a `┌` one cell to the right of
/// the `│` under it is the misalignment this constant exists to make impossible.
/// Content therefore starts at [`LEAD`], which is one cell of wall and one of
/// air.
#[cfg(test)]
use chrome::BORDER_COL;

/// The holiday decoration at the head of a page that has one
/// ([`Tab::festive`]), on a day for one.
fn festive(moment: &Moment, w: usize) -> Vec<Line> {
    let Some(season) = moment.season() else {
        return Vec::new();
    };
    let elapsed = moment
        .festive_since
        .map(|since| moment.now.0.saturating_sub(since.0));
    crate::festive::rows(season, w.saturating_sub(4), (&moment.caps).into(), elapsed)
}

/// The rows this panel makes at this width, cut down to `h`.
///
/// Rendering and pointer geometry both use this window.
fn layout(
    settings: &SettingsView,
    panel: &Panel,
    usage: Option<&crate::settings::UsagePage>,
    status: Option<&crate::settings::StatusPage>,
    festive: Vec<Line>,
    w: usize,
    h: usize,
) -> Vec<Row> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut rows = rows_for(settings, panel, usage, status, festive);
    // Ornament goes first: figures are never scrolled away to make room for it.
    if rows.len() > h {
        rows.retain(|row| !matches!(row, Row::Festive(_)));
    }
    if panel.tab != Tab::Config {
        return window(rows, panel.scroll, h);
    }
    config_window(rows, panel.cursor, h)
}

/// Keep the pointed setting visible. Rendering and click geometry both use
/// this window, so a scrolled row retains its index in the filtered list.
fn config_window(mut rows: Vec<Row>, cursor: usize, h: usize) -> Vec<Row> {
    if rows.len() <= h || h < 6 {
        return fit(rows, h);
    }
    // As in fit(), give up decoration before sacrificing list entries.
    while rows.len() > h {
        let Some(at) = rows
            .iter()
            .rposition(|row| matches!(row, Row::Rule | Row::Legend | Row::Blank))
        else {
            break;
        };
        rows.remove(at);
    }
    if rows.len() <= h {
        return rows;
    }
    let entries = rows
        .iter()
        .filter(|row| matches!(row, Row::Setting { .. } | Row::Editing { .. }))
        .count();
    if entries == 0 {
        return fit(rows, h);
    }
    let fixed = rows.len() - entries;
    let room = h.saturating_sub(fixed + 1).max(1);
    let at = cursor
        .min(entries - 1)
        .saturating_sub(room - 1)
        .min(entries.saturating_sub(room));
    let mut index = 0;
    rows.retain(|row| {
        if matches!(row, Row::Setting { .. } | Row::Editing { .. }) {
            let visible = (at..at + room).contains(&index);
            index += 1;
            visible
        } else {
            true
        }
    });
    rows.push(Row::Scroll {
        above: at,
        below: entries.saturating_sub(at + room),
    });
    fit(rows, h)
}

/// The current page's rows before clipping to the viewport.
fn rows_for(
    settings: &SettingsView,
    panel: &Panel,
    usage: Option<&crate::settings::UsagePage>,
    status: Option<&crate::settings::StatusPage>,
    festive: Vec<Line>,
) -> Vec<Row> {
    let shown = settings.matching(&panel.query);
    // The name and the pages on one row, then the rule that closes the header —
    // what the panel is, and which page of it, before anything it has to say.
    let mut rows = vec![Row::Header];
    rows.push(Row::Rule);
    if let Some(editor) = panel.footer.as_ref() {
        rows.extend(editor.lines().into_iter().map(Row::Footer));
        rows.push(Row::Rule);
        return rows;
    }
    if let Some(editor) = panel.keybindings.as_ref() {
        rows.extend(editor.lines().into_iter().map(Row::Keybinding));
        if let crate::settings::KeybindingMode::Manual(edit) = &editor.mode {
            rows.push(Row::KeybindingEdit {
                value: edit.value.clone(),
                caret: edit.caret,
            });
        }
        rows.push(Row::Rule);
        return rows;
    }

    if panel.tab.festive() {
        rows.extend(festive.into_iter().map(Row::Festive));
    }

    // The other pages are not the settings list, so the search box goes with
    // them: a filter with nothing to filter would be a box that collects
    // characters and changes nothing.
    // Two pages out of one set of figures. Usage answers "what may I still do"
    // — the allowance and the plan behind it — and Stats answers "what have I
    // done", which is a question about the past and is read rather than acted
    // on. They were one page until it grew past the panel twice over.
    if panel.tab == Tab::Usage {
        rows.push(Row::Blank);
        rows.extend(
            allowance_lines(usage)
                .into_iter()
                .map(|line| Row::Usage { line }),
        );
        rows.extend([Row::Blank, Row::Legend, Row::Rule]);
        return rows;
    }
    if panel.tab == Tab::Status {
        rows.push(Row::Blank);
        rows.extend(
            status_lines(status)
                .into_iter()
                .map(|line| Row::Usage { line }),
        );
        rows.extend([Row::Blank, Row::Legend, Row::Rule]);
        return rows;
    }
    if panel.tab == Tab::Stats {
        rows.push(Row::Blank);
        rows.push(Row::Pages { at: panel.stats });
        rows.push(Row::Blank);
        rows.extend(
            stats_lines(usage, panel.stats)
                .into_iter()
                .map(|line| Row::Usage { line }),
        );
        rows.extend([Row::Blank, Row::Legend, Row::Rule]);
        return rows;
    }
    // The box is three rows — two edges and the text — because that is what
    // says "keys go here" without a caption saying it. The caret is drawn unless
    // a row's own field has the keyboard: two carets would be two answers to
    // where the next character goes.
    rows.push(Row::BoxTop);
    rows.push(Row::Search {
        caret: panel.editing.is_none().then_some(panel.query_caret),
    });
    rows.push(Row::BoxBottom);
    // The legend goes here, against the box, and not at the foot of the panel.
    //
    // It is about the search box — what the arrows and the return key would do
    // to the list right under it — so putting it *at* the list's head makes it
    // read as that list's footer. At the panel's foot it was a screen away from
    // the thing it explains, and on a full panel it was the row most easily
    // pushed off the end by a short rect.
    rows.push(Row::Legend);
    rows.push(Row::Blank);

    if shown.is_empty() {
        rows.push(Row::Nothing);
    }
    for (i, row) in shown.iter().enumerate() {
        // The row being edited is drawn as the field, in the place the row was:
        // an edit that appeared somewhere else on screen would be a second
        // thing to look at.
        match &panel.editing {
            Some(edit) if edit.id == row.id => rows.push(Row::Editing {
                label: row.label.clone(),
                value: edit.value.clone(),
                caret: edit.caret,
            }),
            _ => rows.push(Row::Setting { index: i }),
        }
    }

    // Only the margin and the closing rule are left at the foot: the legend
    // moved up under the search box (see above), so nothing here explains the
    // list from a screen away.
    rows.extend([Row::Blank, Row::Rule]);
    rows
}

/// Cut the layout down to the height it was given, least important row first.
///
/// What gives way is the furniture that sits *lowest on the screen* — the
/// panel's closing rule, the legend, the margins, the opening rule — and the
/// order falls out of the layout rather than being listed again here: the last
/// furniture row in the vector is the one furthest down, so removing
/// `rposition`-wise takes them from the bottom up.
///
/// Truncating the end instead would take the settings first — the one thing the
/// panel is for — and leave a box explaining how to work an empty list. That is
/// the same bargain the question panel strikes; what changed with the frame is
/// which rows *are* furniture, so the search box and its two edges are never
/// sacrificed: they are where the typing goes.
/// What is out of sight, said in rows and pointed at.
///
/// Both directions on one line, because "there is more below" and "you are part
/// way down" are the same question asked from two ends, and a reader who has
/// scrolled needs to know they can go back.
fn scroll_note(above: usize, below: usize, w: usize, caps: crate::caps::Caps) -> Line {
    use crate::caps::Glyph;
    let mut parts = Vec::new();
    if above > 0 {
        parts.push(t(Msg::SettingsAbove { above }).into_owned());
    }
    if below > 0 {
        parts.push(
            t(Msg::SettingsBelow {
                below,
                arrow: caps.g(Glyph::Down),
            })
            .into_owned(),
        );
    }
    if parts.is_empty() {
        return Line::empty();
    }
    Line::styled(
        width::take_width(&format!("  {}", parts.join(" · ")), w),
        theme::fg(Role::Muted),
    )
}

/// Keep the tabs visible while scrolling the body. Keep the borders and
/// scroll hint when the viewport has room for them.
fn window(rows: Vec<Row>, scroll: usize, h: usize) -> Vec<Row> {
    if rows.len() <= h {
        return rows;
    }
    // The head is every row of chrome the page opens with — the tab row, the
    // rule, and the inner row of tabs when the page has one. **Chrome does not
    // scroll**: an inner row of tabs that slid off the top would be a row of
    // tabs a person cannot reach on the page it belongs to, which is the same
    // dead end the arrows made.
    let head = rows
        .iter()
        .take_while(|row| {
            matches!(
                row,
                Row::Header | Row::Rule | Row::Pages { .. } | Row::Blank
            )
        })
        .count();
    // The foot is every row of chrome the page closes with — the keys and the
    // rule — and it is kept for the reason the head is: it is the row that says
    // how to leave, and a page that gave it up to make room would be hiding the
    // way out at exactly the moment it got long enough to need one.
    let foot = rows[head..]
        .iter()
        .rev()
        .take_while(|row| matches!(row, Row::Rule | Row::Legend | Row::Blank))
        .count();
    let body = &rows[head..rows.len() - foot];
    let mut top = rows[..head].to_vec();
    let mut bottom = &rows[rows.len() - foot..];
    // On a short terminal, keep the tabs and make room for at least one
    // scrollable body row before spending rows on borders and hints.
    if h <= head + foot + 1 {
        top.retain(|row| matches!(row, Row::Header | Row::Pages { .. }));
        bottom = &[];
    }
    top.truncate(h);
    let available = h - top.len() - bottom.len();
    let show_scroll = available > 1 && body.len() > available;
    let room = (available - usize::from(show_scroll)).min(body.len());
    let at = scroll.min(body.len() - room);
    top.extend_from_slice(&body[at..at + room]);
    if show_scroll {
        top.push(Row::Scroll {
            above: at,
            below: body.len() - at - room,
        });
    }
    top.extend_from_slice(bottom);
    top
}

fn fit(mut rows: Vec<Row>, h: usize) -> Vec<Row> {
    if rows.len() <= h {
        return rows;
    }
    while rows.len() > h {
        let Some(at) = rows
            .iter()
            .rposition(|r| matches!(r, Row::Rule | Row::Legend | Row::Blank))
        else {
            break;
        };
        rows.remove(at);
    }
    // The row taking text must survive even when the remaining contents do not
    // fit. Use these same rows for hit testing, so scrolling to it cannot make
    // a click refer to the setting that used to occupy its screen position.
    if h > 0 {
        if let Some(at) = rows.iter().position(|row| {
            matches!(
                row,
                Row::Editing { .. } | Row::KeybindingEdit { .. } | Row::Search { caret: Some(_) }
            )
        }) {
            rows.drain(..at.saturating_sub(h - 1));
        }
    }
    rows.truncate(h);
    rows
}

/// The panel's name and its pages: `设置  Config  Status  Usage  Stats`.
///
/// The name says which panel this is; the pages say which page of it. The one
/// showing is the one that is lit — the same `PanelSelBg` the pointed-at setting
/// row uses, so "this is the selected thing" means one thing across the panel
/// rather than two.
///
/// The tabs are drawn **all the time**, including when there is not room for
/// them: this is the row that says the panel has four pages, and a row that hid
/// three of them when it got tight would leave a person on a page they cannot
/// see a way out of.
fn header_line(tab: crate::settings::Tab, w: usize, caps: crate::caps::Caps) -> Line {
    let (spans, _) = header_parts(tab);
    let _ = caps;
    Line::from_spans(spans).truncate(w)
}

/// The header's spans **and** where each tab sits in columns.
///
/// One function for both, because a pointer has to find the tab that was drawn.
/// Two computations — one for the spans, one for the ranges — would agree until
/// a label changed length, and then a click would switch to the tab next to the
/// one under the pointer. This is the same rule the panel's other clickable
/// things follow: the hit is read off what was drawn, never re-derived.
///
/// The ranges do **not** depend on which page is showing: lighting a tab changes
/// its style, not its width or its place. A hit-test that took the current page
/// would be a range that moved under a pointer that had not.
fn header_parts(
    tab: crate::settings::Tab,
) -> (Vec<Span>, Vec<(crate::settings::Tab, usize, usize)>) {
    let labels: Vec<&str> = crate::settings::Tab::ALL
        .iter()
        .map(|t| t.label())
        .collect();
    let at = crate::settings::Tab::ALL
        .iter()
        .position(|t| *t == tab)
        .unwrap_or(0);
    let (spans, ranges) = chrome::header_parts(&t(Msg::SettingsTitle), &labels, at);
    (
        spans,
        ranges
            .into_iter()
            .map(|(page, from, to)| (crate::settings::Tab::ALL[page], from, to))
            .collect(),
    )
}

/// Which tab is under this cell of the header row.
///
/// `col` is measured from the panel's left edge, which is what the host knows
/// and what a click carries.
pub fn tab_at(col: usize) -> Option<crate::settings::Tab> {
    header_parts(crate::settings::Tab::ALL[0])
        .1
        .into_iter()
        .find(|(_, from, to)| (*from..*to).contains(&col))
        .map(|(tab, _, _)| tab)
}

/// What a page that is not the settings has to say for itself.
///
/// One line, and honest about being the only one: these pages exist so the
/// panel has somewhere to grow, and a page that invented content it does not
/// have would be worse than one that says what it is waiting for. Each names
/// the thing that would fill it, so the next person knows where to look.
/// A line of the Usage page.
#[derive(Clone, Debug, PartialEq)]
enum UsageLine {
    /// A section's name, in the panel's own heading style.
    Head(String),
    /// A bar, how much of it is filled, and what that measures.
    ///
    /// `share` is 0..=1. `about` is the words beside it — and they carry what
    /// the bar is *of*, because two bars on this page measure different things
    /// and a reader cannot tell them apart from the bar alone.
    Bar {
        share: f32,
        about: String,
        /// Drawn as a warning rather than in the page's own ink. What it means
        /// is "this one is spent" — a bar that looked the same full as it did
        /// at half would make a person read the number to find out, which is
        /// the thing the bar is there to save them.
        spent: bool,
    },
    /// An ordinary line, dimmed.
    Note(String),
    /// One plot row of the day chart: what the gutter says at this height, and
    /// which of the row's sub-cells the line passes through.
    ///
    /// A bitmask per cell rather than a glyph, because which glyph a set of
    /// sub-cells is depends on what the terminal can draw, and that is only
    /// known at render time. The dots are the data; braille is one rendering of
    /// them and `:` is another.
    ChartRow {
        axis: String,
        dots: Vec<u8>,
        /// Which series owns each cell — the index the colour comes from, or
        /// [`NO_SERIES`] for a chart that is not split by model.
        ///
        /// Per cell and not per row, because the lines cross: at a cell two of
        /// them pass through, the dots merge and one of them has to be the one
        /// that names the colour. Taking the biggest is arbitrary but stable,
        /// which is what a legend needs.
        ink: Vec<u8>,
    },
    /// The dates under the plot, already laid out into the plot's own columns.
    ///
    /// Laid out here rather than at render for the reason [`UsageLine::Cols`]
    /// is: where a tick goes depends on which day it names and how wide the
    /// plot is, and both of those are the chart's, not the screen's.
    ChartDates { gutter: usize, text: String },
    /// A row of an aligned table, already padded. `head` draws the column names,
    /// and `mark` is the series dot that ties the row to a line on the chart.
    ///
    /// Padded here rather than at render: column widths come from what is *in*
    /// the columns, not from how wide the screen is, so they are the same at
    /// every width — which is the only reason a column of numbers is readable.
    Cols {
        text: String,
        head: bool,
        mark: Option<u8>,
    },
    /// One weekday's row of the calendar.
    ///
    /// `None` is a day outside the span — left blank, so the grid has the shape
    /// of the months it covers rather than a rectangle with filler in it.
    /// `Some(level)` is a day in it, including a day with nothing on it: that
    /// one is drawn too, because where the gaps are is half of what a calendar
    /// says and a hole in the grid reads as missing data.
    Heat {
        label: String,
        cells: Vec<Option<u8>>,
    },
    /// The ramp, with a word at each end.
    HeatKey { less: String, more: String },
    /// A row of the two-column figures, already laid out.
    ///
    /// Laid out here rather than at render for the reason [`UsageLine::Cols`]
    /// is: where a column starts comes from what is in the columns, not from
    /// how wide the screen is.
    Columns { text: String },
    /// One file the session was configured from: whether it is there, what it
    /// is for, and where it is.
    ///
    /// The mark is the point. A list of paths answers "where would it be"; the
    /// mark answers "and is it", which is the question a person opens this page
    /// with — "my instructions are being ignored" is almost always "that file
    /// is not where you thought".
    File {
        present: bool,
        label: String,
        path: String,
        /// The label of a file listed above that is this same file. Started in
        /// the home directory, the project's memory *is* the global memory,
        /// and two rows naming one path read as two files.
        same_as: Option<String>,
    },
    /// A blank line inside the page.
    Gap,
}

/// The Usage page, as lines.
///
/// **The two bars are not the same measurement**, and the wording is where that
/// is kept honest:
///
/// * the context bar is a real proportion — the host says how many tokens of the
///   window this session is using;
/// * an allowance bar is what the **account service** counted — `used_percent`,
///   which travels from `status_v2` through the host. It was being dropped on
///   the way (`daemon/runtime_host.rs`), which is why the first version of this
///   page drew time through the window instead and had to say so. A bar with no
///   percentage behind it is not drawn at all: an empty track reads as "none
///   used", and not knowing is a different thing from zero.
fn allowance_lines(page: Option<&crate::settings::UsagePage>) -> Vec<UsageLine> {
    let Some(page) = page else {
        return vec![UsageLine::Note(t(Msg::AskingHost).into_owned())];
    };
    let mut out = Vec::new();

    if let Some(context) = page.context.as_ref() {
        out.push(UsageLine::Head(t(Msg::UsageThisSession).into_owned()));
        let share = if context.window == 0 {
            0.0
        } else {
            context.used as f32 / context.window as f32
        };
        out.push(UsageLine::Bar {
            share,
            about: t(Msg::UsageContextBar {
                percent: &format!("{:.0}", share * 100.0),
                used: &crate::content::token_count(context.used),
                window: &crate::content::token_count(context.window),
            })
            .into_owned(),
            spent: false,
        });
        out.push(UsageLine::Note(
            t(Msg::UsageModelNote {
                model: &context.model,
            })
            .into_owned(),
        ));
        out.push(UsageLine::Gap);
    }

    // Said, not returned on: an account with no metered windows may still have
    // a plan, and the first version of this bailed out here.
    //
    // 「不计额度」和「问不到」是两句话。两种情况下窗口都是空的,而把后者
    // 画成前者,一个正被额度挡在外面的人会读到「这个宿主不计额度」。
    if page.windows.is_empty() {
        out.push(UsageLine::Head(t(Msg::UsageAllowanceHead).into_owned()));
        out.push(UsageLine::Note(match page.unavailable.as_deref() {
            Some(why) => t(Msg::UsageUnknown { why }).into_owned(),
            None => t(Msg::UsageNotCounted).into_owned(),
        }));
        out.push(UsageLine::Gap);
    }

    for window in &page.windows {
        out.push(UsageLine::Head(window.label.clone()));
        match window.used_percent {
            // What the account service counted. The bar is *of the allowance*,
            // which is the thing a person opened this page to see.
            Some(percent) => {
                let counted = match (window.calls_used, window.call_limit) {
                    (Some(used), Some(limit)) => {
                        t(Msg::UsageCallsUsedOfLimit { used, limit }).into_owned()
                    }
                    (None, Some(limit)) => t(Msg::UsageCallLimit { n: limit }).into_owned(),
                    _ => String::new(),
                };
                out.push(UsageLine::Bar {
                    share: f32::from(percent) / 100.0,
                    about: t(Msg::UsageSpentPercent {
                        percent,
                        counted: &counted,
                    })
                    .into_owned(),
                    spent: window.exhausted || percent >= 100,
                });
            }
            // No bar at all rather than an empty one: an empty track reads as
            // "none used", and not knowing is a different thing from zero.
            None => out.push(UsageLine::Note(t(Msg::UsageWindowNotReported).into_owned())),
        }
        let mut tail = Vec::new();
        if window.exhausted {
            tail.push(t(Msg::UsageSpent).into_owned());
        }
        if window.resets_in_seconds > 0 {
            // The other front end's usage panel says this, so it is read from
            // its entry rather than written a second time.
            tail.push(
                crate::i18n::product::t(crate::i18n::product::Msg::UsageResetsIn {
                    hms: &countdown(window.resets_in_seconds),
                })
                .into_owned(),
            );
        }
        if !window.resets_at.is_empty() {
            tail.push(
                t(Msg::UsageResetsAtNote {
                    at: &window.resets_at,
                })
                .into_owned(),
            );
        }
        if !tail.is_empty() {
            out.push(UsageLine::Note(tail.join(" · ")));
        }
        out.push(UsageLine::Gap);
    }

    // The plan behind the windows. Drawn even when it has run out — a person
    // whose plan lapsed needs to be told that, and drawing nothing looks like
    // never having had one.
    if let Some(plan) = page.plan.as_ref() {
        // Plan, dates and days left are the other front end's own usage panel,
        // word for word — read from its entries rather than restated here.
        use crate::i18n::product::{t as pt, Msg as PMsg};
        out.push(UsageLine::Head(
            t(Msg::UsagePlanHead {
                plan: &plan.plan,
                state: &match plan.active {
                    true => pt(PMsg::UsagePlanActive),
                    false => pt(PMsg::UsagePlanExpired),
                },
            })
            .into_owned(),
        ));
        if !plan.claimed_at.is_empty() || !plan.expires_at.is_empty() {
            out.push(UsageLine::Note(
                pt(PMsg::UsagePlanClaimedExpires {
                    claimed: blank_as_unknown(&plan.claimed_at),
                    expires: blank_as_unknown(&plan.expires_at),
                })
                .into_owned(),
            ));
        }
        if plan.total_days > 0 {
            out.push(UsageLine::Note(
                pt(PMsg::UsagePlanRemaining {
                    remaining: plan.remaining_days,
                    total: plan.total_days,
                })
                .into_owned(),
            ));
            // Of the plan's whole term, how much is gone. The bar fills as the
            // plan is used up, like the allowance bars above it — two bars on
            // one page that filled in opposite directions would be two bars a
            // person has to stop and think about.
            let gone =
                (plan.total_days - plan.remaining_days).max(0) as f32 / plan.total_days as f32;
            out.push(UsageLine::Bar {
                share: gone,
                about: t(Msg::UsagePlanTermPercent {
                    percent: &format!("{:.1}", gone * 100.0),
                })
                .into_owned(),
                spent: plan.remaining_days <= 0,
            });
        }
        out.push(UsageLine::Gap);
    }

    if matches!(out.last(), Some(UsageLine::Gap)) {
        out.pop();
    }
    out
}

/// Where this session came from and what it runs on.
///
/// Two questions merged onto one page, because a person asking either is
/// holding the other: "what am I running as" (version, session, who, model,
/// plan) and "where did that come from" (the files, found or not). The classic
/// front end answered the first in one command and the second in another, and
/// the second is the half that gets asked when something is wrong.
fn status_lines(page: Option<&crate::settings::StatusPage>) -> Vec<UsageLine> {
    use crate::i18n::product::{t as pt, Msg as PMsg};
    let Some(page) = page else {
        return vec![UsageLine::Note(t(Msg::AskingHost).into_owned())];
    };
    let mut rows: Vec<(String, String)> =
        vec![(t(Msg::StatusRowVersion).into_owned(), page.version.clone())];
    if let Some(title) = page.title.as_ref().filter(|title| !title.is_empty()) {
        rows.push((t(Msg::StatusRowSession).into_owned(), title.clone()));
    }
    rows.push((
        t(Msg::StatusRowSessionId).into_owned(),
        page.session.clone(),
    ));
    if !page.cwd.is_empty() {
        rows.push((
            t(Msg::StatusRowDirectory).into_owned(),
            crate::text::collapse_home(&page.cwd),
        ));
    }
    rows.push((
        t(Msg::StatusRowSignedIn).into_owned(),
        match page.who.as_ref() {
            // Said rather than left out: a build that runs on a key in a file
            // has nobody signed in and works fine, and a blank row reads as a
            // question the host failed to answer.
            None => t(Msg::StatusNoAccount).into_owned(),
            Some((who, None)) => who.clone(),
            Some((who, Some(detail))) => t(Msg::StatusWhoDetail { who, detail }).into_owned(),
        },
    ));
    rows.push((
        pt(PMsg::ProviderPanelFieldModel).into_owned(),
        match (page.model.as_ref(), page.effort.as_ref()) {
            (None, _) => t(Msg::StatusNoModel).into_owned(),
            (Some(model), None) => model.clone(),
            (Some(model), Some(effort)) => t(Msg::StatusModelEffort { model, effort }).into_owned(),
        },
    ));
    if let Some(plan) = page.plan.as_ref() {
        let mut said = t(Msg::UsagePlanHead {
            plan: &plan.plan,
            state: &match plan.active {
                true => pt(PMsg::UsagePlanActive),
                false => pt(PMsg::UsagePlanExpired),
            },
        })
        .into_owned();
        if !plan.expires_at.is_empty() {
            said.push_str(&t(Msg::StatusPlanExpires {
                at: &plan.expires_at,
            }));
        }
        if plan.total_days > 0 {
            said.push_str(&t(Msg::StatusPlanDaysLeft {
                remaining: plan.remaining_days,
                total: plan.total_days,
            }));
        }
        rows.push((t(Msg::StatusRowPlan).into_owned(), said));
    }
    if let Some(window) = page.window.as_ref() {
        // A summary, not the bars: the Usage page draws those, and two places
        // drawing the same thing differently is two answers to one question.
        let mut said = match window.used_percent {
            Some(percent) => t(Msg::StatusWindowSpent { percent }).into_owned(),
            None => t(Msg::StatusWindowNotReported).into_owned(),
        };
        if window.resets_in_seconds > 0 {
            said.push_str(&t(Msg::StatusWindowResetsIn {
                duration: &crate::text::spoken_duration(window.resets_in_seconds as u64),
            }));
        }
        rows.push((t(Msg::StatusRowUsage).into_owned(), said));
    }
    if !page.mcp.is_empty() {
        rows.push(("MCP".into(), mcp_tally(&page.mcp)));
    }

    let widest = rows
        .iter()
        .map(|(label, _)| width::str_width(label))
        .max()
        .unwrap_or(0);
    let mut out: Vec<UsageLine> = rows
        .into_iter()
        .map(|(label, value)| UsageLine::Columns {
            text: format!("{}{value}", pad_right(&label, widest + 2)),
        })
        .collect();

    // Which label each path was first listed under, across every group.
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for group in &page.sources {
        out.push(UsageLine::Gap);
        out.push(UsageLine::Head(group.label.clone()));
        if let Some(summary) = &group.summary {
            out.extend(summary.lines().map(|line| UsageLine::Note(line.to_owned())));
            continue;
        }
        for file in &group.files {
            let same_as = seen
                .iter()
                .find(|(path, _)| *path == file.path)
                .map(|(_, label)| label.to_string());
            if same_as.is_none() {
                seen.push((&file.path, &file.label));
            }
            out.push(UsageLine::File {
                present: file.present,
                label: file.label.clone(),
                path: file.path.clone(),
                same_as,
            });
            if let Some(detail) = &file.detail {
                out.push(UsageLine::Note(format!("    {detail}")));
            }
        }
    }
    out
}

/// Plain text projection of Status rows for remote clients without the local panel.
pub fn status_text(page: &crate::settings::StatusPage) -> String {
    let mut out = Vec::new();
    for line in status_lines(Some(page)) {
        out.push(match line {
            UsageLine::Columns { text } => text,
            UsageLine::Head(text) | UsageLine::Note(text) => text,
            UsageLine::File {
                present,
                label,
                path,
                same_as,
            } => match same_as {
                Some(other) => format!(
                    "  {}{}",
                    pad_right(&label, 14),
                    t(Msg::SourceSameFileAs { label: &other })
                ),
                None => {
                    let mut row = format!(
                        "  {}{}",
                        pad_right(&label, 14),
                        crate::text::collapse_home(&path)
                    );
                    if !present {
                        row.push_str(&t(Msg::SettingsNotFound));
                    }
                    row
                }
            },
            UsageLine::Gap => String::new(),
            _ => continue,
        });
    }
    out.join("\n")
}

/// The MCP servers counted by what they are doing, worst first.
///
/// Counted rather than listed: a person on this page wants to know whether
/// anything needs their attention, and a list of eight names does not say that
/// at a glance. `/mcp` is where the names are.
fn mcp_tally(servers: &[atomcode_host_api::McpServer]) -> String {
    use atomcode_host_api::McpServerState;
    let count = |want: fn(&McpServerState) -> bool| {
        servers.iter().filter(|server| want(&server.state)).count()
    };
    let failed = count(|state| matches!(state, McpServerState::Failed { .. }));
    let untrusted = count(|state| matches!(state, McpServerState::Untrusted));
    let needs_auth = count(|state| matches!(state, McpServerState::NeedsAuthentication));
    let connecting = count(|state| matches!(state, McpServerState::Connecting));
    let connected = count(|state| matches!(state, McpServerState::Connected));
    let off = count(|state| matches!(state, McpServerState::Disconnected));
    let disabled = count(|state| matches!(state, McpServerState::Disabled));
    let mut parts = Vec::new();
    // What needs doing first, because that is what the count is for.
    if failed > 0 {
        parts.push(t(Msg::McpTallyFailed { n: failed }).into_owned());
    }
    if untrusted > 0 {
        parts.push(t(Msg::McpTallyUntrusted { n: untrusted }).into_owned());
    }
    if needs_auth > 0 {
        parts.push(t(Msg::McpTallyNeedsAuthentication { n: needs_auth }).into_owned());
    }
    if connecting > 0 {
        parts.push(t(Msg::McpTallyConnecting { n: connecting }).into_owned());
    }
    if connected > 0 {
        parts.push(t(Msg::McpTallyConnected { n: connected }).into_owned());
    }
    if off > 0 {
        parts.push(t(Msg::McpTallyOff { n: off }).into_owned());
    }
    // A server switched off on purpose is still listed, after the ones that
    // merely lost their connection: the count is the way to the switch.
    if disabled > 0 {
        parts.push(t(Msg::McpTallyDisabled { n: disabled }).into_owned());
    }
    format!("{} · /mcp", parts.join(" · "))
}

/// What the account has done: the calendar and the figures, or the models.
fn stats_lines(
    page: Option<&crate::settings::UsagePage>,
    which: crate::settings::StatsPage,
) -> Vec<UsageLine> {
    use crate::settings::StatsPage;
    // 「不记账」和「没取到」是两句话:后者画成前者,人就不知道该去查什么。
    let Some(stats) = page.and_then(|page| page.stats.as_ref()) else {
        return vec![UsageLine::Note(
            match page {
                None => t(Msg::AskingHost),
                Some(page) => match page.stats_unavailable.as_deref() {
                    Some(why) => t(Msg::StatsUnknown { why }),
                    None => t(Msg::StatsNotKept),
                },
            }
            .into_owned(),
        )];
    };
    let mut out = Vec::new();
    match which {
        StatsPage::Overview => {
            if !stats.daily.is_empty() {
                out.extend(heat_calendar(&stats.daily));
                out.push(UsageLine::Gap);
            }
            out.extend(overview_figures(stats));
        }
        StatsPage::Models => {
            if stats.daily.is_empty() {
                out.push(UsageLine::Note(t(Msg::StatsNoDaily).into_owned()));
            } else {
                out.push(UsageLine::Head(t(Msg::StatsDailyHead).into_owned()));
                out.extend(day_chart(&stats.daily, &stats.series));
                out.push(UsageLine::Gap);
            }
            if stats.models.is_empty() {
                out.push(UsageLine::Note(t(Msg::StatsNoModels).into_owned()));
            } else {
                // The other front end's usage panel has this heading already.
                out.push(UsageLine::Head(
                    crate::i18n::product::t(crate::i18n::product::Msg::UsageModelsTitle)
                        .into_owned(),
                ));
                out.extend(model_table(&stats.models, stats.total_tokens));
            }
        }
    }
    if matches!(out.last(), Some(UsageLine::Gap)) {
        out.pop();
    }
    out
}

/// The figures, two to a row.
///
/// Two columns rather than seven rows: they are pairs of the same kind of thing
/// — how much, how often, how long — and a column of seven single facts is a
/// column a reader walks down looking for the one they came for. Paired the way
/// the classic front end pairs them, so the left column is about volume and the
/// right about time.
fn overview_figures(stats: &atomcode_host_api::UsageStats) -> Vec<UsageLine> {
    let active = stats.daily.iter().filter(|day| day.tokens > 0).count();
    let (longest, current) = streaks(&stats.daily);
    let busiest = stats
        .daily
        .iter()
        .filter(|day| day.tokens > 0)
        .max_by_key(|day| day.tokens)
        .map(|day| day.date.clone());

    let mut out = Vec::new();
    if !stats.from.is_empty() && !stats.to.is_empty() {
        out.push(UsageLine::Note(
            t(Msg::StatsRange {
                from: &stats.from,
                to: &stats.to,
            })
            .into_owned(),
        ));
        out.push(UsageLine::Gap);
    }
    // Biggest first is how the host sends them, so the head of the list is the
    // answer — no second pass to find it.
    let favourite = stats
        .models
        .first()
        .map(|model| model.name.clone())
        .unwrap_or_else(|| "—".to_string());
    // Every label here is one the other front end's usage panel already has,
    // so they are read from its entries rather than written a second time.
    use crate::i18n::product::{t as pt, Msg as PMsg};
    let mut rows = vec![
        (
            (pt(PMsg::UsageStatFavorite).into_owned(), favourite),
            (
                pt(PMsg::UsageStatTotal).into_owned(),
                crate::content::token_count_u64(stats.total_tokens),
            ),
        ),
        (
            (
                pt(PMsg::UsageStatRequests).into_owned(),
                stats.total_requests.to_string(),
            ),
            (
                pt(PMsg::UsageStatLongestStreak).into_owned(),
                match stats.daily.is_empty() {
                    true => "—".to_string(),
                    false => t(Msg::StatsDays { n: longest }).into_owned(),
                },
            ),
        ),
    ];
    if !stats.daily.is_empty() {
        rows.push((
            (
                pt(PMsg::UsageStatActiveDays).into_owned(),
                format!("{active} / {}", stats.daily.len()),
            ),
            (
                pt(PMsg::UsageStatCurrentStreak).into_owned(),
                t(Msg::StatsDays { n: current }).into_owned(),
            ),
        ));
        rows.push((
            (
                pt(PMsg::UsageStatMostActive).into_owned(),
                busiest.unwrap_or_else(|| "—".to_string()),
            ),
            (String::new(), String::new()),
        ));
    }
    out.extend(two_columns(rows));
    out
}

/// The longest run of working days in the span, and the run it ends on.
///
/// The second is not the first: a person wants to know both "how long have I
/// kept this up" and "how long did I ever". Counted oldest-first, which is the
/// order the days arrive in, so the run at the end is the run that is still
/// going.
fn streaks(daily: &[atomcode_host_api::DayUse]) -> (usize, usize) {
    let mut longest = 0;
    let mut run = 0;
    for day in daily {
        run = match day.tokens > 0 {
            true => run + 1,
            false => 0,
        };
        longest = longest.max(run);
    }
    (longest, run)
}

/// A date the service left empty, said as such.
///
/// An unactivated claim has no date. Printing the empty string would leave
/// `领取  · 到期 2036-07-30`, which reads as a rendering fault rather than as
/// the thing it is.
fn blank_as_unknown(text: &str) -> &str {
    match text.is_empty() {
        true => "—",
        false => text,
    }
}

/// How wide the bar itself is drawn, in cells.
///
/// Fixed rather than a share of the panel: two bars of different widths cannot
/// be compared by eye, and comparing them is the only reason to draw two.
const BAR_CELLS: usize = 28;

/// One bar and the words beside it.
///
/// Filled with a block and unfilled with the same block in the muted colour, so
/// the pair reads as one track at any terminal that draws colour, and as a
/// solid run at one that does not. The share is clamped and rounded down: a bar
/// that showed a full track at 99% would say the thing it is there to warn about
/// has already happened.
fn usage_bar(share: f32, about: &str, spent: bool, w: usize, caps: crate::caps::Caps) -> Line {
    use crate::caps::Glyph;
    let filled = ((share.clamp(0.0, 1.0) * BAR_CELLS as f32) as usize).min(BAR_CELLS);
    // Two characters, not one character in two colours. A track drawn in the
    // same block as its fill says nothing on a terminal with no colour — and
    // says nothing in a transcript either, which is where this was caught.
    let full = caps.g(Glyph::Thumb);
    let empty = if caps.unicode { "░" } else { "-" };
    let mut spans = vec![Span::styled("  ".to_string(), Style::new())];
    if filled > 0 {
        let ink = match spent {
            true => theme::fg(Role::Error),
            false => theme::fg(Role::Accent),
        };
        spans.push(Span::styled(full.repeat(filled), ink));
    }
    if filled < BAR_CELLS {
        spans.push(Span::styled(
            empty.repeat(BAR_CELLS - filled),
            theme::fg(Role::Border),
        ));
    }
    spans.push(Span::styled(format!("  {about}"), theme::fg(Role::Muted)));
    Line::from_spans(spans).truncate(w)
}

/// How many rows tall the day chart's plot is, and how many columns wide.
///
/// Both fixed, for the reason [`BAR_CELLS`] is: a chart that changed width with
/// the panel could not be compared with the one you looked at yesterday, and
/// every row this panel draws is truncated to its rect rather than reflowed
/// into it — so the width is a property of the chart, not of the screen. It
/// also keeps [`rows_for`] width-free, which is what lets the panel's height be
/// computed once.
const CHART_ROWS: usize = 6;
const CHART_CELLS: usize = 52;
/// How wide the gutter of y-axis labels is, in cells. The classic front end's
/// figure: wide enough for `216.6m`, and the same on every row — a gutter that
/// changed width between a labelled row and a blank one would make the plot
/// jitter sideways as the eye went down it.
const AXIS_CELLS: usize = 7;

/// How many dots a cell holds, and which bit each one is.
///
/// Braille is the only cell in a terminal font that addresses more than one
/// point, which is what a line chart needs: a block can say "this row is
/// filled", it cannot say "the line passes a quarter of the way down". Eight
/// dots to a cell puts the plot at 88 × 24 where blocks would give 44 × 6.
///
/// The bit layout is the one Unicode fixed, not one chosen here: the fourth row
/// of dots was added to the standard after the first three, so its bits sit
/// above the others instead of continuing the run.
const DOT_ROWS: usize = 4;
const DOT_COLS: usize = 2;
const DOTS: [[u8; DOT_COLS]; DOT_ROWS] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

/// The day series as a plot with an axis to read numbers off.
///
/// The first version of this page drew one row of blocks and said the peak in
/// words beside it. That answers "is it climbing"; it does not answer "how much
/// was that spike" or "when", which is what the classic front end's plot
/// answered and what this is here to carry over. An axis is the difference
/// between a shape and a measurement.
///
/// **More days than columns are averaged into the columns, not dropped.** A
/// chart that silently showed the last 44 of 90 days would answer a different
/// question from the one the heading asks, and it would answer it without
/// saying so. The dates under the floor are taken from the columns themselves,
/// so a tick always sits over the day it names.
fn day_chart(
    daily: &[atomcode_host_api::DayUse],
    series: &[atomcode_host_api::ModelSeries],
) -> Vec<UsageLine> {
    // One line per model when the service broke the days down, and one line for
    // the total when it did not. Not both: two answers to "how much on the
    // 19th" drawn over each other is a chart a reader has to be told how to
    // read, and the total is the sum of the lines already there.
    let lines: Vec<&[u64]> = match series.is_empty() {
        false => series.iter().map(|s| s.daily.as_slice()).collect(),
        true => Vec::new(),
    };
    let totals: Vec<u64> = daily.iter().map(|d| d.tokens).collect();
    let lines: Vec<&[u64]> = match lines.is_empty() {
        true => vec![totals.as_slice()],
        false => lines,
    };
    let split = !series.is_empty();

    // One scale for every line, or they cannot be compared — which is the whole
    // reason to draw them on one chart.
    let peak = lines
        .iter()
        .flat_map(|line| line.iter().copied())
        .max()
        .unwrap_or(0);
    if peak == 0 {
        return vec![UsageLine::Note(t(Msg::StatsNoneInPeriod).into_owned())];
    }
    let dots_wide = CHART_CELLS * DOT_COLS;
    let dots_tall = CHART_ROWS * DOT_ROWS;

    let mut dots = vec![0u8; CHART_CELLS * CHART_ROWS];
    let mut ink = vec![NO_SERIES; CHART_CELLS * CHART_ROWS];
    for (which, line) in lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        // Sampled at the dot, not at the day: the plot is 104 dots across and
        // the series is however long it is, so each dot asks the series what it
        // was at that point. Nearest rather than averaged, which is what the
        // classic front end does — a line chart draws where the series *was*,
        // and an average of three days is a value it never had.
        let sample = |dx: usize| -> usize {
            let at = match line.len() {
                1 => 0,
                n => dx * (n - 1) / (dots_wide - 1).max(1),
            };
            let filled = ((line[at] as u128 * (dots_tall - 1) as u128) / peak as u128) as usize;
            (dots_tall - 1).saturating_sub(filled)
        };
        let owner = match split {
            true => u8::try_from(which).unwrap_or(NO_SERIES),
            false => NO_SERIES,
        };
        // A connected line, not a scatter: every dot column is joined to the one
        // before it, so a climb is a stroke. Drawing only the points leaves a
        // rise as two marks with a gap between them, which at this width reads
        // as noise.
        let mut previous = sample(0);
        let mark = |dx: usize, dy: usize, dots: &mut Vec<u8>, ink: &mut Vec<u8>| {
            let cell = (dy / DOT_ROWS) * CHART_CELLS + dx / DOT_COLS;
            dots[cell] |= DOTS[dy % DOT_ROWS][dx % DOT_COLS];
            // First one to reach a cell keeps it. The lines are in size order,
            // so the colour of a crossing is the bigger model's — stable, which
            // is what a legend needs, rather than whichever was drawn last.
            if ink[cell] == NO_SERIES {
                ink[cell] = owner;
            }
        };
        mark(0, previous, &mut dots, &mut ink);
        for dx in 1..dots_wide {
            let here = sample(dx);
            for dy in previous.min(here)..=previous.max(here) {
                mark(dx, dy, &mut dots, &mut ink);
            }
            previous = here;
        }
    }

    let mut out = Vec::new();
    for row in 0..CHART_ROWS {
        // The bottom row *is* the floor: the flat run of dots along it is the
        // line at zero, not a rule drawn under the chart. Labelled every other
        // row above it, at the fraction of the peak that row stands for.
        let label = match (row + 1 == CHART_ROWS, row % 2) {
            (true, _) => "0".to_string(),
            (false, 0) => crate::content::token_count_u64(
                (peak as u128 * (CHART_ROWS - 1 - row) as u128 / (CHART_ROWS - 1) as u128) as u64,
            ),
            _ => String::new(),
        };
        let span = row * CHART_CELLS..(row + 1) * CHART_CELLS;
        out.push(UsageLine::ChartRow {
            axis: pad_left(&label, AXIS_CELLS),
            dots: dots[span.clone()].to_vec(),
            ink: ink[span].to_vec(),
        });
    }
    out.push(UsageLine::ChartDates {
        gutter: AXIS_CELLS,
        text: date_ticks(daily),
    });
    out
}

/// A cell no series claimed — drawn in the ordinary chart ink.
const NO_SERIES: u8 = u8::MAX;

/// How wide one day of the calendar is drawn, and how wide the weekday gutter
/// beside it is. Both the classic front end's: four cells a day makes sixty
/// days a grid you can pick a week out of, and adjacent cells join into a solid
/// block rather than a row of dots.
const DAY_CELLS: usize = 4;
const WEEKDAY_CELLS: usize = 4;
/// Sunday first, which is where the month headers are anchored from.
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Days since 1970-01-01 for a proleptic-Gregorian date (Howard Hinnant's
/// algorithm).
///
/// Here rather than from a date crate because this is the whole of what the
/// calendar needs — which weekday a date is and which week it falls in — and a
/// dependency for two arithmetic expressions is a dependency to keep in step
/// with for no return.
fn epoch_day(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DD`, or nothing. A date the service worded differently is skipped
/// rather than guessed at.
fn ymd(text: &str) -> Option<(i64, u32, u32)> {
    let mut parts = text.split('-');
    let y = parts.next()?.parse().ok()?;
    let m = parts.next()?.parse().ok()?;
    let d = parts.next()?.parse().ok()?;
    Some((y, m, d))
}

/// 1970-01-01 was a Thursday, so `(epoch + 4) mod 7` counts from Sunday.
fn weekday(epoch: i64) -> usize {
    (((epoch % 7) + 4).rem_euclid(7)) as usize
}

/// Which step of the ramp a day's tokens land on, against the busiest day.
///
/// Zero keeps step zero — "nothing happened" is a step of its own and must not
/// round up into "a little happened". Everything else lands on 1..=5, so the
/// quietest working day is still visibly a working day.
fn heat_levels(daily: &[u64]) -> Vec<u8> {
    let peak = daily.iter().copied().max().unwrap_or(0);
    daily
        .iter()
        .map(|value| match (peak, value) {
            (0, _) | (_, 0) => 0,
            (peak, value) => {
                let steps = f64::from(crate::theme::HEAT - 1);
                (((*value as f64 / peak as f64) * steps).ceil() as u8)
                    .clamp(1, crate::theme::HEAT - 1)
            }
        })
        .collect()
}

/// The calendar: a month header, then one row per weekday.
///
/// Weeks run down the columns the way every contribution graph does, because
/// the question it answers is "which days do I work" and that reads across a
/// row. Days outside the span stay blank so the grid keeps the ragged ends the
/// months actually have.
fn heat_calendar(daily: &[atomcode_host_api::DayUse]) -> Vec<UsageLine> {
    let levels = heat_levels(&daily.iter().map(|d| d.tokens).collect::<Vec<_>>());
    let dated: Vec<(i64, u8, u32)> = daily
        .iter()
        .zip(levels)
        .filter_map(|(day, level)| {
            let (y, m, d) = ymd(&day.date)?;
            Some((epoch_day(y, m, d), level, m))
        })
        .collect();
    // Anchored on the earliest date across the whole set, not on the first
    // entry: the service is not promised to be sorted, and a day older than the
    // first would land in a negative column.
    let Some(first) = dated.iter().map(|(epoch, _, _)| *epoch).min() else {
        return Vec::new();
    };
    let start = first - weekday(first) as i64;
    let column = |epoch: i64| ((epoch - start) / 7) as usize;
    let columns = dated
        .iter()
        .map(|(epoch, _, _)| column(*epoch))
        .max()
        .unwrap_or(0)
        + 1;

    let mut grid: Vec<Option<u8>> = vec![None; columns * 7];
    // Where each month first appears, for the header above the grid.
    let mut month_at: Vec<(usize, u32)> = Vec::new();
    let mut previous = 0u32;
    for (epoch, level, month) in &dated {
        grid[weekday(*epoch) * columns + column(*epoch)] = Some(*level);
        if *month != previous {
            month_at.push((column(*epoch), *month));
            previous = *month;
        }
    }
    month_at.sort_by_key(|(col, _)| *col);

    let mut header = vec![' '; columns * DAY_CELLS];
    for (i, (col, month)) in month_at.iter().enumerate() {
        let name = MONTHS[(*month as usize).saturating_sub(1).min(11)];
        let at = col * DAY_CELLS;
        // Room to the next month, or to the end. A name that would not fit
        // before the next one is left out rather than clipped: half a month
        // name over the wrong column says less than nothing there.
        let until = match month_at.get(i + 1) {
            Some((next, _)) => (next * DAY_CELLS).saturating_sub(1),
            None => header.len(),
        };
        if until.saturating_sub(at) < name.len() {
            continue;
        }
        for (j, c) in name.chars().enumerate() {
            if at + j < header.len() {
                header[at + j] = c;
            }
        }
    }

    let mut out = vec![UsageLine::Note(format!(
        "{}{}",
        " ".repeat(WEEKDAY_CELLS),
        header.into_iter().collect::<String>().trim_end()
    ))];
    out.extend((0..7).map(|row| UsageLine::Heat {
        label: pad_right(WEEKDAYS[row], WEEKDAY_CELLS),
        cells: grid[row * columns..(row + 1) * columns].to_vec(),
    }));
    out.push(UsageLine::Gap);
    out.push(UsageLine::HeatKey {
        less: crate::i18n::product::t(crate::i18n::product::Msg::UsageHeatLess).into_owned(),
        more: crate::i18n::product::t(crate::i18n::product::Msg::UsageHeatMore).into_owned(),
    });
    out
}

/// One weekday's row: its name, then a block per week at that week's shade.
fn heat_row(label: &str, cells: &[Option<u8>], w: usize) -> Line {
    let mut spans = vec![Span::styled(format!("  {label}"), theme::fg(Role::Muted))];
    // Runs of one shade become one span: the same picture, far fewer spans.
    let mut run = 0usize;
    let mut shade: Option<Option<u8>> = None;
    let flush = |shade: Option<Option<u8>>, run: usize, spans: &mut Vec<Span>| {
        if run == 0 {
            return;
        }
        let cells = DAY_CELLS * run;
        match shade {
            Some(Some(level)) => spans.push(Span::styled(
                "█".repeat(cells),
                theme::fg(Role::Heat(level)),
            )),
            _ => spans.push(Span::raw(" ".repeat(cells))),
        }
    };
    for cell in cells {
        if shade != Some(*cell) {
            flush(shade, run, &mut spans);
            shade = Some(*cell);
            run = 0;
        }
        run += 1;
    }
    flush(shade, run, &mut spans);
    Line::from_spans(spans).truncate(w)
}

/// The ramp itself, so a shade can be read back as "more" or "less".
///
/// The empty step is left out: it means "a day with nothing on it", and putting
/// it in a scale of amounts invites reading it as the smallest amount.
fn heat_key(less: &str, more: &str, w: usize) -> Line {
    let mut spans = vec![Span::styled(format!("  {less} "), theme::fg(Role::Muted))];
    for level in 1..crate::theme::HEAT {
        spans.push(Span::styled("██".to_string(), theme::fg(Role::Heat(level))));
    }
    spans.push(Span::styled(format!(" {more}"), theme::fg(Role::Muted)));
    Line::from_spans(spans).truncate(w)
}

/// The Stats tab's own row of pages, drawn under the panel's.
///
/// Lit the same way the page tabs are, because it means the same thing — this
/// is the one showing — and a panel with two ways of saying "selected" is a
/// panel a person has to learn twice.
fn pages_line(at: crate::settings::StatsPage, w: usize) -> Line {
    Line::from_spans(pages_parts(at).0).truncate(w)
}

/// The inner row's spans **and** where each page sits in columns.
///
/// One function for both, for the reason [`header_parts`] is one: a hit test
/// with its own arithmetic is a click that lands on the page beside the one
/// under the pointer, the first time a label changes length. The ranges do not
/// depend on which page is showing — lighting one changes its style, not its
/// width.
fn pages_parts(
    at: crate::settings::StatsPage,
) -> (Vec<Span>, Vec<(crate::settings::StatsPage, usize, usize)>) {
    let mut spans = vec![Span::raw("    ")];
    let mut ranges = Vec::new();
    let mut col = 4;
    for (i, page) in crate::settings::StatsPage::ALL.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
            col += 2;
        }
        let style = match *page == at {
            true => theme::bg(Role::PanelSelBg).under(theme::fg(Role::PanelFg)),
            false => theme::fg(Role::Muted),
        };
        let text = format!(" {} ", page.label());
        let cells = width::str_width(&text);
        ranges.push((*page, col, col + cells));
        col += cells;
        spans.push(Span::styled(text, style));
    }
    (spans, ranges)
}

/// Which inner page is under this cell of the inner tab row.
pub fn stats_page_at(col: usize) -> Option<crate::settings::StatsPage> {
    pages_parts(crate::settings::StatsPage::ALL[0])
        .1
        .into_iter()
        .find(|(_, from, to)| (*from..*to).contains(&col))
        .map(|(page, _, _)| page)
}

/// One configuration file: found or not, what it is for, and where.
///
/// The tick and the cross come through [`Caps`] like every other mark, so a
/// terminal without them gets `ok` and `--` rather than two boxes — and the
/// colour is the second answer, not the only one: a person reading a
/// transcript of this page has no colour and still has to be able to tell.
fn file_line(
    present: bool,
    label: &str,
    path: &str,
    same_as: Option<&str>,
    w: usize,
    caps: crate::caps::Caps,
) -> Line {
    use crate::caps::Glyph;
    // Missing is not failing: every one of these files is optional, and an
    // `✗` read as something being broken. The empty circle says "not there"
    // without saying "wrong".
    let (mark, ink) = match present {
        true => (caps.g(Glyph::Ok), theme::fg(Role::Success)),
        false => (caps.g(Glyph::Hollow), theme::fg(Role::Muted)),
    };
    if let Some(other) = same_as {
        return Line::from_spans(vec![
            Span::styled(format!("    {mark} "), ink),
            Span::styled(pad_right(label, 14), theme::fg(Role::Muted)),
            Span::styled(
                t(Msg::SourceSameFileAs { label: other }).into_owned(),
                theme::fg(Role::Muted),
            ),
        ])
        .truncate(w);
    }
    let mut spans = vec![
        Span::styled(format!("    {mark} "), ink),
        Span::styled(pad_right(label, 14), theme::fg(Role::Muted)),
        Span::raw(crate::text::collapse_home(path)),
    ];
    if !present {
        spans.push(Span::styled(
            t(Msg::SettingsNotFound).into_owned(),
            theme::fg(Role::Muted),
        ));
    }
    Line::from_spans(spans).truncate(w)
}

/// One figure: what it is called, and what it says.
type Figure = (String, String);

/// Pairs of label/value, two pairs to a row, each column lined up with itself.
///
/// The right column starts at a fixed distance from the left rather than from
/// the longest left value, so the two columns stay put as the figures change
/// under them — a column that moved when a number got a digit longer would be a
/// column a reader re-finds every time the page refreshes.
fn two_columns(rows: Vec<(Figure, Figure)>) -> Vec<UsageLine> {
    const COLUMN: usize = 34;
    let widest = |pick: fn(&(Figure, Figure)) -> &String| {
        rows.iter()
            .map(|row| width::str_width(pick(row)))
            .max()
            .unwrap_or(0)
    };
    let left = widest(|row| &row.0 .0);
    let right = widest(|row| &row.1 .0);
    rows.into_iter()
        .map(|((left_label, left_value), (right_label, right_value))| {
            let mut text = format!("{}{}", pad_right(&left_label, left + 2), left_value);
            if !right_label.is_empty() {
                text = format!(
                    "{}{}{}",
                    pad_right(&text, COLUMN),
                    pad_right(&right_label, right + 2),
                    right_value
                );
            }
            UsageLine::Columns { text }
        })
        .collect()
}

/// `01:02:03` — the countdown the classic front end shows.
///
/// Seconds and not "about an hour": this is the number a person watches when
/// they are waiting for a window to come back, and rounding it to the nearest
/// hour makes the last minute of the wait look like the first.
fn countdown(seconds: i64) -> String {
    let seconds = seconds.max(0);
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

/// The dates under the plot, laid into the plot's own columns.
///
/// Up to five ticks. The ends carry the full date because the year is context
/// the rest of the page does not repeat; the ones between carry `MM-DD`, which
/// is what fits. A tick that would land on the one before it is **pushed right**
/// rather than dropped — it still points at a later day than its neighbour,
/// which is the ordering a reader actually uses the axis for.
fn date_ticks(daily: &[atomcode_host_api::DayUse]) -> String {
    let n = daily.len();
    if n == 1 {
        return daily[0].date.clone();
    }
    let mut buf: Vec<char> = vec![' '; CHART_CELLS];
    let mut used = 0usize;
    let ticks = n.clamp(2, 5);
    for k in 0..ticks {
        let at = k * (n - 1) / (ticks - 1);
        let date = daily[at].date.as_str();
        let last = k + 1 == ticks;
        let label: String = match k == 0 || last {
            true => date.to_string(),
            false => date.get(5..).unwrap_or(date).to_string(),
        };
        let cells = label.chars().count();
        let start = if k == 0 {
            0
        } else if last {
            CHART_CELLS.saturating_sub(cells)
        } else {
            (at * CHART_CELLS.saturating_sub(1) / (n - 1))
                .saturating_sub(cells / 2)
                .min(CHART_CELLS.saturating_sub(cells))
                .max(used)
        };
        for (j, c) in label.chars().enumerate() {
            if start + j < CHART_CELLS {
                buf[start + j] = c;
            }
        }
        used = (start + cells + 1).min(CHART_CELLS);
    }
    buf.into_iter().collect::<String>().trim_end().to_string()
}

/// Per-model spend as an aligned table — the classic front end's, column for
/// column: name, tokens, requests, share.
///
/// Columns rather than a bar each: the numbers are what this section is for,
/// and four numbers read off a column are four comparisons where four bars are
/// one. The day chart above carries the picture.
///
/// The widths are fixed rather than measured from the names, so the columns sit
/// where they sat yesterday. A name too long for its column is elided in the
/// middle — the tail of a model name is where its version is, and that is the
/// half a person is telling two of them apart by.
fn model_table(models: &[atomcode_host_api::ModelUse], total: u64) -> Vec<UsageLine> {
    const NAME_CELLS: usize = 26;
    const TOKEN_CELLS: usize = 10;
    const CALL_CELLS: usize = 9;
    const SHARE_CELLS: usize = 7;
    let lay = |name: &str, tokens: &str, calls: &str, share: &str| {
        format!(
            "{}{}{}{}",
            pad_right(name, NAME_CELLS),
            pad_left(tokens, TOKEN_CELLS),
            pad_left(calls, CALL_CELLS),
            pad_left(share, SHARE_CELLS),
        )
    };
    let mut out = vec![UsageLine::Cols {
        text: lay(
            &crate::i18n::product::t(crate::i18n::product::Msg::ProviderPanelFieldModel),
            &t(Msg::StatsColTokens),
            &t(Msg::StatsColRequests),
            &t(Msg::StatsColShare),
        ),
        head: true,
        mark: None,
    }];
    out.extend(models.iter().enumerate().map(|(which, model)| {
        let share = match total {
            0 => 0.0,
            t => model.tokens as f64 / t as f64 * 100.0,
        };
        UsageLine::Cols {
            text: lay(
                &width::elide_middle(&model.name, NAME_CELLS - 1),
                &crate::content::token_count_u64(model.tokens),
                &model.requests.to_string(),
                &format!("{share:.0}%"),
            ),
            head: false,
            // The dot is the legend. It is the same index the chart coloured
            // the line by, which is the whole reason the series arrive in the
            // order the table is in.
            mark: Some(u8::try_from(which).unwrap_or(NO_SERIES)),
        }
    }));
    out
}

/// Pad to `cells` display columns, text at the left.
fn pad_right(text: &str, cells: usize) -> String {
    let have = width::str_width(text);
    format!("{text}{}", " ".repeat(cells.saturating_sub(have)))
}

/// Pad to `cells` display columns, text at the right — for a column of numbers,
/// where the digits have to line up or the column is decoration.
fn pad_left(text: &str, cells: usize) -> String {
    let have = width::str_width(text);
    format!("{}{text}", " ".repeat(cells.saturating_sub(have)))
}

/// One plot row: the gutter, then the line where it passes through this row.
///
/// Braille when the terminal has it, and `'` / `:` / `.` when it does not —
/// three ASCII cells for "high in this row", "through it" and "low in it",
/// which keeps the line readable as a line at one eighth the resolution. The
/// axis beside it is what makes even that much readable: the shape degrades,
/// the numbers do not.
///
/// Runs of one colour become one span rather than one span per cell: the same
/// picture, a fifth of the spans, and a diff of the frame that reads.
fn chart_row(axis: &str, dots: &[u8], ink: &[u8], w: usize, caps: crate::caps::Caps) -> Line {
    let mut spans = vec![Span::styled(format!("  {axis} "), theme::fg(Role::Muted))];
    let mut run = String::new();
    let mut run_ink = NO_SERIES;
    for (cell, mask) in dots.iter().enumerate() {
        let here = ink.get(cell).copied().unwrap_or(NO_SERIES);
        if here != run_ink && !run.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut run), series_ink(run_ink)));
        }
        run_ink = here;
        run.push(dot_cell(*mask, caps));
    }
    if !run.is_empty() {
        spans.push(Span::styled(run, series_ink(run_ink)));
    }
    Line::from_spans(spans).truncate(w)
}

/// The ink a chart cell is drawn in: its series' colour, or the page's accent
/// when the chart is not split by model.
fn series_ink(which: u8) -> Style {
    match which {
        NO_SERIES => theme::fg(Role::Accent),
        n => theme::fg(Role::Series(n % crate::theme::SERIES)),
    }
}

/// One cell of the plot, at whatever resolution the terminal has.
fn dot_cell(mask: u8, caps: crate::caps::Caps) -> char {
    if mask == 0 {
        return ' ';
    }
    if caps.unicode {
        return char::from_u32(0x2800 + u32::from(mask)).unwrap_or(' ');
    }
    // Which half of the cell the line is in, as one ASCII character.
    let high = mask & (DOTS[0][0] | DOTS[0][1] | DOTS[1][0] | DOTS[1][1]) != 0;
    let low = mask & (DOTS[2][0] | DOTS[2][1] | DOTS[3][0] | DOTS[3][1]) != 0;
    match (high, low) {
        (true, true) => ':',
        (true, false) => '\'',
        _ => '.',
    }
}

/// One row of the per-model table, with the dot that ties it to its line.
fn table_row(text: &str, head: bool, mark: Option<u8>, w: usize) -> Line {
    let (dot, ink) = match mark {
        Some(which) => ("● ", series_ink(which)),
        None => ("  ", Style::new()),
    };
    let rest = match head {
        true => theme::fg(Role::Muted),
        false => Style::new(),
    };
    Line::from_spans(vec![
        Span::styled(format!("  {dot}"), ink),
        Span::styled(text.to_string(), rest),
    ])
    .truncate(w)
}

/// One setting's row: the label, then the value, then when a change lands.
fn setting_line(
    settings: &SettingsView,
    panel: &Panel,
    index: usize,
    w: usize,
    caps: crate::caps::Caps,
) -> Line {
    let shown = settings.matching(&panel.query);
    let Some(row) = shown.get(index) else {
        return Line::empty();
    };
    let here = panel.is_pointed_at(index);
    let base = if here {
        theme::bg(Role::PanelSelBg).under(theme::fg(Role::PanelFg))
    } else {
        Style::new()
    };
    // The label column is as wide as the longest label that fits, so the values
    // line up in a column of their own — a list of key/value pairs read as a
    // column is the whole point of a list like this.
    let label_room = w
        .saturating_sub(LEAD)
        .saturating_sub(2)
        .clamp(LABEL_MIN, LABEL_MAX);
    let label = width::take_width(&row.label, label_room);
    let pad = label_room.saturating_sub(width::str_width(&label));

    let mut spans = vec![Span::styled(
        if here {
            // The glyph comes from the frame's caps, never from `Caps::detect()`:
            // a render that read the environment would be right on the machine
            // that wrote it and silently wrong on the user's, and it would make
            // the whole test loop depend on `TERM`.
            format!("{} ", caps.g(crate::caps::Glyph::Pointer))
        } else {
            "  ".to_string()
        },
        base,
    )];
    spans.push(Span::styled(label, base));
    spans.push(Span::styled(" ".repeat(pad + 2), base));
    spans.push(Span::styled(
        value_text(row),
        if here { base } else { theme::fg(Role::Accent) },
    ));
    if here {
        if let Some(hint) = kind_hint(&row.kind) {
            spans.push(Span::styled(format!("  {hint}"), base));
        }
        spans.push(Span::styled(format!("  · {}", row.applies.say()), base));
    }
    pad_to(Line::from_spans(spans), w, base)
}

/// What the value column says.
///
/// An unset optional setting shows the word for "unset" rather than nothing: an
/// empty column beside a label reads as a setting that failed to load, and the
/// three-stage cycle is exactly what a person needs to see to know a third
/// state exists.
fn value_text(row: &crate::settings::SettingRow) -> String {
    if row.value.is_empty() {
        match row.kind {
            SettingKind::OptionalBoolean => "auto".to_string(),
            _ => t(Msg::SettingUnset).into_owned(),
        }
    } else {
        row.value.clone()
    }
}

/// A short word for the gesture, shown only on the pointed-at row.
///
/// No `←→` for the choice kinds. There never was: nothing bound left and right
/// to the value, so the hint named a key that did nothing — and now that they
/// switch pages, it would name a key that does something else. A hint is a
/// promise about what a key does, and the only key that changes a value here is
/// the return key.
fn kind_hint(kind: &SettingKind) -> Option<String> {
    Some(
        match kind {
            SettingKind::Boolean => t(Msg::SettingHintToggle),
            SettingKind::OptionalBoolean | SettingKind::Choice(_) => t(Msg::SettingHintToggle),
            SettingKind::Integer { .. } | SettingKind::Text => t(Msg::SettingHintEdit),
        }
        .into_owned(),
    )
}

/// What the legend says, which depends on what the keys would do right now.
///
/// No longer brands a key for the search box: there is none. Typing goes to the
/// box, so the legend says what Escape would do *instead* — the only thing about
/// the box a person has to be told.
fn legend(panel: &Panel) -> Vec<(String, String)> {
    if panel.editing.is_some() {
        return vec![
            ("⏎".into(), t(Msg::LegendSave).into_owned()),
            ("esc".into(), t(Msg::LegendCancel).into_owned()),
        ];
    }
    // The pages that are read rather than filtered say how to leave them.
    //
    // Written because leaving one stopped working: the arrows walked the inner
    // row of tabs for a day and a person who had been moving along the pages
    // with them arrived at Stats and could only cycle its two. The keys were
    // put back, and the way out is now on the screen — which is the part that
    // would have made the dead end survivable while it lasted.
    if panel.tab != crate::settings::Tab::Config {
        let mut out = vec![("←→".into(), t(Msg::LegendChangePage).into_owned())];
        if panel.tab.pages().is_some() {
            out.push(("↑↓".into(), t(Msg::LegendPagesHere).into_owned()));
            out.push((
                // A key named in words rather than drawn: there is no one glyph
                // for pgup/pgdn that every terminal has — so the *name* is a
                // line in the table too.
                t(Msg::LegendPageKeys).into_owned(),
                t(Msg::LegendScroll).into_owned(),
            ));
        } else {
            out.push(("↑↓".into(), t(Msg::LegendScroll).into_owned()));
        }
        out.push(("esc".into(), t(Msg::LegendClose).into_owned()));
        return out;
    }
    if panel.pending_reset.is_some() {
        // Says what the next press does, because that is the only thing about
        // this state a person has to know — and it is the press that throws
        // something away.
        return vec![
            ("^d".into(), t(Msg::LegendPressAgainToReset).into_owned()),
            (
                t(Msg::LegendAnyOtherKey).into_owned(),
                t(Msg::LegendCancel).into_owned(),
            ),
        ];
    }
    let mut out = vec![
        ("↑↓".into(), t(Msg::LegendSelect).into_owned()),
        ("⏎".into(), t(Msg::LegendEdit).into_owned()),
        ("^d".into(), t(Msg::LegendRestoreDefault).into_owned()),
    ];
    if !panel.query.is_empty() {
        out.push(("esc".into(), t(Msg::LegendClearSearch).into_owned()));
    }
    out.push(("esc".into(), t(Msg::LegendClose).into_owned()));
    out
}

/// Which screen row each setting is on, for a click to read.
///
/// Built by the same [`layout`] the frame used, so a click and the row it lights
/// up cannot come from two different arrangements of one panel.
pub struct Geometry {
    rows: Vec<Option<usize>>,
    header: Option<usize>,
    pages: Option<usize>,
}

impl Geometry {
    /// Which setting is on this screen row, if one is.
    ///
    /// `row` is measured from the top of the panel's rect, which is what the
    /// host knows and what a click carries.
    pub fn setting_at(&self, row: usize) -> Option<usize> {
        self.rows.get(row).copied().flatten()
    }

    pub fn header_row(&self) -> Option<usize> {
        self.header
    }

    /// Which screen row carries the inner tabs, when the page has them.
    pub fn pages_row(&self) -> Option<usize> {
        self.pages
    }
}

/// The layout the panel drew, for the host to read a click against.
pub fn geometry(moment: &Moment, vp: &Viewport<'_>) -> Geometry {
    let Some(panel) = moment.settings_panel.as_ref() else {
        return Geometry {
            rows: Vec::new(),
            header: None,
            pages: None,
        };
    };
    let rows = if vp.rect.w == 0 || vp.rect.h == 0 {
        Vec::new()
    } else {
        layout(
            &moment.settings,
            panel,
            moment.usage.as_ref(),
            moment.status.as_ref(),
            festive(moment, vp.rect.w as usize),
            vp.rect.w as usize,
            vp.rect.h as usize,
        )
    };
    Geometry {
        header: rows.iter().position(|row| matches!(row, Row::Header)),
        pages: rows.iter().position(|row| matches!(row, Row::Pages { .. })),
        rows: rows
            .iter()
            .map(|r| match r {
                Row::Setting { index } => Some(*index),
                // An edit in progress is not clickable: the keyboard is already
                // in it, and a click on it would only move the highlight under
                // the person's hands.
                _ => None,
            })
            .collect(),
    }
}

/// One line of the panel's own prose, for the states a caller wants to test
/// without composing a frame.
pub fn value_column(row: &crate::settings::SettingRow) -> String {
    value_text(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_config_lists_follow_selection_and_keep_click_indices() {
        let settings = SettingsView::new(
            (0..60)
                .map(|i| {
                    row(
                        &format!("setting.{i}"),
                        &format!("Setting {i}"),
                        "true",
                        SettingKind::Boolean,
                    )
                })
                .collect(),
        );
        let mut panel = Panel::new();
        for h in [6, 10, 24, 50] {
            for cursor in [0, 1, 20, 59, 30, 0] {
                panel.cursor = cursor;
                let rows = layout(&settings, &panel, None, None, Vec::new(), 80, h);
                assert!(rows.len() <= h);
                assert!(
                    rows.iter()
                        .any(|r| matches!(r, Row::Setting { index } if *index == cursor)),
                    "cursor {cursor} at height {h}"
                );
                assert!(rows.iter().any(|r| matches!(r, Row::Scroll { .. })));
                let m = moment(Some(panel.clone()), settings.clone());
                let vp = Viewport::new(
                    Rect {
                        x: 0,
                        y: 0,
                        w: 80,
                        h: h as u16,
                    },
                    &m,
                );
                let geom = geometry(&m, &vp);
                for (y, row) in rows.iter().enumerate() {
                    if let Row::Setting { index } = row {
                        assert_eq!(geom.setting_at(y), Some(*index));
                    }
                }
            }
        }
        panel.cursor = 0;
        for key in [
            Key::PageDown,
            Key::PageDown,
            Key::Down,
            Key::Up,
            Key::PageUp,
        ] {
            crate::settings::key(&settings, &mut panel, crate::surface::KeyPress::plain(key));
            let rows = layout(&settings, &panel, None, None, Vec::new(), 80, 10);
            assert!(rows
                .iter()
                .any(|r| matches!(r, Row::Setting { index } if *index == panel.cursor)));
        }
        panel.cursor = 0;
        panel.query = "Setting 59".into();
        let rows = layout(&settings, &panel, None, None, Vec::new(), 80, 10);
        assert!(rows.iter().any(|r| matches!(r, Row::Setting { index: 0 })));
    }
    #[test]
    fn source_details_show_loaded_state_without_hiding_the_path() {
        use atomcode_host_api::{SourceFile, SourceGroup};
        let page = crate::settings::StatusPage {
            sources: vec![SourceGroup {
                summary: None,
                label: "Instructions".into(),
                files: vec![SourceFile {
                    label: "Project".into(),
                    path: "/work/AGENTS.md".into(),
                    present: true,
                    detail: Some("loaded; disk changed, resume to refresh".into()),
                }],
            }],
            ..Default::default()
        };
        let shown = status_text(&page);
        assert!(shown.contains("/work/AGENTS.md"));
        assert!(shown.contains("loaded; disk changed"));
        let rows = status_lines(Some(&page));
        assert!(rows
            .iter()
            .any(|row| matches!(row, UsageLine::Note(note) if note.contains("disk changed"))));
    }

    #[test]
    fn shortcut_capture_is_visible_and_hides_catalog_click_targets() {
        let view = SettingsView::new(vec![row(
            crate::settings::NEWLINE_KEYS,
            "Newline",
            "default",
            SettingKind::Text,
        )]);
        let mut panel = Panel::new();
        crate::settings::key(
            &view,
            &mut panel,
            crate::surface::KeyPress::plain(Key::Enter),
        );
        crate::settings::key(
            &view,
            &mut panel,
            crate::surface::KeyPress::plain(Key::Enter),
        );
        crate::settings::key(
            &view,
            &mut panel,
            crate::keymap::parse_chord("alt+j").unwrap(),
        );
        let m = moment(Some(panel), view);
        let text = drawn(&m, 80, 16).join("\n");
        assert!(text.contains("alt+j"), "{text}");
        assert!(text.contains("Enter"), "{text}");
        assert!(lines(&m, 80, 16)
            .iter()
            .all(|line| crate::width::str_width(&line.plain()) <= 80));
        assert!(!layout(
            &m.settings,
            m.settings_panel.as_ref().unwrap(),
            None,
            None,
            Vec::new(),
            80,
            16
        )
        .iter()
        .any(|row| matches!(row, Row::Setting { .. })));
    }

    use crate::frame::Rect;
    use crate::module::{Mounted, ViewObject};
    use crate::settings::{Applies, Edit, SettingRow};
    use crate::surface::Key;

    fn row(id: &str, label: &str, value: &str, kind: SettingKind) -> SettingRow {
        SettingRow {
            id: id.into(),
            label: label.into(),
            value: value.into(),
            kind,
            applies: Applies::Reload,
        }
    }

    fn two() -> SettingsView {
        SettingsView::new(vec![
            row(
                "ui.theme",
                "主题",
                "dark",
                SettingKind::Choice(vec!["auto".into(), "dark".into(), "light".into()]),
            ),
            row(
                "coding.max_rounds",
                "单回合最大轮数",
                "50",
                SettingKind::Integer { min: 0, max: 10000 },
            ),
        ])
    }

    fn moment(panel: Option<Panel>, settings: SettingsView) -> Moment {
        Moment {
            settings,
            settings_panel: panel,
            ..Moment::default()
        }
    }

    fn lines(m: &Moment, w: u16, h: u16) -> Vec<Line> {
        let vp = Viewport::new(Rect::sized(w, h), m);
        Settings::render(&State, &vp)
    }

    fn drawn(m: &Moment, w: u16, h: u16) -> Vec<String> {
        lines(m, w, h).into_iter().map(|l| l.plain()).collect()
    }

    fn mounted() -> Arc<Mounted<Settings>> {
        Arc::new(Mounted::<Settings>::new())
    }
    use std::sync::Arc;

    /// The Status tab.
    fn status_page(page: crate::settings::StatusPage) -> Moment {
        let mut panel = Panel::new();
        panel.show(crate::settings::Tab::Status);
        Moment {
            settings: two(),
            settings_panel: Some(panel),
            status: Some(page),
            ..Moment::default()
        }
    }

    /// The Usage tab: the allowance and the plan behind it.
    fn usage_page(page: crate::settings::UsagePage) -> Moment {
        page_on(
            page,
            crate::settings::Tab::Usage,
            crate::settings::StatsPage::Overview,
        )
    }

    /// The panel open on one page of itself.
    ///
    /// One function and three names for it, so a criterion says which page it
    /// is about in the call rather than in three lines of set-up — and so that
    /// moving a section from one page to another is a one-word edit here
    /// instead of a rewrite of every criterion that reads it.
    fn page_on(
        page: crate::settings::UsagePage,
        tab: crate::settings::Tab,
        which: crate::settings::StatsPage,
    ) -> Moment {
        let mut panel = Panel::new();
        panel.show(tab);
        panel.stats = which;
        Moment {
            settings: two(),
            settings_panel: Some(panel),
            usage: Some(page),
            ..Moment::default()
        }
    }

    /// The Stats tab's overview: the calendar and the figures.
    fn stats_page(page: crate::settings::UsagePage) -> Moment {
        page_on(
            page,
            crate::settings::Tab::Stats,
            crate::settings::StatsPage::Overview,
        )
    }

    /// The Stats tab's models page: the day chart and the table.
    fn models_page(page: crate::settings::UsagePage) -> Moment {
        page_on(
            page,
            crate::settings::Tab::Stats,
            crate::settings::StatsPage::Models,
        )
    }

    fn window(label: &str, used: Option<u8>) -> atomcode_host_api::UsageWindow {
        atomcode_host_api::UsageWindow {
            label: label.into(),
            exhausted: false,
            resets_at: "14:30".into(),
            resets_in_seconds: 3600,
            window_seconds: 18_000,
            used_percent: used,
            calls_used: used.map(|_| 420),
            call_limit: Some(1000),
        }
    }

    /// Every page that is read has the decoration, and it plays once for all of
    /// them: moving between them does not start it again. A click on Stats'
    /// inner pages still lands on them, under it.
    #[test]
    fn the_pages_that_are_read_share_one_decoration_and_the_settings_have_none() {
        use crate::moment::Timestamp;
        use crate::settings::Tab;
        let _locale = crate::i18n::test_lock();
        let greeting = crate::festive::greeting(crate::festive::Season::NewYear);
        let mut m = stats_page(crate::settings::UsagePage::default());
        m.festive_preview = Some(crate::festive::Season::NewYear);
        m.now = Timestamp::millis(1_000);
        for (at, tab) in [Tab::Status, Tab::Usage, Tab::Stats]
            .into_iter()
            .enumerate()
        {
            m.settings_panel.as_mut().unwrap().show(tab);
            m.now = Timestamp::millis(1_000 + at as u64 * 500);
            m.settle_festive();
            assert_eq!(m.festive_since, Some(Timestamp::millis(1_000)), "{tab:?}");
            let rows = drawn(&m, 80, 60);
            assert!(rows.iter().any(|row| row.contains(&greeting)), "{tab:?}");
        }
        let vp = Viewport::new(
            Rect {
                x: 0,
                y: 0,
                w: 80,
                h: 60,
            },
            &m,
        );
        let pages = geometry(&m, &vp).pages.expect("Stats has inner pages");
        assert!(drawn(&m, 80, 60)[pages].contains(&crate::settings::StatsPage::Models.label()));

        m.settings_panel.as_mut().unwrap().show(Tab::Config);
        m.settle_festive();
        assert!(m.festive_since.is_none());
        assert!(!drawn(&m, 80, 60).iter().any(|row| row.contains(&greeting)));
    }

    /// The holiday decoration heads the page on its dates, and gives way first:
    /// to the setting, and to a screen the page itself fills.
    #[test]
    fn the_usage_page_is_decorated_only_on_a_holiday_with_room_to_spare() {
        let _locale = crate::i18n::test_lock();
        let greeting = crate::festive::greeting(crate::festive::Season::Spring);
        let shows = |m: &Moment, h: u16| drawn(m, 80, h).iter().any(|row| row.contains(&greeting));
        let mut m = usage_page(crate::settings::UsagePage::default());
        // 2027-02-10, and 2027-03-10.
        let (holiday, ordinary) = (1_802_260_800_000, 1_804_680_000_000);

        m.unix_ms = Some(ordinary);
        let plain = drawn(&m, 80, 40);
        assert!(!shows(&m, 40));

        m.unix_ms = Some(holiday);
        assert!(shows(&m, 40));
        // Cut to what the page needs without it: the page is all there.
        let rows = plain.len() as u16;
        assert_eq!(drawn(&m, 80, rows), plain);

        m.settle_festive();
        assert!(m.festive_since.is_some());
        m.settings = SettingsView::new(vec![row(
            crate::settings::FESTIVE,
            "节日装饰",
            "false",
            SettingKind::Boolean,
        )]);
        assert!(!shows(&m, 40));
        m.settle_festive();
        assert!(m.festive_since.is_none(), "nothing left to animate");

        // Asked for by name: neither the date nor the setting hides it.
        m.unix_ms = Some(ordinary);
        m.festive_preview = Some(crate::festive::Season::Spring);
        assert!(shows(&m, 40));
    }

    /// The Usage page draws what the account service counted, and says when it
    /// counted nothing.
    ///
    /// The second half is the criterion that matters. A bar is read as a
    /// proportion of the thing it is named after, so a window whose percentage
    /// the host did not report must not get an empty track — that reads as
    /// "none used", which is a claim, and the honest answer is that nobody
    /// said. The first version of this page had no percentage to draw at all
    /// (`usage_percent` was being dropped in `daemon/runtime_host.rs`) and drew
    /// time through the window instead; this pins the fixed behaviour.
    #[test]
    fn the_usage_page_draws_what_was_counted_and_no_bar_for_what_was_not() {
        let counted = usage_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: vec![window("5 小时", Some(42))],
            stats: None,
            fetched_at: None,
        });
        let shown = drawn(&counted, 80, 20).join("\n");
        assert!(shown.contains("5 小时"), "{shown}");
        assert!(shown.contains("用掉 42%"), "the counted share: {shown}");
        assert!(
            shown.contains("420 / 1000 次"),
            "and what it counted: {shown}"
        );
        assert!(shown.contains('█'), "with a bar: {shown}");

        // Two windows at different shares draw bars of different lengths. This
        // is the assertion that catches a track drawn in the *same* glyph as
        // its fill — which is what the first version did, so every bar looked
        // full to anything that does not read colour: a terminal without it,
        // and this test. It lived on the per-model bars until those became a
        // table; the protection belongs wherever a bar still is.
        let pair = usage_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: vec![window("5 小时", Some(90)), window("每周", Some(10))],
            stats: None,
            fetched_at: None,
        });
        let shown = drawn(&pair, 80, 24).join("\n");
        let bars: Vec<usize> = shown
            .lines()
            .filter(|line| line.contains('█'))
            .map(|line| line.matches('█').count())
            .collect();
        assert_eq!(bars.len(), 2, "one bar per window: {shown}");
        assert!(
            bars[0] > bars[1],
            "the fuller window has the longer bar: {bars:?}\n{shown}"
        );

        let uncounted = usage_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: vec![window("每周", None)],
            stats: None,
            fetched_at: None,
        });
        let shown = drawn(&uncounted, 80, 20).join("\n");
        assert!(shown.contains("没报用量"), "says nobody said: {shown}");
        assert!(
            !shown.contains('█'),
            "and draws no bar, because an empty one would claim zero: {shown}"
        );
    }

    /// 「问不到」和「不计额度」在这一页上不是同一句话。
    ///
    /// 两种情况下窗口都是空的,所以这一条真正钉的是**两者读起来不一样**:
    /// 把它们合并回去(问不到时照样写「不计额度」)照样能画出一页来,而那一页
    /// 对一个正被额度挡在外面的人说的是事实的反面 —— 他会去别处找原因。
    #[test]
    fn a_meter_that_did_not_answer_does_not_read_as_a_host_with_no_meter() {
        let no_meter = usage_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: Vec::new(),
            stats: None,
            fetched_at: None,
        });
        let no_answer = usage_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: Some("timed out".into()),
            plan: None,
            windows: Vec::new(),
            stats: None,
            fetched_at: None,
        });
        let no_meter = drawn(&no_meter, 80, 20).join("\n");
        let no_answer = drawn(&no_answer, 80, 20).join("\n");
        assert!(no_meter.contains("查不到用量额度"), "{no_meter}");
        assert!(
            !no_answer.contains("查不到用量额度"),
            "问不到的时候不能说成不计:{no_answer}"
        );
        assert!(
            no_answer.contains("timed out"),
            "而且说得出为什么:{no_answer}"
        );
    }

    /// 统计没取到(超时、请求失败)和「这个宿主不记账」是两句话。
    ///
    /// 现场(2026-10-09,Win10 + PowerShell):CodingPlan 账号的 Stats 页写着
    /// 「这个宿主不记账」——宿主记账,只是那一次没答上来,而失败被折成了「没有」。
    /// 合并回去照样画得出一页,那一页说的是事实的反面,人也就无从知道该去查什么。
    #[test]
    fn stats_that_did_not_come_back_do_not_read_as_a_host_that_keeps_none() {
        let not_kept = stats_page(crate::settings::UsagePage::default());
        let not_answered = stats_page(crate::settings::UsagePage {
            stats_unavailable: Some("deadline has elapsed".into()),
            fetched_at: None,
            ..crate::settings::UsagePage::default()
        });
        let not_kept = drawn(&not_kept, 80, 20).join("\n");
        let not_answered = drawn(&not_answered, 80, 20).join("\n");
        assert!(not_kept.contains("没有用量统计"), "{not_kept}");
        assert!(
            !not_answered.contains("没有用量统计"),
            "没取到不能说成不记账:{not_answered}"
        );
        assert!(
            not_answered.contains("deadline has elapsed"),
            "而且说得出为什么:{not_answered}"
        );
    }

    /// Per-model spend and the day series reach the page.
    ///
    /// These are the figures the classic front end's `/usage` showed and the
    /// row-assembled screen could not: they come from the account service
    /// (`UsageStats`), not from the allowance windows, and they had no way
    /// across the contract at all.
    #[test]
    fn the_models_page_shows_what_went_through_per_model_and_per_day() {
        use atomcode_host_api::{DayUse, ModelSeries, ModelUse, UsageStats};
        let page = models_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: Vec::new(),
            stats: Some(UsageStats {
                from: "2026-08-21".into(),
                to: "2026-09-20".into(),
                models: vec![
                    ModelUse {
                        name: "deepseek-flash".into(),
                        tokens: 221_100_000,
                        requests: 1604,
                    },
                    ModelUse {
                        name: "glm5.3-flash-pro".into(),
                        tokens: 59_700_000,
                        requests: 846,
                    },
                ],
                daily: vec![
                    DayUse {
                        date: "2026-09-19".into(),
                        tokens: 4_500_000,
                        requests: 40,
                    },
                    DayUse {
                        date: "2026-09-20".into(),
                        tokens: 216_600_000,
                        requests: 1600,
                    },
                ],
                series: vec![
                    ModelSeries {
                        name: "deepseek-flash".into(),
                        daily: vec![4_500_000, 216_600_000],
                    },
                    ModelSeries {
                        name: "glm5.3-flash-pro".into(),
                        daily: vec![0, 59_700_000],
                    },
                ],
                total_tokens: 280_800_000,
                total_requests: 2450,
            }),
            fetched_at: None,
        });
        let shown = drawn(&page, 96, 60).join("\n");
        assert!(shown.contains("deepseek-flash"), "{shown}");
        assert!(
            shown.contains("221.1M"),
            "tokens as a person reads them: {shown}"
        );
        assert!(shown.contains("1604"), "and requests: {shown}");
        // The totals and the span belong to the overview page and are asserted
        // there. This page is the chart and the table.

        // The chart has an axis, which is the whole difference between a shape
        // and a measurement. The first version of this page drew one row of
        // blocks and put the peak in words beside it — that says "it spiked",
        // not "how much". The fractions are the classic front end's: the peak
        // at the top, then the row's share of the way down to zero.
        assert!(shown.contains("216.6M"), "the top of the axis: {shown}");
        assert!(
            shown.contains("130M") && shown.contains("43.3M"),
            "and the heights between it and zero: {shown}"
        );
        // The bottom row is the floor *and* a row of the plot: the flat run
        // along it is the line at zero. A chart that drew a rule there instead
        // would be claiming a baseline it had not measured.
        let floor = shown
            .lines()
            .position(|line| line.trim_start().starts_with("0 "))
            .unwrap_or_else(|| panic!("a row labelled zero: {shown}"));
        let rows: Vec<&str> = shown.lines().collect();
        assert!(
            rows[floor].chars().any(is_plot_ink),
            "with the line drawn along it: {:?}",
            rows[floor]
        );
        assert!(
            rows[floor + 1].contains("2026-09-19") && rows[floor + 1].contains("2026-09-20"),
            "and both ends of the series directly under it: {shown}"
        );

        // The per-model figures are a table, and a table whose columns do not
        // line up is four numbers in a row. Asserted on where the numbers
        // *end*, because that is what right-aligning them is for.
        assert!(
            shown.contains("模型") && shown.contains("请求") && shown.contains("占比"),
            "the columns are named: {shown}"
        );
        let ends = |needle: &str| -> usize {
            let line = shown
                .lines()
                .find(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("{needle} is on the page: {shown}"));
            line.find(needle).expect("just found it") + needle.len()
        };
        assert_eq!(
            ends("221.1M"),
            ends("59.7M"),
            "the token column lines up: {shown}"
        );
        assert_eq!(
            ends("1604"),
            ends(" 846"),
            "and the request column: {shown}"
        );
    }

    /// The dot beside a model is the chart's legend, so it has to be that
    /// model's line's colour — and two models' lines have to differ.
    ///
    /// The colours are the point of drawing several lines at all: without them
    /// the chart is one shape with no way to say whose. Asserted on the styles
    /// rather than the text, because this is the one thing about this page that
    /// the characters cannot show.
    #[test]
    fn each_model_is_drawn_in_its_own_colour_and_its_row_carries_it() {
        use atomcode_host_api::{DayUse, ModelSeries, ModelUse, UsageStats};
        let page = models_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: Vec::new(),
            stats: Some(UsageStats {
                from: "2026-09-19".into(),
                to: "2026-09-20".into(),
                models: vec![
                    ModelUse {
                        name: "big".into(),
                        tokens: 200,
                        requests: 2,
                    },
                    ModelUse {
                        name: "small".into(),
                        tokens: 100,
                        requests: 1,
                    },
                ],
                daily: vec![
                    DayUse {
                        date: "2026-09-19".into(),
                        tokens: 300,
                        requests: 3,
                    },
                    DayUse {
                        date: "2026-09-20".into(),
                        tokens: 0,
                        requests: 0,
                    },
                ],
                // Different heights, so the two lines cannot land on the same
                // cells and the colours are actually being told apart.
                series: vec![
                    ModelSeries {
                        name: "big".into(),
                        daily: vec![200, 0],
                    },
                    ModelSeries {
                        name: "small".into(),
                        daily: vec![100, 0],
                    },
                ],
                total_tokens: 300,
                total_requests: 3,
            }),
            fetched_at: None,
        });
        let rows = lines(&page, 96, 60);
        let ink_of = |needle: &str| -> crate::frame::Style {
            // The row of the *table*, named by its dot. A plain name match
            // found the overview's "most used model" line instead once the page
            // grew that far — a criterion that reaches for the first line
            // mentioning something is a criterion about page order.
            let row = rows
                .iter()
                .find(|row| row.plain().contains(needle) && row.plain().contains('●'))
                .unwrap_or_else(|| panic!("{needle} has a row in the table"));
            row.spans
                .iter()
                .find(|span| span.text.contains('●'))
                .unwrap_or_else(|| panic!("{needle}'s row carries a legend dot: {row:?}"))
                .style
        };
        let big = ink_of("big");
        let small = ink_of("small");
        assert_ne!(
            big, small,
            "two models, two colours — one colour is no legend"
        );

        // And each dot's colour is drawn somewhere in the plot, which is what
        // makes it a legend rather than a decoration beside a name.
        let plotted: Vec<crate::frame::Style> = rows
            .iter()
            .filter(|row| row.plain().chars().any(is_plot_ink))
            .flat_map(|row| row.spans.iter())
            .filter(|span| span.text.chars().any(is_plot_ink))
            .map(|span| span.style)
            .collect();
        for (name, ink) in [("big", big), ("small", small)] {
            assert!(
                plotted.contains(&ink),
                "{name}'s colour is on the chart: {plotted:?}"
            );
        }
    }

    /// Every day is on the chart, wherever in the span it fell.
    ///
    /// A chart that quietly showed the last 52 of 90 days would answer a
    /// different question from the one its heading asks, and it would answer it
    /// without saying so — the shape would look reasonable either way, which is
    /// why this is a criterion and not something to eyeball. The spending is
    /// put at the very *start* of the span on purpose: that is the end such a
    /// chart would drop.
    #[test]
    fn a_long_run_of_days_keeps_the_days_at_both_ends() {
        use atomcode_host_api::{DayUse, UsageStats};
        let daily: Vec<DayUse> = (0..90)
            .map(|d| DayUse {
                date: format!("2026-{:02}-{:02}", 6 + d / 30, 1 + d % 30),
                tokens: if d < 3 { 9_000_000 } else { 0 },
                requests: if d < 3 { 30 } else { 0 },
            })
            .collect();
        let first = daily[0].date.clone();
        let last = daily[89].date.clone();
        let page = models_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: Vec::new(),
            stats: Some(UsageStats {
                from: first.clone(),
                to: last.clone(),
                models: Vec::new(),
                daily,
                // Not broken down by model: this host counts days only, and the
                // chart still has to draw. One line, in the page's own ink.
                series: Vec::new(),
                total_tokens: 27_000_000,
                total_requests: 90,
            }),
            fetched_at: None,
        });
        let shown = drawn(&page, 96, 60).join("\n");
        assert!(
            shown.contains("9M"),
            "the peak is on the axis even though it is at the far left: {shown}"
        );
        let top = shown
            .lines()
            .find(|line| line.contains("9M") && line.chars().any(is_plot_ink))
            .unwrap_or_else(|| panic!("the top row of the plot has the line on it: {shown}"));
        let ink = top.chars().position(is_plot_ink).expect("just found it");
        let axis = top.find("9M").expect("the label") + 2;
        assert!(
            ink - axis < CHART_CELLS / 4,
            "and it is drawn at the left, where those days are: {top:?}"
        );
        assert!(
            shown.contains(&first) && shown.contains(&last),
            "both ends of ninety days are named: {shown}"
        );
    }

    /// The plan behind the windows is drawn, and an expired one is drawn too.
    ///
    /// The second half is the criterion. A plan that ran out is the case a
    /// person most needs told, and the easy mistake is to treat "not active"
    /// as "nothing to show" — which looks exactly like never having had a
    /// plan. Both states have to reach the page, and say which they are.
    #[test]
    fn a_plan_is_drawn_whether_or_not_it_still_runs() {
        use atomcode_host_api::Entitlement;
        let page = |active: bool, left: i32| {
            usage_page(crate::settings::UsagePage {
                stats_unavailable: None,
                context: None,
                unavailable: None,
                plan: Some(Entitlement {
                    plan: "CodingPlan Pro".into(),
                    active,
                    claimed_at: "2026-07-30".into(),
                    expires_at: "2036-07-30".into(),
                    remaining_days: left,
                    total_days: 3653,
                }),
                windows: Vec::new(),
                stats: None,
                fetched_at: None,
            })
        };
        let live = drawn(&page(true, 3601), 80, 24).join("\n");
        assert!(live.contains("CodingPlan Pro"), "the plan's name: {live}");
        assert!(live.contains("生效中"), "and that it runs: {live}");
        assert!(
            live.contains("领取 2026-07-30") && live.contains("到期 2036-07-30"),
            "both dates: {live}"
        );
        assert!(live.contains("剩余 3601/3653 天"), "and the days: {live}");
        // 52 of 3653 days gone. The bar is of the term, so it is nearly empty —
        // a bar that filled as days *remained* would read as "nearly out" on
        // day one.
        assert!(
            live.contains("1.4%"),
            "how much of the term is gone: {live}"
        );

        let over = drawn(&page(false, 0), 80, 24).join("\n");
        assert!(
            over.contains("CodingPlan Pro") && over.contains("已过期"),
            "an expired plan is still drawn, and says so: {over}"
        );
    }

    /// The calendar has a square per day in the span and nothing outside it,
    /// and a busy day is a different shade from a quiet one.
    ///
    /// The blanks are the point: the span starts on a Thursday, so Sunday to
    /// Wednesday of that first week are days that did not happen. A grid that
    /// filled them in would be claiming four days of data it was never given,
    /// and would put every later day on the wrong weekday.
    #[test]
    fn the_calendar_starts_on_the_first_real_day_and_shades_by_how_much() {
        use atomcode_host_api::{DayUse, UsageStats};
        // 2026-07-23 is a Thursday.
        let daily: Vec<DayUse> = (0..14)
            .map(|d| DayUse {
                date: format!("2026-07-{:02}", 23 + d),
                tokens: match d {
                    0 => 1,
                    7 => 1_000_000,
                    _ => 0,
                },
                requests: 0,
            })
            .collect();
        let page = stats_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: Vec::new(),
            stats: Some(UsageStats {
                from: "2026-07-23".into(),
                to: "2026-08-05".into(),
                models: Vec::new(),
                daily,
                series: Vec::new(),
                total_tokens: 1_000_001,
                total_requests: 2,
            }),
            fetched_at: None,
        });
        let rows = lines(&page, 92, 60);
        let row = |name: &str| -> &crate::frame::Line {
            rows.iter()
                .find(|row| row.plain().trim_start().starts_with(name))
                .unwrap_or_else(|| panic!("a {name} row"))
        };
        // Thursday is the first day of the span, so its row starts at the very
        // first column; Sunday's first two days are outside it, so its row
        // begins with a blank week.
        // A square per day in the span, and not one more. This is the whole
        // claim: pad the grid out to a rectangle and this goes up, drop the
        // days that did not fit a column and it goes down.
        let squares: usize = WEEKDAYS
            .iter()
            .map(|name| row(name).plain().chars().filter(|c| *c == '█').count())
            .sum();
        assert_eq!(squares, 14 * DAY_CELLS, "fourteen days, fourteen squares");
        assert!(
            row("Thu").plain().starts_with("  Thu █"),
            "Thursday is the first day of the span, so it starts at the edge: {:?}",
            row("Thu").plain()
        );
        assert!(
            row("Sun")
                .plain()
                .starts_with(&format!("  Sun{}", " ".repeat(DAY_CELLS))),
            "the Sunday before the span is left blank: {:?}",
            row("Sun").plain()
        );

        // The two working days differ by six orders of magnitude, so they must
        // not be the same shade — that is the whole claim a heat map makes.
        let shade_at = |name: &str, nth: usize| -> crate::frame::Style {
            row(name)
                .spans
                .iter()
                .filter(|span| span.text.contains('█'))
                .nth(nth)
                .unwrap_or_else(|| panic!("{name} has {} filled runs", nth + 1))
                .style
        };
        assert_ne!(
            shade_at("Thu", 0),
            shade_at("Thu", 1),
            "one token and a million are not the same shade"
        );
    }

    /// The seven figures the classic front end showed are all here, in a column
    /// whose values line up.
    ///
    /// Lining up is asserted because it was a reported bug over there: padding
    /// CJK labels by character count puts every value at a different terminal
    /// column, since `请求次数` is four characters and eight cells. Four of the
    /// seven figures were missing here entirely.
    #[test]
    #[allow(
        clippy::string_slice,
        reason = "test: offsets are `find` results (plus the found label's own length) on the same line, and `line.len() - value.len()` is where its suffix `value` starts"
    )]
    fn the_overview_says_all_seven_figures_in_two_columns_that_line_up() {
        use atomcode_host_api::{DayUse, ModelUse, UsageStats};
        // Two runs of working days: three, then a gap, then two that reach the
        // end — so "longest" and "current" cannot be the same number, and a
        // page that computed one and printed it twice would go red.
        let pattern = [true, true, true, false, false, true, true];
        let daily: Vec<DayUse> = pattern
            .iter()
            .enumerate()
            .map(|(d, busy)| DayUse {
                date: format!("2026-07-{:02}", 23 + d),
                tokens: match (busy, d) {
                    (true, 6) => 900,
                    (true, _) => 100,
                    _ => 0,
                },
                requests: 1,
            })
            .collect();
        let page = stats_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: Vec::new(),
            stats: Some(UsageStats {
                from: "2026-07-23".into(),
                to: "2026-07-29".into(),
                models: vec![
                    ModelUse {
                        name: "the-one-it-uses".into(),
                        tokens: 1200,
                        requests: 4,
                    },
                    ModelUse {
                        name: "the-other".into(),
                        tokens: 100,
                        requests: 1,
                    },
                ],
                daily,
                series: Vec::new(),
                total_tokens: 1300,
                total_requests: 5,
            }),
            fetched_at: None,
        });
        let shown = drawn(&page, 92, 60).join("\n");
        for wanted in [
            "最常用模型",
            "总 Token 数",
            "请求次数",
            "活跃天数",
            "最活跃日期",
            "最长连续天数",
            "当前连续天数",
        ] {
            assert!(shown.contains(wanted), "{wanted} is on the page: {shown}");
        }
        // Biggest first is how the host sends them, so the head of the list is
        // the answer.
        assert!(shown.contains("the-one-it-uses"), "{shown}");
        assert!(
            shown.contains("5 / 7"),
            "five working days of seven: {shown}"
        );
        assert!(
            shown.contains("2026-07-29"),
            "the busiest day, not the last one: {shown}"
        );
        assert!(shown.contains("最长连续天数  3 天"), "{shown}");
        assert!(shown.contains("当前连续天数  2 天"), "{shown}");
        assert!(
            shown.contains("2026-07-23 到 2026-07-29"),
            "the span it covers: {shown}"
        );

        // Both columns line up with themselves. Measured in display cells, not
        // characters — `请求次数` is four characters and eight cells while
        // `总 Token 数` is nine and eleven, so counting characters puts every
        // value at a different column. The classic front end had this bug and
        // fixed it; inheriting the fix is cheaper than rediscovering it.
        let at = |needle: &str| -> usize {
            let line = shown
                .lines()
                .find(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("{needle}: {shown}"));
            crate::width::str_width(&line[..line.find(needle).expect("just found it")])
        };
        assert_eq!(
            at("最长连续天数"),
            at("当前连续天数"),
            "the right column starts at one place: {shown}"
        );
        // And the left column's values do too — asserted on two labels of
        // different display widths, which is the case that breaks.
        let value_at = |label: &str| -> usize {
            let line = shown
                .lines()
                .find(|line| line.contains(label))
                .unwrap_or_else(|| panic!("{label}: {shown}"));
            let after = line.find(label).expect("just found it") + label.len();
            let value = line[after..].trim_start();
            crate::width::str_width(&line[..line.len() - value.len()])
        };
        assert_eq!(
            value_at("请求次数"),
            value_at("活跃天数"),
            "and the left column's values do: {shown}"
        );
    }

    /// A window that is spent says so with the bar, and the countdown is exact.
    #[test]
    fn a_spent_window_is_drawn_as_a_warning_and_counted_down_to_the_second() {
        let mut spent = window("每周", Some(100));
        spent.exhausted = true;
        spent.resets_in_seconds = 11;
        let page = usage_page(crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: vec![spent],
            stats: None,
            fetched_at: None,
        });
        let rows = lines(&page, 80, 24);
        let shown: Vec<String> = rows.iter().map(|row| row.plain()).collect();
        assert!(
            shown
                .iter()
                .any(|line| line.contains("剩余重置时间 00:00:11")),
            "to the second, because that is the number being watched: {shown:?}"
        );
        let bar = rows
            .iter()
            .find(|row| row.plain().contains('█'))
            .expect("a bar");
        let filled = bar
            .spans
            .iter()
            .find(|span| span.text.contains('█'))
            .expect("the filled part");
        assert_eq!(
            filled.style,
            theme::fg(Role::Error),
            "a spent window's bar is a warning, not the page's own ink"
        );
    }

    /// A page longer than the panel keeps the panel's own edges, says how much
    /// is out of sight, and can be scrolled to its last row.
    ///
    /// All three failed together the day the calendar went in. The panel made
    /// room the way it does for a list a row or two over — by deleting rules
    /// and blanks — so a page twenty rows over gave up **both** of its rules
    /// first and then had its tail cut off. On screen that is a page with no
    /// bottom edge that simply stops, and nothing said so or could be scrolled.
    #[test]
    fn a_page_taller_than_the_panel_keeps_its_edges_and_scrolls() {
        use atomcode_host_api::{DayUse, ModelUse, UsageStats};
        let daily: Vec<DayUse> = (0..60)
            .map(|d| DayUse {
                date: format!("2026-{:02}-{:02}", 7 + d / 28, 1 + d % 28),
                tokens: (d as u64 % 5) * 1000,
                requests: 1,
            })
            .collect();
        let page = crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: None,
            windows: Vec::new(),
            stats: Some(UsageStats {
                from: "2026-07-01".into(),
                to: "2026-08-27".into(),
                // Two, because the overview names the biggest one at the top
                // of the page — so the *second* is the one that appears only in
                // the table, at the very bottom. A criterion that asserted on
                // the first would have found it above the fold and passed for
                // the wrong reason.
                models: vec![
                    ModelUse {
                        name: "the-biggest".into(),
                        tokens: 100_000,
                        requests: 50,
                    },
                    ModelUse {
                        name: "the-last-row".into(),
                        tokens: 20_000,
                        requests: 10,
                    },
                ],
                daily,
                series: Vec::new(),
                total_tokens: 120_000,
                total_requests: 60,
            }),
            fetched_at: None,
        };
        // The models page: the chart and the table are the long part, and its
        // last row is the last row of the whole page.
        let at = |scroll: usize| -> Vec<String> {
            let mut panel = Panel::new();
            panel.show(crate::settings::Tab::Stats);
            panel.stats = crate::settings::StatsPage::Models;
            panel.scroll = scroll;
            let moment = Moment {
                settings: two(),
                settings_panel: Some(panel),
                usage: Some(page.clone()),
                ..Moment::default()
            };
            // A short panel, which is the case this is about: on a small
            // terminal every page is taller than the panel.
            drawn(&moment, 92, 16)
        };

        let top = at(0);
        // Both edges. The closing one is the claim: it is the row that says
        // where the panel ends, and it was the first thing given up.
        let rules = |shown: &[String]| -> usize {
            shown.iter().filter(|line| line.starts_with('─')).count()
        };
        assert_eq!(rules(&top), 2, "the panel keeps both rules: {top:#?}");
        assert!(
            top.iter().any(|line| line.contains("下面还有")),
            "and says how much it is not showing: {top:#?}"
        );
        assert!(
            !top.iter().any(|line| line.contains("the-last-row")),
            "the table really is past the fold at the top: {top:#?}"
        );

        // Far enough down to reach the end, and no further: the offset is
        // clamped where the rows are counted, so holding the key down lands on
        // the last full window rather than on an empty panel.
        let bottom = at(9_999);
        assert_eq!(rules(&bottom), 2, "still both rules: {bottom:#?}");
        assert!(
            bottom.iter().any(|line| line.contains("the-last-row")),
            "scrolling reaches the last row of the page: {bottom:#?}"
        );
        assert!(
            bottom.iter().any(|line| line.contains("上面还有")),
            "and says what is behind it: {bottom:#?}"
        );
        assert_eq!(
            bottom.len(),
            16,
            "a panel scrolled past its end is not a shorter panel: {bottom:#?}"
        );
    }

    /// The arrows scroll the pages that are read and move the cursor on the
    /// page that is filtered, and changing page starts at the top.
    #[test]
    fn the_arrows_scroll_a_read_page_and_point_on_the_settings_page() {
        use crate::surface::{Key, KeyPress, Mods};
        let view = two();
        let press = |key| KeyPress {
            key,
            mods: Mods::NONE,
        };

        let mut panel = Panel::new();
        panel.show(crate::settings::Tab::Usage);
        crate::settings::key(&view, &mut panel, press(Key::Down));
        crate::settings::key(&view, &mut panel, press(Key::Down));
        assert_eq!(panel.scroll, 2, "down scrolls a page that is read");
        assert_eq!(panel.cursor, 0, "and does not move a cursor it is not on");
        crate::settings::key(&view, &mut panel, press(Key::Up));
        assert_eq!(panel.scroll, 1, "and up comes back");

        // A page that is not this page was not scrolled to row one — the offset
        // was about rows this page does not have.
        panel.show(crate::settings::Tab::Stats);
        assert_eq!(panel.scroll, 0, "a new page starts at its top");

        let mut settings = Panel::new();
        crate::settings::key(&view, &mut settings, press(Key::Down));
        assert_eq!(settings.cursor, 1, "on the settings page the arrows point");
        assert_eq!(
            settings.scroll, 0,
            "and leave the offset alone: a list that both filters and scrolls \
             has two ways to lose the row you were looking at"
        );
    }

    /// Usage says what may still be done and Stats says what was done, and
    /// neither draws the other's sections.
    ///
    /// They were one page, and it grew past the panel twice. The split is what
    /// this asserts — both halves of it, because a section moved and left a
    /// copy behind is the failure that looks fine on each page on its own.
    #[test]
    fn the_allowance_and_the_history_are_two_pages() {
        use atomcode_host_api::{DayUse, Entitlement, ModelUse, UsageStats};
        let page = crate::settings::UsagePage {
            stats_unavailable: None,
            context: None,
            unavailable: None,
            plan: Some(Entitlement {
                plan: "CodingPlan Pro".into(),
                active: true,
                claimed_at: "2026-07-30".into(),
                expires_at: "2036-07-30".into(),
                remaining_days: 3601,
                total_days: 3653,
            }),
            windows: vec![window("5 小时", Some(42))],
            stats: Some(UsageStats {
                from: "2026-07-23".into(),
                to: "2026-07-24".into(),
                models: vec![ModelUse {
                    name: "a-model".into(),
                    tokens: 100,
                    requests: 1,
                }],
                daily: vec![DayUse {
                    date: "2026-07-23".into(),
                    tokens: 100,
                    requests: 1,
                }],
                series: Vec::new(),
                total_tokens: 100,
                total_requests: 1,
            }),
            fetched_at: None,
        };
        let allowance = drawn(&usage_page(page.clone()), 92, 40).join("\n");
        assert!(
            allowance.contains("5 小时") && allowance.contains("CodingPlan Pro"),
            "the allowance and the plan are on Usage: {allowance}"
        );
        for moved in ["最常用模型", "各模型用量", "Sun"] {
            assert!(
                !allowance.contains(moved),
                "{moved} moved to Stats and left no copy behind: {allowance}"
            );
        }

        let overview = drawn(&stats_page(page.clone()), 92, 40).join("\n");
        assert!(
            overview.contains("最常用模型") && overview.contains("Sun"),
            "the figures and the calendar are on Stats: {overview}"
        );
        assert!(
            !overview.contains("CodingPlan Pro"),
            "and the plan stayed on Usage: {overview}"
        );

        let models = drawn(&models_page(page), 92, 40).join("\n");
        assert!(
            models.contains("各模型用量") && models.contains("a-model"),
            "the table is on the models page: {models}"
        );
        assert!(
            !models.contains("最常用模型"),
            "which is not the overview: {models}"
        );
    }

    /// The Stats tab has a row of its own pages; left and right walk it, Tab
    /// still walks the panel's, and the page a person left is the one they come
    /// back to.
    #[test]
    fn the_stats_pages_are_their_own_row_of_tabs() {
        use crate::settings::{StatsPage, Tab};
        use crate::surface::{Key, KeyPress, Mods};
        let view = two();
        let press = |key| KeyPress {
            key,
            mods: Mods::NONE,
        };

        let mut panel = Panel::new();
        panel.show(Tab::Stats);
        let shown = drawn(
            &Moment {
                settings: two(),
                settings_panel: Some(panel.clone()),
                ..Moment::default()
            },
            92,
            24,
        )
        .join("\n");
        assert!(
            shown.contains("Overview") && shown.contains("Models"),
            "both pages are named: {shown}"
        );

        // And they stay named however far the page is scrolled: the inner row
        // is chrome, and a row of tabs that slid off the top would be a row of
        // tabs a person cannot reach on the page it belongs to.
        let mut scrolled = panel.clone();
        scrolled.stats = StatsPage::Models;
        scrolled.scroll = 9_999;
        let down = drawn(
            &Moment {
                settings: two(),
                settings_panel: Some(scrolled),
                usage: Some(crate::settings::UsagePage {
                    stats_unavailable: None,
                    context: None,
                    unavailable: None,
                    plan: None,
                    windows: Vec::new(),
                    stats: Some(atomcode_host_api::UsageStats {
                        from: "2026-07-01".into(),
                        to: "2026-08-29".into(),
                        models: (0..12)
                            .map(|i| atomcode_host_api::ModelUse {
                                name: format!("model-{i}"),
                                tokens: 100,
                                requests: 1,
                            })
                            .collect(),
                        daily: (0..60)
                            .map(|d| atomcode_host_api::DayUse {
                                date: format!("2026-{:02}-{:02}", 7 + d / 30, 1 + d % 30),
                                tokens: 100,
                                requests: 1,
                            })
                            .collect(),
                        series: Vec::new(),
                        total_tokens: 1200,
                        total_requests: 12,
                    }),
                    fetched_at: None,
                }),
                ..Moment::default()
            },
            92,
            16,
        )
        .join("\n");
        assert!(
            down.contains("Overview") && down.contains("Models"),
            "scrolled to the end, the inner row is still there: {down}"
        );

        // Down walks the inner row; left and right stay with the pages, which
        // is what makes Stats somewhere a person can leave. It was the other
        // way round for a day and Stats became a dead end: the arrows a person
        // had been moving along the pages with only cycled its two.
        crate::settings::key(&view, &mut panel, press(Key::Down));
        assert_eq!(panel.stats, StatsPage::Models, "down walks the inner row");
        assert_eq!(panel.tab, Tab::Stats, "and leaves the pages alone");
        crate::settings::key(&view, &mut panel, press(Key::Up));
        assert_eq!(panel.stats, StatsPage::Overview, "and up comes back");

        crate::settings::key(&view, &mut panel, press(Key::Down));
        crate::settings::key(&view, &mut panel, press(Key::Right));
        assert_ne!(panel.tab, Tab::Stats, "right leaves the page");
        let _ = KeyPress {
            key: Key::Tab,
            mods: Mods::NONE,
        };
        panel.show(Tab::Stats);
        assert_eq!(
            panel.stats,
            StatsPage::Models,
            "and coming back lands on the page that was being read"
        );
    }

    /// Every page can be left with the key that got you there, and says so.
    ///
    /// Written because one could not. The arrows walked the inner row of tabs
    /// on the page that had one, so a person moving along the pages with them
    /// arrived at Stats and could only cycle its two for ever — the panel had
    /// one page you could enter and not leave, and nothing on the screen said
    /// which key would do it. The keys are back on the outer row and the way
    /// out is drawn; this asserts both, and asserts it of **every** page rather
    /// than of the one that broke.
    #[test]
    fn no_page_is_a_dead_end() {
        use crate::settings::Tab;
        use crate::surface::{Key, KeyPress, Mods};
        let view = two();
        for tab in Tab::ALL {
            let mut panel = Panel::new();
            panel.show(tab);
            // Right, then left, and the arrows have walked the whole row: from
            // any page, both neighbours are one press away.
            crate::settings::key(
                &view,
                &mut panel,
                KeyPress {
                    key: Key::Right,
                    mods: Mods::NONE,
                },
            );
            assert_ne!(panel.tab, tab, "{tab:?} can be left going right");
            panel.show(tab);
            crate::settings::key(
                &view,
                &mut panel,
                KeyPress {
                    key: Key::Left,
                    mods: Mods::NONE,
                },
            );
            assert_ne!(panel.tab, tab, "{tab:?} can be left going left");

            // And the panel says so, on the pages that are read — the ones a
            // person lands on without having typed anything to get there.
            if tab == Tab::Config {
                continue;
            }
            panel.show(tab);
            let shown = drawn(
                &Moment {
                    settings: two(),
                    settings_panel: Some(panel),
                    ..Moment::default()
                },
                92,
                24,
            )
            .join("\n");
            assert!(
                shown.contains("换页"),
                "{tab:?} says how to leave it: {shown}"
            );
        }
    }

    #[test]
    fn status_summary_replaces_verbose_source_rows_in_text_and_on_screen() {
        let data = crate::settings::StatusPage {
            sources: vec![atomcode_host_api::SourceGroup {
                label: "Skills".into(),
                summary: Some("86 loaded · 10 directories · 1 failure\n/skills for details".into()),
                files: vec![atomcode_host_api::SourceFile {
                    label: "diagnostic".into(),
                    path: "/private/invalid/SKILL.md".into(),
                    present: true,
                    detail: Some("verbose failure reason".into()),
                }],
            }],
            ..Default::default()
        };
        let text = status_text(&data);
        let screen = drawn(&status_page(data), 100, 40).join("\n");
        for output in [text, screen] {
            assert!(output.contains("86 loaded"));
            assert!(output.contains("/skills"));
            assert!(!output.contains("SKILL.md"));
            assert!(!output.contains("verbose failure reason"));
        }
    }

    /// A file the session was configured from is listed **whether or not it is
    /// there**, and says which.
    ///
    /// This is the whole reason the page has a file list. "My instructions are
    /// being ignored" is almost always "that file is not where you thought it
    /// was", and a list that showed only what it found would answer a different
    /// question — one whose answer is always "everything is fine".
    ///
    /// The mark is asserted as a *character*, not as a colour: a person reading
    /// a transcript of this page has no colour and still has to be able to tell
    /// the two apart.
    #[test]
    fn the_status_page_lists_a_missing_file_as_missing() {
        use atomcode_host_api::{SourceFile, SourceGroup};
        let page = status_page(crate::settings::StatusPage {
            version: "5.1.0".into(),
            session: "abc".into(),
            cwd: "/w".into(),
            sources: vec![SourceGroup {
                summary: None,
                label: "指令文件".into(),
                files: vec![
                    SourceFile {
                        label: "项目共享".into(),
                        path: "/w/AGENTS.md".into(),
                        present: true,
                        detail: None,
                    },
                    SourceFile {
                        label: "用户全局".into(),
                        path: "/w/ATOMCODE.md".into(),
                        present: false,
                        detail: None,
                    },
                ],
            }],
            ..Default::default()
        });
        let shown = drawn(&page, 92, 30).join("\n");
        assert!(shown.contains("指令文件"), "the group is named: {shown}");
        let row = |needle: &str| -> &str {
            shown
                .lines()
                .find(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("{needle}: {shown}"))
        };
        assert!(
            row("AGENTS.md").contains('✓'),
            "the one that is there: {:?}",
            row("AGENTS.md")
        );
        assert!(
            row("ATOMCODE.md").contains('○') && row("ATOMCODE.md").contains("未创建"),
            "and the one that is not, said twice — mark and words: {:?}",
            row("ATOMCODE.md")
        );
    }

    /// Started in the home directory, the project's memory is the global
    /// memory: one path, listed once, and the second row says it is the same
    /// file rather than naming it again — two rows with one path read as two
    /// files that both happen to be missing. Same on the page and in `/status`.
    #[test]
    fn a_file_listed_twice_is_said_to_be_the_same_file() {
        use atomcode_host_api::{SourceFile, SourceGroup};
        let page = crate::settings::StatusPage {
            version: "5.2.2".into(),
            session: "abc".into(),
            cwd: "/home/me".into(),
            sources: vec![SourceGroup {
                summary: None,
                label: "记忆文件".into(),
                files: vec![
                    SourceFile {
                        label: "全局".into(),
                        path: "/home/me/.tree/memory.md".into(),
                        present: false,
                        detail: None,
                    },
                    SourceFile {
                        label: "项目".into(),
                        path: "/home/me/.tree/memory.md".into(),
                        present: false,
                        detail: None,
                    },
                ],
            }],
            ..Default::default()
        };
        let text = status_text(&page);
        let drawn = drawn(&status_page(page), 92, 30).join("\n");
        for shown in [&text, &drawn] {
            assert_eq!(
                shown.matches("memory.md").count(),
                1,
                "the path is named once:\n{shown}"
            );
            let second = shown
                .lines()
                .find(|line| line.contains("项目"))
                .unwrap_or_else(|| panic!("{shown}"));
            assert!(
                second.contains(t(Msg::SourceSameFileAs { label: "全局" }).as_ref()),
                "{second:?}"
            );
        }
    }

    /// The page says what the session is running as, from what the host
    /// answered — and says so when the host answered nothing.
    #[test]
    fn the_status_page_says_what_this_session_runs_as() {
        use atomcode_host_api::{Entitlement, McpServer, McpServerState};
        let page = status_page(crate::settings::StatusPage {
            version: "5.1.0".into(),
            session: "6d7ae169".into(),
            title: Some("一个会话".into()),
            cwd: "/w/project".into(),
            who: Some(("li4".into(), Some("li4@example.com".into()))),
            model: Some("deepseek-flash".into()),
            effort: Some("high".into()),
            plan: Some(Entitlement {
                plan: "CodingPlan Pro".into(),
                active: true,
                expires_at: "2036-07-30".into(),
                remaining_days: 3601,
                total_days: 3653,
                ..Default::default()
            }),
            window: None,
            // Counted worst-first, because the count is there to say whether
            // anything needs doing.
            mcp: vec![
                McpServer {
                    name: "a".into(),
                    state: McpServerState::Connected,
                },
                McpServer {
                    name: "b".into(),
                    state: McpServerState::Failed {
                        message: "x".into(),
                    },
                },
                McpServer {
                    name: "c".into(),
                    state: McpServerState::NeedsAuthentication,
                },
                McpServer {
                    name: "d".into(),
                    state: McpServerState::Disabled,
                },
            ],
            sources: Vec::new(),
        });
        let shown = drawn(&page, 92, 30).join("\n");
        for wanted in [
            "5.1.0",
            "一个会话",
            "6d7ae169",
            "li4",
            "li4@example.com",
            "deepseek-flash",
            "CodingPlan Pro",
            "剩 3601/3653 天",
        ] {
            assert!(shown.contains(wanted), "{wanted}: {shown}");
        }
        let mcp = shown
            .lines()
            .find(|line| line.contains("MCP"))
            .unwrap_or_else(|| panic!("{shown}"));
        assert!(
            mcp.find("连不上").unwrap() < mcp.find("已连接").unwrap(),
            "what needs doing comes first: {mcp:?}"
        );
        assert!(
            mcp.find("待认证").unwrap() < mcp.find("已连接").unwrap(),
            "a server waiting for a sign-in needs doing too: {mcp:?}"
        );
        assert!(
            mcp.find("已连接").unwrap() < mcp.find("已停用").unwrap(),
            "a deliberate off is counted last: {mcp:?}"
        );

        // Nobody signed in is an answer, not a gap: a build that runs on a key
        // in a file works fine, and a blank row reads as a question the host
        // failed to answer.
        let anonymous = status_page(crate::settings::StatusPage {
            version: "5.1.0".into(),
            session: "abc".into(),
            ..Default::default()
        });
        let shown = drawn(&anonymous, 92, 30).join("\n");
        assert!(
            shown.contains("没有账号"),
            "says there is no account: {shown}"
        );
        assert!(
            shown.contains("没有挂模型"),
            "and that nothing is mounted: {shown}"
        );
    }

    /// A server that is configured but has no usable token is waiting on a
    /// person, so it is counted with what needs doing — not silently dropped
    /// out of the tally, which is the one thing this line is read for.
    #[test]
    fn a_server_needing_authentication_is_counted() {
        use atomcode_host_api::{McpServer, McpServerState};
        let page = status_page(crate::settings::StatusPage {
            mcp: vec![
                McpServer {
                    name: "fs".into(),
                    state: McpServerState::Connected,
                },
                McpServer {
                    name: "figma".into(),
                    state: McpServerState::NeedsAuthentication,
                },
            ],
            ..Default::default()
        });
        let shown = drawn(&page, 92, 30).join("\n");
        let mcp = shown
            .lines()
            .find(|line| line.contains("MCP"))
            .unwrap_or_else(|| panic!("{shown}"));
        assert!(
            mcp.contains("1 个待认证"),
            "a server waiting for authentication is counted: {mcp:?}"
        );
        assert!(
            mcp.find("待认证").unwrap() < mcp.find("已连接").unwrap(),
            "and counted before the ones that are fine: {mcp:?}"
        );
    }

    /// A server switched off in its config file is counted too, and last: it is
    /// not broken, but it is the row that has to stay reachable to switch back
    /// on.
    #[test]
    fn a_disabled_server_is_counted() {
        use atomcode_host_api::{McpServer, McpServerState};
        let page = status_page(crate::settings::StatusPage {
            mcp: vec![
                McpServer {
                    name: "fs".into(),
                    state: McpServerState::Connected,
                },
                McpServer {
                    name: "figma".into(),
                    state: McpServerState::Disabled,
                },
            ],
            ..Default::default()
        });
        let shown = drawn(&page, 92, 30).join("\n");
        let mcp = shown
            .lines()
            .find(|line| line.contains("MCP"))
            .unwrap_or_else(|| panic!("{shown}"));
        assert!(
            mcp.contains("1 个已停用"),
            "a server switched off in its config file is counted: {mcp:?}"
        );
        assert!(
            mcp.find("已停用").unwrap() > mcp.find("已连接").unwrap(),
            "and counted after the ones that are connected: {mcp:?}"
        );
    }

    /// A braille cell with anything in it — the ink the plot is drawn with.
    fn is_plot_ink(c: char) -> bool {
        ('\u{2801}'..='\u{28FF}').contains(&c)
    }

    /// Before the host has answered, the page says so rather than showing zero.
    #[test]
    fn the_usage_page_says_it_is_asking_before_it_has_an_answer() {
        let mut panel = Panel::new();
        panel.show(crate::settings::Tab::Usage);
        let waiting = Moment {
            settings: two(),
            settings_panel: Some(panel),
            usage: None,
            ..Moment::default()
        };
        let shown = drawn(&waiting, 80, 20).join("\n");
        assert!(shown.contains("正在读取"), "{shown}");
        assert!(
            !shown.contains('█'),
            "and nothing that looks like data: {shown}"
        );
    }

    /// Whether a row is one of the panel's rules: a run of `─` and nothing else.
    ///
    /// The panel's own rules are straight lines ([`panel_edge`]), so this is the
    /// shape they have — as opposed to the search box's edges, which carry
    /// corners, and the rows in between. Used by several criteria that have to
    /// tell "the panel starts here" from "a setting is drawn here".
    fn is_rule(line: &str) -> bool {
        !line.is_empty() && line.chars().all(|c| c == '─')
    }

    #[test]
    fn nothing_open_is_not_a_panel() {
        let m = moment(None, two());
        assert!(drawn(&m, 60, 12).is_empty(), "no panel, no rows");
        assert_eq!(
            <Settings as View>::height(&State, &m, 60),
            Height::Hug(0),
            "and it asks for no room, so the composer keeps its place"
        );
    }

    #[test]
    fn the_panel_is_as_tall_as_what_it_draws() {
        // The property the question panel had to learn the hard way: a box that
        // reports a height it does not then draw cuts its own end off. Three
        // things have to hold at once, and only the first is the obvious one:
        //
        // - it never draws more than it asked for (the report is not a lie);
        // - with room, what it asks for is exactly what it draws;
        // - short of room, it draws no more than the rect — and fewer rows is
        //   `fit` dropping the margin and the legend rather than truncating the
        //   list, which is the same bargain the question panel strikes: the
        //   settings are the last thing to go, not the first.
        let m = moment(Some(Panel::new()), two());
        for w in [20u16, 40, 80, 120] {
            let asked = match <Settings as View>::height(&State, &m, w) {
                Height::Hug(n) | Height::Fixed(n) => n as usize,
                Height::Fill => unreachable!(),
            };
            for h in [6u16, 10, 24, 40] {
                let drawn = drawn(&m, w, h).len();
                assert!(drawn <= asked, "{w}x{h}: drew {drawn} of {asked} asked");
                assert!(drawn <= h as usize, "{w}x{h}: drew {drawn} into {h} rows");
                if (h as usize) >= asked {
                    assert_eq!(drawn, asked, "{w}x{h}: room for all of it");
                }
            }
        }
    }

    #[test]
    fn a_short_read_page_keeps_tabs_and_scrolls_its_body() {
        let rows = vec![
            Row::Header,
            Row::Rule,
            Row::Blank,
            Row::Nothing,
            Row::Search { caret: None },
            Row::Blank,
            Row::Legend,
            Row::Rule,
        ];
        assert_eq!(
            super::window(rows.clone(), 0, 2),
            vec![Row::Header, Row::Nothing]
        );
        assert_eq!(
            super::window(rows, usize::MAX, 2),
            vec![Row::Header, Row::Search { caret: None }],
        );
    }

    #[test]
    fn filtering_shrinks_the_panel_without_moving_its_search_box() {
        let m = moment(Some(Panel::new()), two());
        let full = drawn(&m, 70, 40);

        let mut panel = Panel::new();
        for c in "zzz".chars() {
            panel.type_into_search(c);
        }
        let filtered = moment(Some(panel), two());
        let narrowed = drawn(&filtered, 70, 40);
        let height = |m| <Settings as View>::height(&State, m, 70);
        assert_eq!(height(&m), Height::Hug(full.len() as u16));
        assert_eq!(height(&filtered), Height::Hug(narrowed.len() as u16));
        assert!(narrowed.len() < full.len());

        // Located by *content*, not by a hardcoded index: the header rows were
        // added above the box and every index below them moved, which is exactly
        // the brittleness a fixed `[0, 1, 3]` had. What is being asserted is
        // that the furniture does not move — so the test finds the furniture
        // rather than remembering where it used to be.
        assert_eq!(full[0], narrowed[0], "the header is where it was");
        assert!(
            full[0].contains("设置"),
            "and it is the header: {:?}",
            full[0]
        );
        assert!(
            full[0].contains("Config") && full[0].contains("Status") && full[0].contains("Stats"),
            "with every page on it: {:?}",
            full[0]
        );

        // The box's own two edges: found by shape, and both still drawn.
        let box_edge_at = |rows: &[String]| {
            (
                rows.iter().position(|l| l.contains('┌')),
                rows.iter().position(|l| l.contains('└')),
            )
        };
        let (full_top, full_bottom) = box_edge_at(&full);
        let (narrow_top, narrow_bottom) = box_edge_at(&narrowed);
        assert_eq!(
            (full_top, full_bottom),
            (narrow_top, narrow_bottom),
            "the box's edges are where they were:\n{}\n---\n{}",
            full.join("\n"),
            narrowed.join("\n")
        );

        // The query row, between them, is the one that changed.
        let query = full_top.expect("the box is drawn") + 1;
        assert!(
            narrowed[query].contains("zzz"),
            "the row that changed is the query's: {:?}",
            narrowed[query]
        );
        assert_eq!(
            full[query].chars().position(|c| c == '│'),
            narrowed[query].chars().position(|c| c == '│'),
            "whose wall is still in the column it was"
        );
        assert!(
            is_rule(full.last().unwrap_or(&String::new()))
                && is_rule(narrowed.last().unwrap_or(&String::new())),
            "and the panel still closes with its rule"
        );
        assert!(
            narrowed.join("\n").contains("没有匹配"),
            "and the shorter list says so rather than going blank:\n{}",
            narrowed.join("\n")
        );
    }

    #[test]
    fn a_short_rect_loses_the_furniture_before_it_loses_a_setting() {
        // The order `fit` cuts in, asserted rather than assumed: this is the
        // difference between a cramped panel and a useless one.
        let m = moment(Some(Panel::new()), two());
        let full = drawn(&m, 70, 40);
        let joined = full.join("\n");
        assert!(joined.contains("选择"), "the legend is up:\n{joined}");
        assert!(joined.contains("主题"), "and so is a setting:\n{joined}");
        // The header is the panel's first row now, and the rule closes it; the
        // panel still ends with a rule.
        assert!(
            full.first().is_some_and(|l| l.contains("设置")),
            "the header is the first row:\n{joined}"
        );
        assert!(
            full.get(1).is_some_and(|l| is_rule(l)),
            "and the rule closes the header:\n{joined}"
        );
        assert!(
            full.last().is_some_and(|l| is_rule(l)),
            "and the panel ends with its rule:\n{joined}"
        );

        // Six rows of room: the rules and the legend are furniture and go
        // before what the panel is for.
        let tight = drawn(&m, 70, 6);
        let cramped = tight.join("\n");
        assert!(
            cramped.contains("主题"),
            "what the panel is for comes first:\n{cramped}"
        );
        assert!(
            !cramped.contains("选择"),
            "and the legend is furniture, so it goes:\n{cramped}"
        );
    }

    /// The panel's rules are straight lines with no corners at their ends.
    ///
    /// A corner here drew a `┌` directly above the search box's own `┌`, which
    /// reads as a second box around the panel — a container that is not there.
    /// The rule alone says where the panel starts and stops.
    #[test]
    fn the_panels_rules_have_no_corners() {
        let m = moment(Some(Panel::new()), two());
        let lines = drawn(&m, 70, 40);
        // Found by shape, not by position: the panel's first row is the header
        // now, and its last is the rule. Both rules — the one under the header
        // and the one that closes the panel — are what this is about.
        let rules: Vec<&String> = lines.iter().filter(|l| is_rule(l)).collect();
        assert!(
            rules.len() >= 2,
            "the panel has a rule under its header and one at its foot:\n{}",
            lines.join("\n")
        );

        for (edge, line) in [("first", rules[0]), ("last", rules[rules.len() - 1])] {
            assert!(
                is_rule(line),
                "the {edge} rule is a straight line: {line:?}"
            );
            for corner in ['┌', '┐', '└', '┘'] {
                assert!(
                    !line.contains(corner),
                    "the {edge} rule has no `{corner}`: {line:?}"
                );
            }
        }
    }

    /// The legend sits against the search box, where it describes the list.
    ///
    /// It used to be the panel's last row — a screen away from the thing it
    /// explains, and the first furniture a short rect pushed off the end.
    #[test]
    fn the_legend_is_under_the_search_box_and_not_at_the_foot() {
        let m = moment(Some(Panel::new()), two());
        let lines = drawn(&m, 70, 40);

        let legend = lines
            .iter()
            .position(|l| l.contains("选择"))
            .expect("the legend is drawn");
        let box_bottom = lines
            .iter()
            .position(|l| l.starts_with('└'))
            .expect("the search box has a bottom edge");
        let first_setting = lines
            .iter()
            .position(|l| l.contains("主题"))
            .expect("a setting is drawn");

        assert!(
            legend > box_bottom,
            "the legend is below the box, not inside or above it: {legend} vs {box_bottom}"
        );
        assert!(
            legend < first_setting,
            "and above the list it describes: {legend} vs {first_setting}"
        );
        assert!(
            is_rule(lines.last().expect("a bottom rule")),
            "so the panel's last row is the rule, not the legend: {:?}",
            lines.last()
        );
    }

    /// The box's corners stand over its own walls, and the text starts in the
    /// column the labels below it start in.
    ///
    /// This is the misalignment that was reported from a terminal: the corners
    /// were pushed one cell right by a leading space, so the frame was drawn
    /// against a column its own walls did not use.
    ///
    /// **The box is located from its own text row, not from the first `┌` in
    /// the panel.** The first version of this criterion looked for the first
    /// line starting with `┌` and the first starting with `└` — but the panel
    /// has a frame too, so those two are the panel's top edge and the *inner*
    /// box's bottom edge: two different boxes, both at column 0, and the
    /// assertion held whatever the box did. Found by falsification, which is
    /// what it is for.
    #[test]
    fn the_boxs_corners_line_up_with_its_walls_and_the_labels_below() {
        // Something typed, so the box's text column holds a visible character:
        // with an empty query the caret is a reversed *space* and there is
        // nothing to locate. This is also the case the complaint was about — a
        // query jogging the answer to a column of its own.
        let mut panel = Panel::new();
        for c in "主".chars() {
            panel.type_into_search(c);
        }
        let m = moment(Some(panel), two());
        let lines = drawn(&m, 70, 40);

        let col_of = |needle: char, line: &str| line.chars().position(|c| c == needle);
        let text_row = lines
            .iter()
            .position(|l| l.contains('主'))
            .expect("the typed query is drawn");
        let (top, bottom) = (text_row - 1, text_row + 1);

        // The two edges immediately around the text are the box's, and their
        // corners are in the wall's column — the same one the panel's own frame
        // uses, which is what makes the nested frames line up rather than
        // nearly line up.
        assert_eq!(
            col_of('┌', &lines[top]),
            Some(BORDER_COL),
            "the box's top-left corner is in the border column: {:?}",
            lines[top]
        );
        assert_eq!(
            col_of('└', &lines[bottom]),
            Some(BORDER_COL),
            "and its bottom-left corner agrees: {:?}",
            lines[bottom]
        );
        assert_eq!(
            col_of('│', &lines[text_row]),
            Some(BORDER_COL),
            "and the wall between them stands under both: {:?}",
            lines[text_row]
        );

        // The panel's own header occupies the same column, so the header's text
        // and the box below it start together rather than one cell apart.
        let panel_top = lines.first().expect("the panel has a first row");
        assert!(
            panel_top.contains("设置"),
            "the panel's first row is its header: {panel_top:?}"
        );
        // And the header's text is *not* indented past the box's wall: `设置` is
        // drawn one cell in, the same `BORDER_COL + 1` the box's text column is.
        assert_eq!(
            col_of('设', panel_top),
            col_of('主', &lines[text_row]),
            "the header and the box's text share a column: {panel_top:?}"
        );

        // And what the box holds starts in the same column as the labels it
        // filters — otherwise typing would jog the answer to a different column
        // from the row it is about.
        let label_line = lines
            .iter()
            .find(|l| l.contains("主题"))
            .expect("a label is drawn")
            .clone();
        assert_eq!(
            col_of('主', &lines[text_row]),
            col_of('主', &label_line),
            "the box's text and the labels share a column:\n{:?}\n{:?}",
            lines[text_row],
            label_line
        );
    }

    /// Every row of the frame is the full width, and none of it overflows.
    ///
    /// A frame whose top rule stops short of its own walls is not a frame — it
    /// is the ragged edge this asks about, and a terminal shows it as a panel
    /// that appears to have been cut off.
    #[test]
    fn the_frame_spans_the_rect_and_never_overflows_it() {
        let m = moment(Some(Panel::new()), two());
        for w in [4usize, 5, 8, 20, 40, 79, 80] {
            let lines = drawn(&m, w as u16, 40);
            let top = lines
                .iter()
                .find(|l| l.starts_with('┌'))
                .expect("a top rule");
            assert_eq!(
                top.chars().count(),
                w,
                "the rule fills the rect at {w}: {top:?}"
            );
            assert!(
                top.ends_with('┐'),
                "and closes on the right at {w}: {top:?}"
            );
            for line in &lines {
                assert!(
                    line.chars().count() <= w,
                    "no row is wider than the rect at {w}: {line:?}"
                );
            }
        }
    }

    #[test]
    fn the_search_box_says_the_query_and_the_list_follows_it() {
        let mut panel = Panel::new();
        for c in "rounds".chars() {
            panel.type_into_search(c);
        }
        let m = moment(Some(panel.clone()), two());
        let rows = drawn(&m, 70, 12).join("\n");
        assert!(rows.contains("rounds"), "what was typed is drawn:\n{rows}");
        assert!(rows.contains("单回合最大轮数"), "and it filtered:\n{rows}");
        assert!(!rows.contains("主题"), "the other row is gone:\n{rows}");
    }

    #[test]
    fn an_empty_result_says_so_rather_than_going_blank() {
        let mut panel = Panel::new();
        for c in "zzz".chars() {
            panel.type_into_search(c);
        }
        let rows = drawn(&moment(Some(panel), two()), 70, 12).join("\n");
        assert!(rows.contains("没有匹配"), "{rows}");
    }

    #[test]
    fn the_caret_is_drawn_only_where_the_next_character_would_go() {
        // A caret in a box nobody is typing into is a lie about where the next
        // character goes. There are exactly two places it can be: the search box
        // (the panel's resting state) and a row's field. The caret is the only
        // reversed cell the panel draws, so counting them is the assertion —
        // one, never two.
        let carets = |m: &Moment| {
            lines(m, 70, 14)
                .iter()
                .map(|l| l.spans.iter().filter(|s| s.style.reverse).count())
                .sum::<usize>()
        };

        let mut panel = Panel::new();
        panel.type_into_search('a');
        assert_eq!(
            carets(&moment(Some(panel.clone()), two())),
            1,
            "resting: the caret is in the search box"
        );

        // A row's field takes the keyboard, and the caret with it. Still one:
        // the search box does not keep a second one blinking.
        panel.cursor = 1;
        crate::settings::key(
            &two(),
            &mut panel,
            crate::surface::KeyPress::plain(Key::Enter),
        );
        assert!(panel.editing.is_some(), "the number's field is open");
        assert_eq!(
            carets(&moment(Some(panel), two())),
            1,
            "and there is still exactly one caret on screen"
        );
    }

    #[test]
    fn the_pointed_row_is_the_one_a_confirm_would_change() {
        let mut panel = Panel::new();
        panel.cursor = 1;
        let m = moment(Some(panel), two());
        // One surface among the *settings*: the header's lit tab is also drawn
        // with a background — the same one, which is what makes "selected" mean
        // one thing across the panel — so the rows below the header are what
        // this criterion is about.
        let header = drawn(&m, 70, 14)
            .iter()
            .position(|l| l.contains("设置"))
            .expect("the header is drawn");
        let lit: Vec<Line> = lines(&m, 70, 14)
            .into_iter()
            .skip(header + 1)
            .filter(|l| l.spans.iter().any(|s| s.style.bg.is_some()))
            .collect();
        assert_eq!(lit.len(), 1, "exactly one setting row is a surface");
        assert!(
            lit[0].plain().contains("单回合最大轮数"),
            "and it is the one the cursor is on: {}",
            lit[0].plain()
        );
    }

    /// The lit tab and the lit setting row are the same surface.
    ///
    /// One meaning for "this is selected", so a person does not have to learn
    /// two. Asserted because it is the kind of thing that drifts the first time
    /// either is restyled on its own.
    #[test]
    fn the_lit_tab_and_the_lit_row_use_the_same_background() {
        use crate::theme::{self, Role};
        let m = moment(Some(Panel::new()), two());
        let lines = lines(&m, 70, 40);
        let want = theme::bg(Role::PanelSelBg).bg;

        let tab = lines
            .iter()
            .find(|l| l.plain().contains("Config"))
            .expect("the tab row is drawn");
        let row = lines
            .iter()
            .find(|l| l.plain().contains("主题"))
            .expect("the pointed row is drawn");

        let bg_of = |line: &Line| {
            line.spans
                .iter()
                .filter(|s| s.style.bg == want)
                .map(|s| s.text.clone())
                .collect::<Vec<_>>()
        };
        assert!(
            !bg_of(tab).is_empty(),
            "the showing tab is lit: {:?}",
            tab.plain()
        );
        assert!(
            !bg_of(row).is_empty(),
            "and so is the pointed row: {:?}",
            row.plain()
        );
    }

    #[test]
    fn the_legend_says_what_the_keys_would_do_right_now() {
        // With nothing typed there is no `/` entry, because there is no such key:
        // letters go straight into the box.
        let closed = legend(&Panel::new());
        assert!(
            !closed.iter().any(|(k, _)| *k == "/"),
            "no key opens the search box, so none is offered: {closed:?}"
        );
        assert!(closed.iter().any(|(k, w)| *k == "esc" && *w == "关闭"));

        // With something typed, Escape is spent on the search first, and the
        // legend says so rather than promising a close that will not happen.
        let mut searching = Panel::new();
        searching.type_into_search('第');
        let in_search = legend(&searching);
        assert!(
            in_search
                .iter()
                .any(|(k, w)| *k == "esc" && *w == "清空搜索"),
            "{in_search:?}"
        );

        let mut editing = Panel::new();
        editing.editing = Some(Edit::opening("coding.max_rounds".into(), "60".into()));
        let while_editing = legend(&editing);
        assert!(while_editing.iter().any(|(k, w)| *k == "⏎" && *w == "保存"));
        assert!(
            !while_editing.iter().any(|(k, _)| *k == "↑↓"),
            "the arrows do not walk a list while a field has the keyboard: {while_editing:?}"
        );
    }

    #[test]
    fn a_row_being_edited_is_drawn_as_the_field_in_its_own_place() {
        let mut panel = Panel::new();
        panel.editing = Some(Edit::opening("coding.max_rounds".into(), "123".into()));
        let rows = drawn(&moment(Some(panel), two()), 70, 14);
        let at = rows
            .iter()
            .position(|l| l.contains("123"))
            .expect("the value being typed is on screen");
        let label = rows
            .iter()
            .position(|l| l.contains("单回合最大轮数"))
            .expect("the row it belongs to is where it was");
        assert_eq!(at, label, "the field stands where the row stood");
    }

    /// The caret is drawn where the edit says it is — not always at the end.
    ///
    /// Its own judgement because the field's keys and the field's picture are
    /// two places: keys that move a caret nobody draws leave a person typing
    /// into a line that looks unchanged, which is worse than not moving at all.
    #[test]
    fn the_drawn_caret_sits_where_the_edit_says_it_does() {
        let mut panel = Panel::new();
        let mut edit = Edit::opening("coding.max_rounds".into(), "123".into());
        edit.caret = 1; // on the `2`
        panel.editing = Some(edit);
        let m = moment(Some(panel), two());
        let line = lines(&m, 70, 14)
            .into_iter()
            .find(|l| l.plain().contains("123"))
            .expect("the value being typed is on screen");
        let block = line
            .spans
            .iter()
            .find(|span| span.style.reverse)
            .expect("the caret is a reversed cell, and it has to be somewhere");
        assert_eq!(
            block.text, "2",
            "the caret sits on the character it is on, not past the end"
        );
    }

    #[test]
    fn input_carets_stay_visible_while_manually_editing_long_shortcuts() {
        use crate::settings::{KeybindingEditor, KeybindingMode, NEWLINE_KEYS};
        let value = "alt+j, ctrl+j, shift+enter, alt+enter";
        let mut editor = KeybindingEditor::opening("default");
        editor.mode = KeybindingMode::Manual(Edit::opening(NEWLINE_KEYS.into(), value.into()));
        let panel = Panel {
            keybindings: Some(editor),
            ..Panel::new()
        };
        let m = moment(Some(panel), two());
        for w in [8, 20, 80] {
            for h in [1, 3, 6, 24] {
                let rows = lines(&m, w, h);
                assert!(rows.len() <= h as usize);
                let blocks: Vec<_> = rows
                    .iter()
                    .flat_map(|line| &line.spans)
                    .filter(|s| s.style.reverse)
                    .collect();
                assert_eq!(blocks.len(), 1, "{w}x{h}: {rows:?}");
                assert_eq!(blocks[0].text, " ");
            }
        }
    }

    #[test]
    fn a_short_settings_panel_keeps_the_active_edit_without_making_it_clickable() {
        let panel = Panel {
            editing: Some(Edit::opening("coding.max_rounds".into(), "123".into())),
            cursor: 1,
            ..Panel::new()
        };
        let m = moment(Some(panel), two());
        for h in [1, 3, 6, 14] {
            let vp = Viewport::new(Rect::sized(70, h), &m);
            let rows = Settings::render(&State, &vp);
            let active = rows
                .iter()
                .position(|line| line.spans.iter().any(|s| s.style.reverse))
                .expect("the active edit survives clipping");
            assert!(rows[active].plain().contains("123"));
            assert_eq!(geometry(&m, &vp).setting_at(active), None);
        }
        let searching = moment(Some(Panel::new()), two());
        let one_row = lines(&searching, 20, 1);
        assert_eq!(one_row.len(), 1);
        assert!(one_row[0].spans.iter().any(|s| s.style.reverse));
    }

    #[test]
    fn a_click_reads_the_row_the_frame_drew() {
        let mut panel = Panel::new();
        panel.cursor = 1;
        let m = moment(Some(panel), two());
        for h in [10u16, 14, 20] {
            let vp = Viewport::new(Rect::sized(70, h), &m);
            let geom = geometry(&m, &vp);
            let rows = drawn(&m, 70, h);
            let mut seen = Vec::new();
            for (i, line) in rows.iter().enumerate() {
                if let Some(idx) = geom.setting_at(i) {
                    seen.push((idx, line.clone()));
                }
            }
            assert_eq!(seen.len(), 2, "both settings are reachable by click at {h}");
            assert!(seen[0].1.contains("主题"), "{:?}", seen[0]);
            assert!(seen[1].1.contains("单回合最大轮数"), "{:?}", seen[1]);
        }
    }

    #[test]
    fn an_unset_optional_shows_the_word_for_it_not_an_empty_column() {
        let unset = row(
            "telemetry.enabled",
            "遥测",
            "",
            SettingKind::OptionalBoolean,
        );
        assert_eq!(value_text(&unset), "auto");
        let unset_text = row("init_prompt_file", "自定义", "", SettingKind::Text);
        assert_eq!(value_text(&unset_text), "（未设置）");
    }

    #[test]
    fn no_row_ever_draws_wider_than_its_rect() {
        // The containment check the whole crate is held to, at the sizes a
        // terminal actually hands over.
        let mut panel = Panel::new();
        panel.type_into_search('设');
        for w in [0u16, 1, 3, 8, 20, 40, 120, 200] {
            for h in [0u16, 1, 3, 8, 24, 60] {
                let m = moment(Some(panel.clone()), two());
                for line in lines(&m, w, h) {
                    assert!(line.width() <= w as usize, "{w}x{h}: {}", line.plain());
                }
            }
        }
    }

    #[test]
    fn the_row_id_and_the_module_id_are_one_string() {
        assert_eq!(<Settings as View>::id(), ID);
        assert_eq!(ID, "settings");
    }

    #[test]
    fn a_caret_in_the_middle_of_a_multibyte_word_does_not_panic() {
        // Every path that moves the caret keeps it on a boundary; this is the
        // belt to that braces on the one function that slices. The window is not
        // a character boundary, so this walks into the middle of one on purpose.
        for at in 0.."设置面板".len() + 1 {
            let line = edit_line("主题", "设置面板", at, 40, crate::caps::Caps::detect());
            assert!(line.width() <= 40);
        }
    }

    #[test]
    fn the_mount_is_a_view_like_any_other() {
        // Registry shape: the row mounts this type by its `View::id`, so the two
        // names have to be the same string.
        let view: Arc<dyn ViewObject> = mounted();
        assert_eq!(view.id(), ID);
    }

    #[test]
    fn every_page_draws_itself_and_its_own_words() {
        // The failure this rules out is a blank panel: a page that renders
        // nothing looks exactly like a panel that failed to load, and every
        // count-based criterion in this file would stay green while a person
        // stared at an empty box.
        //
        // Written after finding there was *no* criterion on the other pages at
        // all — `elsewhere` was wired up and nothing asserted it reached the
        // screen.
        for tab in Tab::ALL {
            let mut panel = Panel::new();
            panel.show(tab);
            let m = moment(Some(panel), two());
            let lines = drawn(&m, 70, 40);
            let joined = lines.join("\n");

            assert!(
                joined.contains("设置"),
                "{tab:?}: the header is on every page:\n{joined}"
            );
            assert!(
                joined.contains(tab.label()),
                "{tab:?}: and its own tab is on the row:\n{joined}"
            );

            if tab == Tab::Config {
                assert!(joined.contains("主题"), "the settings are drawn:\n{joined}");
                assert!(joined.contains('┌'), "and the search box:\n{joined}");
                continue;
            }
            assert!(
                !joined.contains('┌'),
                "{tab:?} draws no search box — it has nothing to filter:\n{joined}"
            );
            // Every page draws itself now, from what the host answered. With
            // no answer yet that is one line saying so — which is still a page
            // that is not blank, the thing this criterion is about.
            //
            // There used to be a second shape here: a page could instead carry
            // one line of prose naming what would one day fill it, and two
            // criteria walked the pages checking that each had one and that no
            // two shared it. The last such page was finished on 2026-09-20 and
            // the whole path went with it — a placeholder mechanism with no
            // placeholders is a second way to draw a page, kept alive by its
            // own tests.
            assert!(
                joined.contains("正在读取"),
                "{tab:?} draws what it has:\n{joined}"
            );
        }
    }

    // ---- clicking the tabs ------------------------------------------------

    /// Clicking a tab lands on the tab that is drawn under the pointer.
    ///
    /// Read off the same [`header_parts`] the frame drew with, which is the
    /// whole point: a hit test with its own arithmetic is a click that switches
    /// to the tab beside the one under the pointer the first time a label
    /// changes length.
    #[test]
    fn a_press_on_a_tab_switches_to_the_one_under_the_pointer() {
        for tab in Tab::ALL {
            // A column inside the tab's own range, found the way a pointer would
            // — from the widths the header actually occupies.
            let (_, ranges) = header_parts(tab);
            let (_, from, to) = ranges
                .iter()
                .find(|(t, _, _)| *t == tab)
                .copied()
                .unwrap_or_else(|| panic!("{tab:?} has a range on the row"));

            for col in [from, from + (to - from) / 2, to - 1] {
                assert_eq!(
                    tab_at(col),
                    Some(tab),
                    "{tab:?}: the cell at column {col} is its own"
                );
            }
        }
    }

    #[test]
    fn a_press_between_the_tabs_or_on_the_title_is_no_tab() {
        // The title, and the gaps that space the tabs apart, are not tabs. A
        // press there is a press on the panel's chrome — it must not switch
        // pages, or someone aiming at "Status" with a two-cell miss would land
        // on "Usage" and never know why.
        assert_eq!(tab_at(0), None, "the title's first cell");
        assert_eq!(tab_at(1), None);

        let (_, ranges) = header_parts(Tab::Config);
        for pair in ranges.windows(2) {
            let gap_start = pair[0].2;
            let gap_end = pair[1].1;
            for col in gap_start..gap_end {
                assert_eq!(
                    tab_at(col),
                    None,
                    "column {col} is the gap between {:?} and {:?}",
                    pair[0].0,
                    pair[1].0
                );
            }
        }
    }

    #[test]
    fn a_press_past_the_last_tab_is_no_tab() {
        let (_, ranges) = header_parts(Tab::Config);
        let end = ranges.last().expect("there are tabs").2;
        for col in end..end + 20 {
            assert_eq!(tab_at(col), None, "column {col} is past the row");
        }
    }

    #[test]
    fn the_hit_ranges_do_not_move_with_the_page_that_is_showing() {
        // Lighting a tab changes its style, not its width or its place. A range
        // that moved with the current page would be a target that slid out from
        // under a pointer that had not moved.
        let base = header_parts(Tab::Config).1;
        for tab in Tab::ALL {
            assert_eq!(header_parts(tab).1, base, "{tab:?} moved the tabs around");
        }
    }

    /// The drawn row and the hit ranges are one layout.
    ///
    /// The property the whole design rests on: for every tab, the cells the hit
    /// test claims are the cells the label was drawn in. Checked against the
    /// *rendered* line, not against the ranges again.
    ///
    /// Indexed by **display cell**, not by `char`: `设置` is two characters and
    /// four cells, so a character index is two ahead of the column the pointer
    /// reports from the moment the title is drawn. The first version of this
    /// criterion indexed `chars()` and read `"onfig"` — which is the bug it
    /// caught, in the test rather than in the panel.
    #[test]
    fn the_cells_a_tab_claims_are_the_cells_it_was_drawn_in() {
        let m = moment(Some(Panel::new()), two());
        let row = drawn(&m, 70, 40)
            .into_iter()
            .find(|l| l.contains("设置"))
            .expect("the header is drawn");

        // One entry per display cell. A wide character's second cell is a
        // sentinel rather than a space, so it cannot be mistaken for a label.
        let mut cells: Vec<char> = Vec::new();
        for c in row.chars() {
            let w = width::str_width(&c.to_string());
            if w == 0 {
                continue;
            }
            cells.push(c);
            cells.extend(std::iter::repeat_n('\u{0}', w.saturating_sub(1)));
        }

        for tab in Tab::ALL {
            let (_, ranges) = header_parts(tab);
            let (_, from, to) = ranges.iter().find(|(t, _, _)| *t == tab).copied().unwrap();
            let drawn: String = cells[from..to.min(cells.len())].iter().collect();
            assert!(
                drawn.contains(tab.label()),
                "{tab:?}: cells {from}..{to} say {drawn:?}, not its label"
            );
        }
    }

    #[test]
    fn the_status_bar_rows_open_a_picker_rather_than_a_text_field() {
        use crate::surface::{Key, KeyPress};
        let _locale = crate::i18n::test_lock();
        let settings = SettingsView::new(vec![
            row(
                crate::settings::FOOTER_SEGMENTS,
                "状态栏字段",
                "default",
                SettingKind::Text,
            ),
            row(
                crate::settings::FOOTER_COLORS,
                "状态栏颜色",
                "model=accent",
                SettingKind::Text,
            ),
        ]);
        let mut panel = Panel::new();
        crate::settings::key(&settings, &mut panel, KeyPress::plain(Key::Enter));
        assert!(panel.editing.is_none(), "not typed into");
        let text = drawn(&moment(Some(panel.clone()), settings.clone()), 100, 40).join("\n");
        assert!(text.contains("[x] mode"), "{text}");
        // The built-in row ticks the branch beside the directory; the fields
        // left out are further down the list.
        assert!(text.contains("[x] branch"), "{text}");
        assert!(text.contains("..."), "{text}");
        assert!(text.contains("模型名"), "{text}");

        // Esc leaves the picker and keeps the panel.
        crate::settings::key(&settings, &mut panel, KeyPress::plain(Key::Esc));
        assert!(panel.footer.is_none());
        crate::settings::key(&settings, &mut panel, KeyPress::plain(Key::Down));
        crate::settings::key(&settings, &mut panel, KeyPress::plain(Key::Enter));
        let text = drawn(&moment(Some(panel), settings), 100, 40).join("\n");
        assert!(text.contains("model") && text.contains("accent"), "{text}");
        assert!(text.contains("分隔符"), "{text}");
    }
}
