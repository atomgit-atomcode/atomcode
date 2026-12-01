//! Offline validation for skill files and skill directories.
//!
//! The runtime already reports what it could not load, but only after it
//! starts: a broken skill simply disappears from the menu. This module gives
//! the same loader a callable answer before startup, so an author or CI run can
//! see the file, the line, and the reason.
//!
//! It reuses [`SkillRegistry`] for discovery and parsing. It does not parse
//! frontmatter a second way; the checks below only inspect the parsed
//! [`Skill`] and the source text around it.

use super::registry::{FailedAsset, LoadFailure, SkillRegistry, SkillRoots};
use super::skill::{find_frontmatter_close, parse_skill_dir, parse_skill_file, Skill};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Whether a finding fails the check or only asks for attention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSeverity {
    Error,
    Warning,
}

/// One problem found in one skill asset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SkillCheckFinding {
    /// The file the problem belongs to (`SKILL.md` for a directory skill).
    pub path: PathBuf,
    /// One-based source line, when the problem is tied to one.
    pub line: Option<usize>,
    pub severity: CheckSeverity,
    /// Stable short category: `parse`, `frontmatter`, `override`, `tool`,
    /// `resource`, `name`.
    pub code: &'static str,
    pub message: String,
}

/// The result of one check run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SkillCheckReport {
    /// Assets the walk or the explicit path list considered.
    pub checked: usize,
    /// Assets the loader accepted.
    pub loaded: usize,
    pub findings: Vec<SkillCheckFinding>,
}

impl SkillCheckReport {
    pub fn errors(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == CheckSeverity::Error)
            .count()
    }

    pub fn warnings(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == CheckSeverity::Warning)
            .count()
    }

    pub fn is_ok(&self) -> bool {
        self.errors() == 0
    }

    fn push(&mut self, finding: SkillCheckFinding) {
        self.findings.push(finding);
    }

    fn merge(&mut self, other: SkillCheckReport) {
        self.checked += other.checked;
        self.loaded += other.loaded;
        self.findings.extend(other.findings);
    }

    /// Deterministic order: errors first, then warnings; path and line inside
    /// each group.
    pub fn sort(&mut self) {
        self.findings.sort_by(|a, b| {
            let severity = |finding: &SkillCheckFinding| match finding.severity {
                CheckSeverity::Error => 0,
                CheckSeverity::Warning => 1,
            };
            severity(a)
                .cmp(&severity(b))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.message.cmp(&b.message))
        });
    }
}

/// Check the standard skill directories a runtime loads for `roots`.
///
/// Missing implicit directories are normal (most products never create
/// `~/.claude/skills`), so they are not findings.
pub fn check_standard_dirs(roots: SkillRoots<'_>) -> SkillCheckReport {
    let dirs = super::registry::standard_skill_dirs(roots);
    check_dirs(&dirs)
}

/// Check roots the caller named. A missing root is a finding: the caller asked
/// for it, so silence would hide a typo.
pub fn check_explicit_dirs(dirs: &[PathBuf]) -> SkillCheckReport {
    let mut report = SkillCheckReport::default();
    let mut existing = Vec::new();
    for dir in dirs {
        if dir.is_dir() {
            existing.push(dir.clone());
        } else {
            report.push(SkillCheckFinding {
                path: dir.clone(),
                line: None,
                severity: CheckSeverity::Error,
                code: "name",
                message: "skill directory does not exist".into(),
            });
        }
    }
    report.merge(check_dirs(&existing));
    report.sort();
    report
}

/// Check roots without reporting missing implicit directories.
pub fn check_dirs(dirs: &[PathBuf]) -> SkillCheckReport {
    check_registry(dirs)
}

