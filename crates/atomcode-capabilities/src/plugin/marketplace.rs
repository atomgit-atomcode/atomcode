use anyhow::{anyhow, bail, Context, Result};
use atomcode_i18n::product::{t as pt, Msg as PMsg};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use super::manifest::{load_marketplace_manifest, MarketplaceManifest, PluginSource};
use super::paths;
use super::state::{load_marketplaces_file, save_marketplaces_file, MarketplaceEntry};
use super::url::{infer_marketplace_name_from_url, on_the_platform, resolve_marketplace_url};
use crate::ProductDirs;
use atomcode_config::i18n::{t, Msg};

/// Locate the `git` executable on the system.
///
/// Tries the default PATH resolution first, then falls back to a set of
/// well-known installation paths that may not appear in the PATH of a
/// GUI-launched process (macOS apps launched from Dock/Launchpad do not
/// inherit the user's shell profile, so Homebrew/Xcode git is often
/// invisible to them).
///
/// Returns the resolved path on success, or an error with a friendly
/// message explaining that git is required.
///
/// Probed at most ONCE per process, then cached; `ATOMCODE_GIT_PATH` overrides
/// it (see [`resolve_git`]). Without the cache every git operation paid its own
/// probe first: measured 2026-10-14, a launch with 7 marketplaces made 24 `git`
/// spawns, 11 of them nothing but `git --version` probes.
pub fn find_git() -> Result<PathBuf> {
    static CACHED: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    resolve_git(
        std::env::var("ATOMCODE_GIT_PATH").ok().as_deref(),
        &CACHED,
        probe_git,
    )
}

/// How git is resolved: the `ATOMCODE_GIT_PATH` hook when it names a real file,
/// otherwise `probe` — run at most once per `cell`, and BOTH its answer and its
/// error are reused for the life of the process. So a machine that gains git
/// while AtomCode runs still needs the restart the error message asks for.
///
/// The hook arrives as an argument instead of being read here, so a test can
/// drive both branches without mutating process-global state.
fn resolve_git(
    hook: Option<&str>,
    cell: &OnceLock<Result<PathBuf, String>>,
    probe: impl FnOnce() -> Result<PathBuf>,
) -> Result<PathBuf> {
    // The hook is also how QA simulates "no git" without uninstalling it — the
    // path has to be absent to reach the "git not found" error, `/dev/null` exists:
    //   ATOMCODE_GIT_PATH=/nonexistent/git atomcode
    if let Some(custom) = hook {
        let p = PathBuf::from(custom);
        if p.exists() {
            return Ok(p);
        }
        bail!("{}", pt(PMsg::CapGitNotFound));
    }

    cell.get_or_init(|| probe().map_err(|e| format!("{e:#}")))
        .clone()
        .map_err(anyhow::Error::msg)
}

/// The uncached probe behind [`find_git`].
fn probe_git() -> Result<PathBuf> {
    // 1. Default PATH resolution — works on most Linux systems and in
    //    terminal-launched sessions where git is already on PATH.
    if let Ok(path) = which_git("git") {
        return Ok(path);
    }

    // 2. Fallback: probe common installation directories that are
    //    frequently missing from the PATH of GUI-launched processes.
    //
    //    MUST verify the candidate actually RUNS, not merely that the file
    //    exists: on macOS WITHOUT the Xcode Command Line Tools installed,
    //    `/usr/bin/git` is present as a `xcode-select` STUB that fails on
    //    every invocation ("No developer tools were found, requesting
    //    install"). An `exists()`-only check treated that stub as a working
    //    git, so the early GitNotFound guard was skipped and the later
    //    `git clone` dumped a red, crash-looking error on fresh installs.
    //    Probing `--version` rejects the stub → callers fall through to the
    //    friendly "install git (`xcode-select --install`)" hint.
    let candidates: &[&str] = &[
        "/usr/bin/git",          // macOS system (Xcode CLI tools)
        "/usr/local/bin/git",    // macOS Intel Homebrew
        "/opt/homebrew/bin/git", // macOS Apple Silicon Homebrew
        "/opt/local/bin/git",    // MacPorts
        "/snap/bin/git",         // Ubuntu snap
        "/app/bin/git",          // NixOS / some containers
    ];
    for candidate in candidates {
        let p = PathBuf::from(candidate);
        if p.exists() && git_runs(&p) {
            return Ok(p);
        }
    }

    bail!("{}", pt(PMsg::CapGitNotFound))
}

/// Simple `which`-like resolution for an executable name.
fn which_git(name: &str) -> Result<PathBuf> {
    let out = Command::new(name)
        .arg("--version")
        .output()
        .context(t(Msg::CapSpawnGit))?;
    if !out.status.success() {
        bail!(t(Msg::CapVersionExitedError {
            name: &name.to_string()
        }));
    }
    // The command ran, so the executable is reachable.  On Unix we can
    // ask `which` for the absolute path; on failure we fall back to the
    // bare name (which still works for Command::new).
    #[cfg(unix)]
    {
        let which_out = Command::new("which").arg(name).output().ok();
        if let Some(w) = which_out {
            if w.status.success() {
                let path = String::from_utf8_lossy(&w.stdout).trim().to_string();
                if !path.is_empty() {
                    return Ok(PathBuf::from(path));
                }
            }
        }
    }
    Ok(PathBuf::from(name))
}

/// Does the git binary at `path` actually run? Runs `<path> --version` and
/// checks it exits successfully. Distinguishes a working git from a present-
/// but-nonfunctional stub (notably macOS's `/usr/bin/git` xcode-select shim
/// before the Command Line Tools are installed, which exists on disk but exits
/// non-zero on every invocation). Any spawn/exec error counts as "does not run".
fn git_runs(path: &Path) -> bool {
    Command::new(path)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Sanitize a name into a path-safe segment (CC convention).
pub fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct MarketplaceInfo {
    pub name: String,
    pub source: String,
    pub git_commit: String,
    pub plugins: Vec<String>,
}

/// The marketplace, or its directory, is already here. For a caller that only
/// needs it present; the text is for a person and in their language.
#[derive(Debug)]
pub(super) struct MarketplaceExists(String);

impl std::fmt::Display for MarketplaceExists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MarketplaceExists {}

/// Nothing was added: GitHub shows no `given`, and the platform has a repository
/// of that name at `url`. Whose it is only the person can say, so a front end asks
/// before adding it.
#[derive(Debug)]
pub struct FoundOnPlatform {
    pub given: String,
    pub url: String,
}

impl std::fmt::Display for FoundOnPlatform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&t(Msg::CapMarketplaceFoundOnPlatform {
            given: &self.given,
            url: &self.url,
        }))
    }
}

impl std::error::Error for FoundOnPlatform {}

/// The host shows no such repository: there is none, or this person may not see
/// it. Hosts answer both alike, so the two cannot be told apart.
#[derive(Debug)]
struct RepositoryHidden(String);

impl std::fmt::Display for RepositoryHidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RepositoryHidden {}

/// What to say when GitHub did not give `given`. The platform is asked only when
/// GitHub answered and shows no such repository: when GitHub could not be reached,
/// the same words must not lead to another repository on another network.
fn not_from_github(given: &str, error: anyhow::Error, user_dir: &Path) -> anyhow::Error {
    let Some((host, url)) = on_the_platform(given) else {
        return error;
    };
    if !error.is::<RepositoryHidden>() {
        return anyhow!(t(Msg::CapMarketplaceLookedUpOnGithub {
            error: &format!("{error:#}"),
            given,
            host,
        }));
    }
    let there = git_ls_remote_head(&url, None).is_ok()
        || auth_retry_args(&url, user_dir)
            .is_some_and(|auth| git_ls_remote_head(&url, Some(&auth)).is_ok());
    if there {
        return anyhow!(FoundOnPlatform {
            given: given.to_string(),
            url,
        });
    }
    anyhow!(t(Msg::CapMarketplaceNotOnGithub { given, host }))
}

