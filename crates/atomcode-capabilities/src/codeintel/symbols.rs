//! Stateless tree-sitter symbol extraction. Ported from production
//! `semantic/mod.rs::list_symbols_treesitter`, minus the parse cache and the
//! SemanticSearcher state — we parse fresh per call (single-file parsing is cheap, and
//! a neutral tool holds no shared index; the cross-file graph layer comes later).

use crate::codeintel::lang::Lang;
use std::collections::HashMap;
use std::path::Path;
use tree_sitter::{Parser, QueryCursor, StreamingIterator, Tree};

/// Per-signature display cap in a skeleton — mirrors `read_file`'s line cap so the
/// skeleton never shows MORE of a (pathologically long, minified) line than a full read.
const SIG_MAX: usize = 2000;

/// A symbol definition found in a source file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    /// The tree-sitter node kind of the definition (e.g. `function_item`, `struct_item`).
    pub kind: String,
    /// 1-based inclusive line range of the definition.
    pub start_line: usize,
    pub end_line: usize,
    /// The line of the declaration itself, below its decorators.
    pub decl_line: usize,
    /// Byte range of the definition in the source.
    pub start_byte: usize,
    pub end_byte: usize,
}

/// Parse `source` as `lang` and extract symbol definitions (functions, types, classes,
/// methods, …) via the language's tree-sitter query. `None` only if parsing or query
/// compilation fails; an empty `Vec` means a clean parse with no symbols.
pub fn extract_symbols(source: &str, lang: Lang) -> Option<Vec<Symbol>> {
    symbols_in(&parse(source, lang)?, source, lang)
}

pub(super) fn parse(source: &str, lang: Lang) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&lang.grammar()).ok()?;
    parser.parse(source, None)
}

/// The symbol definitions of an already parsed file.
pub(super) fn symbols_in(tree: &Tree, source: &str, lang: Lang) -> Option<Vec<Symbol>> {
    let query = lang.compiled_symbols_query()?;
    let def_idx = query.capture_index_for_name("definition")?;
    let name_idx = query.capture_index_for_name("name")?;

    let mut cursor = QueryCursor::new();
    let mut symbols = Vec::new();
    // Dedup by byte range — a query may match the same definition via multiple patterns.
    let mut seen: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();

    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
    loop {
        matches.advance();
        let m = match matches.get() {
            Some(m) => m,
            None => break,
        };

        let mut name = None;
        let (mut ds, mut de, mut dsr, mut der) = (0usize, 0usize, 0usize, 0usize);
        let mut kind = "";
        let mut has_def = false;
        for cap in m.captures {
            if cap.index == name_idx {
                name = Some(source[cap.node.start_byte()..cap.node.end_byte()].to_string());
            }
            if cap.index == def_idx {
                ds = cap.node.start_byte();
                de = cap.node.end_byte();
                dsr = cap.node.start_position().row;
                der = cap.node.end_position().row;
                kind = cap.node.kind();
                has_def = true;
            }
        }
        if let (Some(name), true) = (name, has_def) {
            if seen.insert((ds, de)) {
                symbols.push(Symbol {
                    name,
                    kind: kind.to_string(),
                    start_line: dsr + 1,
                    end_line: der + 1,
                    decl_line: dsr + 1,
                    start_byte: ds,
                    end_byte: de,
                });
            }
        }
    }
    Some(join_decorated(symbols))
}

/// Python: a decorated definition is found twice, with its decorators and without. That is
/// one symbol, which starts at the decorators.
fn join_decorated(mut symbols: Vec<Symbol>) -> Vec<Symbol> {
    const DECORATED: &str = "decorated_definition";
    let starts: HashMap<(usize, String), (usize, usize)> = symbols
        .iter()
        .filter(|s| s.kind == DECORATED)
        .map(|s| ((s.end_byte, s.name.clone()), (s.start_line, s.start_byte)))
        .collect();
    if !starts.is_empty() {
        symbols.retain(|s| s.kind != DECORATED);
        for s in &mut symbols {
            if let Some(start) = starts.get(&(s.end_byte, s.name.clone())) {
                (s.start_line, s.start_byte) = *start;
            }
        }
    }
    symbols
}

/// Extract the first symbol named `name` from `source`.
pub fn extract_symbol(source: &str, lang: Lang, name: &str) -> Option<Symbol> {
    extract_symbols(source, lang)?
        .into_iter()
        .find(|s| s.name == name)
}

