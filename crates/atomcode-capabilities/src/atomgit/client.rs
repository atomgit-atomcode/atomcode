//! Async AtomGit HTTP client. One reqwest client; the bearer token is fetched from
//! the [`TokenProvider`](super::TokenProvider) per request (so refresh works). All
//! methods map failures to a user-facing `String` (tools turn that into an error
//! ToolResult).

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderValue, AUTHORIZATION};
use serde::de::DeserializeOwned;
use serde::Serialize;

use super::comments::CommentWrite;
use super::models::Comment;
use super::{AtomgitConfig, TokenProvider};

const REQUEST_TIMEOUT_SECS: u64 = 30;

/// Read-only 429 backoff bounds (mirroring ag-cli's bounded rate-limit retry). Only
/// honoured when the platform supplies a valid, positive `Retry-After`; without one
/// the existing "report unknown recovery, do not retry" behaviour is kept.
const READ_RATE_LIMIT_MAX_RETRIES: u32 = 2;
const READ_RATE_LIMIT_MAX_DELAY_SECS: u64 = 30;

/// How long the question whether the login is still accepted may take.
const LOGIN_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

// Keep only sanitized diagnostic headers with the response. The bearer used
// for this request is available in send(), even if the provider later refreshes it.
struct ApiResponse {
    raw: reqwest::Response,
    details: String,
}

impl ApiResponse {
    /// A failed read can never establish an empty response. Include the
    /// request context but never echo deserializer errors or raw JSON values.
    async fn write<T>(
        self,
        decode: impl FnOnce(&[u8]) -> Result<T, &'static str>,
    ) -> Result<T, String> {
        let Self { raw, details } = self;
        let status = raw.status().as_u16();
        let unknown = |reason: &str| {
            uncertain(format!(
                "AtomGit write (HTTP {status}): {reason}. {details}"
            ))
        };
        let bytes = raw
            .bytes()
            .await
            .map_err(|_| unknown("response body could not be read"))?;
        decode(&bytes).map_err(unknown)
    }

    async fn written_json<T: DeserializeOwned>(self) -> Result<T, String> {
        self.write(|bytes| {
            let value = serde_json::from_slice(bytes).map_err(|_| "invalid JSON response")?;
            check_write_status(&value)?;
            serde_json::from_value(value).map_err(|_| "unexpected response format")
        })
        .await
    }

    // DELETE and link/unlink do not require a JSON response. Respect explicit
    // failures if an endpoint does send an envelope.
    async fn status_only(self) -> Result<(), String> {
        self.write(|bytes| {
            if let Ok(value) = serde_json::from_slice(bytes) {
                check_write_status(&value)?;
            }
            Ok(())
        })
        .await
    }
}

/// Reject explicit business errors even on HTTP 2xx. A true result means an
/// explicit success flag was present. A normal resource has no such flag.
pub(super) fn check_write_status(data: &serde_json::Value) -> Result<bool, &'static str> {
    let mut acknowledged = false;
    for key in ["ok", "success"] {
        if let Some(flag) = data.get(key) {
            match flag.as_bool() {
                Some(true) => acknowledged = true,
                Some(false) => return Err("server reported a failed write"),
                None => return Err("invalid write status"),
            }
        }
    }
    for key in ["error", "errors"] {
        if let Some(error) = data.get(key) {
            if !(error.is_null()
                || error == false
                || error == ""
                || error.as_array().is_some_and(Vec::is_empty))
            {
                return Err("server reported a write error");
            }
        }
    }

    Ok(acknowledged)
}

/// Rows of a list, and how many the platform has in all, when it says so.
pub struct Listed<T> {
    pub rows: Vec<T>,
    pub total: Option<usize>,
}

/// The largest page the platform gives.
const MAX_PER_PAGE: usize = 100;
/// The most rows one listing collects, over as many pages as that takes.
pub const MAX_LISTED: usize = 500;

/// Thin async wrapper over the AtomGit REST API.
pub struct AtomgitClient {
    http: reqwest::Client,
    base_url: String,
    token: Arc<dyn TokenProvider>,
}

impl AtomgitClient {
    /// Build the client. Errors only if the TLS/HTTP stack fails to initialise.
    pub fn new(cfg: AtomgitConfig) -> Result<Self, String> {
        let http = crate::proxy::apply_async_proxy_policy(reqwest::Client::builder())
            .user_agent(cfg.user_agent)
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .build()
            .map_err(|e| format!("failed to build AtomGit HTTP client: {e}"))?;
        let base_url = cfg.base_url.trim_end_matches('/').to_string();
        Ok(Self {
            http,
            base_url,
            token: cfg.token,
        })
    }

