//! Start and stop the agent's HTTP front end inside the app's own process.
//!
//! # Why a listener we bind ourselves
//!
//! [`ServerOpts::prebound_listener`] exists for the TUI's in-process `/webui`,
//! and it is what makes a phone build possible: binding port `0` gives us the
//! real port *before* the server boots, so Kotlin can load the URL immediately
//! and the page's own loading state covers bootstrap. Scanning for a free fixed
//! port would race with whatever else the phone is running.
//!
//! # Why `ATOMCODE_HOME` is set here
//!
//! The product tree is the *host's* decision (see the `ProductDirs` note in
//! `AGENTS.md`): the libraries read `Config::config_dir()`, and that resolves
//! `ATOMCODE_HOME` verbatim when it is set. On Android there is no `~`, so an
//! unset variable would land the tree in the process's fallback cwd — which is
//! `/` for an app process and is not writable. The app passes its private files
//! dir in, and this is the one place that turns it into the product tree.
//!
//! # Lifecycle
//!
//! One [`AgentServer`] per process. `start` is idempotent at the JNI layer (a
//! second call returns the running URL). `stop` asks the server to close its
//! connections through [`ServerOpts::owner_shutdown`] and then drops the
//! runtime; it never touches the session log, which is already durable on disk.

use std::path::PathBuf;

use atomcode_daemon::auth_token::WebuiTokenStore;
use atomcode_daemon::{run_server, ServerOpts};

/// 会话目录覆盖：外部 daemon 与 App 指同一处，就能读到同一份历史。
const SESSIONS_ENV: &str = "ATOMCODE_SESSIONS_DIR";

/// Presence of this file in the product tree keeps sessions app-private.
///
/// The choice has to be read here (Rust) while the switch lives in the UI
/// (Kotlin), so the two are joined by a file rather than by a new JNI parameter.
/// Shared storage is readable by every app with storage access, and a session log
/// is the whole conversation — this is how a person keeps it out of there.
const SESSIONS_PRIVATE_MARKER: &str = "sessions-private";

/// The other half of the switch: "keep the log in the shared workspace".
///
/// Two markers rather than one, because the choice has two directions and the
/// default is private. A single "private" marker could only ever turn sharing
/// *off*; turning it back on would mean deleting a file that is already absent,
/// and the toggle would then say "shared" while the runtime stayed private.
const SESSIONS_SHARED_MARKER: &str = "sessions-shared";
use atomcode_telemetry::{CliOverride, SessionMode};

/// Whether this directory already contains a session log.
///
/// Used only to keep an existing history readable after the default changed: a
/// non-empty `.sessions` under the shared workspace was written by a build that
/// defaulted there, and pointing the runtime at a fresh private directory would
/// look to the person like every conversation was gone.
fn holds_sessions(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
}

/// Which directory a start will use for the session log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionsChoice {
    Private,
    Shared,
}

/// Decide the session root from the three inputs that may set it.
///
/// Pure, and deliberately so: this is the decision whose *absence* was the bug —
/// a default the switch could no longer override — and that is exactly the kind
/// only a test catches. The host layer compiles on a desktop checkout, so these
/// tests run in CI instead of on a phone.
///
/// `None` as the second value means the directory came from the environment:
/// that override outranks both markers, so nothing is recorded.
fn resolve_sessions_dir(
    data_dir: &std::path::Path,
    workspace: &std::path::Path,
    from_env: Option<std::path::PathBuf>,
) -> (std::path::PathBuf, Option<SessionsChoice>) {
    if let Some(dir) = from_env {
        return (dir, None);
    }
    let private_sessions = data_dir.join(".sessions");
    let shared_sessions = workspace.join(".sessions");
    if data_dir.join(SESSIONS_PRIVATE_MARKER).exists() {
        return (private_sessions, Some(SessionsChoice::Private));
    }
    if data_dir.join(SESSIONS_SHARED_MARKER).exists() {
        return (shared_sessions, Some(SessionsChoice::Shared));
    }
    // An older build defaulted to the shared workspace. Its log keeps being read
    // rather than silently abandoned; the switch can move it afterwards.
    if holds_sessions(&shared_sessions) {
        return (shared_sessions, Some(SessionsChoice::Shared));
    }
    (private_sessions, Some(SessionsChoice::Private))
}

