//! Code-intelligence capability (L1): tree-sitter symbol extraction + a cross-file
//! code graph, exposed as read-only tools. Sibling of `tools`/`provider` — depends only
//! on the kernel + tree-sitter/ignore.
//!
//! # Layers
//!
//! - **symbol layer** (single-file, STATELESS): `list_symbols` / `read_symbol` parse one
//!   file on demand — no shared state, nothing from the kernel `ToolContext` beyond
//!   `working_dir`.
//! - **graph layer** (cross-file): `find_references` (whole-word text scan) plus
//!   `trace_callers` / `trace_callees` / `trace_chain` / `blast_radius` /
//!   `file_dependencies`, backed by a shared, lazily-built [`CodeIndex`] (the symbol
//!   layer's statelessness ends here — these tools HOLD an `Arc<CodeIndex>`).
//!
//! Deferred vs production: visibility inference; import-aware call
//! resolution; background/incremental indexing (we rebuild on mtime change). Behind the
//! opt-in `codeintel` cargo feature (12 grammars = heavy C compilation).

use atomcode_kernel::tool::{ToolRegistry, ToolResult};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod architecture;
pub mod blast_radius;
pub mod file_deps;
pub mod find_references;
pub mod graph;
pub mod index;
pub mod lang;
pub mod list_symbols;
pub mod read_symbol;
mod resolve;
pub mod symbols;
pub mod trace_callees;
pub mod trace_callers;
pub mod trace_chain;

#[cfg(feature = "lsp")]
pub mod diagnostics;
#[cfg(feature = "lsp")]
mod ide_bridge;
#[cfg(feature = "lsp")]
pub mod lsp;
#[cfg(feature = "lsp")]
pub mod lsp_tool;

pub use blast_radius::BlastRadiusTool;
pub use file_deps::FileDependenciesTool;
pub use find_references::FindReferencesTool;
pub use graph::{CodeGraph, Edge, EdgeKind, SymbolId, SymbolKind, SymbolNode, Visibility};
pub use index::{build_graph, CodeIndex, IndexError, IndexLimits};
pub use lang::Lang;
pub use list_symbols::ListSymbolsTool;
pub use read_symbol::ReadSymbolTool;
pub use symbols::{extract_symbol, extract_symbols, skeleton, Symbol};
pub use trace_callees::TraceCalleesTool;
pub use trace_callers::TraceCallersTool;
pub use trace_chain::TraceChainTool;

#[cfg(feature = "lsp")]
pub use diagnostics::DiagnosticsTool;
#[cfg(feature = "lsp")]
pub use lsp::LspManager;
#[cfg(feature = "lsp")]
pub use lsp_tool::LspTool;

/// Names of the code-intelligence tools — pass to
/// [`ToolRegistry::mount`](atomcode_kernel::tool::ToolRegistry::mount). LSP is
/// intentionally separate: a Cargo feature must not silently expose a process-spawning
/// tool in every codeintel consumer.
pub fn codeintel_tool_names() -> &'static [&'static str] {
    &[
        "list_symbols",
        "read_symbol",
        "find_references",
        "trace_callers",
        "trace_callees",
        "trace_chain",
        "blast_radius",
        "file_dependencies",
    ]
}

/// Register all code-intelligence tools. The 5 graph tools SHARE one lazily-built
/// [`CodeIndex`]; the symbol tools and `find_references` are stateless. With the `lsp`
/// feature, LSP is still registered separately by the L2 runtime owner.
///
/// `dirs` names our own per-project dir, which the graph walk skips.
pub fn register_codeintel_tools(reg: &mut ToolRegistry, dirs: &crate::ProductDirs) {
    reg.register(Arc::new(ListSymbolsTool));
    reg.register(Arc::new(ReadSymbolTool));
    reg.register(Arc::new(FindReferencesTool));
    let index = Arc::new(CodeIndex::new(dirs));
    reg.register(Arc::new(TraceCallersTool::new(index.clone())));
    reg.register(Arc::new(TraceCalleesTool::new(index.clone())));
    reg.register(Arc::new(TraceChainTool::new(index.clone())));
    reg.register(Arc::new(BlastRadiusTool::new(index.clone())));
    reg.register(Arc::new(FileDependenciesTool::new(index)));
}

pub mod lsp_policy;

/// A neutral language-server entry supplied by an L2 assembly. Capabilities cannot
/// depend on a product config type, so the coding layer maps `[lsp.servers]` once.
#[derive(Debug, Clone)]
pub struct LspServerSetting {
    pub command: String,
    pub args: Vec<String>,
    pub root_markers: Vec<String>,
    pub options: lsp_policy::LspOptions,
}

