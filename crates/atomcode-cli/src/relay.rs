//! `/app` 要的那个中继客户端:找到它,必要时下载,校验之后给出可执行文件路径。
//!
//! 从 `atomcode-tuix/src/event_loop/commands.rs` 整段搬来(2026-09-23),逐字未改:
//! 去哪儿下载、怎么校验、清单拿不到时退到哪个版本,是这个产品的知识,不该跟着旧界面
//! 一起没掉。要改措辞或改策略另起一条,这一趟只是搬家。

use atomcode_i18n::product::{t as pt, Msg as PMsg};
use atomcode_i18n::screen::{t as tr, Msg as SMsg};
use std::path::{Path, PathBuf};

/// 出问题时告诉人去哪儿自己下载。
const RELEASES_PAGE: &str = "https://gitcode.com/atomgit_atomcode/atomcode-relay-release/releases";
/// 一行装好的脚本。
const INSTALL_SCRIPT: &str =
    "curl -fsSL https://raw.gitcode.com/atomgit_atomcode/atomcode-relay-release/raw/main/scripts/install.sh | sh";

/// Both released and current relay clients accept credentials through the
/// environment. Keep the route and registration secret out of process arguments.
pub(crate) fn relay_command(
    binary: &str,
    ws: &str,
    route: &str,
    daemon: &str,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(binary);
    command
        .args([
            "run",
            "--relay",
            ws,
            "--daemon",
            daemon,
            "--supervise-daemon",
            "false",
        ])
        .env("ATOM_RELAY_TOKEN", route)
        .env_remove("ATOMCODE_APP_RELAY_SECRET")
        .kill_on_drop(true);
    if let Ok(secret) = std::env::var("ATOMCODE_APP_RELAY_SECRET") {
        if !secret.is_empty() {
            command.env("ATOM_RELAY_REGISTER_SECRET", secret);
        }
    }
    command
}

/// Where this launch's diagnostics start in the shared relay log file.
/// The log is appended across restarts (and PID reuse), so a failure must only
/// inspect the slice written by the current client, not stale earlier output.
#[derive(Debug)]
pub(crate) struct RelayLog {
    path: PathBuf,
    start: u64,
}

/// Keep relay diagnostics outside the TUI screen. Each host process and entry
/// point has its own file, so simultaneous App/WebUI tunnels do not mix logs.
pub(crate) fn capture_relay_output(
    command: &mut tokio::process::Command,
    entry: &str,
) -> Option<RelayLog> {
    let path = atomcode_coding::config::product_dirs_from_env()
        .user()
        .join("logs")
        .join(format!("{entry}-relay-{}.log", std::process::id()));
    match open_relay_log(&path) {
        Ok((stdout, stderr, start)) => {
            command.stdout(stdout).stderr(stderr);
            tracing::info!(path = %path.display(), "relay diagnostics enabled");
            Some(RelayLog { path, start })
        }
        Err(error) => {
            // A diagnostic I/O failure must not disable remote access, but it
            // must be visible in the host log (unlike silently discarding it).
            command
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            tracing::warn!(path = %path.display(), %error, "cannot capture relay diagnostics");
            None
        }
    }
}

/// Check the relay process before reporting success to App or WebUI.
/// A dynamic client needing a newer glibc fails before its own CLI gets to
/// report anything useful; surface that root cause and the log path instead.
pub(crate) fn check_relay_running(
    child: &mut tokio::process::Child,
    log: Option<&RelayLog>,
) -> Result<(), String> {
    match child.try_wait() {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(relay_exit_error(log)),
        Err(error) => {
            tracing::warn!(%error, "cannot check relay process");
            Err(pt(PMsg::RelayClientStartFailed).into_owned())
        }
    }
}

fn relay_exit_error(log: Option<&RelayLog>) -> String {
    let Some(log) = log else {
        return pt(PMsg::RelayClientExited { log: "" }).into_owned();
    };
    let log_path = log.path.display().to_string();
    let text = read_log_since(&log.path, log.start);
    let symbols = glibc_missing_symbols(&text);
    if symbols.is_empty() {
        pt(PMsg::RelayClientExited { log: &log_path }).into_owned()
    } else {
        pt(PMsg::RelayGlibcMissing {
            symbols: &symbols,
            log: &log_path,
        })
        .into_owned()
    }
}

