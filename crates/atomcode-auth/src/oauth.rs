use atomcode_config::i18n::{t as pt, Msg as PMsg};
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use atomcode_telemetry::{Event, Telemetry};

/// Sanitize a user-supplied base URL: add `http://` if no scheme is present,
/// and strip trailing `/` so path concatenation never produces `//`.
fn sanitize_base_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{}", trimmed)
    };
    with_scheme.trim_end_matches('/').to_string()
}

/// Return the Platform server base URL, resolved once by
/// [`atomcode_config::endpoints::platform_server`] (deployment profile +
/// `ATOMCODE_PLATFORM_SERVER` override) and cached for the process lifetime.
/// This ensures all URL-derived functions within a single login/session flow
/// target the same server even if the env var changes mid-flight.
fn platform_base_url() -> &'static str {
    use std::sync::OnceLock;
    static BASE: OnceLock<String> = OnceLock::new();
    BASE.get_or_init(|| sanitize_base_url(atomcode_config::endpoints::platform_server()))
}

/// Platform server URLs (derived from `ATOMCODE_PLATFORM_SERVER`).
pub fn platform_broker_url() -> String {
    platform_base_url().to_string()
}
pub fn platform_login_url() -> String {
    format!("{}/auth/login", platform_base_url())
}
pub fn platform_check_url() -> String {
    format!("{}/auth/check", platform_base_url())
}
pub fn platform_token_url() -> String {
    format!("{}/auth/token", platform_base_url())
}
pub fn platform_exchange_url() -> String {
    format!("{}/oauth/exchange", platform_base_url())
}
pub fn platform_refresh_url() -> String {
    format!("{}/oauth/refresh", platform_base_url())
}

/// Path the statically linked Linux artifacts' resolver reads. musl compiles it
/// in, and there is no environment override for the nameserver list.
#[cfg(target_os = "linux")]
const RESOLVER_CONFIG: &str = "/etc/resolv.conf";

/// True when the resolver configuration musl reads cannot be opened.
///
/// musl answers from `127.0.0.1` when it cannot read `/etc/resolv.conf`. On
/// Android / Termux that file does not exist, so every lookup goes to a loopback
/// address with no resolver behind it and every connection fails.
///
/// Only Linux is asked. The path is a property of the musl resolver table in the
/// Linux artifacts; on Windows and macOS it is simply absent, which says nothing
/// about whether lookups work — reporting it as a resolver problem there would
/// point every connection failure at a file those platforms never consult.
fn resolver_config_unreadable() -> bool {
    #[cfg(target_os = "linux")]
    {
        // Open, not stat: the question is whether the resolver can read its
        // configuration, which a path that exists but cannot be opened answers
        // the same way musl's own attempt would.
        std::fs::File::open(RESOLVER_CONFIG).is_err()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Which hint to append to a connection-level login failure.
///
/// A missing resolver configuration is not a proxy difference — nothing resolves
/// at all, so the proxy knobs in the usual hint do not apply. Kept separate so
/// both branches are testable without provoking a real network failure.
fn connect_hint_message(resolver_unreadable: bool) -> atomcode_config::i18n::Msg<'static> {
    if resolver_unreadable {
        atomcode_config::i18n::Msg::NetworkConnectHintNoResolver
    } else {
        atomcode_config::i18n::Msg::NetworkConnectHint
    }
}

/// The localized network hint for a login HTTP failure, or `None` when the
/// error is not connection-level. Connect resets (e.g. Windows os error 10054)
/// and timeouts mean the endpoint was unreachable on THIS client's path while a
/// browser may still work — usually a proxy/firewall difference, unless the
/// resolver configuration itself is missing.
fn network_connect_hint(err: &reqwest::Error) -> Option<std::borrow::Cow<'static, str>> {
    if crate::http::proxy_refused(err) {
        return Some(atomcode_config::i18n::t(
            atomcode_config::i18n::Msg::LoginProxyRefused,
        ));
    }
    if err.is_connect() || err.is_timeout() {
        Some(atomcode_config::i18n::t(connect_hint_message(
            resolver_config_unreadable(),
        )))
    } else {
        None
    }
}

/// Wrap a login HTTP `send()` result with a failure context, appending the
/// network hint as INNER context (below `ctx`) when the error is
/// connect/timeout — so the display leads with `ctx` and supplements with
/// proxy guidance. Shared by the login GET/exchange calls.
fn with_login_context<T>(
    result: reqwest::Result<T>,
    ctx: impl Into<std::borrow::Cow<'static, str>>,
) -> Result<T> {
    result.map_err(|e| {
        let hint = network_connect_hint(&e);
        let mut err = anyhow::Error::new(e);
        if let Some(h) = hint {
            err = err.context(h.into_owned());
        }
        err.context(ctx.into())
    })
}

fn blocking_client() -> Result<crate::http::BrokerClient> {
    crate::http::BrokerClient::new(atomcode_config::tls::should_cap_url(platform_base_url()))
}

pub(crate) fn blocking_client_with_tls12(force_tls12: bool) -> Result<reqwest::blocking::Client> {
    Ok(crate::http::BrokerClient::new(force_tls12)?
        .client()
        .clone())
}

fn pending_invite_for_login(user_dir: &Path) -> (Option<String>, Option<uuid::Uuid>) {
    match atomcode_telemetry::pending_invite::load(user_dir) {
        Some(invite) => (Some(invite.invite_code), Some(invite.install_uuid)),
        None => (None, None),
    }
}

/// Stored authentication data
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthInfo {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub token_type: String,
    pub expires_in: Option<i64>,
    /// Unix timestamp (seconds) when this token was obtained
    #[serde(default)]
    pub created_at: i64,
    pub user: UserInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserInfo {
    pub id: String,
    pub username: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub avatar_url: Option<String>,
}

/// Minimal, internally coherent credentials needed to authenticate one gateway request.
/// The refresh token and profile fields never leave the auth owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidAuthSession {
    pub access_token: String,
    pub user_id: String,
}

// ============================================================================
// Platform API types
// ============================================================================

#[derive(Debug, Deserialize)]
struct PlatformLoginResponse {
    login_url: String,
    state: String,
}

#[derive(Debug, Deserialize)]
struct PlatformCheckResponse {
    valid: bool,
}

#[derive(Debug, Deserialize)]
struct PlatformUserInfo {
    id: String,
    username: String,
    name: Option<String>,
    email: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PlatformTokenResponse {
    access_token: String,
    token_type: String,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
    user: PlatformUserInfo,
}

// ============================================================================
// ESC-cancel support for the OAuth poll loop
// ============================================================================
//
// The poll loop in `login()` historically did `loop { http_check; sleep(2s) }`
// with no input handling — Linux/WSL users with broken `xdg-open` had no way
// to exit short of Ctrl+C (which kills the whole CLI/TUI). We now print the
// auth URL up-front for those users and accept ESC during the wait.
//
// Cooked mode (set by `suspend_for_external` in the TUI, default everywhere
// in CLI mode) line-buffers stdin — ESC alone won't reach `read()` until the
// user hits Enter. So while waiting, we temporarily switch stdin to cbreak
// (non-canonical, no echo) via an RAII `CbreakGuard`, restoring the original
// termios on every drop path. If `tcgetattr`/`tcsetattr` fail (non-tty stdin
// from a pipe or CI), the guard returns `None` and the loop falls back to a
// plain sleep — login still works, ESC just has no effect.
//
// Windows has no `poll(2)` over stdin, so the same cancellation problem is
// unsolvable there. We follow the same pattern: `CbreakGuard` is a
// zero-sized stub that always returns `None`, and `wait_for_esc_or_timeout`
// degrades to `thread::sleep`.

/// Outcome of waiting for stdin activity during the OAuth poll loop.
//
// On Windows `wait_for_esc_or_timeout` always returns `Timeout` (no
// poll(2) over stdin), so `Cancelled` and `OtherInput` are constructed
// only on Unix. The variants must still exist on Windows because
// `classify_input` and its tests reference them — `cargo test` runs on
// every platform. Suppress the dead-code warning rather than gate the
// type, so the test surface stays portable.
#[cfg_attr(target_os = "windows", allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscOutcome {
    /// Bare ESC keypress — user cancelled.
    Cancelled,
    /// poll(2) timed out, or `read` returned 0 / error.
    Timeout,
    /// Some bytes arrived but it wasn't a bare ESC (escape sequence,
    /// stray letter / Enter, paste). Treated identically to Timeout
    /// at the call site — fall through to the HTTP check.
    OtherInput,
}

/// Classify a freshly-read stdin buffer as cancel / timeout / ignore.
///
/// Bare ESC = single 0x1B byte. Anything else (escape sequence, normal
/// keystroke, pasted text) is `OtherInput`. Empty buffer = `Timeout`.
///
/// Terminals batch escape sequences (e.g. arrow up = `\x1B[A`) into a
/// single write to the master pty, so a 32-byte non-blocking read sees
/// the whole sequence at once and we never mistake its prefix for bare
/// ESC. See spec `2026-04-28-show-oauth-url-design.md` §5.
//
// Only called from the Unix `wait_for_esc_or_timeout`. Kept callable on
// Windows because the unit-test module exercises it on every platform —
// the logic is byte-pattern matching, no platform deps. `dead_code`
// suppression scoped to Windows so Unix still gets the warning if a
// future change makes it genuinely unused there.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn classify_input(bytes: &[u8]) -> EscOutcome {
    match bytes {
        [] => EscOutcome::Timeout,
        [0x1B] => EscOutcome::Cancelled,
        _ => EscOutcome::OtherInput,
    }
}