/// Record the resolved choice, so the switch shows what is in force and both of
/// its directions stay reachable.
fn record_sessions_choice(data_dir: &std::path::Path, choice: SessionsChoice) {
    let (keep, stale) = match choice {
        SessionsChoice::Private => (SESSIONS_PRIVATE_MARKER, SESSIONS_SHARED_MARKER),
        SessionsChoice::Shared => (SESSIONS_SHARED_MARKER, SESSIONS_PRIVATE_MARKER),
    };
    let keep = data_dir.join(keep);
    if !keep.exists() {
        if let Some(parent) = keep.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(error) = std::fs::write(&keep, b"1") {
            tracing::warn!(path = %keep.display(), %error, "cannot record the sessions choice");
        }
    }
    let stale = data_dir.join(stale);
    match std::fs::remove_file(&stale) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        // Two markers at once make the resolver pick private while the caller
        // just recorded shared — the toggle would then lie. Say so.
        Err(error) => {
            tracing::warn!(
                path = %stale.display(),
                %error,
                "cannot remove the stale sessions marker"
            );
        }
    }
}

/// Loopback only. The phone's page is loaded by the app's own WebView; nothing
/// off-device should reach this port, and the token guards what does.
const LOOPBACK: &str = "127.0.0.1";

/// The published plugin market, seeded into a fresh install's `config.toml`.
///
/// This APK ships **no** runtime at all — every plugin (cpython, numpy, lua,
/// node, quickjs, …) is downloaded from a market on demand, and so is every
/// provider APK (bash, make/tcc, zig, clang, go, …). Without a default base the
/// plugin page opened on "market not configured" and the only way in was to know
/// this URL by hand, which is the same as having no market.
///
/// The repository carries both halves in one `market.json`: `plugins[]` for the
/// runtime packages and `helpers[]` for the provider APKs (the apps whose
/// binaries have to be `execve`d, which Android only allows from another APK's
/// `nativeLibraryDir`). That is why the default base is the plugin catalog and
/// not the provider repository: one fetch fills both the plugin list and the
/// provider rows, whose install button downloads the APK and hands it to the
/// system installer.
///
/// Seeded only when `[market] base` is absent, so a person who points it at their
/// own repository (or clears it) keeps that choice. The AtomGit **API** endpoint
/// is deliberate: the web `raw/branch/…` URL returns the SPA's HTML shell, not
/// the file (measured — see `docs/plugin-market.md`).
const DEFAULT_MARKET_BASE: &str =
    "https://api.atomgit.com/api/v5/repos/qiaoen_python/atomcode-plugins/raw";

/// What Android hands the host: where the product tree lives, where the agent
/// should start working, and where the bundled tools are installed.
#[derive(Debug, Clone)]
pub struct HostOptions {
    /// App-private directory that replaces `~/.atomcode`
    /// (`context.filesDir` from Kotlin).
    pub data_dir: PathBuf,
    /// Initial working directory for the agent — the project the person opened.
    /// Until a real directory picker lands, this can be the same app-private
    /// tree (Kotlin passes `filesDir/projects/default`).
    pub workspace: PathBuf,
    /// The APK's `nativeLibraryDir` (`applicationInfo.nativeLibraryDir`). The
    /// bundled `git` lives there because Android 10+ only allows executing
    /// binaries from that directory. `None` on a desktop build, where the
    /// platform `git` is used.
    pub native_lib_dir: Option<PathBuf>,
    /// `nativeLibraryDir`s of the provider APKs whose tools this host links in.
    ///
    /// Those APKs carry tools this one cannot: `make` and a C compiler, or `zig` —
    /// all of them *process-model* programs that spawn children, which the plugin
    /// system cannot host, because `execve` on our own data directory is forbidden
    /// (measured: exit 126 from the real app process, `docs/android-port.md` §P5.7).
    /// Android does allow executing *another* package's library directory, so a
    /// provider is only a file holder (no service, no IPC). Empty when none is
    /// installed; more than one is normal (`tools` for make/tcc, `tools.zig` for zig).
    pub helper_lib_dirs: Vec<PathBuf>,
}

