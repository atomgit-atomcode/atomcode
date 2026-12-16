//! Read-only Git-index review primitives. Policy/approval stays with the host.
//! This is an accident-prevention guard for literal shell invocations, not an
//! OS sandbox for arbitrary programs, aliases, or dynamically generated scripts.
use super::bash::{bash_invocations, parse_bash};
use crate::world::{Chunk, Shell, ShellDialect, SpawnOptions};
use sha2::{Digest, Sha256};
use std::path::Path;

/// The standalone-literal refusal's reason text. Exported because a downstream
/// gate (coding's GitIndexGate) classifies refusals by this reason to pick the
/// retry guidance: ONLY a refusal whose reason is THIS marker is a chain-shape
/// verdict that may carry shape-dependent guidance (a chain to split, or a
/// single-command hint); environment/approval/human-denial refusals carry OTHER
/// reasons and are shape-independent, so they must not be pointed at a chain
/// split. Note SPLIT is also returned for some NON-chain standalone-literal
/// refusals (e.g. abbreviated options), so the downstream gate re-checks the
/// command shape rather than trusting the reason alone.
pub const SPLIT: &str = "Git index review requires a standalone literal git command. Stage explicit files first, then run git commit separately (use git -C <directory> instead of cd && git; write the message to a file and pass -F <file> instead of a heredoc; `2>&1 | tail -N` after it is fine).";
const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    Stage {
        paths: Vec<String>,
        broad: bool,
        force: bool,
    },
    Commit,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    git: Vec<String>,
    pub operation: Operation,
}

/// Decode a literal shell word without evaluating expansions or executing a shell.
fn literal(word: &str) -> Option<String> {
    let mut out = String::new();
    let mut quote = None;
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') => quote = None,
            (Some('\''), c) => out.push(c),
            (Some('"'), '"') => quote = None,
            (_, '$' | '`') => return None,
            (None, '\'' | '"') => quote = Some(c),
            (_, '\\') => {
                let next = chars.next()?;
                if quote == Some('"') && !matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                    out.push('\\');
                }
                if next != '\n' {
                    out.push(next);
                }
            }
            (_, c) => out.push(c),
        }
    }
    quote.is_none().then_some(out)
}

/// Whether a command carries a real chain (two invocations joined by `&&`,
/// `||`, `;`, `|`, `&`, or a newline), or whether the shape is too unsafe to
/// call either way. A separator sitting inside a quoted string is one argument,
/// not a chain, so the scan tracks quote state on the RAW line — splitting into
/// words first loses the quote pairing (`"a;b"` decodes as three words whose
/// quotes never close, and the `;` looks like a chain). A `$` or backtick makes
/// the form unsafe (dynamic expansion) rather than a plain chain: it stops the
/// scan with an [`ChainShape::Unsafe`] verdict rather than a false "no chain",
/// so the caller falls back to a neutral retry hint instead of telling the model
/// to split a chain that is actually there.
pub enum ChainShape {
    /// Two invocations are joined by a chain separator.
    Chain,
    /// A single command with no chain separator between invocations.
    Single,
    /// The shape is unsafe (a `$`/backtick expansion, or a form the scan cannot
    /// read); the caller must not claim "no chain" from it.
    Unsafe,
}

impl ChainShape {
    /// True only when the shape is a definite chain. `Unsafe` and `Single` are
    /// both false, so a caller reading this as "chain vs not" never treats an
    /// unsafe form as a plain single command.
    pub fn is_chain(self) -> bool {
        matches!(self, ChainShape::Chain)
    }
}

pub fn is_chain_command(source: &str) -> ChainShape {
    is_chain_command_in(source, ScanDialect::Posix)
}

