// crates/atomcode-core/src/coding_plan/client.rs
//
// Blocking HTTP client for the three CodingPlan REST endpoints. Reuses the
// OAuth token already on disk (from `atomcode_auth`) — the token authenticates
// both `atomgit.com` and `api.gitcode.com` (same backend, different front
// domains). Every request carries `ATOMCODE_USER_AGENT` so AtomGit's
// API gateway sees a consistent identifier.
//
// Blocking (not async) is deliberate: the coding-plan flow runs synchronously
// before / outside the agent event loop. Async would force tokio::block_on
// or channel plumbing at every call site for zero concurrency benefit.

use anyhow::{anyhow, Context, Result};
use atomcode_config::i18n::{t as pt, Msg as PMsg};

use super::types::{ClaimResponse, ModelEntry, PlanType, StatusResponse};
use atomcode_auth as auth;

/// Return the CodingPlan REST API base URL.
///
/// Resolved by [`atomcode_config::endpoints::codingplan_api_base`]: the
/// `ATOMCODE_CODINGPLAN_API_BASE` override, else the deployment profile's
/// default. Cached there for the process lifetime, so every call in one
/// claim/status flow targets the same host.
pub fn api_base_url() -> String {
    atomcode_config::endpoints::codingplan_api_base().to_string()
}

/// Typed error surfaced when the API rejects the bearer token (401/403).
///
/// Carried inside `anyhow::Error` by every `Client` method so the
/// orchestrator can `downcast_ref::<AuthExpired>()` and decide to
/// re-run OAuth instead of just printing the failure. Before this
/// existed `/codingplan` would emit "already logged in" + "claim failed
/// — run `atomcode login` again" and leave the user to do it manually,
/// even though `/login` would have fixed it in one step.
///
/// The Display text matches the legacy error string verbatim so
/// rendered reports stay byte-identical when no recovery happens
/// (e.g. running `atomcode` against a server we never reach for
/// re-auth, or a non-interactive scripted invocation).
#[derive(Debug)]
pub struct AuthExpired {
    pub status: u16,
}

impl std::fmt::Display for AuthExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            pt(PMsg::PlanAuthenticationFailedRunAtomcodeLoginAgain {
                status: &self.status.to_string()
            })
        )
    }
}

impl std::error::Error for AuthExpired {}

/// No CodingPlan login is stored. A type of its own, so that a caller deciding
/// on it does not depend on the language its text is written in.
#[derive(Debug)]
pub struct NotLoggedIn;

impl std::fmt::Display for NotLoggedIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&pt(PMsg::PlanLoggedRunAtomcodeLoginCodingplanFlow))
    }
}

impl std::error::Error for NotLoggedIn {}

/// True iff `err` (or any error in its cause chain) is an `AuthExpired`.
/// Centralised so the orchestrator and shell callers agree on what
/// "stale token" looks like — anywhere we want to decide "rerun OAuth?"
/// goes through here.
pub fn is_auth_expired(err: &anyhow::Error) -> bool {
    err.is::<AuthExpired>() || err.chain().any(|cause| cause.is::<AuthExpired>())
}

fn token_error(error: anyhow::Error) -> anyhow::Error {
    if auth::classify_auth_recovery_error(&error)
        == auth::AuthRecoveryFailureKind::ReauthenticationRequired
    {
        error.context(AuthExpired { status: 401 })
    } else {
        error
    }
}

/// Token-authenticated blocking REST client for CodingPlan endpoints.
pub struct Client {
    http: auth::http::BrokerClient,
    token: String,
}

impl Client {
    /// Send once with the current client. For a managed-service connect failure,
    /// try a freshly built TLS-1.2 client exactly once; only a successful
    /// transport round-trip proves the downgrade and latches it process-wide.
    fn send_with_tls_fallback<F>(
        &self,
        url: &str,
        fallback_attempted: &std::cell::Cell<bool>,
        build_request: F,
    ) -> Result<reqwest::blocking::Response>
    where
        F: Fn(&reqwest::blocking::Client) -> reqwest::blocking::RequestBuilder,
    {
        let was_capped = atomcode_config::tls::should_cap_url(url);
        match self.http.for_request(was_capped)?.send(&build_request) {
            Err(first)
                if atomcode_config::tls::should_try_fallback(
                    url,
                    was_capped,
                    auth::http::warrants_tls_retry(&first),
                ) && !fallback_attempted.replace(true) =>
            {
                let response = self.http.for_request(true)?.send(build_request)?;
                atomcode_config::tls::latch_managed_tls12();
                Ok(response)
            }
            other => Ok(other?),
        }
    }