#[cfg(not(target_os = "windows"))]
struct CbreakGuard {
    fd: std::os::unix::io::RawFd,
    orig: libc::termios,
}

#[cfg(target_os = "windows")]
struct CbreakGuard;

impl CbreakGuard {
    /// Try to switch stdin to cbreak. Returns `None` if stdin isn't a
    /// tty (ENOTTY) or if `tcsetattr` fails. On Windows always returns
    /// `None` — no equivalent of the Unix poll-based path.
    #[cfg(not(target_os = "windows"))]
    fn new() -> Option<Self> {
        use std::os::unix::io::AsRawFd;
        let fd = std::io::stdin().as_raw_fd();
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
            return None;
        }
        let mut new = orig;
        new.c_lflag &= !(libc::ICANON | libc::ECHO);
        new.c_cc[libc::VMIN] = 0;
        new.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &new) } != 0 {
            return None;
        }
        Some(Self { fd, orig })
    }

    #[cfg(target_os = "windows")]
    fn new() -> Option<Self> {
        None
    }
}

#[cfg(not(target_os = "windows"))]
impl Drop for CbreakGuard {
    fn drop(&mut self) {
        // Best-effort restore. If this somehow fails the terminal is
        // stuck in cbreak — `stty sane` recovers it. Drop runs on every
        // exit path including panic so the common case is always clean.
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
        }
    }
}

/// Wait up to `timeout` for stdin activity (ESC keypress) or sleep
/// until the timeout expires. Used to interleave ESC-cancel checks
/// with the OAuth `/auth/check` poll cadence.
///
/// On Windows or when the cbreak guard couldn't be established, this
/// just sleeps and returns `Timeout` — ESC never fires but login still
/// works.
#[cfg(not(target_os = "windows"))]
fn wait_for_esc_or_timeout(guard: &Option<CbreakGuard>, timeout: Duration) -> EscOutcome {
    let Some(g) = guard.as_ref() else {
        thread::sleep(timeout);
        return EscOutcome::Timeout;
    };

    let mut pfd = libc::pollfd {
        fd: g.fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if rc <= 0 {
        // 0 = timeout (no data); <0 = poll error (EINTR etc.). Either
        // way the right move is "fall through to HTTP check"; the
        // outer loop's HTTP round-trip is the natural rate limit.
        return EscOutcome::Timeout;
    }
    let mut buf = [0u8; 32];
    let n = unsafe { libc::read(g.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
    if n <= 0 {
        return EscOutcome::Timeout;
    }
    classify_input(&buf[..n as usize])
}

#[cfg(target_os = "windows")]
fn wait_for_esc_or_timeout(_guard: &Option<CbreakGuard>, timeout: Duration) -> EscOutcome {
    thread::sleep(timeout);
    EscOutcome::Timeout
}

/// Outcome of one `LoginSession::poll_once` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollOutcome {
    /// User hasn't completed the browser sign-in yet — wait and retry.
    Pending,
    /// `/auth/check` reported `valid=true`. Caller should call `finish()`.
    Authorized,
}

/// One blocking check. Only a successful response can report authorization.
fn check_once(client: &crate::http::BrokerClient, url: &str, state: &str) -> Result<PollOutcome> {
    let response = with_login_context(
        client
            .send(|http| http.get(url).query(&[("state", state)]))
            .map_err(reqwest::Error::without_url),
        pt(PMsg::AuthFailedCallAuthCheck),
    )?;
    let status = response.status();
    anyhow::ensure!(
        status.is_success(),
        pt(PMsg::AuthOauthLoginCheckFailedHttp {
            status: &status.to_string()
        })
    );
    if status == reqwest::StatusCode::NO_CONTENT {
        return Ok(PollOutcome::Pending);
    }
    let result = response
        .json::<PlatformCheckResponse>()
        .map_err(reqwest::Error::without_url)
        .context(pt(PMsg::AuthInvalidAuthCheckResponse))?;
    Ok(if result.valid {
        PollOutcome::Authorized
    } else {
        PollOutcome::Pending
    })
}

const MAX_CONSECUTIVE_POLL_FAILURES: usize = 3;

fn drive_login_poller(
    tx: mpsc::Sender<Result<PollOutcome>>,
    interval: Duration,
    mut check: impl FnMut() -> Result<PollOutcome>,
) {
    let mut consecutive_failures = 0;
    loop {
        let outcome = match check() {
            Ok(PollOutcome::Pending) => {
                consecutive_failures = 0;
                Ok(PollOutcome::Pending)
            }
            Err(error) => {
                consecutive_failures += 1;
                if consecutive_failures == MAX_CONSECUTIVE_POLL_FAILURES {
                    Err(error.context(
                        pt(PMsg::AuthOauthLoginCheckFailedAfterConsecutive {
                            consecutive_failures: &consecutive_failures.to_string(),
                        })
                        .into_owned(),
                    ))
                } else {
                    tracing::debug!(consecutive_failures, "Retrying OAuth login check");
                    Ok(PollOutcome::Pending)
                }
            }
            authorized => authorized,
        };
        let stop = !matches!(outcome, Ok(PollOutcome::Pending));
        if tx.send(outcome).is_err() || stop {
            return;
        }
        thread::sleep(interval);
    }
}

/// In-flight OAuth session. Returned by `start_login()`. The caller
/// drives the flow:
///
/// 1. Display `session.url()` and (best-effort) `open_browser()`.
/// 2. Loop `poll_once()` until `Authorized`, sleeping between calls
///    AT THE CALLER'S CADENCE — this lets the TUI interleave UI events
///    (ESC for cancel) and the CLI use a simple `thread::sleep`.
/// 3. Call `finish()` to exchange `state` → token.
pub struct LoginSession {
    state: String,
    login_url: String,
    client: Option<crate::http::BrokerClient>,
}

impl Drop for LoginSession {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            let _ = std::thread::spawn(move || drop(client));
        }
    }
}

impl LoginSession {
    /// Authorization URL the user must visit. Stable for the lifetime
    /// of the session — safe to show once and reuse.
    pub fn url(&self) -> &str {
        &self.login_url
    }

    /// Best-effort browser launch. Always silent — failures are expected
    /// on Linux/WSL where the URL on screen is the user's actual path.
    pub fn open_browser_best_effort(&self) {
        let _ = open_browser(&self.login_url);
    }

    /// One blocking HTTP check against `/auth/check`. Returns
    /// `Pending` until the user finishes the browser flow, then
    /// `Authorized`. Transport, HTTP, and parse failures return errors; a
    /// "not yet" answer is `Ok(Pending)`, never `Err`.
    ///
    /// NOTE: this BLOCKS the calling thread for the duration of the HTTP
    /// request (`.join()` on the worker). Interactive wait loops must
    /// prefer [`spawn_poller`](Self::spawn_poller) so a wedged request
    /// (hung DNS/connect that reqwest's timeout can't interrupt — the
    /// Windows "console frozen on cancel" failure mode) can't block the
    /// thread that reads the ESC keystroke. Kept for one-shot callers.
    pub fn poll_once(&self) -> Result<PollOutcome> {
        let client = match &self.client {
            Some(c) => c.clone(),
            None => return Ok(PollOutcome::Pending),
        };
        let state = self.state.clone();
        std::thread::spawn(move || {
            check_once(
                &client.for_request(atomcode_config::tls::should_cap_url(platform_base_url()))?,
                &platform_check_url(),
                &state,
            )
        })
        .join()
        .map_err(|_| anyhow::anyhow!(pt(PMsg::AuthPollOnceThreadPanicked)))?
    }

    /// Spawn a DETACHED background thread that polls `/auth/check` every
    /// `interval` and streams each outcome over the returned channel until
    /// it reports `Authorized`, exhausts its consecutive-failure budget,
    /// or the receiver is dropped.
    ///
    /// This is the cancellation-safe counterpart to [`poll_once`](Self::poll_once).
    /// The caller's wait loop stays on a tight, non-blocking cadence (drain
    /// the channel, check for ESC, sleep briefly) so a request that wedges
    /// at the socket layer — where reqwest's `connect_timeout`/`timeout`
    /// can't interrupt a blocking `getaddrinfo` — leaks at most this one
    /// background thread instead of freezing the UI thread. That freeze is
    /// the root cause of the Windows "pressing ESC to cancel /login hangs
    /// the console" bug: `poll_once().join()` blocked the only thread that
    /// could observe the ESC keypress.
    ///
    /// The first check fires immediately (no leading `interval` sleep), so
    /// an already-authorized session resolves on the first tick, matching
    /// the old `poll_once`-at-top-of-loop cadence.
    pub fn spawn_poller(&self, interval: Duration) -> mpsc::Receiver<Result<PollOutcome>> {
        let (tx, rx) = mpsc::channel();
        let client = self.client.clone();
        let state = self.state.clone();
        std::thread::spawn(move || {
            let client = match client {
                // No client (test/degraded session): report Pending once and
                // stop — mirrors `poll_once`'s `None` arm.
                None => {
                    let _ = tx.send(Ok(PollOutcome::Pending));
                    return;
                }
                Some(c) => c,
            };
            drive_login_poller(tx, interval, || {
                check_once(
                    &client
                        .for_request(atomcode_config::tls::should_cap_url(platform_base_url()))?,
                    &platform_check_url(),
                    &state,
                )
            });
        });
        rx
    }