/// The shape scan with an explicit dialect. A bare `&` is a POSIX chain
/// separator (background work joins invocations), but PowerShell's leading `&`
/// is the call operator — `& git commit` is one command, and reading it as a
/// chain sends the model after "split it" for a command that has nothing to
/// split. The guidance side declares the dialect because the refused command
/// text alone does not carry it.
pub fn is_chain_command_in(source: &str, dialect: ScanDialect) -> ChainShape {
    // Quote state carries across the WHOLE source, not reset per line: a quoted
    // string may span lines, and resetting would read a closing quote as an
    // opening one and swallow a real `&&` that follows it.
    //
    // A newline separates invocations only when the NEXT non-blank, non-comment
    // line carries real content. A trailing newline has no next line, so
    // `git add a\n` stays Single; `git add a\ngit commit` and `# c\ngit add a`
    // are read correctly (the comment line is not an invocation). A `;`/`|`/`&&`
    // /bare `&` outside quotes is an immediate chain; a `&` before `>` or an fd
    // number is redirection (`2>&1`), not a separator. A `$`/backtick is unsafe.
    let mut quote: Option<char> = None;
    let mut last_outside: Option<char> = None;
    // Lines split on '\n'; `line_has_content` is whether the current line (so
    // far) carries a real invocation. `pending_next` is whether a newline has
    // been seen and we are waiting to see if the next line is a real invocation.
    let mut line_has_content = false;
    let mut pending_next = false;
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        // Outside quotes, a `#` at the START OF A WORD starts a comment that runs
        // to the newline. Mid-word (`a#b`) the `#` is a literal character, not a
        // comment — treating it as one would skip the rest of the word and miss a
        // real chain that follows it (`git add a#b && git commit`).
        if quote.is_none()
            && ch == '#'
            && (last_outside.is_none() || last_outside.is_some_and(|c| c.is_whitespace()))
        {
            while let Some(&next) = chars.peek() {
                if next == '\n' {
                    break;
                }
                chars.next();
            }
            continue;
        }
        match quote {
            Some(q) if ch == q => quote = None,
            // A `$`/backtick inside a double quote is still a dynamic expansion
            // the scan cannot read as a plain chain; `Unsafe` says so instead of
            // a false "no chain".
            Some('"') if matches!(ch, '$' | '`') => return ChainShape::Unsafe,
            // Inside a double quote, `\` escapes the next character: `\"` is a
            // literal quote, not a close. Without this an escaped quote closes the
            // string early and the rest of the line is mis-scanned. (Single quotes
            // are fully literal in shell — no escape — so only `"` is handled.)
            Some('"') if ch == '\\' => {
                chars.next();
            }
            Some(_) => {}
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    line_has_content = true;
                }
                '$' | '`' => return ChainShape::Unsafe,
                ';' | '|' => return ChainShape::Chain,
                // `>` is a redirection, never a chain separator.
                '>' => line_has_content = true,
                // A newline ends the current line; whether it separates two
                // invocations is decided when the next line's content is seen.
                // `last_outside` is NOT reset here: the loop tail assigns it to
                // this same `\n` unconditionally, so a reset inside the arm would
                // be a dead assignment suggesting an invariant that does not hold
                // (the next word-start `#` check sees the `\n` as whitespace and
                // still opens a comment — the behaviour is identical either way).
                '\n' => {
                    if line_has_content {
                        pending_next = true;
                    }
                    line_has_content = false;
                }
                // A lone `&` is a background job, not a chain — UNLESS it is
                // `&&`. A `&` immediately followed by `>` or an fd number is
                // redirection syntax (`2>&1`): a no-op, so neither the `&` nor
                // the digit after it trips a chain verdict.
                '&' => {
                    if chars.peek() == Some(&'&') {
                        return ChainShape::Chain;
                    }
                    if chars
                        .peek()
                        .is_some_and(|next| *next == '>' || next.is_ascii_digit())
                    {
                        // `&>` redirection or `&1`-style fd target: not a separator.
                        continue;
                    }
                    // A PowerShell call operator (`& git commit`) is one command,
                    // not a chain — reading it as a separator sends the model after
                    // "split it" for a command that has nothing to split.
                    if dialect == ScanDialect::PowerShell && !line_has_content {
                        line_has_content = true;
                        continue;
                    }
                    // A bare `&` (background) still joins work; treat it as
                    // a chain separator like the reviewer's `git add x & git commit`.
                    return ChainShape::Chain;
                }
                // The fd number of `2>&1`: redirection syntax, not content —
                // only when it directly follows a `>`. The `&` arm above always
                // consumes or short-circuits before `last_outside` is updated
                // (a bare `&` returns Chain, a `&>`/`&digit` redirection
                // `continue`s), so `last_outside` is never `'&'` — matching it
                // here would be a dead branch that hides that invariant.
                c if c.is_ascii_digit() && last_outside == Some('>') => {}
                c if !c.is_whitespace() => {
                    line_has_content = true;
                    // A real invocation after a newline is a chain: two
                    // invocations joined by the newline between them.
                    //
                    // Known heuristic limits (accepted, P3): a heredoc body or a
                    // line-continuation (`\` at end of line) is not tracked, so
                    // its lines read as separate invocations and a single command
                    // can be judged Chain. Both are rare inside a git-index guard
                    // (the SPLIT reason already steers heredocs to `-F <file>`),
                    // and a wrong Chain verdict costs one extra round, not a
                    // wrong execution.
                    if pending_next {
                        return ChainShape::Chain;
                    }
                }
                _ => {}
            },
        }
        if quote.is_none() {
            last_outside = Some(ch);
        }
    }
    // Unterminated quote at EOF: the shape is unreadable, not "no chain".
    if quote.is_some() {
        return ChainShape::Unsafe;
    }
    ChainShape::Single
}
fn base(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or(s)
}
fn is_git(s: &str) -> bool {
    base(s).eq_ignore_ascii_case("git") || base(s).eq_ignore_ascii_case("git.exe")
}
fn broad_path(s: &str) -> bool {
    matches!(s, "." | "./" | ".." | "../" | "/" | ":" | ":/")
        || s.starts_with(":(")
        || s.contains(['*', '?', '['])
        || s.ends_with('/')
}

fn git_plan(words: &[String]) -> Result<Option<Plan>, String> {
    let Some(exe) = words.first() else {
        return Ok(None);
    };
    if !is_git(exe) {
        return Ok(None);
    }
    let mut git = vec![exe.clone()];
    let mut at = 1;
    let mut unsupported = false;
    while let Some(arg) = words.get(at).filter(|a| a.starts_with('-')) {
        match arg.as_str() {
            "-C" => {
                git.extend_from_slice(words.get(at..at + 2).ok_or(SPLIT)?);
                at += 2;
            }
            "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                unsupported = true;
                at += 2;
            }
            "--no-pager" | "--literal-pathspecs" | "--no-optional-locks" => at += 1,
            a if a.starts_with("-C") => {
                git.push(a.to_string());
                at += 1;
            }
            _ => {
                unsupported = true;
                at += 1;
            }
        }
    }
    let Some(sub) = words.get(at) else {
        return Ok(None);
    };
    if !matches!(sub.as_str(), "add" | "commit") {
        return Ok(None);
    }
    let args = &words[at + 1..];
    if unsupported {
        return Err(SPLIT.into());
    }
    if sub == "add" {
        let mut paths = Vec::new();
        let mut broad = false;
        let mut force = false;
        let mut operands = false;
        let mut dry_run = false;
        for arg in args {
            if arg == "--" && !operands {
                operands = true;
                continue;
            }
            if !operands && arg.starts_with('-') {
                if arg.starts_with("--pathspec-from-file")
                    || matches!(arg.as_str(), "--patch" | "--interactive" | "--edit")
                    || (!arg.starts_with("--")
                        && arg.chars().skip(1).any(|c| matches!(c, 'p' | 'i' | 'e')))
                {
                    return Err(SPLIT.into());
                }
                // Git accepts abbreviated long options (e.g. --for = --force).
                // Only exact, understood spellings may affect this preview.
                if arg.starts_with("--") {
                    if !matches!(
                        arg.as_str(),
                        "--all"
                            | "--no-all"
                            | "--ignore-removal"
                            | "--no-ignore-removal"
                            | "--update"
                            | "--intent-to-add"
                            | "--force"
                            | "--verbose"
                            | "--refresh"
                            | "--ignore-errors"
                            | "--ignore-missing"
                            | "--sparse"
                            | "--renormalize"
                            | "--dry-run"
                            | "--chmod=+x"
                            | "--chmod=-x"
                            | "--no-warn-embedded-repo"
                    ) {
                        return Err("Git staging review requires full, supported option names and explicit file paths; abbreviated options are not supported.".into());
                    }
                } else if !arg
                    .chars()
                    .skip(1)
                    .all(|flag| matches!(flag, 'A' | 'u' | 'v' | 'N' | 'f' | 'n'))
                {
                    return Err(SPLIT.into());
                }
                if arg == "--dry-run" || (!arg.starts_with("--") && arg.contains('n')) {
                    dry_run = true;
                }
                force |= arg == "--force" || (!arg.starts_with("--") && arg.contains('f'));
            } else {
                paths.push(arg.clone());
            }
        }
        if dry_run {
            return Ok(None);
        }
        // -A/--all with explicit files is still a scoped add. No operands is broad.
        broad |= paths.is_empty() || paths.iter().any(|p| broad_path(p));
        Ok(Some(Plan {
            git,
            operation: Operation::Stage {
                paths,
                broad,
                force,
            },
        }))
    } else {
        let mut at = 0;
        let mut dry_run = false;
        while let Some(arg) = args.get(at) {
            if arg == "--dry-run" {
                dry_run = true;
            } else if arg == "--" {
                if at + 1 != args.len() {
                    return Err(SPLIT.into());
                }
            } else if !arg.starts_with('-') {
                return Err(SPLIT.into());
            } else if matches!(
                arg.split('=').next().unwrap_or(arg),
                "--all" | "--include" | "--only" | "--patch" | "--interactive"
            ) || arg.starts_with("--pathspec-")
            {
                return Err(SPLIT.into());
            } else if matches!(
                arg.as_str(),
                "--message"
                    | "--file"
                    | "--author"
                    | "--date"
                    | "--cleanup"
                    | "--trailer"
                    | "--fixup"
                    | "--squash"
                    | "--reuse-message"
                    | "--reedit-message"
                    | "--template"
            ) {
                at += 1;
                if at >= args.len() {
                    return Err(SPLIT.into());
                }
            } else if arg.starts_with("--") {
                let supported_flag = matches!(
                    arg.as_str(),
                    "--amend"
                        | "--no-edit"
                        | "--edit"
                        | "--reset-author"
                        | "--allow-empty"
                        | "--allow-empty-message"
                        | "--no-verify"
                        | "--verify"
                        | "--signoff"
                        | "--no-signoff"
                        | "--gpg-sign"
                        | "--no-gpg-sign"
                        | "--quiet"
                        | "--verbose"
                        | "--status"
                        | "--no-status"
                        | "--no-post-rewrite"
                        | "--post-rewrite"
                );
                let supported_value = arg.split_once('=').is_some_and(|(name, _)| {
                    matches!(
                        name,
                        "--message"
                            | "--file"
                            | "--author"
                            | "--date"
                            | "--cleanup"
                            | "--trailer"
                            | "--fixup"
                            | "--squash"
                            | "--reuse-message"
                            | "--reedit-message"
                            | "--template"
                            | "--gpg-sign"
                    )
                });
                if !supported_flag && !supported_value {
                    return Err("Git commit review requires full, supported option names; abbreviated or unknown options may change the index and are not supported.".into());
                }
            } else {
                for (index, flag) in arg.char_indices().skip(1) {
                    if matches!(flag, 'a' | 'i' | 'o' | 'p') {
                        return Err(SPLIT.into());
                    }
                    if matches!(flag, 'm' | 'F' | 'C' | 'c' | 't' | 'S') {
                        if index + 1 == arg.len() && flag != 'S' {
                            at += 1;
                            if at >= args.len() {
                                return Err(SPLIT.into());
                            }
                        }
                        break;
                    }
                    if !matches!(flag, 'q' | 'v' | 'n' | 's' | 'e') {
                        return Err(SPLIT.into());
                    }
                }
            }
            at += 1;
        }
        if dry_run {
            return Ok(None);
        }
        Ok(Some(Plan {
            git,
            operation: Operation::Commit,
        }))
    }
}

