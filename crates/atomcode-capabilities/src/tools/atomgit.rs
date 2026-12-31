//! Agent-invocable AtomGit tools: `atomgit_repo` / `atomgit_pr` / `atomgit_issue`.
//! Each dispatches on an `action` field and calls [`AtomgitClient`]. `risk()` is
//! arg-aware: read actions are `Safe`, writes are `Risky`. The client (and its token
//! provider) is injected at construction — see [`register_atomgit_tools`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use atomcode_kernel::tool::{RiskLevel, Tool, ToolContext, ToolRegistry, ToolResult};

use super::{err, ok};
use crate::atomgit::client::{Listed, MAX_LISTED};
use crate::atomgit::comments::CommentQuery;
use crate::atomgit::models::{Comment, CreatedComment, Issue, PullRequest, Repo, Tag};
use crate::atomgit::pr::{PrUpdate, UserPullsQuery};
use crate::atomgit::AtomgitClient;
use crate::world::{Process, Shell, SpawnOptions};

const CLONE_TIMEOUT: Duration = Duration::from_secs(300);
const CLONE_OUTPUT_LIMIT: usize = 64 * 1024;

/// Pull `action` out of the raw args without failing the whole parse — used by
/// `risk()`, which must classify before `execute` parses strictly.
fn action_of(args: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .and_then(|v| v.get("action").and_then(|a| a.as_str()).map(str::to_string))
}

// ─────────────────────────── atomgit_repo ───────────────────────────

/// Parse a tool's arguments with duplicate keys resolved last-wins.
///
/// The model (or a middleware merging schema defaults) can emit the same key
/// twice; serde's derived struct deserializer turns that into a hard
/// "duplicate field" error mid-request. `serde_json::Value` keeps the last
/// occurrence, so routing through it turns that failure class into an
/// ordinary overwrite.
fn parse_tool_args<T: serde::de::DeserializeOwned>(label: &str, args: &str) -> Result<T, String> {
    let value = serde_json::from_str::<serde_json::Value>(args)
        .map_err(|e| format!("{label}: invalid arguments: {e}"))?;
    serde_json::from_value(value).map_err(|e| format!("{label}: invalid arguments: {e}"))
}

/// The gateway answers 400 UN_KNOW when it drops a mutating body (observed on
/// PATCH/POST): retrying blind repeats the loss — the read path confirms what
/// actually landed, so a re-send can be informed instead of repeated.
fn write_error_hint(e: String) -> String {
    if e.contains("UN_KNOW") {
        format!("{e} — the gateway may have dropped this write's body; verify with the matching read/list call before resending.")
    } else {
        e
    }
}

#[derive(Deserialize)]
struct RepoArgs {
    action: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    private: Option<bool>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    dir: Option<String>,
    #[serde(default)]
    tag_name: Option<String>,
    #[serde(default)]
    refs: Option<String>,
    #[serde(default)]
    tag_message: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default = "default_limit", deserialize_with = "integer_arg")]
    limit: usize,
}
fn default_limit() -> usize {
    30
}

/// Resolve only ordinary code-repository web URLs. Never request the supplied host.
fn repo_target(a: &RepoArgs) -> Result<(String, String), String> {
    let target = if let Some(raw) = &a.url {
        if a.owner.is_some() || a.repo.is_some() {
            return Err("Use either url or owner+repo, not both.".into());
        }
        let url = reqwest::Url::parse(raw).map_err(|_| "Invalid repository URL.".to_string())?;
        if !matches!(url.scheme(), "https" | "http")
            || !matches!(
                url.host_str(),
                Some("gitcode.com" | "www.gitcode.com" | "atomgit.com" | "www.atomgit.com")
            )
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return Err("Use a code repository URL on gitcode.com or atomgit.com. Model/dataset sites and other hosts are not supported by this repository API; check the target's own feedback entry point.".into());
        }
        let parts: Vec<_> = url.path().trim_matches('/').split('/').collect();
        if parts.len() < 2
            || (parts.len() > 2
                && !matches!(parts[2], "issues" | "pulls" | "tree" | "blob" | "commits"))
        {
            return Err("Expected a code repository URL /owner/repo (optionally an issues, pulls, tree, blob or commits page). Nested model/dataset paths are not ordinary owner/repo targets.".into());
        }
        (
            parts[0].to_string(),
            parts[1]
                .strip_suffix(".git")
                .unwrap_or(parts[1])
                .to_string(),
        )
    } else {
        match (&a.owner, &a.repo) {
            (Some(o), Some(r)) => (o.clone(), r.clone()),
            _ => return Err("atomgit_repo view: provide owner+repo or a repository url".into()),
        }
    };
    if [&target.0, &target.1].iter().any(|s| {
        s.is_empty()
            || *s == "."
            || *s == ".."
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    }) {
        return Err("Expected ordinary code repository owner/repo identifiers, without slashes or URL escapes. Model/dataset paths may require a different API; do not infer issue support from a failed lookup.".into());
    }
    Ok(target)
}

/// `atomgit_repo` tool. Holds the shared client.
pub struct AtomgitRepoTool {
    client: Arc<AtomgitClient>,
}

impl AtomgitRepoTool {
    pub fn new(client: Arc<AtomgitClient>) -> Self {
        Self { client }
    }
}

fn render_repo(r: &Repo) -> String {
    format!(
        "{} ({}){}\n  {}",
        if r.full_name.is_empty() {
            &r.name
        } else {
            &r.full_name
        },
        if r.private { "private" } else { "public" },
        if r.description.is_empty() {
            String::new()
        } else {
            format!("\n  {}", r.description)
        },
        r.html_url
    )
}

/// What a list leaves out, when the platform says there is more.
fn left_out<T>(list: &Listed<T>, narrow: &str) -> String {
    match list.total {
        Some(total) if total > list.rows.len() => format!(
            "\n\n[{} of {total} shown. Raise limit (at most {MAX_LISTED}){narrow}.]",
            list.rows.len()
        ),
        _ => String::new(),
    }
}

/// Who, when and how it is marked: the lines of a view that a list does not show.
fn render_facts(facts: &[(&str, &str)]) -> String {
    let given = facts.iter().filter(|(_, value)| !value.is_empty());
    given
        .map(|(name, value)| format!("{name}: {value}\n"))
        .collect()
}

/// Render a created tag, falling back to the requested name when the response omits it.
fn render_tag(t: &Tag, requested: &str) -> String {
    let name = if t.tag_name.is_empty() {
        requested
    } else {
        &t.tag_name
    };
    if t.message.is_empty() {
        format!("Created tag {name}")
    } else {
        format!("Created tag {name}: {}", t.message)
    }
}

#[async_trait]
impl Tool for AtomgitRepoTool {
    fn name(&self) -> &str {
        "atomgit_repo"
    }
    fn description(&self) -> &str {
        "Operate on AtomGit repositories. action: \"list\" (current account repos only, NOT public search), \"view\" \
         (owner+repo or url; use directly for known public repos, without list), \"create\" (name; optional owner=org, description, private), \
         \"delete\" (owner+repo), \"fork\" (owner+repo; optional name, private), \
         \"clone\" (owner+repo; optional branch, dir — runs local `git clone`), \
         \"create_tag\" (owner+repo+tag_name; optional refs=start point (default: the \
         repository's default branch), \
         tag_message), \"labels\" (owner+repo — read project labels), \"ensure_label\" \
         (owner+repo; optional label, default atomcode)."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "view only: ordinary gitcode.com/atomgit.com code repository URL, including an issues page. Alternative to owner+repo; not model/dataset URLs." },
                "action": { "type": "string", "enum": ["list","view","create","delete","fork","clone","create_tag","labels","ensure_label"] },
                "owner": { "type": "string", "description": "Repo owner (org for create). Omit on create for a personal repo." },
                "repo": { "type": "string", "description": "Repo name for view/delete/fork/clone." },
                "name": { "type": "string", "description": "New repo name (create) or fork target name." },
                "description": { "type": "string" },
                "private": { "type": "boolean" },
                "branch": { "type": "string", "description": "Branch to clone." },
                "dir": { "type": "string", "description": "Target dir for clone (relative to working dir)." },
                "tag_name": { "type": "string", "description": "New tag name (create_tag)." },
                "refs": { "type": "string", "description": "Start point for create_tag — branch/commit/tag (default: the repository's default branch)." },
                "tag_message": { "type": "string", "description": "Tag description (create_tag, optional)." },
                "label": { "type": "string", "description": "Label for ensure_label (default \"atomcode\")." },
                "limit": { "type": "integer", "description": "Max repos for list (default 30, at most 500)." }
            },
            "required": ["action"]
        })
    }
    fn risk(&self, args: &str) -> RiskLevel {
        match action_of(args).as_deref() {
            Some("list") | Some("view") | Some("labels") => RiskLevel::Safe,
            _ => RiskLevel::Risky,
        }
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let a: RepoArgs = match parse_tool_args("atomgit_repo", args) {
            Ok(a) => a,
            Err(e) => return err(e),
        };
        if a.url.is_some() && a.action != "view" {
            return err(
                "url is supported only for view; use the resolved owner+repo for other actions.",
            );
        }
        if a.action == "list" && a.limit == 0 {
            return err("atomgit_repo list: limit must be greater than zero");
        }
        match a.action.as_str() {
            "list" => match self.client.repo_list(a.limit).await {
                Ok(repos) if repos.rows.is_empty() => ok("No repositories returned for the current account by /user/repos. This is not a public repository search and does not mean a known public repository is missing. Use atomgit_repo action=view with owner+repo or url directly, e.g. {\"action\":\"view\",\"owner\":\"atomgit_atomcode\",\"repo\":\"atomcode\"}.".to_string()),
                Ok(repos) => ok(repos
                    .rows
                    .iter()
                    .map(render_repo)
                    .collect::<Vec<_>>()
                    .join("\n\n")
                    + &left_out(&repos, "")),
                Err(e) => err(e),
            },
            "view" => match repo_target(&a) {
                Ok((o, r)) => match self.client.repo_view(&o, &r).await {
                    Ok(repo) => ok(format!(
                        "{}\n{}",
                        render_repo(&repo),
                        render_facts(&[
                            ("  Default branch", &repo.default_branch),
                            ("  Labels", &repo.project_labels.join(", ")),
                        ])
                    )
                    .trim_end()),
                    Err(e) => err(e),
                },
                Err(e) => err(e),
            },
            "create" => match a.name {
                Some(n) => match self
                    .client
                    .repo_create(
                        a.owner.as_deref(),
                        &n,
                        a.description.as_deref().unwrap_or(""),
                        a.private.unwrap_or(false),
                    )
                    .await
                {
                    Ok(repo) => ok(format!("Created {}", render_repo(&repo))),
                    Err(e) => err(e),
                },
                None => err("atomgit_repo create: name is required".to_string()),
            },
            "delete" => match (a.owner, a.repo) {
                (Some(o), Some(r)) => match self.client.repo_delete(&o, &r).await {
                    Ok(()) => ok(format!("Deleted {o}/{r}")),
                    Err(e) => err(e),
                },
                _ => err("atomgit_repo delete: owner and repo are required".to_string()),
            },
            "fork" => match (a.owner, a.repo) {
                (Some(o), Some(r)) => {
                    match self
                        .client
                        .repo_fork(&o, &r, a.name.as_deref(), a.private)
                        .await
                    {
                        Ok(repo) => ok(format!("Forked to {}", render_repo(&repo))),
                        Err(e) => err(e),
                    }
                }
                _ => err("atomgit_repo fork: owner and repo are required".to_string()),
            },
            "clone" => match (a.owner, a.repo) {
                (Some(o), Some(r)) => {
                    clone_repo(&o, &r, a.branch.as_deref(), a.dir.as_deref(), ctx).await
                }
                _ => err("atomgit_repo clone: owner and repo are required".to_string()),
            },
            "create_tag" => match (a.owner, a.repo, a.tag_name) {
                (Some(o), Some(r), Some(tn)) => {
                    let refs = match a.refs {
                        Some(refs) => refs,
                        None => match self.client.repo_default_branch(&o, &r).await {
                            Ok(branch) => branch,
                            Err(e) => {
                                return err(format!(
                                    "atomgit_repo create_tag: no refs given, and {e}. Nothing was \
                                     created; name the start point in refs."
                                ))
                            }
                        },
                    };
                    let msg = a.tag_message.as_deref().unwrap_or("");
                    match self.client.repo_create_tag(&o, &r, &tn, &refs, msg).await {
                        Ok(tag) => ok(render_tag(&tag, &tn)),
                        Err(e) => err(e),
                    }
                }
                _ => err(
                    "atomgit_repo create_tag: owner, repo and tag_name are required".to_string(),
                ),
            },
            "labels" => match (a.owner, a.repo) {
                (Some(o), Some(r)) => match self.client.repo_labels(&o, &r).await {
                    Ok(None) => ok("(project_labels not reported by this repo)".to_string()),
                    Ok(Some(labels)) if labels.is_empty() => ok("(no labels)".to_string()),
                    Ok(Some(labels)) => ok(labels.join(", ")),
                    Err(e) => err(e),
                },
                _ => err("atomgit_repo labels: owner and repo are required".to_string()),
            },
            "ensure_label" => match (a.owner, a.repo) {
                (Some(o), Some(r)) => {
                    let label = a.label.as_deref().unwrap_or("atomcode");
                    match self.client.repo_ensure_label(&o, &r, label).await {
                        Ok(true) => ok(format!("Added label {label:?} to {o}/{r}")),
                        Ok(false) => ok(format!("Label {label:?} already present on {o}/{r}")),
                        Err(e) => err(e),
                    }
                }
                _ => err("atomgit_repo ensure_label: owner and repo are required".to_string()),
            },
            other => err(format!("atomgit_repo: unknown action {other:?}")),
        }
    }
}