    /// Final step: `/auth/token` exchange + `LoginSuccess` telemetry.
    /// Consumes the session — only call after `poll_once` returned
    /// `Authorized`. `user_dir` is the tree a pending invite is read from.
    pub fn finish(mut self, user_dir: &Path, tel: Option<&Arc<Telemetry>>) -> Result<AuthInfo> {
        let client = self.client.take();
        let state = self.state.clone();
        let tel = tel.cloned();
        let user_dir = user_dir.to_path_buf();
        std::thread::spawn(move || {
            let client = match client {
                Some(c) => {
                    c.for_request(atomcode_config::tls::should_cap_url(platform_base_url()))?
                }
                None => blocking_client()?,
            };
            let resp = with_login_context(
                client
                    .send(|http| http.get(platform_token_url()).query(&[("state", &state)]))
                    .map_err(reqwest::Error::without_url),
                pt(PMsg::AuthFailedCallAuthToken),
            )?;
            let token_resp: PlatformTokenResponse = resp
                .json()
                .context(pt(PMsg::AuthFailedParseAuthTokenResponse))?;

            // `duration_since(UNIX_EPOCH)` only fails when the wall clock
            // is before 1970 — a misconfigured VM clock at boot is the
            // realistic trigger. Treat that as `created_at = 0`: the
            // expiry check downstream will see the token as immediately
            // stale and force a refresh / re-login rather than panicking
            // out of the OAuth callback (#45).
            let created_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);

            let auth_info = AuthInfo {
                access_token: token_resp.access_token,
                refresh_token: token_resp.refresh_token,
                token_type: token_resp.token_type,
                expires_in: token_resp.expires_in,
                created_at,
                user: UserInfo {
                    id: token_resp.user.id,
                    username: token_resp.user.username,
                    name: token_resp.user.name,
                    email: token_resp.user.email,
                    avatar_url: token_resp.user.avatar_url,
                },
            };

            if let Some(t) = tel.as_ref() {
                // Push account_id onto the telemetry handle BEFORE emitting
                // login_success so the event itself — and every subsequent event in
                // this process — carries the id. The handle-level setter outlives
                // any task-local scope, so events emitted outside the main scope
                // (e.g. before scope is entered, or from spawned tasks) inherit it.
                t.set_account_id(Some(auth_info.user.id.to_string()));
                let (invite_code, install_uuid) = pending_invite_for_login(&user_dir);
                let event = Event::LoginSuccess {
                    invite_code,
                    install_uuid,
                };
                if let Err(e) = t.track_durable_sync(event.clone()) {
                    tracing::warn!(
                        ?e,
                        "login_success durable enqueue failed; falling back to async telemetry"
                    );
                    t.track(event);
                }
            }

            Ok(auth_info)
        })
        .join()
        .map_err(|_| anyhow::anyhow!(pt(PMsg::AuthFinishThreadPanicked)))?
    }
}

/// Begin OAuth login: call `/auth/login`, return a session containing
/// the auth URL + state. Cheap (one HTTP round-trip), never blocks on
/// user action — separated from polling so callers can render the URL
/// before yielding control to the wait loop.
pub fn start_login() -> Result<LoginSession> {
    std::thread::spawn(move || {
        // First attempt uses the current TLS policy (TLS 1.3 by default). If the
        // connection is RST at the handshake — the signature of a middlebox that
        // resets TLS 1.3 to acs.atomgit.com (Windows `os error 10054`) — retry
        // once with a fresh TLS-1.2 client. Only a successful retry latches the
        // managed-endpoint policy for later auth/codingplan/provider clients.
        // Third-party endpoints remain unaffected.
        let login_url = platform_login_url();
        let was_capped = atomcode_config::tls::should_cap_url(&login_url);
        match attempt_login(was_capped) {
            Err(first)
                if atomcode_config::tls::should_try_fallback(
                    &login_url,
                    was_capped,
                    warrants_tls_retry(&first),
                ) =>
            {
                match attempt_login(true) {
                    Ok(session) => {
                        atomcode_config::tls::latch_managed_tls12();
                        Ok(session)
                    }
                    Err(fallback) => Err(fallback.context(pt(PMsg::AuthTlsFallbackAlsoFailed))),
                }
            }
            other => other,
        }
    })
    .join()
    .map_err(|_| anyhow::anyhow!(pt(PMsg::AuthStartLoginThreadPanicked)))?
}

/// One `/auth/login` round-trip with a freshly built client (so a retry picks up
/// a changed TLS policy). `Client::new()` panics on TLS/resolver init failure;
/// with `panic = "abort"` that aborts the process before the QR can even render,
/// so `blocking_client()` builds fallibly and we surface a recoverable error.
fn attempt_login(force_tls12: bool) -> Result<LoginSession> {
    let client = crate::http::BrokerClient::new(force_tls12)?;
    let sent = client.send(|http| {
        http.get(platform_login_url())
            .query(&[("provider", "atomgit")])
    });
    let resp = with_login_context(sent, pt(PMsg::AuthFailedCallAuthLogin))?;
    let resp: PlatformLoginResponse = resp
        .json()
        .context(pt(PMsg::AuthFailedParseAuthLoginResponse))?;
    Ok(LoginSession {
        state: resp.state,
        login_url: strip_force_login(&resp.login_url),
        client: Some(client),
    })
}

/// True iff the error chain carries a potential handshake failure — the class
/// that includes a TLS-handshake RST (`os error 10054`). Used to decide whether a
/// TLS 1.2 downgrade retry is worth attempting; a status/parse error is not.
fn warrants_tls_retry(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(crate::http::warrants_tls_retry)
    })
}

/// Drop `force_login=true` from the broker-supplied OAuth URL. The
/// broker emits this flag to force re-authentication on every login;
/// stripping it lets users already signed in to atomgit.com
/// auto-authorize and skip the consent page. State binding via the
/// `state` parameter is unchanged, so the request is still anchored
/// to this specific login attempt.
fn strip_force_login(url: &str) -> String {
    url.replace("&force_login=true", "")
        .replace("?force_login=true&", "?")
        .replace("?force_login=true", "")
}