    fn url(&self, path: &str) -> String {
        // All callers pass an absolute path (e.g. "/repos/{owner}/{repo}"); catch a
        // future caller that forgets the leading slash before it silently malforms
        // the URL. No-op in release.
        debug_assert!(
            path.starts_with('/'),
            "atomgit path must start with '/': {path}"
        );
        format!("{}{}", self.base_url, path)
    }

    /// What the token provider answers, off the async runtime.
    async fn ask_tokens<T: Send + 'static>(
        &self,
        ask: impl FnOnce(&dyn TokenProvider) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let tokens = self.token.clone();
        tokio::task::spawn_blocking(move || ask(&*tokens))
            .await
            .map_err(|e| format!("AtomGit login could not be read: {e}"))?
    }

    /// Whether the platform refuses this login. Some lists answer 500 instead of 401 to
    /// one it no longer accepts; `/user` says which it is. No clear answer is a no.
    async fn login_refused(&self, token: &str) -> bool {
        let check = self
            .http
            .get(self.url("/user"))
            .bearer_auth(token)
            .header("Accept", "application/json")
            .timeout(LOGIN_CHECK_TIMEOUT);
        let answer = check.send().await;
        answer.is_ok_and(|answer| answer.status() == reqwest::StatusCode::UNAUTHORIZED)
    }

    /// Attach auth + Accept, send, and turn transport / non-2xx into `Err(String)`.
    /// A login the platform refuses (401) is renewed once and the request sent again; a
    /// refused write did not happen, so that is as safe for those. A read answered with
    /// 500 gets the same when the login turns out to be refused; a write does not, as it
    /// may have happened.
    /// A read-only (GET/HEAD) 429 that carries a valid, bounded `Retry-After` is
    /// waited out and retried (capped) before the error is surfaced — mirroring
    /// ag-cli's bounded rate-limit retry. Writes and 429s without a usable header
    /// keep the existing "report unknown recovery, do not retry" behaviour.
    async fn send(&self, req: reqwest::RequestBuilder) -> Result<ApiResponse, String> {
        let mut token = self.ask_tokens(|tokens| tokens.token()).await?;
        let mut request = req
            .bearer_auth(&token)
            .header("Accept", "application/json")
            .build()
            .map_err(|e| format!("AtomGit request could not be built: {}", e.without_url()))?;
        let writing =
            request.method() != reqwest::Method::GET && request.method() != reqwest::Method::HEAD;
        let mut retries = 0;
        let mut renewed = false;
        let resp = loop {
            // Without a copy, which a body may not allow, it is just not sent again.
            let next = request.try_clone();
            let resp = self.http.execute(request).await.map_err(|e| {
                let message = format!("AtomGit request failed: {}", e.without_url());
                if writing {
                    uncertain(message)
                } else {
                    message
                }
            })?;
            let refused = match resp.status() {
                _ if renewed => false,
                reqwest::StatusCode::UNAUTHORIZED => true,
                reqwest::StatusCode::INTERNAL_SERVER_ERROR if !writing => {
                    self.login_refused(&token).await
                }
                _ => false,
            };
            if refused {
                renewed = true;
                let old = token.clone();
                let fresh = self.ask_tokens(move |tokens| tokens.renew(&old)).await;
                let fresh = fresh.map_err(|e| {
                    format!(
                        "AtomGit did not accept the login (401), and it could not be renewed \
                         now: {e}. Nothing was changed. Try again later; if it stays, run \
                         `atomcode login` again"
                    )
                })?;
                if let (Some(mut next), Some(fresh)) = (next, fresh) {
                    let mut bearer = HeaderValue::from_str(&format!("Bearer {fresh}"))
                        .map_err(|_| "the renewed AtomGit login is not usable".to_string())?;
                    bearer.set_sensitive(true);
                    next.headers_mut().insert(AUTHORIZATION, bearer);
                    token = fresh;
                    request = next;
                    continue;
                }
                return Err(sign_in_again());
            }
            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                && !writing
                && retries < READ_RATE_LIMIT_MAX_RETRIES
            {
                if let (Some(next), Some(delay)) = (next, retry_after_delay(resp.headers())) {
                    drop(resp);
                    retries += 1;
                    request = next;
                    tokio::time::sleep(delay).await;
                    continue;
                }
            }
            break resp;
        };
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(sign_in_again());
        }
        if status == reqwest::StatusCode::FORBIDDEN {
            return Err("AtomGit access denied (403): check account permissions and token scopes; signing in again may not grant access.".into());
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err("AtomGit returned 404 Not Found: the target may not exist, may be inaccessible to this account, or may not be supported by this API. Verify the API path, account access and target type. For repository lookups, check the exact owner/repo; this error alone does not establish whether issues are supported.".into());
        }
        let details = response_details(resp.headers(), &token);
        if status.is_success() {
            return Ok(ApiResponse { raw: resp, details });
        }
        if status == reqwest::StatusCode::IM_A_TEAPOT {
            return Err(format!("AtomGit refused the request (HTTP 418). This does not establish whether the resource exists. Check platform access before retrying. {details}"));
        }
        let body = error_detail(resp, &token).await;
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(format!(
                "AtomGit platform API rate limited (HTTP 429), not model rate limiting. \
                 Do not immediately retry, switch comment types, or bypass with curl. \
                 Recovery time and quota scope are unknown unless supplied by the platform. \
                 {details} Platform response: {body}"
            ));
        }
        let message = format!("AtomGit returned {status}: {body}. {details}");
        Err(if writing && status.is_server_error() {
            uncertain(message)
        } else {
            message
        })
    }

    pub(crate) async fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, String> {
        Ok(self.get_page(path, query).await?.0)
    }

    /// The answer, and the count of all rows that comes with a page of a list.
    pub(crate) async fn get_page<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<(T, Option<usize>), String> {
        // The read-only 429 backoff lives in `send`, so a plain call here already
        // waits out a bounded `Retry-After` before surfacing anything.
        let ApiResponse { raw, details } = self
            .send(self.http.get(self.url(path)).query(query))
            .await?;
        let status = raw.status().as_u16();
        let total = raw
            .headers()
            .get("total_count")
            .and_then(|count| count.to_str().ok()?.trim().parse().ok());
        let rows = raw.json::<T>().await.map_err(|e| {
            format!(
                "failed to parse AtomGit response (HTTP {status}): {}. {details}",
                e.without_url()
            )
        })?;
        Ok((rows, total))
    }

    /// Up to `limit` rows of a list. Without `per_page` the platform gives 20 or 100,
    /// depending on the list, however many were asked for.
    pub(crate) async fn get_list<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        limit: usize,
    ) -> Result<Listed<T>, String> {
        let limit = limit.clamp(1, MAX_LISTED);
        let per_page = limit.min(MAX_PER_PAGE);
        let mut rows: Vec<T> = Vec::new();
        let mut page = 1;
        loop {
            let mut query = query.to_vec();
            query.push(("per_page", per_page.to_string()));
            query.push(("page", page.to_string()));
            let (batch, total) = self.get_page::<Vec<T>>(path, &query).await?;
            let last = batch.len() < per_page;
            rows.extend(batch);
            if last || rows.len() >= limit || total.is_some_and(|total| rows.len() >= total) {
                rows.truncate(limit);
                return Ok(Listed { rows, total });
            }
            page += 1;
        }
    }

    pub(crate) async fn post_json<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, String> {
        let resp = self.send(self.http.post(self.url(path)).json(body)).await?;
        resp.written_json().await
    }

    pub(crate) async fn post_no_content<B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<(), String> {
        self.send(self.http.post(self.url(path)).json(body))
            .await?
            .status_only()
            .await
    }

    pub(crate) async fn patch_json<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, String> {
        let resp = self
            .send(self.http.patch(self.url(path)).json(body))
            .await?;
        resp.written_json().await
    }

    /// Comment endpoints can return either a JSON resource or an empty 2xx.
    pub(super) async fn write_comment(
        &self,
        path: &str,
        body: &str,
        kind: CommentWrite<'_>,
    ) -> Result<Comment, String> {
        let request = match kind {
            CommentWrite::Edit(0) => return Err("comment_id must be positive".into()),
            CommentWrite::Edit(_) => self.http.patch(self.url(path)),
            CommentWrite::Create | CommentWrite::Reply(_) => self.http.post(self.url(path)),
        };
        self.send(request.json(&serde_json::json!({ "body": body })))
            .await?
            .write(|bytes| kind.decode(bytes))
            .await
    }

    pub(crate) async fn delete(&self, path: &str) -> Result<(), String> {
        self.send(self.http.delete(self.url(path)))
            .await?
            .status_only()
            .await
    }

    pub(crate) async fn delete_with_body<B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<(), String> {
        self.send(self.http.delete(self.url(path)).json(body))
            .await?
            .status_only()
            .await
    }

    /// Generic REST call for AtomGit endpoints that have no typed helper. The
    /// bearer token is injected by [`AtomgitClient::send`] — it never reaches the
    /// caller (or the model). `path` is appended to the fixed `base_url`, so a
    /// caller can only ever reach the AtomGit API host, never redirect elsewhere.
    /// Returns the raw success body (arbitrary endpoints have no typed model).
    pub(crate) async fn request_raw(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(String, String)],
        body: Option<&serde_json::Value>,
    ) -> Result<String, String> {
        let writing = method != reqwest::Method::GET && method != reqwest::Method::HEAD;
        let mut req = self.http.request(method, self.url(path));
        if !query.is_empty() {
            req = req.query(query);
        }
        if let Some(body) = body {
            req = req.json(body);
        }
        let resp = self.send(req).await?;
        resp.raw.text().await.map_err(|e| {
            let message = format!("failed to read AtomGit response: {}", e.without_url());
            if writing {
                uncertain(message)
            } else {
                message
            }
        })
    }
}

