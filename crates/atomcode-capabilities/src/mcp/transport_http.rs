//! HTTP transport for MCP servers.

use atomcode_i18n::product::{t as pt, Msg as PMsg};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use futures::StreamExt;
use tokio::sync::Mutex;
use tokio::time::timeout;

use super::client::{
    list_all_pages, HttpRefusal, HttpTimeout, McpClient, RequestDeadline, ToolRequestGuard,
    ToolsChanged, CANCELLED_TOOL_REQUEST,
};
use super::config::McpHttpAuthConfig;
use super::oauth::{refresh_mcp_oauth_token, token_is_expired, McpTokenStore};
use super::types::{
    initialize_params, CallToolResult, InitializeResult, ListToolsResult, ServerStatus,
};

/// Default timeout for HTTP operations (30 seconds).
const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// The longest a cancellation notice may take to deliver.
const CANCEL_NOTICE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum response body accepted from an HTTP MCP server.
///
/// This is enforced while streaming the body, rather than after `bytes()` or `text()`
/// has already buffered it, so an absent or dishonest `Content-Length` cannot cause an
/// unbounded allocation.
const MAX_MCP_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// Streamable HTTP / SSE-style MCP endpoints (e.g. Playwright) reject requests unless
/// `Accept` advertises both JSON and event-stream; see MCP HTTP transport guidance.
const MCP_HTTP_ACCEPT: &str = "application/json, text/event-stream";

/// Since protocol revision `2025-06-18` the HTTP transport REQUIRES every request that
/// follows `initialize` to carry the negotiated revision in this header; a server that
/// enforces it rejects unlabelled requests with HTTP 400.
const MCP_PROTOCOL_VERSION_HEADER: &str = "MCP-Protocol-Version";

/// The server no longer knows the session a request named (HTTP 404), so it did
/// not act on that request.
#[derive(Debug)]
struct SessionExpired(String);

impl std::fmt::Display for SessionExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MCP session expired (HTTP 404)")
    }
}

impl std::error::Error for SessionExpired {}

/// Puts the expired session back when its replacement was not completed — refused,
/// or its caller stopped — so the next request is refused in turn and starts the
/// handshake again, rather than using a session that was never agreed on.
struct UnfinishedHandshake<'a> {
    client: &'a HttpClient,
    /// What the status was, until the handshake sets its own.
    status: Option<ServerStatus>,
    session: Option<String>,
}

impl Drop for UnfinishedHandshake<'_> {
    fn drop(&mut self) {
        if let (Some(before), Ok(mut status)) = (self.status.take(), self.client.status.try_lock())
        {
            *status = before;
        }
        if let (Some(expired), Ok(mut session)) =
            (self.session.take(), self.client.session_id.try_lock())
        {
            *session = Some(expired);
        }
    }
}

/// Tells the server a call is no longer waited for (`notifications/cancelled`)
/// when it is dropped unanswered, so the server can stop working on it. Best
/// effort: the server may ignore it, and nothing waits for it to be delivered.
struct CancelNotice(Option<reqwest::RequestBuilder>);

impl CancelNotice {
    /// `request` is the call itself: the notice goes out as it did, under the
    /// same session and credentials.
    fn new(request: &reqwest::RequestBuilder, id: u64) -> Self {
        let notice = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id, "reason": "The client stopped waiting for this call" }
        });
        Self(
            request
                .try_clone()
                .map(|request| request.timeout(CANCEL_NOTICE_TIMEOUT).json(&notice)),
        )
    }

    /// The call ended by itself: nothing to cancel.
    fn answered(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelNotice {
    fn drop(&mut self) {
        let Some(request) = self.0.take() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = request.send().await;
            });
        }
    }
}

/// HTTP-based MCP client.
pub struct HttpClient {
    server_name: String,
    required_experimental_capabilities: BTreeMap<String, u64>,
    url: String,
    headers: BTreeMap<String, String>,
    auth: Option<McpHttpAuthConfig>,
    timeout_ms: u64,
    status: Arc<Mutex<ServerStatus>>,
    next_id: AtomicU64,
    abandoned_request: Arc<AtomicU64>,
    closing: tokio_util::sync::CancellationToken,
    shutdown_lock: Mutex<()>,
    client: reqwest::Client,
    /// Streamable-HTTP session id. Stateful servers (e.g. Figma Dev Mode) return
    /// `Mcp-Session-Id` on the `initialize` response and REJECT later requests that
    /// don't echo it; we capture it from every response and replay it on every request.
    session_id: Arc<Mutex<Option<String>>>,
    /// One caller at a time replaces an expired session; the others then find it
    /// replaced.
    renew_lock: Mutex<()>,
    /// Held while the OAuth token is read and, if it expired, refreshed: a refresh
    /// token may be good for one use only.
    token_lock: Arc<Mutex<()>>,
    /// Protocol revision the server agreed to in its `initialize` result — the value
    /// every later request must echo in `MCP-Protocol-Version`. `None` until the
    /// handshake completes, which is exactly when the spec says not to send the header.
    negotiated_version: Arc<Mutex<Option<String>>>,
    /// Where this server's OAuth token is kept (the user tree's `mcp_auth.toml`).
    token_store: McpTokenStore,
    tools_changed: Option<ToolsChanged>,
}