/// Stdout-driven OAuth login: prints the URL, opens the browser,
/// polls `/auth/check` with stdin-driven ESC cancel. Used by the CLI
/// (`atomcode login`, `atomcode codingplan`) and by `setup.rs`'s
/// `step_login` when the TUI hasn't already pre-flighted login.
///
/// TUI callers should NOT use this — render via `start_login()` +
/// `LoginSession::poll_once()` so the input box stays visible and ESC
/// is captured through `input_rx` (no termios manipulation needed).
///
/// `tel` is optional so non-CLI callers (tests, coding_plan setup) can
/// pass `None` when they don't hold a telemetry handle.
pub fn login(user_dir: &Path, tel: Option<&Arc<Telemetry>>) -> Result<AuthInfo> {
    let session = start_login()?;

    // Always print the URL — `xdg-open` on Linux/WSL silently fails
    // often enough that we can't rely on it. On the desktop happy path
    // the browser opens *and* the URL stays in scrollback as a backup.
    println!("{}", pt(PMsg::AuthBrowserDidnTOpenOpenUrl));
    println!("  {}", session.url());

    // Try to enter cbreak so we can detect a bare-ESC keypress. None
    // (non-tty stdin / tcsetattr failure) → fall back to plain sleep,
    // and don't advertise an ESC affordance that wouldn't work.
    let cbreak = CbreakGuard::new();
    if cbreak.is_some() {
        println!();
        println!("{}", pt(PMsg::AuthPressEscCancel));
    }

    session.open_browser_best_effort();

    // Poll on a detached background thread so a wedged `/auth/check` request
    // can't block the ESC-detection loop below (see `spawn_poller`). The
    // foreground stays on a tight cadence: drain the channel, then give ESC
    // a short window, repeat.
    let poll_rx = session.spawn_poller(Duration::from_secs(2));
    loop {
        match poll_rx.try_recv() {
            Ok(Ok(PollOutcome::Authorized)) => break,
            Ok(Ok(PollOutcome::Pending)) => {}
            Ok(Err(e)) => return Err(e),
            Err(mpsc::TryRecvError::Disconnected) => {
                anyhow::bail!(pt(PMsg::AuthLoginPollerStoppedUnexpectedly))
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        match wait_for_esc_or_timeout(&cbreak, Duration::from_millis(100)) {
            EscOutcome::Cancelled => anyhow::bail!(pt(PMsg::AuthLoginCancelledUser)),
            EscOutcome::Timeout | EscOutcome::OtherInput => {}
        }
    }
    // Stop the poller before the token exchange: dropping the receiver makes
    // the next `tx.send` fail so the background thread exits.
    drop(poll_rx);

    session.finish(user_dir, tel)
}

/// Open browser with the authorization URL.
///
/// `pub` because TUI modals (e.g. the QR-login onboarding step) need to
/// invoke the same platform browser launch the CLI flow already does via
/// `LoginSession::open_browser_best_effort` — callers without a live
/// `LoginSession` only carry the URL string, so they go through this
/// free function directly.
#[cfg(target_os = "macos")]
pub fn open_browser(url: &str) -> Result<()> {
    std::process::Command::new("open")
        .arg(url)
        .spawn()
        .context(pt(PMsg::AuthFailedOpenBrowser))?;
    Ok(())
}

/// HarmonyOS has `target_os = "linux"` but no `xdg-open`; hand the URL to the
/// device's own browser through the explicit `aa` dispatch. Checks `aa`'s exit
/// status, so callers only report success when the request was accepted.
#[cfg(all(target_os = "linux", target_env = "ohos"))]
pub fn open_browser(url: &str) -> Result<()> {
    atomcode_ohos_browser::open_url(url).map_err(anyhow::Error::msg)
}

// Termux ships `xdg-open` (termux-tools), handing the URL to Android. HarmonyOS
// also reports `target_os = "linux"` but ships no `xdg-open`, hence the exclusion.
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
pub fn open_browser(url: &str) -> Result<()> {
    std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context(pt(PMsg::AuthFailedOpenBrowser))?;
    Ok(())
}

/// An app process cannot launch another app's activity: that needs an Intent
/// owned by the Kotlin shell.
///
/// The `xdg-open` arm above describes **Termux** — a terminal emulator that may
/// start other apps — not this product, which runs inside an app process where
/// `xdg-open` does not exist at all. Spawning it there would fail with a
/// "No such file or directory" that says nothing useful, so the refusal names
/// the actual situation instead. The caller has already put the URL on screen,
/// so the person can open it from there.
#[cfg(target_os = "android")]
pub fn open_browser(_url: &str) -> Result<()> {
    anyhow::bail!(pt(PMsg::AuthAndroidOpenAuthorizationUrlShownScreen))
}

#[cfg(target_os = "windows")]
pub fn open_browser(url: &str) -> Result<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    // Only web URLs reach the opener below: ShellExecuteW would otherwise treat
    // any other string as a file or a command to run, and the login URL arrives
    // from the platform server's `/auth/login` response (remote-supplied). Same
    // rule the MCP OAuth opener enforces.
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        anyhow::bail!(pt(PMsg::AuthRefusingOpenNonWebAuthorizationUrl));
    }

    // NUL-terminated UTF-16 for the Win32 `W` API.
    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    // `ShellExecuteW(NULL, "open", url, …)` is exactly what clicking a hyperlink does:
    // the URL is a single opaque argument (no shell / command-line parsing at all), so
    // `?` and `&` in our `…/?token=…&sync=1` URL are pure data, and it reliably routes to
    // the default browser whether or not one is already running. The prior `explorer.exe
    // <url>` was unreliable — when it couldn't resolve the arg as a URL (notably on a cold
    // browser launch) it opened a File Explorer *folder* window (Documents / This PC)
    // instead, and `.spawn()` still reported success so the `cmd start` fallback never
    // fired. `cmd /C start "" "<url>"` in turn mishandles `&`. ShellExecuteW sidesteps all
    // three problems and avoids the cmd console flash.
    let verb = wide("open");
    let file = wide(url);
    // Docs: ShellExecuteW returns a value > 32 on success (it's an HINSTANCE-typed status).
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // An instance handle above 32 is success; anything lower is an SE_ERR_* code.
    // No explorer/cmd fallback: a URL quoted into `cmd /C start` is still shell
    // text — a `"` ends the quote and the remainder is parsed as arguments, and a
    // `%` pair expands inside the quotes (the exact breakout the MCP opener
    // dropped). ShellExecuteW failing is rare, and the URL stays on screen for
    // the person to open by hand.
    if rc as isize > 32 {
        return Ok(());
    }
    // `rc` is an HINSTANCE (`*mut c_void`) in this crate's windows-sys — the
    // same reason the success check above casts it; pointers carry no Display.
    anyhow::bail!(pt(PMsg::AuthNotOpenBrowserShellexecutewReturned {
        code: &(rc as isize).to_string()
    }));
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "android",
    target_os = "windows"
)))]
pub fn open_browser(_url: &str) -> Result<()> {
    anyhow::bail!(pt(PMsg::AuthUnsupportedPlatformBrowserAutoOpen));
}

/// Refresh the currently-stored auth via Platform Broker and save it to disk.
///
/// `auth.access_token` is used only to detect a concurrent refresh: another
/// window may already have rotated the token, in which case the newer stored
/// credential is returned without a second broker call. An in-memory `AuthInfo`
/// that was never persisted is therefore NOT refreshed in isolation. Account
/// identity is not enforced here — see [`recover_auth_after_unauthorized`] for
/// the account-checked recovery entry point.
pub fn refresh_access_token(user_dir: &Path, auth: &AuthInfo) -> Result<AuthInfo> {
    refresh_auth_if_current(user_dir, &auth.access_token, RefreshIdentityPolicy::Adopt)
}

#[derive(Debug, thiserror::Error)]
#[error("{}", pt(PMsg::AuthNoRefreshTokenLoginAgain))]
struct MissingRefreshToken;

#[derive(Debug, thiserror::Error)]
#[error("{}", pt(PMsg::AuthInvalidAuthTomlLoginFirst))]
struct EmptyAccessToken;

#[derive(Debug, thiserror::Error)]
#[error("{}", pt(PMsg::AuthTokenRefreshFailedStatus { status: &.status.to_string(), body: &.body }))]
struct RefreshHttpStatus {
    status: u16,
    body: String,
}

/// The broker returned a success status but a body we couldn't parse. This is
/// deterministic (retrying re-parses the same bytes), so recovery treats it as a
/// re-authentication prompt rather than a transient decode failure that would
/// retry-loop forever against a bad response.
#[derive(Debug, thiserror::Error)]
#[error("{}", pt(PMsg::AuthUnexpectedBrokerResponse))]
struct UnexpectedBrokerResponse;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthRecoveryFailureKind {
    Transient,
    ReauthenticationRequired,
    Local,
}

/// Preserve the distinction used by provider recovery: transport/server
/// failures may succeed on a later OPEN retry; rejected refresh credentials
/// require `/login`; filesystem/account consistency errors are local failures.
pub fn classify_auth_recovery_error(error: &anyhow::Error) -> AuthRecoveryFailureKind {
    for cause in error.chain() {
        if cause.is::<MissingRefreshToken>() || cause.is::<EmptyAccessToken>() {
            return AuthRecoveryFailureKind::ReauthenticationRequired;
        }
        if cause.downcast_ref::<UnexpectedBrokerResponse>().is_some() {
            return AuthRecoveryFailureKind::ReauthenticationRequired;
        }
        if let Some(status) = cause.downcast_ref::<RefreshHttpStatus>() {
            // A proxy challenge concerns the network configuration. Repeating
            // OAuth cannot supply the proxy's credentials.
            return if status.status == 407 {
                AuthRecoveryFailureKind::Local
            } else if matches!(status.status, 408 | 425 | 429) || status.status >= 500 {
                AuthRecoveryFailureKind::Transient
            } else if status.status >= 400 {
                AuthRecoveryFailureKind::ReauthenticationRequired
            } else {
                AuthRecoveryFailureKind::Local
            };
        }
        if let Some(request) = cause.downcast_ref::<reqwest::Error>() {
            if request.is_timeout()
                || request.is_connect()
                || request.is_request()
                || request.is_body()
                || request.is_decode()
            {
                return AuthRecoveryFailureKind::Transient;
            }
        }
    }
    AuthRecoveryFailureKind::Local
}

