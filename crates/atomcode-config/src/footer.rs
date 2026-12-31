//! The words `[ui.footer]` is written in: which fields the terminal's status
//! row may show, in what order, and the colours a person may give them.
//!
//! Only the vocabulary lives here, so `/config` can refuse a typo before it is
//! written. What each field shows and how the row fits a narrow terminal is
//! the TUI's (`atomcode-tui/src/modules/status.rs`).

use crate::i18n::{t, Msg};
/// Every field the status row knows, in the order `/config` lists them.
pub const SEGMENTS: &[&str] = &[
    "mode",
    "member",
    "model",
    "cwd",
    "project",
    "branch",
    "ctx",
    "cache",
    "tokens",
    "turns",
    "tools",
    "elapsed",
    "clock",
    "session",
    "loop",
    "allowance",
    "quota",
    "activity",
    "update",
    "version",
    "jobs",
];

/// The row as it reads with nothing configured.
pub const DEFAULT_SEGMENTS: &[&str] = &[
    "mode",
    "member",
    "model",
    "cwd",
    "branch",
    "ctx",
    "cache",
    "loop",
    "allowance",
    "activity",
    "update",
    "jobs",
];

/// The key that colours the separators between fields, beside the field ids.
pub const SEPARATOR: &str = "separator";

/// The theme's named colours a field may take. They follow the light and dark
/// palettes, which a fixed colour does not.
pub const ROLES: &[&str] = &[
    "brand",
    "accent",
    "muted",
    "faint",
    "secondary",
    "success",
    "warning",
    "error",
    "mode",
];

/// A colour as written in `[ui.footer] colors`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FooterColor<'a> {
    /// The field's own colour, including the ones that change with state.
    Auto,
    /// One of [`ROLES`].
    Role(&'a str),
    /// A 256-colour index.
    Indexed(u8),
    /// `#rrggbb`.
    Rgb(u8, u8, u8),
}

/// Read one colour value: `auto`, a role name, `0`–`255` or `#rrggbb`.
pub fn parse_color(value: &str) -> Result<FooterColor<'_>, String> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") {
        return Ok(FooterColor::Auto);
    }
    if let Some(role) = ROLES.iter().find(|role| role.eq_ignore_ascii_case(value)) {
        return Ok(FooterColor::Role(role));
    }
    if let Ok(index) = value.parse::<u8>() {
        return Ok(FooterColor::Indexed(index));
    }
    if let Some(hex) = value.strip_prefix('#') {
        if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            let byte = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex digits");
            return Ok(FooterColor::Rgb(byte(0), byte(2), byte(4)));
        }
    }
    Err(t(Msg::ConfigUnknownColourUseAutoRrggbb {
        value: &value.to_string(),
        roles: &ROLES.join(", ").to_string(),
    })
    .into_owned())
}

/// Read a field list, `mode, model, cwd`: known ids, each once.
pub fn parse_segments(input: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for id in input.split(',').map(str::trim).filter(|id| !id.is_empty()) {
        let id = id.to_ascii_lowercase();
        if !SEGMENTS.contains(&id.as_str()) {
            return Err(t(Msg::ConfigUnknownStatusFieldExpected {
                id: &id.to_string(),
                segments: &SEGMENTS.join(", ").to_string(),
            })
            .into_owned());
        }
        if out.contains(&id) {
            return Err(t(Msg::ConfigStatusFieldListedTwice {
                id: &id.to_string(),
            })
            .into_owned());
        }
        out.push(id);
    }
    Ok(out)
}

/// Read a colour list, `model=accent, branch=#a6e3a1`: a known field (or
/// `separator`) and a colour [`parse_color`] accepts, each field once.
pub fn parse_colors(input: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for pair in input.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let Some((id, color)) = pair.split_once('=') else {
            return Err(t(Msg::ConfigExpectedFieldColourGot {
                pair: &pair.to_string(),
            })
            .into_owned());
        };
        let id = id.trim().to_ascii_lowercase();
        if id != SEPARATOR && !SEGMENTS.contains(&id.as_str()) {
            return Err(t(Msg::ConfigUnknownStatusFieldExpected2 {
                id: &id.to_string(),
                separator: &SEPARATOR.to_string(),
                segments: &SEGMENTS.join(", ").to_string(),
            })
            .into_owned());
        }
        if out.iter().any(|(seen, _)| *seen == id) {
            return Err(t(Msg::ConfigStatusFieldColouredTwice {
                id: &id.to_string(),
            })
            .into_owned());
        }
        parse_color(color)?;
        out.push((id, color.trim().to_string()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_row_uses_only_known_fields() {
        for id in DEFAULT_SEGMENTS {
            assert!(SEGMENTS.contains(id), "{id}");
        }
    }

    #[test]
    fn colours_are_read_in_every_accepted_form() {
        assert_eq!(parse_color("auto"), Ok(FooterColor::Auto));
        assert_eq!(parse_color("Accent"), Ok(FooterColor::Role("accent")));
        assert_eq!(parse_color("244"), Ok(FooterColor::Indexed(244)));
        assert_eq!(
            parse_color("#A6e3a1"),
            Ok(FooterColor::Rgb(0xa6, 0xe3, 0xa1))
        );
        for bad in ["256", "#abc", "purple", "", "#gggggg"] {
            assert!(parse_color(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_field_list_refuses_typos_and_repeats() {
        assert_eq!(
            parse_segments(" Model, cwd ,,branch").unwrap(),
            ["model", "cwd", "branch"]
        );
        assert!(parse_segments("model, modle").is_err());
        assert!(parse_segments("model, model").is_err());
        assert!(parse_segments("").unwrap().is_empty());
    }

    #[test]
    fn a_colour_list_names_known_fields() {
        assert_eq!(
            parse_colors("model=accent, separator = 240").unwrap(),
            [
                ("model".to_string(), "accent".to_string()),
                ("separator".to_string(), "240".to_string())
            ]
        );
        assert!(parse_colors("modle=accent").is_err());
        assert!(parse_colors("model").is_err());
        assert!(parse_colors("model=purple").is_err());
        assert!(parse_colors("model=error, model=accent").is_err());
    }
}
