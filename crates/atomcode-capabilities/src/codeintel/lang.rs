//! Language detection + tree-sitter grammar/query mapping. Ported from production
//! `semantic/language.rs` — the SYMBOL-extraction subset only. (The calls-query and
//! Vue/Svelte dual-parse belong to the later graph layer and are intentionally omitted.)

use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::{Language, Query};

/// A source language with a tree-sitter grammar + symbol query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Go,
    Java,
    C,
    Cpp,
    CSharp,
    Html,
    Php,
    Kotlin,
}

/// How many languages there are; `Kotlin` is the last one.
const LANGS: usize = Lang::Kotlin as usize + 1;

/// One compiled query per language, `None` for one that has none or does not compile.
type Compiled = [OnceLock<Option<Query>>; LANGS];

static SYMBOL_QUERIES: Compiled = [const { OnceLock::new() }; LANGS];
static CALL_QUERIES: Compiled = [const { OnceLock::new() }; LANGS];
static CALLBACK_QUERIES: Compiled = [const { OnceLock::new() }; LANGS];

impl Lang {
    /// [`symbols_query`](Self::symbols_query), compiled once: compiling it takes longer
    /// than parsing most files.
    pub(super) fn compiled_symbols_query(self) -> Option<&'static Query> {
        SYMBOL_QUERIES[self as usize]
            .get_or_init(|| Query::new(&self.grammar(), self.symbols_query()).ok())
            .as_ref()
    }

    /// [`calls_query`](Self::calls_query), compiled once.
    pub(super) fn compiled_calls_query(self) -> Option<&'static Query> {
        CALL_QUERIES[self as usize]
            .get_or_init(|| Query::new(&self.grammar(), self.calls_query()?).ok())
            .as_ref()
    }

    /// The query for functions that have no name but something that tells which one it is
    /// (`@function`, with `@call` or `@name`), compiled once. `None` for a language where
    /// they are not looked for.
    pub(super) fn compiled_callbacks_query(self) -> Option<&'static Query> {
        CALLBACK_QUERIES[self as usize]
            .get_or_init(|| match self {
                Lang::JavaScript | Lang::TypeScript | Lang::Tsx => {
                    let query = include_str!("queries/javascript_callbacks.scm");
                    Query::new(&self.grammar(), query).ok()
                }
                _ => None,
            })
            .as_ref()
    }

    /// The tree-sitter grammar for this language.
    pub fn grammar(&self) -> Language {
        match self {
            Lang::Rust => atomcode_grammars::RUST.into(),
            Lang::Python => atomcode_grammars::PYTHON.into(),
            Lang::JavaScript => atomcode_grammars::JAVASCRIPT.into(),
            Lang::TypeScript => atomcode_grammars::TYPESCRIPT.into(),
            Lang::Tsx => atomcode_grammars::TSX.into(),
            Lang::Go => atomcode_grammars::GO.into(),
            Lang::Java => atomcode_grammars::JAVA.into(),
            Lang::C => atomcode_grammars::C.into(),
            Lang::Cpp => atomcode_grammars::CPP.into(),
            Lang::CSharp => atomcode_grammars::C_SHARP.into(),
            Lang::Html => tree_sitter_html::LANGUAGE.into(),
            Lang::Php => atomcode_grammars::PHP.into(),
            Lang::Kotlin => atomcode_grammars::KOTLIN.into(),
        }
    }

    /// The tree-sitter query that captures symbol definitions (`@name` + `@definition`).
    pub fn symbols_query(&self) -> &'static str {
        match self {
            Lang::Rust => include_str!("queries/rust.scm"),
            Lang::Python => include_str!("queries/python.scm"),
            Lang::JavaScript => include_str!("queries/javascript.scm"),
            // TSX = typed JSX → the TS symbol query matches the TSX grammar's node types
            // (the JS query does NOT compile against the TSX grammar).
            Lang::TypeScript | Lang::Tsx => include_str!("queries/typescript.scm"),
            Lang::Go => include_str!("queries/go.scm"),
            Lang::Java => include_str!("queries/java.scm"),
            Lang::C => include_str!("queries/c.scm"),
            Lang::Cpp => include_str!("queries/cpp.scm"),
            Lang::CSharp => include_str!("queries/csharp.scm"),
            Lang::Html => include_str!("queries/html.scm"),
            Lang::Php => include_str!("queries/php.scm"),
            Lang::Kotlin => include_str!("queries/kotlin.scm"),
        }
    }

    /// The tree-sitter query that captures call expressions (`@callee`). `None` for
    /// languages without a calls query (no call edges built for them).
    pub fn calls_query(&self) -> Option<&'static str> {
        Some(match self {
            Lang::Rust => include_str!("queries/rust_calls.scm"),
            Lang::Python => include_str!("queries/python_calls.scm"),
            Lang::TypeScript => include_str!("queries/javascript_calls.scm"),
            // The other two have JSX, which the TypeScript grammar does not know.
            Lang::JavaScript | Lang::Tsx => concat!(
                include_str!("queries/javascript_calls.scm"),
                include_str!("queries/jsx_calls.scm")
            ),
            Lang::C => include_str!("queries/c_calls.scm"),
            Lang::Cpp => include_str!("queries/cpp_calls.scm"),
            Lang::Java => include_str!("queries/java_calls.scm"),
            Lang::Go => include_str!("queries/go_calls.scm"),
            Lang::Kotlin => include_str!("queries/kotlin_calls.scm"),
            _ => return None,
        })
    }

    /// Whether code of the two is written to call each other by name.
    pub(super) fn links_with(self, other: Lang) -> bool {
        let family = |lang| match lang {
            Lang::Cpp => Lang::C,
            Lang::TypeScript | Lang::Tsx => Lang::JavaScript,
            Lang::Kotlin => Lang::Java,
            lang => lang,
        };
        family(self) == family(other)
    }

    /// Whether this language is walked into the cross-file code graph (`build_graph`).
    /// Matches the production indexed-extension set (code languages; HTML/C# excluded).
    pub fn is_indexed(&self) -> bool {
        matches!(
            self,
            Lang::Rust
                | Lang::Python
                | Lang::JavaScript
                | Lang::TypeScript
                | Lang::Tsx
                | Lang::Go
                | Lang::Java
                | Lang::C
                | Lang::Cpp
                | Lang::Kotlin
        )
    }

    /// Detect the language from a file path's extension. `None` = unsupported.
    pub fn detect(path: &Path) -> Option<Lang> {
        let ext = path.extension()?.to_str()?;
        Some(match ext {
            "rs" => Lang::Rust,
            "py" | "pyi" => Lang::Python,
            "js" | "mjs" | "cjs" => Lang::JavaScript,
            "ts" | "mts" => Lang::TypeScript,
            "tsx" | "jsx" => Lang::Tsx,
            "go" => Lang::Go,
            "java" => Lang::Java,
            "c" | "h" => Lang::C,
            "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => Lang::Cpp,
            "cs" => Lang::CSharp,
            "html" | "htm" => Lang::Html,
            "php" => Lang::Php,
            "kt" | "kts" => Lang::Kotlin,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn detect_by_extension() {
        assert_eq!(Lang::detect(Path::new("a.rs")), Some(Lang::Rust));
        assert_eq!(Lang::detect(Path::new("x/y/z.py")), Some(Lang::Python));
        assert_eq!(Lang::detect(Path::new("a.tsx")), Some(Lang::Tsx));
        assert_eq!(Lang::detect(Path::new("a.hpp")), Some(Lang::Cpp));
        assert_eq!(Lang::detect(Path::new("Main.kt")), Some(Lang::Kotlin));
        assert_eq!(
            Lang::detect(Path::new("build.gradle.kts")),
            Some(Lang::Kotlin)
        );
        assert_eq!(Lang::detect(Path::new("a.unknownext")), None);
        assert_eq!(Lang::detect(Path::new("noext")), None);
    }

    #[test]
    fn every_lang_has_a_compilable_query() {
        let mut failures = Vec::new();
        for lang in [
            Lang::Rust,
            Lang::Python,
            Lang::JavaScript,
            Lang::TypeScript,
            Lang::Tsx,
            Lang::Go,
            Lang::Java,
            Lang::C,
            Lang::Cpp,
            Lang::CSharp,
            Lang::Html,
            Lang::Php,
            Lang::Kotlin,
        ] {
            match tree_sitter::Query::new(&lang.grammar(), lang.symbols_query()) {
                Ok(q) => {
                    if q.capture_index_for_name("name").is_none()
                        || q.capture_index_for_name("definition").is_none()
                    {
                        failures.push(format!("{lang:?}: missing @name/@definition"));
                    }
                }
                Err(e) => failures.push(format!("{lang:?}: {e:?}")),
            }
        }
        assert!(
            failures.is_empty(),
            "query compile failures:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn the_callbacks_query_compiles() {
        for lang in [Lang::JavaScript, Lang::TypeScript, Lang::Tsx] {
            assert!(lang.compiled_callbacks_query().is_some(), "{lang:?}");
        }
    }

    #[test]
    fn every_calls_query_compiles_with_callee_capture() {
        let mut failures = Vec::new();
        for lang in [
            Lang::Rust,
            Lang::Python,
            Lang::JavaScript,
            Lang::TypeScript,
            Lang::Tsx,
            Lang::Go,
            Lang::Java,
            Lang::C,
            Lang::Cpp,
            Lang::Kotlin,
        ] {
            let Some(q_src) = lang.calls_query() else {
                failures.push(format!("{lang:?}: expected a calls query"));
                continue;
            };
            match tree_sitter::Query::new(&lang.grammar(), q_src) {
                Ok(q) if q.capture_index_for_name("callee").is_some() => {}
                Ok(_) => failures.push(format!("{lang:?}: calls query missing @callee")),
                Err(e) => failures.push(format!("{lang:?}: {e:?}")),
            }
        }
        assert!(
            failures.is_empty(),
            "calls query failures:\n{}",
            failures.join("\n")
        );
    }
}
