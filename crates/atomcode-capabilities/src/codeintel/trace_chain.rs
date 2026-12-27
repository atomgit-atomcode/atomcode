//! `trace_chain` — shortest call chain between two symbols (BFS, ≤10 hops). `Safe`.

use super::index::{CodeIndex, IndexLimits};
use super::{
    canonical, display_path, err, find_symbols, in_several_files, narrow_by_file, not_indexed, ok,
    CALLS_NOTE,
};
use async_trait::async_trait;
use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

pub struct TraceChainTool {
    index: Arc<CodeIndex>,
}

impl TraceChainTool {
    pub fn new(index: Arc<CodeIndex>) -> Self {
        Self { index }
    }
}

#[derive(Deserialize)]
struct Args {
    from: String,
    to: String,
    /// Path suffix that picks one of several same-named symbols.
    #[serde(default, alias = "file_path", alias = "path")]
    file: Option<String>,
}

#[async_trait]
impl Tool for TraceChainTool {
    fn name(&self) -> &str {
        "trace_chain"
    }
    fn description(&self) -> &str {
        "Find the shortest call chain between two symbols (BFS, max 10 hops). \
         Example: {\"from\":\"main\",\"to\":\"db_query\"}."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "from": { "type": "string", "description": "Source symbol name" },
                "to": { "type": "string", "description": "Target symbol name" },
                "file": { "type": "string", "description": "Optional path suffix (e.g. \"src/db.rs\") that picks one of several same-named symbols, at either end. Required when a name is ambiguous." }
            },
            "required": ["from", "to"]
        })
    }
    /// No side effects — a pure read. Makes it `parallel_safe` (concurrent
    /// execution) and allowed in plan mode.
    fn read_only_hint(&self) -> bool {
        true
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let a: Args = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => return err(format!("trace_chain: invalid arguments: {e}. Expected {{\"from\":\"<a>\",\"to\":\"<b>\"}}.")),
        };
        let index = self.index.clone();
        let root = ctx.working_dir.clone();
        let (from, to) = (a.from.clone(), a.to.clone());
        let file = a.file.clone();
        tokio::task::spawn_blocking(move || render(&index, &root, &from, &to, file.as_deref()))
            .await
            .unwrap_or_else(|_| err("trace_chain: task failed"))
    }
}

