//! OpenAI-compatible `LlmProvider` adapter (GLM / DeepSeek / any OpenAI-shaped
//! chat/completions endpoint).
//!
//! Design notes (grounded in the kernel contract):
//!   - The kernel `StreamEvent` has NO partial-tool-call variant, so this adapter
//!     BUFFERS `tool_calls[]` deltas per `index` and emits one whole
//!     [`StreamEvent::ToolCall`] at `finish_reason == "tool_calls"`.
//!   - Usage is LAST-WINS in the kernel: the adapter buffers the final `usage` chunk
//!     and emits exactly one [`StreamEvent::Usage`] near `Done`.
//!   - There is NO explicit cache field on this path (OpenAI-compatible caching is
//!     automatic), so prefix BYTE-STABILITY is the only cache lever — the request
//!     body is built from ordered `serde_json` literals (BTreeMap-backed `Map`, no
//!     `preserve_order`), with no timestamps/uuids, so the same `(messages, tools)`
//!     always serialize identically — given the same name for handed-back thinking,
//!     which changes once at most: when a provider first hears its server use
//!     vLLM's name (below).
//!   - The thinking round-trip is policy-driven ([`ReasoningPolicy`]): the kernel
//!     stores reasoning, this adapter decides Include/Preserve/Exclude, and hands it
//!     back under the name the server was heard streaming it under ([`ReasoningField`]).

use super::reasoning::{
    HeardReasoningField, ReasoningField, ReasoningPolicy, REASONING_PLACEHOLDER,
};
use super::retry::{self, RetryPolicy};
use super::sign::{RequestSigner, RequestSigningError};
use super::{tool_args_too_large_message, MAX_RESPONSE_TOOL_ARG_BYTES};
use async_trait::async_trait;
use atomcode_kernel::message::{Message, Role};
use atomcode_kernel::provider::{ChatOptions, LlmProvider, ReasoningEffort, ToolChoice};
use atomcode_kernel::stream::{ProviderError, StreamEvent, TokenUsage};
use atomcode_kernel::tool::{ToolCall, ToolDef};
use futures::stream::BoxStream;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::time::Duration;
use tracing::Instrument;

// ---------------------------------------------------------------------------
// OpenRouter app attribution
// ---------------------------------------------------------------------------

/// App-attribution headers sent to OpenRouter so real user traffic is credited
/// to a public "AtomCode" app entry on openrouter.ai (rankings / app page).
///
/// Per OpenRouter's documented app-attribution contract these are the ONLY two
/// header names it reads (https://openrouter.ai/docs/api-reference/overview):
///   - `HTTP-Referer` is the app's STABLE identifier (primary URL) — it creates
///     the app page and is how the request is matched to a listed app;
///   - `X-Title` is the display name on the rankings / app leaderboard.
///
/// These two together are what identify the request as coming from a recognized
/// agentic harness. Free models gated to "agentic harnesses" 403 without them —
/// earlier we sent `X-OpenRouter-Title` / `X-OpenRouter-Categories`, header names
/// OpenRouter does NOT read, so the app was never recognized and the gate failed.
///
/// Sent ONLY when the request actually targets `openrouter.ai` (see
/// [`is_openrouter_url`]) so other OpenAI-compatible endpoints — including
/// AtomGit's own signing gateway — never receive them.
pub const OPENROUTER_ATTRIBUTION_HEADERS: &[(&str, &str); 2] = &[
    (
        "HTTP-Referer",
        "https://gitcode.com/atomgit_atomcode/atomcode",
    ),
    ("X-Title", "AtomCode"),
];

/// True when `url` targets the OpenRouter API (any path under the `openrouter.ai`
/// host). Used to gate the attribution headers — they are meaningless, and would
/// only leak product identity, on any other OpenAI-compatible endpoint.
///
/// Hand-rolled host extraction (no `url` crate — that dep is optional to this
/// crate, pulled only by `web`/`mcp`, while the provider adapter compiles under
/// `provider` alone). The label-aware suffix match reuses
/// [`atomcode_config::endpoints::host_matches_domain`] so it agrees with the rest
/// of the codebase and can't drift.
/// The host of a URL, extracted safely for host-gated header helpers. Shared so the
/// gates (openrouter attribution, opencode session) can't drift in how they parse — and
/// can't be fooled by a crafted `https://good.example:x@evil.com/…` into reading the
/// `userinfo` as the host. Authority minus path/query/fragment, minus `userinfo@`, minus
/// `:port`.
fn url_host(url: &str) -> &str {
    let authority = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let host_port = authority.split(['/', '?', '#']).next().unwrap_or(authority);
    let host_port = host_port
        .rsplit_once('@')
        .map(|(_userinfo, host)| host)
        .unwrap_or(host_port);
    host_port.split(':').next().unwrap_or(host_port)
}

/// OpenAI deprecated max_tokens for Chat Completions. Other gateways may
/// require it even for the same model ID, so choose by endpoint, not model.
pub(super) fn chat_output_limit_field(base_url: &str) -> &'static str {
    if url_host(base_url).eq_ignore_ascii_case("api.openai.com") {
        "max_completion_tokens"
    } else {
        "max_tokens"
    }
}

// Chat and Responses share these endpoint-specific controls. Keep the
// allowlist narrow: the same name on a proxy need not accept vendor fields.
pub(super) fn disable_reasoning(
    body: &mut Map<String, Value>,
    cfg: &OpenAiCompatConfig,
    model: &str,
    responses: bool,
) -> bool {
    let host = url_host(&cfg.base_url).to_ascii_lowercase();
    let name = model.to_ascii_lowercase();
    match host.as_str() {
        // AtomGit accepts the DeepSeek switch but still generates reasoning.
        // Prefer the advertised minimum there. Qwen4 exposes a separate off level.
        "llm-api.atomgit.com"
            if !responses && name == "qwen4-35b-a3b" && cfg.supports_reasoning_effort =>
        {
            body.insert("reasoning_effort".into(), json!("off"));
        }
        "llm-api.atomgit.com" if name == "deepseek-v4.1-flash-1214" => return false,
        "openrouter.ai"
            if !responses
                && matches!(
                    name.as_str(),
                    "nvidia/nemotron-3-ultra-550b-a55b:free"
                        | "nvidia/nemotron-3.5-super-vl:free"
                        | "nvidia/nemotron-3.5-lightning:free"
                ) =>
        {
            body.insert("reasoning".into(), json!({"enabled":false}));
        }
        "token-plan.cn-beijing.maas.aliyuncs.com"
        | "coding.dashscope.aliyuncs.com"
        | "dashscope.aliyuncs.com"
        | "dashscope-intl.aliyuncs.com"
        | "dashscope-us.aliyuncs.com"
        | "cn-hongkong.dashscope.aliyuncs.com"
            if matches!(name.as_str(), "qwen4-max" | "qwen4-35b-a3b") =>
        {
            body.insert("enable_thinking".into(), json!(false));
        }
        "api.openai.com" if matches!(name.as_str(), "gpt-5.1" | "gpt-5.2" | "gpt-5.4") => {
            if responses {
                body.insert("reasoning".into(), json!({"effort":"none"}));
            } else {
                body.insert("reasoning_effort".into(), json!("none"));
            }
        }
        "api.deepseek.com" if responses && reason_effort_applicable(model) => {
            body.insert("reasoning".into(), json!({"effort":"none"}));
        }
        _ if !responses
            && (cfg.thinking_type.is_some()
                || cfg.thinking_keep.is_some()
                || (host == "llm-api.atomgit.com" && name == "glm5.3-flash")
                || (host == "api.deepseek.com" && reason_effort_applicable(model))) =>
        {
            body.insert("thinking".into(), json!({"type":"disabled"}));
        }
        _ => return false,
    }
    true
}

pub fn is_openrouter_url(url: &str) -> bool {
    atomcode_config::endpoints::host_matches_domain(url_host(url), "openrouter.ai")
}

/// True when `url` targets OpenCode Zen (`opencode.ai`, the OpenAI-compatible `/zen/v1`
/// endpoint atomcode ships a preset for). Gates the `x-opencode-session` header so it is
/// sent ONLY there — meaningless (and an unwanted product-identity leak) on any other
/// OpenAI-compatible endpoint, same rationale as the openrouter-attribution gate.
fn is_opencode_zen_url(url: &str) -> bool {
    atomcode_config::endpoints::host_matches_domain(url_host(url), "opencode.ai")
}

/// Attach OpenCode's required `x-opencode-session` header — one stable ID per
/// conversation — when `url` targets opencode.ai. We already carry exactly that stable id
/// (sent as `x-atomcode-session-id`), so surface it under their header name too rather than
/// mint a second one. Gated to their host.
///
/// **Never omitted there**: OpenCode may refuse a request without it. A request with no
/// session bound — `atomcode -p --ephemeral` runs with no session at all — carries
/// [`unbound_opencode_session`] instead: one id for the process, which for a run that
/// persists nothing is the one conversation it has. `x-atomcode-session-id` is not
/// given it: that one steers gateway affinity, and a made-up id would pin unrelated
/// calls together.
///
/// `pub(super)`: the Anthropic adapter calls it too — OpenCode serves some models
/// on its Anthropic-format `/messages` endpoint, and those requests need the
/// same header under the same gate.
pub(super) fn apply_opencode_session(
    url: &str,
    req: reqwest::RequestBuilder,
    session_id: &str,
) -> reqwest::RequestBuilder {
    if !is_opencode_zen_url(url) {
        return req;
    }
    let session = if session_id.is_empty() {
        unbound_opencode_session()
    } else {
        session_id
    };
    req.header("x-opencode-session", session)
}

/// The `x-opencode-session` of a request with no session bound: random, made once
/// per process and then stable, so every call of a session-less run reads to
/// OpenCode as the one conversation it is.
fn unbound_opencode_session() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let mut bytes = [0u8; 16];
        // A failed draw still has to yield an id: a fixed one is a worse
        // conversation key than a random one, but a missing header is refused.
        if getrandom::getrandom(&mut bytes).is_err() {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            bytes = (nanos ^ u128::from(std::process::id())).to_le_bytes();
        }
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        format!("atomcode-{hex}")
    })
}

/// Attach the OpenRouter app-attribution headers to `req` when `url` targets
/// OpenRouter. Credit real user traffic to the public "AtomCode" app entry so
/// it can appear in openrouter.ai rankings. Gated to `openrouter.ai` only —
/// the headers are meaningless on any other OpenAI-compatible endpoint and
/// would only leak product identity there.
fn apply_openrouter_attribution(
    url: &str,
    req: reqwest::RequestBuilder,
) -> reqwest::RequestBuilder {
    if !is_openrouter_url(url) {
        return req;
    }
    let mut req = req;
    for (name, value) in OPENROUTER_ATTRIBUTION_HEADERS {
        req = req.header(*name, *value);
    }
    req
}

// ---------------------------------------------------------------------------
// Config + provider
// ---------------------------------------------------------------------------

/// Construction-time config for an OpenAI-compatible provider. The kernel never sees
/// any of this — it enters the adapter here, off the `LlmProvider` contract.
#[derive(Clone)]
pub struct OpenAiCompatConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub context_window: u32,
    /// Fallback output cap when `ChatOptions::max_tokens` is `None`.
    pub max_tokens: Option<u32>,
    /// Whether this concrete model endpoint accepts the top-level
    /// `reasoning_effort` request field. This is endpoint capability, not a
    /// model-name property: compatible gateways serving the same wire model can
    /// expose different controls.
    pub supports_reasoning_effort: bool,
    /// Explicit reasoning round-trip policy; `None` ⇒ derived from the model name.
    pub reasoning_policy: Option<ReasoningPolicy>,
    /// Kimi-family thinking control: `thinking.type` in the request body
    /// (`"enabled"`/`"disabled"`). `None` ⇒ omit the whole `thinking` object (safer for
    /// non-Kimi gateways that 400 on an unknown top-level `thinking`). Mirrors v1.
    pub thinking_type: Option<String>,
    /// Kimi K2.6 preserved thinking: `thinking.keep` in the request body.
    pub thinking_keep: Option<String>,
    /// Per-chunk stream-idle watchdog: no bytes for this long ⇒ terminal error.
    /// Governs the INTER-token phase (after the first content of a stream).
    pub idle_timeout: Duration,
    /// FIRST-content (prefill) watchdog: no content for this long BEFORE the
    /// first content of a (re)opened stream ⇒ terminal error. Separate from (and ≥)
    /// `idle_timeout` because prefill on a slow local model can be silent far longer
    /// than inter-token gaps. Wired from the coding-layer `first_token_timeout`.
    pub first_token_timeout: Duration,
    pub connect_timeout: Duration,
    /// Per-attempt HTTP response-header timeout (default 300s). `send()` resolves
    /// when headers arrive, so this never caps response-body streaming. The OPEN
    /// retry loop additionally has a cumulative 2x allowance; native requests
    /// share it across outer retries and include their reserved backoff.
    pub open_timeout: Duration,
    /// Retry policy for the OPEN call only (mid-stream errors are never retried).
    pub retry: RetryPolicy,
    /// Optional per-request auth seam. `None` (default) ⇒ plain
    /// `bearer_auth(api_key)`. See [`RequestSigner`].
    pub request_signer: Option<std::sync::Arc<dyn RequestSigner>>,
    /// User-Agent sent on every request. `None` ⇒ the generic [`super::DEFAULT_USER_AGENT`]
    /// fallback; the host adapter sets this to `atomcode/<version>` so a forwarding
    /// gateway can attribute traffic by product version (analytics + per-version cache-hit
    /// slicing). This crate is versioned independently of the product, so the real version
    /// MUST be injected here rather than read from a local `CARGO_PKG_VERSION`.
    pub user_agent: Option<String>,
    pub headers: atomcode_config::provider_headers::ProviderHeaders,
    /// Disable TLS certificate verification (self-signed / internal gateways).
    /// Mirrors core's `ProviderConfig::skip_tls_verify`. Default false.
    pub skip_tls_verify: bool,
    /// Whether the target model can accept image (`image_url`) content. When
    /// FALSE, a user message carrying images is DEGRADED to a plain-text string
    /// (caption kept, image bytes dropped) instead of a multimodal `content`
    /// array — re-sending a historical image to a text-only model 400s the whole
    /// request (`glm-5.2 is not a multimodal model`) on every resumed turn.
    /// `new()` DEFAULTS this from the model name (`model_suggests_vision`), so
    /// every construction site — including ACP/review/clix and coding assembly —
    /// is correct without extra wiring.
    pub supports_vision: bool,
    /// The reasoning-effort levels this endpoint exposes, canonical order.
    /// Empty (the `new()` default) means no reasoning-effort control, so a front
    /// end offers only "leave it to the endpoint"; coding assembly fills it from
    /// the model's config. Reported through [`LlmProvider::effort_levels`] so a
    /// menu can offer exactly what the model supports.
    pub effort_levels: Vec<String>,
    /// Where `ATOMCODE_WIRE_DUMP=1` writes sensitive request diagnostics (the host
    /// passes `<user tree>/wire-dump`). `None` ⇒ no dump even with the switch on.
    pub wire_dump_dir: Option<std::path::PathBuf>,
}

/// Canonical native-stack heuristic for whether a model name looks vision-capable.
/// It gates provider image encoding and the `read_file` vision path; daemon live
/// preprocessing also uses it. A drift would silently drop or wrongly forward images.
pub fn model_suggests_vision(name: &str) -> bool {
    let lowered = name.to_lowercase();
    // A gateway that fronts many vendors qualifies the model with its vendor:
    // OpenRouter ids are `anthropic/claude-opus-4.1`, `openai/gpt-4o`,
    // `google/gemini-2.5-pro`, and Vertex's are a whole resource path ending in
    // the model name. Every `starts_with` rule below looks at the *front* of
    // the string, so on a prefixed id not one of them fired — a vision model
    // behind `anthropic/…` was classified blind, and the image someone pasted
    // for it was degraded to a caption with nothing saying so. The rules are
    // about the model, so they run against the model: the last path segment,
    // which is the whole name when there is no prefix.
    let n = lowered.rsplit('/').next().unwrap_or(lowered.as_str());
    n.contains("vision")
        || n.contains("-vl")
        || n.contains("vl-")
        || n.contains("ocr")
        || n.contains("-4v")
        || n.contains("-4.1v")
        || n.starts_with("gpt-4o")
        || n.starts_with("claude-3")
        || n.starts_with("claude-4")
        || n.starts_with("claude-5")
        || n.starts_with("claude-6")
        || n.starts_with("claude-7")
        || n.starts_with("claude-sonnet")
        || n.starts_with("claude-opus")
        || n.starts_with("claude-haiku")
        || n.starts_with("gemini")
        || n.starts_with("pixtral")
        || n.contains("llava")
        || n.contains("qvq")
}

impl OpenAiCompatConfig {
    pub fn new(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let model = model.into();
        // Smart default so EVERY construction site (incl. the core-decoupled acp /
        // review / clix drivers that can't compute it) degrades images for a
        // text-only model instead of 400ing a resumed conversation.
        let supports_vision = model_suggests_vision(&model);
        Self {
            api_key: api_key.into(),
            base_url: base_url.into(),
            model,
            context_window: 128_000,
            max_tokens: None,
            supports_reasoning_effort: false,
            reasoning_policy: None,
            thinking_type: None,
            thinking_keep: None,
            idle_timeout: super::default_stream_timeout(),
            first_token_timeout: super::default_first_token_timeout(),
            open_timeout: Duration::from_secs(300),
            connect_timeout: Duration::from_secs(30),
            retry: RetryPolicy::default(),
            request_signer: None,
            user_agent: None,
            headers: Default::default(),
            skip_tls_verify: false,
            supports_vision,
            effort_levels: Vec::new(),
            wire_dump_dir: None,
        }
    }
}

pub struct OpenAiCompatProvider {
    cfg: OpenAiCompatConfig,
    policy: ReasoningPolicy,
    /// The HTTP client, held behind a rebuild seam. A pooled keep-alive connection
    /// that the gateway/LB silently half-closed can be handed back out, fail on the
    /// first request (write ok, read → ConnectionReset), and — because every retry
    /// reuses the SAME pool — keep failing until the client is rebuilt with an empty
    /// pool. That rebuild used to require a manual `/login`; [`SwappableClient`] lets
    /// the open path do it automatically on a transient-transport retry.
    client: std::sync::Arc<SwappableClient>,
    url: String,
    /// Stable per-conversation id, bound ONCE via [`bind_session_id`] when the kernel
    /// spawns the owning Agent. Forwarded as the `x-atomcode-session-id` header so a
    /// gateway can pin the conversation to one upstream for prefix-cache affinity.
    /// `OnceLock` (not a lock-on-read mutex) because the id is constant for the
    /// provider's life — a `/session` switch rebuilds the provider, never re-binds.
    /// Unset ⇒ header omitted (session-less sub-agent / summary).
    session_id: std::sync::OnceLock<String>,
    /// Set only when the gateway explicitly rejects the parameter itself.
    /// An invalid level must leave other levels available.
    effort_unsupported: std::sync::atomic::AtomicBool,
    /// Remember an explicit max_tokens rejection for this endpoint/model only.
    use_completion_limit: std::sync::atomic::AtomicBool,
    /// The name this server was last heard streaming thinking under, which is
    /// the name the next request hands it back under where the policy lets it
    /// vary (`Preserve`; see [`ReasoningField`]).
    /// Written by the streams this provider opens. Session-scoped like
    /// `effort_unsupported`: a rebuilt provider starts from `reasoning_content`
    /// again and relearns from the first thinking it hears.
    reasoning_field: std::sync::Arc<HeardReasoningField>,
}

impl OpenAiCompatProvider {
    fn request_body(
        &self,
        messages: &[Message],
        tools: &[ToolDef],
        options: &ChatOptions,
        effort_known_unsupported: bool,
    ) -> Value {
        let mut body = build_request_body(
            &self.cfg.model,
            messages,
            tools,
            options,
            &self.cfg,
            self.policy,
            self.reasoning_field.get(),
        );
        // A summary can encode off/none even when options have no effort.
        // Apply the session's rejection to the final wire field.
        if effort_known_unsupported {
            body.as_object_mut().unwrap().remove("reasoning_effort");
        }
        if self
            .use_completion_limit
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            switch_to_completion_limit(&mut body);
        }
        body
    }

    pub fn new(cfg: OpenAiCompatConfig) -> Result<Self, ProviderError> {
        let policy = cfg
            .reasoning_policy
            .unwrap_or_else(|| ReasoningPolicy::derive(&cfg.model, &cfg.base_url));
        // Capture only what the builder needs so the rebuild closure is `'static`
        // and doesn't borrow `cfg` (which moves into `Self`).
        let connect_timeout = cfg.connect_timeout;
        let skip_tls_verify = cfg.skip_tls_verify;
        let user_agent = cfg.user_agent.clone();
        let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
        let initial_tls12 = atomcode_config::tls::should_cap_url(&url);
        let custom_headers = !cfg.headers.is_empty();
        let client = std::sync::Arc::new(
            SwappableClient::new_with_proxy(initial_tls12, move |tls12, proxy| {
                build_account_http_client_with_proxy(
                    connect_timeout,
                    skip_tls_verify,
                    user_agent.clone(),
                    tls12,
                    custom_headers,
                    proxy,
                )
            })?
            .with_headers(cfg.headers.clone()),
        );
        Ok(Self {
            cfg,
            policy,
            client,
            url,
            session_id: std::sync::OnceLock::new(),
            effort_unsupported: std::sync::atomic::AtomicBool::new(false),
            use_completion_limit: std::sync::atomic::AtomicBool::new(false),
            reasoning_field: std::sync::Arc::default(),
        })
    }
}

/// Build a fresh streaming HTTP client from the process's current proxy env.
/// Extracted so [`SwappableClient`] can rebuild an identical client with an EMPTY
/// connection pool when a pooled connection goes stale. `pub(crate)`: the
/// Responses-API adapter reuses the identical client policy.
#[cfg(test)]
pub(crate) fn build_http_client(
    connect_timeout: std::time::Duration,
    skip_tls_verify: bool,
    user_agent: Option<String>,
    force_tls12: bool,
) -> Result<reqwest::Client, ProviderError> {
    build_account_http_client(
        connect_timeout,
        skip_tls_verify,
        user_agent,
        force_tls12,
        false,
    )
}

#[cfg(test)]
pub(crate) fn build_account_http_client(
    connect_timeout: std::time::Duration,
    skip_tls_verify: bool,
    user_agent: Option<String>,
    force_tls12: bool,
    custom_headers: bool,
) -> Result<reqwest::Client, ProviderError> {
    build_account_http_client_with_proxy(
        connect_timeout,
        skip_tls_verify,
        user_agent,
        force_tls12,
        custom_headers,
        None,
    )
}

pub(crate) fn build_account_http_client_with_proxy(
    connect_timeout: std::time::Duration,
    skip_tls_verify: bool,
    user_agent: Option<String>,
    force_tls12: bool,
    custom_headers: bool,
    proxy: Option<&atomcode_config::proxy::ProxyConfig>,
) -> Result<reqwest::Client, ProviderError> {
    // First attempt: webpki base + OS native store + SSL_CERT_FILE (add_trusted_roots).
    match build_http_client_inner(
        connect_timeout,
        skip_tls_verify,
        user_agent.clone(),
        force_tls12,
        true,
        custom_headers,
        proxy,
    ) {
        Ok(client) => Ok(client),
        Err(first) => {
            // BACKSTOP (issue #514): even with the per-cert probe in `add_trusted_roots`,
            // a poisoned SSL_CERT_FILE (or any other trust-root surprise) rejected by
            // rustls at `.build()` aborts the ENTIRE client — leaving every provider dead
            // on startup with an opaque "builder error". Rather than a total outage, retry
            // ONCE with the INFALLIBLE webpki base only. Public-CA endpoints (the gateway,
            // model APIs) still work; only a corporate MITM root would be lost, and a
            // request-time TLS error is far better than a client that never builds.
            tracing::warn!(
                "http client build failed with the OS/SSL_CERT_FILE trust roots ({}); \
                 retrying with the webpki base only — a custom/corporate root may be ignored (issue #514)",
                first.message
            );
            build_http_client_inner(
                connect_timeout,
                skip_tls_verify,
                user_agent,
                force_tls12,
                false,
                custom_headers,
                proxy,
            )
        }
    }
}

/// Build a client with a single trust-root policy. `trust_os_roots=false` uses only
/// the infallible webpki base (the backstop path); `true` layers the OS native store
/// and `SSL_CERT_FILE` on top via [`add_trusted_roots`].
fn build_http_client_inner(
    connect_timeout: std::time::Duration,
    skip_tls_verify: bool,
    user_agent: Option<String>,
    force_tls12: bool,
    trust_os_roots: bool,
    custom_headers: bool,
    proxy: Option<&atomcode_config::proxy::ProxyConfig>,
) -> Result<reqwest::Client, ProviderError> {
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
    // Drop idle keep-alive connections before the gateway LB does, so
    // we don't reuse a server-closed socket (the "error sending
    // request" / ConnectionReset class). See POOL_IDLE_TIMEOUT.
    .pool_idle_timeout(retry::POOL_IDLE_TIMEOUT)
    // Product UA so the gateway can attribute/slice traffic by version
    // (parity with core's `build_http_client`). Driver injects the real
    // `atomcode/<version>`; bare fallback when unset.
    .user_agent(user_agent.as_deref().unwrap_or(super::DEFAULT_USER_AGENT));
    if force_tls12 {
        builder = builder.max_tls_version(reqwest::tls::Version::TLS_1_2);
    }
    // TLS trust (issue #514): webpki base roots are always present so `.build()`
    // never hard-fails on certs; layer the OS native store (corporate MITM CAs)
    // and SSL_CERT_FILE on top, additively and best-effort. This is the DEFAULT
    // v2 provider path. Mirrors `core::provider::add_trusted_roots` — kept
    // crate-local because capabilities does not depend on core.
    // Skip the rustls root-layering on Windows: the native-tls (SChannel) default backend
    // trusts the Windows system store natively, and re-feeding certs through native-tls's
    // parser risks rejecting one rustls accepted. Runtime `cfg!` keeps the fn referenced
    // (no dead_code) while compiling the call out on Windows.
    if trust_os_roots && !cfg!(target_os = "windows") {
        builder = add_trusted_roots(builder);
    }
    if skip_tls_verify {
        builder = builder.danger_accept_invalid_certs(true);
    }
    builder.build().map_err(|e| ProviderError {
        retryable: false,
        // reqwest's builder-error `Display` is a bare "builder error" — the real
        // reason (bad cert, invalid header, …) lives in its `source()` chain, so
        // walk it (shared `retry::err_chain`) or the message is useless (issue #514).
        message: format!("http client build failed: {}", retry::err_chain(&e)),
        ..Default::default()
    })
}

/// Add the OS native root store and `SSL_CERT_FILE` (if set) to the builder's
/// trusted roots, ON TOP of the built-in webpki roots. Best-effort: unparseable
/// certs, an unreadable/malformed `SSL_CERT_FILE`, or native-store load errors
/// are warned and skipped — NEVER fatal (the webpki base guarantees a working
/// client). Mirrors `core::provider::add_trusted_roots`; codex-style graceful
/// `load_native_certs`. See issue #514.
pub(crate) fn add_trusted_roots(mut builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    // 1) OS native roots (corporate MITM CAs live here).
    let native = rustls_native_certs::load_native_certs();
    if !native.errors.is_empty() {
        tracing::warn!(
            "loaded OS native roots with {} error(s); using the {} that parsed (issue #514)",
            native.errors.len(),
            native.certs.len()
        );
    }
    // `reqwest::Certificate::from_der` does NOT validate under rustls — it just stores
    // the bytes and defers validation to `rustls::RootCertStore::add` INSIDE `.build()`,
    // which aborts the WHOLE client on the first cert rustls rejects (a legacy OS root
    // without X509v3 extensions is enough). Pre-filter each cert through the same rustls
    // parser so one bad OS root can't take every provider down. reqwest's own native
    // loader is likewise tolerant; ours must be too. See issue #514.
    let mut rejected = 0usize;
    for der in native.certs {
        if rustls::RootCertStore::empty().add(der.clone()).is_err() {
            rejected += 1;
            continue;
        }
        if let Ok(cert) = reqwest::Certificate::from_der(der.as_ref()) {
            builder = builder.add_root_certificate(cert);
        }
    }
    if rejected > 0 {
        tracing::warn!(
            "skipped {rejected} OS root cert(s) rustls rejected; they would have aborted the whole client build (issue #514)"
        );
    }

    // 2) SSL_CERT_FILE override/extra (empty string = unset). Loaded explicitly
    //    for cross-platform certainty. reqwest's `Certificate` is validated only
    //    at `.build()`; unlike the native loop above we do NOT pre-probe these
    //    (no DER in hand from `from_pem_bundle`), so a MALFORMED SSL_CERT_FILE
    //    still poisons `.build()` — but the `build_http_client` BACKSTOP catches
    //    that and rebuilds on the webpki base (never a panic; the file is then
    //    ignored with a warning rather than killing the client). See #514.
    let Some(path) = std::env::var_os("SSL_CERT_FILE").filter(|p| !p.is_empty()) else {
        return builder;
    };
    let Ok(pem) = std::fs::read(&path) else {
        tracing::warn!("SSL_CERT_FILE={path:?} could not be read; ignoring (issue #514)");
        return builder;
    };
    match reqwest::Certificate::from_pem_bundle(&pem) {
        Ok(certs) => {
            let count = certs.len();
            for c in certs {
                builder = builder.add_root_certificate(c);
            }
            tracing::info!("Loaded {count} TLS root(s) from SSL_CERT_FILE={path:?} (issue #514)");
        }
        Err(e) => {
            tracing::warn!(
                "SSL_CERT_FILE={path:?} is not a valid PEM bundle: {e}; ignoring (issue #514)"
            );
        }
    }
    builder
}

/// An HTTP client held behind a rebuild seam. `for_request()` refreshes automatic
/// proxy routing; `rebuild()` constructs a fresh client with that same route
/// — hence a brand-new, EMPTY connection pool — and atomically swaps it in. This is
/// the automatic form of the manual `/login` remedy for the "poisoned pool" failure:
/// once a keep-alive connection is silently half-closed, only a fresh pool recovers,
/// because every reuse of the old pool re-hands-out the dead socket.
pub(crate) struct SwappableClient {
    pub(crate) headers: atomcode_config::provider_headers::ProviderHeaders,
    current: std::sync::RwLock<(
        reqwest::Client,
        bool,
        Option<atomcode_config::proxy::ProxyConfig>,
    )>,
    refresh: tokio::sync::Mutex<()>,
    /// Test-only: pin the request path to "no proxy". A judge that counts pool
    /// rebuilds must not see the developer's own system proxy add one (nor its
    /// refresh latency, which is spent inside the open budget).
    #[cfg(test)]
    direct_requests: std::sync::atomic::AtomicBool,
    #[allow(clippy::type_complexity)]
    build: Box<
        dyn Fn(
                bool,
                Option<&atomcode_config::proxy::ProxyConfig>,
            ) -> Result<reqwest::Client, ProviderError>
            + Send
            + Sync,
    >,
}

impl SwappableClient {
    pub(crate) fn with_headers(
        mut self,
        headers: atomcode_config::provider_headers::ProviderHeaders,
    ) -> Self {
        self.headers = headers;
        self
    }

    #[cfg(test)]
    pub(crate) fn new(
        force_tls12: bool,
        build: impl Fn(bool) -> Result<reqwest::Client, ProviderError> + Send + Sync + 'static,
    ) -> Result<Self, ProviderError> {
        Self::new_with_proxy(force_tls12, move |tls12, _| build(tls12))
    }

    pub(crate) fn new_with_proxy(
        force_tls12: bool,
        build: impl Fn(
                bool,
                Option<&atomcode_config::proxy::ProxyConfig>,
            ) -> Result<reqwest::Client, ProviderError>
            + Send
            + Sync
            + 'static,
    ) -> Result<Self, ProviderError> {
        let initial = build(force_tls12, None)?;
        Ok(Self {
            headers: Default::default(),
            current: std::sync::RwLock::new((initial, force_tls12, None)),
            refresh: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            direct_requests: std::sync::atomic::AtomicBool::new(false),
            build: Box::new(build),
        })
    }

    /// The current client (clone is an `Arc` bump — the pool is shared). Poison-tolerant:
    /// the guarded `reqwest::Client` is ALWAYS a valid client, so a lock poisoned by an
    /// unrelated panic must not turn every subsequent request into a hard panic — that would
    /// re-create the exact "wedged until restart" failure this seam exists to prevent.
    #[cfg(test)]
    pub(crate) fn get(&self) -> reqwest::Client {
        self.current
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .0
            .clone()
    }

    /// Refresh before an existing OPEN attempt, never by replaying the turn or
    /// allocating another retry. Cancellation drops this future; the blocking
    /// resolver only returns data and cannot later mutate this client.
    pub(crate) async fn for_request(&self) -> Result<reqwest::Client, ProviderError> {
        #[cfg(test)]
        if self
            .direct_requests
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return self.for_request_with(std::future::ready(Ok(None))).await;
        }
        self.for_request_with(super::auto_proxy::for_request())
            .await
    }

    /// Test-only: resolve every request as "no proxy". Without this a machine
    /// whose system proxy is live rebuilds the pool once just to APPLY that
    /// route (and spends the proxy probe inside the open budget), which makes a
    /// rebuild-counting judge fail for reasons that have nothing to do with the
    /// behaviour under test.
    #[cfg(test)]
    pub(crate) fn skip_auto_proxy(&self) {
        self.direct_requests
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    async fn for_request_with(
        &self,
        refresh: impl std::future::Future<
            Output = Result<Option<atomcode_config::proxy::ProxyConfig>, ProviderError>,
        >,
    ) -> Result<reqwest::Client, ProviderError> {
        let _refresh = self.refresh.lock().await;
        let proxy = refresh.await?;
        self.with_proxy(proxy)
    }

    fn with_proxy(
        &self,
        proxy: Option<atomcode_config::proxy::ProxyConfig>,
    ) -> Result<reqwest::Client, ProviderError> {
        let mut current = self.current.write().unwrap_or_else(|p| p.into_inner());
        if current.2 != proxy {
            let fresh = (self.build)(current.1, proxy.as_ref())?;
            if proxy.as_ref().is_some_and(|cfg| {
                cfg.mode == atomcode_config::proxy::ProxyMode::FollowSystem
                    && cfg.http.is_none()
                    && cfg.https.is_none()
            }) {
                tracing::info!("proxy route changed: connecting directly (the local proxy is used again once it is back)");
            } else {
                tracing::info!("network proxy route refreshed; connection pool rebuilt");
            }
            *current = (fresh, current.1, proxy);
        }
        Ok(current.0.clone())
    }

    pub(crate) fn is_tls12(&self) -> bool {
        self.current.read().unwrap_or_else(|p| p.into_inner()).1
    }

    /// Rebuild with a fresh (empty) pool and swap it in. On failure the old
    /// client remains valid, but the caller receives the build error explicitly.
    pub(crate) fn rebuild(&self, force_tls12: bool) -> Result<reqwest::Client, ProviderError> {
        let mut current = self.current.write().unwrap_or_else(|p| p.into_inner());
        let fresh = (self.build)(force_tls12, current.2.as_ref())?;
        current.0 = fresh.clone();
        current.1 = force_tls12;
        Ok(fresh)
    }
}

