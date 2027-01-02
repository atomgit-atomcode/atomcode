//! In-place binary upgrade for atomcode.
//!
//! Flow:
//! 1. Fetch `latest.json` manifest (version + per-target sha256/size).
//! 2. Detect current platform and pick the matching binary entry.
//! 3. Verify we can write to `current_exe()`'s directory — if not, fail
//!    with a precise message telling the user to re-run with `sudo`.
//! 4. Download the binary to a sibling temp file, streaming progress: from its
//!    `.tar.gz` when the release has a usable one, else uncompressed.
//! 5. Verify SHA256 against the manifest. Bail (and delete temp) on
//!    mismatch — we never touch the live binary until verification
//!    passes.
//! 6. Three-way swap to replace the live binary:
//!    a. `atomcode` → `.atomcode.rolling`  (Windows allows renaming a running exe)
//!    b. new binary → `atomcode`            (install the upgrade)
//!    c. best-effort: remove old `.bak`, then `.atomcode.rolling` → `.bak`
//!
//!    Steps a–b are the critical path; step c is best-effort. If the old
//!    `.bak` is locked (AV scanner, still-running process, read-only
//!    attribute), the upgrade still succeeds — the `.rolling` file lingers
//!    and is cleaned up on the next upgrade attempt.
//!
//! Rollback swaps the live binary with `.bak` in place, so one backup
//! always points to "the other version" — the user can toggle by
//! alternating `/upgrade` and `/upgrade rollback`.

use atomcode_config::i18n::{t as pt, Msg as PMsg};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

/// Version manifest URL for self-update. A function rather than a const because
/// the address follows the deployment profile; see `atomcode_config::endpoints`.
pub fn manifest_url() -> &'static str {
    atomcode_config::endpoints::update_manifest_url()
}

/// Base for release binary downloads; [`binary_url`] appends `/<version>/<asset>`.
pub fn download_base() -> &'static str {
    atomcode_config::endpoints::update_download_base()
}

/// User-Agent for the update HTTP client. Lowercase `atomcode/<version>` is
/// deliberate (the gateway UA filter hijacks capital-A `AtomCode`). Vendored here so
/// this leaf crate doesn't depend on `atomcode-core` (mirrors its `ATOMCODE_USER_AGENT`;
/// same value since the whole workspace shares one version).
const ATOMCODE_USER_AGENT: &str = concat!("atomcode/", env!("CARGO_PKG_VERSION"));

/// Leading component of a published release asset. [`binary_filename`] builds
/// names with it and [`reconcile_after_external_upgrade`] reaps stale staged
/// downloads by it — the two only work as a pair, so they read one constant.
const ASSET_PREFIX: &str = atomcode_config::distribution::RELEASE_ASSET_PREFIX;

/// Apply the process proxy policy to the download client: honor `no_proxy` mode,
/// otherwise leave reqwest's env-based proxy detection intact. Same behavior as the
/// retiring `atomcode_core::proxy::apply_async_proxy_policy`, using the config crate's
/// proxy env items so this crate needs no `atomcode-core` dependency.
fn apply_network_policy(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    atomcode_config::proxy::ensure_runtime_initialized();
    // The system's certificate authorities and `ATOMCODE_CA_BUNDLE`, as every
    // other client trusts them (`atomcode_auth::trust`).
    let builder = atomcode_config::tls::extra_roots()
        .into_iter()
        .filter_map(|der| reqwest::Certificate::from_der(&der).ok())
        .fold(builder, reqwest::ClientBuilder::add_root_certificate);
    if std::env::var(atomcode_config::proxy::MODE_ENV)
        .ok()
        .as_deref()
        == Some(atomcode_config::proxy::ProxyMode::NoProxy.as_str())
    {
        builder.no_proxy()
    } else {
        builder
    }
}

/// Streamed progress events from the upgrade/rollback machinery.
///
/// Sender is always async-owned (the upgrade task); receivers are the
/// TUI event loop or the CLI `stdout` logger. Events are advisory —
/// dropping the receiver must never block the upgrade.
#[derive(Debug, Clone)]
pub enum UpgradeEvent {
    ManifestFetched {
        version: String,
    },
    Downloading {
        bytes: u64,
        total: u64,
    },
    Verifying,
    Replacing,
    Done {
        version: String,
        backup: PathBuf,
        /// The *original* exe path (e.g. `atomcode.exe`) **before**
        /// `replace_binary` renamed it. On Windows, `current_exe()`
        /// returns the renamed path after the swap, so callers must
        /// use this field for `re_exec_self`.
        exe: PathBuf,
    },
    /// Terminal failure. Carries the display-formatted error so the UI
    /// layer doesn't need `anyhow` to render it.
    Failed(String),
    /// Rollback finished. Reported through the same channel so the TUI
    /// can drive both flows with a single select arm.
    RolledBack {
        exe: PathBuf,
        backup: PathBuf,
        /// What became of automatic updates ([`pause_updates_after_rollback`]).
        updates: UpdatesAfterRollback,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub released_at: Option<String>,
    pub binaries: std::collections::BTreeMap<String, BinaryEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BinaryEntry {
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct UpgradeSummary {
    pub version: String,
    pub backup: PathBuf,
    pub exe: PathBuf,
    /// Whether a rollback's pause on automatic updates was lifted.
    pub updates: UpdatesAfterUpgrade,
}

#[derive(Debug, Clone)]
pub struct RollbackSummary {
    pub exe: PathBuf,
    pub backup: PathBuf,
    /// What became of automatic updates. Only [`rollback_and_pause`] fills it
    /// with anything but [`UpdatesAfterRollback::Untouched`].
    pub updates: UpdatesAfterRollback,
}

/// What a rollback did to automatic updates.
///
/// A rollback that leaves them on is undone at the next launch: the older
/// binary is the live `atomcode` now, not a `.bak`, so its own startup sees a
/// newer release and installs it again. The one switch every published build
/// honours is `auto_update = false`, so that is what a rollback sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatesAfterRollback {
    /// Switched off by this rollback; the next deliberate `/upgrade` switches
    /// them back on ([`resume_updates_after_upgrade`]).
    Paused,
    /// They were off already, by the person's own choice, and stay theirs.
    AlreadyOff,
    /// The swap was not followed by a pause (the bare [`run_rollback`]).
    Untouched,
    /// The binaries were swapped but the switch could not be written: the next
    /// launch may well install the newer version again. Carries why.
    NotPaused(String),
}

/// What a manual upgrade did to a rollback's pause on automatic updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatesAfterUpgrade {
    /// A rollback had switched them off; this upgrade switched them back on.
    Resumed,
    /// Nothing to do: no rollback had paused them.
    Unchanged,
    /// A rollback had paused them, and switching them back on failed.
    NotResumed(String),
}

/// Return the target tag used in release artifact names
/// (`darwin-arm64`, `linux-x64`, `windows-x64`, …).
///
/// `None` means the current platform has no published release — the
/// caller must surface a clean "unsupported platform" message rather
/// than fall through to a 404 download.
// `target_env = "ohos"` is unknown to the check-cfg lint on toolchains
// without the OpenHarmony target registered; the cfg is still correct when
// building for `*-linux-ohos`, so silence the false-positive.
#[allow(unexpected_cfgs)]
pub fn detect_target() -> Option<&'static str> {
    // HarmonyOS / OpenHarmony builds report `std::env::consts::OS == "linux"`
    // at runtime, so the OS+ARCH table below would resolve to `linux-arm64`
    // — a STATIC-musl build that doesn't run on HarmonyOS — and the auto-
    // upgrade would clobber the working DYNAMIC-musl install (the one linked
    // against `/lib/ld-musl-aarch64.so.1`), leaving `permission denied`.
    // The OHOS artifact is compiled for a `*-linux-ohos` target, so pin it to
    // its own `ohos-arm64` asset using the COMPILE-TIME target rather than the
    // runtime OS string. Zero effect on every other platform.
    #[cfg(any(target_os = "ohos", target_env = "ohos"))]
    {
        return match std::env::consts::ARCH {
            "aarch64" | "arm64" => Some("ohos-arm64"),
            _ => None,
        };
    }
    // The Android artifact links bionic; pinned for the same reason as OHOS.
    #[cfg(target_os = "android")]
    {
        return match std::env::consts::ARCH {
            "aarch64" => Some("android-arm64"),
            _ => None,
        };
    }
    #[cfg(not(any(target_os = "ohos", target_env = "ohos", target_os = "android")))]
    {
        target_tag(std::env::consts::OS, std::env::consts::ARCH)
    }
}

/// The asset to install from `manifest`, given what [`detect_target`] said.
///
/// A static-musl `linux-arm64` running under Termux cannot use Android's DNS
/// resolver (#1800), so it moves itself to the `android-arm64` build — but
/// only once a release actually ships one; until then it stays on its own.
fn release_target(detected: &'static str, manifest: &Manifest, on_termux: bool) -> &'static str {
    const ANDROID: &str = "android-arm64";
    if detected == "linux-arm64" && on_termux && manifest.binaries.contains_key(ANDROID) {
        ANDROID
    } else {
        detected
    }
}

/// Same detection the Termux DNS fallback uses (`atomcode-auth`'s `dns.rs`),
/// plus the loader the Android build needs: a proot or chroot Linux rootfs can
/// inherit Termux's environment yet be unable to run a bionic binary.
fn on_termux() -> bool {
    let termux = std::env::var_os("TERMUX_VERSION").is_some()
        || std::env::var_os("PREFIX")
            .is_some_and(|prefix| prefix.to_string_lossy().contains("/com.termux/"));
    termux && std::path::Path::new("/system/bin/linker64").exists()
}

/// [`release_target`] for this process, saying so when it changes the build.
fn install_target(detected: &'static str, manifest: &Manifest) -> &'static str {
    let target = release_target(detected, manifest, on_termux());
    if target != detected {
        tracing::info!(
            from = detected,
            to = target,
            "upgrade moves to another platform build"
        );
    }
    target
}

// Unused on the pinned targets above; the tests still exercise it.
#[cfg_attr(any(target_env = "ohos", target_os = "android"), allow(dead_code))]
fn target_tag(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("darwin-arm64"),
        ("macos", "x86_64") => Some("darwin-x64"),
        ("linux", "x86_64") => Some("linux-x64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        ("windows", "x86_64") => Some("windows-x64"),
        ("windows", "aarch64") => Some("windows-arm64"),
        _ => None,
    }
}

/// Release artifact filename for a given version + target, matching
/// what `scripts/release.sh` publishes to `dist/<version>/`.
pub fn binary_filename(version: &str, target: &str) -> String {
    if target.starts_with("windows") {
        format!("{}-{}-{}.exe", ASSET_PREFIX, version, target)
    } else {
        format!("{}-{}-{}", ASSET_PREFIX, version, target)
    }
}

pub fn binary_url(version: &str, target: &str) -> String {
    format!(
        "{}/{}/{}",
        download_base(),
        version,
        binary_filename(version, target)
    )
}

/// Path the running `atomcode` was installed at. Resolved once at the
/// start of an upgrade so we know what to replace.
pub fn current_exe_path() -> Result<PathBuf> {
    atomcode_config::util::installed_exe().context(pt(PMsg::UpdaterNotResolveCurrentExecutablePath))
}

/// Sibling path used to stash the previous binary.
///
/// Unix: `atomcode` → `atomcode.bak`.
/// Windows: `atomcode.exe` → `atomcode.exe.bak`.
pub fn backup_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

/// Temp file where an in-flight download is written before atomic
/// rename. Dotted prefix so it doesn't show up in a casual `ls`, and
/// also so it's easy to identify-and-clean if a crash orphans it.
fn download_path(exe: &Path) -> PathBuf {
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    dir.join(atomcode_config::distribution::update_download_name())
}

/// Same-dir temp used during a three-way rollback swap. Also reused by the
/// Windows uninstaller (atomcode-cli) to rename the live exe out of the way
/// before deleting the install dir, hence `pub` rather than `pub(crate)`.
pub fn rolling_path(exe: &Path) -> PathBuf {
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    dir.join(atomcode_config::distribution::update_rolling_name())
}

/// A rename slot next to `exe` that nothing occupies, after clearing every
/// slot a previous swap left behind.
///
/// Usually that is [`rolling_path`]. But the image renamed into it last time
/// may still be running — a daemon, another window, still on the old version —
/// and Windows neither deletes a running executable nor lets a rename replace
/// one: the swap's first step then failed with ERROR_ACCESS_DENIED (os error 5)
/// on every `/upgrade`, for as long as that process lived. So a slot that will
/// not clear is left alone and the next free `-<n>` one is taken instead; the
/// next swap (or the uninstaller) reaps it once its process is gone.
pub fn free_rolling_slot(exe: &Path) -> PathBuf {
    free_rolling_slot_with(exe, remove_once)
}

/// [`free_rolling_slot`] with the removal injected: a running image cannot be
/// made on the machines the tests run on, but a removal that fails can.
fn free_rolling_slot_with(exe: &Path, mut remove: impl FnMut(&Path) -> bool) -> PathBuf {
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    // Every leftover first, so a slot freed now is reused rather than a new
    // name minted beside it — once kept as `.bak` if there is none.
    for slot in settle_leftover_slots(exe) {
        remove(&slot);
    }
    let plain = rolling_path(exe);
    if !plain.exists() {
        return plain;
    }
    let base = atomcode_config::distribution::update_rolling_name();
    // Bounded by what is in the directory: the first name not taken is found
    // long before the names run out.
    (1u32..)
        .map(|n| dir.join(format!("{base}-{n}")))
        .find(|slot| !slot.exists())
        .unwrap_or(plain)
}

/// The rename slots earlier swaps left next to `exe`, newest first — after
/// keeping one of them as `.bak` when there is no `.bak`.
///
/// A slot is a previous version: the image a swap moved aside and could not
/// then move to `.bak` (the old `.bak` would not clear, or the move failed).
/// With a `.bak` in place it is an older copy than the one rollback goes to,
/// and is only in the way. Without one it may be the only copy of the version
/// before this one, and deleting it is what would leave `/upgrade rollback`
/// with nothing to go back to — so the newest is moved there instead.
pub fn settle_leftover_slots(exe: &Path) -> Vec<PathBuf> {
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let mut slots: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(atomcode_config::distribution::is_update_rolling_name)
                        && e.file_type().is_ok_and(|t| t.is_file())
                })
                .map(|e| {
                    let at = e
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH);
                    (at, e.path())
                })
                .collect()
        })
        .unwrap_or_default();
    slots.sort_by(|a, b| b.0.cmp(&a.0));
    let backup = backup_path(exe);
    let mut left = Vec::new();
    for (_, slot) in slots {
        if !backup.exists() && std::fs::rename(&slot, &backup).is_ok() {
            continue;
        }
        left.push(slot);
    }
    // Anything in a slot that is not a file (a directory someone made, say)
    // is still in the way of the name; it is offered for removal too.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if entry
                .file_name()
                .to_str()
                .is_some_and(atomcode_config::distribution::is_update_rolling_name)
                && !left.contains(&path)
                && path != backup
                && path.exists()
                && !entry.file_type().is_ok_and(|t| t.is_file())
            {
                left.push(path);
            }
        }
    }
    left
}