/// Local `git clone https://atomgit.com/{owner}/{repo}.git [dir]`, run in the tool's
/// working dir. Not an API call. Stdout/stderr captured into the result.
async fn clone_repo(
    owner: &str,
    repo: &str,
    branch: Option<&str>,
    dir: Option<&str>,
    ctx: &ToolContext,
) -> ToolResult {
    // Defense-in-depth: this runs with host authority and the args are model-
    // controlled. git parses options even after positionals, so a value starting
    // with '-' (e.g. dir="--upload-pack=...") would be taken as a git OPTION, not a
    // path/ref. Reject leading-dash values and pass `--` before the positional URL.
    // Mirrors the leading-`-` guard the plugin installer uses on git inputs.
    for (label, val) in [
        ("owner", Some(owner)),
        ("repo", Some(repo)),
        ("branch", branch),
        ("dir", dir),
    ] {
        if let Some(v) = val {
            if v.starts_with('-') {
                return err(format!(
                    "atomgit_repo clone: {label} must not start with '-'"
                ));
            }
        }
    }
    if ctx.cancel.is_cancelled() {
        return err("git clone cancelled before starting");
    }

    let mut args = vec!["clone".to_string()];
    if let Some(b) = branch {
        args.extend(["--branch".to_string(), b.to_string()]);
    }
    args.extend([
        "--".to_string(),
        format!("https://atomgit.com/{owner}/{repo}.git"),
    ]);
    if let Some(d) = dir {
        args.push(d.to_string());
    }

    let shell = super::bash::LocalShell;
    let options = SpawnOptions {
        cwd: Some(ctx.working_dir.clone()),
        // A repository that needs a login is an error to report, not a question asked of
        // a terminal nobody sees.
        env: vec![("GIT_TERMINAL_PROMPT".into(), "0".into())],
    };
    let process = match shell.spawn_program("git", &args, &options).await {
        Ok(process) => process,
        Err(error) => return err(format!("failed to run git: {error}")),
    };
    match finish_clone(process.as_ref(), &ctx.cancel, CLONE_TIMEOUT).await {
        Ok(()) => {
            // As git names it, when it is not told.
            let into = super::resolve_path(dir.unwrap_or(repo), &ctx.working_dir);
            ok(format!(
                "Cloned {owner}/{repo} into {}",
                crate::pathnorm::to_display(&into)
            ))
        }
        Err(error) => err(error),
    }
}

async fn finish_clone(
    process: &dyn Process,
    cancel: &tokio_util::sync::CancellationToken,
    timeout: Duration,
) -> Result<(), String> {
    let reason = tokio::select! {
        biased;
        _ = cancel.cancelled() => "git clone cancelled".to_string(),
        outcome = process.collect_within_capped(Some(timeout), Some(CLONE_OUTPUT_LIMIT)) => {
            match outcome {
                Ok(Some(out)) if out.exit.success() => return Ok(()),
                Ok(Some(out)) => {
                    let stderr = super::bash::LocalShell.decode_capture(out.stderr);
                    return Err(format!("git clone failed: {}", stderr.trim()));
                }
                Ok(None) => format!("git clone timed out after {} seconds", timeout.as_secs()),
                Err(error) => format!("failed to run git: {error}"),
            }
        }
    };
    // Collection has stopped. Reuse the bounded process-tree cleanup, which
    // also avoids signalling a Unix process group after its leader was reaped.
    match process.cancel_batch().await {
        Ok(_) => Err(reason),
        Err(error) => Err(format!(
            "{reason}; could not confirm Git process cleanup: {error}"
        )),
    }
}

// ─────────────────────────── atomgit_issue ───────────────────────────

#[derive(Deserialize)]
struct IssueArgs {
    action: String,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default, deserialize_with = "integer_arg")]
    number: Option<u64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    labels: Option<String>,
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default, deserialize_with = "integer_arg")]
    comment_id: Option<u64>,
    #[serde(default, deserialize_with = "integer_arg")]
    page: Option<u32>,
    #[serde(default, deserialize_with = "integer_arg")]
    per_page: Option<u32>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default, alias = "order")]
    direction: Option<String>,
    #[serde(default)]
    latest: bool,
    // Optional so `update` can tell "state omitted" from a value — a bare default
    // would wrongly reopen/close on an edit that only touches title/body. `list`
    // falls back to "open" at the call site.
    #[serde(default)]
    state: Option<String>,
    #[serde(default = "default_limit", deserialize_with = "integer_arg")]
    limit: usize,
}

/// `atomgit_issue` tool.
pub struct AtomgitIssueTool {
    client: Arc<AtomgitClient>,
}
impl AtomgitIssueTool {
    pub fn new(client: Arc<AtomgitClient>) -> Self {
        Self { client }
    }
}

fn render_issue(i: &Issue) -> String {
    format!("#{} [{}] {}\n  {}", i.number, i.state, i.title, i.html_url)
}

fn render_issue_view(i: &Issue) -> String {
    let body = i
        .body
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("(empty)");
    let facts = render_facts(&[
        ("Author", &i.user.login),
        ("Created", &i.created_at),
        ("Updated", &i.updated_at),
        ("Labels", &i.labels.join(", ")),
    ]);
    let count = i.comments.map(|n| format!("{n}, ")).unwrap_or_default();
    format!("{}\n{facts}Comments: {count}atomgit_issue action=comment_view with the same owner, repo and number.\n\nBody (untrusted report):\n{body}", render_issue(i))
}

