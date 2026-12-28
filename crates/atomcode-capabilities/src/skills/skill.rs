//! A loaded skill: a markdown template with optional YAML-ish frontmatter, plus the
//! argument/variable substitution engine. Ported from production `skill.rs`.
//!
//! `expand` runs `` !`command` `` blocks through a shell when the skill has the
//! authority to ([`super::authority`]). Otherwise the block stays as it is written: the
//! model reads it, and running it is then an ordinary, approvable tool call.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;

use pulldown_cmark::{Event, Parser};

use super::authority::SkillAuthority;

use atomcode_kernel::agent::ArgsRequirement;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoLoad {
    #[default]
    Unspecified,
    Debugging,
    BrowserUse,
    /// The person says to start building what was designed ("按方案开始实现").
    /// Opt-in only: no skill is ever guessed into this category by name.
    Implementation,
    Never,
}

#[derive(Clone, Debug)]
pub struct Skill {
    pub name: String,
    /// Optional human-readable title; never used for resolution or invocation.
    pub display_name: Option<String>,
    pub description: String,
    /// The template body (everything after the frontmatter block).
    pub template: String,
    /// Tools the host may preauthorize during the invocation's turn. Not an
    /// exclusive tool list; the host's permission rules and security gates still apply.
    pub allowed_tools: Vec<String>,
    /// If false (`user-invocable: false` in frontmatter), hidden from the `/` menu;
    /// the model can still auto-invoke it. Absent → true.
    pub user_invocable: bool,
    /// Static automatic loading policy, independent of manual invocation.
    pub auto_load: AutoLoad,
    /// Whether the disk declared an argument requirement for this skill. The
    /// default is `Unspecified`, which preserves legacy command behaviour
    /// exactly: a front matter without `args:` neither routes a front end to a
    /// completion path nor forces one onto a required path.
    pub args_requirement: ArgsRequirement,
    /// Directory containing the skill file (for `${CLAUDE_SKILL_DIR}`).
    pub skill_dir: PathBuf,
    pub source_path: PathBuf,
    /// Approval fingerprint of the file this was parsed from, as read.
    pub content_hash: String,
    /// Whether it may run its snippets and preauthorize tools.
    pub authority: SkillAuthority,
}

impl Skill {
    /// Human-facing discovery text, retaining the canonical name separately.
    pub fn summary(&self) -> String {
        match self.display_name.as_deref() {
            Some(title) if self.description.is_empty() => title.to_string(),
            Some(title) => format!("{title} · {}", self.description),
            None => self.description.clone(),
        }
    }

    /// Substitute arguments + variables into the template:
    /// `$ARGUMENTS[N]` / `$N` (positional), `$ARGUMENTS` (all; appended if absent),
    /// `${CLAUDE_SESSION_ID}`, `${CLAUDE_SKILL_DIR}`, and `` !`cmd` `` (shell pre-exec).
    pub fn expand(&self, arguments: &str, session_id: &str) -> String {
        self.expand_inner(arguments, session_id, true)
    }

    /// Whether the skill asks for more than being read.
    pub fn wants_authority(&self) -> bool {
        !self.allowed_tools.is_empty() || shell_snippets(&self.template).next().is_some()
    }

    /// The commands its `` !`…` `` blocks would run, for a person to look at.
    pub fn shell_snippets(&self) -> Vec<&str> {
        shell_snippets(&self.template)
            .map(|(_, command)| command)
            .collect()
    }

    fn expand_inner(&self, arguments: &str, session_id: &str, run_shell: bool) -> String {
        let positional: Vec<&str> = arguments.split_whitespace().collect();
        let skill_dir = self.skill_dir.to_string_lossy();

        // Substitution order is a SECURITY boundary:
        //   1. Locate shell snippets in the original template, as `trust` does.
        //   2. Substitute trusted variables in each snippet before running it.
        //   3. ARGUMENTS (untrusted — a prompt-injected model can call `use_skill`
        //      with arbitrary args) are substituted LAST, so an argument value
        //      containing `!`rm -rf …`` (or `$1`) is inserted as literal text and can
        //      never introduce/fill a shell block → no command injection via args.
        // This matches the engine's existing rule that a substituted value is emitted
        // literally and never re-scanned; only the trusted template's blocks execute.
        let substitute = |text: &str| {
            text.replace("${CLAUDE_SESSION_ID}", session_id)
                .replace("${CLAUDE_SKILL_DIR}", skill_dir.as_ref())
        };
        let shell_expanded = if run_shell {
            expand_shell_injections(&self.template, &self.authority, substitute)
        } else {
            substitute(&self.template)
        };

        // SINGLE left-to-right pass: each substitution's value is emitted literally and
        // never re-scanned — so an argument that itself contains `$1` is NOT re-expanded.
        let t = shell_expanded.as_str();
        let mut result = String::with_capacity(t.len());
        let mut i = 0;
        while i < t.len() {
            let rest = &t[i..];
            if let Some((value, len)) =
                match_substitution(rest, &positional, arguments, session_id, skill_dir.as_ref())
            {
                result.push_str(value);
                i += len;
            } else {
                let ch = rest.chars().next().unwrap();
                result.push(ch);
                i += ch.len_utf8();
            }
        }
        // A template with no `$ARGUMENTS` token at all still gets the full args
        // appended — as literal text, never shell-expanded (the shell pass already ran
        // on the template above, so args here can't inject).
        if !self.template.contains("$ARGUMENTS") && !arguments.trim().is_empty() {
            result = format!("{}\n\nARGUMENTS: {}", result.trim_end(), arguments);
        }
        result
    }

    /// [`expand`](Self::expand) plus, for directory-style skills, a `<system-reminder>`
    /// naming the skill's install directory (so bundled `scripts/`/`references/` resolve
    /// correctly). Mirrors core `Skill::expand_for_injection`.
    pub fn expand_for_injection(&self, arguments: &str, session_id: &str) -> String {
        let body = self.expand(arguments, session_id);
        match self.bundled_resource_note() {
            Some(note) => format!("{note}\n\n{body}"),
            None => body,
        }
    }

    /// Static auto-loading never executes shell snippets or supplies guessed args.
    pub fn expand_static_for_injection(&self, session_id: &str) -> Result<String, &'static str> {
        if shell_snippets(&self.template).next().is_some() {
            return Err("dynamic_shell");
        }
        if self.args_requirement == ArgsRequirement::Required
            || self.template.contains("$ARGUMENTS")
            || self
                .template
                .as_bytes()
                .windows(2)
                .any(|pair| pair[0] == b'$' && pair[1].is_ascii_digit())
        {
            return Err("arguments_required");
        }
        if self.template.len() > 12 * 1024 {
            return Err("body_budget");
        }
        let body = self.expand_inner("", session_id, false);
        let content = match self.bundled_resource_note() {
            Some(note) => format!("{note}\n\n{body}"),
            None => body,
        };
        if content.len() > 16 * 1024 {
            return Err("body_budget");
        }
        Ok(content)
    }

    /// A `<system-reminder>` naming the skill's install directory, emitted only for
    /// directory-style skills (source file literally `SKILL.md`) — those own a dedicated
    /// folder that can bundle `scripts/`/`references/`. Single-file `.md` skills share a
    /// skills folder, so the note would point at the wrong (shared) directory.
    fn bundled_resource_note(&self) -> Option<String> {
        if self.source_path.file_name().and_then(|n| n.to_str()) != Some("SKILL.md") {
            return None;
        }
        let dir = display_skill_dir(&self.skill_dir.to_string_lossy(), cfg!(windows));
        Some(format!(
            "<system-reminder>\n\
             This skill is installed at: {dir}\n\
             Any files it references (e.g. `scripts/…`, `references/…`, templates) live \
             UNDER that directory, NOT the current working directory. Resolve every \
             relative path in this skill against the skill directory above — for a \
             bundled script, run it by its absolute path under that directory. Do not \
             search the project / working directory for these files.\n\
             </system-reminder>"
        ))
    }
}

