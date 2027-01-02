//! Real `LlmProvider` adapters (L1).
//!
//! The kernel's [`LlmProvider`](atomcode_kernel::provider::LlmProvider) trait is the
//! seam; these types implement it against real backends. Three adapters live here:
//!   - [`OpenAiCompatProvider`] — the **OpenAI-compatible** chat/completions surface
//!     (GLM / DeepSeek / any OpenAI-shaped endpoint);
//!   - [`AnthropicProvider`] — the **Anthropic Messages API** (`/v1/messages`, Claude),
//!     including the signed extended-thinking round-trip;
//!   - [`OllamaProvider`] — the **Ollama native** `/api/chat` (local models, NDJSON).
//!
//! Division of labour (mechanism vs policy):
//!   - the kernel owns the *mechanism* — neutral `Message`/`StreamEvent`/`ChatOptions`
//!     and lossless `reasoning` storage;
//!   - this adapter owns the *policy* — how each neutral knob maps onto the wire, how
//!     SSE deltas assemble into whole `ToolCall`s, and whether prior-turn reasoning is
//!     echoed back ([`ReasoningPolicy`]).

mod anthropic;
mod atomgit_sign;
mod auto_proxy;
/// Thin benchmark-only entry points for `benches/core.rs`. Compiled only with
/// the `bench` feature, which is not part of any default or test build.
#[cfg(feature = "bench")]
pub mod bench;
mod content_marker;
pub mod discovery;
mod input_profile;
mod latency;
mod ollama;
mod openai_compat;
pub mod probe;
mod reasoning;
mod request_size;
mod responses;
mod retry;
mod sign;

pub use anthropic::{AnthropicConfig, AnthropicProvider};
/// Whether a model accepts pictures, by its name. One rule for the config, the
/// request encoders here and `read_file`; see `atomcode-config/src/vision_names.rs`.
pub use atomcode_config::util::model_name_suggests_vision as model_suggests_vision;
pub use atomgit_sign::{atomgit_request_signer, is_atomgit_gateway, signer_available};
pub use content_marker::contains_native_chat_template_token;
pub use ollama::{OllamaConfig, OllamaProvider};
pub use openai_compat::{reason_effort_applicable, OpenAiCompatConfig, OpenAiCompatProvider};
pub use reasoning::{ReasoningPolicy, REASONING_PLACEHOLDER};
pub use responses::ResponsesProvider;
pub use retry::RetryPolicy;
pub use sign::{RequestSigner, RequestSigningError, SignedAuth};

use serde_json::{json, Value};

/// Fallback User-Agent when a provider config carries no explicit `user_agent`.
/// Bare (no version) on purpose: this crate is versioned independently of the
/// product (`0.0.0`), so a local `CARGO_PKG_VERSION` would be MISLEADING. The
/// host adapter injects the real `atomcode/<version>` via `*Config::user_agent`;
/// this fallback only applies to direct/test construction.
pub(crate) const DEFAULT_USER_AGENT: &str = "atomcode";

/// Largest argument body all streamed tool calls of one response may accumulate
/// together.
///
/// The delta count and slot count are already bounded, but a provider can send few
/// chunks with huge payloads. The cap covers the whole response, not each call:
/// parallel calls share one output-token budget, so a per-call cap times the slot
/// count (256 to 4096) would still admit gigabytes. The limit is deliberately
/// generous: a full response of real patches and file writes is far smaller, and a
/// legitimate larger one should fail visibly rather than be truncated and executed.
pub(crate) const MAX_RESPONSE_TOOL_ARG_BYTES: usize = 16 * 1024 * 1024;

/// What the user sees when a response exceeds [`MAX_RESPONSE_TOOL_ARG_BYTES`].
pub(crate) fn tool_args_too_large_message() -> String {
    atomcode_config::i18n::t(atomcode_config::i18n::Msg::ProviderToolArgsTooLarge).into_owned()
}

mod wire_dump;

/// Keep aggregate diagnostics independent of the opt-in, best-effort request dump.
pub(crate) fn record_request_diagnostics(dir: Option<&std::path::Path>, model: &str, body: &Value) {
    input_profile::log(model, body);
    if let Some(dir) = dir.filter(|_| std::env::var("ATOMCODE_WIRE_DUMP").as_deref() == Ok("1")) {
        let _ = wire_dump::write_dump(dir, model, body);
    }
}