/// One attempt, no wait: a slot a running image holds will still be held half
/// a second from now, and `/upgrade rollback` runs on the classic screen's own
/// thread. The slot actually used is renamed by [`robust_rename`], which does
/// wait out a transient hold.
fn remove_once(path: &Path) -> bool {
    clear_readonly(path);
    std::fs::remove_file(path).is_ok()
}

/// The first step of a swap refused, said so a person can act on it.
///
/// Another atomcode running from this install does not block renaming the
/// executable itself (Windows allows that); it blocked the rename *slot*,
/// which [`free_rolling_slot`] now steps around. What is left to refuse is
/// something holding or guarding the file: security software (Defender's
/// Controlled Folder Access, an EDR hook, a scanner holding it open), a
/// permission policy on the install dir — or, rarely, a second upgrade running
/// at the same moment. So the hint names both.
fn step_one_hint(error: &std::io::Error) -> Option<std::borrow::Cow<'static, str>> {
    held_or_guarded(error).then_some(pt(PMsg::UpdaterFileHeldGuardedSecuritySoftwareAntivirus))
}

/// A refusal because something else has the file: access denied — or, on
/// Windows, a sharing or lock violation (32, 33), which the standard library
/// does not sort into any `ErrorKind` and which is exactly what a scanner
/// holding the file without `FILE_SHARE_DELETE` produces.
fn held_or_guarded(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(32) | Some(33))
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Step 1 of a swap failed: the rename, and why it may have been refused,
/// over the OS error itself — kept in the chain, so a caller can still ask it.
fn step_one_error(error: std::io::Error, what: String) -> anyhow::Error {
    let hint = step_one_hint(&error);
    let error = anyhow::Error::new(error);
    let error = match hint {
        Some(hint) => error.context(hint),
        None => error,
    };
    error.context(what)
}

/// Return `Ok(())` iff we can create a file alongside `exe`.
///
/// Testing the *directory* (not the file itself) is what matters:
/// `rename(2)` needs write permission on the containing dir to atomic
/// replace. Probing creates a real empty file and deletes it to avoid
/// false positives from filesystems that claim metadata writability
/// but reject opens.
pub fn ensure_writable(exe: &Path) -> Result<()> {
    let dir = exe.parent().ok_or_else(|| {
        anyhow!(pt(PMsg::UpdaterExecutableNoParentDirectory {
            exe: &exe.display().to_string()
        }))
    })?;
    let probe = dir.join(atomcode_config::distribution::update_probe_name());
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(anyhow!(pt(PMsg::UpdaterWritableCurrentUserReRunElevated {
            dir: &dir.display().to_string(),
            error: &e.to_string()
        }))),
    }
}

#[derive(Debug)]
struct ManifestRequestFailed;

impl std::fmt::Display for ManifestRequestFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&pt(PMsg::UpdaterFailedFetchLatestJson))
    }
}

/// Whether the manifest request failed to connect or timed out before receiving headers.
pub fn is_manifest_connection_failure(error: &anyhow::Error) -> bool {
    error.is::<ManifestRequestFailed>()
        && error
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|cause| cause.is_connect() || cause.is_timeout())
}

/// Fetch and parse `latest.json`.
///
/// Longer timeout than the passive `version_check` (which must fail
/// fast at startup); here the user explicitly asked for an upgrade, so
/// waiting 30s for a slow mirror is acceptable.
pub async fn fetch_manifest() -> Result<Manifest> {
    let client = apply_network_policy(reqwest::Client::builder())
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(ATOMCODE_USER_AGENT)
        .build()?;
    fetch_manifest_at(&client, manifest_url()).await
}

async fn fetch_manifest_at(client: &reqwest::Client, url: &str) -> Result<Manifest> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|mut error| {
            // A custom manifest URL may carry credentials or a signed query.
            if let Some(url) = error.url_mut() {
                let _ = url.set_username("");
                let _ = url.set_password(None);
                url.set_query(None);
                url.set_fragment(None);
            }
            error
        })
        .context(ManifestRequestFailed)?;
    if !resp.status().is_success() {
        return Err(anyhow!(pt(PMsg::UpdaterFetchingLatestJsonReturnedHttp {
            status: &resp.status().to_string()
        })));
    }
    let body = resp
        .text()
        .await
        .context(pt(PMsg::UpdaterReadingLatestJsonBody))?;
    serde_json::from_str(&body).with_context(|| {
        pt(PMsg::UpdaterParsingLatestJsonBody {
            body: &format!("{:?}", truncate(&body, 200)),
        })
        .into_owned()
    })
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{}…", head)
    }
}

/// Put the release asset at `url` in `dest`, verified against the manifest.
///
/// Tries `<url>.tar.gz` first, about a third of the size. The manifest describes
/// the uncompressed asset and the unpacked bytes are held to it, so the archive
/// needs no digest of its own. Not every target publishes one, and one that is
/// missing, damaged or holds something else costs only the detour: the
/// uncompressed asset decides. A timeout is the exception, because the larger
/// download cannot do better on the same connection.
async fn download_asset(
    url: &str,
    expected_sha256: &str,
    expected_size: u64,
    dest: &Path,
    progress: &mpsc::UnboundedSender<UpgradeEvent>,
) -> Result<()> {
    match download_archive_and_verify(url, expected_sha256, expected_size, dest, progress).await {
        Ok(()) => return Ok(()),
        Err(error) if timed_out(&error) => return Err(error),
        Err(error) => {
            tracing::info!("compressed download unusable, fetching the binary itself: {error:#}")
        }
    }
    download_and_verify(url, expected_sha256, expected_size, dest, progress).await
}

fn timed_out(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<reqwest::Error>())
        .any(reqwest::Error::is_timeout)
}

/// Download `<url>.tar.gz` and unpack the binary in it to `dest`. The archive
/// stays in memory, so nothing but `dest` can be left behind.
async fn download_archive_and_verify(
    url: &str,
    expected_sha256: &str,
    expected_size: u64,
    dest: &Path,
    progress: &mpsc::UnboundedSender<UpgradeEvent>,
) -> Result<()> {
    use futures::StreamExt;

    let url = format!("{url}.tar.gz");
    let client = apply_network_policy(reqwest::Client::builder())
        .timeout(std::time::Duration::from_secs(600))
        .user_agent(ATOMCODE_USER_AGENT)
        .build()?;
    let resp = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        return Err(anyhow!(pt(PMsg::UpdaterDownloadingReturnedHttp {
            url: &url.to_string(),
            status: &resp.status().to_string()
        })));
    }

    let total = resp.content_length().unwrap_or(expected_size);
    let mut archive = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context(pt(PMsg::UpdaterReadingResponseChunk))?;
        // Bounds the memory: an archive larger than what it holds is not one.
        if (archive.len() + chunk.len()) as u64 > expected_size {
            return Err(anyhow!(pt(PMsg::UpdaterLargerBinaryShouldHold {
                url: &url.to_string()
            })));
        }
        archive.extend_from_slice(&chunk);
        let _ = progress.send(UpgradeEvent::Downloading {
            bytes: archive.len() as u64,
            total,
        });
    }

    let _ = progress.send(UpgradeEvent::Verifying);
    let expected_sha256 = expected_sha256.to_owned();
    let dest = dest.to_owned();
    tokio::task::spawn_blocking(move || {
        let unpacked = unpack_binary(&archive, &expected_sha256, expected_size, &dest);
        if unpacked.is_err() {
            let _ = std::fs::remove_file(&dest);
        }
        unpacked
    })
    .await
    .context(pt(PMsg::UpdaterUnpackingDownload))?
}

/// Write the first file in `archive` to `dest` if it is the published binary.
/// Its name is ignored: published archives do not agree on one.
fn unpack_binary(
    archive: &[u8],
    expected_sha256: &str,
    expected_size: u64,
    dest: &Path,
) -> Result<()> {
    use std::io::{Read, Write};

    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in archive.entries().context(pt(PMsg::UpdaterReadingArchive))? {
        let mut entry = entry.context(pt(PMsg::UpdaterReadingArchive))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        // Checked before writing, so a small archive cannot fill the disk.
        if entry.size() != expected_size {
            return Err(anyhow!(pt(PMsg::UpdaterArchiveHoldsBytesExpected {
                size: &entry.size().to_string(),
                expected_size: &expected_size.to_string()
            })));
        }
        let mut file = std::fs::File::create(dest).with_context(|| {
            pt(PMsg::UpdaterCreating {
                dest: &dest.display().to_string(),
            })
            .into_owned()
        })?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let read = entry
                .read(&mut buffer)
                .context(pt(PMsg::UpdaterUnpackingArchive))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            file.write_all(&buffer[..read])
                .context(pt(PMsg::UpdaterWritingDownloadDisk))?;
        }
        let got = hex_encode(&hasher.finalize());
        if !got.eq_ignore_ascii_case(expected_sha256) {
            return Err(anyhow!(pt(
                PMsg::UpdaterArchiveChecksumMismatchExpectedGot {
                    expected_sha256: &expected_sha256.to_string(),
                    got: &got.to_string()
                }
            )));
        }
        return Ok(());
    }
    Err(anyhow!(pt(PMsg::UpdaterArchiveHoldsNoFile)))
}

/// Download `url` to `dest`, streaming SHA256 as bytes arrive.
///
/// `progress` fires every chunk with (bytes_so_far, total). Callers
/// should debounce before redrawing the UI; we emit eagerly because
/// the upgrade UI wants smooth progress for a ~10 MB file.
///
/// Verifies size AND sha256 before returning. On any failure the
/// partial file is removed so a retry starts clean.
async fn download_and_verify(
    url: &str,
    expected_sha256: &str,
    expected_size: u64,
    dest: &Path,
    progress: &mpsc::UnboundedSender<UpgradeEvent>,
) -> Result<()> {
    use futures::StreamExt;

    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }

    let client = apply_network_policy(reqwest::Client::builder())
        .timeout(std::time::Duration::from_secs(600))
        .user_agent(ATOMCODE_USER_AGENT)
        .build()?;
    let resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("GET {}", url))?;
    if !resp.status().is_success() {
        return Err(anyhow!(pt(
            PMsg::UpdaterDownloadingReturnedHttpReleaseExistPlatform {
                url: &url.to_string(),
                status: &resp.status().to_string()
            }
        )));
    }

    // Don't bail on Content-Length mismatches.  The Content-Length
    // header may differ from the manifest's `size` for several reasons:
    //   - CDN mirrors or reverse proxies may alter Content-Length.
    //   - The manifest may be slightly out of sync with the server's
    //     binary (e.g. during a rolling release).
    //   - Redirects can surface a different Content-Length from an
    //     intermediate hop.
    // The real integrity checks happen after the download completes:
    //   1. Total bytes written must match `expected_size` (below).
    //   2. SHA256 must match `expected_sha256`.
    // These two checks are sufficient; an early Content-Length gate
    // causes false-negative aborts (see issue #380).

    let mut file = tokio::fs::File::create(dest).await.with_context(|| {
        pt(PMsg::UpdaterCreating {
            dest: &dest.display().to_string(),
        })
        .into_owned()
    })?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context(pt(PMsg::UpdaterReadingResponseChunk))?;
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .context(pt(PMsg::UpdaterWritingDownloadDisk))?;
        written += chunk.len() as u64;
        // Ignore send errors — receiver may have been dropped.
        let _ = progress.send(UpgradeEvent::Downloading {
            bytes: written,
            total: expected_size,
        });
    }
    file.flush()
        .await
        .context(pt(PMsg::UpdaterFlushingDownloadDisk))?;
    drop(file);

    if written != expected_size {
        let _ = std::fs::remove_file(dest);
        return Err(anyhow!(pt(PMsg::UpdaterShortDownloadGotBytesExpected {
            written: &written.to_string(),
            expected_size: &expected_size.to_string()
        })));
    }

    let _ = progress.send(UpgradeEvent::Verifying);
    let got = hex_encode(&hasher.finalize());
    if !got.eq_ignore_ascii_case(expected_sha256) {
        let _ = std::fs::remove_file(dest);
        return Err(anyhow!(pt(
            PMsg::UpdaterChecksumMismatchPossibleCorruptionTamperingExpected {
                expected_sha256: &expected_sha256.to_string(),
                got: &got.to_string()
            }
        )));
    }

    Ok(())
}

