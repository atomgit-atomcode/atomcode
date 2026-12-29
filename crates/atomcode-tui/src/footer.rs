//! What the status row shows and in what colours: `[ui.footer]`, as the
//! settings rows hand it over (`ui.footer.segments`, `ui.footer.colors`).
//!
//! The product's config crate checks the same words before it writes them
//! (`atomcode_config::footer`); this side reads them again because a file
//! edited by hand never went through that check. A word it does not know is
//! skipped and reported, never a reason to lose the row.

use crate::frame::Color;
use crate::theme::Role;
use atomcode_i18n::product::{t, Msg};

/// One field the status row can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Mode,
    Member,
    Model,
    Cwd,
    Project,
    Branch,
    Ctx,
    Cache,
    Tokens,
    Turns,
    Tools,
    Elapsed,
    Clock,
    Session,
    Loop,
    Allowance,
    Quota,
    Activity,
    Update,
    Version,
    Jobs,
}

impl Field {
    /// Every field with the word `[ui.footer]` names it by.
    pub const ALL: [(Field, &'static str); 21] = [
        (Field::Mode, "mode"),
        (Field::Member, "member"),
        (Field::Model, "model"),
        (Field::Cwd, "cwd"),
        (Field::Project, "project"),
        (Field::Branch, "branch"),
        (Field::Ctx, "ctx"),
        (Field::Cache, "cache"),
        (Field::Tokens, "tokens"),
        (Field::Turns, "turns"),
        (Field::Tools, "tools"),
        (Field::Elapsed, "elapsed"),
        (Field::Clock, "clock"),
        (Field::Session, "session"),
        (Field::Loop, "loop"),
        (Field::Allowance, "allowance"),
        (Field::Quota, "quota"),
        (Field::Activity, "activity"),
        (Field::Update, "update"),
        (Field::Version, "version"),
        (Field::Jobs, "jobs"),
    ];

    pub fn id(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(field, _)| *field == self)
            .map(|(_, id)| *id)
            .expect("every field is listed")
    }

    pub fn from_id(id: &str) -> Option<Field> {
        Self::ALL
            .iter()
            .find(|(_, name)| name.eq_ignore_ascii_case(id.trim()))
            .map(|(field, _)| *field)
    }
}

/// The row with nothing configured — the one it has always drawn. The branch
/// is listed so the field picker shows it ticked, but this row draws it inside
/// the directory, as `project [branch]` (see [`Footer::is_built_in`]).
pub const DEFAULT_FIELDS: [Field; 12] = [
    Field::Mode,
    Field::Member,
    Field::Model,
    Field::Cwd,
    Field::Branch,
    Field::Ctx,
    Field::Cache,
    Field::Loop,
    Field::Allowance,
    Field::Activity,
    Field::Update,
    Field::Jobs,
];

/// The theme colours a field may be given by name.
pub const ROLES: [(&str, Role); 9] = [
    ("brand", Role::Brand),
    ("accent", Role::Accent),
    ("muted", Role::Muted),
    ("faint", Role::Faint),
    ("secondary", Role::Secondary),
    ("success", Role::Success),
    ("warning", Role::Warning),
    ("error", Role::Error),
    ("mode", Role::Mode),
];

/// The status row's configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Footer {
    pub fields: Vec<Field>,
    pub colors: Vec<(Field, Color)>,
    pub separator: Option<Color>,
}

impl Default for Footer {
    fn default() -> Self {
        Self {
            fields: DEFAULT_FIELDS.to_vec(),
            colors: Vec::new(),
            separator: None,
        }
    }
}