fn sign_in_again() -> String {
    "AtomGit authentication failed (401) — run `atomcode login` again".into()
}

fn uncertain(message: String) -> String {
    let message = message.trim_end_matches('.');
    format!("{message}. AtomGit write outcome is unconfirmed; it may already have succeeded. Query the target first; do not resend or switch comment types until confirmed, to avoid duplicate writes.")
}

// Bound buffering as well as the displayed excerpt. Suppress an oversized
// body entirely so truncation cannot expose a partial bearer token.
async fn error_detail(mut resp: reqwest::Response, token: &str) -> String {
    let mut bytes = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= 16 * 1024 => {
                bytes.extend_from_slice(&chunk)
            }
            Ok(Some(_)) => return "(large error body omitted)".into(),
            Ok(None) => return safe_detail(&String::from_utf8_lossy(&bytes), token),
            Err(_) => return "(error body unreadable)".into(),
        }
    }
}

fn safe_detail(value: &str, token: &str) -> String {
    let redacted;
    let value = if token.is_empty() {
        value
    } else {
        redacted = value.replace(token, "[redacted]");
        &redacted
    };
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(2048)
        .collect()
}

fn response_details(headers: &reqwest::header::HeaderMap, token: &str) -> String {
    let mut details = Vec::new();
    for name in [
        "retry-after",
        "x-ratelimit-limit",
        "x-ratelimit-remaining",
        "x-ratelimit-reset",
        "x-request-id",
        "x-gitcode-request-id",
    ] {
        if let Some(value) = headers.get(name).and_then(|v| v.to_str().ok()) {
            details.push(format!("{name}={}", safe_detail(value, token)));
        }
    }
    if details.is_empty() {
        "No retry timing or request ID supplied.".into()
    } else {
        details.join("; ")
    }
}