/// Format a skill directory for the base-dir note (see `bundled_resource_note`). On
/// Windows, convert `\` → `/` so the path works uniformly across read_file/Python/Git
/// Bash (a raw backslash path breaks when bash treats `\U`/`\s` as escapes). Windows
/// separators are always `\` and filenames can't contain `\`, so the replace is lossless.
/// On Unix, `\` is a legal filename char, so leave it. Note-text only — never used for IO.
fn display_skill_dir(raw: &str, is_windows: bool) -> String {
    if is_windows {
        raw.replace('\\', "/")
    } else {
        raw.to_string()
    }
}

/// Match a substitution token at the START of `rest`; returns `(replacement, consumed)`.
/// Longest-token-first; only DEFINED positional indices substitute (others stay literal,
/// matching production). `$N` consumes a maximal digit run (so `$10` ≠ `$1` + `0`).
fn match_substitution<'a>(
    rest: &str,
    positional: &[&'a str],
    arguments: &'a str,
    session_id: &'a str,
    skill_dir: &'a str,
) -> Option<(&'a str, usize)> {
    if let Some(after) = rest.strip_prefix("$ARGUMENTS[") {
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() && after[digits.len()..].starts_with(']') {
            if let Ok(n) = digits.parse::<usize>() {
                if n < positional.len() {
                    return Some((positional[n], "$ARGUMENTS[".len() + digits.len() + 1));
                }
            }
        }
        return None; // malformed / out-of-range → literal
    }
    if rest.starts_with("${CLAUDE_SESSION_ID}") {
        return Some((session_id, "${CLAUDE_SESSION_ID}".len()));
    }
    if rest.starts_with("${CLAUDE_SKILL_DIR}") {
        return Some((skill_dir, "${CLAUDE_SKILL_DIR}".len()));
    }
    if rest.starts_with("$ARGUMENTS") {
        return Some((arguments, "$ARGUMENTS".len()));
    }
    if let Some(after) = rest.strip_prefix('$') {
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() {
            if let Ok(n) = digits.parse::<usize>() {
                if n < positional.len() {
                    return Some((positional[n], 1 + digits.len()));
                }
            }
        }
    }
    None
}

/// A single-backtick Markdown code span prefixed by an unescaped `!`.
/// Source offsets keep the shell text intact and exclude fenced code and examples
/// inside other code spans (including Rust's `//!` and `#!` comment markers).
fn shell_snippets(template: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    let markdown = template
        .contains("!`")
        .then(|| Parser::new(template).into_offset_iter());
    markdown.into_iter().flatten().filter_map(|(event, range)| {
        if !matches!(event, Event::Code(_)) {
            return None;
        }
        let start = range.start.checked_sub(1)?;
        let command = template.get(start..range.end)?.strip_prefix("!`")?;
        let command = command.strip_suffix('`')?;
        if command.starts_with('`') || command.trim().is_empty() {
            return None;
        }
        let escapes = template.as_bytes()[..start]
            .iter()
            .rev()
            .take_while(|&&byte| byte == b'\\')
            .count();
        (escapes % 2 == 0).then_some((start..range.end, command))
    })
}

fn skill_trust_hash(content: &str, template: &str) -> String {
    let hash = crate::project_trust::digest(content.as_bytes());
    let mut rest = template;
    // Older approvals saw the results of a plain delimiter search. Keep them
    // only when every command the Markdown parser finds was shown in that order.
    let mut previously_shown = std::iter::from_fn(|| {
        let (_, after_start) = rest.split_once("!`")?;
        let (command, after_end) = after_start.split_once('`')?;
        rest = after_end;
        Some(command)
    });
    if shell_snippets(template).all(|(_, command)| previously_shown.any(|old| old == command)) {
        hash
    } else {
        crate::project_trust::digest(format!("skill-markdown-v1:{hash}").as_bytes())
    }
}

/// Replace each `` !`cmd` `` with the command's trimmed stdout (sh -c). A command
/// `authority` does not allow stays as written.
///
/// One pass, left to right, over the TEMPLATE. A command's output is copied out and
/// never looked at again: it is whatever the command printed — a file of the
/// repository, a commit message — and must not be able to supply the next command.
fn expand_shell_injections(
    template: &str,
    authority: &SkillAuthority,
    substitute: impl Fn(&str) -> String,
) -> String {
    let mut result = String::with_capacity(template.len());
    let mut end = 0;
    for (range, command) in shell_snippets(template) {
        result.push_str(&substitute(&template[end..range.start]));
        let command = substitute(command);
        if authority.may_run(&command) {
            result.push_str(&run_shell_command(&command, authority.project()));
        } else {
            result.push_str("!`");
            result.push_str(&command);
            result.push('`');
        }
        end = range.end;
    }
    result.push_str(&substitute(&template[end..]));
    result
}

/// How long one `` !`command` `` may hold up the message it is part of.
const SNIPPET_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The shell a snippet runs in: on Windows the bash the bash tool uses, which is rarely
/// on `PATH`, or `cmd.exe` without one.
fn snippet_shell(cmd: &str) -> Command {
    #[cfg(windows)]
    {
        #[cfg(feature = "tools")]
        if let Some(bash) = crate::tools::bash::detect_windows_bash() {
            let mut command = Command::new(bash);
            command.arg("-c").arg(cmd);
            return command;
        }
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("cmd.exe");
        command.arg("/C").raw_arg(cmd);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new("sh");
        command.arg("-c").arg(cmd);
        command
    }
}

/// What a snippet printed. A Windows program may write in the console's own encoding.
fn printed(bytes: &[u8]) -> String {
    #[cfg(all(windows, feature = "tools"))]
    return crate::tools::bash::decode_output(bytes);
    #[cfg(not(all(windows, feature = "tools")))]
    return String::from_utf8_lossy(bytes).into_owned();
}

fn run_shell_command(cmd: &str, project: Option<&Path>) -> String {
    run_shell_command_within(cmd, project, SNIPPET_LIMIT)
}