/// The shell dialect a guidance-side shape scan should apply. The refusal
/// guidance runs where the classification does not know the dialect (it only
/// sees the refused command text), so the caller states it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanDialect {
    /// POSIX shell: a bare `&` backgrounds work and joins invocations.
    Posix,
    /// PowerShell: a leading `&` is the call operator (`& git commit`), NOT a
    /// separator — reading it as one sends a single command after "split it".
    PowerShell,
}

/// Inspect literal native-shell invocations without applying Bash escaping to
/// Windows paths. This deliberately accepts only a standalone command, not a
/// general cmd/PowerShell program. Unsupported mutations must be split/rephrased.
pub fn classify_in(source: &str, dialect: ShellDialect) -> Result<Option<Plan>, String> {
    if dialect == ShellDialect::Bash {
        return classify(source);
    }
    let powershell = dialect == ShellDialect::PowerShell;
    let source = source.trim_matches([' ', '\t', '\r', '\n']);
    let source = if powershell {
        source.trim_start().strip_prefix('&').unwrap_or(source)
    } else {
        source.trim_start().strip_prefix('@').unwrap_or(source)
    };
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut unsafe_syntax = false;
    let mut chars = source.chars().peekable();
    let mut previous = None;
    while let Some(ch) = chars.next() {
        if matches!(ch, '\r' | '\n') {
            unsafe_syntax = true;
        }
        if powershell {
            if quote != Some('\'') && matches!(ch, '$' | '`') {
                unsafe_syntax = true;
            }
        } else if matches!(ch, '%' | '!' | '^') {
            unsafe_syntax = true;
        }
        if let Some(q) = quote {
            if ch == q {
                if powershell && chars.peek() == Some(&q) {
                    chars.next();
                    word.push(q);
                } else {
                    if !powershell && chars.peek() == Some(&q) {
                        unsafe_syntax = true;
                    }
                    // Backslash-before-quote has native argv rules which differ
                    // from both shell dialects. Do not guess that path's value.
                    if !powershell && previous == Some('\\') {
                        unsafe_syntax = true;
                    }
                    quote = None;
                }
            } else {
                word.push(ch);
            }
        } else if ch == '"' || (powershell && ch == '\'') {
            if !powershell && previous == Some('\\') {
                unsafe_syntax = true;
            }
            quote = Some(ch);
            started = true;
        } else if ch.is_ascii_whitespace() || (powershell && ch.is_whitespace()) {
            if started {
                words.push(std::mem::take(&mut word));
                started = false;
            }
        } else if matches!(ch, '&' | '|' | '<' | '>' | '(' | ')')
            || (powershell && matches!(ch, ';' | '{' | '}' | '@' | '#'))
        {
            unsafe_syntax = true;
            if started {
                words.push(std::mem::take(&mut word));
                started = false;
            }
        } else {
            word.push(ch);
            started = true;
        }
        previous = Some(ch);
    }
    if started {
        words.push(word);
    }
    unsafe_syntax |= quote.is_some() || words.iter().any(|word| word == "--%");
    // Plain echo/search arguments are data, not additional invocations. Only
    // scan later words when shell operators or a known invocation wrapper exist.
    let wrapper = words.first().is_some_and(|word| {
        matches!(
            base(word).to_ascii_lowercase().as_str(),
            "call" | "cmd" | "cmd.exe" | "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
        )
    });
    if !unsafe_syntax && !wrapper {
        return git_plan(&words);
    }
    let mut found = None;
    for (at, word) in words.iter().enumerate() {
        if !is_git(word) {
            continue;
        }
        if let Some(plan) = git_plan(&words[at..])? {
            if at != 0 || unsafe_syntax {
                return Err(SPLIT.into());
            }
            found = Some(plan);
        }
    }
    Ok(found)
}