/// Caller must hold `auth-refresh.lock`.
fn refresh_access_token_unlocked(user_dir: &Path, auth: &AuthInfo) -> Result<AuthInfo> {
    let auth = auth.clone();
    let user_dir = user_dir.to_path_buf();
    std::thread::spawn(move || {
        let refresh_token = auth
            .refresh_token
            .as_deref()
            .ok_or_else(|| anyhow::Error::new(MissingRefreshToken))?;

        let client = blocking_client()?;

        // Call Platform Broker API for refresh
        let response = with_login_context(
            client.send(|http| {
                http.post(platform_refresh_url())
                    .json(&serde_json::json!({ "refresh_token": refresh_token }))
            }),
            pt(PMsg::AuthFailedSendRefreshTokenRequestBroker),
        )?;

        if !response.status().is_success() {
            let status = response.status();
            let body = if status == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED {
                pt(PMsg::AuthProxyAuthenticationRequiredCheckProxy).into_owned()
            } else {
                response.text().unwrap_or_default()
            };
            return Err(anyhow::Error::new(RefreshHttpStatus {
                status: status.as_u16(),
                body,
            }));
        }

        #[derive(Deserialize)]
        struct BrokerResponse {
            access_token: String,
            token_type: Option<String>,
            expires_in: Option<i64>,
            refresh_token: Option<String>,
            user: Option<PlatformUserInfo>,
        }

        // Read the body as text first so a mid-body transport failure surfaces as
        // a (transient) reqwest error, while a fully-received but unparseable 2xx
        // body becomes a terminal error — not a retryable decode error that would
        // loop against a deterministically-bad response.
        let body_text = response
            .text()
            .context(pt(PMsg::AuthFailedReadBrokerResponseBody))?;
        let broker_resp: BrokerResponse = serde_json::from_str(&body_text)
            .map_err(|_| anyhow::Error::new(UnexpectedBrokerResponse))?;

        // Pre-1970 wall clock would otherwise panic on `unwrap` and lose
        // the refresh result. Falling back to 0 forces the next token
        // check to refresh again — safer than crashing the broker path.
        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let new_auth = AuthInfo {
            access_token: broker_resp.access_token,
            refresh_token: broker_resp
                .refresh_token
                .or_else(|| auth.refresh_token.clone()),
            token_type: broker_resp
                .token_type
                .unwrap_or_else(|| auth.token_type.clone()),
            expires_in: broker_resp.expires_in.or(auth.expires_in),
            created_at,
            user: broker_resp
                .user
                .map(|u| UserInfo {
                    id: u.id,
                    username: u.username,
                    name: u.name,
                    email: u.email,
                    avatar_url: u.avatar_url,
                })
                .unwrap_or_else(|| auth.user.clone()),
        };

        save_auth_unlocked(&user_dir, &new_auth)?;
        Ok(new_auth)
    })
    .join()
    .map_err(|_| anyhow::anyhow!(pt(PMsg::AuthRefreshAccessTokenThreadPanicked)))?
}

/// Recover from a server-side 401 for a token that the local expiry clock still
/// considered valid.
///
/// The lock is cross-process because refresh tokens may rotate: multiple AtomCode
/// windows must not consume the same refresh token concurrently. After acquiring
/// it, reload `auth.toml`; another process may already have refreshed, in which
/// case the newer credential is returned without another authority call.
pub fn recover_auth_after_unauthorized(
    user_dir: &Path,
    rejected_access_token: &str,
    expected_user_id: &str,
) -> Result<ValidAuthSession> {
    let auth = refresh_auth_if_current(
        user_dir,
        rejected_access_token,
        RefreshIdentityPolicy::Enforce(expected_user_id),
    )?;
    if auth.access_token.trim().is_empty() || auth.user.id.trim().is_empty() {
        anyhow::bail!(pt(PMsg::AuthInvalidAuthTomlPleaseUseLogin));
    }
    Ok(ValidAuthSession {
        access_token: auth.access_token,
        user_id: auth.user.id,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefreshIdentityPolicy<'a> {
    Adopt,
    Enforce(&'a str),
}

/// Serialize refresh-token consumption across threads and processes. The
/// rejected/current token is compared again after taking the lock so a waiter
/// observes credentials refreshed by the winner instead of refreshing twice.
fn refresh_auth_if_current(
    user_dir: &Path,
    rejected_access_token: &str,
    identity: RefreshIdentityPolicy<'_>,
) -> Result<AuthInfo> {
    with_auth_lock(user_dir, || {
        let auth = get_stored_auth(user_dir).context(pt(PMsg::AuthLoggedPleaseUseLoginFirst))?;
        // Only the account-checked recovery entry point enforces identity.
        // Adopt just needs any currently-valid stored token, so a concurrent
        // login as a different account should be adopted, not turned into a
        // spurious "Login account changed" hard failure.
        if let RefreshIdentityPolicy::Enforce(expected) = identity {
            if auth.user.id != expected {
                anyhow::bail!(pt(PMsg::AuthLoginAccountChangedPleaseRetryRequest));
            }
        }
        if auth.access_token != rejected_access_token {
            return Ok(auth);
        }
        refresh_access_token_unlocked(user_dir, &auth)
    })
}

fn token_needs_refresh(created_at: i64, expires_in: i64, now: i64) -> bool {
    expires_in <= 0
        || created_at
            .checked_add(expires_in)
            .is_none_or(|expires_at| now.saturating_add(300) >= expires_at)
}

/// Whether the token itself is past its lifetime, without the refresh margin.
fn token_has_expired(created_at: i64, expires_in: i64, now: i64) -> bool {
    expires_in <= 0
        || created_at
            .checked_add(expires_in)
            .is_none_or(|expires_at| now >= expires_at)
}

/// Token lifetime phase, derived once from the stored login snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenPhase {
    Fresh,
    NearExpiry,
    Expired,
    Legacy,
}

impl TokenPhase {
    fn of(auth: &AuthInfo, now: i64) -> Self {
        match auth.expires_in {
            None if auth.created_at == 0 => Self::Legacy,
            None => Self::Fresh,
            Some(expires_in) => {
                if token_has_expired(auth.created_at, expires_in, now) {
                    Self::Expired
                } else if token_needs_refresh(auth.created_at, expires_in, now) {
                    Self::NearExpiry
                } else {
                    Self::Fresh
                }
            }
        }
    }

    fn needs_refresh(self) -> bool {
        matches!(self, Self::NearExpiry | Self::Expired)
    }

    fn has_expired(self) -> bool {
        matches!(self, Self::Expired)
    }
}

fn now_epoch_secs() -> i64 {
    // A pre-1970 wall clock would otherwise panic here — and get_valid_token
    // runs on EVERY authenticated API call (atomgit / coding_plan clients),
    // not just /login. Treat that as expired (now = i64::MAX) so it
    // force-refreshes instead of crashing (#45).
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(i64::MAX)
}

fn get_valid_auth_info(user_dir: &Path) -> Result<AuthInfo> {
    get_valid_auth_info_with(user_dir, |token| {
        refresh_auth_if_current(user_dir, token, RefreshIdentityPolicy::Adopt)
    })
}

fn get_valid_auth_info_with(
    user_dir: &Path,
    refresh: impl Fn(&str) -> Result<AuthInfo>,
) -> Result<AuthInfo> {
    get_valid_auth_info_with_clock(user_dir, refresh, now_epoch_secs)
}

fn get_valid_auth_info_with_clock(
    user_dir: &Path,
    refresh: impl Fn(&str) -> Result<AuthInfo>,
    mut now: impl FnMut() -> i64,
) -> Result<AuthInfo> {
    let auth = get_stored_auth(user_dir).context(pt(PMsg::AuthLoggedPleaseUseLoginFirst))?;
    let phase = TokenPhase::of(&auth, now());

    if phase.needs_refresh() {
        // Token expired or about to expire — serialize refresh-token
        // consumption and re-check auth.toml after taking the lock.
        let error = match refresh(&auth.access_token) {
            Ok(refreshed) => return Ok(refreshed),
            Err(error) => error,
        };
        // The margin exists to refresh early, not to retire the token early:
        // a broker that cannot be reached must not take down a login that
        // still works. Read the clock again after the attempt, because a slow
        // refresh can outlast the remaining lifetime. A refused refresh is an
        // answer, and stays an error. Read storage again, so a logout or login
        // replacement during the attempt is never undone here.
        let phase_after = TokenPhase::of(&auth, now());
        if !phase.has_expired()
            && !phase_after.has_expired()
            && classify_auth_recovery_error(&error) == AuthRecoveryFailureKind::Transient
            && get_stored_auth(user_dir)
                .is_some_and(|stored| stored.access_token == auth.access_token)
        {
            tracing::warn!(
                error = %error,
                "token refresh failed for now; using the current token until it expires"
            );
            return Ok(auth);
        }
        return Err(error.context(pt(PMsg::AuthTokenExpiredRefreshFailed)));
    }

    if phase == TokenPhase::Legacy && auth.refresh_token.is_some() {
        // Legacy auth.toml without created_at — no way to know if expired,
        // try refresh if refresh_token is available, otherwise use as-is.
        if let Ok(new_auth) = refresh(&auth.access_token) {
            return Ok(new_auth);
        }
    }

    Ok(auth)
}

/// Get a valid token and its matching user identity from one auth snapshot.
/// Refresh, when needed, happens before either value is projected so callers cannot
/// accidentally combine a new token with a stale user id.
pub fn get_valid_auth_session(user_dir: &Path) -> Result<ValidAuthSession> {
    let auth = get_valid_auth_info(user_dir)?;
    if auth.access_token.trim().is_empty() || auth.user.id.trim().is_empty() {
        anyhow::bail!(pt(PMsg::AuthInvalidAuthTomlPleaseUseLogin));
    }
    Ok(ValidAuthSession {
        access_token: auth.access_token,
        user_id: auth.user.id,
    })
}

/// Get a valid access token, refreshing automatically if expired.
/// Returns the access token string ready to use.
pub fn get_valid_token(user_dir: &Path) -> Result<String> {
    let auth = get_valid_auth_info(user_dir)?;
    if auth.access_token.trim().is_empty() {
        return Err(EmptyAccessToken.into());
    }
    Ok(auth.access_token)
}

/// Logout - clear stored auth.
///
/// Core-layer function: does the filesystem work and returns. User-facing
/// messaging is the caller's job — this was previously `println!`-ing
/// "Logged out successfully" directly, which bypassed the TUI renderer
/// and bled into the input box area on next repaint, and also produced
/// a duplicate line in CLI mode where `handle_command` prints its own
/// confirmation. No `Err` distinguishes "file absent" from "file removed" —
/// both are success from the user's perspective ("you're logged out").
pub fn logout(user_dir: &Path) -> Result<()> {
    let auth_path = auth_file_path(user_dir);
    // Absent file ⇒ already logged out. Return before touching the lock so a
    // never-logged-in user's /logout stays a pure no-op — no directory or lock
    // file created, and no failure on a read-only HOME.
    if !auth_path.exists() {
        return Ok(());
    }
    with_auth_lock(user_dir, || {
        if auth_path.exists() {
            std::fs::remove_file(&auth_path).context(pt(PMsg::AuthFailedRemoveAuthFile))?;
        }
        Ok(())
    })
}

/// Get stored auth info
pub fn get_stored_auth(user_dir: &Path) -> Option<AuthInfo> {
    let auth_path = auth_file_path(user_dir);
    read_stored_auth_at(&auth_path).ok().flatten()
}

/// Read credentials without collapsing transient I/O or parse failures into a
/// confirmed logout. Credential writers replace the file atomically, so this
/// remains non-blocking even while a refresh request holds the writer lock.
pub fn get_stored_auth_checked(user_dir: &Path) -> Result<Option<AuthInfo>> {
    read_stored_auth_at(&auth_file_path(user_dir))
}

fn read_stored_auth_at(auth_path: &std::path::Path) -> Result<Option<AuthInfo>> {
    let content = match std::fs::read_to_string(auth_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| {
                pt(PMsg::AuthFailedReadAuthFile {
                    auth_path: &auth_path.display().to_string(),
                })
                .into_owned()
            });
        }
    };
    toml::from_str(&content).map(Some).with_context(|| {
        pt(PMsg::AuthFailedParseAuthFile {
            auth_path: &auth_path.display().to_string(),
        })
        .into_owned()
    })
}

