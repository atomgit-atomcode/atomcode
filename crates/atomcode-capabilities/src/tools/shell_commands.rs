//! Every command a shell line runs, however it is wrapped.
//!
//! The approval checks used to split a line on `; && || |` and read the first
//! word of each piece, so `(rm -rf X)`, `for … do rm -rf X; done` and
//! `exec rm -rf X` were not recognised as `rm` and ran without asking. This
//! walks the parsed line instead: groups, loops, conditions, substitutions and
//! function bodies, then through the programs that only start another one
//! (`exec`, `nohup`, `xargs`, `find -exec`, `bash -c '…'`, `eval`).
//!
//! What it cannot see is what a line does not say: a script file, a program in
//! another language, a name held in a variable. This is not a sandbox.

/// Stands in for an operand only known when the line runs. A `$` word, so the
/// target scan treats it like any other expansion it cannot resolve.
const RUNTIME_OPERAND: &str = "$ARGS";
const MAX_DEPTH: usize = 6;
const MAX_COMMANDS: usize = 512;

#[derive(Debug, Default)]
pub(crate) struct ShellCommands {
    /// One command each, its program named by basename with quoting removed;
    /// arguments keep the quoting they were written with.
    pub commands: Vec<String>,
    /// Shell source handed to another shell (`bash -c '…'`, `eval`, `trap`).
    pub scripts: Vec<String>,
}

/// Programs that run the command given in their arguments: the options that
/// take a separate value, and how many operands come before that command.
fn wrapper(name: &str) -> Option<(&'static [&'static str], usize)> {
    Some(match name {
        "sudo" => (
            &[
                "-u", "-g", "-h", "-p", "-C", "-T", "-r", "-t", "-D", "-R", "--user", "--group",
            ],
            0,
        ),
        "doas" => (&["-u", "-C"], 0),
        "env" => (&["-u", "-C", "--unset", "--chdir"], 0),
        "timeout" => (&["-s", "-k", "--signal", "--kill-after"], 1),
        "nice" => (&["-n", "--adjustment"], 0),
        "ionice" => (&["-c", "-n", "--class", "--classdata"], 0),
        "stdbuf" => (&["-i", "-o", "-e", "--input", "--output", "--error"], 0),
        "time" => (&["-f", "-o", "--format", "--output"], 0),
        "exec" => (&["-a"], 0),
        "taskset" | "chrt" => (&[], 1),
        "xargs" => (
            &[
                "-I",
                "-n",
                "-P",
                "-L",
                "-d",
                "-a",
                "-s",
                "-E",
                "--max-args",
                "--max-procs",
                "--max-lines",
                "--delimiter",
                "--arg-file",
                "--max-chars",
            ],
            0,
        ),
        "command" | "builtin" | "nohup" | "setsid" | "busybox" => (&[], 0),
        _ => return None,
    })
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
    })
}

/// A word as the shell would pass it on, expansions left as written.
pub(crate) fn unquote(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars();
    let mut quote = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (Some('\''), _) => out.push(c),
            (Some(_), '\\') => match chars.next() {
                Some(next @ ('"' | '\\' | '$' | '`')) => out.push(next),
                Some('\n') => {}
                Some(next) => out.extend(['\\', next]),
                None => out.push('\\'),
            },
            (None, '\\') => match chars.next() {
                Some('\n') | None => {}
                Some(next) => out.push(next),
            },
            _ => out.push(c),
        }
    }
    out
}

/// Every command `source` runs. A line the parser cannot fully read still
/// yields the commands it did recognise, so a syntax slip never hides one.
pub(crate) fn shell_commands(source: &str) -> ShellCommands {
    let mut found = ShellCommands::default();
    visit(source, 0, &mut found);
    found
}

fn visit(source: &str, depth: usize, found: &mut ShellCommands) {
    if depth > MAX_DEPTH {
        return;
    }
    let Some(tree) = super::bash::parse_bash(source) else {
        return;
    };
    let bytes = source.as_bytes();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.kind() == "command" {
            let mut words = Vec::new();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "variable_assignment" || child.kind().ends_with("redirect") {
                    continue;
                }
                if let Ok(text) = child.utf8_text(bytes) {
                    words.push(text.to_string());
                }
            }
            expand(&words, depth, found);
        }
        for index in (0..node.child_count() as u32).rev() {
            if let Some(child) = node.child(index) {
                stack.push(child);
            }
        }
    }
}

fn script(source: String, depth: usize, found: &mut ShellCommands) {
    visit(&source, depth + 1, found);
    found.scripts.push(source);
}