fn check_registry(dirs: &[PathBuf]) -> SkillCheckReport {
    let registry = SkillRegistry::load(dirs);
    let mut report = SkillCheckReport::default();

    let failed = registry.failed();
    let failed_keys: BTreeSet<(PathBuf, String)> = failed
        .iter()
        .map(|asset| (asset.path.clone(), asset.reason.clone()))
        .collect();
    report.checked += registry.discovered().len();
    report.loaded += registry.all().len() + registry.slash_commands().len();

    for FailedAsset {
        path,
        line,
        reason,
        failure,
        ..
    } in failed
    {
        let (code, message) = match failure {
            LoadFailure::Rejected => ("parse", reason),
            LoadFailure::BrokenLink => ("parse", format!("symlink target is missing: {reason}")),
            LoadFailure::NotARegularFile => ("parse", format!("not a regular file: {reason}")),
        };
        report.push(SkillCheckFinding {
            path,
            line,
            severity: CheckSeverity::Error,
            code,
            message,
        });
    }

    // Diagnostics repeat the load failures above; only the entries the failure
    // list does not carry are new (soft warnings and name overrides).
    for diagnostic in registry.diagnostics() {
        if failed_keys.contains(&(diagnostic.path.clone(), diagnostic.reason.clone())) {
            continue;
        }
        report.push(SkillCheckFinding {
            path: diagnostic.path,
            line: diagnostic.line,
            severity: CheckSeverity::Warning,
            code: if diagnostic.warning {
                "warning"
            } else {
                "override"
            },
            message: diagnostic.reason,
        });
    }

    for skill in registry.all().into_iter().chain(registry.slash_commands()) {
        check_loaded_skill(&skill, &mut report);
    }

    report.sort();
    report
}

/// Check each path the person named. A path may be a skill file, a directory
/// skill (`<dir>/SKILL.md`), or a directory that contains skills.
pub fn check_paths(paths: &[PathBuf]) -> SkillCheckReport {
    let mut report = SkillCheckReport::default();
    let mut names: Vec<(String, PathBuf)> = Vec::new();
    let mut roots = Vec::new();
    for path in paths {
        if path.is_file() {
            report.merge(check_file(path));
        } else if path.is_dir() && path.join("SKILL.md").is_file() {
            report.merge(check_skill_dir(path));
        } else if path.is_dir() {
            roots.push(path.clone());
            continue;
        } else {
            report.push(SkillCheckFinding {
                path: path.clone(),
                line: None,
                severity: CheckSeverity::Error,
                code: "name",
                message: "path does not exist".into(),
            });
            continue;
        }
        // Names of the assets that loaded, for a duplicate check across the
        // paths given on this command line.
        for skill in loaded_from_path(path) {
            names.push((skill.name, skill.source_path));
        }
    }
    if !roots.is_empty() {
        report.merge(check_explicit_dirs(&roots));
    }
    for (index, (name, path)) in names.iter().enumerate() {
        if let Some((_, first)) = names[..index]
            .iter()
            .find(|(earlier, other)| earlier == name && other != path)
        {
            report.push(SkillCheckFinding {
                path: path.clone(),
                line: None,
                severity: CheckSeverity::Warning,
                code: "override",
                message: format!(
                    "name `{name}` is also defined by {}; the later source wins",
                    first.display()
                ),
            });
        }
    }
    report.sort();
    report
}

/// Re-parse one input path only to learn which names it registered. The check
/// above already did the expensive work; this keeps the duplicate rule honest
/// without a second walk of every root.
fn loaded_from_path(path: &Path) -> Vec<Skill> {
    if path.is_file() {
        return parse_skill_file(path, None)
            .map(|parsed| vec![parsed.skill])
            .unwrap_or_default();
    }
    if path.is_dir() && path.join("SKILL.md").is_file() {
        return parse_skill_dir(path, &path.join("SKILL.md"), None)
            .map(|parsed| vec![parsed.skill])
            .unwrap_or_default();
    }
    Vec::new()
}

fn check_file(path: &Path) -> SkillCheckReport {
    let mut report = SkillCheckReport {
        checked: 1,
        ..Default::default()
    };
    let content = std::fs::read_to_string(path).ok();
    check_frontmatter_shape(path, content.as_deref(), &mut report);
    match parse_skill_file(path, None) {
        Ok(parsed) => {
            report.loaded = 1;
            check_loaded_skill_with_content(&parsed.skill, content.as_deref(), &mut report);
        }
        Err(error) => report.push(SkillCheckFinding {
            path: path.to_path_buf(),
            line: error.line,
            severity: CheckSeverity::Error,
            code: "parse",
            message: error.message,
        }),
    }
    report
}