/// Render a compact STRUCTURE skeleton of a source file: leading import lines + each
/// symbol's signature line annotated with its line range. `None` when the language is
/// unsupported or no symbols are found (the caller, e.g. `read_file`, then falls back to
/// a normal read). Lets a large file be outlined instead of dumped.
/// `display_path` is the path string the model passed to `read_file` (not the
/// resolved absolute path); it is echoed once in the header so the per-symbol
/// recovery calls stay copy-ready without the model hunting for the path.
pub fn skeleton(path: &Path, source: &str, display_path: &str) -> Option<String> {
    let lang = Lang::detect(path)?;
    let syms = extract_symbols(source, lang)?;
    if syms.is_empty() {
        return None;
    }
    let lines: Vec<&str> = source.lines().collect();
    // Name the file + the full-shape call ONCE (path repeated per symbol would bloat a
    // large skeleton past the artifact cap). Each symbol line then carries only the exact
    // `offset=…, limit=…` to slot in — so the model jumps precisely instead of guessing.
    let mut out = format!(
        "[File skeleton: {} lines, {} symbols in {display_path}. Jump to any symbol with \
         read_file(file_path=\"{display_path}\", offset, limit) using the offset/limit shown \
         on its line — do NOT guess ranges. Or read_symbol(file_path=\"{display_path}\", \
         symbol=\"<name>\").]\n",
        lines.len(),
        syms.len(),
    );
    // Leading import/use/include lines — cheap, high-value context.
    let mut shown_import = false;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if t.starts_with("use ")
            || t.starts_with("import ")
            || t.starts_with("from ")
            || t.starts_with("#include")
            || t.starts_with("package ")
            || t.starts_with("require")
        {
            out.push_str(&format!("{:>6}| {}\n", i + 1, line.trim_end()));
            shown_import = true;
        }
    }
    if shown_import {
        out.push('\n');
    }
    for s in &syms {
        let mut sig = lines
            .get(s.decl_line.saturating_sub(1))
            .map(|l| l.trim_end().to_string())
            .unwrap_or_else(|| s.name.clone());
        if sig.chars().count() > SIG_MAX {
            sig = sig.chars().take(SIG_MAX).collect::<String>() + "…";
        }
        let n = s.end_line.saturating_sub(s.start_line) + 1;
        // Values only, NOT a `read_file(...)`-shaped string: the call shape (with the
        // required file_path) is in the header once. A fake-complete per-line call would
        // tempt a weak model to copy it verbatim and hit "missing file_path".
        out.push_str(&format!(
            "{:>6}| {}  // L{}-{} → offset={}, limit={}\n",
            s.decl_line, sig, s.start_line, s.end_line, s.start_line, n
        ));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_symbols() {
        let src = "struct Foo {\n    x: i32,\n}\n\nfn bar(a: i32) -> i32 {\n    a + 1\n}\n";
        let syms = extract_symbols(src, Lang::Rust).expect("parse");
        let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Foo"), "{names:?}");
        assert!(names.contains(&"bar"), "{names:?}");
        let bar = syms.iter().find(|s| s.name == "bar").unwrap();
        assert_eq!(bar.start_line, 5);
        assert_eq!(bar.end_line, 7);
    }

    #[test]
    fn extracts_python_symbols() {
        let src = "class A:\n    def m(self):\n        pass\n\ndef top():\n    return 1\n";
        let syms = extract_symbols(src, Lang::Python).expect("parse");
        let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"A"), "{names:?}");
        assert!(names.contains(&"top"), "{names:?}");
    }

    /// Once each, from the decorators to the end, however it is written.
    #[test]
    fn a_definition_is_one_symbol() {
        let found = |src: &str, lang| -> Vec<(String, usize, usize)> {
            let found = extract_symbols(src, lang).expect("parse");
            let mut found: Vec<_> = found
                .into_iter()
                .map(|s| (s.name, s.start_line, s.end_line))
                .collect();
            found.sort();
            found
        };
        let named = |all: &[(&str, usize, usize)]| -> Vec<(String, usize, usize)> {
            all.iter().map(|s| (s.0.to_string(), s.1, s.2)).collect()
        };
        assert_eq!(
            found(
                "class A:\n    @property\n    def v(self):\n        pass\n@cache\ndef f(): pass\n",
                Lang::Python
            ),
            named(&[("A", 1, 4), ("f", 5, 6), ("v", 2, 4)])
        );
        let ts = "export function f() {}\nexport default class C {}\nexport const a = () => 1;\n\
                  const g = function () {};\nexport const M = memo(() => 1);\n\
                  abstract class B { go = () => 1; }\nconst n = 1;\n";
        let all = [
            ("B", 6, 6),
            ("C", 2, 2),
            ("M", 5, 5),
            ("a", 3, 3),
            ("f", 1, 1),
            ("g", 4, 4),
            ("go", 6, 6),
        ];
        assert_eq!(found(ts, Lang::TypeScript), named(&all));
        assert_eq!(found(ts, Lang::Tsx), named(&all));
        assert_eq!(
            found(&ts.replace("abstract ", ""), Lang::JavaScript),
            named(&all)
        );
        assert_eq!(
            found(
                "char *a(void) {}\nint **b(void) {}\nint c(void) {}\n",
                Lang::C
            ),
            named(&[("a", 1, 1), ("b", 2, 2), ("c", 3, 3)])
        );
        assert_eq!(
            found(
                "struct S { void in() {} };\nvoid S::out() {}\nint &r() {}\nS *p() {}\n",
                Lang::Cpp
            ),
            named(&[
                ("S", 1, 1),
                ("S::out", 2, 2),
                ("in", 1, 1),
                ("p", 4, 4),
                ("r", 3, 3)
            ])
        );
    }

    /// The line shown is the one with the name, the range includes the decorators.
    #[test]
    fn a_skeleton_shows_the_declaration_not_its_decorator() {
        let src = "@app.route('/')\ndef index():\n    pass\n";
        let sk = skeleton(std::path::Path::new("a.py"), src, "a.py").expect("skeleton");
        assert!(
            sk.contains("     2| def index():  // L1-3 → offset=1, limit=3"),
            "{sk}"
        );
    }

    #[test]
    fn extract_symbol_finds_by_name() {
        let src = "fn alpha() {}\nfn beta() {}\n";
        let s = extract_symbol(src, Lang::Rust, "beta").expect("found");
        assert_eq!(s.name, "beta");
        assert_eq!(s.start_line, 2);
        assert!(extract_symbol(src, Lang::Rust, "missing").is_none());
    }

    #[test]
    fn empty_source_is_some_empty() {
        let syms = extract_symbols("", Lang::Rust).expect("parse");
        assert!(syms.is_empty());
    }

    #[test]
    fn skeleton_truncates_pathological_signature() {
        let long = "x".repeat(5000);
        let src = format!("fn f(/* {long} */) {{}}\n");
        let sk = skeleton(std::path::Path::new("a.rs"), &src, "a.rs").expect("skeleton");
        assert!(sk.contains("File skeleton"), "{}", &sk[..sk.len().min(120)]);
        assert!(sk.contains('…'), "long signature must be truncated");
        assert!(
            !sk.contains(&"x".repeat(2100)),
            "must not show the full 5000-char line"
        );
    }

    #[test]
    fn skeleton_none_for_symbolless_source() {
        // pure comments → no symbols → None (caller falls back to a normal read)
        assert!(skeleton(
            std::path::Path::new("a.rs"),
            "// just\n// comments\n",
            "a.rs"
        )
        .is_none());
        // unsupported language → None
        assert!(skeleton(
            std::path::Path::new("a.unknownext"),
            "anything",
            "a.unknownext"
        )
        .is_none());
    }

    #[test]
    fn skeleton_emits_copy_ready_recovery_call_per_symbol() {
        // Regression for "skeleton makes the model guess ranges": each symbol line must
        // carry an exact, copy-ready read_file(offset,limit), and the header must name the
        // file (path once, to stay compact) so the model doesn't hunt for it.
        let src = "struct Foo {\n    x: i32,\n}\n\nfn bar(a: i32) -> i32 {\n    a + 1\n}\n";
        let sk = skeleton(std::path::Path::new("a.rs"), src, "src/a.rs").expect("skeleton");
        // Header names the file + the full-shape call once.
        assert!(sk.contains("src/a.rs"), "header must name the file: {sk}");
        assert!(
            sk.contains("read_file"),
            "header must show the recovery call: {sk}"
        );
        // `bar` spans L5-7 → offset=5, limit=3 (7-5+1). Exact, not a guess.
        assert!(
            sk.contains("offset=5, limit=3"),
            "missing exact per-symbol recovery values: {sk}"
        );
    }

    #[test]
    fn extracts_symbols_for_every_language() {
        use Lang::*;
        // (lang, sample source, symbol names that MUST be found)
        let cases: &[(Lang, &str, &[&str])] = &[
            (Rust, "struct S;\nfn f() {}\n", &["S", "f"]),
            (
                Python,
                "class A:\n    def m(self):\n        pass\n\ndef g():\n    pass\n",
                &["A", "g"],
            ),
            (JavaScript, "function fn() {}\nclass C {}\n", &["fn", "C"]),
            (
                TypeScript,
                "function fn(): void {}\ninterface I {}\nclass C {}\n",
                &["fn", "I", "C"],
            ),
            (Tsx, "function App() { return null; }\n", &["App"]),
            (Go, "package p\nfunc F() {}\ntype T struct{}\n", &["F", "T"]),
            (Java, "class C {\n  void m() {}\n}\n", &["C", "m"]),
            (
                C,
                "struct S { int x; };\nint f(void) { return 0; }\n",
                &["S", "f"],
            ),
            (
                Cpp,
                "namespace N {}\nclass C {};\nvoid f() {}\n",
                &["N", "C", "f"],
            ),
            (CSharp, "class C {\n  void M() {}\n}\n", &["C", "M"]),
            (Php, "<?php\nfunction f() {}\nclass C {}\n", &["f", "C"]),
            (
                // Real-world Kotlin shapes: interface, class + method + property,
                // companion object + its member, enum class, top-level fun. (A
                // top-level named `object Foo` is a known tree-sitter-kotlin-sg
                // mis-parse — its members index but its own name doesn't; companion
                // objects parse cleanly, so the object case is covered via Factory.)
                Kotlin,
                "package a\n\
                 interface Repo { fun find(): String }\n\
                 class LoginRiskGate(val repo: Repo) {\n\
                 \x20   val threshold = 3\n\
                 \x20   fun evaluate(): Boolean = true\n\
                 \x20   companion object Factory { fun boot() {} }\n\
                 }\n\
                 enum class Kind { A, B }\n\
                 fun topLevel() {}\n",
                &[
                    "Repo",
                    "LoginRiskGate",
                    "evaluate",
                    "Factory",
                    "boot",
                    "Kind",
                    "topLevel",
                ],
            ),
        ];
        for (lang, src, expected) in cases {
            let syms = extract_symbols(src, *lang).unwrap_or_default();
            let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
            for e in *expected {
                assert!(
                    names.contains(e),
                    "{lang:?}: expected symbol {e:?}, got {names:?}"
                );
            }
        }
        // HTML "symbols" are element-ish; just assert the query runs without error.
        assert!(extract_symbols("<div id=\"app\"></div>\n", Lang::Html).is_some());
    }

    #[test]
    fn kotlin_generics_and_extensions_capture_exactly_one_name() {
        let names = |src: &str| -> Vec<String> {
            extract_symbols(src, Lang::Kotlin)
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.name)
                .collect()
        };
        // Extension function: the receiver `String` must NOT become a symbol.
        let ext = names("fun String.trimx(): String = this\n");
        assert!(ext.contains(&"trimx".to_string()), "{ext:?}");
        assert!(
            !ext.contains(&"String".to_string()),
            "extension receiver leaked as a symbol: {ext:?}"
        );
        // Generic class with a constraint: only `Box`, not the type param/constraint.
        let gen = names("class Box<T : Comparable<T>>(val v: T)\n");
        assert!(gen.contains(&"Box".to_string()), "{gen:?}");
        assert!(
            !gen.contains(&"T".to_string()) && !gen.contains(&"Comparable".to_string()),
            "generic param/constraint leaked as a symbol: {gen:?}"
        );
    }

    #[test]
    fn kotlin_class_supertype_is_not_over_captured() {
        // `class Sub : Base()` — only the class NAME (Sub) is a direct
        // type_identifier child; the supertype `Base` lives in a delegation
        // specifier deeper down, so it must NOT be captured as a second symbol
        // for `Sub`. Base appears exactly once (its own declaration).
        let src = "open class Base\nclass Sub : Base() {\n    fun run() {}\n}\n";
        let names: Vec<String> = extract_symbols(src, Lang::Kotlin)
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(names.contains(&"Sub".to_string()), "{names:?}");
        assert!(names.contains(&"run".to_string()), "{names:?}");
        assert_eq!(
            names.iter().filter(|n| *n == "Base").count(),
            1,
            "supertype Base must not be double-captured: {names:?}"
        );
    }

    #[test]
    fn byte_slicing_is_utf8_safe_with_multibyte_names() {
        // tree-sitter byte offsets align to token (char) boundaries, so name slicing
        // must not panic on multibyte identifiers / bodies.
        let src = "// 注释\nfn 计算(参数: i32) -> i32 {\n    参数 + 1\n}\n";
        let syms = extract_symbols(src, Lang::Rust).expect("parse");
        assert!(
            syms.iter().any(|s| s.name == "计算"),
            "{:?}",
            syms.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
    }
}
