//! `build_graph(root)` + the shared, lazily-built [`CodeIndex`] the graph tools hold.
//! Ported from production `graph/indexer.rs` (the build + call-resolution). Instead of
//! its background indexer, the index is brought up to date when it is asked for: only
//! files that changed are parsed again, several at a time.

use super::graph::{CodeGraph, Edge, EdgeKind, SymbolId, SymbolKind, SymbolNode, Visibility};
use super::lang::Lang;
use super::resolve::{bare, is_type, owners, Known, Owner, Resolver, Said, Via};
use super::symbols::{parse, symbols_in, Symbol};
use crate::pathutil::PassedOver;
use ignore::{DirEntry, WalkBuilder};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::UNIX_EPOCH;
use tree_sitter::{Node, QueryCursor, StreamingIterator, Tree};

/// Map a tree-sitter node-kind string to a [`SymbolKind`]. From production
/// `classify_symbol_kind`.
fn classify_symbol_kind(ts: &str) -> SymbolKind {
    match ts {
        "function_item" | "function_definition" | "function_declaration" | "func_literal" => {
            SymbolKind::Function
        }
        // Captured only when the value is a function: `const App = () => ...`.
        "lexical_declaration" | "variable_declaration" | "generator_function_declaration" => {
            SymbolKind::Function
        }
        "method_definition"
        | "method_declaration"
        | "constructor_declaration"
        | "compact_constructor_declaration"
        | "public_field_definition"
        | "field_definition" => SymbolKind::Method,
        "struct_item" | "struct_specifier" | "struct_type" => SymbolKind::Struct,
        "class_definition"
        | "class_declaration"
        | "abstract_class_declaration"
        | "record_declaration"
        | "class_specifier" => SymbolKind::Class,
        "trait_item" => SymbolKind::Trait,
        "interface_declaration" | "interface_type" => SymbolKind::Interface,
        "enum_item" | "enum_declaration" | "enum_specifier" => SymbolKind::Enum,
        // Kotlin: singletons/companions are type-bearing → Class; a property/enum
        // entry map to Variable/Constant. (`class_declaration` already covers
        // Kotlin class/interface/enum-class; `function_declaration` covers both
        // top-level funs and methods.)
        "object_declaration" | "companion_object" => SymbolKind::Class,
        "enum_entry" => SymbolKind::Constant,
        "property_declaration" => SymbolKind::Variable,
        "const_item" | "const_declaration" => SymbolKind::Constant,
        "let_declaration" | "static_item" => SymbolKind::Variable,
        "mod_item" | "module" => SymbolKind::Module,
        "use_declaration" | "import_statement" | "import_declaration" => SymbolKind::Import,
        "type_item" | "type_alias_declaration" => SymbolKind::TypeAlias,
        "impl_item" => SymbolKind::Other("impl".to_string()),
        other => SymbolKind::Other(other.to_string()),
    }
}

struct RawCall {
    /// One of [`Found::nodes`] or [`Found::unnamed`].
    caller: SymbolId,
    callee_name: String,
    via: Via,
    /// What it means, when that is a function written in the one that calls it.
    local: Option<SymbolId>,
    line: usize,
}

/// The functions of a file that are written in another one.
struct Locals<'a> {
    /// With the bytes of the function each is in, by name.
    by_name: HashMap<&'a str, Vec<(std::ops::Range<usize>, SymbolId)>>,
    /// How far each symbol of the file is known.
    known: Vec<Known>,
}

impl<'a> Locals<'a> {
    fn of(
        raw: &[Symbol],
        nodes: &'a [SymbolNode],
        owners: &[Option<Owner>],
        scopes: &Scopes,
        lang: Lang,
    ) -> Self {
        let mut by_name: HashMap<&str, Vec<_>> = HashMap::new();
        let mut known = vec![Known::Everywhere; raw.len()];
        for (i, node) in nodes.iter().enumerate() {
            // A method can only be called on something, whatever it is written in.
            if node.kind != SymbolKind::Function {
                continue;
            }
            let outer = scopes
                .around(raw[i].start_byte)
                .find_map(|scope| match scope {
                    Scope::Function(outer) if *outer != i => {
                        Some(Some(raw[*outer].start_byte..raw[*outer].end_byte))
                    }
                    Scope::Unnamed { function, .. } => Some(Some(function.byte_range())),
                    Scope::Holder(outer) if is_type(&nodes[*outer].kind) => Some(None),
                    _ => None,
                });
            let Some(within) = outer.flatten() else {
                continue;
            };
            by_name
                .entry(&node.name)
                .or_default()
                .push((within, node.id));
            known[i] = match lang {
                Lang::Rust | Lang::Python => Known::Inside,
                Lang::JavaScript | Lang::TypeScript | Lang::Tsx if owners[i].is_none() => {
                    Known::HandedOut
                }
                Lang::JavaScript | Lang::TypeScript | Lang::Tsx => Known::Inside,
                _ => Known::Everywhere,
            };
        }
        Self { by_name, known }
    }

    /// The function that `name` means at the byte `at`: the one written closest around it.
    fn at(&self, name: &str, at: usize) -> Option<SymbolId> {
        let known = self.by_name.get(name)?.iter();
        known
            .filter(|(within, _)| within.contains(&at))
            .max_by_key(|(within, _)| within.start)
            .map(|(_, id)| *id)
    }
}

/// What stands before a name in a macro, where it is called with what is in the brackets
/// after it: on what, and by which path. `None` when it is no call.
fn called_in_macro<'s>(
    callee: Node,
    args: Node,
    source: &'s str,
) -> Option<(Option<&'s str>, Option<&'s str>)> {
    let between = &source[callee.end_byte()..args.start_byte()];
    if !between.trim().is_empty() || !source[args.byte_range()].starts_with('(') {
        return None;
    }
    // `#[cfg(any(test))]` is no code.
    let mut around = callee.parent()?;
    let from = around.start_byte() + 1;
    while around.kind() == "token_tree" {
        around = around.parent()?;
    }
    if around.kind() == "attribute" {
        return None;
    }
    let before = source[from..callee.start_byte()].trim_end();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    if let Some(path) = before.strip_suffix("::") {
        let start = path
            .rfind(|c: char| !is_word(c) && c != ':')
            .map_or(0, |at| {
                at + path[at..].chars().next().map_or(1, char::len_utf8)
            });
        let path = path[start..].trim_start_matches(':');
        // `Vec::<u8>::new()`
        return (!path.is_empty()).then_some((None, Some(path)));
    }
    let last_word = |text: &'s str| text.rsplit(|c| !is_word(c)).next();
    match before.strip_suffix('.') {
        Some(on) if last_word(on) == Some("self") => Some((Some("self"), None)),
        Some(on) if !on.ends_with('.') => Some((Some(on), None)),
        _ => (last_word(before) != Some("fn")).then_some((None, None)),
    }
}

/// A part of a file that a call can stand in.
enum Scope<'t> {
    /// A function or method, by its place among the symbols.
    Function(usize),
    /// A type, constant or variable: what its fields and values call is called by no
    /// function.
    Holder(usize),
    /// A function without a name, and what tells which one it is.
    Unnamed {
        function: Node<'t>,
        call: Option<Node<'t>>,
        name: Option<Node<'t>>,
    },
}

/// The scopes of a file by where they start, each with the one around it.
struct Scopes<'t> {
    all: Vec<(std::ops::Range<usize>, Scope<'t>)>,
    outer: Vec<Option<usize>>,
}

