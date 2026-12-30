//! What a line reads, when the line itself says where.
//!
//! The scan in [`super::bash_workspace_gate`] gives up on a read as soon as its path
//! holds a `$` or follows a `cd`. Two everyday shapes say all there is to know:
//! `cd docs && grep x a.md`, and `for f in a.md b.md; do cat "$f"; done`. This walks the
//! parsed line, follows each `cd` to a literal directory and each `for` over literal
//! words, and names the paths.
//!
//! It only ever *adds* an answer: the scan asks here after it has given up, and `None`
//! means it stays given up and the person is asked. So everything not understood is
//! `None` — a word nobody can know before the line runs, a command that could move the
//! shell or set a variable, a construct not listed here. Deletes and writes never come
//! this way.

use tree_sitter::Node;

use super::bash_workspace_gate::{read_targets, PATTERN_FIRST_READS, READ_CMDS};
use super::shell_commands::unquote;

const MAX_DEPTH: usize = 200;
/// How many values one word, or directories one `cd`, may stand for.
const MAX_VALUES: usize = 64;
const MAX_TARGETS: usize = 512;

/// Commands that can move the shell, set a variable, change how the rest of the line is
/// read, or run another command out of sight.
const OPAQUE: &[&str] = &[
    ".",
    "source",
    "eval",
    "exec",
    "trap",
    "alias",
    "unalias",
    "enable",
    "set",
    "shopt",
    "read",
    "readarray",
    "mapfile",
    "getopts",
    "let",
    "wait",
    "coproc",
    "pushd",
    "popd",
    "declare",
    "typeset",
    "local",
    "export",
    "readonly",
    "unset",
    "command",
    "builtin",
    "sudo",
    "doas",
    "env",
    "timeout",
    "nice",
    "ionice",
    "stdbuf",
    "time",
    "nohup",
    "setsid",
    "taskset",
    "chrt",
    "busybox",
    "xargs",
    "bash",
    "sh",
    "zsh",
    "dash",
    "ash",
    "ksh",
];

/// Loop variables the shell itself reads.
const SHELL_NAMES: &[&str] = &["HOME", "IFS", "CDPATH", "PWD", "OLDPWD"];

/// Every path the read commands in `source` name, or `None` when one cannot be told.
pub(crate) fn literal_read_paths(source: &str) -> Option<Vec<String>> {
    let tree = super::bash::parse_bash(source)?;
    let root = tree.root_node();
    // `$[f=1]` is the old way to write `$((f=1))`.
    if root.has_error() || source.contains("$[") || !only_plain_expansions(root, source) {
        return None;
    }
    let mut walk = Walk {
        source,
        loops: Vec::new(),
        paths: Vec::new(),
    };
    walk.run(root, &[String::new()], 0)?;
    (!walk.paths.is_empty()).then_some(walk.paths)
}

/// Whether nothing in the line runs a command or sets a variable from inside a word.
fn only_plain_expansions(root: Node, source: &str) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "command_substitution"
            | "process_substitution"
            | "arithmetic_expansion"
            | "variable_assignment"
            | "variable_assignments"
            | "ansi_c_string"
            | "translated_string"
            | "subscript"
            | "array" => return false,
            // `${x:=y}` sets, `${x@P}` runs what the value says.
            "expansion" if text(node, source).contains(['=', '@']) => return false,
            _ => {}
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
    }
    true
}

/// The directories the shell may be in, as written from where the line started (`""`).
struct After {
    /// When the command succeeded, which is what `&&` goes on from.
    success: Vec<String>,
    /// Whatever became of it. Always holds the directories it started from.
    any: Vec<String>,
}

struct Walk<'a> {
    source: &'a str,
    /// The `for` variables in scope with the words they take.
    loops: Vec<(String, Vec<String>)>,
    paths: Vec<String>,
}

