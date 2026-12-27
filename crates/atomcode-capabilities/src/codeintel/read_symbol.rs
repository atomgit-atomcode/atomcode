//! `read_symbol` — read the full source of a named symbol (function/class/struct/…)
//! via tree-sitter, with line numbers. Non-destructive ⇒ always `Safe`.

use super::lang::Lang;
use super::symbols::{extract_symbols, Symbol};
use super::{err, ok, resolve_path};
use async_trait::async_trait;
use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

/// Lines printed when several symbols share the name; the ones past it are only listed.
const MAX_LINES_OF_MANY: usize = 400;

pub struct ReadSymbolTool;

#[derive(Deserialize)]
struct Args {
    #[serde(alias = "file", alias = "path")]
    file_path: String,
    symbol: String,
    /// A line inside the one that is meant, when several share the name.
    #[serde(default)]
    line: Option<usize>,
}

#[async_trait]
impl Tool for ReadSymbolTool {
    fn name(&self) -> &str {
        "read_symbol"
    }
    fn description(&self) -> &str {
        "Read the complete source of a symbol (function / class / struct / method) \
         by name, with line numbers. More precise than read_file — returns exactly the \
         symbol, or every one in the file that has the name; `line` picks one of them. Use list_symbols first to discover names and line ranges. For a large symbol, \
         prefer read_file with offset/limit or ranges to inspect only the relevant section; \
         avoid rereading source already in context. Relative paths resolve against \
         the working directory."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": { "type": "string", "description": "Path to the source file (absolute, or relative to the working directory)" },
                "symbol": { "type": "string", "description": "Name of the symbol to read" },
                "line": { "type": "integer", "description": "Optional: a line inside the one that is meant, when several symbols of the file share the name" }
            },
            "required": ["file_path", "symbol"]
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
                    "read_symbol: invalid arguments: {e}. Expected {{\"file_path\":\"<path>\",\"symbol\":\"<name>\"}}."
                ))
            }
        };
        let path = resolve_path(&a.file_path, &ctx.working_dir);
        let display = a.file_path.clone();
        let symbol = a.symbol.clone();
        let line = a.line;
        tokio::task::spawn_blocking(move || render(&path, &display, &symbol, line))
            .await
            .unwrap_or_else(|_| err("read_symbol: task failed"))
    }
}

fn render(path: &Path, display: &str, symbol: &str, line: Option<usize>) -> ToolResult {
    let lang = match Lang::detect(path) {
        Some(l) => l,
        // NOT an error — same reasoning as `list_symbols`: no bundled grammar is a capability
        // boundary, not a failure. Point at the tool that does work — but ONLY when the file
        // exists (this branch owns the existence check for unsupported types, since `detect`
        // runs before the read below); a missing/typo'd path must stay an error.
        None => {
            return if path.is_file() {
                ok(format!(
                    "no symbol index for {display} — no tree-sitter grammar is bundled for this \
                     file type. Read it with read_file instead."
                ))
            } else {
                err(format!(
                    "read_symbol: cannot read {display}: file not found"
                ))
            }
        }
    };
    let source = match super::read_source(path) {
        Ok(s) => s,
        Err(e) => return err(format!("read_symbol: cannot read {}: {e}", path.display())),
    };
    let syms = match extract_symbols(&source, lang) {
        Some(s) => s,
        None => return err(format!("read_symbol: failed to parse {display}")),
    };
    let mut named: Vec<&Symbol> = syms.iter().filter(|s| s.name == symbol).collect();
    if let Some(line) = line {
        // The innermost around that line; a line around none is a mistake to show.
        let meant = named
            .iter()
            .filter(|s| s.start_line <= line && line <= s.end_line)
            .max_by_key(|s| s.start_line)
            .copied();
        if let Some(meant) = meant {
            named = vec![meant];
        }
    }
    match named.as_slice() {
        [s] => ok(render_symbol(s, &source)),
        [first, ..] => {
            let mut out = format!(
                "{} symbols in {display} are named '{symbol}':\n\n",
                named.len()
            );
            let mut room = MAX_LINES_OF_MANY;
            let mut listed = Vec::new();
            for s in &named {
                let lines = s.end_line.saturating_sub(s.start_line) + 1;
                // One on its own is always read whole.
                if lines <= room || std::ptr::eq(*s, *first) {
                    room = room.saturating_sub(lines);
                    out.push_str(&render_symbol(s, &source));
                    out.push('\n');
                } else {
                    listed.push(format!(
                        "  lines {}-{} ({})",
                        s.start_line, s.end_line, s.kind
                    ));
                }
            }
            if !listed.is_empty() {
                out.push_str(&format!(
                    "Not shown; pass `line` to read one of them:\n{}\n",
                    listed.join("\n")
                ));
            }
            ok(out)
        }
        [] => {
            let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
            err(format!(
                "read_symbol: symbol '{symbol}' not found in {display}.\nAvailable symbols: {}",
                if names.is_empty() {
                    "(none)".to_string()
                } else {
                    names.join(", ")
                }
            ))
        }
    }
}

