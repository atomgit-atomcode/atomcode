//! The two `/config` editors for the status row: tick and order its fields,
//! and pick a colour for each.
//!
//! The values they write are the same comma lists a person could type
//! (`crate::footer`), so the file, `/config`'s check and the row read one
//! format; these are a way to fill it in without knowing it.

use crate::footer::{parse_color, Field, Footer, DEFAULT_FIELDS, ROLES};
use crate::frame::{Line, Span, Style};
use crate::i18n::{t, Msg};
use crate::settings::{Edit, Step, FOOTER_COLORS, FOOTER_SEGMENTS};
use crate::surface::{Key, KeyPress, Mods};
use crate::theme::{self, Role};

/// How many choices are drawn at once; the list scrolls with the cursor.
const VISIBLE: usize = 12;

/// Which of the two is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FooterEditor {
    Fields(FieldsEditor),
    Colors(ColorsEditor),
}

/// What a key did to the editor.
pub enum Outcome {
    /// Stay open; maybe with a change to send.
    Step(Step),
    /// Put the editor away.
    Close,
}

impl FooterEditor {
    /// The editor for this setting row, if it has one.
    pub fn for_row(id: &str, value: &str) -> Option<FooterEditor> {
        match id {
            FOOTER_SEGMENTS => Some(FooterEditor::Fields(FieldsEditor::opening(value))),
            FOOTER_COLORS => Some(FooterEditor::Colors(ColorsEditor::opening(value))),
            _ => None,
        }
    }

    pub fn key(&mut self, press: KeyPress) -> Outcome {
        match self {
            FooterEditor::Fields(editor) => editor.key(press),
            FooterEditor::Colors(editor) => editor.key(press),
        }
    }

    pub fn lines(&self) -> Vec<Line> {
        match self {
            FooterEditor::Fields(editor) => editor.lines(),
            FooterEditor::Colors(editor) => editor.lines(),
        }
    }

    /// Say why a write was refused, under the list.
    pub fn refused(&mut self, why: String) {
        match self {
            FooterEditor::Fields(editor) => editor.error = Some(why),
            FooterEditor::Colors(editor) => editor.error = Some(why),
        }
    }

    /// The field a typed colour goes into, when one is being typed.
    pub fn typing(&mut self) -> Option<&mut Edit> {
        match self {
            FooterEditor::Colors(ColorsEditor {
                picking: Some(Pick {
                    custom: Some(edit), ..
                }),
                ..
            }) => Some(edit),
            _ => None,
        }
    }
}

/// Every field, ticked or not, in the order the row would show the ticked ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldsEditor {
    pub items: Vec<(Field, bool)>,
    pub cursor: usize,
    pub error: Option<String>,
}

impl FieldsEditor {
    /// The shown fields first, in their order, then the rest as the catalogue
    /// lists them.
    pub fn opening(value: &str) -> Self {
        let shown = Footer::read(value, "").0.fields;
        let mut items: Vec<(Field, bool)> = shown.iter().map(|f| (*f, true)).collect();
        items.extend(
            Field::ALL
                .iter()
                .filter(|(field, _)| !shown.contains(field))
                .map(|(field, _)| (*field, false)),
        );
        Self {
            items,
            cursor: 0,
            error: None,
        }
    }

    fn shown(&self) -> Vec<Field> {
        self.items
            .iter()
            .filter(|(_, on)| *on)
            .map(|(field, _)| *field)
            .collect()
    }