/// Read only the part of the log written by this launch. Subprocess output is
/// not guaranteed to be UTF-8, so decode lossily instead of failing the whole
/// diagnostic on one stray byte.
fn read_log_since(path: &Path, start: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot open relay diagnostics");
            return String::new();
        }
    };
    // A reused tunnel may have logged for days. Limit both the initial seek
    // and the read itself in case another process keeps appending.
    const LIMIT: u64 = 64 * 1024;
    let end = match file.metadata() {
        Ok(meta) => meta.len(),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot stat relay diagnostics");
            return String::new();
        }
    };
    let start = start.max(end.saturating_sub(LIMIT));
    if let Err(error) = file.seek(SeekFrom::Start(start)) {
        tracing::warn!(path = %path.display(), %error, "cannot seek relay diagnostics");
        return String::new();
    }
    let mut bytes = Vec::new();
    if let Err(error) = file.take(end.saturating_sub(start)).read_to_end(&mut bytes) {
        tracing::warn!(path = %path.display(), %error, "cannot read relay diagnostics");
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn glibc_missing_symbols(log: &str) -> String {
    let mut symbols = Vec::new();
    for line in log.lines().filter(|line| line.contains("not found")) {
        for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))) {
            let token = token.trim_end_matches('.');
            let Some(version) = token.strip_prefix("GLIBC_") else {
                continue;
            };
            // Never echo arbitrary client output into a diagnostic.
            if version.len() <= 16
                && version.contains('.')
                && version
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                && !symbols.contains(&token)
            {
                symbols.push(token);
                if symbols.len() == 16 {
                    return symbols.join(", ");
                }
            }
        }
    }
    symbols.join(", ")
}

fn open_relay_log(path: &std::path::Path) -> std::io::Result<(std::fs::File, std::fs::File, u64)> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut log = options.open(path)?;
    let start = log.metadata()?.len();
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    writeln!(log, "\n--- relay started at unix {started} ---")?;
    Ok((log.try_clone()?, log, start))
}

/// 中继客户端 oss 下载地址。
/// 对应 gitcode.com/atomgit_atomcode/atomcode-relay-release 仓库的 Release。
const RELAY_CLIENT_DOWNLOAD_BASE: &str =
    "https://gitcode.com/atomgit_atomcode/atomcode-relay-release/releases/download";

/// relay-client 版本清单地址。
const RELAY_MANIFEST_URL: &str =
    "https://raw.gitcode.com/atomgit_atomcode/atomcode-relay-release/raw/main/relay-latest.json";

/// 兜底版本号（远端清单获取失败时使用，与 release 版本保持一致）。
const FALLBACK_RELAY_VERSION: &str = "v0.1.0";

/// 兜底版本的 sha256 和 size（远端清单获取失败时使用）。
/// 各平台值从 relay-latest.json 同步。
const FALLBACK_BINARIES: &[(&str, &str, u64)] = &[
    (
        "aarch64-macos",
        "a3eb823821cc29526371aa11f0f03f08e0fe9089300d3d7e81b19d0d848ca78a",
        4577584,
    ),
    (
        "x86_64-macos",
        "eb77bd0e6f46ec6dbe8f7dcbafe814d3d0992ca26e5c6b05182349aa6f59ad03",
        4916448,
    ),
    (
        "x86_64-linux",
        "37725dfd94ab58efe619b6f8e087db40c9a456b6d87c075c409c9a2ce83e0e94",
        5263216,
    ),
    (
        "aarch64-linux",
        "e63d374daf27f7743fc28624bdd4fcfae04d011566bd42175291df5f4abcbd7d",
        4661464,
    ),
    (
        "ohos-arm64",
        "a5082c219aaea7114758774b9c9e4924c84c9fb16b39fe9f92e6c7ab083d0744",
        4646656,
    ),
    (
        "x86_64-win",
        "9819fad219bb743af036a134ff903de8c2469bcffe7a655548c2229edb5f398e",
        5683344,
    ),
];

/// relay-client 版本清单结构。
#[derive(serde::Deserialize)]
struct RelayManifest {
    version: String,
    binaries: std::collections::BTreeMap<String, RelayBinaryEntry>,
}

