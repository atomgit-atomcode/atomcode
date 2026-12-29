//! Git endpoints behind the webui source-control panel.
//!
//! The repository on disk is the only authority: nothing here caches repository
//! state, and every request asks `git` again. A panel refresh is just another
//! `GET /git/status`, so a `git` run from the agent's `bash` tool is never
//! second-guessed by a stale daemon-side copy.
//!
//! Everything runs as an argument array (never through a shell), in the project
//! working directory's repository root, with `GIT_TERMINAL_PROMPT=0` — a phone
//! has no terminal to answer a credential prompt, so a missing credential must
//! fail the request rather than hang it. [`CREDENTIAL_HELPER`] is passed
//! explicitly so both the Android build (whose global config already has git's
//! `store`) and a desktop system git read the same `~/.git-credentials` written
//! by [`crate::git_credentials`].
//!
//! Tokens and URL userinfo never leave: [`trim_output`] redacts them from any
//! command output before it reaches a response, and [`redact_url`] does the same
//! for the remote list.

use atomcode_config::i18n::{t, Msg};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::{json_error, AppState};

/// Local commands (status / stage / unstage / init) are quick.
const LOCAL_TIMEOUT: Duration = Duration::from_secs(30);
/// A commit runs the repository's hooks, which may lint and test.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(120);
/// Network commands (pull / push / clone) are not.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(180);
/// Git's `store`, except that it stores nothing. `-c` adds a helper to those the
/// person configured, and git hands a login that worked to every one of them:
/// `store` itself would write a token out of the system keychain into
/// `~/.git-credentials` in plain text.
const CREDENTIAL_HELPER: &str =
    "credential.helper=!f() { test \"$1\" = store || git credential-store \"$1\"; }; f";
/// How much command output a response may carry. Only the tail is kept — that
/// is where git puts the reason a command failed.
const MAX_OUTPUT_CHARS: usize = 4000;
const MAX_DIFF_BYTES: usize = 512 * 1024;
/// Codes the handlers below tell apart; the person reads the sentence instead.
const CONFLICT_ERROR: &str = "unresolved_conflicts";
const DIFF_STATE_CHANGED: &str = "diff_state_changed";

/// One changed path, as `git status --porcelain=v1 -z` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitChange {
    /// Path relative to the repository root, as git printed it.
    pub path: String,
    /// The two-character porcelain status code (` M`, `M `, `??`, `R `, …).
    pub status: String,
    /// The index holds a non-conflicted change for this path (staged).
    pub staged: bool,
    /// The working tree holds a non-conflicted change for this path.
    pub unstaged: bool,
    /// The index contains unmerged entries for this path.
    pub conflicted: bool,
    /// The path is untracked.
    pub untracked: bool,
    /// Source path of a rename / copy, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orig_path: Option<String>,
}

/// One configured remote. The URL has its userinfo removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitRemote {
    pub name: String,
    pub url: String,
}

/// The repository state the panel renders. `repo: false` means the working
/// directory is not inside a repository (or git cannot run at all — the handler
/// then also returns `error`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RepoStatus {
    pub repo: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// Current branch. Empty for a detached HEAD / unusable repository.
    pub branch: String,
    /// Tracking branch, e.g. `origin/main`. Empty when the branch has none.
    pub upstream: String,
    pub ahead: u32,
    pub behind: u32,
    /// False in a repository with no commits yet.
    pub has_commits: bool,
    pub changes: Vec<GitChange>,
    pub remotes: Vec<GitRemote>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct StatusQuery {
    session_id: Option<String>,
}