impl Walk<'_> {
    fn run(&mut self, node: Node, dirs: &[String], depth: usize) -> Option<After> {
        if depth > MAX_DEPTH {
            return None;
        }
        let stayed = || After {
            success: dirs.to_vec(),
            any: dirs.to_vec(),
        };
        let children = named(node);
        match node.kind() {
            "program" | "compound_statement" | "do_group" => self.sequence(&children, dirs, depth),
            "subshell" => {
                self.sequence(&children, dirs, depth)?;
                Some(stayed())
            }
            // Which branch runs is not known: take it that any part of it may have. The same
            // goes for a pipeline: `a && b | c` comes parsed as `(a && b) | c`, which is not
            // how the shell takes it, so `c` may well start where `a` went.
            "if_statement" | "elif_clause" | "else_clause" | "negated_command" | "pipeline" => {
                let any = self.sequence(&children, dirs, depth)?.any;
                Some(After {
                    success: any.clone(),
                    any,
                })
            }
            "list" => {
                let [left, right] = children[..] else {
                    return None;
                };
                let and = match left.next_sibling()?.kind() {
                    "&&" => true,
                    "||" => false,
                    _ => return None,
                };
                let first = self.run(left, dirs, depth + 1)?;
                let from = if and { &first.success } else { &first.any };
                let second = self.run(right, from, depth + 1)?;
                let mut any = first.any;
                merge(&mut any, second.any)?;
                let mut success = second.success;
                if !and {
                    merge(&mut success, first.success)?;
                }
                Some(After { success, any })
            }
            "redirected_statement" => {
                let mut after = stayed();
                let mut redirects = Vec::new();
                for child in children {
                    if child.kind().ends_with("_redirect") {
                        redirects.push(child);
                    } else {
                        after = self.run(child, dirs, depth + 1)?;
                    }
                }
                for redirect in redirects {
                    self.redirect(redirect, &after.any)?;
                }
                Some(after)
            }
            "for_statement" => self.each(node, dirs, depth),
            "test_command" => (!does_arithmetic(text(node, self.source))).then(stayed),
            "command" => self.command(node, dirs),
            _ => None,
        }
    }

    fn sequence(&mut self, nodes: &[Node], dirs: &[String], depth: usize) -> Option<After> {
        let mut after = After {
            success: dirs.to_vec(),
            any: dirs.to_vec(),
        };
        for node in nodes {
            after = self.run(*node, &after.any, depth + 1)?;
        }
        Some(after)
    }

    fn each(&mut self, node: Node, dirs: &[String], depth: usize) -> Option<After> {
        // `select` parses the same way, and reads its answer from the person.
        if node.child(0)?.kind() != "for" {
            return None;
        }
        let name = text(node.child_by_field_name("variable")?, self.source).to_string();
        if SHELL_NAMES.contains(&name.as_str()) || self.loops.iter().any(|(n, _)| *n == name) {
            return None;
        }
        let mut words = Vec::new();
        let mut cursor = node.walk();
        for value in node.children_by_field_name("value", &mut cursor) {
            if value.is_named() {
                merge(&mut words, self.literals(value)?)?;
            }
        }
        // Without words it walks the script's own arguments.
        if words.is_empty() {
            return None;
        }
        self.loops.push((name, words));
        let after = self.run(node.child_by_field_name("body")?, dirs, depth + 1)?;
        self.loops.pop();
        // A second round would start from where the first one left the shell.
        (after.any.len() == dirs.len()).then_some(After {
            success: after.any.clone(),
            any: after.any,
        })
    }

    fn command(&mut self, node: Node, dirs: &[String]) -> Option<After> {
        let name = node.child_by_field_name("name")?;
        let mut args = Vec::new();
        for child in named(node) {
            if child == name {
                continue;
            }
            if child.kind().ends_with("_redirect") {
                self.redirect(child, dirs)?;
            } else {
                args.push(child);
            }
        }
        let name = text(name, self.source);
        if name.contains(['$', '`']) {
            return None;
        }
        let typed = unquote(name);
        let program = typed.rsplit('/').next().unwrap_or(&typed);
        if OPAQUE.contains(&program) {
            return None;
        }
        let says = |prefix: &str| {
            args.iter()
                .any(|arg| unquote(text(*arg, self.source)).starts_with(prefix))
        };
        match program {
            // Only the shell's own moves it; `/usr/bin/cd` is a program that comes and goes.
            "cd" if typed != "cd" => return None,
            "cd" => {
                let [to] = args[..] else {
                    return None;
                };
                let to = self.literals(to)?;
                if to.iter().any(|to| !is_plain_directory(to)) {
                    return None;
                }
                let mut success = Vec::new();
                for dir in dirs {
                    merge(&mut success, to.iter().map(|to| join(dir, to)).collect())?;
                }
                let mut any = dirs.to_vec();
                merge(&mut any, success.clone())?;
                return Some(After { success, any });
            }
            "printf" | "test" if says("-v") => return None,
            "find" if says("-exec") || says("-ok") => return None,
            _ if READ_CMDS.contains(&program) => self.reads(program, &args, dirs)?,
            _ => {}
        }
        Some(After {
            success: dirs.to_vec(),
            any: dirs.to_vec(),
        })
    }

    fn reads(&mut self, program: &str, args: &[Node], dirs: &[String]) -> Option<()> {
        for scope in self.rounds(args)? {
            let words: Option<Vec<Word>> = args.iter().map(|arg| self.word(*arg, &scope)).collect();
            let words = words?;
            if words.iter().any(|word| hides_a_path(program, word)) {
                return None;
            }
            let written: Vec<String> = words.iter().map(|word| word.written.clone()).collect();
            let targets = read_targets(program, &written)?;
            // Taken for the pattern or an option, but it may grow into several words.
            if words
                .iter()
                .any(|word| word.grows && !targets.contains(&word.plain))
            {
                return None;
            }
            if targets.is_empty() && reads_where_it_is(program, &words) {
                self.read(".", dirs)?;
            }
            for target in targets {
                self.read(&target, dirs)?;
            }
        }
        Some(())
    }

    /// `<` names a file to read. Everything written was judged before this was asked.
    fn redirect(&mut self, node: Node, dirs: &[String]) -> Option<()> {
        if node.kind() == "herestring_redirect" {
            return Some(());
        }
        if node.kind() != "file_redirect" {
            return None;
        }
        let mut cursor = node.walk();
        let reads = node
            .children(&mut cursor)
            .any(|child| child.kind().starts_with('<'));
        if reads {
            for path in self.literals(node.child_by_field_name("destination")?)? {
                self.read(&path, dirs)?;
            }
        }
        Some(())
    }

    fn read(&mut self, path: &str, dirs: &[String]) -> Option<()> {
        if !is_literal(path) {
            return None;
        }
        merge_up_to(
            &mut self.paths,
            dirs.iter().map(|dir| join(dir, path)).collect(),
            MAX_TARGETS,
        )
    }

    /// Every value `node` takes as a word of its own.
    fn literals(&self, node: Node) -> Option<Vec<String>> {
        let mut values = Vec::new();
        for scope in self.rounds(&[node])? {
            let word = self.word(node, &scope)?;
            if word.written.contains('\\')
                || !is_literal(&word.plain)
                || word.plain.starts_with('-')
            {
                return None;
            }
            merge(&mut values, vec![word.plain])?;
        }
        Some(values)
    }

    /// One entry per combination of values the loop variables in `nodes` take.
    fn rounds(&self, nodes: &[Node]) -> Option<Vec<Vec<(String, String)>>> {
        let mut rounds = vec![Vec::new()];
        let mut seen: Vec<String> = Vec::new();
        for node in nodes {
            for (_, name) in expansions(*node, self.source)? {
                if seen.contains(&name) {
                    continue;
                }
                let (_, words) = self.loops.iter().find(|(n, _)| *n == name)?;
                if rounds.len() * words.len() > MAX_VALUES {
                    return None;
                }
                rounds = rounds
                    .iter()
                    .flat_map(|round| {
                        words.iter().map(|word| {
                            let mut round: Vec<(String, String)> = round.clone();
                            round.push((name.clone(), word.clone()));
                            round
                        })
                    })
                    .collect();
                seen.push(name);
            }
        }
        Some(rounds)
    }

    /// `node` with the loop variables filled in.
    fn word(&self, node: Node, scope: &[(String, String)]) -> Option<Word> {
        // In quotes `~` is a name like any other, and reads as home once they are gone.
        let source = text(node, self.source);
        let bare = source.trim_start_matches(['"', '\'']);
        if bare.len() < source.len() && bare.starts_with('~') {
            return None;
        }
        let mut out = String::new();
        let mut at = node.start_byte();
        for (range, name) in expansions(node, self.source)? {
            out.push_str(&self.source[at..range.start]);
            let value = &scope.iter().find(|(n, _)| *n == name)?.1;
            // The loop already made this the home directory; further on it is not a `~`.
            if value.starts_with('~') && !matches!(out.as_str(), "" | "\"") {
                return None;
            }
            out.push_str(value);
            at = range.end;
        }
        out.push_str(&self.source[at..node.end_byte()]);
        if has_bare(&out, '{') {
            return None;
        }
        let plain = unquote(&out);
        // `read_targets` takes these for operators, and would pass over a path.
        if ["<", ">", ">>", "|", "||", "&&"].contains(&plain.as_str()) {
            return None;
        }
        Some(Word {
            grows: ['*', '?', '['].iter().any(|c| has_bare(&out, *c)),
            written: if out.contains('\\') {
                out
            } else {
                format!("\"{plain}\"")
            },
            plain,
        })
    }
}