#[derive(serde::Deserialize)]
struct RelayBinaryEntry {
    sha256: String,
    size: u64,
}

// Refreshing OAuth may perform blocking network I/O. Keep it off the async
// worker so a startup deadline can still interrupt the caller.
async fn relay_auth_token() -> Result<String, String> {
    let user = atomcode_coding::config::product_dirs_from_env()
        .user()
        .to_path_buf();
    tokio::task::spawn_blocking(move || atomcode_auth::oauth::get_valid_token(&user))
        .await
        .map_err(|_| tr(SMsg::RelayNeedsLogin).into_owned())?
        .map_err(|_| tr(SMsg::RelayNeedsLogin).into_owned())
}

/// 获取 relay-client 远端版本清单。
async fn fetch_relay_manifest() -> Result<RelayManifest, String> {
    let token = relay_auth_token().await?;

    let client = atomcode_auth::trust::apply_async(reqwest::Client::builder())
        .user_agent(concat!("atomcode/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| {
            pt(PMsg::CliHttpClient {
                error: &e.to_string(),
            })
            .into_owned()
        })?;

    let resp = client
        .get(RELAY_MANIFEST_URL)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {}", token))
        .send()
        .await
        .map_err(|e| {
            pt(PMsg::CliFetchingManifest {
                error: &e.to_string(),
            })
            .into_owned()
        })?;

    if !resp.status().is_success() {
        return Err(pt(PMsg::CliFetchingManifestHttp {
            status: &resp.status().as_u16().to_string(),
        })
        .into_owned());
    }

    let body = resp.text().await.map_err(|e| {
        pt(PMsg::CliReadingManifest {
            error: &e.to_string(),
        })
        .into_owned()
    })?;
    let manifest: RelayManifest = serde_json::from_str(&body).map_err(|e| {
        pt(PMsg::CliParsingManifest {
            error: &e.to_string(),
        })
        .into_owned()
    })?;

    Ok(manifest)
}

/// 检测当前平台对应的目标标识，用于构建下载文件名。
/// 格式：{arch}-{os}，与 Release 实际文件名一致。
fn relay_client_target() -> &'static str {
    // HarmonyOS / OpenHarmony 在运行时 OS 显示为 "linux"，
    // 用编译时 cfg 区分
    #[cfg(target_env = "ohos")]
    {
        return match std::env::consts::ARCH {
            "aarch64" | "arm64" => "ohos-arm64",
            _ => "unknown",
        };
    }
    #[cfg(not(target_env = "ohos"))]
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-macos",
        ("macos", "x86_64") => "x86_64-macos",
        ("linux", "x86_64") => "x86_64-linux",
        ("linux", "aarch64") => "aarch64-linux",
        // Termux: the static Linux client runs on Android's kernel, as it did
        // before atomcode itself moved to the Android build.
        ("android", "aarch64") => "aarch64-linux",
        ("windows", "x86_64") => "x86_64-win",
        _ => "unknown",
    }
}

/// 根据平台名构建下载文件名（含版本号，Windows 加 .exe 后缀）。
fn relay_client_filename(target: &str, version: &str) -> String {
    if target.starts_with("x86_64-win") {
        format!("atomcode-relay-client-{}-{}.exe", version, target)
    } else {
        format!("atomcode-relay-client-{}-{}", version, target)
    }
}

/// 字节数组转小写 hex 字符串。
fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

/// 解析 semver 版本号 `vMAJOR.MINOR.PATCH`，返回 (major, minor, patch)。
/// 无法解析时返回 None。
fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().strip_prefix('v')?.split('-').next()?;
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ))
}

/// 判断 latest 是否比 current 新（semver 比较）。
fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => latest.trim() != current.trim(),
    }
}

/// 解析 relay-client 二进制路径。优先级：
/// 1. `ATOMCODE_RELAY_CLIENT_BIN` 环境变量 —— 开发者/特殊部署覆盖。
/// 2. 与 atomcode 自身可执行文件同目录 —— 安装包捆绑分发。
fn resolve_relay_client_bin() -> Option<String> {
    // 1) 显式环境变量覆盖（非空才采纳）。
    if let Ok(p) = std::env::var("ATOMCODE_RELAY_CLIENT_BIN") {
        if !p.is_empty() && std::path::Path::new(&p).is_file() {
            return Some(p);
        }
    }

    // 2) 与自身同目录。Windows 带 .exe 后缀；命中文件才返回绝对路径。
    let exe_name = if cfg!(windows) {
        "atomcode-relay-client.exe"
    } else {
        "atomcode-relay-client"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(sibling) = exe.parent().map(|dir| dir.join(exe_name)) {
            if sibling.is_file() {
                return Some(sibling.to_string_lossy().into_owned());
            }
        }
    }

    None
}

