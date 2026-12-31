//! The settings the screen shows, and the port that changes them.
//!
//! Two halves, and the split is the point:
//!
//! - **What a setting *is*** — its label, its current value, what it accepts,
//!   when a change takes effect — arrives as plain data from whoever reads the
//!   configuration. This crate does not read it and cannot: the file, its
//!   schema and the reload that applies a change all belong to the product, not
//!   to a screen (`docs/adr/0022` §3 — the screen is an App apart).
//! - **How it is *drawn and worked*** — the list, the search box, the keys, and
//!   the composer the panel stands in for — is this crate's, because that is
//!   exactly what it is.
//!
//! So the seam is one port. A launcher fills it with an implementation that
//! reads the configuration and writes it back; the screen asks for rows and
//! hands back an edit. Neither learns the other's types.
//!
//! [`SettingRow`] is deliberately the *presentation* of a setting and not the
//! setting: `label` is already the word to draw in the language to draw it in,
//! `value` is already the text a person reads, and [`SettingKind`] says only
//! which gesture edits it — cycle, type, or confirm. A host that handed over a
//! config enum would have handed this crate the product's schema, and the screen
//! would have to be edited every time a setting was added.

use crate::i18n::{t, Msg};
use atomcode_i18n::product::{t as pt, Msg as PMsg};
use std::sync::Arc;

/// The id of the setting that decides whether the window title carries a light.
///
/// Here, next to the panel, because this crate is the one that reads a row by
/// id: the launcher fills the rows and the product's catalog names the setting,
/// so the two would drift silently if the string were typed twice. A row that
/// is not in the list at all is this build's default (`Moment::status_dot_on`),
/// which is why a launcher with no settings port still gets a light.
pub const STATUS_DOT: &str = "ui.terminal_status_glyph";

/// The id of the setting that decides which key cycles the execution mode.
///
/// Here for the same reason [`STATUS_DOT`] is: this crate reads a row by id and
/// the product's catalog names the setting, so the string would drift silently
/// if it were typed twice. The values are `shift_tab` and `tab`; anything else,
/// or no row at all, is `shift_tab` — this build's default and the one every
/// terminal but the phone can send.
pub const MODE_SWITCH_KEY: &str = "ui.mode_switch_key";

/// Whether a bare `/copy` lists the parts of a reply that has any. Read by the
/// command itself, and written by its list's last row.
pub const COPY_PICKER: &str = "ui.copy_picker";

/// Config catalog id interpreted only as a shortcut editing gesture.
pub const NEWLINE_KEYS: &str = "ui.keybindings.newline";
pub const QUESTION_EDIT_KEY: &str = "ui.keybindings.question_edit";
/// The status row's fields and colours (`crate::footer`).
pub const FOOTER_SEGMENTS: &str = "ui.footer.segments";
pub const FOOTER_COLORS: &str = "ui.footer.colors";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeybindingMode {
    List,
    Capture,
    Confirm(crate::surface::KeyPress),
    Manual(Edit),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindingEditor {
    pub keys: Vec<String>,
    pub cursor: usize,
    pub mode: KeybindingMode,
    pub error: Option<String>,
}

impl KeybindingEditor {
    pub(crate) fn opening(value: &str) -> Self {
        Self {
            keys: if value == "default" {
                crate::keymap::default_newline_names()
            } else {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            },
            cursor: 0,
            mode: KeybindingMode::List,
            error: None,
        }
    }

    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![t(Msg::KeybindingsMenu).into_owned()];
        if self.keys.is_empty() {
            out.push(t(Msg::KeybindingsEmpty).into_owned());
        }
        for (i, key) in self.keys.iter().enumerate() {
            out.push(format!(
                "{} {key}",
                if i == self.cursor { ">" } else { " " }
            ));
        }
        match &self.mode {
            KeybindingMode::List => {}
            KeybindingMode::Capture => out.push(t(Msg::KeybindingsCapture).into_owned()),
            KeybindingMode::Confirm(key) => out.push(
                t(Msg::KeybindingsConfirm {
                    key: &crate::keymap::chord_name(*key),
                })
                .into_owned(),
            ),
            KeybindingMode::Manual(_) => {
                out.push(t(Msg::KeybindingsManual).into_owned());
            }
        }
        if let Some(error) = self.error.as_deref() {
            out.push(t(Msg::KeybindingsError { error }).into_owned());
        }
        out.into_iter()
            .flat_map(|line| line.lines().map(str::to_owned).collect::<Vec<_>>())
            .collect()
    }

    fn save(&mut self, value: String) -> Step {
        match crate::keymap::validate_newline_bindings(&value) {
            Ok(()) => Step::Set {
                id: NEWLINE_KEYS.into(),
                value,
            },
            Err(error) => {
                self.error = Some(error);
                Step::Stay
            }
        }
    }

    fn key(&mut self, press: crate::surface::KeyPress) -> Step {
        use crate::surface::{Key, Mods};
        self.error = None;
        match self.mode.clone() {
            KeybindingMode::Capture => {
                if press.key == Key::Esc {
                    self.mode = KeybindingMode::List;
                } else if press.key == Key::Tab {
                    self.mode = KeybindingMode::Manual(Edit::opening(
                        NEWLINE_KEYS.into(),
                        self.keys.join(", "),
                    ));
                } else {
                    let name = crate::keymap::chord_name(press);
                    if let Err(error) = crate::keymap::validate_newline_bindings(&name) {
                        self.error = Some(error);
                    } else {
                        self.mode = KeybindingMode::Confirm(press);
                    }
                }
            }
            KeybindingMode::Confirm(key) => {
                if press.key == Key::Esc {
                    self.mode = KeybindingMode::Capture;
                } else if press.key == Key::Enter {
                    let name = crate::keymap::chord_name(key);
                    if self.keys.contains(&name) {
                        self.error = Some(
                            pt(PMsg::TuiDuplicateShortcut2 {
                                name: &name.to_string(),
                            })
                            .into_owned(),
                        );
                    } else {
                        let mut keys = self.keys.clone();
                        keys.push(name);
                        return self.save(keys.join(", "));
                    }
                }
            }
            KeybindingMode::Manual(mut edit) => {
                match (press.key, press.mods) {
                    (Key::Esc, _) => {
                        self.mode = KeybindingMode::List;
                        return Step::Stay;
                    }
                    (Key::Enter, _) => return self.save(edit.value),
                    (Key::Char('u'), Mods::CTRL) => {
                        edit.value.clear();
                        edit.caret = 0;
                    }
                    (Key::Backspace, _) => {
                        crate::text::backspace_at(&mut edit.value, &mut edit.caret)
                    }
                    (Key::Delete, _) => crate::text::delete_at(&mut edit.value, &mut edit.caret),
                    (Key::Left, _) => {
                        edit.caret = crate::text::step_caret(&edit.value, edit.caret, false)
                    }
                    (Key::Right, _) => {
                        edit.caret = crate::text::step_caret(&edit.value, edit.caret, true)
                    }
                    (Key::Home, _) => edit.caret = 0,
                    (Key::End, _) => edit.caret = edit.value.len(),
                    (Key::Char(c), Mods::NONE) | (Key::Char(c), Mods::SHIFT) => {
                        crate::text::insert_at(&mut edit.value, &mut edit.caret, c)
                    }
                    _ => {}
                }
                self.mode = KeybindingMode::Manual(edit);
            }
            KeybindingMode::List => match (press.key, press.mods) {
                (Key::Enter, _) | (Key::Char('a'), Mods::NONE) => {
                    self.mode = KeybindingMode::Capture
                }
                (Key::Char('m'), Mods::NONE) => {
                    self.mode = KeybindingMode::Manual(Edit::opening(
                        NEWLINE_KEYS.into(),
                        self.keys.join(", "),
                    ))
                }
                (Key::Up, _) => self.cursor = self.cursor.saturating_sub(1),
                (Key::Down, _) => {
                    self.cursor = (self.cursor + 1).min(self.keys.len().saturating_sub(1))
                }
                (Key::Delete, _) if self.cursor < self.keys.len() => {
                    let mut keys = self.keys.clone();
                    keys.remove(self.cursor);
                    return self.save(keys.join(", "));
                }
                (Key::Char('d'), Mods::CTRL) => {
                    return Step::Reset {
                        id: NEWLINE_KEYS.into(),
                    }
                }
                _ => {}
            },
        }
        Step::Stay
    }
}

/// The id of the setting that decides whether a turn the person was away from
/// (or that ran long) gets a `※ recap:` line. Here for the reason
/// [`STATUS_DOT`] is; no row at all is this build's default, on.
pub const RECAP: &str = "ui.recap";