fn run_shell_command_within(
    cmd: &str,
    project: Option<&Path>,
    limit: std::time::Duration,
) -> String {
    let mut command = snippet_shell(cmd);
    if let Some(project) = project {
        command.current_dir(crate::pathnorm::strip_verbatim_path(project));
    }
    #[cfg(unix)]
    crate::process_utils::apply_utf8_locale_env_sync(&mut command);
    // No console-window flash when run from a console-less daemon (mirrors core's
    // skill runner); no-op off Windows.
    crate::process_utils::suppress_console_window_sync(&mut command);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return format!("[error: {e}]"),
    };
    #[cfg(any(unix, windows))]
    let group = child.id();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(child.wait_with_output());
    });
    let output = match finished.recv_timeout(limit) {
        Ok(output) => output,
        Err(_) => {
            // SAFETY: `killpg` takes two integers and touches no memory; the command
            // leads its own group and the thread above has not finished waiting for it.
            #[cfg(unix)]
            unsafe {
                libc::killpg(group as i32, libc::SIGKILL)
            };
            #[cfg(windows)]
            crate::process_utils::taskkill_tree(group);
            return format!("[stopped: still running after {} s]", limit.as_secs());
        }
    };
    match output {
        Ok(out) => {
            let mut s = printed(&out.stdout);
            if !out.status.success() {
                let stderr = printed(&out.stderr);
                if !stderr.trim().is_empty() {
                    s.push('\n');
                    s.push_str(stderr.trim());
                }
            }
            s.trim_end().to_string()
        }
        Err(e) => format!("[error: {e}]"),
    }
}

// ── Frontmatter + parsing ────────────────────────────────────────────────────

struct Frontmatter {
    name: Option<String>,
    display_name: Option<String>,
    description: String,
    allowed_tools: Vec<(String, usize)>,
    tools_error: Option<String>,
    /// One-based line of the declaration that produced `tools_error`.
    tools_error_line: Option<usize>,
    /// One-based line of `name:`, when the file declares one.
    name_line: Option<usize>,
    /// One-based line of `display-name:`, when the file declares one.
    display_name_line: Option<usize>,
    /// If false (`user-invocable: false`), hidden from the `/` menu — the model can
    /// still auto-invoke. Absent → true.
    user_invocable: bool,
    auto_load: AutoLoad,
    auto_load_error: Option<String>,
    /// One-based line of the declaration that produced `auto_load_error`.
    auto_load_error_line: Option<usize>,
    /// Whether the front matter declared `args: required|optional|none`. The
    /// default `Unspecified` keeps a legacy skill's behaviour unchanged.
    args_requirement: ArgsRequirement,
    /// When present, a diagnostic about a malformed `args:` value — reported
    /// through the same `tools_error` slot as a bad `allowed-tools` list, so
    /// the loader's single diagnostic path carries it out.
    args_error: Option<String>,
    /// One-based line of the declaration that produced `args_error`.
    args_error_line: Option<usize>,
}

impl Default for Frontmatter {
    fn default() -> Self {
        Self {
            name: None,
            display_name: None,
            description: String::new(),
            allowed_tools: Vec::new(),
            tools_error: None,
            tools_error_line: None,
            name_line: None,
            display_name_line: None,
            user_invocable: true,
            auto_load: AutoLoad::Unspecified,
            auto_load_error: None,
            auto_load_error_line: None,
            args_requirement: ArgsRequirement::Unspecified,
            args_error: None,
            args_error_line: None,
        }
    }
}

fn fm_value(s: &str) -> String {
    // Strip a surrounding pair of double OR single quotes (production parity).
    s.trim().trim_matches('"').trim_matches('\'').to_string()
}

fn without_yaml_comment(value: &str) -> &str {
    let mut quote = None;
    let mut previous_space = true;
    for (index, ch) in value.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch == '#' && previous_space {
            return value[..index].trim_end();
        }
        previous_space = ch.is_whitespace();
    }
    value
}

/// Split a scalar/inline tool list while keeping command patterns and quoted
/// entries intact. A malformed list must not degrade into a bare `Bash` grant.
fn tool_list(value: &str) -> Result<Vec<String>, String> {
    let value = without_yaml_comment(value).trim();
    let inline_list = value.starts_with('[');
    let value = if inline_list {
        value
            .strip_prefix('[')
            .and_then(|v| v.strip_suffix(']'))
            .ok_or("unclosed allowed-tools list")?
    } else {
        value
    };
    let mut out = Vec::new();
    let mut token = String::new();
    let mut depth = 0usize;
    let mut quote = None;
    for ch in value.chars() {
        if let Some(q) = quote {
            token.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                token.push(ch);
            }
            '(' => {
                depth += 1;
                token.push(ch);
            }
            ')' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or("unbalanced allowed-tools pattern")?;
                token.push(ch);
            }
            ch if depth == 0 && (ch == ',' || (!inline_list && ch.is_whitespace())) => {
                if !token.trim().is_empty() {
                    out.push(fm_value(&token));
                    token.clear();
                } else if inline_list {
                    return Err("empty allowed-tools list entry".into());
                }
            }
            _ => token.push(ch),
        }
    }
    if quote.is_some() || depth != 0 {
        return Err("unclosed allowed-tools pattern or quote".into());
    }
    if !token.trim().is_empty() {
        out.push(fm_value(&token));
    }
    // A quoted scalar can itself contain a comma/space-delimited list.
    if !inline_list
        && out.len() == 1
        && (value.starts_with('"') || value.starts_with('\''))
        && out[0] != value
    {
        return tool_list(&out[0]);
    }
    for entry in &out {
        let name = entry.split('(').next().unwrap_or_default().trim();
        if name.is_empty()
            || name
                .chars()
                .any(|ch| ch.is_whitespace() || matches!(ch, '[' | ']' | '\'' | '"'))
        {
            return Err("allowed-tools list entries must each name one tool or pattern".into());
        }
        if entry.contains('(') && !entry.ends_with(')') {
            return Err("invalid allowed-tools pattern".into());
        }
    }
    Ok(out)
}