impl<'t> Scopes<'t> {
    fn new(mut all: Vec<(std::ops::Range<usize>, Scope<'t>)>) -> Self {
        all.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
        let mut open: Vec<usize> = Vec::new();
        let mut outer = Vec::with_capacity(all.len());
        for (i, (range, _)) in all.iter().enumerate() {
            while open.last().is_some_and(|i| all[*i].0.end <= range.start) {
                open.pop();
            }
            outer.push(open.last().copied());
            open.push(i);
        }
        Self { all, outer }
    }

    /// Those that `at` is in, from the innermost one out.
    fn around(&self, at: usize) -> impl Iterator<Item = &Scope<'t>> {
        let started = self.all.partition_point(|(range, _)| range.start <= at);
        std::iter::successors(started.checked_sub(1), |i| self.outer[*i])
            .map(|i| &self.all[i])
            .filter(move |(range, _)| at < range.end)
            .map(|(_, scope)| scope)
    }
}

/// The start of what stands at `node`, on one line.
fn excerpt(node: Node, source: &str) -> String {
    const MAX: usize = 60;
    // A chain in a bundled script can be as long as the file.
    let text: String = source[node.byte_range()].chars().take(MAX * 2).collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// The text a call starts with: `"renders"` of `it("renders", () => …)`.
fn title_of(call: Node) -> Option<Node> {
    let first = call.child_by_field_name("arguments")?.named_child(0)?;
    matches!(first.kind(), "string" | "template_string").then_some(first)
}

/// What an unnamed function is shown as, and the line that is found at.
fn describe_unnamed(
    function: Node,
    call: Option<Node>,
    name: Option<Node>,
    source: &str,
) -> (String, usize) {
    let line = |node: Node| node.start_position().row + 1;
    if let Some(name) = name {
        return (format!("{} function", excerpt(name, source)), line(name));
    }
    let Some(call) = call else {
        return ("default export function".to_string(), line(function));
    };
    let called = call
        .child_by_field_name("function")
        .or_else(|| call.child_by_field_name("constructor"));
    // Of a chain the last part tells, and that is where the function is.
    let last = called.and_then(|called| called.child_by_field_name("property"));
    let at = last.or(called).unwrap_or(call);
    let mut shown = called.map_or_else(String::new, |called| excerpt(called, source));
    if let Some(last) = last.filter(|_| shown.ends_with('…')) {
        shown = format!("….{}", excerpt(last, source));
    }
    let title = title_of(call).map_or_else(String::new, |title| excerpt(title, source));
    (format!("{shown}({title}) callback"), line(at))
}

fn scopes<'t>(tree: &'t Tree, source: &str, lang: Lang, found: &[Symbol]) -> Scopes<'t> {
    let mut all: Vec<_> = found
        .iter()
        .enumerate()
        .filter_map(|(i, symbol)| {
            let scope = match classify_symbol_kind(&symbol.kind) {
                SymbolKind::Function | SymbolKind::Method => Scope::Function(i),
                SymbolKind::Constant | SymbolKind::Variable => Scope::Holder(i),
                kind if is_type(&kind) => Scope::Holder(i),
                _ => return None,
            };
            Some((symbol.start_byte..symbol.end_byte, scope))
        })
        .collect();
    if let Some(query) = lang.compiled_callbacks_query() {
        let index = |name| query.capture_index_for_name(name);
        let (function_idx, call_idx, name_idx) = (index("function"), index("call"), index("name"));
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
        while let Some(m) = matches.next() {
            let node = |index: Option<u32>| {
                let found = m.captures.iter().find(|cap| Some(cap.index) == index);
                found.map(|cap| cap.node)
            };
            if let Some(function) = node(function_idx) {
                let (call, name) = (node(call_idx), node(name_idx));
                let scope = Scope::Unnamed {
                    function,
                    call,
                    name,
                };
                all.push((function.byte_range(), scope));
            }
        }
    }
    Scopes::new(all)
}

/// Extract raw call edges via the language's calls query (`@callee`), and the callers among
/// them that no symbol stands for. A call belongs to the innermost named function around
/// it. Outside of those it belongs to what else tells where it is: a function handed to
/// `it("renders", …)`, the type whose field it fills, or its own line. Self-calls are
/// skipped.
fn extract_calls(
    path: &Path,
    tree: &Tree,
    source: &str,
    lang: Lang,
    (found, nodes, owners): (&[Symbol], &[SymbolNode], &[Option<Owner>]),
    (scopes, locals): (&Scopes, &Locals),
) -> (Vec<RawCall>, HashMap<SymbolId, SymbolNode>) {
    let mut calls = Vec::new();
    let mut unnamed: HashMap<SymbolId, SymbolNode> = HashMap::new();
    let Some(query) = lang.compiled_calls_query() else {
        return (calls, unnamed);
    };
    let Some(callee_idx) = query.capture_index_for_name("callee") else {
        return (calls, unnamed);
    };
    let on_idx = query.capture_index_for_name("on");
    let path_idx = query.capture_index_for_name("path");
    let args_idx = query.capture_index_for_name("args");
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
    while let Some(m) = matches.next() {
        let node = |index: Option<u32>| {
            let found = m.captures.iter().find(|cap| Some(cap.index) == index)?;
            Some(found.node)
        };
        let text = |index: Option<u32>| Some(&source[node(index)?.byte_range()]);
        for cap in m.captures {
            if cap.index != callee_idx {
                continue;
            }
            let (on, path_before) = match node(args_idx) {
                Some(args) => match called_in_macro(cap.node, args, source) {
                    Some(before) => before,
                    None => continue,
                },
                None => (text(on_idx), text(path_idx)),
            };
            let callee_name = &source[cap.node.byte_range()];
            let line = cap.node.start_position().row + 1;
            let at = cap.node.start_byte();
            let around = || scopes.around(at);
            let telling = |scope: &&Scope| match scope {
                Scope::Unnamed { call, name, .. } => {
                    name.is_some() || call.is_some_and(|call| title_of(call).is_some())
                }
                _ => true,
            };
            let scope = around()
                .find(|scope| matches!(scope, Scope::Function(_)))
                .or_else(|| around().find(telling))
                .or_else(|| around().next());
            let owner = match scope {
                Some(Scope::Function(i)) => owners[*i].as_ref().map(|owner| owner.name.as_str()),
                Some(Scope::Holder(i)) if is_type(&nodes[*i].kind) => Some(bare(&nodes[*i].name)),
                Some(Scope::Holder(i)) => owners[*i].as_ref().map(|owner| owner.name.as_str()),
                _ => None,
            };
            let via = Via::of(on, path_before, owner);
            let caller = match scope {
                Some(Scope::Function(i) | Scope::Holder(i)) => {
                    // `Inner::new()` in `new` is a call of another one; so may others be,
                    // but nothing tells.
                    if nodes[*i].name == callee_name && !matches!(via, Via::Path(_)) {
                        continue;
                    }
                    nodes[*i].id
                }
                other => {
                    let (name, kind, start_line, end_line) = match other {
                        Some(Scope::Unnamed {
                            function,
                            call,
                            name,
                        }) => {
                            let (name, line) = describe_unnamed(*function, *call, *name, source);
                            let end = function.end_position().row + 1;
                            (name, SymbolKind::Function, line, end)
                        }
                        _ => {
                            let name = "(top-level code)".to_string();
                            (name, SymbolKind::Module, line, line)
                        }
                    };
                    let id = CodeGraph::make_id(path, &name, start_line);
                    unnamed.entry(id).or_insert_with(|| SymbolNode {
                        id,
                        name,
                        kind,
                        visibility: Visibility::Unknown,
                        file: path.to_path_buf(),
                        start_line,
                        end_line,
                        signature: None,
                    });
                    id
                }
            };
            let written_bare = on.is_none() && path_before.is_none();
            calls.push(RawCall {
                caller,
                callee_name: callee_name.to_string(),
                via,
                local: written_bare.then(|| locals.at(callee_name, at)).flatten(),
                line,
            });
        }
    }
    (calls, unnamed)
}