struct Word {
    /// As [`read_targets`] takes it: in quotes when it could be read exactly, else as it
    /// stands. With a `\` in it, it is good enough for a pattern and turned down as a path.
    written: String,
    /// What the command is given.
    plain: String,
    /// Whether it has a `*`, `?` or `[` that the shell matches against files.
    grows: bool,
}

/// The variables in a word and where they stand; `None` for a word with anything else in
/// it that the shell fills in.
fn expansions(node: Node, source: &str) -> Option<Vec<(std::ops::Range<usize>, String)>> {
    match node.kind() {
        "simple_expansion" | "expansion" => {
            let written = text(node, source).strip_prefix('$')?;
            let name = match written.strip_prefix('{') {
                Some(rest) => rest.strip_suffix('}')?,
                None => written,
            };
            let plain = !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric());
            plain.then(|| vec![(node.byte_range(), name.to_string())])
        }
        "word" | "number" | "raw_string" | "string_content" => Some(Vec::new()),
        "string" | "concatenation" => {
            let mut found = Vec::new();
            for child in named(node) {
                found.extend(expansions(child, source)?);
            }
            Some(found)
        }
        _ => None,
    }
}

/// Whether `word` is an option [`read_targets`] would pass over though it names a file, or
/// though it holds the pattern and so makes the next word a path.
fn hides_a_path(program: &str, word: &Word) -> bool {
    let Some(option) = word.plain.strip_prefix('-') else {
        return false;
    };
    let seen_as_one = word
        .written
        .trim_start_matches(['"', '\''])
        .starts_with('-');
    !seen_as_one
        || option.contains('/')
        || match option.strip_prefix('-') {
            Some(long) => long.starts_with("file"),
            None => {
                PATTERN_FIRST_READS.contains(&program)
                    && option != "e"
                    && option.contains(['e', 'f'])
            }
        }
}

