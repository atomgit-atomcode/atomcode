//! Which definition a call means. There is no type inference here, so a call is linked only
//! when something speaks for it: how it is written, or that its file mentions the type,
//! file or directory the definition is in. By the name alone every `.clone()` and
//! `Vec::new()` led to some function of the project.

use super::graph::{CodeGraph, SymbolId, SymbolKind, SymbolNode};
use super::lang::Lang;
use super::symbols::Symbol;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use tree_sitter::{Node, Tree};

/// How the callee is written.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Via {
    /// `run()`.
    Name,
    /// `Client::run()`, with the last part of the path.
    Path(String),
    /// `self.run()` and `Self::run()`, with the type it is written in.
    Own(Option<String>),
    /// `client.run()`, with the name of what it is called on. Its type is not known.
    Member(String),
}

impl Via {
    /// `on` and `path` are the text of what is written before the callee, `owner` the type
    /// the call is written in.
    pub(super) fn of(on: Option<&str>, path: Option<&str>, owner: Option<&str>) -> Via {
        let own = || Via::Own(owner.map(str::to_string));
        if let Some(path) = path {
            let of_std = |std: &&str| path.starts_with(std);
            if ["std::", "core::", "alloc::"].iter().any(of_std) {
                return Via::Path("std".to_string());
            }
            return match bare(last_part(path)) {
                "Self" => own(),
                "" | "self" | "super" | "crate" => Via::Name,
                last => Via::Path(last.to_string()),
            };
        }
        match on {
            None => Via::Name,
            Some("self" | "this" | "cls" | "super" | "super()") => own(),
            Some(on) => Via::Member(called_on(on).to_lowercase()),
        }
    }
}

/// The name that tells most of an expression: `store` of `self.store`, `store()` and
/// `store.lock().unwrap()`, nothing of `a + b`.
fn called_on(expression: &str) -> &str {
    // The end of it tells; a chain in a bundled script can be as long as the file.
    let from = expression.len().saturating_sub(2000);
    let from = (from..).find(|at| expression.is_char_boundary(*at));
    let mut rest = &expression[from.unwrap_or(0)..];
    loop {
        rest = rest.trim_end_matches(['?', '!']).trim_end();
        if rest.ends_with([')', ']']) {
            let mut depth = 0;
            let open = rest.char_indices().rev().find(|(_, c)| {
                depth += match c {
                    ')' | ']' => 1,
                    '(' | '[' => -1,
                    _ => 0,
                };
                depth == 0
            });
            let Some((open, _)) = open else { return "" };
            rest = &rest[..open];
            continue;
        }
        let start = rest
            .rfind(|c: char| !c.is_alphanumeric() && c != '_')
            .map_or(0, |at| {
                at + rest[at..].chars().next().map_or(1, char::len_utf8)
            });
        let word = &rest[start..];
        let before = rest[..start].trim_end().trim_end_matches(['.', '?']);
        if [
            "unwrap",
            "expect",
            "await",
            "lock",
            "read",
            "write",
            "borrow",
            "borrow_mut",
            "as_ref",
            "as_mut",
            "clone",
            "unwrap_or_else",
        ]
        .contains(&word)
            && before.len() < rest[..start].trim_end().len()
        {
            rest = before;
            continue;
        }
        return word;
    }
}

