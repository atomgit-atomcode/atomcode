//! `PermissionRuleGate` — USER-DECLARED pre-authorization, the missing middle between
//! "approve every call" and `--dangerously-skip-permissions` (approve nothing, ever).
//!
//! ## Why
//!
//! Every existing gate decides from the CALL (is this command destructive? does the target
//! escape the workspace?). None of them lets the user say up front "`git *` is fine in this
//! repo, stop asking". Worse, the one grant users CAN express — the approval panel's
//! "Always" — is scoped PER COMMAND for `bash` (see [`BashTool::always_grant_scope`]), so a
//! command that differs by one argument re-prompts. The only escape hatch was the global
//! `--dangerously-skip-permissions`, which turns off every gate at once.
//!
//! This gate reads a user-declared allow/deny list and answers BEFORE the convenience gates
//! and the generic approval prompt, so a matched `allow` rule runs the call with no prompt
//! and a matched `deny` rule blocks it outright.
//!
//! ## Rule syntax (Claude Code compatible)
//!
//! | rule | matches |
//! |---|---|
//! | `Bash` | every `bash` call |
//! | `Bash(git status)` | exactly that command (whitespace-normalized) |
//! | `BashExact("git status")` | literal complete command; JSON string, no wildcards |
//! | `Bash(git *)` | any command starting `git ` |
//! | `Bash(npm run test:*)` | CC's trailing `:*` prefix form — same as `npm run test*` |
//! | `Read(~/.zshrc)` | `read_file` on that path (`~` expanded, relative joined to cwd) |
//! | `Edit(src/**)` | `edit_file` under `src/` |
//! | `mcp__server__tool` | that MCP tool |
//! | `*` | every tool (only meaningful in `deny`) |
//!
//! Tool names are matched case-insensitively and `_`-insensitively, and CC's short names are
//! aliased to our wire names (`Read`→`read_file`, `Edit`→`edit_file`, `Write`→`write_file`,
//! `LS`→`list_directory`, `MultiEdit`→`parallel_edit_files`), so a `permissions` block copied
//! from a Claude Code `settings.json` works unchanged.
//!
//! In a pattern, `*` matches any run of characters INCLUDING `/` (`**` is accepted and means
//! the same). This is deliberate: a shell command is not a path, and `Bash(python3 *)` must
//! match `python3 /abs/path/x.py`.
//!
//! ## Precedence and the hard floor
//!
//! `deny` is checked first and wins. An `allow` NEVER applies to a call whose arguments
//! reference a sensitive path ([`SensitivePaths::references`]) — a broad `Bash(rm *)` must not
//! silently delete `~/.ssh/id_rsa`. Such a call falls through to the normal gates and still
//! prompts. `deny` is unconditional.
//!
//! Bash argument rules compose per literal command segment, including fixed numeric
//! `for` loops. Every segment must be explicitly allowed or strictly read-only, with
//! at least one explicit grant. Unknown syntax, expansions and file-writing redirects
//! defer to normal gates; denies also inspect nested invocations. A prefix allow never
//! covers an unrelated chained command.
//!
//! ## Ordering
//!
//! Register AFTER the hard boundaries (turn policy, plan mode, `CredentialBashGate`,
//! `SensitivePathGate`, CC `PreToolUse` hooks) and BEFORE the convenience gates
//! ([`OpenFileWorkspaceGate`](super::open_file::OpenFileWorkspaceGate),
//! [`WriteApprovalGate`](super::write_approval::WriteApprovalGate),
//! [`BashWorkspaceGate`](super::bash_workspace_gate::BashWorkspaceGate)) and
//! [`ApprovalMiddleware`](super::approval::ApprovalMiddleware) — a user rule may skip a
//! PROMPT, never a security boundary.
//!
//! [`BashTool::always_grant_scope`]: super::bash::BashTool

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use atomcode_kernel::middleware::{BeforeOutcome, ToolMiddleware};
use atomcode_kernel::request::RequestCtx;
use atomcode_kernel::tool::{Tool, ToolCall};

use super::bash::normalize_command_for_grant;
use super::resolve_path;
use super::sensitive_path::SensitivePaths;

/// What the rule set says about one call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleDecision {
    /// A `deny` rule matched — block the call.
    Deny,
    /// An `allow` rule matched — run it without prompting.
    Allow,
    /// No rule matched — defer to the normal approval flow.
    NoMatch,
}

/// Canonicalize a tool name for comparison: lowercase, `_` removed, then CC's short names
/// folded onto our wire names. So `Read` / `read_file` / `ReadFile` all compare equal.
fn canonical_tool(name: &str) -> String {
    let squashed: String = name
        .chars()
        .filter(|c| *c != '_')
        .flat_map(|c| c.to_lowercase())
        .collect();
    match squashed.as_str() {
        "read" => "readfile".to_string(),
        "write" => "writefile".to_string(),
        "edit" => "editfile".to_string(),
        "ls" | "list" => "listdirectory".to_string(),
        "multiedit" | "paralleledit" => "paralleleditfiles".to_string(),
        "shell" | "terminal" => "bash".to_string(),
        "powershell" => "pwsh".to_string(),
        "todo" => "todowrite".to_string(),
        _ => squashed,
    }
}

/// The tool that runs the same command in the foreground. A deny written for that one is
/// about the command, not about who waits for it: `Bash(git push*)` left `bash_start`
/// free to push. An allow stays with the tool it names.
fn foreground_twin(tool: &str) -> Option<&'static str> {
    match canonical_tool(tool).as_str() {
        "bashstart" => Some("bash"),
        "pwshstart" => Some("pwsh"),
        _ => None,
    }
}

/// Glob-ish match where `*` spans ANY characters (`/` included) and `?` is exactly one.
/// `**` is accepted and behaves as `*`. Everything else is literal.
///
/// Iterative backtracking (no recursion): a pathological pattern from a config file must not
/// blow the stack in the tool path.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    // Last `*` seen and the text position to resume from when a branch fails.
    let (mut star, mut resume) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            // Collapse a `**` (or longer) run into one wildcard.
            while pi < p.len() && p[pi] == '*' {
                pi += 1;
            }
            star = pi;
            resume = ti;
            if pi == p.len() {
                return true; // trailing `*` swallows the rest
            }
        } else if star != usize::MAX {
            pi = star;
            resume += 1;
            ti = resume;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// One parsed rule: a tool plus an optional argument pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionRule {
    raw: String,
    source: Option<String>,
    /// Canonicalized tool name, or `*` for every tool.
    tool: String,
    /// `None` ⇒ the bare `Tool` form: matches any arguments.
    pattern: Option<String>,
    /// Whole-command literal; never participates in wildcard or segment matching.
    exact_command: Option<String>,
}

impl PermissionRule {
    /// Parse one `Tool` / `Tool(pattern)` rule. Returns `None` for a malformed rule
    /// (empty, or an unbalanced paren) so the caller can report it instead of silently
    /// applying something the user did not write.
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        if let Some(encoded) = raw
            .strip_prefix("BashExact(")
            .and_then(|s| s.strip_suffix(')'))
        {
            let command: String = serde_json::from_str(encoded).ok()?;
            if command.trim().is_empty() {
                return None;
            }
            return Some(Self {
                raw: raw.into(),
                source: None,
                tool: "bash".into(),
                pattern: Some(command.clone()),
                exact_command: Some(command),
            });
        }
        let Some(open) = raw.find('(') else {
            if raw.contains(')') {
                return None;
            }
            return Some(Self {
                raw: raw.into(),
                source: None,
                tool: canonical_tool(raw),
                pattern: None,
                exact_command: None,
            });
        };
        if !raw.ends_with(')') {
            return None;
        }
        let tool = raw[..open].trim();
        if tool.is_empty() {
            return None;
        }
        let pattern = raw[open + 1..raw.len() - 1].trim();
        if pattern.is_empty() {
            return None;
        }
        Some(Self {
            raw: raw.into(),
            source: None,
            tool: canonical_tool(tool),
            pattern: Some(pattern.to_string()),
            exact_command: None,
        })
    }

    fn matches_exact(&self, tool: &str, command: Option<&str>) -> bool {
        canonical_tool(tool) == "bash"
            && self
                .exact_command
                .as_deref()
                .is_some_and(|expected| command.is_some_and(|actual| expected == actual))
    }

    fn matches(&self, tool: &str, targets: &[String]) -> bool {
        self.matches_by(tool, targets, wildcard_match)
    }

    /// PowerShell reads `remove-item` as `Remove-Item`.
    fn matches_any_case(&self, tool: &str, targets: &[String]) -> bool {
        self.matches_by(tool, targets, |pattern, text| {
            wildcard_match(&pattern.to_lowercase(), &text.to_lowercase())
        })
    }

    /// `mcp__server` and `mcp__server__*` are every tool of that server.
    fn covers_mcp(&self, tool: &str) -> bool {
        let named = self.raw.split('(').next().unwrap_or_default().trim();
        let Some(server) = named.strip_prefix("mcp__") else {
            return false;
        };
        if named.contains('*') {
            wildcard_match(named, tool)
        } else {
            !server.contains("__")
                && tool
                    .strip_prefix(named)
                    .is_some_and(|rest| rest.starts_with("__"))
        }
    }

    fn matches_by(
        &self,
        tool: &str,
        targets: &[String],
        same: impl Fn(&str, &str) -> bool,
    ) -> bool {
        if self.exact_command.is_some() {
            return false;
        }
        if self.tool != "*" && self.tool != canonical_tool(tool) && !self.covers_mcp(tool) {
            return false;
        }
        let Some(pattern) = &self.pattern else {
            return true; // bare `Tool` — any arguments
        };
        // So is `(*)`, also for an MCP tool, whose arguments name nothing to match.
        if pattern == "*" && tool.starts_with("mcp__") {
            return true;
        }
        // CC spells a bash prefix rule `npm run test:*`; the `:` is its separator, not a
        // literal character of the command. Accept both spellings.
        let pattern = match pattern.strip_suffix(":*") {
            Some(prefix) => format!("{prefix}*"),
            None => pattern.clone(),
        };
        targets.iter().any(|t| same(&pattern, t))
    }
}