/// relay-client 的缓存目录：`$ATOMCODE_HOME/bin`。
///
/// 走 `Config::config_dir()` 而不是硬拼 `~/.atomcode`：设了 `$ATOMCODE_HOME`
/// 时,下载的二进制本该和其它数据落在同一棵树里 —— 否则 `uninstall` 扫不到它,
/// 而且提示语指的目录和实际写入的目录会对不上。
fn relay_client_cache_dir() -> PathBuf {
    atomcode_config::config::Config::config_dir().join("bin")
}

/// 确保 relay-client 二进制可用。
/// 显式路径和随包客户端优先。仅自动更新带版本记录的托管缓存。
pub async fn ensure_relay_client_bin() -> Result<String, String> {
    // 先尝试环境变量和同目录
    if let Some(bin) = resolve_relay_client_bin() {
        return Ok(bin);
    }

    let bare_name = if cfg!(windows) {
        "atomcode-relay-client.exe"
    } else {
        "atomcode-relay-client"
    };

    let cache_dir = relay_client_cache_dir();
    let cache_path = cache_dir.join(bare_name);
    let version_path = cache_dir.join(".version");

    let disabled = std::env::var("ATOMCODE_RELAY_CLIENT_SKIP_DOWNLOAD").is_ok_and(|v| v == "1");
    if cache_path.is_file() {
        // A running Windows client can prevent replacement. The old executable
        // stays usable on any update failure, including a slow/offline network.
        if !disabled && relay_client_target() != "unknown" {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(6),
                refresh_cached_client(&cache_path, &version_path),
            )
            .await;
        }
        return Ok(cache_path.to_string_lossy().into_owned());
    }

    if disabled {
        return Err(tr(SMsg::RelayDownloadOff {
            dir: &cache_dir.display().to_string(),
        })
        .into_owned());
    }

    // 检测平台
    let target = relay_client_target();
    if target == "unknown" {
        return Err(tr(SMsg::RelayUnsupportedPlatform {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            dir: &cache_dir.display().to_string(),
        })
        .into_owned());
    }

    // 6) 获取远端版本清单（含最新版本号 + sha256）
    let manifest = fetch_relay_manifest().await;
    let manifest = match manifest {
        Ok(m) => m,
        Err(_) => {
            // 构造兜底 manifest
            let mut fallback_binaries = std::collections::BTreeMap::new();
            for (platform, sha256, size) in FALLBACK_BINARIES {
                fallback_binaries.insert(
                    platform.to_string(),
                    RelayBinaryEntry {
                        sha256: sha256.to_string(),
                        size: *size,
                    },
                );
            }
            RelayManifest {
                version: FALLBACK_RELAY_VERSION.to_string(),
                binaries: fallback_binaries,
            }
        }
    };

    install_client(&manifest, target, &cache_path, &version_path).await
}

fn managed_version(path: &std::path::Path) -> Option<String> {
    let version = std::fs::read_to_string(path).ok()?;
    parse_version(&version)?;
    Some(version.trim().to_owned())
}

async fn refresh_cached_client(
    cache: &std::path::Path,
    version: &std::path::Path,
) -> Result<(), String> {
    use fs2::FileExt;
    let Some(current) = managed_version(version) else {
        return Ok(());
    };
    let checked = version.with_file_name(".relay-checked");
    if checked
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age.as_secs() < 6 * 3600)
    {
        return Ok(());
    }
    // App and WebUI can launch at the same time. Never queue a launch behind
    // another process downloading the same update.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(version.with_file_name(".relay-update.lock"))
        .map_err(|e| e.to_string())?;
    if FileExt::try_lock_exclusive(&lock).is_err() {
        return Ok(());
    }
    let manifest = fetch_relay_manifest().await?;
    if is_newer_version(&manifest.version, &current) {
        install_client(&manifest, relay_client_target(), cache, version).await?;
    }
    let _ = std::fs::write(checked, b"");
    Ok(())
}