/// Methods that the standard library's types have. On a value of a type that is not known
/// they are most likely one of those.
const COMMON: &[&str] = &[
    "add",
    "all",
    "any",
    "append",
    "apply",
    "as_bytes",
    "as_mut",
    "as_path",
    "as_ref",
    "as_str",
    "borrow",
    "bytes",
    "call",
    "chars",
    "clear",
    "clone",
    "close",
    "cmp",
    "collect",
    "concat",
    "contains",
    "contains_key",
    "copy",
    "count",
    "default",
    "drain",
    "drop",
    "elapsed",
    "end",
    "ends_with",
    "entries",
    "entry",
    "eq",
    "equals",
    "exec",
    "exists",
    "exit",
    "expect",
    "extend",
    "filter",
    "find",
    "first",
    "flush",
    "fmt",
    "forEach",
    "format",
    "from",
    "get",
    "get_mut",
    "has",
    "hash",
    "index",
    "indexOf",
    "insert",
    "into",
    "is_dir",
    "is_empty",
    "is_file",
    "is_some",
    "isEmpty",
    "items",
    "iter",
    "iter_mut",
    "join",
    "keys",
    "kill",
    "last",
    "len",
    "length",
    "lines",
    "lock",
    "map",
    "match",
    "matches",
    "max",
    "min",
    "next",
    "notify",
    "open",
    "parent",
    "parse",
    "path",
    "poll",
    "pop",
    "position",
    "print",
    "push",
    "push_str",
    "put",
    "read",
    "recv",
    "remove",
    "replace",
    "retain",
    "reverse",
    "seek",
    "send",
    "set",
    "size",
    "slice",
    "sort",
    "spawn",
    "split",
    "splice",
    "starts_with",
    "sum",
    "swap",
    "take",
    "test",
    "then",
    "toString",
    "to_string",
    "to_vec",
    "trim",
    "truncate",
    "try_from",
    "unwrap",
    "update",
    "value",
    "values",
    "wait",
    "with",
    "write",
    "zip",
];

/// `a::b::C<T>` to `C<T>`.
fn last_part(path: &str) -> &str {
    let plain = path.find('<').unwrap_or(path.len());
    path[..plain].rfind("::").map_or(path, |at| &path[at + 2..])
}

/// A type without what it is generic over.
pub(super) fn bare(name: &str) -> &str {
    let name = name.trim_start_matches(['&', '*']);
    name.split(['<', '[']).next().unwrap_or(name).trim()
}

pub(super) fn is_type(kind: &SymbolKind) -> bool {
    match kind {
        SymbolKind::Struct
        | SymbolKind::Class
        | SymbolKind::Trait
        | SymbolKind::Interface
        | SymbolKind::Enum => true,
        SymbolKind::Other(kind) => kind == "impl",
        _ => false,
    }
}

/// The type that a symbol is a member of.
pub(super) struct Owner {
    pub(super) name: String,
    /// Whether it is called on a value: `new` is not.
    on_value: bool,
}

/// The owners of a file's symbols. `raw` are the symbols as they were found, `nodes` the
/// same as they are in the graph.
pub(super) fn owners(
    raw: &[Symbol],
    nodes: &[SymbolNode],
    source: &str,
    lang: Lang,
) -> Vec<Option<Owner>> {
    let types: Vec<usize> = (0..raw.len())
        .filter(|i| is_type(&nodes[*i].kind))
        .collect();
    let owner = |i: usize| {
        let s = &raw[i];
        let text = &source[s.start_byte..s.end_byte];
        if let Some((owner, _)) = s.name.rsplit_once("::") {
            return Some(bare(last_part(owner)));
        }
        if lang == Lang::Go && s.kind == "method_declaration" {
            // `func (c *Client[T]) Run()`
            let receiver = text.split(['[', ')']).next()?;
            return receiver
                .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                .next();
        }
        types
            .iter()
            .filter(|t| **t != i)
            .map(|t| &raw[*t])
            .filter(|t| t.start_byte <= s.start_byte && s.end_byte <= t.end_byte)
            .max_by_key(|t| t.start_byte)
            .map(|t| bare(&t.name))
    };
    let on_value = |i: usize| {
        let text = &source[raw[i].start_byte..raw[i].end_byte];
        lang != Lang::Rust
            || text[..text.find(['{', ';']).unwrap_or(text.len())]
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| word == "self")
    };
    (0..raw.len())
        .map(|i| {
            Some(Owner {
                name: owner(i)?.to_string(),
                on_value: on_value(i),
            })
        })
        .collect()
}