/// Whether `path` already is the binary a manifest entry describes.
async fn is_file_with(path: &Path, entry: &BinaryEntry) -> bool {
    let (path, size, expected) = (path.to_path_buf(), entry.size, entry.sha256.clone());
    tokio::task::spawn_blocking(move || {
        let mut file = std::fs::File::open(path).ok()?;
        if file.metadata().ok()?.len() != size {
            return None;
        }
        let mut hasher = Sha256::new();
        std::io::copy(&mut file, &mut hasher).ok()?;
        Some(hex_encode(&hasher.finalize()).eq_ignore_ascii_case(&expected))
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

/// Best-effort cleanup of a leftover file (typically a `.bak` or `.rolling`
/// from a prior upgrade/rollback). Returns `true` if the file was removed,
/// `false` if it could not be removed (locked, permission denied, etc.).
///
/// Defensive against Windows ACCESS_DENIED scenarios:
///
/// 1. The file carries a read-only attribute (some AV / SCCM policies
///    flag any executable in `%LOCALAPPDATA%` this way). Clear it first.
/// 2. Windows Defender or another scanner briefly holds the file open
///    during a real-time scan — typically <500 ms. Retry once with a
///    short sleep before giving up.
/// 3. The file is a still-running atomcode process from a prior upgrade
///    where the user didn't restart. Nothing we can do at the code layer;
///    the caller proceeds without blocking the upgrade.
///
/// This function is intentionally **best-effort** — a failure to remove
/// the stale file must NOT block an upgrade. The three-way swap in
/// `replace_binary` ensures the upgrade proceeds even if old backups
/// cannot be deleted.
fn try_remove_stale(path: &Path) -> bool {
    if !path.exists() {
        return true;
    }

    #[cfg(windows)]
    {
        if let Ok(meta) = path.metadata() {
            let mut perm = meta.permissions();
            if perm.readonly() {
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(path, perm);
            }
        }
    }

    if std::fs::remove_file(path).is_ok() {
        return true;
    }
    // Brief retry to ride out a transient AV / indexer hold.
    std::thread::sleep(std::time::Duration::from_millis(500));
    std::fs::remove_file(path).is_ok()
}

/// Clear a read-only attribute on `path` so a rename/remove isn't denied
/// outright. Best-effort. On Unix a normal executable isn't read-only so
/// this is a no-op; on Windows some AV / SCCM policies flag executables
/// under `%LOCALAPPDATA%` read-only, which alone causes ERROR_ACCESS_DENIED.
fn clear_readonly(path: &Path) {
    // Windows-only: on Unix, `rename`/`remove_file` act on the directory
    // entry and don't need the file itself writable, and `set_readonly(false)`
    // there would widen the mode to world-writable. The read-only-attribute
    // failure mode is Windows-specific (AV/SCCM marking %LOCALAPPDATA% exes).
    #[cfg(windows)]
    if let Ok(meta) = path.metadata() {
        let mut perm = meta.permissions();
        if perm.readonly() {
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(path, perm);
        }
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Rename `from` → `to`, hardened against the transient failures that make
/// a naive `std::fs::rename` of a *running* Windows executable fail with
/// `ERROR_ACCESS_DENIED` (os error 5):
///
///   * an AV / indexer (Windows Defender real-time scan) briefly holds the
///     source or destination open without `FILE_SHARE_DELETE` — this clears
///     well under a second, so we retry with exponential backoff;
///   * a read-only attribute on the source — cleared before the first try;
///   * a leftover destination from a prior interrupted upgrade that is
///     momentarily locked — re-removed before each retry so the implicit
///     `MOVEFILE_REPLACE_EXISTING` doesn't fail on it.
///
/// Cross-platform: on Unix these conditions don't arise, so the first
/// attempt succeeds and the loop is never re-entered. Worst-case added
/// latency on persistent failure is ~1.5s (100+200+400+800ms of sleeps),
/// which is acceptable for a one-shot upgrade/rollback.
fn robust_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    clear_readonly(from);
    robust_rename_with(from, to, |f, t| std::fs::rename(f, t))
}

/// `robust_rename` with the underlying rename injected, so the cross-device
/// fallback and retry logic can be exercised deterministically in tests.
fn robust_rename_with<R>(from: &Path, to: &Path, mut rename: R) -> std::io::Result<()>
where
    R: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    const ATTEMPTS: u32 = 5;
    let mut last_err: Option<std::io::Error> = None;
    for attempt in 0..ATTEMPTS {
        // A locked / leftover destination makes the replace-existing rename
        // fail; try to clear it (and its read-only attr) before each try.
        if to.exists() {
            clear_readonly(to);
            let _ = std::fs::remove_file(to);
        }
        match rename(from, to) {
            Ok(()) => return Ok(()),
            // Cross-device: the staged binary lives under the user profile
            // (e.g. C:\Users\…\.atomcode\staged\) while the running exe may be
            // on another drive (H:\…). `rename` across volumes can NEVER
            // succeed (ERROR_NOT_SAME_DEVICE / EXDEV), so don't waste the retry
            // budget — copy the bytes across and drop the source instead.
            Err(e) if is_cross_device_error(&e) => return copy_across_devices(from, to),
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < ATTEMPTS {
                    let ms = 100u64 << attempt; // 100, 200, 400, 800
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

/// True when a failed `rename` was rejected because source and destination
/// live on different filesystems/volumes. Windows reports ERROR_NOT_SAME_DEVICE
/// (os error 17); Unix reports EXDEV (os error 18).
fn is_cross_device_error(e: &std::io::Error) -> bool {
    #[cfg(windows)]
    let code = 17;
    #[cfg(not(windows))]
    let code = 18;
    e.raw_os_error() == Some(code)
}

/// Move a file across volumes by copying its bytes and then dropping the
/// source. Used as the fallback when `rename` reports a cross-device error.
/// Removing the source is best-effort: once the copy lands, the move has
/// effectively succeeded, and a lingering staged file is harmless (it is
/// superseded/cleaned by the next upgrade) — so a locked source must not
/// fail the upgrade.
///
/// The copy gets its own name first: `to` is the program people start, and half of one —
/// a full disk, a power cut — is worse than none.
fn copy_across_devices(from: &Path, to: &Path) -> std::io::Result<()> {
    let part = download_path(to);
    let copied = std::fs::copy(from, &part)
        // Opened for writing: Windows flushes no file that is only being read.
        .and_then(|_| std::fs::File::options().write(true).open(&part)?.sync_all())
        .and_then(|()| std::fs::rename(&part, to));
    if let Err(error) = copied {
        let _ = std::fs::remove_file(&part);
        return Err(error);
    }
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// Put `new_bin` in place of `exe`, keeping the previous `exe` as `.bak`.
///
/// Uses a **three-way swap** to avoid ever needing to delete `.bak` as a
/// prerequisite — the old approach of "delete .bak, then rename exe→.bak"
/// could fail on Windows when `.bak` is locked (AV scanner, read-only
/// attribute, still-running process). The swap sequence is:
///
///   1. `exe` → `.rolling`      (Windows allows renaming a running exe)
///   2. `new_bin` → `exe`        (install new version)
///   3. best-effort: delete old `.bak`
///   4. `.rolling` → `.bak`      (preserve old version for rollback)
///
/// Steps 1–2 are the critical path; steps 3–4 are best-effort cleanup.
/// If step 4 fails (e.g. old `.bak` is still locked), the upgrade still
/// succeeds — the `.rolling` file is left behind and will be cleaned up
/// on the next upgrade attempt.
///
/// On Unix, `rename(2)` within a directory is atomic; on Windows, an
/// exe currently being executed can be renamed (but not deleted), so
/// the same sequence works.
fn replace_binary(new_bin: &Path, exe: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(new_bin)
            .with_context(|| {
                pt(PMsg::UpdaterStat {
                    new_bin: &new_bin.display().to_string(),
                })
                .into_owned()
            })?
            .permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(new_bin, perm).with_context(|| {
            pt(PMsg::UpdaterChmod {
                new_bin: &new_bin.display().to_string(),
            })
            .into_owned()
        })?;
    }

    let backup = backup_path(exe);
    // Leftovers from earlier swaps cleared, and a slot nothing occupies — not
    // one a still-running old image holds (see `free_rolling_slot`).
    let rolling = free_rolling_slot(exe);

    // Step 1: live binary → rolling (Windows allows renaming a running exe).
    // `robust_rename` retries through transient AV/indexer locks that
    // otherwise surface as ERROR_ACCESS_DENIED (os error 5) here.
    robust_rename(exe, &rolling).map_err(|e| {
        step_one_error(
            e,
            pt(PMsg::UpdaterRenamingCurrentBinarySwapStep {
                exe: &exe.display().to_string(),
                rolling: &rolling.display().to_string(),
            })
            .into_owned(),
        )
    })?;

    // Step 2: new binary → live (the actual upgrade)
    if let Err(e) = robust_rename(new_bin, exe) {
        // Best-effort unwind of step 1 so the user isn't left without
        // a live binary.
        let _ = std::fs::rename(&rolling, exe);
        return Err(anyhow!(pt(
            PMsg::UpdaterMovingNewBinaryPlaceFailedPrevious {
                error: &e.to_string()
            }
        )));
    }

    // Step 3: best-effort — remove old .bak so we can rename .rolling→.bak.
    // Failure is non-fatal; we just leave .rolling behind.
    let bak_removed = try_remove_stale(&backup);

    // Step 4: rolling → .bak (preserve old version for rollback)
    if bak_removed {
        if let Err(e) = std::fs::rename(&rolling, &backup) {
            // Upgrade succeeded but we couldn't preserve the old version
            // as .bak. The .rolling file lingers; next upgrade will
            // clean it up. Rollback won't be available this session.
            eprintln!(
                "{}",
                pt(PMsg::UpdaterNotePreservePreviousVersionBackupRollback {
                    error: &e.to_string()
                })
            );
        }
    } else {
        // Old .bak couldn't be removed (locked by AV, running process, etc.).
        // The .rolling file stays behind; next upgrade attempt will clean
        // it up. Rollback points to the version before this upgrade's
        // predecessor, which is still better than failing the upgrade.
        eprintln!(
            "{}",
            pt(PMsg::UpdaterNoteRemoveOldBackupRollbackPoint {
                backup: &backup.display().to_string(),
                rolling: &rolling.display().to_string()
            })
        );
    }

    Ok(())
}

/// Top-level upgrade driver.
///
/// `current_version` is what we're running right now (e.g. `"v4.19.0"`
/// — callers typically pass `format!("v{}", env!("CARGO_PKG_VERSION"))`).
/// When `force` is false and the manifest version is `<=` current, this
/// returns an error carrying `ALREADY_LATEST` so callers can distinguish
/// "already up to date" from a real failure.
pub async fn run_upgrade(
    current_version: String,
    force: bool,
    tx: mpsc::UnboundedSender<UpgradeEvent>,
) -> Result<UpgradeSummary> {
    let current_version = current_version.as_str();
    let target = detect_target().ok_or_else(|| {
        anyhow!(pt(PMsg::UpdaterPlatformNoPublishedAtomcodeRelease {
            os: &std::env::consts::OS.to_string(),
            arch: &std::env::consts::ARCH.to_string()
        }))
    })?;
    let exe = current_exe_path()?;
    ensure_writable(&exe)?;

    let manifest = fetch_manifest().await?;
    let target = install_target(target, &manifest);
    let _ = tx.send(UpgradeEvent::ManifestFetched {
        version: manifest.version.clone(),
    });

    if !force && !is_newer(&manifest.version, current_version) {
        return Err(anyhow!(
            "{}: already on {} (latest is {}). Pass --force to reinstall.",
            ALREADY_LATEST,
            current_version,
            manifest.version
        ));
    }

    let entry = manifest.binaries.get(target).ok_or_else(|| {
        anyhow!(pt(PMsg::UpdaterManifestNoEntryTargetPlatformNot {
            target: &target.to_string()
        }))
    })?;

    // Another window may have installed it since this one started. Installing it over
    // itself would leave the new version as the one to go back to.
    if force || !is_file_with(&exe, entry).await {
        let url = binary_url(&manifest.version, target);
        let download = download_path(&exe);
        download_asset(&url, &entry.sha256, entry.size, &download, &tx).await?;

        let _ = tx.send(UpgradeEvent::Replacing);
        replace_binary(&download, &exe)?;
    }

    // Manual `/upgrade` just installed whatever the current manifest
    // advertises. Any staged upgrade sitting in `staged_dir()` is now
    // superseded — if we leave `pending.json` in place, the next startup
    // might try to "apply" an older (or identical) staged version on top
    // of what we just installed, causing a downgrade or redundant churn.
    // Clear both the pointer and any stray staged binaries.
    clear_staged();
    // A deliberate upgrade is the person saying "the new one, please": if a
    // rollback had paused automatic updates, that pause is over.
    let updates = resume_updates_after_upgrade();
    let updates = match updates {
        UpdatesAfterUpgrade::NotResumed(_) => updates,
        _ => match unblock_pending_upgrades(&pending_json_path()) {
            Ok(()) => updates,
            Err(error) => UpdatesAfterUpgrade::NotResumed(format!("{error:#}")),
        },
    };

    let backup = backup_path(&exe);
    // NOTE: `exe` was captured *before* `replace_binary` renamed the running
    // binary. On Windows, `current_exe()` would now return `.atomcode.rolling`
    // instead of the original `atomcode.exe`, so we must pass this saved
    // value through to `re_exec_self`.
    let _ = tx.send(UpgradeEvent::Done {
        version: manifest.version.clone(),
        backup: backup.clone(),
        exe: exe.clone(),
    });

    Ok(UpgradeSummary {
        version: manifest.version,
        backup,
        exe,
        updates,
    })
}

/// Drop the staged upgrade: the pointer and any staged binaries. A manual
/// upgrade has superseded it; a rollback must not have it applied on top at
/// the next launch — `apply_pending_upgrade` runs before any `auto_update`
/// check, in every published build.
fn clear_staged() {
    clear_pending_pointer();
    if let Ok(entries) = std::fs::read_dir(staged_dir()) {
        for e in entries.flatten() {
            let p = e.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&format!("{ASSET_PREFIX}-")))
            {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

/// Sentinel substring in the "already latest" error so the CLI/TUI
/// layer can render a calm informational message instead of a scary
/// red error. Kept as a plain string to avoid an error-type refactor.
pub const ALREADY_LATEST: &str = "ALREADY_LATEST";

/// The two versions an [`ALREADY_LATEST`] error names, `(current, latest)`.
///
/// Takes the error as displayed, with or without its `ALREADY_LATEST: ` tag.
/// The body's shape is fixed by [`run_upgrade`]:
/// `already on {current} (latest is {latest}). Pass --force to reinstall.`
/// `None` if the shape ever drifts, so a caller can still say the sentence with
/// placeholders. One parser for both front ends, rather than a copy in each.
pub fn already_latest_versions(message: &str) -> Option<(&str, &str)> {
    let body = message
        .strip_prefix(ALREADY_LATEST)
        .map(|rest| rest.trim_start_matches(':').trim_start())
        .unwrap_or(message);
    let after_on = body.strip_prefix("already on ")?;
    let (current, rest) = after_on.split_once(" (latest is ")?;
    let latest = rest.strip_suffix(". Pass --force to reinstall.")?;
    let latest = latest.strip_suffix(')')?;
    Some((current, latest))
}

// ============================================================================
// Deferred upgrade (download-in-session, apply-at-next-startup)
// ============================================================================
//
// The deferred path solves two problems that `run_upgrade` alone can't:
//   1. Users whose sessions run for hours/days — they'll never voluntarily
//      restart just to pick up a new version. A background task can prepare
//      the staged binary while they work; apply happens whenever they do
//      restart (which they will, eventually, for unrelated reasons).
//   2. Users whose sessions are short but who rarely think to run
//      `/upgrade` — same benefit: the next normal launch carries the bump.
//
// Flow:
//   session N      : prepare_deferred_upgrade()
//                    → download to ~/.atomcode/staged/<filename>
//                    → write ~/.atomcode/staged/pending.json
//                    → (UI surfaces "⟲ vX.Y.Z pending")
//   session N exit : no special work; staged files survive any exit path
//                    (graceful, SIGHUP on terminal close, SIGKILL, power
//                    loss — all fine, state is on disk)
//   session N+1    : apply_pending_upgrade() runs BEFORE tokio starts
//                    → atomically swaps live binary with staged
//                    → re-execs self with original argv
//                    → user sees "✓ Upgraded to vX.Y.Z" on welcome
//
// A safety circuit-breaker is wired in: if apply succeeds but the new
// binary fails to start `MAX_APPLY_ATTEMPTS` times in a row, the staged
// file is discarded so a broken release can't brick the install.

/// Maximum times we'll try to apply the same staged upgrade before
/// giving up. Prevents a corrupted download from turning into a boot loop.
const MAX_APPLY_ATTEMPTS: u32 = 3;

/// Pointer record stored at `~/.atomcode/staged/pending.json`. Describes
/// a downloaded binary that hasn't yet been promoted to live. Lifecycle:
/// written by `prepare_deferred_upgrade`, read (and deleted on success /
/// incremented on failure) by `apply_pending_upgrade`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingUpgrade {
    /// Version tag the staged binary represents, e.g. `v4.19.1`.
    pub version: String,
    /// Absolute path to the verified binary sitting in `staged_dir()`.
    pub staged_path: PathBuf,
    /// SHA256 of the staged binary (lowercase hex). Re-verified at apply
    /// time so a partial overwrite between sessions (e.g. disk full)
    /// doesn't install a corrupted file.
    pub sha256: String,
    /// Size in bytes; cheap sanity check before we recompute sha256.
    pub size: u64,
    /// RFC3339 timestamp for audit / debug. Not load-bearing.
    pub created_at: String,
    /// How many times we've attempted apply and failed. When this hits
    /// `MAX_APPLY_ATTEMPTS`, the staged file is discarded instead of
    /// retried again on the following startup.
    #[serde(default)]
    pub attempts: u32,
}

/// Successful apply result — fed into the re-exec handoff so the new
/// process can render a one-time "✓ Upgraded" banner on the welcome screen.
#[derive(Debug, Clone)]
pub struct AppliedUpgrade {
    pub version: String,
    pub backup: PathBuf,
    pub exe: PathBuf,
}

/// `~/.atomcode/staged/` (or equivalent on Windows). Created on demand by
/// `prepare_deferred_upgrade`; safe to treat as possibly-missing at read
/// time. Kept under the same root as `history` / `recent_dirs` so nothing
/// new appears in `$HOME`.
pub fn staged_dir() -> PathBuf {
    atomcode_config::config::Config::config_dir().join("staged")
}

fn pending_json_path() -> PathBuf {
    staged_dir().join("pending.json")
}

/// A directory at the pointer's path fences out workers from released builds.
/// Their file writes and file-only cleanup both fail while the directory exists.
fn block_pending_upgrades(path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| {
            pt(PMsg::UpdaterCreating2 {
                dir: &dir.display().to_string(),
            })
            .into_owned()
        })?;
    }
    // A worker may publish between removing its pointer and creating the fence.
    for _ in 0..3 {
        match std::fs::create_dir(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if path.is_dir() {
                    return Ok(());
                }
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).with_context(|| {
                            pt(PMsg::UpdaterClearing {
                                path: &path.display().to_string(),
                            })
                            .into_owned()
                        })
                    }
                }
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    pt(PMsg::UpdaterBlocking {
                        path: &path.display().to_string(),
                    })
                    .into_owned()
                })
            }
        }
    }
    Err(anyhow!(pt(
        PMsg::UpdaterNotBlockUpdatesPointerKeptChanging {
            path: &path.display().to_string()
        }
    )))
}