/// Runtime policy for the optional LSP tool. Disabled by default and never downloads
/// binaries; `auto_detect` only enables the built-in mapping to locally installed ones.
#[derive(Debug, Clone)]
pub struct LspSettings {
    /// Host-provided, opt-in discovery directory; contains private per-window files.
    pub ide_discovery_dir: Option<PathBuf>,
    /// Explicit window binding; only a path, never bridge credentials.
    pub ide_connection_file: Option<PathBuf>,
    pub enabled: bool,
    pub auto_detect: bool,
    pub servers: HashMap<String, LspServerSetting>,
    pub settle_delay_ms: u64,
    pub features: lsp_policy::LspFeatures,
    pub trace: lsp_policy::LspTrace,
    pub config_dir: Option<PathBuf>,
    pub trace_file: Option<PathBuf>,
    pub init_options_off: bool,
}

impl Default for LspSettings {
    fn default() -> Self {
        Self {
            ide_discovery_dir: None,
            ide_connection_file: None,
            enabled: false,
            auto_detect: false,
            servers: HashMap::new(),
            settle_delay_ms: 150,
            features: Default::default(),
            trace: Default::default(),
            config_dir: None,
            trace_file: None,
            init_options_off: false,
        }
    }
}

/// Register one shared, lazily-started `lsp` tool when the driver explicitly enables
/// it. Returns whether registration occurred so callers only mount an existing tool.
#[cfg(feature = "lsp")]
pub fn register_lsp_tool(reg: &mut ToolRegistry, settings: &LspSettings) -> bool {
    if !settings.enabled
        && settings.ide_connection_file.is_none()
        && settings.ide_discovery_dir.is_none()
    {
        return false;
    }
    let mut servers = if settings.auto_detect {
        lsp::LspServerRegistry::with_defaults()
    } else {
        lsp::LspServerRegistry::empty()
    };
    for (extension, server) in &settings.servers {
        servers.insert(
            extension.trim_start_matches('.').to_ascii_lowercase(),
            lsp::LspServerConfig {
                command: server.command.clone(),
                args: server.args.clone(),
                root_markers: server.root_markers.clone(),
                options: server.options.clone(),
            },
        );
    }
    let manager = LspManager::with_registry_and_delay(servers, settings.settle_delay_ms)
        .with_policy(settings.clone());
    reg.register(Arc::new(
        LspTool::new(Arc::new(manager))
            .with_ide_discovery(settings.ide_discovery_dir.clone())
            .with_ide_binding(settings.ide_connection_file.clone(), settings.enabled),
    ));
    true
}

#[cfg(not(feature = "lsp"))]
pub fn register_lsp_tool(_reg: &mut ToolRegistry, _settings: &LspSettings) -> bool {
    false
}

// Local path/result helpers (kept independent of the `tools` feature). Leading-`~`
// expansion routes through the crate-shared `pathutil` so codeintel tools
// (`read_symbol`, `blast_radius`, …) resolve `~/x` the SAME as `read_file`/`bash`.
pub(crate) fn resolve_path(raw: &str, working_dir: &Path) -> PathBuf {
    if let Some(home) = crate::pathutil::expand_tilde(raw) {
        return home;
    }
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        working_dir.join(p)
    }
}

/// The text of a source file. One that is not UTF-8 is read the way `read_file` reads
/// it: Chinese editors on Windows still write GBK.
pub(crate) fn read_source(path: &Path) -> std::io::Result<String> {
    String::from_utf8(std::fs::read(path)?).or_else(|error| {
        #[cfg(feature = "tools")]
        if let Some(text) = crate::tools::encoding::decode_non_utf8_text(path, error.as_bytes()) {
            return Ok(text);
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            error.utf8_error(),
        ))
    })
}

/// Canonicalize a path (resolve symlinks / `.`/`..`), falling back to the original on
/// error. The graph build AND the tool lookups both canonicalize, so a file referenced
/// via a different alias (e.g. macOS `/var` vs `/private/var`) still matches the graph's
/// stored paths instead of a false "not found".
pub(crate) fn canonical(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Display a path relative to `root` when possible, else shortened to `.../last3`.
pub(crate) fn display_path(p: &Path, root: &Path) -> String {
    if let Ok(rel) = p.strip_prefix(root) {
        return rel.display().to_string();
    }
    let comps: Vec<_> = p.components().collect();
    if comps.len() <= 3 {
        p.display().to_string()
    } else {
        format!(
            ".../{}",
            comps[comps.len() - 3..]
                .iter()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        )
    }
}

/// Keep only the symbols whose path ends with `file`, name by name: `lib.rs` is not
/// `mylib.rs`. A blank/absent filter keeps all.
///
/// Shared by `trace_chain` / `trace_callers` / `trace_callees`: all three resolve a
/// symbol by NAME, so a common name (`main`, `add`, `new`) matches every project in
/// the index. One implementation keeps the three from drifting apart again.
pub(crate) fn narrow_by_file<'a>(
    nodes: Vec<&'a graph::SymbolNode>,
    file: Option<&str>,
) -> Vec<&'a graph::SymbolNode> {
    // A model writes `src/lib.rs` on Windows too, and `./src/lib.rs` anywhere.
    fn names(path: &str) -> Vec<&str> {
        path.split(|c| c == '/' || (cfg!(windows) && c == '\\'))
            .filter(|name| !matches!(*name, "" | "."))
            .collect()
    }
    let same = |a: &&str, b: &&str| {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let wanted = names(file.unwrap_or_default().trim());
    nodes
        .into_iter()
        .filter(|node| {
            let path = node.file.to_string_lossy();
            let path = names(&path);
            wanted.len() <= path.len()
                && path[path.len() - wanted.len()..]
                    .iter()
                    .zip(&wanted)
                    .all(|(a, b)| same(a, b))
        })
        .collect()
}

