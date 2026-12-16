//! `atomcode webui` as a per-user resident service.
//!
//! The resident server is the existing `atomcode daemon` on the WebUI port:
//! it binds 127.0.0.1 on the exact port (no scanning), keeps its token in
//! memory for its own lifetime and publishes it in the 0600 daemon token file.
//! This module registers that command as a login agent, finds a running one,
//! and opens the browser on it. The token is never stored anywhere else.
//!
//! The service runs a copy of the binary under the product directory: a
//! binary run through `npx` lives in the npm cache, whose path changes with
//! every `@latest` and disappears on `npm cache clean`. That copy is also how
//! the service is told apart from any other daemon (an IDE's, one started by
//! hand): the process that published the token runs it.
//!
//! Design: docs/plans/2026-11-30-webui-resident-service.md

use atomcode_config::distribution::{HOME_ENV, WEBUI_PORT};
use atomcode_i18n::product::{t, Msg};
use atomcode_schedule::login_agent::{self, AgentSpec};
use atomcode_schedule::os::InstallState;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Environment the service starts with, besides [`HOME_ENV`] (always set to
/// the product directory the installer used). A login agent on macOS/Linux
/// gets a bare `PATH`, which would leave the agent's shell without the user's
/// tools. Proxy variables are left out on purpose: they may carry
/// credentials, and the agent definition is a world-readable file.
const PASSED_ENV: &[&str] = &["PATH", "LANG", "LC_ALL"];

/// How long a server gets to exit on `/shutdown` before it is killed. An open
/// event stream keeps a daemon alive after it stopped listening.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Shown when `atomcode webui` opens the resident server instead of starting
/// one: the resident server is loopback-only and has no relay.
pub fn resident_no_relay_hint() -> String {
    t(Msg::WebuiResidentNoRelay).into_owned()
}

/// Shown under a foreground `atomcode webui`.
pub fn foreground_hint() -> String {
    t(Msg::WebuiForegroundHint).into_owned()
}

/// The product directory, made absolute: a relative `ATOMCODE_HOME` is taken
/// from the current directory. The service starts somewhere else (the home
/// directory) and other processes run from other directories, so neither the
/// path written into the service nor the lock name may stay relative.
fn user_dir() -> PathBuf {
    let user = atomcode_coding::config::product_dirs_from_env()
        .user()
        .to_path_buf();
    std::path::absolute(&user).unwrap_or(user)
}

fn service_dir_in(user: &Path) -> PathBuf {
    user.join("service")
}

fn service_dir() -> PathBuf {
    service_dir_in(&user_dir())
}

fn binary_path() -> PathBuf {
    service_dir().join("bin").join(if cfg!(windows) {
        "atomcode.exe"
    } else {
        "atomcode"
    })
}

/// The previous binary, kept while a reinstall has not yet come up.
/// The product directory a service binary belongs to: the binary sits at
/// `<product>/service/bin/<exe>`. `None` for a binary anywhere else.
pub fn home_of(binary: &Path) -> Option<PathBuf> {
    let bin = binary.parent()?;
    let service = bin.parent()?;
    (bin.file_name()? == "bin" && service.file_name()? == "service")
        .then(|| service.parent().map(Path::to_path_buf))
        .flatten()
}

/// The login item of this product directory: `webui-<hash of the directory>`.
/// The binary and the token live in the product directory, so the login item
/// (and the lock, named after it) belong to it too; installs for two
/// directories never touch each other's. (Two on the same port: the second
/// one's port check refuses.)
fn agent_name() -> String {
    agent_name_for(&user_dir())
}

fn agent_name_for(user: &Path) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(canonical_lenient(user).to_string_lossy().as_bytes());
    let short: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("webui-{short}")
}