/// A parsed `allow` / `deny` rule set. Cheap to consult; built once per assembly.
#[derive(Clone, Debug, Default)]
pub struct PermissionRules {
    allow: Vec<PermissionRule>,
    deny: Vec<PermissionRule>,
    searched: Searched,
}

/// Which files a search opens when its call does not say.
#[derive(Clone, Copy, Debug)]
struct Searched {
    respect_gitignore: bool,
    include_hidden: bool,
    follow_symlinks: bool,
}

impl From<&crate::world::WalkOptions> for Searched {
    fn from(options: &crate::world::WalkOptions) -> Self {
        Self {
            respect_gitignore: options.respect_gitignore,
            include_hidden: options.include_hidden,
            follow_symlinks: options.follow_symlinks,
        }
    }
}

impl Default for Searched {
    fn default() -> Self {
        (&crate::world::WalkOptions::default()).into()
    }
}

impl PermissionRules {
    /// The search tools' configured defaults: a `Read(...)` deny refuses a search
    /// that would open the file, and what it opens depends on them.
    pub fn with_search_defaults(mut self, options: &crate::world::WalkOptions) -> Self {
        self.searched = options.into();
        self
    }

    /// Attach the actual configuration source before merging a scope.
    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        let source = source.into();
        for rule in self.allow.iter_mut().chain(&mut self.deny) {
            rule.source = Some(source.clone());
        }
        self
    }

    /// Explain the same decision used for execution, with matching rule origins.
    pub fn explanation(
        &self,
        sensitive: &SensitivePaths,
        tool: &str,
        args: &str,
        cwd: &Path,
    ) -> String {
        let decision = self.decide(sensitive, tool, args, cwd);
        let mut targets = match_targets(tool, args, cwd);
        let command = serde_json::from_str::<serde_json::Value>(args)
            .ok()
            .and_then(|v| v.get("command").and_then(|c| c.as_str()).map(str::to_owned));
        let segments = if matches!(canonical_tool(tool).as_str(), "bash" | "bashstart") {
            command
                .as_deref()
                .and_then(super::bash::bash_permission_segments)
        } else {
            None
        };
        if let Some(segments) = &segments {
            targets.extend(segments.iter().cloned());
        }
        if matches!(canonical_tool(tool).as_str(), "bash" | "bashstart") {
            if let Some(invocations) = command.as_deref().and_then(super::bash::bash_invocations) {
                targets.extend(
                    invocations
                        .into_iter()
                        .map(super::bash::normalize_invocation_for_grant),
                );
            }
        }
        let denying = self.first_denying(tool, args, cwd);
        let allowed = if command.is_some() {
            targets.clone()
        } else {
            allow_targets(tool, args, cwd)
        };
        let rules = self
            .deny
            .iter()
            .map(|r| ("deny", r))
            .chain(self.allow.iter().map(|r| ("allow", r)));
        let mut notes: Vec<String> = rules
            .filter(|(effect, r)| {
                r.matches_exact(tool, command.as_deref())
                    || r.matches(
                        tool,
                        if *effect == "allow" {
                            &allowed
                        } else {
                            &targets
                        },
                    )
                    || (*effect == "deny" && denying.is_some_and(|denying| denying == *r))
                    || (*effect == "deny"
                        && super::powershell::is_powershell_tool(tool)
                        && (r.matches("bash", &targets)
                            || (tool == "pwsh_start" && r.matches("bash_start", &targets))))
            })
            .map(|(effect, r)| {
                format!(
                    "{effect}: {} [{}]",
                    r.raw,
                    r.source
                        .as_deref()
                        .unwrap_or("startup configuration / injected rules")
                )
            })
            .collect();
        if sensitive.references(args) {
            notes.push("Sensitive arguments require a separate safety approval; allow rules do not bypass it.".into());
        }
        if decision == RuleDecision::NoMatch {
            if let Some(segments) = segments {
                let uncovered: Vec<_> = segments
                    .iter()
                    .filter(|s| {
                        !super::bash::is_read_only_bash(s)
                            && !self
                                .allow
                                .iter()
                                .any(|r| r.matches(tool, std::slice::from_ref(s)))
                    })
                    .cloned()
                    .collect();
                if !uncovered.is_empty() {
                    notes.push(format!(
                        "No project/user allow rule covers: {}",
                        uncovered.join("; ")
                    ));
                }
            } else if command.is_some() {
                notes.push("Shell structure is not eligible for composed command grants.".into());
            }
        }
        if notes.is_empty() {
            "No matching project/user permission rule; ordinary safety checks apply.".into()
        } else {
            notes.join("\n")
        }
    }
    /// Merge another configuration scope. Deny remains dominant across every scope.
    pub fn extend(&mut self, other: Self) {
        self.allow.extend(other.allow);
        self.deny.extend(other.deny);
    }

    /// A bare deny forbids every call of this tool, so it can be omitted from the
    /// model's catalog. Argument-specific rules must keep the tool available.
    pub fn denies_tool(&self, tool: &str) -> bool {
        self.deny
            .iter()
            .filter(|rule| rule.pattern.is_none())
            .any(|rule| {
                rule.matches(tool, &[])
                    || foreground_twin(tool).is_some_and(|twin| rule.matches(twin, &[]))
            })
    }

    /// Whether this set can exclude any tool from a catalog. Allows and
    /// argument-specific denies leave the catalog open.
    pub fn has_tool_denies(&self) -> bool {
        self.deny.iter().any(|rule| rule.pattern.is_none())
    }

    /// Parse both lists. Malformed rules are SKIPPED and returned as the second element so
    /// the caller can warn — a typo must never silently widen or narrow the policy.
    pub fn parse(allow: &[String], deny: &[String]) -> (Self, Vec<String>) {
        let mut invalid = Vec::new();
        let mut parse_list = |list: &[String]| -> Vec<PermissionRule> {
            list.iter()
                .filter_map(|raw| match PermissionRule::parse(raw) {
                    Some(rule) => Some(rule),
                    None => {
                        invalid.push(raw.clone());
                        None
                    }
                })
                .collect()
        };
        let deny = parse_list(deny);
        let allow = parse_list(allow);
        let rules = Self {
            allow,
            deny,
            ..Self::default()
        };
        (rules, invalid)
    }

    /// No rules at all — the gate can be left unregistered.
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }

    /// The deny rule that forbids this call, if one does.
    fn first_denying(&self, tool: &str, args: &str, cwd: &Path) -> Option<&PermissionRule> {
        if self.deny.is_empty() {
            return None;
        }
        let mut targets = match_targets(tool, args, cwd);
        let command = serde_json::from_str::<serde_json::Value>(args)
            .ok()
            .and_then(|v| v.get("command").and_then(|c| c.as_str()).map(str::to_owned));
        if matches!(canonical_tool(tool).as_str(), "bash" | "bashstart") {
            if let Some(command) = command.as_deref() {
                targets.extend(nested_command_targets(command));
            }
        }
        let powershell = super::powershell::is_powershell_tool(tool);
        if powershell {
            targets.extend(command.iter().flat_map(|command| powershell_parts(command)));
        }
        let matches = |r: &PermissionRule, tool: &str| {
            if powershell {
                r.matches_any_case(tool, &targets)
            } else {
                r.matches(tool, &targets)
            }
        };
        let paths = PathCall::of(tool, args, cwd);
        let twin = foreground_twin(tool);
        self.deny.iter().find(|r| {
            r.matches_exact(tool, command.as_deref())
                || matches(r, tool)
                || twin.is_some_and(|twin| {
                    r.matches_exact(twin, command.as_deref()) || matches(r, twin)
                })
                || (powershell
                    && (matches(r, "bash") || (tool == "pwsh_start" && matches(r, "bash_start"))))
                || paths
                    .as_ref()
                    .is_some_and(|paths| paths.reached_by(r, cwd, self.searched))
        })
    }

    /// Decide one call. `deny` wins; `allow` is suppressed for arguments `sensitive`
    /// recognises.
    pub fn decide(
        &self,
        sensitive: &SensitivePaths,
        tool: &str,
        args: &str,
        cwd: &Path,
    ) -> RuleDecision {
        if self.is_empty() {
            return RuleDecision::NoMatch;
        }
        let targets = match_targets(tool, args, cwd);
        let bash = matches!(canonical_tool(tool).as_str(), "bash" | "bashstart");
        let command = serde_json::from_str::<serde_json::Value>(args)
            .ok()
            .and_then(|v| v.get("command").and_then(|c| c.as_str()).map(str::to_owned));
        if self.first_denying(tool, args, cwd).is_some() {
            return RuleDecision::Deny;
        }
        if bash {
            if sensitive.references(args) {
                return RuleDecision::NoMatch;
            }
            let Some(segments) = command
                .as_deref()
                .and_then(super::bash::bash_permission_segments)
            else {
                return RuleDecision::NoMatch;
            };
            // An exact grant of this complete literal script remains valid. A
            // wildcard prefix, however, must vouch for each segment separately.
            let exact_script = self.allow.iter().any(|r| {
                r.matches_exact(tool, command.as_deref())
                    || (r.pattern.as_ref().is_some_and(|p| !p.contains(['*', '?']))
                        && r.matches(tool, &targets))
            });
            let mut authorized = exact_script;
            for segment in segments {
                let allowed = exact_script
                    || self
                        .allow
                        .iter()
                        .any(|r| r.matches(tool, std::slice::from_ref(&segment)));
                authorized |= allowed;
                if !allowed && !super::bash::is_read_only_bash(&segment) {
                    return RuleDecision::NoMatch;
                }
            }
            return if authorized {
                RuleDecision::Allow
            } else {
                RuleDecision::NoMatch
            };
        }
        if tool == "apply_patch" {
            let Some(paths) = serde_json::from_str::<serde_json::Value>(args)
                .ok()
                .and_then(|v| v.get("file_paths").and_then(|v| v.as_array()).cloned())
            else {
                return RuleDecision::NoMatch;
            };
            if paths.is_empty() || sensitive.references(args) {
                return RuleDecision::NoMatch;
            }
            return if paths.iter().all(|path| {
                path.as_str().is_some_and(|path| {
                    let one = serde_json::json!({"file_path": path}).to_string();
                    let targets = allow_targets(tool, &one, cwd);
                    self.allow.iter().any(|r| r.matches(tool, &targets))
                })
            }) {
                RuleDecision::Allow
            } else {
                RuleDecision::NoMatch
            };
        }
        let targets = allow_targets(tool, args, cwd);
        if self.allow.iter().any(|r| r.matches(tool, &targets)) {
            // HARD FLOOR: a user allow-rule pre-authorizes convenience, never a secret. A
            // sensitive target falls through so the normal gates still prompt.
            if sensitive.references(args) || super::powershell::is_powershell_tool(tool) {
                return RuleDecision::NoMatch;
            }
            return RuleDecision::Allow;
        }
        RuleDecision::NoMatch
    }
}

