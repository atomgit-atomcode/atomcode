//! Anthropic Messages API (`/v1/messages`) `LlmProvider` adapter (Claude Opus / Sonnet
//! / Haiku).
//!
//! Sibling of [`openai_compat`](super::openai_compat) — same seam, different wire. Design
//! notes (grounded in the kernel contract):
//!   - Anthropic's stream is EVENT-typed SSE (`message_start` / `content_block_*` /
//!     `message_delta` / `message_stop`), not OpenAI's choice-delta chunks, so this has
//!     its own [`AnthropicSseDecoder`]. Tool-call args stream as `input_json_delta`
//!     fragments BUFFERED per content-block index and emitted as one whole
//!     [`StreamEvent::ToolCall`] at `content_block_stop` (no partial-tool-call kernel
//!     variant) — plus a live [`StreamEvent::ToolCallDelta`] per fragment.
//!   - THINKING is signed: each `thinking` block carries an opaque `signature` that MUST
//!     be echoed back VERBATIM next turn. The decoder emits the thinking text as
//!     [`StreamEvent::Reasoning`] (live + flat `Message.reasoning`) and the signature as
//!     [`StreamEvent::ReasoningSignature`] at `content_block_stop`; the kernel stores one
//!     [`ReasoningBlock`](atomcode_kernel::message::ReasoningBlock) per block, which this
//!     adapter replays as signed `thinking`/`redacted_thinking` content next request.
//!   - `system` is a TOP-LEVEL request field (not a message role); `max_tokens` is
//!     REQUIRED; tool `input_schema` (not `function.parameters`); `tool_use.input` is a
//!     JSON OBJECT (not a string). Native auth uses `x-api-key` + `anthropic-version`;
//!     documented compatible gateways may require Bearer authentication.
//!   - PREFIX BYTE-STABILITY for prompt caching: the body is built from a BTreeMap-backed
//!     `Map` (sorted on serialize) with no timestamps/uuids, so the same
//!     `(system, messages, tools)` always serialize identically.

use super::retry::{self, RetryPolicy};
use super::{tool_args_too_large_message, MAX_RESPONSE_TOOL_ARG_BYTES};
use async_trait::async_trait;
use atomcode_kernel::message::{Message, Role};
use atomcode_kernel::provider::{ChatOptions, LlmProvider, ReasoningEffort, ToolChoice};
use atomcode_kernel::stream::{ProviderError, StreamEvent, TokenUsage};
use atomcode_kernel::tool::{ToolCall, ToolDef};
use futures::stream::BoxStream;
use futures::StreamExt;
use serde_json::{json, Map, Value};
use std::time::Duration;

// ---------------------------------------------------------------------------
// Config + provider
// ---------------------------------------------------------------------------

/// Construction-time config for the Anthropic Messages API adapter. The kernel never
/// sees any of this — it enters the adapter here, off the `LlmProvider` contract.
#[derive(Clone)]
pub struct AnthropicConfig {
    pub api_key: String,
    /// Explicit DeepSeek Messages dialect; never inferred from the URL.
    pub deepseek_messages: bool,
    /// API host root (no path), e.g. `https://api.anthropic.com`. The adapter appends
    /// `/v1/messages`.
    pub base_url: String,
    pub model: String,
    /// Whether user image blocks are emitted. Disabled profiles degrade to text.
    pub supports_vision: bool,
    pub context_window: u32,
    /// REQUIRED output cap for the Messages API. Used when `ChatOptions::max_tokens` is
    /// `None` (Anthropic rejects a request with no `max_tokens`).
    pub max_tokens: u32,
    /// `anthropic-version` header value.
    pub anthropic_version: String,
    /// Enable extended thinking (`thinking: {type:"adaptive"}`). Off by default — only
    /// the 4.6+ models accept it, and the assistant must then echo signed thinking
    /// blocks back (handled via `reasoning_blocks`).
    pub thinking: bool,
    /// Forward sampling params (`temperature` / future `top_p` / `top_k`) on the wire.
    /// **Off by default** because the default model is a modern Claude (Opus 4.7+),
    /// which REMOVED these — sending `temperature` 400s — and extended thinking is
    /// likewise incompatible with a custom temperature. Set `true` ONLY for an older
    /// Claude (e.g. Sonnet 3.x / Haiku 3.x) that still accepts them; do not combine
    /// with `thinking`.
    pub send_sampling_params: bool,
    /// Per-chunk stream-idle watchdog: no bytes for this long ⇒ terminal error.
    /// Governs the INTER-token phase (after the first content of a stream).
    pub idle_timeout: Duration,
    /// FIRST-content (prefill) watchdog: no content for this long BEFORE the
    /// first content of a (re)opened stream ⇒ terminal error. Separate from (and ≥)
    /// `idle_timeout`; wired from the coding-layer `first_token_timeout`.
    pub first_token_timeout: Duration,
    pub connect_timeout: Duration,
    /// Per-attempt response-header timeout (default 300s) — see the matching
    /// field on `OpenAiCompatConfig`. A gateway that accepts the connection but never
    /// responds would otherwise hang forever. A timeout is classified retryable.
    pub open_timeout: Duration,
    /// Retry policy for the OPEN call only (mid-stream errors are never retried).
    pub retry: RetryPolicy,
    /// User-Agent sent on every request. `None` ⇒ [`super::DEFAULT_USER_AGENT`]; the
    /// driver injects `atomcode/<version>` for gateway attribution. See the
    /// `OpenAiCompatConfig::user_agent` doc for why a local const won't do.
    pub user_agent: Option<String>,
    pub headers: atomcode_config::provider_headers::ProviderHeaders,
    /// Disable TLS certificate verification (self-signed / internal gateways).
    /// Mirrors core's `ProviderConfig::skip_tls_verify`. Default false.
    pub skip_tls_verify: bool,
    /// Reasoning-effort levels this endpoint exposes; empty = no such control.
    /// Coding assembly fills it from config, reported via
    /// [`LlmProvider::effort_levels`].
    pub effort_levels: Vec<String>,
    /// Where `ATOMCODE_WIRE_DUMP=1` writes sensitive request diagnostics (the host
    /// passes `<user tree>/wire-dump`). `None` ⇒ no dump even with the switch on.
    pub wire_dump_dir: Option<std::path::PathBuf>,
}

impl AnthropicConfig {
    pub fn new(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let model = model.into();
        Self {
            api_key: api_key.into(),
            deepseek_messages: false,
            base_url: base_url.into(),
            supports_vision: super::model_suggests_vision(&model),
            model,
            context_window: 200_000,
            max_tokens: 4096,
            anthropic_version: "2023-06-01".to_string(),
            thinking: false,
            send_sampling_params: false,
            idle_timeout: super::default_stream_timeout(),
            first_token_timeout: super::default_first_token_timeout(),
            open_timeout: Duration::from_secs(300),
            connect_timeout: Duration::from_secs(30),
            retry: RetryPolicy::default(),
            user_agent: None,
            headers: Default::default(),
            skip_tls_verify: false,
            effort_levels: Vec::new(),
            wire_dump_dir: None,
        }
    }
}

pub struct AnthropicProvider {
    cfg: AnthropicConfig,
    client: std::sync::Arc<super::openai_compat::SwappableClient>,
    url: String,
    /// Stable per-conversation id bound ONCE by the kernel; see the field on
    /// `OpenAiCompatProvider`. `OnceLock` — constant for the provider's life.
    /// Forwarded as `x-atomcode-session-id`. Unset ⇒ omitted.
    session_id: std::sync::OnceLock<String>,
}

impl AnthropicProvider {
    pub fn new(cfg: AnthropicConfig) -> Result<Self, ProviderError> {
        let custom_headers = !cfg.headers.is_empty();
        let connect_timeout = cfg.connect_timeout;
        let user_agent = cfg.user_agent.clone();
        let skip_tls_verify = cfg.skip_tls_verify;
        let client = std::sync::Arc::new(
            super::openai_compat::SwappableClient::new_with_proxy(false, move |_, proxy| {
                let mut builder = super::auto_proxy::apply(
                    crate::proxy::apply_async_proxy_policy(reqwest::Client::builder()),
                    proxy,
                )?
                .redirect(if custom_headers {
                    reqwest::redirect::Policy::none()
                } else {
                    reqwest::redirect::Policy::default()
                })
                .connect_timeout(connect_timeout)
                // Reap idle keep-alives before the server does (see POOL_IDLE_TIMEOUT).
                .pool_idle_timeout(retry::POOL_IDLE_TIMEOUT)
                // Product UA for gateway attribution (parity with core's build_http_client).
                .user_agent(user_agent.as_deref().unwrap_or(super::DEFAULT_USER_AGENT));
                if skip_tls_verify {
                    builder = builder.danger_accept_invalid_certs(true);
                }
                builder.build().map_err(|e| ProviderError {
                    retryable: false,
                    message: format!("http client build failed: {e}"),
                    ..Default::default()
                })
            })?
            .with_headers(cfg.headers.clone()),
        );
        let base = cfg.base_url.trim_end_matches('/');
        let url = if cfg.deepseek_messages && base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        };
        Ok(Self {
            cfg,
            client,
            url,
            session_id: std::sync::OnceLock::new(),
        })
    }
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn model_name(&self) -> &str {
        &self.cfg.model
    }

    fn context_window(&self) -> u32 {
        self.cfg.context_window
    }

    fn default_max_output_tokens(&self) -> Option<u32> {
        Some(self.cfg.max_tokens)
    }

    /// The same flag `format_user_message` degrades on.
    fn supports_vision(&self) -> bool {
        self.cfg.supports_vision
    }

    fn effort_levels(&self) -> Vec<String> {
        self.cfg.effort_levels.clone()
    }

    fn bind_session_id(&self, session_id: &str) {
        let _ = self.session_id.set(session_id.to_string());
    }

    async fn chat_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDef],
        options: &ChatOptions,
    ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
        if self.cfg.deepseek_messages
            && self.cfg.thinking
            && !options.prefer_no_thinking
            && matches!(
                options.reasoning_effort,
                Some(ReasoningEffort::Medium | ReasoningEffort::XHigh)
            )
        {
            return Err(ProviderError {
                message: "DeepSeek Messages supports reasoning effort low, high or max".into(),
                retryable: false,
                ..Default::default()
            });
        }
        if self.cfg.deepseek_messages
            && matches!(
                options.tool_choice,
                ToolChoice::Required | ToolChoice::Specific(_)
            )
        {
            return Err(ProviderError {
                message: "DeepSeek Messages forced tool choice is not supported by this adapter"
                    .into(),
                retryable: false,
                ..Default::default()
            });
        }
        let body = build_request_body(&self.cfg.model, messages, tools, options, &self.cfg);
        super::record_request_diagnostics(
            self.cfg.wire_dump_dir.as_deref(),
            &self.cfg.model,
            &body,
        );

        // Open the stream. A hard failure here returns `Err` so the kernel's
        // agent-layer open retry still applies.
        let policy = retry::policy_for_call(&self.cfg.retry, options);
        let request_recovery = options.request_recovery.clone();
        let caller_recovers = request_recovery.is_some();
        let client = self.client.clone();
        let url = self.url.clone();
        let api_key = self.cfg.api_key.clone();
        let anthropic_version = self.cfg.anthropic_version.clone();
        // Snapshot the session id once; reused across the open and any mid-stream reopen.
        let session_id = self.session_id.get().cloned().unwrap_or_default();
        let idle = self.cfg.idle_timeout;
        let first_token = self.cfg.first_token_timeout;
        let open_timeout = self.cfg.open_timeout;
        let rate_limit_retry_owner = options.rate_limit_retry_owner;
        let resp = open_stream(
            &client,
            &url,
            &body,
            &api_key,
            &anthropic_version,
            &session_id,
            &policy,
            rate_limit_retry_owner,
            request_recovery.as_ref(),
            open_timeout,
        )
        .await?;

        let reasoning_provider = if self.cfg.deepseek_messages {
            format!("deepseek-messages:{}", self.cfg.model)
        } else {
            "anthropic".to_owned()
        };
        let s = async_stream::stream! {
            // A body that dies before replay-sensitive output reaches the consumer is
            // safe to redo wholesale. Metadata may repeat; content and tool data may not.
            // 1 initial open + up to 2 transparent reopens — a gateway resetting
            // connections under load can drop more than one attempt before a
            // healthy backend answers.
            let max_stream_attempts: u32 = if caller_recovers { 1 } else { 3 };
            let mut stream_attempt = 1u32;
            let mut reconnect_attempts = 0u32;
            let mut resp = resp;
            'reopen: loop {
                let mut dec = AnthropicSseDecoder::new();
                dec.reasoning_provider = reasoning_provider.clone();
                let mut emitted_replay_sensitive = false;
                let mut pending_metadata = Vec::new();
                let byte_stream = resp.bytes_stream();
                futures::pin_mut!(byte_stream);
                // Heartbeats and metadata do not end prefill or extend the
                // content deadline. Every decoded content event resets idle.
                // A transparent reopen gets a fresh first-content budget.
                let mut watchdog = super::StreamWatchdog::new(Some(first_token), Some(idle));
                loop {
                    match retry::next_chunk_phased(
                        &mut byte_stream,
                        &watchdog,
                    )
                    .await
                    {
                        Err(_elapsed) => {
                            let mut error = retry::stream_idle_error(&watchdog);
                            error.retryable = caller_recovers && !emitted_replay_sensitive;
                            yield StreamEvent::Error(error);
                            return;
                        }
                        Ok(None) => {
                            for ev in dec.finish() {
                                if !emitted_replay_sensitive && retry::is_attempt_metadata_event(&ev) {
                                    pending_metadata.push(ev);
                                    continue;
                                }
                                if retry::is_replay_sensitive_event(&ev)
                                    || matches!(ev, StreamEvent::Done { .. } | StreamEvent::Error(_))
                                {
                                    for metadata in pending_metadata.drain(..) { yield metadata; }
                                }
                                watchdog.observe(&ev);
                                emitted_replay_sensitive |= retry::is_replay_sensitive_event(&ev);
                                yield ev;
                            }
                            return;
                        }
                        Ok(Some(Err(e))) => {
                            // Message already logically complete (a `stop_reason`
                            // arrived) AND the error is a benign transport drop — a
                            // gateway closing the keep-alive after the final delta but
                            // before `message_stop`, which rustls surfaces as a missing
                            // TLS close_notify / UnexpectedEof. Treat it as a CLEAN end
                            // (flush + Done), not a spurious mid-turn interruption.
                            if dec.seen_stop() && retry::is_stale_connection_error(&e) {
                                for ev in dec.finish() {
                                    if !emitted_replay_sensitive && retry::is_attempt_metadata_event(&ev) {
                                        pending_metadata.push(ev);
                                        continue;
                                    }
                                    if retry::is_replay_sensitive_event(&ev)
                                        || matches!(ev, StreamEvent::Done { .. } | StreamEvent::Error(_))
                                    {
                                        for metadata in pending_metadata.drain(..) { yield metadata; }
                                    }
                                    watchdog.observe(&ev);
                                emitted_replay_sensitive |= retry::is_replay_sensitive_event(&ev);
                                    yield ev;
                                }
                                return;
                            }
                            if !emitted_replay_sensitive && stream_attempt < max_stream_attempts {
                                reconnect_attempts += 1;
                                // Brief, esc-interruptible backoff before reopening so an
                                // immediate retry does not slam a gateway resetting under load.
                                tokio::time::sleep(retry::compute_backoff(stream_attempt, &policy)).await;
                                if let Ok(fresh) =
                                    open_stream(&client, &url, &body, &api_key, &anthropic_version, &session_id, &policy, rate_limit_retry_owner, request_recovery.as_ref(), open_timeout).await
                                {
                                    stream_attempt += 1;
                                    resp = fresh;
                                    continue 'reopen;
                                }
                            }
                            // Repair the pool for the caller's next attempt without
                            // opening a hidden request or replaying content here.
                            if caller_recovers && (retry::is_stale_connection_error(&e) || retry::chain_has_tls_corruption(&e)) {
                                let capped = client.is_tls12() || atomcode_config::tls::should_cap_url(&url);
                                if let Err(error) = client.rebuild(capped) {
                                    yield StreamEvent::Error(error);
                                    return;
                                }
                            }
                            yield StreamEvent::Error(ProviderError {
                                retryable: caller_recovers && !emitted_replay_sensitive,
                                code: retry::stream_read_error_code(&e),
                                message: retry::stream_read_error_message(
                                    &e,
                                    if emitted_replay_sensitive {
                                        retry::StreamReadRecovery::PartialResponse
                                    } else {
                                        retry::StreamReadRecovery::RetryExhausted {
                                            attempts: reconnect_attempts,
                                        }
                                    },
                                ),
                                ..Default::default()
                            });
                            return;
                        }
                        Ok(Some(Ok(chunk))) => {
                            let mut terminal = false;
                            for ev in dec.feed(chunk.as_ref()) {
                                if !emitted_replay_sensitive && retry::is_attempt_metadata_event(&ev) {
                                    pending_metadata.push(ev);
                                    continue;
                                }
                                if retry::is_replay_sensitive_event(&ev)
                                    || matches!(ev, StreamEvent::Done { .. } | StreamEvent::Error(_))
                                {
                                    for metadata in pending_metadata.drain(..) { yield metadata; }
                                }
                                watchdog.observe(&ev);
                                emitted_replay_sensitive |= retry::is_replay_sensitive_event(&ev);
                                if matches!(ev, StreamEvent::Done { .. } | StreamEvent::Error(_)) {
                                    terminal = true;
                                }
                                yield ev;
                            }
                            if terminal { return; }
                        }
                    }
                }
            }
        };

        let headers = self.cfg.headers.clone();
        Ok(
            s.map(move |event| super::redact_header_error(event, &headers))
                .boxed(),
        )
    }
}

