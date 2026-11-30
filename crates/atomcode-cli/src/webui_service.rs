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
//! every `@latest` and disappears on `npm cache clean`.
//!
//! Design: docs/plans/2026-11-30-webui-resident-service.md

use atomcode_config::distribution::{HOME_ENV, WEBUI_PORT};
use atomcode_schedule::login_agent::{self, AgentSpec};
use atomcode_schedule::os::InstallState;
use std::path::PathBuf;
use std::time::Duration;

const AGENT_NAME: &str = "webui";

/// Environment the service starts with. A login agent on macOS/Linux gets a
/// bare `PATH`, which would leave the agent's shell without the user's tools.
/// Proxy variables are left out on purpose: they may carry credentials, and
/// the agent definition is a world-readable file.
const PASSED_ENV: &[&str] = &["PATH", HOME_ENV, "LANG", "LC_ALL"];

/// Shown when `atomcode webui` opens the resident server instead of starting
/// one: the resident server is loopback-only and has no relay.
pub const RESIDENT_NO_RELAY_HINT: &str =
    "常驻服务只能本机访问，不提供手机扫码；需要扫码时另开一个前台的：atomcode webui --port 13458";

/// Shown under a foreground `atomcode webui`.
pub const FOREGROUND_HINT: &str =
    "关闭此窗口 WebUI 就会停止；想让它常驻后台、开机登录后自动运行：atomcode webui --install-service";

fn service_dir() -> PathBuf {
    atomcode_coding::config::product_dirs_from_env()
        .user()
        .join("service")
}

fn binary_path() -> PathBuf {
    service_dir().join("bin").join(if cfg!(windows) {
        "atomcode.exe"
    } else {
        "atomcode"
    })
}

fn config_path() -> PathBuf {
    service_dir().join("webui.json")
}

fn log_path() -> PathBuf {
    service_dir().join("webui.log")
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
    // Windows has no service manager here: the `Run` entry starts a launcher
    // that spawns the server without a console window and exits.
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
    let env = PASSED_ENV
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|v| (key.to_string(), v)))
        .collect();
    AgentSpec {
        program,
        args,
        env,
        working_dir: working_dir(),
        log: log_path(),
    }
}

/// A WebUI server that answered as ours with the token it published.
pub struct Resident {
    pub port: u16,
    pub token: String,
}

impl Resident {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/?token={}", self.port, self.token)
    }

    /// Open the browser on it (unless `open` is false) and say what happened.
    pub fn open(&self, open: bool) -> String {
        let url = self.url();
        if !open {
            format!("WebUI 常驻服务运行中：{url}")
        } else if atomcode_auth::oauth::open_browser(&url).is_ok() {
            format!("已在浏览器打开常驻运行的 WebUI：{url}")
        } else {
            format!("WebUI 常驻服务运行中，请在浏览器打开：{url}")
        }
    }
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

/// The server on `127.0.0.1:port`, if it is ours and accepts the token in
/// the daemon token file. A stale file (crashed server, someone else on the
/// port) reads as nothing.
pub async fn discover(port: u16) -> Option<Resident> {
    let file = atomcode_daemon::read_daemon_token_file(port)?;
    probe(&format!("http://127.0.0.1:{port}"), &file.token)
        .await
        .then_some(Resident {
            port,
            token: file.token,
        })
}

/// Ours means: an API route refuses a request without the token and serves
/// one with it. `/health` is not used here: its first call hashes the
/// server's own executable, which takes seconds on a large binary.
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

/// Ask the server on `port` to shut down and wait until the port is free.
/// Returns whether one was running.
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
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    true
}

/// Kill processes running the service's copy of the binary, other than this
/// one. The fallback when a server cannot be asked to stop (no token file, or
/// it does not answer): on Windows a running copy keeps the file locked.
fn kill_service_processes() -> usize {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let Ok(target) = std::fs::canonicalize(binary_path()) else {
        return 0;
    };
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::new().with_exe(UpdateKind::Always),
    );
    let me = sysinfo::get_current_pid().ok();
    sys.processes()
        .iter()
        .filter(|(pid, _)| Some(**pid) != me)
        .filter(|(_, p)| {
            p.exe()
                .and_then(|exe| std::fs::canonicalize(exe).ok())
                .is_some_and(|exe| exe == target)
        })
        .filter(|(_, p)| p.kill())
        .count()
}

/// Start `program` as the WebUI server, detached, without a console window.
/// Windows only needs this (the `Run` entry and the installer use it); a
/// service manager starts it elsewhere.
pub fn spawn_resident(program: &std::path::Path, port: u16) -> std::io::Result<()> {
    if let Some(dir) = log_path().parent() {
        std::fs::create_dir_all(dir)?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())?;
    let mut cmd = std::process::Command::new(program);
    cmd.args(daemon_args(port))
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
    if std::fs::canonicalize(&current).ok() == std::fs::canonicalize(&target).ok() {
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
                    anyhow::Error::new(error).context(format!("无法替换 {}", target.display()))
                );
            }
        }
    }
}