async fn install_client(
    manifest: &RelayManifest,
    target: &str,
    cache_path: &std::path::Path,
    version_path: &std::path::Path,
) -> Result<String, String> {
    if parse_version(&manifest.version).is_none()
        || !manifest
            .version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return Err(pt(PMsg::CliInvalidRelayReleaseVersion).into());
    }
    if cache_path.is_file()
        && !managed_version(version_path).is_some_and(|v| is_newer_version(&manifest.version, &v))
    {
        return Ok(cache_path.to_string_lossy().into_owned());
    }
    let cache_dir = cache_path.parent().expect("client cache directory");
    // 8) 获取当前平台的 binary entry
    let entry = match manifest.binaries.get(target) {
        Some(e) => e,
        None => {
            return Err(pt(PMsg::CliReleaseNoBinary {
                version: &manifest.version.to_string(),
                target: &target.to_string(),
            })
            .into_owned());
        }
    };

    // 9) 自动下载 + SHA256 校验
    let filename = relay_client_filename(target, &manifest.version);
    let url = format!(
        "{}/{}/{}",
        RELAY_CLIENT_DOWNLOAD_BASE, manifest.version, filename
    );

    let download_result = download_relay_client(&url, cache_path, &entry.sha256, entry.size).await;

    match download_result {
        Ok(()) => {
            // 写入缓存版本号
            let _ = std::fs::write(version_path, manifest.version.as_bytes());
            Ok(cache_path.to_string_lossy().into_owned())
        }
        Err(e) => {
            let msg = tr(SMsg::RelayDownloadFailed {
                error: &e.to_string(),
                dir: &cache_dir.display().to_string(),
                releases: RELEASES_PAGE,
                install: INSTALL_SCRIPT,
            })
            .into_owned();
            Err(msg)
        }
    }
}

/// 从指定 URL 下载 relay-client 二进制到缓存路径。
/// 使用 GitCode OAuth token 进行鉴权，下载完成后校验 SHA256 和文件大小。
async fn download_relay_client(
    url: &str,
    dest: &std::path::Path,
    expected_sha256: &str,
    expected_size: u64,
) -> Result<(), String> {
    // 确保缓存目录存在
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            pt(PMsg::CliCreatingCacheDirectory {
                error: &e.to_string(),
            })
            .into_owned()
        })?;
    }

    // 获取 GitCode OAuth token（用户需先 /login）
    let token = relay_auth_token().await?;

    // 构建 HTTP 客户端 + 添加鉴权头
    let client = atomcode_auth::trust::apply_async(reqwest::Client::builder())
        .user_agent(concat!("atomcode/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| {
            pt(PMsg::CliHttpClient {
                error: &e.to_string(),
            })
            .into_owned()
        })?;

    let resp = client
        .get(url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {}", token))
        .send()
        .await
        .map_err(|e| {
            pt(PMsg::CliDownloadRequest {
                error: &e.to_string(),
            })
            .into_owned()
        })?;

    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(tr(SMsg::RelayNeedsLogin).into_owned());
    }
    if !resp.status().is_success() {
        return Err(pt(PMsg::CliDownloadHttpNoSuchReleaseNo {
            status: &resp.status().as_u16().to_string(),
        })
        .into_owned());
    }

    save_relay_download(resp, dest, expected_sha256, expected_size).await
}