/// The session headers one request carries: `x-atomcode-session-id` (gateway
/// prefix-cache affinity), omitted when no session is bound, and on `opencode.ai`
/// the `x-opencode-session` OpenCode requires — the same id, or a per-process one
/// when none is bound, since OpenCode may refuse a request without it. Shared with
/// the OpenAI-compatible adapter through `apply_opencode_session`, so the two
/// formats cannot disagree about when OpenCode gets it.
fn with_session_headers(
    req: reqwest::RequestBuilder,
    url: &str,
    session_id: &str,
) -> reqwest::RequestBuilder {
    let mut req = req;
    if !session_id.is_empty() {
        req = req.header("x-atomcode-session-id", session_id);
    }
    super::openai_compat::apply_opencode_session(url, req, session_id)
}

/// Open one `/v1/messages` stream, retrying the OPEN (transient status /
/// transport) per `policy`. Shared by the initial open and the mid-stream
/// re-open so both paths behave identically.
async fn open_stream(
    client: &super::openai_compat::SwappableClient,
    url: &str,
    body: &Value,
    api_key: &str,
    anthropic_version: &str,
    session_id: &str,
    policy: &RetryPolicy,
    rate_limit_retry_owner: atomcode_kernel::provider::RateLimitRetryOwner,
    request_recovery: Option<&atomcode_kernel::provider::RequestRecoveryBudget>,
    open_timeout: Duration,
) -> Result<reqwest::Response, ProviderError> {
    retry::bounded_open(
        open_timeout,
        request_recovery,
        open_stream_attempts(
            client,
            url,
            body,
            api_key,
            anthropic_version,
            session_id,
            policy,
            rate_limit_retry_owner,
            request_recovery.is_some(),
            open_timeout,
        ),
    )
    .await
}

/// The Messages wire does not imply the native Anthropic authentication scheme.
/// Keep discovery and inference on the same documented auth policy. Match exact
/// hosts AND routes; custom gateways retain native auth and account overrides.
/// Sources: LongCat APIDocs, Kimi Messages, SiliconFlow messages-post and
/// OpenRouter / Ark Coding Plan Claude Code integration (linked in the catalog).
pub(super) fn authenticate(
    request: reqwest::RequestBuilder,
    url: &str,
    key: &str,
) -> reqwest::RequestBuilder {
    let bearer = reqwest::Url::parse(url).ok().is_some_and(|url| {
        matches!(
            (url.host_str().unwrap_or_default(), url.path()),
            ("api.longcat.chat", "/anthropic/v1/messages" | "/v1/models")
                | ("api.moonshot.cn", "/anthropic/v1/messages" | "/v1/models")
                | ("api.siliconflow.cn", "/v1/messages" | "/v1/models")
                | ("openrouter.ai", "/api/v1/messages" | "/api/v1/models")
                | (
                    "api.lkeap.cloud.tencent.com",
                    "/coding/anthropic/v1/messages" | "/coding/anthropic/v1/models"
                )
                | (
                    "tokenhub.tencentmaas.com",
                    "/plan/anthropic/v1/messages" | "/plan/anthropic/v1/models"
                )
                | (
                    "ark.cn-beijing.volces.com",
                    "/api/coding/v1/messages" | "/api/coding/v1/models"
                )
        )
    });
    if bearer {
        request.bearer_auth(key)
    } else {
        request.header("x-api-key", key)
    }
}

pub(super) fn default_auth_key<'a>(
    key: Option<&'a str>,
    headers: &atomcode_config::provider_headers::ProviderHeaders,
) -> Option<&'a str> {
    // 显式鉴权头优先，避免默认凭据以另一种头部发给同一端点。
    key.filter(|key| {
        !key.is_empty()
            && !headers
                .iter()
                .any(|(name, _)| matches!(name, "authorization" | "x-api-key"))
    })
}

async fn open_stream_attempts(
    client: &super::openai_compat::SwappableClient,
    url: &str,
    body: &Value,
    api_key: &str,
    anthropic_version: &str,
    session_id: &str,
    policy: &RetryPolicy,
    rate_limit_retry_owner: atomcode_kernel::provider::RateLimitRetryOwner,
    caller_recovers: bool,
    open_timeout: Duration,
) -> Result<reqwest::Response, ProviderError> {
    let body_bytes = super::request_size::serialize(url, body)?;
    let mut attempt = 1u32;
    let mut certificates_reread = false;
    let mut timeout_pool_refreshed = false;
    loop {
        let http = client.for_request().await?;
        let mut req = http
            .post(url)
            .header("anthropic-version", anthropic_version)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_bytes.clone());
        if let Some(key) = default_auth_key(Some(api_key), &client.headers) {
            req = authenticate(req, url, key);
        }
        req = with_session_headers(req, url, session_id);
        req = super::apply_account_headers(req, &client.headers)?;
        // TTFB watchdog for THIS attempt (mirrors openai_compat): bounds only the
        // silent-gateway wait, never a slow streaming body.
        let send = match tokio::time::timeout(open_timeout, req.send()).await {
            Ok(r) => r,
            Err(_elapsed) => {
                tracing::warn!(
                    phase = "response_headers",
                    attempt,
                    timeout_ms = open_timeout.as_millis() as u64,
                    pool_refreshed = timeout_pool_refreshed,
                    "provider response headers timed out"
                );
                if caller_recovers {
                    client.rebuild(client.is_tls12())?;
                }
                if attempt < policy.max_attempts {
                    if !timeout_pool_refreshed {
                        client.rebuild(false)?;
                        timeout_pool_refreshed = true;
                        tracing::info!(
                            phase = "response_headers",
                            attempt,
                            reason = "silent_timeout",
                            "provider connection pool rebuilt"
                        );
                    }
                    tokio::time::sleep(retry::compute_backoff(attempt, policy)).await;
                    attempt += 1;
                    continue;
                }
                return Err(ProviderError {
                    retryable: true,
                    message: retry::headers_late_message(open_timeout),
                    code: Some(atomcode_kernel::stream::OPEN_TIMEOUT_CODE.to_string()),
                    ..Default::default()
                });
            }
        };
        match send {
            Ok(resp) => {
                tracing::info!(
                    phase = "response_headers",
                    attempt,
                    pool_refreshed = timeout_pool_refreshed,
                    status = resp.status().as_u16(),
                    "provider response headers received"
                );
                let code = resp.status().as_u16();
                if !resp.status().is_success() {
                    if retry::should_retry_open_status(code, rate_limit_retry_owner)
                        && attempt < policy.max_attempts
                    {
                        let wait = retry::open_retry_wait(resp.headers(), attempt, policy);
                        tokio::time::sleep(wait).await;
                        attempt += 1;
                        continue;
                    }
                    // Capture the real `Retry-After` BEFORE `text()` consumes `resp` — the
                    // authoritative rate-limit countdown for the self-heal (vs scraping text).
                    let retry_after_secs =
                        retry::parse_retry_after(resp.headers()).map(|d| d.as_secs());
                    let text = client
                        .headers
                        .redact(&resp.text().await.unwrap_or_default());
                    let envelope = serde_json::from_str::<serde_json::Value>(&text).ok();
                    let err_obj = envelope.as_ref().and_then(|v| v.get("error"));
                    let detail = err_obj
                        .map(parse_error_obj)
                        .unwrap_or_else(|| truncate_msg(&text));
                    let provider_code = err_obj.and_then(error_type);
                    if code == 400 && text.trim().is_empty() {
                        return Err(ProviderError::empty_bad_request(
                            super::friendly_http_error(code, &detail),
                        ));
                    }
                    return Err(ProviderError {
                        retryable: retry::is_retryable_status(code),
                        message: super::friendly_http_error(code, &detail),
                        http_status: Some(code),
                        code: provider_code,
                        retry_after_secs,
                    });
                }
                return Ok(resp);
            }
            Err(e) => {
                // Nothing was sent, so this is not counted as an attempt.
                if client
                    .reread_certificates(&e, &mut certificates_reread)
                    .await?
                {
                    continue;
                }
                if caller_recovers
                    && (retry::is_stale_connection_error(&e) || retry::chain_has_tls_corruption(&e))
                {
                    client.rebuild(client.is_tls12())?;
                }
                if retry::is_retryable_reqwest_error(&e) && attempt < policy.max_attempts {
                    let wait = retry::compute_backoff(attempt, policy);
                    tokio::time::sleep(wait).await;
                    attempt += 1;
                    continue;
                }
                return Err(open_error(e));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Request building (pure, deterministic)
// ---------------------------------------------------------------------------

/// Build the full Messages API request body. Deterministic: keys come from a
/// BTreeMap-backed `Map` (sorted on serialize), values are ordered literals.
fn build_request_body(
    model: &str,
    messages: &[Message],
    tools: &[ToolDef],
    options: &ChatOptions,
    cfg: &AnthropicConfig,
) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    // `max_tokens` is REQUIRED. Per-call override wins; else the cfg default.
    body.insert(
        "max_tokens".into(),
        json!(options.max_tokens.unwrap_or(cfg.max_tokens)),
    );
    body.insert("stream".into(), json!(true));

    // Signatures are protocol/model-bound. Filter at serialization time without
    // cloning or rewriting the durable conversation.
    let source = if cfg.deepseek_messages {
        format!("deepseek-messages:{model}")
    } else {
        "anthropic".to_owned()
    };
    let rules = if cfg.deepseek_messages {
        ClaudeRules::default()
    } else {
        ClaudeRules::of(model)
    };
    // Mandatory-thinking models reject disabled. Omit the switch and
    // retain the lowest advertised effort on these routes.
    let mandatory = options.prefer_no_thinking && rules.always_thinks;
    let disable = options.prefer_no_thinking && !mandatory;
    let thinking = cfg.thinking && !disable;
    let (system, msgs) = format_messages_with_cache_boundaries(
        messages,
        thinking && !rules.binds_thinking,
        cfg.supports_vision,
        &source,
        cfg.deepseek_messages,
        !cfg.deepseek_messages,
    );
    if let Some(s) = system {
        body.insert("system".into(), json!(s));
    }
    body.insert("messages".into(), json!(msgs));

    // Sampling params are OMITTED unless the embedder opts in for an older Claude.
    // Opus 4.7+ reject `temperature` (400), and it is incompatible with thinking.
    if cfg.send_sampling_params {
        if let Some(t) = options.temperature {
            body.insert("temperature".into(), json!(t));
        }
    }
    let forces_tool_use = !rules.refuses_forced_tools
        && matches!(
            &options.tool_choice,
            ToolChoice::Required | ToolChoice::Specific(_)
        );
    match &options.tool_choice {
        ToolChoice::Auto => {} // omit → byte-identical to "no opinion"
        // The model answers a forced call with a 400. Whoever wants the call says so
        // in the conversation as well, and that is what is left to go by.
        ToolChoice::Required | ToolChoice::Specific(_) if !forces_tool_use => {}
        ToolChoice::Required => {
            body.insert("tool_choice".into(), json!({ "type": "any" }));
        }
        ToolChoice::Specific(name) => {
            body.insert(
                "tool_choice".into(),
                json!({ "type": "tool", "name": name }),
            );
        }
        ToolChoice::None => {
            body.insert("tool_choice".into(), json!({ "type": "none" }));
        }
    }
    // Anthropic rejects extended/adaptive thinking combined with forced tool use.
    // Suppress thinking for this one request; the session config remains unchanged,
    // so the following round resumes thinking automatically.
    if cfg.deepseek_messages || disable {
        body.insert(
            "thinking".into(),
            json!({"type": if thinking { "enabled" } else { "disabled" }}),
        );
    }
    if !cfg.deepseek_messages && !mandatory && thinking && !forces_tool_use {
        body.insert("thinking".into(), json!({ "type": "adaptive" }));
    }
    if let Some(effort) = options
        .reasoning_effort
        .filter(|_| !disable && (!cfg.deepseek_messages || thinking))
    {
        body.insert(
            "output_config".into(),
            json!({ "effort": effort_str(effort) }),
        );
    }
    if !tools.is_empty() {
        let t: Vec<Value> = tools
            .iter()
            .map(|td| {
                json!({
                    "name": td.name,
                    "description": td.description,
                    "input_schema": td.parameters,
                })
            })
            .collect();
        body.insert("tools".into(), json!(t));
    }
    let mut body = Value::Object(body);
    if !cfg.deepseek_messages {
        apply_prompt_cache(&mut body);
    } else {
        body.as_object_mut().unwrap().remove("tool_choice");
        if matches!(options.tool_choice, ToolChoice::None) {
            body.as_object_mut().unwrap().remove("tools");
        }
        if thinking && options.reasoning_effort.is_none() {
            body["output_config"] = json!({"effort": "high"});
        }
    }
    body
}

/// What a Claude model refuses with a 400 that the ones before it accepted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ClaudeRules {
    /// `thinking: {type: "disabled"}` is refused: it always thinks.
    always_thinks: bool,
    /// `tool_choice` `any` / `tool` is refused.
    refuses_forced_tools: bool,
    /// A thinking block is accepted back only while everything sent before it is
    /// unchanged. The reminders at the end of a request are gone from the next one, so
    /// that never holds here, and the blocks are left out: taking all of them out is
    /// always allowed, sending one that no longer fits ends the turn.
    binds_thinking: bool,
}

impl ClaudeRules {
    fn of(model: &str) -> Self {
        let Some((family, version)) = claude_version(model) else {
            return Self::default();
        };
        let top = matches!(family, "fable" | "mythos");
        let from_5_5 = version >= (5, 5);
        let stricter = if top { version >= (5, 1) } else { from_5_5 };
        Self {
            always_thinks: top || (from_5_5 && family != "haiku"),
            refuses_forced_tools: stricter && family != "haiku",
            binds_thinking: stricter,
        }
    }
}

/// The family and version in a Claude model id, wherever a gateway put its own prefix
/// and however it wrote the version: `anthropic/claude-opus-5.6` is `("opus", (5, 6))`.
/// A date is not a version: `claude-opus-4-20250514` is 4.0. Ids from before the family
/// came first (`claude-3-7-sonnet`) have none of the rules this is asked for.
fn claude_version(model: &str) -> Option<(&'static str, (u32, u32))> {
    let name = model.to_ascii_lowercase().replace(['.', '_', '@'], "-");
    let (_, rest) = name.split_once("claude-")?;
    let mut parts = rest.split('-');
    let first = parts.next()?;
    let family = ["opus", "sonnet", "haiku", "fable", "mythos"]
        .into_iter()
        .find(|family| *family == first)?;
    let mut number = || {
        parts
            .next()
            .filter(|part| part.len() <= 2)
            .and_then(|part| part.parse::<u32>().ok())
    };
    let major = number().unwrap_or(0);
    let minor = if major == 0 { None } else { number() };
    Some((family, (major, minor.unwrap_or(0))))
}

/// Tools and system reserve two stable prefixes. Conversation markers are selected
/// from message provenance before merging, so request-only reminders stay outside.
fn apply_prompt_cache(body: &mut Value) {
    let marker = json!({"type": "ephemeral"});
    if let Some(tool) = body
        .get_mut("tools")
        .and_then(Value::as_array_mut)
        .and_then(|t| t.last_mut())
    {
        tool["cache_control"] = marker.clone();
    }
    if let Some(system) = body.get_mut("system") {
        if let Some(text) = system.as_str().filter(|s| !s.is_empty()) {
            *system = json!([{"type": "text", "text": text, "cache_control": marker}]);
        }
    }
}

fn cacheable_block(block: &Value) -> bool {
    matches!(
        block["type"].as_str(),
        Some("text" | "image" | "tool_use" | "tool_result")
    ) && !(block["type"] == "text" && block["text"].as_str().is_none_or(str::is_empty))
}

fn cache_boundary(message: &Value) -> Option<usize> {
    let content = &message["content"];
    if let Some(text) = content.as_str() {
        return (!text.is_empty()).then_some(0);
    }
    content.as_array()?.iter().rposition(cacheable_block)
}

/// Mark at most two stable conversation boundaries BEFORE adjacent users merge.
/// Converting a selected string to a block also keeps a later reminder separate
/// instead of joining it into the cached text. Never mark signed thinking.
fn mark_recent_message_boundaries(messages: &mut [(Value, Option<usize>)]) {
    for (message, boundary) in messages
        .iter_mut()
        .rev()
        .filter(|(_, b)| b.is_some())
        .take(2)
    {
        let content = &mut message["content"];
        if let Some(text) = content.as_str() {
            *content = json!([{"type":"text", "text":text}]);
        }
        content[boundary.unwrap()]["cache_control"] = json!({"type":"ephemeral"});
    }
}

/// Split kernel messages into the Anthropic top-level `system` string (joined leading
/// System messages) and the wire `messages[]` (User/Assistant/Tool mapped to content
/// blocks; consecutive Tool results folded into one `user` message).
#[cfg(test)]
fn format_messages(messages: &[Message], echo_thinking: bool) -> (Option<String>, Vec<Value>) {
    format_messages_with_vision(messages, echo_thinking, true)
}

#[cfg(test)]
fn format_messages_with_vision(
    messages: &[Message],
    echo_thinking: bool,
    supports_vision: bool,
) -> (Option<String>, Vec<Value>) {
    format_messages_for_provider(messages, echo_thinking, supports_vision, "anthropic", false)
}

#[cfg(test)]
fn format_messages_for_provider(
    messages: &[Message],
    echo_thinking: bool,
    supports_vision: bool,
    reasoning_source: &str,
    deepseek: bool,
) -> (Option<String>, Vec<Value>) {
    format_messages_with_cache_boundaries(
        messages,
        echo_thinking,
        supports_vision,
        reasoning_source,
        deepseek,
        false,
    )
}

fn format_messages_with_cache_boundaries(
    messages: &[Message],
    echo_thinking: bool,
    supports_vision: bool,
    reasoning_source: &str,
    deepseek: bool,
    cache: bool,
) -> (Option<String>, Vec<Value>) {
    // Leading System messages lift to the top-level `system` (joined). Anthropic has no
    // system message ROLE on the wire.
    let system_parts = messages
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.text.as_str());
    let (bytes, count) = system_parts
        .clone()
        .fold((0, 0usize), |(bytes, count), text| {
            (bytes + text.len(), count + 1)
        });
    let mut system_text = String::with_capacity(bytes + count.saturating_sub(1) * 2);
    for (index, text) in system_parts.enumerate() {
        // Empty messages still occupy a position in the original join.
        if index > 0 {
            system_text.push_str("\n\n");
        }
        system_text.push_str(text);
    }
    let system = if system_text.is_empty() {
        None
    } else {
        Some(system_text)
    };

    let mut ids = WireToolIds::default();
    let mut out: Vec<(Value, Option<usize>)> = Vec::with_capacity(messages.len());
    let mut i = 0;
    while i < messages.len() {
        let m = &messages[i];
        match m.role {
            Role::System => {} // lifted above
            Role::User => {
                let wire = format_user_message(m, supports_vision);
                let boundary = (!m.synthetic).then(|| cache_boundary(&wire)).flatten();
                out.push((wire, boundary));
                i += 1;
                continue;
            }
            Role::Assistant => {
                let wire = format_assistant_message(
                    m,
                    echo_thinking,
                    reasoning_source,
                    deepseek,
                    &mut ids,
                );
                i += 1;
                // An answer that was only thinking has nothing left to say once that
                // is left out, and an empty message is refused with every request the
                // conversation makes from then on.
                if says_nothing(&wire["content"], deepseek) {
                    continue;
                }
                let boundary = (!m.synthetic).then(|| cache_boundary(&wire)).flatten();
                out.push((wire, boundary));
                continue;
            }
            Role::Tool => {
                // Fold the CONSECUTIVE run of tool results into ONE user message — the
                // typical shape after an assistant fired N parallel tool calls.
                let mut blocks: Vec<Value> = Vec::new();
                let mut boundary = None;
                while i < messages.len() && messages[i].role == Role::Tool {
                    let tr = &messages[i];
                    if let Some(id) = tr.tool_call_id.as_deref().filter(|s| !s.is_empty()) {
                        if !tr.synthetic {
                            boundary = Some(blocks.len());
                        }
                        blocks.push(json!({
                            "type": "tool_result",
                            "tool_use_id": ids.result(id),
                            "content": tr.text,
                            "is_error": tr.is_error,
                        }));
                    }
                    i += 1;
                }
                if !blocks.is_empty() {
                    out.push((json!({ "role": "user", "content": blocks }), boundary));
                }
                continue;
            }
        }
        i += 1;
    }
    // Anthropic requires STRICTLY ALTERNATING user/assistant roles. Several kernel shapes
    // produce adjacent user messages on the wire: a tool-result run folds into a user
    // message that an injected `<system-reminder>` tail then follows; a post-compaction
    // history places a synthetic-summary user beside the real user; multiple tail hooks
    // stack. Merge every consecutive `role:"user"` run into one (others — OpenAI/Ollama —
    // tolerate adjacency, so they don't need this).
    if cache {
        // Keep content-block boundaries stable even after a moving marker leaves
        // an older message. Otherwise adjacent text users would later join into
        // one string, rewriting a prefix that used to contain separate blocks.
        for (message, _) in &mut out {
            let content = &mut message["content"];
            if let Some(text) = content.as_str().filter(|text| !text.is_empty()) {
                *content = json!([{"type":"text", "text":text}]);
            }
        }
        mark_recent_message_boundaries(&mut out);
    }
    let out = merge_consecutive_user(out.into_iter().map(|(wire, _)| wire).collect());
    (system, out)
}