/// Locate index-mutating Git calls. Compound/wrapped commands cannot be approved
/// against an index which another segment might change later in the same call.
pub fn classify(source: &str) -> Result<Option<Plan>, String> {
    classify_inner(source, 0)
}
fn classify_inner(source: &str, depth: usize) -> Result<Option<Plan>, String> {
    if depth > 8 {
        return Err(SPLIT.into());
    }
    let Some(calls) = bash_invocations(source) else {
        let words: Vec<_> = source.split_whitespace().collect();
        return if words
            .windows(2)
            .any(|w| matches!(base(w[0]), "git" | "git.exe") && matches!(w[1], "add" | "commit"))
        {
            Err(SPLIT.into())
        } else {
            Ok(None)
        };
    };
    let mut found = None;
    let mut plans = 0;
    // Whether every call besides the planned one is a literal read-only inspection.
    let mut inspections_only = true;
    for call in &calls {
        let exe = literal(&call.command).unwrap_or_default();
        let raw: Vec<_> = std::iter::once(&call.command)
            .chain(&call.arguments)
            .collect();
        let words: Option<Vec<_>> = raw.iter().map(|w| literal(w)).collect();
        if matches!(base(&exe), "bash" | "sh" | "zsh") {
            if let Some(words) = &words {
                for pair in words.windows(2) {
                    if matches!(pair[0].as_str(), "-c" | "-lc")
                        && !matches!(classify_inner(&pair[1], depth + 1), Ok(None))
                    {
                        return Err(SPLIT.into());
                    }
                }
            }
        }
        if matches!(base(&exe), "env" | "command" | "exec" | "sudo" | "xargs") {
            if let Some(words) = &words {
                if let Some(i) = words
                    .iter()
                    .position(|w| matches!(base(w), "git" | "git.exe"))
                {
                    if !matches!(git_plan(&words[i..]), Ok(None)) {
                        return Err(SPLIT.into());
                    }
                }
            }
        }
        if !matches!(base(&exe), "git" | "git.exe") {
            inspections_only = false;
            continue;
        }
        let words = match words {
            Some(words) => words,
            None => {
                // Expansions in read-only Git commands are not our boundary.
                let skeleton: Vec<_> = raw
                    .iter()
                    .map(|w| literal(w).unwrap_or_else(|| "__dynamic_argument__".into()))
                    .collect();
                if !matches!(git_plan(&skeleton), Ok(None)) {
                    return Err(SPLIT.into());
                }
                inspections_only = false;
                continue;
            }
        };
        if let Some(plan) = git_plan(&words)? {
            found = Some(plan);
            plans += 1;
        } else if !read_only_inspection(&words) {
            inspections_only = false;
        }
    }
    let Some(plan) = found else {
        return Ok(None);
    };
    let tree = parse_bash(source).ok_or(SPLIT)?;
    let root = tree.root_node();
    let nodes: Vec<_> = (0..root.named_child_count() as u32)
        .filter_map(|i| root.named_child(i))
        .filter(|n| n.kind() != "comment")
        .collect();
    let standalone = nodes.len() == 1
        && ((calls.len() == 1 && simple_command(nodes[0]))
            || (calls.len() == 2 && trimmed_output(nodes[0], source)));
    // `git add <explicit paths> && git diff --cached --stat` is the shape a model reaches
    // for after staging. The inspections cannot move the index, so the review of the add
    // still describes exactly what the chain leaves staged. A commit stays standalone:
    // its review is of the index at the moment it runs, with nothing around it.
    let staged_then_inspected = plans == 1
        && inspections_only
        && matches!(
            plan.operation,
            Operation::Stage {
                broad: false,
                force: false,
                ..
            }
        )
        && nodes.len() == 1
        && and_chain(nodes[0]);
    if !standalone && !staged_then_inspected {
        return Err(SPLIT.into());
    }
    Ok(Some(plan))
}

/// One literal command: a name and plain words, with no redirection, assignment or substitution.
fn simple_command(node: tree_sitter::Node) -> bool {
    node.kind() == "command"
        && (0..node.named_child_count() as u32)
            .filter_map(|i| node.named_child(i))
            .all(|n| {
                matches!(
                    n.kind(),
                    "command_name" | "word" | "raw_string" | "string" | "concatenation" | "number"
                )
            })
}

/// `<one command> [2>&1] | tail|head [-N | -n N]`. The filter only shortens what
/// the one command prints, so a review of that command still covers the call.
/// Models reach for this on every commit; refusing it cost a round per repository.
fn trimmed_output(node: tree_sitter::Node, source: &str) -> bool {
    let text = |n: tree_sitter::Node| n.utf8_text(source.as_bytes()).unwrap_or_default();
    if node.kind() != "pipeline" {
        return false;
    }
    let parts: Vec<_> = (0..node.child_count() as u32)
        .filter_map(|i| node.child(i))
        .collect();
    let [first, pipe, filter] = parts.as_slice() else {
        return false;
    };
    if pipe.kind() != "|" {
        return false;
    }
    let first_ok = simple_command(*first)
        || (first.kind() == "redirected_statement"
            && first
                .child_by_field_name("body")
                .is_some_and(simple_command)
            && first.named_child_count() == 2
            && first
                .child_by_field_name("redirect")
                .is_some_and(|r| r.kind() == "file_redirect" && text(r) == "2>&1"));
    if !first_ok || !simple_command(*filter) {
        return false;
    }
    let words: Vec<_> = (0..filter.named_child_count() as u32)
        .filter_map(|i| filter.named_child(i))
        .map(text)
        .collect();
    let count = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    matches!(words.first().copied(), Some("tail" | "head"))
        && match &words[1..] {
            [] => true,
            [n] => n
                .strip_prefix("-n")
                .or_else(|| n.strip_prefix('-'))
                .is_some_and(count),
            [flag, n] => *flag == "-n" && count(n),
            _ => false,
        }
}

/// Simple commands joined only by `&&` — no `;`, `||`, pipes, background jobs or subshells.
fn and_chain(node: tree_sitter::Node) -> bool {
    match node.kind() {
        "command" => simple_command(node),
        "list" => (0..node.child_count() as u32)
            .filter_map(|i| node.child(i))
            .all(|n| {
                if n.is_named() {
                    and_chain(n)
                } else {
                    n.kind() == "&&"
                }
            }),
        _ => false,
    }
}