/// Commands that go through the directory they are in when given no path.
fn reads_where_it_is(program: &str, words: &[Word]) -> bool {
    match program {
        "ls" | "tree" | "du" | "rg" => true,
        "grep" => words.iter().any(|word| {
            let word = &word.plain;
            word.ends_with("-recursive")
                || (word.starts_with('-') && !word.starts_with("--") && word.contains(['r', 'R']))
        }),
        _ => false,
    }
}

/// A value that means the same wherever it is put, and splits into no more words.
fn is_literal(value: &str) -> bool {
    !value.is_empty()
        && !value.contains(|c: char| c.is_whitespace() || "'\"\\$`{}%<>|&;()".contains(c))
        && (!value.starts_with('~') || value == "~" || value.starts_with("~/"))
}

/// Whether `wanted` stands in `word` outside quotes, where the shell acts on it.
fn has_bare(word: &str, wanted: char) -> bool {
    let mut quote = None;
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None | Some('"'), '\\') => {
                chars.next();
            }
            (None, '\'' | '"') => quote = Some(c),
            (Some(open), _) if open == c => quote = None,
            (None, _) if c == wanted => return true,
            _ => {}
        }
    }
    false
}

/// A directory `cd` goes to by its name alone. `..` after a link leads somewhere else in
/// the shell than on disk, and `CDPATH` looks for a bare name in other places first.
fn is_plain_directory(to: &str) -> bool {
    let elsewhere = to.contains(['*', '?', '[']) || to.split('/').any(|part| part == "..");
    let searched =
        !super::is_absolute_path(to) && !to.starts_with('~') && to != "." && !to.starts_with("./");
    !elsewhere && (!searched || std::env::var_os("CDPATH").is_none())
}