/// Whether an answer is empty, only blanks, or only thinking: Claude refuses a message
/// that ends in a thinking block, DeepSeek takes one.
fn says_nothing(content: &Value, deepseek: bool) -> bool {
    match content {
        Value::String(text) => text.trim().is_empty(),
        Value::Array(blocks) => blocks.iter().all(|block| {
            !deepseek
                && matches!(
                    block["type"].as_str(),
                    Some("thinking" | "redacted_thinking")
                )
        }),
        _ => false,
    }
}

/// Tool-call ids as the Messages API takes them: only `[a-zA-Z0-9_-]`, and never the
/// same one twice in a conversation. Other services write `functions.bash:0`, or start
/// again at `ollama_call_0` with every answer, and a conversation that came here from
/// one of them was refused on every request. An id that already fits is sent as it is.
#[derive(Default)]
struct WireToolIds<'a> {
    /// The ids sent so far.
    used: std::collections::HashSet<String>,
    /// How often each id was asked for, which numbers its repeats.
    asked: std::collections::HashMap<String, u32>,
    /// The calls of the latest answer still without a result: the id each has in the
    /// conversation, and the one it was sent under.
    open: Vec<(&'a str, String)>,
}

impl<'a> WireToolIds<'a> {
    fn call(&mut self, id: &'a str) -> String {
        let plain = Self::plain(id);
        let asked = self.asked.entry(plain.clone()).or_default();
        let wire = loop {
            *asked += 1;
            let wire = match *asked {
                1 => plain.clone(),
                n => format!("{plain}-{n}"),
            };
            if self.used.insert(wire.clone()) {
                break wire;
            }
        };
        self.open.push((id, wire.clone()));
        wire
    }

    fn result(&mut self, id: &str) -> String {
        match self.open.iter().position(|(own, _)| *own == id) {
            Some(at) => self.open.remove(at).1,
            None => Self::plain(id),
        }
    }

    fn plain(id: &str) -> String {
        id.chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => c,
                _ => '_',
            })
            .collect()
    }
}

/// Merge consecutive `role:"user"` wire entries into ONE. Text-only neighbors join into a
/// STRING (prefix-cache parity with the no-block path); any block/array content promotes the
/// merged entry to a single blocks array.
fn merge_consecutive_user(messages: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for m in messages {
        let is_user = m.get("role").and_then(Value::as_str) == Some("user");
        let prev_user = out
            .last()
            .and_then(|p| p.get("role").and_then(Value::as_str))
            == Some("user");
        if is_user && prev_user {
            let last = out.last_mut().unwrap();
            let merged = merge_user_content(
                last.get("content").cloned().unwrap_or(Value::Null),
                m.get("content").cloned().unwrap_or(Value::Null),
            );
            last["content"] = merged;
        } else {
            out.push(m);
        }
    }
    out
}

/// Combine two user `content` values. Both strings → joined string (blank-line separated,
/// keeping the cache-friendly string form). Otherwise → ONE array of blocks (a non-empty
/// string becomes a `{type:"text"}` block; existing arrays are concatenated).
fn merge_user_content(a: Value, b: Value) -> Value {
    if let (Some(sa), Some(sb)) = (a.as_str(), b.as_str()) {
        let joined = if sa.is_empty() || sb.is_empty() {
            format!("{sa}{sb}")
        } else {
            format!("{sa}\n\n{sb}")
        };
        return Value::String(joined);
    }
    let mut blocks = content_to_blocks(a);
    blocks.extend(content_to_blocks(b));
    Value::Array(blocks)
}

fn content_to_blocks(content: Value) -> Vec<Value> {
    match content {
        Value::Array(arr) => arr,
        Value::String(s) if !s.is_empty() => vec![json!({ "type": "text", "text": s })],
        _ => vec![],
    }
}

/// A `user` message. Text-only → `content` is a STRING (prefix-cache parity with the
/// no-block path); with images → an array of text + base64 `image` blocks.
fn format_user_message(m: &Message, supports_vision: bool) -> Value {
    if !supports_vision || m.images.is_empty() {
        return json!({ "role": "user", "content": m.text });
    }
    let mut parts: Vec<Value> = Vec::with_capacity(m.images.len() + 1);
    if !m.text.is_empty() {
        parts.push(json!({ "type": "text", "text": m.text }));
    }
    for img in &m.images {
        if img.data.is_empty() {
            continue;
        }
        let media_type = if img.media_type.is_empty() {
            "application/octet-stream"
        } else {
            img.media_type.as_str()
        };
        parts.push(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": media_type, "data": img.data },
        }));
    }
    if parts.is_empty() {
        json!({ "role": "user", "content": m.text })
    } else {
        json!({ "role": "user", "content": parts })
    }
}

/// An `assistant` message. Plain text (no tool calls, no echoed thinking) → `content`
/// STRING. Otherwise an ARRAY in Anthropic's required order: signed thinking blocks
/// (only when `echo_thinking`), then the text block, then `tool_use` blocks.
fn format_assistant_message<'a>(
    m: &'a Message,
    echo_thinking: bool,
    reasoning_source: &str,
    deepseek: bool,
    ids: &mut WireToolIds<'a>,
) -> Value {
    // A result belongs to the answer right before it.
    ids.open.clear();
    // Echo a signed thinking block back ONLY if THIS provider produced it. An opaque
    // token is PROVIDER-BOUND — replaying another vendor's `signature`/`data` to
    // Anthropic fails hard (400) — so we filter on `provider`, honoring the
    // [`ReasoningBlock`](atomcode_kernel::message::ReasoningBlock) INVARIANT. A `None`
    // provider is treated as foreign (never echoed).
    let redacted = |b: &atomcode_kernel::message::ReasoningBlock| {
        !deepseek && b.provider.as_deref() == Some(REDACTED_SOURCE)
    };
    let echoable = |b: &atomcode_kernel::message::ReasoningBlock| {
        echo_thinking
            && (redacted(b) || b.provider.as_deref() == Some(reasoning_source))
            // Neither text nor signature: nothing to hand back.
            && (deepseek || !b.text.is_empty() || b.opaque.as_deref().is_some_and(|o| !o.is_empty()))
    };
    let has_echo = m.reasoning_blocks.iter().any(|b| echoable(b));
    if m.tool_calls.is_empty() && !has_echo {
        // Pure-text assistant turn — keep it a STRING.
        return json!({ "role": "assistant", "content": m.text });
    }
    let mut parts: Vec<Value> = Vec::new();
    for b in m.reasoning_blocks.iter().filter(|b| echoable(b)) {
        let opaque = b.opaque.as_deref().unwrap_or_default();
        // A REDACTED block carries `data`, not a `signature`. A thinking block carries
        // its `signature` and the text that came with it, which is empty wherever the
        // model keeps its thinking to itself (`display: "omitted"`, the default since
        // Opus 4.7): the signature is the thinking then, and goes back all the same.
        if deepseek {
            // DeepSeek has thinking blocks with optional signatures; an empty
            // thinking text is not Anthropic's redacted_thinking/data variant.
            let mut block = json!({"type": "thinking", "thinking": b.text});
            if !opaque.is_empty() {
                block["signature"] = json!(opaque);
            }
            parts.push(block);
        } else if redacted(b) {
            parts.push(json!({ "type": "redacted_thinking", "data": opaque }));
        } else {
            parts.push(json!({ "type": "thinking", "thinking": b.text, "signature": opaque }));
        }
    }
    // A text block of nothing but blanks is refused.
    if !m.text.trim().is_empty() {
        parts.push(json!({ "type": "text", "text": m.text }));
    }
    for tc in &m.tool_calls {
        // `tool_use.input` is a JSON OBJECT. The kernel stores raw-string args; parse
        // them (deterministic re-serialize via serde_json Map), falling back to `{}`.
        let input: Value = serde_json::from_str(tc.arguments.trim())
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        parts.push(
            json!({ "type": "tool_use", "id": ids.call(&tc.id), "name": tc.name, "input": input }),
        );
    }
    json!({ "role": "assistant", "content": parts })
}