/// Parse `---`-delimited frontmatter; returns `(Frontmatter, body)`. Absent/unclosed
/// frontmatter → empty frontmatter + the whole content as body.
fn parse_frontmatter(content: &str) -> (Frontmatter, &str) {
    let mut fm = Frontmatter::default();
    if !content.starts_with("---\n") && !content.starts_with("---\r\n") {
        return (fm, content);
    }
    let after_open = &content[if content.starts_with("---\r\n") { 5 } else { 4 }..];
    let (close_pos, skip) = match find_frontmatter_close(after_open) {
        Some(x) => x,
        None => return (fm, content),
    };
    let block = &after_open[..close_pos];
    let body = &after_open[close_pos + skip..];
    let mut tools_block = false;
    let mut tools_seen = false;
    // `description: >` / `|` / an empty value continue on the indented lines below.
    let mut desc_block: Option<(bool, Vec<&str>)> = None;
    for (offset, line) in block.lines().enumerate() {
        // The opening `---` is line 1, so the block's first line is line 2.
        let line_no = offset + 2;
        if let Some((_, lines)) = desc_block.as_mut() {
            if line.trim().is_empty() || line.starts_with(' ') || line.starts_with('\t') {
                lines.push(line.trim());
                continue;
            }
            let (literal, lines) = desc_block.take().expect("checked above");
            fm.description = block_scalar(literal, &lines);
        }
        if tools_block && (line.trim().is_empty() || line.trim_start().starts_with('#')) {
            continue;
        }
        if tools_block
            && (line.starts_with(' ') || line.starts_with('\t') || line.starts_with("- "))
        {
            let entry = without_yaml_comment(line).trim();
            if entry.is_empty() {
                continue;
            }
            if let Some(value) = entry.strip_prefix("- ") {
                if value.starts_with('[') {
                    fm.tools_error = Some("nested allowed-tools lists are not tool names".into());
                    fm.tools_error_line = Some(line_no);
                    continue;
                }
                match tool_list(value) {
                    Ok(tools) if tools.len() == 1 => {
                        fm.allowed_tools
                            .extend(tools.into_iter().map(|tool| (tool, line_no)));
                    }
                    _ => {
                        fm.tools_error = Some(
                            "allowed-tools list entries must each name one tool or pattern".into(),
                        );
                        fm.tools_error_line = Some(line_no);
                    }
                }
            } else {
                fm.tools_error = Some("invalid allowed-tools list entry".into());
                fm.tools_error_line = Some(line_no);
            }
            continue;
        }
        tools_block = false;
        if let Some(v) = line.strip_prefix("name:") {
            fm.name = Some(fm_value(v));
            fm.name_line = Some(line_no);
        } else if let Some(v) = line.strip_prefix("display-name:") {
            fm.display_name = Some(fm_value(v));
            fm.display_name_line = Some(line_no);
        } else if let Some(v) = line.strip_prefix("description:") {
            match without_yaml_comment(v).trim() {
                "" | ">" | ">-" | ">+" => desc_block = Some((false, Vec::new())),
                "|" | "|-" | "|+" => desc_block = Some((true, Vec::new())),
                _ => fm.description = fm_value(v),
            }
        } else if let Some(v) = line
            .strip_prefix("allowed-tools:")
            .or_else(|| line.strip_prefix("allowed_tools:"))
        {
            // Both spellings describe one grant. Do not silently choose or merge
            // declarations when a skill supplies the field more than once.
            if tools_seen {
                fm.tools_error = Some(
                    "duplicate allowed-tools declaration (including allowed_tools alias)".into(),
                );
                fm.tools_error_line = Some(line_no);
                continue;
            }
            tools_seen = true;
            tools_block = without_yaml_comment(v).trim().is_empty();
            match tool_list(v) {
                Ok(tools) => {
                    fm.allowed_tools = tools.into_iter().map(|tool| (tool, line_no)).collect()
                }
                Err(error) => {
                    fm.tools_error = Some(error);
                    fm.tools_error_line = Some(line_no);
                }
            }
        } else if let Some(v) = line.strip_prefix("auto-load:") {
            if fm.auto_load != AutoLoad::Unspecified {
                fm.auto_load = AutoLoad::Never;
                fm.auto_load_error =
                    Some("duplicate auto-load declaration; automatic loading disabled".into());
                fm.auto_load_error_line = Some(line_no);
            } else {
                fm.auto_load = match fm_value(without_yaml_comment(v))
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "debugging" => AutoLoad::Debugging,
                    "browser-use" => AutoLoad::BrowserUse,
                    "implementation" => AutoLoad::Implementation,
                    "off" | "never" | "false" => AutoLoad::Never,
                    _ => {
                        fm.auto_load_error = Some("invalid auto-load value (expected debugging, browser-use, implementation or off); automatic loading disabled".into());
                        fm.auto_load_error_line = Some(line_no);
                        AutoLoad::Never
                    }
                };
            }
        } else if let Some(v) = line.strip_prefix("user-invocable:") {
            // Mirror core: only the literal `false` hides it; anything else stays true.
            fm.user_invocable = v.trim() != "false";
        } else if let Some(v) = line.strip_prefix("args:") {
            // Three declared values, matched case-insensitively so a person who
            // writes `args: Required` is not punished; anything else is a
            // diagnostic rather than a silent fallback to `optional` (which
            // would change the command's behaviour in a way the person did
            // not ask for).
            let value = fm_value(without_yaml_comment(v))
                .trim()
                .to_ascii_lowercase();
            match value.as_str() {
                "required" => fm.args_requirement = ArgsRequirement::Required,
                "optional" => fm.args_requirement = ArgsRequirement::Optional,
                "none" => fm.args_requirement = ArgsRequirement::None,
                "" => {}
                _ => {
                    fm.args_error = Some(format!(
                        "invalid args value `{value}` (expected `required`, `optional`, or `none`)"
                    ));
                    fm.args_error_line = Some(line_no);
                }
            }
        }
    }
    if let Some((literal, lines)) = desc_block {
        fm.description = block_scalar(literal, &lines);
    }
    (fm, body)
}

/// The value of a multi-line YAML scalar from its trimmed lines: a literal (`|`)
/// keeps its line breaks; a folded (`>`) or plain one joins lines with spaces, a
/// blank line standing for a break.
fn block_scalar(literal: bool, lines: &[&str]) -> String {
    let text = if literal {
        lines.join("\n")
    } else {
        lines
            .split(|line| line.is_empty())
            .filter(|paragraph| !paragraph.is_empty())
            .map(|paragraph| paragraph.join(" "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    text.trim().to_string()
}

/// Parsed tool grants and their one-based declaration lines for offline diagnostics.
pub(super) fn allowed_tools_with_lines(content: &str) -> Vec<(String, usize)> {
    parse_frontmatter(content).0.allowed_tools
}

/// Locate the closing `---`. Returns `(offset_of_close_newline, bytes_to_skip)`.
pub(crate) fn find_frontmatter_close(after_open: &str) -> Option<(usize, usize)> {
    // Closing delimiter at EOF with no trailing newline (empty / minimal frontmatter).
    if after_open == "---" {
        return Some((0, 3));
    }
    if after_open == "---\r" {
        return Some((0, 4));
    }
    if after_open.starts_with("---\n") {
        return Some((0, 4)); // empty frontmatter
    }
    if after_open.starts_with("---\r\n") {
        return Some((0, 5));
    }
    if let Some(pos) = after_open.find("\n---\n") {
        return Some((pos, 5));
    }
    if let Some(pos) = after_open.find("\n---\r\n") {
        return Some((pos, 6));
    }
    if after_open.ends_with("\n---") {
        return Some((after_open.len() - 4, 4));
    }
    if after_open.ends_with("\n---\r") {
        return Some((after_open.len() - 5, 5));
    }
    None
}

fn first_paragraph(template: &str) -> String {
    template
        .split("\n\n")
        .map(str::trim)
        .find(|p| !p.is_empty())
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ")
}

fn validate_skill_name(name: &str) -> Result<(), String> {
    // Count Unicode scalar values, not UTF-8 bytes: Chinese names have the
    // same 64-character budget as ASCII names. Keep separators unchanged.
    if name.is_empty() || name.chars().count() > 64 {
        return Err("skill name must be 1-64 characters".into());
    }
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '/')
    {
        return Err("skill name has invalid characters".into());
    }
    if name.starts_with(['/', '-'])
        || name.ends_with(['/', '-'])
        || name.contains("//")
        || name.contains("--")
    {
        return Err("skill name has a bad slash/hyphen position".into());
    }
    Ok(())
}

fn make_name(base: &str, namespace: Option<&str>) -> String {
    let norm = base.to_ascii_lowercase().replace('/', "-");
    match namespace {
        Some(ns) => format!("{}:{norm}", ns.to_ascii_lowercase()),
        None => norm,
    }
}

/// The text of a skill file, without the byte order mark some Windows editors put
/// in front, which would hide the frontmatter's opening `---`.
pub(super) fn read_skill_text(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| {
        "the file is not saved as UTF-8 (it may be GBK or UTF-16); re-save it as UTF-8".to_string()
    })?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    })
}