// Expected paths are comparison values from /git/status, never authority to
// choose a directory. Older clients can still read status, but a missing
// precondition cannot authorize a change to the daemon's current project.
#[derive(Debug, Default, Deserialize)]
struct RepoTarget {
    session_id: Option<String>,
    expected_root: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DirectoryTarget {
    session_id: Option<String>,
    expected_working_dir: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PathsRequest {
    #[serde(flatten)]
    target: RepoTarget,
    pub paths: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct CommitRequest {
    #[serde(flatten)]
    target: RepoTarget,
    pub message: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct RemoteBranchRequest {
    #[serde(flatten)]
    target: RepoTarget,
    #[serde(default)]
    pub remote: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CloneRequest {
    #[serde(flatten)]
    target: DirectoryTarget,
    pub url: String,
    #[serde(default)]
    pub dir: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DiffQuery {
    #[serde(flatten)]
    target: RepoTarget,
    pub path: String,
    pub kind: DiffKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffKind {
    Staged,
    Worktree,
    Untracked,
    Conflict,
}

#[derive(Debug, Serialize)]
pub struct DiffResult {
    pub path: String,
    pub kind: DiffKind,
    pub patch: String,
    pub binary: bool,
    pub truncated: bool,
}

/// GET /git/status[?session_id=…]
pub(crate) async fn status(
    State(state): State<AppState>,
    Query(req): Query<StatusQuery>,
) -> impl IntoResponse {
    let cwd = match working_dir(&state, req.session_id.as_deref()).await {
        Some(cwd) => cwd,
        None if req.session_id.is_some() => return target_conflict(),
        // The default project may point at a directory that is not there yet;
        // keep the old "not a repository" answer instead of a target conflict.
        None => state.project.read().await.working_dir.clone(),
    };
    let Some(root) = repo_root(&cwd).await else {
        let error = if git_available().await {
            t(Msg::WebCurrentDirectoryNotGitRepository).into_owned()
        } else {
            t(Msg::WebGitNotInstalledCannotExecutedBuild).into_owned()
        };
        return Json(serde_json::json!({
            "success": true,
            "repo": false,
            "working_dir": cwd,
            "root": serde_json::Value::Null,
            "branch": "",
            "upstream": "",
            "ahead": 0,
            "behind": 0,
            "has_commits": false,
            "changes": [],
            "remotes": [],
            "error": error,
        }))
        .into_response();
    };
    match status_at(&root).await {
        Ok(status) => Json(serde_json::json!({
            "success": true,
            "repo": true,
            "working_dir": cwd,
            "root": status.root,
            "branch": status.branch,
            "upstream": status.upstream,
            "ahead": status.ahead,
            "behind": status.behind,
            "has_commits": status.has_commits,
            "changes": status.changes,
            "remotes": status.remotes,
        }))
        .into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, error).into_response(),
    }
}

/// GET /git/diff?path=…&kind=staged|worktree|untracked|conflict
pub(crate) async fn diff(
    State(state): State<AppState>,
    Query(req): Query<DiffQuery>,
) -> impl IntoResponse {
    let Some(root) = req.target.checked_root(&state).await else {
        return target_conflict();
    };
    match diff_at(&root, &req.path, req.kind).await {
        Ok(diff) => Json(diff).into_response(),
        Err(error) if error == DIFF_STATE_CHANGED => {
            json_error(StatusCode::CONFLICT, t(Msg::WebGitDiffKindChanged)).into_response()
        }
        Err(error) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
    }
}

/// POST /git/init
pub(crate) async fn init(
    State(state): State<AppState>,
    req: Option<Json<DirectoryTarget>>,
) -> impl IntoResponse {
    let Some(Json(target)) = req else {
        return target_conflict();
    };
    let Some(cwd) = target.checked_dir(&state).await else {
        return target_conflict();
    };
    if let Some(root) = repo_root(&cwd).await {
        // Already a repository: report success without re-initialising anything.
        return Json(serde_json::json!({
            "success": true,
            "output": "",
            "root": root.to_string_lossy(),
        }))
        .into_response();
    }
    match change_git(&cwd, &["init"], LOCAL_TIMEOUT).await {
        Ok(output) => {
            // A repository created in the project directory also contains the
            // session log, which is ours and not the person's work.
            ensure_sessions_excluded(&cwd, &sessions_root()).await;
            Json(serde_json::json!({
                "success": true,
                "output": trim_output(&output),
                "root": cwd.to_string_lossy(),
            }))
            .into_response()
        }
        Err(error) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
    }
}

/// POST /git/stage
pub(crate) async fn stage(
    State(state): State<AppState>,
    Json(req): Json<PathsRequest>,
) -> impl IntoResponse {
    let Some(root) = req.target.checked_root(&state).await else {
        return target_conflict();
    };
    let paths = match validated_paths(&req.paths) {
        Ok(paths) => paths,
        Err(error) => return json_error(StatusCode::BAD_REQUEST, error).into_response(),
    };
    let mut args = vec!["add".to_string(), "--".to_string()];
    args.extend(paths);
    match change_git(&root, &args, LOCAL_TIMEOUT).await {
        Ok(output) => Json(serde_json::json!({
            "success": true,
            "output": trim_output(&output),
        }))
        .into_response(),
        Err(error) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
    }
}

/// POST /git/unstage
pub(crate) async fn unstage(
    State(state): State<AppState>,
    Json(req): Json<PathsRequest>,
) -> impl IntoResponse {
    let Some(root) = req.target.checked_root(&state).await else {
        return target_conflict();
    };
    let paths = match validated_paths(&req.paths) {
        Ok(paths) => paths,
        Err(error) => return json_error(StatusCode::BAD_REQUEST, error).into_response(),
    };
    match unstage_at(&root, &paths).await {
        Ok(output) => Json(serde_json::json!({
            "success": true,
            "output": trim_output(&output),
        }))
        .into_response(),
        Err(error) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
    }
}

/// POST /git/commit
pub(crate) async fn commit(
    State(state): State<AppState>,
    Json(req): Json<CommitRequest>,
) -> impl IntoResponse {
    let Some(root) = req.target.checked_root(&state).await else {
        return target_conflict();
    };
    let message = req.message.trim();
    if message.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, t(Msg::WebCommitMessageEmpty)).into_response();
    }
    match commit_at(&root, message).await {
        Ok((output, commit)) => Json(serde_json::json!({
            "success": true,
            "output": trim_output(&output),
            "commit": commit,
        }))
        .into_response(),
        Err(error) if error == CONFLICT_ERROR => {
            json_error(StatusCode::CONFLICT, t(Msg::WebGitUnresolvedConflicts)).into_response()
        }
        Err(error) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
    }
}

/// POST /git/pull
pub(crate) async fn pull(
    State(state): State<AppState>,
    Json(req): Json<RemoteBranchRequest>,
) -> impl IntoResponse {
    let Some(root) = req.target.checked_root(&state).await else {
        return target_conflict();
    };
    let mut args = vec!["pull".to_string(), "--no-edit".to_string()];
    if let Some(remote) = clean_ref(req.remote.as_deref()) {
        args.push(remote);
        if let Some(branch) = clean_ref(req.branch.as_deref()) {
            args.push(branch);
        }
    }
    match change_git(&root, &args, NETWORK_TIMEOUT).await {
        Ok(output) => Json(serde_json::json!({
            "success": true,
            "output": trim_output(&output),
        }))
        .into_response(),
        Err(error) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
    }
}

/// POST /git/push
pub(crate) async fn push(
    State(state): State<AppState>,
    Json(req): Json<RemoteBranchRequest>,
) -> impl IntoResponse {
    let Some(root) = req.target.checked_root(&state).await else {
        return target_conflict();
    };
    match push_at(&root, req.remote.as_deref(), req.branch.as_deref()).await {
        Ok((output, upstream)) => Json(serde_json::json!({
            "success": true,
            "output": trim_output(&output),
            "upstream": upstream,
        }))
        .into_response(),
        Err(error) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
    }
}

/// POST /git/clone
pub(crate) async fn clone(
    State(state): State<AppState>,
    Json(req): Json<CloneRequest>,
) -> impl IntoResponse {
    let Some(cwd) = req.target.checked_dir(&state).await else {
        return target_conflict();
    };
    let url = req.url.trim();
    if url.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, t(Msg::WebCloneUrlEmpty)).into_response();
    }
    // The destination is a relative path under the project directory — never an
    // absolute one, and never a `..` escape. Empty derives it from the URL.
    let dir = match req.dir.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(dir) => match safe_relative(dir) {
            Some(path) => path,
            None => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    t(Msg::WebCloneDestinationRelativePathInsideProject {
                        dir: &dir.to_string(),
                    })
                    .into_owned(),
                )
                .into_response()
            }
        },
        None => match dir_from_url(url) {
            Some(path) => path,
            None => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    t(Msg::WebDeriveDestinationDirectoryPassOneExplicitly {
                        url: &url.to_string(),
                    })
                    .into_owned(),
                )
                .into_response()
            }
        },
    };
    let target = cwd.join(&dir);
    if target.exists() {
        return json_error(
            StatusCode::BAD_REQUEST,
            t(Msg::WebCloneDestinationAlreadyExists {
                dir: &dir.display().to_string(),
            })
            .into_owned(),
        )
        .into_response();
    }
    let args = vec![
        "clone".to_string(),
        "--".to_string(),
        url.to_string(),
        dir.to_string_lossy().to_string(),
    ];
    match change_git(&cwd, &args, NETWORK_TIMEOUT).await {
        Ok(output) => {
            // Same reason as `init`: cloning *into* the project directory can put
            // the session log inside the new repository.
            ensure_sessions_excluded(&target, &sessions_root()).await;
            Json(serde_json::json!({
                "success": true,
                "output": trim_output(&output),
                "dir": dir.to_string_lossy(),
                "root": target.to_string_lossy(),
            }))
            .into_response()
        }
        Err(error) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
    }
}

fn target_conflict() -> Response {
    crate::coded_json_error(
        StatusCode::CONFLICT,
        "git_target_changed",
        t(Msg::WebGitTargetMissingChangedRefreshCheck),
        false,
    )
    .into_response()
}

// Resolve once per request. A concurrent project switch cannot redirect the
// command after validation: all subprocesses use the returned path directly.
async fn working_dir(state: &AppState, session: Option<&str>) -> Option<PathBuf> {
    let dir = match session {
        Some(id) => crate::workbench::workspace(state, id).await.ok()?.1,
        None => state.project.read().await.working_dir.clone(),
    };
    let dir = tokio::fs::canonicalize(dir).await.ok()?;
    dir.to_str()?;
    Some(atomcode_capabilities::pathnorm::strip_verbatim_path(&dir))
}

impl RepoTarget {
    async fn checked_root(&self, state: &AppState) -> Option<PathBuf> {
        let expected = self.expected_root.as_deref()?;
        let dir = working_dir(state, self.session_id.as_deref()).await?;
        let root = repo_root(&dir).await?;
        (root.to_str()? == expected).then_some(root)
    }
}

impl DirectoryTarget {
    async fn checked_dir(&self, state: &AppState) -> Option<PathBuf> {
        let expected = self.expected_working_dir.as_deref()?;
        let dir = working_dir(state, self.session_id.as_deref()).await?;
        (dir.to_str()? == expected).then_some(dir)
    }
}

async fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .map(|status| status.success())
        .unwrap_or(false)
}