    /// Build a client using the currently-stored OAuth token. Refreshes
    /// the token if expired. Errors with a user-facing message if the
    /// user isn't logged in.
    ///
    /// `user_dir` is the user tree whose `auth.toml` holds the login.
    pub fn from_stored_auth(user_dir: &std::path::Path) -> Result<Self> {
        if !auth::is_logged_in(user_dir) {
            return Err(NotLoggedIn.into());
        }
        // A failed transport is not evidence that the broker rejected a token.
        Self::with_token(auth::get_valid_token(user_dir).map_err(token_error)?)
    }

    pub(crate) fn with_token(token: String) -> Result<Self> {
        let http =
            auth::http::BrokerClient::new(atomcode_config::tls::should_cap_url(&api_base_url()))
                .context(pt(PMsg::PlanFailedBuildCodingplanHttpClient))?;
        Ok(Self { http, token })
    }

    /// `POST /coding-plan/claim-v2` — claim a specific CodingPlan tier.
    /// Server reports `duplicate=true` when the user already holds the
    /// tier (or a higher one); callers should treat that as success and
    /// stop the cascade rather than retrying lower tiers — those would
    /// either also report duplicate or unnecessarily downgrade.
    ///
    /// Body shape: `{"plan_type": "Max" | "Pro" | "Lite"}`. The user
    /// asked us to start at Max and walk down, so the orchestrator
    /// (`step_claim`) calls this in `PlanType::CASCADE_ORDER`.
    pub fn claim_v2(&self, plan_type: PlanType) -> Result<ClaimResponse> {
        let url = format!("{}/coding-plan/claim-v2", api_base_url());
        let body_str = format!(r#"{{"plan_type":"{}"}}"#, plan_type.as_str());
        let fallback_attempted = std::cell::Cell::new(false);
        // Retry transient transport failures ("error sending request"): the POST never
        // reached the server on a send error, so re-sending cannot double-claim.
        let resp = with_retries(&CODING_PLAN_RETRY_BACKOFFS, is_transient_send_error, || {
            self.send_with_tls_fallback(&url, &fallback_attempted, |http| {
                http.post(&url)
                    .bearer_auth(&self.token)
                    .header("Content-Type", "application/json")
                    .body(body_str.clone())
            })
        })
        .with_context(|| format!("POST {} failed", url))?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(anyhow::Error::new(AuthExpired {
                status: status.as_u16(),
            }));
        }
        let body = resp.text().unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!("{}", format_api_error("claim-v2", status, &body)));
        }
        serde_json::from_str::<ClaimResponse>(&body).with_context(|| {
            pt(PMsg::PlanParseClaimV2ResponseBody {
                body: &truncate_for_error(&body, 200).to_string(),
            })
            .into_owned()
        })
    }

    /// `GET /coding-plan/models-v3?plan_type=<tier>` — model catalogue
    /// from the v2 endpoint. Every entry now carries `plan_available`
    /// telling the caller whether the user's tier covers that model;
    /// the renderer uses it to apply strikethrough on locked entries.
    /// Empty list is a legitimate return when the entitlement hasn't
    /// been provisioned yet.
    pub fn list_models_v3(&self, plan_type: PlanType) -> Result<Vec<ModelEntry>> {
        let url = format!(
            "{}/coding-plan/models-v3?plan_type={}",
            api_base_url(),
            plan_type.as_str()
        );
        let fallback_attempted = std::cell::Cell::new(false);
        let resp = with_retries(&CODING_PLAN_RETRY_BACKOFFS, is_transient_send_error, || {
            self.send_with_tls_fallback(&url, &fallback_attempted, |http| {
                http.get(&url).bearer_auth(&self.token)
            })
        })
        .with_context(|| format!("GET {} failed", url))?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(anyhow::Error::new(AuthExpired {
                status: status.as_u16(),
            }));
        }
        let body = resp.text().unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!("{}", format_api_error("models-v3", status, &body)));
        }
        serde_json::from_str::<Vec<ModelEntry>>(&body).with_context(|| {
            pt(PMsg::PlanParseModelsV3ResponseBody {
                body: &truncate_for_error(&body, 200).to_string(),
            })
            .into_owned()
        })
    }

    /// `GET /coding-plan/status-v2` — audit/quota/expiry snapshot. The endpoint
    /// uses the shared [`StatusResponse`] envelope.
    pub fn status_v2(&self) -> Result<StatusResponse> {
        let url = format!("{}/coding-plan/status-v2", api_base_url());
        let fallback_attempted = std::cell::Cell::new(false);
        let resp = with_retries(&CODING_PLAN_RETRY_BACKOFFS, is_transient_send_error, || {
            self.send_with_tls_fallback(&url, &fallback_attempted, |http| {
                http.get(&url).bearer_auth(&self.token)
            })
        })
        .with_context(|| format!("GET {} failed", url))?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(anyhow::Error::new(AuthExpired {
                status: status.as_u16(),
            }));
        }
        let body = resp.text().unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!("{}", format_api_error("status-v2", status, &body)));
        }
        serde_json::from_str::<StatusResponse>(&body).with_context(|| {
            pt(PMsg::PlanParseStatusV2ResponseBody {
                body: &truncate_for_error(&body, 200).to_string(),
            })
            .into_owned()
        })
    }

    /// GET the 60-day CodingPlan usage (no date params — server defaults to
    /// 60 days). Mirrors `status_v2`'s blocking client + bearer auth +
    /// timeout + retry + auth-error promotion.
    pub fn usage(&self) -> Result<crate::usage::UsageResponse> {
        let url = format!("{}/coding-plan/usage", api_base_url());
        let fallback_attempted = std::cell::Cell::new(false);
        let resp = with_retries(&CODING_PLAN_RETRY_BACKOFFS, is_transient_send_error, || {
            self.send_with_tls_fallback(&url, &fallback_attempted, |http| {
                http.get(&url).bearer_auth(&self.token)
            })
        })
        .with_context(|| format!("GET {} failed", url))?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(anyhow::Error::new(AuthExpired {
                status: status.as_u16(),
            }));
        }
        let body = resp.text().unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!("{}", format_api_error("usage", status, &body)));
        }
        crate::usage::parse_usage(&body).with_context(|| {
            pt(PMsg::PlanParseUsageResponseBody {
                body: &truncate_for_error(&body, 200).to_string(),
            })
            .into_owned()
        })
    }
}