/// `path` with its deepest existing ancestor canonicalized and the rest
/// appended as written: the same before and after a first install creates
/// the directory (plain `canonicalize` fails until it exists).
fn canonical_lenient(path: &Path) -> PathBuf {
    // A relative path would canonicalize to an absolute one only once it
    // exists; anchor it first.
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let path = absolute.as_path();
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            return missing.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn agent(name: &str) -> anyhow::Result<Box<dyn login_agent::LoginAgent + Send + Sync>> {
    login_agent::current(name)
}

/// The fixed name builds before 7a132bb2c gave the login item.
const LEGACY_AGENT_NAME: &str = "webui";

fn legacy_agent() -> anyhow::Result<Box<dyn login_agent::LoginAgent + Send + Sync>> {
    login_agent::current(LEGACY_AGENT_NAME)
}

/// The definition of the login item an earlier build registered under the
/// fixed name, if it runs this product directory's service binary; one that
/// runs another program is not ours and is left alone. A failed read, or a
/// definition whose program cannot be read off it, is an error, never
/// "none": it may be ours, and every caller stops before changing anything.
/// Blocking.
fn legacy_item() -> anyhow::Result<Option<String>> {
    legacy_item_in(legacy_agent()?.as_ref(), &binary_path())
}

fn legacy_item_in(
    agent: &(dyn login_agent::LoginAgent + Send + Sync),
    binary: &Path,
) -> anyhow::Result<Option<String>> {
    let Some(saved) = agent.saved()? else {
        return Ok(None);
    };
    let program = agent.program_of(&saved).ok_or_else(|| {
        anyhow::anyhow!(t(Msg::WebuiLegacyItemUnreadable {
            name: LEGACY_AGENT_NAME,
        }))
    })?;
    Ok(same_file(&program, binary).then_some(saved))
}

/// Whether two paths name the same file. Compared canonically; a path that
/// no longer exists (an uninstall half done) is compared as written.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => canonical_lenient(a) == canonical_lenient(b),
    }
}

fn lock_path(name: &str) -> PathBuf {
    // Outside the product directory: `atomcode uninstall` deletes that while
    // it holds the lock, and Windows cannot delete an open file.
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("atomcode-{name}.lock"))
}

/// Held for a whole install or uninstall, or by `atomcode uninstall` for its
/// whole run. They share the binary, its backup, `webui.json` and the login
/// item, so two at once would undo each other.
/// It also fixes the login item's name for the operation, decided once
/// before the lock is taken.
pub struct OperationLock {
    _file: std::fs::File,
    name: String,
}

pub fn lock_operation() -> anyhow::Result<OperationLock> {
    let name = agent_name();
    lock_operation_at(&lock_path(&name), name)
}

fn lock_operation_at(path: &Path, name: String) -> anyhow::Result<OperationLock> {
    use fs2::FileExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    file.try_lock_exclusive()
        .map_err(|_| anyhow::anyhow!(t(Msg::WebuiLockBusy)))?;
    Ok(OperationLock { _file: file, name })
}

fn backup_path() -> PathBuf {
    binary_path().with_extension("prev")
}

fn config_path() -> PathBuf {
    service_dir().join("webui.json")
}

fn log_path_in(user: &Path) -> PathBuf {
    service_dir_in(user).join("webui.log")
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Installed {
    port: u16,
}

/// The port of the installed service, if one was installed.
pub fn installed_port() -> Option<u16> {
    let raw = std::fs::read_to_string(config_path()).ok()?;
    serde_json::from_str::<Installed>(&raw).ok().map(|i| i.port)
}

fn write_installed(port: u16) -> anyhow::Result<()> {
    std::fs::write(config_path(), serde_json::to_string(&Installed { port })?)?;
    Ok(())
}

/// Where the service starts. A login agent otherwise starts in `/` (launchd)
/// or `C:\Windows\System32` (a `Run` entry), which the server would take as
/// its project when no default working directory is configured.
fn working_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(std::env::temp_dir)
}

/// The arguments the service runs with.
fn daemon_args(port: u16) -> Vec<String> {
    vec![
        "daemon".into(),
        "--port".into(),
        port.to_string(),
        "--idle-timeout".into(),
        "0".into(),
        "--client".into(),
        "webui".into(),
    ]
}

fn agent_spec(program: PathBuf, port: u16) -> AgentSpec {
    let user = user_dir();
    // Windows has no service manager here: the `Run` entry starts a launcher
    // that spawns the server without a console window and exits. A `Run`
    // entry carries no environment; the launcher finds the product directory
    // from where the binary sits (see [`home_of`]), which keeps the entry
    // under the 260 characters a `Run` value may hold.
    let args = if cfg!(windows) {
        vec![
            "webui".into(),
            "--resident-launch".into(),
            "--port".into(),
            port.to_string(),
        ]
    } else {
        daemon_args(port)
    };
    let mut env: Vec<(String, String)> = PASSED_ENV
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|v| (key.to_string(), v)))
        .collect();
    env.push((HOME_ENV.to_string(), user.to_string_lossy().into_owned()));
    AgentSpec {
        program,
        args,
        env,
        working_dir: working_dir(),
        log: log_path_in(&user),
    }
}