/// Push a `system` wire message, COALESCING it into the previous wire entry when that is
/// also a `system` message (joined with a blank line).
///
/// The kernel's neutral history can carry SEVERAL `Role::System` messages (persona +
/// `memory.md` + any future capability), but many OpenAI-compatible models / chat
/// templates accept only a SINGLE system message — extra ones are rejected outright or
/// silently honor just the first (dropping memory). Both `role:"system"`-on-the-wire
/// adapters use this helper so a model never sees more than one: OpenAI-compatible first
/// lifts every System message into a leading block, while Ollama coalesces the leading
/// contiguous run. (The Anthropic adapter instead lifts+joins all System messages into the
/// top-level `system` field — same guarantee, different wire shape.)
///
/// This helper itself coalesces CONSECUTIVE system entries only; callers that accept legacy
/// late System messages must lift them before calling it. It is pure and deterministic, so
/// the outgoing prefix stays byte-stable across rounds (cache-safe).
pub(crate) fn push_system_coalesced(out: &mut Vec<Value>, text: &str) {
    if let Some(last) = out.last_mut() {
        if last.get("role").and_then(Value::as_str) == Some("system") {
            let prev = last.get("content").and_then(Value::as_str).unwrap_or("");
            let joined = if prev.is_empty() || text.is_empty() {
                format!("{prev}{text}")
            } else {
                format!("{prev}\n\n{text}")
            };
            last["content"] = json!(joined);
            return;
        }
    }
    out.push(json!({ "role": "system", "content": text }));
}

/// Map an HTTP error status to a plain-language headline so the TUI shows the
/// *cause*, not a bare `HTTP 401:` (which, when the server returns an empty
/// body, carried no hint at all). Shared by every provider protocol
/// (openai-compat, Anthropic/Claude, ollama, …) so the wording stays consistent
/// regardless of which wire format hit the error.
///
/// 402 gets a headline and its raw `detail` is deliberately DROPPED — the headline
/// already says it and this short form folds cleanly into the interrupted-turn
/// summary (`✗ 已中断：账户余额不足（HTTP 402）`). 401 gets a headline too but KEEPS
/// its detail: that detail is the only thing separating a genuinely bad key
/// (`invalid_api_key`) from a rejected request signature
/// (`invalid_client_signature`). Those two arrive under the same status and need
/// opposite fixes — re-authenticate, versus a client/gateway signing-path mismatch
/// that no amount of re-login will clear. Dropping it also starves downstream
/// classifiers: the headline is byte-identical for every 401, so anything reading
/// the message can only lump them into a single bucket.
/// One explicit CodingPlan entitlement rejection also gets an actionable `/login`
/// hint. Other 403 responses stay raw because AtomGit reuses that status for
/// session-concurrency conflicts and their structured reason must survive. 429
/// must keep the literal `HTTP 429: ` prefix the kernel rate-limit path
/// (`rate_limit_server_message`) strips. Everything else keeps
/// `HTTP {code}: {detail}` (the detail is the only signal there).
pub(crate) fn friendly_http_error(code: u16, detail: &str) -> String {
    if let Some(blocked) = content_blocked(detail) {
        return blocked;
    }
    if code == 403
        && detail
            .to_ascii_lowercase()
            .contains("user has no codingplan")
    {
        return atomcode_config::i18n::t(atomcode_config::i18n::Msg::ProviderCodingPlanMissing)
            .into_owned();
    }
    let headline = match code {
        401 => atomcode_config::i18n::Msg::ProviderApiKeyRejected,
        402 => atomcode_config::i18n::Msg::ProviderBalanceEmpty,
        _ => return format!("HTTP {code}: {detail}"),
    };
    // An empty body is exactly the case this headline was invented for, so append
    // nothing rather than leave a dangling separator.
    atomcode_config::i18n::t(atomcode_config::i18n::Msg::ProviderHttpHeadline {
        headline: &atomcode_config::i18n::t(headline),
        code,
        detail: if code == 401 { detail.trim() } else { "" },
    })
    .into_owned()
}

/// The provider's content moderation refused this, said in words a person can
/// act on — or `None` when `detail` is not such a refusal.
///
/// A moderation refusal reads like any other provider error
/// (`[data_inspection_failed/data_inspection_failed] Output data may contain
/// inappropriate content.`), in English, with nothing saying it is the
/// provider's own judgement, that a resend often passes, or what else to try.
/// Matched on the provider's words rather than one field, because the same
/// refusal arrives as an HTTP 400 body, an in-band stream error or a 200 JSON
/// error depending on the provider and on which side was flagged. The provider's
/// text is kept at the end, code included, for whoever has to look into it.
pub(crate) fn content_blocked(detail: &str) -> Option<String> {
    const MARKS: &[&str] = &[
        // Alibaba Cloud DashScope / Bailian.
        "data_inspection_failed",
        // OpenAI, Azure OpenAI and the gateways that relay them.
        "content_filter",
        "content_policy_violation",
        "inappropriate content",
        // Zhipu GLM (code 1301).
        "不安全或敏感内容",
    ];
    let lower = detail.to_ascii_lowercase();
    if !MARKS.iter().any(|mark| lower.contains(mark)) {
        return None;
    }
    let output = if lower.contains("output data") || lower.contains("生成内容") {
        Some(true)
    } else if lower.contains("input data") || lower.contains("输入内容") {
        Some(false)
    } else {
        None
    };
    Some(blocked_text(output, detail))
}

