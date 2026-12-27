use std::collections::HashSet;

use crate::block::{hash_of, Content, ContentHash, RenderCtx};
use crate::frame::{Line, Span};
use crate::i18n::{t, Msg};
use crate::theme::{self, Role};

const MAX_SOURCES: usize = 12;

fn web_location(url: &str) -> Option<&str> {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
}

#[derive(Debug, Default)]
pub(super) struct Sources {
    links: Vec<(String, String)>,
    missing: HashSet<String>,
    mentions: HashSet<String>,
}

impl Sources {
    pub(super) fn collect(&mut self, tool: &str, args: &str, output: &str, is_error: bool) {
        if is_error {
            if tool == "web_fetch" {
                self.exclude_missing_page(args, output);
            }
            return;
        }
        match tool {
            "web_fetch" => {
                if let Some(url) = output
                    .lines()
                    .next()
                    .and_then(|line| line.strip_prefix("Content from "))
                    .and_then(|line| line.strip_suffix(':'))
                {
                    self.missing.remove(url);
                    self.add(url, "");
                }
            }
            "web_search" => {
                let numbered = output.starts_with("Search results for ");
                let mut previous = "";
                for line in output.lines() {
                    if let Some(url) = line.strip_prefix("URL: ") {
                        self.add(url, previous.strip_prefix("Title: ").unwrap_or(""));
                    } else if numbered && line.starts_with("   ") {
                        if let Some((number, title)) = previous.split_once(". ") {
                            if number.parse::<usize>().is_ok() {
                                self.add(line.trim(), title);
                            }
                        }
                    }
                    previous = line;
                }
            }
            _ => {}
        }
    }

    fn exclude_missing_page(&mut self, args: &str, output: &str) {
        let Some((status, url)) = output
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("web_fetch: HTTP "))
            .and_then(|line| line.split_once(" from "))
        else {
            return;
        };
        if status.split_ascii_whitespace().next() != Some("404") {
            return;
        }
        self.missing.insert(url.to_owned());
        // The original search URL may have redirected to the missing page.
        if let Ok(args) = serde_json::from_str::<serde_json::Value>(args) {
            if let Some(requested) = args.get("url").and_then(serde_json::Value::as_str) {
                self.missing.insert(requested.trim().to_owned());
            }
        }
        self.links.retain(|(url, _)| !self.missing.contains(url));
    }

    fn add(&mut self, url: &str, title: &str) {
        let url = url.trim();
        let Some(authority) = web_location(url).and_then(|rest| rest.split(['/', '?', '#']).next())
        else {
            return;
        };
        if authority.is_empty()
            || authority.contains('@')
            || url.len() > 2048
            || url
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '<' | '>' | '\\' | '"'))
            || self.missing.contains(url)
        {
            return;
        }
        let title = title.trim();
        // Search backends may put the URL in the title field when no title exists.
        let title = if title == url { "" } else { title };
        let title: String = title
            .chars()
            .filter(|c| !c.is_control())
            .take(160)
            .collect();
        if let Some((_, existing)) = self.links.iter_mut().find(|(seen, _)| seen == url) {
            if existing.is_empty() {
                *existing = title;
            }
        } else {
            self.links.push((url.to_owned(), title));
        }
    }

    // A citation may come before the fetch, or in an earlier round of this turn.
    pub(super) fn note_reply(&mut self, reply: &str) {
        if reply.contains("http") {
            self.mentions.extend(
                reply
                    .split(|c: char| c.is_whitespace() || crate::markdown::ends_a_url(c))
                    .filter(|word| word.contains("https://") || word.contains("http://"))
                    .map(str::to_owned),
            );
        }
    }

    pub(super) fn without_mentioned_links(mut self) -> Option<Self> {
        let mentions = std::mem::take(&mut self.mentions);
        self.links
            .retain(|(url, _)| !mentions.iter().any(|word| mentions_url(word, url)));
        self.links.truncate(MAX_SOURCES);
        self.missing.clear();
        (!self.links.is_empty()).then_some(self)
    }
}