/// The id of the setting that decides whether a finished turn is followed by a
/// suggestion of what to say next. No row at all is on.
pub const SUGGESTIONS: &str = "ui.next_prompt_suggestions";

/// The id of the setting that decides whether the holiday decoration
/// (`crate::festive`) is drawn on its dates. No row at all is on.
pub const FESTIVE: &str = "ui.festive";

/// What a value is, as far as editing it goes.
///
/// Not a type system for settings — a description of the *gesture*. Three
/// gestures cover every setting in the catalog: confirm it (a boolean flips),
/// pick from a list (a choice cycles), and type it (a number or a path).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingKind {
    /// `true` / `false`. Confirming flips it.
    Boolean,
    /// `true` / `false` / unset, cycled in that order. Unset is a third state
    /// and not a synonym for `false`: it means "decide for me", which is what
    /// the product does with it.
    OptionalBoolean,
    /// A number, inclusive. Rendered as typed text so an empty field can mean
    /// "unset".
    Integer { min: i64, max: i64 },
    /// One of these strings, cycled. Never empty — a choice with nothing to
    /// choose is a setting that cannot be set, and the host has no business
    /// offering it.
    Choice(Vec<String>),
    /// Free text.
    Text,
}

impl SettingKind {
    /// The value one step on from `current` under a confirm, when the kind has
    /// a cycle at all.
    ///
    /// `None` for the kinds that are typed rather than cycled: an integer has no
    /// successor, and a text field has nothing to cycle through. The caller
    /// opens an editor for those instead — see [`crate::modules::settings`].
    pub fn cycled(&self, current: &str) -> Option<String> {
        match self {
            Self::Boolean => Some(if current == "true" { "false" } else { "true" }.to_string()),
            // Unset first, so the cycle ends where it started: a person who
            // lands on `auto` and confirms again gets `true`, not a dead key.
            Self::OptionalBoolean => Some(
                match current {
                    "auto" => "enabled",
                    "enabled" => "disabled",
                    _ => "auto",
                }
                .to_string(),
            ),
            Self::Choice(values) => {
                if values.is_empty() {
                    return None;
                }
                let at = values.iter().position(|v| v == current);
                let next = match at {
                    Some(i) => (i + 1) % values.len(),
                    // A value not in the list is one this build does not offer —
                    // a file edited by hand, or a setting that grew an option.
                    // Starting at the first is the only honest move: the current
                    // value is not something this list can offer, and leaving the
                    // key dead would hide that.
                    None => 0,
                };
                Some(values[next].clone())
            }
            Self::Integer { .. } | Self::Text => None,
        }
    }

    /// Whether confirming this kind opens an editor rather than cycling it.
    pub fn needs_typing(&self) -> bool {
        matches!(self, Self::Integer { .. } | Self::Text)
    }
}

/// When a change takes effect, as the person changing it is owed the answer.
///
/// The wording is this crate's ([`Applies::say`]); the fact is the host's. A
/// host that sent a sentence would be writing the screen's prose for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applies {
    /// The screen changes now; nothing is rebuilt.
    Immediately,
    /// From the next turn on.
    NextTurn,
    /// The agent is reassembled around the new configuration.
    Reload,
    /// The capability graph is rebuilt.
    Reprepare,
    /// Only after a restart.
    Restart,
    NextWebuiStart,
}

impl Applies {
    pub fn say(self) -> String {
        match self {
            Self::Immediately => t(Msg::AppliesImmediately),
            Self::NextTurn => t(Msg::AppliesNextTurn),
            Self::Reload => t(Msg::AppliesReload),
            Self::Reprepare => t(Msg::AppliesReprepare),
            Self::Restart => t(Msg::AppliesRestart),
            Self::NextWebuiStart => t(Msg::AppliesNextWebuiStart),
        }
        .into_owned()
    }
}

/// One setting, as it is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingRow {
    /// What a change is sent back under. Stable and unique — it is the key the
    /// panel writes with, so two rows sharing one would make the second
    /// uneditable and the first editable by the wrong row.
    pub id: String,
    /// The word to draw.
    pub label: String,
    /// What it is now, as text. Empty is a value like any other: it is what an
    /// unset optional setting looks like.
    pub value: String,
    pub kind: SettingKind,
    pub applies: Applies,
}

/// The settings, as of one frame.
///
/// Immutable and cheap to clone ([`Arc`]), so a `Moment` can carry it and two
/// renders against that moment see the same list — the promise
/// [`crate::raster::RastersView`] keeps for bitmaps and `caps` keeps for the
/// terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsView(Arc<Vec<SettingRow>>);

impl SettingsView {
    pub fn new(rows: Vec<SettingRow>) -> Self {
        Self(Arc::new(rows))
    }

    pub fn rows(&self) -> &[SettingRow] {
        &self.0
    }

    /// The rows matching what has been typed, in the order the host gave them.
    ///
    /// Matched on id, label and value, all case-insensitively, because those are
    /// the three things a person can see on the row: searching for something on
    /// screen and not finding it is the failure this rules out.
    pub fn matching(&self, query: &str) -> Vec<&SettingRow> {
        let q = query.trim().to_lowercase();
        self.0
            .iter()
            .filter(|row| {
                q.is_empty()
                    || row.id.to_lowercase().contains(&q)
                    || row.label.to_lowercase().contains(&q)
                    || row.value.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A value being typed into a row.
///
/// Carries the row's id, not its index: the list re-filters while an edit is
/// open whenever the search box has focus, and an index would then point at
/// whatever slid into that slot. The id says which setting the text is for, and
/// survives any reordering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub id: String,
    pub value: String,
    /// Where the next character goes, as a byte offset into `value`.
    ///
    /// The field opens with the current value in it, so without a caret to
    /// move, changing `8080` to `9090` is four backspaces and four digits —
    /// the field is prefilled and then behaves as if it were not.
    pub caret: usize,
}

impl Edit {
    /// Open the field on `value`, caret at the end.
    ///
    /// At the end rather than at the start: the value is already right more
    /// often than it is wrong, and what a person usually wants is to append or
    /// to back over the tail of it.
    pub fn opening(id: String, value: String) -> Self {
        let caret = value.len();
        Self { id, value, caret }
    }
}

/// Which page of the panel is showing.
///
/// The panel is a *settings* panel, and the settings are one page of it. The
/// others answer the questions a person has while looking at their settings —
/// what this session is running as, what it has cost, what it has done — and
/// they are pages rather than separate commands because a person who has just
/// opened `/config` is already in the frame of mind to look at them.
///
/// Ordered as they are drawn, left to right, with the settings first: that is
/// what the panel is for and what it opens on.
/// Which page of the Stats tab is showing.
///
/// A second row of tabs rather than two more top-level ones: what is on them —
/// how the days went, and what each model did — are two views of the same
/// figures, and a tab row where four of six entries are about one subject is a
/// row that has stopped saying what the panel's pages are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatsPage {
    #[default]
    Overview,
    Models,
}

impl StatsPage {
    /// Every page, in the order they are drawn.
    pub const ALL: [StatsPage; 2] = [StatsPage::Overview, StatsPage::Models];

    pub fn label(self) -> &'static str {
        match self {
            StatsPage::Overview => "Overview",
            StatsPage::Models => "Models",
        }
    }

    /// The next one along, wrapping — two pages side by side are a ring however
    /// few of them there are, and a key that stopped at the end would do
    /// nothing half the time it was pressed.
    pub fn cycled(self, by: i32) -> Self {
        let at = Self::ALL.iter().position(|page| *page == self).unwrap_or(0) as i32;
        Self::ALL[(at + by).rem_euclid(Self::ALL.len() as i32) as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Config,
    Status,
    Usage,
    Stats,
}

impl Tab {
    /// Every page, in the order they are drawn.
    pub const ALL: [Tab; 4] = [Tab::Config, Tab::Status, Tab::Usage, Tab::Stats];

    /// The inner row of pages this tab has, when it has one.
    ///
    /// Asked rather than matched on at each of the places that care — the
    /// arrows, the click, the layout — because "does this page have an inner
    /// row" is one fact, and three copies of it would disagree the first time a
    /// second page grew one.
    pub fn pages(self) -> Option<&'static [StatsPage]> {
        match self {
            Tab::Stats => Some(&StatsPage::ALL),
            _ => None,
        }
    }

    /// Whether the holiday decoration (`crate::festive`) heads this page: the
    /// pages that are read. The settings list needs its rows.
    pub fn festive(self) -> bool {
        self != Tab::Config
    }

    /// What the tab row says on it.
    ///
    /// English, and the same word the command is: `config` is what a person
    /// typed to get here, and a tab whose name does not match the thing they
    /// typed is a tab they have to translate.
    pub fn label(self) -> &'static str {
        match self {
            Tab::Config => "Config",
            Tab::Status => "Status",
            Tab::Usage => "Usage",
            Tab::Stats => "Stats",
        }
    }

    /// The page `delta` along, **wrapping**.
    ///
    /// Wrapping rather than clamping, unlike the list's cursor: there are four
    /// tabs and they are all visible on the row, so "keep going right and you
    /// come back to the first" is what the row already looks like. A cursor that
    /// stops at the last item has to explain itself; a tab row does not.
    pub fn cycled(self, delta: i32) -> Tab {
        let all = Self::ALL;
        let n = all.len() as i32;
        let at = all.iter().position(|t| *t == self).unwrap_or(0) as i32;
        all[(((at + delta) % n + n) % n) as usize]
    }
}

/// What the panel is doing while it is up.
///
/// Not folded from facts — a panel is not a fact, and the log records what was
/// changed, never that a search box had four characters in it. It travels in
/// [`crate::moment::Moment`] so a `View` can render it without reaching a
/// service, which is the same road `asking` travels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Panel {
    /// Which page is showing.
    pub tab: Tab,
    /// What is typed in the search box.
    pub query: String,
    /// The row the arrows are on, as an index into the *filtered* rows.
    pub cursor: usize,
    /// The measure typed into the search box.
    ///
    /// There is one field and one caret. An earlier version had a `searching`
    /// flag and a caret that moved between two boxes, and it was wrong in the
    /// way a panel cannot afford: the key that opened the search box ate the
    /// character that opened it, so searching for a path lost its leading slash
    /// and the list went blank under the person's hands. A panel whose whole
    /// point is a filter does not need a mode for the filter — it is *in* it.
    pub query_caret: usize,
    /// The row being typed into, when one is.
    pub editing: Option<Edit>,
    pub keybindings: Option<KeybindingEditor>,
    /// The status row's field or colour picker, when one is open.
    pub footer: Option<crate::footer_editor::FooterEditor>,
    /// The setting one more Delete would put back to the build's answer.
    ///
    /// Two presses, not one: unsetting is the one gesture here that throws
    /// something away, and a single key that does it is a key somebody hits by
    /// accident on the way to Backspace. Cleared by anything else, including
    /// moving off the row — a confirmation that outlived what it was about
    /// would reset whatever the cursor landed on.
    pub pending_reset: Option<String>,
    /// How far the page is scrolled, for the pages that are read rather than
    /// filtered.
    ///
    /// Config derives its visible window from the selected filtered row rather
    /// than storing a second offset. The other pages have no filter and can be longer than the
    /// panel, which is the case this exists for — the Usage page grew past it
    /// the day the calendar went in, and the panel silently dropped its own
    /// closing rule to make room.
    pub scroll: usize,
    /// Which page of the Stats tab is showing.
    ///
    /// On the panel rather than inside the Stats page because it has to survive
    /// leaving the tab and coming back: a person who was reading the model
    /// table, looked at Config and came back, meant to come back to the table.
    pub stats: StatsPage,
}