fn expand(words: &[String], depth: usize, found: &mut ShellCommands) {
    let Some((first, args)) = words.split_first() else {
        return;
    };
    if depth > MAX_DEPTH || found.commands.len() >= MAX_COMMANDS {
        return;
    }
    let program = unquote(first);
    let name = program.rsplit('/').next().unwrap_or(&program).to_string();
    let line = |args: &[String]| {
        let mut line = name.clone();
        for arg in args {
            line.push(' ');
            line.push_str(arg);
        }
        line
    };
    found.commands.push(line(args));

    if let Some((valued, operands)) = wrapper(&name) {
        let mut index = 0;
        while index < args.len() {
            let arg = unquote(&args[index]);
            if valued.contains(&arg.as_str()) {
                index += 2;
            } else if arg.starts_with('-') || is_assignment(&arg) {
                index += 1;
            } else {
                break;
            }
        }
        let mut inner = args.get(index + operands..).unwrap_or_default().to_vec();
        if name == "xargs" && !inner.is_empty() {
            let placeholder = args[..index].iter().enumerate().find_map(|(at, arg)| {
                let arg = unquote(arg);
                match arg.strip_prefix("-I") {
                    Some("") => args.get(at + 1).map(|next| unquote(next)),
                    Some(token) => Some(token.to_string()),
                    None => (arg == "-i" || arg == "--replace").then(|| "{}".to_string()),
                }
            });
            match placeholder.filter(|token| !token.is_empty()) {
                Some(token) => {
                    for word in &mut inner {
                        *word = word.replace(&token, RUNTIME_OPERAND);
                    }
                }
                None => inner.push(RUNTIME_OPERAND.into()),
            }
        }
        expand(&inner, depth + 1, found);
        return;
    }
    match name.as_str() {
        "bash" | "sh" | "zsh" | "dash" | "ash" | "ksh" => {
            let mut index = 0;
            while index < args.len() {
                let arg = unquote(&args[index]);
                if arg == "-o" || arg == "+o" || arg == "-O" || arg == "--rcfile" {
                    index += 2;
                } else if !arg.starts_with("--") && arg.starts_with('-') && arg.contains('c') {
                    // Options may still follow (`bash -c -e '…'`).
                    if let Some(source) = args[index + 1..].iter().find(|a| !a.starts_with('-')) {
                        script(unquote(source), depth, found);
                    }
                    break;
                } else if arg.starts_with('-') {
                    index += 1;
                } else {
                    break;
                }
            }
        }
        "eval" => {
            let source: Vec<_> = args.iter().map(|arg| unquote(arg)).collect();
            script(source.join(" "), depth, found);
        }
        "trap" => {
            if let Some(action) = args.iter().find(|arg| !arg.starts_with('-')) {
                script(unquote(action), depth, found);
            }
        }
        "find" => {
            let roots: Vec<String> = args
                .iter()
                .skip_while(|arg| matches!(arg.as_str(), "-H" | "-L" | "-P"))
                .take_while(|arg| !arg.starts_with(['-', '(', '!', '\\']))
                .cloned()
                .collect();
            let mut rest = args;
            while let Some(at) = rest
                .iter()
                .position(|arg| matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir"))
            {
                rest = &rest[at + 1..];
                let end = rest
                    .iter()
                    .position(|arg| matches!(unquote(arg).as_str(), ";" | "+"))
                    .unwrap_or(rest.len());
                // `{}` is something under one of the roots: name the roots.
                let mut inner = Vec::new();
                for word in &rest[..end] {
                    if unquote(word) == "{}" && !roots.is_empty() {
                        inner.extend(roots.iter().cloned());
                    } else {
                        inner.push(word.clone());
                    }
                }
                expand(&inner, depth + 1, found);
                rest = &rest[end..];
            }
        }
        "git" => {
            // `git -C dir push` is `git push`.
            let mut index = 0;
            while index < args.len() && args[index].starts_with('-') {
                index += if matches!(
                    args[index].as_str(),
                    "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace"
                ) {
                    2
                } else {
                    1
                };
            }
            if index > 0 && index < args.len() {
                found.commands.push(line(&args[index..]));
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_found_inside_whatever_wraps_it() {
        for line in [
            "(rm -rf X)",
            "{ rm -rf X; }",
            "if true; then rm -rf X; fi",
            "for i in 1; do rm -rf X; done",
            "while read f; do rm -rf X; done",
            "! rm -rf X",
            "echo $(rm -rf X)",
            "echo \"`rm -rf X`\"",
            "f() { rm -rf X; }; f",
            "exec rm -rf X",
            "nohup setsid rm -rf X &",
            "FOO=1 env -u A B=2 rm -rf X",
            "timeout -k 1 5 rm -rf X",
            "stdbuf -oL rm -rf X",
            "bash -o pipefail -ec 'cd /; rm -rf X'",
            "eval \"rm -rf X\"",
            "trap 'rm -rf X' EXIT",
            "r''m -rf X",
            "\\rm -rf X",
            "/bin/rm -rf X",
            "find X -name a -exec rm -rf {} \\;",
        ] {
            let found = shell_commands(line).commands;
            assert!(found.iter().any(|c| c == "rm -rf X"), "{line}: {found:?}");
        }
    }

    #[test]
    fn text_that_only_mentions_a_command_is_not_one() {
        for line in [
            "echo '(rm -rf X)'",
            "git commit -m \"then rm -rf X\"",
            "# rm -rf X",
        ] {
            let found = shell_commands(line).commands;
            assert!(
                !found.iter().any(|c| c.starts_with("rm ")),
                "{line}: {found:?}"
            );
        }
    }

    #[test]
    fn operands_known_only_at_run_time_are_marked() {
        let found = |line| shell_commands(line).commands;
        assert!(found("ls | xargs rm").contains(&"rm $ARGS".to_string()));
        assert!(found("ls | xargs -I{} cp {} out/").contains(&"cp $ARGS out/".to_string()));
        assert!(found("ls | xargs -I % rm %").contains(&"rm $ARGS".to_string()));
        assert!(found("git -C sub push origin").contains(&"git push origin".to_string()));
    }

    #[test]
    fn nesting_is_bounded() {
        let mut line = "rm x".to_string();
        for _ in 0..40 {
            line = format!("eval {line}");
        }
        assert!(shell_commands(&line).commands.len() <= MAX_COMMANDS);
    }
}