#[async_trait]
impl LlmProvider for OpenAiCompatProvider {
    fn model_name(&self) -> &str {
        &self.cfg.model
    }

    fn context_window(&self) -> u32 {
        self.cfg.context_window
    }

    fn default_max_output_tokens(&self) -> Option<u32> {
        self.cfg.max_tokens
    }

    /// The same flag `format_messages` degrades on, so what a front end is told
    /// before attaching a picture is what the encoder will actually do with it.
    fn supports_vision(&self) -> bool {
        self.cfg.supports_vision
    }

    fn effort_levels(&self) -> Vec<String> {
        self.cfg.effort_levels.clone()
    }

    /// The same policy `format_messages` encodes with: only `Exclude` drops every
    /// prior turn's thinking.
    fn replays_reasoning(&self) -> bool {
        self.policy != ReasoningPolicy::Exclude
    }

    fn bind_session_id(&self, session_id: &str) {
        // One-shot: the kernel binds exactly once at spawn. Ignore a redundant
        // re-bind (OnceLock keeps the first value) rather than panicking.
        let _ = self.session_id.set(session_id.to_string());
    }

    async fn chat_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDef],
        options: &ChatOptions,
    ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
        // If this provider's gateway already rejected `reasoning_effort` earlier
        // this session, strip it before serialization so the same 400 isn't re-triggered on
        // every turn (see `effort_unsupported`).
        let effort_known_unsupported = self
            .effort_unsupported
            .load(std::sync::atomic::Ordering::Relaxed);
        let requested_effort = options.reasoning_effort;
        let effort_disposition = if requested_effort.is_none() {
            "api_default"
        } else if effort_known_unsupported {
            "gateway_rejected"
        } else if !self.cfg.supports_reasoning_effort {
            "endpoint_capability_disabled"
        } else {
            "sent"
        };
        let body = self.request_body(messages, tools, options, effort_known_unsupported);
        super::record_request_diagnostics(
            self.cfg.wire_dump_dir.as_deref(),
            &self.cfg.model,
            &body,
        );
        // Reuse the exact bytes unless the gateway requires a different limit field.
        let mut body_bytes = super::request_size::serialize(&self.url, &body)?;

        let mut timing = super::latency::Latency::new();
        timing.mark("request_start");
        timing.span().in_scope(|| tracing::info!(request_id = timing.id, model = %self.cfg.model,
            reasoning_effort = body.get("reasoning_effort").and_then(serde_json::Value::as_str).unwrap_or("omitted"),
            adapter_requested_effort = requested_effort.map(ReasoningEffort::as_str).unwrap_or("omitted"),
            reasoning_effort_disposition = if options.prefer_no_thinking { "prefer_no_thinking" } else { effort_disposition },
            thinking_type = body.pointer("/thinking/type").and_then(serde_json::Value::as_str).unwrap_or("omitted"),
            enable_thinking = ?body.get("enable_thinking").and_then(serde_json::Value::as_bool),
            max_tokens = ?body.get("max_tokens").and_then(serde_json::Value::as_u64),
            max_completion_tokens = ?body.get("max_completion_tokens").and_then(serde_json::Value::as_u64),
            request_bytes = body_bytes.len(), messages = messages.len(), tools = tools.len(),
            "provider request parameters"));

        // Open the stream. A hard failure here returns `Err` (not a stream of one
        // Error event) so the kernel's agent-layer open retry — which keys off the
        // returned `ProviderError` — still applies.
        let policy = retry::policy_for_call(&self.cfg.retry, options);
        let caller_recovers = options.request_recovery.is_some();
        let request_recovery = options.request_recovery.clone();
        let client = self.client.clone();
        let url = self.url.clone();
        let signer = self.cfg.request_signer.clone();
        let api_key = self.cfg.api_key.clone();
        // Read the bound session id (unset ⇒ empty ⇒ header omitted); reused across
        // the initial open and any mid-stream reopen.
        let session_id = self.session_id.get().cloned().unwrap_or_default();
        let idle = self.cfg.idle_timeout;
        let first_token = self.cfg.first_token_timeout;
        let open_timeout = self.cfg.open_timeout;
        let rate_limit_retry_owner = options.rate_limit_retry_owner;
        let reasoning_field = self.reasoning_field.clone();
        let resp = match open_stream(
            &client,
            &url,
            OpenBody::Chat {
                json: body,
                bytes: &mut body_bytes,
                provider: self,
                prefer_no_thinking: options.prefer_no_thinking,
            },
            &signer,
            &api_key,
            &session_id,
            &policy,
            rate_limit_retry_owner,
            request_recovery.as_ref(),
            open_timeout,
        )
        .instrument(timing.span())
        .await
        {
            Ok(r) => {
                timing.mark("response_headers");
                r
            }
            Err(e) => {
                timing.open_failed(&e);
                return Err(e);
            }
        };

        let request_id = timing.id;
        let request_started = timing.started();
        let request_span = timing.span();
        let s = async_stream::stream! {
            // v1 parity (core/openai.rs ~676): a chunked body that dies BEFORE any
            // replay-sensitive event has reached the consumer is safe to redo
            // wholesale — metadata may repeat, but no text/tool-call/UI delta was
            // committed. Common cause: gateways that reset the
            // connection under load (surfaces as "error decoding response body" /
            // "unexpected EOF during chunk size line"). Once replay-sensitive output
            // has been emitted, retry would duplicate it, so the error is surfaced.
            // Standalone callers get 1 initial open + up to 2 transparent reopens. A gateway resetting
            // connections under load can drop more than one attempt before a
            // healthy backend answers, so a single reopen is not enough.
            let max_stream_attempts: u32 = if caller_recovers { 1 } else { 3 };
            let mut stream_attempt = 1u32;
            let mut reconnect_attempts = 0u32;
            let mut resp = resp;
            'reopen: loop {
                // What this body claims to be, for the one error that needs it: a
                // body with no event stream in it at all (see `SseDecoder::finish`).
                let content_type = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let header_request_id = upstream_request_id(resp.headers()).map(str::to_string);
                let mut dec = SseDecoder::new()
                    .reading(&url, &content_type)
                    .hearing(reasoning_field.clone());
                let mut emitted_replay_sensitive = false;
                let mut pending_metadata = Vec::new();
                let byte_stream = resp.bytes_stream();
                futures::pin_mut!(byte_stream);
                // Heartbeats and metadata do not end prefill or extend the
                // content deadline. Every decoded content event resets idle.
                // A transparent reopen gets a fresh first-content budget.
                let mut watchdog = super::StreamWatchdog::new(Some(first_token), Some(idle));
                let mut logged_first_byte = false;
                loop {
                    match retry::next_chunk_phased(
                        &mut byte_stream,
                        &watchdog,
                    )
                    .await
                    {
                        Err(_elapsed) => {
                            // Do not replay here: partial deltas may already be visible.
                            // The owner can continue from preserved safe progress.
                            request_span.in_scope(|| tracing::warn!(error_origin = "stream_watchdog", stream_attempt, had_replay_sensitive_output = emitted_replay_sensitive, "provider stream diagnostic"));
                            let mut error = retry::stream_idle_error(&watchdog);
                            error.retryable = caller_recovers && !emitted_replay_sensitive;
                            yield StreamEvent::Error(error);
                            return;
                        }
                        Ok(None) => {
                            for ev in request_span.in_scope(|| dec.finish()) {
                                if !emitted_replay_sensitive && retry::is_attempt_metadata_event(&ev) {
                                    pending_metadata.push(ev);
                                    continue;
                                }
                                if retry::is_replay_sensitive_event(&ev)
                                    || matches!(ev, StreamEvent::Done { .. } | StreamEvent::Error(_))
                                {
                                    if !emitted_replay_sensitive && matches!(ev, StreamEvent::Done { .. }) {
                                        pending_metadata.extend(dec.missing_response_id(&header_request_id));
                                    }
                                    for metadata in pending_metadata.drain(..) { yield metadata; }
                                }
                                watchdog.observe(&ev);
                                emitted_replay_sensitive |= retry::is_replay_sensitive_event(&ev);
                                yield ev;
                            }
                            return;
                        }
                        Ok(Some(Err(e))) => {
                            request_span.in_scope(|| tracing::warn!(error_origin = "body_read", stream_attempt,
                                is_timeout = e.is_timeout(), is_decode = e.is_decode(), is_body = e.is_body(),
                                is_connect = e.is_connect(), is_request = e.is_request(),
                                had_replay_sensitive_output = emitted_replay_sensitive,
                                "provider stream diagnostic"));
                            // Message already logically complete (a real, non-empty
                            // finish_reason arrived) AND the error is a benign transport
                            // drop — a gateway closing the keep-alive after the final
                            // event but before the `[DONE]` sentinel, which rustls
                            // surfaces as a missing TLS close_notify / UnexpectedEof.
                            // Treat it as a CLEAN stream end (flush + Done), not a
                            // spurious mid-turn "响应中断": deepseek-v4-flash relies on
                            // `[DONE]` to terminate, so a keep-alive drop between the
                            // finish_reason chunk and `[DONE]` otherwise killed a
                            // fully-generated 20-minute turn.
                            if dec.seen_finish() && retry::is_stale_connection_error(&e) {
                                for ev in request_span.in_scope(|| dec.finish()) {
                                    if !emitted_replay_sensitive && retry::is_attempt_metadata_event(&ev) {
                                        pending_metadata.push(ev);
                                        continue;
                                    }
                                    if retry::is_replay_sensitive_event(&ev)
                                        || matches!(ev, StreamEvent::Done { .. } | StreamEvent::Error(_))
                                    {
                                        if !emitted_replay_sensitive && matches!(ev, StreamEvent::Done { .. }) {
                                            pending_metadata.extend(dec.missing_response_id(&header_request_id));
                                        }
                                        for metadata in pending_metadata.drain(..) { yield metadata; }
                                    }
                                    watchdog.observe(&ev);
                                emitted_replay_sensitive |= retry::is_replay_sensitive_event(&ev);
                                    yield ev;
                                }
                                return;
                            }
                            // No replay-sensitive output reached the consumer yet → re-open
                            // the whole request transparently (bounded by this call's stream attempt limit).
                            if !emitted_replay_sensitive && stream_attempt < max_stream_attempts {
                                reconnect_attempts += 1;
                                // Brief backoff so an immediate reopen does not slam a
                                // gateway that is resetting under load. Bounded and
                                // esc-interruptible: the kernel races the whole
                                // stream.next() against cancellation, so a sleep here is
                                // cancelled with the turn.
                                tokio::time::sleep(retry::compute_backoff(stream_attempt, &policy)).await;
                                // A body that died mid-read on a half-closed pooled socket
                                // is the canonical poisoned-pool trigger. Rebuild BEFORE the
                                // reopen so its FIRST attempt gets a fresh (empty) pool instead
                                // of re-grabbing the dead socket. Both the transient-transport
                                // class and a TLS record-corruption alert (BadRecordMac/DecryptError)
                                // poison the pool this way; a logical/decode failure isn't cured by a
                                // new pool. (The reopened `open_stream` additionally escalates to
                                // managed TLS-1.2 on its first OPEN-path corruption.)
                                if retry::is_stale_connection_error(&e)
                                    || retry::chain_has_tls_corruption(&e)
                                {
                                    if let Err(rebuild_error) = client.rebuild(
                                        atomcode_config::tls::should_cap_url(&url),
                                    ) {
                                        yield StreamEvent::Error(rebuild_error);
                                        return;
                                    }
                                }
                                if let Ok(fresh) =
                                    open_stream(&client, &url, OpenBody::Fixed(&body_bytes), &signer, &api_key, &session_id, &policy, rate_limit_retry_owner, request_recovery.as_ref(), open_timeout).instrument(request_span.clone()).await
                                {
                                    stream_attempt += 1;
                                    resp = fresh;
                                    continue 'reopen;
                                }
                                // Re-open failed: fall through and surface the
                                // original mid-stream error below.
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
                            if !logged_first_byte && !chunk.is_empty() {
                                request_span.in_scope(|| tracing::debug!(request_id, phase = "first_body_chunk", stream_attempt, elapsed_ms = request_started.elapsed().as_millis() as u64, "provider request timing"));
                                logged_first_byte = true;
                            }
                            let mut saw_terminal = false;
                            for ev in request_span.in_scope(|| dec.feed(chunk.as_ref())) {
                                if !emitted_replay_sensitive && retry::is_attempt_metadata_event(&ev) {
                                    pending_metadata.push(ev);
                                    continue;
                                }
                                if retry::is_replay_sensitive_event(&ev)
                                    || matches!(ev, StreamEvent::Done { .. } | StreamEvent::Error(_))
                                {
                                    if !emitted_replay_sensitive && matches!(ev, StreamEvent::Done { .. }) {
                                        pending_metadata.extend(dec.missing_response_id(&header_request_id));
                                    }
                                    for metadata in pending_metadata.drain(..) { yield metadata; }
                                }
                                watchdog.observe(&ev);
                                emitted_replay_sensitive |= retry::is_replay_sensitive_event(&ev);
                                if matches!(ev, StreamEvent::Done { .. } | StreamEvent::Error(_)) {
                                    saw_terminal = true;
                                }
                                yield ev;
                            }
                            if saw_terminal { return; }
                        }
                    }
                }
            }
        };

        Ok(s.inspect(move |event| timing.observe(event)).boxed())
    }
}

#[cfg(test)]
mod request_id_tests {
    use super::*;
    #[test]
    fn correlation_headers_are_allowlisted_and_invalid_ids_fall_back_safely() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("authorization", "Bearer secret".parse().unwrap());
        headers.insert("x-secret", "sensitive".parse().unwrap());
        assert_eq!(upstream_request_id(&headers), None);
        headers.insert("x-request-id", "https://host/?key=secret".parse().unwrap());
        headers.insert("request-id", "req-safe-1".parse().unwrap());
        assert_eq!(upstream_request_id(&headers), Some("req-safe-1"));
        headers.insert("x-request-id", "req-preferred".parse().unwrap());
        assert_eq!(upstream_request_id(&headers), Some("req-preferred"));
    }
}

fn upstream_request_id(headers: &reqwest::header::HeaderMap) -> Option<&str> {
    ["x-request-id", "request-id", "x-amzn-requestid", "cf-ray"]
        .into_iter()
        .find_map(|name| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .and_then(super::latency::correlation_id)
        })
}

/// `url` as it is safe to show: no user, no password, no query, no fragment. A
/// base_url may carry a key in either place, and this string reaches the screen.
pub(crate) fn display_endpoint(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => url.split(['?', '#']).next().unwrap_or(url).to_string(),
    }
}

/// The base_url with `/v1` added, when the request address carries no version
/// segment (`v1`, `v4`, `v1beta` …) at all — the usual way a base_url is wrong.
/// `None` when one is already there: guessing a second would only mislead.
pub(crate) fn version_suggestion(url: &str) -> Option<String> {
    let shown = display_endpoint(url);
    let base = ["/chat/completions", "/responses"]
        .iter()
        .find_map(|suffix| shown.strip_suffix(suffix))
        .unwrap_or(&shown)
        .trim_end_matches('/');
    let path = reqwest::Url::parse(base)
        .map(|u| u.path().to_string())
        .ok()?;
    let versioned = path.split('/').any(|seg| {
        seg.strip_prefix('v')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    });
    (!versioned).then(|| format!("{base}/v1"))
}

/// Whether a 404 is about the model rather than the address — OpenAI answers an
/// unknown model name with 404 `model_not_found`, and the base_url is right then.
pub(crate) fn names_a_missing_model(detail: &str, provider_code: Option<&str>) -> bool {
    if provider_code.is_some_and(|c| c.contains("model_not_found")) {
        return true;
    }
    let d = detail.to_ascii_lowercase();
    // OpenRouter's wording for a model it no longer routes: "No endpoints found
    // for stealth/space-bunny-alpha." — no "model" in it, and the address is
    // right all the same.
    d.contains("no endpoints found")
        || d.contains("model")
            && ["not exist", "not found", "does not exist", "no such"]
                .iter()
                .any(|p| d.contains(p))
}

/// OpenRouter saying it routes this model nowhere: taken down, renamed, no
/// longer free. Not its "matching your data policy" form — that one is fixed
/// in the person's OpenRouter privacy settings, not by switching models — and
/// not another provider's "model not found", which is as likely a typo in the
/// profile as a model that went away.
fn no_endpoint_for_the_model(detail: &str) -> bool {
    let d = detail.to_ascii_lowercase();
    d.contains("no endpoints found") && !d.contains("data policy")
}

/// The error for a 404 that is about the model, not the address.
fn model_unavailable_message(code: u16, detail: &str) -> String {
    atomcode_config::i18n::t(atomcode_config::i18n::Msg::ChatModelUnavailable { code, detail })
        .into_owned()
}

/// The error for a request that reached a path the server does not have.
fn endpoint_not_found_message(code: u16, url: &str, detail: &str) -> String {
    let shown = display_endpoint(url);
    let suggestion = version_suggestion(url);
    atomcode_config::i18n::t(atomcode_config::i18n::Msg::ChatEndpointNotFound {
        code,
        url: &shown,
        suggestion: suggestion.as_deref(),
        detail,
    })
    .into_owned()
}

/// The uniform "your session expired, re-run `/login`" terminal error surfaced
/// when auth recovery cannot refresh the rejected credential (both the "refresh
/// rejected" and the "a second 401 after recovery" paths).
fn authentication_expired_error(code: u16) -> ProviderError {
    ProviderError {
        retryable: false,
        message: atomcode_config::i18n::t(atomcode_config::i18n::Msg::ChatAuthExpired).into_owned(),
        http_status: Some(code),
        code: Some("authentication_expired".to_string()),
        ..Default::default()
    }
}

/// How long to wait before the one resend after a refreshed credential was
/// itself refused: long enough for a gateway's instances to agree on it.
const FRESH_CREDENTIAL_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(10)
} else {
    Duration::from_secs(2)
};

/// A credential obtained moments ago was refused too. Signing in again would
/// only produce another one like it, so this does not claim the login expired;
/// it keeps what the server said, which is what the gateway's owner needs.
fn fresh_credential_rejected_error(code: u16, body: &str, bearer: Option<&str>) -> ProviderError {
    // Before extraction, which shortens a long body and could cut a token in two.
    let detail = match bearer.filter(|bearer| !bearer.is_empty()) {
        Some(bearer) => extract_error_detail(&body.replace(bearer, "[redacted]")),
        None => extract_error_detail(body),
    };
    ProviderError {
        retryable: false,
        message: atomcode_config::i18n::t(atomcode_config::i18n::Msg::ChatFreshAuthRejected {
            detail: detail.trim(),
        })
        .into_owned(),
        http_status: Some(code),
        code: Some("fresh_credential_rejected".to_string()),
        ..Default::default()
    }
}

fn switch_to_completion_limit(body: &mut Value) -> bool {
    let Some(limit) = body.as_object_mut().and_then(|b| b.remove("max_tokens")) else {
        return false;
    };
    body["max_completion_tokens"] = limit;
    true
}

/// Only the initial Chat Completions OPEN may renegotiate the field. Responses
/// and stream reopens always reuse the bytes of the original accepted format.
pub(super) enum OpenBody<'a> {
    Fixed(&'a [u8]),
    ResponsesWithEffort {
        bytes: &'a [u8],
        effort_unsupported: &'a std::sync::atomic::AtomicBool,
    },
    Chat {
        json: Value,
        bytes: &'a mut Vec<u8>,
        provider: &'a OpenAiCompatProvider,
        prefer_no_thinking: bool,
    },
}

impl OpenBody<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Fixed(bytes) | Self::ResponsesWithEffort { bytes, .. } => bytes,
            Self::Chat { bytes, .. } => bytes,
        }
    }

    // Classify the original error before the provider's param is flattened
    // into a display message. A summary's local override never changes chat.
    pub(super) fn handle_bad_request(&self, envelope: Option<&Value>, message: &mut String) {
        let (flag, fields): (_, &[&str]) = match self {
            Self::Chat {
                json,
                provider,
                prefer_no_thinking,
                ..
            } => {
                if provider.cfg.model == "gpt-6.3-astra"
                    && url_host(&provider.url).eq_ignore_ascii_case("api.openai.com")
                    && json.get("tools").is_some()
                    && (message.to_ascii_lowercase().contains("tool")
                        || message.contains("reasoning_effort"))
                {
                    message.push('\n');
                    message.push_str(&atomcode_config::i18n::t(
                        atomcode_config::i18n::Msg::ProviderNeedsResponses {
                            model: "GPT-6.3 Astra",
                        },
                    ));
                    return;
                }
                if *prefer_no_thinking || json.get("reasoning_effort").is_none() {
                    return;
                }
                (&provider.effort_unsupported, &["reasoning_effort"])
            }
            Self::ResponsesWithEffort {
                effort_unsupported, ..
            } => (*effort_unsupported, &["reasoning", "reasoning.effort"]),
            Self::Fixed(_) => return,
        };
        if let Some(data) = envelope {
            let error = data
                .get("error")
                .or_else(|| data.get("detail"))
                .unwrap_or(data);
            if rejects_parameter(error, fields) {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                message.push('\n');
                message.push_str(&atomcode_config::i18n::t(
                    atomcode_config::i18n::Msg::ProviderEffortUnsupported,
                ));
            }
        }
    }

    fn try_completion_limit(&mut self, envelope: Option<&Value>) -> Result<bool, ProviderError> {
        let Self::Chat {
            json,
            bytes,
            provider,
            ..
        } = self
        else {
            return Ok(false);
        };
        let Some(error) = envelope.and_then(|v| v.get("error")) else {
            return Ok(false);
        };
        // Some proxies drop error.param. Require the explicit replacement
        // instruction as well as the code; never retry a numeric budget error.
        let message = error["message"].as_str().unwrap_or_default();
        if error["code"] != "unsupported_parameter"
            || error["param"].as_str().is_some_and(|p| p != "max_tokens")
            || !message.contains("'max_tokens'")
            || !message.contains("Use 'max_completion_tokens' instead")
            || !switch_to_completion_limit(json)
        {
            return Ok(false);
        }
        **bytes = super::request_size::serialize(&provider.url, json)?;
        // A subsequent 5xx may return control to the native retry owner.
        // Its next OPEN must not spend another attempt on the rejected field.
        provider
            .use_completion_limit
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let cfg = &provider.cfg;
        super::record_request_diagnostics(cfg.wire_dump_dir.as_deref(), &cfg.model, json);
        Ok(true)
    }
}

/// Open one chat/completions stream, retrying the OPEN (transient status /
/// transport) per `policy`. Builds the request fresh each attempt so a signer
/// (if any) re-auths with a new nonce/timestamp. Returns the live `Response` on
/// a 2xx, or a terminal `ProviderError`. Shared by the initial open and the
/// mid-stream re-open. The Responses adapter shares this loop with a fixed body.
pub(super) async fn open_stream(
    client: &SwappableClient,
    url: &str,
    body: OpenBody<'_>,
    signer: &Option<std::sync::Arc<dyn RequestSigner>>,
    api_key: &str,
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
            signer,
            api_key,
            session_id,
            policy,
            rate_limit_retry_owner,
            request_recovery,
            open_timeout,
        ),
    )
    .await
}

/// Signing may refresh the login first: file locks and a blocking request of
/// several seconds, which must not hold up an async thread.
async fn sign_off_thread(
    signer: &std::sync::Arc<dyn RequestSigner>,
    body: &[u8],
) -> Result<super::SignedAuth, RequestSigningError> {
    let (signer, body) = (signer.clone(), body.to_vec());
    tokio::task::spawn_blocking(move || signer.sign(&body))
        .await
        .map_err(|error| {
            RequestSigningError::SigningFailed(format!("request signing task failed: {error}"))
        })?
}