impl HttpClient {
    /// Requirements belong to this connection's lifetime and cannot be changed
    /// after construction. They grant no approval or tool authority.
    pub fn new_with_required_experimental_capabilities(
        server_name: String,
        url: String,
        headers: BTreeMap<String, String>,
        auth: Option<McpHttpAuthConfig>,
        timeout_ms: Option<u64>,
        token_store: McpTokenStore,
        requirements: BTreeMap<String, u64>,
    ) -> Self {
        let mut client = Self::new(server_name, url, headers, auth, timeout_ms, token_store);
        client.required_experimental_capabilities = requirements;
        client
    }

    /// Create a new HTTP client.
    pub fn new(
        server_name: String,
        url: String,
        headers: BTreeMap<String, String>,
        auth: Option<McpHttpAuthConfig>,
        timeout_ms: Option<u64>,
        token_store: McpTokenStore,
    ) -> Self {
        let timeout = Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));

        let mut builder =
            crate::proxy::apply_async_proxy_policy(reqwest::Client::builder()).timeout(timeout);
        // A key in a header of the person's own is for the server they named. Only the
        // standard ones are dropped on the way to another host.
        if !headers.is_empty() {
            builder = builder.redirect(reqwest::redirect::Policy::custom(|attempt| {
                let origin = |url: &reqwest::Url| url.origin();
                let from = attempt.previous().first().map(origin);
                if from == Some(origin(attempt.url())) && attempt.previous().len() < 10 {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }));
        }
        let client = builder.build().unwrap_or_else(|_| reqwest::Client::new());

        Self {
            server_name,
            required_experimental_capabilities: BTreeMap::new(),
            url,
            headers,
            auth,
            timeout_ms: timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
            status: Arc::new(Mutex::new(ServerStatus::Disconnected)),
            next_id: AtomicU64::new(1),
            abandoned_request: Arc::new(AtomicU64::new(0)),
            closing: tokio_util::sync::CancellationToken::new(),
            shutdown_lock: Mutex::new(()),
            client,
            session_id: Arc::new(Mutex::new(None)),
            renew_lock: Mutex::new(()),
            token_lock: Arc::new(Mutex::new(())),
            negotiated_version: Arc::new(Mutex::new(None)),
            token_store,
            tools_changed: None,
        }
    }

    /// Current Streamable-HTTP session id, if the server handed one out.
    async fn session_id(&self) -> Option<String> {
        self.session_id.lock().await.clone()
    }

    /// Value to send in `MCP-Protocol-Version`, or `None` when the header must be
    /// omitted: before `initialize` has negotiated a revision (the spec scopes the
    /// header to *subsequent* requests), or when the user pinned the header themselves.
    async fn protocol_version_header(&self) -> Option<String> {
        if self
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case(MCP_PROTOCOL_VERSION_HEADER))
        {
            return None;
        }
        let negotiated = self.negotiated_version.lock().await.clone();
        negotiated.filter(|v| !v.is_empty())
    }

    /// Required declarations must be validated for this logical MCP session.
    async fn require_validated_session(&self, method: &str) -> Result<()> {
        if method != "initialize"
            && !self.required_experimental_capabilities.is_empty()
            && !matches!(*self.status.lock().await, ServerStatus::Connected)
        {
            bail!("MCP required capabilities have not been validated for this session");
        }
        Ok(())
    }

    /// Preserve session identity after a required-capability handshake.
    async fn capture_session_id(&self, headers: &reqwest::header::HeaderMap) -> Result<()> {
        if let Some(value) = headers
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
        {
            let negotiating = matches!(*self.status.lock().await, ServerStatus::Connecting);
            let mut session = self.session_id.lock().await;
            let expected = self
                .headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))
                .map(|(_, value)| value.as_str())
                .or(session.as_deref());
            if !self.required_experimental_capabilities.is_empty()
                && !negotiating
                && expected != Some(value)
            {
                drop(session);
                let message = "MCP session identity changed; reinitialize to validate required capabilities; a dispatched request outcome may be unknown";
                *self.status.lock().await = ServerStatus::Failed(message.into());
                bail!(message);
            }
            *session = Some(value.to_owned());
        }
        Ok(())
    }

    /// Send a request and wait for response.
    async fn send_request(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        tokio::select! {
            biased;
            _ = self.closing.cancelled() => bail!("MCP transport is shut down"),
            result = self.send_in_live_session(method, params) => result,
        }
    }

    /// Send a request, starting a new session first when the server has dropped
    /// ours. It refused that request without acting on it, so sending it again
    /// repeats nothing. Once only: a new session refused too is the answer.
    async fn send_in_live_session(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let error = match self.send_open_request(method, params.clone()).await {
            Err(error) => error,
            done => return done,
        };
        let Some(SessionExpired(expired)) = error.downcast_ref::<SessionExpired>() else {
            return Err(error);
        };
        {
            let _renew = self.renew_lock.lock().await;
            if self.session_id().await.as_deref() == Some(expired) {
                self.negotiate().await.map_err(|error| {
                    error.context("MCP session expired and a new one could not be started")
                })?;
            }
        }
        self.send_open_request(method, params).await
    }

    /// The `initialize` handshake, for a new client or an expired session.
    async fn negotiate(&self) -> Result<InitializeResult> {
        let mut unfinished = UnfinishedHandshake {
            client: self,
            status: Some(self.status.lock().await.clone()),
            session: self.session_id().await,
        };
        *self.status.lock().await = ServerStatus::Connecting;
        let negotiated = self.handshake().await;
        *self.status.lock().await = match &negotiated {
            Ok(_) => ServerStatus::Connected,
            Err(error) => ServerStatus::Failed(format!("{error:#}")),
        };
        if negotiated.is_ok() {
            unfinished.session = None;
        }
        unfinished.status = None;
        negotiated
    }

    async fn handshake(&self) -> Result<InitializeResult> {
        let result = self
            .send_open_request("initialize", Some(initialize_params()))
            .await?;
        let init_result: InitializeResult =
            serde_json::from_value(result).context("Failed to parse initialize result")?;
        super::requirements::check(
            &self.required_experimental_capabilities,
            &init_result.capabilities,
        )?;

        // Record what the server actually agreed to speak. Every request from here on
        // must label itself with THIS value (not what we asked for) — an older server
        // negotiates itself down and would reject its own revision being misreported.
        if !init_result.protocol_version.is_empty() {
            *self.negotiated_version.lock().await = Some(init_result.protocol_version.clone());
        }

        // Send initialized notification (MCP spec requirement — fire and forget)
        let _ = self.send_notification("notifications/initialized").await;
        Ok(init_result)
    }

    async fn send_open_request(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.require_validated_session(method).await?;
        if self.abandoned_request.load(Ordering::SeqCst) != 0 {
            bail!(CANCELLED_TOOL_REQUEST);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);

        // IMPORTANT: omit `params` when it's None.
        //
        // Some MCP servers (notably JS SDK-based) can hang when they receive `"params": null`
        // for methods where params should be absent (e.g. tools/list).
        let mut request = serde_json::Map::new();
        request.insert(
            "jsonrpc".to_string(),
            serde_json::Value::String("2.0".to_string()),
        );
        request.insert("id".to_string(), serde_json::Value::Number(id.into()));
        request.insert(
            "method".to_string(),
            serde_json::Value::String(method.to_string()),
        );
        let deadline = RequestDeadline::new(method, id, Duration::from_millis(self.timeout_ms))
            .reporting(self.tools_changed.clone());
        if let Some(mut p) = params {
            deadline.request_progress(&mut p);
            request.insert("params".to_string(), p);
        }
        let request = serde_json::Value::Object(request);

        // `deadline` ends the request; the client's own timer must not end one
        // that is still reporting progress.
        let mut req = self
            .client
            .post(&self.url)
            .timeout(deadline.longest())
            .json(&request);

        let user_has_accept = self
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("accept"));
        if !user_has_accept {
            req = req.header("Accept", MCP_HTTP_ACCEPT);
        }

        let user_has_authorization = self
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"));

        for (key, value) in &self.headers {
            req = req.header(key, value);
        }

        if !user_has_authorization {
            if let Some(token) = self.load_oauth_token().await? {
                req = req.bearer_auth(token);
            }
        }

        // Echo the captured Streamable-HTTP session id (unless the user pinned one) so a
        // stateful server accepts this request as part of the established session.
        let user_has_session = self
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("mcp-session-id"));
        // `initialize` opens a session, so it never names an old one.
        let session = match method {
            "initialize" => None,
            _ if user_has_session => None,
            _ => self.session_id().await,
        };
        if !user_has_session {
            if let Some(sid) = &session {
                req = req.header("Mcp-Session-Id", sid);
            }
        }

        if method != "initialize" {
            if let Some(version) = self.protocol_version_header().await {
                req = req.header(MCP_PROTOCOL_VERSION_HEADER, version);
            }
        }

        if self.abandoned_request.load(Ordering::SeqCst) != 0 {
            bail!(CANCELLED_TOOL_REQUEST);
        }
        let guard =
            (method == "tools/call").then(|| ToolRequestGuard::new(self.abandoned_request.clone()));
        // Armed only while the call is out: dropped then, by a caller that stopped
        // or by the deadline, it tells the server.
        let mut cancel = CancelNotice(None);
        let exchange = async {
            self.require_validated_session(method).await?;
            if let Some(guard) = &guard {
                guard.dispatched(id);
                cancel = CancelNotice::new(&req, id);
            }
            let response = req.send().await.with_context(|| {
                format!("HTTP request to MCP server {} failed", self.server_name)
            })?;

            if response.status() == reqwest::StatusCode::NOT_FOUND {
                if let Some(session) = session {
                    return Err(anyhow::Error::new(SessionExpired(session)));
                }
            }

            // Capture the session id the server may have handed out (e.g. on initialize).
            self.capture_session_id(response.headers()).await?;

            if !response.status().is_success() {
                let status = response.status();
                if (status == reqwest::StatusCode::UNAUTHORIZED
                    || status == reqwest::StatusCode::FORBIDDEN)
                    && self.auth.is_some()
                {
                    bail!(pt(PMsg::CapMcpServerRequiresOauthRunAtomcode {
                        server_name: &self.server_name.to_string()
                    }));
                }
                let body = read_limited_response_text(response, &self.server_name).await?;
                return Err(anyhow::Error::new(HttpRefusal {
                    message: format!(
                        "MCP server {} returned HTTP {status}: {body}",
                        self.server_name
                    ),
                    status,
                }));
            }

            // MCP "Streamable HTTP" servers (deepwiki, context7, etc.) may
            // return responses as `text/event-stream` SSE frames rather than
            // a single JSON body — the spec lets the server pick whichever
            // content type it sent in its response. We negotiated both via
            // the `Accept` header above, so handle both on the receive side.
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();

            let result: super::types::JsonRpcResponse =
                if content_type.contains("text/event-stream") {
                    read_sse_jsonrpc(response, &self.server_name, id, &deadline).await?
                } else {
                    let body = read_limited_response_text(response, &self.server_name).await?;
                    serde_json::from_str(&body).with_context(|| {
                        format!(
                            "Failed to parse MCP HTTP response from {} (content-type={:?}, \
                     first 200 bytes: {:?})",
                            self.server_name,
                            content_type,
                            body.chars().take(200).collect::<String>()
                        )
                    })?
                };

            if let Some(error) = result.error {
                bail!("MCP error {} (code {}): {}", error.message, error.code, "");
            }

            result
                .result
                .ok_or_else(|| anyhow::anyhow!("MCP response missing result"))
        };
        let result = deadline.within(exchange).await;
        if result.is_ok() {
            cancel.answered();
        }
        let result = result
            .map_err(|_| {
                anyhow::Error::new(HttpTimeout(format!(
                    "HTTP request to MCP server {} timed out after {}ms",
                    self.server_name, self.timeout_ms
                )))
            })
            .and_then(|result| result);
        if let Some(guard) = &guard {
            guard.disarm();
        }
        result
    }

    /// The stored token, refreshed when it has expired. The store is a file and
    /// the refresh a blocking request, so neither runs on an executor thread.
    async fn load_oauth_token(&self) -> Result<Option<String>> {
        let Some(McpHttpAuthConfig::OAuth(_)) = &self.auth else {
            return Ok(None);
        };
        // The guard goes with the work: a caller that is dropped leaves a refresh
        // running, and the next one must not start a second on the same token.
        let guard = self.token_lock.clone().lock_owned().await;
        let store = self.token_store.clone();
        let server = self.server_name.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let Some(token) = store.load_token(&server)? else {
                return Ok(None);
            };
            if !token_is_expired(&token) {
                return Ok(Some(token.access_token));
            }
            let error = match refresh_mcp_oauth_token(&server, &token, &store) {
                Ok(refreshed) => return Ok(Some(refreshed.access_token)),
                Err(error) => error,
            };
            if error.is::<reqwest::Error>() {
                bail!(pt(PMsg::CapNotRefreshLoginMcpServer {
                    server: &server.to_string(),
                    error: &format!("{:#}", error)
                }));
            }
            // Another process may have refreshed first, which uses this refresh token
            // up. Its new token is in the store, or about to be.
            std::thread::sleep(Duration::from_millis(300));
            if let Some(newer) = store.load_token(&server)?.filter(|newer| {
                newer.access_token != token.access_token && !token_is_expired(newer)
            }) {
                return Ok(Some(newer.access_token));
            }
            bail!(pt(PMsg::CapMcpServerOauthTokenExpiredRun {
                server: &server.to_string(),
                error: &format!("{:#}", error)
            }))
        })
        .await
        .context("MCP OAuth token task failed")?
    }

    /// Send a JSON-RPC notification (no `id` field, no response expected).
    /// Used for protocol lifecycle messages like `notifications/initialized`.
    async fn send_notification(&self, method: &str) -> Result<()> {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method
        });

        let mut req = self.client.post(&self.url).json(&request);

        let user_has_accept = self
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("accept"));
        if !user_has_accept {
            req = req.header("Accept", MCP_HTTP_ACCEPT);
        }

        let user_has_authorization = self
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"));
        for (key, value) in &self.headers {
            req = req.header(key, value);
        }

        if !user_has_authorization {
            if let Some(token) = self.load_oauth_token().await? {
                req = req.bearer_auth(token);
            }
        }

        let user_has_session = self
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("mcp-session-id"));
        if !user_has_session {
            if let Some(sid) = self.session_id().await {
                req = req.header("Mcp-Session-Id", sid);
            }
        }

        if let Some(version) = self.protocol_version_header().await {
            req = req.header(MCP_PROTOCOL_VERSION_HEADER, version);
        }

        // Fire and forget — ignore response
        let _ = req.send().await;
        Ok(())
    }
}