/// Save auth info to file
pub fn save_auth(user_dir: &Path, auth: &AuthInfo) -> Result<()> {
    with_auth_lock(user_dir, || save_auth_unlocked(user_dir, auth))
}

/// Execute one authentication-store transaction. Every writer uses this seam so
/// a refresh response cannot overwrite a concurrent login/logout from another
/// thread or process.
fn with_auth_lock<T>(user_dir: &Path, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let auth_path = auth_file_path(user_dir);
    let parent = auth_path
        .parent()
        .context(pt(PMsg::AuthInvalidAuthFilePathPleaseUse))?;
    std::fs::create_dir_all(parent).context(pt(PMsg::AuthFailedCreateAuthDirectory2))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Best-effort: a directory we can write to but can't chmod (unusual
        // mounts, or a dir owned by another user) must not block login / refresh /
        // logout. The file itself is still written 0600 by write_auth_file_secure.
        if let Err(error) = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
        {
            tracing::warn!(%error, "failed to tighten auth directory permissions");
        }
    }
    with_auth_lock_file(&parent.join("auth-refresh.lock"), operation)
}

fn with_auth_lock_file<T>(
    lock_path: &std::path::Path,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    use fs2::FileExt;
    use std::fs::OpenOptions;

    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(lock_path)
        .context(pt(PMsg::AuthFailedOpenAuthRefreshLock))?;
    lock.lock_exclusive()
        .context(pt(PMsg::AuthFailedAcquireAuthRefreshLock))?;
    operation()
}

/// Caller must hold `auth-refresh.lock`.
fn save_auth_unlocked(user_dir: &Path, auth: &AuthInfo) -> Result<()> {
    let auth_path = auth_file_path(user_dir);
    let content = toml::to_string_pretty(auth).context(pt(PMsg::AuthFailedSerializeAuthInfo))?;
    super::write_auth_file_secure(&auth_path, &content)
        .context(pt(PMsg::AuthFailedWriteAuthFile2))?;

    // Set file permissions to 0o600 (owner read/write only) on Unix
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&auth_path, std::fs::Permissions::from_mode(0o600))
            .context(pt(PMsg::AuthFailedSetAuthFilePermissions))?;
    }

    // No stdout output here. `save_auth` is called from CLI flows, TUI
    // slash commands, the daemon, AND the silent in-chat 401 → refresh
    // path. Printing here would corrupt the TUI input box on the silent
    // refresh path (the cursor sits in the prompt and `println!` bypasses
    // the renderer). CLI callers print their own user-facing success
    // message right after calling this.
    Ok(())
}

/// The auth file in the user tree `user_dir`: `<user tree>/auth.toml`.
///
/// Every function here takes the tree it works in — the host's, handed down —
/// rather than looking it up. A program embedding this crate keeps its own
/// login by passing its own tree; there is no environment variable to set
/// before each entry point, and none to forget.
pub fn auth_file_path(user_dir: &Path) -> std::path::PathBuf {
    user_dir.join("auth.toml")
}

/// Check if user is logged in
pub fn is_logged_in(user_dir: &Path) -> bool {
    get_stored_auth(user_dir).is_some()
}

/// Get current user info (if logged in)
pub fn current_user(user_dir: &Path) -> Option<UserInfo> {
    get_stored_auth(user_dir).map(|auth| auth.user)
}

#[cfg(test)]
mod tests {

    #[test]
    fn connect_hint_names_the_resolver_when_it_is_unreadable() {
        // A missing /etc/resolv.conf makes musl answer from 127.0.0.1, which the
        // proxy hint does not describe; the split exists so this mapping is
        // checked without a network failure.
        assert_eq!(
            connect_hint_message(true),
            atomcode_config::i18n::Msg::NetworkConnectHintNoResolver
        );
        assert_eq!(
            connect_hint_message(false),
            atomcode_config::i18n::Msg::NetworkConnectHint
        );
    }
    use super::*;

    #[test]
    fn login_check_distinguishes_pending_authorized_and_http_failure() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/auth/check", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for (status, body) in [
                ("503 Service Unavailable", r#"{"valid":true}"#),
                ("200 OK", r#"{"valid":false}"#),
                ("200 OK", r#"{"valid":true}"#),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });

        let client = crate::http::BrokerClient::direct_for_test();
        let error = check_once(&client, &url, "private-state").unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("HTTP 503"));
        assert!(!message.contains("private-state"));
        assert_eq!(
            check_once(&client, &url, "state").unwrap(),
            PollOutcome::Pending
        );
        assert_eq!(
            check_once(&client, &url, "state").unwrap(),
            PollOutcome::Authorized
        );
        server.join().unwrap();
    }

    #[test]
    fn login_poller_recovers_and_resets_its_failure_budget() {
        let unavailable = || anyhow::anyhow!("transient error");
        let mut responses = [
            Err(unavailable()),
            Err(unavailable()),
            Ok(PollOutcome::Pending),
            Err(unavailable()),
            Ok(PollOutcome::Authorized),
        ]
        .into_iter();
        let (tx, rx) = mpsc::channel();
        drive_login_poller(tx, Duration::ZERO, || responses.next().unwrap());
        let outcomes: Vec<_> = rx.into_iter().collect::<Result<_>>().unwrap();
        assert_eq!(outcomes[..4], [PollOutcome::Pending; 4]);
        assert_eq!(outcomes[4..], [PollOutcome::Authorized]);
    }

    #[test]
    fn login_poller_stops_after_consecutive_failures() {
        let (tx, rx) = mpsc::channel();
        let mut attempts = 0;
        drive_login_poller(tx, Duration::ZERO, || {
            attempts += 1;
            Err(anyhow::anyhow!("OAuth login check failed (HTTP 503)"))
        });
        let mut outcomes = rx.into_iter();
        for _ in 1..MAX_CONSECUTIVE_POLL_FAILURES {
            assert_eq!(outcomes.next().unwrap().unwrap(), PollOutcome::Pending);
        }
        let error = outcomes.next().unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("HTTP 503"));
        assert!(outcomes.next().is_none());
        assert_eq!(attempts, MAX_CONSECUTIVE_POLL_FAILURES);
    }

    #[test]
    fn token_expiry_arithmetic_refreshes_invalid_and_near_expiry_values() {
        assert!(token_needs_refresh(1, i64::MAX, 1));
        assert!(token_needs_refresh(i64::MIN, 1, 0));
        assert!(token_needs_refresh(1000, i64::MIN, 1000));
        assert!(token_needs_refresh(1000, 0, 1000));
        assert!(token_needs_refresh(1000, 600, 1300));
        assert!(!token_needs_refresh(1000, 600, 1299));
        assert!(token_needs_refresh(i64::MAX - 1, 1, i64::MAX));
    }

    fn login_expiring_in(seconds: i64) -> AuthInfo {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        AuthInfo {
            access_token: "current".into(),
            refresh_token: Some("refresh".into()),
            token_type: "bearer".into(),
            expires_in: Some(3600),
            created_at: now - 3600 + seconds,
            user: UserInfo {
                id: "user-1".into(),
                username: "tester".into(),
                name: None,
                email: None,
                avatar_url: None,
            },
        }
    }