/// The commands of a PowerShell line, for a deny rule to look at each: PowerShell is not
/// parsed, so they are what lies between its separators and brackets outside quotes. A
/// piece too many only denies more.
fn powershell_parts(command: &str) -> Vec<String> {
    let mut quote = None;
    command
        .split(|c| {
            match quote {
                Some(open) if c == open => quote = None,
                Some(_) => {}
                None if matches!(c, '\'' | '"') => quote = Some(c),
                None => return matches!(c, ';' | '|' | '&' | '\n' | '{' | '}' | '(' | ')'),
            }
            false
        })
        .map(|part| {
            let part = part.trim();
            part.strip_prefix(". ").unwrap_or(part).trim_start().into()
        })
        .collect()
}

/// The strings a rule pattern is matched against for this call. `bash` matches on its
/// COMMAND (normalized like the approval grant key, so a cosmetic re-emit still matches);
/// every other tool matches on its path-ish argument, both as written and resolved, so
/// `Read(~/.zshrc)` and `Read(/Users/me/.zshrc)` both work.
fn match_targets(tool: &str, args: &str, cwd: &Path) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(args) else {
        return Vec::new();
    };
    // The shell-executing tools match on their COMMAND. `bash_start` backgrounds a command
    // that is exactly as dangerous as a foreground one, so a rule must reach it too —
    // `command` is not a path key, so without this arm a `BashStart(rm *)` pattern silently
    // matched NOTHING, and a deny rule that never fires is worse than no rule at all.
    if matches!(
        canonical_tool(tool).as_str(),
        "bash" | "bashstart" | "pwsh" | "pwshstart"
    ) {
        return value
            .get("command")
            .and_then(|v| v.as_str())
            .map(|c| {
                if super::powershell::is_powershell_tool(tool) {
                    vec![c.trim().to_string()]
                } else {
                    vec![normalize_command_for_grant(c)]
                }
            })
            .unwrap_or_default();
    }
    let mut targets = Vec::new();
    for raw in super::target_arg_values(args) {
        let resolved = resolve_path(&raw, cwd).to_string_lossy().to_string();
        if resolved != raw {
            push_separator_variants(&mut targets, resolved);
        }
        push_separator_variants(&mut targets, raw);
    }
    targets
}

/// [`match_targets`] for an allow rule. `src/../../etc/x` starts with `src/` and
/// is not in it, so a file named with `..` counts only as the path it comes to.
fn allow_targets(tool: &str, args: &str, cwd: &Path) -> Vec<String> {
    let climbs = |raw: &str| {
        Path::new(raw)
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    };
    let files = super::file_target_arg_values(args);
    if !files.iter().any(|raw| climbs(raw)) {
        return match_targets(tool, args, cwd);
    }
    files
        .iter()
        .flat_map(|raw| {
            let path = resolve_path(raw, cwd);
            path_spellings(&if climbs(raw) { real(&path) } else { path }, cwd)
        })
        .collect()
}

/// Every command a shell line runs, as a deny rule would spell it: as written,
/// and with the quoting a shell removes gone.
fn nested_command_targets(command: &str) -> Vec<String> {
    let mut targets: Vec<String> = super::bash::bash_invocations(command)
        .unwrap_or_default()
        .into_iter()
        .map(super::bash::normalize_invocation_for_grant)
        .collect();
    for nested in super::shell_commands::shell_commands(command).commands {
        targets.push(super::shell_commands::unquote(&nested));
        targets.push(normalize_command_for_grant(&nested));
    }
    targets
}

/// Tools that open files a `Read(…)` / `Edit(…)` deny is about. A rule that
/// names one of them speaks for the others: refusing `edit_file` on a path and
/// letting `write_file` replace it would protect nothing.
const READING: &[&str] = &[
    "readfile",
    "readsymbol",
    "listsymbols",
    "openfile",
    "grep",
    "astgrep",
];
const EDITING: &[&str] = &[
    "editfile",
    "writefile",
    "paralleleditfiles",
    "searchreplace",
    "applypatch",
    "importpatch",
];

/// The files one call names, for the path deny rules.
struct PathCall {
    family: &'static [&'static str],
    paths: Vec<PathBuf>,
    search: Option<Search>,
}

/// What a search over a directory opens there, and what it looks for. Each tool has its own
/// way of telling both, and a rule holds only as far as it is read the way the tool does.
struct Search {
    tool: SearchTool,
    args: serde_json::Value,
}

#[derive(Clone, Copy, PartialEq)]
enum SearchTool {
    Grep,
    Replace,
    /// By syntax, in the files the globs name, which come before any ignore file.
    Syntax,
}

impl SearchTool {
    fn of(canonical: &str) -> Option<Self> {
        match canonical {
            "grep" => Some(Self::Grep),
            "searchreplace" => Some(Self::Replace),
            "astgrep" => Some(Self::Syntax),
            _ => None,
        }
    }
}

impl Search {
    fn text(&self, key: &str) -> Option<&str> {
        self.args.get(key).and_then(|v| v.as_str())
    }

    fn flag(&self, key: &str, default: bool) -> bool {
        let given = self.args.get(key).and_then(|v| v.as_bool());
        given.unwrap_or(default)
    }

    /// The files of a search over `root` it is limited to; a glob nobody can read is
    /// refused by the tool itself.
    fn file_filter(&self, root: &Path, cwd: &Path) -> Box<dyn Fn(&Path) -> bool> {
        let glob = self.text("glob").or_else(|| self.text("include"));
        match (self.tool, glob) {
            (SearchTool::Grep, Some(globs)) => {
                let bases = vec![root.into(), real(root), cwd.into(), real(cwd)];
                if let Ok(filter) = super::glob::FileFilter::new(globs, bases) {
                    return Box::new(move |path| filter.lets_through(path));
                }
            }
            (SearchTool::Replace, Some(glob)) => {
                if let Ok(glob) = super::search_replace::FileGlob::new(glob) {
                    let resolved = real(root);
                    let root = root.to_path_buf();
                    return Box::new(move |path| glob.is_match(path, &root, Some(&resolved)));
                }
            }
            _ => {}
        }
        Box::new(|_| true)
    }

    /// Whether one of `files` holds what is looked for. What cannot be looked for is refused
    /// by the tool itself, and taken as found.
    fn finds_any(&self, mut files: impl Iterator<Item = PathBuf>) -> bool {
        match self.tool {
            SearchTool::Grep => {
                let pattern = self.text("pattern").unwrap_or_default();
                crate::world::found_in_any(pattern, &mut files)
            }
            SearchTool::Syntax => {
                let word = regex::escape(&literal_word(&self.args));
                crate::world::found_in_any(&word, &mut files)
            }
            SearchTool::Replace => {
                let search = self.text("search").unwrap_or_default();
                let regex = self
                    .flag("regex", false)
                    .then(|| super::search_replace::compile_search(search));
                match regex.transpose() {
                    Ok(regex) => Some(files.any(|path| {
                        super::search_replace::found_in(&path, regex.as_ref(), search)
                    })),
                    Err(_) => None,
                }
            }
        }
        .unwrap_or_else(|| files.next().is_some())
    }
}