/// The resident server: it answers with the token it published, and the
/// process that published it runs the service's copy of the binary.
pub struct Resident {
    pub port: u16,
    pub token: String,
    pid: u32,
}

impl Resident {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/?token={}", self.port, self.token)
    }

    /// Open the browser on it (unless `open` is false) and say what happened.
    pub fn open(&self, open: bool) -> String {
        let url = self.url();
        if !open {
            t(Msg::WebuiResidentRunning { url: &url }).into_owned()
        } else if atomcode_auth::oauth::open_browser(&url).is_ok() {
            t(Msg::WebuiResidentOpened { url: &url }).into_owned()
        } else {
            t(Msg::WebuiResidentRunningManually { url: &url }).into_owned()
        }
    }
}

/// Whether process `pid` exists and runs the executable at `binary`.
fn runs_binary(pid: u32, binary: &Path) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let Ok(binary) = std::fs::canonicalize(binary) else {
        return false;
    };
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::new().with_exe(UpdateKind::Always),
    );
    sys.process(pid)
        .and_then(|p| p.exe())
        .and_then(|exe| std::fs::canonicalize(exe).ok())
        .is_some_and(|exe| exe == binary)
}

async fn runs_service_binary(pid: u32) -> bool {
    tokio::task::spawn_blocking(move || runs_binary(pid, &binary_path()))
        .await
        .unwrap_or(false)
}

fn client(timeout: Duration) -> Option<reqwest::Client> {
    reqwest::Client::builder()
        // Loopback only; a configured proxy must not see the token.
        .no_proxy()
        .timeout(timeout)
        .build()
        .ok()
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// The resident server on `127.0.0.1:port`, if there is one. Any other
/// daemon on the port (an IDE's, one started by hand), a stale token file or
/// a server that rejects the token reads as nothing.
pub async fn discover(port: u16) -> Option<Resident> {
    let file = atomcode_daemon::read_daemon_token_file(port)?;
    if !runs_service_binary(file.pid).await {
        return None;
    }
    probe(&format!("http://127.0.0.1:{port}"), &file.token)
        .await
        .then_some(Resident {
            port,
            token: file.token,
            pid: file.pid,
        })
}

/// Serving with this token means: an API route refuses a request without the
/// token and serves one with it. `/health` is not used here: its first call
/// hashes the server's own executable, which takes seconds on a large binary.
async fn probe(base: &str, token: &str) -> bool {
    let Some(client) = client(PROBE_TIMEOUT) else {
        return false;
    };
    let url = format!("{base}/project");
    let status = |request: reqwest::RequestBuilder| async move {
        request.send().await.ok().map(|r| r.status())
    };
    let anonymous = status(client.get(&url)).await;
    if anonymous != Some(reqwest::StatusCode::UNAUTHORIZED) {
        return false;
    }
    status(client.get(&url).bearer_auth(token))
        .await
        .is_some_and(|s| s.is_success())
}

/// The running server's version, for `--service-status`. Bounded: the
/// first `/health` of a server hashes its executable.
async fn version(port: u16) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Health {
        version: String,
    }
    client(Duration::from_secs(5))?
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
        .ok()?
        .json::<Health>()
        .await
        .ok()
        .map(|h| h.version)
}

async fn port_in_use(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
}

/// Wait up to `limit` for the resident process to be gone.
async fn exited(pid: u32, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if !runs_service_binary(pid).await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Stop the resident server on `port`. Returns whether one was found and its
/// process has exited; a server that is not the resident one is never
/// touched. The port closing is not enough: a daemon stops listening first
/// and keeps running while an event stream is open, and on Windows the
/// running process keeps its executable locked.
async fn stop(port: u16) -> bool {
    let Some(resident) = discover(port).await else {
        return false;
    };
    if let Some(client) = client(PROBE_TIMEOUT) {
        let _ = client
            .post(format!("http://127.0.0.1:{port}/shutdown"))
            .bearer_auth(&resident.token)
            .send()
            .await;
    }
    if exited(resident.pid, STOP_GRACE).await {
        return true;
    }
    let pid = resident.pid;
    // Still the service binary (checked just now), so it is ours to kill.
    let _ = tokio::task::spawn_blocking(move || {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
        let pid = Pid::from_u32(pid);
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::new(),
        );
        sys.process(pid).map(|p| p.kill())
    })
    .await;
    exited(resident.pid, STOP_GRACE).await
}