/// Parse a delta-seconds `Retry-After` into a bounded wait. Returns `None` when the
/// header is absent, unparseable, non-positive, or beyond [`READ_RATE_LIMIT_MAX_DELAY_SECS`]
/// — in every such case the caller keeps the existing "do not retry, report unknown
/// recovery" behaviour instead of guessing.
fn retry_after_delay(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get("retry-after")?.to_str().ok()?;
    let raw = raw.trim();
    if !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let secs: u64 = raw.parse().ok()?;
    if secs == 0 || secs > READ_RATE_LIMIT_MAX_DELAY_SECS {
        return None;
    }
    Some(Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomgit::testutil::StaticToken;
    use serde::Deserialize;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[derive(Deserialize, PartialEq, Debug)]
    struct Thing {
        name: String,
    }

    fn client(server: &MockServer) -> AtomgitClient {
        AtomgitClient::new(AtomgitConfig {
            base_url: format!("{}/api/v5", server.uri()),
            user_agent: "atomcode/test".into(),
            token: Arc::new(StaticToken("tok-123")),
        })
        .unwrap()
    }

    #[tokio::test]
    async fn platform_rate_limit_retains_evidence_without_retrying_or_guessing_quota() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("Retry-After", "120")
                    .insert_header("X-RateLimit-Remaining", "0")
                    .insert_header("X-Request-ID", "request-42")
                    .set_body_string("limited tok-123"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let error = client(&server)
            .post_json::<Thing, _>("/comments", &json!({"body":"hello"}))
            .await
            .unwrap_err();
        for evidence in [
            "platform API",
            "429",
            "not model",
            "retry-after=120",
            "x-ratelimit-remaining=0",
            "request-42",
            "unknown",
            "[redacted]",
        ] {
            assert!(error.contains(evidence), "{error}");
        }
        assert!(!error.contains("tok-123"));
        assert!(!error.contains("unconfirmed"));
    }

    #[tokio::test]
    async fn malformed_success_is_uncertain_for_writes_but_not_reads() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_string("not json"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .expect(1)
            .mount(&server)
            .await;
        let c = client(&server);
        let error = c
            .post_json::<Thing, _>("/comments", &json!({}))
            .await
            .unwrap_err();
        assert!(error.contains("201"));
        assert!(error.contains("unconfirmed"));
        assert!(error.contains("Query the target first"));
        let error = c.get_json::<Thing>("/comments", &[]).await.unwrap_err();
        assert!(error.contains("200"));
        assert!(!error.contains("unconfirmed"));
    }

    #[tokio::test]
    async fn server_error_on_write_is_uncertain_but_rejection_is_not() {
        for status in [500, 422] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;
            let error = client(&server)
                .post_json::<Thing, _>("/comments", &json!({}))
                .await
                .unwrap_err();
            assert_eq!(error.contains("unconfirmed"), status == 500);
        }
    }

    #[tokio::test]
    async fn platform_rate_limit_without_headers_reports_unknown_recovery() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .expect(1)
            .mount(&server)
            .await;
        let error = client(&server)
            .get_json::<Thing>("/comments", &[])
            .await
            .unwrap_err();
        assert!(error.contains("unknown"));
        assert!(error.contains("No retry timing"));
    }

    #[tokio::test]
    async fn request_raw_injects_bearer_passes_query_and_returns_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/user/orgs"))
            .and(header("authorization", "Bearer tok-123"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"[{"login":"acme"}]"#))
            .mount(&server)
            .await;
        let c = client(&server);
        let body = c
            .request_raw(
                reqwest::Method::GET,
                "/user/orgs",
                &[("page".to_string(), "2".to_string())],
                None,
            )
            .await
            .unwrap();
        assert!(body.contains("acme"), "raw body must be returned: {body}");
    }

    #[tokio::test]
    async fn request_raw_sends_json_body_and_maps_non_2xx_to_err() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v5/gists"))
            .and(header("authorization", "Bearer tok-123"))
            .respond_with(ResponseTemplate::new(422).set_body_string("bad"))
            .mount(&server)
            .await;
        let c = client(&server);
        let err = c
            .request_raw(
                reqwest::Method::POST,
                "/gists",
                &[],
                Some(&json!({ "public": false })),
            )
            .await
            .unwrap_err();
        assert!(err.contains("422"), "non-2xx must surface: {err}");
    }

    #[tokio::test]
    async fn get_sends_bearer_ua_and_query_and_parses() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/widgets"))
            .and(header("authorization", "Bearer tok-123"))
            .and(header("user-agent", "atomcode/test"))
            .and(query_param("state", "open"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "w"})))
            .mount(&server)
            .await;

        let got: Thing = client(&server)
            .get_json("/widgets", &[("state", "open".to_string())])
            .await
            .unwrap();
        assert_eq!(got, Thing { name: "w".into() });
    }

    #[tokio::test]
    async fn post_sends_body_and_parses() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v5/widgets"))
            .and(wiremock::matchers::body_json(json!({"title": "t"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"name": "created"})))
            .mount(&server)
            .await;

        let got: Thing = client(&server)
            .post_json("/widgets", &json!({"title": "t"}))
            .await
            .unwrap();
        assert_eq!(got.name, "created");
    }

    #[tokio::test]
    async fn non_success_maps_to_err_with_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/boom"))
            .respond_with(ResponseTemplate::new(422).set_body_string("bad input"))
            .mount(&server)
            .await;

        let err = client(&server)
            .get_json::<Thing>("/boom", &[])
            .await
            .unwrap_err();
        assert!(err.contains("422"), "{err}");
        assert!(err.contains("bad input"), "{err}");
    }

    #[tokio::test]
    async fn unauthorized_maps_to_login_hint() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/v5/x"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let err = client(&server).delete("/x").await.unwrap_err();
        assert!(err.contains("atomcode login"), "{err}");
    }

    /// Gives `old`, then what it is told to when that is refused.
    struct Renews {
        to: Result<Option<String>, String>,
        asked: std::sync::Mutex<Vec<String>>,
    }

    impl TokenProvider for Renews {
        fn token(&self) -> Result<String, String> {
            Ok("old".into())
        }
        fn renew(&self, refused: &str) -> Result<Option<String>, String> {
            self.asked.lock().unwrap().push(refused.into());
            self.to.clone()
        }
    }

    fn renewing(
        server: &MockServer,
        to: Result<Option<String>, String>,
    ) -> (AtomgitClient, Arc<Renews>) {
        let tokens = Arc::new(Renews {
            to,
            asked: Default::default(),
        });
        let client = AtomgitClient::new(AtomgitConfig {
            base_url: format!("{}/api/v5", server.uri()),
            user_agent: "atomcode-test".into(),
            token: tokens.clone(),
        });
        (client.unwrap(), tokens)
    }

    #[tokio::test]
    async fn a_refused_login_is_renewed_once_and_the_request_sent_again() {
        let server = MockServer::start().await;
        let refuse = |verb: &str| {
            Mock::given(method(verb))
                .and(header("authorization", "Bearer old"))
                .respond_with(ResponseTemplate::new(401))
                .expect(1)
        };
        refuse("GET").mount(&server).await;
        refuse("POST").mount(&server).await;
        Mock::given(method("GET"))
            .and(header("authorization", "Bearer new"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "read"})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(header("authorization", "Bearer new"))
            .and(wiremock::matchers::body_json(json!({"body": "hi"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"name": "written"})))
            .expect(1)
            .mount(&server)
            .await;

        let (client, tokens) = renewing(&server, Ok(Some("new".into())));
        let read: Thing = client
            .get_json("/x", &[("page", "2".to_string())])
            .await
            .unwrap();
        assert_eq!(read.name, "read");
        let body = json!({"body": "hi"});
        let written: Thing = client.post_json("/x", &body).await.unwrap();
        assert_eq!(written.name, "written");
        assert_eq!(*tokens.asked.lock().unwrap(), ["old", "old"]);
    }

    #[tokio::test]
    async fn a_login_refused_for_good_is_not_tried_on_and_on() {
        for (to, requests, says) in [
            (Ok(Some("new".to_string())), 2, "run `atomcode login` again"),
            (Ok(None), 1, "run `atomcode login` again"),
            (Err("no answer".to_string()), 1, "no answer"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("DELETE"))
                .respond_with(ResponseTemplate::new(401))
                .expect(requests)
                .mount(&server)
                .await;
            let (client, tokens) = renewing(&server, to);
            let err = client.delete("/x").await.unwrap_err();
            assert!(err.contains("401") && err.contains(says), "{err}");
            assert!(!err.contains("unconfirmed"), "{err}");
            assert_eq!(tokens.asked.lock().unwrap().len(), 1);
        }
    }

    /// Mounts what `/user` answers to the login `old`, asked exactly `times`.
    async fn login_check(server: &MockServer, answer: u16, times: u64) {
        Mock::given(method("GET"))
            .and(path("/api/v5/user"))
            .and(header("authorization", "Bearer old"))
            .respond_with(ResponseTemplate::new(answer))
            .expect(times)
            .mount(server)
            .await;
    }

    /// Mounts what `/x` answers to the login `bearer`, asked exactly `times`.
    async fn x_answers(server: &MockServer, bearer: &str, answer: ResponseTemplate, times: u64) {
        Mock::given(path("/api/v5/x"))
            .and(header("authorization", format!("Bearer {bearer}")))
            .respond_with(answer)
            .expect(times)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn a_read_answered_500_for_a_refused_login_is_sent_again_with_a_new_one() {
        let server = MockServer::start().await;
        login_check(&server, 401, 1).await;
        x_answers(&server, "old", ResponseTemplate::new(500), 1).await;
        let found = ResponseTemplate::new(200).set_body_json(json!({"name": "read"}));
        x_answers(&server, "new", found, 1).await;

        let (client, tokens) = renewing(&server, Ok(Some("new".into())));
        let read: Thing = client.get_json("/x", &[]).await.unwrap();
        assert_eq!(read.name, "read");
        assert_eq!(*tokens.asked.lock().unwrap(), ["old"]);
    }

    /// The platform's own failure costs one question, and the login stays as it is.
    #[tokio::test]
    async fn a_read_answered_500_keeps_a_login_that_is_not_refused() {
        for check in [200, 403, 429, 500] {
            let server = MockServer::start().await;
            login_check(&server, check, 1).await;
            let broken = ResponseTemplate::new(500).set_body_string("broken");
            x_answers(&server, "old", broken, 1).await;
            let (client, tokens) = renewing(&server, Ok(Some("new".into())));
            let err = client.get_json::<Thing>("/x", &[]).await.unwrap_err();
            assert!(err.contains("500") && err.contains("broken"), "{err}");
            assert!(tokens.asked.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_500_that_stays_with_the_new_login_is_reported_as_it_is() {
        let server = MockServer::start().await;
        login_check(&server, 401, 1).await;
        x_answers(&server, "old", ResponseTemplate::new(500), 1).await;
        x_answers(&server, "new", ResponseTemplate::new(500), 1).await;
        let (client, tokens) = renewing(&server, Ok(Some("new".into())));
        let err = client.get_json::<Thing>("/x", &[]).await.unwrap_err();
        assert!(err.contains("500") && !err.contains("login"), "{err}");
        assert_eq!(tokens.asked.lock().unwrap().len(), 1);
    }

    /// The 500 alone would hide what helps.
    #[tokio::test]
    async fn a_500_for_a_login_that_cannot_be_renewed_says_so() {
        for (to, says) in [
            (Ok(None), "run `atomcode login` again"),
            (Err("no answer".to_string()), "no answer"),
        ] {
            let server = MockServer::start().await;
            login_check(&server, 401, 1).await;
            x_answers(&server, "old", ResponseTemplate::new(500), 1).await;
            let (client, _) = renewing(&server, to);
            let err = client.get_json::<Thing>("/x", &[]).await.unwrap_err();
            assert!(err.contains("401") && err.contains(says), "{err}");
        }
    }

    /// It may have happened, so it is neither asked about nor sent again.
    #[tokio::test]
    async fn a_write_answered_500_is_not_sent_again() {
        let server = MockServer::start().await;
        login_check(&server, 401, 0).await;
        x_answers(&server, "old", ResponseTemplate::new(500), 1).await;
        let (client, tokens) = renewing(&server, Ok(Some("new".into())));
        let err = client.delete("/x").await.unwrap_err();
        assert!(err.contains("500") && err.contains("unconfirmed"), "{err}");
        assert!(tokens.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn empty_body_write_success_is_not_marked_uncertain() {
        // AtomGit returns 2xx with an empty body for some comment writes; mirroring
        // ag-cli (204 / EOF = success), the empty-body-success helpers must treat that
        // as a landed write, not a "write outcome unconfirmed" decode failure.
        for (status, helper) in [
            (200u16, "post"),
            (201, "post"),
            (204, "post"),
            (200, "patch"),
            (201, "patch"),
            (204, "patch"),
        ] {
            let server = MockServer::start().await;
            let m = if helper == "post" {
                Mock::given(method("POST"))
            } else {
                Mock::given(method("PATCH"))
            };
            m.respond_with(ResponseTemplate::new(status as u16))
                .expect(1)
                .mount(&server)
                .await;
            let c = client(&server);
            if helper == "post" {
                let comment = c.issue_comment_create("o", "r", 1, "hi").await.unwrap();
                assert!(!comment.id_known);
            } else {
                let comment = c.issue_comment_edit("o", "r", 77, "hi").await.unwrap();
                assert!(comment.id_known);
                assert_eq!(comment.id, 77);
            }
        }
    }

    #[tokio::test]
    async fn non_empty_write_body_still_marks_uncertain() {
        // The empty-body tolerance must not swallow a genuinely undecodable non-empty
        // body on a write: that keeps the existing "uncertain, query first" behavior.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_string("not json"))
            .expect(1)
            .mount(&server)
            .await;
        let err = client(&server)
            .issue_comment_create("o", "r", 1, "hi")
            .await
            .unwrap_err();
        assert!(err.contains("201"), "{err}");
        assert!(err.contains("unconfirmed"), "{err}");
        assert!(err.contains("Query the target first"), "{err}");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn read_429_with_retry_after_backs_off_then_succeeds() {
        // A read rate limited WITH a usable `Retry-After` waits it out and retries
        // (capped), then decodes the successful second response — mirroring ag-cli's
        // bounded rate-limit retry. One mock answers the first request with a 429
        // (`.up_to_n_times(1)`), the next matching request falls through to the 200.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/widgets"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("Retry-After", "1")
                    .set_body_string("limited"),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v5/widgets"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "w"})))
            .mount(&server)
            .await;
        let got: Thing = retry_client(&server)
            .get_json("/widgets", &[])
            .await
            .unwrap();
        assert_eq!(got, Thing { name: "w".into() });
    }

    #[tokio::test]
    async fn read_429_without_retry_after_does_not_retry() {
        // Without a usable `Retry-After` the read keeps the existing behaviour: the
        // 429 error is returned unchanged and NO second request is sent.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/widgets"))
            .respond_with(ResponseTemplate::new(429).set_body_string("limited"))
            .expect(1)
            .mount(&server)
            .await;
        let err = client(&server)
            .get_json::<Thing>("/widgets", &[])
            .await
            .unwrap_err();
        assert!(err.contains("429"), "{err}");
        assert!(err.contains("No retry timing"), "{err}");
    }

    #[tokio::test]
    async fn read_429_retry_after_over_cap_does_not_retry() {
        // A `Retry-After` beyond the bound is not honoured: no retry, error returned.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v5/widgets"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("Retry-After", "300")
                    .set_body_string("limited"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let err = client(&server)
            .get_json::<Thing>("/widgets", &[])
            .await
            .unwrap_err();
        assert!(err.contains("429"), "{err}");
        assert!(err.contains("retry-after=300"), "{err}");
    }

    #[tokio::test]
    async fn truncated_201_is_unconfirmed_even_after_receiving_headers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = AtomgitClient::new(AtomgitConfig {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            user_agent: "atomcode/test".into(),
            token: Arc::new(StaticToken("fixture-token")),
        })
        .unwrap();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"}") {
                let mut buf = [0; 1024];
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buf[..n]);
            }
            socket.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 70\r\nX-Request-Id: truncated-42\r\nConnection: close\r\n\r\n{\"id\":").await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let error = client
            .issue_comment_create("o", "r", 1, "test")
            .await
            .unwrap_err();
        peer.await.unwrap();
        for part in [
            "201",
            "truncated-42",
            "unconfirmed",
            "Query the target first",
        ] {
            assert!(error.contains(part), "{error}");
        }
    }

    #[tokio::test]
    async fn comment_decode_errors_do_not_echo_values_or_secrets() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(201)
                    .insert_header("X-Request-ID", "id-tok-123")
                    .set_body_json(json!({"id":"sentinel-bad-value"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let error = client(&server)
            .pr_comment_create("o", "r", 1, "test")
            .await
            .unwrap_err();
        assert!(
            error.contains("201") && error.contains("unconfirmed"),
            "{error}"
        );
        assert!(
            !error.contains("sentinel") && !error.contains("tok-123"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn other_http_errors_are_bounded_and_redacted_too() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .respond_with(
                ResponseTemplate::new(500)
                    .insert_header("X-Request-Id", "request-42")
                    .set_body_string(format!("tok-123\n{}END", "x".repeat(4096))),
            )
            .expect(1)
            .mount(&server)
            .await;
        let error = client(&server)
            .issue_comment_edit("o", "r", 77, "test")
            .await
            .unwrap_err();
        assert!(
            error.contains("[redacted]")
                && error.contains("request-42")
                && error.contains("unconfirmed"),
            "{error}"
        );
        assert!(!error.contains("tok-123") && !error.contains("END") && !error.contains('\n'));
    }

    // The mock uses real socket I/O on a separate runtime. Disable the HTTP
    // deadline in this fixture so virtual time advances only the retry sleeps.
    fn retry_client(server: &MockServer) -> AtomgitClient {
        let mut c = client(server);
        c.http = reqwest::Client::builder()
            .no_proxy()
            .pool_idle_timeout(None)
            .build()
            .unwrap();
        c
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn repeated_read_429_stops_after_two_retries() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("page", "2"))
            .and(header("authorization", "Bearer tok-123"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "30"))
            .expect(3)
            .mount(&server)
            .await;
        let start = tokio::time::Instant::now();
        let error = retry_client(&server)
            .get_json::<Thing>("/x", &[("page", "2".into())])
            .await
            .unwrap_err();
        assert!(error.contains("429"), "{error}");
        assert!(start.elapsed() >= Duration::from_secs(60));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn short_retry_after_never_replays_writes() {
        let server = MockServer::start().await;
        for verb in ["POST", "PATCH", "PUT", "DELETE"] {
            Mock::given(method(verb))
                .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
                .expect(1)
                .mount(&server)
                .await;
            let error = retry_client(&server)
                .request_raw(verb.parse().unwrap(), "/x", &[], Some(&json!({})))
                .await
                .unwrap_err();
            assert!(error.contains("429"), "{error}");
        }
    }

    #[tokio::test]
    async fn typed_writes_reject_2xx_failure_envelopes_even_with_optional_fields() {
        let server = MockServer::start().await;
        for verb in ["POST", "PATCH", "DELETE"] {
            Mock::given(method(verb))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"ok":false, "error":"not saved"})),
                )
                .expect(1)
                .mount(&server)
                .await;
        }
        let client = client(&server);
        for error in [
            client
                .repo_create_tag("o", "r", "v1", "main", "test")
                .await
                .unwrap_err(),
            client.repo_set_labels("o", "r", &[]).await.unwrap_err(),
            client.pr_comment_delete("o", "r", 77).await.unwrap_err(),
        ] {
            assert!(
                error.contains("failed write") && error.contains("200"),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn json_writes_still_require_a_resource_and_status_only_accepts_empty() {
        let server = MockServer::start().await;
        for verb in ["POST", "DELETE"] {
            Mock::given(method(verb))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&server)
                .await;
        }
        let client = client(&server);
        let error = client
            .issue_create("o", "r", "title", "text")
            .await
            .unwrap_err();
        assert!(error.contains("unconfirmed"), "{error}");
        client.issue_comment_delete("o", "r", 77).await.unwrap();
    }

    #[tokio::test]
    async fn refusal_is_not_reported_as_missing_and_large_error_pages_are_omitted() {
        let server = MockServer::start().await;
        for status in [418, 502] {
            Mock::given(method("GET"))
                .and(path(format!("/api/v5/{status}")))
                .respond_with(
                    ResponseTemplate::new(status)
                        .insert_header("X-Request-Id", "request-42")
                        .set_body_string("gateway page".repeat(4096)),
                )
                .expect(1)
                .mount(&server)
                .await;
            let error = client(&server)
                .get_json::<Thing>(&format!("/{status}"), &[])
                .await
                .unwrap_err();
            assert!(
                error.contains("request-42") && !error.contains("gateway page"),
                "{error}"
            );
            if status == 418 {
                assert!(
                    error.contains("refused") && error.contains("418"),
                    "{error}"
                );
            } else {
                assert!(error.contains("omitted"), "{error}");
            }
        }
    }

    #[test]
    fn retry_after_accepts_only_bounded_decimal_seconds() {
        let mut headers = reqwest::header::HeaderMap::new();
        for value in ["+1", "-1", "0", "31", "1.0", "later", ""] {
            headers.insert("retry-after", value.parse().unwrap());
            assert_eq!(retry_after_delay(&headers), None, "{value}");
        }
    }
}