fn truncate_for_error(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{}…", head)
    }
}

/// Format a non-2xx response from any CodingPlan endpoint into a
/// user-facing error string. Tries three body shapes in priority order:
///
///   1. Product payload `{"message": "..."}` (non-empty) — shown verbatim
///      (e.g. `全平台日限额已满` from a 429).
///   2. Spring default error body `{"timestamp":..,"status":..,"error":..,
///      "path":".."}` — rendered with `CodingPlanEndpointDown`
///      so the user sees which endpoint 404'd without staring at raw JSON.
///   3. Raw text fallback — `CodingPlan <descriptor> returned <status> — <body>`
///      with a 200-char body cap.
///
/// Shapes 1/2 require an object body; anything else (e.g. an HTML error page
/// from a proxy or CDN) skips the parse and goes straight to shape 3.
///
/// `descriptor` is a short name for the caller (`claim` / `models` /
/// `status`) used only in shape-3 fallback where no structured info exists.
fn format_api_error(descriptor: &str, status: reqwest::StatusCode, body: &str) -> String {
    if body.trim_start().starts_with('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
            // Shape 1: product payload with non-empty `message`.
            if let Some(msg) = val.get("message").and_then(|v| v.as_str()) {
                if !msg.is_empty() {
                    return msg.to_string();
                }
            }
            // Shape 2: Spring error body with `path` (and no usable message).
            if let Some(path) = val.get("path").and_then(|v| v.as_str()) {
                return atomcode_config::i18n::t(
                    atomcode_config::i18n::Msg::CodingPlanEndpointDown {
                        status: status.as_u16(),
                        path,
                    },
                )
                .into_owned();
            }
        }
    }
    // Shape 3: raw text fallback.
    pt(PMsg::PlanCodingplanReturned {
        descriptor: &descriptor.to_string(),
        status: &status.to_string(),
        body: &truncate_for_error(body, 200).to_string(),
    })
    .into_owned()
}

/// Backoff between retry attempts for the CodingPlan HTTP requests. Length = number of
/// RETRIES (2 ⇒ up to 3 total attempts).
const CODING_PLAN_RETRY_BACKOFFS: [std::time::Duration; 2] = [
    std::time::Duration::from_millis(400),
    std::time::Duration::from_millis(1200),
];