/// End every process running the service's copy of the binary (other than
/// this one) and return once none is left. Covers what [`stop`] cannot: no
/// token file, a server that does not answer. Files are only touched after
/// this succeeds: on Windows a running copy keeps the file locked, on Unix it
/// would keep running from a deleted file. Blocking.
fn end_service_processes() -> anyhow::Result<()> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let Ok(target) = std::fs::canonicalize(binary_path()) else {
        // No binary, nothing can be running it.
        return Ok(());
    };
    let me = sysinfo::get_current_pid().ok();
    let deadline = std::time::Instant::now() + STOP_GRACE;
    let mut sys = System::new();
    loop {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::new().with_exe(UpdateKind::Always),
        );
        let left: Vec<_> = sys
            .processes()
            .iter()
            .filter(|(pid, _)| Some(**pid) != me)
            .filter(|(_, p)| {
                p.exe()
                    .and_then(|exe| std::fs::canonicalize(exe).ok())
                    .is_some_and(|exe| exe == target)
            })
            .collect();
        if left.is_empty() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            let pids: Vec<String> = left.iter().map(|(pid, _)| pid.to_string()).collect();
            anyhow::bail!(t(Msg::WebuiCannotStopProcess {
                binary: &target.display().to_string(),
                pids: &pids.join(", "),
            }));
        }
        for (_, process) in left {
            process.kill();
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Start `program` as the WebUI server, detached, without a console window,
/// with `user` (the product directory) as its home. Windows only needs this
/// (the `Run` entry and the installer use it); a service manager starts it
/// elsewhere.
pub fn spawn_resident(program: &Path, port: u16, user: &Path) -> std::io::Result<()> {
    let log_path = log_path_in(user);
    if let Some(dir) = log_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let mut cmd = std::process::Command::new(program);
    cmd.args(daemon_args(port))
        .env(HOME_ENV, user)
        .current_dir(working_dir())
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP: a hidden console of its
        // own, and no Ctrl+C from the console that launched it.
        cmd.creation_flags(0x0800_0000 | 0x0000_0200);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().map(|_| ())
}

/// Copy the running binary to the service location (atomically), unless the
/// running binary already is that copy.
fn place_binary() -> anyhow::Result<PathBuf> {
    let target = binary_path();
    let current = std::env::current_exe()?;
    if running_the_copy(&current) {
        return Ok(target);
    }
    let dir = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("service directory has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let staged = dir.join(if cfg!(windows) {
        "atomcode.new.exe"
    } else {
        "atomcode.new"
    });
    std::fs::copy(&current, &staged)?;
    // Windows keeps a running executable locked for a moment after exit.
    let mut attempt = 0;
    loop {
        match std::fs::rename(&staged, &target) {
            Ok(()) => return Ok(target),
            Err(_) if attempt < 10 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(300));
            }
            Err(error) => {
                let _ = std::fs::remove_file(&staged);
                return Err(
                    anyhow::Error::new(error).context(t(Msg::WebuiCannotReplace {
                        target: &target.display().to_string(),
                    })),
                );
            }
        }
    }
}

fn running_the_copy(current: &Path) -> bool {
    std::fs::canonicalize(current).ok() == std::fs::canonicalize(binary_path()).ok()
}

/// What a reinstall replaced, to put back if the new service does not come up.
struct Previous {
    /// The port in `webui.json`, if there was one.
    port: Option<u16>,
    /// Whether the previous binary was moved to [`backup_path`]. Not when
    /// the installer runs from the copy itself: then it is unchanged.
    binary_kept: bool,
    /// The login item as it was registered ([`LoginAgent::saved`]). Put back
    /// verbatim: an older binary may need arguments this version no longer
    /// writes.
    ///
    /// [`LoginAgent::saved`]: login_agent::LoginAgent::saved
    login_item: Option<String>,
    /// The fixed-name login item of an earlier build ([`legacy_item`]); it
    /// is unregistered when the new one goes in, and comes back on failure.
    legacy_item: Option<String>,
}

/// Register the service on `port` and start it, replacing the fixed-name
/// login item of an earlier build when there is one. Blocking.
fn register(port: u16, replaces_legacy: bool, name: &str) -> anyhow::Result<()> {
    let program = place_binary()?;
    write_installed(port)?;
    if replaces_legacy {
        // Both would start at login, and the old one by its old arguments.
        legacy_agent()?.uninstall()?;
    }
    agent(name)?.install(&agent_spec(program.clone(), port))?;
    if cfg!(windows) {
        spawn_resident(&program, port, &user_dir())?;
    }
    Ok(())
}