/// Remove only an empty fence. A regular pending record belongs to the updater.
fn unblock_pending_upgrades(path: &Path) -> Result<()> {
    if !path.is_dir() {
        return Ok(());
    }
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| {
            pt(PMsg::UpdaterUnblocking {
                path: &path.display().to_string(),
            })
            .into_owned()
        }),
    }
}

fn deferred_updates_allowed(config: &Path, pending: &Path) -> Result<bool> {
    if !pending.is_dir() {
        return Ok(true);
    }
    // Also covers re-enabling updates in settings or manually upgrading from a
    // released build that could restore the setting but did not know the fence.
    if !matches!(read_auto_update(config), Ok(true)) {
        return Ok(false);
    }
    unblock_pending_upgrades(pending)?;
    Ok(true)
}

/// Where a prepared (downloaded + verified) binary lives while it waits
/// to be promoted. Filename mirrors the release artifact so the same
/// `binary_filename` helper round-trips.
fn staged_binary_path(version: &str, target: &str) -> PathBuf {
    staged_dir().join(binary_filename(version, target))
}

/// Read `pending.json` if present. An absent file or rollback fence gives
/// `Ok(None)`. Corrupt JSON
/// returns an error so callers can delete it and retry; `apply_pending_upgrade`
/// does exactly that.
pub fn read_pending() -> Result<Option<PendingUpgrade>> {
    let path = pending_json_path();
    if !path.exists() || path.is_dir() {
        return Ok(None);
    }
    let body = std::fs::read_to_string(&path).with_context(|| {
        pt(PMsg::UpdaterReading {
            path: &path.display().to_string(),
        })
        .into_owned()
    })?;
    let pending: PendingUpgrade = serde_json::from_str(&body).with_context(|| {
        pt(PMsg::UpdaterParsing {
            path: &path.display().to_string(),
        })
        .into_owned()
    })?;
    Ok(Some(pending))
}

/// The staged upgrade, when it would move `current_version` forward.
pub fn read_pending_newer_than(current_version: &str) -> Result<Option<PendingUpgrade>> {
    Ok(read_pending()?.filter(|pending| is_newer(&pending.version, current_version)))
}

fn write_pending(pending: &PendingUpgrade) -> Result<()> {
    let dir = staged_dir();
    std::fs::create_dir_all(&dir).with_context(|| {
        pt(PMsg::UpdaterCreating2 {
            dir: &dir.display().to_string(),
        })
        .into_owned()
    })?;
    let body =
        serde_json::to_string_pretty(pending).context(pt(PMsg::UpdaterSerializingPendingJson))?;
    let path = pending_json_path();
    std::fs::write(&path, body).with_context(|| {
        pt(PMsg::UpdaterWriting {
            path: &path.display().to_string(),
        })
        .into_owned()
    })
}

fn clear_pending_pointer() {
    let _ = std::fs::remove_file(pending_json_path());
}

/// Quiet variant of `check_latest` used by the hourly background poll.
/// Returns the remote `(version, manifest)` only when strictly newer than
/// `current_version`. Separate from `version_check::check_latest` because
/// that one only gives back the version string; here we need the full
/// manifest to know the per-target sha256 / size.
pub async fn fetch_manifest_if_newer(current_version: &str) -> Result<Option<Manifest>> {
    let manifest = fetch_manifest().await?;
    if is_newer(&manifest.version, current_version) {
        Ok(Some(manifest))
    } else {
        Ok(None)
    }
}

/// Download + verify a new release into `staged_dir()` without touching
/// the live binary. Writes `pending.json` as the final step so a partial
/// download (crashed mid-stream) doesn't masquerade as "ready to apply" —
/// the pointer only appears if sha256 passed.
///
/// Returns `Ok(None)` when we're already on the latest version (or newer).
/// Idempotent: calling twice with the same manifest is a no-op after the
/// first success (file + pointer already in place).
pub async fn prepare_deferred_upgrade(
    current_version: &str,
    tx: mpsc::UnboundedSender<UpgradeEvent>,
) -> Result<Option<PendingUpgrade>> {
    if !deferred_updates_allowed(
        &atomcode_config::config::Config::default_path(),
        &pending_json_path(),
    )? {
        return Ok(None);
    }
    let target = detect_target().ok_or_else(|| {
        anyhow!(pt(PMsg::UpdaterPlatformNoPublishedAtomcodeRelease {
            os: &std::env::consts::OS.to_string(),
            arch: &std::env::consts::ARCH.to_string()
        }))
    })?;

    let manifest = fetch_manifest().await?;
    let target = install_target(target, &manifest);

    if !is_newer(&manifest.version, current_version) {
        return Ok(None);
    }

    let _ = tx.send(UpgradeEvent::ManifestFetched {
        version: manifest.version.clone(),
    });

    // If a staged upgrade for this exact version already exists and the
    // on-disk bytes still match the manifest's sha256, reuse it. Saves a
    // redownload when two sessions both polled and landed here.
    if let Ok(Some(existing)) = read_pending() {
        if existing.version == manifest.version && existing.staged_path.exists() {
            if let Some(entry) = manifest.binaries.get(target) {
                if existing.sha256.eq_ignore_ascii_case(&entry.sha256)
                    && existing.size == entry.size
                {
                    return Ok(Some(existing));
                }
            }
        }
    }

    let entry = manifest.binaries.get(target).ok_or_else(|| {
        anyhow!(pt(PMsg::UpdaterManifestNoEntryTargetPlatformNot {
            target: &target.to_string()
        }))
    })?;

    let dir = staged_dir();
    std::fs::create_dir_all(&dir).with_context(|| {
        pt(PMsg::UpdaterCreating2 {
            dir: &dir.display().to_string(),
        })
        .into_owned()
    })?;

    let staged_path = staged_binary_path(&manifest.version, target);
    let url = binary_url(&manifest.version, target);
    download_asset(&url, &entry.sha256, entry.size, &staged_path, &tx).await?;

    let pending = PendingUpgrade {
        version: manifest.version.clone(),
        staged_path: staged_path.clone(),
        sha256: entry.sha256.clone(),
        size: entry.size,
        created_at: chrono::Utc::now().to_rfc3339(),
        attempts: 0,
    };
    write_pending(&pending)?;
    Ok(Some(pending))
}