    fn broker_status(status: u16) -> anyhow::Error {
        anyhow::Error::new(RefreshHttpStatus {
            status,
            body: String::new(),
        })
    }

    #[test]
    fn a_failed_early_refresh_does_not_retire_a_token_that_still_works() {
        let tree = tempfile::tempdir().unwrap();
        let tree = tree.path();
        save_auth(tree, &login_expiring_in(120)).unwrap();

        let auth = get_valid_auth_info_with(tree, |_| Err(broker_status(503))).unwrap();
        assert_eq!(auth.access_token, "current");

        // A refusal is an answer, not an outage.
        let refused = get_valid_auth_info_with(tree, |_| Err(broker_status(400))).unwrap_err();
        assert_eq!(
            classify_auth_recovery_error(&refused),
            AuthRecoveryFailureKind::ReauthenticationRequired
        );

        // Signed out while the refresh was under way.
        get_valid_auth_info_with(tree, |_| {
            logout(tree).unwrap();
            Err(broker_status(503))
        })
        .unwrap_err();
    }

    #[test]
    fn an_expired_token_is_not_used_and_the_outage_stays_recognizable() {
        let tree = tempfile::tempdir().unwrap();
        save_auth(tree.path(), &login_expiring_in(-1)).unwrap();
        let error = get_valid_auth_info_with(tree.path(), |_| Err(broker_status(503))).unwrap_err();
        assert_eq!(
            classify_auth_recovery_error(&error),
            AuthRecoveryFailureKind::Transient
        );
    }

    #[test]
    fn token_phase_boundaries_keep_the_five_minute_margin_and_expire_at_zero() {
        let mut auth = login_expiring_in(301);
        let now = now_epoch_secs();
        auth.created_at = now - 3600 + 301;
        auth.expires_in = Some(3600);
        assert_eq!(TokenPhase::of(&auth, now), TokenPhase::Fresh);
        auth.created_at = now - 3600 + 300;
        assert_eq!(TokenPhase::of(&auth, now), TokenPhase::NearExpiry);
        auth.created_at = now - 3600 + 1;
        assert_eq!(TokenPhase::of(&auth, now), TokenPhase::NearExpiry);
        auth.created_at = now - 3600;
        assert_eq!(TokenPhase::of(&auth, now), TokenPhase::Expired);
        auth.created_at = now - 3600 - 1;
        assert_eq!(TokenPhase::of(&auth, now), TokenPhase::Expired);

        auth.expires_in = None;
        auth.created_at = 0;
        assert_eq!(TokenPhase::of(&auth, now), TokenPhase::Legacy);
        auth.created_at = 42;
        assert_eq!(TokenPhase::of(&auth, now), TokenPhase::Fresh);

        auth.expires_in = Some(i64::MAX);
        auth.created_at = 1;
        assert_eq!(TokenPhase::of(&auth, 1), TokenPhase::Expired);
    }

    #[test]
    fn legacy_auth_without_created_at_refreshes_and_falls_back_to_the_stored_token() {
        let tree = tempfile::tempdir().unwrap();
        let mut legacy = login_expiring_in(3600);
        legacy.expires_in = None;
        legacy.created_at = 0;
        save_auth(tree.path(), &legacy).unwrap();

        let mut refreshed = login_expiring_in(3600);
        refreshed.access_token = "renewed".into();
        let auth = get_valid_auth_info_with_clock(
            tree.path(),
            |token| {
                assert_eq!(token, "current");
                Ok(refreshed.clone())
            },
            || 0,
        )
        .unwrap();
        assert_eq!(auth.access_token, "renewed");

        let auth = get_valid_auth_info_with_clock(
            tree.path(),
            |token| {
                assert_eq!(token, "current");
                Err(broker_status(503))
            },
            || 0,
        )
        .unwrap();
        assert_eq!(auth.access_token, "current");
    }

    #[test]
    fn a_slow_refresh_that_outlasts_the_token_never_reuses_the_expired_token() {
        let tree = tempfile::tempdir().unwrap();
        let now = now_epoch_secs();
        let mut auth = login_expiring_in(2);
        auth.created_at = now - 3600 + 2;
        save_auth(tree.path(), &auth).unwrap();

        let attempted = std::cell::Cell::new(false);
        let error = get_valid_auth_info_with_clock(
            tree.path(),
            |_| {
                attempted.set(true);
                Err(broker_status(503))
            },
            || {
                if attempted.get() {
                    now + 3
                } else {
                    now
                }
            },
        )
        .unwrap_err();
        assert_eq!(
            classify_auth_recovery_error(&error),
            AuthRecoveryFailureKind::Transient
        );
    }

    #[test]
    fn an_expired_token_retry_succeeds_once_the_broker_recovers() {
        let tree = tempfile::tempdir().unwrap();
        save_auth(tree.path(), &login_expiring_in(-1)).unwrap();
        let error = get_valid_auth_info_with(tree.path(), |_| Err(broker_status(503))).unwrap_err();
        assert_eq!(
            classify_auth_recovery_error(&error),
            AuthRecoveryFailureKind::Transient
        );

        let mut refreshed = login_expiring_in(3600);
        refreshed.access_token = "renewed".into();
        let auth = get_valid_auth_info_with(tree.path(), |_| Ok(refreshed.clone())).unwrap();
        assert_eq!(auth.access_token, "renewed");
    }

    #[test]
    fn a_login_replaced_during_a_failed_refresh_is_never_overwritten_by_the_old_one() {
        let tree = tempfile::tempdir().unwrap();
        let tree = tree.path();
        save_auth(tree, &login_expiring_in(120)).unwrap();
        let error = get_valid_auth_info_with(tree, |_| {
            let mut replacement = login_expiring_in(3600);
            replacement.access_token = "replacement".into();
            save_auth(tree, &replacement).unwrap();
            Err(broker_status(503))
        })
        .unwrap_err();
        assert_eq!(
            classify_auth_recovery_error(&error),
            AuthRecoveryFailureKind::Transient
        );
        assert_eq!(get_stored_auth(tree).unwrap().access_token, "replacement");
    }

    #[test]
    fn unauthorized_recovery_enforces_account_identity_but_adopts_a_rotated_token() {
        let tree = tempfile::tempdir().unwrap();
        let tree = tree.path();
        let mut stored = login_expiring_in(3600);
        stored.access_token = "rotated".into();
        save_auth(tree, &stored).unwrap();

        let adopted = recover_auth_after_unauthorized(tree, "stale", "user-1").unwrap();
        assert_eq!(adopted.access_token, "rotated");
        assert_eq!(adopted.user_id, "user-1");

        let switched = recover_auth_after_unauthorized(tree, "stale", "user-2").unwrap_err();
        assert!(format!("{switched:#}").contains("Login account changed"));
    }

    #[test]
    fn a_near_expiry_login_without_a_refresh_token_still_asks_for_login() {
        let tree = tempfile::tempdir().unwrap();
        let mut auth = login_expiring_in(120);
        auth.refresh_token = None;
        save_auth(tree.path(), &auth).unwrap();
        let error = get_valid_auth_info_with(tree.path(), |_| {
            Err(anyhow::Error::new(MissingRefreshToken))
        })
        .unwrap_err();
        assert_eq!(
            classify_auth_recovery_error(&error),
            AuthRecoveryFailureKind::ReauthenticationRequired
        );
    }

    /// A session with no client (degraded/test) must not spin: the poller
    /// reports `Pending` exactly once and then the thread exits, closing the
    /// channel. This exercises the send-then-stop control flow without a
    /// live server.
    #[test]
    fn spawn_poller_without_client_reports_pending_once_then_exits() {
        let session = LoginSession {
            state: "s".to_string(),
            login_url: "https://example/login".to_string(),
            client: None,
        };
        let rx = session.spawn_poller(Duration::from_millis(10));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap(),
            PollOutcome::Pending
        );
        // Thread has exited → sender dropped → channel disconnected.
        assert!(
            matches!(
                rx.recv_timeout(Duration::from_secs(2)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            ),
            "poller thread must exit after the no-client Pending report"
        );
    }

    /// Dropping the receiver must let the poller thread stop rather than
    /// leaking or panicking. With no client the thread returns immediately;
    /// the drop-before-recv path must simply be a clean no-op.
    #[test]
    fn spawn_poller_receiver_drop_is_clean() {
        let session = LoginSession {
            state: "s".to_string(),
            login_url: "https://example/login".to_string(),
            client: None,
        };
        let rx = session.spawn_poller(Duration::from_millis(10));
        drop(rx); // caller cancelled before reading — must not panic.
    }