/// `[[ a -eq b ]]` and `(( … ))` evaluate their operands, and that can set a variable.
fn does_arithmetic(test: &str) -> bool {
    test.starts_with("((")
        || test.split_whitespace().any(|word| {
            let word = word.trim_matches(['"', '\'']);
            ["-eq", "-ne", "-lt", "-le", "-gt", "-ge", "-v"].contains(&word)
        })
}

fn join(dir: &str, path: &str) -> String {
    if dir.is_empty() || path.starts_with('~') || super::is_absolute_path(path) {
        path.to_string()
    } else {
        format!("{}/{path}", dir.trim_end_matches('/'))
    }
}

fn merge(into: &mut Vec<String>, more: Vec<String>) -> Option<()> {
    merge_up_to(into, more, MAX_VALUES)
}

fn merge_up_to(into: &mut Vec<String>, more: Vec<String>, limit: usize) -> Option<()> {
    for value in more {
        if !into.contains(&value) {
            into.push(value);
        }
    }
    (into.len() <= limit).then_some(())
}

fn named(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| child.kind() != "comment")
        .collect()
}

fn text<'a>(node: Node, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(command: &str) -> Vec<String> {
        literal_read_paths(command).unwrap_or_else(|| panic!("given up on: {command}"))
    }

    /// Three lines a model really wrote. Each only reads the project, and each was asked about.
    #[test]
    fn everyday_loops_and_cds_name_their_files() {
        assert_eq!(
            paths(
                r#"for f in data/blacklist.md blacklist.md; do [ -e "$f" ] && { echo "EXISTS: $f"; cat "$f"; } || echo "NO: $f"; done; echo "--- dealbreakers ---"; grep -nA6 'dealbreakers' config/profile.yml 2>&1"#
            ),
            ["data/blacklist.md", "blacklist.md", "config/profile.yml"]
        );
        assert_eq!(
            paths(
                r#"ls modes/signals/ 2>&1; for f in templates/a.yml templates/b.yml; do echo "--- $f ---"; grep -in 'US\|^  us:' "$f" 2>/dev/null | head -5 || echo "(no US row / file absent)"; done"#
            ),
            ["modes/signals/", "templates/a.yml", "templates/b.yml"]
        );
        // After `;` the shell may still be where it was, had the `cd` failed.
        assert_eq!(
            paths(
                r#"cd output/v001 && grep -oE 'display:\s*none[^;}]*' cv.html | head; echo "--- $? ---"; grep -oE '[^{}]{0,120}\{[^}]*\}' cv.html | head"#
            ),
            ["output/v001/cv.html", "cv.html"]
        );
    }

    #[test]
    fn a_cd_moves_what_follows_it() {
        for (command, expected) in [
            ("cd a && cat x", vec!["a/x"]),
            ("cd a && cd b && cat x ../y", vec!["a/b/x", "a/b/../y"]),
            ("cd a; cat x", vec!["x", "a/x"]),
            ("cd a || cat x", vec!["x", "a/x"]),
            ("(cd a && cat x); cat y", vec!["a/x", "y"]),
            ("cd a 2>/dev/null && cat x", vec!["a/x"]),
            ("cd /srv && cat x /etc/hosts", vec!["/srv/x", "/etc/hosts"]),
            ("cd ~/notes && cat x", vec!["~/notes/x"]),
            ("cd / && cat etc/hosts", vec!["/etc/hosts"]),
            ("cd a && cat < x", vec!["x", "a/x"]),
            ("cd 'a' && cat \"x\"", vec!["a/x"]),
            ("! cd a && cat x", vec!["x", "a/x"]),
            ("if cd a; then cat x; fi", vec!["x", "a/x"]),
            ("cd a | cat x; cat y", vec!["x", "a/x", "y", "a/y"]),
            // `|` binds tighter than `&&`.
            ("cd /srv && true 2>&1 | cat x", vec!["x", "/srv/x"]),
            ("cd /srv & cat x", vec!["x", "/srv/x"]),
            ("cd /srv && ls", vec!["/srv/."]),
            ("cd /srv && grep -rn x", vec!["/srv/."]),
            ("cd a && grep -n '<div' x", vec!["a/x"]),
            ("cd a && grep 'end$' x", vec!["a/x"]),
            ("cd a && grep -e /b/ x", vec!["a/x"]),
        ] {
            assert_eq!(paths(command), expected, "{command}");
        }
    }

    #[test]
    fn a_loop_reads_every_word_it_names() {
        for (command, expected) in [
            ("for f in a b; do cat $f; done", vec!["a", "b"]),
            (
                "for f in a /etc/hosts; do cat \"${f}\"; done",
                vec!["a", "/etc/hosts"],
            ),
            (
                "for f in a b; do head -n 3 src/$f.rs; done",
                vec!["3", "src/a.rs", "src/b.rs"],
            ),
            ("for f in src/*.rs; do wc -l \"$f\"; done", vec!["src/*.rs"]),
            (
                "for d in a b; do for f in x y; do cat \"$d/$f\"; done; done",
                vec!["a/x", "a/y", "b/x", "b/y"],
            ),
            (
                "for d in a /srv; do (cd \"$d\" && ls .); done",
                vec!["a/.", "/srv/."],
            ),
        ] {
            assert_eq!(paths(command), expected, "{command}");
        }
    }

    /// Everything the line does not settle by itself is left to the person.
    #[test]
    fn what_cannot_be_known_is_given_up_on() {
        for command in [
            // Values from somewhere else.
            "cat $f",
            "cat $1",
            "cat \"$HOME/x\"",
            "cd $d && cat x",
            "cd - && cat x",
            "cd && cat x",
            "cd a b && cat x",
            "cd $(pwd) && cat x",
            "cd ~root && cat x",
            "cd a && cat '~/x'",
            "for f in $(ls); do cat $f; done",
            "for f in \"$@\"; do cat $f; done",
            "for f; do cat $f; done",
            "ls | while read f; do cat \"$f\"; done",
            "select f in a b; do cat $f; done",
            // The value may have been changed on the way.
            "for f in a; do f=/etc/passwd; cat $f; done",
            "for f in a; do read f; cat $f; done",
            "for f in a; do printf -vf /etc/passwd; cat $f; done",
            "for f in a; do echo ${f:=/etc/passwd}; cat $f; done",
            "for f in a; do echo $((f=1)); cat $f; done",
            "for f in a; do echo $[f=1]; cat $f; done",
            "for f in a; do [[ f=1 -eq 1 ]]; cat $f; done",
            "for f in a; do (( f=1 )); cat $f; done",
            "for f in a; do eval 'f=/etc/passwd'; cat $f; done",
            "for f in a; do . ./x; cat $f; done",
            "for f in a; do export f=/etc/passwd; cat $f; done",
            "for f in a; do for f in b; do :; done; cat $f; done",
            "for f in a; do :; done; cat $f",
            "cat $f; for f in a; do :; done",
            "IFS=:; for f in a:/etc/passwd; do cat $f; done",
            "for IFS in a; do cat $IFS; done",
            // One word that is really several, or something else altogether.
            "for f in 'a /etc/passwd'; do cat $f; done",
            "for f in {a,/etc/passwd}; do cat $f; done",
            "cd a && cat {b,/etc/passwd}",
            "cd a && grep {b,/etc/passwd} c",
            "for f in -f/etc/passwd; do cat $f; done",
            "cd a && cat $'\\x2fetc/passwd'",
            "for f in a; do cat ${f/a/\\/etc\\/passwd}; done",
            "for f in a; do cat ${!f}; done",
            "cd a && cat b\\ c",
            r"cd C:\Users && cat x",
            "cd %USERPROFILE% && cat x",
            // The shell goes elsewhere than the name says, or more than once.
            "cd a/.. && cat x",
            "cd .. && cat x",
            "cd a* && cat x",
            "pushd a && cat x",
            "/usr/bin/cd a && cat ../x",
            "cd a && popd && cat x",
            "for i in 1 2; do cat x; cd a; done",
            "while true; do cd a; cat x; done",
            "f() { cd /etc; }; cd a && f && cat passwd",
            "alias cat=ls; cd a && cat x",
            // An option that names a file, or that moves where the paths begin.
            "for f in /etc/passwd; do grep -f$f a; done",
            "for f in /etc/passwd; do grep -f $f a; done",
            "cd a && grep -ex /etc/passwd b",
            "cd a && grep \\-f/etc/passwd b",
            "cd a && rg --files /etc",
            "cd a && wc --files0-from=b",
            "cd a && grep '<' /etc/passwd b",
            // The first match is the pattern, and the others are read.
            "cd a && grep /etc/* b",
            "cd a && grep -e /etc/* b",
            "for f in '/etc/*'; do grep $f b; done",
            // Home in the middle of a word is a path of its own.
            "for f in ~/x; do cat a$f; done",
            // Another command does the reading, or the line does not parse.
            "cd a && sudo cat x",
            "cd a && cat x && bash -c 'cat /etc/passwd'",
            "cd a && cat x | xargs cat",
            "cd a && cat x && find . -exec cat {} +",
            "cd a && cat <<X\n$(cat /etc/passwd)\nX",
            "cd a && cat x && $c /etc/passwd",
            "cd a && cat x )",
        ] {
            assert_eq!(literal_read_paths(command), None, "{command}");
        }
    }

    /// A line can multiply its values; the answer stays small and quick, or is not given.
    #[test]
    fn a_line_that_multiplies_is_given_up_on() {
        let words = (0..70)
            .map(|n| format!("f{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            literal_read_paths(&format!("for f in {words}; do cat $f; done")),
            None
        );
        let cds = (0..12).map(|n| format!("cd d{n}; ")).collect::<String>();
        assert_eq!(literal_read_paths(&format!("{cds}cat x")), None);
        let deep = format!("{}cat x{}", "(".repeat(400), ")".repeat(400));
        assert_eq!(literal_read_paths(&deep), None);
    }
}