fn parse_file(path: &Path, source: &str) -> Option<Found> {
    let lang = Lang::detect(path)?;
    if !lang.is_indexed() {
        return None;
    }
    let tree = parse(source, lang)?;
    let mut raw = symbols_in(&tree, source, lang)?;
    // C++ defines a method as `S::step` and calls it as `step`.
    let short = |name: &str| name.rsplit("::").next().unwrap_or(name).to_string();
    let nodes: Vec<SymbolNode> = raw
        .iter()
        .map(|s| SymbolNode {
            id: CodeGraph::make_id(path, &short(&s.name), s.start_line),
            name: short(&s.name),
            kind: classify_symbol_kind(&s.kind),
            visibility: Visibility::Unknown,
            file: path.to_path_buf(),
            start_line: s.start_line,
            end_line: s.end_line,
            signature: None,
        })
        .collect();
    let owners = owners(&raw, &nodes, source, lang);
    for s in &mut raw {
        s.name = short(&s.name);
    }
    let scopes = scopes(&tree, source, lang, &raw);
    let locals = Locals::of(&raw, &nodes, &owners, &scopes, lang);
    let symbols = (&raw[..], &nodes[..], &owners[..]);
    let (calls, unnamed) = extract_calls(path, &tree, source, lang, symbols, (&scopes, &locals));
    Some(Found {
        calls,
        unnamed,
        known: locals.known,
        said: Said::of(&tree, source, lang),
        owners,
        nodes,
    })
}

/// Extensions walked into the graph (matches production's INDEXED set + variants).
const INDEXED_EXTS: &[&str] = &[
    "rs", "py", "js", "jsx", "mjs", "cjs", "ts", "mts", "tsx", "go", "java", "c", "h", "cc", "cpp",
    "cxx", "hpp", "hh", "kt", "kts",
];

/// A walked source file + the inputs to its staleness fingerprint.
#[derive(Debug)]
struct Walked {
    path: PathBuf,
    /// mtime in NANOSECONDS — coarse whole seconds would miss a same-second edit and
    /// serve a stale graph.
    mtime_ns: u128,
    /// file length — defends against a same-instant edit whose mtime didn't move (content
    /// length almost always changes on a real edit).
    len: u64,
}

/// Bytes as MiB, for the human-facing oversize messages.
fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Bounds on the index walk. An unbounded walk of a huge non-hidden working directory
/// (e.g. `C:/Users/<name>` including `AppData`) makes the graph tools hang for tens of
/// minutes with no return (issue #1538), so the walk is capped: the first time the
/// source-file count or the accumulated source bytes exceed a cap, the walk aborts with
/// an actionable error instead of continuing (it NEVER returns a silent partial set).
/// The defaults are generous — a real repository fits far below them — but bound the
/// worst case to a walk, not a parse, of the whole tree.
#[derive(Debug, Clone)]
pub struct IndexLimits {
    pub max_files: usize,
    pub max_total_bytes: u64,
}

impl Default for IndexLimits {
    fn default() -> Self {
        Self {
            // ~20k source files: far above any normal repo (a large monorepo is
            // typically a few thousand), small enough that a walk is still fast.
            max_files: 20_000,
            // 256 MiB of indexed source bytes: a full monorepo of code, and an
            // AppData-scale tree blows past it within seconds of walking.
            max_total_bytes: 256 * 1024 * 1024,
        }
    }
}

/// The index walk aborted early because the working directory is too large to index.
/// Carries the limits so the caller can render an actionable message.
#[derive(Debug, Clone)]
pub struct IndexError {
    pub reason: String,
}

impl IndexError {
    pub fn oversize(reason: String) -> Self {
        Self { reason }
    }
}

impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for IndexError {}

/// Build the shared WalkBuilder options: gitignore-aware + the crate-wide directory
/// excludes ([`crate::pathutil::is_skip_dir`], the same list grep/glob/list use). Those
/// cover build output, dependency caches, VCS metadata, and temp/`AppData` dirs — the
/// classic offenders behind a huge non-repo workdir (issue #1538). Sharing the one
/// list keeps codeintel consistent with the other walkers instead of maintaining a
/// second copy that drifts. (The `ignore` builder methods return `&mut WalkBuilder`,
/// so options are set as statements and the owned builder returned at the end.)
pub(super) fn build_walk(root: &Path, skip: &crate::world::SkipDir) -> WalkBuilder {
    let skip = skip.clone();
    let mut walker = WalkBuilder::new(root);
    walker.hidden(true);
    walker.git_ignore(true);
    walker.git_global(true);
    walker.git_exclude(true);
    walker.filter_entry(move |e: &DirEntry| {
        // Prune excluded DIRECTORIES (whole subtree); never prune files. The `ignore`
        // crate never passes the walk-root entry here (depth 0 is exempt), so a workdir
        // that is itself named like a skip-dir is still walked.
        if e.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
            return !skip(e.path());
        }
        true
    });
    walker
}

/// Walk `root` (assumed already canonical) for indexable source files + staleness
/// inputs. `limits` caps the walk (see [`IndexLimits`]); the first cap breach aborts
/// with `IndexError::oversize` — never a silent partial file set.
fn collect_files_limited(
    root: &Path,
    limits: &IndexLimits,
    skip: &crate::world::SkipDir,
) -> Result<Vec<Walked>, IndexError> {
    let mut out = Vec::new();
    let mut total_bytes: u64 = 0;
    for entry in build_walk(root, skip).build().flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let ext_ok = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| INDEXED_EXTS.contains(&e))
            .unwrap_or(false);
        if !ext_ok {
            continue;
        }
        let md = entry.metadata().ok();
        let mtime_ns = md
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let len = md.as_ref().map(|m| m.len()).unwrap_or(0);
        // Cap checks run BEFORE the file joins the set, so `out` never holds more than
        // the cap and the reported counts are exact (no off-by-one fudging).
        if out.len() >= limits.max_files {
            return Err(IndexError::oversize(format!(
                "working directory too large to index ({} source files so far, limit {}) - start \
                 AtomCode from a project subdirectory such as the repository root",
                out.len(),
                limits.max_files
            )));
        }
        let bytes_after = total_bytes.saturating_add(len);
        if bytes_after > limits.max_total_bytes {
            return Err(IndexError::oversize(format!(
                "working directory too large to index (over {:.1} MiB of source in {} files, \
                 limit {:.1} MiB) - start AtomCode from a project subdirectory such as the \
                 repository root",
                mib(bytes_after),
                out.len(),
                mib(limits.max_total_bytes)
            )));
        }
        out.push(Walked {
            path: p.to_path_buf(),
            mtime_ns,
            len,
        });
        total_bytes = bytes_after;
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Walk `root` (assumed already canonical) for indexable source files + staleness
/// inputs, with [`IndexLimits::default`] caps. An oversize walk yields an EMPTY file
/// set (the caller then builds an empty graph — never a hang, never a partial set).
/// [`CodeIndex::get_limited`] is the fallible entry point that surfaces the error.
fn collect_files(root: &Path, skip: &crate::world::SkipDir) -> Vec<Walked> {
    collect_files_limited(root, &IndexLimits::default(), skip).unwrap_or_default()
}

fn fingerprint(files: &[Walked]) -> u64 {
    let mut h = DefaultHasher::new();
    for w in files {
        w.path.hash(&mut h);
        w.mtime_ns.hash(&mut h);
        w.len.hash(&mut h);
    }
    h.finish()
}

/// What one file adds to the graph. It holds for as long as the file stays as it was.
struct ParsedFile {
    mtime_ns: u128,
    len: u64,
    /// `None` for a file that is not readable as source.
    found: Option<Found>,
}

struct Found {
    nodes: Vec<SymbolNode>,
    /// The type each of `nodes` is a member of.
    owners: Vec<Option<Owner>>,
    /// How far each of `nodes` is known.
    known: Vec<Known>,
    calls: Vec<RawCall>,
    /// The callers in `calls` that are none of `nodes`. Nobody asks for these by name: they
    /// are in the graph as far as they call something in it.
    unnamed: HashMap<SymbolId, SymbolNode>,
    said: Said,
}