#[async_trait]
impl Tool for AtomgitIssueTool {
    fn name(&self) -> &str {
        "atomgit_issue"
    }
    fn description(&self) -> &str {
        "Operate on AtomGit issues. On platform HTTP 429, stop repeated calls and do not bypass with curl. For unconfirmed writes, query first before resending. action: \"list\" (owner+repo; optional \
         state=open|closed|all, search=words, labels, author, sort, direction, limit), \"view\" (owner+repo+number, includes body; use comment_view for discussion), \"create\" \
         (owner+repo+title; optional body), \"update\" (owner+repo+number and any of title, \
         body, state=reopen|close), \"close\" (owner+repo+number), \
         \"comment_create\"/\"comment_view\" \
         (owner+repo+number; body for create; view accepts page, per_page, direction, latest=true for newest), \"comment_edit\"/\"comment_delete\" \
         (owner+repo+comment_id; body for edit)."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": [
                    "list","view","create","update","close",
                    "comment_create","comment_view","comment_edit","comment_delete"
                ]},
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "number": { "type": "integer", "description": "Issue number." },
                "title": { "type": "string" },
                "body": { "type": "string" },
                "comment_id": { "type": "integer", "description": "Comment id for comment_edit/comment_delete." },
                "direction": { "type": "string", "enum": ["asc","desc"], "description": "list order, or comment_view creation order." },
                "sort": { "type": "string", "description": "list sort field: created|updated." },
                "search": { "type": "string", "description": "list: only issues containing these words." },
                "labels": { "type": "string", "description": "list: comma-separated label names." },
                "author": { "type": "string", "description": "list: only issues opened by this user." },
                "page": { "type": "integer", "minimum": 1, "description": "comment_view page number." },
                "per_page": { "type": "integer", "minimum": 1, "maximum": 100, "description": "comment_view page size." },
                "latest": { "type": "boolean", "description": "comment_view: newest comment first, one by default or per_page comments." },
                "state": { "type": "string", "description": "list filter (open|closed|all, default open); update: reopen|close." },
                "limit": { "type": "integer", "description": "Max for list (default 30, at most 500)." }
            },
            "required": ["action"]
        })
    }
    fn risk(&self, args: &str) -> RiskLevel {
        match action_of(args).as_deref() {
            Some("list") | Some("view") | Some("comment_view") => RiskLevel::Safe,
            _ => RiskLevel::Risky,
        }
    }
    async fn execute(&self, args: &str, _ctx: &ToolContext) -> ToolResult {
        let a: IssueArgs = match parse_tool_args("atomgit_issue", args) {
            Ok(a) => a,
            Err(e) => return err(e),
        };
        let c = &self.client;
        match a.action.as_str() {
            "list" => match (a.owner, a.repo) {
                (Some(o), Some(r)) => {
                    let state = a.state.unwrap_or_else(|| "open".into());
                    let filters = [
                        ("state", Some(state.clone())),
                        ("search", a.search),
                        ("labels", a.labels),
                        ("creator", a.author),
                        ("sort", a.sort),
                        ("direction", a.direction),
                    ];
                    match c.issue_list(&o, &r, &filters, a.limit).await {
                        Ok(is) if is.rows.is_empty() => ok(format!("No issues (state={state}).")),
                        Ok(is) => ok(is
                            .rows
                            .iter()
                            .map(render_issue)
                            .collect::<Vec<_>>()
                            .join("\n\n")
                            + &left_out(&is, ", or narrow it with search, labels or author")),
                        Err(e) => err(e),
                    }
                }
                _ => err("atomgit_issue list: owner and repo are required".to_string()),
            },
            "view" => match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_issue view")
            {
                Ok((o, r, n)) => match c.issue_view(&o, &r, n).await {
                    Ok(i) => ok(render_issue_view(&i)),
                    Err(e) => err(e),
                },
                Err(e) => e,
            },
            "create" => match (a.owner, a.repo, a.title) {
                (Some(o), Some(r), Some(t)) => match c
                    .issue_create(&o, &r, &t, a.body.as_deref().unwrap_or(""))
                    .await
                {
                    Ok(i) => ok(format!("Created {}", render_issue(&i))),
                    Err(e) => err(e),
                },
                _ => err("atomgit_issue create: owner, repo and title are required".to_string()),
            },
            "update" => {
                let (o, r, n) =
                    match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_issue update")
                    {
                        Ok(target) => target,
                        Err(e) => return e,
                    };
                if a.title.is_none() && a.body.is_none() && a.state.is_none() {
                    return err("atomgit_issue update: provide at least one field to change (title, body, state)");
                }
                // The endpoint knows two words; the ones a list shows mean the same.
                let state = a.state.as_deref().map(|state| match state {
                    "open" | "opened" | "reopened" => "reopen",
                    "closed" => "close",
                    state => state,
                });
                // It also requires the title, changed or not.
                let title = match a.title {
                    Some(title) => title,
                    None => match c.issue_title(&o, &r, n).await {
                        Ok(title) => title,
                        Err(e) => return err(e),
                    },
                };
                match c
                    .issue_update(&o, &r, n, &title, a.body.as_deref(), state)
                    .await
                {
                    Ok(i) => ok(format!("Updated {}", render_issue(&i))),
                    Err(e) => err(write_error_hint(e)),
                }
            }
            "close" => {
                match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_issue close") {
                    Ok((o, r, n)) => match c.issue_close(&o, &r, n).await {
                        Ok(i) => ok(format!("Closed {}", render_issue(&i))),
                        Err(e) => err(e),
                    },
                    Err(e) => e,
                }
            }
            "comment_create" => match need_owner_repo_number(
                a.owner,
                a.repo,
                a.number,
                "atomgit_issue comment_create",
            ) {
                Ok((o, r, n)) => match a.body {
                    Some(b) => match c.issue_comment_create(&o, &r, n, &b).await {
                        Ok(cm) if cm.id_known => ok(format!("Comment {} created", cm.id)),
                        Ok(_) => ok("Comment created (server returned no id)".to_string()),
                        Err(e) => err(write_error_hint(e)),
                    },
                    None => err("atomgit_issue comment_create: body is required".to_string()),
                },
                Err(e) => e,
            },
            "comment_view" => match need_owner_repo_number(
                a.owner,
                a.repo,
                a.number,
                "atomgit_issue comment_view",
            ) {
                Ok((o, r, n)) => match c
                    .issue_comment_page(
                        &o,
                        &r,
                        n,
                        &CommentQuery {
                            sort: a.sort,
                            page: a.page,
                            per_page: a.per_page,
                            direction: a.direction,
                            latest: a.latest,
                        },
                    )
                    .await
                {
                    Ok(cs) => ok(render_comments(&cs)),
                    Err(e) => err(e),
                },
                Err(e) => e,
            },
            "comment_edit" => match (a.owner, a.repo, a.comment_id, a.body) {
                (Some(o), Some(r), Some(id), Some(b)) => {
                    match c.issue_comment_edit(&o, &r, id, &b).await {
                        Ok(cm) => ok(format!("Edited comment {}", cm.id)),
                        Err(e) => err(write_error_hint(e)),
                    }
                }
                _ => err(
                    "atomgit_issue comment_edit: owner, repo, comment_id and body are required"
                        .to_string(),
                ),
            },
            "comment_delete" => match (a.owner, a.repo, a.comment_id) {
                (Some(o), Some(r), Some(id)) => match c.issue_comment_delete(&o, &r, id).await {
                    Ok(()) => ok(format!("Deleted comment {id}")),
                    Err(e) => err(write_error_hint(e)),
                },
                _ => err(
                    "atomgit_issue comment_delete: owner, repo and comment_id are required"
                        .to_string(),
                ),
            },
            other => err(format!("atomgit_issue: unknown action {other:?}")),
        }
    }
}

// ─────────────────────────── atomgit_api ───────────────────────────

#[derive(Deserialize)]
struct ApiArgs {
    method: String,
    path: String,
    #[serde(default)]
    query: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    body: Option<serde_json::Value>,
}

/// Pull `method` out of the raw args for `risk()` (which classifies before
/// `execute` parses strictly).
fn method_of(args: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .and_then(|v| v.get("method").and_then(|m| m.as_str()).map(str::to_string))
}

/// The AtomGit REST verbs `atomgit_api` accepts (case-insensitive).
fn parse_api_method(raw: &str) -> Option<reqwest::Method> {
    match raw.to_ascii_uppercase().as_str() {
        "GET" => Some(reqwest::Method::GET),
        "POST" => Some(reqwest::Method::POST),
        "PATCH" => Some(reqwest::Method::PATCH),
        "PUT" => Some(reqwest::Method::PUT),
        "DELETE" => Some(reqwest::Method::DELETE),
        _ => None,
    }
}

/// A query value as the URL has it: `{"page": 2}` is as good as `{"page": "2"}`, and a
/// list is its items separated by commas.
fn query_value(value: serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(text) => Some(text),
        serde_json::Value::Array(items) => {
            let items: Vec<_> = items.into_iter().filter_map(query_value).collect();
            Some(items.join(","))
        }
        value => Some(value.to_string()),
    }
}

/// Reject anything that isn't a plain path under the fixed API base, so the
/// model can never redirect the request to another host (absolute or
/// protocol-relative URLs) through the `path` field.
fn validate_api_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') {
        Err("path must start with '/' (e.g. \"/user/orgs\")".into())
    } else if path.starts_with("//") {
        Err("path must not start with '//' (a protocol-relative host)".into())
    } else if path.contains("://") {
        Err("path must be relative to the AtomGit API base, not an absolute URL".into())
    } else {
        Ok(())
    }
}

/// `atomgit_api` — credential-safe passthrough for AtomGit REST endpoints that
/// have no dedicated typed tool. The bearer token is injected by the client, so
/// it never appears in model-visible arguments (unlike a raw `bash`/`curl` call,
/// where the model would have to pass the credential through the shell itself —
/// which `CredentialBashGate` blocks).
pub struct AtomgitApiTool {
    client: Arc<AtomgitClient>,
}

impl AtomgitApiTool {
    pub fn new(client: Arc<AtomgitClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for AtomgitApiTool {
    fn name(&self) -> &str {
        "atomgit_api"
    }
    fn description(&self) -> &str {
        "Call any AtomGit REST API endpoint that has no dedicated tool (prefer \
         atomgit_repo / atomgit_pr / atomgit_issue when they cover the action). \
         The auth token is attached server-side — NEVER put credentials in the \
         arguments. `path` is relative to the API base, e.g. \"/search\" (unified \
         search over repos/users/groups/PRs/issues) or \"/repos/{owner}/{repo}\". \
         Returns the raw JSON response.\n\n\
         Read the official docs before building a request instead of guessing paths \
         or parameter names from other platforms — read small, never a whole spec:\n\
         1. https://atomgit.com/llms.txt — agent entry point, about 5 KB; start here\n\
         2. the page for the single endpoint you need, e.g. \
         https://atomgit-api-doc.atomgit.com/4.search/461.search_by_type.html \
         (about 210 KB), or extract just that path from \
         https://atomgit.com/.well-known/openapi.json (about 574 KB; pick one path, \
         do not load it whole)\n\
         Do NOT read https://atomgit.com/.well-known/openapi.md: it is about 2.2 MB \
         and exceeds web_fetch's 2 MiB cap, so it arrives truncated.\n\n\
         Search requires `type` (one of repo, user, group, pullrequest, issue; \
         missing or invalid returns 400) plus optional `q`, `p`, `pp`, `repo_type` \
         (0=code, 1=model, 2=dataset). This tool accepts one string value per query \
         key; to search multiple repo types, issue a separate request for each type. \
         Do not pass arrays or duplicate keys. Working call, every query value is \
         a string:\n\
         {\"method\":\"GET\",\"path\":\"/search\",\"query\":{\"type\":\"repo\",\"q\":\"Qwen\",\"repo_type\":\"1\",\"p\":\"1\",\"pp\":\"10\"}}\n\n\
         Unknown query parameters may be ignored silently and an out-of-range value \
         may return an empty page, so \"no results\" is not proof that the resource \
         does not exist. If the docs are unreachable, you may still call the \
         endpoints already established as working (/search, /search/repositories, \
         /repos/{owner}/{repo}); what you must not do is invent an unconfirmed path \
         or parameter name. On 400, consult that endpoint's schema before correcting fields. \
         A 403 is an access refusal, not evidence of a wrong endpoint; verify account access \
         and the intended source/target repositories before changing the request. On 404, \
         check the documented path and resource visibility rather than probing GitHub-style \
         alternatives. For an unconfirmed write outcome, query first before resending."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "method": { "type": "string", "enum": ["GET","POST","PATCH","PUT","DELETE"] },
                "path": { "type": "string", "description": "API path relative to the AtomGit base, starting with '/'. Do NOT include the host or a token." },
                "query": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Optional query-string parameters." },
                "body": { "type": "object", "description": "Optional JSON request body (POST/PATCH/PUT/DELETE)." }
            },
            "required": ["method", "path"]
        })
    }
    fn risk(&self, args: &str) -> RiskLevel {
        // Reads are Safe; anything that could mutate is Risky (needs approval).
        match method_of(args)
            .as_deref()
            .map(str::to_ascii_uppercase)
            .as_deref()
        {
            Some("GET") => RiskLevel::Safe,
            _ => RiskLevel::Risky,
        }
    }
    async fn execute(&self, args: &str, _ctx: &ToolContext) -> ToolResult {
        let a: ApiArgs = match parse_tool_args("atomgit_api", args) {
            Ok(a) => a,
            Err(e) => return err(e),
        };
        let Some(method) = parse_api_method(&a.method) else {
            return err(format!(
                "atomgit_api: unsupported method {:?} (use GET/POST/PATCH/PUT/DELETE)",
                a.method
            ));
        };
        if let Err(e) = validate_api_path(&a.path) {
            return err(format!("atomgit_api: {e}"));
        }
        let query: Vec<(String, String)> = a
            .query
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(name, value)| Some((name, query_value(value)?)))
            .collect();
        match self
            .client
            .request_raw(method, &a.path, &query, a.body.as_ref())
            .await
        {
            Ok(body) if body.trim().is_empty() => ok("(empty response)".to_string()),
            Ok(body) => ok(body),
            Err(e) => err(e),
        }
    }
}

/// Register `atomgit_repo` / `atomgit_pr` / `atomgit_issue` / `atomgit_api` into
/// `reg`, all sharing one client. The embedder builds the [`AtomgitClient`] with its
/// own [`TokenProvider`](crate::atomgit::TokenProvider) and then `mount`s whichever
/// tool names it wants to expose.
pub fn register_atomgit_tools(reg: &mut ToolRegistry, client: Arc<AtomgitClient>) {
    reg.register(Arc::new(AtomgitRepoTool::new(client.clone())));
    reg.register(Arc::new(AtomgitPrTool::new(client.clone())));
    reg.register(Arc::new(AtomgitIssueTool::new(client.clone())));
    reg.register(Arc::new(AtomgitApiTool::new(client)));
}