async fn save_relay_download(
    resp: reqwest::Response,
    dest: &std::path::Path,
    expected_sha256: &str,
    expected_size: u64,
) -> Result<(), String> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    // SHA256 计算
    use sha2::{Digest, Sha256};

    // 流式下载 + SHA256 累积
    // An interrupted download must never become an executable cache hit.
    // Keep this guard alive until the verified file is atomically published.
    let pending = PendingDownload(dest.with_extension(format!("{}.part", uuid::Uuid::new_v4())));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending.0)
        .await
        .map_err(|e| {
            pt(PMsg::CliCreatingFile {
                error: &e.to_string(),
            })
            .into_owned()
        })?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            pt(PMsg::CliReadingDownload {
                error: &e.to_string(),
            })
            .into_owned()
        })?;
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(|e| {
            pt(PMsg::CliWritingFile {
                error: &e.to_string(),
            })
            .into_owned()
        })?;
        written += chunk.len() as u64;
    }
    file.flush().await.map_err(|e| {
        pt(PMsg::CliFlushingFile {
            error: &e.to_string(),
        })
        .into_owned()
    })?;
    drop(file);

    // 校验文件大小
    if expected_size > 0 && written != expected_size {
        return Err(pt(PMsg::CliSizeMismatchExpectedBytesGot {
            expected_size: &expected_size.to_string(),
            written: &written.to_string(),
        })
        .into_owned());
    }

    // 校验 SHA256
    let got = hex_encode(&hasher.finalize());
    if !got.eq_ignore_ascii_case(expected_sha256) {
        return Err(pt(PMsg::CliSha256MismatchExpectedGot {
            expected_sha256: &expected_sha256.to_string(),
            got: &got.to_string(),
        })
        .into_owned());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&pending.0, std::fs::Permissions::from_mode(0o755))
            .await
            .map_err(|e| {
                pt(PMsg::CliMakingVerifiedDownloadExecutable {
                    error: &e.to_string(),
                })
                .into_owned()
            })?;
    }
    tokio::fs::rename(&pending.0, dest).await.map_err(|e| {
        pt(PMsg::CliPublishingVerifiedDownload {
            error: &e.to_string(),
        })
        .into_owned()
    })?;
    Ok(())
}

/// Synchronous cleanup also runs when an async download is dropped on timeout.
struct PendingDownload(PathBuf);
impl Drop for PendingDownload {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod download_tests {
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn relay_cache_never_downgrades_or_overwrites_an_unmanaged_client() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("client");
        let version = dir.path().join(".version");
        std::fs::write(&cache, b"working").unwrap();
        let manifest = RelayManifest {
            version: "v0.1.1".into(),
            binaries: Default::default(),
        };
        for current in ["", "custom", "v0.1.1", "v0.2.0", "v0.1.0"] {
            std::fs::write(&version, current).unwrap();
            // Only the old managed version attempts to resolve the missing artifact.
            let result = install_client(&manifest, "fixture", &cache, &version).await;
            assert_eq!(result.is_err(), current == "v0.1.0");
            assert_eq!(std::fs::read(&cache).unwrap(), b"working");
            assert_eq!(std::fs::read_to_string(&version).unwrap(), current);
        }
    }