async fn read_limited_response_text(
    response: reqwest::Response,
    server_name: &str,
) -> Result<String> {
    read_limited_response_text_with_limit(response, server_name, MAX_MCP_RESPONSE_BYTES).await
}

async fn read_limited_response_text_with_limit(
    response: reqwest::Response,
    server_name: &str,
    limit: usize,
) -> Result<String> {
    if let Some(declared) = response.content_length() {
        if declared > limit as u64 {
            bail!(
                "MCP server {} response body exceeds limit: declared {} bytes (max {} bytes)",
                server_name,
                declared,
                limit
            );
        }
    }

    let capacity = response
        .content_length()
        .unwrap_or_default()
        .min(limit as u64) as usize;
    let mut body = Vec::with_capacity(capacity);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.with_context(|| format!("Failed to read MCP HTTP body from {}", server_name))?;
        let observed = body.len().checked_add(chunk.len()).ok_or_else(|| {
            anyhow::anyhow!(
                "MCP server {} response body size overflowed while reading",
                server_name
            )
        })?;
        if observed > limit {
            bail!(
                "MCP server {} response body exceeds limit: received more than {} bytes",
                server_name,
                limit
            );
        }
        body.extend_from_slice(&chunk);
    }

    match String::from_utf8(body) {
        Ok(body) => Ok(body),
        Err(error) => Ok(String::from_utf8_lossy(error.as_bytes()).into_owned()),
    }
}