/// The repository root containing `dir`, or `None` when there is no repository
/// (or git cannot run). Operations then run at the root, so a working directory
/// that is a subdirectory of the repository still behaves.
async fn repo_root(dir: &Path) -> Option<PathBuf> {
    let output = git_output(dir, &["rev-parse", "--show-toplevel"], LOCAL_TIMEOUT)
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // The root is an identity, not human-readable command output. Keep
    // embedded newlines and spaces, never stderr or lossy UTF-8 replacement.
    let line = std::str::from_utf8(&output.stdout)
        .ok()?
        .strip_suffix('\n')?;
    #[cfg(windows)]
    let line = line.strip_suffix('\r').unwrap_or(line);
    // Windows git may answer with forward slashes; the path is handed straight
    // back to `current_dir`, which accepts either form.
    let root = PathBuf::from(line);
    root.is_absolute().then_some(root)
}

/// The session log's root, as this process resolved it.
fn sessions_root() -> PathBuf {
    atomcode_coding::config::product_dirs_from_env().sessions_root()
}

/// The part of the session root that sits inside `root`, if any.
///
/// Both sides go through `canonicalize` before the comparison: on Android the
/// same directory is reachable as `/data/data/…` and `/data/user/0/…`, and the two
/// spellings do not compare equal. That is not hypothetical — a pinned session
/// root and git's answer for `--show-toplevel` disagreed exactly this way on
/// device, and the exclusion silently did nothing.
///
/// Split from the process-wide lookup so the rule is testable: the tests run in
/// parallel and cannot set a process environment variable without racing.
fn sessions_relative_to(root: &Path, sessions: &Path) -> Option<PathBuf> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let sessions = std::fs::canonicalize(sessions).unwrap_or_else(|_| sessions.to_path_buf());
    let relative = sessions.strip_prefix(&root).ok()?;
    (!relative.as_os_str().is_empty()).then(|| relative.to_path_buf())
}

/// Keep the session log out of a repository it happens to live in.
///
/// `.git/info/exclude`, not `.gitignore`: it belongs to this clone only, so the
/// person's tree is never edited, and `git` itself honours it — an `add -A` from
/// the agent's `bash` tool skips the sessions too, which a status-side filter
/// could not achieve. Best effort: a repository we cannot write to is no reason
/// to fail a request.
async fn ensure_sessions_excluded(root: &Path, sessions: &Path) {
    let Some(relative) = sessions_relative_to(root, sessions) else {
        // Outside the repository: nothing to exclude. Say which roots were compared
        // at debug level — on a device this is the only way to see that the host's
        // pinned root and git's repository root differ (they can, through
        // `/data/user/0` vs `/data/data` symlinks).
        tracing::debug!(
            root = %root.display(),
            sessions = %sessions.display(),
            "session root is not inside this repository"
        );
        return;
    };
    let pattern = format!("/{}/", relative.to_string_lossy().replace('\\', "/"));
    let exclude = root.join(".git/info/exclude");
    let current = match tokio::fs::read_to_string(&exclude).await {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            // It has something in it that a rewrite would lose.
            tracing::debug!(%error, "cannot read .git/info/exclude for the session exclusion");
            return;
        }
    };
    if current.lines().any(|line| line.trim() == pattern) {
        return;
    }
    let mut next = current;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&pattern);
    next.push('\n');
    if let Some(parent) = exclude.parent() {
        if let Err(error) = tokio::fs::create_dir_all(parent).await {
            tracing::debug!(%error, "cannot create .git/info for the session exclusion");
            return;
        }
    }
    if let Err(error) = tokio::fs::write(&exclude, next).await {
        tracing::debug!(%error, "cannot write .git/info/exclude for the session exclusion");
    }
}