    #[test]
    fn relay_diagnostics_preserve_both_streams_across_restarts() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs/app-relay.log");
        for _ in 0..2 {
            let (mut stdout, mut stderr, _) = super::open_relay_log(&path).unwrap();
            writeln!(stdout, "connected").unwrap();
            writeln!(stderr, "reconnecting").unwrap();
        }
        let log = std::fs::read_to_string(&path).unwrap();
        assert_eq!(log.matches("relay started at unix").count(), 2);
        assert_eq!(log.lines().filter(|line| *line == "connected").count(), 2);
        assert_eq!(
            log.lines().filter(|line| *line == "reconnecting").count(),
            2
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn response(complete: bool) -> (reqwest::Response, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            socket.read(&mut request).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n")
                .await
                .unwrap();
            if complete {
                socket.write_all(b"data").await.unwrap();
            } else {
                std::future::pending::<()>().await;
            }
        });
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap();
        (response, server)
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn interrupted_body_does_not_publish_an_executable_cache_file() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("client");
        let (response, server) = response(false).await;
        assert!(tokio::time::timeout(
            std::time::Duration::from_secs(1),
            save_relay_download(response, &dest, "unused", 4)
        )
        .await
        .is_err());
        assert!(!dest.exists());
        server.abort();
    }

    #[test]
    fn relay_credentials_are_not_command_line_arguments() {
        let command = super::relay_command(
            "relay-client",
            "wss://relay/ws/daemon",
            "private-route",
            "http://localhost",
        );
        let cmd = command.as_std();
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "run",
                "--relay",
                "wss://relay/ws/daemon",
                "--daemon",
                "http://localhost",
                "--supervise-daemon",
                "false"
            ]
        );
        assert!(cmd.get_envs().any(|(key, value)| key == "ATOM_RELAY_TOKEN"
            && value == Some(std::ffi::OsStr::new("private-route"))));
    }

    #[test]
    fn relay_exit_error_surfaces_missing_glibc_symbols_and_log_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui-relay.log");
        std::fs::write(
            &path,
            "webui-relay: /lib64/libc.so.6: version `GLIBC_2.34' not found (required by /x)\n\
             webui-relay: /lib64/libc.so.6: version `GLIBC_2.33' not found (required by /x)\n\
             other failure: GLIBC_2.34 not found\n",
        )
        .unwrap();
        assert_eq!(
            super::glibc_missing_symbols(&std::fs::read_to_string(&path).unwrap()),
            "GLIBC_2.34, GLIBC_2.33"
        );
        let log = super::RelayLog {
            path: path.clone(),
            start: 0,
        };
        let message = super::relay_exit_error(Some(&log));
        assert!(message.contains("GLIBC_2.34, GLIBC_2.33"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
    }

    #[test]
    fn relay_exit_error_without_glibc_keeps_log_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui-relay.log");
        std::fs::write(&path, "connection refused").unwrap();
        let log = super::RelayLog {
            path: path.clone(),
            start: 0,
        };
        let message = super::relay_exit_error(Some(&log));
        assert!(!message.contains("GLIBC"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(!super::relay_exit_error(None).is_empty());
    }

    #[test]
    fn relay_exit_error_ignores_glibc_output_from_earlier_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui-relay.log");
        std::fs::write(
            &path,
            "old: /lib64/libc.so.6: version `GLIBC_2.34' not found\n",
        )
        .unwrap();
        let (mut stdout, _stderr, start) = super::open_relay_log(&path).unwrap();
        use std::io::Write;
        writeln!(stdout, "connection refused").unwrap();
        let log = super::RelayLog {
            path: path.clone(),
            start,
        };
        let message = super::relay_exit_error(Some(&log));
        assert!(!message.contains("GLIBC"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
    }

    #[test]
    fn relay_exit_error_reads_only_the_last_64k_and_reports_numeric_versions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app-relay.log");
        let text = format!(
            "GLIBC_2.28 not found\n{}\nGLIBC_PRIVATE not found\nGLIBC_2.34 not found\n",
            "x".repeat(65536)
        );
        std::fs::write(&path, text).unwrap();
        let tail = super::read_log_since(&path, 0);
        assert_eq!(tail.len(), 65536);
        assert_eq!(super::glibc_missing_symbols(&tail), "GLIBC_2.34");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn relay_exiting_during_startup_reports_the_current_childs_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app-relay.log");
        let (stdout, stderr, start) = super::open_relay_log(&path).unwrap();
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", "echo 'GLIBC_2.33 not found' >&2; exit 1"])
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .unwrap();
        child.wait().await.unwrap();
        let log = super::RelayLog { path, start };
        let message = super::check_relay_running(&mut child, Some(&log)).unwrap_err();
        assert!(
            message.contains("GLIBC_2.33") && message.contains("app-relay.log"),
            "{message}"
        );
    }

    #[test]
    fn relay_exit_error_tolerates_non_utf8_log_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui-relay.log");
        std::fs::write(
            &path,
            b"\xff\xfe binary noise\n/lib64/libc.so.6: version `GLIBC_2.33' not found\n",
        )
        .unwrap();
        let log = super::RelayLog {
            path: path.clone(),
            start: 0,
        };
        let message = super::relay_exit_error(Some(&log));
        assert!(message.contains("GLIBC_2.33"), "{message}");
    }

    #[tokio::test]
    async fn only_a_verified_download_is_published() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("client");
        for valid in [false, true] {
            let (response, server) = response(true).await;
            let digest = if valid {
                hex_encode(&Sha256::digest(b"data"))
            } else {
                "invalid".into()
            };
            let result = save_relay_download(response, &dest, &digest, 4).await;
            assert_eq!(result.is_ok(), valid);
            assert_eq!(dest.exists(), valid);
            assert_eq!(
                std::fs::read_dir(dir.path()).unwrap().count(),
                usize::from(valid)
            );
            server.await.unwrap();
        }
        assert_eq!(std::fs::read(dest).unwrap(), b"data");
    }
}