/// Clone a marketplace, parse its manifest, and persist registration.
/// Caller is responsible for showing UX (spinner). This call blocks on git.
/// Fails with [`FoundOnPlatform`] when there is something to ask the person.
pub fn add_marketplace(dirs: &ProductDirs, given: &str) -> Result<MarketplaceInfo> {
    let user_dir = dirs.user();
    // The full address is also what gets registered: updating, cloning again and
    // comparing with a plugin's own source all read it back.
    let url = resolve_marketplace_url(given)?;
    let url = url.as_str();
    let url_tail = infer_marketplace_name_from_url(url)?;

    let mp_root =
        paths::marketplaces_root(user_dir).ok_or_else(|| anyhow!(t(Msg::CapNoPluginHome)))?;
    std::fs::create_dir_all(&mp_root).ok();

    // Clone into a temp directory inside marketplaces/ so we can read the
    // manifest, then determine the canonical (sanitized) name and rename to
    // its final location atomically. This avoids the prior key/dir mismatch
    // when manifest.name differs from the URL tail.
    let tmp_suffix: u128 = {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    };
    let tmp_dir = mp_root.join(format!(".tmp-{}-{}", std::process::id(), tmp_suffix));
    if tmp_dir.exists() {
        std::fs::remove_dir_all(&tmp_dir).ok();
    }

    let cleanup = |p: &Path| {
        if p.exists() {
            std::fs::remove_dir_all(p).ok();
        }
    };

    if let Err(e) = git_clone(url, &tmp_dir, user_dir) {
        cleanup(&tmp_dir);
        let e = e.context(
            t(Msg::CapClone {
                url: &url.to_string(),
            })
            .into_owned(),
        );
        return Err(not_from_github(given, e, user_dir));
    }

    let commit = match git_rev_parse(&tmp_dir) {
        Ok(c) => c,
        Err(e) => {
            cleanup(&tmp_dir);
            return Err(e);
        }
    };

    let manifest = match load_marketplace_manifest(&tmp_dir) {
        Ok(m) => m,
        Err(e) => {
            cleanup(&tmp_dir);
            return Err(e);
        }
    };

    let (raw_mp_name, plugins) = resolve_marketplace_identity(&manifest, &url_tail);
    // Sanitize the chosen name so a hostile manifest cannot escape the
    // marketplaces/ directory via "..", "/" or absolute paths.
    let mp_name = sanitize_name(&raw_mp_name);
    if mp_name.is_empty() {
        cleanup(&tmp_dir);
        bail!(t(Msg::CapMarketplaceNameSanitizedEmptyString {
            raw_mp_name: &raw_mp_name.to_string()
        }));
    }

    let target = mp_root.join(&mp_name);

    let mp_file = paths::marketplaces_file(user_dir).unwrap();
    let mut state = load_marketplaces_file(&mp_file)?;
    if state.marketplaces.contains_key(&mp_name) {
        cleanup(&tmp_dir);
        bail!(MarketplaceExists(
            t(Msg::CapMarketplaceAlreadyExistsRemoveFirst {
                mp_name: &mp_name.to_string()
            })
            .into_owned()
        ));
    }
    if target.exists() {
        cleanup(&tmp_dir);
        bail!(MarketplaceExists(
            t(Msg::CapDirectoryAlreadyExistsRegisteredRemoveManually {
                target: &target.display().to_string()
            })
            .into_owned()
        ));
    }

    if let Err(e) = std::fs::rename(&tmp_dir, &target) {
        cleanup(&tmp_dir);
        return Err(anyhow!(t(Msg::CapRename {
            tmp_dir: &tmp_dir.display().to_string(),
            target: &target.display().to_string(),
            error: &e.to_string()
        })));
    }

    let plugins_list = plugins
        .iter()
        .map(|p| sanitize_name(&p.name))
        .collect::<Vec<_>>();

    state.marketplaces.insert(
        mp_name.clone(),
        MarketplaceEntry {
            source: url.to_string(),
            added_at: now_rfc3339(),
            git_commit: commit.clone(),
            plugins: plugins_list.clone(),
        },
    );
    save_marketplaces_file(&mp_file, &state)?;

    Ok(MarketplaceInfo {
        name: mp_name,
        source: url.to_string(),
        git_commit: commit,
        plugins: plugins_list,
    })
}

/// Decide the marketplace name + plugin list. When manifest is absent, fall
/// back to single-plugin mode where mp_name = plugin_name = directory name.
pub(super) fn resolve_marketplace_identity(
    manifest: &Option<MarketplaceManifest>,
    dir_name: &str,
) -> (String, Vec<super::manifest::PluginEntry>) {
    use super::manifest::PluginEntry;
    match manifest {
        Some(m) => (m.name.clone(), m.plugins.clone()),
        None => (
            dir_name.to_string(),
            vec![PluginEntry {
                name: dir_name.to_string(),
                source: PluginSource::Inline("./".into()),
                description: None,
                version: None,
            }],
        ),
    }
}

/// Build a `git` Command hardened for headless / TUI use: never prompt on the
/// controlling terminal.
///
/// AtomCode runs marketplace `git clone`/`pull` from inside the TUI, which
/// holds the terminal in raw mode. For a private HTTPS remote, git would
/// otherwise open `/dev/tty` directly and block on `Username for 'https://…':`
/// — the same tty the TUI is reading, so keystrokes never reach git and the
/// whole UI deadlocks (even Ctrl-C barely works). `GIT_TERMINAL_PROMPT=0` makes
/// git fail fast with a clear error instead; the GCM / SSH-BatchMode guards do
/// the same for those transports, and stdin is closed as defense in depth.
/// A real credential helper or stored PAT still authenticates non-interactively
/// — only the blocking interactive fallback is disabled.
pub(super) fn git_command(git: &Path) -> Command {
    let mut cmd = Command::new(git);
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        // A connection that says nothing for a minute has failed: nobody is there
        // to interrupt it, and whatever waits for this git waits with it.
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
        .env("GIT_HTTP_LOW_SPEED_TIME", "60")
        .env(
            "GIT_SSH_COMMAND",
            "ssh -oBatchMode=yes -oConnectTimeout=30 -oServerAliveInterval=20",
        )
        .stdin(Stdio::null());
    cmd
}

/// Build the `Authorization: Basic` header value from credentials. Pure
/// (creds passed in) so it's unit-testable without touching auth.toml.
fn basic_auth_header(username: &str, token: &str) -> String {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", username, token));
    format!("Authorization: Basic {}", b64)
}

/// `-c` value scoping the auth header to this repo's host only, so git won't
/// send it on a cross-host redirect. git matches `http.<base-url>.*` by URL
/// prefix; we scope to `scheme://host` (no path). Falls back to the full URL
/// if it can't be parsed (caller only reaches here for trusted hosts).
fn extra_header_config(url: &str, header: &str) -> String {
    let base = super::url::scheme_host_prefix(url).unwrap_or_else(|| url.to_string());
    format!("http.{}.extraHeader={}", base, header)
}