type ParsedFiles = HashMap<PathBuf, Arc<ParsedFile>>;

/// Threads one build parses on.
const MAX_PARSE_THREADS: usize = 8;

/// Every file of `files` parsed: taken from `known` when it is as it was then, and the
/// others on several threads.
fn parse_files(files: &[Walked], known: &ParsedFiles) -> Vec<Arc<ParsedFile>> {
    let mut parsed: Vec<Option<Arc<ParsedFile>>> = files
        .iter()
        .map(|w| {
            known
                .get(&w.path)
                .filter(|p| p.mtime_ns == w.mtime_ns && p.len == w.len)
                .cloned()
        })
        .collect();
    let changed: Vec<usize> = (0..files.len()).filter(|i| parsed[*i].is_none()).collect();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        while let Some(&at) = changed.get(next.fetch_add(1, Ordering::Relaxed)) {
            let w = &files[at];
            let found = super::read_source(&w.path)
                .ok()
                .and_then(|source| parse_file(&w.path, &source));
            done.push((
                at,
                ParsedFile {
                    mtime_ns: w.mtime_ns,
                    len: w.len,
                    found,
                },
            ));
        }
        done
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_PARSE_THREADS)
        .min(changed.len());
    std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads).map(|_| scope.spawn(work)).collect();
        let mut done = work();
        for other in others {
            done.extend(
                other
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
        }
        for (at, file) in done {
            parsed[at] = Some(Arc::new(file));
        }
    });
    parsed.into_iter().flatten().collect()
}

fn assemble(root: &Path, files: &[Walked], parsed: &[Arc<ParsedFile>]) -> CodeGraph {
    let mut g = CodeGraph::new();
    let found = || {
        files
            .iter()
            .zip(parsed)
            .filter_map(|(w, p)| Some((w, p.found.as_ref()?)))
    };
    for (w, file) in found() {
        for (n, owner) in file.nodes.iter().zip(&file.owners) {
            g.add_symbol(n.clone());
            if let Some(owner) = owner {
                g.owners.insert(n.id, owner.name.clone());
            }
        }
        g.file_mtimes
            .insert(w.path.clone(), (w.mtime_ns / 1_000_000_000) as u64);
    }
    // Resolve after ALL symbols are inserted (a call may target a not-yet-seen file).
    let resolver = Resolver::new(
        root,
        found().map(|(w, file)| {
            let path = w.path.as_path();
            (path, &file.nodes[..], &file.owners[..], &file.known[..])
        }),
    );
    for (from, (_, file)) in found().enumerate() {
        // Written the same way it means the same symbol all through a file, and a common
        // one (`new`) has thousands of candidates to choose from.
        let mut callees: HashMap<(&str, &Via), Option<SymbolId>> = HashMap::new();
        for rc in &file.calls {
            let callee = rc.local.or_else(|| {
                *callees
                    .entry((&rc.callee_name, &rc.via))
                    .or_insert_with(|| resolver.resolve(&rc.callee_name, &rc.via, from, &file.said))
            });
            if let Some(callee) = callee.filter(|callee| *callee != rc.caller) {
                let unnamed = file.unnamed.get(&rc.caller);
                if let Some(unnamed) = unnamed.filter(|_| g.node(rc.caller).is_none()) {
                    g.add_symbol(unnamed.clone());
                }
                g.add_edge(
                    rc.caller,
                    Edge {
                        to: callee,
                        kind: EdgeKind::Calls,
                        line: rc.line,
                    },
                );
            }
        }
    }
    g
}

/// Build a fresh code graph for `root` (walk → parse → resolve). O(repo), CPU-bound.
/// Applies the default directory excludes and the [`IndexLimits::default`] caps; if the
/// walk is oversize it returns an EMPTY graph (never a hang, never a partial graph). The
/// graph TOOLS surface a proper error instead, via [`CodeIndex::get_limited`].
/// Our own per-project dir (named by `dirs`) is skipped along with the fixed list.
pub fn build_graph(root: &Path, dirs: &crate::ProductDirs) -> CodeGraph {
    let root = super::canonical(root);
    let files = collect_files(&root, &crate::pathutil::skip_dir_for(dirs));
    assemble(&root, &files, &parse_files(&files, &ParsedFiles::new()))
}

/// Shared, lazily-built code index the graph tools hold. `get` returns a cached graph
/// when the indexed files' (path, mtime) fingerprint is unchanged, else rebuilds it from
/// what is known of the unchanged files. The first build is O(repo) and CPU-bound — call
/// from a blocking context (the tools use `spawn_blocking`).
pub struct CodeIndex {
    /// Locked for the whole of a build: who else asks meanwhile wants its result.
    cache: Mutex<Cache>,
    /// Directories the walk never enters — the fixed list plus our own project dir.
    skip: crate::world::SkipDir,
}

#[derive(Default)]
struct Cache {
    graph: Option<(u64, Arc<CodeGraph>)>,
    /// The files the graph was built from.
    files: ParsedFiles,
}

impl CodeIndex {
    /// An index whose walks skip `dirs`' per-project dir (plugin clones, artifacts,
    /// team worktrees — whole copies of the repository) along with the fixed list.
    pub fn new(dirs: &crate::ProductDirs) -> Self {
        Self {
            cache: Mutex::default(),
            skip: crate::pathutil::skip_dir_for(dirs),
        }
    }
    /// Cached graph for `root`, built with [`IndexLimits::default`]. An oversize walk
    /// (issue #1538) yields an EMPTY graph instead of hanging; call
    /// [`Self::get_limited`] when the caller must surface the reason rather than a
    /// silently empty result.
    pub fn get(&self, root: &Path) -> Arc<CodeGraph> {
        self.get_limited(root, &IndexLimits::default())
            .unwrap_or_else(|_| Arc::new(CodeGraph::new()))
    }

    /// Like [`get`](Self::get) but propagates an oversize walk failure (issue #1538)
    /// instead of hiding it behind an empty graph, so a tool can surface an actionable
    /// message. Cache key is the file-set fingerprint (excludes limits); `limits` only
    /// bound the walk itself.
    pub fn get_limited(
        &self,
        root: &Path,
        limits: &IndexLimits,
    ) -> Result<Arc<CodeGraph>, IndexError> {
        self.get_skipping(root, limits, &self.skip)
    }

    /// The graph as the tools ask for it, and which directories it leaves out for their
    /// name alone. Those are found on every call: one may come or go without a change to
    /// the files that are indexed.
    pub(crate) fn get_noting(
        &self,
        root: &Path,
    ) -> Result<(Arc<CodeGraph>, PassedOver), IndexError> {
        let passed_over = PassedOver::default();
        let skip = passed_over.noting(self.skip.clone());
        let graph = self.get_skipping(root, &IndexLimits::default(), &skip)?;
        Ok((graph, passed_over))
    }

    fn get_skipping(
        &self,
        root: &Path,
        limits: &IndexLimits,
        skip: &crate::world::SkipDir,
    ) -> Result<Arc<CodeGraph>, IndexError> {
        let root = super::canonical(root);
        let files = collect_files_limited(&root, limits, skip)?;
        let fp = fingerprint(&files);
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((cfp, g)) = &cache.graph {
            if *cfp == fp {
                return Ok(g.clone());
            }
        }
        let parsed = parse_files(&files, &cache.files);
        let g = Arc::new(assemble(&root, &files, &parsed));
        cache.graph = Some((fp, g.clone()));
        cache.files = files.into_iter().map(|w| w.path).zip(parsed).collect();
        Ok(g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_cross_file_call_edges() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("a.rs"),
            "fn helper() {}\nfn main() {\n    helper();\n}\n",
        )
        .unwrap();
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let main = g.find_by_name("main").into_iter().next().expect("main");
        let helper = g.find_by_name("helper").into_iter().next().expect("helper");
        // main → helper edge exists
        let callees = g.callees(main.id).expect("callees");
        assert!(
            callees.iter().any(|e| e.to == helper.id),
            "main should call helper"
        );
        // reverse: helper has main as caller
        assert!(g
            .callers(helper.id)
            .unwrap()
            .iter()
            .any(|e| e.to == main.id));
    }