async fn open_stream_attempts(
    client: &SwappableClient,
    url: &str,
    mut body: OpenBody<'_>,
    signer: &Option<std::sync::Arc<dyn RequestSigner>>,
    api_key: &str,
    session_id: &str,
    policy: &RetryPolicy,
    rate_limit_retry_owner: atomcode_kernel::provider::RateLimitRetryOwner,
    request_recovery: Option<&atomcode_kernel::provider::RequestRecoveryBudget>,
    open_timeout: Duration,
) -> Result<reqwest::Response, ProviderError> {
    let mut attempt = 1u32;
    let mut timeout_pool_refreshed = false;
    let mut tls12_probe = false;
    let mut auth_recovery_attempted = false;
    let mut fresh_credential_resent = false;
    let mut replay_reason = None;
    let can_replay = |standalone| {
        request_recovery.map_or(standalone, |budget| {
            let state = budget.snapshot();
            state.attempts < state.max_attempts
        })
    };
    loop {
        // The caller reserved the first OPEN. All replays share its allowance.
        if let (Some(reason), Some(budget)) = (replay_reason, request_recovery) {
            let state = budget.try_attempt().map_err(retry::recovery_exhausted)?;
            tracing::info!(
                attempt = state.attempts,
                max_attempts = state.max_attempts,
                reason,
                "shared provider attempt started"
            );
        }
        replay_reason = Some("authentication_replay");
        // Take the CURRENT client each attempt: a transport-error retry below
        // rebuilds it, so the retried attempt gets a fresh (empty) pool.
        let http = client.for_request().await?;
        let body_bytes = body.bytes();
        let mut req = http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_bytes.to_vec());
        let signed_auth = match signer {
            Some(signer) => {
                let auth = match sign_off_thread(signer, body_bytes).await {
                    Ok(auth) => auth,
                    Err(RequestSigningError::RecoveryTransient(message)) => {
                        tracing::warn!(
                            phase = "request_signing",
                            attempt,
                            "credentials could not be refreshed for now"
                        );
                        if attempt < policy.max_attempts {
                            tokio::time::sleep(retry::compute_backoff(attempt, policy)).await;
                            attempt += 1;
                            continue;
                        }
                        return Err(ProviderError {
                            retryable: true,
                            message,
                            code: Some("authentication_refresh_transient".to_string()),
                            ..Default::default()
                        });
                    }
                    // The login ran out and its refresh was turned down before
                    // anything was sent: the same thing to do about it as when the
                    // gateway says so, and the same words for it.
                    Err(RequestSigningError::ReauthenticationRequired(why)) => {
                        tracing::warn!(phase = "request_signing", %why, "the login has expired");
                        return Err(authentication_expired_error(401));
                    }
                    Err(error) => {
                        return Err(ProviderError {
                            retryable: false,
                            message: error.to_string(),
                            code: Some(error.code().to_string()),
                            ..Default::default()
                        })
                    }
                };
                req = req.bearer_auth(auth.bearer.as_deref().unwrap_or(api_key));
                for (name, value) in &auth.headers {
                    req = req.header(name.as_str(), value.as_str());
                }
                Some(auth)
            }
            None => {
                if !api_key.is_empty() {
                    req = req.bearer_auth(api_key);
                }
                None
            }
        };
        // Stable session id → lets the forwarding gateway pin this conversation to
        // one upstream for prefix-cache affinity. Empty ⇒ omitted (sub-agent/summary).
        if !session_id.is_empty() {
            req = req.header("x-atomcode-session-id", session_id);
        }
        // OpenCode Zen requires its own `x-opencode-session` (same stable id); host-gated.
        req = apply_opencode_session(url, req, session_id);
        req = apply_openrouter_attribution(url, req);
        if signer.is_none() {
            req = super::apply_account_headers(req, &client.headers)?;
        }
        let was_capped =
            tls12_probe || client.is_tls12() || atomcode_config::tls::should_cap_url(url);
        // TTFB watchdog for THIS attempt. `send()` resolves as soon as the response
        // HEAD arrives, so wrapping it never truncates a slow streaming body — it only
        // bounds the wait for a gateway that accepted the connection then went silent.
        let sent = match tokio::time::timeout(open_timeout, req.send()).await {
            Ok(r) => r,
            Err(_elapsed) => {
                // A TTFB timeout is the same class as a transient transport failure:
                // spend one attempt and retry.
                tracing::warn!(
                    phase = "response_headers",
                    attempt,
                    timeout_ms = open_timeout.as_millis() as u64,
                    pool_refreshed = timeout_pool_refreshed,
                    "provider response headers timed out"
                );
                if request_recovery.is_some() {
                    client.rebuild(was_capped)?;
                }
                if attempt < policy.max_attempts {
                    if !timeout_pool_refreshed {
                        client.rebuild(was_capped)?;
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
        match sent {
            Ok(resp) => {
                tracing::info!(
                    phase = "response_headers",
                    attempt,
                    pool_refreshed = timeout_pool_refreshed,
                    status = resp.status().as_u16(),
                    upstream_request_id = upstream_request_id(resp.headers()),
                    "provider response headers received"
                );
                if tls12_probe {
                    atomcode_config::tls::latch_managed_tls12();
                    tls12_probe = false;
                }
                let code = resp.status().as_u16();
                if !resp.status().is_success() {
                    if code == reqwest::StatusCode::UNAUTHORIZED.as_u16() {
                        if let (Some(signer), Some(rejected)) = (signer, signed_auth.as_ref()) {
                            if !auth_recovery_attempted {
                                auth_recovery_attempted = true;
                                match signer.recover_unauthorized(rejected).await {
                                    Ok(true) => {
                                        let _ = resp.bytes().await;
                                        continue;
                                    }
                                    Ok(false) => {}
                                    Err(RequestSigningError::ReauthenticationRequired(_)) => {
                                        let _ = resp.bytes().await;
                                        return Err(authentication_expired_error(code));
                                    }
                                    Err(RequestSigningError::RecoveryTransient(message)) => {
                                        let _ = resp.bytes().await;
                                        return Err(ProviderError {
                                            retryable: true,
                                            message,
                                            code: Some(
                                                "authentication_refresh_transient".to_string(),
                                            ),
                                            ..Default::default()
                                        });
                                    }
                                    Err(error) => {
                                        let _ = resp.bytes().await;
                                        return Err(ProviderError {
                                            retryable: false,
                                            message: error.to_string(),
                                            code: Some(error.code().to_string()),
                                            ..Default::default()
                                        });
                                    }
                                }
                            } else {
                                let body = client
                                    .headers
                                    .redact(&resp.text().await.unwrap_or_default());
                                // The gateway's instances can disagree about a
                                // valid token for a moment. One resend, and only
                                // if the shared allowance still has an attempt:
                                // running out must not hide this 401.
                                if !fresh_credential_resent && can_replay(true) {
                                    fresh_credential_resent = true;
                                    tokio::time::sleep(FRESH_CREDENTIAL_WAIT).await;
                                    continue;
                                }
                                return Err(fresh_credential_rejected_error(
                                    code,
                                    &body,
                                    rejected.bearer.as_deref(),
                                ));
                            }
                        }
                    }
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
                    // Standard multi-shape extraction (detail / error / top-level message)
                    // so a clean human message surfaces for EVERY vendor — not just the
                    // OpenAI `error` object. GLM returns top-level `{"code","message"}`.
                    let detail = extract_error_detail(&text);
                    let envelope = serde_json::from_str::<serde_json::Value>(&text).ok();
                    if code == 400
                        && can_replay(attempt < policy.max_attempts)
                        && body.try_completion_limit(envelope.as_ref())?
                    {
                        tracing::info!(
                            "gateway requires max_completion_tokens; retrying chat request"
                        );
                        replay_reason = Some("completion_limit");
                        attempt += 1;
                        continue;
                    }
                    let provider_code = envelope.as_ref().and_then(provider_error_code);
                    let mut message = match (
                        matches!(code, 404 | 405),
                        names_a_missing_model(&detail, provider_code.as_deref()),
                    ) {
                        (true, false) => endpoint_not_found_message(code, url, &detail),
                        (true, true) if code == 404 && no_endpoint_for_the_model(&detail) => {
                            model_unavailable_message(code, &detail)
                        }
                        _ => super::friendly_http_error(code, &detail),
                    };
                    if code == 400 && text.trim().is_empty() {
                        return Err(ProviderError::empty_bad_request(message));
                    }
                    if code == 400 {
                        body.handle_bad_request(envelope.as_ref(), &mut message);
                    }
                    return Err(ProviderError {
                        retryable: retry::is_retryable_status(code),
                        message,
                        http_status: Some(code),
                        code: provider_code,
                        retry_after_secs,
                    });
                }
                return Ok(resp);
            }
            Err(e) => {
                if request_recovery.is_some() {
                    let corruption = retry::chain_has_tls_corruption(&e);
                    let fallback = atomcode_config::tls::should_try_fallback(
                        url,
                        was_capped,
                        e.is_connect() || corruption,
                    );
                    if fallback || retry::is_stale_connection_error(&e) || corruption {
                        client.rebuild(was_capped || fallback)?;
                        tracing::info!(
                            phase = "request_open",
                            tls12 = was_capped || fallback,
                            tls12_fallback = fallback,
                            "provider connection pool rebuilt before caller recovery"
                        );
                    }
                }
                if retry::is_retryable_reqwest_error(&e) && attempt < policy.max_attempts {
                    let tls_corruption = retry::chain_has_tls_corruption(&e);
                    // A managed-endpoint TLS-1.2 probe is warranted by either a
                    // connect failure (a TLS-1.3-hostile middlebox resetting the
                    // handshake) OR a post-handshake record corruption
                    // (BadRecordMac/DecryptError) — both curable by a 1.2 cap.
                    // The corruption trigger needs no is_connect: it lands AFTER
                    // the handshake. We escalate on the FIRST corruption rather
                    // than a repeat — a MAC failure is active record corruption (a
                    // stale pooled socket surfaces as ConnectionReset via
                    // chain_has_transient_io, NOT a MAC failure), and tls.rs
                    // already treats 1.2 as the known-good ceiling for these
                    // managed endpoints, so there's nothing to gain by burning an
                    // attempt on 1.3 first and escalating immediately stays robust
                    // regardless of max_attempts. The latch is set only after the
                    // probe gets an HTTP response; unrelated endpoints never
                    // auto-downgrade. rebuild(true) applies BOTH a fresh pool and
                    // the 1.2 cap, curing the stale-session and hostile-middlebox
                    // flavors at once.
                    let try_tls12 = atomcode_config::tls::should_try_fallback(
                        url,
                        was_capped,
                        e.is_connect() || tls_corruption,
                    );
                    let wait = retry::compute_backoff(attempt, policy);
                    tokio::time::sleep(wait).await;
                    // Rebuild the client for the classes a fresh pool actually
                    // cures: the half-open-reuse class (a stale pooled socket
                    // surfaces as ConnectionReset/EOF/TimedOut in the chain, or as
                    // hyper's IncompleteMessage with no io cause) and TLS record
                    // corruption (a desynced/mangled pooled TLS session). A plain
                    // connect-refused / DNS / slow-gateway retry is NOT fixed by a
                    // new pool, so rebuilding there would only churn a healthy pool
                    // (extra TLS handshakes) and re-read proxy env on every attempt.
                    // Safe on the OPEN path: no bytes consumed; a rebuild failure
                    // keeps the old client and is returned explicitly.
                    if try_tls12 || retry::is_stale_connection_error(&e) || tls_corruption {
                        // `capped` = is the REBUILT client at a TLS-1.2 ceiling.
                        // Carry it into `tls12_probe` (not bare `try_tls12`) so the
                        // flag stays sticky while the client remains capped: if a
                        // follow-up corruption retry keeps the 1.2 cap without
                        // re-triggering `try_tls12`, a later success must still
                        // latch the working downgrade for future clients.
                        let capped = try_tls12 || was_capped;
                        client.rebuild(capped)?;
                        tracing::info!(
                            phase = "request_open",
                            attempt,
                            tls12 = capped,
                            tls12_fallback = try_tls12,
                            "provider connection pool rebuilt before retry"
                        );
                        tls12_probe = capped;
                    }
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

/// Map kernel `Message`s onto OpenAI-compatible wire `messages[]`.
///
/// `supports_vision` gates image content: when FALSE, a user message's images are
/// dropped and only its caption text is sent (as a STRING). This is what keeps a
/// resumed conversation whose history contains an image from 400ing against a
/// text-only model (`glm-5.2 is not a multimodal model`) on every turn — v1
/// `OpenAiProvider::format_messages` had the same degrade; the v2 port lost it.
fn format_messages(
    messages: &[Message],
    policy: ReasoningPolicy,
    field: ReasoningField,
    supports_vision: bool,
) -> Vec<Value> {
    let mut out = Vec::with_capacity(messages.len());
    // Strict OpenAI-compatible chat templates (including Qwen/vLLM) require
    // system instructions to precede the conversation and often accept only
    // one system entry. Old snapshots can still contain late system context,
    // so lift and coalesce it before preserving the remaining message order.
    for m in messages.iter().filter(|m| m.role == Role::System) {
        super::push_system_coalesced(&mut out, &m.text);
    }
    for m in messages {
        match m.role {
            Role::System => continue,
            Role::User => {
                if m.images.is_empty() || !supports_vision {
                    // Text-only (no images), OR a vision-incapable target: `content`
                    // stays a STRING. For the vision-incapable case the image bytes are
                    // dropped and only the caption (with our `[Image #N]` marker) survives
                    // — a multimodal array here 400s the whole request on a text model.
                    out.push(json!({ "role": "user", "content": m.text }));
                } else {
                    // Multimodal: `content` becomes an array — text part first (if any),
                    // then each image as an OpenAI `image_url` base64 data URL. NOTE on
                    // compatibility: OpenAI/DeepSeek accept an image-only message (no text
                    // part); a stricter server might require text — that's a provider
                    // contract, not ours. `json!()` escapes any special chars in the data
                    // URL to valid JSON; the provider unescapes on decode.
                    let mut parts: Vec<Value> = Vec::with_capacity(m.images.len() + 1);
                    if !m.text.is_empty() {
                        parts.push(json!({ "type": "text", "text": m.text }));
                    }
                    for img in &m.images {
                        // Harden the wire shape at this L1 boundary (the kernel only stores
                        // + forwards): an image with no payload carries no information → skip
                        // it rather than emit a degenerate `data:...;base64,` URL; an empty
                        // media_type falls back to a generic type so the URL stays well-formed.
                        if img.data.is_empty() {
                            continue;
                        }
                        let media_type = if img.media_type.is_empty() {
                            "application/octet-stream"
                        } else {
                            img.media_type.as_str()
                        };
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{media_type};base64,{}", img.data) },
                        }));
                    }
                    // Degenerate input (all images had empty data AND no text) → fall back
                    // to a STRING so we never emit an empty content array a server rejects.
                    if parts.is_empty() {
                        out.push(json!({ "role": "user", "content": m.text }));
                    } else {
                        out.push(json!({ "role": "user", "content": parts }));
                    }
                }
            }
            Role::Assistant => {
                let mut obj = Map::new();
                obj.insert("role".into(), json!("assistant"));
                // `content` MUST always be present (even empty): DeepSeek/SiliconFlow
                // reject an assistant message that omits it.
                obj.insert("content".into(), json!(m.text));
                if !m.tool_calls.is_empty() {
                    let tcs: Vec<Value> = m
                        .tool_calls
                        .iter()
                        .map(|tc| {
                            // `arguments` is a RAW json string. VALID json passes through
                            // VERBATIM (OpenAI expects a string here; no re-parse keeps the
                            // request prefix byte-stable across turns for the prefix cache).
                            // Only INVALID json is repaired here — e.g. a weak model's
                            // unescaped Windows path (`C:\Users\…`, where `\U` is not a legal
                            // JSON escape) that got stored into history. Without this, replaying
                            // that history to a strict gateway (`json.loads(arguments)`) 400s the
                            // ENTIRE request, every turn. Mirrors v1 core's openai.rs guard:
                            // repair, then wrap-as-`{"input":…}` if still unsalvageable, so we
                            // never put non-JSON on the wire.
                            let args = if serde_json::from_str::<Value>(&tc.arguments).is_ok() {
                                tc.arguments.clone()
                            } else {
                                let repaired =
                                    crate::tools::repair::repair_tool_args(&tc.name, &tc.arguments);
                                if serde_json::from_str::<Value>(&repaired).is_ok() {
                                    repaired
                                } else {
                                    json!({ "input": tc.arguments }).to_string()
                                }
                            };
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": { "name": tc.name, "arguments": args },
                            })
                        })
                        .collect();
                    obj.insert("tool_calls".into(), json!(tcs));
                }
                match policy {
                    // Requires a non-empty value on every assistant message: echo
                    // the reasoning, or the placeholder when none was captured.
                    // Always under `reasoning_content`, whatever the server was heard
                    // streaming: the models that require the echo answer 400 when it
                    // is missing, and their own APIs take it under that name. A
                    // gateway that renamed their thinking to `reasoning` on the way
                    // out but forwards requests as they are would turn the other
                    // name into that 400; under this name the worst case is a
                    // server that ignores it (vLLM 0.16+), which is where it stood.
                    ReasoningPolicy::Include => {
                        let echo = m
                            .reasoning
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(REASONING_PLACEHOLDER);
                        obj.insert(ReasoningField::ReasoningContent.key().into(), json!(echo));
                    }
                    // Retain the train of thought without noise: echo only when this
                    // turn actually produced reasoning; send nothing otherwise (no
                    // placeholder), so a non-thinking turn adds no reasoning. Under the
                    // name the server was heard streaming it: these models tolerate
                    // the echo's absence, so a wrong name costs nothing, and the right
                    // one is what lets vLLM 0.16+ hand it to the chat template.
                    ReasoningPolicy::Preserve => {
                        if let Some(r) = m.reasoning.as_deref().filter(|s| !s.is_empty()) {
                            obj.insert(field.key().into(), json!(r));
                        }
                    }
                    ReasoningPolicy::Exclude => {}
                }
                out.push(Value::Object(obj));
            }
            Role::Tool => {
                // Tool RESULT. tool_call_id is required; skip a malformed one.
                let Some(id) = m.tool_call_id.as_deref().filter(|s| !s.is_empty()) else {
                    continue;
                };
                // NOTE: `is_error` has no OpenAI-compatible wire field; the error text
                // is already inside `content`.
                out.push(json!({ "role": "tool", "tool_call_id": id, "content": m.text }));
            }
        }
    }
    out
}

/// Build the full chat/completions request body. Deterministic: keys come from a
/// BTreeMap-backed `Map` (sorted on serialize), values are ordered literals, and the
/// neutral defaults (Auto tool_choice, None temperature) are OMITTED so the request
/// is byte-identical to "no opinion".
fn build_request_body(
    model: &str,
    messages: &[Message],
    tools: &[ToolDef],
    options: &ChatOptions,
    cfg: &OpenAiCompatConfig,
    policy: ReasoningPolicy,
    field: ReasoningField,
) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert(
        "messages".into(),
        json!(format_messages(
            messages,
            policy,
            field,
            cfg.supports_vision
        )),
    );
    body.insert("stream".into(), json!(true));
    body.insert("stream_options".into(), json!({ "include_usage": true }));

    if let Some(mt) = options.max_tokens.or(cfg.max_tokens) {
        body.insert(chat_output_limit_field(&cfg.base_url).into(), json!(mt));
    }
    if let Some(t) = options.temperature {
        body.insert("temperature".into(), json!(t));
    }
    if supports_tool_choice(model) {
        match &options.tool_choice {
            ToolChoice::Auto => {} // omit → byte-identical to "no opinion"
            ToolChoice::Required => {
                body.insert("tool_choice".into(), json!("required"));
            }
            ToolChoice::Specific(name) => {
                body.insert(
                    "tool_choice".into(),
                    json!({ "type": "function", "function": { "name": name } }),
                );
            }
            ToolChoice::None => {
                body.insert("tool_choice".into(), json!("none"));
            }
        }
    }
    if !options.prefer_no_thinking || !disable_reasoning(&mut body, cfg, model, false) {
        if let Some(effort) = options
            .reasoning_effort
            .filter(|_| cfg.supports_reasoning_effort)
        {
            body.insert("reasoning_effort".into(), json!(effort_str(effort)));
        }
        if !options.prefer_no_thinking {
            if let Some(thinking) =
                thinking_body_value(cfg.thinking_type.as_deref(), cfg.thinking_keep.as_deref())
            {
                body.insert("thinking".into(), thinking);
            }
        }
    }
    if !tools.is_empty() {
        let t: Vec<Value> = tools
            .iter()
            .map(|td| {
                let parameters = normalize_openai_tool_schema(&td.parameters);
                json!({
                    "type": "function",
                    "function": {
                        "name": td.name,
                        "description": td.description,
                        "parameters": parameters,
                    }
                })
            })
            .collect();
        body.insert("tools".into(), json!(t));
    }
    Value::Object(body)
}

/// Normalize tool parameter schemas for strict OpenAI-compatible gateways.
///
/// JSON Schema permits an object schema to omit `properties`, but LM Studio's
/// chat-completions validator requires it to be an object. Keep the neutral
/// kernel schema untouched and add the empty map only at this wire boundary.
/// Recurse so externally supplied MCP/plugin schemas with nested object fields
/// receive the same compatibility treatment as built-in tools.
fn normalize_openai_tool_schema(schema: &Value) -> Value {
    let mut normalized = schema.clone();
    normalize_openai_tool_schema_in_place(&mut normalized);
    normalized
}

pub(crate) fn shared_normalize_tool_schema(schema: &Value) -> Value {
    normalize_openai_tool_schema(schema)
}

fn normalize_openai_tool_schema_in_place(schema: &mut Value) {
    let Value::Object(map) = schema else {
        return;
    };

    // Some strict OpenAI-compatible validators (observed on Volcano Ark
    // `kimi-k3-1-pro`) reject a bare `enum` without `type` with a 400, although
    // JSON Schema permits it. Only a non-empty enum whose values all share one
    // scalar kind gets the matching `type`; the enum itself still constrains the
    // exact values, so `number` covers integer literals safely. Empty, mixed,
    // null-bearing, and object/array enums are left untouched.
    if !map.contains_key("type") {
        if let Some(kind) = map.get("enum").and_then(homogeneous_scalar_enum_type) {
            map.insert("type".into(), Value::String(kind.into()));
        }
    }

    let allows_object = match map.get("type") {
        Some(Value::String(kind)) => kind == "object",
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "object"),
        _ => false,
    };
    if allows_object && !map.contains_key("properties") {
        map.insert("properties".into(), Value::Object(Map::new()));
    }
    // Some strict OpenAI-compatible validators (observed on a self-hosted DeepSeek
    // gateway) require an object schema's `required` to be an ARRAY and reject its
    // ABSENCE with "Invalid schema … null is not of type array" — which 400'd every
    // turn as soon as an all-optional-param tool (`code_review`, `list_directory`, …)
    // was in the tool list. An empty `[]` is semantically identical (no required
    // properties) and satisfies them. Wire-boundary only; the neutral kernel schema
    // stays untouched. Recurses, so nested objects + MCP/plugin schemas get it too.
    if allows_object && !map.contains_key("required") {
        map.insert("required".into(), Value::Array(Vec::new()));
    }

    // Traverse only values that are themselves JSON Schemas. Literal-bearing
    // keywords such as `const`, `enum`, `default`, and `examples` must remain
    // byte-for-byte unchanged even when their data resembles a schema.
    if let Some(Value::Object(properties)) = map.get_mut("properties") {
        for child in properties.values_mut() {
            normalize_openai_tool_schema_in_place(child);
        }
    }
    for key in ["items", "prefixItems", "anyOf", "oneOf", "allOf"] {
        if let Some(child) = map.get_mut(key) {
            normalize_openai_tool_schema_children(child);
        }
    }
    if let Some(child) = map.get_mut("additionalProperties") {
        if !child.is_boolean() {
            normalize_openai_tool_schema_in_place(child);
        }
    }
    for key in ["$defs", "definitions"] {
        if let Some(Value::Object(definitions)) = map.get_mut(key) {
            for child in definitions.values_mut() {
                normalize_openai_tool_schema_in_place(child);
            }
        }
    }
}

fn homogeneous_scalar_enum_type(values: &Value) -> Option<&'static str> {
    let Value::Array(values) = values else {
        return None;
    };
    let kind_of = |value: &Value| match value {
        Value::String(_) => Some("string"),
        Value::Bool(_) => Some("boolean"),
        Value::Number(_) => Some("number"),
        _ => None,
    };
    let (first, rest) = values.split_first()?;
    let kind = kind_of(first)?;
    rest.iter()
        .all(|value| kind_of(value) == Some(kind))
        .then_some(kind)
}

fn normalize_openai_tool_schema_children(children: &mut Value) {
    match children {
        Value::Array(items) => {
            for child in items {
                normalize_openai_tool_schema_in_place(child);
            }
        }
        child => normalize_openai_tool_schema_in_place(child),
    }
}

/// DeepSeek V4 thinking models reject the `tool_choice` control parameter while
/// still accepting tools in auto mode. This is a model protocol constraint, not an
/// endpoint property: compatible gateways and fallback routes enforce it too.
///
/// The family test is version-parsed (shared with the reasoning-policy classifier)
/// rather than a literal `contains("deepseek-v4")`, so the rename
/// `deepseek-v4.1-flash` → `deepseek-flash` and a future `deepseek-v5` are still
/// recognized instead of silently regaining the rejected parameter.
fn supports_tool_choice(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase().replace(['_', ' '], "-");
    !super::reasoning::deepseek_thinking_v4_plus(&model)
}

/// Legacy model-name hint for DeepSeek V4. New runtime construction must prefer
/// the concrete endpoint capability carried by [`OpenAiCompatConfig`]; identical
/// model ids can expose different controls behind different gateways.
pub fn reason_effort_applicable(model: &str) -> bool {
    // Only the DeepSeek-V4 thinking family takes a top-level `reasoning_effort`;
    // others reject/ignore it. Version-parsed (shared with the reasoning-policy
    // classifier) so the `deepseek-flash` rename and future versions still match.
    // Same `_`/space normalization as `supports_tool_choice` so both agree on a
    // model id that arrives with underscores or spaces.
    let model = model.trim().to_ascii_lowercase().replace(['_', ' '], "-");
    super::reasoning::deepseek_thinking_v4_plus(&model)
}

/// A rejected value, an incompatible combination, or a missing reasoning
/// history item says nothing about support for the parameter itself.
fn rejects_parameter(error: &Value, fields: &[&str]) -> bool {
    let code = error["code"].as_str();
    if matches!(code, Some("unsupported_value" | "invalid_value")) {
        return false;
    }
    if let Some(param) = error["param"].as_str() {
        if !fields.contains(&param) {
            return false;
        }
        if matches!(code, Some("unsupported_parameter" | "unknown_parameter")) {
            return true;
        }
    }
    // Some compatible endpoints send just a message, or only that. Match the subject of
    // the rejection, never a field mentioned in an explanation or example.
    let message = error["message"].as_str().or_else(|| error.as_str());
    let message = message.unwrap_or_default().trim().to_ascii_lowercase();
    // What is said before the name of a parameter nobody knows, and after it.
    const BEFORE: &[&str] = &[
        "unsupported parameter",
        "unknown parameter",
        "unrecognized parameter",
        "unrecognized request argument supplied",
        "unrecognized request argument",
        "argument not supported on this model",
        "argument not supported with this model",
        "unknown field",
        "unrecognized field",
    ];
    const AFTER: &[&str] = &[
        "not supported",
        "is not supported",
        "is not supported with this model",
        "is not supported by this model",
        "is not supported for this model",
        "extra inputs are not permitted",
    ];
    let before = BEFORE
        .iter()
        .find_map(|words| message.strip_prefix(words))
        .or_else(|| {
            let (_, after) = message.split_once(" does not support ")?;
            let after = after.strip_prefix("the ").unwrap_or(after);
            after.strip_prefix("parameter")
        });
    let quotes = ['\'', '"', '`'];
    let subject = before.unwrap_or(&message);
    let subject = subject.trim_start_matches([':', ' ']);
    let subject = subject.trim_start_matches(quotes);
    fields.iter().any(|field| {
        let Some(rest) = subject.strip_prefix(field) else {
            return false;
        };
        let rest = rest.trim_start_matches(quotes).trim_end_matches('.');
        let explained = rest.trim_start_matches([':', ' ']);
        AFTER.contains(&explained) || (before.is_some() && rest.is_empty())
    })
}

/// Build Kimi's `thinking` request-body object from the two flat config fields. `None`
/// when both are unset, so the caller omits the whole key. Byte-for-byte port of v1's
/// `thinking_body_value`.
fn thinking_body_value(thinking_type: Option<&str>, thinking_keep: Option<&str>) -> Option<Value> {
    if thinking_type.is_none() && thinking_keep.is_none() {
        return None;
    }
    let mut obj = Map::new();
    if let Some(t) = thinking_type {
        obj.insert("type".into(), json!(t));
    }
    if let Some(k) = thinking_keep {
        obj.insert("keep".into(), json!(k));
    }
    Some(Value::Object(obj))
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
        // Broadened: also retry stale-keep-alive resets (is_connect()==false).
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

/// Extract a human-readable error detail from a provider's JSON error body, covering
/// the common envelope shapes so a clean message surfaces regardless of vendor:
/// - FastAPI / AtomGit-gateway: `{"detail":{"message":…}}` or `{"detail":"…"}`
/// - OpenAI / Anthropic: `{"error":{"message","type","code"}}` (kept as the tagged
///   `[type/code] message` form via [`parse_error_obj`])
/// - Top-level `{"code","message"}` (e.g. GLM `{"code":"1113","message":"余额不足…"}`)
/// Falls back to the truncated raw body when nothing parses. Mirrors
/// `atomcode_core::provider::extract_error_message`'s shape list (kept LOCAL — L1 must
/// not depend on core). Previously only the `error` object was handled, so GLM-style
/// top-level `message` bodies dumped raw JSON into the user-facing error.
pub(crate) fn extract_error_detail(text: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text.trim()) {
        if let Some(detail) = v.get("detail") {
            if detail.is_object() {
                return parse_error_obj(detail);
            }
            if let Some(s) = detail.as_str() {
                return truncate_msg(s.trim());
            }
        }
        if let Some(err) = v.get("error") {
            if err.is_object() {
                return parse_error_obj(err);
            }
            if let Some(s) = err.as_str() {
                return truncate_msg(s.trim());
            }
        }
        if v.get("message").and_then(|m| m.as_str()).is_some() {
            return parse_error_obj(&v);
        }
    }
    truncate_msg(text)
}

/// Format an OpenAI-compatible error OBJECT (`{"message","type","code"}`) as a readable
/// "[type/code] message" one-liner carrying BOTH the error CODE and the REASON.
pub(crate) fn parse_error_obj(err: &serde_json::Value) -> String {
    let msg = err
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .trim();
    let typ = err
        .get("type")
        .and_then(|t| t.as_str())
        .filter(|s| !s.is_empty());
    // `code` may be a string OR a number (vendors differ) — normalize to a string.
    let code = err.get("code").and_then(|c| match c {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    });
    let tag = match (typ, code) {
        (Some(t), Some(c)) => format!("[{t}/{c}] "),
        (Some(t), None) => format!("[{t}] "),
        (None, Some(c)) => format!("[{c}] "),
        (None, None) => String::new(),
    };
    truncate_msg(&format!("{tag}{msg}"))
}