fn check_skill_dir(dir: &Path) -> SkillCheckReport {
    let skill_md = dir.join("SKILL.md");
    let mut report = SkillCheckReport {
        checked: 1,
        ..Default::default()
    };
    let content = std::fs::read_to_string(&skill_md).ok();
    check_frontmatter_shape(&skill_md, content.as_deref(), &mut report);
    match parse_skill_dir(dir, &skill_md, None) {
        Ok(parsed) => {
            report.loaded = 1;
            check_loaded_skill_with_content(&parsed.skill, content.as_deref(), &mut report);
        }
        Err(error) => report.push(SkillCheckFinding {
            path: skill_md,
            line: error.line,
            severity: CheckSeverity::Error,
            code: "parse",
            message: error.message,
        }),
    }
    report
}

fn check_loaded_skill(skill: &Skill, report: &mut SkillCheckReport) {
    let content = std::fs::read_to_string(&skill.source_path).ok();
    check_loaded_skill_with_content(skill, content.as_deref(), report);
}

fn check_loaded_skill_with_content(
    skill: &Skill,
    content: Option<&str>,
    report: &mut SkillCheckReport,
) {
    let Some(content) = content else {
        return;
    };
    check_allowed_tools(skill, content, report);
    check_resources(skill, content, report);
}

/// The `---` opener must have a closer. The rest of the loader deliberately
/// accepts the whole file as a body, but for a person editing a skill that is
/// a typo, not a choice.
fn check_frontmatter_shape(path: &Path, content: Option<&str>, report: &mut SkillCheckReport) {
    let Some(content) = content else {
        return;
    };
    let after_open = if content.starts_with("---\r\n") {
        &content[5..]
    } else if content.starts_with("---\n") {
        &content[4..]
    } else {
        return;
    };
    if find_frontmatter_close(after_open).is_none() {
        report.push(SkillCheckFinding {
            path: path.to_path_buf(),
            line: Some(1),
            severity: CheckSeverity::Error,
            code: "frontmatter",
            message: "frontmatter starts with `---` but has no closing `---`".into(),
        });
    }
}

fn check_allowed_tools(skill: &Skill, content: &str, report: &mut SkillCheckReport) {
    if skill.allowed_tools.is_empty() {
        return;
    }
    let known = known_tool_names();
    for entry in &skill.allowed_tools {
        let Some(name) = declared_tool_name(entry) else {
            continue;
        };
        if name == "*" || name.starts_with("mcp__") || known.contains(&canonical_tool(&name)) {
            continue;
        }
        report.push(SkillCheckFinding {
            path: skill.source_path.clone(),
            line: find_line(content, entry),
            severity: CheckSeverity::Warning,
            code: "tool",
            message: format!(
                "unknown tool `{name}` in allowed-tools; MCP and plugin tools are not validated here"
            ),
        });
    }
}