/// Wait for the resident server on `port` to answer. The server loads its
/// configuration before it publishes the token.
async fn ready(port: u16) -> Option<Resident> {
    for _ in 0..100 {
        if let Some(resident) = discover(port).await {
            return Some(resident);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    None
}

/// Undo a failed install: the new registration and binary go; the previous
/// service, if there was one, is registered and started again. Says what
/// state was left.
async fn roll_back(port: u16, previous: Option<Previous>, name: String) -> String {
    stop(port).await;
    let restored = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<u16>> {
        end_service_processes()?;
        let agent = agent(&name)?;
        let Some(previous) = previous else {
            agent.uninstall()?;
            match std::fs::remove_dir_all(service_dir()) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            return Ok(None);
        };
        if previous.binary_kept {
            std::fs::rename(backup_path(), binary_path())?;
        }
        match previous.port {
            Some(port) => write_installed(port)?,
            None => match std::fs::remove_file(config_path()) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            },
        }
        match &previous.login_item {
            Some(item) => agent.restore(item)?,
            None => agent.uninstall()?,
        }
        if let Some(item) = &previous.legacy_item {
            legacy_agent()?.restore(item)?;
        }
        let registered = previous.login_item.is_some() || previous.legacy_item.is_some();
        if let (true, Some(port), true) = (cfg!(windows), previous.port, registered) {
            // A `Run` entry only runs at the next logon; start it now.
            spawn_resident(&binary_path(), port, &user_dir())?;
        }
        Ok(previous.port.filter(|_| registered))
    })
    .await
    .map_err(anyhow::Error::new)
    .and_then(|r| r);
    match restored {
        Ok(None) => t(Msg::WebuiRolledBack).into_owned(),
        Ok(Some(old)) if ready(old).await.is_some() => {
            t(Msg::WebuiRestoredPort { port: old }).into_owned()
        }
        Ok(Some(old)) => t(Msg::WebuiRestoredNotStarted {
            port: old,
            log: &log_path_in(&user_dir()).display().to_string(),
        })
        .into_owned(),
        Err(error) => t(Msg::WebuiRollbackFailed {
            error: &format!("{error:#}"),
        })
        .into_owned(),
    }
}

/// `atomcode webui --install-service`. The service is installed when it
/// answers on `port`; until then anything that goes wrong is undone.
pub async fn install(port: u16, open: bool) -> anyhow::Result<String> {
    if port == 0 {
        anyhow::bail!(t(Msg::WebuiFixedPortRequired));
    }
    let lock = lock_operation()?;
    let name = lock.name.clone();
    let previous_port = installed_port();
    // Taken before anything changes, so a failure can put it back as it was.
    let snapshot_name = name.clone();
    let (login_item, legacy_item) = tokio::task::spawn_blocking(
        move || -> anyhow::Result<(Option<String>, Option<String>)> {
            Ok((agent(&snapshot_name)?.saved()?, legacy_item()?))
        },
    )
    .await
    .map_err(anyhow::Error::new)
    .and_then(|r| r)
    .map_err(|error| error.context(t(Msg::WebuiReadLoginItemFailed)))?;
    // Check the port before touching the running service: a reinstall that
    // cannot bind would otherwise have stopped the old one for nothing.
    let target_is_resident = discover(port).await.is_some();
    if !target_is_resident && port_in_use(port).await {
        anyhow::bail!(t(Msg::WebuiPortInUse { port }));
    }

    // A reinstall replaces the running copy: stop it first so Windows lets go
    // of the executable.
    if let Some(old) = previous_port {
        stop(old).await;
    }
    if target_is_resident {
        stop(port).await;
    }
    let had_binary = binary_path().is_file();
    let existed = previous_port.is_some() || login_item.is_some() || legacy_item.is_some();
    let replaces_legacy = legacy_item.is_some();
    let saved_item = login_item.clone();
    let saved_legacy = legacy_item.clone();
    let prepared = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<Previous>> {
        end_service_processes()?;
        if !existed {
            return Ok(None);
        }
        let current = std::env::current_exe()?;
        let binary_kept = had_binary && !running_the_copy(&current);
        if binary_kept {
            std::fs::rename(binary_path(), backup_path())?;
        }
        Ok(Some(Previous {
            port: previous_port,
            binary_kept,
            login_item: saved_item,
            legacy_item: saved_legacy,
        }))
    })
    .await
    .map_err(anyhow::Error::new)
    .and_then(|r| r);
    let previous = match prepared {
        Ok(previous) => previous,
        Err(error) => {
            // The binary was not moved; bring the old service back up as it was.
            let note = if existed {
                let unchanged = Previous {
                    port: previous_port,
                    binary_kept: false,
                    login_item,
                    legacy_item,
                };
                roll_back(previous_port.unwrap_or(port), Some(unchanged), name).await
            } else {
                String::new()
            };
            return Err(error.context(t(Msg::WebuiInstallFailed { note: &note })));
        }
    };

    let register_name = name.clone();
    let registered =
        tokio::task::spawn_blocking(move || register(port, replaces_legacy, &register_name))
            .await
            .map_err(anyhow::Error::new)
            .and_then(|r| r);
    let outcome = match registered {
        Ok(()) => ready(port).await.ok_or_else(|| {
            anyhow::anyhow!(t(Msg::WebuiNotListening {
                port,
                log: &log_path_in(&user_dir()).display().to_string(),
            }))
        }),
        Err(error) => Err(error),
    };
    match outcome {
        Ok(resident) => {
            let _ = std::fs::remove_file(backup_path());
            Ok(t(Msg::WebuiInstalled {
                opened: &resident.open(open),
            })
            .into_owned())
        }
        Err(error) => {
            let note = roll_back(port, previous, name).await;
            Err(error.context(t(Msg::WebuiInstallFailed { note: &note })))
        }
    }
}