impl Drop for HttpClient {
    /// Best-effort Streamable-HTTP session teardown. When a stateful server handed us a
    /// `Mcp-Session-Id`, the MCP spec says the client SHOULD send an HTTP `DELETE` carrying
    /// that id so the server releases the session instead of leaking it until its own
    /// timeout. Fire-and-forget: detach onto the current runtime and ignore the outcome.
    fn drop(&mut self) {
        // Only meaningful once a session was captured (stateless / STDIO never set one).
        let Ok(guard) = self.session_id.try_lock() else {
            return;
        };
        let Some(session) = guard.clone() else {
            return;
        };
        drop(guard);
        // The DELETE is async; it needs a Tokio runtime. If dropped outside one (a
        // non-async shutdown path), skip — session cleanup is only advisory.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        // A session only exists post-handshake, so the negotiated revision is set by
        // now; `try_lock` failing just means the DELETE goes out unlabelled (advisory).
        let version = self
            .negotiated_version
            .try_lock()
            .ok()
            .and_then(|v| v.clone());
        let client = self.client.clone();
        let url = self.url.clone();
        let headers = self.headers.clone();
        handle.spawn(async move {
            delete_http_session(client, url, headers, session, version).await;
        });
    }
}

/// Send the MCP session-termination `DELETE`. Mirrors `send_request`'s header handling:
/// A user-pinned session is an attached resource, not this client's lease to
/// destroy. Only a server-issued session is eligible for best-effort cleanup.
/// Errors do not imply rollback or confirmed remote cleanup.
async fn delete_http_session(
    client: reqwest::Client,
    url: String,
    headers: BTreeMap<String, String>,
    session: String,
    protocol_version: Option<String>,
) {
    let user_has_session = headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("mcp-session-id"));
    if user_has_session {
        return;
    }
    let user_has_version = headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case(MCP_PROTOCOL_VERSION_HEADER));
    let mut req = client.delete(&url);
    for (key, value) in &headers {
        req = req.header(key, value);
    }
    if !user_has_session {
        req = req.header("Mcp-Session-Id", session);
    }
    if !user_has_version {
        if let Some(version) = protocol_version.filter(|v| !v.is_empty()) {
            req = req.header(MCP_PROTOCOL_VERSION_HEADER, version);
        }
    }
    // Teardown has its own short budget; a long ordinary RPC timeout must not
    // leave shutdown cleanup running indefinitely. No business tool is called.
    let _ = timeout(Duration::from_secs(2), req.send()).await;
}