fn mentions_url(word: &str, url: &str) -> bool {
    word.match_indices(url).any(|(start, matched)| {
        let (before, rest) = word.split_at(start);
        let (_, after) = rest.split_at(matched.len());
        // Only strip paired emphasis. An underscore or a dot can be part of a longer URL.
        let after = ["**", "__", "~~", "*", "_"]
            .into_iter()
            .filter(|&marker| before.ends_with(marker))
            .find_map(|marker| after.strip_prefix(marker))
            .unwrap_or(after);
        let tail = after.trim_start_matches(['.', ',', ';', ':', '!', '?']);
        tail.is_empty() || tail.starts_with([')', ']', '}', '>', '"', '\'', '`', '|'])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_search_and_fetched_urls_are_deduplicated() {
        let mut sources = Sources::default();
        sources.collect(
            "web_search",
            "{}",
            "Search results for \"topic\":\n\n1. Example\n   https://example.com/one\n   Snippet\n\n2. Unsafe\n   https://example.org/\u{1b}",
            false,
        );
        sources.collect(
            "web_fetch",
            "{}",
            "Content from https://example.com/one:\n\nBody",
            false,
        );
        let fetched = "https://other.example/page?topic=rust#details";
        sources.collect(
            "web_search",
            "{}",
            &format!("Title: {fetched}\nURL: {fetched}"),
            false,
        );
        sources.collect(
            "web_fetch",
            "{}",
            &format!("Content from {fetched}:\n\nBody"),
            false,
        );
        let api = "https://other.example/api/page?blobs=true";
        sources.collect(
            "web_fetch",
            "{}",
            &format!("Content from {api}:\n\n{{}}"),
            false,
        );
        let lines = sources.lines(&RenderCtx::bare(80));
        assert_eq!(lines[1].plain(), "- Example");
        assert_eq!(lines[2].plain(), "- other.example/page");
        assert!(lines[2]
            .spans
            .iter()
            .any(|span| span.link.as_deref() == Some(fetched)));
        assert_eq!(lines[3].plain(), "- other.example/api/page");
        assert!(lines[3]
            .spans
            .iter()
            .any(|span| span.link.as_deref() == Some(api)));
        assert_eq!(
            sources.links,
            [
                ("https://example.com/one".into(), "Example".into()),
                (fetched.into(), String::new()),
                (api.into(), String::new())
            ]
        );
        sources.note_reply("[next](https://example.com/one-more)");
        assert_eq!(sources.without_mentioned_links().unwrap().links.len(), 3);
    }

    #[test]
    fn citations_end_at_cjk_punctuation_and_inline_markup_but_not_inside_urls() {
        let url = "https://example.org/guide";
        for citation in [
            format!("请看{url}，然后继续。"),
            format!("（{url}）。"),
            format!("“{url}”"),
            format!("See **{url}**."),
            format!("__{url}__"),
            format!("详见 `{url}`。"),
            format!("参见[说明]({url})中的例子"),
            format!("<{url}>"),
        ] {
            let mut sources = Sources::default();
            sources.add(url, "");
            sources.note_reply(&citation);
            assert!(sources.without_mentioned_links().is_none(), "{citation}");
        }
        for suffix in [".html", "/next", "-more", "_more", "?v=1", "#more", "另"] {
            let mut sources = Sources::default();
            sources.add(url, "");
            sources.note_reply(&format!("{url}{suffix}。"));
            assert!(sources.without_mentioned_links().is_some(), "{suffix}");
        }
    }

    #[test]
    fn citations_across_rounds_are_removed_before_capping_the_list() {
        let mut sources = Sources::default();
        sources.note_reply("https://example.org/0。");
        for n in 0..MAX_SOURCES + 3 {
            sources.add(&format!("https://example.org/{n}"), "");
        }
        sources.note_reply("[cited](https://example.org/1)");
        let additional = sources.without_mentioned_links().unwrap();
        assert_eq!(additional.links.len(), MAX_SOURCES);
        assert_eq!(additional.links[0].0, "https://example.org/2");
        assert_eq!(
            additional.links.last().unwrap().0,
            format!("https://example.org/{}", MAX_SOURCES + 1)
        );
    }

    #[test]
    fn confirmed_404_excludes_the_requested_url_and_redirect_target() {
        let mut sources = Sources::default();
        let search = "Title: Old link\nURL: https://example.com/old\nTitle: New link\nURL: https://example.com/new\nTitle: Other page\nURL: https://example.com/other";
        sources.collect("web_search", "{}", search, false);
        sources.collect(
            "web_fetch",
            r#"{"url":"https://example.com/old"}"#,
            "web_fetch: HTTP 404 Not Found from https://example.com/new",
            true,
        );
        sources.collect("web_search", "{}", search, false);
        sources.collect(
            "web_fetch",
            "{}",
            "web_fetch: HTTP 503 from https://example.com/other",
            true,
        );
        assert_eq!(
            sources.links,
            [("https://example.com/other".into(), "Other page".into())]
        );
        sources.collect(
            "web_fetch",
            "{}",
            "Content from https://example.com/new:\n\nIt is back",
            false,
        );
        assert_eq!(sources.links[1].0, "https://example.com/new");
    }
}

impl Content for Sources {
    fn kind(&self) -> &'static str {
        "web_sources"
    }

    fn content_hash(&self) -> ContentHash {
        let mut fields = vec![self.kind()];
        for (url, title) in &self.links {
            fields.extend([url.as_str(), title.as_str()]);
        }
        hash_of(&fields)
    }

    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let mut lines = vec![Line::styled(
            t(Msg::TranscriptWebSources).into_owned(),
            theme::fg(Role::Muted),
        )];
        for (url, title) in &self.links {
            let label = if title.is_empty() {
                web_location(url)
                    .and_then(|rest| rest.split(['?', '#']).next())
                    .unwrap_or(url)
            } else {
                title
            };
            lines.extend(crate::markdown::wrap_spans(
                &[Span::linked(label, theme::fg(Role::Accent), url.as_str())],
                ctx.width,
                "- ",
                theme::fg(Role::Muted),
            ));
        }
        lines
    }
}