impl Panel {
    /// A panel just opened: the settings page, no search, first row pointed at,
    /// nothing being edited.
    pub fn new() -> Self {
        Self::default()
    }

    /// Show `tab`, and leave its own state behind.
    ///
    /// Switching a page gives up an edit in progress: the field belongs to a row
    /// on the settings page, and a page you cannot see must not be holding the
    /// keyboard. The search is kept — it is a property of the panel rather than
    /// of a page, and a person who typed a filter, looked at the status page and
    /// came back would not expect their filter to have been thrown away.
    pub fn show(&mut self, tab: Tab) -> bool {
        if self.tab == tab {
            return false;
        }
        self.tab = tab;
        self.editing = None;
        self.keybindings = None;
        self.footer = None;
        // A new page starts at its top. Carrying the offset over would open a
        // short page part-way down, at an offset that was about a different
        // page's rows.
        self.scroll = 0;
        true
    }

    /// Move the highlight by `delta` rows, clamped to the ones there are.
    ///
    /// Clamped rather than wrapped, for the reason `Ask::point_at` clamps: a
    /// highlight that jumps from the last row to the first reads as a slip.
    pub fn move_by(&mut self, delta: i32, rows: usize) -> bool {
        let last = rows.saturating_sub(1) as i32;
        let next = (self.cursor as i32 + delta).clamp(0, last.max(0)) as usize;
        if next == self.cursor {
            return false;
        }
        self.cursor = next;
        true
    }

    /// Point at a row by index, clamped. True when it moved.
    pub fn point_at(&mut self, row: usize, rows: usize) -> bool {
        let next = row.min(rows.saturating_sub(1));
        if next == self.cursor {
            return false;
        }
        self.cursor = next;
        // The pointer moved off: a reset armed on the row it left is over, the
        // same as when the arrows move off it.
        self.pending_reset = None;
        true
    }

    /// Type into the search box. The highlight goes back to the first row, for
    /// the reason `Picker` does it: the list under the cursor just changed, so
    /// staying at the same index would be pointing at a different setting.
    pub fn type_into_search(&mut self, c: char) -> bool {
        crate::text::insert_at(&mut self.query, &mut self.query_caret, c);
        self.cursor = 0;
        true
    }

    /// Take one character back out of the search box, by character rather than
    /// by byte — the box holds whatever was typed, including words that are not
    /// one byte per letter.
    pub fn backspace_search(&mut self) -> bool {
        // The shared caret helper snaps a caret that is not on a character
        // boundary (both fields are public) instead of panicking on the slice.
        let before = self.query.len();
        crate::text::backspace_at(&mut self.query, &mut self.query_caret);
        if self.query.len() == before {
            return false;
        }
        self.cursor = 0;
        true
    }

    /// Empty the search box, and put the highlight back on the first row.
    ///
    /// What Escape does before it closes the panel: the unfiltered list is what
    /// a person who has searched themselves into a corner wants back, and
    /// closing would take the panel away with the search.
    pub fn clear_search(&mut self) -> bool {
        if self.query.is_empty() && self.query_caret == 0 {
            return false;
        }
        self.query.clear();
        self.query_caret = 0;
        self.cursor = 0;
        true
    }

    /// Whether the row at `row` is the one the arrows are on.
    pub fn is_pointed_at(&self, row: usize) -> bool {
        row == self.cursor
    }
}

/// What one key did to the panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The panel changed; nothing outside it did.
    Stay,
    /// Put the panel away.
    Close,
    /// Send this change over the seam. The caller owns the write, because only
    /// it can reach the [`Settings`] port.
    Set { id: String, value: String },
    /// Put this one back to the build's own answer, over the same seam.
    Reset { id: String },
}

/// What the Usage page shows, as the host answered it.
///
/// Two different things, and the difference is the point. The **context** is a
/// real proportion: the host says how many tokens of the window this session is
/// using, so a bar of it means what a bar looks like it means. The **allowance
/// windows** are not: nothing in this stack knows how much of an allowance has
/// been spent — the host's own type carries a size, an exhausted flag and a
/// reset time, and no count (see `UsageWindow`'s doc). So the bar drawn for one
/// is **time through the window**, and it is labelled as that.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsagePage {
    /// Tokens of the context window this session is using, and how big it is.
    /// `None` when the host would not say.
    pub context: Option<ContextUse>,
    /// The account's rolling windows. Empty with no [`Self::unavailable`]
    /// means the host does not meter.
    pub windows: Vec<atomcode_host_api::UsageWindow>,
    /// Why there is no answer, when there is none — see the host contract's
    /// field of the same name. Drawing this as "not metered" would tell
    /// somebody held back BY the allowance the opposite of the truth.
    pub unavailable: Option<String>,
    /// What the account is subscribed to. `None` when the host has no notion of
    /// a plan — not the same as a plan that ran out, which is still reported.
    pub plan: Option<atomcode_host_api::Entitlement>,
    /// What went through — per model and per day. `None` when the host does not
    /// count it.
    pub stats: Option<atomcode_host_api::UsageStats>,
    /// Why `stats` is `None` when the host does count it but did not answer this
    /// time. Without it a timeout reads as "this host keeps no account".
    pub stats_unavailable: Option<String>,
    /// When this page's figures were fetched. Rides WITH the figures: a page
    /// that has figures but no moment is not a page this contract can judge
    /// fresh, so the two are one thing the type keeps together. The reopen
    /// freshness contract in the plugin reads this to decide whether re-opening
    /// the page re-fires the full ask or rides the figures already on it. Tokio's
    /// `Instant` because the ask bookkeeping it sits beside (`usage_checked`) is
    /// tokio-based, and the two stamps are read against the same `now`.
    pub fetched_at: Option<tokio::time::Instant>,
}