#[async_trait]
impl McpClient for HttpClient {
    async fn initialize(&mut self) -> Result<InitializeResult> {
        super::requirements::validate(&self.required_experimental_capabilities)?;
        tokio::select! {
            biased;
            _ = self.closing.cancelled() => bail!("MCP transport is shut down"),
            result = self.negotiate() => result,
        }
    }

    fn on_tools_changed(&mut self, changed: ToolsChanged) {
        self.tools_changed = Some(changed);
    }

    async fn list_tools(&self) -> Result<ListToolsResult> {
        list_all_pages(|params| self.send_request("tools/list", params)).await
    }

    /// Each HTTP request has its own connection, so nothing is left to retire:
    /// a late reply to the abandoned call has no one to reach. The session is
    /// kept, with whatever the server holds in it.
    async fn finish_turn(&self) -> Result<()> {
        let abandoned = self.abandoned_request.load(Ordering::SeqCst);
        // Only the call seen here: one abandoned since is another turn's to settle.
        let _ = self.abandoned_request.compare_exchange(
            abandoned,
            0,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        Ok(())
    }

    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<CallToolResult> {
        let params = serde_json::json!({
            "name": tool_name,
            "arguments": arguments
        });

        let result = self.send_request("tools/call", Some(params)).await?;
        serde_json::from_value(result).context("Failed to parse tools/call result")
    }

    async fn shutdown(&self) {
        self.closing.cancel();
        let _shutdown = self.shutdown_lock.lock().await;
        let session = self.session_id.lock().await.take();
        if let Some(session) = session {
            let version = self.negotiated_version.lock().await.clone();
            delete_http_session(
                self.client.clone(),
                self.url.clone(),
                self.headers.clone(),
                session,
                version,
            )
            .await;
        }
        *self.status.lock().await = ServerStatus::Disconnected;
    }

    fn server_name(&self) -> &str {
        &self.server_name
    }

    fn status(&self) -> ServerStatus {
        if self.closing.is_cancelled() {
            return ServerStatus::Disconnected;
        }
        if self.abandoned_request.load(Ordering::SeqCst) != 0 {
            return ServerStatus::Failed(CANCELLED_TOOL_REQUEST.into());
        }
        self.status
            .try_lock()
            .map(|s| s.clone())
            .unwrap_or(ServerStatus::Disconnected)
    }
}

/// Parse a single JSON-RPC response out of an SSE-framed body.
///
/// MCP "Streamable HTTP" allows the server to reply as either a single
/// JSON document or a `text/event-stream` body containing one or more
/// SSE messages. The HTTP transport here only issues one request at a
/// time and waits for one matching response, so we walk the frames,
/// collect every `data:` line, and return the first frame whose JSON
/// body has `id == request_id`.
///
/// SSE framing rules followed:
/// * lines separated by `\n` (`\r\n` accepted via `str::lines`),
/// * frames separated by a blank line (`\n\n`),
/// * a frame's `data:` lines concatenate with `\n` between them,
/// * leading single space after `data:` is stripped per spec,
/// * `:`-prefixed comment lines and other field types (`event:`,
///   `id:`, `retry:`) are ignored — we only care about `data`.
///
/// Frames whose data isn't valid JSON, or is a JSON-RPC notification
/// (no `id`), or has a different `id`, are skipped silently — that
/// matches what a streaming client should do, and avoids a noisy
/// error when servers emit informational events alongside the actual
/// response.
#[cfg(test)]
fn parse_sse_jsonrpc(body: &str, request_id: u64) -> Result<super::types::JsonRpcResponse> {
    let deadline = RequestDeadline::new("tools/call", request_id, Duration::from_secs(1));
    let mut frames = SseFrames::new(request_id, &deadline);
    match frames.push(body.as_bytes()) {
        Some(response) => Ok(response),
        None => frames.finish(),
    }
}

/// The frames of one event stream, taken as the bytes arrive.
struct SseFrames<'a> {
    request_id: u64,
    deadline: &'a RequestDeadline,
    /// Bytes of a line whose end has not arrived.
    line: Vec<u8>,
    /// The `data:` of the frame being read.
    data: String,
}