/// A literal `git status|diff|log|show` that can write neither the index nor a file.
fn read_only_inspection(words: &[String]) -> bool {
    let Some(exe) = words.first() else {
        return false;
    };
    if !is_git(exe) {
        return false;
    }
    let mut at = 1;
    while let Some(arg) = words.get(at).filter(|a| a.starts_with('-')) {
        match arg.as_str() {
            "-C" => at += 2,
            "--no-pager" | "--literal-pathspecs" | "--no-optional-locks" => at += 1,
            a if a.starts_with("-C") => at += 1,
            _ => return false,
        }
    }
    matches!(
        words.get(at).map(String::as_str),
        Some("status" | "diff" | "log" | "show")
    ) && !words[at + 1..]
        .iter()
        .any(|w| w.starts_with("--output") || w == "--ext-diff")
}

/// Pure, argument-aware signal used by the ordinary shell approval path too.
pub fn risky(source: &str) -> bool {
    match classify(source) {
        Err(_)
        | Ok(Some(Plan {
            operation: Operation::Commit,
            ..
        })) => true,
        Ok(Some(Plan {
            operation: Operation::Stage { broad, .. },
            ..
        })) => broad,
        Ok(None) => false,
    }
}
/// Bounded read-only probe in the tool's execution world, never a local fallback.
async fn probe(
    shell: &dyn Shell,
    plan: &Plan,
    cwd: &Path,
    args: &[String],
    allow_missing: bool,
) -> Result<Vec<u8>, String> {
    let arguments: Vec<String> = plan
        .git
        .iter()
        .skip(1)
        .cloned()
        .chain([
            "--no-pager".into(),
            "-c".into(),
            "core.fsmonitor=false".into(),
            "-c".into(),
            "diff.relative=false".into(),
        ])
        .chain(args.iter().cloned())
        .collect();
    let options = SpawnOptions {
        cwd: Some(cwd.into()),
        env: vec![("GIT_OPTIONAL_LOCKS".into(), "0".into())],
    };
    let process = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        shell.spawn_program(&plan.git[0], &arguments, &options),
    )
    .await
    .map_err(|_| "Starting Git index inspection timed out")?
    .map_err(|error| format!("Could not start Git index inspection: {error}"))?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut stdout = Vec::new();
        let mut total = 0usize;
        while let Some(chunk) = process.next_chunk().await {
            total = total.saturating_add(chunk.bytes().len());
            if total > LIMIT {
                return Err("Git index inspection exceeds the bounded preview limit".to_string());
            }
            if let Chunk::Stdout(bytes) = chunk {
                stdout.extend(bytes);
            }
        }
        let exit = process.wait().await?;
        // Git uses 129 for usage errors, including options unknown to older versions.
        if exit.code == Some(129) && args.first().is_some_and(|arg| arg == "diff") {
            return Err("Git rejected the staged diff inspection options. If your Git does not \
                        support --ita-invisible-in-index, upgrade Git in this execution environment. \
                        No staging or commit was executed."
                .into());
        }
        if !exit.success() && !(allow_missing && exit.code == Some(1)) {
            return Err("Git index inspection failed; no staging or commit was executed".into());
        }
        Ok(stdout)
    })
    .await;
    match result {
        Ok(Ok(bytes)) => Ok(bytes),
        other => {
            process.kill().await;
            other.map_err(|_| "Git index inspection timed out".to_string())?
        }
    }
}
fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|s| (*s).into()).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    pub fingerprint: String,
    pub summary: String,
}

fn preview_path(path: &str) -> String {
    let mut chars = path.chars();
    let mut short: String = chars.by_ref().take(180).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    serde_json::to_string(&short).unwrap_or_default()
}