/// A reqwest error worth retrying: a TRANSPORT-layer failure where the request did not reach
/// the server (connect / timeout / send), so re-sending is safe even for a POST — the server
/// never processed the first attempt (an HTTP error STATUS would come back as `Ok(resp)`, not
/// a send `Err`). Also walks the source chain for a transient transport `io::Error` (a stale
/// keep-alive reset, etc. — the "error sending request" class).
fn is_transient_send_error(error: &anyhow::Error) -> bool {
    let Some(e) = error.downcast_ref::<reqwest::Error>() else {
        return false;
    };
    use std::error::Error;
    if e.is_timeout() || e.is_connect() || e.is_request() {
        return true;
    }
    let mut src = e.source();
    while let Some(s) = src {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            use std::io::ErrorKind::*;
            if matches!(
                io.kind(),
                ConnectionReset
                    | ConnectionAborted
                    | BrokenPipe
                    | UnexpectedEof
                    | TimedOut
                    | NotConnected
            ) {
                return true;
            }
        }
        src = s.source();
    }
    false
}

/// Call `f`, retrying on transient errors with `backoffs` sleeps between attempts. Returns the
/// first `Ok`, or the last `Err` once a non-transient error occurs or the backoffs run out.
/// Generic (no reqwest types) so the retry/stop logic is unit-testable in isolation.
fn with_retries<T, E, F>(
    backoffs: &[std::time::Duration],
    is_transient: impl Fn(&E) -> bool,
    mut f: F,
) -> std::result::Result<T, E>
where
    F: FnMut() -> std::result::Result<T, E>,
{
    let mut attempt = 0usize;
    loop {
        match f() {
            Ok(t) => return Ok(t),
            Err(e) => {
                if attempt < backoffs.len() && is_transient(&e) {
                    std::thread::sleep(backoffs[attempt]);
                    attempt += 1;
                } else {
                    return Err(e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Duration;

    #[test]
    fn with_retries_retries_transient_then_succeeds() {
        let calls = Cell::new(0);
        let r: Result<i32, &str> = with_retries(
            &[Duration::ZERO, Duration::ZERO],
            |_| true,
            || {
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Err("transient")
                } else {
                    Ok(42)
                }
            },
        );
        assert_eq!(r, Ok(42));
        assert_eq!(calls.get(), 3, "two retries then success");
    }

    #[test]
    fn with_retries_does_not_retry_non_transient() {
        let calls = Cell::new(0);
        let r: Result<i32, &str> = with_retries(
            &[Duration::ZERO, Duration::ZERO],
            |_| false,
            || {
                calls.set(calls.get() + 1);
                Err("permanent")
            },
        );
        assert_eq!(r, Err("permanent"));
        assert_eq!(calls.get(), 1, "non-transient ⇒ no retry");
    }

    #[test]
    fn with_retries_exhausts_backoffs_then_returns_last_err() {
        let calls = Cell::new(0);
        let r: Result<i32, &str> = with_retries(
            &[Duration::ZERO],
            |_| true,
            || {
                calls.set(calls.get() + 1);
                Err("always")
            },
        );
        assert_eq!(r, Err("always"));
        assert_eq!(calls.get(), 2, "1 backoff ⇒ 1 retry ⇒ 2 attempts total");
    }

    #[test]
    fn refresh_transport_failure_does_not_restart_login() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let error = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
            .post(format!("http://{addr}/oauth/refresh"))
            .send()
            .unwrap_err();
        let error =
            token_error(anyhow::Error::new(error).context("Token expired and refresh failed"));
        assert!(!is_auth_expired(&error));
        assert_eq!(
            auth::classify_auth_recovery_error(&error),
            auth::AuthRecoveryFailureKind::Transient
        );
    }

    #[test]
    fn missing_credentials_still_restart_login() {
        let home = tempfile::tempdir().unwrap();
        let mut auth = auth::AuthInfo {
            access_token: "expired".into(),
            token_type: "Bearer".into(),
            refresh_token: None,
            expires_in: Some(1),
            created_at: 1,
            user: auth::UserInfo {
                id: "1".into(),
                username: "fixture".into(),
                name: None,
                email: None,
                avatar_url: None,
            },
        };
        auth::save_auth(home.path(), &auth).unwrap();
        let error = Client::from_stored_auth(home.path()).err().unwrap();
        assert!(is_auth_expired(&error));

        auth.access_token.clear();
        auth.expires_in = None;
        auth::save_auth(home.path(), &auth).unwrap();
        let error = Client::from_stored_auth(home.path()).err().unwrap();
        assert!(is_auth_expired(&error));
    }

    /// `AuthExpired` must Display identically to the legacy
    /// `anyhow!("authentication failed (NNN) — run `atomcode login` again")`
    /// string so existing renderers / log scrapers / users that grep
    /// for the hint don't see a stealth wording change.
    #[test]
    fn auth_expired_display_matches_legacy_string() {
        let e = AuthExpired { status: 401 };
        assert_eq!(
            e.to_string(),
            "authentication failed (401) — run `atomcode login` again"
        );
        let e = AuthExpired { status: 403 };
        assert_eq!(
            e.to_string(),
            "authentication failed (403) — run `atomcode login` again"
        );
    }

    /// `is_auth_expired` finds the marker on a direct `AuthExpired`
    /// error AND through the `with_context` chain that callers wrap
    /// around it ("build client: ...", "list models-v3: ..."). Without
    /// walking the chain we'd miss it the moment any step layers a
    /// context onto the original anyhow::Error.
    #[test]
    fn is_auth_expired_walks_cause_chain() {
        let raw = anyhow::Error::new(AuthExpired { status: 401 });
        assert!(is_auth_expired(&raw));

        let wrapped: anyhow::Error = Err::<(), _>(anyhow::Error::new(AuthExpired { status: 401 }))
            .context("list models-v3")
            .unwrap_err();
        assert!(is_auth_expired(&wrapped));

        let unrelated = anyhow!("some other failure");
        assert!(!is_auth_expired(&unrelated));
    }

    #[test]
    fn format_api_error_extracts_message_from_product_payload() {
        let body = r#"{"success":false,"duplicate":false,"message":"全平台日限额已满"}"#;
        let msg = format_api_error("claim", reqwest::StatusCode::TOO_MANY_REQUESTS, body);
        assert_eq!(msg, "全平台日限额已满");
    }

    #[test]
    fn format_api_error_uses_path_from_spring_error_body() {
        let body = r#"{"timestamp":"2026-04-23T06:44:11.638+00:00","status":404,"error":"Not Found","path":"/api/v5/coding-plan/claim"}"#;
        let msg = format_api_error("claim", reqwest::StatusCode::NOT_FOUND, body);
        assert_eq!(
            msg,
            "HTTP 404: this endpoint is not available now (/api/v5/coding-plan/claim)"
        );
    }

    #[test]
    fn format_api_error_path_takes_precedence_when_message_empty() {
        let body = r#"{"message":"","path":"/api/v5/coding-plan/models"}"#;
        let msg = format_api_error("models", reqwest::StatusCode::NOT_FOUND, body);
        assert_eq!(
            msg,
            "HTTP 404: this endpoint is not available now (/api/v5/coding-plan/models)"
        );
    }

    #[test]
    fn format_api_error_falls_back_on_non_json_body() {
        let body = "<html>502 Bad Gateway</html>";
        let msg = format_api_error("status", reqwest::StatusCode::BAD_GATEWAY, body);
        assert!(msg.contains("502"), "status code missing: {}", msg);
        assert!(
            msg.contains("CodingPlan status"),
            "descriptor missing: {}",
            msg
        );
        assert!(
            msg.contains("502 Bad Gateway"),
            "body should be echoed: {}",
            msg
        );
    }

    #[test]
    fn format_api_error_parses_object_body_with_leading_whitespace() {
        // The `{` guard must tolerate leading whitespace before the object.
        let body = "  \n {\"message\":\"全平台日限额已满\"}";
        let msg = format_api_error("claim", reqwest::StatusCode::TOO_MANY_REQUESTS, body);
        assert_eq!(msg, "全平台日限额已满");
    }

    #[test]
    fn format_api_error_falls_back_on_json_with_no_known_fields() {
        let body = r#"{"foo":"bar"}"#;
        let msg = format_api_error("claim", reqwest::StatusCode::INTERNAL_SERVER_ERROR, body);
        assert!(msg.contains("500"), "status code missing: {}", msg);
        assert!(
            msg.contains("CodingPlan claim"),
            "descriptor missing: {}",
            msg
        );
    }

    #[test]
    fn format_api_error_message_wins_over_path_when_both_present() {
        let body = r#"{"message":"全平台日限额已满","path":"/api/v5/coding-plan/claim"}"#;
        let msg = format_api_error("claim", reqwest::StatusCode::TOO_MANY_REQUESTS, body);
        assert_eq!(msg, "全平台日限额已满");
    }
}