/// Parse a flat `name.md` skill (name = file stem unless overridden in frontmatter).
pub(crate) fn parse_skill_file(path: &Path, namespace: Option<&str>) -> Result<Parsed, ParseError> {
    let content = read_skill_text(path).map_err(ParseError::new)?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| ParseError::new("invalid file name"))?;
    build_skill(
        &content,
        stem,
        path.parent().unwrap_or(Path::new(".")),
        path,
        namespace,
        false,
    )
}

/// Installers commonly append a stable version to the directory. Keep that
/// packaging detail out of the invocation name; source/resource paths stay intact.
fn unversioned_install_name(name: &str) -> &str {
    let Some((base, version)) = name.rsplit_once('-') else {
        return name;
    };
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        && validate_skill_name(base).is_ok()
    {
        base
    } else {
        name
    }
}

/// Parse a directory-style `<dir>/SKILL.md` (name = directory name unless overridden).
pub(crate) fn parse_skill_dir(
    skill_dir: &Path,
    skill_md: &Path,
    namespace: Option<&str>,
) -> Result<Parsed, ParseError> {
    let content = read_skill_text(skill_md).map_err(ParseError::new)?;
    let dir_name = skill_dir
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| ParseError::new("invalid directory name"))?;
    build_skill(
        &content,
        unversioned_install_name(dir_name),
        skill_dir,
        skill_md,
        namespace,
        true,
    )
}

/// A load failure with the one-based source line that caused it, when the
/// failure is tied to a declaration. Errors about the file itself (unreadable,
/// invalid file name) carry no line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParseError {
    pub(crate) line: Option<usize>,
    pub(crate) message: String,
}