fn render_symbol(s: &Symbol, source: &str) -> String {
    let mut out = format!(
        "{} ({}) [lines {}-{}]:\n",
        s.name, s.kind, s.start_line, s.end_line
    );
    let first = s.start_line.max(1);
    let count = (s.end_line + 1).saturating_sub(first);
    for (i, line) in source.lines().skip(first - 1).take(count).enumerate() {
        out.push_str(&format!("{:>4}| {}\n", first + i, line));
    }
    out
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

    #[tokio::test]
    async fn reads_a_symbol_body_with_line_numbers() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("m.rs"),
            "fn alpha() {}\nfn beta(x: i32) -> i32 {\n    x + 1\n}\n",
        )
        .unwrap();
        let r = ReadSymbolTool
            .execute(r#"{"file_path":"m.rs","symbol":"beta"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("beta"), "{}", r.content);
        assert!(r.content.contains("   2| fn beta"), "{}", r.content);
        assert!(r.content.contains("   3|     x + 1"), "{}", r.content);
        assert!(
            !r.content.contains("alpha"),
            "should only return beta: {}",
            r.content
        );
    }

    /// 与 `list_symbols` 同款降级:没打包语法 ≠ 出错。见该模块对应测试的理由。
    #[tokio::test]
    async fn unsupported_extension_is_not_an_error_and_points_to_read_file() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.xyzlang"), "stuff").unwrap();
        let r = ReadSymbolTool
            .execute(
                r#"{"file_path":"a.xyzlang","symbol":"whatever"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("no symbol index"), "{}", r.content);
        assert!(r.content.contains("read_file"), "{}", r.content);
    }

    /// The unsupported-type downgrade must NOT swallow a missing path. Covers both
    /// extension classes: `nope.rs` is caught by the read; `nope.xyzlang` (unsupported)
    /// must be caught by the `is_file()` gate in the None branch.
    #[tokio::test]
    async fn missing_file_is_still_an_error() {
        let d = tempfile::tempdir().unwrap();
        for name in ["nope.rs", "nope.xyzlang"] {
            let r = ReadSymbolTool
                .execute(
                    &format!(r#"{{"file_path":"{name}","symbol":"whatever"}}"#),
                    &ctx(d.path()),
                )
                .await;
            assert!(r.is_error, "{name} must be an error: {}", r.content);
        }
    }

    #[tokio::test]
    async fn missing_symbol_lists_available() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("m.rs"), "fn one() {}\nfn two() {}\n").unwrap();
        let r = ReadSymbolTool
            .execute(r#"{"file_path":"m.rs","symbol":"three"}"#, &ctx(d.path()))
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(r.content.contains("not found"), "{}", r.content);
        assert!(
            r.content.contains("one") && r.content.contains("two"),
            "{}",
            r.content
        );
    }

    /// `new` of the one type is not `new` of the other: both are shown, or the one asked for.
    #[tokio::test]
    async fn every_symbol_of_the_name_is_accounted_for() {
        let d = tempfile::tempdir().unwrap();
        let long = "    let _ = 1;\n".repeat(500);
        std::fs::write(
            d.path().join("a.rs"),
            format!(
                "struct A;\nimpl A {{\n    fn new() -> A {{\n        A\n    }}\n}}\nstruct B;\nimpl B {{\n    fn new() -> B {{\n        B\n    }}\n}}\nmod c {{\nfn new() {{\n{long}}}\n}}\n"
            ),
        )
        .unwrap();
        let ctx = ToolContext {
            working_dir: d.path().to_path_buf(),
            cancel: Default::default(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        };
        let read = |args: serde_json::Value| {
            let ctx = &ctx;
            async move { ReadSymbolTool.execute(&args.to_string(), ctx).await.content }
        };
        let all = read(json!({"file_path": "a.rs", "symbol": "new"})).await;
        assert!(
            all.starts_with("3 symbols in a.rs are named 'new'"),
            "{all}"
        );
        assert!(
            all.contains("fn new() -> A") && all.contains("fn new() -> B"),
            "{all}"
        );
        assert!(
            all.contains("Not shown") && all.contains("  lines 14-515"),
            "{all}"
        );
        let one = read(json!({"file_path": "a.rs", "symbol": "new", "line": 10})).await;
        assert!(one.starts_with("new (function_item) [lines 9-11]"), "{one}");
        assert!(!one.contains("-> A"), "{one}");
    }

    /// Chinese editors on Windows still write GBK.
    #[cfg(feature = "tools")]
    #[tokio::test]
    async fn a_legacy_encoding_is_read_as_read_file_reads_it() {
        let d = tempfile::tempdir().unwrap();
        let (gbk, _, _) =
            encoding_rs::GBK.encode("// 注释\nint count() {\n  return 0; // 计数\n}\n");
        std::fs::write(d.path().join("a.c"), &gbk).unwrap();
        let out = render(&d.path().join("a.c"), "a.c", "count", None);
        assert!(
            !out.is_error && out.content.contains("计数"),
            "{}",
            out.content
        );
    }
}