/// The text of a file's `use` and `import` statements.
/// And the names of the modules written in it.
fn imports(tree: &Tree, source: &str) -> (String, String) {
    type Ranges = Vec<std::ops::Range<usize>>;
    fn collect(node: Node, depth: usize, found: &mut Ranges, modules: &mut Ranges) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "use_declaration"
                | "import_statement"
                | "import_from_statement"
                | "import_declaration"
                | "import_header"
                | "import_list" => found.push(child.byte_range()),
                "mod_item" | "declaration_list" if depth < 4 => {
                    if let Some(name) = child.child_by_field_name("name") {
                        modules.push(name.byte_range());
                    }
                    collect(child, depth + 1, found, modules)
                }
                _ => {}
            }
        }
    }
    let (mut found, mut modules) = (Vec::new(), Vec::new());
    collect(tree.root_node(), 0, &mut found, &mut modules);
    let text = |ranges: Ranges| {
        let text: Vec<&str> = ranges.into_iter().map(|range| &source[range]).collect();
        text.join("\n")
    };
    (text(found), text(modules))
}

fn is_script(lang: Lang) -> bool {
    matches!(lang, Lang::JavaScript | Lang::TypeScript | Lang::Tsx)
}

impl Said {
    pub(super) fn of(tree: &Tree, source: &str, lang: Lang) -> Self {
        let (imports, modules) = imports(tree, source);
        Self {
            words: Words::of(source),
            imports: Words::of(&imports),
            // `import * as React` is one name.
            imports_all: !is_script(lang) && imports.contains('*'),
            modules: Words::of(&modules),
        }
    }
}

/// The words of a file, as sorted hashes: enough to ask whether it mentions a name.
#[derive(Default)]
pub(super) struct Words(Vec<u32>);

fn hash(word: &str) -> u32 {
    let mut hasher = DefaultHasher::new();
    word.hash(&mut hasher);
    hasher.finish() as u32
}

impl Words {
    pub(super) fn of(source: &str) -> Self {
        let mut words: Vec<u32> = source
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|word| !word.is_empty())
            .map(hash)
            .collect();
        words.sort_unstable();
        words.dedup();
        words.shrink_to_fit();
        Self(words)
    }

    fn have(&self, word: u32) -> bool {
        self.0.binary_search(&word).is_ok()
    }
}

/// Names of files and directories that say nothing about what is in them.
const NO_NAMES: [&str; 12] = [
    "src", "lib", "mod", "index", "main", "crates", "packages", "include", "__init__", "java",
    "kotlin", "init",
];

/// A file or directory as code names it: `my-lib` is `my_lib` in Rust and `my`, `lib` to
/// whoever splits an import path into words.
struct Part {
    name: String,
    whole: u32,
    pieces: Vec<u32>,
}

/// Where a file is.
struct Place {
    lang: Lang,
    dir: PathBuf,
    /// The directory of the package it belongs to: the nearest one with a manifest.
    package: PathBuf,
    /// From the root down to the file, without its extension.
    parts: Vec<Part>,
}

impl Place {
    fn of(file: &Path, root: &Path, packages: &mut HashMap<PathBuf, PathBuf>) -> Option<Self> {
        let dir = file.parent()?.to_path_buf();
        let package = package_of(&dir, root, packages);
        let inside = file.strip_prefix(root).unwrap_or(file).with_extension("");
        let parts = inside.components().map(|part| {
            let name = part.as_os_str().to_string_lossy().replace(['-', '.'], "_");
            Part {
                whole: hash(&name),
                pieces: name
                    .split('_')
                    .filter(|p| !p.is_empty())
                    .map(hash)
                    .collect(),
                name,
            }
        });
        Some(Self {
            lang: Lang::detect(file)?,
            parts: parts.collect(),
            dir,
            package,
        })
    }