impl HostOptions {
    pub fn new(data_dir: impl Into<PathBuf>, workspace: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            workspace: workspace.into(),
            native_lib_dir: None,
            helper_lib_dirs: Vec::new(),
        }
    }

    /// Point the host at the app's `nativeLibraryDir`, where the bundled git
    /// was installed (see `scripts/build-android-git.sh`).
    pub fn with_native_lib_dir(mut self, native_lib_dir: impl Into<PathBuf>) -> Self {
        self.native_lib_dir = Some(native_lib_dir.into());
        self
    }

    /// Point the host at provider library directories, whose tools are linked
    /// into `<data>/bin` (see [`crate::shims::HELPER_TOOLS`] and
    /// [`crate::shims::PROVIDER_TOOLS`]). Order matters only for reporting.
    pub fn with_helper_lib_dirs(
        mut self,
        helper_lib_dirs: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        self.helper_lib_dirs = helper_lib_dirs.into_iter().collect();
        self
    }
}

/// A running front end. Dropping it stops the server.
pub struct AgentServer {
    port: u16,
    token: String,
    shutdown: tokio::sync::watch::Sender<bool>,
    runtime: Option<tokio::runtime::Runtime>,
}

/// Whether this build can sign requests for the AtomGit gateway.
///
/// The gateway answers `ATOMCODE_SIG_MISSING` (403) to any request that carries
/// only an OAuth bearer, so a build without the signing overlay cannot talk to
/// it at all. Reporting that at start-up turns "the first turn fails with a
/// provider error" into "this build has no gateway access" — a fact the person
/// can act on instead of a puzzle.
pub fn gateway_signer_available() -> bool {
    atomcode_capabilities::provider::signer_available()
}