/// What the Status page draws: where this session came from and what it runs
/// on.
///
/// Every field is something the host answered, not something the screen worked
/// out. The one exception is `version`, which is this build's own — the screen
/// *is* the build, and asking the host what version it is would be asking a
/// question whose answer is already in the binary doing the asking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusPage {
    pub version: String,
    pub session: String,
    pub title: Option<String>,
    pub cwd: String,
    /// Who is signed in, and what is worth showing beside the name. `None` for
    /// a build that runs on a key in a file — which is an answer, not a gap.
    pub who: Option<(String, Option<String>)>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The plan and the window, when the host meters them. Shown here as one
    /// line each: the Usage page is where they are drawn properly.
    pub plan: Option<atomcode_host_api::Entitlement>,
    pub window: Option<atomcode_host_api::UsageWindow>,
    /// The MCP servers, as they are right now.
    pub mcp: Vec<atomcode_host_api::McpServer>,
    /// The files the session was configured from.
    pub sources: Vec<atomcode_host_api::SourceGroup>,
}

/// Ask the host for everything the Status page shows.
///
/// Five questions, asked at once rather than one after another: they are five
/// round trips about one screen, and a page that took five times as long to
/// appear is a page that feels broken. Each stands on its own — a host that
/// will not say who is signed in is not a reason to leave the working
/// directory blank.
///
/// Used by the Status panel, which `/status` opens directly.
pub async fn gather_status(
    control: Arc<dyn atomcode_host_api::HostControl>,
    session: String,
    described: Option<atomcode_kernel::agent::AgentDescription>,
    title: Option<String>,
) -> StatusPage {
    use atomcode_host_api::{HostCommand, HostReply};
    let ask = |command| {
        let control = control.clone();
        async move { control.call(command).await.ok() }
    };
    let (context, who, mcp, usage, sources) = tokio::join!(
        ask(HostCommand::Context {
            session: session.clone(),
            prompt: false,
        }),
        ask(HostCommand::WhoAmI {
            session: session.clone()
        }),
        ask(HostCommand::McpStatus {
            session: session.clone()
        }),
        ask(HostCommand::Usage {
            session: session.clone(),
            windows_only: false,
        }),
        ask(HostCommand::Sources {
            session: session.clone()
        }),
    );
    let cwd = match context {
        Some(HostReply::Context { working_dir, .. }) => working_dir,
        _ => String::new(),
    };
    let who = match who {
        Some(HostReply::Identity {
            signed_in: true,
            who: Some(who),
            detail,
            ..
        }) => Some((who, detail)),
        _ => None,
    };
    let mcp = match mcp {
        Some(HostReply::McpServers { servers }) => servers,
        _ => Vec::new(),
    };
    let (plan, window) = match usage {
        Some(HostReply::Usage { plan, windows, .. }) => (plan, windows.into_iter().next()),
        _ => (None, None),
    };
    let sources = match sources {
        Some(HostReply::Sources { groups }) => groups,
        _ => Vec::new(),
    };
    StatusPage {
        version: env!("CARGO_PKG_VERSION").to_string(),
        session,
        title,
        cwd,
        who,
        model: described.as_ref().and_then(|d| d.model.clone()),
        effort: described
            .as_ref()
            .and_then(|d| d.reasoning_effort)
            .map(|level| level.as_str().to_string()),
        plan,
        window,
        mcp,
        sources,
    }
}

/// What this session is using of the model's context window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextUse {
    pub model: String,
    pub used: u32,
    pub window: u32,
}

/// Run one key against the panel.
///
/// Free-standing and pure so it can be tested against a `Panel` and a
/// [`SettingsView`] with no screen: this is the part with the branching — which
/// field has the keyboard, whether a confirm cycles or opens an editor — and the
/// part that is wrong in ways a screenshot cannot show.
///
/// **While a field is being edited, nothing else takes a key.** An arrow that
/// walked the list under the text being typed would change which setting the
/// text is for, and the person would not find out until they saved.
/// What one press of an arrow does, by what the page has under it.
///
/// One function because the two arrows are the same decision with a sign, and
/// two copies of it would disagree the first time a page grew an inner row.
fn step_arrow(panel: &mut Panel, rows: usize, by: i32) {
    if panel.tab == Tab::Config {
        panel.move_by(by, rows);
        return;
    }
    if panel.tab.pages().is_some() {
        panel.stats = panel.stats.cycled(by);
        // A different page, read from its top: the offset was about rows this
        // page does not have.
        panel.scroll = 0;
        return;
    }
    // Clamped at the top here and at the bottom where the rows are counted:
    // this side does not know how long the page is, and an offset past the end
    // would be an empty panel.
    panel.scroll = match by < 0 {
        true => panel.scroll.saturating_sub(by.unsigned_abs() as usize),
        false => panel.scroll.saturating_add(by as usize),
    };
}

/// Paste is text entry, never a sequence of panel commands.
pub fn paste(panel: &mut Panel, text: &str) -> bool {
    let edit = if let Some(editor) = panel.footer.as_mut() {
        match editor.typing() {
            Some(edit) => Some(edit),
            None => return false,
        }
    } else if let Some(editor) = panel.keybindings.as_mut() {
        match &mut editor.mode {
            KeybindingMode::Manual(edit) => Some(edit),
            _ => return false,
        }
    } else {
        panel.editing.as_mut()
    };
    if let Some(edit) = edit {
        for c in text.chars().filter(|c| !c.is_control()) {
            crate::text::insert_at(&mut edit.value, &mut edit.caret, c);
        }
    } else {
        for c in text.chars().filter(|c| !c.is_control()) {
            crate::text::insert_at(&mut panel.query, &mut panel.query_caret, c);
        }
        panel.cursor = 0;
    }
    !text.is_empty()
}