    #[test]
    fn auth_recovery_failure_classifies_statuses_and_local_errors() {
        let transient = anyhow::Error::new(RefreshHttpStatus {
            status: 503,
            body: "unavailable".to_string(),
        });
        assert_eq!(
            classify_auth_recovery_error(&transient),
            AuthRecoveryFailureKind::Transient
        );

        let rejected = anyhow::Error::new(RefreshHttpStatus {
            status: 401,
            body: "invalid refresh token".to_string(),
        });
        assert_eq!(
            classify_auth_recovery_error(&rejected),
            AuthRecoveryFailureKind::ReauthenticationRequired
        );

        let proxy_challenge = anyhow::Error::new(RefreshHttpStatus {
            status: 407,
            body: "proxy authentication required".to_string(),
        })
        .context("Token expired and refresh failed");
        assert_eq!(
            classify_auth_recovery_error(&proxy_challenge),
            AuthRecoveryFailureKind::Local
        );

        // An unlisted 5xx (e.g. 501/505) is still transient; an unlisted 4xx
        // (e.g. a relocated broker returning 404) prompts re-login instead of
        // falling through to an opaque local error.
        let unlisted_server = anyhow::Error::new(RefreshHttpStatus {
            status: 501,
            body: "not implemented".to_string(),
        });
        assert_eq!(
            classify_auth_recovery_error(&unlisted_server),
            AuthRecoveryFailureKind::Transient
        );
        let unlisted_client = anyhow::Error::new(RefreshHttpStatus {
            status: 404,
            body: "not found".to_string(),
        });
        assert_eq!(
            classify_auth_recovery_error(&unlisted_client),
            AuthRecoveryFailureKind::ReauthenticationRequired
        );

        // A successful-but-unparseable broker body is deterministic → re-login,
        // not a retryable decode failure.
        let unparseable = anyhow::Error::new(UnexpectedBrokerResponse);
        assert_eq!(
            classify_auth_recovery_error(&unparseable),
            AuthRecoveryFailureKind::ReauthenticationRequired
        );

        let local = anyhow::anyhow!("failed to persist auth.toml");
        assert_eq!(
            classify_auth_recovery_error(&local),
            AuthRecoveryFailureKind::Local
        );
    }

    #[test]
    fn auth_store_lock_serializes_concurrent_writers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};

        let temp = tempfile::tempdir().unwrap();
        let lock_path = temp.path().join("auth-refresh.lock");
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(3));
        let mut workers = Vec::new();

        for _ in 0..2 {
            let lock_path = lock_path.clone();
            let active = active.clone();
            let max_active = max_active.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                with_auth_lock_file(&lock_path, || {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
                .unwrap();
            }));
        }
        barrier.wait();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn checked_auth_read_distinguishes_invalid_data_from_logout() {
        let temp = tempfile::tempdir().unwrap();
        let auth_path = temp.path().join("auth.toml");
        assert!(read_stored_auth_at(&auth_path).unwrap().is_none());

        std::fs::write(&auth_path, "").unwrap();
        assert!(read_stored_auth_at(&auth_path).is_err());
        assert!(read_stored_auth_at(&auth_path).ok().flatten().is_none());
    }

    #[test]
    fn strip_force_login_removes_trailing_param() {
        let url = "https://atomgit.com/oauth/authorize?client_id=abc&state=xyz&force_login=true";
        assert_eq!(
            strip_force_login(url),
            "https://atomgit.com/oauth/authorize?client_id=abc&state=xyz"
        );
    }

    #[test]
    fn strip_force_login_removes_middle_param() {
        let url = "https://atomgit.com/oauth/authorize?client_id=abc&force_login=true&state=xyz";
        assert_eq!(
            strip_force_login(url),
            "https://atomgit.com/oauth/authorize?client_id=abc&state=xyz"
        );
    }

    #[test]
    fn strip_force_login_removes_only_param() {
        let url = "https://atomgit.com/oauth/authorize?force_login=true";
        assert_eq!(
            strip_force_login(url),
            "https://atomgit.com/oauth/authorize"
        );
    }

    #[test]
    fn strip_force_login_removes_first_of_many() {
        let url = "https://atomgit.com/oauth/authorize?force_login=true&state=xyz";
        assert_eq!(
            strip_force_login(url),
            "https://atomgit.com/oauth/authorize?state=xyz"
        );
    }

    #[test]
    fn strip_force_login_passthrough_when_absent() {
        let url = "https://atomgit.com/oauth/authorize?client_id=abc&state=xyz";
        assert_eq!(strip_force_login(url), url);
    }

    // ----- classify_input (ESC vs escape-sequence disambiguation) -----

    #[test]
    fn classify_input_bare_esc_cancels() {
        assert_eq!(classify_input(&[0x1B]), EscOutcome::Cancelled);
    }

    #[test]
    fn classify_input_arrow_key_ignored() {
        // Up arrow = ESC [ A — three bytes arriving in a single read.
        assert_eq!(classify_input(b"\x1B[A"), EscOutcome::OtherInput);
    }

    #[test]
    fn classify_input_alt_letter_ignored() {
        // Alt+a delivered as ESC + 'a' on most terminals.
        assert_eq!(classify_input(b"\x1Ba"), EscOutcome::OtherInput);
    }

    #[test]
    fn classify_input_normal_byte_ignored() {
        assert_eq!(classify_input(b"q"), EscOutcome::OtherInput);
    }

    #[test]
    fn classify_input_empty_is_timeout() {
        assert_eq!(classify_input(&[]), EscOutcome::Timeout);
    }

    #[test]
    fn classify_input_pasted_text_ignored() {
        assert_eq!(classify_input(b"hello\n"), EscOutcome::OtherInput);
    }

    #[test]
    fn classify_input_csi_color_code_ignored() {
        // Bracketed-paste / OSC sequences and other CSI fragments must
        // not be mistaken for ESC. `\x1B[31m` = SGR red.
        assert_eq!(classify_input(b"\x1B[31m"), EscOutcome::OtherInput);
    }

    // ----- sanitize_base_url -----

    #[test]
    fn sanitize_adds_http_if_no_scheme() {
        assert_eq!(sanitize_base_url("127.0.0.1:8765"), "http://127.0.0.1:8765");
    }

    #[test]
    fn sanitize_preserves_http_scheme() {
        assert_eq!(
            sanitize_base_url("http://127.0.0.1:8765"),
            "http://127.0.0.1:8765"
        );
    }

    #[test]
    fn sanitize_preserves_https_scheme() {
        assert_eq!(
            sanitize_base_url("https://acs.example.com"),
            "https://acs.example.com"
        );
    }

    #[test]
    fn sanitize_strips_trailing_slash() {
        assert_eq!(
            sanitize_base_url("http://127.0.0.1:8765/"),
            "http://127.0.0.1:8765"
        );
        assert_eq!(
            sanitize_base_url("http://127.0.0.1:8765///"),
            "http://127.0.0.1:8765"
        );
    }

    #[test]
    fn sanitize_trims_whitespace() {
        assert_eq!(
            sanitize_base_url("  http://127.0.0.1:8765  "),
            "http://127.0.0.1:8765"
        );
    }

    #[test]
    fn sanitize_no_scheme_with_trailing_slash() {
        assert_eq!(
            sanitize_base_url("127.0.0.1:8765/"),
            "http://127.0.0.1:8765"
        );
    }

    #[test]
    fn connect_error_yields_hint_timeout_does_too() {
        // A builder timeout produces a timeout-class reqwest error.
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_millis(1))
            .timeout(std::time::Duration::from_millis(1))
            .build()
            .unwrap();
        // 203.0.113.0/24 is TEST-NET-3 (RFC 5737) — guaranteed unroutable, so this
        // fails at connect/timeout without depending on any real host.
        let err = client
            .get("http://203.0.113.1:81/")
            .send()
            .expect_err("must fail");
        assert!(
            super::network_connect_hint(&err).is_some(),
            "connect/timeout error must yield a hint, got: {err:?}"
        );
    }

    #[test]
    fn non_network_error_yields_no_hint() {
        // A decode error is neither connect nor timeout → no hint.
        // Build any reqwest::Error that is not connect/timeout by parsing a bad URL.
        let err = reqwest::blocking::Client::new()
            .get("http://")
            .build()
            .expect_err("bad url builds an error");
        assert!(super::network_connect_hint(&err).is_none(), "got: {err:?}");
    }

    #[test]
    fn with_login_context_leads_with_ctx_and_adds_hint_on_connect_error() {
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_millis(1))
            .timeout(std::time::Duration::from_millis(1))
            .build()
            .unwrap();
        // TEST-NET-3 (RFC 5737) — unroutable, fails at connect/timeout.
        let res = client.get("http://203.0.113.1:81/").send();
        let err = super::with_login_context(res, "Failed to call /auth/test").unwrap_err();
        let chain = format!("{err:#}");
        assert!(
            chain.starts_with("Failed to call /auth/test"),
            "ctx must lead: {chain}"
        );
        // Which hint follows the context depends on whether the resolver
        // configuration the musl artifacts read exists on this host, so the
        // expectation follows that too. Pinning the proxy wording alone would fail
        // on a host without the file — a container, a chroot — for a case that has
        // nothing to do with the proxy path.
        if super::resolver_config_unreadable() {
            assert!(
                chain.contains("/etc/resolv.conf") || chain.contains("proot"),
                "resolver hint present: {chain}"
            );
        } else {
            assert!(
                chain.contains("/proxy") || chain.contains("HTTPS_PROXY"),
                "hint present: {chain}"
            );
        }
    }
}
