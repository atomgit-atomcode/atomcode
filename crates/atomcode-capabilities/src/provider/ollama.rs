//! Ollama native `/api/chat` `LlmProvider` adapter (local models via the Ollama daemon).
//!
//! Sibling of [`openai_compat`](super::openai_compat) and [`anthropic`](super::anthropic)
//! — same seam, a third wire. Design notes (grounded in the kernel contract):
//!   - Ollama's stream is NDJSON — one COMPLETE JSON object per line (no `data:` SSE
//!     framing, no `[DONE]` sentinel) — so this has its own [`OllamaNdjsonDecoder`].
//!   - `system` is a message ROLE (not a top-level field). Tool RESULTS are `role:"tool"`
//!     messages. Assistant `tool_calls[].function.arguments` is a JSON OBJECT (not a
//!     string), and Ollama tool calls carry NO id — the decoder SYNTHESIZES a stable id
//!     so the kernel can pair the call with its result; the id stays internal (never sent
//!     back, since a tool result is matched by ORDER on the wire).
//!   - Tool calls arrive WHOLE in a single chunk (Ollama does not fragment them), so the
//!     decoder emits [`StreamEvent::ToolCall`] directly (no buffering).
//!   - THINKING (`message.thinking`, for thinking models) is PLAIN TEXT with no signature
//!     — like the OpenAI `reasoning_content` path — so it maps to
//!     [`StreamEvent::Reasoning`] only (never `ReasoningSignature`).
//!   - Usage is on the final `done:true` line (`prompt_eval_count` / `eval_count`); auth
//!     is typically NONE (local), with an OPTIONAL bearer for a fronting proxy.
//!   - PREFIX BYTE-STABILITY: the body is built from a BTreeMap-backed `Map` with no
//!     timestamps/uuids, so the same `(messages, tools)` serialize identically.

use super::retry::{self, RetryPolicy};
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