    fn key(&mut self, press: KeyPress) -> Outcome {
        self.error = None;
        let last = self.items.len().saturating_sub(1);
        let moving = press.mods.alt || press.mods.shift;
        match (press.key, press.mods) {
            (Key::Esc, _) | (Key::Char('c'), Mods::CTRL) => return Outcome::Close,
            (Key::Up, _) if moving && self.cursor > 0 => {
                self.items.swap(self.cursor, self.cursor - 1);
                self.cursor -= 1;
            }
            (Key::Down, _) if moving && self.cursor < last => {
                self.items.swap(self.cursor, self.cursor + 1);
                self.cursor += 1;
            }
            (Key::Up, _) | (Key::Char('k'), Mods::CTRL) => {
                self.cursor = self.cursor.saturating_sub(1)
            }
            (Key::Down, _) | (Key::Char('j'), Mods::CTRL) => {
                self.cursor = (self.cursor + 1).min(last)
            }
            (Key::Char(' '), _) => {
                if let Some((_, on)) = self.items.get_mut(self.cursor) {
                    *on = !*on;
                }
            }
            (Key::Char('d'), Mods::CTRL) => {
                *self = Self::opening("default");
                return Outcome::Step(Step::Reset {
                    id: FOOTER_SEGMENTS.into(),
                });
            }
            (Key::Enter, _) => {
                let shown = self.shown();
                if shown.is_empty() {
                    self.error = Some(t(Msg::FooterFieldsNone).into_owned());
                    return Outcome::Step(Step::Stay);
                }
                // The built-in row is written as no setting at all, so a later
                // build's default reaches a person who never changed it.
                let step = if shown == DEFAULT_FIELDS {
                    Step::Reset {
                        id: FOOTER_SEGMENTS.into(),
                    }
                } else {
                    Step::Set {
                        id: FOOTER_SEGMENTS.into(),
                        value: shown.iter().map(|f| f.id()).collect::<Vec<_>>().join(", "),
                    }
                };
                return Outcome::Step(step);
            }
            _ => {}
        }
        Outcome::Step(Step::Stay)
    }

    fn lines(&self) -> Vec<Line> {
        let mut out = menu(Msg::FooterFieldsMenu);
        let width = Field::ALL.iter().map(|(_, id)| id.len()).max().unwrap_or(0);
        let (from, to) = window(self.cursor, self.items.len());
        if from > 0 {
            out.push(muted("  ..."));
        }
        for (i, (field, on)) in self.items.iter().enumerate().take(to).skip(from) {
            let pointer = if i == self.cursor { ">" } else { " " };
            let tick = if *on { "[x]" } else { "[ ]" };
            let style = if i == self.cursor {
                theme::fg(Role::Accent)
            } else if *on {
                Style::new()
            } else {
                theme::fg(Role::Muted)
            };
            out.push(Line::from_spans(vec![
                Span::styled(format!("{pointer} {tick} {:<width$}  ", field.id()), style),
                Span::styled(
                    t(Msg::FooterFieldAbout { id: field.id() }).into_owned(),
                    theme::fg(Role::Muted),
                ),
            ]));
        }
        if to < self.items.len() {
            out.push(muted("  ..."));
        }
        let order = self
            .shown()
            .iter()
            .map(|f| f.id())
            .collect::<Vec<_>>()
            .join(" > ");
        out.push(muted(&t(Msg::FooterFieldsOrder { order: &order })));
        if let Some(error) = &self.error {
            out.push(Line::styled(error.clone(), theme::fg(Role::Error)));
        }
        out
    }
}

/// The colour list: every field and the separator, each with its colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorsEditor {
    /// `(key, colour)` for the keys that have one; the rest are `auto`.
    pub colors: Vec<(String, String)>,
    pub cursor: usize,
    pub picking: Option<Pick>,
    pub error: Option<String>,
}

/// Choosing the colour of one key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub cursor: usize,
    /// A colour being typed, after `custom…` was chosen.
    pub custom: Option<Edit>,
}

/// The keys of the colour list: the separator, then the fields. First because
/// it is not a field and is coloured once for the whole row.
fn color_keys() -> Vec<&'static str> {
    let mut keys = vec!["separator"];
    keys.extend(Field::ALL.iter().map(|(_, id)| *id));
    keys
}

/// The choices for one key: `auto`, the theme's names, then `custom…`.
fn choices() -> usize {
    ROLES.len() + 2
}

impl ColorsEditor {
    pub fn opening(value: &str) -> Self {
        let mut colors = Vec::new();
        for pair in value.split(',').map(str::trim) {
            if let Some((key, color)) = pair.split_once('=') {
                let key = key.trim().to_ascii_lowercase();
                let color = color.trim();
                // Only what the row would draw: a colour typed wrong into the
                // file would otherwise ride along on every write and have each
                // one refused, and `auto` is what no entry already means.
                if color_keys().contains(&key.as_str())
                    && matches!(parse_color(color), Ok(Some(_)))
                    && !colors.iter().any(|(seen, _)| *seen == key)
                {
                    colors.push((key, color.to_string()));
                }
            }
        }
        Self {
            colors,
            cursor: 0,
            picking: None,
            error: None,
        }
    }

    fn color_of(&self, key: &str) -> Option<&str> {
        self.colors
            .iter()
            .find(|(seen, _)| seen == key)
            .map(|(_, color)| color.as_str())
    }