pub fn key(view: &SettingsView, panel: &mut Panel, press: crate::surface::KeyPress) -> Step {
    use crate::surface::{Key, Mods};

    if let Some(editor) = panel.footer.as_mut() {
        return match editor.key(press) {
            crate::footer_editor::Outcome::Step(step) => step,
            crate::footer_editor::Outcome::Close => {
                panel.footer = None;
                Step::Stay
            }
        };
    }

    if let Some(editor) = panel.keybindings.as_mut() {
        if press.key == Key::Esc && editor.mode == KeybindingMode::List {
            panel.keybindings = None;
            return Step::Stay;
        }
        return editor.key(press);
    }

    if panel.editing.is_some() {
        return match (press.key, press.mods) {
            // Esc and ctrl-c abandon the edit. The value that was there stays —
            // a field that wrote half a number back on the way out would change
            // a setting nobody confirmed.
            (Key::Esc, _) | (Key::Char('c'), Mods::CTRL) => {
                panel.editing = None;
                Step::Stay
            }
            (Key::Enter, _) => match panel.editing.take() {
                Some(edit) => Step::Set {
                    id: edit.id,
                    value: edit.value,
                },
                None => Step::Stay,
            },
            // The caret moves the way it moves in every other field on this
            // screen — the same five functions the provider forms use
            // (`crate::text`). Without them the field is prefilled with the
            // current value and then makes you back over all of it.
            (Key::Left, _) => {
                if let Some(edit) = panel.editing.as_mut() {
                    edit.caret = crate::text::step_caret(&edit.value, edit.caret, false);
                }
                Step::Stay
            }
            (Key::Right, _) => {
                if let Some(edit) = panel.editing.as_mut() {
                    edit.caret = crate::text::step_caret(&edit.value, edit.caret, true);
                }
                Step::Stay
            }
            (Key::Home, _) => {
                if let Some(edit) = panel.editing.as_mut() {
                    edit.caret = 0;
                }
                Step::Stay
            }
            (Key::End, _) => {
                if let Some(edit) = panel.editing.as_mut() {
                    edit.caret = edit.value.len();
                }
                Step::Stay
            }
            (Key::Backspace, _) => {
                if let Some(edit) = panel.editing.as_mut() {
                    crate::text::backspace_at(&mut edit.value, &mut edit.caret);
                }
                Step::Stay
            }
            (Key::Delete, _) => {
                if let Some(edit) = panel.editing.as_mut() {
                    crate::text::delete_at(&mut edit.value, &mut edit.caret);
                }
                Step::Stay
            }
            (Key::Char(c), Mods::NONE) | (Key::Char(c), Mods::SHIFT) => {
                if let Some(edit) = panel.editing.as_mut() {
                    crate::text::insert_at(&mut edit.value, &mut edit.caret, c);
                }
                Step::Stay
            }
            _ => Step::Stay,
        };
    }

    let shown = view.matching(&panel.query);
    let on_settings = panel.tab == Tab::Config;
    // Taken, not read: a confirmation is about the key that was just pressed,
    // so anything other than a second ctrl+d ends it. Leaving it standing is
    // how a ctrl+d pressed two rows later resets the wrong setting.
    let armed = panel.pending_reset.take();
    match (press.key, press.mods) {
        // Unset, on two presses of ctrl+d — the one gesture every panel takes
        // something away with (`/provider`, `/plugin`, `/resume`, `/bg`). It
        // was Delete, which on a Mac keyboard is fn+delete: the key labelled
        // delete sends a backspace, so the reset could not be reached. The first
        // press arms the row it is on; the second puts that setting back to
        // what this build does when nobody has said.
        (Key::Char('d'), Mods::CTRL) if on_settings => {
            let Some(row) = shown.get(panel.cursor) else {
                return Step::Stay;
            };
            if armed.as_deref() == Some(row.id.as_str()) {
                return Step::Reset { id: row.id.clone() };
            }
            panel.pending_reset = Some(row.id.clone());
            Step::Stay
        }
        // The tab row. Tab forward, shift-tab back — the keys every other tabbed
        // thing on a terminal uses, so nothing has to be learned. Left and right
        // do the same, because the row is drawn horizontally and a person who
        // sees `Config | Status | Usage | Stats` will reach for them.
        // Left and right are **always** the page tabs, and Tab does the same.
        //
        // They were the inner row on a page that had one, for a day, and that
        // made Stats a dead end: a person who had been moving along the tabs
        // with the arrows arrived there and could only cycle its two inner
        // pages for ever. One key, one row — and the row it walks is the one a
        // person has been walking all along.
        (Key::Tab, Mods::NONE) | (Key::Right, _) => {
            let next = panel.tab.cycled(1);
            panel.show(next);
            Step::Stay
        }
        (Key::BackTab, _) | (Key::Tab, Mods::SHIFT) | (Key::Left, _) => {
            let next = panel.tab.cycled(-1);
            panel.show(next);
            Step::Stay
        }
        // Escape does the innermost thing, the same rule the composer's Escape
        // follows: out of what is typed, then out of the panel. Clearing first
        // is what makes a filter recoverable — a person who has narrowed the
        // list to nothing wants the unfiltered list back, and closing the panel
        // would throw the panel away with the search.
        (Key::Esc, _) | (Key::Char('c'), Mods::CTRL) => {
            if on_settings && !panel.query.is_empty() {
                panel.clear_search();
                Step::Stay
            } else {
                Step::Close
            }
        }
        // Up and down walk whatever the page puts under the arrows: the
        // highlight on the settings list, the inner row of tabs on a page that
        // has one, and the page itself on a page that has neither. A page with
        // an inner row still scrolls — with the page keys and the wheel, which
        // is what they are for.
        (Key::Up, _) | (Key::Char('k'), Mods::CTRL) => {
            step_arrow(panel, shown.len(), -1);
            Step::Stay
        }
        (Key::Down, _) | (Key::Char('j'), Mods::CTRL) => {
            step_arrow(panel, shown.len(), 1);
            Step::Stay
        }
        // The page keys always move the page, on every page that has one to
        // move. They are the way to scroll a page whose arrows are walking its
        // inner row of tabs.
        (Key::PageUp, _) => {
            match on_settings {
                true => {
                    panel.move_by(-10, shown.len());
                }
                false => {
                    panel.scroll = panel.scroll.saturating_sub(10);
                }
            }
            Step::Stay
        }
        (Key::PageDown, _) => {
            match on_settings {
                true => {
                    panel.move_by(10, shown.len());
                }
                false => {
                    panel.scroll = panel.scroll.saturating_add(10);
                }
            }
            Step::Stay
        }
        (Key::Backspace, _) => {
            if on_settings {
                panel.backspace_search();
            }
            Step::Stay
        }
        // An ordinary character goes into the search box, and the list narrows
        // as it is typed. **Every** ordinary character, and that is the point:
        // there is no "key that opens the search box", so there is no key whose
        // own character has to be swallowed to open it. `/` is a slash here
        // like anywhere else — which is what makes searching for a path
        // possible at all.
        //
        // Only on the settings page: the other pages have no box to draw and
        // nothing to filter, and a page that quietly collected characters into a
        // field it is not showing is a page holding state nobody can see.
        (Key::Char(c), Mods::NONE) | (Key::Char(c), Mods::SHIFT) if on_settings => {
            panel.type_into_search(c);
            Step::Stay
        }
        // Confirm the highlighted row: cycle it, or open an editor when the kind
        // has no cycle to offer.
        (Key::Enter, _) if on_settings => {
            let Some(row) = shown.get(panel.cursor) else {
                return Step::Stay;
            };
            if row.id == NEWLINE_KEYS {
                panel.keybindings = Some(KeybindingEditor::opening(&row.value));
                return Step::Stay;
            }
            // Picked from a list rather than typed: the value is a list of
            // words a person would otherwise have to look up.
            if let Some(editor) = crate::footer_editor::FooterEditor::for_row(&row.id, &row.value) {
                panel.footer = Some(editor);
                return Step::Stay;
            }
            if row.kind.needs_typing() {
                panel.editing = Some(Edit::opening(row.id.clone(), row.value.clone()));
                Step::Stay
            } else {
                match row.kind.cycled(&row.value) {
                    Some(value) => Step::Set {
                        id: row.id.clone(),
                        value,
                    },
                    // A kind with neither a cycle nor typing is a setting this
                    // build cannot change; the row stays, the key does nothing,
                    // and nothing pretends otherwise.
                    None => Step::Stay,
                }
            }
        }
        _ => Step::Stay,
    }
}

/// Reading the settings, and changing one.
///
/// Filled by whoever launches the screen, taken by the screen when it runs — the
/// same shape as the agent connection (`crate::plugin::ConnectionSvc`), and for
/// the same reason: what the screen knows about the product came over a seam,
/// not out of a service of the product's own (`docs/adr/0022` §3).
pub trait Settings: Send + Sync {
    /// Initial history layout budget; older rows are measured as the reader
    /// scrolls upwards. None retains eager full-history layout.
    fn history_replay_rows(&self) -> Option<usize> {
        Some(1_000)
    }

    /// The settings as they are now.
    ///
    /// Asked again when the panel opens and after every change, so a file edited
    /// behind the screen's back is whatever the file says rather than what was
    /// true when the session started.
    fn rows(&self) -> SettingsView;

    /// Set `id` to `value`, and answer with the settings as they are after it.
    ///
    /// `Err` is a refusal — a value the host will not take, a file it cannot
    /// write — and the message is drawn as it stands. Answering with the rows
    /// rather than `()` is not politeness: a change may take effect by rebuilding
    /// the agent, and re-reading is what tells the panel whether it did.
    fn set(&self, id: &str, value: &str) -> Result<SettingsView, String>;

    /// Put `id` back to what this build does when nobody has said.
    ///
    /// Not `set` with the default's current value: this **unsets** it, so the
    /// setting follows the build from then on, while writing today's default
    /// pins it to a value that stops following. A person who asks for "default"
    /// means the first, and only the launcher can tell the two apart.
    fn reset(&self, id: &str) -> Result<SettingsView, String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newline_editor_records_then_confirms_and_refuses_conflicts() {
        use crate::surface::{Key, KeyPress};
        let mut editor = KeybindingEditor::opening("default");
        assert_eq!(editor.key(KeyPress::plain(Key::Enter)), Step::Stay);
        editor.key(KeyPress::plain(Key::Enter)); // reserved submit
        assert!(editor.error.is_some());
        assert_eq!(editor.mode, KeybindingMode::Capture);
        editor.key(crate::keymap::parse_chord("alt+j").unwrap());
        assert!(matches!(editor.mode, KeybindingMode::Confirm(_)));
        let Step::Set { id, value } = editor.key(KeyPress::plain(Key::Enter)) else {
            panic!("save")
        };
        assert_eq!(id, NEWLINE_KEYS);
        assert!(value.contains("alt+j"));
        assert!(value.contains("ctrl+j"));
        editor.mode = KeybindingMode::Manual(Edit::opening(NEWLINE_KEYS.into(), "enter".into()));
        assert_eq!(editor.key(KeyPress::plain(Key::Enter)), Step::Stay);
        assert!(editor.error.is_some());
    }

