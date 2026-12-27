//! A conservative wrap cursor for an unfinished line of plain text.
//! Only the live renderer calls this, after checking its append-only prefix.

use super::{wrap_spans, Line, Span, Style};

#[derive(Debug, Default)]
pub(crate) struct PlainWrap {
    checked: usize,
    last_row: usize,
}

impl PlainWrap {
    /// Return the replacement rows and whether only the last one needs
    /// replacing. An unrecognised character hands the whole line back to
    /// Markdown: even a late pipe, URL or closing marker can change its start.
    pub(crate) fn extend(&mut self, line: &str, width: u16) -> Option<(Vec<Line>, bool)> {
        let previous = std::mem::take(self);
        if width < 2 || line.len() < 256 || line.starts_with(' ') {
            return None;
        }
        let extra = line.get(previous.checked..)?;
        if !extra.chars().all(|c| {
            c.is_ascii_alphanumeric() || c == ' ' || ('\u{4e00}'..='\u{9fff}').contains(&c)
        }) {
            return None;
        }

        let visible = line.trim_end_matches(' ');
        let (prefix, tail) = visible.split_at_checked(previous.last_row)?;
        // The wrapper emits a separate span for a hard-broken token. Once
        // another word follows it, rewrap the line to preserve span boundaries.
        let natural_break = prefix.ends_with(' ')
            || (!tail.starts_with(' ')
                && (prefix.ends_with(crate::width::is_cjk)
                    || tail.starts_with(crate::width::is_cjk)));
        let resume = !prefix.is_empty()
            && (natural_break || tail.bytes().all(|b| b.is_ascii_alphanumeric()));
        let rows = wrap_spans(
            &[Span::raw(if resume { tail } else { visible })],
            width,
            "",
            Style::new(),
        );
        // Every admitted character fits, and there are no decorations or
        // hidden markers. The last row's byte count is its exact source span.
        let last_bytes: usize = rows.last()?.spans.iter().map(|s| s.text.len()).sum();
        self.last_row = visible.len() - last_bytes;
        self.checked = line.len();
        Some((rows, resume))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growing_plain_lines_keep_complete_rows_and_match_markdown_spans() {
        for width in [2, 3, 12, 37, 80] {
            for seed in [
                "a".repeat(310),
                "长行".repeat(80),
                "hello 世界  ".repeat(25),
            ] {
                let mut text = seed;
                let mut cursor = PlainWrap::default();
                let (mut rows, resume) = cursor.extend(&text, width).unwrap();
                assert!(!resume);
                assert_eq!(rows, crate::markdown::render(&text, width, Style::new()));
                for extra in [
                    "b",
                    "cd",
                    " ",
                    "  ",
                    "word",
                    "一 二",
                    "  the end",
                    "长",
                    "行",
                ] {
                    text.push_str(extra);
                    let (more, resume) = cursor.extend(&text, width).unwrap();
                    if extra == "b" && text.starts_with('a') {
                        assert!(resume && more.len() <= 2);
                    }
                    if resume {
                        rows.pop();
                    } else {
                        rows.clear();
                    }
                    rows.extend(more);
                    assert_eq!(rows, crate::markdown::render(&text, width, Style::new()));
                }
                text.push_str(" **bold**");
                assert!(cursor.extend(&text, width).is_none());
            }
        }
    }
}