fn render(index: &CodeIndex, root: &Path, from: &str, to: &str, file: Option<&str>) -> ToolResult {
    let g = match index.get_limited(root, &IndexLimits::default()) {
        Ok(g) => g,
        Err(e) => return err(format!("trace_chain: {}", e)),
    };
    let croot = canonical(root);
    let root: &Path = &croot;
    let filter = file.map(str::trim).filter(|f| !f.is_empty());
    let mut from_matches = find_symbols(&g, from, None);
    let mut to_matches = find_symbols(&g, to, None);
    if from_matches.is_empty() {
        return err(not_indexed("trace_chain", "Source", from, root));
    }
    if to_matches.is_empty() {
        return err(not_indexed("trace_chain", "Target", to, root));
    }
    if filter.is_some() {
        // A chain leads from one file to another: `file` is about the end it fits.
        let mut fits = false;
        for side in [&mut from_matches, &mut to_matches] {
            let narrowed = narrow_by_file(side.clone(), filter);
            if !narrowed.is_empty() {
                (*side, fits) = (narrowed, true);
            }
        }
        if !fits {
            return err(format!(
                "trace_chain: neither '{from}' nor '{to}' is defined in a file that ends with \
                 '{}'.",
                filter.unwrap_or_default()
            ));
        }
    }
    // Two same-named symbols in different files: answering with the first one found
    // is a guess presented as a fact (the smoke run reported a chain that crossed
    // files). Refuse and list the candidates so the caller can pass `file`.
    if filter.is_none() && (in_several_files(&from_matches) || in_several_files(&to_matches)) {
        let mut out = String::from(
            "trace_chain: several symbols share these names — pass \"file\" (a path suffix) to disambiguate:\n",
        );
        for (label, hits) in [("from", &from_matches), ("to", &to_matches)] {
            if hits.len() > 1 {
                for n in hits.iter().take(5) {
                    out.push_str(&format!(
                        "  {label} {} ({:?}) — {}:{}\n",
                        n.name,
                        n.kind,
                        display_path(&n.file, root),
                        n.start_line
                    ));
                }
            }
        }
        return err(out);
    }
    let shortest = from_matches
        .iter()
        .flat_map(|from| to_matches.iter().map(move |to| (from.id, to.id)))
        .filter_map(|(from, to)| g.shortest_path(from, to))
        .min_by_key(Vec::len);
    let Some(path) = shortest else {
        return ok(format!(
            "No call chain found from '{from}' to '{to}' (max 10 hops).\n{CALLS_NOTE}"
        ));
    };
    let mut out = format!(
        "Call chain from '{from}' to '{to}' ({} hops):\n",
        path.len().saturating_sub(1)
    );
    for (i, node) in path.iter().filter_map(|id| g.node(*id)).enumerate() {
        out.push_str(&format!(
            "  {}{} ({:?}) — {}:{}\n",
            if i == 0 { "" } else { "→ " },
            node.name,
            node.kind,
            display_path(&node.file, root),
            node.start_line
        ));
    }
    // Which of several is meant was not said for both ends.
    for (name, side) in [(from, &from_matches), (to, &to_matches)] {
        if in_several_files(side) {
            out.push_str(&format!(
                "[{} symbols are named '{name}'; this is the shortest chain between any of them.]\n",
                side.len()
            ));
        }
    }
    ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::tool::ToolContext;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn finds_chain() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("a.rs"),
            "fn c() {}\nfn b() { c(); }\nfn a() { b(); }\n",
        )
        .unwrap();
        let tool = TraceChainTool::new(Arc::new(CodeIndex::new(&crate::product_dirs::test_dirs())));
        let ctx = ToolContext {
            working_dir: d.path().to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        };
        let r = tool.execute(r#"{"from":"a","to":"c"}"#, &ctx).await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("Call chain from 'a' to 'c'"),
            "{}",
            r.content
        );
        assert!(
            r.content.contains("a (") && r.content.contains("b (") && r.content.contains("c ("),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn no_chain_is_reported() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        let tool = TraceChainTool::new(Arc::new(CodeIndex::new(&crate::product_dirs::test_dirs())));
        let ctx = ToolContext {
            working_dir: d.path().to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        };
        let r = tool.execute(r#"{"from":"a","to":"b"}"#, &ctx).await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("No call chain"), "{}", r.content);
    }

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            working_dir: dir.to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    /// Two files, each with `main` calling `add`: without a file filter the tool
    /// currently answers with ONE of them, which is a guess presented as a fact.
    fn ambiguous_fixture(dir: &Path) {
        std::fs::write(dir.join("a.rs"), "fn add() {}\nfn main() { add(); }\n").unwrap();
        std::fs::write(dir.join("b.rs"), "fn add() {}\nfn main() { add(); }\n").unwrap();
    }

    #[tokio::test]
    async fn ambiguous_symbol_names_are_refused_with_candidates() {
        let d = tempfile::tempdir().unwrap();
        ambiguous_fixture(d.path());
        let tool = TraceChainTool::new(Arc::new(CodeIndex::new(&crate::product_dirs::test_dirs())));
        let r = tool
            .execute(r#"{"from":"main","to":"add"}"#, &ctx(d.path()))
            .await;
        assert!(
            r.is_error,
            "ambiguous names must be refused, got: {}",
            r.content
        );
        assert!(
            r.content.contains("a.rs") && r.content.contains("b.rs"),
            "the error must list every candidate: {}",
            r.content
        );
        assert!(
            r.content.contains("file"),
            "the error must point at the `file` filter: {}",
            r.content
        );
    }

    /// `file` cannot tell apart what one file has, nor has a chain only one file.
    #[tokio::test]
    async fn a_chain_is_found_when_a_name_is_not_unique() {
        let d = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(d.path().join(name), text).unwrap();
        write(
            "a.rs",
            "fn main() { A::new(); }\nimpl A { fn new() { open(); } }\nimpl B { fn new() {} }\n",
        );
        write("b.rs", "fn main() {}\n");
        write("db.rs", "fn open() {}\n");
        let index = Arc::new(CodeIndex::new(&crate::product_dirs::test_dirs()));
        let trace = |args: serde_json::Value| {
            let tool = TraceChainTool::new(index.clone());
            let ctx = ctx(d.path());
            async move { tool.execute(&args.to_string(), &ctx).await }
        };
        for args in [
            json!({"from": "new", "to": "open"}),
            json!({"from": "A::new", "to": "db.open"}),
            json!({"from": "main", "to": "open", "file": "a.rs"}),
            json!({"from": "main", "to": "open", "file_path": "db.rs"}),
        ] {
            let r = trace(args.clone()).await;
            assert!(
                !r.is_error && r.content.contains("→ open (Function) — db.rs:1"),
                "{args}: {}",
                r.content
            );
        }
        let r = trace(json!({"from": "main", "to": "open", "file": "c.rs"})).await;
        assert!(r.is_error && r.content.contains("neither"), "{}", r.content);
        let r = trace(json!({"from": "Other::new", "to": "open"})).await;
        assert!(
            r.is_error && r.content.contains("not found"),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn file_filter_selects_one_candidate() {
        let d = tempfile::tempdir().unwrap();
        ambiguous_fixture(d.path());
        let tool = TraceChainTool::new(Arc::new(CodeIndex::new(&crate::product_dirs::test_dirs())));
        let r = tool
            .execute(
                r#"{"from":"main","to":"add","file":"b.rs"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("b.rs") && !r.content.contains("a.rs"),
            "the chain must stay inside the requested file: {}",
            r.content
        );
    }
}