    #[test]
    fn shortcut_paste_only_edits_manual_text_and_escape_preserves_settings() {
        use crate::surface::{Key, KeyPress};
        let mut panel = Panel {
            keybindings: Some(KeybindingEditor::opening("alt+j")),
            ..Panel::default()
        };
        assert!(!paste(&mut panel, "malt+j"));
        key(
            &SettingsView::default(),
            &mut panel,
            KeyPress::plain(Key::Char('m')),
        );
        panel.keybindings.as_mut().unwrap().key(KeyPress::ctrl('u'));
        assert!(paste(&mut panel, "alt+j, ctrl+j"));
        let Step::Set { value, .. } = key(
            &SettingsView::default(),
            &mut panel,
            KeyPress::plain(Key::Enter),
        ) else {
            panic!("save")
        };
        assert_eq!(value, "alt+j, ctrl+j");
        key(
            &SettingsView::default(),
            &mut panel,
            KeyPress::plain(Key::Esc),
        );
        key(
            &SettingsView::default(),
            &mut panel,
            KeyPress::plain(Key::Esc),
        );
        assert!(panel.keybindings.is_none());
    }

    /// The search box's caret is a public byte offset. One that lands inside a
    /// Chinese character (byte 1 of the three in "模") must be snapped, not
    /// sliced at: the slice would panic in the middle of a key press.
    #[test]
    fn backspace_in_the_search_box_never_slices_inside_a_character() {
        let mut panel = Panel {
            query: "模型".into(),
            query_caret: 1,
            ..Panel::default()
        };
        assert!(!panel.backspace_search(), "no whole character before it");
        assert_eq!(panel.query, "模型");

        panel.query_caret = 4; // inside "型": snaps back to after "模"
        assert!(panel.backspace_search());
        assert_eq!(panel.query, "型");
        assert_eq!(panel.query_caret, 0);

        panel.query_caret = 2; // inside "型" again: typing lands before it
        panel.type_into_search('新');
        assert_eq!(panel.query, "新型");
        assert_eq!(panel.query_caret, "新".len());
    }

    fn row(id: &str, label: &str, value: &str, kind: SettingKind) -> SettingRow {
        SettingRow {
            id: id.into(),
            label: label.into(),
            value: value.into(),
            kind,
            applies: Applies::Reload,
        }
    }

    #[test]
    fn a_boolean_flips_and_a_choice_cycles_and_wraps() {
        assert_eq!(
            SettingKind::Boolean.cycled("true"),
            Some("false".to_string())
        );
        let three = SettingKind::Choice(vec!["a".into(), "b".into(), "c".into()]);
        assert_eq!(three.cycled("a"), Some("b".to_string()));
        assert_eq!(three.cycled("c"), Some("a".to_string()), "it wraps");
    }

    #[test]
    fn a_choice_that_does_not_offer_the_current_value_starts_at_the_first() {
        // A value set by hand, or an option this build no longer has. The key has
        // to do something: a dead confirm on a live row is indistinguishable
        // from a hang.
        let two = SettingKind::Choice(vec!["a".into(), "b".into()]);
        assert_eq!(two.cycled("nowhere"), Some("a".to_string()));
    }

    #[test]
    fn the_typed_kinds_have_no_cycle_to_offer() {
        assert_eq!(SettingKind::Text.cycled("anything"), None);
        assert_eq!(SettingKind::Integer { min: 0, max: 9 }.cycled("3"), None);
        assert!(SettingKind::Integer { min: 0, max: 9 }.needs_typing());
        assert!(SettingKind::Text.needs_typing());
        assert!(!SettingKind::Boolean.needs_typing());
    }

    #[test]
    fn an_unset_optional_is_a_third_state_and_not_a_synonym_for_false() {
        let kind = SettingKind::OptionalBoolean;
        assert_eq!(kind.cycled("auto"), Some("enabled".to_string()));
        assert_eq!(kind.cycled("enabled"), Some("disabled".to_string()));
        assert_eq!(
            kind.cycled("disabled"),
            Some("auto".to_string()),
            "and back to where it started, rather than off the end"
        );
    }

    #[test]
    fn a_choice_with_nothing_to_choose_is_a_refusal_not_a_panic() {
        // `%` by zero, caught at the one place it could happen.
        assert_eq!(SettingKind::Choice(Vec::new()).cycled("a"), None);
    }

    #[test]
    fn search_reads_the_three_things_the_row_shows() {
        let view = SettingsView::new(vec![
            row("ui.theme", "主题", "dark", SettingKind::Choice(vec![])),
            row(
                "coding.max_rounds",
                "单回合最大轮数",
                "50",
                SettingKind::Text,
            ),
        ]);
        assert_eq!(view.matching("theme").len(), 1, "by id");
        assert_eq!(view.matching("主题").len(), 1, "by label");
        assert_eq!(view.matching("50").len(), 1, "by value");
        assert_eq!(view.matching("THEME").len(), 1, "case does not matter");
        assert_eq!(view.matching("").len(), 2, "everything, with nothing typed");
        assert!(view.matching("nope").is_empty());
    }

    #[test]
    fn an_unset_value_is_a_value_and_stays_searchable() {
        // The empty string is what "unset" looks like on the row, and a row that
        // vanished from a search would be a row a person cannot reach.
        let view = SettingsView::new(vec![row(
            "init_prompt_file",
            "自定义",
            "",
            SettingKind::Text,
        )]);
        assert_eq!(view.matching("").len(), 1);
        assert_eq!(view.matching("init").len(), 1);
    }

    // ---- the keys ---------------------------------------------------------

    use crate::surface::{Key, KeyPress, Mods};

    fn view() -> SettingsView {
        SettingsView::new(vec![
            row("a.first", "第一", "true", SettingKind::Boolean),
            row(
                "b.second",
                "第二",
                "50",
                SettingKind::Integer { min: 0, max: 99 },
            ),
            row(
                "c.third",
                "第三",
                "dark",
                SettingKind::Choice(vec!["auto".into(), "dark".into()]),
            ),
        ])
    }

    /// The pointer moving off a row ends a reset armed on it, as the arrows do.
    #[test]
    fn pointing_elsewhere_ends_an_armed_reset() {
        let mut panel = Panel::new();
        panel.pending_reset = Some("a.first".into());
        assert!(panel.point_at(1, 3));
        assert!(panel.pending_reset.is_none());
    }

    /// Unsetting takes two presses, and the confirmation does not outlive the
    /// row it was about.
    ///
    /// Both halves are the criterion. The first: this is the one gesture in the
    /// panel that throws something away, and a single key that does it is a key
    /// somebody hits on the way to Backspace. The second is the bug the first
    /// draft of this would have had — an armed confirmation that survived an
    /// arrow press would reset whatever the cursor landed on, which is the
    /// worst possible version of "restore the default".
    #[test]
    fn unsetting_takes_two_presses_and_the_confirmation_dies_with_the_row() {
        let view = view();
        let mut panel = Panel::new();

        assert_eq!(
            key(&view, &mut panel, KeyPress::ctrl('d')),
            Step::Stay,
            "the first press only arms it"
        );
        assert_eq!(panel.pending_reset.as_deref(), Some("a.first"));
        assert_eq!(
            key(&view, &mut panel, KeyPress::ctrl('d')),
            Step::Reset {
                id: "a.first".into()
            },
            "the second does it"
        );
        assert!(panel.pending_reset.is_none(), "and it is spent");

        // Armed, then the cursor moves: the confirmation is gone, and the next
        // ctrl+d arms the row that is now under it rather than resetting it.
        key(&view, &mut panel, KeyPress::ctrl('d'));
        assert_eq!(panel.pending_reset.as_deref(), Some("a.first"));
        key(&view, &mut panel, KeyPress::plain(Key::Down));
        assert!(panel.pending_reset.is_none(), "moving off ends it");
        assert_eq!(
            key(&view, &mut panel, KeyPress::ctrl('d')),
            Step::Stay,
            "so this arms the new row rather than unsetting it"
        );
        assert_eq!(panel.pending_reset.as_deref(), Some("b.second"));
    }