/// Fetch (username, fresh access token) from the stored login, refreshing the
/// token if expired. None when not logged in or refresh fails.
fn live_credentials(user_dir: &Path) -> Option<(String, String)> {
    let auth = atomcode_auth::get_stored_auth(user_dir)?;
    let token = atomcode_auth::get_valid_token(user_dir).ok()?;
    if token.is_empty() {
        return None;
    }
    Some((auth.user.username, token))
}

/// If `url` is a trusted-host repo and we're logged in, return the
/// `["-c", "http.<host>.extraHeader=Authorization: Basic ..."]` args to inject
/// on an authenticated clone/pull retry. Centralizes host-gate + cred fetch +
/// per-URL scoping. None → caller must NOT inject the token.
pub(super) fn auth_retry_args(url: &str, user_dir: &Path) -> Option<[String; 2]> {
    if !super::url::host_is_trusted(url) {
        return None;
    }
    let (username, token) = live_credentials(user_dir)?;
    let header = basic_auth_header(&username, &token);
    Some(["-c".to_string(), extra_header_config(url, &header)])
}

/// Run `git clone …` built by `add_args`, anonymously first. If it fails with
/// an auth error on a trusted-host repo while logged in, wipe the partial
/// `target` and retry once with the per-URL auth header injected. `add_args`
/// must append the full `clone … <url> <target>` arguments and is called fresh
/// per attempt. `target` is passed so the failed-attempt dir can be removed
/// before the authenticated retry (git refuses to clone into a non-empty dir).
/// User-facing error when an auth failure could NOT be resolved automatically
/// (no credential was injected). Tailors the hint to the cause so a logged-in
/// user with a dead token isn't told "just log in" as if they hadn't:
/// - untrusted host → SSH / configure git creds (the platform token is never
///   sent to non-allowlisted hosts, so /login wouldn't help);
/// - trusted host + a stored login present (token expired AND refresh failed) →
///   re-login;
/// - trusted host + not logged in → /login (auto-creds) or SSH.
/// Shared by clone + pull so the wording can't drift.
fn auth_required_message(step: GitStep, url: &str, stderr: &str, user_dir: &Path) -> String {
    let reason = if !super::url::host_is_trusted(url) {
        Msg::PluginRepoNeedsAuth
    } else if atomcode_auth::get_stored_auth(user_dir).is_some() {
        Msg::PluginRepoLoginExpired
    } else {
        Msg::PluginRepoNeedsLogin
    };
    step.failed(reason, stderr)
}

/// What git was asked to do with a marketplace's repository.
#[derive(Clone, Copy)]
enum GitStep {
    Clone,
    Update,
}

impl GitStep {
    fn failed(self, reason: Msg<'_>, stderr: &str) -> String {
        let (reason, detail) = (&*t(reason), &*summarize_git_stderr(stderr));
        t(match self {
            Self::Clone => Msg::PluginCloneFailed { reason, detail },
            Self::Update => Msg::PluginUpdateFailed { reason, detail },
        })
        .into_owned()
    }
}

/// `user_dir` is the tree whose stored login may be used for the retry.
pub(super) fn clone_with_optional_auth(
    git: &Path,
    url: &str,
    target: &Path,
    user_dir: &Path,
    add_args: impl Fn(&mut Command),
) -> Result<()> {
    let run = |extra: Option<&[String]>| -> Result<std::process::Output> {
        let mut cmd = git_command(git);
        if let Some(e) = extra {
            cmd.args(e);
        }
        add_args(&mut cmd);
        cmd.output().context(t(Msg::CapSpawnGitClone))
    };

    let out = run(None)?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);

    if is_git_auth_failure(&stderr) {
        if let Some(cargs) = auth_retry_args(url, user_dir) {
            if target.exists() {
                std::fs::remove_dir_all(target).ok();
            }
            let out2 = run(Some(&cargs))?;
            if out2.status.success() {
                return Ok(());
            }
            bail!(GitStep::Clone.failed(
                Msg::PluginRepoNoAccess,
                &String::from_utf8_lossy(&out2.stderr)
            ));
        }
        bail!(RepositoryHidden(auth_required_message(
            GitStep::Clone,
            url,
            &stderr,
            user_dir
        )));
    }
    let failed = t(Msg::CapGitCloneFailed {
        stderr: &summarize_git_stderr(&stderr).to_string(),
    })
    .into_owned();
    // GitHub's own words to somebody whose git does have credentials.
    if stderr.contains("Repository not found") {
        bail!(RepositoryHidden(failed));
    }
    bail!(failed);
}

/// `git pull --ff-only` in `repo`, anonymously first; on auth failure for a
/// trusted-host `source_url` while logged in, retry once with the injected
/// header. Symmetric with `clone_with_optional_auth` for the update path.
pub(super) fn git_pull_ff(repo: &Path, source_url: &str, user_dir: &Path) -> Result<()> {
    let git = find_git()?;
    let run = |extra: Option<&[String]>| -> Result<std::process::Output> {
        let mut cmd = git_command(&git);
        if let Some(e) = extra {
            cmd.args(e);
        }
        cmd.args(["pull", "--ff-only"]).current_dir(repo);
        cmd.output().context(t(Msg::CapSpawnGitPull))
    };

    let out = run(None)?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if is_git_auth_failure(&stderr) {
        if let Some(cargs) = auth_retry_args(source_url, user_dir) {
            let out2 = run(Some(&cargs))?;
            if out2.status.success() {
                return Ok(());
            }
            bail!(GitStep::Update.failed(
                Msg::PluginRepoNoAccess,
                &String::from_utf8_lossy(&out2.stderr)
            ));
        }
        bail!(auth_required_message(
            GitStep::Update,
            source_url,
            &stderr,
            user_dir
        ));
    }
    bail!(t(Msg::CapGitPullFailed {
        stderr: &summarize_git_stderr(&stderr).to_string()
    }));
}

/// True when `git`'s stderr indicates it failed because it needed interactive
/// credentials we deliberately suppressed (private repo, no helper/PAT).
fn is_git_auth_failure(stderr: &str) -> bool {
    stderr.contains("terminal prompts disabled")
        || stderr.contains("could not read Username")
        || stderr.contains("could not read Password")
        || stderr.contains("Authentication failed")
}

/// Collapse `git`'s raw stderr into a short, readable summary for
/// user-facing messages. `git clone`/`pull` failures print progress banners
/// (`remote: Enumerating objects…`, `Counting objects…`) and very long
/// one-line `fatal:` diagnostics; dumping the whole blob into the TUI
/// warning makes it wrap into unreadable fragments (issue #1368). Progress
/// lines are dropped, the meaningful lines (fatal/error/auth) are kept in
/// order, and each is capped so the message stays on a couple of terminal
/// lines. Key failure info (auth failures, network errors) is preserved.
fn summarize_git_stderr(stderr: &str) -> String {
    const MAX_KEPT_LINES: usize = 3;
    const MAX_LINE_CHARS: usize = 160;

    // Split on BOTH '\n' and a bare '\r': git overwrites in-place progress with a
    // carriage return, so "Receiving objects: …\rfatal: …" is a SINGLE `str::lines()`
    // line whose `starts_with` matches the progress marker — which would drop the
    // appended `fatal:` along with the noise. Splitting on '\r' too keeps them apart.
    // ('\r\n' yields an empty middle segment, dropped by the `is_empty` filter.)
    let meaningful: Vec<&str> = stderr
        .split(|c| c == '\n' || c == '\r')
        .map(str::trim)
        .filter(|t| !t.is_empty() && !is_git_progress_line(t))
        .collect();

    if meaningful.is_empty() {
        return t(Msg::PluginGitSaidNothing).into_owned();
    }

    // The `fatal:` line is git's actual root cause and is usually printed LAST, after
    // an `error:`/`remote:` preamble. When there are more meaningful lines than we
    // keep, a naive "first N" would push that fatal out and leave only the preamble.
    // So anchor on the LAST `fatal:` (or the last line if none) and always keep it,
    // filling the remaining slots with the leading context lines — in source order.
    let root = meaningful
        .iter()
        .rposition(|l| l.starts_with("fatal:") || l.starts_with("remote: fatal:"))
        .unwrap_or(meaningful.len() - 1);

    let mut idxs: Vec<usize> = (0..meaningful.len().min(MAX_KEPT_LINES)).collect();
    if !idxs.contains(&root) {
        idxs.pop(); // drop the last leading line to make room for the root cause
        idxs.push(root);
        idxs.sort_unstable();
    }
    idxs.into_iter()
        .map(|i| truncate_line(meaningful[i], MAX_LINE_CHARS))
        .collect::<Vec<_>>()
        .join("; ")
}