impl Footer {
    /// Read the two settings values. The footer always comes back; what could
    /// not be read is skipped and named in the second half.
    pub fn read(segments: &str, colors: &str) -> (Footer, Vec<String>) {
        let mut footer = Footer::default();
        let mut problems = Vec::new();
        let segments = segments.trim();
        if !segments.is_empty() && segments != "default" {
            let mut fields = Vec::new();
            for id in segments
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                match Field::from_id(id) {
                    Some(field) if !fields.contains(&field) => fields.push(field),
                    Some(_) => problems.push(
                        t(Msg::ConfigStatusFieldListedTwice {
                            id: &id.to_string(),
                        })
                        .into_owned(),
                    ),
                    None => problems.push(
                        t(Msg::TuiUnknownStatusField {
                            id: &id.to_string(),
                        })
                        .into_owned(),
                    ),
                }
            }
            footer.fields = fields;
        }
        for pair in colors.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let Some((id, value)) = pair.split_once('=') else {
                problems.push(
                    t(Msg::ConfigExpectedFieldColourGot {
                        pair: &pair.to_string(),
                    })
                    .into_owned(),
                );
                continue;
            };
            let color = match parse_color(value) {
                Ok(Some(color)) => color,
                Ok(None) => continue,
                Err(problem) => {
                    problems.push(problem);
                    continue;
                }
            };
            if id.trim().eq_ignore_ascii_case("separator") {
                footer.separator = Some(color);
            } else if let Some(field) = Field::from_id(id) {
                footer.colors.retain(|(seen, _)| *seen != field);
                footer.colors.push((field, color));
            } else {
                problems.push(
                    t(Msg::TuiUnknownStatusField {
                        id: &id.trim().to_string(),
                    })
                    .into_owned(),
                );
            }
        }
        (footer, problems)
    }

    /// Whether these are the built-in fields: the row that draws the branch
    /// inside the directory. Colours alone do not make a row a person's own.
    pub fn is_built_in(&self) -> bool {
        self.fields == DEFAULT_FIELDS
    }

    pub fn shows(&self, field: Field) -> bool {
        self.fields.contains(&field)
    }

    /// The colour a person gave this field, if any.
    pub fn color(&self, field: Field) -> Option<Color> {
        self.colors
            .iter()
            .find(|(seen, _)| *seen == field)
            .map(|(_, color)| *color)
    }
}

/// `auto` (the field's own, `None`), a role name, `0`-`255` or `#rrggbb`.
pub(crate) fn parse_color(value: &str) -> Result<Option<Color>, String> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    if let Some((_, role)) = ROLES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(value))
    {
        return Ok(Some(Color::role(*role)));
    }
    if let Ok(index) = value.parse::<u8>() {
        return Ok(Some(Color::picture(index)));
    }
    if let Some(hex) = value.strip_prefix('#') {
        if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            #[allow(clippy::string_slice, reason = "`hex` is six ASCII digits")]
            let byte = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex digits");
            return Ok(Some(Color::chosen(byte(0), byte(2), byte(4))));
        }
    }
    Err(t(Msg::TuiUnknownColour {
        value: &value.to_string(),
    })
    .into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_configured_is_the_built_in_row() {
        assert_eq!(Footer::read("", "").0, Footer::default());
        assert_eq!(Footer::read("default", "").0, Footer::default());
    }

    #[test]
    fn fields_and_colours_are_read_and_bad_words_skipped() {
        let (footer, problems) = Footer::read(
            "model, Branch, nope, model",
            "model=accent, branch=#a6e3a1, clock=244, separator=muted, cwd=auto, x=1, ctx=purple",
        );
        assert_eq!(footer.fields, [Field::Model, Field::Branch]);
        assert_eq!(footer.color(Field::Model), Some(Color::role(Role::Accent)));
        assert_eq!(
            footer.color(Field::Branch),
            Some(Color::chosen(0xa6, 0xe3, 0xa1))
        );
        assert_eq!(footer.color(Field::Clock), Some(Color::picture(244)));
        assert_eq!(footer.color(Field::Cwd), None);
        assert_eq!(footer.separator, Some(Color::role(Role::Muted)));
        assert_eq!(problems.len(), 4, "{problems:?}");
    }

    #[test]
    fn every_field_has_its_own_word() {
        for (field, id) in Field::ALL {
            assert_eq!(field.id(), id);
            assert_eq!(Field::from_id(id), Some(field));
        }
    }
}
