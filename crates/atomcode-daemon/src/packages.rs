//! Runtime packages: installable toolchains that are NOT shipped in the APK.
//!
//! Android forbids `execve` on files in an app's data directory (targetSdk
//! 29+), so a package can never be a plain executable. What the platform DOES
//! allow is `dlopen` on a `.so` in the data directory — measured on-device, see
//! `docs/android-port.md` §P5.7. So a package is a **shared library plus its
//! data**, and a small launcher shipped in `nativeLibraryDir` (`pluginhost`)
//! `dlopen`s it and calls its entry point.
//!
//! This module owns only the files on disk: fetch, verify, unpack, list,
//! remove. It never loads code — loading belongs to the launcher, which runs
//! in its own process so a crashing interpreter cannot take the daemon down.
//!
//! # Layout
//!
//! ```text
//! <product>/packages/<name>/
//!   package.json        # manifest (see [`Manifest`])
//!   lib/<entry>.so      # the library `pluginhost` dlopens
//!   ...                 # payload the plugin needs (stdlib, data files)
//! ```
//!
//! # Bundle format
//!
//! A package is uploaded/fetched as a `.tar.gz` whose root holds `package.json`.
//! One file to fetch and one hash to verify beats a directory walk.

use atomcode_config::i18n::{t, Msg};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use axum::extract::Path as UrlPath;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use crate::{json_error, AppState};

/// The manifest every bundle must carry at its root.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    /// Package id. Also the directory name, so it is validated as one.
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    /// Path to the shared library, relative to the package root.
    ///
    /// Empty means a **data-only** package: it carries files (C headers, examples,
    /// docs) and owns no command name, so nothing tries to run it.
    #[serde(default)]
    pub entry: String,
    /// The symbol `pluginhost` calls. Defaults to `plugin_main`.
    #[serde(default = "default_symbol")]
    pub symbol: String,
    /// Extra command names that run this package, besides its own name. Each
    /// becomes a symlink in `<product>/bin` pointing at `pluginhost`, so
    /// `cpython script.py` works like any other command.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Product-level directories this package uses **outside** its own tree —
    /// `python-packages`, `.local`, `node_modules`. Recorded at install so that
    /// after the package is removed the same directories can be reported as
    /// leftovers and reclaimed, instead of quietly occupying disk space.
    #[serde(default)]
    pub data_dirs: Vec<String>,
    /// Directory inside the package whose children are exposed to Python —
    /// a wheel's payload (`numpy/`, `numpy-1.26.dist-info/`). Each child is
    /// symlinked into `<product>/python-packages`, the directory the runtime
    /// already puts on `PYTHONPATH`, so `import numpy` works without copying
    /// 30 MB and uninstalling takes the links away again.
    #[serde(default)]
    pub python_packages: String,
    /// 产品目录里的链接：`{"zig": "lib"}` 表示把 `<product>/zig` 指向包内的 `lib/`。
    ///
    /// 数据包经常需要一个**固定路径**：zig 找 `$ZIG_LIB_DIR`、字体引擎找字库目录。
    /// 链接和 python_packages 一样登记所有者，卸载时精确移除，不留死链接。
    #[serde(default)]
    pub links: std::collections::BTreeMap<String, String>,
    /// Packages this one cannot work without, by package name.
    ///
    /// A provider and the data bundle it needs are separate packages (`clang`
    /// ships binaries, `clang-data` ships headers and `lib/`), and installing
    /// only the provider produced a command that ran and then failed at the
    /// first lookup — the panel showed "installed", which is the wrong answer.
    /// Declaring the dependency makes the installer refuse up front and names
    /// what to install first.
    ///
    /// Only ordering information: a requirement is checked against installed
    /// packages, never fetched automatically (each provider needs its own
    /// confirmation in the system installer).
    #[serde(default)]
    pub requires: Vec<String>,
    /// This package turns an audio file into text: run it with the recording's
    /// path and it prints the transcript on stdout.
    ///
    /// It exists because a phone can have no speech recogniser at all — measured
    /// on PLT140 (OPLUS/Android 16), where `query-services -a
    /// android.speech.RecognitionService` answers "No services found" while the
    /// installed keyboard dictates fine into any text field. Voice input then has
    /// to bring its own engine, and a local one keeps the audio on the device.
    #[serde(default)]
    pub transcribe: bool,
    /// Libraries loaded **globally** before the entry point, relative to the
    /// package root.
    ///
    /// The daemon does not load them, but it must know about them: they are
    /// code that ends up in the host process exactly as much as the entry
    /// library is, so their digests are recorded and checked like the entry's.
    ///
    /// CPython needs this and cannot express it any other way: its extension
    /// modules link against `libpython` and expect its symbols in the process's
    /// global scope.
    ///
    /// Not serialized when empty, so a published manifest keeps the shape it
    /// had before this field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preload: Vec<String>,
    /// The SHA-256 of every library this package loads, keyed by the library's
    /// path relative to the package root.
    ///
    /// A package is not inert data: `pluginhost` loads these libraries into the
    /// **host process**, so installing one is handing that bundle the ability to
    /// run inside the agent. The bundle's own digest is checked once, at install
    /// time; these tie the *files that will be loaded* to that check.
    ///
    /// Without them there is a window between the two: the bundle is verified,
    /// unpacked, and then a library inside the package directory can be replaced
    /// before anything loads it — and `pluginhost` would load the replacement
    /// without looking again. The loader refuses a library whose digest does not
    /// match, so a swapped file is dead code rather than a running backdoor.
    ///
    /// Both the entry library and the preloaded ones are listed: `preload` is
    /// how CPython's interpreter gets into the process's global scope, so it is
    /// code execution exactly as much as the entry is.
    ///
    /// A library with no entry here is not loaded. A data-only package (no
    /// `entry`) needs none.
    ///
    /// Not serialized when empty: the published manifest keeps the shape it had
    /// before this field existed. The digests are written into the **installed**
    /// manifest instead, where the loader reads them from.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub digests: std::collections::BTreeMap<String, String>,
}

fn default_symbol() -> String {
    "plugin_main".to_string()
}

/// A package as the API reports it — never the payload bytes.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PackageRecord {
    pub name: String,
    pub version: String,
    pub description: String,
    pub entry: String,
    pub symbol: String,
    /// Command names this package answers to (its own name plus aliases).
    pub commands: Vec<String>,
    /// The version kept beside this one for `rollback`, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    /// Size of the installed tree, so a person can see what a package costs.
    pub size_bytes: u64,
    /// Packages this one declares a dependency on.
    #[serde(default)]
    pub requires: Vec<String>,
    /// Declared requirements that are not installed.
    ///
    /// Reported separately from `requires` so the panel can say "install
    /// clang-data first" instead of merely listing names: a package can be
    /// installed and still be unusable, and those are different sentences.
    #[serde(default)]
    pub missing_requires: Vec<String>,
}

/// One event on the install progress stream.
///
/// A 47 MB bundle takes long enough that a silent button is indistinguishable
/// from a hang, so the install reports where it is. `stage` is the coarse step;
/// `received`/`total` track the bytes moved; `files` counts unpacked entries.
#[derive(Debug, Clone, Serialize)]
pub struct WireProgress {
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub received: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<PackageRecord>,
}

impl WireProgress {
    fn stage(stage: &'static str) -> Self {
        Self {
            kind: "progress",
            stage: Some(stage),
            received: None,
            total: None,
            files: None,
            message: None,
            package: None,
        }
    }

    fn transfer(stage: &'static str, received: u64, total: Option<u64>) -> Self {
        Self {
            kind: "progress",
            stage: Some(stage),
            received: Some(received),
            total,
            files: None,
            message: None,
            package: None,
        }
    }

    fn unpacked(files: u64, consumed: u64, total: u64) -> Self {
        Self {
            kind: "progress",
            stage: Some("unpack"),
            received: Some(consumed),
            total: Some(total),
            files: Some(files),
            message: None,
            package: None,
        }
    }

    fn done(package: PackageRecord) -> Self {
        Self {
            kind: "done",
            stage: None,
            received: None,
            total: None,
            files: None,
            message: None,
            package: Some(package),
        }
    }

    fn error(message: String) -> Self {
        Self {
            kind: "error",
            stage: None,
            received: None,
            total: None,
            files: None,
            message: Some(message),
            package: None,
        }
    }
}

/// Coarse install steps, so the unpack path can report without knowing about
/// the wire format.
#[derive(Debug, Clone)]
pub enum InstallStage {
    /// Files extracted so far. `consumed`/`total` are compressed bundle bytes,
    /// which is what makes the bar determinate: file counts alone only ever
    /// answer "is it still moving", and a 24 MB runtime is thousands of them.
    Unpacking {
        files: u64,
        consumed: u64,
        total: u64,
    },
    /// Writing the command links.
    Linking,
}

#[derive(Debug, Deserialize)]
pub struct InstallRequest {
    /// `http(s)://…` bundle to download.
    #[serde(default)]
    pub url: Option<String>,
    /// Local bundle path — the sideload/dev route (no network needed).
    #[serde(default)]
    pub path: Option<String>,
    /// Expected SHA-256 of the bundle (hex). Verified when present.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Accepted for wire compatibility only. A page cannot authorize plaintext.
    /// Only the operator's `[market] allow_http` (`config.toml`) counts.
    #[serde(default, rename = "allow_http")]
    _allow_http: bool,
}

/// A link entry, written after every regular file is on disk.
///
/// A link may name a target that appears later in the archive — tar does not
/// require the target to come first — and both the Windows fallback for
/// symlinks (which copies the target's bytes) and a hard link need their
/// source to exist. Writing them last removes that ordering dependency.
struct DeferredLink {
    /// The link's own path, relative to the package root.
    relative: std::path::PathBuf,
    /// What the link names: a symlink's target (relative to the link's own
    /// directory) or a hard link's source (relative to the archive root).
    link: std::path::PathBuf,
    symlink: bool,
}

/// A bundle larger than this is refused instead of filling the disk.
const MAX_BUNDLE_BYTES: u64 = 512 * 1024 * 1024;

/// The most a single entry may unpack to. A shared library is the largest thing
/// a bundle legitimately carries; anything past this is a decompression bomb.
const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;

/// The most a whole bundle may unpack to, summed over every entry.
///
/// The compressed bundle is capped at `MAX_BUNDLE_BYTES`, but that bound says
/// nothing about what it expands to — gzip turns a few megabytes into tens of
/// gigabytes, and on a phone that fills `filesDir` and takes the daemon down
/// with it. This is a ratio bound rather than a promise: four times the
/// compressed cap, which every shipped bundle (CPython, numpy, node) is under.
const MAX_UNPACKED_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The most entries a bundle may carry, counting directories and links too.
///
/// `MAX_UNPACKED_BYTES` only counts *file bodies*. Tar headers are ~512 bytes
/// each and cost nothing after gzip, so a bundle of one-byte files can stay
/// inside the byte budget while creating hundreds of millions of files — each
/// taking an inode and a filesystem block, which exhausts the disk long before
/// any byte limit is reached. A real bundle (CPython, numpy, node) is a few
/// tens of thousands of entries; this is generous by an order of magnitude.
const MAX_ENTRIES: u64 = 200_000;

/// GET /packages
pub(crate) async fn list_packages() -> impl IntoResponse {
    match scan() {
        Ok(packages) => {
            Json(serde_json::json!({ "success": true, "packages": packages })).into_response()
        }
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, error).into_response(),
    }
}

/// The digest an install request must carry.
///
/// A package is `dlopen`ed into the host process by `pluginhost`, so installing
/// one is handing that bundle the ability to run inside the agent. The catalog
/// publishes a digest for every artifact; without it there is nothing tying the
/// downloaded bytes to the entry that advertised them, and the request accepts
/// both a URL and a local path — either could be anything.
fn required_digest(req: &InstallRequest) -> Result<&str, String> {
    req.sha256
        .as_deref()
        .map(str::trim)
        .filter(|digest| !digest.is_empty())
        .ok_or_else(|| t(Msg::WebBundleNeedsSha256PackageDlopenD).into_owned())
}

/// POST /packages/install
pub(crate) async fn install_package(
    State(_state): State<AppState>,
    Json(req): Json<InstallRequest>,
) -> impl IntoResponse {
    let expected = match required_digest(&req) {
        Ok(expected) => expected,
        Err(error) => return json_error(StatusCode::BAD_REQUEST, error).into_response(),
    };
    let bytes = match read_bundle(&req).await {
        Ok(bytes) => bytes,
        Err(error) => return json_error(StatusCode::BAD_REQUEST, error).into_response(),
    };
    if let Err(error) = verify_sha256(&bytes, expected) {
        return json_error(StatusCode::BAD_REQUEST, error).into_response();
    }
    // Unpacking and moving a tree is blocking work — up to gigabytes of disk
    // I/O — and `rollback_package` already keeps it off the async runtime for
    // exactly that reason. Doing it here would hold a tokio worker for the
    // whole install.
    let installed = tokio::task::spawn_blocking(move || install_bytes(&bytes)).await;
    match installed {
        Ok(Ok(record)) => {
            Json(serde_json::json!({ "success": true, "package": record })).into_response()
        }
        Ok(Err(error)) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
        Err(error) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            t(Msg::WebInstallTaskFailed {
                error: &error.to_string(),
            })
            .into_owned(),
        )
        .into_response(),
    }
}

/// POST /packages/install/stream — the same install, with progress events.
///
/// A 47 MB bundle over a phone link takes long enough that a spinner is
/// indistinguishable from a hang; this variant reports the bytes moved and the
/// unpack count, then ends with exactly one `done` or `error`.
pub(crate) async fn install_package_stream(
    Json(req): Json<InstallRequest>,
) -> axum::response::Response {
    use futures::StreamExt;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<WireProgress>();
    tokio::spawn(install_streaming(req, tx));
    let stream = tokio_stream::wrappers::UnboundedReceiverStream::new(rx).map(|event| {
        let json = serde_json::to_string(&event).unwrap_or_default();
        Ok::<_, std::convert::Infallible>(axum::response::sse::Event::default().data(json))
    });
    axum::response::sse::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response()
}

/// Command names the optional helper APK (`com.atomcode.tools`) contributes.
///
/// Kept in step with `atomcode_android::shims::HELPER_TOOLS`. The daemon cannot
/// depend on the Android crate, so the list is repeated here — a wire contract
/// between the two, not a coincidence.
///
/// `zig` is in the list because the helper ships its binary: without it here the
/// panel would report the helper as missing `zig` even though `zig` is on the
/// device and working. `atomcode` is the CLI itself, which a person runs as
/// `atomcode daemon` on the device (see `docs/external-daemon.md`).
const HELPER_COMMANDS: &[&str] = &["make", "cc", "tcc", "atomcode"];

/// GET /packages/helper — whether the optional helper APK is installed.
///
/// Detected from `<product>/bin`: the host writes those links **only** when the
/// helper is present (`shims::link_helper_tools` removes them otherwise), so the
/// links themselves are the state. This is what lets the panel say where `make`
/// and a C compiler come from instead of leaving them unexplained.
pub(crate) async fn helper_status() -> impl IntoResponse {
    let bin = bin_dir();
    let tools: Vec<&str> = HELPER_COMMANDS
        .iter()
        .copied()
        .filter(|name| bin.join(name).exists())
        .collect();
    Json(serde_json::json!({
        "success": true,
        "installed": !tools.is_empty(),
        "tools": tools,
    }))
    .into_response()
}

/// Product-level directories a package declares it uses (manifest `data_dirs`).
///
/// They live outside `packages/<name>` on purpose: `python-packages` holds the
/// libraries a person installed, `.local` holds the interpreter's user site, and
/// both must survive a runtime update. The cost is that removing the package
/// does not remove them, so ownership has to be remembered somewhere: the
/// declaration is recorded at install time, and a directory whose owner is no
/// longer installed is *reported* rather than silently left behind (measured on
/// device: 21.9 MB still on disk after uninstalling cpython).
const DATA_DIRS_REGISTRY: &str = ".data-dirs.json";

fn registry_path() -> std::path::PathBuf {
    packages_root().join(DATA_DIRS_REGISTRY)
}