impl<'a> SseFrames<'a> {
    fn new(request_id: u64, deadline: &'a RequestDeadline) -> Self {
        Self {
            request_id,
            deadline,
            line: Vec::new(),
            data: String::new(),
        }
    }

    /// Take the next bytes; the response, once its frame is complete.
    fn push(&mut self, bytes: &[u8]) -> Option<super::types::JsonRpcResponse> {
        for part in bytes.split_inclusive(|&byte| byte == b'\n') {
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                if let Some(response) = self.end_line() {
                    return Some(response);
                }
            }
        }
        None
    }

    /// The stream ended; its last frame may lack the closing blank line.
    fn finish(mut self) -> Result<super::types::JsonRpcResponse> {
        self.end_line().or_else(|| self.end_frame()).ok_or_else(|| {
            anyhow::anyhow!(
                "event-stream contained no JSON-RPC response matching id {}",
                self.request_id
            )
        })
    }

    fn end_line(&mut self) -> Option<super::types::JsonRpcResponse> {
        let bytes = std::mem::take(&mut self.line);
        let text = String::from_utf8_lossy(&bytes);
        let line = text.strip_suffix('\n').unwrap_or(&text);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            return self.end_frame();
        }
        // event:, id:, retry:, and `:`-comments are deliberately ignored.
        if let Some(rest) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            // Per SSE spec a single leading space after `data:` is stripped.
            self.data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
        None
    }

    fn end_frame(&mut self) -> Option<super::types::JsonRpcResponse> {
        let message: serde_json::Value =
            serde_json::from_str(&std::mem::take(&mut self.data)).ok()?;
        self.deadline.observe(&message);
        if message.get("id").and_then(|id| id.as_u64()) != Some(self.request_id) {
            return None;
        }
        serde_json::from_value(message).ok()
    }
}

/// Read an event stream up to the response to `request_id`, and no further: a
/// server may keep the stream open after answering.
async fn read_sse_jsonrpc(
    response: reqwest::Response,
    server_name: &str,
    request_id: u64,
    deadline: &RequestDeadline,
) -> Result<super::types::JsonRpcResponse> {
    let mut frames = SseFrames::new(request_id, deadline);
    let mut received = 0usize;
    // For the error only: what a stream without our answer began with.
    let mut head = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.with_context(|| format!("Failed to read MCP HTTP body from {server_name}"))?;
        received = received.saturating_add(chunk.len());
        if received > MAX_MCP_RESPONSE_BYTES {
            bail!(
                "MCP server {server_name} response body exceeds limit: received more than \
                 {MAX_MCP_RESPONSE_BYTES} bytes"
            );
        }
        head.extend(chunk.iter().take(200usize.saturating_sub(head.len())));
        if let Some(response) = frames.push(&chunk) {
            return Ok(response);
        }
    }
    frames.finish().with_context(|| {
        format!(
            "Failed to parse MCP SSE response from {server_name} (first 200 bytes: {:?})",
            String::from_utf8_lossy(&head)
        )
    })
}

#[cfg(test)]
mod sse_tests {
    use super::*;