impl PathCall {
    fn of(tool: &str, args: &str, cwd: &Path) -> Option<Self> {
        let tool = canonical_tool(tool);
        let family = [READING, EDITING]
            .into_iter()
            .find(|family| family.contains(&tool.as_str()))?;
        let mut value = serde_json::from_str::<serde_json::Value>(args).ok()?;
        let mut named = super::file_target_arg_values(args);
        if let Some(files) = value.get("files").and_then(|v| v.as_array()) {
            named.extend(files.iter().filter_map(|file| {
                file.get("path")
                    .or_else(|| file.get("file_path"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            }));
        }
        let search = SearchTool::of(&tool);
        if let Some(paths) = value.get("paths").and_then(|v| v.as_array()) {
            let paths: Vec<String> = paths
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            match search {
                // A glob among them is no path, but says what to open in the working
                // directory.
                Some(SearchTool::Syntax) => {
                    let argv = super::ast_grep::search_paths(&paths, cwd).unwrap_or(paths);
                    let (globs, paths): (Vec<_>, Vec<_>) = argv
                        .into_iter()
                        .partition(|arg| arg.starts_with(super::ast_grep::GLOBS));
                    value["globs"] = globs.into();
                    named.extend(paths);
                }
                _ => named.extend(paths),
            }
        }
        named.retain(|path| !path.trim().is_empty());
        if named.is_empty() && search.is_some() {
            named.push(".".into());
        }
        let resolved = |raw: &String| match tool.as_str() {
            "openfile" => super::open_file::local_path(raw, cwd),
            _ => resolve_path(raw, cwd),
        };
        Some(Self {
            family,
            paths: named.iter().map(resolved).collect(),
            search: search.map(|tool| Search { tool, args: value }),
        })
    }

    fn reached_by(&self, rule: &PermissionRule, cwd: &Path, searched: Searched) -> bool {
        let (Some(pattern), None) = (&rule.pattern, &rule.exact_command) else {
            return false;
        };
        if rule.tool != "*" && !self.family.contains(&rule.tool.as_str()) {
            return false;
        }
        let rule = PathPattern::of(pattern, cwd);
        self.paths.iter().any(|path| {
            rule.matches(&path_spellings(path, cwd))
                || self.search.as_ref().is_some_and(|search| {
                    path.is_dir() && rule.found_by(search, path, cwd, searched)
                })
        })
    }
}

/// The longest word of a syntax pattern that has to be in a file for it to
/// match: `$X.unwrap()` cannot be found where `unwrap` is not written.
fn literal_word(search: &serde_json::Value) -> String {
    let pattern = ["pattern", "pat"]
        .iter()
        .find_map(|key| search.get(*key).and_then(|v| v.as_str()))
        .unwrap_or_default();
    pattern
        .split(|c: char| !(c == '_' || c == '$' || c.is_ascii_alphanumeric()))
        .filter(|word| !word.contains('$'))
        .max_by_key(|word| word.len())
        .unwrap_or_default()
        .to_string()
}

/// A rule's path pattern, ready to be held against files.
struct PathPattern {
    /// As written without `./`, and with the directories before its first
    /// wildcard resolved the way the path it is held to is.
    spellings: Vec<String>,
    /// Those directories: nothing outside them can match. Empty when the
    /// pattern opens with a wildcard and applies anywhere.
    within: Vec<PathBuf>,
}

impl PathPattern {
    fn of(pattern: &str, cwd: &Path) -> Self {
        let written = pattern.strip_prefix("./").unwrap_or(pattern);
        let mut spellings = vec![written.to_string()];
        let mut within = Vec::new();
        let literal = &written[..written.find(['*', '?']).unwrap_or(written.len())];
        if !literal.is_empty() {
            let (named, rest) = match literal.rfind('/') {
                Some(0) => (PathBuf::from("/"), &written[1..]),
                Some(end) => (resolve_path(&written[..end], cwd), &written[end + 1..]),
                None => (cwd.to_path_buf(), written),
            };
            for base in [lexical(&named), real(&named)] {
                push_separator_variants(
                    &mut spellings,
                    format!("{}/{}", base.to_string_lossy().trim_end_matches('/'), rest),
                );
                within.push(base);
            }
        }
        Self { spellings, within }
    }

    fn matches(&self, path: &[String]) -> bool {
        path.iter()
            .any(|path| self.spellings.iter().any(|rule| wildcard_match(rule, path)))
    }

    /// Whether a search or bulk replace over `root` would open a file this
    /// pattern names and find its text there. A file it would pass over anyway
    /// is no reason to refuse, so a rule about one directory leaves the rest of
    /// the project searchable.
    fn found_by(&self, search: &Search, root: &Path, cwd: &Path, searched: Searched) -> bool {
        let honor_ignores = search.flag("respect_gitignore", searched.respect_gitignore);
        let follow_links = search.flag("follow_symlinks", searched.follow_symlinks);
        let include_hidden = search.flag("include_hidden", searched.include_hidden);
        let opened = search.file_filter(root, cwd);
        // Without links to follow, a file is spelled like the root it is under:
        // resolving every file of a large project would cost more than the search.
        let roots = path_spellings(root, cwd);
        let spelled = |path: &Path, link: bool| match path.strip_prefix(root) {
            Ok(inside) if !follow_links && !link => {
                let inside = inside.to_string_lossy();
                let mut spellings: Vec<String> = roots
                    .iter()
                    .filter(|root| root.ends_with(['/', '\\']))
                    .map(|root| format!("{root}{inside}"))
                    .collect();
                if spelled_from_here(root, cwd) {
                    push_separator_variants(&mut spellings, inside.into_owned());
                }
                spellings
            }
            _ => path_spellings(path, cwd),
        };
        let within = self.within.clone();
        let places = [lexical(root), real(root)];
        let top = root.to_path_buf();
        let mut walk = ignore::WalkBuilder::new(root);
        if let Some(globs) = syntax_globs(search, cwd) {
            walk.overrides(globs);
        }
        let named = walk
            .hidden(!include_hidden)
            .git_ignore(honor_ignores)
            .git_global(honor_ignores)
            .git_exclude(honor_ignores)
            .ignore(honor_ignores)
            .parents(honor_ignores)
            .follow_links(follow_links)
            .filter_entry(move |entry| {
                // Only the directories on the way to the pattern's own, and links, which may
                // lead there from anywhere: one to a file is searched like the file.
                if within.is_empty() || follow_links || entry.path_is_symlink() {
                    return true;
                }
                let Ok(inside) = entry.path().strip_prefix(&top) else {
                    return true;
                };
                places.iter().map(|place| place.join(inside)).any(|at| {
                    within
                        .iter()
                        .any(|base| base.starts_with(&at) || at.starts_with(base))
                })
            })
            .build()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry.file_type().is_some_and(|kind| kind.is_file())
                    || entry.path_is_symlink() && entry.path().is_file()
            })
            .filter(|entry| opened(entry.path()))
            .filter(|entry| self.matches(&spelled(entry.path(), entry.path_is_symlink())))
            .map(ignore::DirEntry::into_path);
        search.finds_any(named)
    }
}

/// The globs a search by syntax was given, as `ast-grep` reads them. `None` when there are
/// none, or none it could read: then every file counts.
fn syntax_globs(search: &Search, cwd: &Path) -> Option<ignore::overrides::Override> {
    let globs = search.args.get("globs")?.as_array()?;
    if search.tool != SearchTool::Syntax || globs.is_empty() {
        return None;
    }
    let mut overrides = ignore::overrides::OverrideBuilder::new(cwd);
    for glob in globs.iter().filter_map(|glob| glob.as_str()) {
        overrides
            .add(glob.strip_prefix(super::ast_grep::GLOBS)?)
            .ok()?;
    }
    overrides.build().ok()
}

/// Whether `root` is the working directory, so what is in it is named bare.
fn spelled_from_here(root: &Path, cwd: &Path) -> bool {
    real(root) == real(cwd)
}

/// `path` without `.` and `..`, by name alone.
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Where `path` really is, links followed; the part that does not exist yet is
/// kept as named.
fn real(path: &Path) -> PathBuf {
    let mut existing = path;
    let mut rest = Vec::new();
    loop {
        if let Ok(found) = crate::pathnorm::canonicalize(existing) {
            let mut found = found;
            found.extend(rest.iter().rev());
            return lexical(&found);
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return lexical(path);
        };
        rest.push(name);
        existing = parent;
    }
}

/// Every way a rule might name `path`: absolute and relative to the working
/// directory, as named and with links followed. A directory also gets a
/// trailing separator, so `secrets/**` covers `secrets` itself.
fn path_spellings(path: &Path, cwd: &Path) -> Vec<String> {
    let mut spellings = Vec::new();
    for at in [lexical(path), real(path)] {
        let directory = at.is_dir();
        let mut add = |spelling: String| {
            if spelling.is_empty() {
                return;
            }
            if directory {
                push_separator_variants(
                    &mut spellings,
                    format!("{}/", spelling.trim_end_matches(['/', '\\'])),
                );
            }
            push_separator_variants(&mut spellings, spelling);
        };
        for base in [lexical(cwd), real(cwd)] {
            if let Ok(relative) = at.strip_prefix(&base) {
                add(relative.to_string_lossy().into_owned());
            }
        }
        add(at.to_string_lossy().into_owned());
    }
    spellings
}