/// What `answer` makes of the call graph of `root`, which it is given with the canonical
/// root. The end says what is not in the graph for the name of its directory: "no callers
/// found" is no more than the truth about the rest.
pub(crate) fn from_graph(
    tool: &str,
    index: &CodeIndex,
    root: &Path,
    answer: impl FnOnce(&CodeGraph, &Path) -> ToolResult,
) -> ToolResult {
    let (graph, passed_over) = match index.get_noting(root) {
        Ok(found) => found,
        Err(e) => return err(format!("{tool}: {e}")),
    };
    let root = canonical(root);
    let mut result = answer(&graph, &root);
    if let Some(dirs) = passed_over.named(&[root]) {
        result.content.truncate(result.content.trim_end().len());
        result.content.push_str(&format!(
            "\n[Not indexed, as their names are usual for build output, dependencies or logs: \
             {dirs}. For code in one of them, use find_references with it as `path`.]\n"
        ));
    }
    result
}

/// What the graph does not know, for an answer that would otherwise read as everybody.
pub(crate) const CALLS_NOTE: &str =
    "[Calls are found from the text, without types: one on a value whose type its file does not \
     name is not listed. find_references shows every use of a name.]";

/// The symbols called `name`, in the files `file` lets through. A name may say where it
/// belongs, `Client::new` or `store.load`: then only those in a type, file or directory of
/// that name are meant.
pub(crate) fn find_symbols<'a>(
    g: &'a CodeGraph,
    name: &str,
    file: Option<&str>,
) -> Vec<&'a graph::SymbolNode> {
    let name = name.trim().trim_end_matches("()");
    let mut parts = name
        .split([':', '.', '#', '>'])
        .map(|part| part.trim_end_matches('-'))
        .filter(|part| !part.is_empty())
        .rev();
    let found = match (g.find_by_name(name), parts.next(), parts.next()) {
        (found, Some(last), Some(owner)) if found.is_empty() => g
            .find_by_name(last)
            .into_iter()
            .filter(|node| belongs_to(g, node, owner))
            .collect(),
        (found, ..) => found,
    };
    narrow_by_file(found, file)
}

fn belongs_to(g: &CodeGraph, node: &graph::SymbolNode, owner: &str) -> bool {
    let known = g.owners.get(&node.id);
    // In a namespace, which nothing here says.
    let elsewhere =
        || known.is_none() && matches!(Lang::detect(&node.file), Some(Lang::C | Lang::Cpp));
    let in_path = || {
        node.file.components().any(|part| {
            let part = Path::new(part.as_os_str());
            part.file_stem().is_some_and(|stem| stem == owner)
        })
    };
    let in_type = || {
        let ids = g.symbols_in_file(&node.file).into_iter().flatten();
        ids.filter_map(|id| g.node(*id)).any(|outer| {
            resolve::bare(&outer.name) == owner
                && outer.id != node.id
                && outer.start_line <= node.start_line
                && node.end_line <= outer.end_line
        })
    };
    known.is_some_and(|known| known == owner) || in_type() || in_path() || elsewhere()
}

/// Whether `file` is what tells them apart. Several of one file are all shown instead:
/// nothing the caller could pass would pick one.
pub(crate) fn in_several_files(hits: &[&graph::SymbolNode]) -> bool {
    hits.iter().any(|hit| hit.file != hits[0].file)
}

/// Why the graph has nothing about a file, for the tools that take one.
pub(crate) fn no_symbols_in(file: &Path, display: &str) -> String {
    let why = if file.is_dir() {
        "it is a directory; name one file"
    } else if !file.exists() {
        "there is no such file"
    } else {
        "no function or type of it is indexed. find_references finds where a name is used"
    };
    format!("File '{display}' not found in the code graph: {why}.")
}