    #[test]
    fn arrows_walk_the_list_and_clamp_at_the_ends() {
        let view = view();
        let mut panel = Panel::new();
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Down)),
            Step::Stay
        );
        assert_eq!(panel.cursor, 1);
        // Past the end it stays put rather than wrapping: a highlight that jumps
        // from the last row to the first reads as a slip.
        for _ in 0..5 {
            key(&view, &mut panel, KeyPress::plain(Key::Down));
        }
        assert_eq!(panel.cursor, 2, "clamped to the last row");
        for _ in 0..9 {
            key(&view, &mut panel, KeyPress::plain(Key::Up));
        }
        assert_eq!(panel.cursor, 0, "and to the first");
    }

    #[test]
    fn a_confirm_on_a_boolean_cycles_it_and_changes_nothing_else() {
        let view = view();
        let mut panel = Panel::new();
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Enter)),
            Step::Set {
                id: "a.first".into(),
                value: "false".into()
            },
            "a boolean flips"
        );
        assert_eq!(panel.editing, None, "and no editor opens");
    }

    #[test]
    fn a_confirm_on_a_choice_cycles_and_on_a_number_opens_the_field() {
        let view = view();
        let mut panel = Panel::new();
        panel.cursor = 2;
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Enter)),
            Step::Set {
                id: "c.third".into(),
                value: "auto".into()
            }
        );

        panel.cursor = 1;
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Enter)),
            Step::Stay,
            "a number has no cycle"
        );
        assert_eq!(
            panel.editing,
            Some(Edit::opening("b.second".into(), "50".into())),
            "so the field opens with the value that is there"
        );
    }

    /// The field is prefilled with the value that is there, so it has to be
    /// editable *in place*. Without a caret to move, "prefilled" buys nothing:
    /// changing `8080` to `9090` is four backspaces and four digits, which is
    /// what it would have been with an empty field.
    #[test]
    fn the_open_field_can_be_edited_anywhere_in_it_not_only_at_the_end() {
        let view = view();
        let mut panel = Panel::new();
        panel.cursor = 1;
        key(&view, &mut panel, KeyPress::plain(Key::Enter));
        assert_eq!(
            panel.editing.as_ref().map(|e| (e.value.as_str(), e.caret)),
            Some(("50", 2)),
            "it opens on the value, caret at the end"
        );

        // Home, then type: the new character lands at the front.
        key(&view, &mut panel, KeyPress::plain(Key::Home));
        key(&view, &mut panel, KeyPress::ch('1'));
        assert_eq!(
            panel.editing.as_ref().map(|e| e.value.as_str()),
            Some("150"),
            "typing goes in at the caret, not at the end"
        );

        // `150`, caret after the `1`. Right puts it on the `0`, and delete
        // takes the character it is on — not the one behind it.
        key(&view, &mut panel, KeyPress::plain(Key::Right));
        key(&view, &mut panel, KeyPress::plain(Key::Delete));
        assert_eq!(
            panel.editing.as_ref().map(|e| e.value.as_str()),
            Some("15"),
            "delete takes the character the caret is on"
        );

        // And backspace still takes the one before it — from the middle now.
        key(&view, &mut panel, KeyPress::plain(Key::Left));
        key(&view, &mut panel, KeyPress::plain(Key::Backspace));
        assert_eq!(
            panel.editing.as_ref().map(|e| (e.value.as_str(), e.caret)),
            Some(("5", 0)),
            "backspace works from the middle, and the caret follows it"
        );

        // End puts it back at the tail, where appending works as it always did.
        key(&view, &mut panel, KeyPress::plain(Key::End));
        key(&view, &mut panel, KeyPress::ch('9'));
        assert_eq!(panel.editing.as_ref().map(|e| e.value.as_str()), Some("59"));
    }

    /// While the field has the keyboard, `Delete` is a character — not the
    /// "restore this setting's default" gesture the list binds it to. One key,
    /// two meanings, told apart by whether a field is open; getting it wrong
    /// throws away a setting while someone is editing a different one.
    #[test]
    fn delete_edits_the_field_rather_than_resetting_the_row_under_it() {
        let view = view();
        let mut panel = Panel::new();
        panel.cursor = 1;
        key(&view, &mut panel, KeyPress::plain(Key::Enter));
        key(&view, &mut panel, KeyPress::plain(Key::Home));
        let step = key(&view, &mut panel, KeyPress::plain(Key::Delete));
        assert_eq!(step, Step::Stay, "nothing was reset");
        assert_eq!(
            panel.editing.as_ref().map(|e| e.value.as_str()),
            Some("0"),
            "it edited the text instead"
        );
    }

    #[test]
    fn while_a_field_is_open_nothing_else_takes_a_key() {
        // The failure this rules out: an arrow that walked the list under the
        // text being typed would change which setting the text is for, and the
        // person would not find out until they saved.
        let view = view();
        let mut panel = Panel::new();
        panel.cursor = 1;
        key(&view, &mut panel, KeyPress::plain(Key::Enter));
        assert!(panel.editing.is_some());

        for press in [
            KeyPress::plain(Key::Down),
            KeyPress::plain(Key::Up),
            KeyPress::ch('7'),
            KeyPress::plain(Key::Backspace),
        ] {
            key(&view, &mut panel, press);
        }
        assert_eq!(panel.cursor, 1, "the list did not move under the field");
        assert_eq!(
            panel.editing.as_ref().map(|e| e.value.as_str()),
            Some("50"),
            "and what is typed went into the field, not the search box"
        );
    }

    #[test]
    fn the_field_types_and_enter_sends_what_it_holds() {
        let view = view();
        let mut panel = Panel::new();
        panel.cursor = 1;
        key(&view, &mut panel, KeyPress::plain(Key::Enter));
        key(&view, &mut panel, KeyPress::plain(Key::Backspace));
        key(&view, &mut panel, KeyPress::plain(Key::Backspace));
        key(&view, &mut panel, KeyPress::ch('6'));
        key(&view, &mut panel, KeyPress::ch('0'));
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Enter)),
            Step::Set {
                id: "b.second".into(),
                value: "60".into()
            }
        );
        assert_eq!(panel.editing, None, "and the field closes on the way out");
    }

    #[test]
    fn escape_abandons_the_field_without_changing_the_setting() {
        // A field that wrote half a number back on the way out would change a
        // setting nobody confirmed.
        let view = view();
        let mut panel = Panel::new();
        panel.cursor = 1;
        key(&view, &mut panel, KeyPress::plain(Key::Enter));
        key(&view, &mut panel, KeyPress::ch('9'));
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Esc)),
            Step::Stay
        );
        assert_eq!(panel.editing, None, "the field is gone");
    }

    #[test]
    fn the_panel_opens_in_the_search_box_and_typing_filters_it() {
        // There is no key that opens the search box: the panel *is* in it, and
        // an ordinary character is a search character. The version this replaced
        // bound `/` to "start searching" and ate the slash doing it, so a person
        // searching for a path lost the character that says "path" and watched
        // the list go blank.
        let view = view();
        let mut panel = Panel::new();
        assert_eq!(panel.query, "", "nothing typed yet");
        assert_eq!(view.matching(&panel.query).len(), 3, "and everything shows");

        for c in "第一".chars() {
            assert_eq!(key(&view, &mut panel, KeyPress::ch(c)), Step::Stay);
        }
        assert_eq!(panel.query, "第一");
        assert_eq!(
            view.matching(&panel.query).len(),
            1,
            "and the list narrowed as it was typed, with no key pressed first"
        );
    }

    #[test]
    fn a_slash_is_a_slash_and_searching_for_a_path_is_possible() {
        // The regression this whole change is about, pinned: `/` is a character
        // like any other. It used to be the key that opened the box and was
        // swallowed doing it, so `/usr` searched for `usr`.
        let view = view();
        let mut panel = Panel::new();
        for c in "/usr/local".chars() {
            key(&view, &mut panel, KeyPress::ch(c));
        }
        assert_eq!(panel.query, "/usr/local", "every character arrived");
    }

    #[test]
    fn escape_clears_what_is_typed_before_it_closes_the_panel() {
        // A filter is recoverable: someone who has narrowed the list to nothing
        // wants the unfiltered list back, and closing would take the panel away
        // with the search.
        let view = view();
        let mut panel = Panel::new();
        for c in "zzz".chars() {
            key(&view, &mut panel, KeyPress::ch(c));
        }
        assert!(view.matching(&panel.query).is_empty());

        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Esc)),
            Step::Stay,
            "the first escape clears"
        );
        assert_eq!(panel.query, "", "and the list is whole again");
        assert_eq!(view.matching(&panel.query).len(), 3);

        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Esc)),
            Step::Close,
            "and now, with nothing left to clear, it closes"
        );
    }

    #[test]
    fn typing_in_the_search_box_goes_back_to_the_first_row() {
        // The list under the cursor just changed, so staying at the same index
        // would be pointing at a different setting.
        let view = view();
        let mut panel = Panel::new();
        panel.cursor = 2;
        key(&view, &mut panel, KeyPress::ch('第'));
        assert_eq!(panel.cursor, 0);
    }

    #[test]
    fn enter_still_takes_the_highlighted_row_while_the_search_box_has_the_keyboard() {
        // The thing that would break if the box "had focus" in the modal sense:
        // enter must go on confirming the row. A panel where typing filters and
        // enter does nothing is a panel nobody can change anything in.
        let view = view();
        let mut panel = Panel::new();
        for c in "第一".chars() {
            key(&view, &mut panel, KeyPress::ch(c));
        }
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Enter)),
            Step::Set {
                id: "a.first".into(),
                value: "false".into()
            },
            "the filtered, highlighted row is the one enter takes"
        );
    }

    #[test]
    fn backspace_in_the_search_box_takes_a_character_not_a_byte() {
        let view = view();
        let mut panel = Panel::new();
        for c in "第一".chars() {
            key(&view, &mut panel, KeyPress::ch(c));
        }
        assert_eq!(panel.query, "第一");
        key(&view, &mut panel, KeyPress::plain(Key::Backspace));
        assert_eq!(panel.query, "第", "one character, not one byte");
        key(&view, &mut panel, KeyPress::plain(Key::Backspace));
        assert_eq!(panel.query, "");
        // And at the start it is a no-op rather than a panic — and not a close.
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Backspace)),
            Step::Stay
        );
        assert_eq!(panel.query, "");
    }

    #[test]
    fn confirming_with_nothing_matching_does_nothing() {
        // A filtered-to-nothing list has no row to change, and a key that did
        // something anyway would be changing a setting nobody can see.
        let view = view();
        let mut panel = Panel::new();
        for c in "zzzz".chars() {
            key(&view, &mut panel, KeyPress::ch(c));
        }
        assert!(view.matching(&panel.query).is_empty());
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Enter)),
            Step::Stay
        );
    }

    #[test]
    fn the_search_box_and_a_rows_field_do_not_both_type() {
        // One keyboard, one destination: with a row's field open, characters go
        // there — and the search box keeps what it had.
        let view = view();
        let mut panel = Panel::new();
        key(&view, &mut panel, KeyPress::ch('第'));
        panel.cursor = 1;
        key(&view, &mut panel, KeyPress::plain(Key::Enter));
        assert!(panel.editing.is_some(), "the number's field is open");

        key(&view, &mut panel, KeyPress::ch('9'));
        assert_eq!(
            panel.editing.as_ref().map(|e| e.value.as_str()),
            Some("509"),
            "the 9 went into the field"
        );
        assert_eq!(panel.query, "第", "and the search box is untouched");
    }

    // ---- the tabs ---------------------------------------------------------

    #[test]
    fn tab_and_shift_tab_walk_the_pages_and_wrap() {
        // The keys every other tabbed thing on a terminal uses. Wrapping rather
        // than stopping, because all four are drawn on the row: reaching the end
        // and going on should land on the first, which is what the row looks
        // like it would do.
        //
        // Written because falsification found it missing: switching pages off
        // altogether left the whole suite green.
        let view = view();
        let mut panel = Panel::new();
        assert_eq!(panel.tab, Tab::Config, "the settings are what it opens on");

        for want in [Tab::Status, Tab::Usage, Tab::Stats, Tab::Config] {
            assert_eq!(
                key(&view, &mut panel, KeyPress::plain(Key::Tab)),
                Step::Stay
            );
            assert_eq!(panel.tab, want, "tab forward walks the row");
        }
        for want in [Tab::Stats, Tab::Usage, Tab::Status, Tab::Config] {
            assert_eq!(
                key(&view, &mut panel, KeyPress::new(Key::Tab, Mods::SHIFT)),
                Step::Stay
            );
            assert_eq!(panel.tab, want, "shift-tab walks it back");
        }
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::BackTab)),
            Step::Stay
        );
        assert_eq!(
            panel.tab,
            Tab::Stats,
            "and back-tab goes back from the first to the last, wrapping"
        );
    }

    #[test]
    fn a_field_with_the_keyboard_keeps_tab_too() {
        // The same rule the arrows keep: while a row's field is open, nothing
        // else takes a key. Tab included — a page switch mid-edit would leave an
        // edit for a row on a page that is no longer showing, which is the state
        // `Panel::show` clears precisely by not being reachable this way.
        let view = view();
        let mut panel = Panel::new();
        panel.cursor = 1;
        key(&view, &mut panel, KeyPress::plain(Key::Enter));
        assert!(panel.editing.is_some(), "the number's field is open");

        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Tab)),
            Step::Stay
        );
        assert_eq!(panel.tab, Tab::Config, "the page did not move");
        assert!(
            panel.editing.is_some(),
            "and the field still has the keyboard"
        );

        // Escape gives the field up, and *then* Tab moves the page.
        key(&view, &mut panel, KeyPress::plain(Key::Esc));
        assert_eq!(panel.editing, None);
        key(&view, &mut panel, KeyPress::plain(Key::Tab));
        assert_eq!(panel.tab, Tab::Status);
    }

    #[test]
    fn left_and_right_also_walk_the_pages_because_that_is_what_the_row_looks_like() {
        // The row is drawn horizontally. Someone who sees it will reach for the
        // arrows; telling them to use tab instead would be a row that does not
        // do what it looks like.
        let view = view();
        let mut panel = Panel::new();
        key(&view, &mut panel, KeyPress::plain(Key::Right));
        assert_eq!(panel.tab, Tab::Status);
        key(&view, &mut panel, KeyPress::plain(Key::Left));
        assert_eq!(panel.tab, Tab::Config);
    }

    #[test]
    fn a_page_other_than_the_settings_takes_no_typing_and_no_enter() {
        // The other pages have no box and nothing to filter. A page that quietly
        // collected characters into a field it is not showing would be holding
        // state nobody can see, and an enter that changed an invisible row would
        // be worse.
        let view = view();
        let mut panel = Panel::new();
        key(&view, &mut panel, KeyPress::plain(Key::Tab));
        assert_eq!(panel.tab, Tab::Status);

        for c in "abc".chars() {
            assert_eq!(key(&view, &mut panel, KeyPress::ch(c)), Step::Stay);
        }
        assert_eq!(panel.query, "", "nothing was collected");
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Enter)),
            Step::Stay,
            "and enter has nothing to take"
        );
        assert_eq!(panel.editing, None);
    }

    #[test]
    fn the_search_survives_a_trip_to_another_page() {
        // The filter belongs to the panel rather than to a page: someone who
        // typed one, looked at the status page and came back would not expect it
        // thrown away.
        //
        // The edit case is not in here because it cannot arise: while a field has
        // the keyboard no key moves the page (see
        // `a_field_with_the_keyboard_keeps_tab_too`), so there is no trip that
        // could leave one behind.
        let view = view();
        let mut panel = Panel::new();
        // `第一` and not just `第`: all three labels start with `第`, so the
        // shorter query narrows nothing and would let this pass without the
        // filter doing any work.
        for c in "第一".chars() {
            key(&view, &mut panel, KeyPress::ch(c));
        }
        assert_eq!(panel.query, "第一");
        assert_eq!(view.matching(&panel.query).len(), 1, "and it filters");

        key(&view, &mut panel, KeyPress::plain(Key::Tab));
        assert_eq!(panel.query, "第一", "the search came along");
        assert_eq!(panel.tab, Tab::Status);

        // Status → Usage → Stats → Config: three more, wrapping at the end.
        for want in [Tab::Usage, Tab::Stats, Tab::Config] {
            key(&view, &mut panel, KeyPress::plain(Key::Tab));
            assert_eq!(panel.tab, want);
        }
        assert_eq!(panel.query, "第一", "with the filter still typed");
        assert_eq!(view.matching(&panel.query).len(), 1, "and it still filters");
    }

    #[test]
    fn escape_still_closes_from_a_page_that_has_nothing_to_clear() {
        // Escape's innermost thing is the search, and there is none on the other
        // pages — so the first escape closes rather than being swallowed.
        let view = view();
        let mut panel = Panel::new();
        key(&view, &mut panel, KeyPress::plain(Key::Tab));
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Esc)),
            Step::Close
        );

        // And on the settings page with a filter typed, it clears first.
        let mut panel = Panel::new();
        key(&view, &mut panel, KeyPress::ch('第'));
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Esc)),
            Step::Stay
        );
        assert_eq!(panel.query, "");
        assert_eq!(
            key(&view, &mut panel, KeyPress::plain(Key::Esc)),
            Step::Close
        );
    }

    #[test]
    fn every_page_is_reachable_from_every_other_page() {
        // `cycled` is the whole navigation, so an ordering bug would strand a
        // page. Walked rather than assumed.
        for from in Tab::ALL {
            let mut seen = vec![from];
            let mut at = from;
            for _ in 0..Tab::ALL.len() - 1 {
                at = at.cycled(1);
                seen.push(at);
            }
            for tab in Tab::ALL {
                assert!(seen.contains(&tab), "{tab:?} unreachable from {from:?}");
            }
            assert_eq!(at.cycled(1), from, "and one more wraps to where we began");
        }
    }

    #[test]
    fn showing_the_page_you_are_already_on_changes_nothing() {
        let mut panel = Panel::new();
        assert!(!panel.show(Tab::Config), "already there");
        assert!(panel.show(Tab::Status), "and this is a change");
    }
}