/// Add a path as written, plus — on Windows only — its other-separator twin.
///
/// Windows accepts both separators, so a rule a person wrote the way they read paths
/// (`Read(src/**)`) has to reach the `\`-spelled target the platform produced, and a
/// `\`-style rule the `/` target a model typed. Without the twin such a rule matched
/// nothing and every matching call silently fell back to an approval prompt. On unix a
/// backslash is an ordinary filename character, not a separator, so no twin is invented.
fn push_separator_variants(targets: &mut Vec<String>, target: String) {
    if cfg!(windows) {
        for variant in [target.replace('/', "\\"), target.replace('\\', "/")] {
            if variant != target && !targets.contains(&variant) {
                targets.push(variant);
            }
        }
    }
    targets.push(target);
}

/// Middleware form of [`PermissionRules`]. Clone-cheap (Arc-backed).
pub struct PermissionRuleGate {
    rules: Arc<PermissionRules>,
    /// LIVE working dir — the same handle the other gates read, so a `/cd` moves the
    /// baseline a relative path rule resolves against.
    cwd: Arc<RwLock<PathBuf>>,
    sensitive: SensitivePaths,
}

impl PermissionRuleGate {
    pub fn new(
        rules: Arc<PermissionRules>,
        cwd: Arc<RwLock<PathBuf>>,
        sensitive: SensitivePaths,
    ) -> Self {
        Self {
            rules,
            cwd,
            sensitive,
        }
    }

    /// Gate over a FIXED workspace root (tests / assemblies with an immutable working dir).
    pub fn pinned(rules: PermissionRules, root: PathBuf, sensitive: SensitivePaths) -> Self {
        Self::new(Arc::new(rules), Arc::new(RwLock::new(root)), sensitive)
    }
}

#[async_trait]
impl ToolMiddleware for PermissionRuleGate {
    async fn before(
        &self,
        call: &mut ToolCall,
        tool: &Arc<dyn Tool>,
        _rt: &RequestCtx,
    ) -> BeforeOutcome {
        // A poisoned cwd lock only costs relative-path resolution; match on the raw
        // argument rather than failing the call.
        let cwd = self
            .cwd
            .read()
            .ok()
            .map(|g| g.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        match self
            .rules
            .decide(&self.sensitive, tool.name(), &call.arguments, &cwd)
        {
            RuleDecision::Allow => BeforeOutcome::Allow {
                reason: Some(self.rules.explanation(
                    &self.sensitive,
                    tool.name(),
                    &call.arguments,
                    &cwd,
                )),
            },
            RuleDecision::Deny => BeforeOutcome::deny(format!(
                "blocked by a [permissions] deny rule: {}",
                self.rules
                    .explanation(&self.sensitive, tool.name(), &call.arguments, &cwd)
            )),
            RuleDecision::NoMatch => BeforeOutcome::Proceed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_commands_preserve_windows_prefixes_and_do_not_expand_wildcards() {
        let guard = crate::tools::sensitive_path::test_guard();
        let command = r#"rm '\\?\C:\repo\target?*'"#;
        let rule = format!("BashExact({})", serde_json::to_string(command).unwrap());
        let parsed = rules(&[&rule], &[]);
        for (actual, expected) in [
            (command.to_owned(), RuleDecision::Allow),
            (command.replace('?', "X"), RuleDecision::NoMatch),
            (command.replace('*', "other"), RuleDecision::NoMatch),
            (format!("{command} && rm other"), RuleDecision::NoMatch),
        ] {
            assert_eq!(
                parsed.decide(
                    &guard,
                    "bash",
                    &serde_json::json!({"command":actual}).to_string(),
                    &cwd()
                ),
                expected
            );
        }
        let deny = rules(&[&rule], &["Bash(rm *)"]);
        assert_eq!(
            deny.decide(
                &guard,
                "bash",
                &serde_json::json!({"command":command}).to_string(),
                &cwd()
            ),
            RuleDecision::Deny
        );
        assert_eq!(
            rules(&[], &[&rule]).decide(
                &guard,
                "bash",
                &serde_json::json!({"command":command}).to_string(),
                &cwd()
            ),
            RuleDecision::Deny
        );
        assert!(PermissionRule::parse("BashExact(not-json)").is_none());
    }

    #[test]
    fn exact_commands_keep_sensitive_and_shell_eligibility_floors() {
        let guard = crate::tools::sensitive_path::test_guard();
        for command in ["rm ~/.ssh/id_rsa", "rm $(echo target)"] {
            let rule = format!("BashExact({})", serde_json::to_string(command).unwrap());
            assert_eq!(
                rules(&[&rule], &[]).decide(
                    &guard,
                    "bash",
                    &serde_json::json!({"command":command}).to_string(),
                    &cwd()
                ),
                RuleDecision::NoMatch
            );
        }
        let rule = r#"BashExact("rm scratch")"#;
        for tool in ["pwsh", "bash_start"] {
            assert_eq!(
                rules(&[rule], &[]).decide(
                    &guard,
                    tool,
                    &serde_json::json!({"command":"rm scratch"}).to_string(),
                    &cwd()
                ),
                RuleDecision::NoMatch
            );
        }
    }

    #[test]
    fn exact_commands_do_not_collapse_quoted_whitespace() {
        let guard = crate::tools::sensitive_path::test_guard();
        let rule = format!("BashExact({})", serde_json::to_string("rm 'a  b'").unwrap());
        let parsed = rules(&[&rule], &[]);
        for command in [" rm 'a  b'", "rm 'a  b' ", "rm 'a  b'\n"] {
            assert_eq!(
                parsed.decide(
                    &guard,
                    "bash",
                    &serde_json::json!({"command":command}).to_string(),
                    &cwd()
                ),
                RuleDecision::NoMatch
            );
        }
        assert_eq!(
            parsed.decide(
                &guard,
                "bash",
                &serde_json::json!({"command":"rm 'a  b'"}).to_string(),
                &cwd()
            ),
            RuleDecision::Allow
        );
        assert_eq!(
            parsed.decide(
                &guard,
                "bash",
                &serde_json::json!({"command":"rm 'a b'"}).to_string(),
                &cwd()
            ),
            RuleDecision::NoMatch
        );
    }

    #[test]
    fn powershell_deny_patterns_match_commands_and_bash_allows_never_cross_dialects() {
        let guard = crate::tools::sensitive_path::test_guard();
        let args = r#"{"command":"Remove-Item 'C:\\temp\\data'"}"#;
        for tool in ["pwsh", "pwsh_start"] {
            assert_eq!(
                rules(&[], &["Bash(*)"]).decide(&guard, tool, args, &cwd()),
                RuleDecision::Deny
            );
            assert_eq!(
                rules(&[], &["Pwsh(Remove-Item*)", "PwshStart(Remove-Item*)"]).decide(
                    &guard,
                    tool,
                    args,
                    &cwd()
                ),
                RuleDecision::Deny
            );
            assert_eq!(
                rules(&["Bash(*)", "Pwsh(*)", "PwshStart(*)"], &[]).decide(
                    &guard,
                    tool,
                    args,
                    &cwd()
                ),
                RuleDecision::NoMatch
            );
        }
    }

    fn cwd() -> PathBuf {
        PathBuf::from("/work")
    }

    fn rules(allow: &[&str], deny: &[&str]) -> PermissionRules {
        let allow: Vec<String> = allow.iter().map(|s| s.to_string()).collect();
        let deny: Vec<String> = deny.iter().map(|s| s.to_string()).collect();
        let (rules, invalid) = PermissionRules::parse(&allow, &deny);
        assert!(invalid.is_empty(), "unexpected invalid rules: {invalid:?}");
        rules
    }

    fn bash_args(cmd: &str) -> String {
        serde_json::json!({ "command": cmd }).to_string()
    }

    #[test]
    fn permission_explanations_name_sources_uncovered_segments_and_nested_denies() {
        let guard = crate::tools::sensitive_path::test_guard();
        let policy = rules(&["Bash(cargo test *)"], &["Bash(rm *)"])
            .with_source("/project/settings.local.json");
        let partial = policy.explanation(
            &guard,
            "bash",
            &bash_args("cargo test ok && touch result"),
            &cwd(),
        );
        assert!(partial.contains("allow: Bash(cargo test *) [/project/settings.local.json]"));
        assert!(partial.contains("No project/user allow rule covers: touch result"));
        let denied = policy.explanation(
            &guard,
            "bash",
            &bash_args("for i in $(seq 2); do rm -rf scratch; done"),
            &cwd(),
        );
        assert!(denied.contains("deny: Bash(rm *) [/project/settings.local.json]"));
    }

    #[test]
    fn authorized_tests_compose_with_literal_loops_and_readonly_helpers() {
        let guard = crate::tools::sensitive_path::test_guard();
        let policy = rules(
            &["Bash(cargo test *)"],
            &["Bash(cargo test blocked*)", "Bash(rm *)"],
        );
        let command = "cd /work && for i in 1 2 3; do cargo test --bin ponent defense_tests 2>&1 | tail -5; done";
        assert_eq!(
            policy.decide(&guard, "bash", &bash_args(command), &cwd()),
            RuleDecision::Allow
        );
        assert!(!super::super::bash::is_read_only_bash(command));
        let exact = "cargo test ok && touch explicitly-authorized";
        assert_eq!(
            rules(&[&format!("Bash({exact})")], &[]).decide(
                &guard,
                "bash",
                &bash_args(exact),
                &cwd()
            ),
            RuleDecision::Allow
        );
        assert_eq!(
            rules(&[], &[]).decide(&guard, "bash", &bash_args(command), &cwd()),
            RuleDecision::NoMatch
        );
        for command in [
            "for i in 1 2; do cargo test blocked; done",
            "cargo test ok && rm -rf out",
        ] {
            assert_eq!(
                policy.decide(&guard, "bash", &bash_args(command), &cwd()),
                RuleDecision::Deny
            );
        }
        for command in [
            "cargo test ok && touch unapproved",
            "for i in 1 2; do cargo test ok; cd ..; done",
            "cd /work && for i in 1 2; do command cd ..; cargo test ok; done",
            "cd /work && for i in 1 2; do 'c''d' ..; cargo test ok; done",
            "for i in $(seq 3); do cargo test ok; done",
            "for PATH in 1 2; do cargo test ok; done",
            "CDPATH=/private; cd src; for i in 1 2; do cargo test ok; done",
            "printf -v CDPATH /private; cd src; for i in 1 2; do cargo test ok; done",
            "trap 'cd /private' DEBUG; cd src; for i in 1 2; do cargo test ok; done",
            "while true; do cargo test ok; done",
            "cargo test $(touch bad)",
            "cargo test ok > /tmp/unapproved",
            "cargo test ok &",
        ] {
            assert_eq!(
                policy.decide(&guard, "bash", &bash_args(command), &cwd()),
                RuleDecision::NoMatch,
                "{command}"
            );
        }
    }

    #[test]
    fn merged_scopes_keep_denies_dominant_and_only_bare_denies_hide_tools() {
        let mut merged = rules(&["WebSearch", "Bash(python3 *)"], &["WebFetch"]);
        merged.extend(rules(
            &["WebFetch"],
            &["WebSearch", "Bash(python3 blocked.py)", "Read(private/**)"],
        ));
        assert!(merged.denies_tool("web_search"));
        assert!(merged.denies_tool("WEB_FETCH"));
        assert!(!merged.denies_tool("bash"));
        assert!(!merged.denies_tool("read_file"));
        assert_eq!(
            merged.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("python3 blocked.py"),
                &cwd()
            ),
            RuleDecision::Deny
        );
        assert_eq!(
            merged.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("python3 /tmp/allowed.py"),
                &cwd()
            ),
            RuleDecision::Allow
        );
        assert!(rules(&[], &["*"]).denies_tool("mcp__server__tool"));
    }

    #[test]
    fn wildcard_star_crosses_slashes() {
        // The whole point: a command argument is not a path segment.
        assert!(wildcard_match("python3 *", "python3 /home/u/x.py"));
        assert!(wildcard_match("git *", "git commit -m msg"));
        assert!(!wildcard_match("git *", "npm run git"));
        assert!(wildcard_match("*", "anything at all"));
        assert!(wildcard_match("a?c", "abc"));
        assert!(!wildcard_match("a?c", "ac"));
        assert!(wildcard_match("src/**/*.rs", "src/a/b/c.rs"));
        assert!(wildcard_match("exact", "exact"));
        assert!(!wildcard_match("exact", "exactly"));
    }

    /// A backtracking matcher must not go exponential (or blow the stack) on the classic
    /// adversarial pattern — this comes from a user-editable config file.
    #[test]
    fn wildcard_match_handles_pathological_pattern() {
        let pattern = "a*a*a*a*a*a*a*a*b";
        let text = "a".repeat(64);
        assert!(!wildcard_match(pattern, &text));
    }

    #[test]
    fn bare_tool_rule_matches_any_args() {
        let r = rules(&["Bash"], &[]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("rm -rf build"),
                &cwd()
            ),
            RuleDecision::Allow
        );
    }