/// `atomcode webui --uninstall-service`.
pub async fn uninstall() -> anyhow::Result<String> {
    let lock = lock_operation()?;
    uninstall_held(&lock).await
}

/// Uninstall while the caller holds the operation lock.
async fn uninstall_held(lock: &OperationLock) -> anyhow::Result<String> {
    let port = installed_port().unwrap_or(WEBUI_PORT);
    // Whether the fixed-name item of an earlier build is ours is settled
    // before anything changes: if it cannot be read, it may still point at
    // the binary, so nothing is removed.
    let legacy = tokio::task::spawn_blocking(legacy_item)
        .await
        .map_err(anyhow::Error::new)
        .and_then(|r| r)
        .map_err(|error| error.context(t(Msg::WebuiReadLegacyItemFailed)))?;
    // Unregister first: a service manager would restart a server killed
    // under it, and on macOS/Linux unregistering also stops it. A failure is
    // reported at the end; the server and its files are removed regardless.
    let name = lock.name.clone();
    let unregistered = tokio::task::spawn_blocking(move || {
        let current = agent(&name).and_then(|agent| agent.uninstall());
        let legacy = match legacy {
            Some(_) => legacy_agent().and_then(|agent| agent.uninstall()),
            None => Ok(()),
        };
        current.and(legacy)
    })
    .await
    .map_err(anyhow::Error::new)
    .and_then(|r| r);
    stop(port).await;
    let dir = service_dir();
    tokio::task::spawn_blocking(end_service_processes)
        .await
        .map_err(anyhow::Error::new)
        .and_then(|r| r)
        .map_err(|error| {
            let login_item = if unregistered.is_ok() {
                t(Msg::WebuiLoginItemUnregistered).into_owned()
            } else {
                t(Msg::WebuiLoginItemNotUnregistered).into_owned()
            };
            error.context(t(Msg::WebuiStillRunning {
                dir: &dir.display().to_string(),
                login_item: &login_item,
            }))
        })?;
    let mut attempt = 0;
    loop {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) if attempt < 10 => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            Err(error) => {
                return Err(
                    anyhow::Error::new(error).context(t(Msg::WebuiCannotRemoveDir {
                        dir: &dir.display().to_string(),
                    })),
                )
            }
        }
    }
    unregistered.map_err(|error| error.context(t(Msg::WebuiUnregisterFailed)))?;
    Ok(t(Msg::WebuiUninstalled).into_owned())
}