/// The tool part of `Tool` or `Tool(pattern)`, honoring `BashExact("…")`.
fn declared_tool_name(entry: &str) -> Option<String> {
    let entry = entry.trim();
    if entry.is_empty() {
        return None;
    }
    if entry.starts_with("BashExact(") {
        return Some("bash".into());
    }
    let name = entry.split('(').next().unwrap_or_default().trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Compare tool names the way the permission rules do: case-insensitive,
/// `_`-insensitive, and with the Claude Code short aliases folded onto the
/// wire names.
fn canonical_tool(name: &str) -> String {
    let squashed: String = name
        .chars()
        .filter(|c| *c != '_')
        .flat_map(|c| c.to_lowercase())
        .collect();
    match squashed.as_str() {
        "read" => "readfile".into(),
        "write" => "writefile".into(),
        "edit" => "editfile".into(),
        "ls" | "list" => "listdirectory".into(),
        "multiedit" | "paralleledit" => "paralleleditfiles".into(),
        "shell" | "terminal" => "bash".into(),
        "powershell" => "pwsh".into(),
        "todo" => "todowrite".into(),
        _ => squashed,
    }
}

fn known_tool_names() -> BTreeSet<String> {
    // Neutral coding tools plus the rows the harness mounts. Keep this list
    // beside the check, not in the registry: it is a review convenience, not a
    // runtime allowlist. A tool a plugin or MCP server supplies is accepted by
    // the `mcp__` rule above, and an unknown name is a warning, never an error.
    const NAMES: &[&str] = &[
        // coding
        "read_file",
        "write_file",
        "edit_file",
        "list_directory",
        "open_file",
        "bash",
        "bash_start",
        "bash_poll",
        "bash_kill",
        "git_status",
        "grep",
        "glob",
        "search_replace",
        "ast_grep",
        "todowrite",
        "fetch_output",
        "memory",
        "request_user_input",
        "parallel_edit_files",
        "pwsh",
        "pwsh_start",
        // harness and host rows
        "use_skill",
        "list_skills",
        "task",
        "team",
        "ask_user",
        "apply_patch",
        "import_patch",
        "web_search",
        "web_fetch",
        "describe_self",
        "list_sessions",
        "recall",
        "report_finding",
        "list_symbols",
        "read_symbol",
        "find_references",
        "trace_callers",
        "trace_callees",
        "trace_chain",
        "file_dependencies",
        "repo_architecture",
        "blast_radius",
        "change_dir",
        "diagnostics",
        "lsp",
        "atomgit_repo",
        "atomgit_pr",
        "atomgit_issue",
        "atomgit_api",
        "debug",
        "todo_sources",
        "tell_parent",
        "tell_sibling",
        "wait_a_while",
    ];
    NAMES.iter().map(|name| canonical_tool(name)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResourceKind {
    /// A declared link or an explicit skill-directory path. Missing is an error.
    Declared,
    /// A path written in inline code. It may name another skill's resource, so
    /// a miss is a warning.
    Inline,
}

fn check_resources(skill: &Skill, content: &str, report: &mut SkillCheckReport) {
    // Only directory-style skills own a folder for `scripts/`, `references/`.
    if skill.source_path.file_name().and_then(|name| name.to_str()) != Some("SKILL.md") {
        return;
    }
    let mut seen = BTreeSet::new();
    for (line, reference, kind) in resource_references(content) {
        let Some(relative) = normalized_resource_path(&reference) else {
            continue;
        };
        if !relative.contains('/') || relative.ends_with('/') {
            continue;
        }
        if !seen.insert((line, relative.clone())) {
            continue;
        }
        let target = skill.skill_dir.join(&relative);
        if target.exists() {
            continue;
        }
        report.push(SkillCheckFinding {
            path: skill.source_path.clone(),
            line: Some(line),
            severity: match kind {
                ResourceKind::Declared => CheckSeverity::Error,
                ResourceKind::Inline => CheckSeverity::Warning,
            },
            code: "resource",
            message: format!("referenced file does not exist: {relative}"),
        });
    }
}

/// Declared references: Markdown link targets and `${CLAUDE_SKILL_DIR}` paths.
/// Inline-code relative paths are returned too, but as [`ResourceKind::Inline`].
fn resource_references(content: &str) -> Vec<(usize, String, ResourceKind)> {
    const ROOTS: &[&str] = &["references/", "scripts/", "assets/", "templates/"];
    const SKILL_DIR: &str = "${CLAUDE_SKILL_DIR}";
    let mut found = Vec::new();
    for (index, line) in content.lines().enumerate() {
        let line_no = index + 1;

        let mut cursor = 0;
        while let Some(offset) = line[cursor..].find(SKILL_DIR) {
            let after = &line[cursor + offset + SKILL_DIR.len()..];
            if let Some(path) = take_path_fragment(after.trim_start_matches(['/', '\\'])) {
                found.push((line_no, path, ResourceKind::Declared));
            }
            cursor += offset + SKILL_DIR.len();
        }

        let mut cursor = 0;
        while let Some(offset) = line[cursor..].find("](") {
            let after = &line[cursor + offset + 2..];
            if let Some(end) = after.find(')') {
                let target = after[..end].trim();
                if ROOTS.iter().any(|root| target.starts_with(root))
                    || target.starts_with("./")
                        && ROOTS.iter().any(|root| target[2..].starts_with(root))
                {
                    found.push((line_no, target.to_string(), ResourceKind::Declared));
                }
            }
            cursor += offset + 2;
        }

        let inline = backticked(line);
        let names_another_skill = inline.iter().any(|token| {
            !token.contains('/')
                && !token.contains('.')
                && token
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || ch == '-' || ch == '_')
                && token.chars().any(char::is_alphabetic)
        });
        if !names_another_skill {
            for token in inline {
                let trimmed = token.trim_start_matches("./");
                if ROOTS.iter().any(|root| trimmed.starts_with(root)) {
                    found.push((line_no, token.to_string(), ResourceKind::Inline));
                }
            }
        }
    }
    found
}

/// The first path-shaped token at `text`, stopping at whitespace and the
/// punctuation that ends a Markdown link or an inline-code span.
fn take_path_fragment(text: &str) -> Option<String> {
    let end = text
        .find(|ch: char| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '`' | ')' | ']' | '"' | '\'' | ',' | ';' | '|' | '<' | '>'
                )
        })
        .unwrap_or(text.len());
    let path = text[..end].trim();
    (!path.is_empty()).then(|| path.to_string())
}