/// The tool names registered by [`register_atomgit_tools`], for `mount`.
///
/// MUST stay in lockstep with `register_atomgit_tools` above — the embedder mounts
/// exactly these names, so omitting one registers a tool the model can never call.
/// `atomgit_api` in particular is where the bash gate steers the model after denying
/// raw curl/REST calls; if it isn't exposed the model hits a dead end.
pub fn atomgit_tool_names() -> &'static [&'static str] {
    &["atomgit_repo", "atomgit_pr", "atomgit_issue", "atomgit_api"]
}

// ─────────────────────────── atomgit_pr ───────────────────────────

// Tool schemas still request integers. Accept an exact unsigned decimal string
// from providers that stringify arguments; reject fractions, signs and overflow.
fn integer_arg<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let value = match value {
        serde_json::Value::String(text) => {
            if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(serde::de::Error::custom(
                    "expected an unsigned decimal integer",
                ));
            }
            let number = text.parse::<u64>().map_err(serde::de::Error::custom)?;
            json!(number)
        }
        value => value,
    };
    serde_json::from_value(value).map_err(serde::de::Error::custom)
}

#[derive(Deserialize)]
struct PrArgs {
    action: String,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default, deserialize_with = "integer_arg")]
    number: Option<u64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    head: Option<String>,
    #[serde(default, deserialize_with = "integer_arg")]
    comment_id: Option<u64>,
    #[serde(default, deserialize_with = "integer_arg")]
    parent_id: Option<u64>,
    #[serde(default)]
    discussion_id: Option<String>,
    #[serde(default)]
    latest: bool,
    #[serde(default)]
    issues: Vec<u64>,
    #[serde(default)]
    state: Option<String>,
    // list_mine (GET /user/pulls) filters.
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    direction: Option<String>,
    #[serde(default)]
    labels: Option<String>,
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    source_branch: Option<String>,
    #[serde(default)]
    target_branch: Option<String>,
    #[serde(default)]
    created_after: Option<String>,
    #[serde(default)]
    created_before: Option<String>,
    #[serde(default)]
    updated_after: Option<String>,
    #[serde(default)]
    updated_before: Option<String>,
    #[serde(default, deserialize_with = "integer_arg")]
    page: Option<u32>,
    #[serde(default, deserialize_with = "integer_arg")]
    per_page: Option<u32>,
    // update (PATCH .../pulls/{n}) fields.
    #[serde(default, deserialize_with = "integer_arg")]
    milestone_number: Option<u64>,
    #[serde(default)]
    draft: Option<bool>,
    #[serde(default)]
    close_related_issue: Option<bool>,
    #[serde(default)]
    prune_branch: Option<bool>,
    #[serde(default)]
    squash_merge: Option<bool>,
    #[serde(default = "default_limit", deserialize_with = "integer_arg")]
    limit: usize,
}

/// Branch aliases are action-specific: list_mine keeps its existing filters.
/// The target is `None` when the caller names none: never silently `master`.
fn pr_create_branches(a: &PrArgs) -> Result<(Option<String>, String), String> {
    if let (Some(base), Some(target)) = (&a.base, &a.target_branch) {
        if base != target {
            return Err("atomgit_pr create: base and target_branch conflict; specify the target branch once.".into());
        }
    }
    if let (Some(head), Some(source)) = (&a.head, &a.source_branch) {
        if head != source && head.split_once(':').map(|(_, branch)| branch) != Some(source.as_str())
        {
            return Err("atomgit_pr create: head and source_branch conflict. head is a branch or fork_owner:branch; title is the PR title.".into());
        }
    }
    let base = a.base.as_deref().or(a.target_branch.as_deref());
    let head = a.head.as_deref().or(a.source_branch.as_deref())
        .filter(|s| !s.trim().is_empty())
        .ok_or("atomgit_pr create: owner, repo, title and head are required; source_branch is accepted as a head alias.")?;
    if base.is_some_and(|base| base.trim().is_empty() || base.contains(':')) {
        return Err("atomgit_pr create: base/target_branch must be a target branch without an owner prefix; owner/repo already identifies the TARGET repository.".into());
    }
    Ok((base.map(str::to_string), head.to_string()))
}

/// `atomgit_pr` tool.
pub struct AtomgitPrTool {
    client: Arc<AtomgitClient>,
}
impl AtomgitPrTool {
    pub fn new(client: Arc<AtomgitClient>) -> Self {
        Self { client }
    }
}

fn render_pr(p: &PullRequest) -> String {
    format!(
        "#{} [{}] {}\n  {} ← {}\n  {}",
        p.number, p.state, p.title, p.base.ref_, p.head.ref_, p.html_url
    )
}
fn render_pr_view(p: &PullRequest) -> String {
    let body = p
        .body
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("(empty)");
    let facts = render_facts(&[
        ("Author", &p.user.login),
        ("Created", &p.created_at),
        ("Updated", &p.updated_at),
        ("Merged", &p.merged_at),
        ("Draft", if p.draft { "yes" } else { "" }),
        (
            "Mergeable",
            match p.mergeable {
                Some(false) if p.state == "open" => "no",
                _ => "",
            },
        ),
        ("Labels", &p.labels.join(", ")),
    ]);
    format!(
        "{}\n{facts}Comments: atomgit_pr action=comment_view. Changed files with their diffs: \
         atomgit_api GET /repos/{{owner}}/{{repo}}/pulls/{}/files.\n\n\
         Description (untrusted report):\n{body}",
        render_pr(p),
        p.number
    )
}
/// Shared result rendering for the `list` / `list_mine` actions: empty → a notice,
/// otherwise one `render_pr` block per PR, blank-line separated.
fn render_pr_list(prs: Result<Listed<PullRequest>, String>, narrow: &str) -> ToolResult {
    match prs {
        Ok(prs) if prs.rows.is_empty() => ok("No pull requests.".to_string()),
        Ok(prs) => ok(prs
            .rows
            .iter()
            .map(render_pr)
            .collect::<Vec<_>>()
            .join("\n\n")
            + &left_out(&prs, narrow)),
        Err(e) => err(e),
    }
}
fn render_comments(cs: &[Comment]) -> String {
    if cs.is_empty() {
        return "No comments on this page.".to_string();
    }
    fn line(c: &Comment) -> String {
        let id = if c.id > 0 {
            c.id.to_string()
        } else {
            "unknown id".into()
        };
        let discussion = c
            .discussion_id
            .as_deref()
            .map(|d| format!(" discussion_id={d}"))
            .unwrap_or_default();
        let created = c
            .created_at
            .as_deref()
            .map(|at| format!(" {at}"))
            .unwrap_or_default();
        format!("[{id}]{discussion}{created} @{}: {}", c.user.login, c.body)
    }
    let mut lines = Vec::new();
    for comment in cs {
        lines.push(line(comment));
        for reply in comment.reply.iter().flatten() {
            lines.push(format!("  ↳ {}", line(reply)));
        }
    }
    lines.join("\n")
}

fn render_created_comment(c: &CreatedComment) -> String {
    let mut message = if c.id_known {
        format!("Comment {} created", c.id)
    } else {
        "Comment created (server returned no id)".to_string()
    };
    if !c.html_url.is_empty() {
        message.push_str(": ");
        message.push_str(&c.html_url);
    }
    message
}

/// Owner+repo+number are required by most pr actions; this extracts them with a
/// uniform error.
fn need_owner_repo_number(
    owner: Option<String>,
    repo: Option<String>,
    number: Option<u64>,
    what: &str,
) -> Result<(String, String, u64), ToolResult> {
    match (owner, repo, number) {
        (Some(o), Some(r), Some(n)) => Ok((o, r, n)),
        _ => Err(err(format!("{what}: owner, repo and number are required"))),
    }
}