/// What a person is told when the provider's own check refused a request or a reply.
/// `output` says which side was flagged, when the provider said.
pub(crate) fn blocked_text(output: Option<bool>, detail: &str) -> String {
    atomcode_config::i18n::t(atomcode_config::i18n::Msg::ProviderContentBlocked {
        output,
        detail: detail.trim(),
    })
    .into_owned()
}

#[cfg(test)]
mod content_blocked_tests {
    use super::{content_blocked, friendly_http_error};

    /// The reported refusal: a DashScope output flag, said as what happened and
    /// what to do, with the provider's own words kept at the end. Checked in a
    /// way that holds in either language (the locale is process-global, and
    /// tests run side by side); the wording itself is `atomcode-i18n`'s.
    #[test]
    fn a_moderation_refusal_says_what_happened_and_what_to_do() {
        let raw = "[data_inspection_failed/data_inspection_failed] Output data may contain inappropriate content.";
        let said = content_blocked(raw).expect("recognised");
        assert!(said.ends_with(raw), "the provider's words are kept: {said}");
        assert!(said.contains("/model"), "it says what else to try: {said}");
        assert!(
            said.len() > raw.len() + 40,
            "it says more than the raw error: {said}"
        );

        // Which side was flagged is said: the reply, the request, or neither.
        let input = content_blocked("Input data may contain inappropriate content.").unwrap();
        let unsaid = content_blocked("[content_filter] filtered").unwrap();
        let strip = |s: &str, tail: &str| s.strip_suffix(tail).unwrap().to_string();
        let heads = [
            strip(&said, raw),
            strip(&input, "Input data may contain inappropriate content."),
            strip(&unsaid, "[content_filter] filtered"),
        ];
        assert!(heads[0] != heads[1] && heads[1] != heads[2] && heads[0] != heads[2]);

        // The same refusal sent as an HTTP error body goes the same way.
        assert_eq!(friendly_http_error(400, raw), said);
        // Other providers' spellings.
        assert!(content_blocked("[content_policy_violation] blocked").is_some());
        assert!(
            content_blocked("[1301] 系统检测到输入或生成内容可能包含不安全或敏感内容").is_some()
        );
    }

    /// Everything else is left exactly as it was.
    #[test]
    fn other_errors_are_not_read_as_moderation() {
        assert_eq!(content_blocked("[rate_limit_error] slow down"), None);
        assert_eq!(content_blocked("Incorrect API key provided"), None);
        assert_eq!(friendly_http_error(500, "boom"), "HTTP 500: boom");
    }
}

#[cfg(test)]
mod coalesce_tests {
    use super::push_system_coalesced;
    use serde_json::json;

    #[test]
    fn merges_runs_and_preserves_non_system_boundaries() {
        let mut out = Vec::new();
        push_system_coalesced(&mut out, "persona");
        push_system_coalesced(&mut out, "memory");
        assert_eq!(
            out,
            vec![json!({"role":"system","content":"persona\n\nmemory"})]
        );
        // A non-system entry breaks the run: a later system would start a fresh block.
        out.push(json!({"role":"user","content":"hi"}));
        push_system_coalesced(&mut out, "late");
        assert_eq!(
            out.len(),
            3,
            "system after a user is NOT merged into the leading block"
        );
        assert_eq!(out[2], json!({"role":"system","content":"late"}));
    }

    #[test]
    fn empty_text_does_not_inject_blank_separator() {
        let mut out = Vec::new();
        push_system_coalesced(&mut out, "");
        push_system_coalesced(&mut out, "real");
        assert_eq!(out, vec![json!({"role":"system","content":"real"})]);
    }
}

mod watchdog;
pub use watchdog::{default_first_token_timeout, default_stream_timeout, StreamWatchdog};

/// Apply last, replacing built-in headers. Mark every value sensitive so HTTP
/// diagnostics cannot print credentials, even for an unfamiliar header name.
pub(crate) fn apply_account_headers(
    mut request: reqwest::RequestBuilder,
    headers: &atomcode_config::provider_headers::ProviderHeaders,
) -> Result<reqwest::RequestBuilder, atomcode_kernel::stream::ProviderError> {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, value) in headers.iter() {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes());
        let value = reqwest::header::HeaderValue::from_str(value);
        let (Ok(name), Ok(mut value)) = (name, value) else {
            return Err(atomcode_kernel::stream::ProviderError {
                message: "Invalid custom HTTP header".into(),
                retryable: false,
                ..Default::default()
            });
        };
        value.set_sensitive(true);
        map.insert(name, value);
    }
    request = request.headers(map);
    Ok(request)
}

fn redact_header_error(
    event: atomcode_kernel::stream::StreamEvent,
    headers: &atomcode_config::provider_headers::ProviderHeaders,
) -> atomcode_kernel::stream::StreamEvent {
    use atomcode_kernel::stream::StreamEvent;
    match event {
        StreamEvent::Error(mut error) => {
            error.message = headers.redact(&error.message);
            error.code = error.code.map(|c| headers.redact(&c));
            StreamEvent::Error(error)
        }
        other => other,
    }
}