    /// How many directories the two have in common from the root down.
    fn shared(&self, other: &Self) -> usize {
        let pairs = self.parts.iter().zip(&other.parts);
        pairs.take_while(|(a, b)| a.whole == b.whole).count()
    }
}

fn package_of(dir: &Path, root: &Path, known: &mut HashMap<PathBuf, PathBuf>) -> PathBuf {
    const MANIFESTS: [&str; 8] = [
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "setup.py",
        "go.mod",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
    ];
    if let Some(package) = known.get(dir) {
        return package.clone();
    }
    let package = match dir.parent() {
        Some(above) if dir != root && !MANIFESTS.iter().any(|name| dir.join(name).is_file()) => {
            package_of(above, root, known)
        }
        _ => dir.to_path_buf(),
    };
    known.insert(dir.to_path_buf(), package.clone());
    package
}

struct Candidate<'a> {
    node: &'a SymbolNode,
    owner: Option<(&'a Owner, u32)>,
    place: usize,
}

/// What a file says about the names in it.
pub(super) struct Said {
    words: Words,
    imports: Words,
    /// `use super::*`: names come from where it does not say.
    imports_all: bool,
    /// `mod tests { … }`.
    modules: Words,
}

/// All definitions by name, to find the one a call means.
pub(super) struct Resolver<'a> {
    by_name: HashMap<&'a str, Vec<Candidate<'a>>>,
    places: Vec<Option<Place>>,
}