/// Construction-time config for the Ollama native `/api/chat` adapter.
#[derive(Clone)]
pub struct OllamaConfig {
    /// OPTIONAL bearer token — Ollama itself needs none (local), but a fronting proxy
    /// might. Empty ⇒ no `Authorization` header.
    pub api_key: String,
    /// Daemon root (no path), e.g. `http://localhost:11434`. The adapter appends
    /// `/api/chat`.
    pub base_url: String,
    pub model: String,
    /// Whether user image arrays are emitted. Disabled profiles degrade to text.
    pub supports_vision: bool,
    pub context_window: u32,
    /// Output cap → `options.num_predict` when `ChatOptions::max_tokens` is `None`.
    /// `None` ⇒ let Ollama decide.
    pub max_tokens: Option<u32>,
    /// Runtime context window → `options.num_ctx`. `None` ⇒ OMIT the knob and let the
    /// daemon use its own default (`OLLAMA_CONTEXT_LENGTH`).
    ///
    /// DELIBERATELY separate from [`Self::context_window`]: that one is what the KERNEL
    /// divides by when deciding to compact, and it always carries a fallback value.
    /// Sending that fallback as `num_ctx` would FORCE the daemon down to it — a host
    /// whose server is configured for 32k would silently drop to the 8k fallback. So
    /// only a window the caller actually KNOWS (user-configured, or read back from
    /// `/api/ps`) belongs here; anything else must leave the daemon's default alone.
    ///
    /// Why pinning it matters when the caller does know: Ollama does NOT reject an
    /// over-long prompt, it TRUNCATES silently — no error, so the kernel's
    /// context-overflow ladder never fires and the model just loses the head of the
    /// conversation. Pinning `num_ctx` makes the declared window the real one.
    pub num_ctx: Option<u32>,
    /// Enable thinking (`think: true`) for thinking-capable models. A per-call
    /// `reasoning_effort` overrides this with a level string (`think: "high"`).
    pub think: bool,
    /// Inter-token stream-idle watchdog (after the first content of a stream).
    pub idle_timeout: Duration,
    /// FIRST-content (prefill) watchdog: no content for this long BEFORE the
    /// first content of a (re)opened stream ⇒ terminal error. Separate from (and ≥)
    /// `idle_timeout`; wired from the coding-layer `first_token_timeout`.
    pub first_token_timeout: Duration,
    pub connect_timeout: Duration,
    pub retry: RetryPolicy,
    /// User-Agent sent on every request. `None` ⇒ [`super::DEFAULT_USER_AGENT`]; the
    /// driver injects `atomcode/<version>` for gateway attribution.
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

impl OllamaConfig {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        let model = model.into();
        Self {
            api_key: String::new(),
            base_url: base_url.into(),
            supports_vision: super::model_suggests_vision(&model),
            model,
            context_window: 8_192,
            max_tokens: None,
            num_ctx: None,
            think: false,
            idle_timeout: super::default_stream_timeout(),
            first_token_timeout: super::default_first_token_timeout(),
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

pub struct OllamaProvider {
    cfg: OllamaConfig,
    client: std::sync::Arc<super::openai_compat::SwappableClient>,
    url: String,
    /// Stable per-conversation id bound ONCE by the kernel; see the field on
    /// `OpenAiCompatProvider`. `OnceLock` — constant for the provider's life.
    /// Forwarded as `x-atomcode-session-id`. Unset ⇒ omitted.
    session_id: std::sync::OnceLock<String>,
}

impl OllamaProvider {
    pub fn new(cfg: OllamaConfig) -> Result<Self, ProviderError> {
        let custom_headers = !cfg.headers.is_empty();
        let connect_timeout = cfg.connect_timeout;
        let user_agent = cfg.user_agent.clone();
        let skip_tls_verify = cfg.skip_tls_verify;
        let client = std::sync::Arc::new(super::openai_compat::SwappableClient::new_with_proxy(
            false,
            move |_, proxy| {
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
            },
        )?);
        let url = format!("{}/api/chat", cfg.base_url.trim_end_matches('/'));
        Ok(Self {
            cfg,
            client,
            url,
            session_id: std::sync::OnceLock::new(),
        })
    }
}

#[async_trait]
impl LlmProvider for OllamaProvider {
    fn model_name(&self) -> &str {
        &self.cfg.model
    }

    fn context_window(&self) -> u32 {
        self.cfg.context_window
    }

    fn default_max_output_tokens(&self) -> Option<u32> {
        self.cfg.max_tokens
    }

    /// The same flag `format_messages_with_vision` gates the `images` array on.
    fn supports_vision(&self) -> bool {
        self.cfg.supports_vision
    }

    fn effort_levels(&self) -> Vec<String> {
        self.cfg.effort_levels.clone()
    }

    /// Prior thinking is never put back into a request message.
    fn replays_reasoning(&self) -> bool {
        false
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
        let body = build_request_body(&self.cfg.model, messages, tools, options, &self.cfg);
        super::record_request_diagnostics(
            self.cfg.wire_dump_dir.as_deref(),
            &self.cfg.model,
            &body,
        );

        // Open the stream. A hard failure here returns `Err` so the kernel's
        // agent-layer open retry still applies.
        let policy = retry::policy_for_call(&self.cfg.retry, options);
        let caller_recovers = options.request_recovery.is_some();
        let client = self.client.clone();
        let url = self.url.clone();
        let api_key = self.cfg.api_key.clone();
        let headers = self.cfg.headers.clone();
        // Snapshot the session id once; reused across the open and any mid-stream reopen.
        let session_id = self.session_id.get().cloned().unwrap_or_default();
        let idle = self.cfg.idle_timeout;
        let first_token = self.cfg.first_token_timeout;
        let rate_limit_retry_owner = options.rate_limit_retry_owner;
        let resp = open_stream(
            &client,
            &url,
            &body,
            &api_key,
            &headers,
            &session_id,
            &policy,
            rate_limit_retry_owner,
            first_token,
        )
        .await?;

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
                let mut dec = OllamaNdjsonDecoder::new();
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
                            if !emitted_replay_sensitive && stream_attempt < max_stream_attempts {
                                reconnect_attempts += 1;
                                // Brief, esc-interruptible backoff before reopening so an
                                // immediate retry does not slam a gateway resetting under load.
                                tokio::time::sleep(retry::compute_backoff(stream_attempt, &policy)).await;
                                if let Ok(fresh) = open_stream(&client, &url, &body, &api_key, &headers, &session_id, &policy, rate_limit_retry_owner, first_token).await {
                                    stream_attempt += 1;
                                    resp = fresh;
                                    continue 'reopen;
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

/// Open one `/api/chat` stream, retrying the OPEN (transient status / transport)
/// per `policy`. Shared by the initial open and the mid-stream re-open.
async fn open_stream(
    client: &super::openai_compat::SwappableClient,
    url: &str,
    body: &Value,
    api_key: &str,
    headers: &atomcode_config::provider_headers::ProviderHeaders,
    session_id: &str,
    policy: &RetryPolicy,
    rate_limit_retry_owner: atomcode_kernel::provider::RateLimitRetryOwner,
    first_token: Duration,
) -> Result<reqwest::Response, ProviderError> {
    let mut attempt = 1u32;
    let mut certificates_reread = false;
    loop {
        let http = client.for_request().await?;
        let mut req = http.post(url).json(body);
        if !api_key.is_empty() {
            req = req.bearer_auth(api_key);
        }
        // Stable session id → gateway prefix-cache affinity. Empty ⇒ omitted.
        if !session_id.is_empty() {
            req = req.header("x-atomcode-session-id", session_id);
        }
        req = super::apply_account_headers(req, headers)?;
        // The headers come with the first token, so loading a model counts as prefill
        // and has its time; a server that never answers was waited on for good. Not
        // sent again from here: that would start the loading over.
        let Ok(sent) = tokio::time::timeout(first_token, req.send()).await else {
            return Err(ProviderError {
                retryable: true,
                message: retry::headers_late_message(first_token),
                code: Some(atomcode_kernel::stream::OPEN_TIMEOUT_CODE.to_string()),
                ..Default::default()
            });
        };
        match sent {
            Ok(resp) => {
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
                    let text = headers.redact(&resp.text().await.unwrap_or_default());
                    // Ollama errors are `{"error":"..."}` (a STRING).
                    let detail = serde_json::from_str::<Value>(&text)
                        .ok()
                        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(truncate_msg))
                        .unwrap_or_else(|| truncate_msg(&text));
                    return Err(ProviderError {
                        retryable: retry::is_retryable_status(code),
                        message: super::friendly_http_error(code, &detail),
                        http_status: Some(code),
                        code: None,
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

/// Map kernel `Message`s onto Ollama `messages[]`. `system` is a ROLE here; tool results
/// are `role:"tool"`; assistant `tool_calls[].function.arguments` is an OBJECT.
#[cfg(test)]
fn format_messages(messages: &[Message]) -> Vec<Value> {
    format_messages_with_vision(messages, true)
}

fn format_messages_with_vision(messages: &[Message], supports_vision: bool) -> Vec<Value> {
    let mut out = Vec::with_capacity(messages.len());
    for m in messages {
        match m.role {
            // Coalesce consecutive system messages into ONE wire entry — many chat
            // templates accept only a single system message.
            Role::System => super::push_system_coalesced(&mut out, &m.text),
            Role::User => {
                let mut obj = Map::new();
                obj.insert("role".into(), json!("user"));
                obj.insert("content".into(), json!(m.text));
                // Ollama images are BARE base64 strings (no data: URL prefix).
                let imgs: Vec<Value> = if supports_vision {
                    m.images
                        .iter()
                        .filter(|i| !i.data.is_empty())
                        .map(|i| json!(i.data))
                        .collect()
                } else {
                    Vec::new()
                };
                if !imgs.is_empty() {
                    obj.insert("images".into(), json!(imgs));
                }
                out.push(Value::Object(obj));
            }
            Role::Assistant => {
                let mut obj = Map::new();
                obj.insert("role".into(), json!("assistant"));
                obj.insert("content".into(), json!(m.text));
                if !m.tool_calls.is_empty() {
                    let tcs: Vec<Value> = m
                        .tool_calls
                        .iter()
                        .map(|tc| {
                            // arguments → OBJECT (parse the raw-string args; fallback {}).
                            let args: Value = serde_json::from_str(tc.arguments.trim())
                                .ok()
                                .filter(Value::is_object)
                                .unwrap_or_else(|| json!({}));
                            json!({ "function": { "name": tc.name, "arguments": args } })
                        })
                        .collect();
                    obj.insert("tool_calls".into(), json!(tcs));
                }
                out.push(Value::Object(obj));
            }
            Role::Tool => {
                // Tool RESULT. Ollama matches by ORDER (no tool_call_id on the wire).
                out.push(json!({ "role": "tool", "content": m.text }));
            }
        }
    }
    out
}

/// Build the `/api/chat` request body. Deterministic (BTreeMap-backed `Map`).
fn build_request_body(
    model: &str,
    messages: &[Message],
    tools: &[ToolDef],
    options: &ChatOptions,
    cfg: &OllamaConfig,
) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert(
        "messages".into(),
        json!(format_messages_with_vision(messages, cfg.supports_vision)),
    );
    body.insert("stream".into(), json!(true));

    // `options` sub-object — only inserted if it has at least one knob.
    let mut opts = Map::new();
    if let Some(t) = options.temperature {
        opts.insert("temperature".into(), json!(t));
    }
    if let Some(mt) = options.max_tokens.or(cfg.max_tokens) {
        opts.insert("num_predict".into(), json!(mt));
    }
    // Pin the runtime window ONLY when the caller knows it; see `OllamaConfig::num_ctx`.
    if let Some(n) = cfg.num_ctx {
        opts.insert("num_ctx".into(), json!(n));
    }
    if !opts.is_empty() {
        body.insert("options".into(), Value::Object(opts));
    }

    // Thinking: a per-call effort level wins (`think:"high"`), else the cfg flag
    // (`think:true`). `tool_choice` has no Ollama equivalent — ignored.
    let _ = ToolChoice::Auto;
    if options.prefer_no_thinking {
        // GPT-OSS exposes levels only, even when no catalog is configured.
        let name = model
            .rsplit('/')
            .next()
            .unwrap_or(model)
            .to_ascii_lowercase();
        let value = if name.split([':', '-']).take(2).eq(["gpt", "oss"]) {
            json!("low")
        } else if !cfg.effort_levels.is_empty() {
            options
                .reasoning_effort
                .map_or(json!(false), |e| json!(effort_str(e)))
        } else {
            json!(false)
        };
        body.insert("think".into(), value);
    } else if let Some(effort) = options.reasoning_effort {
        body.insert("think".into(), json!(effort_str(effort)));
    } else if cfg.think {
        body.insert("think".into(), json!(true));
    }

    if !tools.is_empty() {
        // OpenAI-style tool definitions.
        let t: Vec<Value> = tools
            .iter()
            .map(|td| {
                json!({
                    "type": "function",
                    "function": { "name": td.name, "description": td.description, "parameters": td.parameters }
                })
            })
            .collect();
        body.insert("tools".into(), json!(t));
    }
    Value::Object(body)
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

// ---------------------------------------------------------------------------
// NDJSON decoding (unit-testable, no network)
// ---------------------------------------------------------------------------

/// Upper bound on one NDJSON line, and on the unterminated tail kept between
/// chunks. Same defensive limit as `openai_compat::MAX_SSE_LINE_BYTES`: an
/// endpoint that never sends `\n` must not grow [`OllamaNdjsonDecoder::buf`]
/// until the process is OOM-killed.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Stateful NDJSON decoder. Feed raw byte chunks; get whole kernel `StreamEvent`s. Each
/// complete line is one JSON object; tool calls arrive whole (no buffering needed).
struct OllamaNdjsonDecoder {
    buf: Vec<u8>,
    tool_index: u32,
    truncated: bool,
    done: bool,
    /// Whether any line carried a `message`.
    saw_reply: bool,
    /// A model served here without think-parsing writes its reasoning into
    /// `content` as `<think>…</think>` — Ollama's own `thinking` field below is
    /// the parsed path, and this is the unparsed one. Per decoder, so an
    /// unclosed block cannot reach the next response.
    think: super::reasoning::InlineThink,
    /// Largest one line (or its unterminated tail) may grow before the decoder
    /// refuses the stream. See [`MAX_LINE_BYTES`].
    max_line_bytes: usize,
}

impl OllamaNdjsonDecoder {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            tool_index: 0,
            truncated: false,
            done: false,
            saw_reply: false,
            think: super::reasoning::InlineThink::new(),
            max_line_bytes: MAX_LINE_BYTES,
        }
    }

    /// Feed a chunk of raw bytes; return any complete `StreamEvent`s produced.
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
                let text = text.trim();
                if !text.is_empty() {
                    self.process_line(text, &mut out);
                }
            } else {
                self.buf.extend_from_slice(part);
                let mut line = std::mem::take(&mut self.buf);
                let text = String::from_utf8_lossy(&line);
                let text = text.trim();
                if !text.is_empty() {
                    self.process_line(text, &mut out);
                }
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

    /// Refuse a line the endpoint never terminated (or sent longer than the
    /// cap) instead of growing `buf` without bound. The stream is terminal:
    /// there is no safe point to resume a line whose start was dropped.
    fn line_too_large(&mut self) -> Vec<StreamEvent> {
        if self.done {
            return Vec::new();
        }
        self.done = true;
        self.buf = Vec::new();
        // Never silently dropped: a refused line is traced so a provider that
        // batched its NDJSON stays distinguishable from a transport truncation.
        tracing::warn!(
            error_origin = "ndjson_line_too_large",
            "provider stream diagnostic"
        );
        vec![StreamEvent::Error(ProviderError {
            retryable: false,
            message: format!(
                "provider stream line exceeded the {}-byte limit; the response was \
                 refused instead of buffering it without bound",
                self.max_line_bytes
            ),
            http_status: None,
            code: Some("ndjson_line_too_large".into()),
            retry_after_secs: None,
        })]
    }

    /// Test-only override for the line cap, so the boundary can be exercised
    /// without allocating a production-sized (16 MiB) line.
    #[cfg(test)]
    fn with_line_cap(mut self, cap: usize) -> Self {
        self.max_line_bytes = cap;
        self
    }

    /// Stream EOF. Without a final `done:true` line whatever came is a part of the
    /// reply; a stream that carried nothing is an empty one, which has its own recovery.
    fn finish(&mut self) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if !self.done {
            // `feed` keeps the tail at or below `max_line_bytes`, and a tail
            // above it was refused there, so there is nothing to reject here.
            out.extend(self.held_back());
            out.push(if self.saw_reply {
                StreamEvent::Error(retry::ended_unfinished("done"))
            } else {
                StreamEvent::Done {
                    truncated: self.truncated,
                }
            });
            self.done = true;
        }
        out
    }

    /// Whatever the stripper is still holding, on the way out.
    ///
    /// Both ways a stream ends go through here: a `done:true` line and a
    /// transport EOF. An unclosed `<think>` means the block never ended, and
    /// showing nothing at all would be worse than showing it as thinking.
    fn held_back(&mut self) -> Vec<StreamEvent> {
        let held = self.think.flush();
        let mut out = Vec::new();
        if !held.visible.is_empty() {
            out.push(StreamEvent::TextDelta(held.visible));
        }
        if !held.reasoning.is_empty() {
            out.push(StreamEvent::Reasoning(held.reasoning));
        }
        out
    }

    fn process_line(&mut self, line: &str, out: &mut Vec<StreamEvent>) {
        let v: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return,
        };
        // A streamed error line: `{"error":"..."}`.
        if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
            out.push(StreamEvent::Error(ProviderError {
                retryable: false,
                message: format!("provider error: {}", truncate_msg(err)),
                http_status: None,
                code: None,
                retry_after_secs: None, // mid-stream error: no response headers
            }));
            self.done = true;
            return;
        }
        if let Some(msg) = v.get("message") {
            self.saw_reply = true;
            if let Some(c) = msg.get("content").and_then(|c| c.as_str()) {
                if !c.is_empty() {
                    let split = self.think.feed(c);
                    if !split.visible.is_empty() {
                        out.push(StreamEvent::TextDelta(split.visible));
                    }
                    if !split.reasoning.is_empty() {
                        out.push(StreamEvent::Reasoning(split.reasoning));
                    }
                }
            }
            // Thinking models: plain-text reasoning, no signature.
            if let Some(t) = msg.get("thinking").and_then(|t| t.as_str()) {
                if !t.is_empty() {
                    out.push(StreamEvent::Reasoning(t.to_string()));
                }
            }
            if let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) {
                for tc in tcs {
                    let f = tc.get("function");
                    let name = f
                        .and_then(|f| f.get("name"))
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .to_string();
                    // arguments is an OBJECT → serialize to the kernel's raw-string form.
                    let args = f
                        .and_then(|f| f.get("arguments"))
                        .map(|a| serde_json::to_string(a).unwrap_or_else(|_| "{}".into()))
                        .unwrap_or_else(|| "{}".into());
                    // Ollama tool calls carry NO id; synthesize a stable one so the kernel
                    // can pair the call with its result (id stays internal).
                    let id = format!("ollama_call_{}", self.tool_index);
                    self.tool_index += 1;
                    out.push(StreamEvent::ToolCall(ToolCall {
                        id,
                        name,
                        arguments: args,
                    }));
                }
            }
        }
        if v.get("done").and_then(|d| d.as_bool()).unwrap_or(false) {
            if v.get("done_reason").and_then(|r| r.as_str()) == Some("length") {
                self.truncated = true;
            }
            let prompt = v
                .get("prompt_eval_count")
                .and_then(|n| n.as_u64())
                .unwrap_or(0) as u32;
            let completion = v.get("eval_count").and_then(|n| n.as_u64()).unwrap_or(0) as u32;
            if prompt > 0 || completion > 0 {
                out.push(StreamEvent::Usage(TokenUsage {
                    prompt,
                    completion,
                    cached: 0,
                }));
            }
            out.extend(self.held_back());
            out.push(StreamEvent::Done {
                truncated: self.truncated,
            });
            self.done = true;
        }
    }
}

// ---------------------------------------------------------------------------
// Tests (deterministic, no network)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::message::ImageContent;

    fn cfg() -> OllamaConfig {
        OllamaConfig::new("http://localhost:11434", "qwen3")
    }

    // ---- request building ----

    #[test]
    fn roles_map_with_object_tool_args_and_tool_role() {
        let msgs = vec![
            Message::system("sys"),
            Message::user("hi"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "x".into(),
                    name: "read".into(),
                    arguments: "{\"p\":\"a\"}".into(),
                }],
            ),
            Message::tool_result("x", "body", false),
        ];
        let out = format_messages(&msgs);
        assert_eq!(out[0], json!({"role":"system","content":"sys"}));
        assert_eq!(out[1], json!({"role":"user","content":"hi"}));
        // assistant tool_calls: arguments is an OBJECT, no id on the wire.
        assert_eq!(
            out[2],
            json!({"role":"assistant","content":"","tool_calls":[{"function":{"name":"read","arguments":{"p":"a"}}}]})
        );
        // tool result → role tool (no tool_call_id on the wire; matched by order).
        assert_eq!(out[3], json!({"role":"tool","content":"body"}));
    }

    #[test]
    fn coalesces_consecutive_system_messages_into_one() {
        // persona + memory.md as two leading System messages must merge into ONE wire
        // system entry — many chat templates accept only a single system message.
        let msgs = vec![
            Message::system("persona"),
            Message::system("MEMORY\n- fact"),
            Message::user("hi"),
        ];
        let out = format_messages(&msgs);
        assert_eq!(
            out.iter().filter(|v| v["role"] == "system").count(),
            1,
            "{out:?}"
        );
        assert_eq!(
            out[0],
            json!({"role":"system","content":"persona\n\nMEMORY\n- fact"})
        );
        assert_eq!(out[1], json!({"role":"user","content":"hi"}));
    }

    #[test]
    fn user_images_are_bare_base64_array() {
        let m = Message::user_with_images(
            "look",
            vec![ImageContent {
                media_type: "image/png".into(),
                data: "QUJD".into(),
            }],
        );
        let out = format_messages(&[m]);
        assert_eq!(
            out[0],
            json!({"role":"user","content":"look","images":["QUJD"]})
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
        let out = format_messages_with_vision(&[m], false);
        assert_eq!(out[0], json!({"role":"user","content":"look"}));
    }

    #[test]
    fn a_picture_is_sent_to_the_local_models_known_to_read_pictures() {
        let picture = Message::user_with_images(
            "look",
            vec![ImageContent {
                media_type: "image/png".into(),
                data: "QUJD".into(),
            }],
        );
        for (model, sent) in [
            ("gemma3:12b", true),
            ("qwen2.5vl:7b", true),
            ("llama4:scout", true),
            ("gemma3:1b", false),
            ("qwen3:32b", false),
        ] {
            let body = build_request_body(
                model,
                std::slice::from_ref(&picture),
                &[],
                &ChatOptions::default(),
                &OllamaConfig::new("http://localhost:11434", model),
            );
            let images = body["messages"][0].get("images");
            assert_eq!(images, sent.then(|| json!(["QUJD"])).as_ref(), "{model}");
        }
    }

    #[test]
    fn body_basics_options_tools_and_think() {
        let mut c = cfg();
        c.think = true;
        let opts = ChatOptions {
            temperature: Some(0.5),
            max_tokens: Some(128),
            ..Default::default()
        };
        let tools = vec![ToolDef {
            name: "read".into(),
            description: "d".into(),
            parameters: json!({"type":"object"}),
        }];
        let body = build_request_body("qwen3", &[Message::user("hi")], &tools, &opts, &c);
        assert_eq!(body["model"], "qwen3");
        assert_eq!(body["stream"], true);
        assert_eq!(body["options"]["temperature"], 0.5);
        assert_eq!(body["options"]["num_predict"].as_u64(), Some(128));
        assert_eq!(body["think"], true, "cfg.think → think:true");
        // OpenAI-style tool definition.
        assert_eq!(
            body["tools"][0],
            json!({"type":"function","function":{"name":"read","description":"d","parameters":{"type":"object"}}})
        );
    }

    /// `num_ctx` is only sent when the caller pinned a window; otherwise the daemon's
    /// own default must survive untouched (sending our fallback would SHRINK it).
    #[test]
    fn body_sends_num_ctx_only_when_pinned() {
        let mut cfg = OllamaConfig::new("http://h", "m");
        let msgs = [Message::user("hi")];
        let body = build_request_body("m", &msgs, &[], &ChatOptions::default(), &cfg);
        assert!(
            body.get("options").and_then(|o| o.get("num_ctx")).is_none(),
            "unpinned ⇒ no num_ctx"
        );

        cfg.num_ctx = Some(32_768);
        let body = build_request_body("m", &msgs, &[], &ChatOptions::default(), &cfg);
        assert_eq!(body["options"]["num_ctx"].as_u64(), Some(32_768));
    }

    #[test]
    fn body_omits_empty_options_and_tools_and_think() {
        let body = build_request_body(
            "qwen3",
            &[Message::user("hi")],
            &[],
            &ChatOptions::default(),
            &cfg(),
        );
        assert!(
            body.get("options").is_none(),
            "no options knobs → omit options"
        );
        assert!(body.get("tools").is_none(), "empty tools omitted");
        assert!(body.get("think").is_none(), "think off by default");
    }

    #[test]
    fn gpt_oss_needs_a_level_even_without_a_catalog() {
        let opts = ChatOptions {
            prefer_no_thinking: true,
            ..Default::default()
        };
        for model in ["gpt-oss", "gpt-oss:20b", "library/gpt-oss:120b"] {
            assert_eq!(
                build_request_body(model, &[], &[], &opts, &cfg())["think"],
                "low"
            );
        }
    }

    #[test]
    fn no_thinking_overrides_both_level_and_config() {
        let mut c = cfg();
        c.think = true;
        let opts = ChatOptions {
            prefer_no_thinking: true,
            reasoning_effort: Some(ReasoningEffort::Low),
            ..Default::default()
        };
        assert_eq!(
            build_request_body("qwen3", &[], &[], &opts, &c)["think"],
            false
        );
    }

    #[test]
    fn reasoning_effort_maps_to_think_level() {
        let opts = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::High),
            ..Default::default()
        };
        let body = build_request_body("qwen3", &[Message::user("hi")], &[], &opts, &cfg());
        assert_eq!(
            body["think"], "high",
            "per-call effort → think level string"
        );
    }

    #[test]
    fn body_serialization_is_deterministic() {
        let opts = ChatOptions {
            temperature: Some(0.7),
            max_tokens: Some(64),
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
        let first =
            serde_json::to_string(&build_request_body("qwen3", &msgs, &tools, &opts, &cfg()))
                .unwrap();
        for _ in 0..100 {
            let again =
                serde_json::to_string(&build_request_body("qwen3", &msgs, &tools, &opts, &cfg()))
                    .unwrap();
            assert_eq!(
                first, again,
                "request body serialization must be deterministic"
            );
        }
    }

    // ---- NDJSON decoding ----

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

    fn nd(v: Value) -> String {
        format!("{v}\n")
    }

    /// A model served without think-parsing writes its reasoning into
    /// `content`. It must come out of the reasoning channel all the same —
    /// otherwise the tags are simply printed in the middle of the answer.
    ///
    /// Judged through the decoder, not through `InlineThink`: the stripper has
    /// its own tests, and those stay green whether or not this adapter ever
    /// calls it.
    #[test]
    fn a_think_block_in_content_arrives_as_reasoning() {
        let mut d = OllamaNdjsonDecoder::new();
        let mut ev = Vec::new();
        // Split mid-tag, the way a stream really arrives.
        for chunk in ["<think>weigh", "ing it up</th", "ink>the answer"] {
            ev.extend(d.feed(
                nd(json!({"message":{"role":"assistant","content":chunk},"done":false})).as_bytes(),
            ));
        }
        ev.extend(
            d.feed(nd(json!({"message":{"role":"assistant","content":""},"done":true})).as_bytes()),
        );
        // Not an exact event sequence: reasoning streams out a delta per chunk,
        // and how the chunks fall is the network's business, not this
        // judgement's. What matters is which channel each part came out of.
        assert!(
            !kinds(&ev).contains(&"malformed"),
            "nothing was mangled: {ev:?}"
        );
        let said: String = ev
            .iter()
            .filter_map(|e| match e {
                StreamEvent::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        let thought: String = ev
            .iter()
            .filter_map(|e| match e {
                StreamEvent::Reasoning(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, "the answer", "no tags reach the answer");
        assert_eq!(thought, "weighing it up", "and the thinking is kept");
    }

    #[test]
    fn ndjson_content_then_thinking_then_usage_done() {
        let mut d = OllamaNdjsonDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(
            nd(json!({"message":{"role":"assistant","thinking":"hmm"},"done":false})).as_bytes(),
        ));
        ev.extend(d.feed(
            nd(json!({"message":{"role":"assistant","content":"Hel"},"done":false})).as_bytes(),
        ));
        ev.extend(d.feed(
            nd(json!({"message":{"role":"assistant","content":"lo"},"done":false})).as_bytes(),
        ));
        ev.extend(d.feed(nd(json!({"message":{"role":"assistant","content":""},"done":true,"prompt_eval_count":7,"eval_count":2})).as_bytes()));
        assert_eq!(kinds(&ev), vec!["reason", "text", "text", "usage", "done"]);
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
        assert_eq!(u.prompt, 7);
        assert_eq!(u.completion, 2);
        assert!(matches!(
            ev.last().unwrap(),
            StreamEvent::Done { truncated: false }
        ));
    }

    // ---- line cap (untrusted provider input) ----

    #[test]
    fn ndjson_complete_line_over_cap_is_refused() {
        let mut d = OllamaNdjsonDecoder::new().with_line_cap(32);
        let mut chunk = vec![b'x'; 33];
        chunk.push(b'\n');
        let ev = d.feed(&chunk);
        assert!(
            matches!(
                ev.last(),
                Some(StreamEvent::Error(e)) if e.code.as_deref() == Some("ndjson_line_too_large")
            ),
            "{ev:?}"
        );
        assert!(d.finish().is_empty());
        assert!(d.feed(b"{}\n").is_empty());
    }

    #[test]
    fn ndjson_unterminated_line_over_cap_is_refused() {
        let mut d = OllamaNdjsonDecoder::new().with_line_cap(32);
        assert!(d.feed(b"{\"message\":").is_empty());
        let mut ev = Vec::new();
        for _ in 0..4 {
            ev.extend(d.feed(&[b'x'; 10]));
        }
        assert!(
            matches!(
                ev.last(),
                Some(StreamEvent::Error(e)) if e.code.as_deref() == Some("ndjson_line_too_large")
            ),
            "{ev:?}"
        );
    }

    #[test]
    fn ndjson_fragmented_line_over_cap_is_refused() {
        // The cap covers the WHOLE line: a tail already held in `buf` plus this
        // chunk is refused even though this chunk alone stays under the cap.
        let mut d = OllamaNdjsonDecoder::new().with_line_cap(32);
        assert!(d.feed(&[b'x'; 20]).is_empty());
        let mut chunk = vec![b'x'; 20];
        chunk.push(b'\n');
        let ev = d.feed(&chunk);
        assert!(
            matches!(
                ev.last(),
                Some(StreamEvent::Error(e)) if e.code.as_deref() == Some("ndjson_line_too_large")
            ),
            "{ev:?}"
        );
        assert!(d.finish().is_empty());
    }

    #[test]
    fn ndjson_line_exactly_at_cap_is_accepted() {
        // The check refuses a line LONGER than the cap, not one equal to it.
        // Cover both sides of the boundary: a whole line that is exactly the
        // cap, and a held tail that fills the cap before its newline arrives.
        let body = nd(json!({"message":{"role":"assistant","content":"a"},"done":false}));
        let body = body.trim_end_matches('\n').to_string();
        let cap = body.len();

        // Whole line in one chunk: `part.len() == cap`, `buf` empty.
        let mut whole = OllamaNdjsonDecoder::new().with_line_cap(cap);
        let ev = whole.feed(format!("{body}\n").as_bytes());
        assert!(
            matches!(ev.last(), Some(StreamEvent::TextDelta(t)) if t == "a"),
            "{ev:?}"
        );

        // Tail fills the cap exactly (`rest.len() == cap`), then its newline
        // completes the line from a full buffer.
        let mut split = OllamaNdjsonDecoder::new().with_line_cap(cap);
        assert!(split.feed(body.as_bytes()).is_empty());
        let ev = split.feed(b"\n");
        assert!(
            matches!(ev.last(), Some(StreamEvent::TextDelta(t)) if t == "a"),
            "{ev:?}"
        );
    }

    #[test]
    fn ndjson_small_cap_keeps_fragmented_and_multi_line_chunks() {
        let one = nd(json!({"message":{"role":"assistant","content":"a"},"done":false}));
        let two = nd(json!({"message":{"role":"assistant","content":"b"},"done":false}));
        let payload = [one.as_bytes(), two.as_bytes()].concat();
        let cap = one.len() + two.len();
        let texts = |ev: &[StreamEvent]| -> String {
            ev.iter()
                .filter_map(|e| match e {
                    StreamEvent::TextDelta(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect()
        };

        let mut whole = OllamaNdjsonDecoder::new().with_line_cap(cap);
        let ev = whole.feed(&payload);
        let mut split = OllamaNdjsonDecoder::new().with_line_cap(cap);
        let mut split_ev = Vec::new();
        for chunk in payload.chunks(5) {
            split_ev.extend(split.feed(chunk));
        }
        assert_eq!(texts(&ev), "ab");
        assert_eq!(format!("{ev:?}"), format!("{split_ev:?}"));
    }

    #[test]
    fn ndjson_tool_call_emitted_whole_with_synth_id_and_string_args() {
        let mut d = OllamaNdjsonDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(nd(json!({"message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"get_weather","arguments":{"city":"Paris"}}}]},"done":false})).as_bytes()));
        ev.extend(d.feed(nd(json!({"message":{"role":"assistant","content":""},"done":true,"prompt_eval_count":3,"eval_count":1})).as_bytes()));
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
        assert_eq!(tc.name, "get_weather");
        assert_eq!(tc.id, "ollama_call_0", "synthesized stable id");
        // arguments serialized back to a string for the kernel; valid JSON.
        let parsed: Value = serde_json::from_str(&tc.arguments).unwrap();
        assert_eq!(parsed, json!({"city":"Paris"}));
    }

    #[test]
    fn ndjson_done_reason_length_sets_truncated() {
        let mut d = OllamaNdjsonDecoder::new();
        let ev = d.feed(nd(json!({"message":{"role":"assistant","content":"x"},"done":true,"done_reason":"length","eval_count":1})).as_bytes());
        assert!(matches!(
            ev.last().unwrap(),
            StreamEvent::Done { truncated: true }
        ));
    }

    #[test]
    fn ndjson_error_line_surfaces_and_terminates() {
        let mut d = OllamaNdjsonDecoder::new();
        let ev = d.feed(nd(json!({"error":"model 'nope' not found"})).as_bytes());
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
        assert!(e.message.contains("not found"));
        assert!(!e.retryable);
    }

    #[test]
    fn ndjson_byte_split_robust_and_utf8_safe() {
        let payload = format!(
            "{}{}",
            nd(json!({"message":{"role":"assistant","content":"héllo世界"},"done":false})),
            nd(json!({"message":{"role":"assistant","content":""},"done":true,"eval_count":1})),
        );
        let mut d1 = OllamaNdjsonDecoder::new();
        let whole = d1.feed(payload.as_bytes());
        let mut d2 = OllamaNdjsonDecoder::new();
        let mut split = Vec::new();
        for b in payload.as_bytes() {
            split.extend(d2.feed(&[*b]));
        }
        assert_eq!(format!("{whole:?}"), format!("{split:?}"));
        assert!(matches!(&whole[0], StreamEvent::TextDelta(s) if s == "héllo世界"));
    }

    #[test]
    fn a_reply_cut_before_done_is_not_a_finished_one() {
        let mut d = OllamaNdjsonDecoder::new();
        let mut ev = d.feed(
            nd(json!({"message":{"role":"assistant","content":"x"},"done":false})).as_bytes(),
        );
        ev.extend(d.finish());
        // Text came and `done` did not: a part of the reply, not the whole.
        assert!(
            matches!(
                ev.last(),
                Some(StreamEvent::Error(e))
                    if e.code.as_deref()
                        == Some(atomcode_kernel::stream::STREAM_TRANSPORT_INTERRUPTED_CODE)
            ),
            "{ev:?}"
        );
        let mut d = OllamaNdjsonDecoder::new();
        assert!(matches!(d.finish().last(), Some(StreamEvent::Done { .. })));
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

        // Connection #1 opens a chunked 200 then drops before any chunk; with
        // nothing delivered the provider must transparently re-open, and #2 serves
        // a valid NDJSON body.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let handle = std::thread::spawn(move || {
            let (mut s1, _) = listener.accept().unwrap();
            read_http_request(&mut s1);
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .unwrap();
            s1.flush().unwrap();
            drop(s1);

            let (mut s2, _) = listener.accept().unwrap();
            read_http_request(&mut s2);
            let body = "{\"message\":{\"role\":\"assistant\",\"content\":\"ok\"},\"done\":false}\n{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"eval_count\":1}\n";
            s2.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n{body}")
                    .as_bytes(),
            )
            .unwrap();
            s2.flush().unwrap();
            drop(s2);
        });

        let cfg = OllamaConfig::new(format!("http://127.0.0.1:{port}"), "llama-test");
        let provider = OllamaProvider::new(cfg).unwrap();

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

        // Connections #1 and #2 both drop before any chunk; #3 serves a valid
        // NDJSON body. A single reopen would surface an error after #2 — the
        // provider must reopen twice and deliver only #3's response.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                read_http_request(&mut s);
                s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .unwrap();
                s.flush().unwrap();
                drop(s);
            }
            let (mut s3, _) = listener.accept().unwrap();
            read_http_request(&mut s3);
            let body = "{\"message\":{\"role\":\"assistant\",\"content\":\"ok\"},\"done\":false}\n{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"eval_count\":1}\n";
            s3.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n{body}")
                    .as_bytes(),
            )
            .unwrap();
            s3.flush().unwrap();
            drop(s3);
        });

        let mut cfg = OllamaConfig::new(format!("http://127.0.0.1:{port}"), "llama-test");
        cfg.retry.base_delay = std::time::Duration::from_millis(1);
        cfg.retry.max_delay = std::time::Duration::from_millis(2);
        let provider = OllamaProvider::new(cfg).unwrap();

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

    /// Capture the first request's head, then answer 200 + close so `chat_stream`
    /// resolves and the stream ends on EOF.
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
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n");
            let _ = s.flush();
            drop(s);
        });
        (captured, handle)
    }

    /// The server takes the request and says nothing, not even headers.
    #[tokio::test]
    async fn a_server_that_never_answers_is_given_up_on() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = OllamaConfig::new(format!("http://{}", listener.local_addr().unwrap()), "m");
        cfg.first_token_timeout = Duration::from_millis(50);
        let provider = OllamaProvider::new(cfg).unwrap();
        let opened = tokio::time::timeout(
            Duration::from_secs(10),
            provider.chat_stream(&[Message::user("hi")], &[], &ChatOptions::default()),
        )
        .await
        .expect("the wait ends by itself");
        let error = opened.err().expect("nothing was answered");
        assert_eq!(
            error.code.as_deref(),
            Some(atomcode_kernel::stream::OPEN_TIMEOUT_CODE)
        );
        assert!(error.retryable);
    }

    #[tokio::test]
    async fn forwards_session_id_and_product_ua() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (captured, handle) = capture_then_ok(tx);
        let port = rx.recv().unwrap();

        let mut cfg = OllamaConfig::new(format!("http://127.0.0.1:{port}"), "llama-test");
        cfg.user_agent = Some("atomcode/9.9.9".to_string());
        let provider = OllamaProvider::new(cfg).unwrap();
        provider.bind_session_id("sess-ollama");
        let stream = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .expect("open should succeed");
        let _: Vec<StreamEvent> = stream.collect().await;
        let _ = handle.join();

        let head = captured.lock().unwrap().to_lowercase();
        assert!(
            head.contains("x-atomcode-session-id: sess-ollama"),
            "session header must be forwarded: {head}"
        );
        assert!(
            head.contains("user-agent: atomcode/9.9.9"),
            "product UA must be sent: {head}"
        );
    }
}