async fn status_at(root: &Path) -> Result<RepoStatus, String> {
    // The session log may live inside this repository — the Android host pins it
    // to `<workspace>/.sessions` so a hand-started daemon reads one history. It is
    // never the person's work: a repository created in that workspace saw every
    // session as an untracked file (verified on device, 2026-11-21).
    ensure_sessions_excluded(root, &sessions_root()).await;
    // One process for the whole panel: the `##` header carries branch, upstream
    // and ahead/behind; the records carry every path. `-z` keeps paths verbatim
    // (no quoting), so non-ASCII names need no decoding.
    let raw = git_answer(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--branch",
            "--untracked-files=all",
        ],
    )
    .await
    .map_err(|error| {
        t(Msg::WebGitStatusFailed {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let mut status = parse_status(&raw);
    status.repo = true;
    status.root = Some(root.to_string_lossy().to_string());
    let remotes = git_answer(root, &["remote", "-v"])
        .await
        .unwrap_or_default();
    status.remotes = parse_remotes(&remotes);
    Ok(status)
}

async fn diff_at(root: &Path, path: &str, kind: DiffKind) -> Result<DiffResult, String> {
    let relative = inside(path)
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .ok_or_else(|| {
            t(Msg::WebPathRelativeInsideRepository {
                path: &path.to_string(),
            })
            .into_owned()
        })?;
    let status = status_at(root).await?;
    let change = status
        .changes
        .iter()
        .find(|change| change.path == relative)
        .ok_or_else(|| DIFF_STATE_CHANGED.to_string())?;
    let matches_kind = match kind {
        DiffKind::Staged => change.staged,
        DiffKind::Worktree => change.unstaged && !change.untracked,
        DiffKind::Untracked => change.untracked,
        DiffKind::Conflict => change.conflicted,
    };
    if !matches_kind {
        return Err(DIFF_STATE_CHANGED.into());
    }

    let mut args = vec![
        "diff".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
        "--no-textconv".to_string(),
    ];
    match kind {
        DiffKind::Staged => args.push("--cached".to_string()),
        DiffKind::Conflict => args.push("--cc".to_string()),
        DiffKind::Worktree | DiffKind::Untracked => {}
    }
    if kind == DiffKind::Untracked {
        let target = root.join(&relative);
        let metadata = std::fs::symlink_metadata(&target).map_err(|error| {
            t(Msg::WebCannotInspectUntrackedFile {
                relative: &relative.to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        if !metadata.file_type().is_file() {
            return Err(t(Msg::WebUntrackedDiffRequiresRegularFileInside).into());
        }
        let canonical_root = std::fs::canonicalize(root).map_err(|error| {
            t(Msg::WebCannotResolveRepositoryRoot {
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        let canonical_target = std::fs::canonicalize(&target).map_err(|error| {
            t(Msg::WebCannotResolveUntrackedFile {
                relative: &relative.to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        if !canonical_target.starts_with(canonical_root) {
            return Err(t(Msg::WebUntrackedFileResolvesOutsideRepository).into());
        }
        args.push("--no-index".to_string());
        args.push("--".to_string());
        #[cfg(windows)]
        args.push("NUL".to_string());
        #[cfg(not(windows))]
        args.push("/dev/null".to_string());
        args.push(target.to_string_lossy().to_string());
    } else {
        args.push("--".to_string());
        args.push(relative.clone());
    }

    let output = run_git_bounded(root, &args).await?;
    let text = String::from_utf8_lossy(&output.stdout);
    let binary = output.stdout.contains(&0)
        || text.contains("Binary files ")
        || text.contains("GIT binary patch");
    if !output.truncated {
        let status = output.status.expect("completed diff has an exit status");
        let accepted = if kind == DiffKind::Untracked {
            matches!(status.code(), Some(0) | Some(1))
        } else {
            status.success()
        };
        if !accepted {
            let mut message = text.into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.trim().is_empty() {
                message.push_str(&stderr);
            }
            return Err(if message.trim().is_empty() {
                t(Msg::WebGitDiffExited {
                    status: &status.to_string(),
                })
                .into_owned()
            } else {
                trim_output(&message)
            });
        }
    }
    Ok(DiffResult {
        path: relative,
        kind,
        patch: if binary {
            String::new()
        } else {
            text.into_owned()
        },
        binary,
        truncated: output.truncated,
    })
}

async fn unstage_at(root: &Path, paths: &[String]) -> Result<String, String> {
    // `restore --staged` needs a HEAD to restore from; a repository with no
    // commits has to drop the entry from the index instead.
    let has_head = git_answer(root, &["rev-parse", "--verify", "-q", "HEAD"])
        .await
        .is_ok();
    let mut args: Vec<String> = if has_head {
        vec!["restore".into(), "--staged".into(), "--".into()]
    } else {
        vec![
            "rm".into(),
            "--cached".into(),
            "-r".into(),
            "-q".into(),
            "--ignore-unmatch".into(),
            "--".into(),
        ]
    };
    args.extend(paths.iter().cloned());
    change_git(root, &args, LOCAL_TIMEOUT).await
}

async fn commit_at(root: &Path, message: &str) -> Result<(String, String), String> {
    if status_at(root)
        .await?
        .changes
        .iter()
        .any(|change| change.conflicted)
    {
        return Err(CONFLICT_ERROR.into());
    }
    let output = change_git(root, &["commit", "-m", message], COMMIT_TIMEOUT).await?;
    let commit = git_answer(root, &["rev-parse", "HEAD"])
        .await
        .map(|head| head.trim().to_string())
        .unwrap_or_default();
    Ok((output, commit))
}

async fn push_at(
    root: &Path,
    remote: Option<&str>,
    branch: Option<&str>,
) -> Result<(String, String), String> {
    // A branch with no upstream would make a bare `git push` fail with git's
    // essage about push.default; set the upstream while pushing instead.
    let tracked = git_answer(
        root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .await
    .ok()
    .map(|text| text.trim().to_string())
    .filter(|text| !text.is_empty() && !text.contains("@{u}"));

    let mut args = vec!["push".to_string()];
    if tracked.is_none() {
        args.push("-u".to_string());
        let name = match clean_ref(remote) {
            Some(name) => name,
            None => first_remote(root)
                .await
                .unwrap_or_else(|| "origin".to_string()),
        };
        args.push(name);
        args.push("HEAD".to_string());
    } else {
        if let Some(remote) = clean_ref(remote) {
            args.push(remote);
        }
        if let Some(branch) = clean_ref(branch) {
            args.push(branch);
        }
    }
    let output = change_git(root, &args, NETWORK_TIMEOUT).await?;
    let upstream = git_answer(
        root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .await
    .ok()
    .map(|text| text.trim().to_string())
    .filter(|text| !text.contains("@{u}"))
    .unwrap_or_default();
    Ok((output, upstream))
}

async fn first_remote(root: &Path) -> Option<String> {
    let text = git_answer(root, &["remote"]).await.ok()?;
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

/// Run Git with the panel's fixed environment, keeping both streams separate.
async fn git_output<S: AsRef<std::ffi::OsStr>>(
    cwd: &Path,
    args: &[S],
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let mut command = Command::new("git");
    command
        .arg("-c")
        .arg(CREDENTIAL_HELPER)
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env("GIT_EDITOR", "true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // Paths are files' names, not patterns: `app/[id]/page.tsx`. Only for commands
    // that are given some: git hands this on to the hooks the others run.
    if args.iter().any(|arg| arg.as_ref() == "--") && args[0].as_ref() != "clone" {
        command.env("GIT_LITERAL_PATHSPECS", "1");
    }
    let child = command.spawn().map_err(|error| {
        t(Msg::WebFailedRunGit {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return Err(t(Msg::WebFailedRunGit {
                error: &error.to_string(),
            })
            .into_owned())
        }
        Err(_) => {
            let what = args
                .first()
                .map(|arg| arg.as_ref().to_string_lossy().to_string())
                .unwrap_or_default();
            return Err(t(Msg::WebGitTimedOutAfterS {
                what: &what.to_string(),
                seconds: &timeout.as_secs().to_string(),
            })
            .into_owned());
        }
    };
    Ok(output)
}

/// What a command prints for this code to read: its stdout alone. A warning beside
/// it on stderr would be read as part of the answer, as one more changed file.
async fn git_answer<S: AsRef<std::ffi::OsStr>>(cwd: &Path, args: &[S]) -> Result<String, String> {
    let output = git_output(cwd, args, LOCAL_TIMEOUT).await?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        shown(&output)
    }
}

/// Run a command whose output is for a person to read.
async fn run_git<S: AsRef<std::ffi::OsStr>>(
    cwd: &Path,
    args: &[S],
    timeout: Duration,
) -> Result<String, String> {
    shown(&git_output(cwd, args, timeout).await?)
}

/// Both streams together, as a person would see them.
fn shown(output: &std::process::Output) -> Result<String, String> {
    let mut combined = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&stderr);
    }
    if output.status.success() {
        Ok(combined)
    } else if combined.trim().is_empty() {
        Err(t(Msg::WebGitExited {
            status: &output.status.to_string(),
        })
        .into_owned())
    } else {
        Err(trim_output(&combined))
    }
}

/// Run a command that changes something. It ends by itself and not with the
/// request: a page that is closed or reloaded meanwhile would have it killed,
/// leaving `index.lock` and half a checkout behind.
async fn change_git<S: AsRef<std::ffi::OsStr>>(
    cwd: &Path,
    args: &[S],
    timeout: Duration,
) -> Result<String, String> {
    let cwd = cwd.to_path_buf();
    let args: Vec<std::ffi::OsString> = args.iter().map(|arg| arg.as_ref().to_owned()).collect();
    tokio::spawn(async move { run_git(&cwd, &args, timeout).await })
        .await
        .unwrap_or_else(|error| {
            Err(t(Msg::WebFailedRunGit {
                error: &error.to_string(),
            })
            .into_owned())
        })
}

struct BoundedGitOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    status: Option<std::process::ExitStatus>,
    truncated: bool,
}

/// Run one diff while draining both pipes and bounding retained output. Once
/// the cap is crossed the child is killed instead of being allowed to block on
/// a pipe that nobody reads. Ordinary command output continues through run_git.
async fn run_git_bounded(root: &Path, args: &[String]) -> Result<BoundedGitOutput, String> {
    let mut child = Command::new("git")
        .arg("-c")
        .arg(CREDENTIAL_HELPER)
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(root)
        // The path is a file's name, not a pattern: `app/[id]/page.tsx`.
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env("GIT_EDITOR", "true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            t(Msg::WebFailedRunGit {
                error: &error.to_string(),
            })
            .into_owned()
        })?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let execution = async {
        let mut result = BoundedGitOutput {
            stdout: Vec::new(),
            stderr: Vec::new(),
            status: None,
            truncated: false,
        };
        let mut stdout_open = true;
        let mut stderr_open = true;
        let mut seen = 0usize;
        let mut stdout_buffer = [0u8; 8192];
        let mut stderr_buffer = [0u8; 8192];
        loop {
            if result.status.is_some() && !stdout_open && !stderr_open {
                return Ok(result);
            }
            tokio::select! {
                status = child.wait(), if result.status.is_none() => {
                    result.status = Some(status.map_err(|error| t(Msg::WebFailedWaitGit { error: &error.to_string() }).into_owned())?);
                }
                read = stdout.read(&mut stdout_buffer), if stdout_open => {
                    let count = read.map_err(|error| t(Msg::WebFailedReadGitDiff { error: &error.to_string() }).into_owned())?;
                    if count == 0 {
                        stdout_open = false;
                        continue;
                    }
                    seen += count;
                    let remaining = MAX_DIFF_BYTES.saturating_sub(result.stdout.len() + result.stderr.len());
                    result.stdout.extend_from_slice(&stdout_buffer[..count.min(remaining)]);
                    if seen > MAX_DIFF_BYTES {
                        child.kill().await.map_err(|error| t(Msg::WebFailedStopOversizedGitDiff { error: &error.to_string() }).into_owned())?;
                        result.truncated = true;
                        return Ok(result);
                    }
                }
                read = stderr.read(&mut stderr_buffer), if stderr_open => {
                    let count = read.map_err(|error| t(Msg::WebFailedReadGitDiffError { error: &error.to_string() }).into_owned())?;
                    if count == 0 {
                        stderr_open = false;
                        continue;
                    }
                    seen += count;
                    let remaining = MAX_DIFF_BYTES.saturating_sub(result.stdout.len() + result.stderr.len());
                    result.stderr.extend_from_slice(&stderr_buffer[..count.min(remaining)]);
                    if seen > MAX_DIFF_BYTES {
                        child.kill().await.map_err(|error| t(Msg::WebFailedStopOversizedGitDiff { error: &error.to_string() }).into_owned())?;
                        result.truncated = true;
                        return Ok(result);
                    }
                }
            }
        }
    };
    match tokio::time::timeout(LOCAL_TIMEOUT, execution).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill().await;
            Err(t(Msg::WebGitDiffTimedOutAfterS {
                seconds: &LOCAL_TIMEOUT.as_secs().to_string(),
            })
            .into_owned())
        }
    }
}

/// Parse `git status --porcelain=v1 -z --branch` output.
///
/// The optional `##` header is the first record. Rename / copy entries carry
/// their source path as the NEXT record — that is how `-z` encodes it.
fn parse_status(raw: &str) -> RepoStatus {
    let mut status = RepoStatus {
        has_commits: true,
        ..Default::default()
    };
    let mut records: Vec<&str> = raw.split('\0').collect();
    while records.last() == Some(&"") {
        records.pop();
    }
    let mut index = 0;
    if let Some(first) = records.first() {
        if let Some(header) = first.strip_prefix("## ") {
            apply_branch_header(&mut status, header);
            index = 1;
        }
    }
    while index < records.len() {
        let record = records[index];
        index += 1;
        let bytes = record.as_bytes();
        if bytes.len() < 3 {
            continue;
        }
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        // Format is `XY<space><path>`; the path may start after exactly one space.
        let path = &record[3..];
        let mut orig_path = None;
        if x == 'R' || x == 'C' {
            if index < records.len() {
                orig_path = Some(records[index].to_string());
                index += 1;
            }
        }
        let untracked = x == '?' && y == '?';
        let conflicted = matches!(
            (x, y),
            ('D', 'D')
                | ('A', 'U')
                | ('U', 'D')
                | ('U', 'A')
                | ('D', 'U')
                | ('A', 'A')
                | ('U', 'U')
        );
        status.changes.push(GitChange {
            path: path.to_string(),
            status: format!("{x}{y}"),
            staged: !untracked && !conflicted && x != ' ' && x != '!',
            unstaged: untracked || (!conflicted && y != ' ' && y != '!'),
            conflicted,
            untracked,
            orig_path,
        });
    }
    status
}

fn apply_branch_header(status: &mut RepoStatus, header: &str) {
    // A repository with no commits prints `## No commits yet on main`, and with
    // a configured (but absent) upstream it still appends the tracking group:
    // `## No commits yet on main...origin/main [gone]`. Strip the phrase but
    // keep parsing — otherwise the whole "branch...upstream [gone]" tail would
    // become the branch name.
    let body = if let Some(rest) = header.strip_prefix("No commits yet on ") {
        status.has_commits = false;
        rest
    } else if let Some(rest) = header.strip_prefix("Initial commit on ") {
        status.has_commits = false;
        rest
    } else {
        header
    };
    let mut head = body;
    let mut tracking = "";
    // Tracking info is a trailing `[...]` group (`[ahead 1]`, `[gone]`, …).
    // Split on the LAST '[' rather than " [" so a branch name containing a
    // bracket cannot swallow the group.
    if head.ends_with(']') {
        if let Some(position) = head.rfind('[') {
            let (before, after) = head.split_at(position);
            head = before.trim_end();
            tracking = after.trim_matches(['[', ']']);
        }
    }
    if head.starts_with("HEAD (no branch)") {
        status.branch.clear();
    } else if let Some((branch, upstream)) = head.split_once("...") {
        status.branch = branch.to_string();
        status.upstream = upstream.to_string();
    } else {
        status.branch = head.to_string();
    }
    // `gone` means the configured upstream branch no longer exists (e.g. a
    // fresh clone of an empty remote). Reporting it as a real upstream would
    // make the panel offer a pull that cannot work.
    if tracking.split(',').any(|part| part.trim() == "gone") {
        status.upstream.clear();
    }
    for part in tracking.split(',') {
        let part = part.trim();
        if let Some(count) = part.strip_prefix("ahead ") {
            status.ahead = count.trim().parse().unwrap_or(0);
        } else if let Some(count) = part.strip_prefix("behind ") {
            status.behind = count.trim().parse().unwrap_or(0);
        }
    }
}

fn parse_remotes(raw: &str) -> Vec<GitRemote> {
    let mut remotes: Vec<GitRemote> = Vec::new();
    for line in raw.lines() {
        let mut fields = line.split_whitespace();
        let (Some(name), Some(url)) = (fields.next(), fields.next()) else {
            continue;
        };
        if fields.next() != Some("(fetch)") {
            continue;
        }
        if remotes.iter().any(|remote| remote.name == name) {
            continue;
        }
        remotes.push(GitRemote {
            name: name.to_string(),
            url: redact_url(url),
        });
    }
    remotes
}

/// Validate the caller's path list: repository-relative, no absolute paths, no
/// Windows drive letters, no `..`. Anything else is refused rather than handed
/// to git, which would happily operate outside the repository.
fn validated_paths(paths: &[String]) -> Result<Vec<String>, String> {
    if paths.is_empty() {
        return Err(t(Msg::WebNoPathsGiven).into_owned());
    }
    paths
        .iter()
        .map(|raw| {
            inside(raw)
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .ok_or_else(|| {
                    t(Msg::WebPathRelativeInsideRepository2 {
                        raw: &raw.to_string(),
                    })
                    .into_owned()
                })
        })
        .collect()
}

/// A relative path that is safe as an argument of its own.
fn safe_relative(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.starts_with('-') {
        return None;
    }
    inside(trimmed)
}

/// A path inside the repository, exactly as it is named; git gets it after `--`.
fn inside(raw: &str) -> Option<PathBuf> {
    if raw.trim().is_empty() || raw.as_bytes().get(1) == Some(&b':') {
        return None;
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Derive a clone destination from the URL's last segment (`…/repo.git` →
/// `repo`). Returns `None` for a URL with no usable segment.
fn dir_from_url(url: &str) -> Option<PathBuf> {
    let trimmed = url.trim().trim_end_matches('/');
    let last = trimmed.rsplit(['/', ':']).next()?;
    let last = last.strip_suffix(".git").unwrap_or(last);
    safe_relative(last)
}

/// A remote / branch name that is only a name: no whitespace, no leading `-`,
/// no `..`, no path separators beyond the usual `origin/main` form.
fn clean_ref(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    if value.is_empty() || value.starts_with('-') || value.contains("..") {
        return None;
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(value.to_string())
}

/// Remove URL userinfo (`https://user:token@host/…` → `https://host/…`).
fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let (authority, tail) = match rest.find('/') {
        Some(position) => rest.split_at(position),
        None => (rest, ""),
    };
    let authority = match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    };
    format!("{scheme}://{authority}{tail}")
}

/// Redact every URL userinfo in a chunk of command output, then keep only the
/// tail within [`MAX_OUTPUT_CHARS`]. Command output is the one place a remote
/// URL with an embedded token could otherwise reach the browser.
fn trim_output(text: &str) -> String {
    let redacted = redact_output(text);
    let trimmed = redacted.trim_end();
    let total = trimmed.chars().count();
    if total <= MAX_OUTPUT_CHARS {
        return trimmed.to_string();
    }
    let tail: String = trimmed.chars().skip(total - MAX_OUTPUT_CHARS).collect();
    format!("…{tail}")
}

/// Redact `scheme://userinfo@host` occurrences while preserving whitespace and
/// line structure, so a multi-line git message stays readable.
fn redact_output(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let split = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if split == 0 {
            // `rest` starts with whitespace: copy that run verbatim and move on.
            // Without this the loop would never advance (split stays 0).
            let whitespace_len = rest
                .char_indices()
                .find(|(_, ch)| !ch.is_whitespace())
                .map(|(index, _)| index)
                .unwrap_or(rest.len());
            out.push_str(&rest[..whitespace_len]);
            rest = &rest[whitespace_len..];
            continue;
        }
        let (word, tail) = rest.split_at(split);
        if word.contains("://") {
            out.push_str(&redact_url(word));
        } else {
            out.push_str(word);
        }
        rest = tail;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn porcelain(records: &[&str]) -> String {
        records.join("\0")
    }

    #[test]
    fn branch_upstream_and_counts_come_from_the_header() {
        let status = parse_status(&porcelain(&[
            "## main...origin/main [ahead 2, behind 1]",
            " M src/lib.rs",
            "M  src/main.rs",
            "?? notes.txt",
        ]));
        assert_eq!(status.branch, "main");
        assert_eq!(status.upstream, "origin/main");
        assert_eq!(status.ahead, 2);
        assert_eq!(status.behind, 1);
        assert!(status.has_commits);
        assert_eq!(status.changes.len(), 3);

        let staged = &status.changes[1];
        assert_eq!(staged.path, "src/main.rs");
        assert_eq!(staged.status, "M ");
        assert!(staged.staged);
        assert!(!staged.untracked);

        let unstaged = &status.changes[0];
        assert_eq!(unstaged.path, "src/lib.rs");
        assert!(!unstaged.staged);

        let untracked = &status.changes[2];
        assert!(untracked.untracked);
        assert!(!untracked.staged);
        assert_eq!(untracked.status, "??");
    }

    #[test]
    fn mixed_changes_and_conflicts_keep_their_distinct_areas() {
        let status = parse_status(&porcelain(&[
            "## main",
            "MM both.txt",
            "DD conflict-dd.txt",
            "AU conflict-au.txt",
            "UD conflict-ud.txt",
            "UA conflict-ua.txt",
            "DU conflict-du.txt",
            "AA conflict-aa.txt",
            "UU conflict-uu.txt",
            " M worktree.txt",
        ]));
        let both = &status.changes[0];
        assert!(both.staged);
        assert!(both.unstaged);
        assert!(!both.conflicted);

        for conflict in &status.changes[1..8] {
            assert!(conflict.conflicted, "{}", conflict.status);
            assert!(!conflict.staged);
            assert!(!conflict.unstaged);
        }
        let worktree = &status.changes[8];
        assert!(!worktree.staged);
        assert!(worktree.unstaged);
    }

    #[test]
    fn a_rename_keeps_its_source_path() {
        let status = parse_status(&porcelain(&[
            "## main",
            "R  new/name.rs",
            "old/name.rs",
            " M untouched.rs",
        ]));
        assert_eq!(status.changes.len(), 2);
        let renamed = &status.changes[0];
        assert_eq!(renamed.path, "new/name.rs");
        assert_eq!(renamed.orig_path.as_deref(), Some("old/name.rs"));
        assert!(renamed.staged);
        assert_eq!(status.changes[1].path, "untouched.rs");
    }

    #[test]
    fn a_repository_without_commits_has_no_branch_history() {
        let status = parse_status(&porcelain(&["## No commits yet on main", "A  first.txt"]));
        assert_eq!(status.branch, "main");
        assert!(!status.has_commits);
        assert!(status.upstream.is_empty());
        assert_eq!(status.changes.len(), 1);
    }

    #[test]
    fn a_detached_head_has_no_branch_name() {
        let status = parse_status(&porcelain(&["## HEAD (no branch)"]));
        assert!(status.branch.is_empty());
        assert!(status.changes.is_empty());
    }

    #[test]
    fn a_gone_upstream_is_not_a_branch_name() {
        // Cloning an empty bare repository leaves the configured upstream
        // pointing at a branch that does not exist yet; git marks it `gone`.
        let status = parse_status(&porcelain(&["## main...origin/main [gone]"]));
        assert_eq!(status.branch, "main");
        assert!(status.upstream.is_empty(), "gone upstream: {status:?}");
        assert_eq!((status.ahead, status.behind), (0, 0));
    }

    #[test]
    fn an_unborn_branch_keeps_its_name_and_drops_the_gone_upstream() {
        // The real header of a fresh clone of an empty repository is
        // `## No commits yet on main...origin/main [gone]` — the phrase, the
        // branch, the upstream and the tracking group all in one line.
        let status = parse_status(&porcelain(&[
            "## No commits yet on main...origin/main [gone]",
            "?? first.txt",
        ]));
        assert_eq!(status.branch, "main");
        assert!(status.upstream.is_empty(), "gone upstream: {status:?}");
        assert!(!status.has_commits);
        assert_eq!(status.changes.len(), 1);
    }

    #[test]
    fn a_local_branch_without_tracking_has_no_upstream() {
        let status = parse_status(&porcelain(&["## feature/work"]));
        assert_eq!(status.branch, "feature/work");
        assert!(status.upstream.is_empty());
        assert_eq!((status.ahead, status.behind), (0, 0));
    }

    #[test]
    fn remotes_are_listed_once_with_their_userinfo_removed() {
        let remotes = parse_remotes(
            "origin\thttps://alice:tok_secret@atomgit.com/team/repo.git (fetch)\n\
             origin\thttps://alice:tok_secret@atomgit.com/team/repo.git (push)\n\
             mirror\thttps://git.example.com/mirror.git (fetch)\n",
        );
        assert_eq!(remotes.len(), 2);
        assert_eq!(remotes[0].name, "origin");
        assert_eq!(remotes[0].url, "https://atomgit.com/team/repo.git");
        assert_eq!(remotes[1].url, "https://git.example.com/mirror.git");
    }

    #[test]
    fn paths_outside_the_repository_are_refused() {
        for refused in [
            "/etc/passwd",
            "../outside.txt",
            "a/../../b",
            "C:/Windows/system32",
            "C:\\Windows",
            "",
            "--upload-pack=evil",
        ] {
            assert!(safe_relative(refused).is_none(), "must refuse {refused:?}");
        }
        assert_eq!(
            safe_relative("src/lib.rs"),
            Some(PathBuf::from("src").join("lib.rs"))
        );
        assert_eq!(safe_relative("./a.txt"), Some(PathBuf::from("a.txt")));
    }

    #[test]
    fn the_path_list_is_required_and_validated() {
        assert!(validated_paths(&[]).is_err());
        assert!(validated_paths(&["ok.txt".to_string()]).is_ok());
        assert!(validated_paths(&["../escape".to_string()]).is_err());
    }

    #[test]
    fn clone_destinations_derive_from_the_url_tail() {
        assert_eq!(
            dir_from_url("https://atomgit.com/team/repo.git"),
            Some(PathBuf::from("repo"))
        );
        assert_eq!(
            dir_from_url("https://atomgit.com/team/repo/"),
            Some(PathBuf::from("repo"))
        );
        assert_eq!(
            dir_from_url("git@host:team/repo.git"),
            Some(PathBuf::from("repo"))
        );
        assert!(dir_from_url("https://atomgit.com/team/..").is_none());
    }

    #[test]
    fn output_keeps_only_the_tail() {
        let long = "x".repeat(MAX_OUTPUT_CHARS + 500);
        let trimmed = trim_output(&long);
        assert_eq!(trimmed.chars().count(), MAX_OUTPUT_CHARS + 1);
        assert!(trimmed.starts_with('…'));
        assert_eq!(trim_output("short"), "short");
    }

    #[test]
    fn output_never_carries_a_url_token() {
        let text =
            "fatal: could not read from https://alice:tok_secret@atomgit.com/team/repo.git\n\
                    then a plain line";
        let redacted = trim_output(text);
        assert!(!redacted.contains("tok_secret"), "{redacted}");
        assert!(redacted.contains("https://atomgit.com/team/repo.git"));
        assert!(redacted.contains("then a plain line"));
    }

    /// The whole path as the daemon runs it: the host pins the session root in
    /// `$ATOMCODE_SESSIONS_DIR`, and `status_at` must pick it up from there.
    ///
    /// nextest gives every test its own process, so setting the variable here
    /// cannot race another test.
    #[tokio::test]
    async fn status_uses_the_pinned_session_root_from_the_environment() {
        let Some((_guard, root)) = temp_repo().await else {
            return;
        };
        let sessions = root.join(".sessions");
        std::fs::create_dir_all(sessions.join("bucket")).expect("mkdir");
        std::fs::write(sessions.join("bucket/one.events"), b"{}").expect("write");
        std::fs::write(root.join("a.txt"), b"hello").expect("write");
        std::env::set_var("ATOMCODE_SESSIONS_DIR", &sessions);

        let status = status_at(&root).await.expect("status");
        std::env::remove_var("ATOMCODE_SESSIONS_DIR");

        assert!(
            !status
                .changes
                .iter()
                .any(|c| c.path.starts_with(".sessions/")),
            "the pinned session root must be excluded: {:?}",
            status.changes
        );
    }

    /// What git warns of beside the status is not a file in it. A directory it may
    /// not read does the same; a linked `.gitignore` does it for root as well.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_warning_of_git_is_not_a_changed_file() {
        let Some((_dir, root)) = temp_repo().await else {
            return;
        };
        std::fs::write(root.join("-a.txt"), "a\n").expect("write");
        std::fs::write(root.join("b1.txt"), "b\n").expect("write");
        std::fs::write(root.join("b[1].txt"), "b\n").expect("write");
        std::os::unix::fs::symlink("b1.txt", root.join(".gitignore")).expect("link");

        let status = status_at(&root).await.expect("status");
        let mut paths: Vec<_> = status.changes.iter().map(|c| c.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["-a.txt", ".gitignore", "b1.txt", "b[1].txt"]);

        // Each is staged by its name: neither an option nor a pattern.
        let named = validated_paths(&["-a.txt".into(), "b[1].txt".into()]).expect("paths");
        let mut args = vec!["add".to_string(), "--".to_string()];
        args.extend(named);
        change_git(&root, &args, LOCAL_TIMEOUT)
            .await
            .expect("staged");
        let status = status_at(&root).await.expect("status");
        let staged: Vec<_> = status
            .changes
            .iter()
            .filter(|c| c.staged)
            .map(|c| c.path.as_str())
            .collect();
        assert_eq!(staged, ["-a.txt", "b[1].txt"]);
    }

    /// The helper reads what the panel's own login wrote, and writes nothing: a login
    /// that worked may come out of the person's keychain.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_credential_helper_answers_but_stores_nothing() {
        use tokio::io::AsyncWriteExt;
        if !git_available().await {
            return;
        }
        let home = tempfile::tempdir().expect("tempdir");
        let file = home.path().join(".git-credentials");
        std::fs::write(&file, "https://alice:first@example.test\n").expect("write");
        let ask = |action: &'static str, input: &'static str| {
            let home = home.path().to_path_buf();
            async move {
                let mut child = Command::new("git")
                    .args(["-c", CREDENTIAL_HELPER, "credential", action])
                    .current_dir(&home)
                    .env("HOME", &home)
                    .env("XDG_CONFIG_HOME", home.join("none"))
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .expect("git");
                let mut stdin = child.stdin.take().expect("stdin");
                stdin.write_all(input.as_bytes()).await.expect("write");
                drop(stdin);
                let output = child.wait_with_output().await.expect("git ran");
                String::from_utf8_lossy(&output.stdout).into_owned()
            }
        };
        let filled = ask("fill", "protocol=https\nhost=example.test\n\n").await;
        assert!(filled.contains("password=first"), "{filled}");
        ask(
            "approve",
            "protocol=https\nhost=other.test\nusername=bob\npassword=secret\n\n",
        )
        .await;
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "https://alice:first@example.test\n"
        );
    }

    async fn temp_repo() -> Option<(tempfile::TempDir, PathBuf)> {
        if !git_available().await {
            return None;
        }
        let dir = tempfile::tempdir().ok()?;
        let root = dir.path().to_path_buf();
        run_git(&root, &["init", "-q"], LOCAL_TIMEOUT).await.ok()?;
        run_git(
            &root,
            &["config", "user.email", "t@example.com"],
            LOCAL_TIMEOUT,
        )
        .await
        .ok()?;
        run_git(&root, &["config", "user.name", "Test"], LOCAL_TIMEOUT)
            .await
            .ok()?;
        Some((dir, root))
    }

    /// Android reaches the app's tree as both `/data/data/…` and `/data/user/0/…`.
    /// A pinned session root and git's `--show-toplevel` disagreed exactly this
    /// way on device and the exclusion silently did nothing, so the comparison has
    /// to survive two spellings of one directory.
    #[test]
    fn an_aliased_directory_still_matches_its_session_root() {
        let Some(dir) = tempfile::tempdir().ok() else {
            return;
        };
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join(".sessions")).expect("mkdir");
        let link = dir.path().join("alias");
        if !alias_dir(&root, &link) {
            // No privilege to make an alias here (a non-admin Windows without
            // developer mode). The rule itself is std behaviour; skip rather than
            // fail on the machine, not on the code.
            return;
        }
        assert_eq!(
            sessions_relative_to(&link, &root.join(".sessions")),
            Some(PathBuf::from(".sessions")),
            "the two names must resolve to the same directory"
        );
    }

    #[cfg(unix)]
    fn alias_dir(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn alias_dir(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }

    #[test]
    fn only_a_session_root_inside_the_repository_is_excluded() {
        let root = Path::new("/work");
        assert_eq!(
            sessions_relative_to(root, Path::new("/work/.sessions")),
            Some(PathBuf::from(".sessions"))
        );
        assert_eq!(
            sessions_relative_to(root, Path::new("/work/sub/.sessions")),
            Some(PathBuf::from("sub/.sessions"))
        );
        assert_eq!(
            sessions_relative_to(root, Path::new("/elsewhere/.sessions")),
            None
        );
        assert_eq!(sessions_relative_to(root, root), None);
    }

    /// The device state on 2026-11-21: a repository created in the project
    /// directory reported every session file as an untracked change.
    #[tokio::test]
    async fn the_session_log_inside_a_repository_is_excluded() {
        let Some((_guard, root)) = temp_repo().await else {
            return;
        };
        let sessions = root.join(".sessions");
        std::fs::create_dir_all(sessions.join("c3ab6296c1b711d0")).expect("mkdir");
        std::fs::write(sessions.join("c3ab6296c1b711d0/one.events"), b"{}").expect("write");
        std::fs::write(root.join("a.txt"), b"hello").expect("write");

        let before = status_at(&root).await.expect("status");
        assert!(
            before
                .changes
                .iter()
                .any(|c| c.path.starts_with(".sessions/")),
            "the fixture must show the pollution first: {:?}",
            before.changes
        );

        ensure_sessions_excluded(&root, &sessions).await;
        let after = status_at(&root).await.expect("status");
        assert!(
            !after
                .changes
                .iter()
                .any(|c| c.path.starts_with(".sessions/")),
            "the session log must not appear as a change: {:?}",
            after.changes
        );
        assert!(
            after.changes.iter().any(|c| c.path == "a.txt"),
            "the person's own file must still be reported: {:?}",
            after.changes
        );

        // Idempotent: a second status must not append a second entry.
        ensure_sessions_excluded(&root, &sessions).await;
        let exclude = std::fs::read_to_string(root.join(".git/info/exclude")).expect("exclude");
        assert_eq!(exclude.matches("/.sessions/").count(), 1, "{exclude}");
    }

    #[tokio::test]
    async fn a_repository_round_trips_through_stage_commit_and_status() {
        let Some((_guard, root)) = temp_repo().await else {
            return;
        };
        std::fs::write(root.join("a.txt"), b"hello").expect("write");

        let untracked = status_at(&root).await.expect("status");
        assert_eq!(untracked.changes.len(), 1);
        assert!(untracked.changes[0].untracked);
        assert!(!untracked.has_commits);

        // No HEAD yet: unstaging has to fall back to `rm --cached`.
        let paths = vec!["a.txt".to_string()];
        run_git(&root, &["add", "--", "a.txt"], LOCAL_TIMEOUT)
            .await
            .expect("add");
        let staged = status_at(&root).await.expect("status");
        assert!(staged.changes[0].staged);
        unstage_at(&root, &paths).await.expect("unstage");
        let unstaged = status_at(&root).await.expect("status");
        assert!(unstaged.changes[0].untracked);
        assert!(!unstaged.changes[0].staged);

        run_git(&root, &["add", "--", "a.txt"], LOCAL_TIMEOUT)
            .await
            .expect("add");
        let (output, commit) = commit_at(&root, "first").await.expect("commit");
        assert!(output.contains("first"), "{output}");
        assert_eq!(commit.len(), 40, "{commit}");

        let committed = status_at(&root).await.expect("status");
        assert!(committed.has_commits);
        assert!(committed.changes.is_empty());
        assert!(!committed.branch.is_empty());
    }

    #[tokio::test]
    async fn a_commit_refuses_unresolved_conflicts() {
        let Some((_guard, root)) = temp_repo().await else {
            return;
        };
        std::fs::write(root.join("a.txt"), b"base").expect("write base");
        run_git(&root, &["add", "--", "a.txt"], LOCAL_TIMEOUT)
            .await
            .expect("add base");
        commit_at(&root, "base").await.expect("base commit");

        run_git(&root, &["checkout", "-q", "-b", "side"], LOCAL_TIMEOUT)
            .await
            .expect("side branch");
        std::fs::write(root.join("a.txt"), b"side").expect("write side");
        run_git(&root, &["add", "--", "a.txt"], LOCAL_TIMEOUT)
            .await
            .expect("add side");
        commit_at(&root, "side").await.expect("side commit");
        run_git(&root, &["checkout", "-q", "-"], LOCAL_TIMEOUT)
            .await
            .expect("return to first branch");
        std::fs::write(root.join("a.txt"), b"main").expect("write main");
        run_git(&root, &["add", "--", "a.txt"], LOCAL_TIMEOUT)
            .await
            .expect("add main");
        commit_at(&root, "main").await.expect("main commit");
        run_git(&root, &["merge", "side"], LOCAL_TIMEOUT)
            .await
            .expect_err("merge must conflict");

        let status = status_at(&root).await.expect("conflicted status");
        assert!(status.changes.iter().any(|change| change.conflicted));
        let error = commit_at(&root, "must not commit")
            .await
            .expect_err("conflict guard");
        assert_eq!(error, CONFLICT_ERROR);
        let diff = diff_at(&root, "a.txt", DiffKind::Conflict)
            .await
            .expect("conflict diff");
        assert!(diff.patch.contains("<<<<<<<"), "{}", diff.patch);
    }

    #[tokio::test]
    async fn diffs_cover_worktree_staged_and_untracked_files() {
        let Some((_guard, root)) = temp_repo().await else {
            return;
        };
        std::fs::write(root.join("a.txt"), b"one\n").expect("write base");
        run_git(&root, &["add", "--", "a.txt"], LOCAL_TIMEOUT)
            .await
            .expect("add base");
        commit_at(&root, "base").await.expect("base commit");

        std::fs::write(root.join("a.txt"), b"two\n").expect("write worktree");
        let worktree = diff_at(&root, "a.txt", DiffKind::Worktree)
            .await
            .expect("worktree diff");
        assert!(worktree.patch.contains("-one"));
        assert!(worktree.patch.contains("+two"));

        run_git(&root, &["add", "--", "a.txt"], LOCAL_TIMEOUT)
            .await
            .expect("stage edit");
        let staged = diff_at(&root, "a.txt", DiffKind::Staged)
            .await
            .expect("staged diff");
        assert!(staged.patch.contains("+two"));

        std::fs::write(root.join("new.txt"), b"new\n").expect("write untracked");
        let untracked = diff_at(&root, "new.txt", DiffKind::Untracked)
            .await
            .expect("untracked diff");
        assert!(untracked.patch.contains("+new"));
        assert!(diff_at(&root, "../outside", DiffKind::Worktree)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn an_untracked_binary_diff_is_not_decoded_as_text() {
        let Some((_guard, root)) = temp_repo().await else {
            return;
        };
        std::fs::write(root.join("binary.dat"), [0, 1, 2, 3]).expect("write binary");
        let diff = diff_at(&root, "binary.dat", DiffKind::Untracked)
            .await
            .expect("binary diff");
        assert!(diff.binary);
        assert!(diff.patch.is_empty());
    }

    #[tokio::test]
    async fn a_large_diff_is_truncated_without_unbounded_output() {
        let Some((_guard, root)) = temp_repo().await else {
            return;
        };
        std::fs::write(root.join("large.txt"), vec![b'x'; MAX_DIFF_BYTES + 4096])
            .expect("write large file");
        let diff = diff_at(&root, "large.txt", DiffKind::Untracked)
            .await
            .expect("large diff");
        assert!(diff.truncated);
        assert!(diff.patch.len() <= MAX_DIFF_BYTES);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_untracked_symlink_cannot_read_outside_the_repository() {
        let Some((_guard, root)) = temp_repo().await else {
            return;
        };
        let outside = tempfile::tempdir().expect("outside directory");
        std::fs::write(outside.path().join("secret.txt"), b"secret").expect("write secret");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            root.join("linked-secret.txt"),
        )
        .expect("symlink");
        let error = diff_at(&root, "linked-secret.txt", DiffKind::Untracked)
            .await
            .expect_err("symlink must be refused");
        assert!(error.contains("regular file"), "{error}");
    }

    #[tokio::test]
    async fn unstaging_a_committed_file_restores_it_to_the_working_tree() {
        let Some((_guard, root)) = temp_repo().await else {
            return;
        };
        std::fs::write(root.join("b.txt"), b"one").expect("write");
        run_git(&root, &["add", "--", "b.txt"], LOCAL_TIMEOUT)
            .await
            .expect("add");
        commit_at(&root, "first").await.expect("commit");

        std::fs::write(root.join("b.txt"), b"two").expect("write");
        run_git(&root, &["add", "--", "b.txt"], LOCAL_TIMEOUT)
            .await
            .expect("add");
        unstage_at(&root, &["b.txt".to_string()])
            .await
            .expect("unstage");
        let status = status_at(&root).await.expect("status");
        assert_eq!(status.changes.len(), 1);
        assert!(!status.changes[0].staged, "change must be unstaged again");
    }
}