impl AgentServer {
    /// Bind loopback, start the daemon on it, and return once the server task is
    /// spawned. The server may still be bootstrapping (config load, MCP init);
    /// the webui shows its own loading state until it answers.
    pub fn start(options: HostOptions) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&options.data_dir)?;
        std::fs::create_dir_all(&options.workspace)?;
        // Verbatim product tree — see the module docs. Set before anything reads
        // config, which is why this happens before the runtime exists: a
        // `CodingRuntime` built later must see the same tree.
        //
        // `set_var` is not sound with other threads live, which is why the
        // daemon's own runtime knobs go through `process_env` instead (that table
        // is applied to each child at spawn). These two cannot: `HOME` is read by
        // other processes we start (`git`'s `credential.helper = store` resolves
        // `~` from it), and the sessions directory is resolved by
        // `product_dirs_from_env` inside the runtime. The precondition that makes
        // it safe is the line below `nativeStart`: a previous `AgentServer` is
        // dropped — runtime and its threads included — before we get here.
        std::env::set_var(atomcode_config::distribution::HOME_ENV, &options.data_dir);

        // Examples, before the runtime scans `<product>/skills`. The desktop has a setup
        // wizard that seeds them; a phone install has no such moment, so `/skills` used to
        // be empty and nothing showed what a skill or an MCP server looks like. Skipped
        // when the directory already exists, so an edit or a deletion sticks.
        let seeded = atomcode_capabilities::example_skills::seed_missing(
            &atomcode_config::config::Config::config_dir().join("skills"),
        );
        if !seeded.written.is_empty() {
            tracing::info!(
                skills = %seeded
                    .written
                    .iter()
                    .filter_map(|path| path.file_name().map(|name| name.to_string_lossy().to_string()))
                    .collect::<Vec<_>>()
                    .join(","),
                "example skills installed"
            );
        }

        // A callable MCP server, for the same reason: `/mcp/status` used to be empty on
        // a fresh install. The entry names `python3`, so it is only written when that
        // binary is actually in this APK — a server that can never start is worse than
        // an empty list.
        let python_available = options
            .native_lib_dir
            .as_ref()
            .is_some_and(|dir| dir.join(crate::shims::PYTHON3_LIB).exists());
        let seeded_mcp = atomcode_capabilities::example_mcp::seed_missing(
            &atomcode_config::config::Config::config_dir(),
            python_available,
        );
        if seeded_mcp.config_written {
            tracing::info!("example MCP server configured (example-tools)");
        } else if let Some(reason) = &seeded_mcp.config_skipped {
            tracing::info!(reason = %reason, "example MCP server was not configured");
        }

        // The market the runtimes come from. This APK carries none of them, so an
        // empty market is an empty phone: the plugin page had nothing to install and
        // the only route in was pasting a URL. Seeded only when `[market] base` is
        // absent — a person who chose another source, or cleared it, keeps that.
        if let Some(written) = atomcode_daemon::seed_base_if_absent(DEFAULT_MARKET_BASE) {
            tracing::info!(base = %written, "default market seeded");
        }

        // Sessions live in the product tree by default: the log is the entire
        // conversation, and shared storage is readable by every app that holds
        // storage access. `config.toml` and the keys in it stay private either
        // way — only the session log has ever been movable.
        //
        // Four things decide it, in this order — the first that applies wins:
        //  * `ATOMCODE_SESSIONS_DIR`, so a hand-started daemon (`atomcode daemon`
        //    on the device) can be pointed at the same directory and the two read
        //    *one* history;
        //  * `SESSIONS_PRIVATE_MARKER` in the product tree, which is "private"
        //    said explicitly and outranks the rules below;
        //  * `SESSIONS_SHARED_MARKER`, which is "shared" said explicitly — its own
        //    file, because the choice has two directions and the default is
        //    private, so "sharing is off" cannot be the absence of a marker;
        //  * a shared directory that **already holds** a history. A build that
        //    used to default there must not look empty after the default flipped,
        //    so an existing shared log keeps being read instead of being
        //    abandoned. Nothing is migrated: pointing the person at a different
        //    directory than the one their conversations are in is the failure
        //    this rule exists to prevent.
        //
        // Whatever is resolved is written back into the markers below, so the
        // switch shows the decision that is in force instead of a stale one.
        let from_env = std::env::var(SESSIONS_ENV)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from);
        let (sessions, choice) =
            resolve_sessions_dir(&options.data_dir, &options.workspace, from_env);
        if let Err(error) = std::fs::create_dir_all(&sessions) {
            tracing::warn!(dir = %sessions.display(), %error, "cannot create the sessions directory");
        }
        // Publish the choice where the host resolves its directories
        // (`product_dirs_from_env`), instead of pinning a process-global that would
        // move the sessions root of every runtime in this process. The directory
        // itself is in the field: "shared workspace" would be a lie once the private
        // marker has moved it into the product tree.
        std::env::set_var(SESSIONS_ENV, &sessions);
        tracing::info!(dir = %sessions.display(), "sessions root pinned");

        // Write the resolved choice back into the markers, so the switch in the
        // webui says what is actually in force. Without this the markers are only
        // ever written *by the switch*: both the default (no marker → private)
        // and the migration rule (no marker → existing shared history) would
        // leave the toggle showing "not private" while the runtime is private,
        // and "turn sharing back on" would then have nothing to turn on. Skipped
        // when the directory came from the environment: that override outranks
        // both markers, and recording it as a choice would be a lie.
        if let Some(choice) = choice {
            record_sessions_choice(&options.data_dir, choice);
        }

        // Keeping the CPU awake has to follow the runtime's turn lifecycle: a
        // poller cannot wake an already sleeping device to discover that a turn
        // began (measured — the turn stalled with the screen off). The daemon
        // fires this hook on the first turn and after the last one ends.
        #[cfg(target_os = "android")]
        atomcode_daemon::set_turn_hook(Box::new(|active| {
            crate::jni_api::notify_turn_active(active);
        }));

        // A scheduled task is the one thing nobody is waiting for, so the runtime
        // being alive is not enough: the phone kills this process whenever it likes.
        // Each sweep hands over the next due instant and Kotlin sets a system alarm;
        // when it fires, the alarm starts this service again and the sweep picks the
        // task up. Registered here, beside the turn hook, because both are "the
        // runtime knows a fact the platform needs".
        #[cfg(target_os = "android")]
        atomcode_daemon::set_wake_hook(Box::new(|at| {
            crate::jni_api::notify_schedule_wakeup(at);
        }));

        // The bundled git, before anything can ask for it. Android forbids
        // executing binaries from the data dir, so the real executable is in
        // `nativeLibraryDir` and the wrappers that `PATH` finds are shims
        // written here (see [`crate::shims`]). On a desktop build there is no
        // bundle and this is a no-op.
        // The commands the host provides as infrastructure may not be taken
        // over by a package: `<data>/bin` is on `PATH`, so a package owning
        // `git` would receive the agent's own git calls. Registered by the
        // host because only the host knows which of its commands are
        // infrastructure and which are runtimes a package exists to replace
        // (`python3`, `node`).
        atomcode_daemon::reserve_package_commands(crate::shims::infrastructure_commands());

        if let Some(native_lib_dir) = &options.native_lib_dir {
            let installed =
                crate::shims::install(native_lib_dir, &options.data_dir, &options.helper_lib_dirs);
            match &installed.git_version {
                Ok(version) => tracing::info!(
                    git = %version,
                    bin = %installed.bin_dir.display(),
                    "bundled git is available"
                ),
                Err(error) => {
                    // Two different problems, and the fix differs: one is a
                    // build that never packaged git, the other is a git that is
                    // packaged but cannot run here.
                    if native_lib_dir.join(crate::shims::GIT_LIB).is_file() {
                        tracing::warn!(
                            %error,
                            bin = %installed.bin_dir.display(),
                            "the bundled git is installed but cannot run: git-dependent features \
                             (agent `bash` git, session rewind) will fail"
                        );
                    } else {
                        tracing::warn!(
                            %error,
                            lib = %native_lib_dir.display(),
                            "no bundled git in the APK: build it with scripts/build-android-git.sh; \
                             git-dependent features will fail"
                        );
                    }
                }
            }
            // The helper APK is optional; say which of its tools are on
            // PATH so a missing `make` is explained rather than mysterious.
            if installed.helper_tools.is_empty() {
                tracing::info!(
                    "helper APK tools are unavailable (install com.atomcode.tools to get \
                     make and a C compiler)"
                );
            } else {
                tracing::info!(
                    tools = %installed.helper_tools.join(","),
                    "helper APK tools are available"
                );
            }
        }

        // Say once, at start-up, whether the gateway is reachable at all. The
        // phone build without the official overlay is a valid build — it just
        // cannot use the hosted gateway, and the person should learn that here
        // rather than from a failed turn.
        if gateway_signer_available() {
            tracing::info!("gateway signing available");
        } else {
            tracing::warn!(
                "gateway request signing is unavailable in this build: the AtomGit gateway \
                 (llm-api.atomgit.com) will reject requests. Configure a provider with its own \
                 API key, or use a build that carries the official signing overlay."
            );
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            // Two workers is deliberate: a phone core is heterogeneous (big.LITTLE)
            // and the heavy work is one agent turn plus HTTP, not a server farm.
            .worker_threads(2)
            .thread_name("atomcode-android")
            .enable_all()
            .build()?;

        let (listener, port) = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind((LOOPBACK, 0u16)).await?;
            let port = listener.local_addr()?.port();
            Ok::<_, std::io::Error>((listener, port))
        })?;

        let tokens = WebuiTokenStore::new();
        let token = tokens.mint();
        let (shutdown, _) = tokio::sync::watch::channel(false);

        let server = ServerOpts {
            host: LOOPBACK.to_string(),
            port,
            // The app owns consent and update delivery; nothing here phones home.
            cli_override: CliOverride { disabled: true },
            // The screen may be off for a long turn; the idle watchdog would kill
            // the server (and the turn) mid-work.
            idle_timeout_secs: 0,
            startup_mode: SessionMode::Webui,
            // A token store means `enforce_token = true`: the URL carries the
            // token once, the index route swaps it for an HttpOnly cookie.
            webui_tokens: Some(tokens),
            working_dir_override: Some(options.workspace.clone()),
            // No startup banner: stdout is logcat, not a person.
            quiet: true,
            prebound_listener: Some(listener),
            owner_shutdown: Some(shutdown.clone()),
            // No AtomGit relay inside the phone build; the app pairs directly.
            app_user_id: None,
            // In-process launcher: never write a daemon token file.
            daemon_token_file: None,
        };

        runtime.spawn(async move {
            if let Err(error) = run_server(server).await {
                tracing::error!(%error, "atomcode android server exited");
            }
        });

        Ok(Self {
            port,
            token,
            shutdown,
            runtime: Some(runtime),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Is this server still listening?
    ///
    /// `nativeStart` is idempotent and hands back the cached URL on an Activity
    /// recreation. That cache can outlive the server: `POST /shutdown` (or an
    /// error inside `run_server`) stops the listener while the process keeps
    /// running, and the URL then points at a port nobody serves. The WebView
    /// keeps showing the page it already loaded, so this looks like "the app is
    /// fine but nothing works" until the process dies.
    ///
    /// A loopback connect is the cheapest check that answers the real question.
    pub fn is_alive(&self) -> bool {
        port_is_listening(self.port)
    }

    /// The URL the WebView loads. Carries the one-time token, which the index
    /// route turns into an HttpOnly cookie — the same handoff a browser gets.
    pub fn url(&self) -> String {
        format!("http://{LOOPBACK}:{}/?token={}", self.port, self.token)
    }

    /// Close HTTP connections and drop the runtime. The session log is already
    /// on disk; a turn still in flight is cancelled by losing its runtime.
    pub fn stop(&mut self) {
        let _ = self.shutdown.send(true);
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Whether something accepts connections on `port` of the loopback interface.
///
/// Free-standing rather than a method so it can be asserted without standing up
/// a whole `AgentServer`.
pub fn port_is_listening(port: u16) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_millis(300)).is_ok()
}

impl Drop for AgentServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_url_carries_the_token_the_index_route_expects() {
        // A property of the string we hand Kotlin: the parameter name is the one
        // `serve_webui_index` reads (`?token=`), and the address is loopback.
        let server = AgentServer {
            port: 43210,
            token: "abc123".into(),
            shutdown: tokio::sync::watch::channel(false).0,
            runtime: None,
        };
        assert_eq!(server.url(), "http://127.0.0.1:43210/?token=abc123");
        assert!(server.url().starts_with("http://127.0.0.1:"));
    }

    /// A fresh install has no history anywhere: the log starts private.
    #[test]
    fn a_fresh_install_lands_in_the_private_tree() {
        let work = tempfile::tempdir().unwrap();
        let (data, workspace) = (work.path().join("data"), work.path().join("ws"));

        let (dir, choice) = resolve_sessions_dir(&data, &workspace, None);

        assert_eq!(dir, data.join(".sessions"));
        assert_eq!(choice, Some(SessionsChoice::Private));
    }

    /// The switch's "on" direction, written by the Kotlin side.
    #[test]
    fn the_private_marker_keeps_the_log_private() {
        let work = tempfile::tempdir().unwrap();
        let (data, workspace) = (work.path().join("data"), work.path().join("ws"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(SESSIONS_PRIVATE_MARKER), b"1").unwrap();
        // Even a shared history from an older build yields to the explicit choice.
        std::fs::create_dir_all(workspace.join(".sessions")).unwrap();
        std::fs::write(workspace.join(".sessions/old.events"), b"{}").unwrap();

        let (dir, choice) = resolve_sessions_dir(&data, &workspace, None);

        assert_eq!(dir, data.join(".sessions"));
        assert_eq!(choice, Some(SessionsChoice::Private));
    }

    /// The bug this pair of markers exists for: turning sharing back *on* has to
    /// be its own state, not "the private marker is gone".
    #[test]
    fn the_shared_marker_puts_it_back_in_the_workspace() {
        let work = tempfile::tempdir().unwrap();
        let (data, workspace) = (work.path().join("data"), work.path().join("ws"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(SESSIONS_SHARED_MARKER), b"1").unwrap();

        let (dir, choice) = resolve_sessions_dir(&data, &workspace, None);

        assert_eq!(dir, workspace.join(".sessions"));
        assert_eq!(choice, Some(SessionsChoice::Shared));
    }

    /// Upgrading a build that defaulted to shared storage must not look like the
    /// conversations were lost.
    #[test]
    fn an_existing_shared_history_keeps_being_read() {
        let work = tempfile::tempdir().unwrap();
        let (data, workspace) = (work.path().join("data"), work.path().join("ws"));
        std::fs::create_dir_all(workspace.join(".sessions")).unwrap();
        std::fs::write(workspace.join(".sessions/bucket.events"), b"{}").unwrap();

        let (dir, choice) = resolve_sessions_dir(&data, &workspace, None);

        assert_eq!(dir, workspace.join(".sessions"));
        // ... and the choice is recorded, which is what lets the switch show
        // "shared" and move it back with one tap.
        assert_eq!(choice, Some(SessionsChoice::Shared));
    }

    /// An empty shared directory is not a history.
    #[test]
    fn an_empty_shared_directory_is_not_a_history() {
        let work = tempfile::tempdir().unwrap();
        let (data, workspace) = (work.path().join("data"), work.path().join("ws"));
        std::fs::create_dir_all(workspace.join(".sessions")).unwrap();

        let (dir, _) = resolve_sessions_dir(&data, &workspace, None);

        assert_eq!(dir, data.join(".sessions"));
    }

    /// `ATOMCODE_SESSIONS_DIR` outranks both markers and is not recorded as a
    /// choice — the hand-started daemon case.
    #[test]
    fn the_environment_override_wins_and_is_not_recorded() {
        let work = tempfile::tempdir().unwrap();
        let (data, workspace) = (work.path().join("data"), work.path().join("ws"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(SESSIONS_PRIVATE_MARKER), b"1").unwrap();
        let explicit = work.path().join("elsewhere");

        let (dir, choice) = resolve_sessions_dir(&data, &workspace, Some(explicit.clone()));

        assert_eq!(dir, explicit);
        assert_eq!(choice, None, "an override is not a choice to record");
    }

    /// Recording a choice flips both markers, so the switch never reads a state
    /// the runtime is not in.
    #[test]
    fn recording_a_choice_moves_the_marker_both_ways() {
        let work = tempfile::tempdir().unwrap();
        let data = work.path().join("data");

        record_sessions_choice(&data, SessionsChoice::Private);
        assert!(data.join(SESSIONS_PRIVATE_MARKER).exists());
        assert!(!data.join(SESSIONS_SHARED_MARKER).exists());

        record_sessions_choice(&data, SessionsChoice::Shared);
        assert!(data.join(SESSIONS_SHARED_MARKER).exists());
        assert!(!data.join(SESSIONS_PRIVATE_MARKER).exists());

        record_sessions_choice(&data, SessionsChoice::Private);
        assert!(data.join(SESSIONS_PRIVATE_MARKER).exists());
        assert!(!data.join(SESSIONS_SHARED_MARKER).exists());
    }
}