/// `atomcode webui --service-status` for the server on `port`.
pub async fn status(port: u16) -> String {
    let state = tokio::task::spawn_blocking(|| agent(&agent_name()).map(|a| a.status()))
        .await
        .unwrap_or_else(|error| Err(anyhow::Error::new(error)));
    let registered = match state {
        Ok(InstallState::Installed) => t(Msg::WebuiStateRegistered).into_owned(),
        Ok(InstallState::Missing) => t(Msg::WebuiStateMissing).into_owned(),
        Ok(InstallState::Unknown(why)) => t(Msg::WebuiStateUnknown { why: &why }).into_owned(),
        Err(error) => t(Msg::WebuiStateUnknown {
            why: &error.to_string(),
        })
        .into_owned(),
    };
    let running = match discover(port).await {
        Some(r) => {
            let version = version(port)
                .await
                .unwrap_or_else(|| t(Msg::WebuiVersionUnknown).into_owned());
            t(Msg::WebuiStatusRunning {
                version: &version,
                url: &r.url(),
            })
            .into_owned()
        }
        None => t(Msg::WebuiStatusNotRunning).into_owned(),
    };
    let legacy = tokio::task::spawn_blocking(legacy_item)
        .await
        .map_err(anyhow::Error::new)
        .and_then(|r| r);
    let registered = match legacy {
        Ok(Some(_)) => t(Msg::WebuiStatusWithLegacyItem {
            registered: &registered,
        })
        .into_owned(),
        Ok(None) => registered,
        Err(error) => t(Msg::WebuiStatusLegacyUnreadable {
            registered: &registered,
            error: &error.to_string(),
        })
        .into_owned(),
    };
    t(Msg::WebuiStatus {
        registered: &registered,
        port,
        running: &running,
        binary: &binary_path().display().to_string(),
        log: &log_path_in(&user_dir()).display().to_string(),
    })
    .into_owned()
}