    #[test]
    fn command_pattern_scopes_the_grant() {
        let r = rules(&["Bash(git *)"], &[]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("git status"),
                &cwd()
            ),
            RuleDecision::Allow
        );
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("rm -rf /"),
                &cwd()
            ),
            RuleDecision::NoMatch
        );
    }

    /// The exact gap this feature closes: the approval panel's "Always" is per-command, so
    /// a second, slightly different command re-prompts. One rule covers the whole family.
    #[test]
    fn one_rule_covers_a_command_family() {
        let r = rules(&["Bash(python3 *)"], &[]);
        for cmd in [
            "python3 a.py",
            "python3 -c 'print(1)'",
            "python3 /home/u/下载/b.py",
        ] {
            assert_eq!(
                r.decide(
                    &crate::tools::sensitive_path::test_guard(),
                    "bash",
                    &bash_args(cmd),
                    &cwd()
                ),
                RuleDecision::Allow,
                "{cmd}"
            );
        }
    }

    #[test]
    fn cc_colon_star_prefix_form_is_accepted() {
        let r = rules(&["Bash(npm run test:*)"], &[]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("npm run test -- --watch"),
                &cwd()
            ),
            RuleDecision::Allow
        );
    }

    #[test]
    fn deny_beats_allow() {
        let r = rules(&["Bash"], &["Bash(rm *)"]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("ls"),
                &cwd()
            ),
            RuleDecision::Allow
        );
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("rm -rf build"),
                &cwd()
            ),
            RuleDecision::Deny
        );
    }

    /// HARD FLOOR: a broad allow rule must not become a silent credential exfiltration path.
    #[test]
    fn allow_never_applies_to_a_sensitive_target() {
        let r = rules(&["Bash", "Read"], &[]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("cat ~/.ssh/id_rsa"),
                &cwd()
            ),
            RuleDecision::NoMatch
        );
        let args = serde_json::json!({ "file_path": "/home/u/.ssh/id_rsa" }).to_string();
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "read_file",
                &args,
                &cwd()
            ),
            RuleDecision::NoMatch
        );
    }

    /// …but a deny rule still applies to one (deny is unconditional).
    #[test]
    fn deny_still_applies_to_a_sensitive_target() {
        let r = rules(&[], &["Bash"]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("cat ~/.ssh/id_rsa"),
                &cwd()
            ),
            RuleDecision::Deny
        );
    }

    #[test]
    fn cc_short_tool_names_alias_onto_wire_names() {
        for (rule, wire) in [
            ("Read", "read_file"),
            ("Write", "write_file"),
            ("Edit", "edit_file"),
            ("LS", "list_directory"),
            ("MultiEdit", "parallel_edit_files"),
        ] {
            let r = rules(&[rule], &[]);
            let args = serde_json::json!({ "file_path": "/work/x.rs" }).to_string();
            assert_eq!(
                r.decide(
                    &crate::tools::sensitive_path::test_guard(),
                    wire,
                    &args,
                    &cwd()
                ),
                RuleDecision::Allow,
                "{rule}"
            );
        }
    }

    /// The TUI hands the approval panel a PascalCase display name; rules must match either
    /// spelling so a rule written as `ReadFile` behaves like `Read`.
    #[test]
    fn tool_name_match_is_case_and_underscore_insensitive() {
        let r = rules(&["ReadFile"], &[]);
        let args = serde_json::json!({ "file_path": "/work/x.rs" }).to_string();
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "read_file",
                &args,
                &cwd()
            ),
            RuleDecision::Allow
        );
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "Read_File",
                &args,
                &cwd()
            ),
            RuleDecision::Allow
        );
    }

    #[test]
    fn path_rule_matches_raw_and_resolved_forms() {
        let r = rules(&["Read(/work/src/**)"], &[]);
        // Relative as written, absolute after resolution against the cwd.
        let args = serde_json::json!({ "file_path": "src/main.rs" }).to_string();
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "read_file",
                &args,
                &cwd()
            ),
            RuleDecision::Allow
        );
        let outside = serde_json::json!({ "file_path": "/etc/hosts" }).to_string();
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "read_file",
                &outside,
                &cwd()
            ),
            RuleDecision::NoMatch
        );
    }

    /// A rule is written the way a person reads paths — usually with `/` — while Windows
    /// hands the call a `\`-spelled argument. Without the twin such a rule matched nothing
    /// and every one of those calls fell back to an approval prompt.
    #[cfg(windows)]
    #[test]
    fn a_slash_rule_reaches_the_backslash_spelling_windows_produces() {
        let r = rules(&["Read(C:/work/src/**)"], &[]);
        let args = serde_json::json!({ "file_path": "C:\\work\\src\\main.rs" }).to_string();
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "read_file",
                &args,
                &cwd()
            ),
            RuleDecision::Allow
        );
        // The reverse: a rule written with Windows separators still reaches the `/`
        // argument a model typed.
        let r = rules(&[r"Read(C:\work\src\**)"], &[]);
        let args = serde_json::json!({ "file_path": "C:/work/src/main.rs" }).to_string();
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "read_file",
                &args,
                &cwd()
            ),
            RuleDecision::Allow
        );
        // The twin must not widen a rule past the path it names.
        let args = serde_json::json!({ "file_path": "C:\\work\\other\\main.rs" }).to_string();
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "read_file",
                &args,
                &cwd()
            ),
            RuleDecision::NoMatch
        );
    }

    #[test]
    fn star_tool_matches_everything() {
        let r = rules(&[], &["*"]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("ls"),
                &cwd()
            ),
            RuleDecision::Deny
        );
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "web_fetch",
                "{}",
                &cwd()
            ),
            RuleDecision::Deny
        );
    }

    #[test]
    fn mcp_tool_names_are_matchable() {
        let r = rules(&["mcp__playwright__navigate"], &[]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "mcp__playwright__navigate",
                "{}",
                &cwd()
            ),
            RuleDecision::Allow
        );
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "mcp__playwright__click",
                "{}",
                &cwd()
            ),
            RuleDecision::NoMatch
        );
    }

    #[test]
    fn a_rule_can_name_every_tool_of_an_mcp_server() {
        let decide = |rules: &PermissionRules, tool: &str| {
            let guard = crate::tools::sensitive_path::test_guard();
            rules.decide(&guard, tool, "{}", &cwd())
        };
        for all in ["mcp__git_hub", "mcp__git_hub__*", "mcp__git_hub__*(*)"] {
            let denied = rules(&[], &[all]);
            assert_eq!(
                decide(&denied, "mcp__git_hub__push"),
                RuleDecision::Deny,
                "{all}"
            );
            for other in ["mcp__git_hub2__push", "mcp__docs__read", "bash"] {
                assert_eq!(
                    decide(&denied, other),
                    RuleDecision::NoMatch,
                    "{all}: {other}"
                );
            }
        }
        assert!(rules(&[], &["mcp__git_hub"]).denies_tool("mcp__git_hub__push"));
        let read_only = rules(&["mcp__git_hub__get_*"], &[]);
        assert_eq!(
            decide(&read_only, "mcp__git_hub__get_issue"),
            RuleDecision::Allow
        );
        assert_eq!(
            decide(&read_only, "mcp__git_hub__push"),
            RuleDecision::NoMatch
        );
    }

    /// A rule written for the background shell tool must actually match it. Before this,
    /// `command` was not a path key and only `bash` had a command arm, so every
    /// `BashStart(...)` PATTERN matched nothing — including deny rules.
    #[test]
    fn background_shell_tool_matches_command_rules() {
        let r = rules(&[], &["BashStart(rm *)"]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash_start",
                &bash_args("rm -rf /"),
                &cwd()
            ),
            RuleDecision::Deny
        );
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash_start",
                &bash_args("git status"),
                &cwd()
            ),
            RuleDecision::NoMatch
        );
        // A rule naming one shell tool does not leak onto the other.
        let only_fg = rules(&["Bash(git *)"], &[]);
        assert_eq!(
            only_fg.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash_start",
                &bash_args("git status"),
                &cwd()
            ),
            RuleDecision::NoMatch
        );
    }

    /// What a deny forbids is the command. Started in the background it is the same one.
    #[test]
    fn a_deny_for_the_shell_covers_starting_the_command_in_the_background() {
        let decide = |rules: &PermissionRules, tool: &str, command: &str| {
            let sensitive = crate::tools::sensitive_path::test_guard();
            rules.decide(&sensitive, tool, &bash_args(command), &cwd())
        };
        let push = rules(&[], &["Bash(git push*)", "Pwsh(Remove-Item*)"]);
        for command in ["git push origin main", "cd x && git push"] {
            assert_eq!(decide(&push, "bash_start", command), RuleDecision::Deny);
        }
        assert_eq!(
            decide(&push, "bash_start", "git status"),
            RuleDecision::NoMatch
        );
        assert_eq!(
            decide(&push, "pwsh_start", "Remove-Item x"),
            RuleDecision::Deny
        );
        // In PowerShell too, wherever it stands and however it is written.
        for command in [
            "Set-Location sub; git push",
            "& git push",
            "if ($ok) { Git Push origin }",
            "Get-ChildItem x | remove-item -Recurse",
        ] {
            assert_eq!(
                decide(&push, "pwsh", command),
                RuleDecision::Deny,
                "{command}"
            );
        }
        for command in ["git status", "Write-Output 'then; git push'"] {
            assert_eq!(
                decide(&push, "pwsh", command),
                RuleDecision::NoMatch,
                "{command}"
            );
        }
        let bare = rules(&[], &["Bash"]);
        assert!(bare.denies_tool("bash_start"));
        assert_eq!(decide(&bare, "bash_start", "ls"), RuleDecision::Deny);
        assert!(!rules(&[], &["BashStart"]).denies_tool("bash"));
    }

    #[test]
    fn malformed_rules_are_reported_not_silently_applied() {
        let (rules, invalid) = PermissionRules::parse(
            &[
                "Bash(git *".to_string(),
                "".to_string(),
                "Bash()".to_string(),
                "Bash)".to_string(),
            ],
            &[],
        );
        assert!(rules.is_empty());
        assert_eq!(invalid.len(), 4);
    }

    #[test]
    fn empty_rule_set_never_matches() {
        let r = PermissionRules::default();
        assert!(r.is_empty());
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("rm -rf /"),
                &cwd()
            ),
            RuleDecision::NoMatch
        );
    }

    /// A normalized command matches the same way the approval grant key does, so a
    /// re-emitted command that differs only by a comment or spacing still matches.
    #[test]
    fn command_match_is_normalized_like_the_grant_key() {
        let r = rules(&["Bash(git status)"], &[]);
        assert_eq!(
            r.decide(
                &crate::tools::sensitive_path::test_guard(),
                "bash",
                &bash_args("git   status  # check"),
                &cwd()
            ),
            RuleDecision::Allow
        );
    }
    #[test]
    fn patch_rules_require_every_target_and_deny_any_target() {
        let sensitive = crate::tools::sensitive_path::test_guard();
        let args = r#"{"artifact_id":"abc","file_paths":["src/a","private/b"]}"#;
        assert_eq!(
            rules(&["apply_patch(src/*)"], &[]).decide(&sensitive, "apply_patch", args, &cwd()),
            RuleDecision::NoMatch
        );
        assert_eq!(
            rules(&["apply_patch(src/*)", "apply_patch(private/*)"], &[]).decide(
                &sensitive,
                "apply_patch",
                args,
                &cwd()
            ),
            RuleDecision::Allow
        );
        assert_eq!(
            rules(&["apply_patch"], &["apply_patch(private/*)"]).decide(
                &sensitive,
                "apply_patch",
                args,
                &cwd()
            ),
            RuleDecision::Deny
        );
    }

    #[test]
    fn a_command_deny_holds_however_the_command_is_run() {
        let r = rules(&["Bash"], &["Bash(rm *)", "Bash(git push*)"]);
        let sensitive = SensitivePaths::of(&crate::product_dirs::test_dirs());
        for command in [
            "/bin/rm x",
            "\\rm x",
            "r''m x",
            "exec rm x",
            "command rm x",
            "env A=1 rm x",
            "timeout 5 rm x",
            "nohup rm x",
            "bash -c 'rm x'",
            "eval 'rm x'",
            "ls | xargs rm",
            "find . -name a -exec rm {} +",
            "git -C . push origin",
        ] {
            assert_eq!(
                r.decide(&sensitive, "bash", &bash_args(command), &cwd()),
                RuleDecision::Deny,
                "{command}"
            );
        }
        for command in ["echo rm x", "git status", "grep 'rm x' notes"] {
            assert_ne!(
                r.decide(&sensitive, "bash", &bash_args(command), &cwd()),
                RuleDecision::Deny,
                "{command}"
            );
        }
    }

    #[test]
    fn a_path_deny_holds_for_every_spelling_and_every_tool() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("secrets")).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("secrets/k.txt"), "needle").unwrap();
        std::fs::write(root.join("src/a.txt"), "needle other").unwrap();
        let r = rules(&["*"], &["Read(secrets/**)", "Edit(./secrets/**)"]);
        let sensitive = SensitivePaths::of(&crate::product_dirs::test_dirs());
        let decide = |tool: &str, args: serde_json::Value| {
            r.decide(&sensitive, tool, &args.to_string(), root)
        };
        let absolute = root.join("secrets/k.txt").to_string_lossy().into_owned();
        #[allow(unused_mut)]
        let mut spellings = vec![
            "secrets/k.txt".to_string(),
            "./secrets/../secrets/k.txt".into(),
            "src/../secrets/k.txt".into(),
            absolute,
        ];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("secrets"), root.join("link")).unwrap();
            spellings.push("link/k.txt".into());
        }
        for path in &spellings {
            for tool in ["read_file", "edit_file", "write_file"] {
                assert_eq!(
                    decide(tool, serde_json::json!({ "file_path": path })),
                    RuleDecision::Deny,
                    "{tool} {path}"
                );
            }
        }
        assert_eq!(
            decide(
                "write_file",
                serde_json::json!({"file_path": "secrets/new.txt"})
            ),
            RuleDecision::Deny
        );
        assert_eq!(
            decide(
                "parallel_edit_files",
                serde_json::json!({"files": [{"path": "src/a.txt"}, {"path": "secrets/k.txt"}]})
            ),
            RuleDecision::Deny
        );
        // A search is refused only when it would open a protected file.
        for (tool, key) in [("search_replace", "search"), ("grep", "pattern")] {
            for (text, path, denied) in [
                ("needle", None, true),
                ("needle", Some("secrets"), true),
                ("needle", Some("src"), false),
                ("other", None, false),
            ] {
                let mut args = serde_json::json!({ key: text });
                if let Some(path) = path {
                    args["path"] = path.into();
                }
                assert_eq!(
                    decide(tool, args) == RuleDecision::Deny,
                    denied,
                    "{tool} {text} {path:?}"
                );
            }
        }
        assert_eq!(
            decide("read_file", serde_json::json!({"file_path": "src/a.txt"})),
            RuleDecision::Allow
        );
    }

    /// A rule holds as far as a search is read the way the tool does it: what the rule
    /// lets through, the tool shows.
    #[tokio::test]
    async fn a_path_deny_reads_a_search_as_the_tool_does() {
        use atomcode_kernel::tool::{ProgressSink, Tool as _, ToolContext};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name: &str, text: &[u8]| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("app/private/k.txt", b"needle\r\nCODE\r\n");
        // printf("错误: %s", msg);
        write(
            "app/private/gbk.c",
            b"printf(\"\xb4\xed\xce\xf3: %s\", msg);\n",
        );
        write("app/open/a.txt", b"other\n");
        let r = rules(&["*"], &["Read(app/private/**)", "Edit(app/private/**)"]);
        let sensitive = SensitivePaths::of(&crate::product_dirs::test_dirs());
        let decide = |tool: &str, args: &serde_json::Value| {
            r.decide(&sensitive, tool, &args.to_string(), root)
        };
        let ctx = ToolContext {
            working_dir: root.to_path_buf(),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: ProgressSink::noop(),
            requester: None,
        };
        let grep = super::super::grep::GrepTool::default();
        let private = crate::pathnorm::to_display(&root.join("app/private"));
        for (args, denied) in [
            (
                json!({"pattern": "needle", "glob": format!("{private}/*.txt")}),
                true,
            ),
            (
                json!({"pattern": "needle", "glob": format!("!{private}/**")}),
                false,
            ),
            (json!({"pattern": "needle", "glob": "!*.md"}), true),
            (json!({"pattern": "needle", "glob": "*.md,*.txt"}), true),
            (json!({"pattern": "needle", "include": "*.txt"}), true),
            (
                json!({"pattern": "needle", "path": "app", "glob": "app/**/*.txt"}),
                true,
            ),
            (json!({"pattern": "needle$"}), true),
            (json!({"pattern": "needle\\nCODE"}), true),
            (json!({"pattern": "e[\\r\\n]+C"}), true),
            (json!({"pattern": "CO[^d]E"}), true),
            (json!({"pattern": "错误"}), true),
            (json!({"pattern": "printf.*msg"}), true),
            (json!({"pattern": "needle", "glob": "*.md"}), false),
            (json!({"pattern": "needle", "glob": "!*.txt"}), false),
            (json!({"pattern": "needle", "path": "app/open"}), false),
            (json!({"pattern": "other"}), false),
        ] {
            let said = decide("grep", &args);
            assert_eq!(said == RuleDecision::Deny, denied, "{args}");
            let shown = grep.execute(&args.to_string(), &ctx).await.content;
            let private = shown.contains("private/") || shown.contains("private\\");
            assert_eq!(private, denied, "{args}: {shown}");
        }
        #[cfg(unix)]
        {
            // Under another name, in a directory no rule is about.
            let link = root.join("app/open/link.txt");
            std::os::unix::fs::symlink(root.join("app/private/k.txt"), &link).unwrap();
            for (pattern, denied) in [("needle", true), ("other", false)] {
                let args = json!({"pattern": pattern, "path": "app/open"});
                let said = decide("grep", &args);
                assert_eq!(said == RuleDecision::Deny, denied, "{args}");
                let shown = grep.execute(&args.to_string(), &ctx).await.content;
                assert_eq!(shown.contains("link.txt"), denied, "{args}: {shown}");
            }
            std::fs::remove_file(link).unwrap();
        }
        for (args, denied) in [
            (json!({"pattern": "needle", "paths": ["**/*.txt"]}), true),
            (json!({"pattern": "needle", "paths": ["app/**"]}), true),
            (json!({"pattern": "needle", "paths": ["app/*/k.txt"]}), true),
            (json!({"pattern": "needle", "paths": ["**/*.rs"]}), false),
            (
                json!({"pattern": "needle", "paths": ["app/open/**"]}),
                false,
            ),
        ] {
            let said = decide("ast_grep", &args);
            assert_eq!(said == RuleDecision::Deny, denied, "ast_grep {args}");
        }
        for (args, denied) in [
            (
                json!({"search": "needle", "replace": "", "glob": "app/private/**/*.txt"}),
                true,
            ),
            (
                json!({"search": "needle", "replace": "", "glob": "app/open/**/*.txt"}),
                false,
            ),
            (json!({"search": "needle\nCODE", "replace": ""}), true),
            (
                json!({"search": "needle$", "replace": "", "regex": true}),
                true,
            ),
            (json!({"search": "错误", "replace": ""}), true),
            (
                json!({"search": "needle", "replace": "", "glob": "*.md"}),
                false,
            ),
            (json!({"search": "NEEDLE", "replace": ""}), false),
        ] {
            let said = decide("search_replace", &args);
            assert_eq!(said == RuleDecision::Deny, denied, "search_replace {args}");
        }
        #[cfg(unix)]
        for (path, denied) in [
            ("app/private/k.txt", true),
            ("app/%70rivate/k.txt", true),
            ("app/open/a.txt", false),
        ] {
            let args = json!({ "file_path": format!("file://{}/{path}", root.display()) });
            let said = decide("open_file", &args);
            assert_eq!(said == RuleDecision::Deny, denied, "{args}");
        }
    }

    #[test]
    fn an_allowed_directory_does_not_cover_what_dots_lead_to() {
        let r = rules(&["Edit(src/**)"], &[]);
        let sensitive = SensitivePaths::of(&crate::product_dirs::test_dirs());
        let decide = |path: &str| {
            let args = serde_json::json!({ "file_path": path }).to_string();
            r.decide(&sensitive, "edit_file", &args, &cwd())
        };
        assert_eq!(decide("src/../../other/x"), RuleDecision::NoMatch);
        assert_eq!(decide("src/a/../b"), RuleDecision::Allow);
        // Only a file path is read this way; an address keeps its spelling.
        let r = rules(&[], &["WebFetch(https://blocked.test/*)"]);
        let args = serde_json::json!({"url": "https://blocked.test/a/../b"}).to_string();
        assert_eq!(
            r.decide(&sensitive, "web_fetch", &args, &cwd()),
            RuleDecision::Deny
        );
    }

    #[test]
    fn a_search_is_refused_only_for_a_protected_file_it_would_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        for (path, text) in [
            ("sub/keys/a.txt", "needle"),
            ("sub/b.pem", "needle"),
            ("sub/notes.txt", "needle"),
            ("ignored/k.txt", "needle"),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
        let sensitive = SensitivePaths::of(&crate::product_dirs::test_dirs());
        let denied = |rule: &str, cwd: &Path, args: serde_json::Value| {
            rules(&[], &[rule]).decide(&sensitive, "grep", &args.to_string(), cwd)
                == RuleDecision::Deny
        };
        let sub = root.join("sub");
        let whole = serde_json::json!({"pattern": "needle"});
        let above = serde_json::json!({"pattern": "needle", "path": ".."});
        for (rule, cwd, args, expected) in [
            ("Read(sub/keys/**)", &root, &whole, true),
            ("Read(**/*.pem)", &root, &whole, true),
            ("Read(*.key)", &root, &whole, false),
            // What the search skips is not opened, so it does not count.
            ("Read(ignored/**)", &root, &whole, false),
            // Rules are read from the working directory, wherever the search is.
            ("Read(keys/**)", &sub, &above, true),
            ("Read(notes.txt)", &sub, &above, true),
            ("Read(notes.txt)", &root, &whole, false),
        ] {
            assert_eq!(denied(rule, cwd, args.clone()), expected, "{rule} {args}");
        }
        assert!(denied(
            "Read(ignored/**)",
            &root,
            serde_json::json!({"pattern": "needle", "respect_gitignore": false})
        ));
        // The same when the search is set up to open it without being asked.
        let (ignored, _) = PermissionRules::parse(&[], &["Read(ignored/**)".into()]);
        let ignored = ignored.with_search_defaults(&crate::world::WalkOptions {
            respect_gitignore: false,
            ..Default::default()
        });
        for (args, expected) in [
            (whole.clone(), RuleDecision::Deny),
            (
                serde_json::json!({"pattern": "needle", "respect_gitignore": true}),
                RuleDecision::NoMatch,
            ),
        ] {
            assert_eq!(
                ignored.decide(&sensitive, "grep", &args.to_string(), &root),
                expected,
                "{args}"
            );
        }
        for (args, expected) in [
            (serde_json::json!({"pattern": "$X.needle()"}), true),
            (serde_json::json!({"pattern": "$X.absent()"}), false),
            (serde_json::json!({"pattern": "$$$"}), true),
            (
                serde_json::json!({"pattern": "needle", "paths": ["sub/keys/a.txt"]}),
                true,
            ),
            (
                serde_json::json!({"pattern": "needle", "paths": ["sub/notes.txt"]}),
                false,
            ),
        ] {
            assert_eq!(
                rules(&[], &["Read(sub/keys/**)"]).decide(
                    &sensitive,
                    "ast_grep",
                    &args.to_string(),
                    &root
                ) == RuleDecision::Deny,
                expected,
                "{args}"
            );
        }
    }
}