/// Snapshot HEAD, staged paths with their object IDs/modes, and (for bulk staging) the
/// candidate path list. No index mutation, refresh, diff contents or Git hooks.
pub async fn inspect(shell: &dyn Shell, plan: &Plan, cwd: &Path) -> Result<Option<Review>, String> {
    let mut broad = matches!(plan.operation, Operation::Commit);
    if let Operation::Stage {
        paths,
        broad: known,
        force,
    } = &plan.operation
    {
        broad = *known;
        if !broad {
            let prefix = probe(
                shell,
                plan,
                cwd,
                &args(&["rev-parse", "--show-prefix"]),
                false,
            )
            .await?;
            let prefix = String::from_utf8(prefix).map_err(|_| "Unsupported Git path encoding")?;
            let mut query = args(&[
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "--full-name",
                "-z",
                "--",
            ]);
            if *force {
                query.retain(|arg| arg != "--exclude-standard");
            }
            query.extend(paths.iter().cloned());
            let files = probe(shell, plan, cwd, &query, false).await?;
            let expected: Vec<_> = paths
                .iter()
                .flat_map(|p| {
                    let forward = p.replace('\\', "/");
                    [
                        format!("{}{}", prefix.trim_end(), p.strip_prefix("./").unwrap_or(p)),
                        format!(
                            "{}{}",
                            prefix.trim_end(),
                            forward.strip_prefix("./").unwrap_or(&forward)
                        ),
                    ]
                })
                .collect();
            broad = files
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .any(|p| !expected.iter().any(|e| e.as_bytes() == p));
        }
        if !broad {
            return Ok(None);
        }
        if *force {
            return Err("Bulk forced staging cannot be previewed safely. Use git add --force -- <explicit-file> instead.".into());
        }
    }
    // A commit uses the repository-wide index, even when invoked from a child
    // directory. Normalize only the inspection location, never the user's call.
    let expected_git_dir = probe(
        shell,
        plan,
        cwd,
        &args(&["rev-parse", "--absolute-git-dir"]),
        false,
    )
    .await?;
    let root = probe(
        shell,
        plan,
        cwd,
        &args(&["rev-parse", "--show-toplevel"]),
        false,
    )
    .await?;
    let root = String::from_utf8(root).map_err(|_| "Unsupported Git path encoding")?;
    let mut repository_plan = plan.clone();
    repository_plan
        .git
        .extend(["-C".into(), root.trim_end_matches(['\r', '\n']).into()]);
    let plan = &repository_plan;
    let inspected_git_dir = probe(
        shell,
        plan,
        cwd,
        &args(&["rev-parse", "--absolute-git-dir"]),
        false,
    )
    .await?;
    if inspected_git_dir != expected_git_dir {
        return Err("Git inspection repository changed or has an ambiguous root path".into());
    }
    let head = probe(
        shell,
        plan,
        cwd,
        &args(&["rev-parse", "--verify", "--quiet", "HEAD"]),
        true,
    )
    .await?;
    let staged_diff = probe(
        shell,
        plan,
        cwd,
        &args(&[
            "diff",
            "--cached",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-color",
            "--no-renames",
            "--ignore-submodules=none",
            "--no-ext-diff",
            "--no-textconv",
            "--ita-invisible-in-index",
        ]),
        false,
    )
    .await?;
    let mut snapshot = inspected_git_dir;
    snapshot.extend(head);
    // HEAD and the raw staged diff identify the proposed tree without listing
    // unchanged index entries. Use the whole diff, including paths omitted from the summary.
    snapshot.push(0);
    snapshot.extend(&staged_diff);
    let fields: Vec<_> = staged_diff
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .collect();
    if fields.len() % 2 != 0 {
        return Err("Unsupported Git staged diff format".into());
    }
    let mut lines = Vec::new();
    let mut count = 0usize;
    for pair in fields.chunks_exact(2) {
        count += 1;
        if lines.len() < 30 {
            let path = String::from_utf8_lossy(pair[1]);
            let status = String::from_utf8_lossy(pair[0])
                .split_whitespace()
                .last()
                .unwrap_or("?")
                .to_string();
            lines.push(format!("{status} {}", preview_path(&path)));
        }
    }
    let summary = if matches!(plan.operation, Operation::Stage { .. }) {
        let status = probe(
            shell,
            plan,
            cwd,
            &args(&[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=dirty",
            ]),
            false,
        )
        .await?;
        snapshot.extend(&status);
        let paths: Vec<_> = status
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .collect();
        let preview = paths
            .iter()
            .take(30)
            .map(|p| preview_path(&String::from_utf8_lossy(p)))
            .collect::<Vec<_>>()
            .join("; ");
        format!("Bulk staging may include unrelated changes, secrets, build outputs or deletions. Workspace candidate preview (first 30 status fields; not an ownership claim): {preview}. Prefer git add -- <explicit-files>.")
    } else {
        format!("Git commit includes {count} staged entries, including anything staged before this task. Review scope and any sensitive paths/deletions: {}{}", lines.join("; "), if count>30 { "; additional entries omitted" } else { "" })
    };
    Ok(Some(Review {
        fingerprint: format!("{:x}", Sha256::digest(&snapshot)),
        summary,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classification_is_argument_aware() {
        for command in [
            "git add -A",
            "git add --all",
            "git add .",
            "git add -u",
            "git add -- :",
            "git add '*.rs'",
            "'/usr/bin/git' -C '/tmp/a b' add --all",
            "git commit -m 'fix bug'",
            "git commit -m --dry-run",
            "git commit --message=fix --amend --no-edit --no-gpg-sign",
        ] {
            assert!(risky(command), "{command}");
        }
        for command in [
            "git add .gitignore",
            "git add -A -- src/main.rs",
            "git add --dry-run .",
            "git commit --dry-run",
            "git commit -m fix --dry-run",
            "echo 'git add -A'",
            "git status && git diff",
            "git show \"$revision\"",
            "git show \"$revision\" commit",
            "git -C \"$repo\" status",
        ] {
            assert!(!risky(command), "{command}");
        }
        for command in [
            "git add . && git commit -m fix",
            "cd repo && git commit -m fix",
            "bash -c 'git add -A'",
            "env git add .",
            "git commit -am fix",
            "git commit --only src/a",
            "git commit --include=src/a",
            "git commit -p",
            "git add -p",
            "git add -np",
            "git add -n -p",
            "git add --for ignored",
            "git add --inter",
            "git add -e file",
            "git commit --incl=file -m fix",
            "git commit --on=file -m fix",
            "git commit --pat",
            "git commit --future-index-changing-option",
            "git commit -Z",
            "git commit src/a",
            "git -c core.hooksPath=/tmp commit -m fix",
            "git add --pathspec-from-file=paths",
            "git add \"$file\"",
        ] {
            assert!(classify(command).is_err(), "{command}");
        }
    }

    #[test]
    fn a_reviewed_command_may_have_its_output_trimmed() {
        // Refused before, once per repository, in a 100-repository session.
        for command in [
            "git -C repo commit -F /tmp/msg.txt 2>&1 | tail -2",
            "git commit -m fix | tail",
            "git commit -m fix | head -n 3",
            "git commit -m fix 2>&1 | head -n5",
            "git -C repo add src/a.rs 2>&1 | tail -1",
        ] {
            assert!(matches!(classify(command), Ok(Some(_))), "{command}");
        }
        for command in [
            // Anything but a line count can do more than shorten the output.
            "git commit -m fix | tail -f",
            "git commit -m fix | tail -c 10",
            "git commit -m fix | tee log",
            "git commit -m fix | head -n 3 | tail -1",
            "git commit -m fix 2>/dev/null | tail -2",
            "git commit -m fix > out | tail -2",
            "git commit -m fix |& tail -2",
            "cd repo && git commit -m fix | tail -2",
            "git add . && git commit -m fix | tail -2",
            "git commit -m fix | tail -2; git status",
            "echo x | git commit -F -",
        ] {
            assert!(classify(command).is_err(), "{command}");
        }
        // The trimmed command is still reviewed for what it stages.
        assert!(matches!(
            classify("git add . 2>&1 | tail -3"),
            Ok(Some(Plan {
                operation: Operation::Stage { broad: true, .. },
                ..
            }))
        ));
    }

    #[test]
    fn explicit_staging_may_be_followed_by_read_only_inspection() {
        // Refused before: models stage and check in one call, then spend a round retrying.
        for command in [
            "git add src/a.py tests/b.py && git --no-pager diff --cached --stat",
            "git status --short && git add -- src/a.py && git diff --staged",
            "git -C repo add src/a && git -C repo status",
            "git add src/a && git log --oneline -3 && git show --stat HEAD",
        ] {
            assert!(
                matches!(
                    classify(command),
                    Ok(Some(Plan {
                        operation: Operation::Stage { broad: false, .. },
                        ..
                    }))
                ),
                "{command}"
            );
        }
        for command in [
            // A commit is reviewed against the index at the moment it runs, alone.
            "git add src/a && git commit -m fix",
            "git status && git commit -m fix",
            // Broad or forced staging keeps its own preview path.
            "git add . && git diff --cached",
            "git add -A && git status",
            "git add --force src/a && git status",
            // Only `&&` between plain literal commands.
            "git add src/a; git status",
            "git add src/a || git status",
            "git add src/a && git status | cat",
            "git add src/a && git diff > staged.diff",
            "git add src/a && (git status)",
            // The companions must be read-only Git inspections.
            "git add src/a && git diff --output=/tmp/x",
            "git add src/a && git diff --ext-diff",
            "git add src/a && git add src/b",
            "git add src/a && git stash",
            "git add src/a && rm -rf build",
            "cd repo && git add src/a",
            "git add src/a && git -c core.pager=x diff",
        ] {
            assert!(classify(command).is_err(), "{command}");
        }
    }

    #[test]
    fn windows_literals_keep_paths_and_reject_expansions_or_compounds() {
        for (dialect, command, directory) in [
            (
                ShellDialect::Cmd,
                r#""C:\Program Files\Git\cmd\git.exe" -C "C:\用户\repo & data" add -A"#,
                r"C:\用户\repo & data",
            ),
            (
                ShellDialect::PowerShell,
                r#"& 'C:\Program Files\Git\cmd\git.exe' -C 'C:\用户\repo''s $data' commit -m 'fix'"#,
                r"C:\用户\repo's $data",
            ),
        ] {
            let plan = classify_in(command, dialect).unwrap().unwrap();
            assert_eq!(plan.git[2], directory);
        }
        for (dialect, command) in [
            (ShellDialect::Cmd, r"git -C %REPO% add -A"),
            (ShellDialect::Cmd, "git add . & git commit -m fix"),
            (ShellDialect::Cmd, "git add . ^& echo hidden"),
            (ShellDialect::PowerShell, "git -C $repo add -A"),
            (ShellDialect::PowerShell, "git add .; git commit -m fix"),
            (ShellDialect::PowerShell, "git commit -am fix"),
            (ShellDialect::PowerShell, "git add --% -A"),
        ] {
            assert!(classify_in(command, dialect).is_err(), "{command}");
        }
        for dialect in [ShellDialect::Cmd, ShellDialect::PowerShell] {
            assert!(classify_in("git status", dialect).unwrap().is_none());
            assert!(classify_in("  git add -A\r\n", dialect).unwrap().is_some());
            assert!(classify_in("echo hello", dialect).unwrap().is_none());
            assert!(classify_in("echo git add -A", dialect).unwrap().is_none());
            assert!(classify_in("git log --grep git add", dialect)
                .unwrap()
                .is_none());
        }
    }

    #[tokio::test]
    async fn native_probes_preserve_spaces_unicode_and_shell_metacharacters() {
        let root = tempfile::Builder::new()
            .prefix("git argv ' & $ 中文 ")
            .tempdir()
            .unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("用户 & 文件.txt"), "user work").unwrap();
        git(root.path(), &["add", "--", "用户 & 文件.txt"]);
        let path = root.path().to_str().unwrap();
        let commands = [
            (
                ShellDialect::Cmd,
                format!("git -C \"{path}\" commit -m fix"),
            ),
            (
                ShellDialect::PowerShell,
                format!("& git -C '{}' commit -m fix", path.replace('\'', "''")),
            ),
        ];
        for (dialect, command) in commands {
            let plan = classify_in(&command, dialect).unwrap().unwrap();
            let review = inspect(&crate::world::LocalShell, &plan, root.path())
                .await
                .unwrap()
                .unwrap();
            assert!(review.summary.contains("用户 & 文件.txt"));
        }
    }

    fn git(root: &Path, argv: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .args(argv)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn an_ambiguous_root_path_cannot_review_a_different_repository() {
        let temp = tempfile::tempdir().unwrap();
        let ordinary = temp.path().join("repo");
        let unusual = temp.path().join("repo\n");
        for root in [&ordinary, &unusual] {
            std::fs::create_dir(root).unwrap();
            git(root, &["init", "-q"]);
        }
        std::fs::write(unusual.join("user.txt"), "existing work").unwrap();
        git(&unusual, &["add", "user.txt"]);
        let plan = classify("git commit -m fix").unwrap().unwrap();
        let error = inspect(&crate::world::LocalShell, &plan, &unusual)
            .await
            .unwrap_err();
        assert!(error.contains("ambiguous root"), "{error}");
    }

    #[tokio::test]
    async fn bulk_preview_includes_changed_submodule_heads() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        let child = root.path().join("child");
        std::fs::create_dir(&child).unwrap();
        git(&child, &["init", "-q"]);
        let commit = [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--no-verify",
            "-qm",
            "baseline",
        ];
        std::fs::write(child.join("file"), "one").unwrap();
        git(&child, &["add", "file"]);
        git(&child, &commit);
        git(root.path(), &["add", "child"]);
        git(root.path(), &commit);
        let plan = classify("git add -A").unwrap().unwrap();
        let before = inspect(&crate::world::LocalShell, &plan, root.path())
            .await
            .unwrap()
            .unwrap();
        std::fs::write(child.join("file"), "two").unwrap();
        git(&child, &["add", "file"]);
        git(&child, &commit);
        let after = inspect(&crate::world::LocalShell, &plan, root.path())
            .await
            .unwrap()
            .unwrap();
        assert!(after.summary.contains("child"), "{}", after.summary);
        assert_ne!(before.fingerprint, after.fingerprint);
    }

    #[tokio::test]
    async fn one_staged_change_in_an_index_larger_than_the_probe_limit_is_reviewable() {
        use std::io::{Seek, Write};
        use std::process::{Command, Stdio};

        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("changed.txt"), "baseline").unwrap();
        git(root.path(), &["add", "--", "changed.txt"]);
        let blob = Command::new("git")
            .current_dir(root.path())
            .args(["rev-parse", ":changed.txt"])
            .output()
            .unwrap();
        assert!(blob.status.success());
        let blob = String::from_utf8(blob.stdout).unwrap();
        let padding = "x".repeat(180);
        let mut entries = tempfile::tempfile().unwrap();
        for n in 0..10_000 {
            writeln!(entries, "100644 {}\t{padding}-{n}.txt", blob.trim()).unwrap();
        }
        entries.rewind().unwrap();
        let populated = Command::new("git")
            .current_dir(root.path())
            .args(["update-index", "--index-info"])
            .stdin(Stdio::from(entries))
            .output()
            .unwrap();
        assert!(populated.status.success(), "{:?}", populated.stderr);
        git(
            root.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--no-verify",
                "-qm",
                "baseline",
            ],
        );
        std::fs::write(root.path().join("changed.txt"), "updated").unwrap();
        git(root.path(), &["add", "--", "changed.txt"]);
        let listing = Command::new("git")
            .current_dir(root.path())
            .args(["ls-files", "--stage", "-z"])
            .output()
            .unwrap();
        assert!(listing.status.success());
        assert!(listing.stdout.len() > LIMIT);

        let plan = classify("git commit -m fix").unwrap().unwrap();
        let review = inspect(&crate::world::LocalShell, &plan, root.path())
            .await
            .unwrap()
            .unwrap();
        assert!(
            review.summary.contains("1 staged entries"),
            "{}",
            review.summary
        );
        assert!(
            review.summary.ends_with("M \"changed.txt\""),
            "{}",
            review.summary
        );
    }

    #[tokio::test]
    async fn actual_index_is_read_only_and_blob_changes_invalidate_review() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("user.txt"), "user work").unwrap();
        git(root.path(), &["add", "--", "user.txt"]);
        std::fs::create_dir(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("src/a.rs"), "new code").unwrap();
        let index = root.path().join(".git/index");
        let before = std::fs::read(&index).unwrap();
        let shell = crate::world::LocalShell;
        let plan = classify("git commit -m fix").unwrap().unwrap();
        let first = inspect(&shell, &plan, root.path()).await.unwrap().unwrap();
        assert!(first.summary.contains("user.txt"));
        let from_child = inspect(&shell, &plan, &root.path().join("src"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            first, from_child,
            "child cwd must still review the entire index"
        );
        let child_plan = classify("git -C src commit -m fix").unwrap().unwrap();
        assert_eq!(
            Some(first.clone()),
            inspect(&shell, &child_plan, root.path()).await.unwrap()
        );
        assert!(!first.summary.contains("src/a.rs"));
        assert_eq!(before, std::fs::read(&index).unwrap());
        assert_eq!(
            Some(first.clone()),
            inspect(&shell, &plan, root.path()).await.unwrap()
        );
        let file = classify("git add -- src/a.rs").unwrap().unwrap();
        assert!(inspect(&shell, &file, root.path()).await.unwrap().is_none());
        let directory = classify("git add -- src").unwrap().unwrap();
        assert!(inspect(&shell, &directory, root.path())
            .await
            .unwrap()
            .is_some());
        assert_eq!(before, std::fs::read(&index).unwrap());
        std::fs::write(root.path().join("user.txt"), "changed user work").unwrap();
        git(root.path(), &["add", "--", "user.txt"]);
        assert_ne!(
            first.fingerprint,
            inspect(&shell, &plan, root.path())
                .await
                .unwrap()
                .unwrap()
                .fingerprint
        );
        std::fs::write(root.path().join(".gitignore"), "ignored/\n").unwrap();
        std::fs::create_dir(root.path().join("ignored")).unwrap();
        std::fs::write(root.path().join("ignored/secret.txt"), "local only").unwrap();
        let forced_directory = classify("git add -f ignored").unwrap().unwrap();
        assert!(inspect(&shell, &forced_directory, root.path())
            .await
            .is_err());
        let forced_file = classify("git add -f -- ignored/secret.txt")
            .unwrap()
            .unwrap();
        assert!(inspect(&shell, &forced_file, root.path())
            .await
            .unwrap()
            .is_none());
        let forced = classify("git add -f .").unwrap().unwrap();
        assert!(inspect(&shell, &forced, root.path()).await.is_err());
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use crate::world::{Exit, Process, SpawnError};
    use async_trait::async_trait;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    struct FakeProcess {
        oversized: bool,
        exit_code: Option<i32>,
        killed: AtomicBool,
    }
    #[async_trait]
    impl Process for FakeProcess {
        async fn next_chunk(&self) -> Option<Chunk> {
            if self.oversized {
                Some(Chunk::Stdout(vec![b'x'; LIMIT + 1]))
            } else if self.exit_code.is_some() {
                None
            } else {
                std::future::pending().await
            }
        }
        async fn wait(&self) -> Result<Exit, String> {
            match self.exit_code {
                Some(code) => Ok(Exit {
                    code: Some(code),
                    signal: None,
                }),
                None => std::future::pending().await,
            }
        }
        async fn kill(&self) {
            self.killed.store(true, Ordering::SeqCst);
        }
    }
    struct NoDirectShell;
    #[async_trait]
    impl Shell for NoDirectShell {
        fn describe(&self) -> String {
            "unsupported remote world".into()
        }
        async fn spawn(&self, _: &str, _: &SpawnOptions) -> Result<Arc<dyn Process>, SpawnError> {
            panic!("no shell/local fallback")
        }
    }
    #[tokio::test]
    async fn unsupported_world_fails_closed_without_shell_fallback() {
        let plan = classify("git commit -m fix").unwrap().unwrap();
        let error = inspect(&NoDirectShell, &plan, Path::new("/remote/repo"))
            .await
            .unwrap_err();
        assert!(
            error.contains("does not support direct program execution"),
            "{error}"
        );
    }
    struct FakeShell(Arc<FakeProcess>);
    #[async_trait]
    impl Shell for FakeShell {
        fn describe(&self) -> String {
            "remote test world".into()
        }
        async fn spawn(&self, _: &str, _: &SpawnOptions) -> Result<Arc<dyn Process>, SpawnError> {
            panic!("inspection must never use shell source")
        }
        async fn spawn_program(
            &self,
            program: &str,
            arguments: &[String],
            options: &SpawnOptions,
        ) -> Result<Arc<dyn Process>, SpawnError> {
            assert_eq!(program, "git");
            assert!(arguments.iter().any(|arg| arg == "core.fsmonitor=false"));
            assert_eq!(options.cwd.as_deref(), Some(Path::new("/remote/repo")));
            assert!(options
                .env
                .contains(&("GIT_OPTIONAL_LOCKS".into(), "0".into())));
            Ok(self.0.clone())
        }
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn staged_diff_usage_error_suggests_upgrading_git() {
        let shell = FakeShell(Arc::new(FakeProcess {
            oversized: false,
            exit_code: Some(129),
            killed: AtomicBool::new(false),
        }));
        let plan = classify("git commit -m fix").unwrap().unwrap();
        let error = probe(
            &shell,
            &plan,
            Path::new("/remote/repo"),
            &args(&["diff", "--cached", "--ita-invisible-in-index"]),
            false,
        )
        .await
        .unwrap_err();
        assert!(error.contains("upgrade Git"), "{error}");
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn remote_inspection_times_out_and_kills_without_local_fallback() {
        for oversized in [false, true] {
            let process = Arc::new(FakeProcess {
                oversized,
                exit_code: None,
                killed: AtomicBool::new(false),
            });
            let plan = classify("git commit -m fix").unwrap().unwrap();
            let error = inspect(
                &FakeShell(process.clone()),
                &plan,
                Path::new("/remote/repo"),
            )
            .await
            .unwrap_err();
            assert!(
                error.contains(if oversized { "limit" } else { "timed out" }),
                "{error}"
            );
            assert!(process.killed.load(Ordering::SeqCst));
        }
    }
}