/// True for `git` progress/statistics banners that carry no failure
/// information (both the local and the `remote:`-prefixed variants).
fn is_git_progress_line(line: &str) -> bool {
    const PROGRESS_MARKERS: &[&str] = &[
        "Enumerating objects",
        "Counting objects",
        "Compressing objects",
        "Receiving objects",
        "Resolving deltas",
        "Unpacking objects",
        "Updating files",
        "Total ",
    ];
    let body = line.strip_prefix("remote: ").unwrap_or(line);
    PROGRESS_MARKERS.iter().any(|m| body.starts_with(m))
}

/// Cap a single line to `max_chars` display characters. Keeps both the head
/// (which holds `fatal: … 'URL'`) and the tail (the actual reason, which git
/// prints AFTER the URL) with a `…` in the middle, so a root cause that sits
/// past a very long URL still survives truncation.
fn truncate_line(line: &str, max_chars: usize) -> String {
    let count = line.chars().count();
    if count <= max_chars {
        return line.to_string();
    }
    let head = max_chars * 3 / 4;
    let tail = max_chars - head - 1; // room for the ellipsis
    let mut s: String = line.chars().take(head).collect();
    s.push('…');
    s.extend(line.chars().skip(count - tail));
    s
}

pub(super) fn git_clone(url: &str, target: &Path, user_dir: &Path) -> Result<()> {
    let git = find_git()?;
    clone_with_optional_auth(&git, url, target, user_dir, |cmd| {
        cmd.args(["clone", "--depth", "1", url]).arg(target);
    })
}