/// For `atomcode uninstall`: remove the service if there is one. `Ok(None)`
/// when there is nothing to remove. An error means the service may still be
/// registered or running; the caller must not go on deleting the binary and
/// data under it.
pub async fn remove_if_installed(lock: &OperationLock) -> anyhow::Result<Option<String>> {
    let name = lock.name.clone();
    let registered = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
        Ok(agent(&name)?.status() != InstallState::Missing || legacy_item()?.is_some())
    })
    .await
    .map_err(anyhow::Error::new)
    .and_then(|r| r)?;
    if !registered && !service_dir().exists() {
        return Ok(None);
    }
    uninstall_held(lock).await.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A loopback server answering `/project` with 200 for `Bearer good`
    /// and 401 otherwise, or (`open`) with 200 to everything.
    async fn fake_server(open: bool) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                    let (status, body) = if open || request.contains("authorization: bearer good") {
                        ("200 OK", "{}")
                    } else {
                        ("401 Unauthorized", "{}")
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_server_that_accepts_the_published_token_is_serving_it() {
        let base = fake_server(false).await;
        assert!(probe(&base, "good").await);
    }

    #[tokio::test]
    async fn a_token_the_server_rejects_is_a_stale_file() {
        let base = fake_server(false).await;
        assert!(!probe(&base, "old").await);
    }

    #[tokio::test]
    async fn a_server_that_serves_anyone_proves_nothing_about_the_token() {
        let base = fake_server(true).await;
        assert!(!probe(&base, "good").await);
    }

    #[tokio::test]
    async fn nothing_listening_is_not_running() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        assert!(!probe(&format!("http://{addr}"), "good").await);
    }

    #[test]
    fn a_process_is_the_resident_only_when_it_runs_the_service_binary() {
        let me = std::process::id();
        let exe = std::env::current_exe().unwrap();
        assert!(runs_binary(me, &exe));
        // Same process, another binary: an IDE daemon running the installed
        // or npx copy is not the service.
        let other = tempfile::NamedTempFile::new().unwrap();
        assert!(!runs_binary(me, other.path()));
        // No such binary at all (service not installed).
        assert!(!runs_binary(me, Path::new("/nonexistent/atomcode")));
    }

    #[test]
    fn the_service_runs_the_daemon_on_loopback_without_idle_exit() {
        let args = daemon_args(13457);
        assert_eq!(
            args,
            [
                "daemon",
                "--port",
                "13457",
                "--idle-timeout",
                "0",
                "--client",
                "webui"
            ]
        );
    }

    #[test]
    fn the_agent_keeps_the_product_directory_it_was_installed_with() {
        let spec = agent_spec(PathBuf::from("/x/atomcode"), 13457);
        let user = user_dir().to_string_lossy().into_owned();
        assert!(spec.env.contains(&(HOME_ENV.to_string(), user)));
    }

    #[test]
    fn paths_compare_as_the_same_file_through_links_and_once_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("atomcode"), b"").unwrap();
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(same_file(&link.join("atomcode"), &real.join("atomcode")));
        }
        assert!(!same_file(
            &real.join("atomcode"),
            &dir.path().join("other")
        ));
        // Gone from disk: compared as written.
        assert!(same_file(&real.join("gone"), &real.join("gone")));
    }

    #[test]
    fn a_relative_product_directory_names_the_same_lock_before_and_after_it_exists() {
        let dir = tempfile::tempdir().unwrap();
        let relative = Path::new("profile-not-yet");
        let absolute = std::env::current_dir().unwrap().join(relative);
        // As another process would see it, from wherever it runs.
        assert!(canonical_lenient(relative).is_absolute());
        assert_eq!(canonical_lenient(relative), canonical_lenient(&absolute));
        let created = dir.path().join("profile");
        let before = agent_name_for(&created);
        std::fs::create_dir(&created).unwrap();
        assert_eq!(before, agent_name_for(&created));
    }

    /// A login item holding `saved`, whose program reads as `program`.
    struct FakeItem {
        saved: Option<String>,
        program: Option<PathBuf>,
    }

    impl login_agent::LoginAgent for FakeItem {
        fn install(&self, _: &AgentSpec) -> anyhow::Result<()> {
            unreachable!()
        }
        fn saved(&self) -> anyhow::Result<Option<String>> {
            Ok(self.saved.clone())
        }
        fn restore(&self, _: &str) -> anyhow::Result<()> {
            unreachable!()
        }
        fn program_of(&self, _: &str) -> Option<PathBuf> {
            self.program.clone()
        }
        fn uninstall(&self) -> anyhow::Result<()> {
            unreachable!()
        }
        fn status(&self) -> InstallState {
            unreachable!()
        }
    }

    #[test]
    fn an_earlier_login_item_is_absent_ours_another_s_or_undecidable() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("atomcode");
        std::fs::write(&binary, b"").unwrap();
        let item = |program: Option<PathBuf>| FakeItem {
            saved: Some("<plist/>".into()),
            program,
        };
        let none = FakeItem {
            saved: None,
            program: None,
        };
        assert_eq!(legacy_item_in(&none, &binary).unwrap(), None);
        assert_eq!(
            legacy_item_in(&item(Some(binary.clone())), &binary).unwrap(),
            Some("<plist/>".into())
        );
        assert_eq!(
            legacy_item_in(&item(Some(dir.path().join("other"))), &binary).unwrap(),
            None,
            "another configuration's is left alone"
        );
        let undecidable = legacy_item_in(&item(None), &binary);
        assert!(
            undecidable.is_err(),
            "cannot tell is not the same as not ours"
        );
    }

    #[test]
    fn the_identity_does_not_change_when_the_directory_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let base = if cfg!(unix) {
            let link = dir.path().join("link");
            #[cfg(unix)]
            std::os::unix::fs::symlink(&real, &link).unwrap();
            link
        } else {
            real
        };
        let user = base.join("not-yet").join(".product");
        let before = agent_name_for(&user);
        std::fs::create_dir_all(&user).unwrap();
        assert_eq!(before, agent_name_for(&user));
    }

    #[test]
    fn the_login_item_is_named_after_the_product_directory() {
        let name = agent_name();
        assert!(
            name.starts_with("webui-") && name.len() == "webui-".len() + 8,
            "{name}"
        );
        assert_eq!(name, agent_name(), "stable for the same directory");
    }

    #[test]
    fn the_launcher_finds_the_product_directory_from_where_it_sits() {
        // A `Run` entry carries no environment: the Windows launcher reads
        // the product directory off its own path.
        let home = Path::new("/u/custom home");
        let binary = home.join("service").join("bin").join("atomcode.exe");
        assert_eq!(home_of(&binary).as_deref(), Some(home));
        assert_eq!(home_of(Path::new("/usr/local/bin/atomcode")), None);
    }

    #[test]
    fn a_second_install_or_uninstall_waits_its_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.lock");
        let held = lock_operation_at(&path, "webui-test".into()).expect("first takes the lock");
        let second = lock_operation_at(&path, "webui-test".into())
            .err()
            .expect("second one is refused");
        assert!(second.to_string().contains("正在进行"), "{second}");
        drop(held);
        lock_operation_at(&path, "webui-test".into()).expect("free again once the first is done");
    }

    #[test]
    fn no_credential_bearing_variable_is_written_into_the_agent() {
        for key in PASSED_ENV {
            assert!(!key.to_ascii_lowercase().contains("proxy"), "{key}");
            assert!(!key.to_ascii_lowercase().contains("key"), "{key}");
            assert!(!key.to_ascii_lowercase().contains("token"), "{key}");
        }
    }

    #[tokio::test]
    async fn the_resident_service_needs_a_fixed_port() {
        let error = install(0, false).await.err().expect("port 0 is refused");
        assert!(error.to_string().contains("--port 0"), "{error}");
    }
}