/// Split a line on backticks. Odd indices are the code spans.
fn backticked(line: &str) -> Vec<&str> {
    let parts: Vec<&str> = line.split('`').collect();
    parts
        .iter()
        .enumerate()
        .filter(|(index, _)| index % 2 == 1)
        .map(|(_, part)| *part)
        .collect()
}

/// A safe path inside the skill directory, or `None` for URLs, absolute
/// paths, traversal, and shell/template syntax.
fn normalized_resource_path(reference: &str) -> Option<String> {
    let reference = reference
        .split(['#', '?'])
        .next()
        .unwrap_or(reference)
        .trim()
        .trim_matches(['"', '\''])
        .trim_start_matches("./")
        .trim_end_matches(['.', ',', ':', ';']);
    if reference.is_empty()
        || reference.starts_with('/')
        || reference.starts_with('\\')
        || reference.contains("://")
        || reference.contains("..")
        || reference.contains('$')
        || reference.contains('{')
        || reference.contains('}')
        || reference.contains('~')
        || reference.chars().any(char::is_whitespace)
        || reference.split('/').any(|part| part.is_empty())
    {
        return None;
    }
    Some(reference.replace('\\', "/"))
}

fn find_line(content: &str, needle: &str) -> Option<usize> {
    content
        .lines()
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn findings<'a>(report: &'a SkillCheckReport, code: &str) -> Vec<&'a SkillCheckFinding> {
        report
            .findings
            .iter()
            .filter(|finding| finding.code == code)
            .collect()
    }

    #[test]
    fn a_valid_directory_skill_has_no_findings() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("good");
        write(
            &dir.join("SKILL.md"),
            "---\nname: good\ndescription: A good skill\nallowed-tools: Read, Bash(git *)\n---\n\
             Read [the guide](references/guide.md) and run ${CLAUDE_SKILL_DIR}/scripts/run.sh.\n",
        );
        write(&dir.join("references/guide.md"), "guide");
        write(&dir.join("scripts/run.sh"), "#!/bin/sh\n");
        let report = check_paths(&[dir]);
        assert_eq!(report.errors(), 0, "{:?}", report.findings);
        assert_eq!(report.loaded, 1);
    }

    #[test]
    fn an_unclosed_frontmatter_reports_line_one() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bad.md");
        write(&path, "---\nname: bad\ndescription: never closed\n");
        let report = check_paths(&[path.clone()]);
        let finding = findings(&report, "frontmatter");
        assert_eq!(finding.len(), 1);
        assert_eq!(finding[0].path, path);
        assert_eq!(finding[0].line, Some(1));
    }

    #[test]
    fn a_malformed_allowed_tools_declaration_reports_its_line() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bad.md");
        write(
            &path,
            "---\nname: bad\ndescription: x\nallowed-tools: [Bash\n---\nbody\n",
        );
        let report = check_paths(&[path]);
        let finding = findings(&report, "parse");
        assert_eq!(finding.len(), 1);
        assert_eq!(finding[0].line, Some(4));
        assert!(finding[0].message.contains("allowed-tools"));
    }

    #[test]
    fn an_unknown_tool_name_is_a_warning_with_its_line() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bad.md");
        write(
            &path,
            "---\nname: bad\ndescription: x\nallowed-tools: Read, made_up_tool\n---\nbody\n",
        );
        let report = check_paths(&[path]);
        let finding = findings(&report, "tool");
        assert_eq!(finding.len(), 1);
        assert_eq!(finding[0].severity, CheckSeverity::Warning);
        assert_eq!(finding[0].line, Some(4));
        assert!(finding[0].message.contains("made_up_tool"));
        assert_eq!(report.errors(), 0);
    }

    #[test]
    fn a_missing_declared_resource_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bad");
        write(
            &dir.join("SKILL.md"),
            "---\nname: bad\ndescription: x\n---\n\
             Read [the guide](references/missing.md).\n\
             Run ${CLAUDE_SKILL_DIR}/scripts/missing.sh.\n",
        );
        let report = check_paths(&[dir]);
        let finding = findings(&report, "resource");
        assert_eq!(finding.len(), 2);
        assert!(finding.iter().all(|f| f.severity == CheckSeverity::Error));
        assert_eq!(finding[0].line, Some(5));
        assert_eq!(finding[1].line, Some(6));
    }

    #[test]
    fn a_cross_skill_inline_reference_is_not_a_finding() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cross");
        write(
            &dir.join("SKILL.md"),
            "---\nname: cross\ndescription: x\n---\n\
             See `other-skill` → `references/guide.md` for the full workflow.\n",
        );
        let report = check_paths(&[dir]);
        assert!(
            findings(&report, "resource").is_empty(),
            "{:?}",
            report.findings
        );
    }

    #[test]
    fn a_flat_skill_is_not_asked_for_bundled_resources() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("flat.md");
        write(
            &path,
            "---\nname: flat\ndescription: x\n---\nSee [guide](references/missing.md).\n",
        );
        let report = check_paths(&[path]);
        assert!(
            findings(&report, "resource").is_empty(),
            "{:?}",
            report.findings
        );
    }

    #[test]
    fn duplicates_across_sources_are_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("a/same.md");
        let second = tmp.path().join("b/same.md");
        write(&first, "---\nname: same\ndescription: first\n---\nbody\n");
        write(&second, "---\nname: same\ndescription: second\n---\nbody\n");
        let report = check_paths(&[first, second]);
        assert_eq!(findings(&report, "override").len(), 1);
    }

    #[test]
    fn missing_explicit_root_is_an_error_but_missing_standard_root_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        let explicit = check_explicit_dirs(&[missing.clone()]);
        assert_eq!(explicit.errors(), 1);
        assert_eq!(explicit.findings[0].path, missing);

        let implicit = check_dirs(&[tmp.path().join("also-missing")]);
        assert_eq!(implicit.errors(), 0);
    }

    #[test]
    fn skill_dir_install_names_are_found_by_the_later_source() {
        // A directory name carries a version suffix; the invocation name does
        // not. The check follows the loader's naming, not the folder name.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("dated-1.2.3");
        write(
            &dir.join("SKILL.md"),
            "---\nname: dated\ndescription: x\n---\nbody\n",
        );
        let report = check_paths(&[dir]);
        assert_eq!(report.errors(), 0, "{:?}", report.findings);
        assert_eq!(report.loaded, 1);
    }
}