    #[test]
    fn resolves_calls_across_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("util.rs"), "pub fn compute() -> i32 { 42 }\n").unwrap();
        std::fs::write(
            d.path().join("main.rs"),
            "fn run() {\n    let _ = compute();\n}\n",
        )
        .unwrap();
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let run = g.find_by_name("run").into_iter().next().expect("run");
        let compute = g
            .find_by_name("compute")
            .into_iter()
            .next()
            .expect("compute");
        assert!(
            g.callees(run.id)
                .unwrap()
                .iter()
                .any(|e| e.to == compute.id),
            "run → compute across files"
        );
    }

    #[test]
    fn self_calls_are_skipped() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("r.rs"),
            "fn recur(n: i32) {\n    if n > 0 { recur(n - 1); }\n}\n",
        )
        .unwrap();
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let recur = g.find_by_name("recur").into_iter().next().expect("recur");
        assert!(
            g.callees(recur.id).map(|e| e.is_empty()).unwrap_or(true),
            "self-call must be skipped"
        );
    }

    #[test]
    fn same_second_edit_triggers_rebuild() {
        // Overwriting the SAME file (likely the same wall-clock second) must rebuild —
        // the fingerprint uses nanos + length, not coarse seconds.
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a.rs");
        std::fs::write(&f, "fn one() {}\n").unwrap();
        let idx = CodeIndex::new(&crate::product_dirs::test_dirs());
        let g1 = idx.get(d.path());
        assert!(g1.find_by_name("two").is_empty());
        std::fs::write(&f, "fn one() {}\nfn two() {}\n").unwrap();
        let g2 = idx.get(d.path());
        assert!(
            !g2.find_by_name("two").is_empty(),
            "same-second edit must rebuild (nanos/len changed)"
        );
    }

    #[test]
    fn tie_break_resolution_is_deterministic() {
        // Two same-named fns in the same dir → equal score for a same-dir caller → tie,
        // resolved deterministically to the smallest (file, line) = a_util.rs.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a_util.rs"), "pub fn dup() {}\n").unwrap();
        std::fs::write(d.path().join("z_util.rs"), "pub fn dup() {}\n").unwrap();
        std::fs::write(d.path().join("main.rs"), "fn run() { dup(); }\n").unwrap();
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let run = g.find_by_name("run").into_iter().next().unwrap();
        let target = g
            .callees(run.id)
            .and_then(|e| e.first())
            .and_then(|e| g.node(e.to))
            .map(|n| n.file.clone());
        assert!(
            target
                .as_ref()
                .map(|f| f.ends_with("a_util.rs"))
                .unwrap_or(false),
            "tie → a_util.rs, got {target:?}"
        );
        // stable across a rebuild
        let g2 = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let run2 = g2.find_by_name("run").into_iter().next().unwrap();
        let t2 = g2
            .callees(run2.id)
            .and_then(|e| e.first())
            .and_then(|e| g2.node(e.to))
            .map(|n| n.file.clone());
        assert_eq!(target, t2);
    }

    #[test]
    fn index_caches_then_rebuilds_on_change() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "fn one() {}\n").unwrap();
        let idx = CodeIndex::new(&crate::product_dirs::test_dirs());
        let g1 = idx.get(d.path());
        let g2 = idx.get(d.path());
        assert!(
            Arc::ptr_eq(&g1, &g2),
            "unchanged repo → cached graph reused"
        );
        assert!(g1.find_by_name("two").is_empty());
        // change the repo (new mtime via a new file) → rebuild
        std::fs::write(d.path().join("b.rs"), "fn two() {}\n").unwrap();
        let g3 = idx.get(d.path());
        assert!(!Arc::ptr_eq(&g1, &g3), "changed repo → rebuilt");
        assert!(
            !g3.find_by_name("two").is_empty(),
            "rebuilt graph sees new symbol"
        );
    }

    /// One edit must not cost the whole repository again: what did not change is not
    /// parsed again, and what did, or went away, is not remembered.
    #[test]
    fn only_changed_files_are_parsed_again() {
        let d = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(d.path().join(name), text).unwrap();
        write("a.rs", "fn caller() {\n    target();\n}\n");
        write("b.rs", "fn target() {}\n");
        write("gone.rs", "fn gone() {}\n");
        let idx = CodeIndex::new(&crate::product_dirs::test_dirs());
        idx.get(d.path());
        let known = |name: &str| {
            let path = super::super::canonical(d.path()).join(name);
            idx.cache.lock().unwrap().files.get(&path).cloned()
        };
        let (a, b) = (known("a.rs").unwrap(), known("b.rs").unwrap());

        write("b.rs", "fn unrelated() {}\n\nfn target() {}\n");
        std::fs::remove_file(d.path().join("gone.rs")).unwrap();
        let g = idx.get(d.path());
        assert!(Arc::ptr_eq(&a, &known("a.rs").unwrap()));
        assert!(!Arc::ptr_eq(&b, &known("b.rs").unwrap()));
        assert!(known("gone.rs").is_none() && g.find_by_name("gone").is_empty());

        // The call from the unchanged file goes to where the callee is now.
        let caller = g.find_by_name("caller")[0].id;
        let to = g.callees(caller).unwrap()[0].to;
        assert_eq!(g.node(to).unwrap().start_line, 3);
        // And the graph is the one a fresh build gives.
        let fresh = build_graph(d.path(), &crate::product_dirs::test_dirs());
        assert_eq!(g.nodes.len(), fresh.nodes.len());
        assert_eq!(fresh.callees(caller).unwrap()[0].to, to);
    }

    /// What a file calls, as `caller -> callee`.
    fn edges(name: &str, source: &str) -> Vec<String> {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(name), source).unwrap();
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let mut edges: Vec<String> = Vec::new();
        for node in g.nodes.values() {
            for edge in g.callees(node.id).into_iter().flatten() {
                edges.push(format!(
                    "{} -> {}",
                    node.name,
                    g.node(edge.to).unwrap().name
                ));
            }
        }
        edges.sort();
        edges.dedup();
        edges
    }

    /// "No callers" is an answer people act on: every way a language has of writing a
    /// function counts as a caller, and every way of calling one as a call.
    #[test]
    fn calls_are_found_however_a_function_is_written() {
        let tsx = "function load() {}\n\
                   export const useData = () => {\n  load();\n};\n\
                   export const App = () => {\n  useData();\n  return <Row />;\n};\n\
                   const Row = memo(() => {\n  load();\n  return <div><App>x</App></div>;\n});\n\
                   const plain = function () {\n  load();\n};\n\
                   class K {\n  go = () => {\n    load();\n  };\n}\n\
                   function div() {}\n\
                   export function make() {\n  return new K();\n}\n";
        let expected = [
            "App -> Row",
            "App -> useData",
            "Row -> App",
            "Row -> load",
            "go -> load",
            "make -> K",
            "plain -> load",
            "useData -> load",
        ];
        assert_eq!(edges("a.tsx", tsx), expected);
        assert_eq!(edges("a.js", tsx), expected);
        assert_eq!(
            edges(
                "A.java",
                "class A {\n  A() {\n    go();\n  }\n  void go() {\n    new B<>();\n  }\n}\nclass B<T> {}\n"
            ),
            ["A -> go", "go -> B"]
        );
        assert_eq!(
            edges(
                "a.c",
                "static int add(int a) { return a; }\nchar *name(void) { add(2); return 0; }\nint main(void) { name(); return add(1); }\n"
            ),
            ["main -> add", "main -> name", "name -> add"]
        );
        assert_eq!(
            edges(
                "a.cpp",
                "struct S {\n  void run() { this->step(); }\n  void step();\n};\nvoid S::step() { ns::id<int>(1); }\n\
                 template <class T> T id(T x) { return x; }\nint main() { S s; s.run(); }\n"
            ),
            ["main -> run", "run -> step", "step -> id"]
        );
        assert_eq!(
            edges("a.rs", "fn read<T>() {}\nfn main() { read::<u8>(); }\n"),
            ["main -> read"]
        );
    }

    /// Not every call is made in a function that has a name; the answer says where it is.
    #[test]
    fn a_call_outside_a_named_function_has_a_caller() {
        let test = "import { render } from './render';\n\
                    function Panel() {}\n\
                    describe('Panel', () => {\n  setup();\n\
                    \x20 it(\"renders\", async () => {\n    await act(() => {\n      render(<Panel />);\n    });\n  });\n\
                    \x20 it.each([1, 2])(`adds ${1}`, function () {\n    render();\n  });\n});\n\
                    function setup() {}\nfunction render() {}\n\
                    load().then(() => { setup(); });\n\
                    export default () => { setup(); };\n\
                    module.exports = () => { setup(); };\n\
                    routes({ home: () => setup() });\n\
                    class K {\n  size = setup();\n}\n\
                    setup();\n";
        let expected = [
            "(top-level code) -> setup",
            "K -> setup",
            "default export function -> setup",
            "describe('Panel') callback -> setup",
            "home function -> setup",
            "it(\"renders\") callback -> Panel",
            "it(\"renders\") callback -> render",
            "it.each([1, 2])(`adds ${1}`) callback -> render",
            "load().then() callback -> setup",
            "module.exports function -> setup",
        ];
        assert_eq!(edges("a.tsx", test), expected);
        assert_eq!(edges("a.js", test), expected);
        assert_eq!(
            edges(
                "cli.py",
                "def main(): pass\ndef make(): pass\nclass A:\n    x = make()\n\
                 if __name__ == '__main__':\n    main()\n"
            ),
            ["(top-level code) -> main", "A -> make"]
        );
        assert_eq!(
            edges(
                "a.rs",
                "fn build() -> u8 { 1 }\nstatic S: L = L::new(|| build());\n"
            ),
            ["S -> build"]
        );
    }

    /// Each is found at its own line, and a long chain does not become its name.
    #[test]
    fn an_unnamed_caller_is_shown_where_it_is() {
        let d = tempfile::tempdir().unwrap();
        let chain = "  .then((x) => x)\n".repeat(20);
        let source = format!(
            "function f() {{}}\nit('one', () => {{\n  f();\n}});\nit('one', () => {{\n  f();\n}});\n\
             start()\n{chain}  .finally(() => {{ f(); }});\nf();\nf();\n"
        );
        std::fs::write(d.path().join("a.ts"), source).unwrap();
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let callers = g.trace_callers(g.find_by_name("f")[0].id, 3);
        let mut shown: Vec<_> = callers
            .iter()
            .map(|(id, _)| g.node(*id).unwrap())
            .map(|node| (node.start_line, node.name.as_str()))
            .collect();
        shown.sort();
        assert_eq!(
            shown,
            [
                (2, "it('one') callback"),
                (5, "it('one') callback"),
                (29, "….finally() callback"),
                (30, "(top-level code)"),
                (31, "(top-level code)"),
            ]
        );
    }

    /// A Python script does not call the Rust function that happens to have the name.
    #[test]
    fn a_call_stays_in_its_language() {
        let d = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(d.path().join(name), text).unwrap();
        write("a.py", "def run():\n    helper()\n");
        write("b.rs", "fn helper() {}\n");
        write("c.ts", "export function shared() {}\n");
        write("d.jsx", "function view() { shared(); }\n");
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let callees = |name: &str| g.callees(g.find_by_name(name)[0].id).map_or(0, Vec::len);
        assert_eq!((callees("run"), callees("view")), (0, 1));
    }

    /// Nested functions, one after another: a call belongs to the innermost function
    /// that is still open where it stands.
    #[test]
    fn a_call_after_a_nested_function_belongs_to_the_outer_one() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("a.rs"),
            "fn target() {}\nfn outer() {\n    fn inner() {\n        target();\n    }\n    inner();\n    target();\n}\n",
        )
        .unwrap();
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let id = |name: &str| g.find_by_name(name)[0].id;
        let lines = |name: &str| -> Vec<usize> {
            let edges = g.callees(id(name)).unwrap();
            let to = edges.iter().filter(|e| e.to == id("target"));
            to.map(|e| e.line).collect()
        };
        assert_eq!(lines("inner"), [4]);
        assert_eq!(lines("outer"), [7]);
    }

    #[test]
    fn caller_attribution_is_per_file() {
        // Two files each define a function named `handler`, each calling a DISTINCT callee.
        // The old resolver picked the first same-named symbol as caller, so both edges hung
        // off ONE handler. Caller id must be reconstructed exactly, per file.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("a.rs"),
            "fn handler() {\n    alpha();\n}\nfn alpha() {}\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("b.rs"),
            "fn handler() {\n    beta();\n}\nfn beta() {}\n",
        )
        .unwrap();
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());

        let a_handler = g
            .find_by_name("handler")
            .into_iter()
            .find(|n| n.file.ends_with("a.rs"))
            .expect("a.rs handler");
        let b_handler = g
            .find_by_name("handler")
            .into_iter()
            .find(|n| n.file.ends_with("b.rs"))
            .expect("b.rs handler");
        let alpha = g.find_by_name("alpha").into_iter().next().expect("alpha");
        let beta = g.find_by_name("beta").into_iter().next().expect("beta");

        let a_callees = g.callees(a_handler.id).cloned().unwrap_or_default();
        let b_callees = g.callees(b_handler.id).cloned().unwrap_or_default();

        assert!(
            a_callees.iter().any(|e| e.to == alpha.id),
            "a.rs::handler → alpha"
        );
        assert!(
            !a_callees.iter().any(|e| e.to == beta.id),
            "a.rs::handler must NOT call beta"
        );
        assert!(
            b_callees.iter().any(|e| e.to == beta.id),
            "b.rs::handler → beta"
        );
        assert!(
            !b_callees.iter().any(|e| e.to == alpha.id),
            "b.rs::handler must NOT call alpha"
        );
    }

    #[test]
    fn oversize_file_limit_aborts_walk() {
        // 7 source files > cap of 4 → the walk must abort with the oversize error,
        // never return a silent partial set of the first few files, and never walk on.
        let d = tempfile::tempdir().unwrap();
        for i in 0..7 {
            std::fs::write(d.path().join(format!("f{i}.rs")), "fn f() {}\n").unwrap();
        }
        let limits = IndexLimits {
            max_files: 4,
            ..IndexLimits::default()
        };
        let r = collect_files_limited(
            d.path(),
            &limits,
            &crate::pathutil::skip_dir_for(&crate::product_dirs::test_dirs()),
        );
        assert!(
            r.is_err(),
            "oversize tree must error, not walk on: {:?}",
            r.as_ref().map(|v| v.len())
        );
        let reason = r.unwrap_err().reason;
        assert!(reason.contains("too large to index"), "{}", reason);
        assert!(reason.contains("source files"), "{}", reason);
    }

    #[test]
    fn oversize_byte_limit_aborts_walk() {
        // 40 files (far under the file cap) but ~148 KiB of source > the 128 KiB cap.
        let chunk = "fn f() { let x = 1234567890; }\n".repeat(120);
        let d = tempfile::tempdir().unwrap();
        for i in 0..40 {
            std::fs::write(d.path().join(format!("f{i}.rs")), &chunk).unwrap();
        }
        let limits = IndexLimits {
            max_total_bytes: 128 * 1024,
            ..IndexLimits::default()
        };
        let r = collect_files_limited(
            d.path(),
            &limits,
            &crate::pathutil::skip_dir_for(&crate::product_dirs::test_dirs()),
        );
        assert!(
            r.is_err(),
            "oversize tree must error on the byte cap: {:?}",
            r.as_ref().map(|v| v.len())
        );
        let reason = r.unwrap_err().reason;
        assert!(reason.contains("too large to index"), "{}", reason);
        assert!(reason.contains("MiB of source"), "{}", reason);
    }

    #[test]
    fn default_excludes_skip_temp_and_build_dirs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("main.rs"), "fn main() {}\n").unwrap();
        for sub in ["node_modules", "target", ".venv", "tmp"] {
            let dir = d.path().join(sub);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("lib.rs"), "fn dep() {}\n").unwrap();
        }
        // The Windows layout behind issue #1538, exercised cross-platform:
        // `AppData\Local\Temp` source must never be walked (AppData is name-excluded).
        let appdata_temp = d.path().join("AppData/Local/Temp");
        std::fs::create_dir_all(&appdata_temp).unwrap();
        std::fs::write(appdata_temp.join("junk.rs"), "fn j() {}\n").unwrap();

        let files = collect_files_limited(
            d.path(),
            &IndexLimits::default(),
            &crate::pathutil::skip_dir_for(&crate::product_dirs::test_dirs()),
        )
        .unwrap();
        let names: Vec<String> = files
            .iter()
            .map(|w| w.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["main.rs".to_string()],
            "only the normal source file may be walked; walked: {names:?}"
        );
    }

    /// The graph of these files, and what each call in it leads to: `caller -> file:callee`.
    fn links(files: &[(&str, &str)]) -> Vec<String> {
        let d = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = d.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let root = super::super::canonical(d.path());
        let mut links = Vec::new();
        for node in g.nodes.values() {
            for edge in g.callees(node.id).into_iter().flatten() {
                let to = g.node(edge.to).unwrap();
                let file = to.file.strip_prefix(&root).unwrap().display().to_string();
                links.push(format!(
                    "{} -> {}:{}",
                    node.name,
                    file.replace('\\', "/"),
                    to.name
                ));
            }
        }
        links.sort();
        links
    }

    #[test]
    fn a_name_alone_does_not_make_a_call() {
        // Every one of these is of the standard library, and has a namesake here.
        let types = "pub struct Slot;\nimpl Slot {\n    pub fn new() -> Self { Slot }\n    \
             pub fn clone(&self) -> Self { Slot }\n    pub fn push(&mut self) {}\n    \
             pub fn join(&self) {}\n    pub fn plain() -> Self { Slot }\n}\n";
        let calls = "use crate::slot::Slot;\nfn run(slots: Vec<Slot>, text: String) {\n    \
             let mut all = Vec::new();\n    all.push(text.clone());\n    \
             root.join(\"x\");\n    text.plain();\n    push();\n}\n";
        let files = [
            ("Cargo.toml", ""),
            ("src/slot.rs", types),
            ("src/run.rs", calls),
        ];
        assert_eq!(links(&files), Vec::<String>::new());
    }

    #[test]
    fn a_call_is_linked_by_what_is_written() {
        let types = "pub struct MemoryStore;\nimpl MemoryStore {\n    \
             pub fn new() -> Self { MemoryStore }\n    pub fn get(&self) { self.load() }\n    \
             fn load(&self) {}\n    pub fn rebuild_all(&self) {}\n}\n";
        let other = "pub struct Cache;\nimpl Cache {\n    pub fn new() -> Self { Cache }\n    \
             pub fn get(&self) {}\n    fn load(&self) {}\n}\n";
        let calls =
            "use crate::{cache::Cache, store::MemoryStore};\nfn run(x: MemoryStore) {\n    \
             let store = MemoryStore::new();\n    self.store.lock().unwrap().get();\n    \
             x.rebuild_all();\n}\n";
        let files = [
            ("Cargo.toml", ""),
            ("src/cache.rs", other),
            ("src/run.rs", calls),
            ("src/store.rs", types),
        ];
        assert_eq!(
            links(&files),
            [
                "get -> src/store.rs:load",
                "run -> src/store.rs:get",
                "run -> src/store.rs:new",
                "run -> src/store.rs:rebuild_all",
            ]
        );
    }

    #[test]
    fn a_call_into_another_package_needs_its_name() {
        let files = [
            ("crates/my-kit/Cargo.toml", ""),
            ("crates/my-kit/src/tool.rs", "pub fn open_all() {}\n"),
            ("crates/one/Cargo.toml", ""),
            (
                "crates/one/src/a.rs",
                "use my_kit::open_all;\nfn one() { open_all(); }\n",
            ),
            ("crates/two/Cargo.toml", ""),
            (
                "crates/two/src/b.rs",
                "use elsewhere::*;\nfn two() { open_all(); }\n",
            ),
        ];
        assert_eq!(links(&files), ["one -> crates/my-kit/src/tool.rs:open_all"]);
    }

    #[test]
    fn a_function_in_a_function_is_called_there() {
        let files = [
            ("Cargo.toml", ""),
            (
                "a.rs",
                "struct A;\nimpl A {\n    fn run(&self) {\n        fn step() {}\n        step();\n    }\n    \
                 fn walk(&self) {\n        fn step() {}\n        if true { step(); }\n    }\n}\n\
                 fn other() { step(); }\n",
            ),
            ("b.rs", "use crate::a::*;\nfn elsewhere() { step(); }\n"),
            (
                "a.py",
                "class A:\n    def go(self):\n        def step():\n            pass\n        step()\n",
            ),
            (
                "a.ts",
                "class A {\n  load() {\n    const step = () => {};\n    step();\n  }\n}\n",
            ),
            // Handed out, it is called from anywhere.
            ("store.ts", "export function useStore() {\n  function fill() {}\n  return { fill };\n}\n"),
            (
                "page.ts",
                "import { useStore } from './store';\nfunction page() { const store = useStore(); store.fill(); }\n",
            ),
        ];
        assert_eq!(
            links(&files),
            [
                "go -> a.py:step",
                "load -> a.ts:step",
                "page -> store.ts:fill",
                "page -> store.ts:useStore",
                "run -> a.rs:step",
                "walk -> a.rs:step",
            ]
        );
        // Each its own one.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), files[1].1).unwrap();
        let g = build_graph(d.path(), &crate::product_dirs::test_dirs());
        let lines: Vec<usize> = ["run", "walk"]
            .iter()
            .map(|name| {
                let caller = g.find_by_name(name)[0].id;
                g.node(g.callees(caller).unwrap()[0].to).unwrap().start_line
            })
            .collect();
        assert_eq!(lines, [4, 8]);
    }

    #[test]
    fn an_imported_name_is_the_one_from_there() {
        let sibling = "function format() {}\nfunction render() {}\nfunction extra() {}\n";
        let files = [
            ("package.json", ""),
            (
                "ui/page.ts",
                "import { format } from '../lib/date';\nimport { render } from 'react-dom';\n\
                 import pick from '@/lib/pick.js';\n\
                 export function page() { format(); render(); pick(); extra(); }\n",
            ),
            ("ui/other.ts", sibling),
            ("lib/date.ts", "export function format() {}\n"),
            ("lib/pick.ts", "export default function pick() {}\n"),
            ("ui/pick.ts", "function pick() {}\n"),
            // An index passes on what is in the files next to it.
            (
                "app/main.ts",
                "import { sum } from '../math';\nfunction main() { sum(); }\n",
            ),
            ("app/sum.ts", "function sum() {}\n"),
            ("math/adding.ts", "export function sum() {}\n"),
            // The name of a file is a word like any other, unless it is imported.
            (
                "app/late.ts",
                "import { sum } from '../math';\nasync function late(run: any) {\n  const queue = run();\n  \
                 const { flush } = await import('./worker');\n  flush();\n}\n",
            ),
            ("lib/queue.ts", "export function run() {}\n"),
            ("app/worker.ts", "export function flush() {}\n"),
        ];
        assert_eq!(
            links(&files),
            [
                "late -> app/worker.ts:flush",
                "main -> math/adding.ts:sum",
                "page -> lib/date.ts:format",
                "page -> lib/pick.ts:pick",
            ]
        );
        let files = [
            ("setup.py", ""),
            ("web/page.py", "from lib.date import render\nfrom ..lib.text import trim_all\nfrom numpy import array\ndef page():\n    render()\n    trim_all()\n    array()\n"),
            ("web/date.py", "def render(): pass\ndef trim_all(): pass\ndef array(): pass\n"),
            ("lib/date.py", "def render(): pass\n"),
            ("lib/text.py", "def trim_all(): pass\n"),
        ];
        assert_eq!(
            links(&files),
            ["page -> lib/date.py:render", "page -> lib/text.py:trim_all"]
        );
        let client = "pub struct Client;\nimpl Client {\n    pub fn build() {}\n}\npub fn level() {}\npub fn write() {}\n";
        let files = [
            ("Cargo.toml", ""),
            (
                "src/ui/page.rs",
                "use crate::net::{client::Client, util::level};\nuse std::fs::{self, write};\n\
                 fn page() { Client::build(); level(); write(); fs::write(); }\n",
            ),
            ("src/ui/client.rs", client),
            ("src/ui/fs.rs", "pub fn write() {}\n"),
            ("src/net/client.rs", client),
            ("src/net/util.rs", "pub fn level() {}\n"),
            // One package passes on what another has.
            ("facade/Cargo.toml", ""),
            ("facade/src/words.rs", "pub use shown::tell;\n"),
            ("shown/Cargo.toml", ""),
            ("shown/src/text.rs", "pub fn tell() {}\n"),
            (
                "src/say.rs",
                "fn say() {\n    use facade::words::tell;\n    tell();\n}\n",
            ),
            // A test names the package it belongs to.
            (
                "tests/it.rs",
                "use renamed::level;\nfn check() { level(); }\n",
            ),
        ];
        assert_eq!(
            links(&files),
            [
                "check -> src/net/client.rs:level",
                "page -> src/net/client.rs:build",
                "page -> src/net/util.rs:level",
                "say -> shown/src/text.rs:tell",
            ]
        );
    }

    #[test]
    fn what_a_file_defines_comes_before_what_it_imports() {
        let files = [
            ("Cargo.toml", ""),
            (
                "src/a.rs",
                "fn start() { git(); }\nfn git() {}\nmod later {\n    use super::tools::git;\n}\n",
            ),
            ("src/tools.rs", "pub fn git() {}\n"),
            ("package.json", ""),
            (
                "web/a.test.ts",
                "import { prepare } from './prepare';\ntest('one', () => { prepare(); });\n\
                 test('two', () => {\n  const prepare = () => {};\n  prepare();\n});\n",
            ),
            ("web/prepare.ts", "export function prepare() {}\n"),
            (
                "web/b.ts",
                "import { prepare } from './prepare';\nfunction setup() {\n  const emit = () => {};\n  \
                 return { emit };\n}\nfunction use() {\n  const { emit } = setup();\n  emit();\n}\n",
            ),
        ];
        assert_eq!(
            links(&files),
            [
                "start -> src/a.rs:git",
                "test('one') callback -> web/prepare.ts:prepare",
                "test('two') callback -> web/a.test.ts:prepare",
                "use -> web/b.ts:emit",
                "use -> web/b.ts:setup",
            ]
        );
    }

    #[test]
    fn a_call_in_a_macro_is_one_too() {
        let files = [
            ("Cargo.toml", ""),
            (
                "src/a.rs",
                "pub struct Kit;\nimpl Kit {\n    pub fn new() -> Self { Kit }\n    pub fn rows(&self) -> u8 { 1 }\n    \
                 fn check(&self) { assert!(self.rows() == 1, \"{}\", target()); }\n}\n\
                 fn target() -> u8 { 1 }\nfn any() {}\nfn name() {}\n#[cfg(any(test, unix))]\n\
                 fn run(kit: Kit) {\n    assert_eq!(vec![crate::a::target()], [kit.rows()]);\n    \
                 println!(\"{:?}\", Kit::new());\n    make!(fn name() {} name (x), name [1]);\n}\n",
            ),
        ];
        assert_eq!(
            links(&files),
            [
                "check -> src/a.rs:rows",
                "check -> src/a.rs:target",
                "run -> src/a.rs:name",
                "run -> src/a.rs:new",
                "run -> src/a.rs:rows",
                "run -> src/a.rs:target",
            ]
        );
    }

    #[test]
    fn a_call_through_a_module_is_linked() {
        let files = [
            ("Cargo.toml", ""),
            ("src/engine.rs", "mod tests;\nuse crate::util::*;\npub fn spin() {}\n"),
            (
                "src/engine/tests.rs",
                "use super::*;\nfn check() { spin(); level(); std::util::swap(); }\n",
            ),
            (
                "src/util.rs",
                "pub fn level() {}\npub fn swap() {}\nfn a() { crate::engine::spin(); inner::deep(); }\n\
                 mod inner { pub fn deep() {} }\n",
            ),
            ("c/lib/sum.c", "int sum(void) { return 1; }\n"),
            ("c/app/main.c", "#include <all.h>\nint main(void) { return sum(); }\n"),
        ];
        assert_eq!(
            links(&files),
            [
                "a -> src/engine.rs:spin",
                "a -> src/util.rs:deep",
                "check -> src/engine.rs:spin",
                "check -> src/util.rs:level",
                "main -> c/lib/sum.c:sum",
            ]
        );
    }

    #[test]
    fn a_namesake_nearby_is_not_the_one_called() {
        let files = [
            ("package.json", ""),
            ("Cargo.toml", ""),
            // `fs` is no module of this file.
            ("a.rs", "use std::fs;\nfn write() {}\nfn save() { fs::write(); }\n"),
            // One name is imported, not all there are.
            ("ui/a.ts", "import * as React from 'react';\nexport function one() { render(); }\n"),
            ("lib/b.ts", "export function render() {}\n"),
            // Named after the file, though `get` is a common name.
            ("store.py", "def get(): pass\n"),
            ("use.py", "import store\ndef two(settings):\n    store.get()\ndef no(settings):\n    settings.get()\n"),
            ("vue.js", "export default { methods: { load() { this.show(); }, show() {} } };\n"),
        ];
        assert_eq!(
            links(&files),
            ["load -> vue.js:show", "two -> store.py:get"]
        );
    }

    #[test]
    fn members_are_told_apart_in_every_language() {
        let files = [
            ("go.mod", ""),
            ("a.go", "package a\ntype Client struct{}\nfunc (c *Client) Fetch() {}\n"),
            ("b.go", "package a\nfunc Go(c Client) { c.Fetch() }\nfunc No() { Fetch() }\n"),
            ("kit.py", "class Kit:\n    def build(self):\n        self.step()\n    def step(self): pass\n"),
            ("use.py", "from kit import Kit\ndef make(k):\n    Kit().build()\ndef no():\n    build()\n"),
            ("api.ts", "export class Api { fetchAll() {} }\nexport function helper() {}\n"),
            (
                "page.ts",
                "import { Api, helper } from './api';\nconst Page = (a: Api) => { a.fetchAll(); helper(); };\n",
            ),
        ];
        assert_eq!(
            links(&files),
            [
                "Go -> a.go:Fetch",
                "Page -> api.ts:fetchAll",
                "Page -> api.ts:helper",
                "build -> kit.py:step",
                "make -> kit.py:Kit",
                "make -> kit.py:build",
            ]
        );
    }
}