fn git_rev_parse(repo: &Path) -> Result<String> {
    let git = find_git()?;
    let out = Command::new(&git)
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .context(t(Msg::CapSpawnGitRevParse))?;
    if !out.status.success() {
        bail!(t(Msg::CapGitRevParseFailed {
            stderr: &String::from_utf8_lossy(&out.stderr).to_string()
        }));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Parse `git ls-remote <url> HEAD` stdout → the SHA that HEAD points to.
///
/// Output is one ref per line, `"<sha>\t<refname>"`. We want the `HEAD` line
/// specifically. Returns `None` when there's no HEAD line (caller then falls
/// back to a real `git pull` rather than guessing off some other ref).
fn parse_ls_remote_head(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let mut cols = line.split_whitespace();
        let sha = match cols.next() {
            Some(s) => s,
            None => continue,
        };
        if cols.next() == Some("HEAD") {
            return Some(sha.to_string());
        }
    }
    None
}

/// Cheap network probe: the SHA the remote's HEAD points at, WITHOUT fetching
/// any objects. This is ONE `git ls-remote` process rather than the whole
/// `git pull` tree (fetch → git-remote-https → credential helper) — so the
/// once-a-day auto-refresh can skip pulling marketplaces that haven't moved.
fn git_ls_remote_head(url: &str, auth: Option<&[String; 2]>) -> Result<String> {
    let git = find_git()?;
    let out = git_command(&git)
        .args(auth.into_iter().flatten())
        .args(["ls-remote", url, "HEAD"])
        .output()
        .context(t(Msg::CapSpawnGitLsRemote))?;
    if !out.status.success() {
        bail!(t(Msg::CapGitLsRemoteFailed {
            stderr: &String::from_utf8_lossy(&out.stderr).to_string()
        }));
    }
    parse_ls_remote_head(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| anyhow!(t(Msg::CapGitLsRemoteReturnedHeadSha)))
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn remove_marketplace(dirs: &ProductDirs, name: &str) -> Result<()> {
    let user_dir = dirs.user();
    let mp_file =
        paths::marketplaces_file(user_dir).ok_or_else(|| anyhow!(t(Msg::CapNoPluginHome)))?;
    let mut state = load_marketplaces_file(&mp_file)?;
    if !state.marketplaces.contains_key(name) {
        bail!(t(Msg::CapMarketplaceNotFound {
            name: &name.to_string()
        }));
    }
    // Refuse if any installed plugin still references this marketplace.
    let installed = super::state::load_installed_plugins_file(
        &paths::installed_plugins_file(user_dir).unwrap(),
    )?;
    if installed.plugins.values().any(|p| p.marketplace == name) {
        bail!(t(Msg::CapMarketplaceInstalledPluginsUninstallThemFirst {
            name: &name.to_string()
        }));
    }
    let target = paths::marketplaces_root(user_dir).unwrap().join(name);
    if target.exists() {
        std::fs::remove_dir_all(&target).ok();
    }
    state.marketplaces.remove(name);
    save_marketplaces_file(&mp_file, &state)?;
    Ok(())
}

pub fn update_marketplace(dirs: &ProductDirs, name: &str) -> Result<MarketplaceInfo> {
    let user_dir = dirs.user();
    let mp_file =
        paths::marketplaces_file(user_dir).ok_or_else(|| anyhow!(t(Msg::CapNoPluginHome)))?;
    let mut state = load_marketplaces_file(&mp_file)?;
    let entry = state
        .marketplaces
        .get(name)
        .ok_or_else(|| {
            anyhow!(t(Msg::CapMarketplaceNotFound {
                name: &name.to_string()
            }))
        })?
        .clone();
    let target = paths::marketplaces_root(user_dir).unwrap().join(name);

    // If the clone directory is missing (e.g. deleted manually or a prior
    // clone failed), re-clone from the registered source URL instead of
    // failing with "No such file or directory" on `current_dir`.
    if !target.exists() {
        git_clone(&entry.source, &target, user_dir).with_context(|| {
            t(Msg::CapReCloneMarketplace2 {
                name: &name.to_string(),
            })
            .into_owned()
        })?;
    } else {
        // Cheap remote check first: if the remote HEAD already matches the SHA
        // we recorded last time, nothing upstream changed — return early and
        // skip the heavy `git pull` process tree (fetch → git-remote-https →
        // credential helper). That per-startup burst is what trips Windows AV
        // heuristics. On any ls-remote error, or a moved HEAD, fall through to
        // a real pull so we never miss a genuine update.
        match git_ls_remote_head(&entry.source, None) {
            Ok(remote_sha) if remote_sha == entry.git_commit => {
                return Ok(MarketplaceInfo {
                    name: name.to_string(),
                    source: entry.source.clone(),
                    git_commit: entry.git_commit.clone(),
                    plugins: entry.plugins.clone(),
                });
            }
            _ => git_pull_ff(&target, &entry.source, user_dir)?,
        }
    }
    let commit = git_rev_parse(&target)?;
    let manifest = load_marketplace_manifest(&target)?;
    let (_mp_name, plugins) = resolve_marketplace_identity(&manifest, name);
    let plugins_list: Vec<String> = plugins.iter().map(|p| sanitize_name(&p.name)).collect();
    state.marketplaces.insert(
        name.to_string(),
        MarketplaceEntry {
            source: entry.source.clone(),
            added_at: entry.added_at.clone(),
            git_commit: commit.clone(),
            plugins: plugins_list.clone(),
        },
    );
    save_marketplaces_file(&mp_file, &state)?;
    super::installer::follow_moved(dirs, name);
    Ok(MarketplaceInfo {
        name: name.to_string(),
        source: entry.source,
        git_commit: commit,
        plugins: plugins_list,
    })
}

pub fn list_marketplaces(dirs: &ProductDirs) -> Result<Vec<MarketplaceInfo>> {
    let user_dir = dirs.user();
    let mp_file =
        paths::marketplaces_file(user_dir).ok_or_else(|| anyhow!(t(Msg::CapNoPluginHome)))?;
    let state = load_marketplaces_file(&mp_file)?;
    Ok(state
        .marketplaces
        .into_iter()
        .map(|(name, e)| MarketplaceInfo {
            name,
            source: e.source,
            git_commit: e.git_commit,
            plugins: e.plugins,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::test_support::isolated_home;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The cache is the point of `resolve_git`: every ask after the first is
    /// free, which is what stops a launch from spending a `git --version`
    /// before each and every git operation.
    #[test]
    fn asking_for_git_many_times_probes_once() {
        static CELL: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
        let probes = AtomicUsize::new(0);
        for _ in 0..5 {
            let got = resolve_git(None, &CELL, || {
                probes.fetch_add(1, Ordering::SeqCst);
                Ok(PathBuf::from("/probed/git"))
            })
            .expect("the probe answered");
            assert_eq!(got, PathBuf::from("/probed/git"));
        }
        assert_eq!(probes.load(Ordering::SeqCst), 1, "five asks, one probe");
    }

    /// A failed probe is cached like a successful one: a machine without git
    /// must not turn every operation into another spawn, and the same friendly
    /// error comes back each time.
    #[test]
    fn a_failed_probe_is_reused() {
        static CELL: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
        let probes = AtomicUsize::new(0);
        for _ in 0..3 {
            let err = resolve_git(None, &CELL, || {
                probes.fetch_add(1, Ordering::SeqCst);
                bail!("{}", pt(PMsg::CapGitNotFound))
            })
            .expect_err("no git on this machine");
            assert!(err.to_string().contains("not installed"), "{err}");
        }
        assert_eq!(probes.load(Ordering::SeqCst), 1, "three asks, one probe");
    }

    /// The hook is read before the cache, so it wins even after a real probe has
    /// been cached — and it does not take that cache's place.
    #[test]
    fn the_git_path_hook_wins_over_the_cell_and_leaves_it_empty() {
        static CELL: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
        let dir = tempfile::tempdir().unwrap();
        let hook = dir.path().join("git-hook");
        std::fs::write(&hook, "").unwrap();
        let probes = AtomicUsize::new(0);

        let from_hook = resolve_git(Some(hook.to_str().unwrap()), &CELL, || {
            probes.fetch_add(1, Ordering::SeqCst);
            Ok(PathBuf::from("/probed/git"))
        })
        .expect("a hook naming a real file needs no probe");
        assert_eq!(from_hook, hook, "the hook is what is answered with");
        assert_eq!(probes.load(Ordering::SeqCst), 0, "and nothing was probed");

        let first = resolve_git(None, &CELL, || {
            probes.fetch_add(1, Ordering::SeqCst);
            Ok(PathBuf::from("/probed/git"))
        })
        .unwrap();
        let second = resolve_git(None, &CELL, || {
            probes.fetch_add(1, Ordering::SeqCst);
            Ok(PathBuf::from("/somewhere/else"))
        })
        .unwrap();
        assert_eq!(first, PathBuf::from("/probed/git"));
        assert_eq!(second, first, "the first probe still stands");
        assert_eq!(
            probes.load(Ordering::SeqCst),
            1,
            "the hook left the cell empty, the probe filled it once"
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_runs_rejects_present_but_failing_stub() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();

        // Present-but-nonfunctional stub (mirrors macOS `/usr/bin/git` with no
        // Xcode CLT: the file exists but every invocation exits non-zero). It
        // must NOT be treated as a working git — otherwise the GitNotFound hint
        // is skipped and a later `git clone` dumps a red xcode-select error.
        let stub = dir.path().join("git-stub");
        write!(
            std::fs::File::create(&stub).unwrap(),
            "#!/bin/sh\necho 'No developer tools were found' >&2\nexit 1\n"
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            !git_runs(&stub),
            "a stub that exits non-zero must not count as working git"
        );

        // A binary that runs `--version` successfully IS accepted.
        let ok = dir.path().join("git-ok");
        write!(
            std::fs::File::create(&ok).unwrap(),
            "#!/bin/sh\necho 'git version 2.40.0'\nexit 0\n"
        )
        .unwrap();
        std::fs::set_permissions(&ok, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            git_runs(&ok),
            "a binary whose --version succeeds must count as git"
        );

        // A path that does not exist does not run.
        assert!(!git_runs(&dir.path().join("does-not-exist")));
    }

    fn make_bare_repo_with_manifest(name: &str, manifest: Option<&str>) -> PathBuf {
        let work = tempfile::tempdir().unwrap().keep();
        let repo = work.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "t@t"])
            .current_dir(&repo)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(&repo)
            .status()
            .unwrap();
        if let Some(m) = manifest {
            std::fs::create_dir_all(repo.join(".atomcode-plugin")).unwrap();
            std::fs::write(repo.join(".atomcode-plugin/marketplace.json"), m).unwrap();
        }
        std::fs::write(repo.join("README"), "x").unwrap();
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(&repo)
            .status()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(&repo)
            .status()
            .unwrap();
        repo
    }

    #[test]
    fn parse_ls_remote_head_extracts_sha() {
        assert_eq!(
            parse_ls_remote_head("abc123def\tHEAD\n").as_deref(),
            Some("abc123def")
        );
    }

    #[test]
    fn parse_ls_remote_head_picks_head_among_refs() {
        // `git ls-remote <url> HEAD` yields the HEAD line; be robust if extra
        // ref lines ever appear — pick HEAD, not the first line blindly.
        let out = "aaa111\tHEAD\nbbb222\trefs/heads/main\n";
        assert_eq!(parse_ls_remote_head(out).as_deref(), Some("aaa111"));
    }

    #[test]
    fn parse_ls_remote_head_none_when_no_head_line() {
        // No HEAD → None → caller falls back to a real `git pull` (safe).
        assert_eq!(parse_ls_remote_head(""), None);
        assert_eq!(parse_ls_remote_head("bbb222\trefs/heads/main\n"), None);
        assert_eq!(parse_ls_remote_head("garbage\n"), None);
    }

    #[test]
    fn git_command_runs_noninteractively() {
        // The whole point of git_command: git must never open the tty for a
        // credential prompt — that deadlocks the raw-mode TUI (the private-repo
        // `/plugin marketplace add` freeze). Verify the guard env is present on
        // every git invocation we build.
        let cmd = git_command(Path::new("git"));
        let prompt = cmd
            .get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"))
            .map(|(_, v)| v);
        assert_eq!(
            prompt,
            Some(Some(std::ffi::OsStr::new("0"))),
            "GIT_TERMINAL_PROMPT must be 0 so a private remote fails fast \
             instead of blocking on a tty prompt"
        );
    }

    #[test]
    fn git_auth_failure_is_detected() {
        // The non-interactive error git emits when it needs credentials.
        assert!(is_git_auth_failure(
            "fatal: could not read Username for 'https://gitcode.com': terminal prompts disabled"
        ));
        assert!(is_git_auth_failure(
            "remote: HTTP Basic: Access denied\nfatal: Authentication failed for 'https://x/y'"
        ));
        // Plain not-found / network errors are NOT auth failures — they must
        // keep their original message, not the credentials hint.
        assert!(!is_git_auth_failure(
            "fatal: repository 'https://x/y' not found"
        ));
        assert!(!is_git_auth_failure(
            "fatal: unable to access 'https://x/y': Could not resolve host"
        ));
    }

    #[test]
    fn summarize_git_stderr_keeps_fatal_and_drops_progress() {
        // A realistic failed clone: progress banners plus the real fatal line.
        // The summary must keep the failure and drop the progress noise.
        let stderr = "\
Cloning into 'x'...\n\
remote: Enumerating objects: 12, done.\n\
remote: Counting objects: 100% (12/12), done.\n\
remote: Compressing objects: 100% (6/6), done.\n\
remote: Total 12 (delta 3), reused 0\n\
fatal: unable to access 'https://atomgit.com/x/y.git/': Failed to connect to atomgit.com port 443\n";
        let s = summarize_git_stderr(stderr);
        assert!(
            s.contains("fatal: unable to access"),
            "fatal line must survive: {s:?}"
        );
        assert!(s.contains("port 443"), "key detail kept: {s:?}");
        assert!(!s.contains("Enumerating objects"), "{s:?}");
        assert!(!s.contains("Counting objects"), "{s:?}");
        assert!(!s.contains("Compressing objects"), "{s:?}");
        assert!(!s.contains("remote: Total"), "{s:?}");
    }

    #[test]
    fn summarize_git_stderr_keeps_auth_lines() {
        // The `remote: HTTP Basic: Access denied` banner is meaningful (not a
        // progress line) and must survive next to the fatal auth line.
        let stderr =
            "remote: HTTP Basic: Access denied\nfatal: Authentication failed for 'https://x/y'\n";
        let s = summarize_git_stderr(stderr);
        assert!(s.contains("Access denied"), "{s:?}");
        assert!(s.contains("Authentication failed"), "{s:?}");
    }

    #[test]
    fn summarize_git_stderr_truncates_long_lines() {
        let long = format!("fatal: {}", "x".repeat(400));
        let s = summarize_git_stderr(&long);
        assert_eq!(s.chars().count(), 160, "capped at MAX_LINE_CHARS");
        assert!(s.contains('…'), "truncated line has ellipsis: {s:?}");
        // Head (the `fatal:` marker) and tail (the reason after a very long
        // URL) both survive middle-ellipsis truncation.
        let url_with_reason = format!(
            "fatal: unable to access '{}': Couldn't connect to server",
            "x".repeat(220)
        );
        let s2 = summarize_git_stderr(&url_with_reason);
        assert!(s2.starts_with("fatal: unable"), "head kept: {s2:?}");
        assert!(
            s2.contains("Couldn't connect to server"),
            "tail/root cause kept: {s2:?}"
        );
    }

    #[test]
    fn summarize_git_stderr_preserves_real_root_causes() {
        // Real-world git failure stderr samples. Each keeps enough of the
        // root cause for the user to act on it; progress noise is dropped.
        let cases: &[(&str, &str)] = &[
            (
                "Authentication failed",
                "fatal: Authentication failed for 'https://atomgit.com/x/y.git/'\n",
            ),
            (
                "Permission denied",
                "git@github.com: Permission denied (publickey).\n\
                 fatal: Could not read from remote repository.\n\
                 Please make sure you have the correct access rights\n",
            ),
            (
                "Could not resolve host",
                "fatal: unable to access 'https://atomgit.com/x/y.git/': \
                 Could not resolve host: atomgit.com\n",
            ),
            (
                "Couldn't connect to server",
                "fatal: unable to access 'https://atomgit.com/x/y.git/': \
                 Failed to connect to atomgit.com port 443 after 21048 ms: \
                 Couldn't connect to server\n",
            ),
            (
                "Connection refused",
                "fatal: unable to access 'https://atomgit.com/x/y.git/': \
                 Connection refused\n",
            ),
            (
                "SSL certificate problem",
                "fatal: unable to access 'https://atomgit.com/x/y.git/': \
                 SSL certificate problem: unable to get local issuer certificate\n",
            ),
            (
                "not found",
                "remote: Repository not found.\n\
                 fatal: repository 'https://atomgit.com/x/y.git/' not found\n",
            ),
            (
                "Host key verification failed",
                "Host key verification failed.\nfatal: Could not read from remote repository.\n",
            ),
            ("", ""),
        ];
        for (needle, stderr) in cases {
            let s = summarize_git_stderr(stderr);
            if needle.is_empty() {
                assert_eq!(s, "git gave no details", "empty stderr case");
            } else {
                assert!(
                    s.contains(needle),
                    "root cause `{needle}` lost from {stderr:?}: {s:?}"
                );
            }
        }
        // 大量 progress + 一个 fatal root cause：噪音丢弃，根因保留。
        let noisy = "\
remote: Enumerating objects: 512, done.\n\
remote: Counting objects: 100% (512/512), done.\n\
remote: Compressing objects: 100% (256/256), done.\n\
remote: Total 512 (delta 128), reused 0\n\
fatal: unable to access 'https://atomgit.com/x/y.git/': \
Failed to connect to atomgit.com port 443 after 21048 ms: Couldn't connect to server\n";
        let s = summarize_git_stderr(noisy);
        assert!(s.contains("fatal: unable to access"), "{s:?}");
        assert!(s.contains("port 443"), "{s:?}");
        assert!(!s.contains("Enumerating"), "{s:?}");
        assert!(!s.contains("Counting"), "{s:?}");
    }

    #[test]
    fn summarize_git_stderr_caps_kept_lines() {
        let stderr = (1..=10)
            .map(|i| format!("error line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let s = summarize_git_stderr(&stderr);
        assert_eq!(s.matches("error line").count(), 3, "{s:?}");
    }

    #[test]
    fn summarize_git_stderr_keeps_fatal_past_the_line_cap() {
        // A network-interrupted clone prints several `error:`/`fetch-pack:` lines
        // BEFORE the real `fatal:` root cause. Keeping the naive first-3 would drop
        // the fatal; the summary must still carry it (issue #1368 follow-up).
        let stderr = "\
error: RPC failed; curl 56 Receive error: Connection reset by peer\n\
error: 1234 bytes of body are still expected\n\
fetch-pack: unexpected disconnect while reading sideband packet\n\
fatal: early EOF\n\
fatal: fetch-pack: invalid index-pack output\n";
        let s = summarize_git_stderr(stderr);
        // The root-cause fatal (git prints it LAST) survives the 3-line cap...
        assert!(
            s.contains("fatal: fetch-pack: invalid index-pack output"),
            "the last fatal (root cause) must survive the 3-line cap: {s:?}"
        );
        // ...alongside the two LEADING context lines...
        assert!(s.contains("RPC failed"), "leading context kept: {s:?}");
        assert!(s.contains("1234 bytes"), "leading context kept: {s:?}");
        // ...while the middle lines that didn't fit the 3-line budget are dropped
        // (can't split on "; " to count — a kept line has its own internal "; ").
        assert!(
            !s.contains("unexpected disconnect"),
            "middle line dropped: {s:?}"
        );
        assert!(!s.contains("early EOF"), "middle line dropped: {s:?}");
    }

    #[test]
    fn summarize_git_stderr_splits_bare_cr_progress_from_fatal() {
        // git overwrites in-place progress with a bare '\r'; `str::lines()` does NOT
        // split on lone '\r', so the fatal appended after the last progress refresh
        // would be dropped WITH the progress. Splitting on '\r' keeps the fatal.
        let stderr = "Receiving objects:  50% (256/512)\rfatal: early EOF\n";
        let s = summarize_git_stderr(stderr);
        assert!(
            s.contains("fatal: early EOF"),
            "fatal after \\r must survive: {s:?}"
        );
        assert!(
            !s.contains("Receiving objects"),
            "the \\r-prefixed progress must still be dropped: {s:?}"
        );
    }

    #[test]
    fn summarize_git_stderr_empty_stderr_returns_placeholder() {
        assert_eq!(summarize_git_stderr(""), "git gave no details");
        // Whitespace-only and progress-only stderr also fall back.
        assert_eq!(summarize_git_stderr("  \n\t\n"), "git gave no details");
        assert_eq!(
            summarize_git_stderr("remote: Enumerating objects: 3, done.\n"),
            "git gave no details"
        );
    }

    #[test]
    fn basic_auth_header_encodes_user_colon_token() {
        // base64("alice:tok123") = "YWxpY2U6dG9rMTIz"
        assert_eq!(
            basic_auth_header("alice", "tok123"),
            "Authorization: Basic YWxpY2U6dG9rMTIz"
        );
    }

    #[test]
    fn extra_header_config_is_scoped_to_host() {
        let cfg = extra_header_config(
            "https://gitcode.com/owner/repo.git",
            "Authorization: Basic XYZ",
        );
        assert_eq!(
            cfg,
            "http.https://gitcode.com.extraHeader=Authorization: Basic XYZ"
        );
    }

    #[test]
    #[serial_test::serial]
    fn auth_retry_args_none_when_untrusted_host() {
        // github.com 非白名单 → 永不注入 token，即使已登录
        assert!(auth_retry_args(
            "https://github.com/owner/repo",
            Path::new("/nonexistent/tree")
        )
        .is_none());
    }

    #[test]
    #[serial_test::serial]
    fn auth_retry_args_none_when_not_logged_in() {
        let _home = isolated_home();
        // 无 auth.toml
        assert!(auth_retry_args("https://gitcode.com/owner/repo", _home.path()).is_none());
    }

    #[test]
    #[serial_test::serial]
    fn auth_required_message_untrusted_host_suggests_ssh_not_login() {
        // Platform token is never sent to non-allowlisted hosts, so /login
        // wouldn't help — guide to SSH/creds instead.
        let m = auth_required_message(
            GitStep::Clone,
            "https://github.com/o/r",
            "fatal: auth",
            Path::new("/nonexistent/tree"),
        );
        assert!(m.contains("SSH"), "got: {m}");
        assert!(
            !m.contains("/login"),
            "must not suggest /login for untrusted host: {m}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn auth_required_message_trusted_not_logged_in_suggests_login() {
        let _home = isolated_home();
        // no auth.toml in the temp user tree
        let Some(domain) = atomcode_config::endpoints::trusted_domains().first() else {
            return; // no trusted domain configured — this branch is unreachable
        };
        let url = format!("https://{domain}/o/r");
        let m = auth_required_message(GitStep::Clone, &url, "fatal: auth", _home.path());
        assert!(
            m.contains("/login"),
            "trusted host + not logged in should guide to /login: {m}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn auth_required_message_trusted_logged_in_says_session_expired() {
        // Logged in (auth.toml present) but no usable token (expired + refresh
        // failed) → must say the session expired, not "just log in" as if the
        // user never had. The user tree is a tempdir, never the real one.
        let _home = isolated_home();
        let dir = _home.path();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("auth.toml"),
            "access_token = \"x\"\ntoken_type = \"Bearer\"\n[user]\nid = \"1\"\nusername = \"alice\"\n",
        )
        .unwrap();
        let Some(domain) = atomcode_config::endpoints::trusted_domains().first() else {
            return; // no trusted domain configured — this branch is unreachable
        };
        let url = format!("https://{domain}/o/r");
        let m = auth_required_message(GitStep::Update, &url, "fatal: auth", _home.path());
        assert!(
            m.contains("sign-in has expired"),
            "logged-in-but-dead-token should indicate re-login: {m}"
        );
    }

    #[test]
    fn injected_auth_header_is_not_persisted_to_git_config() {
        // Security invariant lock: we inject the credential via a TOP-LEVEL
        // `git -c <cfg> clone …` (one-shot, NOT written to the new repo), never
        // the clone-option form `git clone -c <cfg> …` (which git PERSISTS into
        // the cloned `.git/config` — a plaintext-token-on-disk leak). Verified
        // empirically 2026-06-17 that the two forms differ; this test fails if
        // the arg order ever regresses to the persisting form.
        let Ok(git) = find_git() else {
            return; // no git on this machine — skip
        };
        let src = make_bare_repo_with_manifest("persist-src", None);
        let dst = tempfile::tempdir().unwrap();
        let clone_dir = dst.path().join("clone");
        let header = basic_auth_header("alice", "tok-SECRET-123");
        let cfg = extra_header_config("https://gitcode.com/o/r", &header);
        // EXACT arg order produced by clone_with_optional_auth's run(Some(..)):
        // git_command base, then `-c <cfg>`, then the `clone …` args.
        let status = git_command(&git)
            .args(["-c", &cfg, "clone", "--depth", "1"])
            .arg(&src)
            .arg(&clone_dir)
            .status()
            .expect("spawn git clone");
        assert!(status.success(), "local clone should succeed");
        let config = std::fs::read_to_string(clone_dir.join(".git/config")).unwrap();
        let lc = config.to_lowercase();
        assert!(
            !lc.contains("extraheader") && !config.contains("tok-SECRET-123"),
            "auth header / token must NOT be persisted to .git/config; got:\n{}",
            config
        );
    }

    #[test]
    #[serial_test::serial]
    fn add_marketplace_with_manifest() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_bare_repo_with_manifest(
            "ascend-model-agent-plugin",
            Some(
                r#"{"name":"ascend-model-agent-plugin","plugins":[{"name":"ascend-model-agent-plugin","source":"./"}]}"#,
            ),
        );
        let url = format!("file://{}", repo.display());
        let info = add_marketplace(&dirs, &url).unwrap();
        assert_eq!(info.name, "ascend-model-agent-plugin");
        assert_eq!(info.plugins, vec!["ascend-model-agent-plugin"]);
        assert!(!info.git_commit.is_empty());
    }

    #[test]
    #[serial_test::serial]
    fn add_marketplace_single_plugin_fallback() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_bare_repo_with_manifest("solo-plugin", None);
        let url = format!("file://{}", repo.display());
        let info = add_marketplace(&dirs, &url).unwrap();
        assert_eq!(info.name, "solo-plugin");
        assert_eq!(info.plugins, vec!["solo-plugin"]);
    }

    fn folder_of(repo: &Path) -> String {
        format!("file://{}/", repo.parent().unwrap().display())
    }

    /// Runs `f` with what `acme` has on GitHub, and on the platform, fetched from
    /// these places instead: git's own address rewriting stands in for the network.
    fn with_hosts<T>(github: &str, platform: &str, f: impl FnOnce() -> T) -> T {
        let host = &atomcode_config::endpoints::trusted_domains()[0];
        let config = [
            (
                format!("url.{github}.insteadOf"),
                "https://github.com/acme/".to_string(),
            ),
            (
                format!("url.{platform}.insteadOf"),
                format!("https://{host}/acme/"),
            ),
            // Nobody's stored password, and no proxy between the test and itself.
            ("credential.helper".into(), String::new()),
            ("http.proxy".into(), String::new()),
        ];
        let mut env = vec![("GIT_CONFIG_COUNT".to_string(), config.len().to_string())];
        for (at, (key, value)) in config.into_iter().enumerate() {
            env.push((format!("GIT_CONFIG_KEY_{at}"), key));
            env.push((format!("GIT_CONFIG_VALUE_{at}"), value));
        }
        for (name, value) in &env {
            std::env::set_var(name, value);
        }
        for asks in ["GIT_ASKPASS", "SSH_ASKPASS"] {
            std::env::remove_var(asks);
        }
        let out = f();
        for (name, _) in &env {
            std::env::remove_var(name);
        }
        out
    }

    /// A host that wants a password for everything, which is how GitHub answers
    /// for a repository that is private or not there.
    fn closed_host() -> String {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut asked = BufReader::new(&stream).lines();
                while asked.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
                let _ = (&stream).write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"git\"\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        at
    }

    /// What GitHub does not show may be somebody else's on the platform: it is
    /// reported for the person to decide, and nothing is added.
    #[test]
    #[serial_test::serial]
    fn a_name_found_only_on_the_platform_is_asked_about() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_bare_repo_with_manifest("solo.git", None);
        let err = with_hosts(&closed_host(), &folder_of(&repo), || {
            add_marketplace(&dirs, "acme/solo")
        })
        .unwrap_err();
        let found = err.downcast_ref::<FoundOnPlatform>().expect("asked about");
        let host = &atomcode_config::endpoints::trusted_domains()[0];
        assert_eq!(found.given, "acme/solo");
        assert_eq!(found.url, format!("https://{host}/acme/solo.git"));
        assert!(list_marketplaces(&dirs).unwrap().is_empty());
    }

    #[test]
    #[serial_test::serial]
    fn a_name_found_nowhere_says_where_it_was_looked_for() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let err = with_hosts(&closed_host(), "file:///nowhere/", || {
            add_marketplace(&dirs, "acme/solo")
        })
        .unwrap_err();
        assert!(!err.is::<FoundOnPlatform>());
        let said = format!("{err:#}");
        let host = &atomcode_config::endpoints::trusted_domains()[0];
        assert!(said.contains("GitHub") && said.contains(host), "{said}");
    }

    /// Without an answer from GitHub nobody knows what the name means there, so
    /// the platform's repository is not offered in its place.
    #[test]
    #[serial_test::serial]
    fn an_unreachable_github_does_not_lead_to_the_platform() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_bare_repo_with_manifest("solo.git", None);
        let err = with_hosts("http://127.0.0.1:1/", &folder_of(&repo), || {
            add_marketplace(&dirs, "acme/solo")
        })
        .unwrap_err();
        assert!(!err.is::<FoundOnPlatform>());
        let said = format!("{err:#}");
        let host = &atomcode_config::endpoints::trusted_domains()[0];
        assert!(said.contains(&format!("`{host}/acme/solo`")), "{said}");
    }

    /// `owner/name` is fetched from GitHub and registered under the full address.
    #[test]
    #[serial_test::serial]
    fn add_marketplace_from_github_shorthand() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_bare_repo_with_manifest("solo.git", None);
        let added = with_hosts(&folder_of(&repo), "file:///nowhere/", || {
            add_marketplace(&dirs, "acme/solo")
        });
        assert_eq!(added.unwrap().name, "solo");
        let file = paths::marketplaces_file(dirs.user()).unwrap();
        let state = load_marketplaces_file(&file).unwrap();
        assert_eq!(
            state.marketplaces["solo"].source,
            "https://github.com/acme/solo.git"
        );
    }

    #[test]
    #[serial_test::serial]
    fn add_marketplace_rejects_duplicate() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_bare_repo_with_manifest("dup", None);
        let url = format!("file://{}", repo.display());
        add_marketplace(&dirs, &url).unwrap();
        let err = add_marketplace(&dirs, &url).unwrap_err();
        assert!(err.to_string().contains("already exists"));
    }

    #[test]
    #[serial_test::serial]
    fn remove_marketplace_works() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_bare_repo_with_manifest("rm-mp", None);
        let url = format!("file://{}", repo.display());
        add_marketplace(&dirs, &url).unwrap();
        remove_marketplace(&dirs, "rm-mp").unwrap();
        assert!(list_marketplaces(&dirs).unwrap().is_empty());
    }

    #[test]
    #[serial_test::serial]
    fn list_marketplaces_returns_added() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_bare_repo_with_manifest("list-mp", None);
        let url = format!("file://{}", repo.display());
        add_marketplace(&dirs, &url).unwrap();
        let list = list_marketplaces(&dirs).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "list-mp");
    }

    /// B1 regression: when manifest.name differs from the URL tail, the
    /// directory must be renamed so the registered key matches the on-disk
    /// path. Otherwise update_marketplace cannot find the working tree.
    #[test]
    #[serial_test::serial]
    fn add_marketplace_canonical_name_differs_from_url_tail() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        // Repo on disk is "url-tail-name", but manifest declares
        // "canonical-name".
        let repo = make_bare_repo_with_manifest(
            "url-tail-name",
            Some(
                r#"{"name":"canonical-name","plugins":[{"name":"canonical-name","source":"./"}]}"#,
            ),
        );
        let url = format!("file://{}", repo.display());
        let info = add_marketplace(&dirs, &url).unwrap();
        assert_eq!(info.name, "canonical-name");

        // Directory must be at marketplaces/canonical-name, not
        // marketplaces/url-tail-name. update_marketplace exercises this:
        // it computes the working directory from the registered key.
        let updated = update_marketplace(&dirs, "canonical-name").unwrap();
        assert_eq!(updated.name, "canonical-name");

        let mp_root = paths::marketplaces_root(dirs.user()).unwrap();
        assert!(mp_root.join("canonical-name").exists());
        assert!(!mp_root.join("url-tail-name").exists());
    }

    /// B2 regression: a manifest whose `name` contains traversal or
    /// separators must be sanitized; the marketplace must land inside
    /// `marketplaces/`, not somewhere else on disk.
    #[test]
    #[serial_test::serial]
    fn add_marketplace_sanitizes_traversal_in_manifest_name() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_bare_repo_with_manifest(
            "evil-source",
            Some(r#"{"name":"../evil","plugins":[{"name":"p","source":"./"}]}"#),
        );
        let url = format!("file://{}", repo.display());
        let info = add_marketplace(&dirs, &url).unwrap();
        // "../evil" -> "---evil" after sanitize_name (3 specials become 3 dashes).
        assert_eq!(info.name, "---evil");

        let mp_root = paths::marketplaces_root(dirs.user()).unwrap();
        assert!(mp_root.join("---evil").exists());
        // Crucially: nothing landed in the parent of mp_root.
        assert!(!mp_root.parent().unwrap().join("evil").exists());
    }
}
