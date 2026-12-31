//! `find_references` — whole-word textual references to a symbol across the repo,
//! gitignore-aware. Non-destructive ⇒ always `Safe`. The search is the one `grep` runs
//! ([`FileSystem::search`]): on several threads, stopped by a cancel, legacy encodings read.

use super::{err, ok, resolve_path};
use crate::world::{line_window_start, FileSystem, LocalFs, SearchLine, SearchQuery};
use async_trait::async_trait;
use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

const MAX_REFS: usize = 200;
const MAX_LINE: usize = 300;

pub struct FindReferencesTool;

#[derive(Deserialize)]
struct Args {
    symbol: String,
    #[serde(default)]
    path: Option<String>,
}

#[async_trait]
impl Tool for FindReferencesTool {
    fn name(&self) -> &str {
        "find_references"
    }
    fn description(&self) -> &str {
        "Find all references to a symbol (function/class/variable) across the project as \
         whole-word textual matches, gitignore-aware (build/cache dirs are skipped). Returns file:line: content. Relative \
         paths resolve against the working directory."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "symbol": { "type": "string", "description": "Symbol name to find references for" },
                "path": { "type": "string", "description": "Directory or file to search (default: the working directory)" }
            },
            "required": ["symbol"]
        })
    }
    /// No side effects — a pure read. Makes it `parallel_safe` (concurrent
    /// execution) and allowed in plan mode.
    fn read_only_hint(&self) -> bool {
        true
    }
    // read-only → risk() defaults to Safe.
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let a: Args = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => {
                return err(format!(
                    "find_references: invalid arguments: {e}. Expected {{\"symbol\":\"<name>\"}}."
                ))
            }
        };
        let symbol = a.symbol.trim();
        if symbol.is_empty() {
            return err("find_references: symbol must not be empty.".to_string());
        }
        let raw = a.path.clone().unwrap_or_else(|| ".".to_string());
        let dir = resolve_path(&raw, &ctx.working_dir);
        search(&dir, &raw, symbol, ctx).await
    }
}

/// Everything but the letters, digits and `_` of an identifier may stand beside it. Asked
/// of the neighbours alone, so `$scope` or `operator==` can be looked for too.
fn whole_word(symbol: &str) -> String {
    format!(r"\b{{start-half}}{}\b{{end-half}}", regex::escape(symbol))
}