/// `atomcode webui --install-service`.
pub async fn install(port: u16, open: bool) -> anyhow::Result<String> {
    // A reinstall replaces the running copy: stop it first so Windows lets go
    // of the executable, and so a changed port does not leave the old one up.
    if let Some(previous) = installed_port() {
        stop(previous).await;
    }
    stop(port).await;
    // Something that is not a resident server holds the port (most often a
    // foreground `atomcode webui`): the service would only fail to bind and
    // be restarted over and over.
    if tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
    {
        anyhow::bail!(
            "端口 {port} 已被占用（可能是正在前台运行的 atomcode webui）。请先关闭它，或用 --port 换一个端口。"
        );
    }

    // Copying, registering and spawning block (file copy with retries,
    // launchctl/systemctl/reg); keep them off the async workers.
    let registered = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        kill_service_processes();
        let program = place_binary()?;
        std::fs::write(config_path(), serde_json::to_string(&Installed { port })?)?;
        let agent = login_agent::current(AGENT_NAME)?;
        agent.install(&agent_spec(program.clone(), port))?;
        if cfg!(windows) {
            spawn_resident(&program, port)?;
        }
        Ok(())
    })
    .await
    .map_err(anyhow::Error::new)
    .and_then(|r| r);
    if let Err(error) = registered {
        // Leave nothing that later reads as an installed service.
        let _ = tokio::task::spawn_blocking(|| {
            if let Ok(agent) = login_agent::current(AGENT_NAME) {
                let _ = agent.uninstall();
            }
            let _ = std::fs::remove_dir_all(service_dir());
        })
        .await;
        return Err(error.context("WebUI 常驻服务安装失败，已撤销"));
    }

    // The server loads its configuration before it publishes the token.
    let mut resident = None;
    for _ in 0..100 {
        resident = discover(port).await;
        if resident.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let Some(resident) = resident else {
        anyhow::bail!(
            "已注册 WebUI 常驻服务，但它没有在 127.0.0.1:{port} 上启动。日志：{}",
            log_path().display()
        );
    };
    Ok(format!(
        "WebUI 已设为常驻服务（登录后自动运行，只能本机访问）。\n{}\n\
         以后运行 `atomcode webui` 会直接打开它；卸载：atomcode webui --uninstall-service",
        resident.open(open)
    ))
}

/// `atomcode webui --uninstall-service`.
pub async fn uninstall() -> anyhow::Result<String> {
    let port = installed_port().unwrap_or(WEBUI_PORT);
    // Unregister first: a service manager would restart a server killed
    // under it, and on macOS/Linux unregistering also stops it. A failure is
    // reported at the end; the server and its files are removed regardless.
    let unregistered = tokio::task::spawn_blocking(|| {
        login_agent::current(AGENT_NAME).and_then(|agent| agent.uninstall())
    })
    .await
    .map_err(anyhow::Error::new)
    .and_then(|r| r);
    if !stop(port).await {
        tokio::task::spawn_blocking(kill_service_processes)
            .await
            .ok();
    }
    let dir = service_dir();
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
                return Err(anyhow::Error::new(error)
                    .context(format!("常驻服务已注销，但无法删除 {}", dir.display())))
            }
        }
    }
    unregistered.map_err(|error| error.context("已停止并删除 WebUI 常驻服务，但注销登录项失败"))?;
    Ok("已卸载 WebUI 常驻服务。".to_string())
}

/// `atomcode webui --service-status` for the server on `port`.
pub async fn status(port: u16) -> String {
    let state =
        tokio::task::spawn_blocking(|| login_agent::current(AGENT_NAME).map(|a| a.status()))
            .await
            .unwrap_or_else(|error| Err(anyhow::Error::new(error)));
    let registered = match state {
        Ok(InstallState::Installed) => "已注册".to_string(),
        Ok(InstallState::Missing) => "未注册".to_string(),
        Ok(InstallState::Unknown(why)) => format!("未知（{why}）"),
        Err(error) => format!("未知（{error}）"),
    };
    let running = match discover(port).await {
        Some(r) => format!(
            "运行中，版本 {}，{}",
            version(port).await.as_deref().unwrap_or("未知"),
            r.url()
        ),
        None => "未运行".to_string(),
    };
    format!(
        "WebUI 常驻服务：{registered}\n端口 {port}：{running}\n程序：{}\n日志：{}",
        binary_path().display(),
        log_path().display()
    )
}

/// For `atomcode uninstall`: remove the service if there is one. Quiet when
/// there is nothing to remove.
pub async fn remove_if_installed() -> Option<String> {
    let registered = tokio::task::spawn_blocking(|| {
        login_agent::current(AGENT_NAME)
            .map(|a| a.status() != InstallState::Missing)
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false);
    if !registered && !service_dir().exists() {
        return None;
    }
    Some(match uninstall().await {
        Ok(message) => message,
        Err(error) => format!("WebUI 常驻服务未能完全卸载：{error:#}"),
    })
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
    async fn a_server_that_accepts_the_published_token_is_ours() {
        let base = fake_server(false).await;
        assert!(probe(&base, "good").await);
    }

    #[tokio::test]
    async fn a_token_the_server_rejects_is_a_stale_file() {
        let base = fake_server(false).await;
        assert!(!probe(&base, "old").await);
    }

    #[tokio::test]
    async fn another_program_on_the_port_is_not_ours() {
        // A server that serves anyone proves nothing about the token.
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
    fn no_credential_bearing_variable_is_written_into_the_agent() {
        for key in PASSED_ENV {
            assert!(!key.to_ascii_lowercase().contains("proxy"), "{key}");
            assert!(!key.to_ascii_lowercase().contains("key"), "{key}");
            assert!(!key.to_ascii_lowercase().contains("token"), "{key}");
        }
    }
}