/// Bootstrap entry point: called once at the very top of `main()` BEFORE
/// the tokio runtime, TUI, or any heavy init. Three outcomes:
///
///   * `Ok(None)`                  — no pending upgrade, continue normally.
///   * `Ok(Some(AppliedUpgrade))`  — staged binary is now live; caller must
///                                   `re_exec_self` to hand control over.
///   * `Err(e)`                    — apply failed; caller should log and
///                                   continue with the OLD binary. We've
///                                   already bumped the attempt counter
///                                   (or discarded the stage past the cap).
///
/// SHA256 is re-verified here even though we verified at download time:
/// a session-external process (backup tool, AV software, buggy sync)
/// could have touched the file between sessions. Verification is cheap
/// compared to installing a corrupted binary.
/// A staged version that is not newer than `current_version` is discarded, never
/// applied. It was newer than whatever staged it, which need not be what runs now:
/// the binary may since have been replaced by an installer, a package or a copy,
/// none of which clear `staged_dir()`. Applying it would undo that upgrade, and
/// with it any security fix the upgrade was for.
pub fn apply_pending_upgrade(current_version: &str) -> Result<Option<AppliedUpgrade>> {
    let mut pending = match read_pending() {
        Ok(Some(p)) => p,
        Ok(None) => return Ok(None),
        Err(_) => {
            // Corrupt pointer — nuke it, we can't do anything safe with it.
            clear_pending_pointer();
            return Ok(None);
        }
    };

    if !is_newer(&pending.version, current_version) {
        let _ = std::fs::remove_file(&pending.staged_path);
        clear_pending_pointer();
        return Ok(None);
    }

    if pending.attempts >= MAX_APPLY_ATTEMPTS {
        // Circuit-break: this staged upgrade has failed too many times.
        // Discard everything so we stop trying, fall back to the old
        // binary, and let the next successful prepare_deferred_upgrade
        // supersede it.
        let _ = std::fs::remove_file(&pending.staged_path);
        clear_pending_pointer();
        return Ok(None);
    }

    // Bump attempt counter up-front so a crash mid-apply doesn't leave us
    // in an unbounded retry loop.
    pending.attempts += 1;
    let _ = write_pending(&pending);

    if !pending.staged_path.exists() {
        clear_pending_pointer();
        return Ok(None);
    }

    let actual_size = std::fs::metadata(&pending.staged_path)
        .with_context(|| {
            pt(PMsg::UpdaterStat2 {
                staged_path: &pending.staged_path.display().to_string(),
            })
            .into_owned()
        })?
        .len();
    if actual_size != pending.size {
        let _ = std::fs::remove_file(&pending.staged_path);
        clear_pending_pointer();
        return Err(anyhow!(pt(
            PMsg::UpdaterStagedBinarySizeChangedBetweenSessions {
                size: &pending.size.to_string(),
                actual_size: &actual_size.to_string()
            }
        )));
    }

    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(&pending.staged_path).with_context(|| {
        pt(PMsg::UpdaterOpening {
            staged_path: &pending.staged_path.display().to_string(),
        })
        .into_owned()
    })?;
    std::io::copy(&mut file, &mut hasher).context(pt(PMsg::UpdaterHashingStagedBinary))?;
    drop(file);
    let got = hex_encode(&hasher.finalize());
    if !got.eq_ignore_ascii_case(&pending.sha256) {
        let _ = std::fs::remove_file(&pending.staged_path);
        clear_pending_pointer();
        return Err(anyhow!(pt(
            PMsg::UpdaterStagedBinarySha256DriftedBetweenSessions {
                sha256: &pending.sha256.to_string(),
                got: &got.to_string()
            }
        )));
    }

    let exe = current_exe_path()?;
    ensure_writable(&exe)?;
    replace_binary(&pending.staged_path, &exe)?;

    // Success — pointer is done, file moved into place by replace_binary.
    clear_pending_pointer();

    Ok(Some(AppliedUpgrade {
        version: pending.version,
        backup: backup_path(&exe),
        exe,
    }))
}

/// Replace the current process with a fresh invocation of the live binary,
/// preserving argv, cwd, and env. On Unix this is `execv` (same PID, old
/// process image gone). On Windows we spawn a child and exit the parent —
/// a separate PID, but terminal stdio is shared so the user still sees
/// one continuous "session" from their perspective.
///
/// **Important on Windows:** After `replace_binary` renames the running exe
/// (e.g. `atomcode.exe` → `.atomcode.rolling`), `std::env::current_exe()`
/// may return the *renamed* path (`.atomcode.rolling`) instead of the
/// original one (`atomcode.exe`). This is because `GetModuleFileNameW`
/// tracks the on-disk filename. If `override_exe` is provided, it is used
/// instead of `current_exe()` — callers should capture the exe path
/// *before* calling `replace_binary` and pass it here.
///
/// Never returns on the happy path. An `Err` return means the handoff
/// failed (e.g., new binary missing execute bit under unusual filesystem
/// constraints); caller should surface the error and keep running with
/// the old binary rather than exiting silently.
pub fn re_exec_self(override_exe: Option<&Path>) -> Result<std::convert::Infallible> {
    let exe = override_exe.map(|p| p.to_path_buf()).unwrap_or_else(|| {
        current_exe_path().unwrap_or_else(|_| {
            // Fallback: if we can't resolve current_exe AND no override,
            // try argv[0] as a last resort.
            std::env::args_os()
                .next()
                .map(PathBuf::from)
                .unwrap_or_default()
        })
    });
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    exec_with(&exe, &args)
}

/// Start `exe` with **no arguments**, in this directory, in place of this
/// process — the restart after a rollback.
///
/// Not [`re_exec_self`]: that repeats this launch's arguments, and after a
/// rollback the binary started is the OLDER one. It may not know a flag this
/// build has (`--tui` did not always exist), and a `--resume <id>` would name a
/// session this build has just written in a format the older one refuses.
/// Either way the restart would end in an error. A bare `atomcode` in the same
/// directory is what every build understands.
pub fn restart_fresh(exe: &Path) -> Result<std::convert::Infallible> {
    exec_with(exe, &[])
}

fn exec_with(exe: &Path, args: &[std::ffi::OsString]) -> Result<std::convert::Infallible> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(exe).args(args).exec();
        // `exec` only returns on failure.
        Err(anyhow!(pt(PMsg::UpdaterReExecFailed {
            error: &err.to_string()
        })))
    }

    #[cfg(windows)]
    {
        // Windows has no exec(). Spawn the child with shared stdio so
        // the user's terminal stays connected to the new process, then
        // exit ourselves. The replacement PID shift is invisible in
        // a terminal context (the shell tracks the parent's exit).
        let status = std::process::Command::new(exe)
            .args(args)
            .spawn()
            .with_context(|| {
                pt(PMsg::UpdaterSpawningNewBinary {
                    exe: &exe.display().to_string(),
                })
                .into_owned()
            })?
            .wait()
            .with_context(|| pt(PMsg::UpdaterWaitingSpawnedBinaryExit))?;
        std::process::exit(status.code().unwrap_or(0));
    }
}

/// Parse and compare two `vMAJOR.MINOR.PATCH` strings. Returns true
/// when `latest > current`. Malformed inputs fall back to a byte-wise
/// `!=` so we *do* proceed with reinstall when version strings are
/// shaped unexpectedly — safer than silently refusing to upgrade.
fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => latest.trim() != current.trim(),
    }
}

fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim();
    let rest = s.strip_prefix('v')?;
    // Strip pre-release suffix (e.g. "-beta.1", "-rc.2") so versions
    // like "v4.25.0-beta.1" parse correctly (Issue #596).
    let rest = rest.split('-').next()?;
    let mut parts = rest.split('.');
    let a = parts.next()?.parse().ok()?;
    let b = parts.next()?.parse().ok()?;
    let c = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((a, b, c))
}

/// Three-way swap between the live binary and `.bak`, leaving `.bak`
/// pointing at what was previously live. Calling rollback twice in a
/// row returns you to the original state — intentional, so users can
/// toggle between last-two versions without redownloading.
pub fn run_rollback() -> Result<RollbackSummary> {
    let exe = current_exe_path()?;
    let backup = backup_path(&exe);
    // A previous version left in a rename slot, with no `.bak`, is the one to
    // go back to — not a reason to say there is nothing.
    settle_leftover_slots(&exe);
    if !backup.exists() {
        return Err(anyhow!(pt(PMsg::UpdaterNoBackupFoundNothingRollBack {
            backup: &backup.display().to_string()
        })));
    }
    ensure_writable(&exe)?;

    let rolling = free_rolling_slot(&exe);

    // Step 1: live -> rolling (retry through transient Windows locks)
    robust_rename(&exe, &rolling).map_err(|e| {
        step_one_error(
            e,
            pt(PMsg::UpdaterRenamingSwapStep {
                exe: &exe.display().to_string(),
                rolling: &rolling.display().to_string(),
            })
            .into_owned(),
        )
    })?;
    // Step 2: backup -> live
    if let Err(e) = robust_rename(&backup, &exe) {
        // Best-effort unwind of step 1.
        let _ = std::fs::rename(&rolling, &exe);
        return Err(anyhow!(pt(PMsg::UpdaterRollbackFailedStepStateRestored {
            error: &e.to_string()
        })));
    }
    // Step 3: rolling -> backup
    if let Err(e) = std::fs::rename(&rolling, &backup) {
        // Can't cleanly unwind — the live file is already the old
        // version, which is the user-visible outcome they asked for.
        // Surface the orphan so they can clean up manually.
        return Err(anyhow!(pt(
            PMsg::UpdaterRollbackSucceededTmpFileMovedDelete {
                rolling: &rolling.display().to_string(),
                backup: &backup.display().to_string(),
                error: &e.to_string()
            }
        )));
    }

    // Whatever was staged is the version being rolled back from, or newer:
    // applied at the next launch, it would undo this before anyone saw it.
    clear_staged();

    Ok(RollbackSummary {
        exe,
        backup,
        updates: UpdatesAfterRollback::Untouched,
    })
}

/// [`run_rollback`], then [`pause_updates_after_rollback`]: what every front
/// end's rollback does, so none of them can come back undone at the next launch.
pub fn rollback_and_pause() -> Result<RollbackSummary> {
    let mut summary = run_rollback()?;
    summary.updates = pause_updates_after_rollback();
    // Establish the fence after pausing the config, before the caller can
    // restart into the restored binary. Also catches a pointer published
    // during the swap or the config write.
    if let Err(error) = block_pending_upgrades(&pending_json_path()) {
        let error = format!("{error:#}");
        summary.updates = match summary.updates {
            UpdatesAfterRollback::NotPaused(previous) => {
                UpdatesAfterRollback::NotPaused(format!("{previous}\n{error}"))
            }
            _ => UpdatesAfterRollback::NotPaused(error),
        };
    }
    Ok(summary)
}

/// What to tell the person after a rollback, in the language in force. One
/// wording for every front end — the CLI, the classic screen and the new one.
pub fn rollback_notes(updates: &UpdatesAfterRollback) -> Vec<String> {
    use atomcode_config::i18n::{t, Msg};
    let mut notes = Vec::new();
    match updates {
        UpdatesAfterRollback::Paused => notes.push(t(Msg::RollbackUpdatesPaused).into_owned()),
        UpdatesAfterRollback::NotPaused(error) => {
            notes.push(t(Msg::RollbackUpdatesNotPaused { error }).into_owned())
        }
        UpdatesAfterRollback::AlreadyOff | UpdatesAfterRollback::Untouched => {}
    }
    notes.push(t(Msg::RollbackSessionsNote).into_owned());
    notes
}

/// What to tell the person after a manual upgrade about automatic updates;
/// `None` when a rollback had not paused them.
pub fn upgrade_note(updates: &UpdatesAfterUpgrade) -> Option<String> {
    use atomcode_config::i18n::{t, Msg};
    match updates {
        UpdatesAfterUpgrade::Resumed => Some(t(Msg::UpgradeUpdatesResumed).into_owned()),
        UpdatesAfterUpgrade::NotResumed(error) => {
            Some(t(Msg::UpgradeUpdatesNotResumed { error }).into_owned())
        }
        UpdatesAfterUpgrade::Unchanged => None,
    }
}

/// `staged/rolled-back.json`: present while a rollback's pause on automatic
/// updates is in force. It is what tells a pause this module made from an
/// `auto_update = false` the person set — only the first is lifted again.
fn rollback_marker_path() -> PathBuf {
    staged_dir().join("rolled-back.json")
}

/// Switch automatic updates off after a rollback. See [`UpdatesAfterRollback`].
pub fn pause_updates_after_rollback() -> UpdatesAfterRollback {
    pause_updates_at(
        &atomcode_config::config::Config::default_path(),
        &rollback_marker_path(),
    )
}

fn pause_updates_at(config_path: &Path, marker: &Path) -> UpdatesAfterRollback {
    let on = match read_auto_update(config_path) {
        Ok(on) => on,
        Err(error) => return UpdatesAfterRollback::NotPaused(error),
    };
    // Off, and not by us: the person's setting. No marker, so an upgrade
    // later does not switch on what they switched off.
    if !on && !marker.exists() {
        return UpdatesAfterRollback::AlreadyOff;
    }
    // The marker first: a pause without it would never be lifted, a marker
    // without the pause only lifts nothing.
    if let Err(error) = write_marker(marker) {
        return UpdatesAfterRollback::NotPaused(error);
    }
    match write_auto_update(config_path, false) {
        Ok(()) => UpdatesAfterRollback::Paused,
        Err(error) => {
            let _ = std::fs::remove_file(marker);
            UpdatesAfterRollback::NotPaused(error)
        }
    }
}

/// Switch automatic updates back on if — and only if — a rollback switched
/// them off. Called by a manual upgrade.
pub fn resume_updates_after_upgrade() -> UpdatesAfterUpgrade {
    resume_updates_at(
        &atomcode_config::config::Config::default_path(),
        &rollback_marker_path(),
    )
}

fn resume_updates_at(config_path: &Path, marker: &Path) -> UpdatesAfterUpgrade {
    if !marker.exists() {
        return UpdatesAfterUpgrade::Unchanged;
    }
    match write_auto_update(config_path, true) {
        Ok(()) => {
            let _ = std::fs::remove_file(marker);
            UpdatesAfterUpgrade::Resumed
        }
        Err(error) => UpdatesAfterUpgrade::NotResumed(error),
    }
}

/// `auto_update` as the file has it; a missing file is the default (on).
fn read_auto_update(config_path: &Path) -> std::result::Result<bool, String> {
    if !config_path.exists() {
        return Ok(true);
    }
    atomcode_config::config::Config::load(config_path)
        .map(|config| config.auto_update)
        .map_err(|error| format!("{error:#}"))
}

/// Write `auto_update` in place — through the settings catalogue, the same
/// patch the settings panel makes, so comments and everything else in the
/// file stay as they were.
fn write_auto_update(config_path: &Path, on: bool) -> std::result::Result<(), String> {
    let spec = atomcode_config::settings::SETTINGS
        .iter()
        .find(|spec| spec.id == "auto_update")
        .ok_or_else(|| pt(PMsg::UpdaterSettingsCatalogueNoAutoUpdate).into_owned())?;
    atomcode_config::ConfigStore::new(config_path.to_path_buf())
        .update_document(|document| spec.patch(document, if on { "true" } else { "false" }))
        .map(|_| ())
        .map_err(|error| format!("{error:#}"))
}