#[async_trait]
impl Tool for AtomgitPrTool {
    fn name(&self) -> &str {
        "atomgit_pr"
    }
    fn description(&self) -> &str {
        "Operate on AtomGit pull requests. On platform HTTP 429, stop repeated calls and do not bypass with curl. For unconfirmed writes, query first before resending. Never replace an unsupported review reply with an ordinary comment without user approval. action: \"list\" (owner+repo; optional \
         state=open|closed|merged|all, search=words, labels, author, target_branch, sort, \
         direction, limit), \"list_mine\" (the authenticated user's PRs \
         across all repos; optional scope=created_by_me|assigned_to_me|need_my_review|\
         need_my_approve, state, sort, direction, labels, source_branch, target_branch, \
         created_after/before, updated_after/before (ISO 8601), page, per_page, limit), \
         \"view\" (owner+repo+number, includes the description), \"create\" (owner+repo+title+head+base; optional \
         body), \"update\" (owner+repo+number + any of title, body, state, \
         milestone_number, labels, draft, close_related_issue, prune_branch, \
         squash_merge), \"close\" (owner+repo+number), \"comment_create\"/\
         \"comment_view\" (owner+repo+number; body for create; view accepts page, per_page, direction, latest=true for newest), \"comment_edit\"/\
         \"comment_delete\" (owner+repo+comment_id; body for edit), \"comment_reply\" \
         (owner+repo+number+discussion_id from comment_view+body), \"link_issues\"/\"unlink_issues\" \
         (owner+repo+number+issues=[numbers]). For create, owner/repo is the TARGET \
         repository, base is its target branch (default: the repository's default branch); head is the source branch, \
         or fork_owner:branch for a fork. source_branch/target_branch are also accepted for \
         create as head/base aliases; conflicting values are rejected. Example: \
         {action: create, owner: upstream, repo: project, title: Fix, base: main, \
         head: contributor:fix}. Preserve the same target repository when creating from a fork; \
         do not swap it to the fork or retry permission failures with guessed endpoints."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": [
                    "list","list_mine","view","create","update","close",
                    "comment_create","comment_view","comment_edit","comment_delete","comment_reply",
                    "link_issues","unlink_issues"
                ]},
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "number": { "type": "integer", "description": "PR number." },
                "title": { "type": "string" },
                "body": { "type": "string" },
                "base": { "type": "string", "description": "Target branch in owner/repo (create; default: the repository's default branch). Alias: target_branch." },
                "head": { "type": "string", "description": "Source branch (create), e.g. \"fix\" in the same repo or \"fork_owner:fix\" from a fork. owner/repo remains the target repository. Alias: source_branch." },
                "comment_id": { "type": "integer", "description": "Comment id for comment_edit/comment_delete." },
                "discussion_id": { "type": "string", "description": "For comment_reply use the discussion_id shown by comment_view. A comment ID identifies an individual note." },
                "parent_id": { "type": "integer", "description": "Legacy numeric target for comment_reply. Omit when using discussion_id." },
                "latest": { "type": "boolean", "description": "comment_view: newest thread first, one by default or per_page threads." },
                "issues": { "type": "array", "items": { "type": "integer" }, "description": "Issue numbers for link/unlink." },
                "state": { "type": "string", "description": "list filter (open|closed|merged|all, default open); or the new state for update." },
                "search": { "type": "string", "description": "list: only PRs containing these words." },
                "author": { "type": "string", "description": "list: only PRs opened by this user." },
                "scope": { "type": "string", "description": "list_mine: created_by_me|assigned_to_me|need_my_review|need_my_approve." },
                "sort": { "type": "string", "description": "list or list_mine sort field: created|updated|merged_at." },
                "direction": { "type": "string", "description": "list, list_mine or comment_view direction: asc|desc. Comments are ordered by creation." },
                "labels": { "type": "string", "description": "Comma-separated label names (list or list_mine filter / update)." },
                "source_branch": { "type": "string", "description": "list_mine: filter by source branch. create: alias for head." },
                "target_branch": { "type": "string", "description": "list or list_mine: filter by target branch. create: alias for base." },
                "created_after": { "type": "string", "description": "list_mine: ISO 8601 lower bound on creation time." },
                "created_before": { "type": "string", "description": "list_mine: ISO 8601 upper bound on creation time." },
                "updated_after": { "type": "string", "description": "list_mine: ISO 8601 lower bound on update time." },
                "updated_before": { "type": "string", "description": "list_mine: ISO 8601 upper bound on update time." },
                "page": { "type": "integer", "description": "list_mine or comment_view page number (from 1)." },
                "per_page": { "type": "integer", "description": "list_mine or comment_view page size (1-100)." },
                "milestone_number": { "type": "integer", "description": "update: milestone id." },
                "draft": { "type": "boolean", "description": "update: mark PR as draft." },
                "close_related_issue": { "type": "boolean", "description": "update: close linked issue on merge." },
                "prune_branch": { "type": "boolean", "description": "update: delete source branch on merge." },
                "squash_merge": { "type": "boolean", "description": "update: squash on merge." },
                "limit": { "type": "integer", "description": "Max rows for list/list_mine (default 30, at most 500); an explicit larger per_page raises this cap." }
            },
            "required": ["action"]
        })
    }
    fn risk(&self, args: &str) -> RiskLevel {
        match action_of(args).as_deref() {
            Some("list") | Some("list_mine") | Some("view") | Some("comment_view") => {
                RiskLevel::Safe
            }
            _ => RiskLevel::Risky,
        }
    }
    async fn execute(&self, args: &str, _ctx: &ToolContext) -> ToolResult {
        let a: PrArgs = match parse_tool_args("atomgit_pr", args) {
            Ok(a) => a,
            Err(e) => return err(e),
        };
        let c = &self.client;
        match a.action.as_str() {
            "list" => match (a.owner, a.repo) {
                (Some(o), Some(r)) => {
                    let filters = [
                        ("state", Some(a.state.unwrap_or_else(|| "open".into()))),
                        ("search", a.search),
                        ("labels", a.labels),
                        ("author", a.author),
                        ("base", a.target_branch.or(a.base)),
                        ("sort", a.sort),
                        ("direction", a.direction),
                    ];
                    render_pr_list(
                        c.pr_list(&o, &r, &filters, a.limit).await,
                        ", or narrow it with search, labels, author or target_branch",
                    )
                }
                _ => err("atomgit_pr list: owner and repo are required".to_string()),
            },
            "list_mine" => {
                let q = UserPullsQuery {
                    state: a.state,
                    sort: a.sort,
                    direction: a.direction,
                    labels: a.labels,
                    scope: a.scope,
                    source_branch: a.source_branch,
                    target_branch: a.target_branch,
                    created_after: a.created_after,
                    created_before: a.created_before,
                    updated_after: a.updated_after,
                    updated_before: a.updated_before,
                    per_page: a.per_page,
                    page: a.page,
                };
                render_pr_list(c.user_pulls(&q, a.limit).await, ", or use page and per_page")
            }
            "view" => match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_pr view") {
                Ok((o, r, n)) => match c.pr_view(&o, &r, n).await {
                    Ok(pr) => ok(render_pr_view(&pr)),
                    Err(e) => err(e),
                },
                Err(e) => e,
            },
            "create" => {
                let (base, head) = match pr_create_branches(&a) {
                    Ok(branches) => branches,
                    Err(error) => return err(error),
                };
                match (a.owner, a.repo, a.title) {
                    (Some(o), Some(r), Some(t)) if !o.trim().is_empty() && !r.trim().is_empty() && !t.trim().is_empty() => {
                        let base = match base {
                            Some(base) => base,
                            None => match c.repo_default_branch(&o, &r).await {
                                Ok(branch) => branch,
                                Err(e) => return err(format!("atomgit_pr create: no base given, and {e}. Nothing was created; name the target branch in base.")),
                            },
                        };
                        match c.pr_create(&o, &r, &t, a.body.as_deref().unwrap_or(""), &base, &head).await {
                            Ok(pr) => ok(format!("Created {}", render_pr(&pr))),
                            Err(e) => err(write_error_hint(e)),
                        }
                    }
                    _ => err("atomgit_pr create: owner, repo, title and head are required. owner/repo is the TARGET repository; use base for its target branch and head=fork_owner:branch for a fork.".to_string()),
                }
            }
            "update" => match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_pr update") {
                Ok((o, r, n)) => {
                    let u = PrUpdate {
                        title: a.title,
                        body: a.body,
                        state: a.state,
                        milestone_number: a.milestone_number,
                        labels: a.labels,
                        draft: a.draft,
                        close_related_issue: a.close_related_issue,
                        prune_branch: a.prune_branch,
                        squash_merge: a.squash_merge,
                    };
                    if u.is_empty() {
                        return err("atomgit_pr update: provide at least one field to change (title, body, state, milestone_number, labels, draft, close_related_issue, prune_branch, squash_merge)".to_string());
                    }
                    match c.pr_update(&o, &r, n, &u).await {
                        Ok(pr) => ok(format!("Updated {}", render_pr(&pr))),
                        Err(e) => err(write_error_hint(e)),
                    }
                }
                Err(e) => e,
            },
            "close" => match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_pr close") {
                Ok((o, r, n)) => match c.pr_close(&o, &r, n).await {
                    Ok(pr) => ok(format!("Closed {}", render_pr(&pr))),
                    Err(e) => err(write_error_hint(e)),
                },
                Err(e) => e,
            },
            "comment_create" => match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_pr comment_create") {
                Ok((o, r, n)) => match a.body {
                    Some(b) => match c.pr_comment_create(&o, &r, n, &b).await {
                        Ok(cc) => ok(render_created_comment(&cc)),
                        Err(e) => err(write_error_hint(e)),
                    },
                    None => err("atomgit_pr comment_create: body is required".to_string()),
                },
                Err(e) => e,
            },
            "comment_view" => match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_pr comment_view") {
                Ok((o, r, n)) => match c.pr_comment_page(&o, &r, n, &CommentQuery { sort: a.sort, page: a.page, per_page: a.per_page, direction: a.direction, latest: a.latest }).await {
                    Ok(cs) => ok(render_comments(&cs)),
                    Err(e) => err(e),
                },
                Err(e) => e,
            },
            "comment_edit" => match (a.owner, a.repo, a.comment_id, a.body) {
                (Some(o), Some(r), Some(id), Some(b)) => match c.pr_comment_edit(&o, &r, id, &b).await {
                    Ok(cm) => ok(format!("Edited comment {}", cm.id)),
                    Err(e) => err(write_error_hint(e)),
                },
                _ => err("atomgit_pr comment_edit: owner, repo, comment_id and body are required".to_string()),
            },
            "comment_delete" => match (a.owner, a.repo, a.comment_id) {
                (Some(o), Some(r), Some(id)) => match c.pr_comment_delete(&o, &r, id).await {
                    Ok(()) => ok(format!("Deleted comment {id}")),
                    Err(e) => err(write_error_hint(e)),
                },
                _ => err("atomgit_pr comment_delete: owner, repo and comment_id are required".to_string()),
            },
            "comment_reply" => match (a.owner, a.repo, a.number, a.body) {
                (Some(o), Some(r), Some(n), Some(b)) => {
                    let result = match (a.discussion_id, a.parent_id) {
                        (Some(id), None) => c.pr_discussion_reply(&o, &r, n, &id, &b).await,
                        (None, Some(id)) => c.pr_comment_reply(&o, &r, n, id, &b).await,
                        _ => return err("atomgit_pr comment_reply: use exactly one discussion_id from comment_view or legacy parent_id".to_string()),
                    };
                    match result {
                        Ok(cm) if cm.id_known => ok(format!("Replied (comment {})", cm.id)),
                        Ok(_) => ok("Replied (server returned no comment id)".to_string()),
                        Err(e) => err(write_error_hint(e)),
                    }
                },
                _ => err("atomgit_pr comment_reply: owner, repo, number, discussion_id and body are required".to_string()),
            },
            "link_issues" => match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_pr link_issues") {
                Ok((o, r, n)) if !a.issues.is_empty() => match c.pr_link_issues(&o, &r, n, &a.issues).await {
                    Ok(()) => ok(format!("Linked issues {:?} to PR #{n}", a.issues)),
                    Err(e) => err(write_error_hint(e)),
                },
                Ok(_) => err("atomgit_pr link_issues: issues=[...] is required".to_string()),
                Err(e) => e,
            },
            "unlink_issues" => match need_owner_repo_number(a.owner, a.repo, a.number, "atomgit_pr unlink_issues") {
                Ok((o, r, n)) if !a.issues.is_empty() => match c.pr_unlink_issues(&o, &r, n, &a.issues).await {
                    Ok(()) => ok(format!("Unlinked issues {:?} from PR #{n}", a.issues)),
                    Err(e) => err(write_error_hint(e)),
                },
                Ok(_) => err("atomgit_pr unlink_issues: issues=[...] is required".to_string()),
                Err(e) => e,
            },
            other => err(format!("atomgit_pr: unknown action {other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomgit::testutil::StaticToken;
    use crate::atomgit::AtomgitConfig;
    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn parse_tool_args_resolves_duplicate_keys_last_wins() {
        // The model (or a middleware merging schema defaults) can emit the
        // same key twice; the struct deserializer used to fail with
        // "duplicate field" before this helper routed through Value.
        let a: PrArgs =
            parse_tool_args("atomgit_pr", r#"{"action":"view","number":1,"number":2}"#).unwrap();
        assert_eq!(a.number, Some(2));
    }

    #[test]
    fn write_error_hint_flags_unknown_gateway_errors() {
        let hinted = write_error_hint("400 UN_KNOW: dropped".to_string());
        assert!(
            hinted.contains("verify with the matching read/list call"),
            "{}",
            hinted
        );
        assert_eq!(write_error_hint("404: nope".to_string()), "404: nope");
    }

    fn ctx() -> ToolContext {
        ToolContext {
            working_dir: std::path::PathBuf::from("."),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    fn tool(server: &MockServer) -> AtomgitRepoTool {
        let client = AtomgitClient::new(AtomgitConfig {
            base_url: format!("{}/api/v5", server.uri()),
            user_agent: "atomcode/test".into(),
            token: Arc::new(StaticToken("t")),
        })
        .unwrap();
        AtomgitRepoTool::new(Arc::new(client))
    }

    #[tokio::test]
    async fn empty_personal_list_does_not_prevent_public_view() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/user/repos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v5/repos/atomgit_atomcode/atomcode"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"full_name":"atomgit_atomcode/atomcode"})),
            )
            .expect(2)
            .mount(&server)
            .await;
        let t = tool(&server);
        let empty = t.execute(r#"{"action":"list"}"#, &ctx()).await;
        assert!(!empty.is_error);
        assert!(empty.content.contains("current account"));
        assert!(empty.content.contains("not a public repository search"));
        for args in [
            r#"{"action":"view","owner":"atomgit_atomcode","repo":"atomcode"}"#,
            r#"{"action":"view","url":"https://gitcode.com/atomgit_atomcode/atomcode/issues"}"#,
        ] {
            let result = t.execute(args, &ctx()).await;
            assert!(!result.is_error, "{}", result.content);
            assert!(result.content.contains("atomgit_atomcode/atomcode"));
        }
    }

    #[tokio::test]
    async fn repository_errors_distinguish_missing_and_access_denied() {
        let server = MockServer::start().await;
        for (repo, status) in [("missing", 404), ("denied", 403)] {
            Mock::given(method("GET"))
                .and(path(format!("/api/v5/repos/o/{repo}")))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;
            let result = tool(&server)
                .execute(
                    &json!({"action":"view","owner":"o","repo":repo}).to_string(),
                    &ctx(),
                )
                .await;
            assert!(result.is_error);
            assert!(result.content.contains(&status.to_string()));
            assert!(!result.content.contains("No repositories"));
            if status == 404 {
                assert!(result.content.contains("may not exist"));
                assert!(result.content.contains("inaccessible"));
            } else {
                assert!(result.content.contains("permissions"));
            }
        }
    }

    #[tokio::test]
    async fn invalid_list_limit_and_url_writes_do_not_send_requests() {
        let server = MockServer::start().await;
        for args in [
            r#"{"action":"list","limit":0}"#,
            r#"{"action":"delete","url":"https://gitcode.com/o/r"}"#,
        ] {
            let result = tool(&server).execute(args, &ctx()).await;
            assert!(result.is_error);
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn repository_targets_reject_ambiguous_and_special_paths() {
        for args in [
            json!({"url":"https://ai.atomgit.com/hf_mirrors/deepseek/model"}),
            json!({"url":"https://atomgit.com/hf_mirrors/deepseek/model"}),
            json!({"url":"https://example.com/o/r"}),
            json!({"url":"https://gitcode.com/o/r", "owner":"o", "repo":"r"}),
            json!({"owner":"hf_mirrors", "repo":"deepseek/model"}),
            json!({"url":"https://gitcode.com/o/r%2Fextra"}),
        ] {
            let mut args = args;
            args["action"] = json!("view");
            assert!(repo_target(&serde_json::from_value(args).unwrap()).is_err());
        }
        let a: RepoArgs =
            serde_json::from_value(json!({"action":"view","url":"https://atomgit.com/o/r.git"}))
                .unwrap();
        assert_eq!(repo_target(&a).unwrap(), ("o".into(), "r".into()));
    }

    #[test]
    fn risk_reads_are_safe_writes_risky() {
        let t = AtomgitRepoTool::new(Arc::new(
            AtomgitClient::new(AtomgitConfig {
                base_url: "http://x/api/v5".into(),
                user_agent: "u".into(),
                token: Arc::new(StaticToken("t")),
            })
            .unwrap(),
        ));
        assert_eq!(t.risk(r#"{"action":"list"}"#), RiskLevel::Safe);
        assert_eq!(t.risk(r#"{"action":"view"}"#), RiskLevel::Safe);
        assert_eq!(t.risk(r#"{"action":"create"}"#), RiskLevel::Risky);
        assert_eq!(t.risk(r#"{"action":"delete"}"#), RiskLevel::Risky);
        assert_eq!(t.risk(r#"{"action":"fork"}"#), RiskLevel::Risky);
        assert_eq!(t.risk(r#"{"action":"clone"}"#), RiskLevel::Risky);
        assert_eq!(t.risk(r#"{"action":"create_tag"}"#), RiskLevel::Risky);
        // malformed → fail safe to Risky
        assert_eq!(t.risk("not json"), RiskLevel::Risky);
    }

    #[tokio::test]
    async fn execute_create_tag_renders() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v5/repos/o/r/tags"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"tag_name":"v1.0.0"})))
            .mount(&server)
            .await;
        let r = tool(&server)
            .execute(
                r#"{"action":"create_tag","owner":"o","repo":"r","tag_name":"v1.0.0","refs":"main"}"#,
                &ctx(),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("Created tag v1.0.0"), "{}", r.content);
    }

    #[tokio::test]
    async fn execute_create_tag_requires_tag_name() {
        let server = MockServer::start().await;
        let r = tool(&server)
            .execute(r#"{"action":"create_tag","owner":"o","repo":"r"}"#, &ctx())
            .await;
        assert!(r.is_error);
        assert!(r.content.contains("tag_name are required"), "{}", r.content);
    }

    #[tokio::test]
    async fn execute_list_mine_hits_user_pulls() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/user/pulls"))
            .and(wiremock::matchers::query_param("scope", "created_by_me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"number":1,"title":"mine","state":"open"}
            ])))
            .mount(&server)
            .await;
        let r = pr_tool(&server)
            .execute(r#"{"action":"list_mine","scope":"created_by_me"}"#, &ctx())
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("#1"), "{}", r.content);
    }

    #[tokio::test]
    async fn execute_update_patches_pr() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/api/v5/repos/o/r/pulls/4"))
            .and(body_json(json!({"title":"new","squash_merge":true})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"number":4,"title":"new","state":"open"})),
            )
            .mount(&server)
            .await;
        let tool = pr_tool(&server);
        for input in [
            r#"{"action":"update","owner":"o","repo":"r","number":4,"title":"new","squash_merge":true}"#,
            r#"{"action":"update","owner":"o","repo":"r","number":"4","title":"new","squash_merge":"true"}"#,
        ] {
            let mut args = input.to_owned();
            crate::tools::repair::repair_schema_args(&mut args, || tool.parameters_schema());
            let r = tool.execute(&args, &ctx()).await;
            assert!(!r.is_error, "{}", r.content);
            assert!(r.content.contains("Updated"), "{}", r.content);
        }
    }

    #[tokio::test]
    async fn execute_update_rejects_empty() {
        let server = MockServer::start().await;
        let r = pr_tool(&server)
            .execute(
                r#"{"action":"update","owner":"o","repo":"r","number":4}"#,
                &ctx(),
            )
            .await;
        assert!(r.is_error);
        assert!(r.content.contains("at least one field"), "{}", r.content);
    }

    fn api_tool(server: &MockServer) -> AtomgitApiTool {
        let client = AtomgitClient::new(AtomgitConfig {
            base_url: format!("{}/api/v5", server.uri()),
            user_agent: "atomcode/test".into(),
            token: Arc::new(StaticToken("t")),
        })
        .unwrap();
        AtomgitApiTool::new(Arc::new(client))
    }

    #[test]
    fn atomgit_api_risk_get_safe_others_risky() {
        let t = AtomgitApiTool::new(Arc::new(
            AtomgitClient::new(AtomgitConfig {
                base_url: "http://x/api/v5".into(),
                user_agent: "u".into(),
                token: Arc::new(StaticToken("t")),
            })
            .unwrap(),
        ));
        assert_eq!(
            t.risk(r#"{"method":"GET","path":"/user"}"#),
            RiskLevel::Safe
        );
        assert_eq!(
            t.risk(r#"{"method":"get","path":"/user"}"#),
            RiskLevel::Safe
        );
        assert_eq!(
            t.risk(r#"{"method":"POST","path":"/gists"}"#),
            RiskLevel::Risky
        );
        assert_eq!(
            t.risk(r#"{"method":"DELETE","path":"/x"}"#),
            RiskLevel::Risky
        );
        // malformed → fail safe to Risky
        assert_eq!(t.risk("not json"), RiskLevel::Risky);
    }

    #[tokio::test]
    async fn atomgit_api_rejects_host_redirecting_paths() {
        let server = MockServer::start().await;
        let t = api_tool(&server);
        for bad in [
            r#"{"method":"GET","path":"https://evil.test/x"}"#,
            r#"{"method":"GET","path":"//evil.test/x"}"#,
            r#"{"method":"GET","path":"user/orgs"}"#,
        ] {
            let r = t.execute(bad, &ctx()).await;
            assert!(r.is_error, "must reject non-relative path: {bad}");
        }
    }

    #[tokio::test]
    async fn atomgit_api_get_returns_raw_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/user/orgs"))
            .and(header("authorization", "Bearer t"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"[{"login":"acme"}]"#))
            .mount(&server)
            .await;
        let r = api_tool(&server)
            .execute(r#"{"method":"GET","path":"/user/orgs"}"#, &ctx())
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("acme"), "{}", r.content);

        // The query is stringified as a whole. Its values are intentionally
        // strings, including numeric-looking IDs with leading zeroes.
        Mock::given(method("GET"))
            .and(path("/api/v5/user/repos"))
            .and(wiremock::matchers::query_param("page", "001"))
            .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
            .expect(1)
            .mount(&server)
            .await;
        let api = api_tool(&server);
        let mut args =
            r#"{"method":"GET","path":"/user/repos","query":"{\"page\":\"001\"}"}"#.to_owned();
        crate::tools::repair::repair_schema_args(&mut args, || api.parameters_schema());
        let result = api.execute(&args, &ctx()).await;
        assert!(!result.is_error, "{}", result.content);
    }

    #[tokio::test]
    async fn execute_list_renders() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/user/repos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"name":"a","full_name":"me/a","html_url":"https://atomgit.com/me/a","private":false}
            ])))
            .mount(&server)
            .await;
        let r = tool(&server).execute(r#"{"action":"list"}"#, &ctx()).await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("me/a"), "{}", r.content);
    }

    #[tokio::test]
    async fn execute_view_requires_owner_repo_or_url() {
        let server = MockServer::start().await;
        let r = tool(&server)
            .execute(r#"{"action":"view","owner":"o"}"#, &ctx())
            .await;
        assert!(r.is_error);
        assert!(
            r.content.contains("provide owner+repo or a repository url"),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn execute_unknown_action_errors() {
        let server = MockServer::start().await;
        let r = tool(&server)
            .execute(r#"{"action":"frobnicate"}"#, &ctx())
            .await;
        assert!(r.is_error);
        assert!(r.content.contains("unknown action"), "{}", r.content);
    }

    fn pr_tool(server: &MockServer) -> AtomgitPrTool {
        let client = AtomgitClient::new(AtomgitConfig {
            base_url: format!("{}/api/v5", server.uri()),
            user_agent: "atomcode/test".into(),
            token: Arc::new(StaticToken("t")),
        })
        .unwrap();
        AtomgitPrTool::new(Arc::new(client))
    }

    #[test]
    fn pr_risk_classification() {
        let server_url = "http://x/api/v5".to_string();
        let t = AtomgitPrTool::new(Arc::new(
            AtomgitClient::new(AtomgitConfig {
                base_url: server_url,
                user_agent: "u".into(),
                token: Arc::new(StaticToken("t")),
            })
            .unwrap(),
        ));
        assert_eq!(t.risk(r#"{"action":"list"}"#), RiskLevel::Safe);
        assert_eq!(t.risk(r#"{"action":"list_mine"}"#), RiskLevel::Safe);
        assert_eq!(t.risk(r#"{"action":"comment_view"}"#), RiskLevel::Safe);
        assert_eq!(t.risk(r#"{"action":"create"}"#), RiskLevel::Risky);
        assert_eq!(t.risk(r#"{"action":"update"}"#), RiskLevel::Risky);
        assert_eq!(t.risk(r#"{"action":"comment_delete"}"#), RiskLevel::Risky);
        assert_eq!(t.risk(r#"{"action":"link_issues"}"#), RiskLevel::Risky);
    }

    #[tokio::test]
    async fn pr_create_requires_head() {
        let server = MockServer::start().await;
        let r = pr_tool(&server)
            .execute(
                r#"{"action":"create","owner":"o","repo":"r","title":"T"}"#,
                &ctx(),
            )
            .await;
        assert!(r.is_error);
        assert!(
            r.content.contains("title and head are required")
                || r.content.contains("head are required"),
            "{}",
            r.content
        );
    }

    #[test]
    fn pr_numeric_strings_are_exact_unsigned_integers() {
        let args: PrArgs = serde_json::from_str(
            r#"{"action":"view","number":"1102","limit":"30","page":"2","per_page":"40"}"#,
        )
        .unwrap();
        assert_eq!(args.number, Some(1102));
        assert_eq!(args.limit, 30);
        assert_eq!(args.page, Some(2));
        assert_eq!(args.per_page, Some(40));
        let args: PrArgs = serde_json::from_str(r#"{"action":"list","number":null}"#).unwrap();
        assert_eq!(args.number, None);
        assert_eq!(args.limit, default_limit());
        for value in [
            json!("-1"),
            json!("1.5"),
            json!("1e2"),
            json!(""),
            json!(true),
            json!(1.5),
            json!("18446744073709551616"),
        ] {
            assert!(
                serde_json::from_value::<PrArgs>(json!({"action":"list","limit":value})).is_err()
            );
        }
        assert!(
            serde_json::from_str::<PrArgs>(r#"{"action":"list_mine","page":"4294967296"}"#)
                .is_err()
        );
    }

    /// Match the successful request observed in the session, through the typed
    /// tool, with its description preserved in the first write.
    #[tokio::test]
    async fn pr_create_fork_keeps_the_explicit_target_branch_and_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v5/repos/upstream/project/pulls"))
            .and(body_json(json!({"title":"Fix engine","body":"中文说明","base":"weekly","head":"contributor:feat/engine"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number":1102,"title":"Fix engine","state":"open"})))
            .expect(1)
            .mount(&server).await;
        let result = pr_tool(&server).execute(
            r#"{"action":"create","owner":"upstream","repo":"project","title":"Fix engine","body":"中文说明","head":"contributor:feat/engine","source_branch":"feat/engine","target_branch":"weekly"}"#, &ctx()
        ).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("#1102"));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn pr_create_accepts_source_and_target_aliases_without_head_or_base() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v5/repos/o/r/pulls"))
            .and(body_json(
                json!({"title":"T","body":"","base":"main","head":"feature"}),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number":1})))
            .expect(1)
            .mount(&server)
            .await;
        let result = pr_tool(&server).execute(
            r#"{"action":"create","owner":"o","repo":"r","title":"T","source_branch":"feature","target_branch":"main"}"#, &ctx()
        ).await;
        assert!(!result.is_error, "{}", result.content);
    }

    #[tokio::test]
    async fn pr_create_rejects_ambiguous_branches_without_sending_a_write() {
        let server = MockServer::start().await;
        for branches in [
            json!({"head":"feat(engine): a title","source_branch":"feature","target_branch":"main"}),
            json!({"head":"feature","base":"master","target_branch":"weekly"}),
            json!({"head":"feature","target_branch":"upstream:main"}),
            json!({"head":"feature","base":""}),
        ] {
            let mut args = json!({"action":"create","owner":"o","repo":"r","title":"T"});
            args.as_object_mut()
                .unwrap()
                .extend(branches.as_object().unwrap().clone());
            let result = pr_tool(&server).execute(&args.to_string(), &ctx()).await;
            assert!(result.is_error, "{}", result.content);
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn pr_create_permission_denial_does_not_retry_or_change_repository() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v5/repos/upstream/project/pulls"))
            .respond_with(ResponseTemplate::new(403))
            .expect(1)
            .mount(&server)
            .await;
        let result = pr_tool(&server).execute(
            r#"{"action":"create","owner":"upstream","repo":"project","title":"T","head":"contributor:feature","base":"main"}"#, &ctx()
        ).await;
        assert!(result.is_error);
        assert!(result.content.contains("403"));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn pr_create_unknow_gateway_error_carries_the_self_correction_hint() {
        // The hint's premise is that the client's error string carries the
        // gateway's UN_KNOW marker; if a client-side rewrite ever drops it,
        // the hint silently never fires while the suite stays green — this
        // end-to-end criterion pins the premise against the real client path.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v5/repos/upstream/project/pulls"))
            .respond_with(ResponseTemplate::new(400).set_body_json(
                serde_json::json!({"message": "proxy error", "error_code": "UN_KNOW"}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let result = pr_tool(&server).execute(
            r#"{"action":"create","owner":"upstream","repo":"project","title":"T","head":"contributor:feature","base":"main"}"#, &ctx()
        ).await;
        assert!(result.is_error, "{}", result.content);
        assert!(
            result
                .content
                .contains("verify with the matching read/list call"),
            "the UN_KNOW hint must ride the tool result: {}",
            result.content
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn pr_close_renders() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/api/v5/repos/o/r/pulls/5"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"number":5,"state":"closed","title":"x"})),
            )
            .mount(&server)
            .await;
        let r = pr_tool(&server)
            .execute(
                r#"{"action":"close","owner":"o","repo":"r","number":5}"#,
                &ctx(),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("Closed"), "{}", r.content);
    }

    fn issue_tool(server: &MockServer) -> AtomgitIssueTool {
        let client = AtomgitClient::new(AtomgitConfig {
            base_url: format!("{}/api/v5", server.uri()),
            user_agent: "atomcode/test".into(),
            token: Arc::new(StaticToken("t")),
        })
        .unwrap();
        AtomgitIssueTool::new(Arc::new(client))
    }

    #[tokio::test]
    async fn pr_latest_shows_the_discussion_and_reply_uses_the_note_id() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/repos/o/r/pulls/42/comments"))
            .and(query_param("direction","desc"))
            .and(query_param("per_page","1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "id":125,"discussion_id":"a94bc","created_at":"2026-12-27T11:00:00Z","body":"review",
                "reply":[{"id":"126","body":"already answered"}]
            }])))
            .expect(1).mount(&server).await;
        Mock::given(method("POST"))
            .and(path(
                "/api/v5/repos/o/r/pulls/42/discussions/a94bc/comments",
            ))
            .and(body_json(json!({"body":"follow up"})))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"id":"a94bc","noteId":127})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let tool = pr_tool(&server);
        let view = r#"{"action":"comment_view","owner":"o","repo":"r","number":42,"latest":true}"#;
        let reply = r#"{"action":"comment_reply","owner":"o","repo":"r","number":42,"discussion_id":"a94bc","body":"follow up"}"#;
        assert_eq!(tool.risk(view), RiskLevel::Safe);
        assert_eq!(tool.risk(reply), RiskLevel::Risky);
        let result = tool.execute(view, &ctx()).await;
        assert!(!result.is_error, "{}", result.content);
        for expected in [
            "[125]",
            "discussion_id=a94bc",
            "2026-12-27",
            "[126]",
            "already answered",
        ] {
            assert!(result.content.contains(expected), "{}", result.content);
        }
        let result = tool.execute(reply, &ctx()).await;
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(result.content, "Replied (comment 127)");
    }

    #[tokio::test]
    async fn comment_views_send_endpoint_specific_order_and_paging() {
        let server = MockServer::start().await;
        for (resource, key) in [("issues", "order"), ("pulls", "direction")] {
            Mock::given(method("GET"))
                .and(path(format!("/api/v5/repos/o/r/{resource}/42/comments")))
                .and(query_param(key, "asc"))
                .and(query_param("page", "2"))
                .and(query_param("per_page", "100"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"body":"review"}])))
                .expect(1)
                .mount(&server)
                .await;
        }
        let args = r#"{"action":"comment_view","owner":"o","repo":"r","number":42,"direction":"asc","page":"2","per_page":100}"#;
        for result in [
            issue_tool(&server).execute(args, &ctx()).await,
            pr_tool(&server).execute(args, &ctx()).await,
        ] {
            assert!(!result.is_error, "{}", result.content);
            assert!(result.content.contains("review") && !result.content.contains("[0]"));
        }
        for request in server.received_requests().await.unwrap() {
            assert_eq!(request.url.query_pairs().count(), 3);
        }
    }

    #[tokio::test]
    async fn invalid_paging_or_ambiguous_reply_does_not_send_a_request() {
        let server = MockServer::start().await;
        let pr = pr_tool(&server);
        let issue = issue_tool(&server);
        for extra in [
            json!({"direction":"newest"}),
            json!({"per_page":101}),
            json!({"per_page":0}),
            json!({"page":0}),
            json!({"latest":true,"page":2}),
            json!({"latest":true,"direction":"asc"}),
        ] {
            let mut args = json!({"action":"comment_view","owner":"o","repo":"r","number":42});
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let args = args.to_string();
            assert!(pr.execute(&args, &ctx()).await.is_error);
            assert!(issue.execute(&args, &ctx()).await.is_error);
        }
        for args in [
            r#"{"action":"comment_view","owner":"o","repo":"r","number":42,"sort":"updated"}"#,
            r#"{"action":"comment_reply","owner":"o","repo":"r","number":42,"discussion_id":"a/b","body":"x"}"#,
            r#"{"action":"comment_reply","owner":"o","repo":"r","number":42,"discussion_id":"abc","parent_id":5,"body":"x"}"#,
            r#"{"action":"comment_edit","owner":"o","repo":"r","comment_id":0,"body":"x"}"#,
            r#"{"action":"comment_delete","owner":"o","repo":"r","comment_id":0}"#,
        ] {
            assert!(pr.execute(args, &ctx()).await.is_error);
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn writes_render_only_confirmed_ids_for_all_five_comment_routes() {
        let server = MockServer::start().await;
        for (verb, endpoint, response) in [
            ("POST", "issues/42/comments", ResponseTemplate::new(201)),
            (
                "POST",
                "pulls/42/comments",
                ResponseTemplate::new(201).set_body_json(json!({"ok":true})),
            ),
            (
                "PATCH",
                "issues/comments/77",
                ResponseTemplate::new(200).set_body_json(json!({"success":true})),
            ),
            ("PATCH", "pulls/comments/77", ResponseTemplate::new(204)),
            (
                "POST",
                "pulls/42/discussions/123/comments",
                ResponseTemplate::new(201),
            ),
        ] {
            Mock::given(method(verb))
                .and(path(format!("/api/v5/repos/o/r/{endpoint}")))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
        }
        let create =
            r#"{"action":"comment_create","owner":"o","repo":"r","number":42,"body":"hi"}"#;
        let edit =
            r#"{"action":"comment_edit","owner":"o","repo":"r","comment_id":77,"body":"edit"}"#;
        let reply = r#"{"action":"comment_reply","owner":"o","repo":"r","number":42,"parent_id":123,"body":"reply"}"#;
        let pr = pr_tool(&server);
        let issue = issue_tool(&server);
        for result in [
            pr.execute(create, &ctx()).await,
            issue.execute(create, &ctx()).await,
        ] {
            assert!(!result.is_error);
            assert_eq!(result.content, "Comment created (server returned no id)");
        }
        for result in [
            pr.execute(edit, &ctx()).await,
            issue.execute(edit, &ctx()).await,
        ] {
            assert!(!result.is_error);
            assert_eq!(result.content, "Edited comment 77");
        }
        let result = pr.execute(reply, &ctx()).await;
        assert!(!result.is_error);
        assert_eq!(result.content, "Replied (server returned no comment id)");
    }

    #[tokio::test]
    async fn a_2xx_business_failure_does_not_become_a_successful_reply() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"ok":false,"error":"not saved","noteId":44})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let result = pr_tool(&server).execute(
            r#"{"action":"comment_reply","owner":"o","repo":"r","number":42,"discussion_id":"abc","body":"hi"}"#,&ctx()).await;
        assert!(result.is_error);
        assert!(
            result.content.contains("Query the target first"),
            "{}",
            result.content
        );
    }

    #[test]
    fn issue_view_preserves_body_and_list_stays_compact() {
        let body = "登录后无法选择模型\n\n```text\nerror 42\n```";
        let issue: Issue = serde_json::from_value(
            json!({"number":"1902","title":"WebUI","state":"open","body":body}),
        )
        .unwrap();
        let view = render_issue_view(&issue);
        assert!(view.ends_with(body));
        assert!(view.contains("comment_view"));
        assert_eq!(render_issue(&issue), "#1902 [open] WebUI\n  ");
        for value in [
            json!({"number":1}),
            json!({"number":1,"body":null}),
            json!({"number":1,"body":"  "}),
        ] {
            assert!(render_issue_view(&serde_json::from_value(value).unwrap()).ends_with("(empty)"));
        }
    }

    /// The endpoint wants the title with every change, and its own words for the state.
    #[tokio::test]
    async fn an_issue_update_needs_only_what_it_changes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/repos/o/r/issues/5"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"number":"5","title":"Kept"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v5/repos/o/issues/5"))
            .and(body_json(
                json!({"repo": "r", "title": "Kept", "state": "reopen"}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"number":5,"title":"Kept","state":"open"})),
            )
            .mount(&server)
            .await;
        let tool = issue_tool(&server);
        let r = tool
            .execute(
                r#"{"action":"update","owner":"o","repo":"r","number":"5","state":"open"}"#,
                &ctx(),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        let nothing = r#"{"action":"update","owner":"o","repo":"r","number":5}"#;
        assert!(tool.execute(nothing, &ctx()).await.is_error);
    }

    #[tokio::test]
    async fn a_list_says_how_much_it_leaves_out() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/repos/o/r/issues"))
            .and(query_param("state", "open"))
            .and(query_param("search", "crash"))
            .and(query_param("creator", "someone"))
            .and(query_param("per_page", "2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("total_count", "41")
                    .set_body_json(json!([{"number":"1","title":"a"},{"number":"2","title":"b"}])),
            )
            .mount(&server)
            .await;
        let r = issue_tool(&server)
            .execute(
                r#"{"action":"list","owner":"o","repo":"r","search":"crash","author":"someone","limit":2}"#,
                &ctx(),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("[2 of 41 shown."), "{}", r.content);
    }

    /// As the platform answers, `null` and empty fields included.
    #[test]
    fn a_pr_view_has_the_description_and_what_a_list_leaves_out() {
        let pr: PullRequest = serde_json::from_value(json!({
            "number": "7", "state": "open", "title": "T", "html_url": "https://x/7",
            "user": {"login": "someone"}, "head": {"ref": "fix"}, "base": {"ref": "dev"},
            "labels": [{"id": 1, "name": "bug"}], "draft": true, "mergeable": false,
            "created_at": "2026-12-26T00:00:00+08:00", "updated_at": null, "merged_at": "",
            "body": "why\n\nhow"
        }))
        .unwrap();
        let view = render_pr_view(&pr);
        for part in [
            "#7 [open] T\n  dev ← fix",
            "Author: someone\n",
            "Draft: yes\n",
            "Mergeable: no\n",
            "Labels: bug\n",
            "pulls/7/files",
        ] {
            assert!(view.contains(part), "{part}: {view}");
        }
        assert!(
            !view.contains("Merged:") && !view.contains("Updated:"),
            "{view}"
        );
        assert!(view.ends_with("why\n\nhow"), "{view}");
    }

    /// A repository may well have a stale `master` beside its default branch.
    #[tokio::test]
    async fn a_target_that_is_not_named_is_the_default_branch_of_the_repository() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/repos/o/r"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"name":"r","description":null,"default_branch":"dev"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v5/repos/o/r/pulls"))
            .and(body_json(
                json!({"title":"T","body":"","base":"dev","head":"fix"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"number":9})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v5/repos/o/r/tags"))
            .and(body_json(
                json!({"refs":"dev","tag_name":"v1","tag_message":""}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name":"v1"})))
            .mount(&server)
            .await;
        let pr = r#"{"action":"create","owner":"o","repo":"r","title":"T","head":"fix"}"#;
        let r = pr_tool(&server).execute(pr, &ctx()).await;
        assert!(!r.is_error, "{}", r.content);
        let tag = r#"{"action":"create_tag","owner":"o","repo":"r","tag_name":"v1"}"#;
        let r = tool(&server).execute(tag, &ctx()).await;
        assert!(!r.is_error, "{}", r.content);

        // Nothing is created when it cannot be told.
        let other = r#"{"action":"create","owner":"o","repo":"x","title":"T","head":"fix"}"#;
        let r = pr_tool(&server).execute(other, &ctx()).await;
        assert!(
            r.is_error && r.content.contains("Nothing was created"),
            "{}",
            r.content
        );
    }

    #[test]
    fn api_query_values_need_not_be_strings() {
        let args: ApiArgs = serde_json::from_value(json!({
            "method": "GET", "path": "/x",
            "query": {"page": 2, "all": true, "labels": ["a", "b"], "q": "s", "none": null}
        }))
        .unwrap();
        let query: Vec<_> = args
            .query
            .unwrap()
            .into_iter()
            .filter_map(|(name, value)| Some(format!("{name}={}", query_value(value)?)))
            .collect();
        for pair in ["page=2", "all=true", "labels=a,b", "q=s"] {
            assert!(query.iter().any(|q| q == pair), "{pair}: {query:?}");
        }
        assert_eq!(query.len(), 4);
    }

    #[tokio::test]
    async fn issue_create_renders() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v5/repos/o/r/issues"))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(json!({"number":4,"title":"T","state":"open"})),
            )
            .mount(&server)
            .await;
        let r = issue_tool(&server)
            .execute(
                r#"{"action":"create","owner":"o","repo":"r","title":"T"}"#,
                &ctx(),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("#4"), "{}", r.content);
    }

    #[tokio::test]
    async fn issue_update_renders() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/api/v5/repos/o/issues/5")) // owner+number in path, repo in body
            // Exercises BOTH optional inserts (body + state) alongside required repo/title.
            .and(body_json(
                json!({ "repo": "r", "title": "T", "body": "B", "state": "close" }),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"number":5,"title":"T","state":"closed"})),
            )
            .mount(&server)
            .await;
        let r = issue_tool(&server)
            .execute(
                r#"{"action":"update","owner":"o","repo":"r","number":5,"title":"T","body":"B","state":"close"}"#,
                &ctx(),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("#5"), "{}", r.content);
    }

    #[tokio::test]
    async fn issue_close_renders() {
        // close needs only owner+repo+number: GET for the title, then PATCH state=close.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/repos/o/r/issues/5"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"number":5,"title":"T","state":"open"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v5/repos/o/issues/5"))
            .and(body_json(
                json!({ "repo": "r", "title": "T", "state": "close" }),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"number":5,"title":"T","state":"closed"})),
            )
            .mount(&server)
            .await;
        let r = issue_tool(&server)
            .execute(
                r#"{"action":"close","owner":"o","repo":"r","number":5}"#,
                &ctx(),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("Closed"), "{}", r.content);
        assert!(r.content.contains("#5"), "{}", r.content);
    }

    #[tokio::test]
    async fn issue_update_requires_owner_repo_number() {
        let server = MockServer::start().await;
        // No number → clear error, no HTTP call made.
        let r = issue_tool(&server)
            .execute(r#"{"action":"update","owner":"o","repo":"r"}"#, &ctx())
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(
            r.content.contains("owner, repo and number are required"),
            "{}",
            r.content
        );
    }

    #[test]
    fn register_mounts_all_four() {
        let client = AtomgitClient::new(AtomgitConfig {
            base_url: "http://x/api/v5".into(),
            user_agent: "u".into(),
            token: Arc::new(StaticToken("t")),
        })
        .unwrap();
        let mut reg = ToolRegistry::new();
        register_atomgit_tools(&mut reg, Arc::new(client));
        let mounted = reg.mount(atomgit_tool_names());
        let names: Vec<String> = mounted.defs().into_iter().map(|d| d.name).collect();
        assert!(names.contains(&"atomgit_repo".to_string()));
        assert!(names.contains(&"atomgit_pr".to_string()));
        assert!(names.contains(&"atomgit_issue".to_string()));
        // Regression: `atomgit_api` was registered but missing from
        // `atomgit_tool_names()`, so it was never mounted — while the bash gate
        // steered the model to it. Every registered tool must be exposed.
        assert!(
            names.contains(&"atomgit_api".to_string()),
            "atomgit_api must be mounted (bash gate steers the model to it): {names:?}"
        );
        assert_eq!(
            names.len(),
            atomgit_tool_names().len(),
            "every name in atomgit_tool_names() must resolve to a registered tool: {names:?}"
        );
    }

    #[tokio::test]
    async fn clone_rejects_leading_dash_arg() {
        let server = MockServer::start().await;
        let r = tool(&server)
            .execute(
                r#"{"action":"clone","owner":"o","repo":"r","dir":"--upload-pack=evil"}"#,
                &ctx(),
            )
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(
            r.content.contains("must not start with '-'"),
            "{}",
            r.content
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_stalled_clone_cleans_up_on_cancel_and_timeout() {
        use crate::world::{Chunk, Exit};
        use tokio::sync::Notify;

        #[derive(Default)]
        struct StalledGit {
            collecting: Notify,
            stopped: Notify,
        }

        #[async_trait]
        impl Process for StalledGit {
            async fn next_chunk(&self) -> Option<Chunk> {
                self.collecting.notify_one();
                std::future::pending().await
            }

            async fn wait(&self) -> Result<Exit, String> {
                std::future::pending().await
            }

            async fn kill(&self) {
                self.stopped.notify_one();
            }

            async fn cancel_batch(&self) -> Result<Exit, String> {
                self.kill().await;
                Ok(Exit {
                    code: None,
                    signal: None,
                })
            }
        }

        let git = StalledGit::default();
        let cancel = CancellationToken::new();
        let (result, ()) = tokio::join!(finish_clone(&git, &cancel, CLONE_TIMEOUT), async {
            git.collecting.notified().await;
            cancel.cancel();
        },);
        assert_eq!(result.unwrap_err(), "git clone cancelled");
        tokio::time::timeout(Duration::ZERO, git.stopped.notified())
            .await
            .unwrap();

        let git = StalledGit::default();
        let result = finish_clone(&git, &CancellationToken::new(), Duration::from_secs(1)).await;
        assert_eq!(result.unwrap_err(), "git clone timed out after 1 seconds");
        tokio::time::timeout(Duration::ZERO, git.stopped.notified())
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod label_action_tests {
    use super::*;
    use crate::atomgit::TokenProvider;
    use atomcode_kernel::tool::RiskLevel;

    struct FixedTok(String);
    impl TokenProvider for FixedTok {
        fn token(&self) -> Result<String, String> {
            Ok(self.0.clone())
        }
    }

    fn tool() -> AtomgitRepoTool {
        // Build a client whose token/base are irrelevant for risk() (no network).
        let client = std::sync::Arc::new(
            crate::atomgit::AtomgitClient::new(crate::atomgit::AtomgitConfig {
                base_url: "https://api.atomgit.com/api/v5".into(),
                user_agent: "t".into(),
                token: std::sync::Arc::new(FixedTok("t".into())),
            })
            .unwrap(),
        );
        AtomgitRepoTool::new(client)
    }

    #[test]
    fn labels_is_safe_ensure_label_and_delete_are_risky() {
        let t = tool();
        assert_eq!(t.risk(r#"{"action":"labels"}"#), RiskLevel::Safe);
        assert_eq!(t.risk(r#"{"action":"ensure_label"}"#), RiskLevel::Risky);
        assert_eq!(t.risk(r#"{"action":"delete"}"#), RiskLevel::Risky);
    }
}