impl ParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            line: None,
            message: message.into(),
        }
    }

    fn at(line: usize, message: impl Into<String>) -> Self {
        Self {
            line: Some(line),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// A non-fatal diagnostic from a successful parse, with its source line when
/// the problem is tied to a declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedWarning {
    pub(crate) line: Option<usize>,
    pub(crate) message: String,
}

impl ParsedWarning {
    fn at(line: Option<usize>, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

/// A parsed skill plus any non-fatal diagnostic the loader should surface.
/// Fatal problems — an unreadable file, an invalid name, a malformed
/// `allowed-tools` declaration — are an `Err`. A bad `args:` value is a
/// warning instead: the skill still loads with its default (`Unspecified`,
/// which keeps a legacy command's behaviour exactly), so a typo must not drop
/// the command from the menu.
#[derive(Debug)]
pub(crate) struct Parsed {
    pub(crate) name_line: Option<usize>,
    pub(crate) skill: Skill,
    pub(crate) warnings: Vec<ParsedWarning>,
}

fn build_skill(
    content: &str,
    default_name: &str,
    skill_dir: &Path,
    source: &Path,
    namespace: Option<&str>,
    directory_style: bool,
) -> Result<Parsed, ParseError> {
    let (fm, template) = parse_frontmatter(content);
    if let Some(error) = fm.tools_error {
        return Err(ParseError::at(fm.tools_error_line.unwrap_or(2), error));
    }
    // `allowed-tools` errors stay fatal: a malformed grant would otherwise
    // widen what the skill is allowed to touch, so it must refuse to load. An
    // unknown `args:` value degrades to the default instead, and is reported
    // here so the person can fix the typo without losing the command.
    let mut warnings = Vec::new();
    if let Some(error) = fm.auto_load_error {
        warnings.push(ParsedWarning::at(fm.auto_load_error_line, error));
    }
    if let Some(error) = fm.args_error {
        warnings.push(ParsedWarning::at(fm.args_error_line, error));
    }
    let declared_name = fm.name.as_deref().unwrap_or(default_name);
    // Some catalogs use `name` as a human-readable title. The install name
    // supplies a safe identifier in that case, rather than dropping the skill.
    // Identifier-shaped invalid names still fail with an explicit diagnostic.
    let base = if directory_style
        && validate_skill_name(declared_name).is_err()
        && fm.name.is_some()
        && declared_name.chars().any(char::is_whitespace)
        && validate_skill_name(default_name).is_ok()
    {
        default_name
    } else {
        declared_name
    };
    validate_skill_name(base).map_err(|error| ParseError::at(fm.name_line.unwrap_or(1), error))?;
    let name = make_name(base, namespace);
    let description = if fm.description.is_empty() {
        first_paragraph(template)
    } else {
        fm.description
    };
    let display_name = fm.display_name.and_then(|title| {
        let title = title.trim();
        if title.is_empty() {
            return None;
        }
        if title.chars().count() > 128
            || title.chars().any(|c| {
                c.is_control()
                    || (c.is_whitespace() && c != ' ')
                    || matches!(c,
                    '<' | '>' | '\u{00ad}' | '\u{061c}' | '\u{180e}'
                    | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}' | '\u{feff}')
            })
        {
            warnings.push(ParsedWarning::at(
                fm.display_name_line,
                "invalid display-name: expected at most 128 visible characters; using skill name",
            ));
            None
        } else {
            Some(title.to_string())
        }
    });
    let skill = Skill {
        name,
        display_name,
        description,
        template: template.to_owned(),
        allowed_tools: fm.allowed_tools.into_iter().map(|(name, _)| name).collect(),
        user_invocable: fm.user_invocable,
        auto_load: fm.auto_load,
        args_requirement: fm.args_requirement,
        skill_dir: skill_dir.to_path_buf(),
        source_path: source.to_path_buf(),
        content_hash: skill_trust_hash(content, template),
        // The registry decides, knowing where the file came from.
        authority: SkillAuthority::default(),
    };
    Ok(Parsed {
        skill,
        warnings,
        name_line: fm.name_line.filter(|_| base == declared_name),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_names(frontmatter: &Frontmatter) -> Vec<&str> {
        frontmatter
            .allowed_tools
            .iter()
            .map(|(name, _)| name.as_str())
            .collect()
    }

    #[test]
    fn allowed_tools_preserves_lists_and_command_patterns() {
        for declaration in [
            "allowed-tools:\n  - Bash(pip3 *)\n  - read_file",
            "allowed-tools: [\"Bash(pip3 *)\", read_file]",
            "allowed-tools: Bash(pip3 *) read_file",
            "allowed-tools: 'Bash(pip3 *), read_file'",
            "allowed-tools: # commands\n  - Bash(pip3 *) # install\n\n  # verify\n  - read_file",
            "allowed-tools:\n- Bash(pip3 *)\n- read_file",
        ] {
            for key in ["allowed-tools", "allowed_tools"] {
                let declaration = declaration.replace("allowed-tools", key);
                let (fm, _) = parse_frontmatter(&format!("---\n{declaration}\n---\nbody"));
                assert!(fm.tools_error.is_none(), "{declaration}");
                assert_eq!(tool_names(&fm), ["Bash(pip3 *)", "read_file"]);
            }
        }
        let (fm, _) = parse_frontmatter("---\nallowed-tools:\n  - Bash\n---\nbody");
        assert_eq!(tool_names(&fm), ["Bash"]);
    }

    #[test]
    fn malformed_tool_lists_do_not_become_bare_tool_grants() {
        for declaration in [
            "Bash(pip3 *",
            "[Bash",
            "\"Bash",
            "\n  - Bash Read",
            "[Bash Read]",
            "[\"Bash Read\"]",
            "[Bash(pip3 *) read_file]",
            "[Bash,,Read]",
        ] {
            for key in ["allowed-tools", "allowed_tools"] {
                let content = format!("---\n{key}: {declaration}\n---\nbody");
                assert!(
                    build_skill(
                        &content,
                        "test",
                        Path::new("."),
                        Path::new("SKILL.md"),
                        None,
                        true,
                    )
                    .is_err(),
                    "{content}"
                );
            }
        }
    }

    #[test]
    fn duplicate_tool_declarations_refuse_loading_instead_of_overriding_grants() {
        for first in ["allowed-tools", "allowed_tools"] {
            for second in ["allowed-tools", "allowed_tools"] {
                for value in ["Read", "\n  - Read", "[Read"] {
                    let content = format!("---\n{first}: {value}\n{second}: Bash\n---\nbody");
                    let error = build_skill(
                        &content,
                        "test",
                        Path::new("."),
                        Path::new("SKILL.md"),
                        None,
                        true,
                    )
                    .unwrap_err();
                    assert!(error.message.contains("duplicate allowed-tools"), "{error}");
                }
            }
        }
    }

    #[test]
    fn bundled_setup_skill_and_its_installed_legacy_spelling_keep_the_declared_tools() {
        let content = include_str!(
            "../../assets/setup-seeds/skills/atomcode-automation-recommender/SKILL.md"
        );
        assert!(content
            .lines()
            .any(|line| line.starts_with("allowed-tools:")));
        for content in [
            content.to_owned(),
            content.replace("allowed-tools:", "allowed_tools:"),
        ] {
            let parsed = build_skill(
                &content,
                "automation-recommender",
                Path::new("."),
                Path::new("SKILL.md"),
                None,
                true,
            )
            .unwrap();
            let skill = parsed.skill;
            assert!(parsed.warnings.is_empty());
            assert_eq!(skill.name, "setup");
            assert_eq!(
                skill.allowed_tools,
                ["Read", "Glob", "Grep", "Bash", "Write", "Edit"]
            );
        }
    }

    fn skill(template: &str) -> Skill {
        Skill {
            name: "t".into(),
            display_name: None,
            description: String::new(),
            template: template.into(),
            allowed_tools: vec![],
            user_invocable: true,
            auto_load: Default::default(),
            args_requirement: ArgsRequirement::Unspecified,
            skill_dir: PathBuf::from("/sk"),
            source_path: PathBuf::from("/sk/SKILL.md"),
            content_hash: String::new(),
            authority: SkillAuthority::granted(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_snippet_runs_in_the_project_and_not_forever() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("VERSION"), "7").unwrap();
        let limit = std::time::Duration::from_secs(5);
        assert_eq!(
            run_shell_command_within("cat VERSION", Some(project.path()), limit),
            "7"
        );
        // Nothing is typed into it: it reads to the end and goes on.
        assert_eq!(run_shell_command_within("cat; echo on", None, limit), "on");
        let started = std::time::Instant::now();
        let stopped =
            run_shell_command_within("sleep 30", None, std::time::Duration::from_millis(100));
        assert!(stopped.starts_with("[stopped"), "{stopped}");
        assert!(started.elapsed() < limit);
    }

    #[test]
    fn a_byte_order_mark_does_not_hide_the_frontmatter() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("SKILL.md");
        std::fs::write(
            &file,
            "\u{feff}---\nname: marked\ndescription: d\n---\nbody",
        )
        .unwrap();
        let skill = parse_skill_dir(dir.path(), &file, None).unwrap().skill;
        assert_eq!((&*skill.name, &*skill.description), ("marked", "d"));
    }

    #[test]
    fn a_file_in_another_encoding_is_reported_with_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("SKILL.md");
        std::fs::write(&file, b"---\ndescription: \xc4\xe3\xba\xc3\n---\nbody").unwrap();
        let error = parse_skill_dir(dir.path(), &file, None).unwrap_err();
        assert!(error.message.contains("re-save it as UTF-8"), "{error}");
    }

    #[test]
    fn frontmatter_parses_user_invocable() {
        // `user-invocable: false` hides a skill from the `/` menu; anything else
        // (incl. absent) defaults to true. Mirrors core skill.rs parsing.
        let (fm, _) = parse_frontmatter("---\nname: x\nuser-invocable: false\n---\nbody");
        assert!(!fm.user_invocable);
        let (fm2, _) = parse_frontmatter("---\nname: x\n---\nbody");
        assert!(fm2.user_invocable, "absent → default true");
    }

    #[test]
    fn frontmatter_parses_args_requirement() {
        // `args:` is optional; the three declared values each map to their
        // own `ArgsRequirement` variant.
        let (fm, _) = parse_frontmatter("---\nname: x\nargs: required\n---\nbody");
        assert_eq!(fm.args_requirement, ArgsRequirement::Required);
        assert!(fm.args_error.is_none(), "no error: {:?}", fm.args_error);

        let (fm, _) = parse_frontmatter("---\nname: x\nargs: optional\n---\nbody");
        assert_eq!(fm.args_requirement, ArgsRequirement::Optional);

        let (fm, _) = parse_frontmatter("---\nname: x\nargs: none\n---\nbody");
        assert_eq!(fm.args_requirement, ArgsRequirement::None);
    }

    #[test]
    fn quoted_args_requirements_preserve_the_declared_policy() {
        for (declaration, expected) in [
            ("\"required\"", ArgsRequirement::Required),
            ("'ReQuIrEd' # explanation", ArgsRequirement::Required),
            ("\"optional\" # explanation", ArgsRequirement::Optional),
            ("'none'", ArgsRequirement::None),
        ] {
            let parsed = build_skill(
                &format!("---\nargs: {declaration}\n---\nTask: $ARGUMENTS"),
                "needs",
                Path::new("."),
                Path::new("needs.md"),
                None,
                false,
            )
            .unwrap();
            assert_eq!(parsed.skill.args_requirement, expected, "{declaration}");
            assert!(
                parsed.warnings.is_empty(),
                "{declaration}: {:?}",
                parsed.warnings
            );
        }
    }

    #[test]
    fn frontmatter_absent_args_stays_unspecified() {
        // Absent `args:` reads as `Unspecified`, not `Optional`. The two states
        // diverge in the front end's routing: `Optional` opts a command into
        // the completion path; `Unspecified` keeps a legacy command's
        // dispatch exactly as it was.
        let (fm, _) = parse_frontmatter("---\nname: x\n---\nbody");
        assert_eq!(fm.args_requirement, ArgsRequirement::Unspecified);
        assert!(fm.args_error.is_none());

        // Also for a completely empty frontmatter block.
        let (fm, _) = parse_frontmatter("---\n---\nbody");
        assert_eq!(fm.args_requirement, ArgsRequirement::Unspecified);
    }

    #[test]
    fn frontmatter_rejects_unknown_args_value() {
        // An unknown value is a diagnostic rather than a silent fallback to
        // `optional`, which would change the command's behaviour without the
        // person asking for it. The loader surfaces the diagnostic through
        // `args_error`; `args_requirement` stays at the safe default.
        let (fm, _) = parse_frontmatter("---\nname: x\nargs: bogus\n---\nbody");
        assert_eq!(fm.args_requirement, ArgsRequirement::Unspecified);
        let err = fm.args_error.expect("unknown args value must be reported");
        assert!(
            err.contains("bogus"),
            "diagnostic names the bad value: {err}"
        );
        assert!(
            err.contains("required") && err.contains("optional") && err.contains("none"),
            "diagnostic names the accepted forms: {err}"
        );
    }

    #[test]
    fn frontmatter_args_value_is_case_insensitive() {
        // `Args: Required` is not punished: the loader accepts the three
        // values case-insensitively so a person's capitalisation does not
        // matter.
        for (spelling, variant) in [
            ("Required", ArgsRequirement::Required),
            ("REQUIRED", ArgsRequirement::Required),
            ("Optional", ArgsRequirement::Optional),
            ("NONE", ArgsRequirement::None),
        ] {
            let (fm, _) = parse_frontmatter(&format!("---\nname: x\nargs: {spelling}\n---\nbody"));
            assert_eq!(fm.args_requirement, variant, "spelling `{spelling}`");
            assert!(fm.args_error.is_none(), "no error: {:?}", fm.args_error);
        }
    }

    #[test]
    fn build_skill_loads_and_warns_on_unknown_args_value() {
        // An unknown `args:` value degrades to the default rather than failing
        // to load. The command keeps its legacy behaviour and the typo is
        // reported as a warning, so one misspelling does not drop the command
        // from the menu — unlike a malformed `allowed-tools` grant, which must
        // refuse to load.
        let parsed = build_skill(
            "---\nname: x\nargs: bogus\n---\nbody",
            "x",
            Path::new("/sk"),
            Path::new("/sk/SKILL.md"),
            None,
            true,
        )
        .expect("an unknown args value must not fail the load");
        assert_eq!(
            parsed.skill.args_requirement,
            ArgsRequirement::Unspecified,
            "the declaration falls back to the default"
        );
        let warning = parsed
            .warnings
            .iter()
            .next()
            .expect("the typo must be reported");
        assert!(
            warning.message.contains("bogus"),
            "diagnostic names the bad value: {warning:?}"
        );
    }

    #[test]
    fn expand_arguments_full_and_positional() {
        // $ARGUMENTS = all args; positional $N / $ARGUMENTS[N] are 0-based ($0 = first).
        // A template WITHOUT $ARGUMENTS still gets the full args appended (production behavior).
        assert_eq!(
            skill("do $ARGUMENTS now").expand("a b c", ""),
            "do a b c now"
        );
        assert_eq!(
            skill("first=$0 second=$1")
                .expand("a b", "")
                .lines()
                .next()
                .unwrap(),
            "first=a second=b"
        );
        assert_eq!(skill("idx=$ARGUMENTS[1]").expand("a b", ""), "idx=b");
    }

    #[test]
    fn dollar_n_boundary() {
        // $1 (0-based → second arg) must not match inside $10 (eleventh arg).
        let out = skill("$1 and $10").expand("X Y Z Q R S T U V W K", "");
        assert!(out.starts_with("Y and K"), "{out}");
    }

    #[test]
    fn appends_args_when_no_arguments_token() {
        let out = skill("plain template").expand("hello world", "");
        assert!(out.contains("plain template"));
        assert!(out.contains("ARGUMENTS: hello world"), "{out}");
    }

    #[test]
    fn variable_substitution() {
        let out = skill("dir=${CLAUDE_SKILL_DIR} sid=${CLAUDE_SESSION_ID}").expand("", "sess-1");
        assert_eq!(out, "dir=/sk sid=sess-1");
    }

    #[cfg(unix)]
    #[test]
    fn what_a_command_printed_is_never_run() {
        // The output is a file of whatever repository is open, so a snippet in it
        // must come out as text. `r''an` differs from what running it prints.
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("notes");
        std::fs::write(&notes, "notes !`echo r''an`").unwrap();
        let out = skill(&format!("a !`cat {}` b !`echo second`", notes.display())).expand("", "");
        assert_eq!(out, "a notes !`echo r''an` b second");
    }

    #[test]
    fn shell_injection_runs() {
        let out = skill("value=!`echo hi`").expand("", "");
        assert_eq!(out, "value=hi");
    }

    #[test]
    fn markdown_examples_stay_literal_in_review_expansion_and_auto_load() {
        let template = r#"Use `//!` at crate roots and `#!` for shebangs.
Show the syntax as `` !`echo example` `` or escape it as \!`echo escaped`.

```sh
!`echo fenced`
```

> ~~~sh
> !`echo quoted-fence`
> ~~~

    !`echo indented`
"#;
        let examples = skill(template);
        assert!(!examples.wants_authority());
        assert!(examples.shell_snippets().is_empty());
        assert_eq!(examples.expand("", ""), template);
        assert!(examples
            .expand_static_for_injection("")
            .unwrap()
            .ends_with(template));

        let mixed = skill(&format!("{template}\nRun !`echo actual` now."));
        assert_eq!(mixed.shell_snippets(), ["echo actual"]);
        assert_eq!(mixed.expand("", ""), format!("{template}\nRun actual now."));
        assert_eq!(mixed.expand_static_for_injection(""), Err("dynamic_shell"));
    }

    #[test]
    fn variable_values_do_not_introduce_shell_snippets() {
        let skill = skill("Session: ${CLAUDE_SESSION_ID}");
        assert_eq!(skill.expand("", "!`echo plain`"), "Session: !`echo plain`");
    }

    #[test]
    fn only_commands_missing_from_the_old_preview_require_review_again() {
        let newly_visible = "Use `//!` and then run !`echo actual`.";
        assert_eq!(skill(newly_visible).shell_snippets(), ["echo actual"]);
        assert_ne!(
            skill_trust_hash(newly_visible, newly_visible),
            crate::project_trust::digest(newly_visible.as_bytes())
        );

        let already_visible = "Run !`echo actual`. Example: `//!` or `#!`.";
        assert_eq!(skill(already_visible).shell_snippets(), ["echo actual"]);
        assert_eq!(
            skill_trust_hash(already_visible, already_visible),
            crate::project_trust::digest(already_visible.as_bytes())
        );
    }

    #[test]
    fn argument_shell_injection_is_not_executed() {
        // SECURITY: an argument containing a `!`…`` shell token must be emitted as
        // LITERAL text, never executed (args are untrusted data). If it ran, the token
        // would be replaced by the command's stdout ("PWNED"); it must survive verbatim.
        let out = skill("Hello $ARGUMENTS").expand("!`echo PWNED`", "");
        assert!(
            out.contains("!`echo PWNED`"),
            "arg shell token must stay literal, got: {out}"
        );
        assert!(
            !out.contains("Hello PWNED"),
            "arg shell command must NOT run, got: {out}"
        );
    }

    #[test]
    fn argument_shell_injection_not_executed_via_appended_args() {
        // Same guard on the "no $ARGUMENTS token → args appended" path.
        let out = skill("plain body").expand("!`echo PWNED`", "");
        assert!(
            out.contains("!`echo PWNED`") && !out.contains("PWNED\n") && !out.ends_with("PWNED"),
            "appended arg shell token must stay literal, got: {out}"
        );
    }

    #[test]
    fn trusted_var_substitutes_inside_shell_block() {
        // `${CLAUDE_SKILL_DIR}` (trusted, not attacker-controlled) must resolve BEFORE
        // shell expansion so a template shell block can reference bundled files. The
        // test helper's `skill_dir` is "/sk", so `!`echo ${CLAUDE_SKILL_DIR}`` → "/sk".
        let out = skill("out=!`echo ${CLAUDE_SKILL_DIR}`").expand("", "sess");
        assert_eq!(
            out, "out=/sk",
            "skill dir must resolve in a shell block: {out}"
        );
    }

    #[test]
    fn frontmatter_parse() {
        let (fm, body) = parse_frontmatter("---\nname: my-skill\ndescription: \"does X\"\nallowed-tools: read_file, bash\n---\nbody here\n");
        assert_eq!(fm.name.as_deref(), Some("my-skill"));
        assert_eq!(fm.description, "does X");
        assert_eq!(
            tool_names(&fm),
            vec!["read_file".to_string(), "bash".to_string()]
        );
        assert_eq!(body.trim(), "body here");
    }

    /// Published skills write long descriptions as YAML block scalars. Read as one
    /// line they became the catalog entries `ponytail: >` and `feishu-perm: |`, and an
    /// empty `description:` fell back to the body's heading.
    #[test]
    fn frontmatter_reads_multi_line_descriptions() {
        let folded = "---\nname: a\ndescription: >\n  Lazy senior dev mode:\n  smallest change.\n\n  Levels: lite.\nuser-invocable: false\n---\nbody\n";
        let (fm, _) = parse_frontmatter(folded);
        assert_eq!(
            fm.description,
            "Lazy senior dev mode: smallest change.\nLevels: lite."
        );
        assert!(!fm.user_invocable, "the key after the block is still read");

        let literal =
            "---\nname: b\ndescription: |\n  Feishu permissions.\n  Activate on sharing.\n---\n";
        assert_eq!(
            parse_frontmatter(literal).0.description,
            "Feishu permissions.\nActivate on sharing."
        );

        let plain = "---\nname: c\ndescription:\n  所有联网操作必须通过此 skill 处理。\n---\n# web-access Skill\n";
        assert_eq!(
            parse_frontmatter(plain).0.description,
            "所有联网操作必须通过此 skill 处理。"
        );

        for chomp in [">-", "|-", "> # folded"] {
            let text = format!("---\ndescription: {chomp}\n  x\n---\n");
            assert_eq!(parse_frontmatter(&text).0.description, "x", "{chomp}");
        }
        let empty = "---\ndescription:\nname: d\n---\n";
        let (fm, _) = parse_frontmatter(empty);
        assert_eq!(fm.description, "");
        assert_eq!(fm.name.as_deref(), Some("d"));
    }

    #[test]
    fn no_frontmatter_is_all_body() {
        let (fm, body) = parse_frontmatter("just a template\nmore");
        assert!(fm.name.is_none());
        assert_eq!(body, "just a template\nmore");
    }

    #[test]
    fn argument_containing_dollar_token_is_not_re_expanded() {
        // arg0 is the literal "$1"; the single pass must NOT re-expand it into arg1.
        let out = skill("a=$0 b=$1").expand("$1 V", "");
        assert!(out.starts_with("a=$1 b=V"), "{out}");
    }

    #[test]
    fn out_of_range_positional_stays_literal() {
        let out = skill("x=$5").expand("a b", "");
        assert!(out.starts_with("x=$5"), "undefined $5 stays literal: {out}");
    }

    #[test]
    fn frontmatter_single_quotes_and_space_tools() {
        let (fm, _) = parse_frontmatter(
            "---\nname: 'my-skill'\nallowed-tools: read_file bash grep\n---\nbody\n",
        );
        assert_eq!(fm.name.as_deref(), Some("my-skill"));
        assert_eq!(
            tool_names(&fm),
            vec![
                "read_file".to_string(),
                "bash".to_string(),
                "grep".to_string()
            ]
        );
    }

    #[test]
    fn frontmatter_close_at_eof() {
        let (fm, body) = parse_frontmatter("---\ndescription: x\n---");
        assert_eq!(fm.description, "x");
        assert_eq!(body, "");
    }

    #[test]
    fn display_title_is_optional_and_does_not_replace_the_identifier() {
        let parse = |extra: &str| {
            build_skill(
            &format!("---\nname: linyaps-packager\ndescription: Build packages\n{extra}\n---\npackage $ARGUMENTS"),
            "install-dir", Path::new("."), Path::new("SKILL.md"), None, true,
        ).unwrap()
        };
        let titled = parse("display-name: '玲珑打包技能'");
        assert_eq!(titled.skill.name, "linyaps-packager");
        assert_eq!(titled.skill.display_name.as_deref(), Some("玲珑打包技能"));
        assert_eq!(titled.skill.summary(), "玲珑打包技能 · Build packages");
        assert_eq!(titled.skill.expand("app", ""), "package app");
        assert!(titled.warnings.is_empty());
        for extra in ["", "display-name:", "display-name: '   '"] {
            let plain = parse(extra);
            assert_eq!(plain.skill.display_name, None);
            assert_eq!(plain.skill.summary(), "Build packages");
            assert!(plain.warnings.is_empty());
        }
        for title in [
            "x\u{200b}y".to_string(),
            "x\u{202e}y".to_string(),
            "x\u{061c}y".to_string(),
            "x\u{2028}y".to_string(),
            "<fake>".to_string(),
            "x".repeat(129),
        ] {
            let invalid = parse(&format!("display-name: {title}"));
            assert_eq!(invalid.skill.display_name, None);
            assert_eq!(invalid.skill.name, "linyaps-packager");
            assert_eq!(invalid.warnings.len(), 1);
        }
        let long = parse(&format!("display-name: {}", "玲".repeat(128)));
        assert!(long.skill.display_name.is_some());
    }

    #[test]
    fn name_validation() {
        assert!(validate_skill_name("good-name_1").is_ok());
        assert!(validate_skill_name("玲珑打包技能").is_ok());
        assert!(validate_skill_name("玲珑-Packager_1").is_ok());
        assert!(validate_skill_name(&"玲".repeat(64)).is_ok());
        assert!(validate_skill_name(&"玲".repeat(65)).is_err());
        for name in [
            "玲珑\u{200b}打包",
            "玲珑\u{202e}打包",
            "玲珑\n打包",
            "玲珑:打包",
            "玲珑\\打包",
            "<玲珑>",
        ] {
            assert!(validate_skill_name(name).is_err(), "{name:?}");
        }
        assert!(validate_skill_name("").is_err());
        assert!(validate_skill_name("-bad").is_err());
        assert!(validate_skill_name("a--b").is_err());
        assert!(validate_skill_name("has space").is_err());
        assert_eq!(make_name("My/Skill", Some("Plug")), "plug:my-skill");
    }
}