fn read_data_dirs_registry() -> std::collections::BTreeMap<String, Vec<String>> {
    let Ok(text) = std::fs::read_to_string(registry_path()) else {
        return std::collections::BTreeMap::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_data_dirs_registry(
    registry: &std::collections::BTreeMap<String, Vec<String>>,
) -> Result<(), String> {
    let path = registry_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            t(Msg::WebCannotCreate2 {
                parent: &parent.display().to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
    }
    let text = serde_json::to_string_pretty(registry).map_err(|error| {
        t(Msg::WebCannotEncodeDataDirRegistry {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    std::fs::write(&path, text).map_err(|error| {
        t(Msg::WebCannotWrite {
            path: &path.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })
}

/// Remember which directories this package owns outside its own tree.
///
/// Best effort: a registry that cannot be written must not fail the install, it
/// only makes the leftovers invisible later.
fn record_data_dirs(manifest: &Manifest) {
    if manifest.data_dirs.is_empty() {
        return;
    }
    let mut registry = read_data_dirs_registry();
    if registry.get(&manifest.name) == Some(&manifest.data_dirs) {
        return;
    }
    registry.insert(manifest.name.clone(), manifest.data_dirs.clone());
    let _ = write_data_dirs_registry(&registry);
}

/// Drop a package's data-dir registration, so a rolled-back install does not
/// leave a name behind that no package on disk answers for.
fn forget_data_dirs(name: &str) {
    let mut registry = read_data_dirs_registry();
    if registry.remove(name).is_none() {
        return;
    }
    let _ = write_data_dirs_registry(&registry);
}

fn directory_size(path: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            total += directory_size(&entry.path());
        } else {
            total += metadata.len();
        }
    }
    total
}

/// Names of the packages currently installed under `packages/`.
fn installed_names() -> std::collections::BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(packages_root()) else {
        return std::collections::BTreeSet::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| read_manifest(&entry.path()).ok())
        .map(|manifest| manifest.name)
        .collect()
}

/// The installed package that turns audio into text, by its command name.
///
/// Deterministic (alphabetical) so two transcription packages cannot make the
/// answer flap between requests. `None` means voice input has no local engine —
/// the page then offers the model fallback, or a link to the plugin page.
pub fn transcription_package() -> Option<String> {
    transcription_package_under(&packages_root())
}

/// The same scan against an explicit packages root, so it can be tested without
/// a product directory.
fn transcription_package_under(root: &std::path::Path) -> Option<String> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        // A package that declares transcription but ships no `entry` cannot be
        // loaded at all, so offering it would produce a button that always fails.
        .filter_map(|entry| read_manifest(&entry.path()).ok())
        .filter(|manifest| manifest.transcribe && !manifest.entry.is_empty())
        .map(|manifest| manifest.name)
        .collect();
    names.sort();
    names.into_iter().next()
}

/// Run the transcription package on `wav`, returning what it printed.
///
/// The contract is deliberately the smallest one that can work: the plugin gets
/// the recording's path and writes the transcript to stdout. Anything richer
/// (a protocol, a socket, a codec list) would have to be re-implemented by every
/// such package, and the point of a local engine is that it audibly either works
/// or does not.
pub fn transcribe_audio(package: &str, wav: &std::path::Path) -> Result<String, String> {
    if !is_package_name(package) {
        return Err(t(Msg::WebInvalidPackageName {
            package: &format!("{:?}", package),
        })
        .into_owned());
    }
    let command = bin_dir().join(package);
    if !command.exists() {
        return Err(t(Msg::WebNoCommandBuildPluginhostInstalled {
            package: &package.to_string(),
        })
        .into_owned());
    }
    // The package's own libraries may sit in a `.libs` directory the loader
    // path must carry (numpy's libopenblas); the child-process table is
    // applied at spawn, like every other spawner here.
    let mut run = std::process::Command::new(&command);
    atomcode_capabilities::process_env::apply_sync(&mut run);
    let output = run.arg(wav).output().map_err(|error| {
        t(Msg::WebCannotRun {
            package: &package.to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if output.status.success() {
        return if text.is_empty() {
            Err(t(Msg::WebPrintedNoTranscript).into_owned())
        } else {
            Ok(text)
        };
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(if stderr.is_empty() {
        t(Msg::WebExited {
            status: &output.status.to_string(),
        })
        .into_owned()
    } else {
        stderr
    })
}

/// A declared data directory whose owning package is gone.
struct Leftover {
    /// The package that created it — the thing a person needs to understand it.
    package: String,
    name: String,
    path: std::path::PathBuf,
    bytes: u64,
}

/// Declared data directories that no installed package owns any more.
///
/// While the owner is installed the same directories are live, so they are not
/// leftovers and cost nothing to report.
fn runtime_leftovers() -> Vec<Leftover> {
    let installed = installed_names();
    let product = packages_root()
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let mut found = Vec::new();
    for (package, directories) in read_data_dirs_registry() {
        if installed.contains(&package) {
            continue;
        }
        for name in directories {
            let path = product.join(&name);
            if !path.is_dir() {
                continue;
            }
            let bytes = directory_size(&path);
            found.push(Leftover {
                package: package.clone(),
                name,
                path,
                bytes,
            });
        }
    }
    found
}

/// GET /packages/leftovers — runtime data still on disk after removal.
pub(crate) async fn list_leftovers() -> impl IntoResponse {
    let leftovers = runtime_leftovers();
    let total: u64 = leftovers.iter().map(|leftover| leftover.bytes).sum();
    let entries: Vec<_> = leftovers
        .into_iter()
        .map(|leftover| {
            serde_json::json!({
                "package": leftover.package,
                "name": leftover.name,
                "path": leftover.path.display().to_string(),
                "bytes": leftover.bytes,
            })
        })
        .collect();
    Json(serde_json::json!({
        "success": true,
        "leftovers": entries,
        "total_bytes": total,
    }))
    .into_response()
}

/// DELETE /packages/leftovers — reclaim the space an uninstalled runtime left.
pub(crate) async fn clean_leftovers() -> impl IntoResponse {
    // The same lock as install and remove: this deletes directories under the
    // product directory, and an install running at the same time may be
    // creating a link with one of those names — the link would then point at
    // nothing.
    let _serialized = install_guard();
    let leftovers = runtime_leftovers();
    if leftovers.is_empty() {
        return Json(serde_json::json!({ "success": true, "freed_bytes": 0 })).into_response();
    }
    let freed: u64 = leftovers.iter().map(|leftover| leftover.bytes).sum();
    let mut cleaned = std::collections::BTreeSet::new();
    for leftover in leftovers {
        if let Err(error) = std::fs::remove_dir_all(&leftover.path) {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                t(Msg::WebCannotRemove {
                    name: &leftover.name.to_string(),
                    error: &error.to_string(),
                })
                .into_owned(),
            )
            .into_response();
        }
        cleaned.insert(leftover.package);
    }
    // Forget the owners we just cleaned, so the report does not keep naming a
    // directory that is gone.
    let mut registry = read_data_dirs_registry();
    for package in cleaned {
        registry.remove(&package);
    }
    let _ = write_data_dirs_registry(&registry);
    Json(serde_json::json!({ "success": true, "freed_bytes": freed })).into_response()
}

/// GET /packages/health — probe every installed package the way a real run
/// would, so the panel can show "broken, and why" without the person having to
/// run it in a shell to find out.
pub(crate) async fn packages_health() -> impl IntoResponse {
    let packages = match scan() {
        Ok(packages) => packages,
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, error).into_response(),
    };
    let mut report = Vec::with_capacity(packages.len());
    for record in packages {
        // Nothing to run means nothing to probe; "ok" because there is no
        // failure mode to report.
        if record.entry.is_empty() {
            report.push(HealthEntry {
                name: record.name,
                ok: true,
                detail: t(Msg::WebDataPackage).into_owned(),
            });
            continue;
        }
        let name = record.name.clone();
        // Loading a shared object can take a moment (CPython is 25 MB) and a
        // pathological one could hang, so probe off the runtime and cap the wait.
        let probed = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            tokio::task::spawn_blocking(move || probe_package(&name)),
        )
        .await;
        let (ok, detail) = match probed {
            Ok(Ok(Ok(detail))) => (true, detail),
            Ok(Ok(Err(detail))) => (false, detail),
            Ok(Err(error)) => (
                false,
                t(Msg::WebProbeTaskFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            ),
            Err(_) => (false, t(Msg::WebProbeTimedOut).into_owned()),
        };
        report.push(HealthEntry {
            name: record.name,
            ok,
            detail,
        });
    }
    Json(serde_json::json!({ "success": true, "packages": report })).into_response()
}

#[derive(Debug, Serialize)]
struct HealthEntry {
    name: String,
    ok: bool,
    /// What the launcher said: the version when healthy, the loader's complaint
    /// when not.
    detail: String,
}

/// Run `pluginhost --check <name>` and turn its answer into a report.
///
/// Going through the launcher rather than loading the library in-process is
/// deliberate: the question is "would a real run work", and the launcher is
/// what a real run is. It also keeps a broken plugin from taking the daemon
/// down while we are merely inspecting it.
fn probe_package(name: &str) -> Result<String, String> {
    let launcher = bin_dir().join("pluginhost");
    if !launcher.exists() {
        return Err(t(Msg::WebPluginhostNotInstalledBuild).into_owned());
    }
    // Same loader-path table as a real run: the probe must measure what the
    // package will actually load.
    let mut probe = std::process::Command::new(&launcher);
    atomcode_capabilities::process_env::apply_sync(&mut probe);
    let output = probe.arg("--check").arg(name).output().map_err(|error| {
        t(Msg::WebCannotRunPluginhost {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if output.status.success() {
        // `ok <name> <version> <entry>` — the version is the interesting part.
        Ok(stdout
            .split_whitespace()
            .nth(2)
            .map(str::to_string)
            .unwrap_or(stdout))
    } else if stderr.is_empty() {
        Err(t(Msg::WebPluginhostExited {
            status: &output.status.to_string(),
        })
        .into_owned())
    } else {
        Err(stderr)
    }
}

/// Swap the installed version with the one kept beside it.
///
/// An upgrade can be fine to install and wrong to run — a missing library, a
/// regression in the interpreter itself. The previous generation is kept for
/// exactly this, so the fix does not require finding the old bundle again.
///
/// The swap itself keeps the *current* version as the new previous, so a
/// rollback is itself undoable by rolling back again.
pub fn rollback(name: &str) -> Result<PackageRecord, String> {
    if !is_package_name(name) {
        return Err(t(Msg::WebInvalidPackageName2 {
            name: &format!("{:?}", name),
        })
        .into_owned());
    }
    // Same lock as install and remove: a rollback moves `current` and `previous`
    // through a third name, which an install running at the same time would see
    // as half-swapped trees.
    let _serialized = install_guard();
    let root = packages_root();
    let current = root.join(name);
    let previous = root.join(format!(".previous-{name}"));
    if !current.is_dir() {
        return Err(t(Msg::WebNotInstalled {
            name: &name.to_string(),
        })
        .into_owned());
    }
    if !previous.is_dir() {
        return Err(t(Msg::WebNoPreviousVersionRollBack {
            name: &name.to_string(),
        })
        .into_owned());
    }
    let current_manifest = read_manifest(&current)?;
    let previous_manifest = read_manifest(&previous)?;

    // Swap through a third name so a failure at any step can be undone.
    let swap = root.join(format!(".swapping-{}", uuid::Uuid::new_v4()));
    std::fs::rename(&current, &swap).map_err(|error| {
        t(Msg::WebCannotMoveAside {
            current: &current.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    if let Err(error) = std::fs::rename(&previous, &current) {
        let _ = std::fs::rename(&swap, &current);
        return Err(t(Msg::WebCannotRestorePreviousVersion {
            error: &error.to_string(),
        })
        .into_owned());
    }
    if let Err(error) = std::fs::rename(&swap, &previous) {
        // Undo the first half: nothing has moved as far as the caller can tell.
        let _ = std::fs::rename(&current, &previous);
        let _ = std::fs::rename(&swap, &current);
        return Err(t(Msg::WebCannotKeepCurrentVersion {
            error: &error.to_string(),
        })
        .into_owned());
    }

    // Versions may claim different command names, so drop the outgoing set
    // before writing the incoming one.
    remove_alias_links(&current_manifest);
    if let Err(error) = install_alias_links(&previous_manifest) {
        // The disks are already swapped; put them back so the package keeps the
        // command names it had before this call.
        let _ = std::fs::rename(&current, &swap);
        let _ = std::fs::rename(&previous, &current);
        let _ = std::fs::rename(&swap, &previous);
        let _ = install_alias_links(&current_manifest);
        return Err(error);
    }

    record_for(&current, &previous_manifest)
}

/// POST /packages/:name/rollback
pub(crate) async fn rollback_package(UrlPath(name): UrlPath<String>) -> impl IntoResponse {
    // Swapping directories and rewriting links is quick but blocking; keep it
    // off the async runtime.
    match tokio::task::spawn_blocking(move || rollback(&name)).await {
        Ok(Ok(record)) => {
            Json(serde_json::json!({ "success": true, "package": record })).into_response()
        }
        Ok(Err(error)) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
        Err(error) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            t(Msg::WebRollbackTaskFailed {
                error: &error.to_string(),
            })
            .into_owned(),
        )
        .into_response(),
    }
}

/// DELETE /packages/:name
pub(crate) async fn remove_package(UrlPath(name): UrlPath<String>) -> impl IntoResponse {
    // Removing a package tree is blocking disk I/O — a tree can hold hundreds
    // of thousands of files — so it stays off the async runtime, like the
    // install above and the rollback below.
    let removed = tokio::task::spawn_blocking(move || remove(&name)).await;
    match removed {
        Ok(Ok(removed)) => {
            Json(serde_json::json!({ "success": true, "removed": removed })).into_response()
        }
        Ok(Err(error)) => json_error(StatusCode::BAD_REQUEST, error).into_response(),
        Err(error) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            t(Msg::WebRemoveTaskFailed {
                error: &error.to_string(),
            })
            .into_owned(),
        )
        .into_response(),
    }
}

/// Where installed packages live: `<product>/packages`.
pub fn packages_root() -> PathBuf {
    atomcode_coding::config::product_dirs_from_env()
        .user()
        .join("packages")
}

/// Read a local bundle for installation, refusing anything that is not a
/// regular file this daemon can actually read.
///
/// The request names the path, and installing a bundle means `dlopen`ing it
/// into the agent process later. Two shapes have no business here: a symlink
/// (the file that gets verified is then not the file that gets installed, and
/// the digest was computed over whatever the link resolved to at check time) and
/// a special file (`/dev/urandom`, a FIFO — a read that never ends or never
/// means anything). Where the bytes came from is the person's business; that
/// they *are* bytes on disk is this function's.
fn read_bundle_file(path: &str) -> Result<Vec<u8>, String> {
    let (target, _len) = checked_bundle_file(path)?;
    // The size check above is a point-in-time answer: the same inode can grow
    // before or during the read. Bound the read itself — the streaming local
    // path does exactly this — instead of trusting the check.
    let mut file = std::fs::File::open(&target).map_err(|error| {
        t(Msg::WebCannotReadBundle {
            path: &path.to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(&mut file, MAX_BUNDLE_BYTES + 1),
        &mut bytes,
    )
    .map_err(|error| {
        t(Msg::WebCannotReadBundle {
            path: &path.to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    if bytes.len() as u64 > MAX_BUNDLE_BYTES {
        return Err(t(Msg::WebBundleOverSizeLimit).into_owned());
    }
    Ok(bytes)
}

/// The checks both local readers share: it exists, it is a regular file, it is
/// not a link, and it fits the byte budget.
fn checked_bundle_file(path: &str) -> Result<(std::path::PathBuf, u64), String> {
    let target = std::path::Path::new(path);
    let metadata = std::fs::symlink_metadata(target).map_err(|error| {
        t(Msg::WebCannotReadBundle {
            path: &path.to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    if metadata.file_type().is_symlink() {
        return Err(t(Msg::WebBundlePathLinkNameFilePoints {
            path: &path.to_string(),
        })
        .into_owned());
    }
    if !metadata.is_file() {
        return Err(t(Msg::WebBundlePathNotRegularFile {
            path: &path.to_string(),
        })
        .into_owned());
    }
    if metadata.len() > MAX_BUNDLE_BYTES {
        return Err(t(Msg::WebBundleBytesOverByteLimit {
            size: &metadata.len().to_string(),
            max_bundle_bytes: &MAX_BUNDLE_BYTES.to_string(),
        })
        .into_owned());
    }
    Ok((target.to_path_buf(), metadata.len()))
}

/// The transport a bundle may come over.
///
/// `https` unless the operator explicitly enables plaintext in `config.toml`.
/// A bundle and its digest travel over the same channel. Anyone who can
/// rewrite both can change the native code installed inside the agent.
fn checked_bundle_url(url: &str, allow_http: bool) -> Result<(), String> {
    if url.starts_with("https://") {
        return Ok(());
    }
    if url.starts_with("http://") {
        if allow_http {
            return Ok(());
        }
        return Err(t(Msg::WebBundleUrlHttpsDigestTravelsPlaintext {
            url: &url.to_string(),
        })
        .into_owned());
    }
    Err(t(Msg::WebBundleUrlHttps {
        url: &url.to_string(),
    })
    .into_owned())
}

/// Whether this install may use a plaintext `http` transport.
///
/// The request is part of the signature on purpose: the wire field `allow_http`
/// must **not** be consulted. The caller is a page, and a page that could
/// authorize its own plaintext remote would make the required digest pointless
/// (the digest and the bytes share the channel). Only the operator's
/// `[market] allow_http` counts.
fn plaintext_for_install(_req: &InstallRequest, operator_allows: bool) -> bool {
    operator_allows
}

async fn read_bundle(req: &InstallRequest) -> Result<Vec<u8>, String> {
    if let Some(path) = req.path.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        return read_bundle_file(path);
    }
    let Some(url) = req.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
        return Err(t(Msg::WebEitherUrlPathRequired).into_owned());
    };
    // Only the operator's decision counts: `[market] allow_http` in config.toml.
    let plaintext = plaintext_for_install(req, crate::market::plaintext_installs_allowed());
    checked_bundle_url(url, plaintext)?;
    if url.starts_with("http://") {
        tracing::warn!(
            url = %url,
            "installing a bundle over plaintext http (operator enabled [market] allow_http)"
        );
    }
    let response = crate::market::download(url).await.map_err(|error| {
        t(Msg::WebDownloadFailed {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    if !response.status().is_success() {
        return Err(t(Msg::WebDownloadFailedHttp {
            status: &response.status().to_string(),
        })
        .into_owned());
    }
    if let Some(length) = response.content_length() {
        if length > MAX_BUNDLE_BYTES {
            return Err(t(Msg::WebBundleBytesOverByteLimit2 {
                length: &length.to_string(),
                max_bundle_bytes: &MAX_BUNDLE_BYTES.to_string(),
            })
            .into_owned());
        }
    }
    // Bounded while in flight, not only at the declared length: a chunked
    // response carries no `content-length`, and `response.bytes()` would buffer
    // whatever the server keeps sending. The streaming paths enforce the same
    // bound chunk by chunk; this is that bound without the progress channel.
    use futures::StreamExt;
    let mut bytes: Vec<u8> = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            t(Msg::WebDownloadFailed {
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        bytes.extend_from_slice(&chunk);
        if bytes.len() as u64 > MAX_BUNDLE_BYTES {
            return Err(t(Msg::WebBundleOverSizeLimit).into_owned());
        }
    }
    Ok(bytes)
}

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let expected = expected.trim().to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual = format!("{:x}", hasher.finalize());
    if actual == expected {
        Ok(())
    } else {
        Err(t(Msg::WebSha256MismatchExpectedGot {
            expected: &expected.to_string(),
            actual: &actual.to_string(),
        })
        .into_owned())
    }
}

/// Installs are serialized.
///
/// The staging tree is private (a UUID), but `destination` and
/// `.previous-<name>` are **shared per package name**. Two concurrent installs
/// of the same package would then move and delete each other's trees: the
/// second one's `remove_dir_all(previous)` + rename displaces the first one's
/// fresh install, and whichever finishes last restores over the other. A lock
/// is the simple correct answer — installs are rare and run on a blocking
/// thread, so holding it costs nothing that matters.
static INSTALL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Hold it for the whole install. A panic while holding it must not make every
/// later install fail: the lock orders the work, it does not guard an invariant
/// that a panic could leave broken, so poison is ignored.
fn install_guard() -> std::sync::MutexGuard<'static, ()> {
    INSTALL_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Install a bundle that is already in memory. Split out so tests can drive the
/// whole unpack/validate/move path without a network.
pub fn install_bytes(bundle: &[u8]) -> Result<PackageRecord, String> {
    install_bytes_with(bundle, &mut |_| true)
}

/// [`install_bytes`], reporting coarse progress for the streaming endpoint.
///
/// The callback returns `false` to abort — the streaming client closing its
/// connection is a cancel, and the work must stop there rather than finish an
/// install nobody is waiting for. An aborted install leaves no staging
/// directory behind: the error path below removes it.
pub fn install_bytes_with(
    bundle: &[u8],
    on_stage: &mut dyn FnMut(InstallStage) -> bool,
) -> Result<PackageRecord, String> {
    // One install at a time: the destination and `.previous-<name>` directories
    // are shared per package name, so two concurrent installs would displace
    // each other's trees. Held for the whole call — this is sync code on a
    // blocking thread, so no lock is held across an await.
    let _serialized = install_guard();
    let root = packages_root();
    std::fs::create_dir_all(&root).map_err(|error| {
        t(Msg::WebCannotCreate3 {
            root: &root.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;

    // Unpack into a staging directory first: a bundle that fails validation
    // must leave no half-installed package behind.
    let staging = root.join(format!(".staging-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&staging).map_err(|error| {
        t(Msg::WebCannotCreateStagingDir {
            error: &error.to_string(),
        })
        .into_owned()
    })?;

    let unpacked = unpack_tar_gz(bundle, &staging, on_stage).and_then(|()| {
        let mut manifest = read_manifest(&staging)?;
        validate_manifest(&manifest)?;
        // A data-only package declares no entry, so there is no file to check.
        if !manifest.entry.is_empty() {
            validate_entry(&staging, &manifest.entry)?;
        }
        // The bundle's digest was verified before it was unpacked; this ties each
        // library the package will load to the digest the publisher declared for
        // it, and works out the ones the publisher did not declare. The result
        // is written into the installed manifest, so the loader can check the
        // same thing again later.
        resolve_library_digests(&staging, &mut manifest)?;
        // Check the command names before anything is moved into place: a
        // package whose alias is already taken must not install at all.
        check_aliases(&manifest)?;
        // Same reason, different failure: a provider installed without the data
        // bundle it needs lands as "installed" and then fails at the first
        // lookup. Refusing here names what to install first.
        let missing = missing_requirements(&manifest);
        if !missing.is_empty() {
            return Err(t(Msg::WebRequiresInstallBeforePackage {
                name: &manifest.name.to_string(),
                missing: &missing.join(", ").to_string(),
                which: &(if missing.len() == 1 { "it" } else { "them" }).to_string(),
            })
            .into_owned());
        }
        Ok(manifest)
    });

    let manifest = match unpacked {
        Ok(manifest) => manifest,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error);
        }
    };

    let destination = root.join(&manifest.name);
    // The manifest on disk carries the digests worked out above, so the loader
    // reads them from the installed package rather than trusting the directory.
    // It is written before the rename, so the tree that lands at `destination`
    // already has it.
    if let Err(error) = write_manifest(&staging, &manifest) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    // Replace-in-place, but keep ONE generation: see `rollback`. An upgrade
    // that turns out to be broken must be undoable without finding the old
    // bundle again.
    let previous = root.join(format!(".previous-{}", manifest.name));
    let had_previous = destination.exists();
    let outgoing = if had_previous {
        read_manifest(&destination).ok()
    } else {
        None
    };
    if had_previous {
        // One step deep is the contract, so an older previous is dropped now.
        let _ = std::fs::remove_dir_all(&previous);
        if let Err(error) = std::fs::rename(&destination, &previous) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(t(Msg::WebCannotReplace {
                destination: &destination.display().to_string(),
                error: &error.to_string(),
            })
            .into_owned());
        }
    }
    if let Err(error) = std::fs::rename(&staging, &destination) {
        // Put the old one back so a failed upgrade is not a failed uninstall.
        if had_previous {
            let _ = std::fs::rename(&previous, &destination);
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(t(Msg::WebCannotInstall {
            destination: &destination.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned());
    }

    // Now make it callable. If the links cannot be written the package is
    // useless, so drop it rather than leave an installed thing nobody can run.
    on_stage(InstallStage::Linking);
    // A new version may have dropped a command name. Its link still points at
    // `pluginhost` but the package no longer claims it, which would make the
    // command fail with "no package provides …" — take it away.
    if let Some(outgoing) = &outgoing {
        let claimed = command_names(&manifest);
        for name in command_names(outgoing) {
            if !claimed.contains(&name) {
                remove_alias_link(&name, &manifest.name);
            }
        }
    }
    if let Err(error) = install_alias_links(&manifest) {
        restore_previous(&manifest, &destination, &previous, outgoing.as_ref());
        return Err(error);
    }
    if let Err(error) = install_python_links(&manifest, &destination) {
        restore_previous(&manifest, &destination, &previous, outgoing.as_ref());
        return Err(error);
    }
    if let Err(error) = install_data_links(&manifest, &destination) {
        remove_python_links(&manifest);
        restore_previous(&manifest, &destination, &previous, outgoing.as_ref());
        return Err(error);
    }
    // Remember what this package claims outside its own tree *before* the
    // install is reported done, so an uninstall later can still name it.
    record_data_dirs(&manifest);
    // Packages that ship native libraries (numpy) must be importable straight
    // after install, without restarting the app.
    refresh_native_library_path();
    record_for(&destination, &manifest)
}

/// Put the previous version back after a failed upgrade.
///
/// An upgrade moves the old tree to `.previous-<name>` before unpacking the new
/// one. If linking the new version then fails, dropping it and returning is
/// **a silent uninstall**: the old tree is left in `.previous-*`, nothing is at the
/// install path, and `rollback` has no destination to work on — so the person
/// loses a package that worked a minute ago.
///
/// Restoring has to cover the links too, because the upgrade already removed the
/// alias links the new version no longer claims. Everything here is best effort:
/// the caller is on an error path and the error being returned is the important
/// half.
fn restore_previous(
    installed: &Manifest,
    destination: &std::path::Path,
    previous: &std::path::Path,
    outgoing: Option<&Manifest>,
) {
    let name = installed.name.as_str();
    // Whatever the failed install got as far as writing has to go first:
    // `install_alias_links` may have created some of its links before the one
    // that failed, and `install_python_links`/`install_data_links` leave
    // registry entries behind. Without this a fresh install (no previous)
    // leaves shims pointing at `pluginhost` for a package that is not there,
    // and the command later fails with "no package provides …".
    //
    // Removing only what *this* manifest claims, so nothing another package
    // holds is touched.
    remove_alias_links(installed);
    remove_python_links(installed);
    remove_data_links(installed);
    forget_data_dirs(&installed.name);
    // The new tree is unusable by construction; clear it so the rename has a free
    // target even if the failure left a partial tree behind.
    let _ = std::fs::remove_dir_all(destination);
    if previous.exists() && std::fs::rename(previous, destination).is_err() {
        // The tree could not be put back (a permission or space problem, which is
        // usually why the install failed at all). Say so loudly: the package is now
        // `destination`-less and a person needs to reinstall it deliberately.
        tracing::warn!(
            package = name,
            previous = %previous.display(),
            "cannot restore the previous version after a failed upgrade"
        );
        return;
    }
    if let Some(outgoing) = outgoing {
        // Re-create what this version provided: the upgrade removed the links its
        // successor no longer claims, and the restored tree needs them back.
        let _ = install_alias_links(outgoing);
        let _ = install_python_links(outgoing, destination);
        let _ = install_data_links(outgoing, destination);
        record_data_dirs(outgoing);
        refresh_native_library_path();
    }
}

/// Where a payload's children get linked: the directory the CPython runtime
/// already puts on `PYTHONPATH` (`<product>/python-packages`).
fn python_packages_dir() -> std::path::PathBuf {
    packages_root()
        .parent()
        .map(|product| product.join("python-packages"))
        .unwrap_or_else(|| std::path::PathBuf::from("python-packages"))
}

/// Link name → owning package, so an uninstall removes exactly its own links.
const PYTHON_LINKS_REGISTRY: &str = ".python-links.json";

fn python_links_path() -> std::path::PathBuf {
    packages_root().join(PYTHON_LINKS_REGISTRY)
}

fn read_python_links() -> std::collections::BTreeMap<String, String> {
    let Ok(text) = std::fs::read_to_string(python_links_path()) else {
        return std::collections::BTreeMap::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_python_links(registry: &std::collections::BTreeMap<String, String>) -> Result<(), String> {
    let path = python_links_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            t(Msg::WebCannotCreate2 {
                parent: &parent.display().to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
    }
    let text = serde_json::to_string_pretty(registry).map_err(|error| {
        t(Msg::WebCannotEncodePythonLinkRegistry {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    std::fs::write(&path, text).map_err(|error| {
        t(Msg::WebCannotWrite {
            path: &path.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })
}

/// Expose a wheel payload to Python without duplicating it.
///
/// Copying a 30 MB numpy tree would double the disk cost and, worse, leave a
/// full copy behind after removal — exactly the dead-file problem the leftovers
/// report exists to avoid. Symlinks keep one copy and make the uninstall exact,
/// because each link is recorded with its owner.
fn install_python_links(manifest: &Manifest, package_dir: &Path) -> Result<(), String> {
    if manifest.python_packages.is_empty() {
        return Ok(());
    }
    let source = package_dir.join(&manifest.python_packages);
    if !source.is_dir() {
        return Err(t(Msg::WebPythonPackagesDirectoryMissingBundle {
            python_packages: &manifest.python_packages.to_string(),
        })
        .into_owned());
    }
    let target_root = python_packages_dir();
    std::fs::create_dir_all(&target_root).map_err(|error| {
        t(Msg::WebCannotCreate4 {
            target_root: &target_root.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let mut registry = read_python_links();
    let mut created: Vec<String> = Vec::new();

    let drop_created = |created: &[String], root: &Path| {
        for name in created {
            let _ = std::fs::remove_file(root.join(name));
        }
    };

    let entries = std::fs::read_dir(&source).map_err(|error| {
        t(Msg::WebCannotRead4 {
            source: &source.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.is_empty() {
            continue;
        }
        if let Some(owner) = registry.get(&name) {
            if owner != &manifest.name {
                drop_created(&created, &target_root);
                return Err(t(Msg::WebAlreadyProvidedPackage {
                    name: &name.to_string(),
                    owner: &owner.to_string(),
                })
                .into_owned());
            }
        }
        let link = target_root.join(&name);
        // A real file or directory that no package claims: refuse rather than
        // overwrite something the person put there.
        if registry.get(&name).is_none() && link.symlink_metadata().is_ok() {
            drop_created(&created, &target_root);
            return Err(t(Msg::WebAlreadyExistsPythonPackages {
                name: &name.to_string(),
            })
            .into_owned());
        }
        let _ = std::fs::remove_file(&link);
        if let Err(error) = write_symlink(&entry.path(), &link) {
            drop_created(&created, &target_root);
            return Err(t(Msg::WebCannotLink {
                name: &name.to_string(),
                error: &error.to_string(),
            })
            .into_owned());
        }
        registry.insert(name.clone(), manifest.name.clone());
        created.push(name);
    }
    write_python_links(&registry)
}

/// Directories inside installed packages that hold native libraries.
///
/// numpy's extension modules link against `libopenblas.so` / `libc++_shared.so`,
/// which the wheel carries under `lib/python/.libs` — next to nothing the loader
/// searches by default, so `import numpy` failed with "library libopenblas.so
/// not found" even though the file was installed and the package was listed as
/// present. The CPython shim cannot fix this alone: the libraries belong to a
/// *different* package (numpy, not cpython), and nobody numbers them in the
/// shim's preload list.
///
/// The loader does honour `LD_LIBRARY_PATH` for app-private paths (measured on
/// device), so the directories are collected there whenever packages change and
/// once at start-up.
pub fn refresh_native_library_path() {
    let mut dirs: Vec<String> = Vec::new();
    // The installer keeps `<product>/python-packages/.libs` pointing at the
    // package that provides it; a plain `.libs` next to the interpreter's
    // packages covers the single-provider case without a scan.
    let shared = python_packages_dir().join(".libs");
    if shared.is_dir() {
        dirs.push(shared.display().to_string());
    }
    if let Ok(entries) = std::fs::read_dir(packages_root()) {
        for entry in entries.flatten() {
            let libs = entry.path().join("lib").join("python").join(".libs");
            if libs.is_dir() {
                dirs.push(libs.display().to_string());
            }
        }
    }
    if dirs.is_empty() {
        return;
    }
    // Keep whatever the host already set (the Android shim exports nothing here
    // today, but a packaged toolchain may).
    //
    // The host's value is captured **once**, before this function ever writes:
    // reading it back on every call would append the previous result — which
    // already contains this function's own directories — and the variable
    // would double on every install and uninstall.
    if let Some(host) = host_library_path() {
        for entry in host.split(':').filter(|entry| !entry.is_empty()) {
            dirs.push(entry.to_string());
        }
    }
    // Deduplicate across the whole list, not just neighbours: `Vec::dedup` only
    // removes *consecutive* repeats, so a directory that appears twice with
    // something in between would survive.
    let mut seen = std::collections::BTreeSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    // Registered in the child-process table instead of `std::env::set_var`:
    // the daemon is a thread pool, and writing the process environment races
    // every `Command::spawn` that reads it — the reason `process_env` exists
    // (`install_data_links` registers `ZIG_LIB_DIR` the same way). Every
    // spawner that needs the loader path applies the table at spawn time.
    atomcode_capabilities::process_env::set("LD_LIBRARY_PATH", dirs.join(":"));
}

/// The host's own `LD_LIBRARY_PATH`, captured before any package refresh wrote
/// to it.
///
/// The Android shim sets this variable at start-up, before the daemon has a
/// route to serve — that is the host's contribution and it must survive every
/// refresh unchanged. Capturing it once is what keeps the variable from
/// growing: the second call would otherwise read back the first call's result
/// and append it.
fn host_library_path() -> Option<String> {
    static HOST: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        std::env::var("LD_LIBRARY_PATH")
            .ok()
            .filter(|value| !value.is_empty())
    })
    .clone()
}

/// Remove the links this package created, and forget them.
fn remove_python_links(manifest: &Manifest) {
    let mut registry = read_python_links();
    let mine: Vec<String> = registry
        .iter()
        .filter(|(_, owner)| *owner == &manifest.name)
        .map(|(name, _)| name.clone())
        .collect();
    if mine.is_empty() {
        return;
    }
    let root = python_packages_dir();
    for name in &mine {
        let _ = std::fs::remove_file(root.join(name));
    }
    for name in mine {
        registry.remove(&name);
    }
    let _ = write_python_links(&registry);
}

/// Emit at most once per this many bytes: the UI shows a percentage, so more
/// frequent events would only cost bandwidth on a fast link.
const PROGRESS_STEP: u64 = 4 * 1024 * 1024;
/// How much of the compressed bundle to consume between unpack reports.
const UNPACK_STEP: u64 = 4 * 1024 * 1024;

/// 产品目录链接的登记表：链接名 → 拥有它的包。卸载时只删自己的。
const DATA_LINKS_REGISTRY: &str = ".data-links.json";

fn data_links_path() -> std::path::PathBuf {
    packages_root().join(DATA_LINKS_REGISTRY)
}

fn read_data_links() -> std::collections::BTreeMap<String, String> {
    let Ok(text) = std::fs::read_to_string(data_links_path()) else {
        return std::collections::BTreeMap::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_data_links(registry: &std::collections::BTreeMap<String, String>) -> Result<(), String> {
    let path = data_links_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            t(Msg::WebCannotCreate2 {
                parent: &parent.display().to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
    }
    let text = serde_json::to_string_pretty(registry).map_err(|error| {
        t(Msg::WebCannotEncodeDataLinkRegistry {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    std::fs::write(&path, text).map_err(|error| {
        t(Msg::WebCannotWrite {
            path: &path.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })
}

/// 建立清单里声明的那几条产品目录链接（`{"zig": "lib"}` → `<product>/zig`）。
///
/// 数据包要的是**固定路径**：zig 只认 `$ZIG_LIB_DIR`，字体引擎只认自己的目录名。链接
/// 和 python_packages 同一套所有权登记，卸载时精确摘除。
fn install_data_links(manifest: &Manifest, package_dir: &Path) -> Result<(), String> {
    if manifest.links.is_empty() {
        return Ok(());
    }
    let product = packages_root()
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| t(Msg::WebPackagesRootNoParent).into_owned())?;
    let mut registry = read_data_links();
    let mut created: Vec<String> = Vec::new();

    for (name, relative) in &manifest.links {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name == ".." {
            return Err(t(Msg::WebInvalidLinkName {
                name: &format!("{:?}", name),
            })
            .into_owned());
        }
        let source = package_dir.join(relative);
        if !source.is_dir() {
            return Err(t(Msg::WebLinkTargetMissingBundle {
                relative: &relative.to_string(),
                name: &name.to_string(),
            })
            .into_owned());
        }
        if let Some(owner) = registry.get(name) {
            if owner != &manifest.name {
                return Err(t(Msg::WebAlreadyLinkedPackage {
                    name: &name.to_string(),
                    owner: &owner.to_string(),
                })
                .into_owned());
            }
        }
        let link = product.join(name);
        // 真实文件/目录（不是链接）说明有人真放了东西在那儿：拒绝，别覆盖。
        if registry.get(name).is_none() && link.symlink_metadata().is_ok() {
            return Err(t(Msg::WebAlreadyExistsProductDirectory {
                name: &name.to_string(),
            })
            .into_owned());
        }
        let _ = std::fs::remove_file(&link);
        write_symlink(&source, &link).map_err(|error| {
            t(Msg::WebCannotLink {
                name: &name.to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        registry.insert(name.clone(), manifest.name.clone());
        created.push(name.clone());
    }
    write_data_links(&registry)?;

    // zig 只认环境变量；装完立即生效。登记在 capabilities 的子进程环境表里，
    // 而不是 `std::env::set_var`——daemon 是多线程的，改进程环境会与正在
    // `Command::spawn` 的线程竞争；那个表在每次 spawn 时被套用。
    if manifest.links.contains_key("zig") {
        let lib = linked_library_dir(&product, "zig");
        if lib.is_dir() {
            atomcode_capabilities::process_env::set("ZIG_LIB_DIR", &lib);
        }
    }
    let _ = created;
    Ok(())
}

/// The directory a `links` entry exposes to a tool that reads its library
/// through a fixed path (zig through `$ZIG_LIB_DIR`).
///
/// A data package declares `{"zig": "lib"}`: `<product>/zig` becomes a link to
/// the package's own `lib/`, and that link **is** the library directory — zig
/// looks for `std/` *under* it. So the variable names the link itself. Naming a
/// child of it would point at a directory that does not exist, the variable
/// would go unset, and zig would report a missing standard library.
fn linked_library_dir(product: &Path, link_name: &str) -> PathBuf {
    product.join(link_name)
}

/// 摘掉本包建立的目录链接，并忘掉它们。
fn remove_data_links(manifest: &Manifest) {
    if manifest.links.is_empty() {
        return;
    }
    let Ok(product) = packages_root()
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| t(Msg::WebPackagesRootNoParent).into_owned())
    else {
        return;
    };
    let mut registry = read_data_links();
    let mine: Vec<String> = registry
        .iter()
        .filter(|(_, owner)| *owner == &manifest.name)
        .map(|(name, _)| name.clone())
        .collect();
    for name in &mine {
        let _ = std::fs::remove_file(product.join(name));
        registry.remove(name);
    }
    let _ = write_data_links(&registry);
    // The variable named the link that just went away; leaving it set would
    // point zig at a directory that no longer exists.
    if mine.iter().any(|name| name == "zig") {
        atomcode_capabilities::process_env::remove("ZIG_LIB_DIR");
    }
}

/// Read a local bundle in chunks, reporting progress as it goes.
///
/// The non-streaming endpoint reads the file in one call, which is fine when
/// nobody is watching; this one exists so a person installing a 47 MB bundle
/// can see it moving.
pub fn read_path_streaming(
    path: &str,
    tx: &UnboundedSender<WireProgress>,
) -> Result<Vec<u8>, String> {
    // Same admission as the one-shot reader: this streams a file the *request*
    // named, so it must not follow a link or read a device.
    let (target, declared) = checked_bundle_file(path)?;
    let mut file = std::fs::File::open(&target).map_err(|error| {
        t(Msg::WebCannotReadBundle {
            path: &path.to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let total = file
        .metadata()
        .ok()
        .map(|metadata| metadata.len())
        .or(Some(declared));
    if let Some(total) = total {
        if total > MAX_BUNDLE_BYTES {
            return Err(t(Msg::WebBundleBytesOverByteLimit3 {
                total: &total.to_string(),
                max_bundle_bytes: &MAX_BUNDLE_BYTES.to_string(),
            })
            .into_owned());
        }
    }
    let mut out = Vec::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut next_report = PROGRESS_STEP;
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            t(Msg::WebCannotReadBundle {
                path: &path.to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buffer[..read]);
        if out.len() as u64 >= next_report {
            // A failed send means the client's stream is gone: stop reading
            // instead of pulling the rest of a bundle nobody asked for.
            if tx
                .send(WireProgress::transfer("download", out.len() as u64, total))
                .is_err()
            {
                return Err(cancelled());
            }
            next_report = out.len() as u64 + PROGRESS_STEP;
        }
        if out.len() as u64 > MAX_BUNDLE_BYTES {
            return Err(t(Msg::WebBundleOverSizeLimit).into_owned());
        }
    }
    let _ = tx.send(WireProgress::transfer("download", out.len() as u64, total));
    Ok(out)
}

/// Download a bundle, reporting bytes as they arrive.
pub async fn download_streaming(
    url: &str,
    allow_http: bool,
    tx: &UnboundedSender<WireProgress>,
) -> Result<Vec<u8>, String> {
    use futures::StreamExt;
    checked_bundle_url(url, allow_http)?;
    let response = crate::market::download(url).await.map_err(|error| {
        t(Msg::WebDownloadFailed {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    if !response.status().is_success() {
        return Err(t(Msg::WebDownloadFailedHttp {
            status: &response.status().to_string(),
        })
        .into_owned());
    }
    let total = response.content_length();
    if let Some(total) = total {
        if total > MAX_BUNDLE_BYTES {
            return Err(t(Msg::WebBundleBytesOverByteLimit3 {
                total: &total.to_string(),
                max_bundle_bytes: &MAX_BUNDLE_BYTES.to_string(),
            })
            .into_owned());
        }
    }
    let mut out = Vec::new();
    let mut stream = response.bytes_stream();
    let mut next_report = PROGRESS_STEP;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            t(Msg::WebDownloadFailed {
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        out.extend_from_slice(&chunk);
        if out.len() as u64 >= next_report {
            // Same as the local read: a failed send is the client leaving.
            if tx
                .send(WireProgress::transfer("download", out.len() as u64, total))
                .is_err()
            {
                return Err(cancelled());
            }
            next_report = out.len() as u64 + PROGRESS_STEP;
        }
        if out.len() as u64 > MAX_BUNDLE_BYTES {
            return Err(t(Msg::WebBundleOverSizeLimit).into_owned());
        }
    }
    let _ = tx.send(WireProgress::transfer("download", out.len() as u64, total));
    Ok(out)
}

/// Install with a progress stream. Always ends with exactly one `done` or
/// `error` event, so a client never has to guess whether the stream just
/// stopped.
pub async fn install_streaming(req: InstallRequest, tx: UnboundedSender<WireProgress>) {
    let result = run_streaming(req, &tx).await;
    let _ = match result {
        Ok(record) => tx.send(WireProgress::done(record)),
        Err(message) => tx.send(WireProgress::error(message)),
    };
}

async fn run_streaming(
    req: InstallRequest,
    tx: &UnboundedSender<WireProgress>,
) -> Result<PackageRecord, String> {
    let expected = required_digest(&req)?;
    let bundle = if let Some(path) = req.path.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        let path = path.to_string();
        let tx = tx.clone();
        tokio::task::spawn_blocking(move || read_path_streaming(&path, &tx))
            .await
            .map_err(|error| {
                t(Msg::WebReadTaskFailed {
                    error: &error.to_string(),
                })
                .into_owned()
            })??
    } else {
        let Some(url) = req.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
            return Err(t(Msg::WebEitherUrlPathRequired).into_owned());
        };
        download_streaming(
            url,
            plaintext_for_install(&req, crate::market::plaintext_installs_allowed()),
            tx,
        )
        .await?
    };

    let _ = tx.send(WireProgress::stage("verify"));
    verify_sha256(&bundle, expected)?;

    let stage_tx = tx.clone();
    tokio::task::spawn_blocking(move || {
        // `false` propagates a cancel: once the client's stream is gone the
        // send fails, and there is no point unpacking 47 MB for nobody.
        install_bytes_with(&bundle, &mut |stage| {
            let event = match stage {
                InstallStage::Unpacking {
                    files,
                    consumed,
                    total,
                } => WireProgress::unpacked(files, consumed, total),
                InstallStage::Linking => WireProgress::stage("link"),
            };
            stage_tx.send(event).is_ok()
        })
    })
    .await
    .map_err(|error| {
        t(Msg::WebInstallTaskFailed {
            error: &error.to_string(),
        })
        .into_owned()
    })?
}

fn unpack_tar_gz(
    bundle: &[u8],
    destination: &Path,
    on_stage: &mut dyn FnMut(InstallStage) -> bool,
) -> Result<(), String> {
    // Unpacking reports progress in *compressed* bytes consumed, because that is
    // the only total known up front. The counter is shared (`Rc<Cell>`) rather
    // than read back from the decoder: `entries()` borrows the archive mutably
    // for the whole loop, so `get_ref()` is out of reach while iterating.
    let consumed = std::rc::Rc::new(std::cell::Cell::new(0u64));
    let reader = CountingReader {
        inner: bundle,
        consumed: std::rc::Rc::clone(&consumed),
    };
    let total = bundle.len() as u64;
    let decoder = flate2::read::GzDecoder::new(reader);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive.entries().map_err(|error| {
        t(Msg::WebBundleNotValidTarGz {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let mut files = 0u64;
    let mut unpacked = 0u64;
    let mut entries_seen = 0u64;
    let mut deferred_links: Vec<DeferredLink> = Vec::new();
    let mut next_report = UNPACK_STEP;
    for entry in entries {
        let mut entry = entry.map_err(|error| {
            t(Msg::WebCorruptBundleEntry {
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        // Every entry is one inode on disk, whatever its size, so the count is
        // capped independently of the byte budget above.
        entries_seen += 1;
        if entries_seen > MAX_ENTRIES {
            return Err(t(Msg::WebBundleMoreEntriesOverLimit {
                max_entries: &MAX_ENTRIES.to_string(),
            })
            .into_owned());
        }
        let path = entry
            .path()
            .map_err(|error| {
                t(Msg::WebCorruptBundlePath {
                    error: &error.to_string(),
                })
                .into_owned()
            })?
            .into_owned();
        // Refuse anything that could escape the package directory. tar itself
        // warns about `..`, but a crafted bundle can still try. An entry for the
        // archive root (`.` — what `tar -C dir -cf - .` writes first) carries no
        // path of its own and is skipped rather than treated as an attack.
        let relative = match classify(&path) {
            Relative::Inside(relative) => relative,
            Relative::RootDir => continue,
            Relative::Escape => {
                return Err(t(Msg::WebBundleEntryEscapesPackageRoot {
                    path: &path.display().to_string(),
                })
                .into_owned())
            }
        };
        let target = destination.join(&relative);
        let entry_type = entry.header().entry_type();
        if entry_type.is_dir() {
            std::fs::create_dir_all(&target).map_err(|error| {
                t(Msg::WebCannotCreate5 {
                    target: &target.display().to_string(),
                    error: &error.to_string(),
                })
                .into_owned()
            })?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                t(Msg::WebCannotCreate2 {
                    parent: &parent.display().to_string(),
                    error: &error.to_string(),
                })
                .into_owned()
            })?;
        }
        // Links are **deferred** until every regular file is on disk: a link
        // entry may come before its target (tar does not require the target to
        // be first), and both the symlink fallback on Windows (which copies the
        // target) and the hard link need their source to exist already. The
        // entries are collected here and written out after the loop.
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            let link = entry
                .link_name()
                .map_err(|error| {
                    t(Msg::WebCorruptBundleLink {
                        error: &error.to_string(),
                    })
                    .into_owned()
                })?
                .ok_or_else(|| {
                    t(Msg::WebBundleLinkNoTarget {
                        path: &path.display().to_string(),
                    })
                    .into_owned()
                })?
                .into_owned();
            deferred_links.push(DeferredLink {
                relative: relative.clone(),
                link,
                symlink: entry_type.is_symlink(),
            });
            files += 1;
            continue;
        }
        if !entry_type.is_file() {
            return Err(t(Msg::WebBundleEntryRegularFileDirectorySymlink {
                path: &path.display().to_string(),
            })
            .into_owned());
        }
        // Bound the single entry and the running total: the compressed bundle is
        // capped, but gzip expands, so that cap alone does not bound the disk.
        // `entry.size()` is what the header claims — the real limit is the
        // `take` below, which holds even when the header understates it.
        let declared = entry.size();
        if declared > MAX_ENTRY_BYTES {
            return Err(t(Msg::WebBundleEntryBytesOverByteLimit {
                path: &path.display().to_string(),
                declared: &declared.to_string(),
                max_entry_bytes: &MAX_ENTRY_BYTES.to_string(),
            })
            .into_owned());
        }
        let remaining = MAX_UNPACKED_BYTES.saturating_sub(unpacked);
        if declared > remaining {
            return Err(t(Msg::WebBundleUnpacksMoreBytes {
                max_unpacked_bytes: &MAX_UNPACKED_BYTES.to_string(),
            })
            .into_owned());
        }
        let cap = MAX_ENTRY_BYTES.min(remaining);
        // Keep the executable bit: a bundle's scripts lose `+x` otherwise.
        #[cfg(unix)]
        let mode = entry.header().mode().unwrap_or(0o644);
        let mut body = Vec::new();
        entry
            .by_ref()
            .take(cap + 1)
            .read_to_end(&mut body)
            .map_err(|error| {
                t(Msg::WebCannotReadBundleEntry {
                    error: &error.to_string(),
                })
                .into_owned()
            })?;
        if body.len() as u64 > cap {
            return Err(t(Msg::WebBundleEntryUnpacksPastByteLimit {
                path: &path.display().to_string(),
                cap: &cap.to_string(),
            })
            .into_owned());
        }
        unpacked += body.len() as u64;
        std::fs::write(&target, &body).map_err(|error| {
            t(Msg::WebCannotWrite2 {
                target: &target.display().to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if mode & 0o111 != 0 {
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
            }
        }
        files += 1;
        // Report on whichever comes first: 200 files, or 4 MB of bundle
        // consumed. File counts alone cannot drive a percentage, and a single
        // huge file (a 20 MB shared library) would otherwise look frozen. A
        // `false` answer means the caller went away — stop unpacking rather
        // than fill the disk for nobody.
        let written = consumed.get();
        if files % 200 == 0 || written >= next_report {
            next_report = written + UNPACK_STEP;
            let stage = InstallStage::Unpacking {
                files,
                consumed: written,
                total,
            };
            if !on_stage(stage) {
                return Err(cancelled());
            }
        }
    }
    // The links go down now that every regular file is in place.
    //
    // A link may itself point at another link (`a -> b -> c`), and on the
    // platforms without symlinks the fallback *copies* the target — so the
    // copy needs its source to exist, which for a chain means `c` must be
    // written before `b`. One pass over the list would fail on the chain, so
    // the list is walked repeatedly until a pass writes nothing new.
    let mut pending: Vec<&DeferredLink> = deferred_links.iter().collect();
    loop {
        let mut progressed = false;
        let mut still_pending: Vec<&DeferredLink> = Vec::new();
        for deferred in pending {
            match write_deferred_link(deferred, destination, &mut unpacked)? {
                DeferredOutcome::Written => progressed = true,
                // Its source is another link that has not been written yet;
                // try again on the next pass.
                DeferredOutcome::SourceMissing => still_pending.push(deferred),
            }
        }
        pending = still_pending;
        if pending.is_empty() {
            break;
        }
        if !progressed {
            // Nothing could be written and something still waits on a source
            // that will never arrive — a link pointing at another link that
            // does not exist.
            let waiting = pending[0];
            return Err(t(Msg::WebBundleLinkNoTargetCopy {
                relative: &waiting.relative.display().to_string(),
                link: &waiting.link.display().to_string(),
            })
            .into_owned());
        }
    }
    let stage = InstallStage::Unpacking {
        files,
        consumed: consumed.get(),
        total,
    };
    if !on_stage(stage) {
        return Err(cancelled());
    }
    Ok(())
}

/// What happened when one deferred link was written.
enum DeferredOutcome {
    Written,
    /// Its source is another link that has not been written yet.
    SourceMissing,
}

/// Write one link entry.
///
/// On a platform with symlinks this is one call. On one without them the
/// symlink becomes a **copy** of its target, which needs the target to exist —
/// hence [`DeferredOutcome::SourceMissing`] when it does not, so the caller can
/// come back once the target is there.
fn write_deferred_link(
    deferred: &DeferredLink,
    destination: &Path,
    unpacked: &mut u64,
) -> Result<DeferredOutcome, String> {
    let target = destination.join(&deferred.relative);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            t(Msg::WebCannotCreate2 {
                parent: &parent.display().to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
    }
    if deferred.symlink {
        // A symlink's target is relative to the link's own directory and may
        // not leave the package; an absolute target is refused.
        let Some(resolved) = resolve_link_target(&deferred.relative, &deferred.link) else {
            return Err(t(Msg::WebBundleSymlinkEscapesPackageRoot {
                relative: &deferred.relative.display().to_string(),
                link: &deferred.link.display().to_string(),
            })
            .into_owned());
        };
        match write_symlink(&deferred.link, &target) {
            Ok(()) => return Ok(DeferredOutcome::Written),
            Err(error) if error.kind() != std::io::ErrorKind::Unsupported => {
                return Err(t(Msg::WebCannotCreateSymlink {
                    target: &target.display().to_string(),
                    error: &error.to_string(),
                })
                .into_owned())
            }
            Err(_) => {}
        }
        // Windows has no symlinks. Copying the link's target keeps the bundle
        // installable there; a link with nothing to copy is a clear error
        // rather than a dangling shim.
        //
        // The copy is real bytes on disk, so it counts against the budget:
        // several links to one large library would otherwise multiply it (and
        // the target was already counted once).
        let source = destination.join(&resolved);
        let Ok(metadata) = std::fs::metadata(&source) else {
            // The source is not there yet. It may be another link that has not
            // been written — the caller retries once it is.
            if source.exists() {
                return Err(t(Msg::WebCannotResolveSymlinkWithoutSymlinkSupport {
                    relative: &deferred.relative.display().to_string(),
                    link: &deferred.link.display().to_string(),
                })
                .into_owned());
            }
            return Ok(DeferredOutcome::SourceMissing);
        };
        let copied = metadata.len();
        let remaining = MAX_UNPACKED_BYTES.saturating_sub(*unpacked);
        if copied > remaining {
            return Err(t(Msg::WebBundleUnpacksMoreBytes {
                max_unpacked_bytes: &MAX_UNPACKED_BYTES.to_string(),
            })
            .into_owned());
        }
        std::fs::copy(&source, &target).map_err(|copy_error| {
            t(Msg::WebCannotResolveSymlinkWithoutSymlinkSupport2 {
                relative: &deferred.relative.display().to_string(),
                link: &deferred.link.display().to_string(),
                copy_error: &copy_error.to_string(),
            })
            .into_owned()
        })?;
        *unpacked += copied;
        return Ok(DeferredOutcome::Written);
    }
    // A hard link names its source relative to the **archive root**, unlike a
    // symlink (which is relative to its own directory). tar writes one whenever
    // two files share an inode upstream, so refusing it would make legitimate
    // bundles uninstallable rather than safer.
    let source = match classify(&deferred.link) {
        Relative::Inside(inside) => destination.join(inside),
        Relative::RootDir => {
            return Err(t(Msg::WebBundleHardLinkNoSourcePath {
                relative: &deferred.relative.display().to_string(),
            })
            .into_owned())
        }
        Relative::Escape => {
            return Err(t(Msg::WebBundleHardLinkEscapesPackageRoot {
                relative: &deferred.relative.display().to_string(),
                link: &deferred.link.display().to_string(),
            })
            .into_owned())
        }
    };
    if !source.exists() {
        return Ok(DeferredOutcome::SourceMissing);
    }
    match std::fs::hard_link(&source, &target) {
        Ok(()) => return Ok(DeferredOutcome::Written),
        Err(error) if is_link_unsupported(&error) => {
            // Some filesystems have no hard links — FUSE (Android's shared
            // storage) answers `EPERM` or `EOPNOTSUPP`. The link becomes a
            // copy, which is what the package needs anyway: the file's
            // *content* is what gets loaded.
            let copied = std::fs::metadata(&source)
                .map(|metadata| metadata.len())
                .map_err(|_metadata_error| {
                    t(Msg::WebCannotLink2 {
                        target: &target.display().to_string(),
                        source: &source.display().to_string(),
                        error: &error.to_string(),
                    })
                    .into_owned()
                })?;
            let remaining = MAX_UNPACKED_BYTES.saturating_sub(*unpacked);
            if copied > remaining {
                return Err(t(Msg::WebBundleUnpacksMoreBytes {
                    max_unpacked_bytes: &MAX_UNPACKED_BYTES.to_string(),
                })
                .into_owned());
            }
            std::fs::copy(&source, &target).map_err(|copy_error| {
                t(Msg::WebCannotLink3 {
                    target: &target.display().to_string(),
                    source: &source.display().to_string(),
                    copy_error: &copy_error.to_string(),
                })
                .into_owned()
            })?;
            *unpacked += copied;
            Ok(DeferredOutcome::Written)
        }
        Err(error) => Err(t(Msg::WebCannotLink2 {
            target: &target.display().to_string(),
            source: &source.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()),
    }
}

/// Whether the filesystem refused a link because it has none.
///
/// FUSE (Android's shared storage) answers `EPERM` for `link(2)`, and some
/// network filesystems answer `EOPNOTSUPP`. Both mean "this filesystem has no
/// hard links", not "the operation failed for some other reason".
fn is_link_unsupported(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::Unsupported
        || error.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(error.raw_os_error(), Some(1) | Some(95))
}

/// Counts the bytes a reader has handed out, so a tar loop can report how far
/// through the compressed bundle it is.
struct CountingReader<'a> {
    inner: &'a [u8],
    consumed: std::rc::Rc<std::cell::Cell<u64>>,
}

impl std::io::Read for CountingReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = std::io::Read::read(&mut self.inner, buffer)?;
        self.consumed.set(self.consumed.get() + read as u64);
        Ok(read)
    }
}

/// The error text a cancelled install produces. Callers report it as a normal
/// failure; the streaming endpoint turns it into an `error` event, which is
/// what a client that cancelled will simply never read.
fn cancelled() -> String {
    t(Msg::WebInstallCancelled).into_owned()
}

/// How an archive path classifies when it is rooted inside the package dir.
enum Relative {
    /// A normal path below the root: write it here.
    Inside(PathBuf),
    /// The archive's own root (`.` / `./`): nothing to write, not an attack.
    RootDir,
    /// Absolute, drive-prefixed or containing `..`: refuse the whole bundle.
    Escape,
}

/// Classify a path made only of normal components — no root, no `..`, no prefix.
fn classify(path: &Path) -> Relative {
    let mut out = PathBuf::new();
    let mut any = false;
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                out.push(part);
                any = true;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Relative::Escape;
            }
        }
    }
    if any {
        Relative::Inside(out)
    } else {
        Relative::RootDir
    }
}

/// Where a symlink entry points, resolved against the entry that carries it.
///
/// Returns the in-package path the link lands on, or `None` when it leaves the
/// package — an absolute target, or more `..` than the entry has depth. Cutting
/// the link itself still uses its original target, so relative links keep
/// working after the tree moves; this is only the boundary check (and the copy
/// source on platforms without symlinks).
fn resolve_link_target(relative: &Path, link: &Path) -> Option<PathBuf> {
    let mut out = relative.parent()?.to_path_buf();
    let mut depth = out.components().count();
    for component in link.components() {
        match component {
            Component::Normal(part) => {
                out.push(part);
                depth += 1;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                depth = depth.checked_sub(1)?;
                out.pop();
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

fn read_manifest(dir: &Path) -> Result<Manifest, String> {
    let path = dir.join("package.json");
    let body = std::fs::read_to_string(&path).map_err(|error| {
        t(Msg::WebBundleNoReadablePackageJson {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    serde_json::from_str(&body).map_err(|error| {
        t(Msg::WebPackageJsonInvalid {
            error: &error.to_string(),
        })
        .into_owned()
    })
}

/// Write the manifest back into an installed package.
///
/// The installed manifest is not the published one: it carries the digests
/// worked out at install time, so the loader can check the libraries it is
/// about to load against the tree they were verified in.
fn write_manifest(dir: &Path, manifest: &Manifest) -> Result<(), String> {
    let path = dir.join("package.json");
    let body = serde_json::to_string_pretty(manifest).map_err(|error| {
        t(Msg::WebCannotSerializePackageJson {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    std::fs::write(&path, body).map_err(|error| {
        t(Msg::WebCannotWrite {
            path: &path.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })
}

pub(crate) fn validate_manifest(manifest: &Manifest) -> Result<(), String> {
    if !is_package_name(&manifest.name) {
        return Err(t(Msg::WebPackageNameZaZ0ZaZ0 {
            name: &format!("{:?}", manifest.name),
        })
        .into_owned());
    }
    if manifest.version.trim().is_empty() {
        return Err(t(Msg::WebPackageVersionEmpty).into_owned());
    }
    if !is_symbol(&manifest.symbol) {
        return Err(t(Msg::WebInvalidSymbolName {
            symbol: &format!("{:?}", manifest.symbol),
        })
        .into_owned());
    }
    for alias in command_names(manifest) {
        if !is_package_name(&alias) {
            return Err(t(Msg::WebAliasZaZ0ZaZ0End {
                alias: &format!("{:?}", alias),
            })
            .into_owned());
        }
    }
    // A data dir is joined onto the product directory, so it must stay a single
    // component: anything with a separator or a `..` could point anywhere.
    for directory in &manifest.data_dirs {
        let safe = !directory.is_empty()
            && directory != "."
            && directory != ".."
            && !directory.contains('/')
            && !directory.contains('\\');
        if !safe {
            return Err(t(Msg::WebDataDirSingleDirectoryNameGot {
                directory: &format!("{:?}", directory),
            })
            .into_owned());
        }
    }
    if !manifest.python_packages.is_empty() {
        match classify(Path::new(&manifest.python_packages)) {
            Relative::Inside(_) => {}
            Relative::RootDir | Relative::Escape => {
                return Err(t(Msg::WebPythonPackagesRelativePathInsidePackage {
                    python_packages: &format!("{:?}", manifest.python_packages),
                })
                .into_owned())
            }
        }
    }
    // A `links` value becomes a **directory link in the product root** — the
    // product directory holds `bin`, `sessions` and `python-packages`, so a
    // link there is a door into whatever it points at. The name is already
    // limited to one path segment; the value needs the same limit as
    // `python_packages`: a relative path inside the package. Without it,
    // `"links": {"foo": "../../../data/data/com.atomcode/files"}` would put a
    // link to anywhere on the device into the product directory.
    //
    // An empty value is the package root itself — `{"clang": ""}` is how
    // `clang-sysroot` and `node-lib` expose their whole tree (`usr/include`,
    // `lib/clang/<ver>`), and the consumer walks *through* the link. So the
    // root is inside the package by definition.
    for (name, relative) in &manifest.links {
        if relative.is_empty() {
            continue;
        }
        match classify(Path::new(relative)) {
            Relative::Inside(_) => {}
            Relative::RootDir | Relative::Escape => {
                return Err(t(Msg::WebLinkTargetRelativePathInsidePackage {
                    relative: &format!("{:?}", relative),
                    name: &name.to_string(),
                })
                .into_owned())
            }
        }
    }
    // A requirement is compared against installed package names, so it has to be
    // one — and a package that requires itself can never be installed.
    for required in &manifest.requires {
        if !is_package_name(required) {
            return Err(t(Msg::WebRequiresPackageNameGot {
                required: &format!("{:?}", required),
            })
            .into_owned());
        }
        if *required == manifest.name {
            return Err(t(Msg::WebPackageRequiresItself {
                name: &format!("{:?}", manifest.name),
            })
            .into_owned());
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    for required in &manifest.requires {
        if !seen.insert(required) {
            return Err(t(Msg::WebRequiresListsTwice {
                required: &format!("{:?}", required),
            })
            .into_owned());
        }
    }
    // A digest the publisher declared must be well-formed and must name a
    // library this package actually loads. A digest for a library that is not
    // loaded says the publisher expected something to run that will not run.
    for (path, digest) in &manifest.digests {
        if !is_hex_digest(digest) {
            return Err(t(Msg::WebDigestLowercaseHexCharactersGot {
                path: &format!("{:?}", path),
                digest: &format!("{:?}", digest),
            })
            .into_owned());
        }
        match classify(Path::new(path)) {
            Relative::Inside(_) => {}
            Relative::RootDir | Relative::Escape => {
                return Err(t(Msg::WebDigestPathRelativePackage {
                    path: &format!("{:?}", path),
                })
                .into_owned())
            }
        }
        if !loaded_libraries(manifest)
            .iter()
            .any(|library| library == path)
        {
            return Err(t(Msg::WebPackagePublishesDigestWhichNotLoad {
                name: &format!("{:?}", manifest.name),
                path: &format!("{:?}", path),
            })
            .into_owned());
        }
    }
    Ok(())
}

/// The libraries a package loads into the host process: the entry one, and the
/// ones preloaded into the global scope before it.
///
/// Empty when the package is data-only — there is nothing to load then.
fn loaded_libraries(manifest: &Manifest) -> Vec<String> {
    let mut out = Vec::new();
    if !manifest.entry.is_empty() {
        out.push(manifest.entry.clone());
    }
    out.extend(manifest.preload.iter().cloned());
    out
}

/// A SHA-256 digest as lowercase hex: 64 characters, no prefix, no separators.
fn is_hex_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Every command name a package answers to: its own name plus its aliases,
/// without duplicates.
fn command_names(manifest: &Manifest) -> Vec<String> {
    // A data-only package has nothing to run. Giving it a bin link would only
    // produce a command that fails inside `pluginhost` at exec time.
    if manifest.entry.is_empty() {
        return Vec::new();
    }
    let mut names = vec![manifest.name.clone()];
    for alias in &manifest.aliases {
        if !names.contains(alias) {
            names.push(alias.clone());
        }
    }
    names
}

fn validate_entry(dir: &Path, entry: &str) -> Result<(), String> {
    let relative = match classify(Path::new(entry)) {
        Relative::Inside(relative) => relative,
        Relative::RootDir | Relative::Escape => {
            return Err(t(Msg::WebEntryRelativePathInsidePackage {
                entry: &entry.to_string(),
            })
            .into_owned())
        }
    };
    let target = dir.join(&relative);
    if !target.is_file() {
        return Err(t(Msg::WebEntryNotExistBundle {
            entry: &entry.to_string(),
        })
        .into_owned());
    }
    Ok(())
}

/// Check the libraries a package loads against the digests it publishes, and
/// work out the digests for the ones it does not publish.
///
/// The bundle's own digest was verified before it was unpacked. This ties each
/// *file* to that claim: a declared digest that does not match the file is a
/// lie and the install is refused; a library with no declared digest is
/// measured here, and the result is what gets written into the installed
/// manifest.
///
/// That is what closes the gap the loader would otherwise have: the loader
/// checks the installed manifest, so a library swapped after the install is
/// dead code rather than a running backdoor. And it does not require the
/// publisher to republish anything — a package published before this field
/// existed still installs, and still ends up with digests on disk.
fn resolve_library_digests(dir: &Path, manifest: &mut Manifest) -> Result<(), String> {
    for library in loaded_libraries(manifest) {
        let relative = match classify(Path::new(&library)) {
            Relative::Inside(relative) => relative,
            Relative::RootDir | Relative::Escape => {
                return Err(t(Msg::WebLibraryRelativePathInsidePackage {
                    library: &library.to_string(),
                })
                .into_owned())
            }
        };
        let target = dir.join(&relative);
        let bytes = std::fs::read(&target).map_err(|error| {
            t(Msg::WebCannotRead5 {
                library: &library.to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        let actual = sha256_hex(&bytes);
        match manifest.digests.get(&library) {
            Some(expected) => {
                if !expected.eq_ignore_ascii_case(&actual) {
                    return Err(t(Msg::WebDigestMismatchExpectedGot {
                        library: &library.to_string(),
                        expected: &expected.to_string(),
                        actual: &actual.to_string(),
                    })
                    .into_owned());
                }
            }
            None => {
                manifest.digests.insert(library.clone(), actual);
            }
        }
    }
    Ok(())
}

/// The lowercase hex SHA-256 of these bytes.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// A package id is also a directory name, so it may not contain separators.
pub fn is_package_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        || name.contains("..")
    {
        return false;
    }
    // A trailing dot or space is silently dropped by Windows, so two different
    // ids would land on the same directory — and a device name there opens the
    // device instead of a file. The daemon runs on Windows too, so the id has
    // to be a usable directory name on every platform.
    !name.ends_with('.') && !name.ends_with(' ') && !is_windows_device_name(name)
}

/// `CON`, `PRN`, `AUX`, `NUL` and `COM1`–`COM9`/`LPT1`–`LPT9`, which Windows
/// reserves regardless of extension (`nul.txt` is still the device).
///
/// The superscript forms (`COM¹`, `LPT²`) are historical names Windows still
/// reserves, as are the console handles `CONIN$` and `CONOUT$`.
fn is_windows_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    if matches!(
        stem.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
    ) {
        return true;
    }
    let bytes = stem.as_bytes();
    if bytes.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) {
        return matches!(bytes[3], b'1'..=b'9');
    }
    // `COM¹` — the digit is a superscript one, three bytes in UTF-8.
    if stem.len() == 5 && (stem.starts_with("com") || stem.starts_with("lpt")) {
        let rest = &stem[3..];
        return rest == "\u{b9}" || rest == "\u{b2}" || rest == "\u{b3}";
    }
    false
}

fn is_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// Where the command shims live (`<product>/bin`) — the same directory the host
/// fills with `git`, `jq`, `python3` and `pluginhost`.
fn bin_dir() -> PathBuf {
    packages_root()
        .parent()
        .map(|parent| parent.join("bin"))
        .unwrap_or_else(|| PathBuf::from("bin"))
}

/// A package's own name and its aliases become commands only when the launcher
/// is actually installed; on a desktop build there is nothing to point at, and
/// writing dead links would be worse than doing nothing.
pub(crate) fn launcher_available() -> bool {
    bin_dir().join("pluginhost").exists()
}

/// Commands a package may not take over.
///
/// The host owns these: `<product>/bin` is on `PATH`, so a package claiming
/// `git` would receive the agent's own git calls, and one claiming `bash`
/// would receive every shell the bash tool starts. The bundle digest only
/// says the package was not tampered with; it says nothing about whether the
/// package should own these.
///
/// The list is **registered by the host** rather than written here, because
/// only the host knows which of its commands are infrastructure and which are
/// runtimes a package exists to replace (`python3`, `node`, …). A copy written
/// here would drift from the host's own shim list the first time a tool is
/// added — and the drift is silent: the new tool would simply be takeable.
static RESERVED_COMMANDS: std::sync::OnceLock<
    std::sync::RwLock<std::collections::BTreeSet<String>>,
> = std::sync::OnceLock::new();

fn reserved_commands() -> &'static std::sync::RwLock<std::collections::BTreeSet<String>> {
    RESERVED_COMMANDS.get_or_init(|| {
        // What this daemon and the tools it hosts run **as themselves**.
        //
        // Not a copy of the host's shim list: it is the list of programs whose
        // output the daemon's own features depend on — the git panel and every
        // `git` call the agent makes, the shell the bash tool starts, and the
        // transport/git plumbing those two exec by name. A package taking one of
        // these would be running its code in place of the product's.
        //
        // Runtimes a package exists to replace (`python3`, `node`, `zig`,
        // `tar`, `unzip`, …) are deliberately **not** here: on Android those
        // arrive as packages, and reserving them would make the market
        // uninstallable. The host may only add to this set.
        //
        // The Android host's `infrastructure_commands()` selects the same
        // programs today; keeping the desktop default equal to it is what keeps
        // "which commands are the product's" one answer instead of two.
        let names: std::collections::BTreeSet<String> = [
            // The launcher: a package becomes a command *through* it, so the
            // scheme itself rests on this name.
            "pluginhost",
            // Git, including what git execs by name (see the Android patch's
            // PATH requirement) — `git-credential-store` is how a stored token
            // is ever read back.
            "git",
            "git-remote-https",
            "git-remote-http",
            "git-upload-pack",
            "git-receive-pack",
            "git-credential-store",
            // Every shell the bash tool starts.
            "bash",
            // Remotes: `ssh` for git-over-ssh, `curl` for the daemon's own
            // outbound HTTP helpers.
            "ssh",
            "scp",
            "sftp",
            "ssh-keygen",
            "ssh-add",
            "curl",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        std::sync::RwLock::new(names)
    })
}

/// Reserve command names that a package may not take over.
///
/// The host calls this with the names it provides as infrastructure.
pub fn reserve_commands(names: impl IntoIterator<Item = impl Into<String>>) {
    if let Ok(mut reserved) = reserved_commands().write() {
        for name in names {
            reserved.insert(name.into());
        }
    }
}

/// Whether the host reserved this command name.
fn is_reserved_command(name: &str) -> bool {
    reserved_commands()
        .read()
        .map(|reserved| reserved.contains(name))
        .unwrap_or(false)
}

/// Refuse only what cannot be restored.
///
/// A package may take over a command name the host already provides — that is
/// how a CPython package becomes `python3`. What it may not do is replace a real
/// file on disk, because there would be nothing to put back, or take a
/// [`RESERVED_COMMANDS`] name, because the host would then be running the
/// package's code as itself.
fn check_aliases(manifest: &Manifest) -> Result<(), String> {
    if !launcher_available() {
        return Ok(());
    }
    let bin = bin_dir();
    for name in command_names(manifest) {
        if is_reserved_command(&name) {
            return Err(t(Msg::WebCommandHostItselfProvidesTakenOver {
                name: &name.to_string(),
            })
            .into_owned());
        }
        // A name another package already took over stays theirs. Both packages
        // would otherwise point the same link at `pluginhost`, and the one that
        // was uninstalled first would take the other's command down with it.
        if let Some(holder) = holding_package(&name, &manifest.name) {
            if holder != manifest.name {
                return Err(t(Msg::WebAlreadyProvidedPackage2 {
                    name: &name.to_string(),
                    holder: &holder.to_string(),
                })
                .into_owned());
            }
        }
        let link = bin.join(&name);
        let Ok(metadata) = std::fs::symlink_metadata(&link) else {
            continue;
        };
        if !metadata.file_type().is_symlink() {
            return Err(t(Msg::WebAlreadyExistsNotLinkCannotTaken {
                name: &name.to_string(),
                bin: &bin.display().to_string(),
            })
            .into_owned());
        }
    }
    Ok(())
}

/// Create a symlink, on the platforms that have them.
///
/// Wrapped so the callers do not each need a `cfg` branch: desktop builds run
/// interpreters directly and never write command links anyway.
#[cfg(unix)]
fn write_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn write_symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        t(Msg::WebSymlinksUnixFeature),
    ))
}

/// A link this module wrote: it points at `pluginhost` in the same directory.
fn is_launcher_link(target: &Path) -> bool {
    target
        .file_name()
        .map(|name| name == "pluginhost")
        .unwrap_or(false)
}

/// Where a displaced host link is remembered: `<product>/.bin-overrides/<name>`.
///
/// Installing a package may take over a command name the host already provides
/// (`python3` → the bundled RustPython is the motivating case). The name is
/// restorable only if we know what it pointed at, so that is written down.
///
/// The record is **per name**, not per package — there is one file per command
/// name. That is enough because two packages may not claim the same name:
/// [`check_aliases`] refuses it, asking the installed manifests who holds the
/// name first. So a record's owner is always the one package that holds it,
/// and there is never a second writer to disagree with.
fn overrides_dir() -> PathBuf {
    packages_root()
        .parent()
        .map(|parent| parent.join(".bin-overrides"))
        .unwrap_or_else(|| PathBuf::from(".bin-overrides"))
}

/// What we displaced for `name`: the *basename* of the old target.
///
/// The basename is deliberate. Host links point into the APK's
/// `nativeLibraryDir`, whose absolute path changes on every app update
/// (`/data/app/~~hash/…`), so a recorded full path would be stale exactly when
/// we need it. The directory is re-derived at restore time instead.
/// What a takeover displaced, and who holds the name now.
struct OverrideRecord {
    /// Basename of the host target we displaced (e.g. `libpython3.so`).
    base: String,
    /// Package that took the name over. `None` for records written before the
    /// owner was tracked — those behave like the old single-owner world.
    owner: Option<String>,
}

/// Read the record for `name`, accepting both formats.
///
/// Current format is two lines (`base`, then owner); the first shipped format
/// was the basename alone. Old records stay readable so an upgrade does not
/// strand a name in a taken-over state.
fn recorded_override(name: &str) -> Option<OverrideRecord> {
    let body = std::fs::read_to_string(overrides_dir().join(name)).ok()?;
    let mut lines = body.lines().map(str::trim).filter(|line| !line.is_empty());
    let base = lines.next()?.to_string();
    Some(OverrideRecord {
        base,
        owner: lines.next().map(str::to_string),
    })
}

#[cfg(unix)]
fn remember_override(name: &str, target: &Path, owner: &str) {
    let Some(base) = target
        .file_name()
        .map(|part| part.to_string_lossy().to_string())
    else {
        return;
    };
    heal_override(name, &base, owner);
}

/// (Re)write a record in the current two-line format.
fn heal_override(name: &str, base: &str, owner: &str) {
    let dir = overrides_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join(name), format!("{base}\n{owner}\n"));
    }
}

/// Which installed package other than `except` claims this command name.
///
/// Only needed for records written before the owner was tracked: the file says
/// what was displaced but not who holds it now, and the installed manifests are
/// the only place that answer exists. Every install re-heals the record, so the
/// scan runs rarely.
fn current_holder(name: &str, except: &str) -> Option<String> {
    let entries = std::fs::read_dir(packages_root()).ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(manifest) = read_manifest(&dir) else {
            continue;
        };
        if manifest.name == except {
            continue;
        }
        if command_names(&manifest)
            .iter()
            .any(|candidate| candidate == name)
        {
            return Some(manifest.name);
        }
    }
    None
}

/// The package that holds `name` right now, from the record or, for a legacy
/// record, from the installed manifests.
fn holding_package(name: &str, except: &str) -> Option<String> {
    match recorded_override(name) {
        Some(record) => match record.owner {
            Some(owner) => Some(owner),
            None => {
                let holder = current_holder(name, except);
                if let Some(owner) = &holder {
                    // Adopt the old note so a later uninstall respects it.
                    heal_override(name, &record.base, owner);
                }
                holder
            }
        },
        None => None,
    }
}

fn forget_override(name: &str) {
    let _ = std::fs::remove_file(overrides_dir().join(name));
}

/// The app's current native library directory.
///
/// Derived from a host link rather than stored: the host rewrites those links at
/// every start-up, so whichever one still resolves tells us where "there" is
/// now — even after an app update moved it.
fn current_lib_dir() -> Option<PathBuf> {
    let entries = std::fs::read_dir(bin_dir()).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.file_type().is_symlink() {
            continue;
        }
        let Ok(target) = std::fs::read_link(&path) else {
            continue;
        };
        if !target.is_absolute() {
            continue;
        }
        if let Some(parent) = target.parent() {
            if parent.is_dir() {
                return Some(parent.to_path_buf());
            }
        }
    }
    None
}

#[cfg(unix)]
fn install_alias_links(manifest: &Manifest) -> Result<(), String> {
    if !launcher_available() {
        return Ok(());
    }
    let bin = bin_dir();
    for name in command_names(manifest) {
        let link = bin.join(&name);
        // Taking over a host-provided name (`python3` → the bundled RustPython)
        // is allowed, but only reversibly: write down what we are displacing.
        // A link that already points at `pluginhost` is ours and needs no note.
        if recorded_override(&name).is_none() {
            if let Ok(target) = std::fs::read_link(&link) {
                if !is_launcher_link(&target) {
                    remember_override(&name, &target, &manifest.name);
                }
            }
        }
        let _ = std::fs::remove_file(&link);
        // Relative target: `bin/` moves only if the whole tree does, and the
        // app's data directory is stable across updates.
        write_symlink(Path::new("pluginhost"), &link).map_err(|error| {
            t(Msg::WebCannotLink {
                name: &name.to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        })?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn install_alias_links(_manifest: &Manifest) -> Result<(), String> {
    // Desktop builds run the interpreter directly; no shims to write.
    Ok(())
}

fn remove_alias_links(manifest: &Manifest) {
    for name in command_names(manifest) {
        remove_alias_link(&name, &manifest.name);
    }
}

/// Drop one command link, and put back whatever it displaced.
///
/// A package that took over a host name (`python3`) leaves the bundled tool
/// unreachable only until it is removed; the recorded basename is resolved
/// against the *current* library directory, so the restore survives an app
/// update that moved `/data/app/~~hash/…`.
///
/// `owner` guards the other direction: a link only points at `pluginhost`, so
/// "is it ours?" cannot tell two packages apart. Without the owner check,
/// uninstalling one package would delete a link another package created and
/// take that command down with it.
fn remove_alias_link(name: &str, owner: &str) {
    if !launcher_available() {
        return;
    }
    let record = recorded_override(name);
    // A link only points at `pluginhost`, so "is it ours?" cannot tell two
    // packages apart. Ask who holds the name instead — the record says it, or
    // (for a legacy record) the installed manifests do.
    if let Some(holder) = holding_package(name, owner) {
        if holder != owner {
            // Somebody else provides this name now; leaving it alone is the
            // only thing that does not break their command.
            return;
        }
    }
    let link = bin_dir().join(name);
    let ours = matches!(std::fs::read_link(&link), Ok(target) if is_launcher_link(&target));
    if ours {
        let _ = std::fs::remove_file(&link);
    }

    let Some(record) = record else {
        return;
    };
    let base = record.base;
    // Only restore over a link we own (or one that is now gone). A real file
    // sitting there is somebody else's business.
    let occupied_by_other = std::fs::symlink_metadata(&link)
        .map(|metadata| !metadata.file_type().is_symlink() || !ours)
        .unwrap_or(false);
    if !occupied_by_other {
        if let Some(dir) = current_lib_dir() {
            let _ = std::fs::remove_file(&link);
            let _ = write_symlink(&dir.join(base), &link);
        }
    }
    forget_override(name);
}

fn record_for(dir: &Path, manifest: &Manifest) -> Result<PackageRecord, String> {
    // The kept generation lives beside the installed one, named after it.
    let previous_version = dir
        .parent()
        .map(|root| root.join(format!(".previous-{}", manifest.name)))
        .and_then(|previous| read_manifest(&previous).ok())
        .map(|previous| previous.version);
    Ok(PackageRecord {
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        description: manifest.description.clone(),
        entry: manifest.entry.clone(),
        symbol: manifest.symbol.clone(),
        commands: command_names(manifest),
        previous_version,
        size_bytes: tree_size(dir),
        requires: manifest.requires.clone(),
        missing_requires: missing_requirements(manifest),
    })
}

/// Declared requirements that are not installed.
///
/// `package.json` is the marker, not the directory: a leftover tree without one
/// is not an install and must not satisfy a requirement.
fn missing_requirements(manifest: &Manifest) -> Vec<String> {
    let root = packages_root();
    manifest
        .requires
        .iter()
        .filter(|name| !root.join(name).join("package.json").is_file())
        .cloned()
        .collect()
}

fn tree_size(dir: &Path) -> u64 {
    let mut total = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => total += tree_size(&path),
            Ok(metadata) => total += metadata.len(),
            Err(_) => {}
        }
    }
    total
}

/// Every installed package, sorted by name.
pub fn scan() -> Result<Vec<PackageRecord>, String> {
    let root = packages_root();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Ok(Vec::new());
    };
    let mut packages = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // Staging / retired dirs are ours, not packages.
        if name.starts_with('.') {
            continue;
        }
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(manifest) = read_manifest(&dir) else {
            continue;
        };
        if let Ok(record) = record_for(&dir, &manifest) {
            packages.push(record);
        }
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(packages)
}

fn remove(name: &str) -> Result<bool, String> {
    if !is_package_name(name) {
        return Err(t(Msg::WebInvalidPackageName2 {
            name: &format!("{:?}", name),
        })
        .into_owned());
    }
    // An install of the same package running now would recreate the directory
    // this is about to delete, or delete the tree it just moved into place.
    let _serialized = install_guard();
    let root = packages_root();
    let dir = root.join(name);
    if !dir.exists() {
        return Ok(false);
    }
    // Take the command names away first: a link left pointing at a deleted
    // package would fail at exec time with a confusing loader error.
    if let Ok(manifest) = read_manifest(&dir) {
        remove_alias_links(&manifest);
        remove_python_links(&manifest);
        remove_data_links(&manifest);
    }
    // A removed package's native libraries must stop being searched.
    refresh_native_library_path();
    // The kept generation is part of this package; uninstalling means both
    // versions go. Its command names may differ from the installed one's.
    let previous = root.join(format!(".previous-{name}"));
    if let Ok(manifest) = read_manifest(&previous) {
        remove_alias_links(&manifest);
    }
    let _ = std::fs::remove_dir_all(&previous);
    std::fs::remove_dir_all(&dir).map_err(|error| {
        t(Msg::WebCannotRemove2 {
            dir: &dir.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle_with(manifest: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut add = |path: &str, body: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, body).unwrap();
        };
        add("package.json", manifest.as_bytes());
        for (path, body) in files {
            add(path, body);
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    /// A link entry may name a target that appears **later** in the archive —
    /// tar does not require the target to come first. Writing links as they are
    /// read would then fail on the Windows fallback (which copies the target's
    /// bytes) and on every hard link.
    #[test]
    fn a_link_entry_before_its_target_still_installs() {
        with_temp_root(|| {
            let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
                Vec::new(),
                flate2::Compression::fast(),
            ));
            fn add_file(
                builder: &mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>,
                path: &str,
                body: &[u8],
            ) {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, path, body).unwrap();
            }
            add_file(
                &mut builder,
                "package.json",
                br#"{"name":"demo","version":"1","entry":"lib/real.so"}"#,
            );
            // The symlink comes first, the file it names second.
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_path("lib/alias.so").unwrap();
            header.set_link_name("real.so").unwrap();
            header.set_cksum();
            builder.append(&header, std::io::empty()).unwrap();
            add_file(&mut builder, "lib/real.so", b"\x7fELF");
            let bundle = builder.into_inner().unwrap().finish().unwrap();
            install_bytes(&bundle).expect("a link before its target installs");
            let dir = packages_root().join("demo");
            assert_eq!(
                std::fs::read(dir.join("lib/alias.so")).expect("the link resolves"),
                b"\x7fELF"
            );
        });
    }

    /// A link may point at another link (`a -> b -> c`). On a platform without
    /// symlinks the fallback *copies* the target, so the copy needs its source
    /// to exist — for a chain that means `c` before `b` before `a`, whatever
    /// order the archive lists them in.
    #[test]
    fn a_chain_of_links_installs() {
        with_temp_root(|| {
            let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
                Vec::new(),
                flate2::Compression::fast(),
            ));
            fn add_file(
                builder: &mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>,
                path: &str,
                body: &[u8],
            ) {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, path, body).unwrap();
            }
            fn add_link(
                builder: &mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>,
                path: &str,
                target: &str,
            ) {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                header.set_mode(0o777);
                header.set_path(path).unwrap();
                header.set_link_name(target).unwrap();
                header.set_cksum();
                builder.append(&header, std::io::empty()).unwrap();
            }
            add_file(
                &mut builder,
                "package.json",
                br#"{"name":"demo","version":"1","entry":"lib/c.so"}"#,
            );
            // The chain is listed in the *worst* order: a points at b, which
            // points at c, and c is the real file.
            add_link(&mut builder, "lib/a.so", "b.so");
            add_link(&mut builder, "lib/b.so", "c.so");
            add_file(&mut builder, "lib/c.so", b"\x7fELF");
            let bundle = builder.into_inner().unwrap().finish().unwrap();

            install_bytes(&bundle).expect("a chain of links installs");
            let dir = packages_root().join("demo");
            assert_eq!(
                std::fs::read(dir.join("lib/a.so")).expect("the chain resolves"),
                b"\x7fELF"
            );
            assert_eq!(
                std::fs::read(dir.join("lib/b.so")).expect("the chain resolves"),
                b"\x7fELF"
            );
        });
    }

    /// tar writes a hard-link entry whenever two upstream files share an inode,
    /// so refusing that entry type would make a legitimate bundle uninstallable
    /// rather than safer. The source is archive-root-relative (unlike a
    /// symlink's target, which is relative to its own directory).
    /// The library path must not grow on every refresh.
    ///
    /// Reading the current value back and appending it would append the
    /// *previous result* — which already contains this function's own
    /// directories — so the variable doubled on every install and uninstall.
    #[test]
    fn refreshing_the_library_path_does_not_grow_it() {
        with_temp_root(|| {
            // A package that ships a `.libs` directory is what makes the
            // refresh produce anything at all.
            let libs = packages_root().join("demo/lib/python/.libs");
            std::fs::create_dir_all(&libs).unwrap();

            refresh_native_library_path();
            let first = atomcode_capabilities::process_env::get("LD_LIBRARY_PATH")
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            assert!(first.contains(".libs"), "{first}");

            refresh_native_library_path();
            refresh_native_library_path();
            let third = atomcode_capabilities::process_env::get("LD_LIBRARY_PATH")
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            assert_eq!(
                first, third,
                "the library path must be stable across refreshes"
            );
            // The process environment stays untouched: `set_var` on a live
            // thread pool races every `Command::spawn` that reads it.
            assert!(
                std::env::var_os("LD_LIBRARY_PATH")
                    .is_none_or(|value| !value.to_string_lossy().contains(".libs")),
                "the refresh must not write the process environment",
            );
        });
    }

    #[test]
    fn a_hard_link_entry_is_installed_as_a_link() {
        with_temp_root(|| {
            let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
                Vec::new(),
                flate2::Compression::fast(),
            ));
            let mut add = |path: &str, body: &[u8]| {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, path, body).unwrap();
            };
            add(
                "package.json",
                br#"{"name":"demo","version":"1","entry":"lib/demo.so"}"#,
            );
            add("lib/demo.so", b"\x7fELF");
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Link);
            header.set_size(0);
            header.set_mode(0o644);
            header.set_path("lib/alias.so").unwrap();
            header.set_link_name("lib/demo.so").unwrap();
            header.set_cksum();
            builder.append(&header, std::io::empty()).unwrap();
            let bundle = builder.into_inner().unwrap().finish().unwrap();

            install_bytes(&bundle).expect("a hard-link entry installs");
            let dir = packages_root().join("demo");
            assert_eq!(
                std::fs::read(dir.join("lib/alias.so")).expect("the link exists"),
                b"\x7fELF"
            );
        });
    }

    /// A bundle without a digest is refused.
    ///
    /// A package is not inert data: `pluginhost` dlopens its `entry` into the
    /// **host process**, so installing one is giving that bundle the ability to
    /// run inside the agent. Without a digest there is nothing tying the bytes
    /// to the catalog that advertised them, and the route takes both a URL and
    /// a local path — either could be anything.
    #[test]
    fn a_bundle_without_a_digest_is_refused() {
        let request = InstallRequest {
            url: None,
            _allow_http: false,
            path: Some("/tmp/whatever.tar.gz".to_string()),
            sha256: None,
        };
        let error = required_digest(&request).expect_err("a missing digest must be refused");
        assert!(error.contains("sha256"), "{error}");

        // Present but blank is the same as missing.
        let blank = InstallRequest {
            url: None,
            _allow_http: false,
            path: Some("/tmp/whatever.tar.gz".to_string()),
            sha256: Some("   ".to_string()),
        };
        assert!(required_digest(&blank).is_err());
    }

    /// A digest that is present is used as it is.
    #[test]
    fn a_bundle_with_a_digest_keeps_it() {
        let request = InstallRequest {
            url: None,
            _allow_http: false,
            path: Some("/tmp/whatever.tar.gz".to_string()),
            sha256: Some("  abc123  ".to_string()),
        };
        assert_eq!(required_digest(&request).as_deref(), Ok("abc123"));
    }

    /// The seam voice input uses for a local engine: a package declares
    /// `"transcribe": true` and becomes the thing audio is handed to.
    ///
    /// Three properties matter and none of them are visible from the manifest
    /// alone, so they are pinned here: a package that does not declare it must not
    /// be mistaken for an engine (every compiler plugin would otherwise qualify),
    /// a package that declares it but ships no `entry` cannot run at all, and two
    /// engines must not make the answer flap between requests.
    #[test]
    fn a_package_that_declares_transcription_is_the_local_engine() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name: &str, body: &str| {
            let package = root.join(name);
            std::fs::create_dir_all(&package).unwrap();
            std::fs::write(package.join("package.json"), body).unwrap();
        };

        assert_eq!(
            transcription_package_under(root),
            None,
            "an empty root has no engine"
        );

        // A compiler plugin is a package too, and must not answer here.
        write(
            "clang",
            r#"{"name":"clang","version":"1.0","entry":"lib/clang.so"}"#,
        );
        assert_eq!(transcription_package_under(root), None);

        write(
            "whisper-b",
            r#"{"name":"whisper-b","version":"1.0","entry":"lib/wb.so","transcribe":true}"#,
        );
        assert_eq!(
            transcription_package_under(root).as_deref(),
            Some("whisper-b")
        );

        // Declared but unloadable (no entry): offering it would be a button that
        // always fails, so it is skipped even though it claims the capability.
        write(
            "whisper-a",
            r#"{"name":"whisper-a","version":"1.0","entry":"","transcribe":true}"#,
        );
        assert_eq!(
            transcription_package_under(root).as_deref(),
            Some("whisper-b")
        );

        // Two usable engines: the alphabetically first answers, always.
        write(
            "whisper-c",
            r#"{"name":"whisper-c","version":"1.0","entry":"lib/wc.so","transcribe":true}"#,
        );
        assert_eq!(
            transcription_package_under(root).as_deref(),
            Some("whisper-b")
        );
        write(
            "whisper-b",
            r#"{"name":"whisper-b","version":"1.1","entry":"lib/wb.so","transcribe":true}"#,
        );
        assert_eq!(
            transcription_package_under(root).as_deref(),
            Some("whisper-b")
        );
    }

    #[test]
    fn aliases_appear_in_the_record() {
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"cpython","version":"3.12","entry":"lib/demo.so","aliases":["pycp"]}"#,
                &[("lib/demo.so", b"\x7fELF")],
            );
            let record = install_bytes(&bundle).unwrap();
            assert_eq!(record.commands, vec!["cpython", "pycp"]);
        });
    }

    #[test]
    fn a_data_only_package_installs_without_owning_a_command() {
        // C headers, examples, docs: files with nothing to run. An empty `entry`
        // is how a bundle says so, and it must not produce a bin link — a command
        // whose only possible outcome is failing inside pluginhost is worse than
        // no command at all.
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"cheaders","version":"1.0.0"}"#,
                &[("include/stdio.h", b"/* header */")],
            );
            let record = install_bytes(&bundle).unwrap();
            assert!(record.commands.is_empty(), "{:?}", record.commands);
            assert!(record.entry.is_empty(), "{:?}", record.entry);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_python_payload_is_linked_into_python_packages_and_unlinked_with_it() {
        // A wheel's payload is exposed by symlink, not by copy: one copy on disk,
        // and removing the package removes exactly its own names. Unix-only
        // because the whole mechanism is symlinks.
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"numpy","version":"1.26.2","python_packages":"lib/python"}"#,
                &[
                    ("lib/python/numpy/__init__.py", b"# numpy"),
                    ("lib/python/numpy-1.26.2.dist-info/METADATA", b"Name: numpy"),
                ],
            );
            let record = install_bytes(&bundle).unwrap();
            // Data-like: no command name, but it does put something on PYTHONPATH.
            assert!(record.commands.is_empty(), "{:?}", record.commands);

            let product = packages_root().parent().unwrap().to_path_buf();
            let linked = product.join("python-packages").join("numpy");
            assert!(
                linked.exists(),
                "numpy must be reachable from python-packages"
            );

            remove("numpy").unwrap();
            assert!(!linked.exists(), "the link must go with its package");
        });
    }

    #[test]
    fn declared_data_dirs_are_leftovers_only_after_the_owner_is_removed() {
        // A runtime keeps `python-packages` outside its own tree so libraries
        // survive an update. The flip side: removing the runtime leaves them
        // behind, and nothing on disk then says who they belonged to. The
        // registry written at install time is what makes them reportable.
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"cpython","version":"3.12","entry":"lib/demo.so","aliases":["python3"],"data_dirs":["python-packages"]}"#,
                &[("lib/demo.so", b"\x7fELF")],
            );
            install_bytes(&bundle).unwrap();

            let product = packages_root().parent().unwrap().to_path_buf();
            let shared = product.join("python-packages");
            std::fs::create_dir_all(&shared).unwrap();
            std::fs::write(shared.join("lib.py"), b"payload").unwrap();

            // Owner installed: the directory is live, not a leftover.
            assert!(runtime_leftovers().is_empty());

            remove("cpython").unwrap();
            let leftovers = runtime_leftovers();
            assert_eq!(leftovers.len(), 1);
            assert_eq!(leftovers[0].package, "cpython");
            assert_eq!(leftovers[0].name, "python-packages");
            assert!(leftovers[0].bytes > 0);
        });
    }

    #[test]
    fn an_escaping_data_dir_is_refused() {
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"demo","version":"1","entry":"lib/demo.so","data_dirs":["../escape"]}"#,
                &[("lib/demo.so", b"\x7fELF")],
            );
            let error = install_bytes(&bundle).unwrap_err();
            assert!(error.contains("data dir must be"), "{error}");
        });
    }

    #[test]
    fn an_invalid_alias_is_refused() {
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"demo","version":"1","entry":"lib/demo.so","aliases":["../evil"]}"#,
                &[("lib/demo.so", b"\x7fELF")],
            );
            let error = install_bytes(&bundle).unwrap_err();
            assert!(error.contains("alias must be"), "{error}");
        });
    }

    /// A `links` target becomes a directory link in the **product** directory,
    /// so it may not point out of the package.
    ///
    /// The name is limited to one path segment, but the target was not checked
    /// at all: `../../..` would put a link to anywhere on the device into the
    /// directory that holds `bin`, `sessions` and `python-packages`.
    #[test]
    fn a_link_target_may_not_escape_the_package() {
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"demo","version":"1","entry":"","links":{"foo":"../../../etc"}}"#,
                &[("lib/demo.so", b"\x7fELF")],
            );
            let error = install_bytes(&bundle).unwrap_err();
            assert!(error.contains("link target must be"), "{error}");
        });
    }

    /// An empty target is the package root, and that is how `clang-sysroot`
    /// and `node-lib` expose their whole tree.
    #[cfg(unix)]
    #[test]
    fn a_link_target_may_be_the_package_root() {
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"clang-sysroot","version":"21","entry":"","links":{"clang":""}}"#,
                &[("usr/include/stdio.h", b"")],
            );
            install_bytes(&bundle).expect("an empty link target is the package root");
        });
    }

    // A package may claim a command name, but never one the host already
    // provides — installing would otherwise shadow `git` with an interpreter.
    #[test]
    fn a_command_name_already_taken_is_refused() {
        with_temp_root(|| {
            let bin = bin_dir();
            std::fs::create_dir_all(&bin).unwrap();
            // The launcher must look present for name checking to run at all.
            std::fs::write(bin.join("pluginhost"), b"stub").unwrap();
            // A real file the host owns: the name is not on the reserved list, so
            // this exercises the "cannot be restored" refusal rather than that one.
            std::fs::write(bin.join("demo-tool"), b"stub").unwrap();

            let bundle = bundle_with(
                r#"{"name":"demo","version":"1","entry":"lib/demo.so","aliases":["demo-tool"]}"#,
                &[("lib/demo.so", b"\x7fELF")],
            );
            let error = install_bytes(&bundle).unwrap_err();
            assert!(error.contains("already exists"), "{error}");
        });
    }

    /// 明文包体是显式选择：摘要与包体同路，而装进去的是会 dlopen 进 agent 的代码。
    #[test]
    fn a_plaintext_bundle_url_needs_an_explicit_opt_in() {
        assert!(checked_bundle_url("https://example.test/p.tar.gz", false).is_ok());
        assert!(checked_bundle_url("http://example.test/p.tar.gz", false).is_err());
        assert!(checked_bundle_url("http://example.test/p.tar.gz", true).is_ok());
        assert!(checked_bundle_url("ftp://example.test/p.tar.gz", true).is_err());
        assert!(checked_bundle_url("file:///tmp/p.tar.gz", false).is_err());
    }

    /// 请求体里的 `allow_http` 不能替运维做决定：调用方是页面，页面若能给自己
    /// 的明文源开门，必填摘要就失去意义（摘要与包体同路）。
    #[test]
    fn a_request_cannot_authorize_its_own_plaintext_source() {
        let request: InstallRequest = serde_json::from_value(serde_json::json!({
            "url": "http://example.test/p.tar.gz",
            "sha256": "00".repeat(32),
            "allow_http": true,
        }))
        .unwrap();
        assert!(!plaintext_for_install(&request, false));
        assert!(plaintext_for_install(&request, true));

        // The legacy field remains optional and strictly boolean.
        assert!(serde_json::from_str::<InstallRequest>("{}").is_ok());
        assert!(serde_json::from_str::<InstallRequest>(r#"{"allow_http":"true"}"#).is_err());
    }

    /// 本地包体不能是链接：校验的和装上的必须是同一个文件。
    #[cfg(unix)]
    #[test]
    fn a_symlinked_bundle_path_is_refused() {
        let work = tempfile::tempdir().unwrap();
        let real = work.path().join("real.tar.gz");
        std::fs::write(&real, b"not really a bundle").unwrap();
        let link = work.path().join("link.tar.gz");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(read_bundle_file(&real.display().to_string()).is_ok());
        let error = read_bundle_file(&link.display().to_string()).unwrap_err();
        assert!(error.contains("is a link"), "{error}");
    }

    // The host's own commands cannot be taken over at all: `<product>/bin` is on
    // `PATH`, so a package claiming `git` would receive the agent's git calls.
    //
    // The list is registered by the host, so the test registers it too — that
    // is the contract: whatever the host reserves is off limits.
    #[cfg(unix)]
    #[test]
    fn a_host_command_name_is_never_taken_over() {
        with_temp_root(|| {
            let bin = bin_dir();
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join("pluginhost"), b"stub").unwrap();
            std::fs::write(bin.join("git"), b"stub").unwrap();
            reserve_commands(["git"]);

            let bundle = bundle_with(
                r#"{"name":"git","version":"1","entry":"lib/demo.so"}"#,
                &[("lib/demo.so", b"\x7fELF")],
            );
            let error = install_bytes(&bundle).unwrap_err();
            assert!(error.contains("cannot be taken over"), "{error}");
        });
    }

    /// A name the host did **not** reserve stays takeable.
    ///
    /// The CPython package exists to provide `python3`, and the node package
    /// to provide `node`: refusing those would make them uninstallable. The
    /// host decides which is which, and the daemon only enforces that.
    #[cfg(unix)]
    #[test]
    fn a_runtime_name_the_host_did_not_reserve_stays_takeable() {
        with_temp_root(|| {
            let bin = bin_dir();
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join("pluginhost"), b"stub").unwrap();

            let bundle = bundle_with(
                r#"{"name":"cpython","version":"1","entry":"lib/demo.so","aliases":["python3"]}"#,
                &[("lib/demo.so", b"\x7fELF")],
            );
            install_bytes(&bundle).expect("python3 stays available to a runtime package");
        });
    }

    #[cfg(unix)]
    #[test]
    fn installing_links_the_command_and_removing_takes_it_away() {
        with_temp_root(|| {
            let bin = bin_dir();
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join("pluginhost"), b"stub").unwrap();

            let bundle = bundle_with(
                r#"{"name":"cpython","version":"3","entry":"lib/demo.so","aliases":["pycp"]}"#,
                &[("lib/demo.so", b"\x7fELF")],
            );
            install_bytes(&bundle).unwrap();

            for name in ["cpython", "pycp"] {
                let link = bin.join(name);
                let target = std::fs::read_link(&link).unwrap();
                assert_eq!(
                    target,
                    Path::new("pluginhost"),
                    "`{name}` runs the launcher"
                );
            }

            assert!(remove("cpython").unwrap());
            for name in ["cpython", "pycp"] {
                assert!(
                    std::fs::symlink_metadata(bin.join(name)).is_err(),
                    "`{name}` must be gone after uninstall"
                );
            }
        });
    }

    // A client that walks away cancels the install. Nothing may be left behind:
    // a half-unpacked staging directory is worse than no install at all.
    #[test]
    fn cancelling_mid_install_leaves_nothing_behind() {
        with_temp_root(|| {
            let files: Vec<(&str, &[u8])> =
                (0..401).map(|_| ("lib/demo.so", b"x" as &[u8])).collect();
            // One entry is enough to reach the first stage report (every 200).
            let bundle = bundle_with(MANIFEST, &files[..1]);
            let error = install_bytes_with(&bundle, &mut |_| false).unwrap_err();
            assert!(error.contains("cancelled"), "{error}");

            let root = packages_root();
            let leftovers: Vec<_> = std::fs::read_dir(&root)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.file_name().to_string_lossy().to_string())
                        .collect()
                })
                .unwrap_or_default();
            assert!(
                leftovers.iter().all(|name| !name.starts_with(".staging-")),
                "staging left behind: {leftovers:?}"
            );
            assert!(scan().unwrap().is_empty(), "nothing may be installed");
        });
    }

    fn bundle_v1() -> Vec<u8> {
        bundle_with(
            r#"{"name":"demo","version":"1.0","entry":"lib/demo.so"}"#,
            &[("lib/demo.so", b"one")],
        )
    }

    fn bundle_v2() -> Vec<u8> {
        bundle_with(
            r#"{"name":"demo","version":"2.0","entry":"lib/demo.so"}"#,
            &[("lib/demo.so", b"two")],
        )
    }

    // An upgrade must stay undoable: the whole point of keeping one generation
    // is that a version which installs fine can still turn out to be wrong.
    fn manifest_with_requires(requires: Vec<String>) -> Manifest {
        Manifest {
            name: "clang".into(),
            version: "1.0".into(),
            description: String::new(),
            entry: String::new(),
            symbol: "plugin_main".into(),
            aliases: Vec::new(),
            data_dirs: Vec::new(),
            python_packages: String::new(),
            links: std::collections::BTreeMap::new(),
            requires,
            transcribe: false,
            preload: Vec::new(),
            digests: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn a_package_cannot_require_itself_or_name_something_that_is_not_a_package() {
        assert!(
            validate_manifest(&manifest_with_requires(vec!["clang".into()]))
                .unwrap_err()
                .contains("requires itself")
        );
        assert!(
            validate_manifest(&manifest_with_requires(vec!["../etc".into()]))
                .unwrap_err()
                .contains("package name")
        );
        assert!(validate_manifest(&manifest_with_requires(vec![
            "clang-data".into(),
            "clang-data".into()
        ]))
        .unwrap_err()
        .contains("twice"));
        validate_manifest(&manifest_with_requires(vec!["clang-data".into()]))
            .expect("a plain requirement is valid");
    }

    /// A provider and the data bundle it needs are separate packages. Installing
    /// only the provider used to land as "installed" and then fail at the first
    /// lookup; the requirement is now checked before anything is moved.
    #[test]
    fn installing_without_the_declared_dependency_is_refused_and_named() {
        with_temp_root(|| {
            let provider = bundle_with(
                r#"{"name":"clang","version":"1.0","entry":"lib/clang.so","requires":["clang-data"]}"#,
                &[("lib/clang.so", b"binary")],
            );
            let error = install_bytes(&provider).unwrap_err();
            assert!(error.contains("clang-data"), "{error}");
            assert!(
                scan().unwrap().is_empty(),
                "a refused install leaves nothing behind"
            );
        });
    }

    #[test]
    fn an_installed_dependency_satisfies_the_requirement_and_its_removal_is_reported() {
        with_temp_root(|| {
            install_bytes(&bundle_with(
                r#"{"name":"clang-data","version":"1.0"}"#,
                &[("lib/include/stdio.h", b"#define X 1")],
            ))
            .unwrap();

            let record = install_bytes(&bundle_with(
                r#"{"name":"clang","version":"1.0","entry":"lib/clang.so","requires":["clang-data"]}"#,
                &[("lib/clang.so", b"binary")],
            ))
            .unwrap();
            assert_eq!(record.requires, vec!["clang-data".to_string()]);
            assert!(record.missing_requires.is_empty());

            // The gap is reported, not hidden: the package stays installed, and
            // the panel can say which dependency went away.
            remove("clang-data").unwrap();
            let clang = scan()
                .unwrap()
                .into_iter()
                .find(|package| package.name == "clang")
                .expect("clang is still installed");
            assert_eq!(clang.missing_requires, vec!["clang-data".to_string()]);
        });
    }

    /// An upgrade that fails while linking must not behave like an uninstall.
    ///
    /// The old tree has already been moved to `.previous-*` at that point, so dropping
    /// the new one leaves nothing at the install path — and `rollback` needs a
    /// destination. Reproduced by a reviewer: after a failed upgrade the previous
    /// version was unusable too.
    #[test]
    fn a_failed_upgrade_keeps_the_installed_version_usable() {
        with_temp_root(|| {
            install_bytes(&bundle_v1()).unwrap();
            // The new version claims a data link whose target is not in the bundle,
            // so linking fails *after* the old tree was moved aside.
            let broken = bundle_with(
                r#"{"name":"demo","version":"2.0","entry":"lib/demo.so","links":{"probe-share":"share"}}"#,
                &[("lib/demo.so", b"two")],
            );
            let error = install_bytes(&broken).unwrap_err();
            assert!(error.contains("link target is missing"), "{error}");

            // The previous version is back at the install path, intact.
            assert_eq!(
                std::fs::read(packages_root().join("demo/lib/demo.so")).unwrap(),
                b"one",
                "the installed version was restored"
            );
            let records = scan().unwrap();
            assert_eq!(records.len(), 1, "{records:?}");
            assert_eq!(records[0].version, "1.0");
        });
    }

    #[test]
    fn an_upgrade_keeps_the_previous_version_and_rollback_restores_it() {
        with_temp_root(|| {
            install_bytes(&bundle_v1()).unwrap();
            let record = install_bytes(&bundle_v2()).unwrap();
            assert_eq!(record.version, "2.0");
            assert_eq!(
                record.previous_version.as_deref(),
                Some("1.0"),
                "the replaced version is kept"
            );
            assert_eq!(
                std::fs::read(packages_root().join("demo/lib/demo.so")).unwrap(),
                b"two"
            );

            let rolled = rollback("demo").unwrap();
            assert_eq!(rolled.version, "1.0");
            assert_eq!(
                rolled.previous_version.as_deref(),
                Some("2.0"),
                "a rollback is itself undoable"
            );
            assert_eq!(
                std::fs::read(packages_root().join("demo/lib/demo.so")).unwrap(),
                b"one",
                "the old library really is back on disk"
            );
            // Still exactly one installed package: the swap must not look like
            // two entries to `scan`.
            assert_eq!(scan().unwrap().len(), 1);
        });
    }

    #[test]
    fn rollback_without_a_previous_version_is_refused() {
        with_temp_root(|| {
            install_bytes(&bundle_v1()).unwrap();
            let error = rollback("demo").unwrap_err();
            assert!(error.contains("no previous version"), "{error}");
        });
    }

    #[test]
    fn rollback_of_something_not_installed_is_refused() {
        with_temp_root(|| {
            let error = rollback("demo").unwrap_err();
            assert!(error.contains("not installed"), "{error}");
        });
    }

    #[test]
    fn uninstalling_removes_both_generations() {
        with_temp_root(|| {
            install_bytes(&bundle_v1()).unwrap();
            install_bytes(&bundle_v2()).unwrap();
            assert!(remove("demo").unwrap());
            let leftovers: Vec<String> = std::fs::read_dir(packages_root())
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.file_name().to_string_lossy().to_string())
                        .collect()
                })
                .unwrap_or_default();
            assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
        });
    }

    // A new version may stop claiming a command name; its link has to go, or
    // the command survives as a link that resolves to nothing.
    #[cfg(unix)]
    #[test]
    fn an_upgrade_drops_a_command_name_it_no_longer_claims() {
        with_temp_root(|| {
            let bin = bin_dir();
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join("pluginhost"), b"stub").unwrap();

            let with_alias = bundle_with(
                r#"{"name":"demo","version":"1.0","entry":"lib/demo.so","aliases":["demo-old"]}"#,
                &[("lib/demo.so", b"one")],
            );
            install_bytes(&with_alias).unwrap();
            assert!(std::fs::symlink_metadata(bin.join("demo-old")).is_ok());

            // 2.0 drops the alias.
            install_bytes(&bundle_v2()).unwrap();
            assert!(
                std::fs::symlink_metadata(bin.join("demo-old")).is_err(),
                "the dropped command name must not linger"
            );
            assert!(std::fs::symlink_metadata(bin.join("demo")).is_ok());
        });
    }

    // The motivating case: a CPython package declares `python3`, takes the name
    // over from the bundled interpreter, and gives it back when removed.
    #[cfg(unix)]
    #[test]
    fn taking_over_a_host_command_restores_it_on_uninstall() {
        with_temp_root(|| {
            let bin = bin_dir();
            std::fs::create_dir_all(&bin).unwrap();
            // Android links both commands into nativeLibraryDir. The launcher
            // still points there while the package owns the python3 link.
            let lib = bin.parent().unwrap().join("fakelib");
            std::fs::create_dir_all(&lib).unwrap();
            std::fs::write(lib.join("libpluginhost.so"), b"stub").unwrap();
            std::os::unix::fs::symlink(lib.join("libpluginhost.so"), bin.join("pluginhost"))
                .unwrap();
            std::fs::write(lib.join("libpython3.so"), b"stub").unwrap();
            std::os::unix::fs::symlink(lib.join("libpython3.so"), bin.join("python3")).unwrap();

            let bundle = bundle_with(
                r#"{"name":"cpython","version":"3","entry":"lib/demo.so","aliases":["python3"]}"#,
                &[("lib/demo.so", b"elf")],
            );
            install_bytes(&bundle).unwrap();

            assert_eq!(
                std::fs::read_link(bin.join("python3")).unwrap(),
                Path::new("pluginhost"),
                "the package owns the name now"
            );
            let record = recorded_override("python3").expect("the takeover is written down");
            assert_eq!(
                record.base, "libpython3.so",
                "what it displaced is recorded"
            );
            assert_eq!(
                record.owner.as_deref(),
                Some("cpython"),
                "and who took it over"
            );

            assert!(remove("cpython").unwrap());
            assert_eq!(
                std::fs::read_link(bin.join("python3")).unwrap(),
                lib.join("libpython3.so"),
                "the host link comes back"
            );
            assert!(
                recorded_override("python3").is_none(),
                "the note is dropped once it has been used"
            );
        });
    }

    // An app update moves the library directory; the restore must resolve the
    // recorded basename against wherever the host's links point NOW.
    #[cfg(unix)]
    #[test]
    fn a_restore_follows_the_library_directory_after_a_move() {
        with_temp_root(|| {
            let bin = bin_dir();
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join("pluginhost"), b"stub").unwrap();
            let old_lib = bin.parent().unwrap().join("lib-old");
            std::fs::create_dir_all(&old_lib).unwrap();
            std::fs::write(old_lib.join("libpython3.so"), b"stub").unwrap();
            std::os::unix::fs::symlink(old_lib.join("libpython3.so"), bin.join("python3")).unwrap();

            let bundle = bundle_with(
                r#"{"name":"cpython","version":"3","entry":"lib/demo.so","aliases":["python3"]}"#,
                &[("lib/demo.so", b"elf")],
            );
            install_bytes(&bundle).unwrap();

            // The app updates: another host link now points at a new directory.
            let new_lib = bin.parent().unwrap().join("lib-new");
            std::fs::create_dir_all(&new_lib).unwrap();
            std::fs::write(new_lib.join("libpython3.so"), b"stub").unwrap();
            std::fs::write(new_lib.join("libgit.so"), b"stub").unwrap();
            let _ = std::fs::remove_file(bin.join("git"));
            std::os::unix::fs::symlink(new_lib.join("libgit.so"), bin.join("git")).unwrap();

            assert!(remove("cpython").unwrap());
            assert_eq!(
                std::fs::read_link(bin.join("python3")).unwrap(),
                new_lib.join("libpython3.so"),
                "the stale absolute path must not be reused"
            );
        });
    }

    // Two packages claiming the same command name would share one link, and the
    // first uninstall would take the other's command down. The second install is
    // refused instead.
    #[cfg(unix)]
    #[test]
    fn a_name_another_package_took_over_is_refused() {
        with_temp_root(|| {
            let bin = bin_dir();
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join("pluginhost"), b"stub").unwrap();
            let lib = bin.parent().unwrap().join("fakelib");
            std::fs::create_dir_all(&lib).unwrap();
            std::fs::write(lib.join("libpython3.so"), b"stub").unwrap();
            std::os::unix::fs::symlink(lib.join("libpython3.so"), bin.join("python3")).unwrap();

            let first = bundle_with(
                r#"{"name":"cpython","version":"3","entry":"lib/a.so","aliases":["python3"]}"#,
                &[("lib/a.so", b"elf")],
            );
            install_bytes(&first).unwrap();

            let second = bundle_with(
                r#"{"name":"other","version":"1","entry":"lib/b.so","aliases":["python3"]}"#,
                &[("lib/b.so", b"elf")],
            );
            let error = install_bytes(&second).unwrap_err();
            assert!(
                error.contains("cpython"),
                "the refusal must name the package that holds it, got: {error}"
            );
            assert_eq!(
                std::fs::read_link(bin.join("python3")).unwrap(),
                Path::new("pluginhost"),
                "the first package keeps its command"
            );
        });
    }

    /// `packages_root()` reads the product dir from the environment, which is
    /// process-global. Tests that point it at a temp tree must not overlap, or
    /// one test's tree is silently used by another.
    fn with_temp_root<T>(f: impl FnOnce() -> T) -> T {
        let _guard = crate::atomcode_home_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // The package root comes from the product dirs, which come from the
        // environment. Point it at a throwaway tree for the duration.
        let dir = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("ATOMCODE_HOME");
        std::env::set_var("ATOMCODE_HOME", dir.path());
        let result = f();
        match previous {
            Some(value) => std::env::set_var("ATOMCODE_HOME", value),
            None => std::env::remove_var("ATOMCODE_HOME"),
        }
        result
    }

    const MANIFEST: &str =
        r#"{"name":"demo","version":"1.0","description":"d","entry":"lib/demo.so"}"#;

    /// The digests of the libraries a package loads end up in the **installed**
    /// manifest, so the loader can check the file it is about to load.
    ///
    /// The publisher does not have to declare them: they are worked out at
    /// install time, which means a package published before the field existed
    /// still installs and still ends up protected.
    #[test]
    fn the_installed_manifest_carries_the_digest_of_every_library_it_loads() {
        with_temp_root(|| {
            let bundle = bundle_with(MANIFEST, &[("lib/demo.so", b"\x7fELF")]);
            install_bytes(&bundle).expect("installs");

            let installed =
                read_manifest(&packages_root().join("demo")).expect("installed manifest");
            let digest = installed
                .digests
                .get("lib/demo.so")
                .expect("the entry library has a digest");
            assert_eq!(digest.len(), 64, "a sha256 is 64 hex characters");
            assert_eq!(digest, &sha256_hex(b"\x7fELF"), "and it is the file's own");
        });
    }

    /// A publisher that declares a digest is held to it: a mismatch means the
    /// file is not the one the catalog described.
    #[test]
    fn a_declared_digest_that_does_not_match_the_file_refuses_the_install() {
        with_temp_root(|| {
            let manifest = r#"{"name":"demo","version":"1.0","entry":"lib/demo.so",
                "digests":{"lib/demo.so":"0000000000000000000000000000000000000000000000000000000000000000"}}"#;
            let bundle = bundle_with(manifest, &[("lib/demo.so", b"\x7fELF")]);
            let error = install_bytes(&bundle).expect_err("a mismatch refuses the install");
            assert!(error.contains("digest mismatch"), "{error}");
        });
    }

    /// A digest for a library the package never loads is a mistake worth
    /// reporting: it says the publisher expected something to run that will
    /// not run.
    #[test]
    fn a_digest_for_a_library_that_is_not_loaded_is_refused() {
        let manifest = manifest_with_requires(vec![]);
        let mut manifest = manifest;
        manifest.digests.insert(
            "lib/not-loaded.so".into(),
            "0000000000000000000000000000000000000000000000000000000000000000".into(),
        );
        let error = validate_manifest(&manifest).expect_err("refuses the extra digest");
        assert!(error.contains("does not load"), "{error}");
    }

    /// A malformed digest is refused rather than ignored — a digest that is
    /// not a digest cannot be compared with anything.
    #[test]
    fn a_malformed_digest_is_refused() {
        let mut manifest = manifest_with_requires(vec![]);
        manifest
            .digests
            .insert("lib/demo.so".into(), "not-a-digest".into());
        let error = validate_manifest(&manifest).expect_err("refuses the malformed digest");
        assert!(error.contains("64 lowercase hex"), "{error}");
    }

    /// The preloaded libraries are code execution exactly as much as the entry
    /// one is — CPython's interpreter reaches the process's global scope
    /// through them — so they are measured and recorded too.
    #[test]
    fn the_preloaded_libraries_are_measured_too() {
        with_temp_root(|| {
            let manifest = r#"{"name":"demo","version":"1.0","entry":"lib/demo.so",
                "preload":["lib/libpython.so"]}"#;
            let bundle = bundle_with(
                manifest,
                &[("lib/demo.so", b"\x7fELF"), ("lib/libpython.so", b"\x7fPY")],
            );
            install_bytes(&bundle).expect("installs");

            let installed =
                read_manifest(&packages_root().join("demo")).expect("installed manifest");
            assert_eq!(
                installed.digests.get("lib/libpython.so"),
                Some(&sha256_hex(b"\x7fPY")),
                "a preloaded library is measured like the entry one"
            );
        });
    }

    #[test]
    fn a_bundle_installs_lists_and_removes() {
        with_temp_root(|| {
            let bundle = bundle_with(MANIFEST, &[("lib/demo.so", b"\x7fELF")]);
            let record = install_bytes(&bundle).expect("installs");
            assert_eq!(record.name, "demo");
            assert_eq!(record.symbol, "plugin_main", "symbol defaults");
            assert!(record.size_bytes > 0);

            let listed = scan().unwrap();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].name, "demo");

            assert!(remove("demo").unwrap());
            assert!(scan().unwrap().is_empty());
            assert!(!remove("demo").unwrap(), "removing twice reports absent");
        });
    }

    #[test]
    fn installing_the_same_name_replaces_it() {
        with_temp_root(|| {
            let first = bundle_with(MANIFEST, &[("lib/demo.so", b"one")]);
            install_bytes(&first).unwrap();
            let second = bundle_with(
                r#"{"name":"demo","version":"2.0","entry":"lib/demo.so"}"#,
                &[("lib/demo.so", b"two")],
            );
            let record = install_bytes(&second).unwrap();
            assert_eq!(record.version, "2.0");
            assert_eq!(scan().unwrap().len(), 1, "still exactly one demo");
        });
    }

    #[test]
    fn a_bundle_without_a_manifest_is_refused() {
        with_temp_root(|| {
            let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
                Vec::new(),
                flate2::Compression::fast(),
            ));
            let mut header = tar::Header::new_gnu();
            header.set_size(2);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "lib/demo.so", &b"hi"[..])
                .unwrap();
            let bundle = builder.into_inner().unwrap().finish().unwrap();
            let error = install_bytes(&bundle).unwrap_err();
            assert!(error.contains("package.json"), "{error}");
        });
    }

    // A bundle that tries to write outside its directory must be refused. The
    // `tar` crate already declines to *write* such an entry, so the bundle
    // cannot even be built through its safe API — the guard that matters is the
    // unpack-side classification, tested here directly.
    #[test]
    fn paths_that_escape_are_classified_as_escapes() {
        use std::path::Path;
        for escaped in ["../escape.txt", "a/../../b", "/etc/passwd"] {
            assert!(
                matches!(classify(Path::new(escaped)), Relative::Escape),
                "{escaped} must be refused"
            );
        }
        // The archive's own root is not an escape, and normal paths stay inside.
        assert!(matches!(classify(Path::new("./")), Relative::RootDir));
        assert!(matches!(classify(Path::new(".")), Relative::RootDir));
        match classify(Path::new("./lib/demo.so")) {
            Relative::Inside(path) => assert_eq!(path, Path::new("lib/demo.so")),
            _ => panic!("a normal path must classify as Inside"),
        }
    }

    #[test]
    fn a_manifest_entry_outside_the_package_is_refused() {
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"demo","version":"1","entry":"../outside.so"}"#,
                &[("lib/demo.so", b"x")],
            );
            let error = install_bytes(&bundle).unwrap_err();
            assert!(error.contains("relative path inside"), "{error}");
        });
    }

    #[test]
    fn a_missing_entry_library_is_refused() {
        with_temp_root(|| {
            let bundle = bundle_with(MANIFEST, &[]);
            let error = install_bytes(&bundle).unwrap_err();
            assert!(error.contains("does not exist"), "{error}");
        });
    }

    #[test]
    fn a_linked_library_dir_names_the_link_itself() {
        // The rule is platform-independent even though symlinks are not: zig
        // reads `std/` *under* `$ZIG_LIB_DIR`, and the link **is** the library
        // directory. Naming a child of it points at a directory that does not
        // exist, so the variable goes unset and zig reports a missing stdlib.
        let product = Path::new("/product");
        assert_eq!(
            linked_library_dir(product, "zig"),
            Path::new("/product/zig"),
            "the variable names the link, not a child of it"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_data_package_can_link_its_own_root() {
        // `clang-sysroot` and `node-lib` declare `{"clang": ""}` / `{"node": ""}`:
        // the package root **is** the tree the consumer walks (`usr/include` and
        // `lib/clang/<ver>` for clang, `lib/node_modules/npm` for node), so the
        // link target is the package directory itself rather than a child of it.
        // If this were rejected, the launcher's `-resource-dir`/`--sysroot` and the
        // npm command line would both point at paths that do not exist.
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"clang-sysroot","version":"21","entry":"","links":{"clang":""}}"#,
                &[
                    ("usr/include/stdio.h", b""),
                    ("lib/clang/21/include/stddef.h", b""),
                ],
            );
            install_bytes(&bundle).expect("a data-only package installs");

            let product = packages_root().parent().unwrap().to_path_buf();
            let link = product.join("clang");
            assert!(
                link.join("usr/include/stdio.h").is_file(),
                "the link resolves to the package root, so headers are under it"
            );
            assert!(
                link.join("lib/clang/21/include/stddef.h").is_file(),
                "the resource directory is reached through the same link"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_data_package_links_its_directory_and_points_zig_at_it() {
        with_temp_root(|| {
            let bundle = bundle_with(
                r#"{"name":"zig-lib","version":"0.13.0","entry":"","links":{"zig":"lib"}}"#,
                &[("lib/std/std.zig", b"pub const x = 1;"), ("lib/c.zig", b"")],
            );
            install_bytes(&bundle).expect("a data-only package installs");

            let product = packages_root().parent().unwrap().to_path_buf();
            let link = product.join("zig");
            assert!(
                link.is_dir(),
                "the package links `<product>/zig` at its own library directory"
            );
            assert!(
                link.join("std").join("std.zig").is_file(),
                "the link resolves to the standard library tree, not to a parent of it"
            );

            let zig_lib = atomcode_capabilities::process_env::get("ZIG_LIB_DIR")
                .expect("zig gets its library dir");
            assert_eq!(
                Path::new(&zig_lib),
                link.as_path(),
                "ZIG_LIB_DIR names the library directory itself"
            );
            assert!(
                Path::new(&zig_lib).join("std").is_dir(),
                "zig finds std/ under the directory it was given"
            );
        });
    }

    #[test]
    fn package_names_cannot_escape_their_directory() {
        assert!(is_package_name("cpython"));
        assert!(is_package_name("python3.12"));
        assert!(is_package_name("my-pkg_1"));
        assert!(!is_package_name("../evil"));
        assert!(!is_package_name("a/b"));
        assert!(!is_package_name("a\\b"));
        assert!(!is_package_name(".."));
        assert!(!is_package_name(""));
        assert!(!is_package_name("-leading"));
    }

    #[test]
    fn the_archive_root_entry_is_skipped_not_refused() {
        with_temp_root(|| {
            // `tar -C dir -cf - .` writes a `./` entry first. Treating that as
            // an escape made every normally-packed bundle uninstallable.
            let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
                Vec::new(),
                flate2::Compression::fast(),
            ));
            let mut add = |path: &str, body: &[u8]| {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, path, body).unwrap();
            };
            add("./", b"");
            add("./package.json", MANIFEST.as_bytes());
            add("./lib/demo.so", b"\x7fELF");
            let bundle = builder.into_inner().unwrap().finish().unwrap();
            let record = install_bytes(&bundle).expect("a root entry is not an attack");
            assert_eq!(record.name, "demo");
        });
    }

    #[test]
    fn a_bad_sha256_is_refused() {
        let bytes = b"hello";
        assert!(verify_sha256(
            bytes,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        )
        .is_ok());
        let error = verify_sha256(bytes, "00").unwrap_err();
        assert!(error.contains("mismatch"), "{error}");
    }
}