fn effort_str(e: ReasoningEffort) -> &'static str {
    match e {
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::XHigh => "xhigh",
        ReasoningEffort::Max => "max",
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

fn open_error(e: reqwest::Error) -> ProviderError {
    ProviderError {
        retryable: retry::is_retryable_reqwest_error(&e),
        // Shared builder surfaces the full chain + an unreachable-proxy hint.
        message: retry::open_failed_message(&e),
        ..Default::default()
    }
}

fn truncate_msg(s: &str) -> String {
    const CAP: usize = 2048;
    if s.len() <= CAP {
        return s.to_string();
    }
    let mut end = CAP;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Format an Anthropic error OBJECT (`{"type","message"}`) as a readable
/// "[type] message" one-liner.
fn parse_error_obj(err: &serde_json::Value) -> String {
    let msg = err
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .trim();
    let typ = err
        .get("type")
        .and_then(|t| t.as_str())
        .filter(|s| !s.is_empty());
    let tag = typ.map(|t| format!("[{t}] ")).unwrap_or_default();
    truncate_msg(&format!("{tag}{msg}"))
}

/// The Anthropic error `type` (e.g. `"overloaded_error"`) for `ProviderError.code`.
fn error_type(err: &serde_json::Value) -> Option<String> {
    err.get("type")
        .and_then(|t| t.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// The status the API answers with when the same error comes before the stream opens.
/// Inside one there is only the name, and without its status an overload ended the
/// turn that a moment earlier would have been retried.
fn error_type_status(error_type: &str) -> Option<u16> {
    Some(match error_type {
        "rate_limit_error" => 429,
        "api_error" => 500,
        "timeout_error" => 504,
        "overloaded_error" => 529,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// SSE decoding (unit-testable, no network)
// ---------------------------------------------------------------------------

/// Upper bound on a streamed content-block `index`. `block_mut` pads `blocks` up to the
/// index, so an out-of-range one from a buggy/malicious server (e.g. `index: 999_999_999`)
/// would allocate a gigantic vector → OOM. Real responses index blocks densely from 0 and
/// never approach this; a larger index is malformed and its event is dropped. Same guard
/// (and same rationale) as `openai_compat`'s `MAX_TOOL_CALLS`.
const MAX_BLOCKS: usize = 256;

/// Upper bound on one SSE line, and on the unterminated tail kept between
/// chunks. Same defensive limit as `openai_compat::MAX_SSE_LINE_BYTES`: an
/// endpoint that never sends `\n` must not grow [`AnthropicSseDecoder::buf`]
/// until the process is OOM-killed.
const MAX_SSE_LINE_BYTES: usize = 16 * 1024 * 1024;

/// The `provider` a redacted thinking block is kept under. Its opaque part goes back as
/// `data`; a thinking block's goes back as `signature`, and with its text left out by
/// the service the two could not be told apart.
const REDACTED_SOURCE: &str = "anthropic:redacted";

/// In-flight state for one content block (by index).
#[derive(Default)]
struct BlockState {
    kind: String,
    // tool_use:
    id: String,
    name: String,
    input_json: String,
    // DeepSeek may supply a complete initial input; streamed JSON supersedes it.
    initial_input: String,
    // thinking / redacted_thinking:
    signature: String,
    redacted_data: String,
}

/// Stateful Anthropic SSE decoder. Feed raw byte chunks; get whole kernel
/// `StreamEvent`s. Splitting the event→event mapping out here (vs inline in the network
/// loop) makes it deterministic and testable from recorded bytes.
struct AnthropicSseDecoder {
    reasoning_provider: String,
    buf: Vec<u8>,
    blocks: Vec<BlockState>,
    input_tokens: u32,
    cache_read: u32,
    cache_creation: u32,
    output_tokens: u32,
    truncated: bool,
    /// The model declined to answer, and what the service said about it.
    refusal: Option<String>,
    done: bool,
    /// True once a `message_delta` carried a `stop_reason` — the model's own
    /// "message complete" signal, which arrives before the terminal
    /// `message_stop`. After this a trailing transport EOF is benign.
    seen_stop: bool,
    response_id_seen: bool,
    /// Largest one line (or its unterminated tail) may grow before the decoder
    /// refuses the stream. See [`MAX_SSE_LINE_BYTES`].
    max_line_bytes: usize,
    /// Largest argument body all tool blocks may accumulate together. See
    /// [`MAX_RESPONSE_TOOL_ARG_BYTES`].
    max_tool_arg_bytes: usize,
    /// Argument bytes taken in so far, across every tool block of the response.
    tool_arg_bytes: usize,
}

impl AnthropicSseDecoder {
    fn new() -> Self {
        Self {
            reasoning_provider: "anthropic".into(),
            buf: Vec::new(),
            blocks: Vec::new(),
            input_tokens: 0,
            cache_read: 0,
            cache_creation: 0,
            output_tokens: 0,
            truncated: false,
            refusal: None,
            done: false,
            seen_stop: false,
            response_id_seen: false,
            max_line_bytes: MAX_SSE_LINE_BYTES,
            max_tool_arg_bytes: MAX_RESPONSE_TOOL_ARG_BYTES,
            tool_arg_bytes: 0,
        }
    }

    /// Feed a chunk of raw bytes; return any complete `StreamEvent`s produced. Safe
    /// across arbitrary chunk boundaries (UTF-8 is only decoded on whole lines).
    ///
    /// Framing is linear in received bytes, including lines fragmented across
    /// chunks: only new bytes are scanned, and a complete line already in the
    /// chunk is borrowed instead of copied into `buf`.
    fn feed(&mut self, chunk: &[u8]) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if self.done {
            return out;
        }
        let mut start = 0;
        while let Some(offset) = chunk[start..].iter().position(|&b| b == b'\n') {
            let end = start + offset;
            let part = &chunk[start..end];
            // Check before appending, so an oversized chunk is never copied
            // into the line buffer just to be rejected afterwards.
            if part.len() > self.max_line_bytes.saturating_sub(self.buf.len()) {
                out.extend(self.line_too_large());
                return out;
            }
            if self.buf.is_empty() {
                let text = String::from_utf8_lossy(part);
                self.process_line(text.trim_end_matches('\r'), &mut out);
            } else {
                self.buf.extend_from_slice(part);
                let mut line = std::mem::take(&mut self.buf);
                let text = String::from_utf8_lossy(&line);
                self.process_line(text.trim_end_matches('\r'), &mut out);
                line.clear();
                if !self.done {
                    // Reuse storage for the next fragmented line.
                    self.buf = line;
                }
            }
            if self.done {
                self.buf = Vec::new();
                return out;
            }
            start = end + 1;
        }
        let rest = &chunk[start..];
        if rest.len() > self.max_line_bytes.saturating_sub(self.buf.len()) {
            out.extend(self.line_too_large());
            return out;
        }
        self.buf.extend_from_slice(rest);
        out
    }

    /// Refuse a line the provider never terminated (or sent longer than the
    /// cap) instead of growing `buf` without bound. The stream is terminal:
    /// there is no safe point to resume a line whose start was dropped.
    fn line_too_large(&mut self) -> Vec<StreamEvent> {
        if self.done {
            return Vec::new();
        }
        self.done = true;
        self.buf = Vec::new();
        // Never silently dropped: a refused line is traced so a provider that
        // batched its SSE stays distinguishable from a transport truncation.
        tracing::warn!(
            error_origin = "sse_line_too_large",
            "provider stream diagnostic"
        );
        let mut out = Vec::new();
        // A failed response still consumed the usage the provider reported.
        if self.has_usage() {
            out.push(StreamEvent::Usage(self.usage()));
        }
        out.push(StreamEvent::Error(ProviderError {
            retryable: false,
            message: format!(
                "provider stream line exceeded the {}-byte limit; the response was \
                 refused instead of buffering it without bound",
                self.max_line_bytes
            ),
            http_status: None,
            code: Some("sse_line_too_large".into()),
            retry_after_secs: None,
        }));
        out
    }

    /// Count `bytes` more argument body against the response cap. Over the cap
    /// the stream is refused and `false` returned; the caller must not retain them.
    fn admit_tool_arg_bytes(&mut self, bytes: usize, out: &mut Vec<StreamEvent>) -> bool {
        let total = self.tool_arg_bytes.saturating_add(bytes);
        if total > self.max_tool_arg_bytes {
            self.tool_arguments_too_large(out);
            return false;
        }
        self.tool_arg_bytes = total;
        true
    }

    /// Refuse a response whose argument bodies exceed the cap. The stream is
    /// terminal: the partial JSON is dropped, so no truncated call can execute.
    fn tool_arguments_too_large(&mut self, out: &mut Vec<StreamEvent>) {
        if self.done {
            return;
        }
        self.done = true;
        self.buf = Vec::new();
        self.blocks.clear();
        tracing::warn!(
            error_origin = "tool_call_arguments_too_large",
            "provider stream diagnostic"
        );
        if self.has_usage() {
            out.push(StreamEvent::Usage(self.usage()));
        }
        out.push(StreamEvent::Error(ProviderError {
            retryable: false,
            message: tool_args_too_large_message(),
            http_status: None,
            code: Some("tool_call_arguments_too_large".into()),
            retry_after_secs: None,
        }));
    }

    /// Test-only override for the line cap, so the boundary can be exercised
    /// without allocating a production-sized (16 MiB) line.
    #[cfg(test)]
    fn with_line_cap(mut self, cap: usize) -> Self {
        self.max_line_bytes = cap;
        self
    }

    /// Test-only override for the response argument cap. See
    /// [`MAX_RESPONSE_TOOL_ARG_BYTES`].
    #[cfg(test)]
    fn with_arg_cap(mut self, cap: usize) -> Self {
        self.max_tool_arg_bytes = cap;
        self
    }

    /// True once a `stop_reason` has arrived (see `seen_stop`). After this a
    /// trailing transport EOF before `message_stop` is benign, not a truncation.
    fn seen_stop(&self) -> bool {
        self.seen_stop
    }

    /// Stream ended WITHOUT a `message_stop`. After a `stop_reason` the reply is whole;
    /// a stream that opened nothing is an empty reply, which has its own recovery.
    /// Anything else was cut: a half-said answer, or a tool call without its end.
    fn finish(&mut self) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if self.done {
            return out;
        }
        // `feed` keeps the tail at or below `max_line_bytes`, and a tail above
        // it was refused there, so there is nothing left to reject here.
        if self.has_usage() {
            out.push(StreamEvent::Usage(self.usage()));
        }
        self.done = true;
        out.push(if self.seen_stop || self.blocks.is_empty() {
            StreamEvent::Done {
                truncated: self.truncated,
            }
        } else {
            StreamEvent::Error(retry::ended_unfinished("message_stop"))
        });
        out
    }

    fn cached_total(&self) -> u32 {
        self.cache_read
    }

    /// True when the provider reported any usage worth delivering. `usage()`
    /// folds `cache_creation` into `prompt`, so a check that looks only at
    /// `input_tokens`, `output_tokens`, and `cache_read` drops a response whose
    /// whole prompt was a cache write. Both the refused-line and EOF paths use
    /// this, so they keep the same rule.
    fn has_usage(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cached_total() > 0
            || self.cache_creation > 0
    }

    fn usage(&self) -> TokenUsage {
        TokenUsage {
            prompt: self.input_tokens + self.cache_read + self.cache_creation,
            completion: self.output_tokens,
            cached: self.cache_read,
        }
    }

    /// Grow `blocks` so slot `index` exists, then return it. Returns `None` (allocating
    /// nothing) for a pathological `index` so a buggy/hostile server can't OOM us — see
    /// [`MAX_BLOCKS`]. Never silently dropped: a refused index is traced so a broken
    /// upstream is diagnosable rather than an invisible lost block.
    fn block_mut(&mut self, index: usize) -> Option<&mut BlockState> {
        if index >= MAX_BLOCKS {
            tracing::warn!(
                "anthropic: refusing content block at pathological index {index} (>= {MAX_BLOCKS})"
            );
            return None;
        }
        while self.blocks.len() <= index {
            self.blocks.push(BlockState::default());
        }
        Some(&mut self.blocks[index])
    }

    fn process_line(&mut self, line: &str, out: &mut Vec<StreamEvent>) {
        // Only `data:` lines carry JSON (which itself names its `type`); ignore
        // `event:` / comment / blank lines.
        let Some(data) = line.strip_prefix("data:") else {
            return;
        };
        let data = data.trim();
        if data.is_empty() {
            return;
        }
        let v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return, // ignore keepalive / unparseable
        };
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "message_start" => {
                let msg = v.get("message");
                if !self.response_id_seen {
                    if let Some(id) = msg
                        .and_then(|m| m.get("id"))
                        .and_then(|i| i.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        self.response_id_seen = true;
                        out.push(StreamEvent::ResponseId(id.to_string()));
                    }
                }
                if let Some(u) = msg.and_then(|m| m.get("usage")) {
                    self.input_tokens = u32_at(u, "input_tokens");
                    self.cache_read = u32_at(u, "cache_read_input_tokens");
                    self.cache_creation = u32_at(u, "cache_creation_input_tokens");
                }
            }
            "content_block_start" => {
                let index = usize_at(&v, "index");
                let cb = v.get("content_block");
                let kind = cb
                    .and_then(|c| c.get("type"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                let id = cb
                    .and_then(|c| c.get("id"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = cb
                    .and_then(|c| c.get("name"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let data = cb
                    .and_then(|c| c.get("data"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let deepseek = self.reasoning_provider.starts_with("deepseek-messages:");
                if deepseek {
                    let initial = cb
                        .and_then(|c| {
                            c.get(if kind == "thinking" {
                                "thinking"
                            } else {
                                "text"
                            })
                        })
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !initial.is_empty() {
                        match kind.as_str() {
                            "thinking" => out.push(StreamEvent::Reasoning(initial.to_owned())),
                            "text" => out.push(StreamEvent::TextDelta(initial.to_owned())),
                            _ => {}
                        }
                    }
                }
                // A complete initial input is an argument body too; count it
                // against the cap before it is retained.
                let initial_input = cb
                    .and_then(|c| c.get("input"))
                    .filter(|input| {
                        deepseek && input.as_object().is_some_and(|obj| !obj.is_empty())
                    })
                    .map(Value::to_string);
                if let Some(input) = &initial_input {
                    if !self.admit_tool_arg_bytes(input.len(), out) {
                        return;
                    }
                }
                if let Some(b) = self.block_mut(index) {
                    if deepseek {
                        b.signature = cb
                            .and_then(|c| c.get("signature"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        if let Some(input) = initial_input {
                            b.initial_input = input;
                        }
                    }
                    b.kind = kind;
                    b.id = id;
                    b.name = name;
                    b.redacted_data = data;
                }
            }
            "content_block_delta" => {
                let index = usize_at(&v, "index");
                let delta = v.get("delta");
                let dtype = delta
                    .and_then(|d| d.get("type"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("");
                match dtype {
                    "text_delta" => {
                        if let Some(t) = delta.and_then(|d| d.get("text")).and_then(|s| s.as_str())
                        {
                            if !t.is_empty() {
                                out.push(StreamEvent::TextDelta(t.to_string()));
                            }
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta
                            .and_then(|d| d.get("thinking"))
                            .and_then(|s| s.as_str())
                        {
                            if !t.is_empty() {
                                out.push(StreamEvent::Reasoning(t.to_string()));
                            }
                        }
                    }
                    "signature_delta" => {
                        if let Some(s) = delta
                            .and_then(|d| d.get("signature"))
                            .and_then(|s| s.as_str())
                        {
                            if let Some(b) = self.block_mut(index) {
                                b.signature.push_str(s);
                            }
                        }
                    }
                    "input_json_delta" => {
                        let frag = delta
                            .and_then(|d| d.get("partial_json"))
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string();
                        // Refuse an oversized body before copying the fragment.
                        // The cap is shared by every block of the response.
                        if !self.admit_tool_arg_bytes(frag.len(), out) {
                            return;
                        }
                        if let Some(b) = self.block_mut(index) {
                            b.input_json.push_str(&frag);
                            // Live display fragment; the WHOLE call is emitted at stop.
                            out.push(StreamEvent::ToolCallDelta {
                                index: index as u32,
                                id: None,
                                name: None,
                                arguments: frag,
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = usize_at(&v, "index");
                if index >= self.blocks.len() {
                    return;
                }
                // take() the block so its buffers can move into the emitted events.
                let b = std::mem::take(&mut self.blocks[index]);
                match b.kind.as_str() {
                    "tool_use" => {
                        let args = if b.input_json.trim().is_empty() {
                            if b.initial_input.is_empty() {
                                "{}".to_string()
                            } else {
                                b.initial_input
                            }
                        } else {
                            b.input_json
                        };
                        out.push(StreamEvent::ToolCall(ToolCall {
                            id: b.id,
                            name: b.name,
                            arguments: args,
                        }));
                    }
                    "thinking" => {
                        out.push(StreamEvent::ReasoningSignature {
                            opaque: b.signature,
                            provider: self.reasoning_provider.clone(),
                        });
                    }
                    "redacted_thinking" => {
                        out.push(StreamEvent::ReasoningSignature {
                            opaque: b.redacted_data,
                            provider: if self.reasoning_provider == "anthropic" {
                                REDACTED_SOURCE.into()
                            } else {
                                self.reasoning_provider.clone()
                            },
                        });
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(sr) = v
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(|s| s.as_str())
                {
                    // Any stop_reason marks the message logically complete (Anthropic
                    // sends it once, on the final delta — no empty-string quirk).
                    self.seen_stop = true;
                    match sr {
                        // Out of output tokens, or out of room for them.
                        "max_tokens" | "model_context_window_exceeded" => self.truncated = true,
                        "refusal" => {
                            let said = |key: &str| {
                                v.pointer("/delta/stop_details")
                                    .and_then(|details| details.get(key))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                            };
                            let category = match said("category") {
                                "" => String::new(),
                                category => format!("/{category}"),
                            };
                            self.refusal =
                                Some(format!("[refusal{category}] {}", said("explanation")));
                        }
                        _ => {}
                    }
                }
                if let Some(u) = v.get("usage") {
                    // Delta usage is cumulative. Missing fields preserve start
                    // values; explicit zero is authoritative too.
                    for (key, target) in [
                        ("input_tokens", &mut self.input_tokens),
                        ("output_tokens", &mut self.output_tokens),
                        ("cache_read_input_tokens", &mut self.cache_read),
                        ("cache_creation_input_tokens", &mut self.cache_creation),
                    ] {
                        if let Some(value) = u.get(key).and_then(Value::as_u64) {
                            *target = value.min(u32::MAX as u64) as u32;
                        }
                    }
                }
                // Declined, not finished: ended as an answer it was an empty reply, or
                // half of one, with nothing saying why.
                if let Some(detail) = self.refusal.take() {
                    self.done = true;
                    if self.has_usage() {
                        out.push(StreamEvent::Usage(self.usage()));
                    }
                    out.push(StreamEvent::Error(ProviderError {
                        retryable: false,
                        message: super::blocked_text(None, &detail),
                        http_status: None,
                        code: Some("refusal".into()),
                        retry_after_secs: None,
                    }));
                }
            }
            "message_stop" => {
                out.push(StreamEvent::Usage(self.usage()));
                out.push(StreamEvent::Done {
                    truncated: self.truncated,
                });
                self.done = true;
            }
            "error" => {
                let err = v.get("error");
                let detail = err
                    .map(parse_error_obj)
                    .unwrap_or_else(|| "unknown error".to_string());
                let code = err.and_then(error_type);
                let http_status = code.as_deref().and_then(error_type_status);
                out.push(StreamEvent::Error(ProviderError {
                    retryable: http_status.is_some_and(retry::is_retryable_status),
                    message: format!("provider error: {detail}"),
                    http_status,
                    code,
                    retry_after_secs: None, // mid-stream error: no response headers
                }));
                self.done = true;
            }
            _ => {} // "ping" and anything else
        }
    }
}

fn u32_at(v: &Value, key: &str) -> u32 {
    v.get(key).and_then(|n| n.as_u64()).unwrap_or(0) as u32
}

fn usize_at(v: &Value, key: &str) -> usize {
    v.get(key).and_then(|n| n.as_u64()).unwrap_or(0) as usize
}

// ---------------------------------------------------------------------------
// Tests (deterministic, no network)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::message::{ImageContent, ReasoningBlock};

    #[test]
    fn mandatory_thinking_uses_the_advertised_fallback() {
        let mut c = cfg();
        c.thinking = true;
        let opts = ChatOptions {
            prefer_no_thinking: true,
            reasoning_effort: Some(ReasoningEffort::Low),
            ..Default::default()
        };
        for model in [
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-opus-5-6",
            "anthropic/claude-sonnet-5.6",
            "claude-fable-5",
            "claude-mythos-preview",
        ] {
            let b = build_request_body(model, &[], &[], &opts, &c);
            assert!(b.get("thinking").is_none(), "{model}");
            assert_eq!(b["output_config"]["effort"], "low", "{model}");
        }
        for model in ["claude-opus-5", "claude-sonnet-5", "claude-haiku-5-5"] {
            let b = build_request_body(model, &[], &[], &opts, &c);
            assert_eq!(b["thinking"]["type"], "disabled", "{model}");
        }
    }

    #[test]
    fn a_claude_models_version_is_read_however_it_is_written() {
        for (model, expected) in [
            ("claude-opus-5-6", Some(("opus", (5, 6)))),
            ("anthropic/claude-opus-5.6", Some(("opus", (5, 6)))),
            ("us.anthropic.claude-opus-4-6-v1:0", Some(("opus", (4, 6)))),
            ("claude-opus-4-20250514", Some(("opus", (4, 0)))),
            ("claude-opus-4-5@20251101", Some(("opus", (4, 5)))),
            ("claude-fable-5", Some(("fable", (5, 0)))),
            ("claude-mythos-preview", Some(("mythos", (0, 0)))),
            ("claude-3-7-sonnet-20250219", None),
            ("glm-5.1", None),
        ] {
            assert_eq!(claude_version(model), expected, "{model}");
        }
    }

    /// These models answer a forced tool call with a 400, which ended the turn.
    #[test]
    fn a_forced_tool_is_only_asked_of_models_that_take_it() {
        let mut c = cfg();
        c.thinking = true;
        for choice in [
            ToolChoice::Required,
            ToolChoice::Specific("todowrite".into()),
        ] {
            let opts = ChatOptions {
                tool_choice: choice,
                ..Default::default()
            };
            for model in ["claude-opus-5-6", "claude-sonnet-5-5", "claude-fable-5-1"] {
                let b = build_request_body(model, &[], &[], &opts, &c);
                assert!(b.get("tool_choice").is_none(), "{model}");
                assert_eq!(b["thinking"]["type"], "adaptive", "{model}");
            }
            for model in ["claude-opus-5", "claude-fable-5", "claude-haiku-5-5"] {
                let b = build_request_body(model, &[], &[], &opts, &c);
                assert!(b.get("tool_choice").is_some(), "{model}");
            }
        }
    }

    /// Since 5.1 / 5.5 a thinking block is only taken back while everything before it is
    /// unchanged, and the reminders at a request's end never are.
    #[test]
    fn thinking_goes_back_only_to_models_that_do_not_bind_it_to_the_history() {
        let mut c = cfg();
        c.thinking = true;
        let mut answer = Message::assistant("answer", vec![]);
        answer.reasoning_blocks = vec![ReasoningBlock {
            text: String::new(),
            opaque: Some("sig".into()),
            provider: Some("anthropic".into()),
        }];
        let messages = [Message::user("go"), answer, Message::user("on")];
        let sent = |model: &str| {
            let b = build_request_body(model, &messages, &[], &ChatOptions::default(), &c);
            assert_eq!(b["thinking"]["type"], "adaptive", "{model}");
            b["messages"][1]["content"].clone()
        };
        for model in ["claude-opus-4-8", "claude-opus-5", "claude-fable-5"] {
            assert_eq!(
                sent(model)[0],
                // The text is left out by the service; the signature is what counts.
                json!({"type":"thinking","thinking":"","signature":"sig"}),
                "{model}"
            );
        }
        for model in ["claude-opus-5-6", "claude-haiku-5-5", "claude-fable-5-2"] {
            assert!(!sent(model).to_string().contains("thinking"), "{model}");
        }
    }

    /// An answer with nothing left to send made every later request a 400.
    #[test]
    fn an_answer_that_says_nothing_is_left_out() {
        let mut only_thinking = Message::assistant("", vec![]);
        only_thinking.reasoning_blocks = vec![ReasoningBlock {
            text: "hm".into(),
            opaque: Some("sig".into()),
            provider: Some("anthropic".into()),
        }];
        for (silent, thinking) in [
            (Message::assistant("", vec![]), false),
            (Message::assistant("\n\n", vec![]), false),
            (only_thinking.clone(), false),
            (only_thinking, true),
        ] {
            let (_, out) = format_messages(
                &[Message::user("one"), silent, Message::user("two")],
                thinking,
            );
            assert_eq!(out, [json!({"role":"user","content":"one\n\ntwo"})]);
        }
    }

    /// A conversation that began with another provider: its ids may hold characters
    /// Claude refuses, and start again with every answer.
    #[test]
    fn tool_ids_from_elsewhere_are_made_valid_and_unique() {
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let messages = [
            Message::user("go"),
            Message::assistant("", vec![call("functions.bash:0"), call("ollama_call_0")]),
            Message::tool_result("ollama_call_0", "b", false),
            Message::tool_result("functions.bash:0", "a", false),
            Message::assistant("", vec![call("ollama_call_0")]),
            Message::tool_result("ollama_call_0", "c", false),
            Message::assistant("", vec![call("ollama_call_0"), call("toolu_01")]),
            Message::tool_result("ollama_call_0", "d", false),
            Message::tool_result("toolu_01", "e", false),
        ];
        let (_, out) = format_messages(&messages, false);
        let ids = |message: &Value, key: &str| -> Vec<String> {
            message["content"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b[key].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(ids(&out[1], "id"), ["functions_bash_0", "ollama_call_0"]);
        assert_eq!(
            ids(&out[2], "tool_use_id"),
            ["ollama_call_0", "functions_bash_0"]
        );
        assert_eq!(ids(&out[3], "id"), ["ollama_call_0-2"]);
        assert_eq!(ids(&out[4], "tool_use_id"), ["ollama_call_0-2"]);
        assert_eq!(ids(&out[5], "id"), ["ollama_call_0-3", "toolu_01"]);
        assert_eq!(ids(&out[6], "tool_use_id"), ["ollama_call_0-3", "toolu_01"]);
        // What was sent before is sent the same again, or the cache is lost.
        let (_, shorter) = format_messages(&messages[..4], false);
        assert_eq!(out[..3], shorter[..]);
    }

    /// A refusal arrives as an ordinary end of the message. Taken as one it was an
    /// empty reply, asked again and again.
    #[test]
    fn a_refusal_is_said_and_not_retried() {
        let mut d = AnthropicSseDecoder::new();
        let ev = d.feed(
            line(
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{
                    "type":"refusal","category":"cyber","explanation":"not this one"}},
                    "usage":{"output_tokens":7}}),
            )
            .as_bytes(),
        );
        assert!(matches!(&ev[0], StreamEvent::Usage(u) if u.completion == 7));
        let StreamEvent::Error(error) = &ev[1] else {
            panic!("{ev:?}");
        };
        assert!(!error.retryable);
        assert_eq!(error.code.as_deref(), Some("refusal"));
        assert!(
            error.message.ends_with("[refusal/cyber] not this one"),
            "{}",
            error.message
        );
        assert!(d.finish().is_empty());
    }

    #[test]
    fn running_out_of_context_window_is_a_cut_off_answer() {
        let mut d = AnthropicSseDecoder::new();
        let mut ev = d.feed(
            line(
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"}}),
            )
            .as_bytes(),
        );
        ev.extend(d.feed(line("message_stop", json!({"type":"message_stop"})).as_bytes()));
        assert!(matches!(
            ev.last(),
            Some(StreamEvent::Done { truncated: true })
        ));
    }

    /// A summary replays the conversation to read it from the cache, and the cache
    /// is found by everything compared here: another thinking setting or effort
    /// would bill the whole history as new.
    #[tokio::test]
    async fn a_replayed_summary_request_matches_the_conversations_cached_one() {
        use atomcode_kernel::message::ParentPromptContext;

        struct Bodies(AnthropicConfig, std::sync::Mutex<Vec<Value>>);
        #[async_trait]
        impl LlmProvider for Bodies {
            fn model_name(&self) -> &str {
                &self.0.model
            }
            async fn chat_stream(
                &self,
                messages: &[Message],
                tools: &[ToolDef],
                options: &ChatOptions,
            ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
                let body = build_request_body(&self.0.model, messages, tools, options, &self.0);
                self.1.lock().unwrap().push(body);
                Ok(Box::pin(futures::stream::iter([
                    StreamEvent::TextDelta("the summary".into()),
                    StreamEvent::Done { truncated: false },
                ])))
            }
        }
        fn unmarked(mut value: Value) -> Value {
            match &mut value {
                Value::Object(fields) => {
                    fields.remove("cache_control");
                    fields.values_mut().for_each(|v| *v = unmarked(v.take()));
                }
                Value::Array(items) => items.iter_mut().for_each(|v| *v = unmarked(v.take())),
                _ => {}
            }
            value
        }

        let mut thought = Message::assistant("first answer", vec![]);
        thought.reasoning_blocks = vec![ReasoningBlock {
            text: "why".into(),
            opaque: Some("sig".into()),
            provider: Some("anthropic".into()),
        }];
        let history = [
            Message::system("persona"),
            Message::user("first"),
            thought,
            Message::user("second"),
            Message::assistant("second answer", vec![]),
        ];
        let tools = [ToolDef {
            name: "bash".into(),
            description: "run a command".into(),
            parameters: json!({"type": "object"}),
        }];
        for model in ["claude-opus-4-8", "claude-opus-5", "claude-opus-5-6"] {
            for effort in [Some(ReasoningEffort::High), None] {
                let mut config = cfg();
                config.model = model.into();
                config.thinking = true;
                let options = ChatOptions {
                    reasoning_effort: effort,
                    ..Default::default()
                };
                let sent = build_request_body(model, &history, &tools, &options, &config);

                let provider = Bodies(config, Default::default());
                let parent = ParentPromptContext {
                    tools: tools.to_vec().into(),
                    reasoning_effort: effort,
                    replay: None,
                };
                crate::compaction::summarize_span(
                    &provider,
                    &history[1..],
                    Some(&history),
                    None,
                    Some(&parent),
                )
                .await
                .unwrap();
                let bodies = provider.1.into_inner().unwrap();
                let [replayed] = bodies.as_slice() else {
                    panic!("{model}: one request, got {}", bodies.len());
                };

                assert_eq!(sent["thinking"]["type"], "adaptive", "{model}");
                for field in [
                    "model",
                    "thinking",
                    "output_config",
                    "tool_choice",
                    "tools",
                    "system",
                ] {
                    assert_eq!(sent.get(field), replayed.get(field), "{model} {field}");
                }
                let before = unmarked(sent["messages"].clone());
                let after = unmarked(replayed["messages"].clone());
                assert!(
                    after
                        .as_array()
                        .unwrap()
                        .starts_with(before.as_array().unwrap()),
                    "{model}: {after}\n{before}"
                );
            }
        }
    }

    #[test]
    fn no_thinking_suppresses_adaptive_and_deepseek_default_effort() {
        for deepseek in [false, true] {
            let mut c = cfg();
            c.deepseek_messages = deepseek;
            c.thinking = true;
            for reasoning_effort in [None, Some(ReasoningEffort::Low)] {
                let options = ChatOptions {
                    prefer_no_thinking: true,
                    reasoning_effort,
                    ..Default::default()
                };
                let body = build_request_body("model", &[], &[], &options, &c);
                assert_eq!(body["thinking"], json!({"type":"disabled"}));
                assert!(body.get("output_config").is_none());
            }
        }
    }

    #[test]
    fn deepseek_messages_is_an_isolated_wire_dialect() {
        let mut c = cfg();
        c.deepseek_messages = true;
        c.thinking = true;
        let mut assistant = Message::assistant(
            "answer",
            vec![ToolCall {
                id: "call".into(),
                name: "read".into(),
                arguments: "[]".into(),
            }],
        );
        assistant.reasoning_blocks = vec![
            ReasoningBlock {
                text: "mine".into(),
                opaque: Some("sig".into()),
                provider: Some("deepseek-messages:deepseek-flash".into()),
            },
            ReasoningBlock {
                text: "foreign".into(),
                opaque: Some("secret".into()),
                provider: Some("deepseek-messages:another-model".into()),
            },
            ReasoningBlock {
                text: "claude".into(),
                opaque: Some("claude-sig".into()),
                provider: Some("anthropic".into()),
            },
        ];
        let history = vec![
            Message::system("system"),
            Message::user("go"),
            assistant.clone(),
            Message::tool_result("call", "ok", false),
        ];
        let body = build_request_body("deepseek-flash", &history, &[], &ChatOptions::default(), &c);
        assert_eq!(body["thinking"], json!({"type": "enabled"}));
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["system"], "system");
        assert_eq!(
            body["messages"][1]["content"][0],
            json!({"type":"thinking", "thinking":"mine", "signature":"sig"})
        );
        assert_eq!(body["messages"][1]["content"][2]["input"], json!({}));
        let wire = body.to_string();
        assert!(!wire.contains("cache_control"));
        assert!(!wire.contains("foreign"));
        assert!(!wire.contains("claude-sig"));
        assert_eq!(
            assistant.reasoning_blocks[0].provider.as_deref(),
            Some("deepseek-messages:deepseek-flash")
        );
        c.thinking = false;
        let body = build_request_body("deepseek-flash", &history, &[], &ChatOptions::default(), &c);
        assert_eq!(body["thinking"]["type"], "disabled");
        assert!(body.get("output_config").is_none());
        assert!(!body.to_string().contains("sig"));
    }

    #[test]
    fn deepseek_empty_and_unsigned_thinking_are_not_redacted_blocks() {
        let mut c = cfg();
        c.deepseek_messages = true;
        c.thinking = true;
        let mut assistant = Message::assistant("answer", vec![]);
        assistant.reasoning_blocks = vec![
            ReasoningBlock {
                text: String::new(),
                opaque: Some("sig".into()),
                provider: Some("deepseek-messages:deepseek-flash".into()),
            },
            ReasoningBlock {
                text: "unsigned".into(),
                opaque: None,
                provider: Some("deepseek-messages:deepseek-flash".into()),
            },
        ];
        let body = build_request_body(
            "deepseek-flash",
            &[Message::user("go"), assistant],
            &[],
            &ChatOptions::default(),
            &c,
        );
        assert_eq!(
            body["messages"][1]["content"][0],
            json!({"type":"thinking", "thinking":"", "signature":"sig"})
        );
        assert_eq!(
            body["messages"][1]["content"][1],
            json!({"type":"thinking", "thinking":"unsigned"})
        );
        assert!(!body.to_string().contains("redacted_thinking"));
    }

    #[test]
    fn tokenhub_preset_builds_the_documented_messages_request() {
        let connection = atomcode_config::config::provider_preset::connections("tencent-tokenhub")
            .iter()
            .find(|c| c.provider_type.wire() == "anthropic")
            .unwrap();
        let provider = AnthropicProvider::new(AnthropicConfig::new(
            "test-key",
            connection.base_urls[0],
            "fixture-model",
        ))
        .unwrap();
        assert_eq!(provider.url, "https://tokenhub.tencentmaas.com/v1/messages");
        let client = reqwest::Client::new();
        let request = authenticate(client.post(&provider.url), &provider.url, "test-key")
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.headers()["x-api-key"], "test-key");
        assert!(!request.headers().contains_key("authorization"));
    }

    #[tokio::test]
    async fn deepseek_rejects_unsupported_effort_before_opening_a_connection() {
        let mut c =
            AnthropicConfig::new("key", "http://127.0.0.1:1/anthropic/v1/", "deepseek-flash");
        c.deepseek_messages = true;
        c.thinking = true;
        let provider = AnthropicProvider::new(c).unwrap();
        assert_eq!(provider.url, "http://127.0.0.1:1/anthropic/v1/messages");
        let options = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::Medium),
            ..Default::default()
        };
        let Err(error) = provider
            .chat_stream(&[Message::user("hi")], &[], &options)
            .await
        else {
            panic!("unsupported effort accepted")
        };
        assert!(!error.retryable);
        assert!(error.message.contains("low, high or max"));
        let forced = ChatOptions {
            tool_choice: ToolChoice::Specific("read".into()),
            ..Default::default()
        };
        let Err(error) = provider
            .chat_stream(&[Message::user("hi")], &[], &forced)
            .await
        else {
            panic!("forced choice accepted")
        };
        assert!(error.message.contains("forced tool choice"));
    }

    #[tokio::test]
    async fn deepseek_messages_http_roundtrip_uses_native_auth_and_tools() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0);
                request.extend_from_slice(&chunk[..count]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]).to_lowercase();
                    let length: usize = headers
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .unwrap()
                        .trim()
                        .parse()
                        .unwrap();
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let mut response = line(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call","name":"read","input":{}}}),
            );
            response += &line(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a\"}"}}),
            );
            response += &line(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            );
            response += &line("message_stop", json!({"type":"message_stop"}));
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{response}").unwrap();
            String::from_utf8(request).unwrap()
        });
        let mut c = AnthropicConfig::new(
            "test-key",
            format!("http://127.0.0.1:{port}/anthropic"),
            "deepseek-flash",
        );
        c.deepseek_messages = true;
        c.thinking = true;
        let provider = AnthropicProvider::new(c).unwrap();
        let tools = vec![ToolDef {
            name: "read".into(),
            description: "read a file".into(),
            parameters: json!({"type":"object"}),
        }];
        let events: Vec<_> = provider
            .chat_stream(&[Message::user("go")], &tools, &ChatOptions::default())
            .await
            .unwrap()
            .collect()
            .await;
        assert!(events.iter().any(|event| matches!(event, StreamEvent::ToolCall(call) if call.name == "read" && call.arguments == r#"{"path":"a"}"#)));
        assert!(!events
            .iter()
            .any(|event| matches!(event, StreamEvent::Error(_))));
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /anthropic/v1/messages "));
        assert!(request.to_lowercase().contains("x-api-key: test-key"));
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["tools"][0]["input_schema"], json!({"type":"object"}));
        assert_eq!(body["thinking"]["type"], "enabled");
    }

    #[test]
    fn deepseek_streamed_tool_input_supersedes_initial_input() {
        for streamed in [false, true] {
            let mut decoder = AnthropicSseDecoder::new();
            decoder.reasoning_provider = "deepseek-messages:deepseek-flash".into();
            let mut wire = line(
                "content_block_start",
                json!({"type":"content_block_start", "index":0, "content_block":{"type":"tool_use", "id":"call", "name":"read", "input":{"path":"initial"}}}),
            );
            if streamed {
                wire += &line(
                    "content_block_delta",
                    json!({"type":"content_block_delta", "index":0, "delta":{"type":"input_json_delta", "partial_json":"{\"path\":\"streamed\"}"}}),
                );
            }
            wire += &line(
                "content_block_stop",
                json!({"type":"content_block_stop", "index":0}),
            );
            let events = decoder.feed(wire.as_bytes());
            let call = events
                .iter()
                .find_map(|event| match event {
                    StreamEvent::ToolCall(call) => Some(call),
                    _ => None,
                })
                .unwrap();
            let input: Value = serde_json::from_str(&call.arguments).unwrap();
            assert_eq!(input["path"], if streamed { "streamed" } else { "initial" });
        }
    }

    #[test]
    fn deepseek_stream_signatures_carry_model_provenance() {
        let mut decoder = AnthropicSseDecoder::new();
        decoder.reasoning_provider = "deepseek-messages:deepseek-flash".into();
        let events = decoder.feed(b"data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"x\",\"signature\":\"sig\"}}\n\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n");
        assert!(events.iter().any(|e| matches!(e, StreamEvent::ReasoningSignature { provider, opaque } if provider == "deepseek-messages:deepseek-flash" && opaque == "sig")));
        assert!(events
            .iter()
            .any(|e| matches!(e, StreamEvent::Reasoning(text) if text == "x")));
    }

    #[test]
    fn cache_markers_preserve_thinking_and_cover_four_boundaries() {
        let mut body = json!({"system":"stable", "tools":[{"name":"read"}], "messages":[
            {"role":"user", "content":"old question"},
            {"role":"assistant", "content":[{"type":"thinking","thinking":"private","signature":"sig"}, {"type":"text","text":"answer"}]},
            {"role":"user", "content":[{"type":"tool_result","tool_use_id":"id","content":"result"}]}]});
        let mut messages: Vec<_> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| (m.clone(), cache_boundary(m)))
            .collect();
        mark_recent_message_boundaries(&mut messages);
        body["messages"] = json!(messages.into_iter().map(|(m, _)| m).collect::<Vec<_>>());
        apply_prompt_cache(&mut body);
        assert_eq!(body.to_string().matches("cache_control").count(), 4);
        assert!(body["messages"][0]["content"].is_string());
        assert!(body["messages"][1]["content"][0]
            .get("cache_control")
            .is_none());
        assert_eq!(body["messages"][1]["content"][0]["signature"], "sig");
        assert!(body["messages"][1]["content"][1]
            .get("cache_control")
            .is_some());
        assert!(body["messages"][2]["content"][0]
            .get("cache_control")
            .is_some());
    }

    #[test]
    fn cache_markers_skip_thinking_only_messages_and_trailing_thinking_blocks() {
        let thinking = json!({"role":"assistant", "content":[{"type":"thinking", "thinking":"private", "signature":"signed"}, {"type":"redacted_thinking", "data":"opaque"}]});
        let mut body = json!({"messages":[
            {"role":"user", "content":"question"},
            {"role":"assistant", "content":[{"type":"text", "text":"answer"}, {"type":"thinking", "thinking":"private", "signature":"signed"}]},
            thinking.clone()]});
        let mut messages: Vec<_> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| (m.clone(), cache_boundary(m)))
            .collect();
        mark_recent_message_boundaries(&mut messages);
        body["messages"] = json!(messages.into_iter().map(|(m, _)| m).collect::<Vec<_>>());
        apply_prompt_cache(&mut body);
        assert_eq!(body["messages"][2], thinking);
        assert!(body["messages"][1]["content"][0]
            .get("cache_control")
            .is_some());
        assert!(body["messages"][1]["content"][1]
            .get("cache_control")
            .is_none());
        assert_eq!(body.to_string().matches("cache_control").count(), 2);
    }

    #[test]
    fn cache_boundary_separates_real_user_from_request_only_reminders() {
        let messages = [
            Message::user("<system-reminder>real user text</system-reminder>"),
            Message::synthetic_user("date"),
            Message::synthetic_user("todo state"),
        ];
        let body = build_request_body(
            "qwen4-max-preview",
            &messages,
            &[],
            &ChatOptions::default(),
            &cfg(),
        );
        let wire = body["messages"].as_array().unwrap();
        assert_eq!(wire.len(), 1, "strict user alternation remains intact");
        let blocks = wire[0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0]["text"], messages[0].text);
        assert!(
            blocks[0].get("cache_control").is_some(),
            "provenance, not reminder-looking text, selects boundaries"
        );
        assert!(blocks[1].get("cache_control").is_none());
        assert!(blocks[2].get("cache_control").is_none());
    }

    fn cache_test_call(id: &str) -> Message {
        Message::assistant(
            "",
            vec![ToolCall {
                id: id.into(),
                name: "read".into(),
                arguments: "{}".into(),
            }],
        )
    }

    // Normalize content encodings, but keep every semantic block and its role.
    fn conversation_blocks(body: &Value) -> (Vec<Value>, Option<usize>) {
        let mut blocks = Vec::new();
        let mut boundary = None;
        for message in body["messages"].as_array().unwrap() {
            for mut block in content_to_blocks(message["content"].clone()) {
                if block
                    .as_object_mut()
                    .unwrap()
                    .remove("cache_control")
                    .is_some()
                {
                    boundary = Some(blocks.len());
                }
                blocks.push(json!({"role":message["role"], "block":block}));
            }
        }
        (blocks, boundary)
    }

    #[test]
    fn cached_tool_result_prefix_survives_the_next_tool_round() {
        let mut messages = vec![
            Message::user("reference material"),
            cache_test_call("one"),
            Message::tool_result("one", "first result", false),
        ];
        let body = |messages: &[Message]| {
            build_request_body(
                "qwen4-max-preview",
                messages,
                &[],
                &ChatOptions::default(),
                &cfg(),
            )
        };
        let mut request = messages.clone();
        request.push(Message::synthetic_user("temporary date and todo A"));
        let first = body(&request);
        let (prefix, boundary) = conversation_blocks(&first);
        let end = boundary.unwrap();
        assert_eq!(prefix[end]["block"]["type"], "tool_result");
        assert_eq!(prefix[end]["block"]["content"], "first result");
        messages.extend([
            cache_test_call("two"),
            Message::tool_result("two", "second result", false),
            Message::synthetic_user("temporary date and todo B"),
        ]);
        let next = body(&messages);
        let (extended, next_boundary) = conversation_blocks(&next);
        assert_eq!(
            prefix[..=end],
            extended[..=end],
            "the cached prefix excludes the disappearing reminder"
        );
        assert!(
            next_boundary.unwrap() > end,
            "the rolling boundary advances"
        );
        assert_eq!(next["messages"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn moving_cache_marker_does_not_rejoin_earlier_user_context() {
        let history = vec![
            Message::user("large reference"),
            Message::synthetic_user("persisted bootstrap context"),
        ];
        let body = |messages: &[Message]| {
            build_request_body(
                "qwen4-max-preview",
                messages,
                &[],
                &ChatOptions::default(),
                &cfg(),
            )
        };
        let mut first_request = history.clone();
        first_request.push(Message::synthetic_user("temporary date"));
        let (prefix, boundary) = conversation_blocks(&body(&first_request));
        let mut next = history;
        next.extend([
            cache_test_call("one"),
            Message::tool_result("one", "result", false),
            Message::synthetic_user("temporary date"),
        ]);
        let (extended, _) = conversation_blocks(&body(&next));
        assert_eq!(prefix[..=boundary.unwrap()], extended[..=boundary.unwrap()]);
        assert_eq!(extended[0]["block"]["text"], "large reference");
        assert_eq!(extended[1]["block"]["text"], "persisted bootstrap context");
    }

    #[test]
    fn parallel_results_cache_the_last_stable_result_before_reminders() {
        let mut call = cache_test_call("one");
        call.tool_calls.push(ToolCall {
            id: "two".into(),
            name: "read".into(),
            arguments: "{}".into(),
        });
        let body = build_request_body(
            "qwen4-max-preview",
            &[
                Message::system("stable system"),
                Message::user("question"),
                call,
                Message::tool_result("one", "A", false),
                Message::tool_result("two", "B", true),
                Message::synthetic_user("date"),
                Message::synthetic_user("todo"),
            ],
            &[ToolDef {
                name: "read".into(),
                description: "read".into(),
                parameters: json!({"type":"object"}),
            }],
            &ChatOptions::default(),
            &cfg(),
        );
        let blocks = body["messages"][2]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 4);
        assert!(blocks[0].get("cache_control").is_none());
        assert!(blocks[1].get("cache_control").is_some());
        assert_eq!(blocks[1]["is_error"], true);
        assert!(blocks[2].get("cache_control").is_none());
        assert!(blocks[3].get("cache_control").is_none());
        assert_eq!(body.to_string().matches("cache_control").count(), 4);
    }

    #[test]
    fn synthetic_only_requests_do_not_get_conversation_cache_markers() {
        let body = build_request_body(
            "qwen4-max-preview",
            &[
                Message::system("stable"),
                Message::synthetic_user("reminder"),
            ],
            &[],
            &ChatOptions::default(),
            &cfg(),
        );
        assert!(!body["messages"].to_string().contains("cache_control"));
        assert_eq!(body.to_string().matches("cache_control").count(), 1);
    }

    #[test]
    fn deepseek_keeps_user_reminder_encoding_without_cache_markers() {
        let mut config = cfg();
        config.deepseek_messages = true;
        let body = build_request_body(
            "deepseek-flash",
            &[Message::user("question"), Message::synthetic_user("date")],
            &[],
            &ChatOptions::default(),
            &config,
        );
        assert_eq!(body["messages"][0]["content"], "question\n\ndate");
        assert!(!body.to_string().contains("cache_control"));
    }

    #[test]
    fn delta_usage_overrides_present_fields_without_double_counting() {
        let mut decoder = AnthropicSseDecoder::new();
        decoder.feed(line("message_start", json!({"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":20,"cache_creation_input_tokens":30}}})).as_bytes());
        decoder.feed(line("message_delta", json!({"type":"message_delta","usage":{"input_tokens":5,"cache_read_input_tokens":0,"output_tokens":7}})).as_bytes());
        assert_eq!(decoder.usage().prompt, 35);
        assert_eq!(decoder.usage().cached, 0);
        assert_eq!(decoder.usage().completion, 7);
    }

    fn cfg() -> AnthropicConfig {
        AnthropicConfig::new("k", "https://api.anthropic.test", "claude-opus-4-8")
    }

    fn roles(out: &[Value]) -> Vec<String> {
        out.iter()
            .filter_map(|m| m.get("role").and_then(|r| r.as_str()).map(str::to_string))
            .collect()
    }
    fn has_consecutive_user(out: &[Value]) -> bool {
        roles(out)
            .windows(2)
            .any(|w| w[0] == "user" && w[1] == "user")
    }

    #[test]
    fn no_consecutive_user_after_tool_fold_then_reminder() {
        use atomcode_kernel::message::Message;
        use atomcode_kernel::tool::ToolCall;
        // tool result folds into a user message; the injected reminder is another user
        // message right after — Anthropic would 400 without merging them.
        let msgs = vec![
            Message::user("do X"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "c1".into(),
                    name: "bash".into(),
                    arguments: "{}".into(),
                }],
            ),
            Message::tool_result("c1", "result text", false),
            Message::user("<system-reminder>\nstatus\n</system-reminder>"),
        ];
        let (_system, out) = format_messages(&msgs, false);
        assert!(
            !has_consecutive_user(&out),
            "no consecutive user on the wire: {:?}",
            roles(&out)
        );
        let wire = serde_json::to_string(&out).unwrap();
        assert!(
            wire.contains("system-reminder"),
            "reminder preserved (merged): {wire}"
        );
        assert!(
            wire.contains("result text"),
            "tool result preserved: {wire}"
        );
    }

    #[test]
    fn no_consecutive_user_post_compaction_summary_beside_user() {
        use atomcode_kernel::message::Message;
        // After compaction: synthetic-summary (user) sits beside the real user turn.
        let mut summary = Message::user("summary of prior work");
        summary.synthetic = true;
        let msgs = vec![
            Message::user("prompt1"),
            summary,
            Message::user("follow up"),
        ];
        let (_system, out) = format_messages(&msgs, false);
        assert!(
            !has_consecutive_user(&out),
            "merged into one user: {:?}",
            roles(&out)
        );
        assert_eq!(out.len(), 1, "three consecutive users → one");
        assert_eq!(
            out[0]["content"],
            json!("prompt1\n\nsummary of prior work\n\nfollow up")
        );
    }

    fn line(event: &str, v: Value) -> String {
        format!("event: {event}\ndata: {v}\n\n")
    }

    #[test]
    fn seen_stop_gates_benign_trailing_eof_swallow() {
        // The "gateway dropped keep-alive before message_stop" swallow is gated on
        // seen_stop(). A `stop_reason` means the message is complete → a trailing
        // close_notify / UnexpectedEof is benign. No stop_reason yet → NOT armed,
        // so a genuine mid-content truncation still surfaces.
        let mut d = AnthropicSseDecoder::new();
        let _ = d.feed(
            line(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
            )
            .as_bytes(),
        );
        assert!(!d.seen_stop(), "no stop_reason yet → not armed");
        let _ = d.feed(
            line(
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}),
            )
            .as_bytes(),
        );
        assert!(d.seen_stop(), "stop_reason arms seen_stop");
    }

    // ---- request building ----

    #[test]
    fn system_join_matches_reference_including_empty_and_interleaved_messages() {
        for texts in [
            vec![],
            vec![""],
            vec!["", ""],
            vec!["first", "", "third"],
            vec![" 中文\n", "\t ", "tail"],
        ] {
            let mut messages = vec![Message::user("not a system message")];
            for text in texts {
                messages.push(Message::system(text));
                messages.push(Message::user("between"));
            }
            let expected = messages
                .iter()
                .filter(|m| m.role == Role::System)
                .map(|m| m.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            let expected = if expected.is_empty() {
                None
            } else {
                Some(expected)
            };
            for deepseek in [false, true] {
                assert_eq!(format_messages(&messages, deepseek).0, expected);
            }
        }
    }

    #[test]
    fn system_is_lifted_to_top_level_and_roles_map_to_content() {
        let msgs = vec![
            Message::system("be terse"),
            Message::user("hi"),
            Message::assistant(
                "ans",
                vec![ToolCall {
                    id: "tc1".into(),
                    name: "read".into(),
                    arguments: "{\"p\":\"a\"}".into(),
                }],
            ),
            Message::tool_result("tc1", "file body", false),
        ];
        let (system, out) = format_messages(&msgs, false);
        assert_eq!(
            system.as_deref(),
            Some("be terse"),
            "leading System lifts to top-level system"
        );
        // text-only user → content STRING (prefix-cache parity with no-block path).
        assert_eq!(out[0], json!({"role":"user","content":"hi"}));
        // assistant with a tool call → content ARRAY: text block then tool_use (input is an OBJECT).
        assert_eq!(out[1]["role"], "assistant");
        assert_eq!(out[1]["content"][0], json!({"type":"text","text":"ans"}));
        assert_eq!(
            out[1]["content"][1],
            json!({"type":"tool_use","id":"tc1","name":"read","input":{"p":"a"}})
        );
        // tool result → a USER message carrying a tool_result block.
        assert_eq!(
            out[2],
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"tc1","content":"file body","is_error":false}]})
        );
    }

    #[test]
    fn consecutive_tool_results_fold_into_one_user_message() {
        let msgs = vec![
            Message::user("go"),
            Message::assistant(
                "",
                vec![
                    ToolCall {
                        id: "a".into(),
                        name: "x".into(),
                        arguments: "{}".into(),
                    },
                    ToolCall {
                        id: "b".into(),
                        name: "y".into(),
                        arguments: "{}".into(),
                    },
                ],
            ),
            Message::tool_result("a", "ra", false),
            Message::tool_result("b", "rb", true),
        ];
        let (_sys, out) = format_messages(&msgs, false);
        // user, assistant, then ONE user with two tool_result blocks.
        assert_eq!(
            out.len(),
            3,
            "two consecutive tool results fold into one user message"
        );
        let blocks = out[2]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["tool_use_id"], "a");
        assert_eq!(blocks[1]["tool_use_id"], "b");
        assert_eq!(blocks[1]["is_error"], true, "tool failure flag is echoed");
    }

    #[test]
    fn a_reminder_tail_folds_into_the_tool_results_user_message() {
        // The shape `merge_consecutive_user` was written for, spelled out: a
        // mid-turn reminder (`InjectionOrigin::Reminder`) projects to a user
        // message right after the tool-result run, and Anthropic has no user/user
        // adjacency — so the two fold into ONE user entry, the note becoming a
        // text block after the tool_result block. Asserted here because the fold
        // is what makes the role choice safe on this wire format; on OpenAI's it
        // stays a separate entry instead.
        const REMINDER: &str = "<system-reminder>The task list is stale.</system-reminder>";
        let mut note = Message::user(REMINDER);
        note.synthetic = true;
        let msgs = vec![
            Message::system("persona"),
            Message::user("go"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "a".into(),
                    name: "x".into(),
                    arguments: "{}".into(),
                }],
            ),
            Message::tool_result("a", "ra", false),
            note,
        ];
        let (sys, out) = format_messages(&msgs, false);

        assert_eq!(sys.as_deref(), Some("persona"), "header unchanged");
        assert_eq!(
            out.len(),
            3,
            "user, assistant, then ONE user holding both blocks: {out:?}"
        );
        assert_eq!(out[2]["role"], "user");
        let blocks = out[2]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2, "tool_result then the reminder text");
        assert_eq!(blocks[0]["type"], "tool_result");
        assert_eq!(blocks[0]["tool_use_id"], "a");
        assert_eq!(blocks[1]["type"], "text");
        assert_eq!(blocks[1]["text"], REMINDER);
        assert!(
            out.iter().all(|v| v["role"] != "system"),
            "nothing is left as a system message on the wire"
        );
    }

    #[test]
    fn assistant_signed_thinking_is_echoed_when_enabled() {
        let mut a = Message::assistant(
            "answer",
            vec![ToolCall {
                id: "t".into(),
                name: "n".into(),
                arguments: "{}".into(),
            }],
        );
        a.reasoning_blocks = vec![
            ReasoningBlock {
                text: "let me think".into(),
                opaque: Some("sig-1".into()),
                provider: Some("anthropic".into()),
            },
            ReasoningBlock {
                text: String::new(),
                opaque: Some("redacted-data".into()),
                provider: Some(REDACTED_SOURCE.into()),
            },
        ];
        let (_s, out) = format_messages(&[Message::user("hi"), a], true);
        let content = out[1]["content"].as_array().unwrap();
        // thinking blocks FIRST (signed), redacted next, then text, then tool_use.
        assert_eq!(
            content[0],
            json!({"type":"thinking","thinking":"let me think","signature":"sig-1"})
        );
        assert_eq!(
            content[1],
            json!({"type":"redacted_thinking","data":"redacted-data"})
        );
        assert_eq!(content[2], json!({"type":"text","text":"answer"}));
        assert_eq!(content[3]["type"], "tool_use");
    }

    #[test]
    fn signed_thinking_is_dropped_when_thinking_disabled() {
        let mut a = Message::assistant("answer", vec![]);
        a.reasoning_blocks = vec![ReasoningBlock {
            text: "x".into(),
            opaque: Some("s".into()),
            provider: Some("anthropic".into()),
        }];
        let (_s, out) = format_messages(&[Message::user("hi"), a], false);
        // thinking disabled → no signed blocks echoed; plain text content.
        assert_eq!(out[1], json!({"role":"assistant","content":"answer"}));
    }

    #[test]
    fn foreign_provider_thinking_block_is_not_echoed() {
        // A signed block from ANOTHER vendor must NOT be replayed to Anthropic (its
        // opaque token is provider-bound; echoing it 400s). `None` is foreign too.
        let mut a = Message::assistant("answer", vec![]);
        a.reasoning_blocks = vec![
            ReasoningBlock {
                text: "from openai".into(),
                opaque: Some("oai-sig".into()),
                provider: Some("openai".into()),
            },
            ReasoningBlock {
                text: "no provider".into(),
                opaque: Some("x".into()),
                provider: None,
            },
        ];
        // thinking ENABLED, but every block is foreign → collapses to a plain string.
        let (_s, out) = format_messages(&[Message::user("hi"), a], true);
        assert_eq!(
            out[1],
            json!({"role":"assistant","content":"answer"}),
            "foreign / unattributed thinking blocks are never echoed"
        );
    }

    #[test]
    fn mixed_provider_blocks_echo_only_anthropic_ones_in_order() {
        let mut a = Message::assistant("answer", vec![]);
        a.reasoning_blocks = vec![
            ReasoningBlock {
                text: "ours".into(),
                opaque: Some("sig-a".into()),
                provider: Some("anthropic".into()),
            },
            ReasoningBlock {
                text: "theirs".into(),
                opaque: Some("sig-b".into()),
                provider: Some("openai".into()),
            },
        ];
        let (_s, out) = format_messages(&[Message::user("hi"), a], true);
        let content = out[1]["content"].as_array().unwrap();
        // only the Anthropic block is echoed, then the text — the foreign one is dropped.
        assert_eq!(
            content[0],
            json!({"type":"thinking","thinking":"ours","signature":"sig-a"})
        );
        assert_eq!(content[1], json!({"type":"text","text":"answer"}));
        assert_eq!(content.len(), 2, "the foreign block must not appear");
    }

    #[test]
    fn user_images_become_base64_image_blocks() {
        let m = Message::user_with_images(
            "look",
            vec![ImageContent {
                media_type: "image/png".into(),
                data: "QUJD".into(),
            }],
        );
        let (_s, out) = format_messages(&[m], false);
        let c = out[0]["content"].as_array().unwrap();
        assert_eq!(c[0], json!({"type":"text","text":"look"}));
        assert_eq!(
            c[1],
            json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"QUJD"}})
        );
    }

    #[test]
    fn disabled_vision_degrades_user_images_to_text() {
        let m = Message::user_with_images(
            "look",
            vec![ImageContent {
                media_type: "image/png".into(),
                data: "QUJD".into(),
            }],
        );
        let (_s, out) = format_messages_with_vision(&[m], false, false);
        assert_eq!(out[0], json!({"role":"user","content":"look"}));
    }

    #[test]
    fn a_picture_is_sent_to_every_claude_tier() {
        let picture = Message::user_with_images(
            "look",
            vec![ImageContent {
                media_type: "image/png".into(),
                data: "QUJD".into(),
            }],
        );
        for model in ["claude-fable-5-2", "claude-mythos-5-2", "claude-opus-5-6"] {
            let body = build_request_body(
                model,
                std::slice::from_ref(&picture),
                &[],
                &ChatOptions::default(),
                &AnthropicConfig::new("k", "https://x", model),
            );
            let content = &body["messages"][0]["content"];
            assert_eq!(content[1]["source"]["data"], "QUJD", "{model}");
        }
    }

    #[test]
    fn body_has_required_max_tokens_stream_and_system() {
        let mut c = cfg();
        c.max_tokens = 1000;
        let body = build_request_body(
            "claude-opus-4-8",
            &[Message::system("s"), Message::user("hi")],
            &[],
            &ChatOptions::default(),
            &c,
        );
        assert_eq!(body["model"], "claude-opus-4-8");
        assert_eq!(
            body["max_tokens"].as_u64(),
            Some(1000),
            "max_tokens from cfg when options has none"
        );
        assert_eq!(body["stream"], true);
        assert_eq!(body["system"][0]["text"], "s");
        assert!(body.get("tools").is_none(), "empty tools omitted");
        assert!(body.get("tool_choice").is_none(), "Auto omits tool_choice");
        assert!(body.get("thinking").is_none(), "thinking off by default");
    }

    #[test]
    fn body_options_and_tools_mapped() {
        let mut c = cfg();
        c.thinking = true;
        let opts = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::High),
            max_tokens: Some(2048),
            temperature: Some(0.5),
            tool_choice: ToolChoice::Required,
            rate_limit_retry_owner: Default::default(),
            request_recovery: None,
            prefer_no_thinking: false,
            reasoning_loop_guard: None,
        };
        let tools = vec![ToolDef {
            name: "read".into(),
            description: "d".into(),
            parameters: json!({"type":"object"}),
        }];
        let body = build_request_body("claude-opus-4-8", &[Message::user("hi")], &tools, &opts, &c);
        assert_eq!(
            body["max_tokens"].as_u64(),
            Some(2048),
            "options.max_tokens overrides cfg"
        );
        assert!(
            body.get("temperature").is_none(),
            "sampling params omitted by default (Opus 4.7+ reject temperature)"
        );
        assert_eq!(body["tool_choice"], json!({"type":"any"}), "Required → any");
        assert!(
            body.get("thinking").is_none(),
            "forced tool use must suppress incompatible thinking for this request"
        );
        assert_eq!(body["output_config"]["effort"], "high");
        // tools use input_schema, NOT function.parameters.
        assert_eq!(
            body["tools"][0],
            json!({"name":"read","description":"d","input_schema":{"type":"object"},"cache_control":{"type":"ephemeral"}})
        );
    }

    #[test]
    fn specific_tool_choice_uses_anthropic_tool_shape() {
        let mut c = cfg();
        c.thinking = true;
        let opts = ChatOptions {
            tool_choice: ToolChoice::Specific("todowrite".into()),
            ..Default::default()
        };
        let body = build_request_body("claude-opus-4-8", &[Message::user("hi")], &[], &opts, &c);
        assert_eq!(body["tool_choice"]["type"], "tool");
        assert_eq!(body["tool_choice"]["name"], "todowrite");
        assert!(body.get("thinking").is_none());
    }

    #[test]
    fn tool_choice_none_maps() {
        let opts = ChatOptions {
            tool_choice: ToolChoice::None,
            ..Default::default()
        };
        let body = build_request_body(
            "claude-opus-4-8",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg(),
        );
        assert_eq!(body["tool_choice"], json!({"type":"none"}));
    }

    #[test]
    fn temperature_sent_only_when_sampling_params_enabled() {
        let opts = ChatOptions {
            temperature: Some(0.5),
            ..Default::default()
        };
        // Default cfg (modern Claude): temperature is OMITTED — Opus 4.7+ 400 on it.
        let off = build_request_body(
            "claude-opus-4-8",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg(),
        );
        assert!(off.get("temperature").is_none(), "omitted by default");
        // Opt in for an older Claude that still accepts sampling params.
        let mut c = cfg();
        c.send_sampling_params = true;
        let on = build_request_body("claude-3-5-sonnet", &[Message::user("hi")], &[], &opts, &c);
        assert_eq!(on["temperature"], 0.5, "forwarded when opted in");
    }

    #[test]
    fn body_serialization_is_deterministic() {
        let mut c = cfg();
        c.thinking = true;
        let opts = ChatOptions {
            temperature: Some(0.7),
            tool_choice: ToolChoice::Required,
            ..Default::default()
        };
        let tools = vec![
            ToolDef {
                name: "b".into(),
                description: "db".into(),
                parameters: json!({"type":"object","properties":{"z":{"type":"string"},"a":{"type":"number"}}}),
            },
            ToolDef {
                name: "a".into(),
                description: "da".into(),
                parameters: json!({"type":"object"}),
            },
        ];
        let msgs = vec![Message::system("s"), Message::user("u")];
        let first = serde_json::to_string(&build_request_body(
            "claude-opus-4-8",
            &msgs,
            &tools,
            &opts,
            &c,
        ))
        .unwrap();
        for _ in 0..100 {
            let again = serde_json::to_string(&build_request_body(
                "claude-opus-4-8",
                &msgs,
                &tools,
                &opts,
                &c,
            ))
            .unwrap();
            assert_eq!(
                first, again,
                "request body serialization must be deterministic"
            );
        }
    }

    #[test]
    fn prefix_is_append_only_across_turns() {
        let h1 = vec![Message::system("s"), Message::user("u1")];
        let mut h2 = h1.clone();
        h2.push(Message::assistant("a1", vec![]));
        let (_s1, f1) = format_messages(&h1, false);
        let (_s2, f2) = format_messages(&h2, false);
        for i in 0..f1.len() {
            assert_eq!(
                serde_json::to_string(&f1[i]).unwrap(),
                serde_json::to_string(&f2[i]).unwrap(),
                "shared prefix message {i} must serialize identically"
            );
        }
    }

    // ---- SSE decoding ----

    #[test]
    fn sse_hostile_content_block_index_is_dropped_not_oom() {
        // A buggy/malicious server sending a huge `index` must NOT pad `blocks` up to
        // that value (`while blocks.len() <= index { push }`) — index 999_999_999 would
        // allocate ~a billion slots → OOM. The events that ADDRESS a block by index
        // (`content_block_start` / `signature_delta` / `input_json_delta`, all via
        // `block_mut`) are dropped; a legitimate index-0 block in the same stream still
        // assembles. (`text_delta`/`thinking_delta` never index a block, so they allocate
        // nothing and are out of scope for this guard.)
        let mut d = AnthropicSseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line("content_block_start", json!({"type":"content_block_start","index":999999999,"content_block":{"type":"tool_use","id":"evil","name":"pwn","input":{}}})).as_bytes()));
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":999999999,"delta":{"type":"input_json_delta","partial_json":"{\"x\":1}"}})).as_bytes()));
        // legit block at index 0 in the SAME stream
        ev.extend(d.feed(line("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_ok","name":"read","input":{}}})).as_bytes()));
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a\"}"}})).as_bytes()));
        ev.extend(
            d.feed(
                line(
                    "content_block_stop",
                    json!({"type":"content_block_stop","index":0}),
                )
                .as_bytes(),
            ),
        );
        ev.extend(d.feed(line("message_stop", json!({"type":"message_stop"})).as_bytes()));

        assert!(
            d.blocks.len() <= MAX_BLOCKS,
            "blocks must stay bounded by MAX_BLOCKS, got {}",
            d.blocks.len()
        );
        let calls: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let StreamEvent::ToolCall(t) = e {
                    Some(t)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            calls.len(),
            1,
            "only the in-range call is emitted: {calls:?}"
        );
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].id, "tu_ok");
        assert!(
            calls.iter().all(|c| c.name != "pwn"),
            "the out-of-range (hostile) block must be dropped, not executed"
        );
        assert!(
            !ev.iter().any(
                |e| matches!(e, StreamEvent::ToolCallDelta { index, .. } if *index == 999999999)
            ),
            "no live fragment may be emitted for the out-of-range index"
        );
    }

    fn kinds(ev: &[StreamEvent]) -> Vec<&'static str> {
        ev.iter()
            .map(|e| match e {
                StreamEvent::Reasoning(_) => "reason",
                StreamEvent::ReasoningSignature { .. } => "reasonsig",
                StreamEvent::TextDelta(_) => "text",
                StreamEvent::ToolCall(_) => "tool",
                StreamEvent::ToolCallDelta { .. } => "tooldelta",
                StreamEvent::Usage(_) => "usage",
                StreamEvent::ResponseId(_) => "response_id",
                StreamEvent::ResponseModel(_) => "response_model",
                StreamEvent::Done { .. } => "done",
                StreamEvent::Error(_) => "error",
                StreamEvent::Malformed => "malformed",
            })
            .collect()
    }

    #[test]
    fn sse_text_then_usage_then_done() {
        let mut d = AnthropicSseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line("message_start", json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"cache_read_input_tokens":3}}})).as_bytes()));
        ev.extend(d.feed(line("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})).as_bytes()));
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}})).as_bytes()));
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}})).as_bytes()));
        ev.extend(
            d.feed(
                line(
                    "content_block_stop",
                    json!({"type":"content_block_stop","index":0}),
                )
                .as_bytes(),
            ),
        );
        ev.extend(d.feed(line("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}})).as_bytes()));
        ev.extend(d.feed(line("message_stop", json!({"type":"message_stop"})).as_bytes()));

        assert!(matches!(&ev[0], StreamEvent::ResponseId(id) if id == "msg_1"));
        assert!(matches!(&ev[1], StreamEvent::TextDelta(s) if s == "Hel"));
        assert!(matches!(&ev[2], StreamEvent::TextDelta(s) if s == "lo"));
        let u = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::Usage(u) = e {
                    Some(*u)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(
            u.prompt, 13,
            "prompt = input + cache_read (+ cache_creation)"
        );
        assert_eq!(u.completion, 5);
        assert_eq!(u.cached, 3);
        assert!(matches!(
            ev.last().unwrap(),
            StreamEvent::Done { truncated: false }
        ));
    }

    #[test]
    fn tool_argument_bytes_are_bounded_per_response() {
        let mut d = AnthropicSseDecoder::new().with_arg_cap(8);
        let mut ev = Vec::new();
        for index in 0..2 {
            ev.extend(
                d.feed(
                    line(
                        "content_block_start",
                        json!({"type":"content_block_start","index":index,"content_block":{
                            "type":"tool_use","id":format!("tu_{index}"),"name":"search","input":{}
                        }}),
                    )
                    .as_bytes(),
                ),
            );
        }
        let delta = |index: usize, fragment: &str| {
            line(
                "content_block_delta",
                json!({"type":"content_block_delta","index":index,"delta":{
                    "type":"input_json_delta","partial_json":fragment
                }}),
            )
        };

        // Parallel blocks share one budget: the response as a whole, not each
        // call, is bounded by the output it may produce.
        ev.extend(d.feed(delta(0, "12345").as_bytes()));
        ev.extend(d.feed(delta(1, "678").as_bytes()));
        assert!(!d.done, "{ev:?}");
        assert_eq!(d.blocks[0].input_json, "12345");
        assert_eq!(d.blocks[1].input_json, "678");

        // One more byte in either block refuses the stream and drops the
        // partial calls, even though neither alone is over the cap.
        ev.extend(d.feed(delta(0, "9").as_bytes()));
        assert!(d.done, "{ev:?}");
        assert!(ev.iter().any(|event| matches!(
            event,
            StreamEvent::Error(error)
                if error.code.as_deref() == Some("tool_call_arguments_too_large")
        )));
        assert!(!ev
            .iter()
            .any(|event| matches!(event, StreamEvent::ToolCall(_) | StreamEvent::Done { .. })));
    }

    #[test]
    fn sse_tool_call_assembled_from_input_json_deltas() {
        let mut d = AnthropicSseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_1","name":"search","input":{}}})).as_bytes()));
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"q\":"}})).as_bytes()));
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"hi\"}"}})).as_bytes()));
        ev.extend(
            d.feed(
                line(
                    "content_block_stop",
                    json!({"type":"content_block_stop","index":0}),
                )
                .as_bytes(),
            ),
        );

        // live fragments for display
        let deltas: Vec<_> = ev
            .iter()
            .filter(|e| matches!(e, StreamEvent::ToolCallDelta { .. }))
            .collect();
        assert_eq!(deltas.len(), 2, "one ToolCallDelta per input_json_delta");
        // one whole call at content_block_stop
        let tc = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::ToolCall(c) = e {
                    Some(c.clone())
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(tc.id, "tu_1");
        assert_eq!(tc.name, "search");
        assert_eq!(tc.arguments, "{\"q\":\"hi\"}");
    }

    #[test]
    fn sse_thinking_emits_reasoning_then_signature() {
        let mut d = AnthropicSseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}})).as_bytes()));
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"step 1"}})).as_bytes()));
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-xyz"}})).as_bytes()));
        ev.extend(
            d.feed(
                line(
                    "content_block_stop",
                    json!({"type":"content_block_stop","index":0}),
                )
                .as_bytes(),
            ),
        );
        assert_eq!(kinds(&ev), vec!["reason", "reasonsig"]);
        assert!(matches!(&ev[0], StreamEvent::Reasoning(s) if s == "step 1"));
        assert!(
            matches!(&ev[1], StreamEvent::ReasoningSignature { opaque, provider } if opaque == "sig-xyz" && provider == "anthropic")
        );
    }

    #[test]
    fn sse_redacted_thinking_emits_signature_only() {
        let mut d = AnthropicSseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"redacted_thinking","data":"enc-data"}})).as_bytes()));
        ev.extend(
            d.feed(
                line(
                    "content_block_stop",
                    json!({"type":"content_block_stop","index":0}),
                )
                .as_bytes(),
            ),
        );
        assert_eq!(kinds(&ev), vec!["reasonsig"]);
        assert!(
            matches!(&ev[0], StreamEvent::ReasoningSignature { opaque, provider }
                if opaque == "enc-data" && provider == REDACTED_SOURCE)
        );
    }

    #[test]
    fn sse_max_tokens_sets_truncated() {
        let mut d = AnthropicSseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})).as_bytes()));
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x"}})).as_bytes()));
        ev.extend(d.feed(line("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":1}})).as_bytes()));
        ev.extend(d.feed(line("message_stop", json!({"type":"message_stop"})).as_bytes()));
        assert!(matches!(
            ev.last().unwrap(),
            StreamEvent::Done { truncated: true }
        ));
    }

    #[test]
    fn sse_mid_stream_error_surfaces_and_terminates() {
        let mut d = AnthropicSseDecoder::new();
        let ev = d.feed(
            line(
                "error",
                json!({"type":"error","error":{"type":"overloaded_error","message":"overloaded"}}),
            )
            .as_bytes(),
        );
        let e = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::Error(e) = e {
                    Some(e.clone())
                } else {
                    None
                }
            })
            .expect("error surfaced");
        assert!(e.message.contains("overloaded_error"));
        assert!(e.message.contains("overloaded"));
        assert_eq!(e.code.as_deref(), Some("overloaded_error"));
        assert_eq!((e.http_status, e.retryable), (Some(529), true));

        // What asking again cannot change stays as it is.
        let mut d = AnthropicSseDecoder::new();
        let ev = d.feed(
            line(
                "error",
                json!({"type":"error","error":{"type":"invalid_request_error","message":"no"}}),
            )
            .as_bytes(),
        );
        assert!(matches!(
            ev.last(),
            Some(StreamEvent::Error(e)) if !e.retryable && e.http_status.is_none()
        ));
    }

    #[test]
    fn sse_byte_split_robust_and_utf8_safe() {
        let payload = format!(
            "{}{}{}{}",
            line(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})
            ),
            line(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"héllo世界"}})
            ),
            line(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0})
            ),
            line("message_stop", json!({"type":"message_stop"})),
        );
        let mut d1 = AnthropicSseDecoder::new();
        let whole = d1.feed(payload.as_bytes());
        let mut d2 = AnthropicSseDecoder::new();
        let mut split = Vec::new();
        for b in payload.as_bytes() {
            split.extend(d2.feed(&[*b]));
        }
        assert_eq!(format!("{whole:?}"), format!("{split:?}"));
        assert!(matches!(&whole[0], StreamEvent::TextDelta(s) if s == "héllo世界"));
    }

    #[test]
    fn sse_full_fixture_thinking_text_tool_usage() {
        let mut d = AnthropicSseDecoder::new();
        let mut sse = String::new();
        sse.push_str(&line(
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_x","usage":{"input_tokens":7}}}),
        ));
        sse.push_str(&line("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}})));
        sse.push_str(&line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}})));
        sse.push_str(&line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"s1"}})));
        sse.push_str(&line(
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ));
        sse.push_str(&line("content_block_start", json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}})));
        sse.push_str(&line("content_block_delta", json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hi"}})));
        sse.push_str(&line(
            "content_block_stop",
            json!({"type":"content_block_stop","index":1}),
        ));
        sse.push_str(&line("content_block_start", json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"tu","name":"now","input":{}}})));
        sse.push_str(&line(
            "content_block_stop",
            json!({"type":"content_block_stop","index":2}),
        ));
        sse.push_str(&line("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":4}})));
        sse.push_str(&line("message_stop", json!({"type":"message_stop"})));

        let ev = d.feed(sse.as_bytes());
        assert_eq!(
            kinds(&ev),
            vec![
                "response_id",
                "reason",
                "reasonsig",
                "text",
                "tool",
                "usage",
                "done"
            ]
        );
        // a tool_use block that received NO input_json_delta defaults to "{}".
        let tc = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::ToolCall(c) = e {
                    Some(c.clone())
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(tc.arguments, "{}");
    }

    #[test]
    fn a_reply_cut_before_its_stop_reason_is_not_a_finished_one() {
        let mut d = AnthropicSseDecoder::new();
        let mut ev = d.feed(line("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})).as_bytes());
        ev.extend(d.feed(line("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x"}})).as_bytes()));
        ev.extend(d.finish());
        assert!(
            matches!(
                ev.last(),
                Some(StreamEvent::Error(e))
                    if e.code.as_deref()
                        == Some(atomcode_kernel::stream::STREAM_TRANSPORT_INTERRUPTED_CODE)
            ),
            "{ev:?}"
        );
        assert!(!ev.iter().any(|e| matches!(e, StreamEvent::Done { .. })));

        // Said to be complete, or nothing at all: a missing `message_stop` is no loss.
        let mut d = AnthropicSseDecoder::new();
        d.feed(line("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})).as_bytes());
        d.feed(
            line(
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            )
            .as_bytes(),
        );
        assert!(matches!(d.finish().last(), Some(StreamEvent::Done { .. })));
        let mut d = AnthropicSseDecoder::new();
        assert!(matches!(d.finish().last(), Some(StreamEvent::Done { .. })));
    }

    // ---- line cap (untrusted provider input) ----

    #[test]
    fn sse_complete_line_over_cap_is_refused() {
        let mut d = AnthropicSseDecoder::new().with_line_cap(32);
        let mut chunk = vec![b'x'; 33];
        chunk.push(b'\n');
        let ev = d.feed(&chunk);
        assert!(
            matches!(
                ev.last(),
                Some(StreamEvent::Error(e)) if e.code.as_deref() == Some("sse_line_too_large")
            ),
            "{ev:?}"
        );
        // The stream is terminal: no Done, and later chunks are ignored.
        assert!(d.finish().is_empty());
        assert!(d.feed(b"data: {}\n").is_empty());
    }

    #[test]
    fn sse_unterminated_line_over_cap_is_refused() {
        // A provider that never sends '\n' must not grow the tail forever.
        let mut d = AnthropicSseDecoder::new().with_line_cap(32);
        assert!(d.feed(b"data: {").is_empty());
        let mut ev = Vec::new();
        for _ in 0..4 {
            ev.extend(d.feed(&[b'x'; 10]));
        }
        assert!(
            matches!(
                ev.last(),
                Some(StreamEvent::Error(e)) if e.code.as_deref() == Some("sse_line_too_large")
            ),
            "{ev:?}"
        );
    }

    #[test]
    fn sse_fragmented_line_over_cap_is_refused() {
        // The cap covers the WHOLE line: a tail already held in `buf` plus this
        // chunk is refused even though this chunk alone stays under the cap.
        let mut d = AnthropicSseDecoder::new().with_line_cap(32);
        assert!(d.feed(&[b'x'; 20]).is_empty());
        let mut chunk = vec![b'x'; 20];
        chunk.push(b'\n');
        let ev = d.feed(&chunk);
        assert!(
            matches!(
                ev.last(),
                Some(StreamEvent::Error(e)) if e.code.as_deref() == Some("sse_line_too_large")
            ),
            "{ev:?}"
        );
        assert!(d.finish().is_empty());
    }

    #[test]
    fn sse_line_exactly_at_cap_is_accepted() {
        // The check refuses a line LONGER than the cap, not one equal to it.
        // Cover both sides of the boundary: a whole line that is exactly the
        // cap, and a held tail that fills the cap before its newline arrives.
        let body = format!(
            "data: {}",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"a"}})
        );
        let cap = body.len();

        // Whole line in one chunk: `part.len() == cap`, `buf` empty.
        let mut whole = AnthropicSseDecoder::new().with_line_cap(cap);
        let ev = whole.feed(format!("{body}\n").as_bytes());
        assert!(
            matches!(ev.last(), Some(StreamEvent::TextDelta(t)) if t == "a"),
            "{ev:?}"
        );

        // Tail fills the cap exactly (`rest.len() == cap`), then its newline
        // completes the line from a full buffer.
        let mut split = AnthropicSseDecoder::new().with_line_cap(cap);
        assert!(split.feed(body.as_bytes()).is_empty());
        let ev = split.feed(b"\n");
        assert!(
            matches!(ev.last(), Some(StreamEvent::TextDelta(t)) if t == "a"),
            "{ev:?}"
        );
    }

    #[test]
    fn sse_line_over_cap_still_reports_usage() {
        let mut d = AnthropicSseDecoder::new().with_line_cap(128);
        let start = line(
            "message_start",
            json!({"type":"message_start","message":{"usage":{"input_tokens":7}}}),
        );
        assert!(start.len() < 128);
        d.feed(start.as_bytes());
        let ev = d.feed(&[b'x'; 129]);
        assert!(
            matches!(ev.first(), Some(StreamEvent::Usage(u)) if u.prompt == 7),
            "{ev:?}"
        );
        assert!(matches!(ev.last(), Some(StreamEvent::Error(_))), "{ev:?}");
    }

    #[test]
    fn sse_line_over_cap_reports_cache_creation_only_usage() {
        // A fully cached prompt can report only `cache_creation_input_tokens`:
        // input, output, and cache_read all stay zero. The refused stream still
        // consumed those tokens, so the usage must survive the refusal.
        let mut d = AnthropicSseDecoder::new().with_line_cap(128);
        let start = line(
            "message_start",
            json!({"type":"message_start","message":{"usage":{"cache_creation_input_tokens":9}}}),
        );
        assert!(start.len() < 128);
        d.feed(start.as_bytes());
        let ev = d.feed(&[b'x'; 129]);
        assert!(
            matches!(ev.first(), Some(StreamEvent::Usage(u)) if u.prompt == 9),
            "{ev:?}"
        );
        assert!(matches!(ev.last(), Some(StreamEvent::Error(_))), "{ev:?}");
    }

    #[test]
    fn sse_finish_reports_cache_creation_only_usage() {
        // The EOF path shares the rule with the refused-line path.
        let mut d = AnthropicSseDecoder::new();
        d.feed(
            line(
                "message_start",
                json!({"type":"message_start","message":{"usage":{"cache_creation_input_tokens":9}}}),
            )
            .as_bytes(),
        );
        let ev = d.finish();
        assert!(
            matches!(ev.first(), Some(StreamEvent::Usage(u)) if u.prompt == 9),
            "{ev:?}"
        );
    }

    #[test]
    fn sse_small_cap_keeps_fragmented_and_multi_line_chunks() {
        let one = line(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"a"}}),
        );
        let two = line(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"b"}}),
        );
        let payload = [one.as_bytes(), two.as_bytes()].concat();
        let texts = |ev: &[StreamEvent]| -> Vec<String> {
            ev.iter()
                .filter_map(|e| match e {
                    StreamEvent::TextDelta(t) => Some(t.clone()),
                    _ => None,
                })
                .collect()
        };
        let cap = one.len() + two.len();
        let start = line(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        );

        // One chunk, two lines: ordered.
        let mut whole = AnthropicSseDecoder::new().with_line_cap(cap);
        whole.feed(start.as_bytes());
        let ev = whole.feed(&payload);
        // Fragmented across chunks: same events.
        let mut split = AnthropicSseDecoder::new().with_line_cap(cap);
        split.feed(start.as_bytes());
        let mut split_ev = Vec::new();
        for chunk in payload.chunks(7) {
            split_ev.extend(split.feed(chunk));
        }
        assert_eq!(texts(&ev), vec!["a", "b"]);
        assert_eq!(format!("{ev:?}"), format!("{split_ev:?}"));
    }

    // ---- mid-stream re-open (v1 parity) ----

    /// Fully consume one HTTP request (headers + Content-Length body) so the
    /// client's `send()` always completes before the mock responds.
    fn read_http_request(s: &mut std::net::TcpStream) {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            let n = match s.read(&mut tmp) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                let clen = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let mut remaining = clen.saturating_sub(buf.len() - (pos + 4));
                while remaining > 0 {
                    match s.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => remaining = remaining.saturating_sub(n),
                    }
                }
                return;
            }
        }
    }

    #[tokio::test]
    async fn midstream_eof_before_any_event_reopens_and_succeeds() {
        use std::io::Write;
        use std::net::TcpListener;

        // Connection #1 opens a chunked 200 then drops before any event; with
        // nothing delivered the provider must transparently re-open, and #2 serves
        // a valid Anthropic SSE body.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let handle = std::thread::spawn(move || {
            let (mut s1, _) = listener.accept().unwrap();
            read_http_request(&mut s1);
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .unwrap();
            s1.flush().unwrap();
            drop(s1);

            let (mut s2, _) = listener.accept().unwrap();
            read_http_request(&mut s2);
            let body = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
            s2.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}")
                    .as_bytes(),
            )
            .unwrap();
            s2.flush().unwrap();
            drop(s2);
        });

        let cfg = AnthropicConfig::new("k", format!("http://127.0.0.1:{port}"), "claude-test");
        let provider = AnthropicProvider::new(cfg).unwrap();

        let stream = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .expect("open should succeed");
        let events: Vec<StreamEvent> = stream.collect().await;

        let has_error = events.iter().any(|e| matches!(e, StreamEvent::Error(_)));
        assert!(
            !has_error,
            "must not surface a mid-stream error after a clean re-open: {events:?}"
        );
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            text, "ok",
            "should deliver the re-opened response: {events:?}"
        );

        let _ = handle.join();
    }

    #[tokio::test]
    async fn midstream_reset_twice_before_any_event_reopens_until_success() {
        use std::io::Write;
        use std::net::TcpListener;

        // Connections #1 and #2 both drop before any event; #3 serves a valid
        // body. A single reopen would surface an error after #2 — the provider
        // must reopen twice and deliver only #3's response.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                read_http_request(&mut s);
                s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .unwrap();
                s.flush().unwrap();
                drop(s);
            }
            let (mut s3, _) = listener.accept().unwrap();
            read_http_request(&mut s3);
            let body = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
            s3.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}")
                    .as_bytes(),
            )
            .unwrap();
            s3.flush().unwrap();
            drop(s3);
        });

        let mut cfg = AnthropicConfig::new("k", format!("http://127.0.0.1:{port}"), "claude-test");
        cfg.retry.base_delay = std::time::Duration::from_millis(1);
        cfg.retry.max_delay = std::time::Duration::from_millis(2);
        let provider = AnthropicProvider::new(cfg).unwrap();

        let stream = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .expect("open should succeed");
        let events: Vec<StreamEvent> = stream.collect().await;

        assert!(
            !events.iter().any(|e| matches!(e, StreamEvent::Error(_))),
            "two pre-event resets must be ridden through transparently: {events:?}"
        );
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            text, "ok",
            "should deliver the third (successful) response: {events:?}"
        );

        let _ = handle.join();
    }

    /// Capture the first request's head, drain its body, then answer 200 + close so
    /// `chat_stream` resolves and the stream ends on EOF (provider-agnostic).
    fn capture_then_ok(
        port_back: std::sync::mpsc::Sender<u16>,
    ) -> (
        std::sync::Arc<std::sync::Mutex<String>>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        port_back
            .send(listener.local_addr().unwrap().port())
            .unwrap();
        let captured = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let cap = captured.clone();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                let n = match s.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            *cap.lock().unwrap() = String::from_utf8_lossy(&buf)
                .split("\r\n\r\n")
                .next()
                .unwrap_or("")
                .to_string();
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            let _ = s.flush();
            drop(s);
        });
        (captured, handle)
    }

    /// OpenCode serves some models on its Anthropic-format `/messages`; those
    /// requests carry `x-opencode-session` like the OpenAI-format ones, bound to a
    /// session or not. Nowhere else: another Anthropic-compatible host never sees it.
    #[test]
    fn an_opencode_request_carries_its_session_header() {
        let client = reqwest::Client::new();
        let headers = |url: &str, sess: &str| {
            with_session_headers(client.post(url), url, sess)
                .build()
                .expect("request must build")
                .headers()
                .clone()
        };
        let of = |h: &reqwest::header::HeaderMap, name: &str| {
            h.get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };

        let opencode = headers("https://opencode.ai/zen/go/v1/messages", "sess-1");
        assert_eq!(
            of(&opencode, "x-opencode-session").as_deref(),
            Some("sess-1")
        );
        assert_eq!(
            of(&opencode, "x-atomcode-session-id").as_deref(),
            Some("sess-1")
        );

        let other = headers("https://api.anthropic.com/v1/messages", "sess-1");
        assert_eq!(of(&other, "x-opencode-session"), None);
        assert_eq!(
            of(&other, "x-atomcode-session-id").as_deref(),
            Some("sess-1")
        );

        // No session bound: OpenCode still gets its header (a per-process id),
        // but the gateway-affinity header stays off — nothing to pin to.
        let unbound = headers("https://opencode.ai/zen/go/v1/messages", "");
        assert!(of(&unbound, "x-opencode-session").is_some());
        assert_eq!(of(&unbound, "x-atomcode-session-id"), None);
    }

    #[tokio::test]
    async fn forwards_session_id_and_product_ua_alongside_anthropic_auth() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (captured, handle) = capture_then_ok(tx);
        let port = rx.recv().unwrap();

        let mut cfg = AnthropicConfig::new("ak", format!("http://127.0.0.1:{port}"), "claude-test");
        cfg.user_agent = Some("atomcode/9.9.9".to_string());
        let provider = AnthropicProvider::new(cfg).unwrap();
        provider.bind_session_id("sess-anthropic");
        let stream = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .expect("open should succeed");
        let _: Vec<StreamEvent> = stream.collect().await;
        let _ = handle.join();

        let head = captured.lock().unwrap().to_lowercase();
        assert!(
            head.contains("x-api-key: ak"),
            "anthropic auth must remain: {head}"
        );
        assert!(
            head.contains("x-atomcode-session-id: sess-anthropic"),
            "session header must be forwarded: {head}"
        );
        assert!(
            head.contains("user-agent: atomcode/9.9.9"),
            "product UA must be sent: {head}"
        );
    }
}