    /// Set (or, with `None`, clear) one key's colour and write the whole list.
    fn choose(&mut self, key: &str, color: Option<String>) -> Step {
        self.colors.retain(|(seen, _)| seen != key);
        if let Some(color) = color {
            self.colors.push((key.to_string(), color));
        }
        // Written in the list's own order, so the file reads like the editor.
        let keys = color_keys();
        self.colors
            .sort_by_key(|(seen, _)| keys.iter().position(|k| k == seen));
        if self.colors.is_empty() {
            return Step::Reset {
                id: FOOTER_COLORS.into(),
            };
        }
        Step::Set {
            id: FOOTER_COLORS.into(),
            value: self
                .colors
                .iter()
                .map(|(key, color)| format!("{key}={color}"))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    fn key(&mut self, press: KeyPress) -> Outcome {
        self.error = None;
        let keys = color_keys();
        let Some(mut pick) = self.picking.take() else {
            let last = keys.len() - 1;
            match (press.key, press.mods) {
                (Key::Esc, _) | (Key::Char('c'), Mods::CTRL) => return Outcome::Close,
                (Key::Up, _) | (Key::Char('k'), Mods::CTRL) => {
                    self.cursor = self.cursor.saturating_sub(1)
                }
                (Key::Down, _) | (Key::Char('j'), Mods::CTRL) => {
                    self.cursor = (self.cursor + 1).min(last)
                }
                (Key::Char('d'), Mods::CTRL) => {
                    self.colors.clear();
                    return Outcome::Step(Step::Reset {
                        id: FOOTER_COLORS.into(),
                    });
                }
                (Key::Enter, _) => {
                    // Open on the colour it has now.
                    let current = self.color_of(keys[self.cursor]);
                    let cursor = match current {
                        None => 0,
                        Some(color) => ROLES
                            .iter()
                            .position(|(name, _)| name.eq_ignore_ascii_case(color))
                            .map_or(choices() - 1, |at| at + 1),
                    };
                    self.picking = Some(Pick {
                        cursor,
                        custom: None,
                    });
                }
                _ => {}
            }
            return Outcome::Step(Step::Stay);
        };
        let key = keys[self.cursor];
        if let Some(mut edit) = pick.custom.take() {
            match (press.key, press.mods) {
                (Key::Esc, _) => {}
                (Key::Enter, _) => match parse_color(&edit.value) {
                    Ok(_) if !edit.value.trim().is_empty() => {
                        return Outcome::Step(self.choose(key, Some(edit.value.trim().into())));
                    }
                    _ => {
                        self.error = Some(
                            t(Msg::FooterColorInvalid {
                                value: edit.value.trim(),
                            })
                            .into_owned(),
                        );
                        pick.custom = Some(edit);
                    }
                },
                (Key::Backspace, _) => {
                    crate::text::backspace_at(&mut edit.value, &mut edit.caret);
                    pick.custom = Some(edit);
                }
                (Key::Left, _) => {
                    edit.caret = crate::text::step_caret(&edit.value, edit.caret, false);
                    pick.custom = Some(edit);
                }
                (Key::Right, _) => {
                    edit.caret = crate::text::step_caret(&edit.value, edit.caret, true);
                    pick.custom = Some(edit);
                }
                (Key::Char(c), Mods::NONE) | (Key::Char(c), Mods::SHIFT) => {
                    crate::text::insert_at(&mut edit.value, &mut edit.caret, c);
                    pick.custom = Some(edit);
                }
                _ => pick.custom = Some(edit),
            }
            self.picking = Some(pick);
            return Outcome::Step(Step::Stay);
        }
        match (press.key, press.mods) {
            (Key::Esc, _) | (Key::Char('c'), Mods::CTRL) => return Outcome::Step(Step::Stay),
            (Key::Up, _) | (Key::Char('k'), Mods::CTRL) => {
                pick.cursor = pick.cursor.saturating_sub(1)
            }
            (Key::Down, _) | (Key::Char('j'), Mods::CTRL) => {
                pick.cursor = (pick.cursor + 1).min(choices() - 1)
            }
            (Key::Enter, _) => {
                if pick.cursor == 0 {
                    return Outcome::Step(self.choose(key, None));
                }
                if let Some((name, _)) = ROLES.get(pick.cursor - 1) {
                    return Outcome::Step(self.choose(key, Some((*name).into())));
                }
                // `custom…`: start from what is there when it is not a name.
                let typed = self
                    .color_of(key)
                    .filter(|c| !ROLES.iter().any(|(name, _)| name.eq_ignore_ascii_case(c)))
                    .unwrap_or_default()
                    .to_string();
                pick.custom = Some(Edit::opening(FOOTER_COLORS.into(), typed));
            }
            _ => {}
        }
        self.picking = Some(pick);
        Outcome::Step(Step::Stay)
    }

    fn lines(&self) -> Vec<Line> {
        let keys = color_keys();
        let label = |key: &str| match key {
            "separator" => t(Msg::FooterSeparator).into_owned(),
            other => other.to_string(),
        };
        if let Some(pick) = &self.picking {
            let field = label(keys[self.cursor]);
            let mut out = menu(Msg::FooterColorPick { field: &field });
            for i in 0..choices() {
                let pointer = if i == pick.cursor { ">" } else { " " };
                let (text, sample) = if i == 0 {
                    (t(Msg::FooterColorAuto).into_owned(), None)
                } else if let Some((name, role)) = ROLES.get(i - 1) {
                    ((*name).to_string(), Some(theme::fg(*role)))
                } else {
                    (t(Msg::FooterColorCustom).into_owned(), None)
                };
                let style = sample.unwrap_or_else(|| match i == pick.cursor {
                    true => theme::fg(Role::Accent),
                    false => Style::new(),
                });
                out.push(Line::from_spans(vec![
                    Span::styled(format!("{pointer} "), theme::fg(Role::Accent)),
                    Span::styled(text, style),
                ]));
            }
            if let Some(edit) = &pick.custom {
                out.push(muted(&t(Msg::FooterColorCustomPrompt)));
                let (before, after) = edit.value.split_at(edit.caret.min(edit.value.len()));
                out.push(Line::from_spans(vec![
                    Span::styled(format!("  {before}"), theme::fg(Role::Accent)),
                    Span::styled("_".to_string(), theme::fg(Role::Accent)),
                    Span::styled(after.to_string(), theme::fg(Role::Accent)),
                ]));
            }
            if let Some(error) = &self.error {
                out.push(Line::styled(error.clone(), theme::fg(Role::Error)));
            }
            return out;
        }
        let mut out = menu(Msg::FooterColorsMenu);
        let width = keys
            .iter()
            .map(|k| label(k).chars().count())
            .max()
            .unwrap_or(0);
        let (from, to) = window(self.cursor, keys.len());
        if from > 0 {
            out.push(muted("  ..."));
        }
        for (i, key) in keys.iter().enumerate().take(to).skip(from) {
            let pointer = if i == self.cursor { ">" } else { " " };
            let name = label(key);
            let pad = " ".repeat(width.saturating_sub(name.chars().count()));
            let style = match i == self.cursor {
                true => theme::fg(Role::Accent),
                false => Style::new(),
            };
            // The colour drawn in itself, so the list is its own preview.
            let (text, sample) = match self.color_of(key) {
                Some(color) => (
                    color.to_string(),
                    parse_color(color)
                        .ok()
                        .flatten()
                        .map_or(Style::new(), |c| Style::new().fg(c)),
                ),
                None => ("auto".to_string(), theme::fg(Role::Muted)),
            };
            out.push(Line::from_spans(vec![
                Span::styled(format!("{pointer} {name}{pad}  "), style),
                Span::styled(text, sample),
            ]));
        }
        if to < keys.len() {
            out.push(muted("  ..."));
        }
        if let Some(error) = &self.error {
            out.push(Line::styled(error.clone(), theme::fg(Role::Error)));
        }
        out
    }
}

/// The heading, one line per line of the message.
fn menu(msg: Msg<'_>) -> Vec<Line> {
    t(msg)
        .lines()
        .map(|line| Line::styled(line.to_string(), theme::fg(Role::Accent)))
        .collect()
}

fn muted(text: &str) -> Line {
    Line::styled(text.to_string(), theme::fg(Role::Muted))
}

/// The slice of a list of `len` to draw so `cursor` is in it.
fn window(cursor: usize, len: usize) -> (usize, usize) {
    if len <= VISIBLE {
        return (0, len);
    }
    let from = cursor.saturating_sub(VISIBLE / 2).min(len - VISIBLE);
    (from, from + VISIBLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: Key) -> KeyPress {
        KeyPress {
            key,
            mods: Mods::NONE,
        }
    }

    fn set_value(outcome: Outcome) -> String {
        match outcome {
            Outcome::Step(Step::Set { value, .. }) => value,
            _ => panic!("expected a write"),
        }
    }

    #[test]
    fn ticking_and_moving_fields_writes_them_in_order() {
        let mut editor = FieldsEditor::opening("model, cwd");
        assert_eq!(editor.items[0], (Field::Model, true));
        assert_eq!(editor.items[1], (Field::Cwd, true));
        assert!(!editor.items[2].1);
        // Move cwd above model.
        editor.key(press(Key::Down));
        editor.key(KeyPress {
            key: Key::Up,
            mods: Mods::ALT,
        });
        // Tick the third field (the first that was off: `mode`).
        editor.key(press(Key::Down));
        editor.key(press(Key::Down));
        editor.key(press(Key::Char(' ')));
        assert_eq!(set_value(editor.key(press(Key::Enter))), "cwd, model, mode");
    }

    #[test]
    fn the_built_in_row_is_saved_as_no_setting_and_nothing_ticked_is_refused() {
        let mut editor = FieldsEditor::opening("default");
        assert!(matches!(
            editor.key(press(Key::Enter)),
            Outcome::Step(Step::Reset { .. })
        ));
        let mut editor = FieldsEditor::opening("model");
        editor.key(press(Key::Char(' ')));
        assert!(matches!(
            editor.key(press(Key::Enter)),
            Outcome::Step(Step::Stay)
        ));
        assert!(editor.error.is_some());
        assert!(matches!(editor.key(press(Key::Esc)), Outcome::Close));
    }

    #[test]
    fn a_colour_is_picked_from_the_theme_or_typed() {
        let mut editor = ColorsEditor::opening("clock=244");
        // `mode` (after the separator) → accent: auto, brand, accent.
        editor.key(press(Key::Down));
        editor.key(press(Key::Enter));
        editor.key(press(Key::Down));
        editor.key(press(Key::Down));
        assert_eq!(
            set_value(editor.key(press(Key::Enter))),
            "mode=accent, clock=244"
        );
        assert!(editor.picking.is_none());
        // `member` → custom #a6e3a1, after a typo is refused.
        editor.key(press(Key::Down));
        editor.key(press(Key::Enter));
        for _ in 0..choices() {
            editor.key(press(Key::Down));
        }
        editor.key(press(Key::Enter));
        for c in "#zz".chars() {
            editor.key(press(Key::Char(c)));
        }
        assert!(matches!(
            editor.key(press(Key::Enter)),
            Outcome::Step(Step::Stay)
        ));
        assert!(editor.error.is_some());
        for _ in 0..3 {
            editor.key(press(Key::Backspace));
        }
        for c in "#a6e3a1".chars() {
            editor.key(press(Key::Char(c)));
        }
        assert_eq!(
            set_value(editor.key(press(Key::Enter))),
            "mode=accent, member=#a6e3a1, clock=244"
        );
        // Back to auto clears it; clearing the last one is a reset.
        let mut editor = ColorsEditor::opening("mode=accent");
        editor.key(press(Key::Down));
        editor.key(press(Key::Enter));
        editor.key(press(Key::Up));
        editor.key(press(Key::Up));
        assert!(matches!(
            editor.key(press(Key::Enter)),
            Outcome::Step(Step::Reset { .. })
        ));
    }

    #[test]
    fn a_bad_colour_in_the_file_does_not_ride_along_on_the_next_write() {
        let mut editor = ColorsEditor::opening("ctx=purple, cwd=auto, clock=244, clock=1");
        assert_eq!(editor.colors, [("clock".to_string(), "244".to_string())]);
        // `mode` → brand.
        editor.key(press(Key::Down));
        editor.key(press(Key::Enter));
        editor.key(press(Key::Down));
        assert_eq!(
            set_value(editor.key(press(Key::Enter))),
            "mode=brand, clock=244"
        );
    }

    #[test]
    fn a_long_list_is_drawn_around_the_cursor() {
        let mut editor = FieldsEditor::opening("default");
        for _ in 0..19 {
            editor.key(press(Key::Down));
        }
        let text: Vec<String> = editor.lines().iter().map(|l| l.plain()).collect();
        assert!(text
            .iter()
            .any(|l| l.starts_with("> [ ] ") || l.starts_with("> [x] ")));
        assert!(text.iter().any(|l| l.contains("...")));
        assert!(text.len() <= VISIBLE + 6, "{text:#?}");
    }
}