/// Extract the provider's STRUCTURED error code from an error object: `code` (string or
/// number) if present, else fall back to `type`. For `ProviderError.code`.
fn error_code_value(code: &serde_json::Value) -> Option<String> {
    match code {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn error_code(err: &serde_json::Value) -> Option<String> {
    err.get("code").and_then(error_code_value).or_else(|| {
        err.get("type")
            .and_then(|t| t.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
    })
}

/// Extract a code from either the standard nested `error` envelope or vendor-style
/// top-level `{code,message}` responses.
pub(crate) fn provider_error_code(envelope: &serde_json::Value) -> Option<String> {
    envelope
        .get("error")
        .and_then(error_code)
        .or_else(|| envelope.get("detail").and_then(error_code))
        .or_else(|| envelope.get("code").and_then(error_code_value))
}

/// Recover the HTTP status embedded in an in-band SSE error object. Gateways such
/// as OpenRouter open the stream with HTTP 200, then relay an upstream failure
/// (often a rate-limit) as `data: {"error":{"code":<status>,..}}`, where `code` is
/// the upstream HTTP status. Only treat it as one when it is a plausible HTTP status
/// (100–599), so vendor-specific numeric codes (e.g. billing `1113`) are not
/// mislabeled. Returns `None` for string codes that are not pure HTTP status numbers.
pub(crate) fn inband_error_http_status(err: &serde_json::Value) -> Option<u16> {
    let n = match err.get("code")? {
        serde_json::Value::Number(n) => n.as_u64()?,
        serde_json::Value::String(s) => s.trim().parse::<u64>().ok()?,
        _ => return None,
    };
    let n = u16::try_from(n).ok()?;
    (100..=599).contains(&n).then_some(n)
}

/// Whether a JSON error a gateway sent with HTTP 200 is worth retrying, and the
/// HTTP status it carries in-band when it names one.
///
/// A status in the error (`"code": 401`) decides it the way a real status would.
/// Failing that, a code or type naming something no retry changes — the key, the
/// balance, the model, the request itself — is not retried: retried, a wrong key
/// cost the whole retry budget, with backoff, before the person was told. Anything
/// else (an overload, a rate limit, an error with no code at all) is retried as
/// before — a brief outage recovered that way.
fn json_error_retry(body: &str) -> (bool, Option<u16>) {
    const PERMANENT: &[&str] = &[
        "invalid_api_key",
        "authentication",
        "unauthorized",
        "permission",
        "forbidden",
        "quota",
        "billing",
        "balance",
        "model_not_found",
        "not_found",
        "invalid_request",
        "context_length",
        // Content moderation: it is for the person to resend or reword
        // (`super::content_blocked` says so), not for the loop to retry.
        "data_inspection",
        "content_filter",
        "content_policy",
    ];
    let Ok(envelope) = serde_json::from_str::<serde_json::Value>(body) else {
        return (true, None);
    };
    let inner = envelope.get("error").unwrap_or(&envelope);
    if let Some(status) = inband_error_http_status(inner) {
        return (retry::is_retryable_status(status), Some(status));
    }
    let named = [
        provider_error_code(&envelope),
        inner
            .get("type")
            .and_then(|t| t.as_str())
            .map(str::to_string),
    ];
    let permanent = named.iter().flatten().any(|name| {
        let name = name.to_ascii_lowercase();
        PERMANENT.iter().any(|mark| name.contains(mark))
    });
    (!permanent, None)
}

// `friendly_http_error` (was here) moved to the shared `provider` module so
// every protocol wraps auth/billing codes identically; see `super::friendly_http_error`.

// ---------------------------------------------------------------------------
// SSE decoding (unit-testable, no network)
// ---------------------------------------------------------------------------

/// Fragments one reply's tool calls may come in. A guard against a stream that never
/// ends, above what a real one needs: a server that sends token by token passes 20,000
/// with one long file. Its size is limited on its own.
const MAX_TOOL_CALL_DELTAS: usize = 400_000;

/// Upper bound on a streamed tool-call `index`. The index pads `tool_calls` up to
/// its value, so an out-of-range one from a buggy/malicious server (e.g.
/// `index: 999_999_999`) would allocate a gigantic vector → OOM. Real responses
/// index parallel tool calls densely from 0 and never approach this; a larger index
/// is malformed and its delta is dropped. Generous so legitimate high fan-out is
/// never rejected, while keeping the buffer trivially small.
const MAX_TOOL_CALLS: usize = 256;

/// Upper bound on one SSE line, and on the unterminated tail the decoder keeps
/// between chunks. This is a defensive client limit, not an SSE protocol limit:
/// gateways may batch payloads, so even syntactically valid larger lines are
/// refused. Without a cap, an endpoint that never sends `\n` could grow
/// [`SseDecoder::buf`] until the process is OOM-killed.
const MAX_SSE_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Stateful Server-Sent-Events decoder. Feed it raw byte chunks; it returns whole
/// kernel `StreamEvent`s. Splitting tool-call assembly + usage buffering out here (vs
/// inline in the network loop) makes the wire→event mapping deterministic and
/// testable from recorded bytes.
struct SseDecoder {
    /// The address this body answered and the content type it claimed, for the
    /// error a body with no event stream in it gets. `None` in tests that feed
    /// bytes directly.
    reading: Option<(String, String)>,
    /// Whether any `data:` line arrived. A streaming reply without one is not a
    /// stream at all — see [`Self::finish`].
    saw_data: bool,
    /// The start of whatever arrived that is not SSE (a web page, a JSON error),
    /// kept short, to show in that error.
    stray: String,
    buf: Vec<u8>,
    /// Largest one line (or its unterminated tail) may grow before the decoder
    /// refuses the stream. See [`MAX_SSE_LINE_BYTES`].
    max_line_bytes: usize,
    /// Largest argument body all calls may accumulate together. See
    /// [`MAX_RESPONSE_TOOL_ARG_BYTES`].
    max_tool_arg_bytes: usize,
    /// Argument bytes taken in so far, across every call of the response.
    tool_arg_bytes: usize,
    /// Per-index `(id, name, accumulated_args)` for in-flight tool calls.
    tool_calls: Vec<(String, String, String)>,
    last_usage: Option<TokenUsage>,
    truncated: bool,
    done: bool,
    /// True once the provider's response id has been emitted (emit it exactly once).
    response_id_seen: bool,
    /// True once the provider-reported model has been emitted.
    response_model_seen: bool,
    seen_finish: bool,
    tool_call_delta_count: usize,
    /// The slot the last tool-call delta landed in, so a delta that carries
    /// neither `index` nor `id` (a bare argument continuation from a gateway that
    /// omits both) appends to the call it is continuing rather than to slot 0.
    last_tool_idx: usize,
    /// The slot of each `index` that was used again for another call.
    moved_slots: Vec<(usize, usize)>,
    /// Reasoning that arrived in the content channel, for a model whose serving
    /// layer has no reasoning parser configured. Per decoder, so an unclosed
    /// block cannot reach the next response — see [`InlineThink`].
    think: super::reasoning::InlineThink,
    /// Observe the original content field without changing its meaning/output.
    content_marker: super::content_marker::ContentMarker,
    /// Where to record the name thinking came under in its own field, for the
    /// provider to answer in. `None` in tests that feed bytes directly.
    heard: Option<std::sync::Arc<HeardReasoningField>>,
}

impl SseDecoder {
    fn new() -> Self {
        Self {
            reading: None,
            saw_data: false,
            stray: String::new(),
            buf: Vec::new(),
            max_line_bytes: MAX_SSE_LINE_BYTES,
            max_tool_arg_bytes: MAX_RESPONSE_TOOL_ARG_BYTES,
            tool_arg_bytes: 0,
            tool_calls: Vec::new(),
            last_usage: None,
            truncated: false,
            done: false,
            response_id_seen: false,
            response_model_seen: false,
            seen_finish: false,
            tool_call_delta_count: 0,
            last_tool_idx: 0,
            moved_slots: Vec::new(),
            think: super::reasoning::InlineThink::new(),
            content_marker: super::content_marker::ContentMarker::default(),
            heard: None,
        }
    }

    /// Where the call a delta names by `index` is kept.
    fn slot_of(&self, index: usize) -> usize {
        self.moved_slots
            .iter()
            .find(|(moved, _)| *moved == index)
            .map_or(index, |(_, slot)| *slot)
    }

    /// Whether `delta` opens a call of its own although `slot` already holds one: some
    /// gateways number every parallel call 0, each sent whole. Put together by the
    /// number alone they were one call with several calls' arguments in a row, under
    /// the last one's name. A new id is not enough to go by — others give every
    /// fragment of one call a new one — so the call before must also be complete.
    fn is_another_call(&self, slot: usize, delta: &DeltaToolCall) -> bool {
        let Some((id, _, arguments)) = self.tool_calls.get(slot) else {
            return false;
        };
        let names_one = delta
            .function
            .as_ref()
            .and_then(|f| f.name.as_deref())
            .is_some_and(|name| !name.is_empty());
        let other_id = delta
            .id
            .as_deref()
            .is_some_and(|new| !new.is_empty() && !id.is_empty() && new != id);
        names_one && other_id && serde_json::from_str::<serde::de::IgnoredAny>(arguments).is_ok()
    }

    /// Assign once, after assembly: the resulting ID is then shared by execution,
    /// persistence and every subsequent request. Never invent IDs per serialization.
    fn take_tool_calls(&mut self) -> Vec<(String, String, String)> {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut calls = std::mem::take(&mut self.tool_calls);
        let mut used: std::collections::HashSet<String> =
            calls.iter().map(|(id, _, _)| id.clone()).collect();
        for (id, name, _) in &mut calls {
            if !name.is_empty() && id.trim().is_empty() {
                loop {
                    let sequence = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let at = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos();
                    let candidate = format!("call_ac_{at:x}_{sequence:x}");
                    if used.insert(candidate.clone()) {
                        *id = candidate;
                        break;
                    }
                }
            }
        }
        calls
    }

    /// Decode the body `url` answered, which claimed to be `content_type`.
    fn reading(mut self, url: &str, content_type: &str) -> Self {
        self.reading = Some((url.to_string(), content_type.to_string()));
        self
    }

    fn hearing(mut self, heard: std::sync::Arc<HeardReasoningField>) -> Self {
        self.heard = Some(heard);
        self
    }

    /// Keep the start of a line that is not SSE, for the error a body with no
    /// event stream in it gets. Comments, blank lines and the other SSE fields
    /// are part of a stream and are not kept.
    fn note_stray(&mut self, line: &str) {
        // Enough for a JSON error envelope to be read whole; the head shown for a
        // web page is cut much shorter where it is said.
        const KEEP: usize = 2000;
        let line = line.trim();
        if line.is_empty()
            || line.starts_with(':')
            || ["event:", "id:", "retry:"]
                .iter()
                .any(|f| line.starts_with(f))
            || self.stray.chars().count() >= KEEP
        {
            return;
        }
        if !self.stray.is_empty() {
            self.stray.push(' ');
        }
        self.stray.extend(line.chars().take(KEEP));
    }

    /// Feed a chunk of raw bytes; decode UTF-8 only when a whole line is ready.
    /// Scan only new bytes: an incomplete line is appended in place, never
    /// rescanned or copied wholesale on the next chunk. Complete lines already
    /// in a chunk are borrowed directly. Framing and amortized buffering are
    /// linear in received bytes, including lines fragmented across chunks.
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
        let limit = self.max_line_bytes;
        self.fail_incomplete(
            "sse_line_too_large",
            &format!(
                "provider stream line exceeded the {limit}-byte limit; the response was \
                 refused instead of buffering it without bound"
            ),
        )
    }

    /// Test-only override for the line cap, so the boundary can be exercised
    /// without allocating a production-sized (16 MiB) line.
    #[cfg(test)]
    fn with_line_cap(mut self, cap: usize) -> Self {
        self.max_line_bytes = cap;
        self
    }

    /// Test-only override for the response argument cap, so the boundary can be
    /// exercised without allocating a production-sized (16 MiB) argument body.
    #[cfg(test)]
    fn with_arg_cap(mut self, cap: usize) -> Self {
        self.max_tool_arg_bytes = cap;
        self
    }

    /// True once a NON-EMPTY `finish_reason` has been seen — the model's own
    /// "message complete" signal. After this point a trailing transport EOF
    /// (e.g. a gateway closing the keep-alive after the final event but before
    /// the `[DONE]` sentinel, which rustls surfaces as a missing TLS
    /// close_notify / `UnexpectedEof`) is benign, not a truncation.
    fn seen_finish(&self) -> bool {
        self.seen_finish
    }

    fn fail_incomplete(&mut self, code: &str, message: &str) -> Vec<StreamEvent> {
        self.done = true;
        self.buf = Vec::new();
        self.tool_calls.clear();
        tracing::warn!(error_origin = code, "provider stream diagnostic");
        let mut out = Vec::new();
        // A failed response still consumed the usage the provider reported.
        // Deliver it before the terminal error, since consumers stop at Error.
        if let Some(usage) = self.last_usage.take() {
            out.push(StreamEvent::Usage(usage));
        }
        out.push(StreamEvent::Error(ProviderError {
            code: Some(code.into()),
            message: message.into(),
            retryable: false,
            ..Default::default()
        }));
        out
    }

    /// HTTP EOF is success only after a terminal signal. A complete HTTP body
    /// can still contain an incomplete SSE response; never flush its pending
    /// tool arguments into an executable call or claim its text is complete.
    fn finish(&mut self) -> Vec<StreamEvent> {
        if self.done {
            return Vec::new();
        }
        let mut out = Vec::new();
        // Some gateways omit the final newline as well as [DONE]. Parse the
        // last line before deciding whether its finish_reason completed us.
        if !self.buf.is_empty() {
            if self.buf.len() > self.max_line_bytes {
                return self.line_too_large();
            }
            let pending = std::mem::take(&mut self.buf);
            let text = String::from_utf8_lossy(&pending);
            self.process_line(text.trim_end_matches('\r'), &mut out);
        }
        if self.done {
            return out;
        }
        // Preserve empty-response recovery and non-SSE/JSON error diagnostics.
        if self.seen_finish || !self.saw_data {
            out.extend(self.finish_completed());
            return out;
        }
        self.done = true;
        if let Some(usage) = self.last_usage.take() {
            out.push(StreamEvent::Usage(usage));
        }
        out.push(StreamEvent::Error(retry::ended_unfinished(
            "finish_reason / [DONE]",
        )));
        out
    }

    /// The response header's request id, for a reply that ended with nothing in
    /// it and never named itself: the only handle left on what went wrong.
    fn missing_response_id(&mut self, header: &Option<String>) -> Option<StreamEvent> {
        if self.response_id_seen {
            return None;
        }
        let id = header.clone()?;
        self.response_id_seen = true;
        Some(StreamEvent::ResponseId(id))
    }

    /// Finalize an explicit completion, flushing buffered tool calls and usage.
    fn finish_completed(&mut self) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if self.done {
            return out;
        }
        // A body that ended without a single `data:` line but was not empty is
        // not a stream: a gateway's web page for a path it does not serve (200,
        // text/html — One API / New API answer an unknown path this way), a JSON
        // error sent with a 200. Decoded as a stream it was an empty reply, and
        // an empty reply is retried as an upstream flake — five times, and then
        // the person was told to retry. No retry fixes an address, so it is an
        // error that says what came back. An empty body stays an empty reply.
        if !self.saw_data {
            let rest = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned();
            self.note_stray(&rest);
            if !self.stray.is_empty() {
                let (url, content_type) = self.reading.clone().unwrap_or_default();
                let shown = display_endpoint(&url);
                self.done = true;
                // A JSON error where the stream should be is the API refusing —
                // an overload or a rate limit some gateways send as 200. The
                // address is right: say what the server said. Whether the loop
                // retries it is the error's own business (`json_error_retry`):
                // an overload may pass, a wrong key or an empty balance will not.
                let body = self.stray.trim_start();
                if body.starts_with('{') || body.starts_with('[') {
                    let detail = extract_error_detail(body);
                    let (retryable, http_status) = json_error_retry(body);
                    tracing::warn!(
                        error_origin = "json_error_body",
                        "provider stream diagnostic"
                    );
                    out.push(StreamEvent::Error(ProviderError {
                        retryable,
                        http_status,
                        message: super::content_blocked(&detail).unwrap_or_else(|| {
                            atomcode_config::i18n::t(
                                atomcode_config::i18n::Msg::ChatUpstreamErrorBody {
                                    url: &shown,
                                    detail: &detail,
                                },
                            )
                            .into_owned()
                        }),
                        code: Some("upstream_error_body".to_string()),
                        ..Default::default()
                    }));
                    return out;
                }
                tracing::warn!(
                    error_origin = "not_an_event_stream",
                    "provider stream diagnostic"
                );
                let suggestion = version_suggestion(&url);
                let head: String = self.stray.chars().take(200).collect();
                out.push(StreamEvent::Error(ProviderError {
                    retryable: false,
                    message: atomcode_config::i18n::t(
                        atomcode_config::i18n::Msg::ChatNotAnEventStream {
                            url: &shown,
                            content_type: if content_type.is_empty() {
                                "?"
                            } else {
                                &content_type
                            },
                            head: &head,
                            suggestion: suggestion.as_deref(),
                        },
                    )
                    .into_owned(),
                    code: Some("not_an_event_stream".to_string()),
                    ..Default::default()
                }));
                return out;
            }
        }
        // Whatever the stripper was still holding: an unclosed `<think>` means
        // the block never ended, and showing nothing would be worse than
        // showing it as the thinking it is.
        let held = self.think.flush();
        if !held.visible.is_empty() {
            out.push(StreamEvent::TextDelta(held.visible));
        }
        if !held.reasoning.is_empty() {
            out.push(StreamEvent::Reasoning(held.reasoning));
        }
        for (id, name, args) in self.take_tool_calls() {
            // A tool call with NO function name is UNDISPATCHABLE: executors resolve tools
            // BY NAME, so emitting one buys a guaranteed failed round trip — a 0ms
            // "unknown tool" result that burns a round and, on hosts that classify tools
            // by name, is reported as an UNKNOWN (hence destructive, approval-gated) call.
            // A slot reaches this state whenever a gateway sends an `id`, or argument
            // fragments, at an index whose `function.name` never arrives — including the
            // placeholder slots this loop pads out for sparse `index` values. Dropping it
            // leaves the round tool-call-free, which the agent loop already handles
            // (empty-response re-issue); that is strictly better than dispatching a name
            // that cannot resolve.
            if name.is_empty() {
                continue;
            }
            out.push(StreamEvent::ToolCall(ToolCall {
                id,
                name,
                arguments: args,
            }));
        }
        if let Some(u) = self.last_usage.take() {
            out.push(StreamEvent::Usage(u));
        }
        out.push(StreamEvent::Done {
            truncated: self.truncated,
        });
        self.done = true;
        out
    }

    fn process_line(&mut self, line: &str, out: &mut Vec<StreamEvent>) {
        let Some(data) = line.strip_prefix("data:") else {
            // `event:`/`:comment`/blank lines are ignored; anything else is kept
            // (briefly) in case the whole body turns out not to be a stream.
            if !self.saw_data {
                self.note_stray(line);
            }
            return;
        };
        self.saw_data = true;
        let data = data.trim();
        if data == "[DONE]" {
            // An explicit [DONE] is a completion signal even when the gateway
            // omitted finish_reason. Flush accumulated calls, usage, then Done.
            // `finish_completed()` does exactly this (and is a
            // no-op if already done). Calling it here — instead of emitting
            // only usage + Done — closes the gap where a gateway that reports
            // ONLY `finish_reason:""` (never a real non-empty reason) and ends
            // with `[DONE]` would otherwise drop its buffered tool call, since
            // "" is treated as non-terminal and never triggers the flush above.
            out.extend(self.finish_completed());
            return;
        }
        if data.is_empty() {
            return;
        }
        let chunk: ChunkResponse = match serde_json::from_str(data) {
            Ok(c) => c,
            Err(_) => {
                // A non-empty, non-`[DONE]` `data:` payload that is not valid JSON is
                // garbage from the gateway — comment (`:`) / blank / empty-`data:`
                // keepalives were already filtered above. Surface it as a content-free
                // Malformed SIGNAL so the kernel retries it with a distinct "格式异常"
                // notice, instead of silently dropping it (which looked identical to a
                // truly empty 200 and conflated the two faults).
                out.push(StreamEvent::Malformed);
                return;
            }
        };
        // Surface the provider's own response id ONCE (cross-ref upstream logs).
        if !self.response_id_seen {
            if let Some(id) = chunk.id.as_deref().filter(|s| !s.is_empty()) {
                self.response_id_seen = true;
                out.push(StreamEvent::ResponseId(id.to_string()));
            }
        }
        if !self.response_model_seen {
            if let Some(model) = chunk.model.as_deref().filter(|s| !s.is_empty()) {
                self.response_model_seen = true;
                out.push(StreamEvent::ResponseModel(model.to_string()));
            }
        }
        // A mid-stream provider error chunk: surface it (code + reason). Gateways
        // (e.g. OpenRouter) relay an upstream failure — often a rate-limit — as an
        // in-band error object over an HTTP-200 SSE stream. Recover its HTTP status
        // from the error `code` so the kernel's status-aware handling applies (in
        // particular the mid-stream 429 retry, which is safe when no content has
        // streamed yet) instead of treating every in-stream error as a status-less,
        // non-retryable failure that terminates the turn.
        // (Previously such chunks were silently dropped.)
        if let Some(err) = &chunk.error {
            tracing::warn!(
                error_origin = "inband_error_object",
                "provider stream diagnostic"
            );
            let http_status = inband_error_http_status(err);
            out.push(StreamEvent::Error(ProviderError {
                retryable: http_status.is_some_and(retry::is_retryable_status),
                message: {
                    let detail = parse_error_obj(err);
                    super::content_blocked(&detail)
                        .unwrap_or_else(|| format!("provider error: {detail}"))
                },
                http_status,
                code: error_code(err),
                retry_after_secs: None, // mid-stream error: no response headers
            }));
            self.done = true;
            return;
        }
        if let Some(u) = chunk.usage {
            self.last_usage = Some(map_usage(u));
        }
        // OpenAI-compatible streams carry a single choice per chunk.
        let Some(choice) = chunk.choices.into_iter().next() else {
            return;
        };
        // A refusal or an unknown terminal is not a complete response. Reject
        // before flushing pending calls, including calls carried in this chunk.
        if let Some(reason) = choice
            .finish_reason
            .as_deref()
            .filter(|reason| !reason.is_empty())
        {
            let failure = match reason {
                "stop" | "tool_calls" | "function_call" | "length" => None,
                "content_filter" => Some((
                    "content_filter",
                    atomcode_config::i18n::Msg::ProviderOutputFiltered,
                )),
                _ => Some((
                    "unsupported_finish_reason",
                    atomcode_config::i18n::Msg::ProviderFinishUnknown,
                )),
            };
            if let Some((code, message)) = failure {
                out.extend(self.fail_incomplete(code, &atomcode_config::i18n::t(message)));
                return;
            }
        }
        if let Some(c) = choice.delta.content {
            self.content_marker.observe(&c);
            if !c.is_empty() {
                // A `<think>` block here is reasoning that came down the wrong
                // channel; it goes out of the right one rather than to the
                // screen. Ordinary content passes through untouched.
                let split = self.think.feed(&c);
                if !split.visible.is_empty() {
                    out.push(StreamEvent::TextDelta(split.visible));
                }
                if !split.reasoning.is_empty() {
                    out.push(StreamEvent::Reasoning(split.reasoning));
                }
            }
        }
        // The thinking in its own field, under either of the two names in use
        // (see `Delta::reasoning`). `reasoning_content` wins when both carry
        // text; an empty one counts as absent, so a gateway that fills one name
        // with `""` while translating does not hide the other. The name it came
        // under is the name the next request hands it back under.
        let reasoning = match (
            choice.delta.reasoning_content.filter(|r| !r.is_empty()),
            choice.delta.reasoning.filter(|r| !r.is_empty()),
        ) {
            (Some(r), _) => Some((ReasoningField::ReasoningContent, r)),
            (None, Some(r)) => Some((ReasoningField::Reasoning, r)),
            (None, None) => None,
        };
        if let Some((field, r)) = reasoning {
            if let Some(heard) = &self.heard {
                heard.heard(field);
            }
            out.push(StreamEvent::Reasoning(r));
        }
        if let Some(tcs) = choice.delta.tool_calls {
            if self.seen_finish {
                out.extend(self.finish_completed());
                return;
            }
            for tc in tcs {
                if self.tool_call_delta_count >= MAX_TOOL_CALL_DELTAS {
                    out.extend(self.fail_incomplete(
                        "tool_call_delta_limit",
                        &atomcode_config::i18n::t(
                            atomcode_config::i18n::Msg::ProviderToolDeltasTooMany,
                        ),
                    ));
                    return;
                }
                self.tool_call_delta_count += 1;
                // Which call this delta belongs to. `index` is authoritative when
                // present. When it is absent — some OpenAI-compatible gateways omit
                // it — fall back to the call `id`, matching an existing call or
                // opening a new one, the way ai-sdk does. Keying everything to 0
                // (the old `unwrap_or(0)`) merged parallel calls into one corrupt
                // call whose arguments were several calls concatenated. A delta with
                // neither index nor id is a bare continuation of the most recent.
                let idx = if let Some(i) = tc.index {
                    let slot = self.slot_of(i);
                    if self.is_another_call(slot, &tc) {
                        if self.tool_calls.len() >= MAX_TOOL_CALLS {
                            continue;
                        }
                        let slot = self.tool_calls.len();
                        self.moved_slots.retain(|(index, _)| *index != i);
                        self.moved_slots.push((i, slot));
                        slot
                    } else {
                        slot
                    }
                } else if let Some(id) = tc.id.as_deref().filter(|s| !s.is_empty()) {
                    match self.tool_calls.iter().position(|e| e.0 == id) {
                        Some(pos) => pos,
                        None => {
                            if self.tool_calls.len() >= MAX_TOOL_CALLS {
                                continue;
                            }
                            self.tool_calls
                                .push((String::new(), String::new(), String::new()));
                            self.tool_calls.len() - 1
                        }
                    }
                } else {
                    self.last_tool_idx
                };
                // Bound the index BEFORE it pads the vector: an out-of-range value
                // (e.g. `index: 999_999_999`) would otherwise push ~a billion slots →
                // OOM. Real responses index densely from 0; a huge sparse index is
                // malformed, so drop that delta rather than allocate for it.
                if idx >= MAX_TOOL_CALLS {
                    continue;
                }
                while self.tool_calls.len() <= idx {
                    self.tool_calls
                        .push((String::new(), String::new(), String::new()));
                }
                self.last_tool_idx = idx;
                // Refuse an oversized argument body before copying the fragment.
                // The delta count limits HOW MANY fragments arrive; this bounds
                // HOW MUCH all calls of the response may accumulate together.
                if let Some(args) = tc
                    .function
                    .as_ref()
                    .and_then(|function| function.arguments.as_ref())
                {
                    let total = self.tool_arg_bytes.saturating_add(args.len());
                    if total > self.max_tool_arg_bytes {
                        out.extend(self.fail_incomplete(
                            "tool_call_arguments_too_large",
                            &tool_args_too_large_message(),
                        ));
                        return;
                    }
                    self.tool_arg_bytes = total;
                }
                let entry = &mut self.tool_calls[idx];
                let mut delta_id: Option<String> = None;
                let mut delta_name: Option<String> = None;
                let mut delta_args = String::new();
                if let Some(id) = tc.id {
                    if !id.is_empty() {
                        entry.0 = id.clone(); // first non-empty wins (ModelScope sends "" later)
                        delta_id = Some(id);
                    }
                }
                if let Some(f) = tc.function {
                    if let Some(name) = f.name {
                        if !name.is_empty() {
                            entry.1 = name.clone(); // guard: GPT-5 repeats name as "" after chunk 1
                            delta_name = Some(name);
                        }
                    }
                    if let Some(args) = f.arguments {
                        entry.2.push_str(&args);
                        delta_args = args;
                    }
                }
                // Emit the STREAMING fragment for live display — the WHOLE ToolCall is
                // still buffered + emitted at finish_reason for EXECUTION. Skip a no-op
                // fragment that carried nothing new this chunk.
                if delta_id.is_some() || delta_name.is_some() || !delta_args.is_empty() {
                    out.push(StreamEvent::ToolCallDelta {
                        index: idx as u32,
                        id: delta_id,
                        name: delta_name,
                        arguments: delta_args,
                    });
                }
            }
        }
        // Only a NON-EMPTY finish_reason is terminal. SenseNova's free
        // `deepseek-v4-flash` sends `"finish_reason":""` (empty string, not
        // null) on EVERY chunk — including the reasoning and tool_call-fragment
        // chunks that precede the real `"tool_calls"`. Arming `seen_finish` on
        // the empty string makes the `if self.seen_finish { return }` guard
        // above discard every subsequent tool_call delta, so the whole call is
        // dropped and the model shows "0 工具". Treat "" as non-terminal.
        if let Some(fr) = choice.finish_reason.filter(|s| !s.is_empty()) {
            tracing::info!(finish_reason = %fr, "provider finish reason");
            self.seen_finish = true;
            if fr == "length" {
                self.truncated = true;
                self.tool_calls.clear();
                return;
            }
            for (id, name, args) in self.take_tool_calls() {
                // Same rule as `finish()`: a nameless tool call cannot be dispatched, so
                // dropping it beats emitting a call that is certain to fail.
                if name.is_empty() {
                    continue;
                }
                out.push(StreamEvent::ToolCall(ToolCall {
                    id,
                    name,
                    arguments: args,
                }));
            }
        }
    }
}

fn map_usage(u: ChunkUsage) -> TokenUsage {
    let cached = u
        .prompt_cache_hit_tokens // DeepSeek
        .or(u.cached_tokens) // GLM / Zhipu
        .or_else(|| u.prompt_tokens_details.and_then(|d| d.cached_tokens)) // OpenAI
        .unwrap_or(0);
    // DeepSeek-compatible gateways may omit the aggregate while still reporting
    // the exact cache split. Normalize that wire variant to the kernel contract:
    // `prompt` is total input and `cached` is the cache-read subset.
    let prompt = u.prompt_tokens.unwrap_or_else(|| {
        u.prompt_cache_hit_tokens
            .unwrap_or(0)
            .saturating_add(u.prompt_cache_miss_tokens.unwrap_or(0))
    });
    TokenUsage {
        prompt,
        completion: u.completion_tokens.unwrap_or(0),
        cached,
    }
}

// ---------------------------------------------------------------------------
// Wire chunk types (deserialize)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ChunkResponse {
    /// The provider's own response/completion id (same across all chunks).
    #[serde(default)]
    id: Option<String>,
    /// Provider-reported model identity (may be an alias or the actual routed model).
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<ChunkUsage>,
    /// A mid-stream provider error envelope: `data: {"error":{...}}`. Some
    /// OpenAI-compatible gateways send this instead of (or before) closing the stream.
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Delta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    /// The same thinking under vLLM's name. vLLM made `reasoning` its standard
    /// field and is retiring `reasoning_content`, which DeepSeek and SGLang
    /// still send. A model served by vLLM — directly, or through a gateway that
    /// forwards its chunks as they are — streams its whole thinking phase here
    /// with an empty `content`. Read under the other name only, those chunks
    /// produce no event at all: the stream looks idle until an idle timeout
    /// cuts the request off, and the thinking that did arrive is dropped.
    ///
    /// A field of its own rather than `#[serde(alias = "reasoning")]`: a gateway
    /// translating between protocols may send both names in one chunk, and an
    /// alias makes that a duplicate-field error that fails the whole chunk.
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<DeltaToolCall>>,
}

#[derive(Deserialize)]
struct DeltaToolCall {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FuncDelta>,
}

#[derive(Deserialize)]
struct FuncDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct ChunkUsage {
    #[serde(default)]
    prompt_tokens: Option<u32>,
    #[serde(default)]
    completion_tokens: Option<u32>,
    #[serde(default)]
    prompt_cache_hit_tokens: Option<u32>,
    #[serde(default)]
    prompt_cache_miss_tokens: Option<u32>,
    #[serde(default)]
    cached_tokens: Option<u32>,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Deserialize)]
struct PromptTokensDetails {
    #[serde(default)]
    cached_tokens: Option<u32>,
}

/// Feed `lines` synthetic SSE deltas in chunks of `per_chunk` lines.
///
/// Benchmark-only: `benches/core.rs` is a separate crate and cannot name the
/// private decoder. The return value is the number of decoded events, so the
/// harness has a real result to keep the work from being optimized away.
#[cfg(feature = "bench")]
pub(crate) fn bench_sse_feed(lines: usize, per_chunk: usize) -> usize {
    const DELTA: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n";
    let per_chunk = per_chunk.max(1);
    let mut decoder = SseDecoder::new();
    let mut decoded = 0usize;
    let mut chunk = String::new();
    for index in 0..lines {
        chunk.push_str(DELTA);
        if (index + 1) % per_chunk == 0 {
            decoded += decoder.feed(chunk.as_bytes()).len();
            chunk.clear();
        }
    }
    if !chunk.is_empty() {
        decoded += decoder.feed(chunk.as_bytes()).len();
    }
    decoded + decoder.finish().len()
}