async fn search(dir: &Path, display_dir: &str, symbol: &str, ctx: &ToolContext) -> ToolResult {
    let world = LocalFs::unfenced();
    let is_dir = match world.info(dir).await {
        Ok(info) if info.exists => info.is_dir,
        Err(e) => return err(format!("find_references: {e}")),
        _ => {
            return err(format!(
                "find_references: path not found: {}",
                dir.display()
            ))
        }
    };
    let passed_over = crate::pathutil::PassedOver::default();
    let query = SearchQuery {
        pattern: whole_word(symbol),
        case_insensitive: false,
        context: 0,
        max_matches: MAX_REFS,
        cancel: ctx.cancel.child_token(),
        walk: Default::default(),
        skip_dir: passed_over.noting(crate::pathutil::skip_named(crate::pathutil::is_skip_dir)),
        skip_file: Arc::new(|_: &Path| false),
    };
    let found = world.search(dir, &query).await;
    if ctx.cancel.is_cancelled() {
        return err("find_references: cancelled before completion.");
    }
    let found = match found {
        Ok(found) => found,
        Err(e) => return err(format!("find_references: {e}")),
    };
    let refs: Vec<String> = found
        .lines
        .iter()
        .filter_map(|line| match line {
            SearchLine::Match { path, line, text } => {
                let text = String::from_utf8_lossy(text);
                let mut text = text.trim().to_string();
                if text.chars().count() > MAX_LINE {
                    let at = text.find(symbol).unwrap_or(0);
                    let start = line_window_start(text.as_bytes(), at, MAX_LINE);
                    let shown: String = text[start..].chars().take(MAX_LINE).collect();
                    let (before, after) = (start > 0, start + shown.len() < text.len());
                    let ellipsis = |cut| if cut { "…" } else { "" };
                    text = format!("{}{shown}{}", ellipsis(before), ellipsis(after));
                }
                let path = match path.strip_prefix(dir) {
                    Ok(inside) if is_dir => crate::pathnorm::to_display(inside),
                    _ => display_dir.to_string(),
                };
                Some(format!("  {path}:{line}: {text}"))
            }
            _ => None,
        })
        .collect();
    let capped = refs.len() >= MAX_REFS;
    // Not "there are none" when part of the tree was not looked at.
    let mut partial = if found.scan.incomplete() && !capped {
        format!("\n\n[{}]", found.scan.summary())
    } else {
        String::new()
    };
    if !found.scan.stopped_early() {
        let bases = [
            Some(ctx.working_dir.clone()),
            ctx.working_dir.canonicalize().ok(),
        ];
        let bases: Vec<_> = bases.into_iter().flatten().collect();
        partial.push_str(&passed_over.note(&bases));
    }
    if refs.is_empty() {
        return ok(format!(
            "No references to '{symbol}' found in {display_dir}.{partial}"
        ));
    }
    let mut out = format!(
        "References for '{symbol}' in {display_dir}:\n\nUSAGES ({}):\n",
        refs.len()
    );
    out.push_str(&refs.join("\n"));
    if capped {
        out.push_str(&format!(
            "\n\n[Results capped at {MAX_REFS} matches; there may be more. Narrow the path.]"
        ));
    }
    out.push_str(&partial);
    ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::tool::ToolContext;
    use tokio_util::sync::CancellationToken;

    fn ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            working_dir: dir.to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    #[test]
    fn whole_word_only() {
        let has =
            |line: &str, word: &str| regex::Regex::new(&whole_word(word)).unwrap().is_match(line);
        assert!(has("    foo();", "foo"));
        assert!(has("let foo = 1", "foo"));
        assert!(!has("let foobar = 1", "foo"));
        assert!(!has("food()", "foo"));
        assert!(has("a.foo.b", "foo"));
        assert!(has("foo 计算 bar", "计算"));
        assert!(!has("xé", "x"));
        assert!(has("bool operator==(T)", "operator=="));
        assert!(has("var $scope = 1", "$scope") && !has("var $scoped", "$scope"));
    }

    /// "There are none" would not be true of what was not looked at, and a long line is
    /// shown where the symbol is.
    #[tokio::test]
    async fn says_what_was_passed_over_and_shows_the_symbol_in_a_long_line() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("build")).unwrap();
        std::fs::write(d.path().join("build/a.rs"), "fn helper() {}\n").unwrap();
        let find = || async {
            let args = r#"{"symbol":"helper"}"#;
            let context = ctx(d.path());
            FindReferencesTool.execute(args, &context).await.content
        };
        let none = find().await;
        assert!(none.contains("No references"), "{none}");
        assert!(none.contains(": build. To search one"), "{none}");
        for before in [500, 5_000] {
            let line = format!("{} helper {}", "x".repeat(before), "y".repeat(5_000));
            std::fs::write(d.path().join("long.js"), line).unwrap();
            let found = find().await;
            assert!(found.contains("long.js:1: …xx"), "{found}");
            assert!(found.contains("xx helper yy"), "{found}");
        }
    }

    #[tokio::test]
    async fn finds_references_across_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "fn helper() {}\n").unwrap();
        std::fs::write(
            d.path().join("b.rs"),
            "fn x() { helper(); }\nfn y() { helper(); }\n",
        )
        .unwrap();
        let r = FindReferencesTool
            .execute(r#"{"symbol":"helper"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("a.rs:1:"), "{}", r.content);
        assert!(
            r.content.contains("b.rs:1:") && r.content.contains("b.rs:2:"),
            "{}",
            r.content
        );
        assert!(r.content.contains("USAGES (3)"), "{}", r.content);
    }

    #[tokio::test]
    async fn no_references_is_success() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "fn x() {}\n").unwrap();
        let r = FindReferencesTool
            .execute(r#"{"symbol":"absent_sym"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("No references"), "{}", r.content);
    }

    #[tokio::test]
    async fn a_file_can_be_searched_on_its_own() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "fn helper() {}\r\n").unwrap();
        std::fs::write(d.path().join("b.rs"), "helper();\n").unwrap();
        let r = FindReferencesTool
            .execute(r#"{"symbol":"helper","path":"a.rs"}"#, &ctx(d.path()))
            .await;
        assert!(
            r.content.contains("USAGES (1):\n  a.rs:1: fn helper() {}"),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn a_stopped_search_is_not_an_answer() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "fn helper() {}\n").unwrap();
        let ctx = ctx(d.path());
        ctx.cancel.cancel();
        let r = FindReferencesTool
            .execute(r#"{"symbol":"helper"}"#, &ctx)
            .await;
        assert!(
            r.is_error && r.content.contains("cancelled"),
            "{}",
            r.content
        );
    }
}