impl<'a> Resolver<'a> {
    /// `files` are the path, the symbols and their owners of every file.
    pub(super) fn new(
        root: &Path,
        files: impl Iterator<Item = (&'a Path, &'a [SymbolNode], &'a [Option<Owner>])>,
    ) -> Self {
        let mut by_name: HashMap<&str, Vec<Candidate>> = HashMap::new();
        let mut places = Vec::new();
        let mut packages = HashMap::new();
        for (path, nodes, owners) in files {
            for (node, owner) in nodes.iter().zip(owners) {
                by_name.entry(&node.name).or_default().push(Candidate {
                    node,
                    owner: owner.as_ref().map(|owner| (owner, hash(&owner.name))),
                    place: places.len(),
                });
            }
            places.push(Place::of(path, root, &mut packages));
        }
        Self { by_name, places }
    }

    /// The definition that a call of `name` in the file numbered `from` means; `None` when
    /// nothing speaks for any. Of several, the one that is best attested and then closest;
    /// a tie goes to the first by file and line, to give the same graph every time.
    pub(super) fn resolve(
        &self,
        name: &str,
        via: &Via,
        from: usize,
        said: &Said,
    ) -> Option<SymbolId> {
        let here = self.places[from].as_ref()?;
        let words = &said.words;
        let imported = said.imports.have(hash(name));
        let common = COMMON.contains(&name);
        // A C function can be called from any file it is linked with.
        let by_linking = matches!(here.lang, Lang::C | Lang::Cpp);
        // `run()` can be a method of the class it is written in.
        let bare_methods = matches!(here.lang, Lang::Java | Lang::Kotlin | Lang::Cpp);
        let mut best: Option<(_, &SymbolNode)> = None;
        for candidate in self.by_name.get(name)? {
            let Some(place) = &self.places[candidate.place] else {
                continue;
            };
            // The same name in another language is another thing.
            if !here.lang.links_with(place.lang) {
                continue;
            }
            let same_file = candidate.place == from;
            let shared = here.shared(place);
            let mentioned = place.parts[shared.min(place.parts.len())..]
                .iter()
                .any(|part| {
                    !NO_NAMES.contains(&part.name.as_str())
                        && (words.have(part.whole)
                            || part.pieces.len() > 1 && part.pieces.iter().all(|p| words.have(*p)))
                });
            let same_package = here.package == place.package;
            let near = same_file
                || here.dir == place.dir
                // `super::run()`: `a/b.rs` is what `a/b/c.rs` is in, and so is `a/mod.rs`.
                || shared == place.parts.len()
                || here.dir.starts_with(&place.dir)
                    && place.parts.last().is_some_and(|file| NO_NAMES.contains(&file.name.as_str()))
                || same_package && (said.imports_all || by_linking);
            let attested = same_package || mentioned;
            let owned = |(owner, word): (&Owner, u32)| {
                same_file || attested && words.have(word) && !owner.name.is_empty()
            };
            // The type is named after what this is called on.
            let mut same_type = false;
            let fits = match (via, candidate.owner) {
                (Via::Path(path), Some((owner, _))) => *path == owner.name && attested,
                (Via::Path(path), None) => {
                    // A module, which may be written in the file itself. In C++ it is a
                    // namespace.
                    let named = |part: &Part| {
                        let before = part.name.strip_suffix(path.as_str());
                        before.is_some_and(|before| before.is_empty() || before.ends_with('_'))
                    };
                    let written_here = same_file && said.modules.have(hash(path));
                    path != "std"
                        && (written_here || by_linking && near || place.parts.iter().any(named))
                }
                (Via::Own(own), Some(of)) => {
                    same_type = own.as_ref() == Some(&of.0.name);
                    same_type && attested || owned(of)
                }
                // `{ load() { this.show() }, show() {} }`
                (Via::Own(_), None) => same_file && is_script(here.lang),
                (Via::Member(on), Some(of)) => {
                    let owner = of.0.name.to_lowercase();
                    let on = on.replace('_', "");
                    same_type = on.len() > 2
                        && !owner.is_empty()
                        && (owner.ends_with(&on) || on.ends_with(&owner));
                    of.0.on_value && owned(of) && (same_type || !common)
                }
                // What is not in a type is no member, but of a module.
                (Via::Member(on), None) => match here.lang {
                    Lang::Rust | Lang::Java | Lang::C | Lang::Cpp => false,
                    Lang::Kotlin => near || mentioned,
                    _ => {
                        let named = |part: &Part| part.name.eq_ignore_ascii_case(on);
                        same_type = !same_file && place.parts.iter().any(named);
                        same_type || mentioned && !same_file && !common
                    }
                },
                (Via::Name, Some(of)) => bare_methods && owned(of),
                (Via::Name, None) => near || mentioned || imported,
            };
            if !fits {
                continue;
            }
            let score = (
                same_type,
                same_file,
                here.dir == place.dir,
                mentioned,
                shared,
            );
            let first = |a: &SymbolNode, b: &SymbolNode| {
                (a.file.as_path(), a.start_line) < (b.file.as_path(), b.start_line)
            };
            let better = best.is_none_or(|(best_score, node)| {
                score > best_score || score == best_score && first(candidate.node, node)
            });
            if better {
                best = Some((score, candidate.node));
            }
        }
        best.map(|(_, node)| CodeGraph::make_id(&node.file, &node.name, node.start_line))
    }
}

#[cfg(test)]
mod tests {
    use super::called_on;

    #[test]
    fn the_name_of_what_a_method_is_called_on() {
        for (expression, name) in [
            ("store", "store"),
            ("self.store", "store"),
            ("self.store.lock().unwrap()", "store"),
            ("session_store()?", "session_store"),
            ("(await api.client(a, (b)))", ""),
            ("stores[0]", "stores"),
            ("数据.表", "表"),
            ("\"text\"", ""),
            ("unwrap()", "unwrap"),
            (")", ""),
            ("", ""),
        ] {
            assert_eq!(called_on(expression), name, "{expression}");
        }
        // Only the end is looked at, and it may begin within a word.
        let chain = format!("store{}", ".lock()".repeat(5000));
        assert!(called_on(&chain).len() < 10);
        assert!(called_on(&"表".repeat(1000)).starts_with('表'));
    }
}