/// The refusal a codeintel tool returns when several symbols share a name: listing the
/// candidates turns an unanswerable question into a retry with `file`.
pub(crate) fn ambiguous_symbols(
    tool: &str,
    name: &str,
    hits: &[&graph::SymbolNode],
    root: &Path,
) -> String {
    let mut out = format!(
        "{tool}: several symbols share the name '{name}' — pass \"file\" (a path suffix) to disambiguate:\n"
    );
    for n in hits.iter().take(5) {
        out.push_str(&format!(
            "  {} ({:?}) — {}:{}\n",
            n.name,
            n.kind,
            display_path(&n.file, root),
            n.start_line
        ));
    }
    if hits.len() > 5 {
        out.push_str(&format!("  … and {} more\n", hits.len() - 5));
    }
    out
}

/// `Symbol 'x' not found` is only actionable with the scope it searched: the index is
/// built from the working directory, so a fixture outside it can never match.
pub(crate) fn not_indexed(tool: &str, label: &str, name: &str, root: &Path) -> String {
    let prefix = if label.trim().is_empty() {
        String::new()
    } else {
        format!("{} ", label.trim())
    };
    format!(
        "{tool}: {prefix}symbol '{name}' not found in code graph — the index covers {} \
(only the working directory is indexed).",
        root.display()
    )
}

pub(crate) fn ok(content: impl Into<String>) -> ToolResult {
    ToolResult {
        call_id: String::new(),
        content: content.into(),
        is_error: false,
        images: vec![],
    }
}
pub(crate) fn err(content: impl Into<String>) -> ToolResult {
    ToolResult {
        call_id: String::new(),
        content: content.into(),
        is_error: true,
        images: vec![],
    }
}

#[cfg(all(test, feature = "lsp"))]
mod ide_registration_tests {
    use super::*;
    #[test]
    fn binding_alone_mounts_the_tool_without_opt_in_to_local_servers() {
        let mut registry = ToolRegistry::default();
        let mut settings = LspSettings::default();
        assert!(!register_lsp_tool(&mut registry, &settings));
        assert!(registry.mount(&["lsp"]).get("lsp").is_none());
        settings.ide_discovery_dir = Some(PathBuf::from("/private/windows"));
        assert!(register_lsp_tool(&mut registry, &settings));
        assert!(!settings.enabled);
        assert!(registry
            .mount(&["lsp"])
            .get("lsp")
            .unwrap()
            .description()
            .contains("configured IDE"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// They only look: refused where only reads are allowed, they leave the model to grep.
    #[test]
    fn every_code_intelligence_tool_is_read_only() {
        let mut reg = ToolRegistry::new();
        register_codeintel_tools(&mut reg, &crate::product_dirs::test_dirs());
        let mounted = reg.mount(codeintel_tool_names());
        for name in codeintel_tool_names() {
            let tool = mounted.get(name).expect(name);
            assert!(tool.read_only_hint(), "{name}");
        }
    }

    /// "No callers found" is not the truth when the caller is in a `log` that was not
    /// looked at: every tool that answers from the graph says so, and what helps does.
    #[tokio::test]
    async fn answers_from_the_graph_name_the_directories_left_out() {
        let d = tempfile::tempdir().unwrap();
        let write = |file: &str, text: &str| {
            let file = d.path().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        write("src/a.rs", "pub fn target() {}\npub fn other() {}\n");
        let mut reg = ToolRegistry::new();
        register_codeintel_tools(&mut reg, &crate::product_dirs::test_dirs());
        let mounted = reg.mount(codeintel_tool_names());
        let ctx = atomcode_kernel::tool::ToolContext {
            working_dir: d.path().to_path_buf(),
            cancel: Default::default(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        };
        let ask = |name: &'static str, args: &'static str| {
            let (tool, ctx) = (mounted.get(name).unwrap(), &ctx);
            async move { tool.execute(args, ctx).await.content }
        };
        let calls = [
            ("trace_callers", r#"{"symbol":"target"}"#),
            ("trace_callers", r#"{"symbol":"write_line"}"#),
            ("trace_callees", r#"{"symbol":"target"}"#),
            ("trace_chain", r#"{"from":"target","to":"other"}"#),
            ("blast_radius", r#"{"file":"src/a.rs"}"#),
            ("file_dependencies", r#"{"file":"src/a.rs"}"#),
        ];
        for (name, args) in calls {
            let said = ask(name, args).await;
            assert!(!said.contains("Not indexed"), "{name}: {said}");
        }
        // It appears once the graph is there, and none of what is in that changes.
        write("src/log/b.rs", "pub fn write_line() { target(); }\n");
        write("node_modules/x/c.js", "function c() {}\n");
        for (name, args) in calls {
            let said = ask(name, args).await;
            assert!(
                said.contains(" or logs: src/log. For code"),
                "{name}: {said}"
            );
        }
        let there = ask("find_references", r#"{"symbol":"target","path":"src/log"}"#);
        let there = there.await;
        assert!(there.contains("b.rs:1:"), "{there}");
    }
}