    #[test]
    fn single_data_frame_with_event_header() {
        let body =
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\n\n";
        let resp = parse_sse_jsonrpc(body, 1).expect("parse");
        assert_eq!(resp.id, 1);
        assert!(resp.error.is_none());
        assert_eq!(
            resp.result
                .as_ref()
                .and_then(|v| v.get("ok"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn data_only_frame_without_event_header() {
        let body = "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n\n";
        let resp = parse_sse_jsonrpc(body, 7).expect("parse");
        assert_eq!(resp.id, 7);
    }

    #[test]
    fn skips_notifications_picks_matching_id() {
        // First frame is a notification (no id), second is unrelated id,
        // third matches — must return the third.
        let body = "data: {\"jsonrpc\":\"2.0\",\"method\":\"progress\",\"params\":{}}\n\n\
                    data: {\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{}}\n\n\
                    data: {\"jsonrpc\":\"2.0\",\"id\":42,\"result\":{\"hit\":true}}\n\n";
        let resp = parse_sse_jsonrpc(body, 42).expect("parse");
        assert_eq!(resp.id, 42);
        assert_eq!(
            resp.result
                .as_ref()
                .and_then(|v| v.get("hit"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn multi_line_data_concatenates() {
        // SSE spec: multiple `data:` lines in one frame join with `\n`.
        // JSON allows interior newlines in values? No — the canonical
        // case here is split across two `data:` lines for readability.
        let body = "data: {\"jsonrpc\":\"2.0\",\n\
                    data: \"id\":3,\n\
                    data: \"result\":{}}\n\n";
        let resp = parse_sse_jsonrpc(body, 3).expect("parse");
        assert_eq!(resp.id, 3);
    }

    #[test]
    fn trailing_frame_without_blank_terminator() {
        // Server may close the connection without emitting the final
        // blank line. Last buffered frame should still match.
        let body = "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}";
        let resp = parse_sse_jsonrpc(body, 2).expect("parse");
        assert_eq!(resp.id, 2);
    }

    #[test]
    fn ignores_sse_comments_and_other_fields() {
        let body = ": this is a heartbeat comment\n\
                    event: message\n\
                    id: 17\n\
                    retry: 5000\n\
                    data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";
        let resp = parse_sse_jsonrpc(body, 1).expect("parse");
        assert_eq!(resp.id, 1);
    }

    #[test]
    fn no_matching_id_returns_error() {
        let body = "data: {\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{}}\n\n";
        let err = parse_sse_jsonrpc(body, 1).expect_err("must fail");
        assert!(format!("{}", err).contains("no JSON-RPC response matching id 1"));
    }

    #[test]
    fn skips_non_json_data_lines() {
        let body = "data: [DONE]\n\n\
                    data: {\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{}}\n\n";
        let resp = parse_sse_jsonrpc(body, 5).expect("parse");
        assert_eq!(resp.id, 5);
    }
}

#[cfg(test)]
mod response_limit_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn response_from_raw(raw_response: &'static [u8]) -> reqwest::Response {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("local address");
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await;
            socket
                .write_all(raw_response)
                .await
                .expect("write response");
        });

        reqwest::Client::new()
            .get(format!("http://{address}"))
            .send()
            .await
            .expect("request")
    }

    #[tokio::test]
    async fn rejects_declared_content_length_before_reading_body() {
        let response = response_from_raw(
            b"HTTP/1.1 200 OK\r\nContent-Length: 33\r\nConnection: close\r\n\r\n",
        )
        .await;

        let error = read_limited_response_text_with_limit(response, "oversized", 32)
            .await
            .expect_err("declared oversized response must fail");
        let message = error.to_string();
        assert!(message.contains("declared 33 bytes"), "{message}");
        assert!(message.contains("max 32 bytes"), "{message}");
    }

    #[tokio::test]
    async fn rejects_chunked_body_when_observed_size_exceeds_limit() {
        let response = response_from_raw(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
              20\r\n01234567890123456789012345678901\r\n\
              1\r\nx\r\n0\r\n\r\n",
        )
        .await;
        assert_eq!(response.content_length(), None);

        let error = read_limited_response_text_with_limit(response, "chunked", 32)
            .await
            .expect_err("observed oversized response must fail");
        assert!(
            error.to_string().contains("received more than 32 bytes"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn accepts_body_at_exact_limit() {
        let response = response_from_raw(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
        )
        .await;

        let body = read_limited_response_text_with_limit(response, "exact", 5)
            .await
            .expect("body at the limit is valid");
        assert_eq!(body, "hello");
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use crate::mcp::types::MCP_PROTOCOL_VERSION;
    use reqwest::header::HeaderMap;

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn cleanup_preserves_attached_sessions_and_bounds_owned_session_delete() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let (keep_clock, release_clock) = std::sync::mpsc::channel::<()>();
        let clock = tokio::task::spawn_blocking(move || {
            let _ = release_clock.recv_timeout(Duration::from_secs(10));
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let url = format!("http://{address}/mcp");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let began = tokio::time::Instant::now();
        delete_http_session(
            client.clone(),
            url.clone(),
            BTreeMap::from([("mCp-SeSsIoN-iD".into(), "attached-not-owned".into())]),
            "server-offered".into(),
            None,
        )
        .await;
        assert_eq!(began.elapsed(), Duration::ZERO);
        // No request was dispatched: the first actual connection below must
        // carry the owned ID, never the attached ID or the ignored offer.
        let observed = Arc::new(tokio::sync::Notify::new());
        let seen = observed.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            assert!(headers.starts_with("DELETE "));
            assert!(headers
                .to_ascii_lowercase()
                .contains("mcp-session-id: owned"));
            assert!(!headers.contains("attached-not-owned"));
            seen.notify_one();
            std::future::pending::<()>().await;
        });
        let deletion = tokio::spawn(delete_http_session(
            client,
            url,
            BTreeMap::new(),
            "owned".into(),
            None,
        ));
        observed.notified().await;
        tokio::time::advance(Duration::from_secs(2)).await;
        deletion.await.unwrap();
        assert_eq!(began.elapsed(), Duration::from_secs(2));
        server.abort();
        drop(keep_clock);
        let _ = clock.await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn shutdown_awaits_one_owned_session_delete_and_rejects_stale_calls() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (keep_clock, release_clock) = std::sync::mpsc::channel::<()>();
        let clock = tokio::task::spawn_blocking(move || {
            let _ = release_clock.recv_timeout(Duration::from_secs(10));
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let observed = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let server = {
            let observed = observed.clone();
            let release = release.clone();
            tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("DELETE "));
                loop {
                    line.clear();
                    stream.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                }
                observed.notify_one();
                release.notified().await;
                stream
                    .get_mut()
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
            })
        };
        let client = Arc::new(HttpClient::new(
            "owned".into(),
            url,
            BTreeMap::new(),
            None,
            None,
            McpTokenStore::new("/nonexistent/mcp_auth.toml".into()),
        ));
        *client.session_id.lock().await = Some("owned-session".into());
        let first = {
            let client = client.clone();
            tokio::spawn(async move { client.shutdown().await })
        };
        observed.notified().await;
        let second = {
            let client = client.clone();
            tokio::spawn(async move { client.shutdown().await })
        };
        tokio::task::yield_now().await;
        assert!(!first.is_finished() && !second.is_finished());
        assert!(client
            .call_tool("any", serde_json::json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("shut down"));
        release.notify_one();
        first.await.unwrap();
        second.await.unwrap();
        server.await.unwrap();
        assert!(
            client.session_id().await.is_none(),
            "Drop must not delete the same session again"
        );
        assert!(matches!(client.status(), ServerStatus::Disconnected));
        drop(keep_clock);
        clock.await.unwrap();
    }

    fn client() -> HttpClient {
        HttpClient::new(
            "t".into(),
            "http://localhost/mcp".into(),
            BTreeMap::new(),
            None,
            Some(1000),
            McpTokenStore::new("/nonexistent/mcp_auth.toml".into()),
        )
    }

    #[tokio::test]
    async fn captures_session_id_from_response_headers() {
        let c = client();
        assert!(
            c.session_id().await.is_none(),
            "no session before any response"
        );
        let mut h = HeaderMap::new();
        h.insert("mcp-session-id", "abc-123".parse().unwrap());
        c.capture_session_id(&h).await.unwrap();
        assert_eq!(
            c.session_id().await.as_deref(),
            Some("abc-123"),
            "captured + replayable"
        );
    }

    #[tokio::test]
    async fn no_protocol_version_header_before_handshake() {
        let c = client();
        assert!(
            c.protocol_version_header().await.is_none(),
            "the header is scoped to requests AFTER initialize; sending it on the \
             handshake itself claims a revision that was never negotiated"
        );
    }

    #[tokio::test]
    async fn protocol_version_header_echoes_what_the_server_agreed_to() {
        let c = client();
        // Server negotiated itself DOWN from what we asked for.
        *c.negotiated_version.lock().await = Some("2024-11-05".to_string());
        assert_eq!(
            c.protocol_version_header().await.as_deref(),
            Some("2024-11-05"),
            "must echo the server's revision, not MCP_PROTOCOL_VERSION"
        );
        assert_ne!(MCP_PROTOCOL_VERSION, "2024-11-05", "test would be vacuous");
    }

    #[tokio::test]
    async fn empty_negotiated_version_sends_no_header() {
        let c = client();
        *c.negotiated_version.lock().await = Some(String::new());
        assert!(
            c.protocol_version_header().await.is_none(),
            "an empty value must not become an empty header"
        );
    }

    #[tokio::test]
    async fn user_pinned_protocol_version_header_is_not_overridden() {
        let mut headers = BTreeMap::new();
        headers.insert("mcp-protocol-version".to_string(), "2025-06-18".to_string());
        let c = HttpClient::new(
            "t".into(),
            "http://localhost/mcp".into(),
            headers,
            None,
            Some(1000),
            McpTokenStore::new("/nonexistent/mcp_auth.toml".into()),
        );
        *c.negotiated_version.lock().await = Some("2025-11-25".to_string());
        assert!(
            c.protocol_version_header().await.is_none(),
            "a user-pinned header wins; we must not emit a second one"
        );
    }

    #[tokio::test]
    async fn ignores_missing_or_empty_session_id() {
        let c = client();
        c.capture_session_id(&HeaderMap::new()).await.unwrap(); // header absent
        assert!(c.session_id().await.is_none());
        let mut h = HeaderMap::new();
        h.insert("mcp-session-id", "".parse().unwrap());
        c.capture_session_id(&h).await.unwrap(); // header present but empty
        assert!(
            c.session_id().await.is_none(),
            "empty value must not overwrite"
        );
    }
}