// ---------------------------------------------------------------------------
// Tests (deterministic, no network)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{RequestSigningError, SignedAuth};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct RecoveringSigner {
        generation: AtomicUsize,
        recoveries: AtomicUsize,
    }

    #[derive(Clone, Copy)]
    enum RecoveryFailure {
        Transient,
        ReauthenticationRequired,
        Local,
    }

    struct FailingRecoverySigner(RecoveryFailure);

    #[async_trait]
    impl RequestSigner for FailingRecoverySigner {
        fn sign(&self, _body: &[u8]) -> Result<SignedAuth, RequestSigningError> {
            Ok(SignedAuth {
                bearer: Some("rejected-token".to_string()),
                ..Default::default()
            })
        }

        async fn recover_unauthorized(
            &self,
            _rejected: &SignedAuth,
        ) -> Result<bool, RequestSigningError> {
            Err(match self.0 {
                RecoveryFailure::Transient => {
                    RequestSigningError::RecoveryTransient("broker unavailable".to_string())
                }
                RecoveryFailure::ReauthenticationRequired => {
                    RequestSigningError::ReauthenticationRequired("refresh rejected".to_string())
                }
                RecoveryFailure::Local => {
                    RequestSigningError::SigningFailed("auth store unavailable".to_string())
                }
            })
        }
    }

    #[async_trait]
    impl RequestSigner for RecoveringSigner {
        fn sign(&self, _body: &[u8]) -> Result<SignedAuth, RequestSigningError> {
            Ok(SignedAuth {
                bearer: Some(format!("token-{}", self.generation.load(Ordering::SeqCst))),
                ..Default::default()
            })
        }

        async fn recover_unauthorized(
            &self,
            rejected: &SignedAuth,
        ) -> Result<bool, RequestSigningError> {
            assert_eq!(rejected.bearer.as_deref(), Some("token-0"));
            self.recoveries.fetch_add(1, Ordering::SeqCst);
            self.generation.store(1, Ordering::SeqCst);
            Ok(true)
        }
    }

    // ---- a base_url that misses its version path ------------------------------------------

    async fn open_err(base: &str) -> ProviderError {
        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig::new("k", base, "m")).unwrap();
        match provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
        {
            Err(e) => e,
            Ok(stream) => {
                let events: Vec<_> = stream.collect().await;
                events
                    .into_iter()
                    .find_map(|e| match e {
                        StreamEvent::Error(e) => Some(e),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("the request was expected to fail"))
            }
        }
    }

    /// A base_url without its version path (`https://api.x.com` for
    /// `https://api.x.com/v1`) reaches a path the server does not have. The error
    /// used to be the server's own words — `HTTP 404: Invalid URL (POST
    /// /chat/completions)` — with nothing saying which address was asked or that
    /// the base_url is the thing to fix. It now names both, and the version path
    /// to try.
    #[tokio::test]
    async fn a_missing_endpoint_names_the_address_and_the_base_url() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(404).set_body_string(
                r#"{"error":{"message":"Invalid URL (POST /chat/completions)","type":"invalid_request_error"}}"#,
            ))
            .mount(&server)
            .await;
        let err = open_err(&server.uri()).await;
        assert_eq!(err.http_status, Some(404));
        assert!(!err.retryable);
        let m = &err.message;
        assert!(
            m.contains(&format!("{}/chat/completions", server.uri())),
            "{m}"
        );
        assert!(m.contains("base_url"), "{m}");
        assert!(
            m.contains(&format!("{}/v1", server.uri())),
            "suggests the version path: {m}"
        );
        assert!(m.contains("Invalid URL"), "keeps what the server said: {m}");
    }

    /// A base_url that already has a version path is not told to add one.
    #[tokio::test]
    async fn a_versioned_base_url_is_not_told_to_add_v1() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404).set_body_string("404 page not found"))
            .mount(&server)
            .await;
        let base = format!("{}/api/paas/v4", server.uri());
        let err = open_err(&base).await;
        let m = &err.message;
        assert!(m.contains("base_url"), "{m}");
        assert!(!m.contains(&format!("{base}/v1")), "{m}");
    }

    /// A 404 that says the MODEL does not exist is about the model name, not the
    /// address — the base_url is right, and saying otherwise sends the person to
    /// fix the wrong thing.
    #[tokio::test]
    async fn a_missing_model_is_not_blamed_on_the_base_url() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404).set_body_string(
                r#"{"error":{"message":"The model `m` does not exist or you do not have access to it.","code":"model_not_found"}}"#,
            ))
            .mount(&server)
            .await;
        let err = open_err(&format!("{}/v1", server.uri())).await;
        assert!(!err.message.contains("base_url"), "{}", err.message);
    }

    /// OpenRouter's answer for a model it took down — "No endpoints found for
    /// …", with no "model" in it — is about the model too: the person is told
    /// to switch models with `/model`, not to fix a base_url that is right.
    #[tokio::test]
    async fn a_model_with_no_endpoints_says_switch_models() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404).set_body_string(
                r#"{"error":{"message":"No endpoints found for stealth/space-bunny-alpha.","code":404}}"#,
            ))
            .mount(&server)
            .await;
        let err = open_err(&format!("{}/v1", server.uri())).await;
        let m = &err.message;
        assert!(!m.contains("base_url"), "{m}");
        assert!(m.contains("/model"), "{m}");
        assert!(
            m.contains("No endpoints found for stealth/space-bunny-alpha"),
            "{m}"
        );
    }

    /// Only OpenRouter's "no endpoints" is told to switch models. Its data-policy
    /// form is fixed in the person's privacy settings, and another provider's
    /// "model not found" is as likely a typo in the profile — both keep the
    /// server's own words.
    #[test]
    fn only_a_model_routed_nowhere_is_told_to_switch() {
        assert!(no_endpoint_for_the_model(
            "No endpoints found for stealth/space-bunny-alpha."
        ));
        assert!(!no_endpoint_for_the_model(
            "No endpoints found matching your data policy (Free model publication)."
        ));
        assert!(!no_endpoint_for_the_model(
            "The model `gpt-5o` does not exist or you do not have access to it."
        ));
    }

    /// A gateway that answers an unknown path with its web page (200, text/html —
    /// One API / New API do this) used to decode as an empty reply: the turn was
    /// retried as an upstream flake five times and then told the person to retry.
    /// It is an error now, not retried, that says what came back and why.
    #[tokio::test]
    async fn a_web_page_where_a_stream_should_be_is_an_error_not_an_empty_reply() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(
                    "<!doctype html><html><head><title>New API</title></head><body><div id=root></div></body></html>",
                    "text/html; charset=utf-8",
                ),
            )
            .mount(&server)
            .await;
        let err = open_err(&server.uri()).await;
        assert!(!err.retryable, "no retry can fix an address");
        let m = &err.message;
        assert!(m.contains("text/html"), "{m}");
        assert!(m.contains("base_url"), "{m}");
        assert!(
            m.contains(&format!("{}/chat/completions", server.uri())),
            "{m}"
        );
        assert!(m.contains(&format!("{}/v1", server.uri())), "{m}");
    }

    /// A gateway that answers an overload with 200 and a JSON error, instead of a
    /// stream, has an address that is right: the error is passed on in its own
    /// words and may be retried — it was retried before, as an empty reply, and a
    /// brief outage recovered. Blaming the base_url would send the person to
    /// break a working setup.
    #[tokio::test]
    async fn a_json_error_where_a_stream_should_be_is_passed_on_and_retried() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"{"error":{"message":"upstream overloaded, try again later"}}"#,
                "application/json",
            ))
            .mount(&server)
            .await;
        let err = open_err(&format!("{}/v1", server.uri())).await;
        assert!(err.retryable, "a transient refusal may be retried");
        assert!(
            err.message.contains("upstream overloaded"),
            "{}",
            err.message
        );
        assert!(!err.message.contains("base_url"), "{}", err.message);
    }

    /// A 200 with a JSON error is retried only when a retry could help: an
    /// overload may pass, a wrong key, an empty balance or a missing model will not.
    #[test]
    fn a_json_error_sent_with_200_is_retried_only_when_a_retry_could_help() {
        for (body, retry, status) in [
            (r#"{"error":{"message":"upstream overloaded"}}"#, true, None),
            (
                r#"{"error":{"message":"slow down","type":"rate_limit_error"}}"#,
                true,
                None,
            ),
            (
                r#"{"error":{"message":"busy","code":503}}"#,
                true,
                Some(503),
            ),
            (
                r#"{"error":{"message":"too many","code":"429"}}"#,
                true,
                Some(429),
            ),
            (
                r#"{"error":{"message":"bad key","code":401}}"#,
                false,
                Some(401),
            ),
            (
                r#"{"error":{"message":"Incorrect API key","type":"invalid_request_error","code":"invalid_api_key"}}"#,
                false,
                None,
            ),
            (
                r#"{"error":{"message":"no money","code":"insufficient_quota"}}"#,
                false,
                None,
            ),
            (
                r#"{"error":{"message":"no such model","code":"model_not_found"}}"#,
                false,
                None,
            ),
            (
                r#"{"code":"authentication_error","message":"denied"}"#,
                false,
                None,
            ),
            ("[1,2", true, None),
        ] {
            assert_eq!(json_error_retry(body), (retry, status), "{body}");
        }
    }

    /// End to end: a wrong key sent with 200 reaches the loop as final.
    #[tokio::test]
    async fn a_wrong_key_sent_with_200_is_not_retried() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"{"error":{"message":"Incorrect API key provided","code":"invalid_api_key"}}"#,
                "application/json",
            ))
            .mount(&server)
            .await;
        let err = open_err(&format!("{}/v1", server.uri())).await;
        assert!(!err.retryable, "{}", err.message);
        assert!(err.message.contains("Incorrect API key"), "{}", err.message);
    }

    /// A reply with nothing in it at all is still the upstream flake it always was
    /// (retried by the loop), not an address problem.
    #[tokio::test]
    async fn an_empty_reply_is_still_just_empty() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200).insert_header("content-type", "text/event-stream"),
            )
            .mount(&server)
            .await;
        let provider =
            OpenAiCompatProvider::new(OpenAiCompatConfig::new("k", server.uri(), "m")).unwrap();
        let events: Vec<_> = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .unwrap()
            .collect()
            .await;
        assert!(
            !events.iter().any(|e| matches!(e, StreamEvent::Error(_))),
            "{events:?}"
        );
    }

    /// The address a message names never carries a credential or a query string.
    #[test]
    fn the_address_shown_leaves_credentials_and_queries_out() {
        let shown =
            super::display_endpoint("https://me:secret@gw.example.com/chat/completions?key=abc");
        assert_eq!(shown, "https://gw.example.com/chat/completions");
    }

    #[tokio::test]
    async fn refreshable_signer_recovers_one_401_and_resigns_retry() {
        // Authentication replay is bounded too; standalone callers preserve
        // their historical one-refresh behavior. This test uses real sockets.
        for total in [None, Some(1), Some(2)] {
            let server = MockServer::start().await;
            let responses = std::sync::Arc::new(AtomicUsize::new(0));
            let sequence = responses.clone();
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .respond_with(move |_request: &wiremock::Request| {
                    if sequence.fetch_add(1, Ordering::SeqCst) == 0 {
                        ResponseTemplate::new(401).set_body_string("expired")
                    } else {
                        ResponseTemplate::new(200)
                            .insert_header("content-type", "text/event-stream")
                            .set_body_string("data: [DONE]\n\n")
                    }
                })
                .expect(if total == Some(1) { 1 } else { 2 })
                .mount(&server)
                .await;

            let signer = std::sync::Arc::new(RecoveringSigner {
                generation: AtomicUsize::new(0),
                recoveries: AtomicUsize::new(0),
            });
            let mut cfg =
                OpenAiCompatConfig::new("unused", format!("{}/v1", server.uri()), "test-model");
            cfg.request_signer = Some(signer.clone());
            let provider = OpenAiCompatProvider::new(cfg).unwrap();

            let mut options = ChatOptions::default();
            let budget = total.map(|n| {
                atomcode_kernel::provider::RequestRecoveryBudget::new(n, Duration::from_secs(300))
            });
            if let Some(budget) = &budget {
                budget.try_attempt().unwrap();
            }
            options.request_recovery = budget.clone();
            let result = provider
                .chat_stream(&[Message::user("hi")], &[], &options)
                .await;
            if total == Some(1) {
                let error = result
                    .err()
                    .expect("auth recovery must not bypass the shared cap");
                assert_eq!(error.code.as_deref(), Some("request_recovery_exhausted"));
                assert_eq!(server.received_requests().await.unwrap().len(), 1);
                assert_eq!(budget.as_ref().unwrap().snapshot().attempts, 1);
                continue;
            }
            let stream = result.expect("401 recovery should reopen the request");
            let events: Vec<_> = stream.collect().await;
            assert!(events
                .iter()
                .any(|event| matches!(event, StreamEvent::Done { .. })));
            assert_eq!(signer.recoveries.load(Ordering::SeqCst), 1);

            let requests = server.received_requests().await.unwrap();
            let authorization: Vec<_> = requests
                .iter()
                .map(|request| {
                    request.headers["authorization"]
                        .to_str()
                        .unwrap()
                        .to_string()
                })
                .collect();
            assert_eq!(authorization, ["Bearer token-0", "Bearer token-1"]);
            if let Some(budget) = budget {
                assert_eq!(budget.snapshot().attempts, 2);
            }
        }
    }

    #[tokio::test]
    async fn refreshable_signer_stops_after_second_401() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string(
                r#"{"error":{"message":"Gitcode auth: token rejected (token-1)"}}"#,
            ))
            .expect(3)
            .mount(&server)
            .await;

        let signer = std::sync::Arc::new(RecoveringSigner {
            generation: AtomicUsize::new(0),
            recoveries: AtomicUsize::new(0),
        });
        let mut cfg =
            OpenAiCompatConfig::new("unused", format!("{}/v1", server.uri()), "test-model");
        cfg.request_signer = Some(signer.clone());
        let provider = OpenAiCompatProvider::new(cfg).unwrap();

        let error = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .err()
            .expect("a second 401 must terminate recovery");
        assert_eq!(error.http_status, Some(401));
        assert_eq!(error.code.as_deref(), Some("fresh_credential_rejected"));
        assert!(!error.retryable);
        assert!(
            error.message.contains("Gitcode auth: token rejected"),
            "what the gateway said is the evidence: {}",
            error.message
        );
        assert!(!error.message.contains("token-1"), "{}", error.message);
        assert_eq!(signer.recoveries.load(Ordering::SeqCst), 1);
    }

    /// #1300: one gateway instance refuses the token another one accepts.
    #[tokio::test]
    async fn a_fresh_credential_refused_once_is_resent() {
        // `None`: no shared allowance. `Some(2)`: it runs out at the second
        // 401, which must surface as itself and not as an exhausted budget.
        for total in [Some(2), None] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(401).set_body_string("token rejected"))
                .up_to_n_times(2)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    "text/event-stream",
                ))
                .mount(&server)
                .await;
            let signer = std::sync::Arc::new(RecoveringSigner {
                generation: AtomicUsize::new(0),
                recoveries: AtomicUsize::new(0),
            });
            let mut cfg =
                OpenAiCompatConfig::new("unused", format!("{}/v1", server.uri()), "test-model");
            cfg.request_signer = Some(signer.clone());
            let budget = total.map(|total| {
                let budget = atomcode_kernel::provider::RequestRecoveryBudget::new(
                    total,
                    Duration::from_secs(60),
                );
                budget.try_attempt().unwrap();
                budget
            });
            let options = ChatOptions {
                request_recovery: budget,
                ..Default::default()
            };
            let result = OpenAiCompatProvider::new(cfg)
                .unwrap()
                .chat_stream(&[Message::user("hi")], &[], &options)
                .await;
            if total.is_some() {
                let error = result.err().expect("no attempt left to resend with");
                assert_eq!(error.code.as_deref(), Some("fresh_credential_rejected"));
                assert_eq!(server.received_requests().await.unwrap().len(), 2);
            } else {
                let events: Vec<_> = result.expect("the resend is accepted").collect().await;
                assert!(events
                    .iter()
                    .any(|e| matches!(e, StreamEvent::TextDelta(t) if t == "ok")));
                assert_eq!(server.received_requests().await.unwrap().len(), 3);
            }
            assert_eq!(signer.recoveries.load(Ordering::SeqCst), 1);
        }
    }

    /// An empty reply carries the header's request id when its body named none;
    /// a reply with an id of its own keeps that one.
    #[tokio::test]
    async fn an_empty_reply_is_identified_by_the_response_header() {
        for (body, expected) in [
            ("", "req-header-1"),
            ("data: [DONE]\n\n", "req-header-1"),
            (
                "data: {\"id\":\"chatcmpl-1\",\"choices\":[]}\n\ndata: [DONE]\n\n",
                "chatcmpl-1",
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("x-request-id", "req-header-1")
                        .set_body_raw(body, "text/event-stream"),
                )
                .mount(&server)
                .await;
            let provider =
                OpenAiCompatProvider::new(OpenAiCompatConfig::new("k", server.uri(), "m")).unwrap();
            let events: Vec<_> = provider
                .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
                .await
                .unwrap()
                .collect()
                .await;
            let ids: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    StreamEvent::ResponseId(id) => Some(id.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(ids, [expected], "{body:?}");
        }
    }

    async fn recovery_failure(kind: RecoveryFailure) -> ProviderError {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string("expired"))
            .expect(1)
            .mount(&server)
            .await;
        let mut cfg =
            OpenAiCompatConfig::new("unused", format!("{}/v1", server.uri()), "test-model");
        cfg.request_signer = Some(std::sync::Arc::new(FailingRecoverySigner(kind)));
        OpenAiCompatProvider::new(cfg)
            .unwrap()
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .err()
            .expect("recovery failure must terminate this OPEN")
    }

    #[tokio::test]
    async fn recovery_failure_preserves_transient_permanent_and_local_semantics() {
        let transient = recovery_failure(RecoveryFailure::Transient).await;
        assert!(transient.retryable);
        assert_eq!(
            transient.code.as_deref(),
            Some("authentication_refresh_transient")
        );
        assert!(transient.message.contains("broker unavailable"));

        let permanent = recovery_failure(RecoveryFailure::ReauthenticationRequired).await;
        assert!(!permanent.retryable);
        assert_eq!(permanent.code.as_deref(), Some("authentication_expired"));
        assert!(permanent.message.contains("/login"));

        let local = recovery_failure(RecoveryFailure::Local).await;
        assert!(!local.retryable);
        assert_eq!(local.code.as_deref(), Some("request_signing_failed"));
        assert!(local.message.contains("auth store unavailable"));
    }

    /// Fails to sign `failures` times, then signs.
    struct FlakySigner {
        failures: usize,
        calls: AtomicUsize,
        error: RequestSigningError,
    }

    #[async_trait]
    impl RequestSigner for FlakySigner {
        fn sign(&self, _body: &[u8]) -> Result<SignedAuth, RequestSigningError> {
            if self.calls.fetch_add(1, Ordering::SeqCst) < self.failures {
                return Err(self.error.clone());
            }
            Ok(SignedAuth {
                bearer: Some("signed".to_string()),
                ..Default::default()
            })
        }
    }

    async fn open_with_flaky_signer(
        failures: usize,
        error: RequestSigningError,
    ) -> (Option<ProviderError>, usize, usize) {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw("data: [DONE]\n\n", "text/event-stream"),
            )
            .mount(&server)
            .await;
        let signer = std::sync::Arc::new(FlakySigner {
            failures,
            calls: AtomicUsize::new(0),
            error,
        });
        let mut cfg =
            OpenAiCompatConfig::new("unused", format!("{}/v1", server.uri()), "test-model");
        cfg.request_signer = Some(signer.clone());
        cfg.retry = RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        };
        let opened = OpenAiCompatProvider::new(cfg)
            .unwrap()
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await;
        let sent = server.received_requests().await.unwrap().len();
        (opened.err(), signer.calls.load(Ordering::SeqCst), sent)
    }

    #[tokio::test]
    async fn an_outage_while_refreshing_the_login_is_retried_and_a_refusal_is_not() {
        let outage = || RequestSigningError::RecoveryTransient("broker unavailable".to_string());
        let (error, signed, sent) = open_with_flaky_signer(2, outage()).await;
        assert!(error.is_none(), "{error:?}");
        assert_eq!((signed, sent), (3, 1));

        let (error, signed, sent) = open_with_flaky_signer(usize::MAX, outage()).await;
        let error = error.expect("the outage outlasted the attempts");
        assert!(error.retryable);
        assert_eq!(
            error.code.as_deref(),
            Some("authentication_refresh_transient")
        );
        assert_eq!((signed, sent), (3, 0));

        let refused = RequestSigningError::CredentialsUnavailable("log in first".to_string());
        let (error, signed, sent) = open_with_flaky_signer(usize::MAX, refused).await;
        let error = error.expect("a refusal is final");
        assert!(!error.retryable);
        assert_eq!(error.code.as_deref(), Some("authentication_unavailable"));
        assert_eq!((signed, sent), (1, 0));

        // An expired login says so however it was found out.
        let expired =
            RequestSigningError::ReauthenticationRequired("Failed to refresh token".to_string());
        let (error, signed, sent) = open_with_flaky_signer(usize::MAX, expired).await;
        let error = error.expect("a refusal is final");
        assert!(!error.retryable);
        assert_eq!(error.code.as_deref(), Some("authentication_expired"));
        assert_eq!(error.message, authentication_expired_error(401).message);
        assert_eq!((signed, sent), (1, 0));
    }

    async fn open_failure_request_count(
        owner: atomcode_kernel::provider::RateLimitRetryOwner,
        budgeted: bool,
        status: u16,
    ) -> usize {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let mut cfg = OpenAiCompatConfig::new("test", format!("{}/v1", server.uri()), "test-model");
        cfg.retry = RetryPolicy {
            max_attempts: 2,
            base_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        };
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        let mut options = ChatOptions::default();
        options.rate_limit_retry_owner = owner;
        if budgeted {
            let budget =
                atomcode_kernel::provider::RequestRecoveryBudget::new(6, Duration::from_secs(300));
            budget.try_attempt().unwrap(); // caller reserves its provider invocation
            options.request_recovery = Some(budget);
        }
        let result = provider.chat_stream(&[], &[], &options).await;
        assert!(matches!(result, Err(e) if e.http_status == Some(status)));
        server.received_requests().await.unwrap().len()
    }

    #[tokio::test]
    async fn per_call_owner_controls_real_429_open_retries() {
        use atomcode_kernel::provider::RateLimitRetryOwner::{Kernel, Provider};

        assert_eq!(open_failure_request_count(Provider, false, 429).await, 2);
        assert_eq!(open_failure_request_count(Kernel, false, 429).await, 1);
        // Existing real-I/O test: all adapter backoffs are ZERO. Budgeted
        // native calls surface the first 5xx as well as the first 429.
        assert_eq!(open_failure_request_count(Provider, false, 503).await, 2);
        assert_eq!(open_failure_request_count(Kernel, true, 503).await, 1);
        assert_eq!(open_failure_request_count(Kernel, true, 429).await, 1);
    }

    // Classification lock for every supported vision naming rule plus a
    // representative text-only negative.
    #[test]
    fn model_suggests_vision_classification_lock() {
        for m in [
            "gpt-4-vision-preview",
            "glm-4v",
            "qwen2-vl-7b",
            "vl-max",
            "got-ocr2",
            "grok-4v",
            "step-4.1v",
            "gpt-4o-mini",
            "claude-3-5-sonnet",
            "claude-sonnet-4-6",
            "claude-opus-4-8",
            "claude-haiku-4-5",
            "gemini-2.0-flash",
            "pixtral-12b",
            "llava-1.6",
            "qvq-72b",
        ] {
            assert!(model_suggests_vision(m), "should be vision: {m}");
        }
        for m in [
            "glm-5.2",
            "deepseek-v4",
            "gpt-4-turbo",
            "claude-2.1",
            "o3-mini",
        ] {
            assert!(!model_suggests_vision(m), "should be text-only: {m}");
        }
    }

    // A vendor prefix is a fact about the route, not about the model. Every
    // `starts_with` rule looks at the front of the string, so before the
    // last-segment normalization not one of them fired on a prefixed id:
    // OpenRouter's `anthropic/claude-opus-4.1` was classified blind, and an
    // image pasted for it was degraded to a caption in silence. This is the
    // classification the paste gate and the degrade path both read.
    #[test]
    fn a_vendor_prefixed_id_is_classified_by_its_model_segment() {
        for m in [
            "anthropic/claude-opus-4.1",
            "anthropic/claude-sonnet-4-6",
            "openai/gpt-4o",
            "google/gemini-2.5-pro",
            "mistralai/pixtral-12b",
            // Vertex hands over the whole resource path as the model id.
            "projects/p/locations/us-central1/publishers/google/models/gemini-2.5-pro",
            // A `:free`-style tag suffix leaves the family at the front.
            "google/gemini-2.0-flash-exp:free",
        ] {
            assert!(model_suggests_vision(m), "should be vision: {m}");
        }
        // The vendor segment must not be able to call a model vision-capable on
        // its own, and a prefixed text-only model must stay text-only: only the
        // model segment decides, in both directions.
        for m in [
            "anthropic/claude-2.1",
            "deepseek/deepseek-v4",
            "openai/o3-mini",
            "vision-plus/gpt-3.5",
        ] {
            assert!(!model_suggests_vision(m), "should be text-only: {m}");
        }
    }

    fn line(v: Value) -> String {
        format!("data: {}\n", v)
    }

    #[tokio::test]
    async fn silent_header_timeout_rebuilds_pool_and_recovers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let mut data = [0; 4096];
            first.read(&mut data).await.unwrap();
            // Keep the first socket alive but silent, as a blackholed gateway does.
            let (mut second, _) = listener.accept().await.unwrap();
            second.read(&mut data).await.unwrap();
            second
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            drop(first);
        });
        let builds = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = builds.clone();
        let client = SwappableClient::new(false, move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(reqwest::Client::builder().no_proxy().build().unwrap())
        })
        .unwrap();
        // This judge counts pool rebuilds: "initial build + one rebuild caused by
        // the silent timeout". A live system proxy would add a third build (to
        // apply that route) and spend its probe inside the open budget, so pin
        // the request path to direct and assert the behaviour, not the machine.
        client.skip_auto_proxy();
        let policy = RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        };
        let response = open_stream(
            &client,
            &url,
            OpenBody::Fixed(b"{}"),
            &None,
            "test",
            "",
            &policy,
            atomcode_kernel::provider::RateLimitRetryOwner::Provider,
            None,
            Duration::from_millis(200),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(builds.load(Ordering::SeqCst), 2);
        server.await.unwrap();
    }

    // ---- SwappableClient (auto-rebuild on poisoned pool) ----

    #[tokio::test]
    async fn swappable_client_rebuild_invokes_builder_and_swaps() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let sc = SwappableClient::new(false, move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(reqwest::Client::new())
        })
        .expect("initial build");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "constructed once up front");
        let _ = sc.get();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "get() must NOT rebuild");
        sc.rebuild(false).expect("rebuild");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "rebuild() constructs a fresh client (empty pool)"
        );
    }

    #[tokio::test]
    async fn swappable_client_rebuild_failure_keeps_old_client() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        // First build succeeds; every rebuild after that fails.
        let sc = SwappableClient::new(false, move |_| {
            if c.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(reqwest::Client::new())
            } else {
                Err(ProviderError {
                    retryable: false,
                    message: "boom".into(),
                    ..Default::default()
                })
            }
        })
        .expect("initial build");
        // A failing rebuild must not panic and must leave a usable client in place.
        let error = sc.rebuild(false).expect_err("rebuild must surface failure");
        assert_eq!(error.message, "boom");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "rebuild attempted the builder"
        );
        let _still_usable = sc.get(); // does not panic → old client retained
    }

    // ---- request building ----

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn auto_proxy_cancelled_refresh_cannot_replace_client_later() {
        let client = std::sync::Arc::new(
            SwappableClient::new_with_proxy(false, |_, _| {
                Ok(reqwest::Client::builder().no_proxy().build().unwrap())
            })
            .unwrap(),
        );
        let (started, waiting) = tokio::sync::oneshot::channel();
        let (complete, result) = tokio::sync::oneshot::channel();
        let pending_client = client.clone();
        let request = tokio::spawn(async move {
            pending_client
                .for_request_with(async move {
                    started.send(()).unwrap();
                    result.await.unwrap()
                })
                .await
        });
        waiting.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(complete.send(Ok(Some(Default::default()))).is_err());
        assert!(client.current.read().unwrap().2.is_none());
        // The cancelled request must also release the refresh lock.
        tokio::time::timeout(
            Duration::from_secs(1),
            client.for_request_with(async { Ok(Some(Default::default())) }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(client.current.read().unwrap().2.is_some());
    }

    #[test]
    fn auto_proxy_route_changes_rebuild_once_and_transport_rebuild_keeps_route() {
        use atomcode_config::proxy::ProxyConfig;
        let builds = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = builds.clone();
        let client = SwappableClient::new_with_proxy(true, move |tls12, cfg| {
            captured.lock().unwrap().push((tls12, cfg.cloned()));
            Ok(reqwest::Client::builder().no_proxy().build().unwrap())
        })
        .unwrap();
        let cfg = Some(ProxyConfig::default());
        client.with_proxy(cfg.clone()).unwrap();
        client.with_proxy(cfg.clone()).unwrap();
        assert_eq!(
            builds.lock().unwrap().len(),
            2,
            "same route keeps the connection pool"
        );
        client.rebuild(true).unwrap();
        assert_eq!(builds.lock().unwrap().last(), Some(&(true, cfg.clone())));
        assert!(client.is_tls12());
        client.with_proxy(None).unwrap();
        assert_eq!(builds.lock().unwrap().last(), Some(&(true, None)));
    }

    #[test]
    fn auto_proxy_failed_refresh_keeps_old_client_and_route() {
        let client = SwappableClient::new_with_proxy(false, |_, cfg| {
            if cfg.is_some() {
                Err(ProviderError {
                    message: "route build failed".into(),
                    ..Default::default()
                })
            } else {
                Ok(reqwest::Client::builder().no_proxy().build().unwrap())
            }
        })
        .unwrap();
        let error = client.with_proxy(Some(Default::default())).unwrap_err();
        assert_eq!(error.message, "route build failed");
        assert!(client.current.read().unwrap().2.is_none());
        client.rebuild(false).unwrap();
    }

    // Real sockets are required to prove route selection (not a virtual-clock test).
    #[tokio::test]
    async fn auto_proxy_requests_switch_to_direct_then_back_and_honor_no_proxy() {
        use atomcode_config::proxy::ProxyConfig;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let origin = MockServer::start().await;
        let proxy = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_string("direct"))
            .mount(&origin)
            .await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_string("proxied"))
            .mount(&proxy)
            .await;
        let client = SwappableClient::new_with_proxy(false, |_, cfg| {
            super::super::auto_proxy::apply(reqwest::Client::builder().no_proxy(), cfg)?
                .build()
                .map_err(|_| ProviderError {
                    message: "build failed".into(),
                    ..Default::default()
                })
        })
        .unwrap();
        let configured = ProxyConfig {
            http: Some(proxy.uri()),
            https: Some(proxy.uri()),
            ..Default::default()
        };
        for (cfg, expected) in [
            (configured.clone(), "proxied"),
            (ProxyConfig::default(), "direct"),
            (configured.clone(), "proxied"),
            (
                ProxyConfig {
                    no_proxy: Some("127.0.0.1".into()),
                    ..configured
                },
                "direct",
            ),
        ] {
            let http = client.with_proxy(Some(cfg)).unwrap();
            assert_eq!(
                http.get(origin.uri())
                    .send()
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap(),
                expected
            );
        }
        assert_eq!(proxy.received_requests().await.unwrap().len(), 2);
        assert_eq!(origin.received_requests().await.unwrap().len(), 2);
    }

    fn outgoing_wire_is_paired(messages: &[Value]) -> bool {
        let mut pending = std::collections::HashSet::new();
        for message in messages {
            if message["role"] == "tool" {
                if !pending.remove(message["tool_call_id"].as_str().unwrap_or("")) {
                    return false;
                }
            } else {
                if !pending.is_empty() {
                    return false;
                }
                if let Some(calls) = message["tool_calls"].as_array() {
                    for call in calls {
                        if !pending.insert(call["id"].as_str().unwrap_or("")) {
                            return false;
                        }
                    }
                }
            }
        }
        pending.is_empty()
    }

    #[test]
    fn outgoing_wire_pairing_matrix() {
        let call = |id: &str| {
            Message::assistant(
                "",
                vec![ToolCall {
                    id: id.into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }],
            )
        };
        let cases = [
            Message::user("injected"),
            call("a"),
            call("b"),
            Message::tool_result("a", "ok", false),
            Message::tool_result("b", "ok", false),
            Message::tool_result("orphan", "error", true),
        ];
        for n in 0..6usize.pow(6) {
            let mut v = n;
            let mut messages = Vec::new();
            for _ in 0..6 {
                messages.push(cases[v % 6].clone());
                v /= 6;
            }
            atomcode_kernel::message::Conversation::repair_pairing(&mut messages);
            let wire = format_messages(
                &messages,
                ReasoningPolicy::Exclude,
                ReasoningField::ReasoningContent,
                true,
            );
            assert!(outgoing_wire_is_paired(&wire), "{wire:?}");
        }
    }

    #[test]
    fn assembled_call_ids_preserve_late_ids_and_separate_parallel_calls() {
        for finish_reason in [Some("tool_calls"), None] {
            let mut decoder = SseDecoder::new();
            let first = line(json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"function":{"name":"read_file","arguments":"{}"}},
                {"index":1,"id":" ","function":{"name":"read_file","arguments":"{}"}},
                {"index":2,"function":{"name":"read_file","arguments":"{}"}}
            ]}}]}));
            let mut events = decoder.feed(first.as_bytes());
            let last = line(
                json!({"choices":[{"delta":{"tool_calls":[{"index":2,"id":"late-id"}]},"finish_reason":finish_reason}]}),
            );
            events.extend(decoder.feed(last.as_bytes()));
            if finish_reason.is_none() {
                events.extend(decoder.feed(b"data: [DONE]\n\n"));
            }
            events.extend(decoder.finish());
            let calls: Vec<_> = events
                .into_iter()
                .filter_map(|event| match event {
                    StreamEvent::ToolCall(call) => Some(call),
                    _ => None,
                })
                .collect();
            assert_eq!(calls.len(), 3);
            assert_eq!(calls[2].id, "late-id");
            let ids: std::collections::HashSet<_> = calls.iter().map(|call| &call.id).collect();
            assert_eq!(ids.len(), 3);
            assert!(calls.iter().all(|call| !call.id.trim().is_empty()));
            let mut messages = vec![Message::assistant("", calls.clone())];
            for call in calls {
                messages.push(Message::tool_result(&call.id, "ok", false));
            }
            let wire = format_messages(
                &messages,
                ReasoningPolicy::Exclude,
                ReasoningField::ReasoningContent,
                true,
            );
            assert!(outgoing_wire_is_paired(&wire));
        }
    }

    #[test]
    fn a_missing_stream_call_id_is_assigned_before_execution() {
        let mut decoder = SseDecoder::new();
        let chunk = line(
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"type":"function","function":{"name":"read_file","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}),
        );
        let events = decoder.feed(chunk.as_bytes());
        let calls: Vec<_> = events
            .into_iter()
            .filter_map(|event| match event {
                StreamEvent::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1, "the real SSE decoder emitted a call");
        assert!(!calls[0].id.is_empty());
        let id = calls[0].id.clone();
        let mut messages = vec![
            Message::assistant("", calls),
            Message::tool_result(&id, "ok", false),
        ];
        atomcode_kernel::message::Conversation::repair_pairing(&mut messages);
        let wire = format_messages(
            &messages,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        assert!(
            outgoing_wire_is_paired(&wire),
            "outbound request has an unanswered tool call: {wire:?}"
        );
    }

    #[test]
    fn format_messages_maps_roles_and_tool_result() {
        let msgs = vec![
            Message::system("sys"),
            Message::user("hi"),
            Message::assistant("ans", vec![]),
            Message::tool_result("call_1", "result text", false),
        ];
        let out = format_messages(
            &msgs,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        assert_eq!(out[0], json!({"role":"system","content":"sys"}));
        assert_eq!(out[1], json!({"role":"user","content":"hi"}));
        assert_eq!(out[2]["role"], "assistant");
        assert_eq!(out[2]["content"], "ans");
        assert!(out[2].get("reasoning_content").is_none());
        assert_eq!(
            out[3],
            json!({"role":"tool","tool_call_id":"call_1","content":"result text"})
        );
    }

    #[test]
    fn coalesces_consecutive_system_messages_into_one() {
        // The kernel's neutral history can carry persona + memory.md as TWO leading
        // System messages; many OpenAI-compatible models / chat templates accept only a
        // SINGLE system message (extra ones error or silently honor just the first,
        // dropping memory). They must merge into ONE system wire entry (blank-line
        // joined), never two.
        let msgs = vec![
            Message::system("persona"),
            Message::system("MEMORY\n- fact"),
            Message::user("hi"),
        ];
        let out = format_messages(
            &msgs,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        let systems = out.iter().filter(|v| v["role"] == "system").count();
        assert_eq!(
            systems, 1,
            "consecutive system messages must coalesce to one: {out:?}"
        );
        assert_eq!(
            out[0],
            json!({"role":"system","content":"persona\n\nMEMORY\n- fact"})
        );
        assert_eq!(out[1], json!({"role":"user","content":"hi"}));
        assert_eq!(out.len(), 2, "exactly one system + one user");
    }

    #[test]
    fn lifts_and_coalesces_late_system_messages_for_strict_templates() {
        let msgs = vec![
            Message::system("persona"),
            Message::user("hi"),
            Message::assistant("answer", vec![]),
            Message::system("legacy model change"),
            Message::user("continue"),
        ];

        let out = format_messages(
            &msgs,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );

        assert_eq!(
            out[0],
            json!({"role":"system","content":"persona\n\nlegacy model change"})
        );
        assert_eq!(out.iter().filter(|v| v["role"] == "system").count(), 1);
        assert!(out.iter().skip(1).all(|v| v["role"] != "system"));
        assert_eq!(out[1], json!({"role":"user","content":"hi"}));
        assert_eq!(out[3], json!({"role":"user","content":"continue"}));
    }

    #[test]
    fn a_mid_turn_reminder_appends_and_does_not_rewrite_the_system_prompt() {
        // A runtime note (a stale-task-list reminder, `InjectionOrigin::Reminder`)
        // is committed mid-turn, so it projects to a message placed AFTER the tool
        // result it followed — not at the head. It must ride as a `user` message.
        // As a `system` one it would be LIFTED to position 0 and coalesced into
        // the assembled prompt, so every request after it would carry a different
        // prefix than the one before: the whole prefix cache invalidates, while
        // the log still records the round as `Append`. The system entry is the
        // only thing here the provider is allowed to reorder.
        const REMINDER: &str = "<system-reminder>The task list still shows \"fix the parser\" \
                                 in progress. Do not mention this reminder to the user.</system-reminder>";
        let mut note = Message::user(REMINDER);
        // `derive_messages` marks every injected message synthetic; keep the
        // fixture faithful so this test fails if that ever stops being true in a
        // way that matters here.
        note.synthetic = true;
        let msgs = vec![
            Message::system("persona"),
            Message::user("fix the parser"),
            Message::assistant(
                "Planning.",
                vec![ToolCall {
                    id: "call_1".into(),
                    name: "list_directory".into(),
                    arguments: "{}".into(),
                }],
            ),
            Message::tool_result("call_1", "result text", false),
            note,
        ];

        let out = format_messages(
            &msgs,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );

        assert_eq!(out[0]["role"], "system");
        assert_eq!(
            out[0]["content"], "persona",
            "the instruction header is untouched by a mid-turn note: {out:?}"
        );
        assert_eq!(
            out.iter().filter(|v| v["role"] == "system").count(),
            1,
            "exactly one system entry, and no second one to lift"
        );
        assert_eq!(
            out.last().unwrap(),
            &json!({ "role": "user", "content": REMINDER }),
            "the reminder appends at the tail as a user message: {out:?}"
        );
        // Appended, not merged: the tool result keeps its own wire entry, so the
        // model can still tell the harness's judgement from the tool's output.
        assert_eq!(
            out[3],
            json!({"role":"tool","tool_call_id":"call_1","content":"result text"})
        );
    }

    #[test]
    fn user_without_images_stays_a_content_string() {
        // Byte-identical to the pre-multimodal path → a no-image conversation's prefix
        // cache is unperturbed.
        let out = format_messages(
            &[Message::user("hi")],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        assert_eq!(out[0], json!({"role":"user","content":"hi"}));
    }

    #[test]
    fn user_with_images_becomes_content_array() {
        use atomcode_kernel::message::ImageContent;
        let m = Message::user_with_images(
            "look",
            vec![ImageContent {
                media_type: "image/png".into(),
                data: "QUJD".into(),
            }],
        );
        let out = format_messages(
            &[m],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        let c = &out[0]["content"];
        assert!(c.is_array(), "multimodal content must be an array: {c}");
        assert_eq!(c[0], json!({"type":"text","text":"look"}));
        assert_eq!(c[1]["type"], "image_url");
        assert_eq!(c[1]["image_url"]["url"], "data:image/png;base64,QUJD");
    }

    /// Ported from v1 `multipart_degrades_to_text_when_target_is_text_only`:
    /// a resumed conversation whose history carries an image, sent to a TEXT-ONLY
    /// model (supports_vision=false), must degrade the image message to a plain
    /// STRING (caption kept, image bytes dropped) — a multimodal `content` array
    /// 400s the whole request (`glm-5.2 is not a multimodal model`) every turn.
    #[test]
    fn user_images_degrade_to_string_when_target_is_text_only() {
        use atomcode_kernel::message::ImageContent;
        let m = Message::user_with_images(
            "[Image #1] 这是什么图啊",
            vec![ImageContent {
                media_type: "image/png".into(),
                data: "QUJD".into(),
            }],
        );
        let out = format_messages(
            &[m],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            false,
        );
        let c = &out[0]["content"];
        assert!(
            c.is_string(),
            "text-only target must get a string, got: {c}"
        );
        let s = c.as_str().unwrap();
        assert!(
            s.contains("这是什么图啊"),
            "caption must survive degradation: {s:?}"
        );
        assert!(
            !s.contains("data:image"),
            "no image_url bytes may leak: {s:?}"
        );
    }

    /// The size estimate must count prior thinking exactly where the encoder
    /// sends it: a model whose policy drops it would otherwise look several
    /// times larger than it is and be compacted at a fraction of its window.
    #[test]
    fn replays_reasoning_follows_the_reasoning_policy() {
        let provider = |model: &str| {
            OpenAiCompatProvider::new(OpenAiCompatConfig::new(
                "k",
                "https://example.invalid/v1",
                model,
            ))
            .unwrap()
        };
        assert!(!provider("lumen-alpha").replays_reasoning(), "Exclude");
        assert!(provider("deepseek-v4-flash").replays_reasoning(), "Include");
        assert!(provider("glm-5.2").replays_reasoning(), "Preserve");
        let mut cfg = OpenAiCompatConfig::new("k", "https://example.invalid/v1", "glm-5.2");
        cfg.reasoning_policy = Some(ReasoningPolicy::Exclude);
        assert!(
            !OpenAiCompatProvider::new(cfg).unwrap().replays_reasoning(),
            "override"
        );
    }

    #[test]
    fn new_defaults_supports_vision_from_model_name() {
        // The smart default keeps core-decoupled callers (acp/review/clix) correct
        // without wiring: text-only models degrade images, vision models keep them.
        assert!(!OpenAiCompatConfig::new("k", "u", "glm-5.2").supports_vision);
        assert!(!OpenAiCompatConfig::new("k", "u", "deepseek-v4-flash").supports_vision);
        assert!(OpenAiCompatConfig::new("k", "u", "qwen3-vl-plus").supports_vision);
        assert!(OpenAiCompatConfig::new("k", "u", "gpt-4o-mini").supports_vision);
    }

    #[test]
    fn user_with_image_and_empty_text_omits_text_part() {
        use atomcode_kernel::message::ImageContent;
        let m = Message::user_with_images(
            "",
            vec![ImageContent {
                media_type: "image/jpeg".into(),
                data: "eHl6".into(),
            }],
        );
        let out = format_messages(
            &[m],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        let c = out[0]["content"].as_array().unwrap();
        assert_eq!(c.len(), 1, "no text part when text is empty");
        assert_eq!(c[0]["type"], "image_url");
    }

    #[test]
    fn empty_image_data_is_skipped_and_degrades_to_string() {
        use atomcode_kernel::message::ImageContent;
        // An empty-data image carries nothing → skipped; with no text either, the message
        // degrades to a plain STRING content (never an empty content array a server rejects).
        let m = Message::user_with_images(
            "",
            vec![ImageContent {
                media_type: "image/png".into(),
                data: "".into(),
            }],
        );
        assert_eq!(
            format_messages(
                &[m],
                ReasoningPolicy::Exclude,
                ReasoningField::ReasoningContent,
                true
            )[0],
            json!({"role":"user","content":""})
        );
    }

    #[test]
    fn empty_media_type_falls_back_to_generic() {
        use atomcode_kernel::message::ImageContent;
        let m = Message::user_with_images(
            "x",
            vec![ImageContent {
                media_type: "".into(),
                data: "QUJD".into(),
            }],
        );
        let out = format_messages(
            &[m],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        assert_eq!(
            out[0]["content"][1]["image_url"]["url"],
            "data:application/octet-stream;base64,QUJD"
        );
    }

    #[test]
    fn assistant_tool_calls_keep_content_field() {
        let m = Message::assistant(
            "",
            vec![ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: "{\"path\":\"a\"}".into(),
            }],
        );
        let out = format_messages(
            &[m],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        let a = &out[0];
        assert_eq!(a["role"], "assistant");
        assert_eq!(a["content"], ""); // present even when empty
        assert_eq!(a["tool_calls"][0]["id"], "c1");
        assert_eq!(a["tool_calls"][0]["type"], "function");
        assert_eq!(a["tool_calls"][0]["function"]["name"], "read");
        assert_eq!(
            a["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"a\"}"
        );
    }

    #[test]
    fn assistant_tool_call_invalid_json_args_repaired_before_send() {
        // A weak model emitted an unescaped Windows path, so the stored arguments
        // string is INVALID JSON (`\U` is not a legal JSON escape). v1 repaired such
        // args before re-sending them in history; v2 must too — otherwise a strict
        // gateway (vLLM `json.loads(arguments)`) 400s the whole request on replay.
        let m = Message::assistant(
            "",
            vec![ToolCall {
                id: "c1".into(),
                name: "write_file".into(),
                // raw string: contains a single backslash before each segment.
                arguments:
                    r#"{"file_path":"C:\Users\fgv70\Downloads\deepseek.yaml","content":"app"}"#
                        .into(),
            }],
        );
        let out = format_messages(
            &[m],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        let args = out[0]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap();
        let parsed: Value = serde_json::from_str(args)
            .unwrap_or_else(|e| panic!("outgoing arguments must be valid JSON ({e}): {args}"));
        // Repair preserves the path the model meant (backslashes survive a round-trip).
        assert_eq!(
            parsed["file_path"],
            "C:\\Users\\fgv70\\Downloads\\deepseek.yaml"
        );
    }

    #[test]
    fn assistant_tool_call_valid_json_args_stay_byte_verbatim() {
        // The cache-stability invariant: VALID arguments must pass through unchanged
        // (no re-encode), so the request prefix stays byte-stable across turns.
        let m = Message::assistant(
            "",
            vec![ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: "{\"path\":\"a\"}".into(),
            }],
        );
        let out = format_messages(
            &[m],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        assert_eq!(
            out[0]["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"a\"}"
        );
    }

    #[test]
    fn assistant_tool_call_unsalvageable_args_wrapped_as_valid_json() {
        // If repair can't recover valid JSON, wrap the raw text in a valid object so the
        // request still parses downstream — never put non-JSON on the wire.
        let m = Message::assistant(
            "",
            vec![ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: "not json at all <tool_result>".into(),
            }],
        );
        let out = format_messages(
            &[m],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        let args = out[0]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap();
        assert!(
            serde_json::from_str::<Value>(args).is_ok(),
            "even unsalvageable args must serialize as valid JSON, got: {args}"
        );
    }

    #[test]
    fn reasoning_include_echoes_or_placeholder() {
        let mut with = Message::assistant("ans", vec![]);
        with.reasoning = Some("because".into());
        let no = Message::assistant("ans2", vec![]);
        let out = format_messages(
            &[with, no],
            ReasoningPolicy::Include,
            ReasoningField::ReasoningContent,
            true,
        );
        assert_eq!(out[0]["reasoning_content"], "because");
        assert_eq!(out[1]["reasoning_content"], REASONING_PLACEHOLDER);
    }

    #[test]
    fn reasoning_exclude_never_echoes() {
        let mut with = Message::assistant("ans", vec![]);
        with.reasoning = Some("because".into());
        let out = format_messages(
            &[with],
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        assert!(out[0].get("reasoning_content").is_none());
    }

    #[test]
    fn reasoning_preserve_echoes_only_when_present() {
        // GLM/Qwen: keep the thought on turns that had one, add nothing (NOT the
        // placeholder) on turns that did not — retention without noise.
        let mut with = Message::assistant("ans", vec![]);
        with.reasoning = Some("because".into());
        let no = Message::assistant("ans2", vec![]);
        let mut empty = Message::assistant("ans3", vec![]);
        empty.reasoning = Some(String::new());
        let out = format_messages(
            &[with, no, empty],
            ReasoningPolicy::Preserve,
            ReasoningField::ReasoningContent,
            true,
        );
        assert_eq!(out[0]["reasoning_content"], "because");
        assert!(
            out[1].get("reasoning_content").is_none(),
            "no reasoning → nothing"
        );
        assert!(
            out[2].get("reasoning_content").is_none(),
            "empty reasoning → nothing"
        );
    }

    /// Under `Preserve` (models that tolerate the echo's absence), thinking heard
    /// under vLLM's name goes back under it, and the other name is not sent
    /// alongside.
    #[test]
    fn reasoning_is_echoed_under_the_name_it_was_heard_under() {
        let mut with = Message::assistant("ans", vec![]);
        with.reasoning = Some("because".into());
        let no = Message::assistant("ans2", vec![]);
        let out = format_messages(
            &[with.clone(), no],
            ReasoningPolicy::Preserve,
            ReasoningField::Reasoning,
            true,
        );
        assert_eq!(out[0]["reasoning"], "because");
        for m in &out {
            assert!(m.get("reasoning_content").is_none(), "{m}");
        }
        assert!(
            out[1].get("reasoning").is_none(),
            "no thinking, nothing sent"
        );
        let out = format_messages(
            &[with],
            ReasoningPolicy::Exclude,
            ReasoningField::Reasoning,
            true,
        );
        assert!(out[0].get("reasoning").is_none() && out[0].get("reasoning_content").is_none());
    }

    /// Under `Include` (models that answer 400 without the echo) the name stays
    /// `reasoning_content` whatever was heard: a gateway that renamed their
    /// thinking on the way out but forwards requests unchanged would turn the
    /// other name into that 400.
    #[test]
    fn reasoning_required_by_the_model_keeps_its_own_name() {
        let mut with = Message::assistant("ans", vec![]);
        with.reasoning = Some("because".into());
        let no = Message::assistant("ans2", vec![]);
        for field in [ReasoningField::ReasoningContent, ReasoningField::Reasoning] {
            let out = format_messages(
                &[with.clone(), no.clone()],
                ReasoningPolicy::Include,
                field,
                true,
            );
            assert_eq!(out[0]["reasoning_content"], "because", "{field:?}");
            assert_eq!(
                out[1]["reasoning_content"], REASONING_PLACEHOLDER,
                "{field:?}"
            );
            for m in &out {
                assert!(m.get("reasoning").is_none(), "{field:?}: {m}");
            }
        }
    }

    #[test]
    fn chat_output_limit_uses_the_endpoint_and_preserves_the_selected_budget() {
        for (base, official) in [
            ("https://api.openai.com/v1", true),
            ("https://API.OPENAI.COM:443/v1/", true),
            ("https://api.openai.com.example/v1", false),
            ("https://api.openai.com@other.example/v1", false),
            ("https://gateway.example/api.openai.com", false),
            ("https://api.deepseek.com/v1", false),
        ] {
            let mut cfg = OpenAiCompatConfig::new("key", base, "gpt-6.3-astra");
            for (configured, requested) in
                [(None, None), (Some(32000), None), (Some(32000), Some(512))]
            {
                cfg.max_tokens = configured;
                let body = build_request_body(
                    &cfg.model,
                    &[],
                    &[],
                    &ChatOptions {
                        max_tokens: requested,
                        ..Default::default()
                    },
                    &cfg,
                    ReasoningPolicy::Exclude,
                    ReasoningField::ReasoningContent,
                );
                let expected = requested.or(configured).map(Value::from);
                assert_eq!(
                    body.get("max_completion_tokens"),
                    expected.as_ref().filter(|_| official),
                    "{base}"
                );
                assert_eq!(
                    body.get("max_tokens"),
                    expected.as_ref().filter(|_| !official),
                    "{base}"
                );
                assert!(body.get("max_output_tokens").is_none());
            }
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn chat_output_limit_gateway_switches_only_on_explicit_rejection_with_budget() {
        // Keep virtual time still while wiremock handles real loopback I/O.
        let clock = tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        });
        let rejection = json!({"error": {
            "type":"invalid_request_error", "code":"unsupported_parameter", "param":"max_tokens",
            "message":"Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead."
        }});
        let other_field = json!({"error": {
            "code":"unsupported_parameter", "param":"temperature",
            "message":"Unsupported parameter: temperature"
        }});
        let invalid_limit = json!({"error": {
            "code":"invalid_value", "param":"max_tokens", "message":"max_tokens exceeds model limit"
        }});
        for (status, error, attempts, expected) in [
            (400, rejection.clone(), Some(3), 2),
            (400, rejection.clone(), Some(1), 1),
            (400, rejection.clone(), None, 1),
            (403, rejection.clone(), Some(2), 1),
            (400, other_field, Some(2), 1),
            (400, invalid_limit, Some(2), 1),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(status).set_body_json(error))
                .up_to_n_times(1)
                .mount(&server)
                .await;
            // A transient error after the switch sends control back to the
            // native retry owner, with just one attempt left.
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(503))
                .up_to_n_times(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    "text/event-stream",
                )).mount(&server).await;
            let mut cfg = OpenAiCompatConfig::new("k", server.uri(), "alias");
            cfg.max_tokens = Some(32000);
            cfg.retry = RetryPolicy::none();
            let provider = OpenAiCompatProvider::new(cfg).unwrap();
            provider.client.skip_auto_proxy();
            let options = ChatOptions {
                request_recovery: attempts.map(|n| {
                    let budget = atomcode_kernel::provider::RequestRecoveryBudget::new(
                        n,
                        Duration::from_secs(60),
                    );
                    budget.try_attempt().unwrap();
                    budget
                }),
                ..Default::default()
            };
            let input = [Message::user("keep max_tokens in the prompt")];
            let response = provider.chat_stream(&input, &[], &options).await;
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), expected);
            if let Some(budget) = &options.request_recovery {
                assert_eq!(budget.snapshot().attempts as usize, expected);
            }
            if expected == 1 {
                assert_eq!(response.err().unwrap().http_status, Some(status));
                continue;
            }
            assert_eq!(response.err().unwrap().http_status, Some(503));
            let mut first: Value = requests[0].body_json().unwrap();
            assert_eq!(
                first.as_object_mut().unwrap().remove("max_tokens"),
                Some(json!(32000))
            );
            first["max_completion_tokens"] = json!(32000);
            assert_eq!(requests[1].body_json::<Value>().unwrap(), first);

            // The next OPEN must not spend its last attempt on the rejected field.
            options
                .request_recovery
                .as_ref()
                .unwrap()
                .try_attempt()
                .unwrap();
            let stream = provider.chat_stream(&input, &[], &options).await.unwrap();
            let events: Vec<_> = stream.collect().await;
            assert!(events
                .iter()
                .any(|e| matches!(e, StreamEvent::TextDelta(s) if s == "ok")));
            let sent = server.received_requests().await.unwrap();
            assert_eq!(sent[2].body_json::<Value>().unwrap(), first);
            let next = ChatOptions {
                max_tokens: Some(512),
                ..Default::default()
            };
            let body = provider.request_body(&input, &[], &next, false);
            assert_eq!(body["max_completion_tokens"], 512);
            assert!(body.get("max_tokens").is_none());
        }
        clock.abort();
    }

    #[test]
    fn body_basics_and_omissions() {
        let cfg = OpenAiCompatConfig::new("k", "https://x.test", "glm-5.1");
        let opts = ChatOptions::default();
        let body = build_request_body(
            "glm-5.1",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert!(body.get("tools").is_none(), "empty tools omitted");
        assert!(body.get("tool_choice").is_none(), "Auto omits tool_choice");
        assert!(
            body.get("temperature").is_none(),
            "None temperature omitted"
        );
        assert!(body.get("max_tokens").is_none(), "no max_tokens set");
    }

    #[test]
    fn specific_tool_choice_uses_openai_function_shape() {
        let cfg = OpenAiCompatConfig::new("k", "https://x.test", "glm-5.1");
        let opts = ChatOptions {
            tool_choice: ToolChoice::Specific("todowrite".into()),
            ..Default::default()
        };
        let body = build_request_body(
            "glm-5.1",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );
        assert_eq!(body["tool_choice"]["type"], "function");
        assert_eq!(body["tool_choice"]["function"]["name"], "todowrite");
    }

    #[test]
    fn official_deepseek_v4_omits_unsupported_tool_choice() {
        let cfg = OpenAiCompatConfig::new("k", "https://api.deepseek.com/v1", "deepseek-v4-flash");
        let opts = ChatOptions {
            tool_choice: ToolChoice::Specific("todowrite".into()),
            ..Default::default()
        };
        let body = build_request_body(
            "deepseek-v4-flash",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );
        assert!(
            body.get("tool_choice").is_none(),
            "official DeepSeek V4 still receives the eager reminder, but not its rejected control parameter"
        );
    }

    #[test]
    fn proxied_deepseek_v4_omits_unsupported_tool_choice() {
        let cfg =
            OpenAiCompatConfig::new("k", "https://llm-api.atomgit.com/v1", "deepseek-v4-flash");
        let opts = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::High),
            tool_choice: ToolChoice::Specific("todowrite".into()),
            ..Default::default()
        };
        let body = build_request_body(
            "deepseek-v4-flash",
            &[Message::user("重构运行时")],
            &[],
            &opts,
            &cfg,
            ReasoningPolicy::Include,
            ReasoningField::ReasoningContent,
        );
        assert!(
            body.get("tool_choice").is_none(),
            "DeepSeek V4 thinking mode rejects forced tool_choice through proxy gateways too"
        );
    }

    #[test]
    fn renamed_deepseek_flash_omits_unsupported_tool_choice() {
        // `deepseek-v4.1-flash` was renamed to the versionless `deepseek-flash`; it
        // is the same V4 thinking family and still rejects a forced tool_choice. A
        // literal `contains("deepseek-v4")` gate missed the rename and would have
        // sent the rejected control parameter (a 400 on strict gateways).
        let cfg = OpenAiCompatConfig::new("k", "https://llm-api.atomgit.com/v1", "deepseek-flash");
        let opts = ChatOptions {
            tool_choice: ToolChoice::Specific("todowrite".into()),
            ..Default::default()
        };
        let body = build_request_body(
            "deepseek-flash",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg,
            ReasoningPolicy::Include,
            ReasoningField::ReasoningContent,
        );
        assert!(
            body.get("tool_choice").is_none(),
            "renamed deepseek-flash is the V4 thinking family and must not receive forced tool_choice"
        );
    }

    #[test]
    fn supports_tool_choice_excludes_only_v4_thinking_family() {
        assert!(!supports_tool_choice("deepseek-flash"), "rename — the fix");
        assert!(!supports_tool_choice("deepseek-v4-flash"));
        assert!(
            !supports_tool_choice("deepseek-v5"),
            "future version parses >= 4"
        );
        assert!(
            supports_tool_choice("deepseek-r1"),
            "reasoner is not the V4 thinking family; it keeps tool_choice"
        );
        assert!(supports_tool_choice("gpt-4o"));
        assert!(supports_tool_choice("kimi-k2"));
    }

    #[test]
    fn reason_effort_applicable_tracks_v4_family_including_rename() {
        assert!(reason_effort_applicable("deepseek-v4-flash"));
        assert!(reason_effort_applicable("deepseek-flash"), "the rename");
        assert!(reason_effort_applicable("deepseek-v5"));
        // Same `_`/space normalization as supports_tool_choice, so the two agree.
        assert!(reason_effort_applicable("deepseek_flash"));
        assert!(!reason_effort_applicable("deepseek-r1"));
        assert!(!reason_effort_applicable("gpt-4o"));
    }

    #[test]
    fn body_options_mapped() {
        let mut cfg = OpenAiCompatConfig::new("k", "https://x", "deepseek-v4-flash");
        cfg.max_tokens = Some(100);
        cfg.supports_reasoning_effort = true;
        let opts = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::High),
            max_tokens: None,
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
        let body = build_request_body(
            "deepseek-v4-flash",
            &[Message::user("hi")],
            &tools,
            &opts,
            &cfg,
            ReasoningPolicy::Include,
            ReasoningField::ReasoningContent,
        );
        assert!(
            body.get("tool_choice").is_none(),
            "DeepSeek V4 keeps tools available but must not receive forced tool_choice"
        );
        assert_eq!(body["temperature"], 0.5);
        assert_eq!(body["max_tokens"].as_u64(), Some(100)); // cfg fallback
        assert_eq!(body["reasoning_effort"], "high"); // v4 applicable
        assert_eq!(body["tools"][0]["function"]["name"], "read");
    }

    #[test]
    fn object_tool_schemas_gain_properties_for_strict_compatible_gateways() {
        let cfg = OpenAiCompatConfig::new("k", "http://127.0.0.1:1234/v1", "local-model");
        let tools = vec![
            ToolDef {
                name: "empty".into(),
                description: "no arguments".into(),
                parameters: json!({"type":"object"}),
            },
            ToolDef {
                name: "nested".into(),
                description: "nested object".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "options": {"type": ["object", "null"]},
                        "query": {"type": "string"}
                    }
                }),
            },
            ToolDef {
                name: "external".into(),
                description: "external schema".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "fixed": {"const": {"type": "object"}},
                        "choice": {"enum": [{"type": "object"}]},
                        "fallback": {"default": {"type": "object"}},
                        "labels": {
                            "type": "object",
                            "additionalProperties": {"type": "object"}
                        }
                    },
                    "$defs": {
                        "record": {"type": "object"}
                    }
                }),
            },
        ];

        let body = build_request_body(
            "local-model",
            &[Message::user("hi")],
            &tools,
            &ChatOptions::default(),
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );

        assert_eq!(
            body["tools"][0]["function"]["parameters"],
            json!({"type":"object","properties":{},"required":[]})
        );
        assert_eq!(
            body["tools"][1]["function"]["parameters"]["properties"]["options"],
            json!({"type":["object","null"],"properties":{},"required":[]})
        );
        assert_eq!(
            body["tools"][1]["function"]["parameters"]["properties"]["query"],
            json!({"type":"string"}),
            "existing non-object property schemas must remain unchanged"
        );
        let external = &body["tools"][2]["function"]["parameters"];
        assert_eq!(
            external["properties"]["fixed"]["const"],
            json!({"type":"object"}),
            "const data must not be normalized as a schema"
        );
        assert_eq!(
            external["properties"]["choice"]["enum"],
            json!([{"type":"object"}]),
            "enum data must not be normalized as schemas"
        );
        assert_eq!(
            external["properties"]["fallback"]["default"],
            json!({"type":"object"}),
            "default data must not be normalized as a schema"
        );
        assert_eq!(
            external["properties"]["labels"]["additionalProperties"],
            json!({"type":"object","properties":{},"required":[]})
        );
        assert_eq!(
            external["$defs"]["record"],
            json!({"type":"object","properties":{},"required":[]})
        );
    }

    #[test]
    fn normalizer_injects_empty_required_for_all_optional_object_schemas() {
        // A strict gateway (self-hosted DeepSeek) 400'd with "null is not of type
        // array" when a tool's parameters object omitted `required` (all-optional
        // params, e.g. `code_review`). The wire boundary must add an empty `[]`.
        let schema = json!({
            "type": "object",
            "properties": {
                "scope": { "type": "object", "properties": { "kind": { "type": "string" } }, "required": ["kind"] },
                "paths": { "type": "array", "items": { "type": "string" } },
                "depth": { "type": "string", "enum": ["a", "b"] }
            }
        });
        let out = shared_normalize_tool_schema(&schema);
        // Top-level (was missing) gets an empty required array.
        assert_eq!(out["required"], json!([]), "top-level required must be []");
        // A nested object that ALREADY declares required is left intact.
        assert_eq!(out["properties"]["scope"]["required"], json!(["kind"]));
        // Non-object property schemas are untouched (no spurious required).
        assert!(out["properties"]["paths"].get("required").is_none());
        assert!(out["properties"]["depth"].get("required").is_none());
    }

    #[test]
    fn bare_scalar_enum_types_reach_the_chat_wire_without_mutating_input() {
        let schema = json!({"type":"object", "properties": {
            "action": {"enum":["launch", "status"]},
            "level": {"enum":[1, 2.5]},
            "flag": {"enum":[true, false]},
            "nested": {"type":"array", "items":{"enum":["a"]}},
            "union": {"anyOf":[{"enum":[false]}, {"type":"null"}]},
            "map": {"type":"object", "additionalProperties":{"enum":[3]}},
            "literal": {"default":{"enum":["data"]}, "examples":[{"enum":["data"]}], "const":{"enum":["data"]}}
        }, "$defs":{"Mode":{"enum":["fast"]}}});
        let before = schema.clone();
        let tools = [ToolDef {
            name: "external".into(),
            description: "fixture".into(),
            parameters: schema.clone(),
        }];
        let cfg = OpenAiCompatConfig::new("fixture", "http://localhost", "kimi-k3-1-pro");
        let body = build_request_body(
            "kimi-k3-1-pro",
            &[Message::user("hi")],
            &tools,
            &ChatOptions::default(),
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );
        let out = &body["tools"][0]["function"]["parameters"];
        let props = &out["properties"];
        assert_eq!(props["action"]["type"], "string");
        assert_eq!(
            props["action"]["enum"],
            before["properties"]["action"]["enum"]
        );
        assert_eq!(props["level"]["type"], "number");
        assert_eq!(props["flag"]["type"], "boolean");
        assert_eq!(props["nested"]["items"]["type"], "string");
        assert_eq!(props["union"]["anyOf"][0]["type"], "boolean");
        assert_eq!(props["map"]["additionalProperties"]["type"], "number");
        assert_eq!(out["$defs"]["Mode"]["type"], "string");
        assert_eq!(props["literal"], before["properties"]["literal"]);
        assert_eq!(tools[0].parameters, before);
        assert_eq!(schema, before);
        assert_eq!(*out, shared_normalize_tool_schema(&schema));
        assert_eq!(
            *out,
            shared_normalize_tool_schema(out),
            "normalization is idempotent"
        );
    }

    #[test]
    fn enum_normalization_preserves_ambiguous_and_explicit_schemas() {
        for schema in [
            json!({"enum":[]}),
            json!({"enum":[null]}),
            json!({"enum":["a",null]}),
            json!({"enum":[1,"a"]}),
            json!({"enum":[true,1]}),
            json!({"enum":[{}]}),
            json!({"enum":[{"enum":["literal"]}]}),
            json!({"enum":[[1]]}),
            json!({"type":"integer", "enum":[1,2]}),
            json!({"type":["string","null"], "enum":["a",null]}),
            json!({"enum":"not-an-array"}),
        ] {
            assert_eq!(shared_normalize_tool_schema(&schema), schema);
        }
    }

    #[test]
    fn reasoning_effort_max_reaches_wire() {
        // DeepSeek V4 accepts "max" beyond low/medium/high — the `/effort max` path.
        let mut cfg = OpenAiCompatConfig::new("k", "https://x", "deepseek-v4-flash");
        cfg.supports_reasoning_effort = true;
        let opts = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::Max),
            ..Default::default()
        };
        let body = build_request_body(
            "deepseek-v4-flash",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg,
            ReasoningPolicy::Include,
            ReasoningField::ReasoningContent,
        );
        assert_eq!(body["reasoning_effort"], "max");
    }

    #[test]
    fn unknown_endpoint_omits_reasoning_effort() {
        let cfg = OpenAiCompatConfig::new("k", "https://x", "glm-5.1");
        let opts = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::High),
            ..Default::default()
        };
        let body = build_request_body(
            "glm-5.1",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );
        assert!(
            body.get("reasoning_effort").is_none(),
            "an endpoint without an explicit capability omits reasoning_effort"
        );
    }

    #[test]
    fn explicit_custom_model_capability_reaches_wire() {
        let mut cfg = OpenAiCompatConfig::new("k", "https://custom", "vendor-model");
        cfg.supports_reasoning_effort = true;
        let opts = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::Medium),
            ..Default::default()
        };
        let body = build_request_body(
            "vendor-model",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );
        assert_eq!(body["reasoning_effort"], "medium");
    }

    #[test]
    fn rejected_effort_stays_absent_even_when_a_summary_would_send_off() {
        let mut cfg =
            OpenAiCompatConfig::new("k", "https://llm-api.atomgit.com/v1", "Qwen4-35B-A3B");
        cfg.supports_reasoning_effort = true;
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        let opts = ChatOptions {
            prefer_no_thinking: true,
            ..Default::default()
        };
        let request =
            |rejected| provider.request_body(&[Message::user("summary")], &[], &opts, rejected);
        assert!(request(false).get("reasoning_effort").is_some());
        assert!(request(true).get("reasoning_effort").is_none());
    }

    #[test]
    fn summary_controls_depend_on_both_gateway_and_model() {
        let atom = "https://llm-api.atomgit.com/v1";
        let router = "https://openrouter.ai/api/v1";
        let aliyun = "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1";
        let low = json!({"reasoning_effort":"low"});
        let disabled = json!({"reasoning":{"enabled":false}});
        for (base, model, fallback, expected) in [
            (atom, "deepseek-v4.1-flash-1214", true, low.clone()),
            (
                "https://api.deepseek.com/v1",
                "deepseek-v4-flash",
                true,
                json!({"thinking":{"type":"disabled"}}),
            ),
            (
                atom,
                "Qwen4-35B-A3B",
                true,
                json!({"reasoning_effort":"off"}),
            ),
            (atom, "lumen-alpha", true, low.clone()),
            (atom, "lumen-alpha-flash", true, low.clone()),
            (
                atom,
                "glm5.3-flash",
                true,
                json!({"thinking":{"type":"disabled"}}),
            ),
            (
                atom,
                "GLM5.3-Flash",
                false,
                json!({"thinking":{"type":"disabled"}}),
            ),
            (
                "https://proxy.example/v1",
                "glm5.3-flash",
                true,
                low.clone(),
            ),
            (atom, "minimax-m3.1-flash", true, low.clone()),
            (atom, "lumen-lite", false, json!({})),
            (
                "https://llm-auto-api.atomgit.com/v1",
                "smart-speed",
                false,
                json!({}),
            ),
            (
                router,
                "nvidia/nemotron-3-ultra-550b-a55b:free",
                false,
                disabled.clone(),
            ),
            (
                router,
                "nvidia/nemotron-3.5-super-vl:free",
                false,
                disabled.clone(),
            ),
            (
                router,
                "nvidia/nemotron-3.5-lightning:free",
                false,
                disabled,
            ),
            (router, "particle-ai/particle-1:free", false, json!({})),
            (
                router,
                "baidu/ernie-5.5-flash-preview:free",
                false,
                json!({}),
            ),
            (
                "http://localhost/v1",
                "SparkLLM/Spark-X2.5-1.7B-GGUF-Q4_K_M",
                false,
                json!({}),
            ),
            (aliyun, "qwen4-max", false, json!({"enable_thinking":false})),
            (
                aliyun,
                "Qwen4-35B-A3B",
                true,
                json!({"enable_thinking":false}),
            ),
            (aliyun, "qwen3.8-2.4t-a95b", false, json!({})),
            (
                "https://api.openai.com/v1",
                "gpt-5.4",
                true,
                json!({"reasoning_effort":"none"}),
            ),
            (
                "https://api.openai.com/v1",
                "gpt-5.4-pro",
                true,
                low.clone(),
            ),
            (
                "https://api.openai.com.example/v1",
                "gpt-5.4",
                true,
                low.clone(),
            ),
        ] {
            let mut cfg = OpenAiCompatConfig::new("k", base, model);
            cfg.supports_reasoning_effort = fallback;
            let request = |prefer_no_thinking| {
                let opts = ChatOptions {
                    prefer_no_thinking,
                    reasoning_effort: fallback.then_some(ReasoningEffort::Low),
                    ..Default::default()
                };
                let mut body = build_request_body(
                    model,
                    &[],
                    &[],
                    &opts,
                    &cfg,
                    ReasoningPolicy::Exclude,
                    ReasoningField::ReasoningContent,
                );
                body.as_object_mut().unwrap().retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "thinking" | "enable_thinking" | "reasoning" | "reasoning_effort"
                    )
                });
                body
            };
            assert_eq!(request(true), expected, "{base} {model}");
            assert_eq!(
                request(false),
                if fallback { low.clone() } else { json!({}) },
                "{base} {model}"
            );
        }
    }

    #[test]
    fn no_thinking_only_sends_a_switch_for_known_dialects() {
        for (model, configured) in [
            ("deepseek-v4.1-flash-1214", false),
            ("kimi-k2", true),
            ("other", false),
        ] {
            let mut cfg = OpenAiCompatConfig::new("k", "https://x", model);
            cfg.supports_reasoning_effort = true;
            if configured {
                cfg.thinking_type = Some("enabled".into());
                cfg.thinking_keep = Some("all".into());
            }
            let request = |prefer_no_thinking| {
                build_request_body(
                    model,
                    &[],
                    &[],
                    &ChatOptions {
                        prefer_no_thinking,
                        reasoning_effort: Some(ReasoningEffort::Low),
                        ..Default::default()
                    },
                    &cfg,
                    ReasoningPolicy::Exclude,
                    ReasoningField::ReasoningContent,
                )
            };
            let body = request(true);
            if !configured {
                assert!(body.get("thinking").is_none());
                assert_eq!(body["reasoning_effort"], "low");
            } else {
                assert_eq!(body["thinking"], json!({"type":"disabled"}));
                assert!(body.get("reasoning_effort").is_none());
            }
            assert_eq!(request(false)["reasoning_effort"], "low");
        }
    }

    #[test]
    fn kimi_thinking_object_emitted_when_configured() {
        let mut cfg = OpenAiCompatConfig::new("k", "https://x", "kimi-k2");
        cfg.thinking_type = Some("enabled".into());
        cfg.thinking_keep = Some("all".into());
        let body = build_request_body(
            "kimi-k2",
            &[Message::user("hi")],
            &[],
            &ChatOptions::default(),
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );
        assert_eq!(body["thinking"], json!({"type":"enabled","keep":"all"}));
    }

    #[test]
    fn no_thinking_object_when_unconfigured() {
        let cfg = OpenAiCompatConfig::new("k", "https://x", "kimi-k2");
        let body = build_request_body(
            "kimi-k2",
            &[Message::user("hi")],
            &[],
            &ChatOptions::default(),
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );
        assert!(
            body.get("thinking").is_none(),
            "omit thinking when unset (non-Kimi-safe)"
        );
    }

    #[test]
    fn tool_choice_none_maps() {
        let cfg = OpenAiCompatConfig::new("k", "https://x", "glm");
        let opts = ChatOptions {
            tool_choice: ToolChoice::None,
            ..Default::default()
        };
        let body = build_request_body(
            "glm",
            &[Message::user("hi")],
            &[],
            &opts,
            &cfg,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
        );
        assert_eq!(body["tool_choice"], "none");
    }

    #[test]
    fn prefix_is_append_only_across_turns() {
        let h1 = vec![Message::system("s"), Message::user("u1")];
        let mut h2 = h1.clone();
        h2.push(Message::assistant("a1", vec![]));
        let f1 = format_messages(
            &h1,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        let f2 = format_messages(
            &h2,
            ReasoningPolicy::Exclude,
            ReasoningField::ReasoningContent,
            true,
        );
        for i in 0..f1.len() {
            assert_eq!(
                serde_json::to_string(&f1[i]).unwrap(),
                serde_json::to_string(&f2[i]).unwrap(),
                "shared prefix message {i} must serialize identically"
            );
        }
    }

    #[test]
    fn body_serialization_is_deterministic() {
        let cfg = OpenAiCompatConfig::new("k", "https://x", "deepseek-v4-flash");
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
            "deepseek-v4-flash",
            &msgs,
            &tools,
            &opts,
            &cfg,
            ReasoningPolicy::Include,
            ReasoningField::ReasoningContent,
        ))
        .unwrap();
        for _ in 0..100 {
            let again = serde_json::to_string(&build_request_body(
                "deepseek-v4-flash",
                &msgs,
                &tools,
                &opts,
                &cfg,
                ReasoningPolicy::Include,
                ReasoningField::ReasoningContent,
            ))
            .unwrap();
            assert_eq!(
                first, again,
                "request body serialization must be deterministic"
            );
        }
    }

    // ---- SSE decoding ----

    /// Every event the decoder makes of one chunk whose delta is `delta`.
    fn reasoning_of(delta: Value) -> Vec<StreamEvent> {
        SseDecoder::new().feed(line(json!({"choices":[{"delta":delta}]})).as_bytes())
    }

    fn reasoning_text(ev: &[StreamEvent]) -> Vec<&str> {
        ev.iter()
            .filter_map(|e| match e {
                StreamEvent::Reasoning(r) => Some(r.as_str()),
                _ => None,
            })
            .collect()
    }

    /// vLLM's name for the thinking field. A decoder that reads only
    /// `reasoning_content` turns these chunks into nothing, and a stream that is
    /// all thinking looks idle until it is timed out.
    #[test]
    fn sse_reasoning_under_vllms_name_is_reasoning() {
        let ev = reasoning_of(json!({"reasoning":"think"}));
        assert_eq!(kinds(&ev), vec!["reason"]);
        assert_eq!(reasoning_text(&ev), vec!["think"]);
    }

    /// The decoder records the name the thinking it read came under: the last
    /// one heard wins, `reasoning_content` when a chunk carries both, and
    /// neither empty fields nor a `<think>` block in `content` count.
    #[test]
    fn sse_records_the_name_thinking_was_heard_under() {
        let heard_after = |deltas: &[Value]| {
            let heard = std::sync::Arc::new(HeardReasoningField::default());
            let mut d = SseDecoder::new().hearing(heard.clone());
            for delta in deltas {
                d.feed(line(json!({"choices":[{"delta":delta}]})).as_bytes());
            }
            heard.get()
        };
        assert_eq!(
            heard_after(&[]),
            ReasoningField::ReasoningContent,
            "the default"
        );
        assert_eq!(
            heard_after(&[json!({"reasoning":"t"})]),
            ReasoningField::Reasoning
        );
        assert_eq!(
            heard_after(&[json!({"reasoning":"t"}), json!({"reasoning_content":"t"})]),
            ReasoningField::ReasoningContent,
            "the last heard wins"
        );
        assert_eq!(
            heard_after(&[json!({"reasoning_content":"a","reasoning":"b"})]),
            ReasoningField::ReasoningContent,
            "the name the text was read from"
        );
        assert_eq!(
            heard_after(&[json!({"reasoning_content":"","reasoning":"b"})]),
            ReasoningField::Reasoning,
            "an empty field is not where it came from"
        );
        assert_eq!(
            heard_after(&[
                json!({"reasoning":"t"}),
                json!({"reasoning_content":""}),
                json!({"content":"<think>x</think>y"}),
            ]),
            ReasoningField::Reasoning,
            "neither an empty field nor inline <think> changes what was heard"
        );
    }

    /// The older name, as DeepSeek and SGLang send it, is read as before.
    #[test]
    fn sse_reasoning_content_is_still_reasoning() {
        let ev = reasoning_of(json!({"reasoning_content":"A"}));
        assert_eq!(kinds(&ev), vec!["reason"]);
        assert_eq!(reasoning_text(&ev), vec!["A"]);
    }

    /// Both names in one chunk — a gateway translating between protocols does
    /// this. The chunk still parses (an `alias` would make it a duplicate-field
    /// error and lose the whole chunk) and `reasoning_content` is the one read.
    #[test]
    fn sse_both_reasoning_names_parse_and_reasoning_content_wins() {
        let ev = reasoning_of(json!({"reasoning_content":"A","reasoning":"B"}));
        assert_eq!(
            kinds(&ev),
            vec!["reason"],
            "both names must not fail the chunk"
        );
        assert_eq!(reasoning_text(&ev), vec!["A"]);
    }

    /// Empty is absent: it emits nothing on its own, and does not hide text
    /// under the other name.
    #[test]
    fn sse_empty_reasoning_counts_as_absent() {
        for delta in [
            json!({"reasoning":""}),
            json!({"reasoning":null}),
            json!({"reasoning_content":""}),
            json!({"reasoning_content":null}),
            json!({"reasoning_content":"","reasoning":""}),
        ] {
            let ev = reasoning_of(delta.clone());
            assert!(ev.is_empty(), "{delta}: {:?}", kinds(&ev));
        }
        assert_eq!(
            reasoning_text(&reasoning_of(
                json!({"reasoning_content":"","reasoning":"B"})
            )),
            vec!["B"],
            "an empty `reasoning_content` must not hide `reasoning`"
        );
    }

    /// Text and thinking in one chunk come out in the same order whichever name
    /// the thinking used.
    #[test]
    fn sse_reasoning_beside_content_keeps_the_order_of_reasoning_content() {
        let vllm = reasoning_of(json!({"content":"said","reasoning":"thought"}));
        let classic = reasoning_of(json!({"content":"said","reasoning_content":"thought"}));
        assert_eq!(kinds(&vllm), vec!["text", "reason"]);
        assert_eq!(kinds(&vllm), kinds(&classic));
    }

    /// A captured gateway sequence: mostly thinking under `reasoning`, a little
    /// text between. Before the fix only the text came through.
    #[test]
    fn sse_live_gateway_chunk_sequence_keeps_reasoning() {
        let fixture = [
            json!({"choices":[{"delta":{"role":"assistant","content":""}}]}),
            json!({"choices":[{"delta":{"reasoning":"the user"}}]}),
            json!({"choices":[{"delta":{"reasoning":" asks"}}]}),
            json!({"choices":[{"delta":{"content":"This picture"}}]}),
            json!({"choices":[{"delta":{"reasoning":"sum up"}}]}),
            json!({"choices":[{"delta":{"content":" is red"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ];
        let mut sse = String::new();
        for v in &fixture {
            sse.push_str(&line(v.clone()));
        }
        sse.push_str("data: [DONE]\n");

        let mut d = SseDecoder::new();
        let ev = d.feed(sse.as_bytes());
        assert_eq!(
            kinds(&ev),
            vec!["reason", "reason", "text", "reason", "text", "done"]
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
    fn native_tool_markers_in_content_remain_text_at_every_split_point() {
        let text = "Literal example: `]<]minimax[>[<tool_call>PRIVATE_ARGUMENTS</tool_call>`。";
        for split in text.char_indices().map(|(i, _)| i).chain([text.len()]) {
            let mut decoder = SseDecoder::new();
            let mut events = Vec::new();
            for part in [&text[..split], &text[split..]] {
                events.extend(
                    decoder.feed(line(json!({"choices":[{"delta":{"content":part}}]})).as_bytes()),
                );
            }
            events.extend(
                decoder.feed(
                    line(json!({"choices":[{"delta":{},"finish_reason":"stop"}]})).as_bytes(),
                ),
            );
            events.extend(decoder.finish());
            assert!(decoder.content_marker.seen, "split {split}");
            let actual: String = events
                .iter()
                .filter_map(|e| match e {
                    StreamEvent::TextDelta(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(actual, text, "literal text must remain intact at {split}");
            assert!(events.iter().all(|e| !matches!(
                e,
                StreamEvent::ToolCall(_)
                    | StreamEvent::ToolCallDelta { .. }
                    | StreamEvent::Error(_)
                    | StreamEvent::Malformed
            )));
            assert!(events
                .iter()
                .any(|e| matches!(e, StreamEvent::Done { truncated: false })));
        }
    }

    #[test]
    fn native_content_observation_does_not_duplicate_a_structured_call() {
        let mut decoder = SseDecoder::new();
        let mut events = decoder.feed(line(json!({"choices":[{"delta":{
            "content":"]<]minimax[>[<tool_call>",
            "tool_calls":[{"index":0,"id":"real-call","type":"function","function":{"name":"read_file","arguments":"{}"}}]
        }}]})).as_bytes());
        events.extend(
            decoder.feed(
                line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})).as_bytes(),
            ),
        );
        events.extend(decoder.finish());
        let calls: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCall(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "real-call");
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, "{}");
        assert!(decoder.content_marker.seen);
    }

    #[test]
    fn native_marker_observation_is_scoped_to_the_original_content_field() {
        let mut decoder = SseDecoder::new();
        decoder.feed(
            line(json!({"choices":[{"delta":{"reasoning_content":"]<]minimax[>[<tool_call>"}}]}))
                .as_bytes(),
        );
        assert!(!decoder.content_marker.seen);
        // Inline thinking is still the content wire field, even though it is
        // routed to Reasoning events for display after this observation.
        let events = decoder.feed(line(json!({"choices":[{"delta":{"content":"<think>]<]minimax[>[<tool_call></think>"}}]})).as_bytes());
        assert!(decoder.content_marker.seen);
        assert!(events
            .iter()
            .any(|e| matches!(e, StreamEvent::Reasoning(_))));
        assert!(!events.iter().any(|e| matches!(e, StreamEvent::ToolCall(_))));
    }

    /// A gateway whose reasoning parser is not configured passes `<think>`
    /// straight through in `content`. It must still reach the reasoning
    /// channel — the same place the parsed path puts it — rather than being
    /// printed in the middle of the answer.
    ///
    /// Judged through the decoder, not through `InlineThink`: the stripper has
    /// its own tests, and those stay green whether or not this adapter ever
    /// calls it.
    #[test]
    fn a_think_block_in_content_arrives_as_reasoning() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        // Split mid-tag, the way a stream really arrives.
        for chunk in ["<think>weigh", "ing it up</th", "ink>the answer"] {
            ev.extend(d.feed(line(json!({"choices":[{"delta":{"content":chunk}}]})).as_bytes()));
        }
        ev.extend(
            d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"stop"}]})).as_bytes()),
        );
        ev.extend(d.feed(b"data: [DONE]\n"));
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
        assert_eq!(said, "the answer", "no tags reach the answer: {ev:?}");
        assert_eq!(thought, "weighing it up", "and the thinking is kept");
    }

    /// The reported case, as DashScope sends it: a reply flagged by its output
    /// moderation mid-stream. It reaches the person as what happened and what to
    /// do — not a bare `provider error: [data_inspection_failed/…]` — keeps the
    /// provider's code, and is not retried behind their back.
    #[test]
    fn a_moderation_refusal_mid_stream_says_what_to_do() {
        let mut d = SseDecoder::new();
        let mut ev = d.feed(line(json!({"choices":[{"delta":{"content":"好的，"}}]})).as_bytes());
        ev.extend(
            d.feed(
                line(json!({"error":{
                    "code":"data_inspection_failed",
                    "type":"data_inspection_failed",
                    "message":"Output data may contain inappropriate content."
                }}))
                .as_bytes(),
            ),
        );
        let err = ev
            .iter()
            .find_map(|e| match e {
                StreamEvent::Error(err) => Some(err),
                _ => None,
            })
            .expect("the refusal is an error");
        assert!(!err.retryable);
        assert_eq!(err.code.as_deref(), Some("data_inspection_failed"));
        assert!(
            !err.message.starts_with("provider error:"),
            "{}",
            err.message
        );
        assert!(err.message.contains("/model"), "{}", err.message);
        assert!(
            err.message
                .contains("Output data may contain inappropriate content."),
            "{}",
            err.message
        );
    }

    #[test]
    fn sse_text_then_usage_then_done() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"content":"Hel"}}]})).as_bytes()));
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"content":"lo"}}]})).as_bytes()));
        ev.extend(d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2}})).as_bytes()));
        ev.extend(d.feed(b"data: [DONE]\n"));
        assert!(matches!(&ev[0], StreamEvent::TextDelta(s) if s == "Hel"));
        assert!(matches!(&ev[1], StreamEvent::TextDelta(s) if s == "lo"));
        let usage = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::Usage(u) = e {
                    Some(*u)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(usage.prompt, 5);
        assert_eq!(usage.completion, 2);
        assert!(matches!(
            ev.last().unwrap(),
            StreamEvent::Done { truncated: false }
        ));
    }

    #[test]
    fn sse_malformed_data_line_surfaces_malformed_not_silent_drop() {
        // A non-empty, non-[DONE] `data:` payload that is not valid JSON is garbage
        // from the gateway. It must surface StreamEvent::Malformed (so the kernel can
        // retry it with a "格式异常" notice) rather than being silently dropped.
        let mut d = SseDecoder::new();
        let ev = d.feed(b"data: this is not json at all\n");
        assert!(
            ev.iter().any(|e| matches!(e, StreamEvent::Malformed)),
            "an unparseable data: line must surface StreamEvent::Malformed; got {:?}",
            kinds(&ev)
        );

        // Keepalive comments, blank lines, and empty `data:` payloads are normal SSE
        // noise — they must NOT be flagged malformed.
        let mut d2 = SseDecoder::new();
        let noise = d2.feed(b": keepalive ping\n\ndata: \n");
        assert!(
            !noise.iter().any(|e| matches!(e, StreamEvent::Malformed)),
            "comments / blank / empty-data lines must NOT be malformed; got {:?}",
            kinds(&noise)
        );
    }

    #[test]
    fn sse_terminal_decoder_ignores_all_later_chunks() {
        for failed in [false, true] {
            let mut d = SseDecoder::new().with_line_cap(64);
            let terminal = if failed {
                d.feed(&[b'x'; 65])
            } else {
                d.feed(b"data: [DONE]\n")
            };
            assert!(terminal
                .iter()
                .any(|e| matches!(e, StreamEvent::Done { .. } | StreamEvent::Error(_))));
            for chunk in [
                b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n".as_slice(),
                &[b'x'; 65],
                b"unfinished",
            ] {
                assert!(d.feed(chunk).is_empty(), "terminal decoder emitted again");
                assert!(d.buf.is_empty(), "terminal decoder retained bytes");
            }
            assert!(d.finish().is_empty());
        }
    }

    #[test]
    fn sse_fragmented_line_reuses_reserved_storage() {
        let mut d = SseDecoder::new().with_line_cap(2048);
        d.buf.reserve_exact(2048);
        let storage = d.buf.as_ptr();
        for _ in 0..1024 {
            assert!(d.feed(b"x").is_empty());
            assert_eq!(
                d.buf.as_ptr(),
                storage,
                "existing tail was reallocated despite reserved space"
            );
        }
        assert_eq!(d.buf.len(), 1024);
    }

    #[test]
    fn sse_line_cap_boundary_and_split_crlf_are_chunk_independent() {
        let bytes = b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\r\n";
        for split in 0..=bytes.len() {
            let mut d = SseDecoder::new().with_line_cap(bytes.len() - 1);
            let mut events = d.feed(&bytes[..split]);
            events.extend(d.feed(&bytes[split..]));
            assert_eq!(kinds(&events), ["text"], "split at {split}");
            let mut d = SseDecoder::new().with_line_cap(bytes.len() - 2);
            let mut events = d.feed(&bytes[..split]);
            events.extend(d.feed(&bytes[split..]));
            assert_eq!(kinds(&events), ["error"], "split at {split}");
            assert!(d.buf.is_empty());
        }
    }

    #[test]
    fn sse_every_byte_fragment_preserves_utf8_and_eof_completion() {
        let payload = format!(
            "{}data: [DONE]",
            line(json!({"choices":[{"delta":{"content":"你好🦀"}}]}))
        );
        let mut d = SseDecoder::new();
        let mut events = Vec::new();
        for byte in payload.as_bytes() {
            events.extend(d.feed(std::slice::from_ref(byte)));
        }
        events.extend(d.finish());
        assert_eq!(kinds(&events), ["text", "done"]);
        assert!(matches!(&events[0], StreamEvent::TextDelta(text) if text == "你好🦀"));
    }

    /// A provider that never sends `\n` must not grow the decoder without
    /// bound. The tail is refused once it passes the cap, and the stream is
    /// terminal (a later chunk cannot resume a line whose start was dropped).
    #[test]
    fn sse_unterminated_line_past_the_cap_fails_instead_of_buffering() {
        let mut d = SseDecoder::new().with_line_cap(64);
        let ev = d.feed(&[b'x'; 65]);
        assert_eq!(kinds(&ev), vec!["error"], "{ev:?}");
        let StreamEvent::Error(err) = &ev[0] else {
            unreachable!()
        };
        assert_eq!(err.code.as_deref(), Some("sse_line_too_large"));
        assert!(!err.retryable);
        assert!(d.feed(b"data: [DONE]\n").is_empty());
        assert!(d.finish().is_empty());
    }

    /// A complete line longer than the cap is refused before it is parsed.
    #[test]
    fn sse_complete_line_past_the_cap_fails() {
        let mut d = SseDecoder::new().with_line_cap(8);
        let ev = d.feed(b"xxxxxxxxx\n");
        assert_eq!(kinds(&ev), vec!["error"], "{ev:?}");
        assert!(matches!(
            &ev[0],
            StreamEvent::Error(e) if e.code.as_deref() == Some("sse_line_too_large")
        ));
    }

    /// The cap applies to the line, not to one transport chunk: a line split
    /// below the cap is still reassembled.
    #[test]
    fn sse_a_line_split_across_chunks_is_reassembled_under_the_cap() {
        let mut d = SseDecoder::new().with_line_cap(128);
        let line = line(json!({"choices":[{"delta":{"content":"ok"}}]}));
        assert!(line.len() <= 128, "fixture must fit the cap");
        let (head, tail) = line.split_at(line.len() / 2);
        assert!(d.feed(head.as_bytes()).is_empty());
        let ev = d.feed(tail.as_bytes());
        assert_eq!(kinds(&ev), vec!["text"]);
    }

    /// Many events in one transport chunk are decoded in order. This is the
    /// shape that made a per-line front-drain quadratic; it stays linear.
    #[test]
    fn sse_many_lines_in_one_chunk_decode_in_order() {
        let mut d = SseDecoder::new();
        let mut sse = String::new();
        for i in 0..1000 {
            sse.push_str(&line(
                json!({"choices":[{"delta":{"content":format!("{i},")}}]}),
            ));
        }
        let ev = d.feed(sse.as_bytes());
        let text: String = ev
            .iter()
            .filter_map(|e| match e {
                StreamEvent::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        let expected: String = (0..1000).map(|i| format!("{i},")).collect();
        assert_eq!(text, expected);
        assert_eq!(
            ev.iter()
                .filter(|e| matches!(e, StreamEvent::TextDelta(_)))
                .count(),
            1000
        );
    }

    #[test]
    fn sse_tool_call_assembled_from_fragments() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"read","arguments":"{\"pa"}}]}}]})).as_bytes()));
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a\"}"}}]}}]})).as_bytes()));
        ev.extend(
            d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})).as_bytes()),
        );
        assert_eq!(
            ev.iter()
                .filter(|e| matches!(e, StreamEvent::ToolCall(_)))
                .count(),
            1,
            "exactly one whole tool call, no partials"
        );
        let tc = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::ToolCall(t) = e {
                    Some(t.clone())
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(tc.id, "c1");
        assert_eq!(tc.name, "read");
        assert_eq!(tc.arguments, "{\"path\":\"a\"}");
    }

    #[test]
    fn seen_finish_gates_benign_trailing_eof_swallow() {
        // The mid-stream "gateway dropped keep-alive before `[DONE]`" swallow is
        // gated on `seen_finish()`. A NON-EMPTY finish_reason means the message is
        // complete → a trailing close_notify / UnexpectedEof is benign. An EMPTY
        // finish_reason (deepseek-v4-flash sends `""` on every content chunk) must
        // NOT arm it, or a genuine mid-content truncation would be silently
        // accepted as a complete turn.
        let mut d = SseDecoder::new();
        let _ = d.feed(
            line(json!({"choices":[{"delta":{"content":"hi"},"finish_reason":""}]})).as_bytes(),
        );
        assert!(
            !d.seen_finish(),
            "empty finish_reason must NOT arm seen_finish"
        );
        let _ = d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"stop"}]})).as_bytes());
        assert!(d.seen_finish(), "non-empty finish_reason arms seen_finish");
    }

    #[test]
    fn sse_tool_call_out_of_range_index_is_dropped_not_oom() {
        // A buggy/malicious server sending a huge `index` must NOT pad the buffer up
        // to that value (which would allocate ~a billion slots → OOM). The
        // out-of-range delta is dropped; a legitimate index-0 call in the same stream
        // still assembles. If the bound were missing this test would OOM/hang.
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"tool_calls":[{"index":999_999_999u64,"id":"evil","function":{"name":"x","arguments":"{}"}}]}}]})).as_bytes()));
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_ok","function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]}}]})).as_bytes()));
        ev.extend(
            d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})).as_bytes()),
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
        assert_eq!(calls[0].id, "call_ok");
    }

    #[test]
    fn sse_empty_string_finish_reason_does_not_drop_tool_calls() {
        // SenseNova's free `deepseek-v4-flash` sends `"finish_reason":""` (EMPTY
        // STRING, not null) on EVERY streaming chunk — reasoning AND tool_call
        // fragments — and only the real `"tool_calls"` on the final chunk
        // (captured from the live wire 2026-07-20). Setting `seen_finish` on the
        // empty string made the decoder discard every later tool_call delta
        // (the `if self.seen_finish { return }` guard), so a real web_search
        // call vanished and the model showed "0 工具".
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        // reasoning chunk carrying finish_reason:"" — must NOT arm seen_finish
        ev.extend(d.feed(line(json!({"choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"searching"},"finish_reason":""}]})).as_bytes()));
        // tool_call fragments, each ALSO carrying finish_reason:""
        ev.extend(d.feed(line(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_915","function":{"name":"web_search","arguments":""}}]},"finish_reason":""}]})).as_bytes()));
        ev.extend(d.feed(line(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"query\":\"bj\"}"}}]},"finish_reason":""}]})).as_bytes()));
        // real terminal chunk
        ev.extend(d.feed(line(json!({"choices":[{"index":0,"delta":{"content":""},"finish_reason":"tool_calls"}]})).as_bytes()));
        let calls: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let StreamEvent::ToolCall(t) = e {
                    Some(t.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            calls.len(),
            1,
            "empty-string finish_reason must not drop the tool call: {ev:?}"
        );
        assert_eq!(calls[0].name, "web_search");
        assert_eq!(calls[0].arguments, "{\"query\":\"bj\"}");
    }

    #[test]
    fn sse_tool_call_flushed_at_done_without_a_nonempty_finish_reason() {
        // Defensive companion to the test above: a gateway that reports ONLY
        // `finish_reason:""` (never a real non-empty reason) and terminates with
        // `data: [DONE]` must still get its accumulated tool call flushed. Since
        // "" is (correctly) non-terminal, the flush now has to happen at [DONE]
        // — which mirrors the stream-EOF `finish()` path.
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"web_search","arguments":"{\"q\":\"x\"}"}}]},"finish_reason":""}]})).as_bytes()));
        ev.extend(d.feed(b"data: [DONE]\n"));
        let calls: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let StreamEvent::ToolCall(t) = e {
                    Some(t.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            calls.len(),
            1,
            "tool call must be flushed at [DONE] even without a non-empty finish_reason: {ev:?}"
        );
        assert_eq!(calls[0].name, "web_search");
        assert_eq!(calls[0].arguments, "{\"q\":\"x\"}");
        assert!(
            ev.iter().any(|e| matches!(e, StreamEvent::Done { .. })),
            "Done must still be emitted at [DONE]: {ev:?}"
        );
    }

    #[test]
    fn sse_multi_index_tool_calls() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(
            d.feed(
                line(json!({"choices":[{"delta":{"tool_calls":[
                    {"index":0,"id":"c0","function":{"name":"a","arguments":"{}"}},
                    {"index":1,"id":"c1","function":{"name":"b","arguments":"{}"}}
                ]}}]}))
                .as_bytes(),
            ),
        );
        ev.extend(
            d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})).as_bytes()),
        );
        let calls: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let StreamEvent::ToolCall(t) = e {
                    Some(t.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "a");
        assert_eq!(calls[1].name, "b");
    }

    /// A gateway that numbers every parallel call 0 and sends each of them whole.
    #[test]
    fn sse_parallel_tool_calls_that_share_an_index_stay_apart() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        for chunk in [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"read_file","arguments":"{\"file_path\":\"one\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"b","function":{"name":"bash","arguments":"{\"command\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"ls\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        ] {
            ev.extend(d.feed(format!("data: {chunk}\n\n").as_bytes()));
        }
        let calls: Vec<_> = ev
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCall(c) => {
                    Some((c.id.as_str(), c.name.as_str(), c.arguments.as_str()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            [
                ("a", "read_file", r#"{"file_path":"one"}"#),
                ("b", "bash", r#"{"command":"ls"}"#),
            ]
        );
    }

    /// One call whose every fragment comes under a new id is still one call.
    #[test]
    fn sse_a_new_id_on_each_fragment_does_not_split_a_call() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        for chunk in [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"bash","arguments":"{\"command\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"b","function":{"name":"bash","arguments":"\"ls\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        ] {
            ev.extend(d.feed(format!("data: {chunk}\n\n").as_bytes()));
        }
        let calls: Vec<_> = ev
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCall(c) => Some(c.arguments.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(calls, [r#"{"command":"ls"}"#]);
    }

    /// A gateway that omits `index` but sends `id` on each delta: the calls must
    /// split by `id`, not collapse into one corrupt call whose arguments are
    /// several calls concatenated (the old `unwrap_or(0)`).
    #[test]
    fn sse_parallel_tool_calls_without_index_split_by_id() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(
            d.feed(
                line(json!({"choices":[{"delta":{"tool_calls":[
                    {"id":"c0","function":{"name":"a","arguments":"{\"x\":1"}},
                    {"id":"c1","function":{"name":"b","arguments":"{\"y\":2"}}
                ]}}]}))
                .as_bytes(),
            ),
        );
        // Continuation deltas, still without index, carry the id so each lands on
        // its own call rather than both appending to slot 0.
        ev.extend(
            d.feed(
                line(json!({"choices":[{"delta":{"tool_calls":[
                    {"id":"c0","function":{"arguments":"}"}},
                    {"id":"c1","function":{"arguments":"}"}}
                ]}}]}))
                .as_bytes(),
            ),
        );
        ev.extend(
            d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})).as_bytes()),
        );
        let calls: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let StreamEvent::ToolCall(t) = e {
                    Some(t.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(calls.len(), 2, "two ids → two calls, not one merged");
        assert_eq!(calls[0].name, "a");
        assert_eq!(calls[0].arguments, "{\"x\":1}", "args are this call's only");
        assert_eq!(calls[1].name, "b");
        assert_eq!(calls[1].arguments, "{\"y\":2}");
    }

    /// A gateway can leave a buffered slot WITHOUT a `function.name`: an `id` on its own,
    /// or argument fragments landing on an index whose name never arrives. Such a call
    /// cannot be dispatched (tools resolve by name), so it must not be emitted — doing so
    /// produced a 0ms unknown-tool failure every single time, observed downstream as
    /// recurring "empty tool name" errors accumulating through long sessions.
    #[test]
    fn sse_nameless_tool_call_is_dropped() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(
            d.feed(
                line(json!({"choices":[{"delta":{"tool_calls":[
                    {"index":0,"id":"c0","function":{"arguments":"{}"}},
                    {"index":1,"id":"c1","function":{"name":"real","arguments":"{}"}}
                ]}}]}))
                .as_bytes(),
            ),
        );
        ev.extend(
            d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})).as_bytes()),
        );
        let calls: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let StreamEvent::ToolCall(t) = e {
                    Some(t.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(calls.len(), 1, "only the named call may survive: {calls:?}");
        assert_eq!(calls[0].name, "real");
    }

    /// Companion to `sse_nameless_tool_call_is_dropped` covering the OTHER flush site:
    /// `finish()` (stream terminates at `[DONE]` with only a non-terminal
    /// `finish_reason:""`, so buffered calls flush there, not in the finish_reason
    /// branch). A nameless slot must be dropped here too; the named call survives.
    #[test]
    fn sse_nameless_tool_call_dropped_on_finish_flush() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(
            d.feed(
                line(json!({"choices":[{"delta":{"tool_calls":[
                    {"index":0,"id":"c0","function":{"arguments":"{}"}},
                    {"index":1,"id":"c1","function":{"name":"real","arguments":"{}"}}
                ]},"finish_reason":""}]}))
                .as_bytes(),
            ),
        );
        ev.extend(d.feed(b"data: [DONE]\n"));
        let calls: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let StreamEvent::ToolCall(t) = e {
                    Some(t.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            calls.len(),
            1,
            "the finish() flush must drop the nameless slot too: {calls:?}"
        );
        assert_eq!(calls[0].name, "real");
    }

    #[test]
    fn sse_byte_split_robust_and_utf8_safe() {
        let payload = format!(
            "{}{}",
            line(json!({"choices":[{"delta":{"content":"héllo世界"}}]})),
            "data: [DONE]\n"
        );
        let mut d1 = SseDecoder::new();
        let whole = d1.feed(payload.as_bytes());
        let mut d2 = SseDecoder::new();
        let mut split = Vec::new();
        for b in payload.as_bytes() {
            split.extend(d2.feed(&[*b]));
        }
        assert_eq!(format!("{:?}", whole), format!("{:?}", split));
        assert!(matches!(&whole[0], StreamEvent::TextDelta(s) if s == "héllo世界"));
    }

    #[test]
    fn sse_length_sets_truncated() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(
            d.feed(
                line(json!({"choices":[{"delta":{"content":"x"},"finish_reason":"length"}]}))
                    .as_bytes(),
            ),
        );
        ev.extend(d.feed(b"data: [DONE]\n"));
        assert!(matches!(
            ev.last().unwrap(),
            StreamEvent::Done { truncated: true }
        ));
    }

    #[test]
    fn sse_record_replay_fixture() {
        let fixture = [
            json!({"choices":[{"delta":{"role":"assistant","content":""}}]}),
            json!({"choices":[{"delta":{"reasoning_content":"think"}}]}),
            json!({"choices":[{"delta":{"content":"Hi "}}]}),
            json!({"choices":[{"delta":{"content":"there"}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"now","arguments":"{}"}}]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":4,"prompt_cache_hit_tokens":8}}),
        ];
        let mut sse = String::new();
        for v in &fixture {
            sse.push_str(&line(v.clone()));
        }
        sse.push_str("data: [DONE]\n");

        let mut d = SseDecoder::new();
        let ev = d.feed(sse.as_bytes());
        // The tool_calls delta chunk now also emits a streaming `tooldelta` fragment
        // (live display) BEFORE the whole `tool` call is emitted at finish_reason.
        assert_eq!(
            kinds(&ev),
            vec![
                "reason",
                "text",
                "text",
                "tooldelta",
                "tool",
                "usage",
                "done"
            ]
        );
        let usage = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::Usage(u) = e {
                    Some(*u)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(usage.cached, 8);
    }

    #[test]
    fn streaming_tool_call_emits_deltas_then_whole_call() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        // id+name arrive first, then arguments stream across two chunks.
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"search","arguments":"{\"q\":"}}]}}]})).as_bytes()));
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"hi\"}"}}]}}]})).as_bytes()));
        ev.extend(
            d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})).as_bytes()),
        );

        // Streaming fragments (live display): id/name on the first, args chunks on both.
        let deltas: Vec<(u32, Option<String>, Option<String>, String)> = ev
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments,
                } => Some((*index, id.clone(), name.clone(), arguments.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(deltas.len(), 2);
        assert_eq!(
            deltas[0],
            (
                0,
                Some("c1".into()),
                Some("search".into()),
                "{\"q\":".into()
            )
        );
        assert_eq!(deltas[1], (0, None, None, "\"hi\"}".into()));

        // The WHOLE call (execution) is emitted once at finish, args reassembled.
        let whole: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let StreamEvent::ToolCall(c) = e {
                    Some(c.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].id, "c1");
        assert_eq!(whole[0].name, "search");
        assert_eq!(whole[0].arguments, "{\"q\":\"hi\"}");
    }

    #[test]
    fn usage_cache_field_fallback_glm() {
        let mut d = SseDecoder::new();
        let ev = d.feed(
            format!(
                "{}{}",
                line(json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"cached_tokens":2}})),
                "data: [DONE]\n"
            )
            .as_bytes(),
        );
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
        assert_eq!(u.cached, 2);
    }

    #[test]
    fn deepseek_cache_split_recovers_missing_prompt_total() {
        let usage = map_usage(ChunkUsage {
            prompt_tokens: None,
            completion_tokens: Some(7),
            prompt_cache_hit_tokens: Some(80),
            prompt_cache_miss_tokens: Some(20),
            cached_tokens: None,
            prompt_tokens_details: None,
        });

        assert_eq!(usage.prompt, 100);
        assert_eq!(usage.cached, 80);
        assert_eq!(usage.completion, 7);
    }

    #[test]
    fn sse_emits_provider_response_id_once() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(
            d.feed(line(json!({"id":"resp_xyz","choices":[{"delta":{"content":"a"}}]})).as_bytes()),
        );
        // same id repeats on later chunks — must NOT re-emit.
        ev.extend(
            d.feed(line(json!({"id":"resp_xyz","choices":[{"delta":{"content":"b"}}]})).as_bytes()),
        );
        let ids: Vec<String> = ev
            .iter()
            .filter_map(|e| {
                if let StreamEvent::ResponseId(id) = e {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            ids,
            vec!["resp_xyz".to_string()],
            "response id emitted exactly once, with value"
        );
    }

    #[test]
    fn sse_emits_provider_response_model_once() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(
            d.feed(
                line(json!({
                    "id":"resp_xyz",
                    "model":"deepseek-v4-flash",
                    "choices":[{"delta":{"content":"a"}}]
                }))
                .as_bytes(),
            ),
        );
        ev.extend(
            d.feed(
                line(json!({
                    "id":"resp_xyz",
                    "model":"deepseek-v4-flash",
                    "choices":[{"delta":{"content":"b"}}]
                }))
                .as_bytes(),
            ),
        );
        let models: Vec<String> = ev
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ResponseModel(model) => Some(model.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(models, vec!["deepseek-v4-flash"]);
    }

    #[test]
    fn sse_mid_stream_error_chunk_surfaces_code_and_reason() {
        let mut d = SseDecoder::new();
        let ev = d.feed(
            line(json!({"error":{"message":"the model is overloaded","type":"server_error","code":"overloaded"}}))
                .as_bytes(),
        );
        let err = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::Error(e) = e {
                    Some(e.clone())
                } else {
                    None
                }
            })
            .expect("a mid-stream error chunk must surface a StreamEvent::Error");
        assert!(
            err.message.contains("server_error"),
            "must carry error type: {}",
            err.message
        );
        assert!(
            err.message.contains("overloaded"),
            "must carry error code: {}",
            err.message
        );
        assert!(
            err.message.contains("the model is overloaded"),
            "must carry reason: {}",
            err.message
        );
        assert!(
            !err.retryable,
            "a non-HTTP-status mid-stream error stays non-retryable"
        );
        assert_eq!(err.http_status, None, "a string code is not an HTTP status");
        assert_eq!(
            err.code.as_deref(),
            Some("overloaded"),
            "structured code on mid-stream error"
        );
    }

    #[test]
    fn sse_mid_stream_429_error_chunk_recovers_http_status_for_retry() {
        // OpenRouter (and similar gateways) open the stream with HTTP 200, then relay
        // an upstream rate-limit as an in-band error object: `data: {"error":{"code":429,..}}`.
        // The decoder must recover the 429 as `http_status` so the kernel's mid-stream
        // 429 handler fires (safe to retry before any content), instead of surfacing a
        // status-less, non-retryable provider error that terminates the turn.
        let mut d = SseDecoder::new();
        let ev = d.feed(
            line(json!({"error":{"message":"Provider returned error","code":429}})).as_bytes(),
        );
        let err = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::Error(e) = e {
                    Some(e.clone())
                } else {
                    None
                }
            })
            .expect("a mid-stream error chunk must surface a StreamEvent::Error");
        assert_eq!(
            err.http_status,
            Some(429),
            "in-band 429 must recover its HTTP status for the kernel retry path"
        );
        assert!(
            err.retryable,
            "an in-band 429 is retryable (kernel decides retry vs pause by content/terminal)"
        );
        assert_eq!(
            err.code.as_deref(),
            Some("429"),
            "structured code preserved"
        );
    }

    #[test]
    fn sse_mid_stream_vendor_code_not_mislabeled_as_http_status() {
        // A vendor-specific numeric code (e.g. billing `1113`) is NOT an HTTP status:
        // it must not be mislabeled, so the turn takes the generic terminate path rather
        // than the 429 retry path.
        let mut d = SseDecoder::new();
        let ev = d.feed(line(json!({"error":{"message":"余额不足","code":1113}})).as_bytes());
        let err = ev
            .iter()
            .find_map(|e| {
                if let StreamEvent::Error(e) = e {
                    Some(e.clone())
                } else {
                    None
                }
            })
            .expect("a mid-stream error chunk must surface a StreamEvent::Error");
        assert_eq!(
            err.http_status, None,
            "a vendor code outside 100-599 is not an HTTP status"
        );
        assert!(
            !err.retryable,
            "an unmapped vendor code stays non-retryable"
        );
    }

    #[test]
    fn error_obj_and_code_extract_type_code_reason() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"message":"The model `x` does not exist","type":"invalid_request_error","code":"model_not_found"}"#,
        )
        .unwrap();
        let formatted = parse_error_obj(&v);
        assert!(formatted.contains("invalid_request_error"), "{formatted}");
        assert!(formatted.contains("model_not_found"), "{formatted}");
        assert!(formatted.contains("does not exist"), "{formatted}");
        assert_eq!(error_code(&v).as_deref(), Some("model_not_found"));
        // missing `code` falls back to `type`; numeric code normalizes to a string.
        let v2: serde_json::Value =
            serde_json::from_str(r#"{"message":"x","type":"server_error"}"#).unwrap();
        assert_eq!(error_code(&v2).as_deref(), Some("server_error"));
        let v3: serde_json::Value = serde_json::from_str(r#"{"message":"x","code":429}"#).unwrap();
        assert_eq!(error_code(&v3).as_deref(), Some("429"));
    }

    #[test]
    fn extract_error_detail_covers_all_envelope_shapes() {
        // OpenAI / Anthropic `{"error":{...}}` → tagged "[type/code] message".
        let openai = extract_error_detail(
            r#"{"error":{"message":"boom","type":"rate_limit","code":"429"}}"#,
        );
        assert!(
            openai.contains("boom") && openai.contains("rate_limit"),
            "{openai}"
        );
        // FastAPI / AtomGit `{"detail":{"message":...}}`.
        assert_eq!(
            extract_error_detail(r#"{"detail":{"code":"X","message":"请升级"}}"#),
            "[X] 请升级"
        );
        // FastAPI `{"detail":"..."}` string form.
        assert_eq!(extract_error_detail(r#"{"detail":"nope"}"#), "nope");
        // GLM-style TOP-LEVEL `{"code","message"}` keeps both fields so callers can
        // distinguish auth, quota, and concurrency failures that share one HTTP status.
        assert_eq!(
            extract_error_detail(r#"{"code":"1113","message":"余额不足或无可用资源包,请充值。"}"#),
            "[1113] 余额不足或无可用资源包,请充值。"
        );
        // Non-JSON / unknown shape → raw body (truncated).
        assert_eq!(extract_error_detail("plain text error"), "plain text error");
        assert_eq!(
            provider_error_code(&json!({
                "detail": {
                    "code": "atomgit_session_concurrency_conflict",
                    "message": "busy"
                }
            })),
            Some("atomgit_session_concurrency_conflict".into())
        );
    }

    #[test]
    fn friendly_http_error_wraps_billing_and_auth_codes() {
        // Shared across provider protocols; lives in the parent `provider` module.
        use super::super::friendly_http_error;
        // 402 欠费: concise actionable headline + the code; raw English detail is
        // dropped (redundant, and this short form folds into the summary line).
        assert_eq!(
            friendly_http_error(402, "Insufficient Balance"),
            "The account balance is not sufficient (HTTP 402)"
        );
        // 403 is NOT necessarily auth: AtomGit also uses it for session-concurrency
        // conflicts. Preserve the structured reason instead of inventing an API-key error.
        assert_eq!(
            friendly_http_error(
                403,
                "[atomgit_session_concurrency_conflict/403] 该模型不支持多窗口同时发起请求"
            ),
            "HTTP 403: [atomgit_session_concurrency_conflict/403] 该模型不支持多窗口同时发起请求"
        );
        assert_eq!(
            friendly_http_error(403, "user has no codingplan"),
            "No CodingPlan is active on this account (HTTP 403). Run /login to sign in again and claim one."
        );
        assert_eq!(
            friendly_http_error(403, "USER HAS NO CODINGPLAN"),
            "No CodingPlan is active on this account (HTTP 403). Run /login to sign in again and claim one."
        );
        // 401 KEEPS its detail (unlike 402): `invalid_api_key` and
        // `invalid_client_signature` both arrive as 401 and need opposite fixes,
        // and the headline is identical for both.
        assert_eq!(
            friendly_http_error(
                401,
                "[invalid_request_error/invalid_api_key] Incorrect API key provided."
            ),
            "The API key is not authorised or no longer valid (HTTP 401): [invalid_request_error/invalid_api_key] Incorrect API key provided."
        );
        assert_eq!(
            friendly_http_error(
                401,
                "[authentication_error/invalid_client_signature] bad signature"
            ),
            "The API key is not authorised or no longer valid (HTTP 401): [authentication_error/invalid_client_signature] bad signature"
        );
        // Empty / whitespace-only body: bare headline, no dangling separator.
        assert_eq!(
            friendly_http_error(401, ""),
            "The API key is not authorised or no longer valid (HTTP 401)"
        );
        assert_eq!(
            friendly_http_error(401, "   "),
            "The API key is not authorised or no longer valid (HTTP 401)"
        );
        // 429 is NOT wrapped (kernel rate-limit path owns it — must keep the
        // literal `HTTP 429: ` prefix so `rate_limit_server_message` can strip it).
        assert_eq!(friendly_http_error(429, "slow down"), "HTTP 429: slow down");
        // Unknown/other codes keep the original shape (detail is the only signal).
        assert_eq!(friendly_http_error(500, "boom"), "HTTP 500: boom");
    }

    #[test]
    fn clean_eof_without_terminal_signal_is_an_interruption() {
        for delta in [
            json!({"content": "partial answer"}),
            json!({"reasoning_content": "partial reasoning"}),
            json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": "{\"command\":\"echo"}}]}),
        ] {
            let mut decoder = SseDecoder::new();
            let mut events = decoder
                .feed(line(json!({"choices": [{"delta": delta, "finish_reason": ""}]})).as_bytes());
            events.extend(decoder.finish());
            assert!(events.iter().any(|event| matches!(event, StreamEvent::Error(error)
                if error.code.as_deref() == Some(atomcode_kernel::stream::STREAM_TRANSPORT_INTERRUPTED_CODE)
                    && !error.retryable)), "{events:?}");
            assert!(
                !events.iter().any(|event| matches!(
                    event,
                    StreamEvent::Done { .. } | StreamEvent::ToolCall(_)
                )),
                "{events:?}"
            );
            assert!(
                decoder.finish().is_empty(),
                "terminal errors must not repeat"
            );
        }
    }

    #[test]
    fn eof_accepts_a_terminal_line_without_a_trailing_newline() {
        for (terminal, truncated) in [
            (
                line(json!({"choices": [{"delta": {}, "finish_reason": "stop"}]})),
                false,
            ),
            ("data: [DONE]\n".to_string(), false),
            (
                line(json!({"choices": [{"delta": {}, "finish_reason": "length"}]})),
                true,
            ),
        ] {
            let mut decoder = SseDecoder::new();
            let mut events = decoder
                .feed(line(json!({"choices": [{"delta": {"content": "complete"}}]})).as_bytes());
            events.extend(decoder.feed(terminal.trim_end().as_bytes()));
            events.extend(decoder.finish());
            assert!(
                matches!(events.last(), Some(StreamEvent::Done { truncated: actual }) if *actual == truncated),
                "{events:?}"
            );
        }
    }

    #[test]
    fn sse_finish_without_done_flushes() {
        let mut d = SseDecoder::new();
        let mut ev = d.feed(line(json!({"choices":[{"delta":{"content":"x"}}]})).as_bytes());
        ev.extend(
            d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"stop"}]})).as_bytes()),
        );
        // A valid finish_reason makes EOF benign even without [DONE].
        ev.extend(d.finish());
        assert!(matches!(
            ev.last().unwrap(),
            StreamEvent::Done { truncated: false }
        ));
    }

    #[test]
    fn sse_degenerate_stream_after_finish_reason() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"content":"ok"}}]})).as_bytes()));
        ev.extend(
            d.feed(line(json!({"choices":[{"delta":{},"finish_reason":"stop"}]})).as_bytes()),
        );
        assert!(!d.done);

        // This tool call delta chunk arrives after finish_reason.
        // It must trigger early termination:
        ev.extend(d.feed(line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"x"}}]}}]})).as_bytes()));
        assert!(d.done);
        assert_eq!(kinds(&ev), vec!["text", "done"]);

        // Any further feed calls should produce nothing because the decoder is done.
        let further = d.feed(line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"y"}}]}}]})).as_bytes());
        assert!(further.is_empty());
    }

    #[test]
    fn failed_terminals_preserve_received_usage_without_executing_calls() {
        for mode in ["content_filter", "unknown", "limit", "eof"] {
            let mut decoder = SseDecoder::new();
            let mut events = decoder.feed(line(json!({"choices": [{"delta": {"content": "partial", "tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": "{}"}}]}}]})).as_bytes());
            events.extend(decoder.feed(line(json!({"choices": [], "usage": {"prompt_tokens": 11, "completion_tokens": 5}})).as_bytes()));
            match mode {
                "eof" => events.extend(decoder.finish()),
                "limit" => {
                    decoder.tool_call_delta_count = MAX_TOOL_CALL_DELTAS;
                    events.extend(decoder.feed(line(json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": " "}}]}}]})).as_bytes()));
                }
                reason => events.extend(decoder.feed(
                    line(json!({"choices": [{"delta": {}, "finish_reason": reason}]})).as_bytes(),
                )),
            }
            let usages: Vec<_> = events
                .iter()
                .enumerate()
                .filter_map(|(index, event)| match event {
                    StreamEvent::Usage(usage) => Some((index, *usage)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                usages.len(),
                1,
                "{mode}: paid tokens must not disappear on failure: {events:?}"
            );
            assert_eq!(
                usages[0].1,
                TokenUsage {
                    prompt: 11,
                    completion: 5,
                    cached: 0
                }
            );
            let error = events
                .iter()
                .position(|event| matches!(event, StreamEvent::Error(_)))
                .unwrap();
            assert!(usages[0].0 < error);
            assert!(!events
                .iter()
                .any(|event| matches!(event, StreamEvent::Done { .. } | StreamEvent::ToolCall(_))));
        }
    }

    #[test]
    fn unsuccessful_finish_reasons_do_not_commit_partial_text_or_calls() {
        for reason in ["content_filter", "unknown", "error", "unexpected_reason"] {
            let mut decoder = SseDecoder::new();
            let mut events = decoder.feed(line(json!({"choices": [{"delta": {
                "content": "partial design", "tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": "{}"}}]
            }}]})).as_bytes());
            events.extend(decoder.feed(
                line(json!({"choices": [{"delta": {}, "finish_reason": reason}]})).as_bytes(),
            ));
            events.extend(decoder.feed(b"data: [DONE]\n"));
            events.extend(decoder.finish());
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, StreamEvent::Error(error) if !error.retryable)),
                "{reason}: {events:?}"
            );
            assert!(
                !events.iter().any(|event| matches!(
                    event,
                    StreamEvent::Done { .. } | StreamEvent::ToolCall(_)
                )),
                "{reason}: {events:?}"
            );
        }
    }

    #[test]
    fn token_limit_does_not_flush_pending_tool_calls() {
        let mut decoder = SseDecoder::new();
        let mut events = decoder.feed(line(json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": "{}"}}]}}]})).as_bytes());
        events.extend(
            decoder.feed(
                line(json!({"choices": [{"delta": {}, "finish_reason": "length"}]})).as_bytes(),
            ),
        );
        events.extend(decoder.feed(b"data: [DONE]\n"));
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Done { truncated: true })
        ));
        assert!(!events
            .iter()
            .any(|event| matches!(event, StreamEvent::ToolCall(_))));
    }

    #[test]
    fn tool_fragment_limit_is_enforced_within_one_chunk() {
        let mut decoder = SseDecoder::new();
        decoder.tool_call_delta_count = MAX_TOOL_CALL_DELTAS - 2;
        let fragment =
            json!({"index": 0, "id": "c1", "function": {"name": "bash", "arguments": " "}});
        let events = decoder.feed(
            line(json!({"choices": [{"delta": {"tool_calls": vec![fragment; 3]}}]})).as_bytes(),
        );
        assert_eq!(decoder.tool_call_delta_count, MAX_TOOL_CALL_DELTAS);
        assert!(events
            .iter()
            .any(|event| matches!(event, StreamEvent::Error(_))));
        assert!(!events
            .iter()
            .any(|event| matches!(event, StreamEvent::ToolCall(_) | StreamEvent::Done { .. })));
    }

    #[test]
    fn tool_argument_bytes_are_bounded_per_response() {
        let mut decoder = SseDecoder::new().with_arg_cap(8);
        let delta = |index: usize, args: &str| {
            line(json!({"choices": [{"delta": {"tool_calls": [{
                "index": index,
                "function": {"arguments": args}
            }]}}]}))
        };

        // Parallel calls share one budget: the response as a whole, not each
        // call, is bounded by the output it may produce. At the cap is valid.
        let mut events = decoder.feed(delta(0, "12345").as_bytes());
        events.extend(decoder.feed(delta(1, "678").as_bytes()));
        assert!(!decoder.done, "{events:?}");
        assert_eq!(decoder.tool_calls[0].2, "12345");
        assert_eq!(decoder.tool_calls[1].2, "678");

        // One more byte in either call refuses the stream and never flushes
        // the partial calls, even though neither alone is over the cap.
        events.extend(decoder.feed(delta(0, "9").as_bytes()));
        assert!(decoder.done, "{events:?}");
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::Error(error)
                if error.code.as_deref() == Some("tool_call_arguments_too_large")
        )));
        assert!(!events
            .iter()
            .any(|event| matches!(event, StreamEvent::ToolCall(_) | StreamEvent::Done { .. })));
    }

    #[test]
    fn sse_degenerate_stream_exceeding_hard_limit() {
        let mut d = SseDecoder::new();
        let mut ev = Vec::new();
        // The last fragment the limit allows, then one more.
        let delta_chunk = line(
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"w","arguments":"x"}}]}}]}),
        );
        let delta_bytes = delta_chunk.as_bytes();
        d.tool_call_delta_count = MAX_TOOL_CALL_DELTAS - 1;
        ev.extend(d.feed(delta_bytes));
        assert!(!d.done);

        ev.extend(d.feed(delta_bytes));
        assert!(d.done);
        assert!(matches!(ev.last().unwrap(), StreamEvent::Error(_)));
        assert!(!ev
            .iter()
            .any(|event| matches!(event, StreamEvent::ToolCall(_) | StreamEvent::Done { .. })));
    }

    // ---- mid-stream re-open (v1 parity: retry a body that dies before any event) ----

    /// Fully consume one HTTP request (headers + Content-Length body) so the
    /// client's `send()` always completes — otherwise an unread body can surface
    /// as an OPEN error and mask the mid-stream behaviour under test.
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

    /// A request's body, read off the socket in full.
    fn read_http_request_body(s: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let n = match s.read(&mut tmp) {
                Ok(0) | Err(_) => return String::new(),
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
                while buf.len() < pos + 4 + clen {
                    match s.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    }
                }
                return String::from_utf8_lossy(&buf[pos + 4..]).into_owned();
            }
        }
    }

    /// The whole loop through a real provider: thinking handed back goes under
    /// `reasoning_content` until the server is heard streaming it as
    /// `reasoning`, and under `reasoning` from the next request on.
    #[tokio::test]
    async fn thinking_goes_back_under_the_name_the_server_streamed_it_under() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                bodies.push(read_http_request_body(&mut s));
                let sse = "data: {\"choices\":[{\"delta\":{\"reasoning\":\"weighing\"}}]}\n\n\
                           data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n\
                           data: [DONE]\n\n";
                s.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
                    )
                    .as_bytes(),
                )
                .unwrap();
                s.flush().unwrap();
            }
            bodies
        });

        // A thinking model whose policy hands thinking back on the turns that had it.
        let cfg = OpenAiCompatConfig::new("k", format!("http://127.0.0.1:{port}"), "glm-test");
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        let mut earlier = Message::assistant("an earlier answer", vec![]);
        earlier.reasoning = Some("earlier thinking".into());
        let history = vec![Message::user("q1"), earlier, Message::user("q2")];

        for _ in 0..2 {
            let events: Vec<StreamEvent> = provider
                .chat_stream(&history, &[], &ChatOptions::default())
                .await
                .expect("open")
                .collect()
                .await;
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, StreamEvent::Reasoning(r) if r == "weighing")),
                "the streamed thinking is read: {events:?}"
            );
        }

        let bodies = server.join().unwrap();
        let assistant = |body: &str| {
            let v: Value = serde_json::from_str(body).expect("a JSON body");
            v["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["role"] == "assistant")
                .cloned()
                .unwrap()
        };
        let first = assistant(&bodies[0]);
        assert_eq!(
            first["reasoning_content"], "earlier thinking",
            "before hearing: {first}"
        );
        assert!(first.get("reasoning").is_none(), "{first}");
        let second = assistant(&bodies[1]);
        assert_eq!(
            second["reasoning"], "earlier thinking",
            "after hearing: {second}"
        );
        assert!(second.get("reasoning_content").is_none(), "{second}");
    }

    #[tokio::test]
    async fn midstream_eof_before_any_event_reopens_and_succeeds() {
        use std::io::Write;
        use std::net::TcpListener;

        // Mock gateway: connection #1 opens a chunked 200 then drops the socket
        // before sending any chunk — reproducing the reported
        // "unexpected EOF during chunk size line". Because NOTHING reached the
        // consumer, the provider must transparently re-open (v1 parity); the
        // caller then sees only the successful connection #2 response.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let handle = std::thread::spawn(move || {
            // #1: chunked 200, then abrupt close with no chunk → mid-stream EOF.
            let (mut s1, _) = listener.accept().unwrap();
            read_http_request(&mut s1);
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .unwrap();
            s1.flush().unwrap();
            drop(s1);

            // #2: a complete, close-delimited SSE body.
            let (mut s2, _) = listener.accept().unwrap();
            read_http_request(&mut s2);
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
            s2.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}")
                    .as_bytes(),
            )
            .unwrap();
            s2.flush().unwrap();
            drop(s2);
        });

        let cfg = OpenAiCompatConfig::new("k", format!("http://127.0.0.1:{port}"), "glm-test");
        let provider = OpenAiCompatProvider::new(cfg).unwrap();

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
    async fn abandoned_attempt_metadata_is_not_emitted_after_reopen() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let handle = std::thread::spawn(move || {
            let (mut stale, _) = listener.accept().unwrap();
            read_http_request(&mut stale);
            let payload =
                "data: {\"id\":\"resp_stale\",\"model\":\"model-stale\",\"choices\":[]}\n\n";
            stale
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .unwrap();
            stale
                .write_all(format!("{:x}\r\n{payload}\r\n", payload.len()).as_bytes())
                .unwrap();
            stale.flush().unwrap();
            drop(stale);

            let (mut fresh, _) = listener.accept().unwrap();
            read_http_request(&mut fresh);
            let body = "data: {\"id\":\"resp_fresh\",\"model\":\"model-fresh\",\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
            fresh
                .write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}")
                        .as_bytes(),
                )
                .unwrap();
            fresh.flush().unwrap();
        });

        let mut cfg = OpenAiCompatConfig::new("k", format!("http://127.0.0.1:{port}"), "glm-test");
        cfg.retry.base_delay = std::time::Duration::from_millis(1);
        cfg.retry.max_delay = std::time::Duration::from_millis(2);
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        let events: Vec<StreamEvent> = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .unwrap()
            .collect()
            .await;

        let ids: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ResponseId(id) => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let models: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ResponseModel(model) => Some(model.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["resp_fresh"]);
        assert_eq!(models, vec!["model-fresh"]);
        assert!(!events
            .iter()
            .any(|event| matches!(event, StreamEvent::Error(_))));

        let _ = handle.join();
    }

    #[tokio::test]
    async fn midstream_reset_twice_before_any_event_reopens_until_success() {
        use std::io::Write;
        use std::net::TcpListener;

        // A gateway resetting connections under load can drop MORE than one
        // attempt before a healthy backend answers. Connections #1 and #2 both
        // open a chunked 200 then close before any chunk (nothing reached the
        // consumer); #3 serves a complete body. With a single reopen this would
        // surface an error after #2 — the provider must reopen twice and deliver
        // only #3's response.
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
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
            s3.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}")
                    .as_bytes(),
            )
            .unwrap();
            s3.flush().unwrap();
            drop(s3);
        });

        let mut cfg = OpenAiCompatConfig::new("k", format!("http://127.0.0.1:{port}"), "glm-test");
        // Keep the inter-reopen backoff negligible so the test is fast.
        cfg.retry.base_delay = std::time::Duration::from_millis(1);
        cfg.retry.max_delay = std::time::Duration::from_millis(2);
        let provider = OpenAiCompatProvider::new(cfg).unwrap();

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

    #[tokio::test]
    async fn midstream_eof_after_an_event_surfaces_error_without_retry() {
        use std::io::Write;
        use std::net::TcpListener;

        // Once a delta has reached the consumer, a mid-stream EOF must NOT re-open
        // (that would duplicate output) — it surfaces verbatim. The mock serves a
        // single chunk carrying one content delta, then drops before the chunked
        // terminator. The provider serves ONLY this one connection.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            read_http_request(&mut s);
            let payload = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n";
            s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .unwrap();
            // One complete chunk (delivers the delta), then abrupt close before the
            // `0\r\n\r\n` terminator → mid-stream EOF after an event was emitted.
            s.write_all(format!("{:x}\r\n{payload}\r\n", payload.len()).as_bytes())
                .unwrap();
            s.flush().unwrap();
            drop(s);
        });

        let cfg = OpenAiCompatConfig::new("k", format!("http://127.0.0.1:{port}"), "glm-test");
        let provider = OpenAiCompatProvider::new(cfg).unwrap();

        let stream = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .expect("open should succeed");
        let events: Vec<StreamEvent> = stream.collect().await;

        let text: String = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            text, "x",
            "the one delivered delta must appear exactly once: {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(e, StreamEvent::Error(error)
                if error.code.as_deref() == Some(atomcode_kernel::stream::STREAM_TRANSPORT_INTERRUPTED_CODE)
                    && !error.retryable)),
            "a post-emit EOF must be typed for continuation, never replay: {events:?}"
        );

        let _ = handle.join();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn partial_byte_idle_is_typed_without_reopening_the_request() {
        use std::io::Write;
        use std::net::TcpListener;
        // Opening real sockets needs wall-clock I/O. Pause only after the first
        // delta; the idle deadline itself is then tested with virtual time.
        tokio::time::resume();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            read_http_request(&mut socket);
            let payload = "data: {\"choices\":[{\"delta\":{\"content\":\"saved\"}}]}\n\n";
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
            socket
                .write_all(format!("{:x}\r\n{payload}\r\n", payload.len()).as_bytes())
                .unwrap();
            socket.flush().unwrap();
            let _ = held.recv(); // Keep the connection alive: this is idle, not EOF.
        });
        let mut cfg = OpenAiCompatConfig::new("k", format!("http://127.0.0.1:{port}"), "test");
        cfg.idle_timeout = std::time::Duration::from_secs(1);
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        let mut stream = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .unwrap();
        assert!(
            matches!(stream.next().await, Some(StreamEvent::TextDelta(text)) if text == "saved")
        );
        tokio::time::pause();
        let event = stream.next().await;
        assert!(matches!(event, Some(StreamEvent::Error(error))
            if error.code.as_deref() == Some(atomcode_kernel::stream::STREAM_IDLE_TIMEOUT_CODE)
                && !error.retryable));
        assert!(
            stream.next().await.is_none(),
            "the provider must not replay partial output"
        );
        drop(release);
        handle.join().unwrap();
    }

    // ---- gateway identity headers (session affinity + product UA) ----

    /// Capture the raw request head (everything before the blank line) so a test can
    /// assert on outbound headers, then drain the declared body so the client's
    /// `send()` resolves cleanly.
    fn capture_request_head(s: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            let n = match s.read(&mut tmp) {
                Ok(0) | Err(_) => return String::from_utf8_lossy(&buf).into_owned(),
                Ok(n) => n,
            };
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
                let clen = head
                    .to_lowercase()
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length:")
                            .map(|v| v.trim().to_string())
                    })
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut remaining = clen.saturating_sub(buf.len() - (pos + 4));
                while remaining > 0 {
                    match s.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => remaining = remaining.saturating_sub(n),
                    }
                }
                return head;
            }
        }
    }

    /// Spin up a one-shot mock gateway that captures the first request's head and
    /// answers with a complete SSE body. Returns (port, captured-head handle, join handle).
    fn spawn_capture_gateway() -> (
        u16,
        std::sync::Arc<std::sync::Mutex<String>>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let cap = captured.clone();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            *cap.lock().unwrap() = capture_request_head(&mut s);
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
            s.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}")
                    .as_bytes(),
            )
            .unwrap();
            s.flush().unwrap();
            drop(s);
        });
        (port, captured, handle)
    }

    #[tokio::test]
    async fn forwards_session_id_and_product_ua_headers() {
        let (port, captured, handle) = spawn_capture_gateway();

        let mut cfg = OpenAiCompatConfig::new("k", format!("http://127.0.0.1:{port}"), "glm-test");
        cfg.user_agent = Some("atomcode/9.9.9".to_string());
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        provider.bind_session_id("sess-abc-123");
        let stream = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .expect("open should succeed");
        let _: Vec<StreamEvent> = stream.collect().await;
        let _ = handle.join();

        let head = captured.lock().unwrap().to_lowercase();
        assert!(
            head.contains("x-atomcode-session-id: sess-abc-123"),
            "session-affinity header must be forwarded: {head}"
        );
        assert!(
            head.contains("user-agent: atomcode/9.9.9"),
            "product UA must be sent, not the reqwest default: {head}"
        );
    }

    #[tokio::test]
    async fn omits_session_header_when_unset_but_keeps_ua() {
        let (port, captured, handle) = spawn_capture_gateway();

        // No bind_session_id ⇒ unset ⇒ header omitted; UA falls back to the bare default.
        let cfg = OpenAiCompatConfig::new("k", format!("http://127.0.0.1:{port}"), "glm-test");
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        let stream = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .expect("open should succeed");
        let _: Vec<StreamEvent> = stream.collect().await;
        let _ = handle.join();

        let head = captured.lock().unwrap().to_lowercase();
        assert!(
            !head.contains("x-atomcode-session-id"),
            "no session id ⇒ affinity header must be omitted: {head}"
        );
        assert!(
            head.contains("user-agent: atomcode"),
            "UA fallback must still be present: {head}"
        );
    }

    // ---- OpenRouter app attribution ----

    #[test]
    fn is_openrouter_url_matches_only_openrouter_hosts() {
        // Real OpenRouter endpoints (any path, http or https, explicit port).
        assert!(is_openrouter_url("https://openrouter.ai/api/v1"));
        assert!(is_openrouter_url("https://openrouter.ai"));
        assert!(is_openrouter_url(
            "http://openrouter.ai:443/api/v1/chat/completions"
        ));
        assert!(is_openrouter_url(
            "https://openrouter.ai/api/v1/chat/completions"
        ));
        // Subdomains count as OpenRouter too.
        assert!(is_openrouter_url("https://api.openrouter.ai/v1"));
        // Legit userinfo on the real host still matches (host is after `@`).
        assert!(is_openrouter_url("https://user:pass@openrouter.ai/v1"));
        // Look-alikes / other endpoints must NOT match.
        assert!(!is_openrouter_url("https://api.deepseek.com/v1"));
        assert!(!is_openrouter_url("https://llm-api.atomgit.com/v1"));
        assert!(!is_openrouter_url("https://evilopenrouter.ai/v1"));
        assert!(!is_openrouter_url("https://notopenrouter.ai/v1"));
        assert!(!is_openrouter_url("https://openrouter.ai.evil.com/v1"));
        // Userinfo spoof: real host is evil.com — the `openrouter.ai:x@` is
        // userinfo, NOT the host. Must not leak attribution headers to evil.com.
        assert!(!is_openrouter_url("https://openrouter.ai:x@evil.com/v1"));
        assert!(!is_openrouter_url("https://openrouter.ai@evil.com/v1"));
        assert!(!is_openrouter_url("not a url"));
    }

    #[test]
    fn is_opencode_zen_url_matches_only_opencode_hosts() {
        assert!(is_opencode_zen_url("https://opencode.ai/zen/v1"));
        assert!(is_opencode_zen_url(
            "https://opencode.ai/zen/v1/chat/completions"
        ));
        assert!(is_opencode_zen_url("https://api.opencode.ai/zen/v1")); // subdomain
        assert!(!is_opencode_zen_url("https://openrouter.ai/api/v1"));
        // Suffix trick: opencode.ai must be the domain, not a prefix of the real host.
        assert!(!is_opencode_zen_url("https://opencode.ai.evil.com/v1"));
        // Userinfo trick: the host is after `@`, so this targets evil.com, not opencode.
        assert!(!is_opencode_zen_url("https://opencode.ai:x@evil.com/v1"));
    }

    #[test]
    fn apply_opencode_session_gated_to_opencode_and_never_missing_there() {
        let client = reqwest::Client::new();
        let header_of = |url: &str, sess: &str| {
            apply_opencode_session(url, client.post(url), sess)
                .build()
                .expect("request must build")
                .headers()
                .get("x-opencode-session")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        // opencode.ai + non-empty session → header carries the stable id.
        assert_eq!(
            header_of(
                "https://opencode.ai/zen/v1/chat/completions",
                "sess-abc-123"
            ),
            Some("sess-abc-123".to_string())
        );
        // Non-opencode host → never sent (no product-identity leak to other gateways).
        assert_eq!(
            header_of(
                "https://api.deepseek.com/v1/chat/completions",
                "sess-abc-123"
            ),
            None
        );
        // No session bound (`--ephemeral`) → still sent on opencode, which may refuse
        // a request without it: one id for the process, the same on every call.
        let unbound = header_of("https://opencode.ai/zen/v1/chat/completions", "")
            .expect("an unbound request to opencode still carries the header");
        assert!(unbound.starts_with("atomcode-"), "{unbound}");
        assert_eq!(
            header_of("https://opencode.ai/zen/go/v1/chat/completions", ""),
            Some(unbound),
            "stable across calls of the one run"
        );
        // And nowhere else, bound or not.
        assert_eq!(
            header_of("https://api.deepseek.com/v1/chat/completions", ""),
            None
        );
    }

    #[test]
    fn apply_openrouter_attribution_only_targets_openrouter() {
        let client = reqwest::Client::new();

        // OpenRouter endpoint → the attribution headers present.
        let req = client
            .post("https://openrouter.ai/api/v1/chat/completions")
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        let built =
            apply_openrouter_attribution("https://openrouter.ai/api/v1/chat/completions", req)
                .build()
                .expect("request must build");
        for (name, value) in OPENROUTER_ATTRIBUTION_HEADERS {
            assert_eq!(
                built.headers().get(*name).and_then(|v| v.to_str().ok()),
                Some(*value),
                "{name} must be set on openrouter.ai"
            );
        }
        // Pin OpenRouter's exact documented header names — these are what identify
        // the app and unlock "agentic harness" free models. A rename here (e.g. the
        // old `X-OpenRouter-Title`) silently reintroduces the 403 gate, so assert
        // the wire names directly rather than only looping the constant.
        assert_eq!(
            built.headers().get("X-Title").and_then(|v| v.to_str().ok()),
            Some("AtomCode"),
            "OpenRouter reads `X-Title` (not `X-OpenRouter-Title`) for the app name"
        );
        assert!(
            built.headers().contains_key("HTTP-Referer"),
            "OpenRouter reads `HTTP-Referer` to match the listed app"
        );

        // Non-OpenRouter endpoint → NONE of the attribution headers leak.
        let req = client
            .post("https://api.deepseek.com/v1/chat/completions")
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        let built =
            apply_openrouter_attribution("https://api.deepseek.com/v1/chat/completions", req)
                .build()
                .expect("request must build");
        for (name, _) in OPENROUTER_ATTRIBUTION_HEADERS {
            assert!(
                !built.headers().contains_key(*name),
                "{name} must not be sent to non-OpenRouter endpoints"
            );
        }
    }

    // ---- reasoning_effort 400 self-heal (b2) ----

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn effort_value_and_tool_errors_preserve_the_server_reason_and_other_levels() {
        // Keep virtual time still while wiremock handles real loopback I/O.
        let clock = tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        });
        let server = MockServer::start().await;
        let mut cfg = OpenAiCompatConfig::new("k", server.uri(), "gpt-6.3-astra");
        cfg.supports_reasoning_effort = true;
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        provider.client.skip_auto_proxy();
        for (effort, code, param, message) in [
            (
                Some(ReasoningEffort::Max),
                "unsupported_value",
                "reasoning_effort",
                "Unsupported value: 'reasoning_effort' does not support 'max'. Use 'xhigh'.",
            ),
            (
                None,
                "unsupported_parameter",
                "reasoning_effort",
                "Unsupported parameter: 'reasoning_effort' is not supported with this model.",
            ),
            (
                Some(ReasoningEffort::High),
                "unsupported_parameter",
                "tools",
                "Unsupported parameter: 'tools' is not supported with this reasoning_effort.",
            ),
        ] {
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                    "error": {"type":"invalid_request_error", "code":code, "param":param, "message":message}
                })))
                .up_to_n_times(1)
                .mount(&server).await;
            let options = ChatOptions {
                reasoning_effort: effort,
                ..Default::default()
            };
            let err = provider
                .chat_stream(&[Message::user("hi")], &[], &options)
                .await
                .err()
                .unwrap();
            assert_eq!(err.code.as_deref(), Some(code));
            assert!(err.message.contains(message), "{}", err.message);
            assert!(!provider
                .effort_unsupported
                .load(std::sync::atomic::Ordering::Relaxed));
        }
        let sent = server.received_requests().await.unwrap();
        assert_eq!(sent.len(), 3);
        assert_eq!(
            sent[0].body_json::<Value>().unwrap()["reasoning_effort"],
            "max"
        );
        assert!(sent[1]
            .body_json::<Value>()
            .unwrap()
            .get("reasoning_effort")
            .is_none());
        assert_eq!(
            sent[2].body_json::<Value>().unwrap()["reasoning_effort"],
            "high"
        );
        clock.abort();
    }

    #[test]
    fn astra_chat_tool_rejection_suggests_responses_without_disabling_effort() {
        for (base, official) in [
            ("https://api.openai.com/v1", true),
            ("https://example.org/v1", false),
        ] {
            let cfg = OpenAiCompatConfig::new("k", base, "gpt-6.3-astra");
            let provider = OpenAiCompatProvider::new(cfg).unwrap();
            let mut bytes = Vec::new();
            let body = OpenBody::Chat {
                json: json!({"tools":[{"type":"function"}], "reasoning_effort":"max"}),
                bytes: &mut bytes,
                provider: &provider,
                prefer_no_thinking: false,
            };
            let mut message = "HTTP 400: tools not supported".to_owned();
            body.handle_bad_request(
                Some(&json!({"error":{"param":"tools", "code":"unsupported_parameter"}})),
                &mut message,
            );
            assert!(message.starts_with("HTTP 400: tools not supported"));
            assert_eq!(message.contains("openai-responses"), official);
            assert!(!provider
                .effort_unsupported
                .load(std::sync::atomic::Ordering::Relaxed));
        }
    }

    #[test]
    fn only_a_parameter_rejection_disables_effort() {
        let rejected = |error| rejects_parameter(&error, &["reasoning_effort"]);
        assert!(rejected(
            json!({"message":"reasoning_effort not supported"})
        ));
        assert!(rejected(
            json!({"message":"Unsupported parameter: 'reasoning_effort' is not supported with this model."})
        ));
        assert!(rejected(
            json!({"code":"unsupported_parameter","param":"reasoning_effort"})
        ));
        assert!(!rejected(
            json!({"code":"unsupported_value","param":"reasoning_effort","message":"reasoning_effort not supported"})
        ));
        assert!(!rejected(
            json!({"code":"unsupported_parameter","param":"temperature","message":"reasoning_effort not supported"})
        ));
        assert!(!rejected(
            json!({"message":"field ReasoningEffort invalid, should be one of: low, medium, high, xhigh, none"})
        ));
        // As other gateways say it, some with nothing but the text.
        for message in [
            "Unrecognized request argument supplied: reasoning_effort",
            "Argument not supported on this model: reasoning_effort",
            "Unknown parameter: 'reasoning_effort'.",
            "reasoning_effort: Extra inputs are not permitted",
            "Model grok-3 does not support parameter reasoning_effort.",
            "This model does not support the parameter `reasoning_effort`",
        ] {
            assert!(rejected(json!({ "message": message })), "{message}");
            assert!(rejected(json!(message)), "{message}");
            assert!(
                rejected(json!({"param": "reasoning_effort", "code": null, "message": message})),
                "{message}"
            );
        }
        for message in [
            "Unsupported parameter: 'temperature' is not supported when reasoning_effort is set.",
            "Unknown parameter: reasoning_effort_budget",
            "reasoning_effort: Input should be 'low', 'medium' or 'high'",
            "Unsupported parameter: reasoning_effort 'max', use one of low, medium, high",
            "This model does not support tools with reasoning_effort",
        ] {
            assert!(!rejected(json!({ "message": message })), "{message}");
        }
        assert!(!rejects_parameter(
            &json!({"message": "Unknown parameter: 'reasoning.summary'."}),
            &["reasoning", "reasoning.effort"]
        ));
    }

    /// Read a full HTTP request (headers + Content-Length body) and return it as
    /// a string so a stub can assert what the client sent.
    fn read_req_full(s: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            let n = match s.read(&mut tmp) {
                Ok(0) | Err(_) => break,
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
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            remaining = remaining.saturating_sub(n);
                        }
                    }
                }
                break;
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    #[tokio::test]
    async fn reasoning_effort_400_disables_it_for_session_then_succeeds() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
        let bodies_w = bodies.clone();

        let handle = std::thread::spawn(move || {
            // #1: request carries reasoning_effort → gateway 400s rejecting it.
            let (mut s1, _) = listener.accept().unwrap();
            bodies_w.lock().unwrap().push(read_req_full(&mut s1));
            let err = r#"{"error":{"message":"reasoning_effort not supported","type":"invalid_request_error","param":"reasoning_effort","code":"unsupported_parameter"}}"#;
            s1.write_all(
                format!("HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", err.len(), err)
                    .as_bytes(),
            )
            .unwrap();
            s1.flush().unwrap();
            drop(s1);

            // #2: after self-heal the retry must NOT carry reasoning_effort → 200.
            let (mut s2, _) = listener.accept().unwrap();
            bodies_w.lock().unwrap().push(read_req_full(&mut s2));
            let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
            s2.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}")
                    .as_bytes(),
            )
            .unwrap();
            s2.flush().unwrap();
            drop(s2);
        });

        let mut cfg =
            OpenAiCompatConfig::new("k", format!("http://127.0.0.1:{port}"), "deepseek-v4-flash");
        cfg.supports_reasoning_effort = true;
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        let opts = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::Max),
            ..Default::default()
        };

        // Call 1: 400 → actionable error, effort flagged for the session.
        let err = provider
            .chat_stream(&[Message::user("hi")], &[], &opts)
            .await
            .err()
            .expect("first open should fail on the effort 400");
        assert!(
            err.message.contains("now off for this session"),
            "{}",
            err.message
        );
        assert!(err.message.contains("reasoning_effort not supported"));
        assert_eq!(err.code.as_deref(), Some("unsupported_parameter"));

        // Call 2: SAME Max options → effort stripped up front → 200 succeeds.
        let stream = provider
            .chat_stream(&[Message::user("hi")], &[], &opts)
            .await
            .expect("second open should succeed after self-heal");
        let events: Vec<StreamEvent> = stream.collect().await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::TextDelta(t) if t == "ok")),
            "self-healed turn must deliver the response: {events:?}"
        );

        let _ = handle.join();
        let bodies = bodies.lock().unwrap();
        assert!(
            bodies[0].contains("reasoning_effort"),
            "1st request should carry reasoning_effort: {}",
            bodies[0]
        );
        assert!(
            !bodies[1].contains("reasoning_effort"),
            "2nd request must have effort stripped after the 400: {}",
            bodies[1]
        );
    }

    // ---- TLS root trust (issue #514) ----

    #[test]
    #[serial_test::serial(ssl_cert_file_env)]
    fn build_http_client_builds_with_webpki_base_no_ssl_cert_file() {
        std::env::remove_var("SSL_CERT_FILE");
        // Plain build must succeed on the webpki base roots.
        assert!(build_http_client(std::time::Duration::from_secs(5), false, None, false).is_ok());
    }

    #[test]
    #[serial_test::serial(ssl_cert_file_env)]
    fn build_http_client_recovers_from_malformed_ssl_cert_file_via_backstop() {
        // A malformed SSL_CERT_FILE poisons the first `.build()` (rustls rejects the
        // cert). BEFORE the #514 backstop this killed the whole client and left every
        // provider dead on startup with an opaque "builder error". Now it must fall
        // back to the infallible webpki base and STILL build — resilience over outage.
        let tmp = tempfile::tempdir().unwrap();
        let cert_path = tmp.path().join("roots.pem");
        std::fs::write(
            &cert_path,
            "-----BEGIN CERTIFICATE-----\nZm9v\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        std::env::set_var("SSL_CERT_FILE", &cert_path);
        let built = build_http_client(std::time::Duration::from_secs(5), false, None, false);
        std::env::remove_var("SSL_CERT_FILE");
        assert!(
            built.is_ok(),
            "a malformed SSL_CERT_FILE must fall back to the webpki base, not abort the client"
        );
    }

    /// Only where reqwest is built on rustls. The Windows build uses SChannel
    /// (`native-tls`) so that `*.atomgit.com` is not RST as a rustls fingerprint, and
    /// there `from_der` validates through the OS instead of deferring to `build()` — the
    /// premise this proof rests on. The user-facing backstop is covered on both backends
    /// by `build_http_client_recovers_from_malformed_ssl_cert_file_via_backstop`.
    #[test]
    #[cfg(not(target_os = "windows"))]
    fn reqwest_aborts_whole_build_on_one_bad_root() {
        // ROOT-CAUSE PROOF (issue #514): `reqwest::Certificate::from_der` stores bytes
        // WITHOUT validating under rustls; validation is deferred to
        // `rustls::RootCertStore::add` inside `.build()`, which propagates an error and
        // aborts the ENTIRE client on the first cert it rejects. A single legacy OS root
        // is therefore enough to take every provider down — which is exactly why
        // `add_trusted_roots` must pre-filter each cert.
        let junk = reqwest::Certificate::from_der(&[0x30, 0x03, 0x02, 0x01, 0x00])
            .expect("from_der stores bytes without validating under rustls");
        let built = reqwest::Client::builder()
            .add_root_certificate(junk)
            .build();
        assert!(
            built.is_err(),
            "reqwest aborts the whole build on one bad user root — the failure we defend against"
        );
    }

    #[test]
    fn rustls_probe_rejects_garbage_der_and_accepts_a_real_root() {
        use rustls::pki_types::CertificateDer;
        // The same probe `add_trusted_roots` uses to skip poison certs.
        let probe = |der: Vec<u8>| {
            rustls::RootCertStore::empty()
                .add(CertificateDer::from(der))
                .is_ok()
        };
        assert!(
            !probe(vec![0x30, 0x03, 0x02, 0x01, 0x00]),
            "garbage DER must be rejected by the probe (kept out of reqwest's builder)"
        );
        // A genuine OS root — if the machine has any — must be accepted, so the probe
        // does not throw away the real trust anchors we need.
        let native = rustls_native_certs::load_native_certs();
        if let Some(good) = native.certs.into_iter().next() {
            assert!(
                probe(good.as_ref().to_vec()),
                "a real OS root must survive the probe"
            );
        }
    }

    #[test]
    #[serial_test::serial(ssl_cert_file_env)]
    fn build_http_client_skip_tls_verify_still_builds() {
        std::env::remove_var("SSL_CERT_FILE");
        // Root loading happens before the danger_accept path.
        assert!(build_http_client(std::time::Duration::from_secs(5), true, None, false).is_ok());
    }
}