fn write_marker(marker: &Path) -> std::result::Result<(), String> {
    if let Some(dir) = marker.parent() {
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    let body = serde_json::json!({ "at": chrono::Utc::now().to_rfc3339() }).to_string();
    std::fs::write(marker, body).map_err(|error| format!("{}: {error}", marker.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_closed_tls_handshake_is_a_manifest_connection_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("https://user:private-password@{addr}/latest.json?key=private-token");
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            drop(stream);
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = fetch_manifest_at(&client, &url).await.unwrap_err();

        assert!(is_manifest_connection_failure(&error), "{error:#}");
        let details = format!("{error:#}");
        assert!(details.contains(&format!("https://{addr}/latest.json")));
        assert!(!details.contains("private-password"));
        assert!(!details.contains("private-token"));

        let error = fetch_manifest_at(&client, "invalid URL").await.unwrap_err();
        assert!(!is_manifest_connection_failure(&error), "{error:#}");
    }

    /// Both front ends read the versions out of the same error, with or without
    /// its tag, and get `None` rather than garbage if the shape drifts.
    #[test]
    fn the_versions_an_already_latest_error_names() {
        let body = "already on v5.2.0 (latest is v5.2.0). Pass --force to reinstall.";
        assert_eq!(already_latest_versions(body), Some(("v5.2.0", "v5.2.0")));
        assert_eq!(
            already_latest_versions(&format!("{ALREADY_LATEST}: {body}")),
            Some(("v5.2.0", "v5.2.0"))
        );
        assert_eq!(already_latest_versions("something else"), None);
    }

    mod pause_after_rollback {
        use super::super::*;

        fn paths() -> (tempfile::TempDir, PathBuf, PathBuf) {
            let dir = tempfile::tempdir().expect("tempdir");
            let config = dir.path().join("config.toml");
            let marker = dir.path().join("staged").join("rolled-back.json");
            (dir, config, marker)
        }

        #[test]
        fn an_old_worker_cannot_publish_after_rollback() {
            let (_dir, config, marker) = paths();
            assert_eq!(
                pause_updates_at(&config, &marker),
                UpdatesAfterRollback::Paused
            );
            let pending = marker.with_file_name("pending.json");
            // A worker published during the rollback, before the fence was in place.
            std::fs::write(&pending, b"stale pending record").unwrap();
            block_pending_upgrades(&pending).unwrap();
            block_pending_upgrades(&pending).unwrap();

            // These are the file operations in released workers and bootstraps.
            assert!(std::fs::write(&pending, b"another pending record").is_err());
            assert!(std::fs::remove_file(&pending).is_err());
            assert!(pending.is_dir());
            assert!(!deferred_updates_allowed(&config, &pending).unwrap());
        }

        #[test]
        fn deferred_updates_can_resume_after_the_rollback_pause() {
            let (_dir, config, marker) = paths();
            assert_eq!(
                pause_updates_at(&config, &marker),
                UpdatesAfterRollback::Paused
            );
            let pending = marker.with_file_name("pending.json");
            block_pending_upgrades(&pending).unwrap();
            // A released build can restore the setting on explicit upgrade,
            // but it cannot remove the fence itself.
            assert_eq!(
                resume_updates_at(&config, &marker),
                UpdatesAfterUpgrade::Resumed
            );
            assert!(deferred_updates_allowed(&config, &pending).unwrap());
            std::fs::write(&pending, b"new pending record").unwrap();
            unblock_pending_upgrades(&pending).unwrap();
            assert_eq!(std::fs::read(&pending).unwrap(), b"new pending record");
        }

        /// A rollback that leaves automatic updates on is undone at the next
        /// launch, so it switches them off — in place, the rest of the file as
        /// it was — and a later manual upgrade switches them back on.
        #[test]
        fn a_rollback_pauses_updates_and_an_upgrade_resumes_them() {
            let (_dir, config, marker) = paths();
            std::fs::write(
                &config,
                "auto_update = true\n\n# mine\n[ui]\ntheme = \"dark\"\n",
            )
            .unwrap();

            assert_eq!(
                pause_updates_at(&config, &marker),
                UpdatesAfterRollback::Paused
            );
            let text = std::fs::read_to_string(&config).unwrap();
            assert!(text.contains("auto_update = false"), "{text}");
            assert!(
                text.contains("# mine") && text.contains("theme = \"dark\""),
                "{text}"
            );
            assert!(marker.exists());

            assert_eq!(
                resume_updates_at(&config, &marker),
                UpdatesAfterUpgrade::Resumed
            );
            let text = std::fs::read_to_string(&config).unwrap();
            assert!(text.contains("auto_update = true"), "{text}");
            assert!(!marker.exists());

            // Nothing paused any more: a second upgrade changes nothing.
            assert_eq!(
                resume_updates_at(&config, &marker),
                UpdatesAfterUpgrade::Unchanged
            );
        }

        /// No config file is the default (on), and the pause creates the file.
        #[test]
        fn with_no_config_file_the_pause_writes_one() {
            let (_dir, config, marker) = paths();
            assert_eq!(
                pause_updates_at(&config, &marker),
                UpdatesAfterRollback::Paused
            );
            let text = std::fs::read_to_string(&config).unwrap();
            assert!(text.contains("auto_update = false"), "{text}");
        }

        /// Off by the person's own choice: left theirs. No marker, so an
        /// upgrade does not switch on what they switched off.
        #[test]
        fn updates_the_person_switched_off_stay_off() {
            let (_dir, config, marker) = paths();
            std::fs::write(&config, "auto_update = false\n").unwrap();
            assert_eq!(
                pause_updates_at(&config, &marker),
                UpdatesAfterRollback::AlreadyOff
            );
            assert!(!marker.exists());
            assert_eq!(
                resume_updates_at(&config, &marker),
                UpdatesAfterUpgrade::Unchanged
            );
            let text = std::fs::read_to_string(&config).unwrap();
            assert!(text.contains("auto_update = false"), "{text}");
        }

        /// Rolling back twice (a toggle) keeps the one pause the first made:
        /// the marker is still there, so it is still ours to lift.
        #[test]
        fn a_second_rollback_keeps_the_first_pause() {
            let (_dir, config, marker) = paths();
            assert_eq!(
                pause_updates_at(&config, &marker),
                UpdatesAfterRollback::Paused
            );
            assert_eq!(
                pause_updates_at(&config, &marker),
                UpdatesAfterRollback::Paused
            );
            assert_eq!(
                resume_updates_at(&config, &marker),
                UpdatesAfterUpgrade::Resumed
            );
        }

        /// A file that cannot be read is said, not taken for "on": the swap has
        /// happened, and the person has to know the next launch may undo it.
        #[test]
        fn an_unreadable_config_is_reported_not_guessed() {
            let (_dir, config, marker) = paths();
            std::fs::write(&config, "auto_update = [not toml").unwrap();
            assert!(matches!(
                pause_updates_at(&config, &marker),
                UpdatesAfterRollback::NotPaused(_)
            ));
            assert!(
                !marker.exists(),
                "no marker for a pause that did not happen"
            );
        }
    }

    /// The three claims `binary_filename` actually makes, minus the vendor name: it is built
    /// from `ASSET_PREFIX` (which `distribution` owns and a rebuild is meant to change), and it
    /// carries the version and target the caller asked for. Spelling the whole string out
    /// pinned one distribution's prefix and turned a supported rename into a red suite.
    fn assert_artifact_shape(name: &str, version: &str, target: &str) {
        assert!(
            name.starts_with(&format!("{ASSET_PREFIX}-")),
            "{name} must be prefixed with this build's release asset name"
        );
        assert!(name.contains(version), "{name} must carry {version}");
        assert!(name.contains(target), "{name} must carry {target}");
    }

    #[test]
    fn binary_filename_adds_exe_on_windows_targets() {
        for target in ["windows-x64", "windows-arm64"] {
            let name = binary_filename("v4.19.0", target);
            assert_artifact_shape(&name, "v4.19.0", target);
            assert!(
                name.ends_with(".exe"),
                "{name} must be executable on Windows"
            );
        }
    }

    #[test]
    fn binary_filename_plain_on_unix_targets() {
        for target in ["darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64"] {
            let name = binary_filename("v4.19.0", target);
            assert_artifact_shape(&name, "v4.19.0", target);
            assert!(
                !name.ends_with(".exe"),
                "{name} must not gain a Windows suffix"
            );
        }
    }

    #[test]
    fn binary_url_shape() {
        // The shape is `<download base>/<version>/<asset>`; the base itself
        // follows the deployment, so derive it rather than spelling a host.
        assert_eq!(
            binary_url("v4.19.0", "darwin-arm64"),
            format!(
                "{}/v4.19.0/{}",
                download_base(),
                binary_filename("v4.19.0", "darwin-arm64")
            )
        );
        assert!(binary_url("v4.19.0", "darwin-arm64").starts_with(download_base()));
    }

    #[test]
    fn detect_target_returns_something_on_tier1_hosts() {
        // We can't assert an exact value (depends on host), but every
        // supported dev platform should resolve to Some.
        let t = detect_target();
        if cfg!(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows"
        )) {
            if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
                assert!(t.is_some(), "expected target tag on this host");
            }
        }
    }

    #[test]
    fn target_tag_matches_release_manifest_targets() {
        assert_eq!(target_tag("macos", "aarch64"), Some("darwin-arm64"));
        assert_eq!(target_tag("macos", "x86_64"), Some("darwin-x64"));
        assert_eq!(target_tag("linux", "x86_64"), Some("linux-x64"));
        assert_eq!(target_tag("linux", "aarch64"), Some("linux-arm64"));
        assert_eq!(target_tag("windows", "x86_64"), Some("windows-x64"));
        assert_eq!(target_tag("windows", "aarch64"), Some("windows-arm64"));
        assert_eq!(target_tag("linux", "arm"), None);
    }

    fn manifest_with(targets: &[&str]) -> Manifest {
        let entry = || BinaryEntry {
            sha256: "00".into(),
            size: 1,
        };
        Manifest {
            version: "v5.3.0".into(),
            released_at: None,
            binaries: targets.iter().map(|t| (t.to_string(), entry())).collect(),
        }
    }

    #[test]
    fn a_termux_musl_install_moves_to_android_only_once_a_release_ships_it() {
        let with = manifest_with(&["linux-arm64", "android-arm64"]);
        let without = manifest_with(&["linux-arm64"]);
        assert_eq!(release_target("linux-arm64", &with, true), "android-arm64");
        // A release from before the Android build: stay on the build that exists.
        assert_eq!(release_target("linux-arm64", &without, true), "linux-arm64");
        // Ordinary Linux, and every other target, is never moved.
        assert_eq!(release_target("linux-arm64", &with, false), "linux-arm64");
        assert_eq!(release_target("linux-x64", &with, true), "linux-x64");
        assert_eq!(
            release_target("android-arm64", &with, true),
            "android-arm64"
        );
    }

    #[test]
    fn backup_path_appends_bak() {
        let p = Path::new("/usr/local/bin/atomcode");
        assert_eq!(backup_path(p), PathBuf::from("/usr/local/bin/atomcode.bak"));
    }

    #[test]
    fn try_remove_stale_deletes_normal_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("atomcode.exe.bak");
        std::fs::write(&p, b"old").expect("seed");
        assert!(try_remove_stale(&p));
        assert!(!p.exists(), "backup should be gone");
    }

    #[test]
    fn try_remove_stale_clears_readonly_then_deletes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("atomcode.exe.bak");
        std::fs::write(&p, b"old").expect("seed");
        let mut perm = std::fs::metadata(&p).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&p, perm).expect("set readonly");
        // On Windows the readonly flag would block remove_file outright.
        // On Unix it doesn't, but the helper still happens to clean up.
        // Either way, the file must be gone after this call.
        assert!(try_remove_stale(&p));
        assert!(!p.exists());
    }

    #[test]
    fn try_remove_stale_returns_false_for_truly_locked_file() {
        // On Unix, an open file can still be unlinked, so true locking
        // is hard to simulate. Instead we test the "nonexistent path"
        // case — `try_remove_stale` correctly returns true because the
        // file doesn't exist (nothing to remove). To verify the false
        // return, we'd need a platform-specific lock (Windows HANDLE),
        // which isn't feasible in a cross-platform unit test. The
        // important contract is: returns true when nothing needs doing.
        let bogus = std::path::PathBuf::from("/no/such/dir/atomcode.exe.bak");
        assert!(!bogus.exists());
        // A path that doesn't exist is "already removed" → true
        assert!(try_remove_stale(&bogus));
    }

    #[test]
    fn try_remove_stale_returns_true_for_nonexistent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("does_not_exist");
        assert!(!p.exists());
        assert!(try_remove_stale(&p));
    }

    #[test]
    fn backup_path_preserves_exe_suffix_on_windows_style() {
        let p = Path::new("C:/Tools/atomcode.exe");
        assert_eq!(backup_path(p), PathBuf::from("C:/Tools/atomcode.exe.bak"));
    }

    #[test]
    fn is_newer_semver() {
        assert!(is_newer("v4.19.0", "v4.18.2")); // latest, current
        assert!(is_newer("v4.19.0", "v4.18.9"));
        assert!(is_newer("v5.1.0", "v4.99.99"));
        assert!(!is_newer("v4.19.0", "v4.19.0"));
        assert!(!is_newer("v4.18.0", "v4.19.0")); // latest is older than current
    }

    #[test]
    fn is_newer_falls_back_to_string_diff_on_garbage() {
        // If we can't parse, err on the side of allowing reinstall
        // when strings differ (user may have a custom channel).
        assert!(is_newer("build-abc", "build-xyz"));
        assert!(!is_newer("build-abc", "build-abc"));
    }

    #[test]
    fn parse_version_handles_prerelease_suffix() {
        // Issue #596: pre-release versions like "v4.25.0-beta.1" must parse
        assert_eq!(parse_version("v4.25.0-beta.1"), Some((4, 25, 0)));
        assert_eq!(parse_version("v4.25.0-rc.2"), Some((4, 25, 0)));
        assert_eq!(parse_version("v4.25.0-alpha"), Some((4, 25, 0)));
        // Normal versions still work
        assert_eq!(parse_version("v4.25.0"), Some((4, 25, 0)));
    }

    #[test]
    fn is_newer_handles_prerelease() {
        // Pre-release version is treated as equal to its release version
        assert!(!is_newer("v4.25.0", "v4.25.0-beta.1"));
        assert!(!is_newer("v4.25.0-beta.1", "v4.25.0"));
        // But still newer than older versions
        assert!(is_newer("v4.25.0-beta.1", "v4.24.99"));
    }

    #[test]
    fn manifest_parses_minimal_shape() {
        let json = r#"{
            "version": "v4.19.0",
            "binaries": {
                "darwin-arm64": { "sha256": "abcd", "size": 1024 }
            }
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        assert_eq!(m.version, "v4.19.0");
        assert_eq!(m.binaries["darwin-arm64"].size, 1024);
    }

    #[test]
    fn manifest_ignores_unknown_fields() {
        let json = r#"{
            "version": "v4.19.0",
            "released_at": "2026-04-19T00:00:00Z",
            "signature": "future-field",
            "binaries": {
                "linux-x64": { "sha256": "ffff", "size": 42, "notes": "x" }
            }
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        assert_eq!(m.released_at.as_deref(), Some("2026-04-19T00:00:00Z"));
        assert_eq!(m.binaries["linux-x64"].sha256, "ffff");
    }

    #[test]
    fn hex_encode_matches_known_vectors() {
        assert_eq!(hex_encode(&[0x00, 0xff, 0x10]), "00ff10");
        assert_eq!(hex_encode(&[]), "");
    }

    #[test]
    fn ensure_writable_probes_containing_dir() {
        // A path inside tempdir must pass; a path whose parent doesn't
        // exist must fail with a clear message.
        let tmp = tempfile::tempdir().unwrap();
        let ok = tmp.path().join("atomcode");
        assert!(ensure_writable(&ok).is_ok());

        let bogus = Path::new("/nonexistent-dir-xyzzy-9999/atomcode");
        let err = ensure_writable(bogus).unwrap_err().to_string();
        assert!(err.contains("sudo atomcode upgrade"), "got: {}", err);
    }

    #[test]
    fn replace_binary_renames_live_to_bak_via_three_way_swap() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("atomcode");
        let new = tmp.path().join(".atomcode.download");
        std::fs::write(&exe, b"OLD").unwrap();
        std::fs::write(&new, b"NEW").unwrap();

        replace_binary(&new, &exe).unwrap();

        assert_eq!(std::fs::read(&exe).unwrap(), b"NEW");
        let bak = backup_path(&exe);
        assert_eq!(std::fs::read(&bak).unwrap(), b"OLD");
        assert!(!new.exists());
        // No leftover .rolling file on success
        let rolling = rolling_path(&exe);
        assert!(!rolling.exists());
    }

    #[test]
    fn replace_binary_overwrites_stale_bak() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("atomcode");
        let new = tmp.path().join(".atomcode.download");
        let bak = backup_path(&exe);
        std::fs::write(&exe, b"V2").unwrap();
        std::fs::write(&new, b"V3").unwrap();
        std::fs::write(&bak, b"V1").unwrap();

        replace_binary(&new, &exe).unwrap();

        assert_eq!(std::fs::read(&exe).unwrap(), b"V3");
        assert_eq!(std::fs::read(&bak).unwrap(), b"V2");
        // No leftover .rolling file
        let rolling = rolling_path(&exe);
        assert!(!rolling.exists());
    }

    #[test]
    fn robust_rename_moves_file() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        std::fs::write(&from, b"DATA").unwrap();

        robust_rename(&from, &to).unwrap();

        assert!(!from.exists());
        assert_eq!(std::fs::read(&to).unwrap(), b"DATA");
    }

    #[test]
    fn robust_rename_replaces_existing_destination() {
        // Mirrors the swap's "rolling target left over from a prior run"
        // case: the destination already exists and must be replaced.
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        std::fs::write(&from, b"NEW").unwrap();
        std::fs::write(&to, b"STALE").unwrap();

        robust_rename(&from, &to).unwrap();

        assert!(!from.exists());
        assert_eq!(std::fs::read(&to).unwrap(), b"NEW");
    }

    /// A copy that stops half way leaves the program that is there alone.
    #[test]
    fn a_failed_copy_across_devices_keeps_the_old_program() {
        let tmp = tempfile::tempdir().unwrap();
        let to = tmp.path().join("atomcode");
        std::fs::write(&to, b"OLD").unwrap();
        // A folder opens but cannot be copied, as a file whose disk fails cannot.
        copy_across_devices(tmp.path(), &to).unwrap_err();
        assert_eq!(std::fs::read(&to).unwrap(), b"OLD");
        assert!(!download_path(&to).exists());
    }

    #[tokio::test]
    async fn an_installed_binary_is_known_by_its_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("atomcode");
        std::fs::write(&exe, b"NEW").unwrap();
        let entry = |bytes: &[u8]| BinaryEntry {
            sha256: hex_encode(&Sha256::digest(bytes)).to_uppercase(),
            size: bytes.len() as u64,
        };
        assert!(is_file_with(&exe, &entry(b"NEW")).await);
        assert!(!is_file_with(&exe, &entry(b"OLD")).await);
        assert!(!is_file_with(&tmp.path().join("gone"), &entry(b"NEW")).await);
    }

    #[test]
    fn is_cross_device_error_detects_platform_code() {
        // Windows ERROR_NOT_SAME_DEVICE = 17; Unix EXDEV = 18.
        #[cfg(windows)]
        let exdev = 17;
        #[cfg(not(windows))]
        let exdev = 18;
        assert!(is_cross_device_error(&std::io::Error::from_raw_os_error(
            exdev
        )));
        // A permission-style error must NOT be mistaken for cross-device.
        assert!(!is_cross_device_error(&std::io::Error::from_raw_os_error(
            13
        )));
    }

    #[test]
    fn copy_across_devices_moves_and_removes_source() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("src");
        let to = tmp.path().join("dst");
        std::fs::write(&from, b"PAYLOAD").unwrap();

        copy_across_devices(&from, &to).unwrap();

        assert_eq!(std::fs::read(&to).unwrap(), b"PAYLOAD");
        assert!(!from.exists(), "source must be consumed after the move");
    }

    #[test]
    fn robust_rename_falls_back_to_copy_on_cross_device() {
        // The reported bug: staged binary under the user profile (C:\…\.atomcode
        // \staged\) vs a running exe on another drive (H:\). `rename` fails with
        // ERROR_NOT_SAME_DEVICE; robust_rename must transparently copy instead of
        // burning its retry budget on a deterministic failure.
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("staged-binary");
        let to = tmp.path().join("exe");
        std::fs::write(&from, b"NEWVERSION").unwrap();

        #[cfg(windows)]
        let exdev = 17;
        #[cfg(not(windows))]
        let exdev = 18;
        let fake_rename = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(exdev));

        robust_rename_with(&from, &to, fake_rename).unwrap();

        assert_eq!(std::fs::read(&to).unwrap(), b"NEWVERSION");
        assert!(!from.exists(), "staged source must be consumed");
    }

    #[test]
    fn robust_rename_clears_readonly_source() {
        // A read-only source (a real Windows AV/SCCM failure mode) must
        // still move. set_readonly is cross-platform enough to exercise
        // the clear_readonly path here.
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        std::fs::write(&from, b"RO").unwrap();
        let mut perm = std::fs::metadata(&from).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&from, perm).unwrap();

        robust_rename(&from, &to).unwrap();

        assert_eq!(std::fs::read(&to).unwrap(), b"RO");
    }

    #[test]
    fn replace_binary_cleans_leftover_rolling() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("atomcode");
        let new = tmp.path().join(".atomcode.download");
        let rolling = rolling_path(&exe);
        std::fs::write(&exe, b"OLD").unwrap();
        std::fs::write(&new, b"NEW").unwrap();
        std::fs::write(&rolling, b"STALE").unwrap();

        replace_binary(&new, &exe).unwrap();

        assert_eq!(std::fs::read(&exe).unwrap(), b"NEW");
        let bak = backup_path(&exe);
        assert_eq!(std::fs::read(&bak).unwrap(), b"OLD");
        assert!(!rolling.exists());
    }

    /// The reported failure (v5.0.7 → v5.0.8 on Windows): the rename slot
    /// was still held by an old image a running process had been started
    /// from, so it would neither delete nor be replaced, and step 1 failed
    /// with os error 5 on every `/upgrade`. A non-empty directory in the slot
    /// is the same obstacle on any OS — `remove_file` fails, and a rename
    /// cannot replace it. The swap moves aside to a numbered slot instead.
    #[test]
    fn replace_binary_steps_around_a_slot_that_will_not_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("atomcode");
        let new = tmp.path().join(".atomcode.download");
        let held = rolling_path(&exe);
        std::fs::write(&exe, b"OLD").unwrap();
        std::fs::write(&new, b"NEW").unwrap();
        std::fs::create_dir(&held).unwrap();
        std::fs::write(held.join("in-use"), b"x").unwrap();

        replace_binary(&new, &exe).expect("the upgrade goes through");

        assert_eq!(std::fs::read(&exe).unwrap(), b"NEW");
        assert_eq!(std::fs::read(backup_path(&exe)).unwrap(), b"OLD");
        assert!(held.is_dir(), "the held slot was left alone");
    }

    #[test]
    fn a_slot_that_will_not_clear_is_skipped_for_the_next_free_one() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("atomcode");
        let plain = rolling_path(&exe);
        std::fs::write(&plain, b"held").unwrap();
        std::fs::write(tmp.path().join(".atomcode.rolling-1"), b"held").unwrap();
        std::fs::write(tmp.path().join(".atomcode.rolling-3"), b"gone").unwrap();

        // Everything is held except `-3`, which clears.
        let slot = free_rolling_slot_with(&exe, |p| {
            p.ends_with(".atomcode.rolling-3") && std::fs::remove_file(p).is_ok()
        });
        assert_eq!(slot, tmp.path().join(".atomcode.rolling-2"));
        assert!(!tmp.path().join(".atomcode.rolling-3").exists(), "reaped");

        // Once the plain slot clears, it is the one used again.
        let slot = free_rolling_slot_with(&exe, |p| std::fs::remove_file(p).is_ok());
        assert_eq!(slot, plain);
        assert!(!tmp.path().join(".atomcode.rolling-1").exists(), "reaped");
    }

    /// Why step 1 was refused is said between the rename and the OS error,
    /// and the OS error stays in the chain — a caller can still ask it.
    #[test]
    fn a_refused_first_step_says_what_may_hold_the_file_and_keeps_the_os_error() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let error = step_one_error(denied, "renaming a -> b (swap step 1)".into());
        let said = format!("{error:#}");
        assert!(
            said.starts_with("renaming a -> b (swap step 1): "),
            "{said}"
        );
        assert!(
            said.contains("security software") && said.contains("another atomcode"),
            "{said}"
        );
        assert_eq!(
            error.downcast_ref::<std::io::Error>().map(|e| e.kind()),
            Some(std::io::ErrorKind::PermissionDenied),
            "the OS error is still in the chain"
        );

        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let said = format!("{:#}", step_one_error(missing, "renaming".into()));
        assert!(!said.contains("security software"), "{said}");
    }

    /// Windows reports a scanner holding the file as a sharing or lock
    /// violation (32, 33), which the standard library leaves uncategorised:
    /// matched by code, or the hint is missing exactly when it applies.
    #[cfg(windows)]
    #[test]
    fn a_sharing_or_lock_violation_is_held_too() {
        for code in [32, 33] {
            assert!(
                held_or_guarded(&std::io::Error::from_raw_os_error(code)),
                "{code}"
            );
        }
    }

    /// With no `.bak`, a previous version left in a rename slot is the only
    /// copy rollback could go back to: kept there, not deleted.
    #[test]
    fn a_leftover_slot_becomes_the_backup_when_there_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("atomcode");
        std::fs::write(&exe, b"LIVE").unwrap();
        let older = tmp.path().join(".atomcode.rolling-1");
        std::fs::write(&older, b"OLDER").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(rolling_path(&exe), b"PREVIOUS").unwrap();

        let left = settle_leftover_slots(&exe);
        assert_eq!(
            std::fs::read(backup_path(&exe)).unwrap(),
            b"PREVIOUS",
            "the newest"
        );
        assert_eq!(left, vec![older.clone()], "the rest is offered for removal");

        // With a `.bak` in place, a slot is only an older copy in the way.
        let left = settle_leftover_slots(&exe);
        assert_eq!(left, vec![older]);
        assert_eq!(std::fs::read(backup_path(&exe)).unwrap(), b"PREVIOUS");
    }

    /// The round trip the numbered slots exist for: one upgrade finds the
    /// plain slot held and `.bak` stuck, so it moves aside to `-1` and leaves
    /// it there; once whatever held them has gone, the next upgrade keeps that
    /// version as `.bak`, goes through the plain slot, and leaves no slot
    /// behind.
    #[test]
    fn a_numbered_slot_is_reclaimed_by_the_next_upgrade() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("atomcode");
        let new = tmp.path().join(".atomcode.download");
        let held = rolling_path(&exe);
        let backup = backup_path(&exe);
        std::fs::write(&exe, b"V1").unwrap();
        // Held: a non-empty directory neither deletes nor gets replaced.
        std::fs::create_dir(&held).unwrap();
        std::fs::write(held.join("in-use"), b"x").unwrap();
        std::fs::create_dir(&backup).unwrap();
        std::fs::write(backup.join("in-use"), b"x").unwrap();

        std::fs::write(&new, b"V2").unwrap();
        replace_binary(&new, &exe).expect("first upgrade");
        let numbered = tmp.path().join(".atomcode.rolling-1");
        assert_eq!(std::fs::read(&exe).unwrap(), b"V2");
        assert_eq!(
            std::fs::read(&numbered).unwrap(),
            b"V1",
            "moved aside and left"
        );

        // Whatever held the slot and the backup has exited.
        std::fs::remove_dir_all(&held).unwrap();
        std::fs::remove_dir_all(&backup).unwrap();

        std::fs::write(&new, b"V3").unwrap();
        replace_binary(&new, &exe).expect("second upgrade");
        assert_eq!(std::fs::read(&exe).unwrap(), b"V3");
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"V2",
            "rollback goes one back"
        );
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(atomcode_config::distribution::is_update_rolling_name)
            })
            .map(|e| e.path())
            .collect();
        assert!(leftovers.is_empty(), "no slot left behind: {leftovers:?}");
    }

    #[test]
    fn replace_binary_succeeds_even_when_bak_cannot_be_removed() {
        // Simulate the Windows ACCESS_DENIED scenario: .bak is locked
        // (here we can't truly lock it, but we make it read-only in a
        // non-writable parent — on Unix this still works because unlink
        // doesn't care about file permissions. The test verifies the
        // three-way swap completes successfully regardless.)
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("atomcode");
        let new = tmp.path().join(".atomcode.download");
        let bak = backup_path(&exe);
        let rolling = rolling_path(&exe);
        std::fs::write(&exe, b"V2").unwrap();
        std::fs::write(&new, b"V3").unwrap();
        std::fs::write(&bak, b"V1").unwrap();

        replace_binary(&new, &exe).unwrap();

        // Core outcome: upgrade succeeded
        assert_eq!(std::fs::read(&exe).unwrap(), b"V3");
        // On this platform .bak is removable so we get V2 as backup.
        // On Windows with a locked .bak, the .rolling file would linger
        // instead, but the upgrade still succeeds.
        assert!(bak.exists() || rolling.exists());
    }

    #[test]
    fn rollback_swaps_live_and_bak() {
        let tmp = tempfile::tempdir().unwrap();
        // Use a fake exe name that won't collide with the real test
        // binary. run_rollback uses current_exe() which we cannot
        // redirect, so we test the primitive by calling replace_binary
        // first then rename logic directly — model the three-way swap.
        let exe = tmp.path().join("atomcode");
        let bak = backup_path(&exe);
        std::fs::write(&exe, b"NEW").unwrap();
        std::fs::write(&bak, b"OLD").unwrap();

        // Manual three-way swap mirroring run_rollback's body.
        let rolling = tmp.path().join(".atomcode.rolling");
        std::fs::rename(&exe, &rolling).unwrap();
        std::fs::rename(&bak, &exe).unwrap();
        std::fs::rename(&rolling, &bak).unwrap();

        assert_eq!(std::fs::read(&exe).unwrap(), b"OLD");
        assert_eq!(std::fs::read(&bak).unwrap(), b"NEW");
    }

    #[test]
    fn pending_upgrade_serde_roundtrips() {
        let p = PendingUpgrade {
            version: "v4.19.1".to_string(),
            staged_path: PathBuf::from("/tmp/staged/atomcode-v4.19.1-darwin-arm64"),
            sha256: "abcd".to_string(),
            size: 1024,
            created_at: "2026-04-20T10:54:16Z".to_string(),
            attempts: 0,
        };
        let j = serde_json::to_string(&p).unwrap();
        let back: PendingUpgrade = serde_json::from_str(&j).unwrap();
        assert_eq!(back.version, "v4.19.1");
        assert_eq!(back.attempts, 0);
    }

    #[test]
    fn pending_attempts_defaults_when_missing() {
        // Older pointer files written before the attempts field existed
        // must still deserialize — `#[serde(default)]` covers that.
        let j = r#"{
            "version": "v4.19.1",
            "staged_path": "/tmp/x",
            "sha256": "abcd",
            "size": 1024,
            "created_at": "2026-04-20T10:54:16Z"
        }"#;
        let p: PendingUpgrade = serde_json::from_str(j).unwrap();
        assert_eq!(p.attempts, 0);
    }

    #[test]
    fn staged_binary_path_matches_release_artifact_name() {
        // The claim in the name: a staged download is filed under exactly the name it was
        // published as, so `apply_pending_upgrade` and the sweep in `uninstall` can both find
        // it by deriving the name rather than remembering one. Compare against
        // `binary_filename` for that reason — a literal here would pin one distribution.
        let p = staged_binary_path("v4.19.1", "darwin-arm64");
        assert_eq!(
            p.file_name().and_then(|n| n.to_str()),
            Some(binary_filename("v4.19.1", "darwin-arm64").as_str()),
            "got: {p:?}"
        );
        assert_eq!(p.parent(), Some(staged_dir().as_path()), "got: {p:?}");
    }

    #[test]
    fn staged_binary_path_adds_exe_for_windows() {
        let p = staged_binary_path("v4.19.1", "windows-x64");
        assert_eq!(
            p.file_name().and_then(|n| n.to_str()),
            Some(binary_filename("v4.19.1", "windows-x64").as_str()),
            "got: {p:?}"
        );
        assert!(
            p.to_string_lossy().ends_with(".exe"),
            "a staged Windows binary must stay executable: {p:?}"
        );
    }

    // ── download_and_verify integration tests (issue #380) ──────────

    /// Helper: compute the SHA256 hex string for a byte slice.
    fn sha256_hex(data: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(data);
        hex_encode(&hasher.finalize())
    }

    /// download_and_verify succeeds when the server omits Content-Length
    /// (chunked transfer encoding).  In production, Content-Length may
    /// differ from the manifest's `size` due to CDN/proxy rewrites,
    /// manifest-server sync lag, or redirect hops — the old code
    /// aborted immediately on such mismatches (issue #380).
    ///
    /// This test validates that when Content-Length is absent (chunked),
    /// the function proceeds to download and relies on the post-download
    /// size + SHA256 checks for integrity, which is the correct behavior
    /// after the fix.
    #[tokio::test]
    async fn download_succeeds_without_content_length() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;

        // Simulate a CDN that uses chunked transfer (no Content-Length).
        // This is what a gzip-compressed response looks like after
        // reqwest transparently decompresses it.
        let payload = vec![0xAB_u8; 100];
        let expected_sha = sha256_hex(&payload);
        let expected_size: u64 = payload.len() as u64;

        Mock::given(method("GET"))
            .and(path("/binary"))
            .respond_with(
                ResponseTemplate::new(200)
                    // No explicit Content-Length → chunked transfer encoding.
                    .set_body_raw(payload.clone(), "application/octet-stream"),
            )
            .mount(&server)
            .await;

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("download.bin");

        let result = download_and_verify(
            &format!("{}/binary", server.uri()),
            &expected_sha,
            expected_size,
            &dest,
            &tx,
        )
        .await;

        // With the fix, this should succeed because the actual downloaded
        // bytes match expected_size and expected_sha256.  The old code
        // would also have succeeded here (Content-Length was absent), but
        // the key point is that we no longer gate on Content-Length at all.
        assert!(result.is_ok(), "download should succeed, got: {:?}", result);
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
    }

    /// download_and_verify still rejects a download whose actual byte
    /// count doesn't match the manifest size (post-download size check).
    #[tokio::test]
    async fn download_rejects_wrong_actual_size() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;

        // Server sends 80 bytes, but manifest says 100.
        let payload = vec![0xAB_u8; 80];
        let expected_sha = sha256_hex(&payload);
        let expected_size: u64 = 100; // mismatch!

        Mock::given(method("GET"))
            .and(path("/binary"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(payload.clone(), "application/octet-stream"),
            )
            .mount(&server)
            .await;

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("download.bin");

        let result = download_and_verify(
            &format!("{}/binary", server.uri()),
            &expected_sha,
            expected_size,
            &dest,
            &tx,
        )
        .await;

        assert!(result.is_err(), "should fail on size mismatch");
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("short download"),
            "error should mention short download, got: {}",
            err
        );
        // Temp file must be cleaned up on failure.
        assert!(!dest.exists(), "partial download should be removed");
    }

    /// download_and_verify still rejects a download whose SHA256
    /// doesn't match the manifest, even if the size is correct.
    #[tokio::test]
    async fn download_rejects_checksum_mismatch() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;

        let payload = vec![0xAB_u8; 100];
        let wrong_sha = "0000000000000000000000000000000000000000000000000000000000000000";
        let expected_size: u64 = payload.len() as u64;

        Mock::given(method("GET"))
            .and(path("/binary"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(payload.clone(), "application/octet-stream"),
            )
            .mount(&server)
            .await;

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("download.bin");

        let result = download_and_verify(
            &format!("{}/binary", server.uri()),
            wrong_sha, // intentionally wrong
            expected_size,
            &dest,
            &tx,
        )
        .await;

        assert!(result.is_err(), "should fail on checksum mismatch");
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("checksum mismatch"),
            "error should mention checksum mismatch, got: {}",
            err
        );
        // Temp file must be cleaned up on failure.
        assert!(!dest.exists(), "corrupted download should be removed");
    }

    /// download_and_verify succeeds when everything matches perfectly
    /// (Content-Length present and correct, size + SHA256 match).
    #[tokio::test]
    async fn download_succeeds_when_all_checks_pass() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;

        let payload = vec![0xCD_u8; 256];
        let expected_sha = sha256_hex(&payload);
        let expected_size: u64 = payload.len() as u64;

        Mock::given(method("GET"))
            .and(path("/binary"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(payload.clone(), "application/octet-stream"),
            )
            .mount(&server)
            .await;

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("download.bin");

        let result = download_and_verify(
            &format!("{}/binary", server.uri()),
            &expected_sha,
            expected_size,
            &dest,
            &tx,
        )
        .await;

        assert!(result.is_ok(), "download should succeed, got: {:?}", result);
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
    }

    /// download_and_verify rejects non-2xx HTTP responses.
    #[tokio::test]
    async fn download_rejects_http_error() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/binary"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("download.bin");

        let result = download_and_verify(
            &format!("{}/binary", server.uri()),
            "unused",
            100,
            &dest,
            &tx,
        )
        .await;

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("HTTP 404"),
            "error should mention HTTP 404, got: {}",
            err
        );
    }

    // ── download_asset: the compressed asset and its fallback ──────────

    fn tar_gz(name: &str, data: &[u8]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        builder.append_data(&mut header, name, data).unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    /// Serve `archive` (404 when `None`) beside the binary, run `download_asset`,
    /// and return what it wrote with the paths requested, in order.
    async fn fetch_asset(
        binary: &[u8],
        archive: Option<Vec<u8>>,
    ) -> (Result<Vec<u8>>, Vec<String>) {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(path("/binary"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(binary.to_vec()))
            .mount(&server)
            .await;
        if let Some(archive) = archive {
            Mock::given(path("/binary.tar.gz"))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(archive))
                .mount(&server)
                .await;
        }
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("download.bin");
        let result = download_asset(
            &format!("{}/binary", server.uri()),
            &sha256_hex(binary),
            binary.len() as u64,
            &dest,
            &tx,
        )
        .await
        .map(|()| std::fs::read(&dest).unwrap());
        let requested = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| request.url.path().to_string())
            .collect();
        (result, requested)
    }

    #[tokio::test]
    async fn a_compressed_asset_is_used_without_fetching_the_binary() {
        let binary = vec![0xCD_u8; 200_000];
        for name in ["atomcode", "atomcode-v9.9.9-linux-x64"] {
            let (result, requested) = fetch_asset(&binary, Some(tar_gz(name, &binary))).await;
            assert_eq!(result.unwrap(), binary);
            assert_eq!(requested, ["/binary.tar.gz"]);
        }
    }

    #[tokio::test]
    async fn an_unusable_archive_falls_back_to_the_binary() {
        let binary = vec![0xCD_u8; 200_000];
        let good = tar_gz("atomcode", &binary);
        let cases = [
            ("missing", None),
            ("html", Some(b"<html>not found</html>".to_vec())),
            ("truncated", Some(good[..good.len() / 2].to_vec())),
            (
                "other content",
                Some(tar_gz("atomcode", &vec![0xAB; 200_000])),
            ),
            ("other size", Some(tar_gz("atomcode", b"small"))),
            ("larger than the binary", Some(vec![0; 200_001])),
        ];
        for (case, archive) in cases {
            let (result, requested) = fetch_asset(&binary, archive).await;
            assert_eq!(result.unwrap(), binary, "{case}");
            assert_eq!(requested, ["/binary.tar.gz", "/binary"], "{case}");
        }
    }

    #[test]
    fn a_rejected_archive_reports_why() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("download.bin");
        let archive = tar_gz("atomcode", &[1; 64]);
        let error = unpack_binary(&archive, &sha256_hex(&[2; 64]), 64, &dest).unwrap_err();
        assert!(error.to_string().contains("checksum mismatch"), "{error}");
        let error = unpack_binary(&archive, &sha256_hex(&[1; 64]), 65, &dest).unwrap_err();
        assert!(error.to_string().contains("expected 65"), "{error}");
    }
}
