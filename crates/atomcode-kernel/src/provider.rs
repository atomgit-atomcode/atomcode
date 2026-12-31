mod recovery_budget;
pub use recovery_budget::{
    RecoveryExhausted, RecoveryLimit, RecoverySnapshot, RequestRecoveryBudget,
    REQUEST_RECOVERY_EXHAUSTED_CODE,
};

use crate::message::Message;
use crate::stream::{ProviderError, StreamEvent};
use crate::tool::ToolDef;
use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};

/// NEUTRAL per-call request knobs handed to the provider on each `chat_stream`.
///
/// SLOT, not POLICY. This is the kernel-owned *mechanism* by which the turn loop
/// can carry per-call request options (a reasoning/thinking effort, a
/// `tool_choice`, a `max_tokens`, a `temperature`) down to the provider. The
/// *values* are set by a specialization (via `AgentBuilder::chat_options`); the
/// *meaning on the wire* is the L1 provider ADAPTER's job — it MAPS each neutral
/// knob onto whatever its backend speaks (e.g. `reasoning_effort` → OpenAI's
/// `reasoning_effort` string vs Anthropic's thinking `budget_tokens`), and a given
/// adapter MAY IGNORE any option it does not support. The kernel never interprets
/// these model knobs — it only forwards them. Retry ownership and the neutral
/// recovery allowance are runtime sidebands, excluded from serialization.
///
/// `ChatOptions::default()` is a NEUTRAL request: every tunable is `None` and
/// `tool_choice` is `ToolChoice::Auto` — i.e. "no opinion", the model decides. An
/// adapter receiving the default uses provider-owned retry behavior, which also
/// preserves direct consumers that do not have a kernel turn lifecycle.
///
/// PREFIX-CACHE: these are a SIDEBAND request parameter, NOT part of the messages
/// or tool block. They do NOT enter the conversation history bytes, so they never
/// perturb the append-only wire prefix the provider's prefix cache keys on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatOptions {
    /// Desired reasoning/thinking effort. `None` = no opinion (adapter default).
    /// The adapter maps the neutral level onto its wire format (OpenAI's
    /// `reasoning_effort` string, Anthropic's thinking `budget_tokens`, …) or
    /// ignores it if unsupported.
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Prefer disabled thinking for this call. Where no switch exists,
    /// reasoning_effort is the fallback; never fill in a model default.
    #[serde(skip)]
    pub prefer_no_thinking: bool,
    /// Cap on output tokens for this call. `None` = no opinion (adapter default).
    pub max_tokens: Option<u32>,
    /// Sampling temperature for this call. `None` = no opinion (adapter default).
    pub temperature: Option<f32>,
    /// Local stream policy; adapters must not send this to the model API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_loop_guard: Option<crate::reasoning_loop::ReasoningLoopConfig>,
    /// Whether/how the model must use tools this call. `Auto` (default) = no
    /// opinion — the model decides.
    pub tool_choice: ToolChoice,
    /// Which layer owns HTTP 429 retries for this call. Direct provider
    /// consumers keep the provider default; the kernel turn loop overrides this
    /// so waits remain cancellable and visible.
    #[serde(skip)]
    pub rate_limit_retry_owner: RateLimitRetryOwner,
    /// Shared caller-owned recovery allowance. Its presence delegates adapter
    /// transient retries to the caller; never serialized or sent on the wire.
    /// The caller reserves an attempt before each `chat_stream` invocation;
    /// adapters charge any additional authentication replay themselves.
    #[serde(skip)]
    pub request_recovery: Option<RequestRecoveryBudget>,
}

/// Per-call ownership of HTTP 429 retry policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RateLimitRetryOwner {
    /// The provider adapter may retry a 429 within its bounded OPEN retry loop.
    #[default]
    Provider,
    /// Surface the first 429 so the kernel can apply lifecycle-aware policy.
    Kernel,
}

/// NEUTRAL reasoning/thinking effort level. The provider adapter maps it onto the
/// backend's wire format (e.g. OpenAI's `reasoning_effort` string, or an
/// Anthropic thinking `budget_tokens`); an adapter MAY ignore it if unsupported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    /// Extra-high effort — some endpoints (e.g. AtomGit Qwen) accept
    /// `reasoning_effort: "xhigh"` between the standard `high` and the ceiling `max`.
    XHigh,
    /// Maximum effort — DeepSeek V4 accepts `reasoning_effort: "max"` beyond the
    /// OpenAI low/medium/high ladder.
    Max,
}

impl ReasoningEffort {
    pub const fn as_str(self) -> &'static str {
        match self {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::XHigh => "xhigh",
            ReasoningEffort::Max => "max",
        }
    }

    /// Parse a config string (`"low"|"medium"|"high"|"xhigh"|"max"`, case-insensitive) into an
    /// effort level. `None`/empty/`"off"` ⇒ `None` (no opinion); an UNKNOWN value also ⇒
    /// `None` (effort is a non-critical optimization — unlike `reasoning_history`, a typo
    /// degrades to the adapter default rather than failing the turn). Lets a driver plumb
    /// a per-provider `reasoning_effort` config knob into [`ChatOptions::reasoning_effort`].
    pub fn from_config(s: Option<&str>) -> Option<ReasoningEffort> {
        match s.unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "low" => Some(ReasoningEffort::Low),
            "medium" => Some(ReasoningEffort::Medium),
            "high" => Some(ReasoningEffort::High),
            "xhigh" => Some(ReasoningEffort::XHigh),
            "max" => Some(ReasoningEffort::Max),
            _ => None,
        }
    }
}

/// NEUTRAL tool-use directive for one call. The provider adapter maps it onto the
/// backend's tool-choice field (e.g. OpenAI's `tool_choice: "auto"|"required"|
/// "none"`, Anthropic's `tool_choice` object); an adapter MAY ignore it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolChoice {
    /// No opinion — the model decides whether to call a tool. The neutral default.
    #[default]
    Auto,
    /// The model MUST call at least one tool this call.
    Required,
    /// The model MUST call the named tool this call.
    Specific(String),
    /// The model must NOT call a tool this call.
    None,
}

/// LLM backend abstraction. The turn loop never names Claude/OpenAI/Ollama — it
/// only calls `chat_stream` once per turn and consumes the event stream.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn model_name(&self) -> &str;
    /// Effective context window in tokens. 0 = unknown.
    fn context_window(&self) -> u32 {
        0
    }
    /// The window compaction pressure is measured against, in tokens. It is the
    /// physical [`context_window`](Self::context_window) unless this model was
    /// given a smaller budget, and never exceeds it. 0 = unknown.
    ///
    /// Asked of the provider on every request, so a model switch and a child on
    /// a model of its own are each measured against the model they really use.
    ///
    /// A wrapper that delegates MUST forward this, exactly as it forwards
    /// [`context_window`](Self::context_window): one that forgets silently
    /// drops the budget of every model behind it.
    fn compaction_window(&self) -> u32 {
        self.context_window()
    }
    /// The output cap this adapter puts on the wire when a request's
    /// [`ChatOptions::max_tokens`] names none. `None` when it sends no cap, or
    /// cannot say. Sizing a request reserves this much for the reply: a backend
    /// that counts input plus requested output against the window refuses a
    /// request sized around any smaller guess.
    ///
    /// A wrapper that delegates MUST forward this, exactly as it forwards
    /// [`context_window`](Self::context_window).
    fn default_max_output_tokens(&self) -> Option<u32> {
        None
    }
    /// Whether this backend can carry image content in a user message.
    ///
    /// FALSE by default, and deliberately so. An adapter that needs images
    /// degrades them to text when this is false, which is right for a resumed
    /// conversation but silent for a picture someone just pasted; so a *front
    /// end* asks this question before it attaches one, and a backend that
    /// cannot answer must say false rather than let the bytes vanish between
    /// the marker on screen and the request on the wire.
    ///
    /// A wrapper that delegates MUST forward this, exactly as it forwards
    /// [`context_window`](Self::context_window): a decorator that forgets is a
    /// decorator that disables vision for every model behind it.
    fn supports_vision(&self) -> bool {
        false
    }
    /// The reasoning-effort LEVELS this backend exposes, canonical order (a
    /// subset of `low`/`medium`/`high`/`xhigh`/`max`). EMPTY by default and when
    /// the model has no reasoning-effort control — a front end then offers only
    /// "leave it to the endpoint". A non-empty list is exactly what a person may
    /// pick from, so a menu can offer what the model supports instead of a fixed
    /// set (and the strength a person carries across models stays a separate
    /// value — see the `reasoning-effort` row).
    ///
    /// A wrapper that delegates MUST forward this, exactly as it forwards
    /// [`supports_vision`](Self::supports_vision): a decorator that forgets
    /// collapses every model behind it to "no levels".
    fn effort_levels(&self) -> Vec<String> {
        Vec::new()
    }
    /// Whether a prior assistant message's flat `reasoning` text goes back on the
    /// wire when the history is replayed. A size estimate of the outgoing request
    /// reads this: counting thinking the adapter drops overstates a thinking-heavy
    /// conversation severalfold and compacts a context that still fits.
    ///
    /// TRUE by default — the conservative answer for an adapter that cannot say,
    /// since overstating only compacts early while understating overflows.
    ///
    /// A wrapper that delegates MUST forward this, exactly as it forwards
    /// [`context_window`](Self::context_window).
    fn replays_reasoning(&self) -> bool {
        true
    }
    /// Bind this provider to its owning Agent's session id, ONCE. The kernel calls
    /// this at spawn — the single point where the session id (allocated by the coding
    /// layer's `prepare`, threaded in via `AgentBuilder::session_id`) meets the
    /// provider — so no driver re-threads it. An adapter forwards it as the
    /// `x-atomcode-session-id` header, letting a forwarding gateway (LiteLLM) pin the
    /// whole conversation to one upstream for prefix-cache affinity.
    ///
    /// This is a one-shot binding, NOT a mutable setter: the session id is constant
    /// for an Agent's life (a `/session` switch rebuilds the Agent + provider, not the
    /// id in place), so adapters back it with a `OnceLock`. Default no-op: adapters
    /// that don't forward an affinity id, and test doubles, ignore it. Never called ⇒
    /// no affinity (header omitted) — the neutral default for session-less sub-agents.
    fn bind_session_id(&self, _session_id: &str) {}
    /// Capture a live adapter and its configured effort for one request.
    /// Ordinary adapters already are their own request snapshot.
    fn request_snapshot(
        &self,
    ) -> Option<(std::sync::Arc<dyn LlmProvider>, Option<ReasoningEffort>)> {
        None
    }

    /// Open the stream for one turn. `Err` = a failed OPEN (auth/connect/etc.);
    /// the stream itself may then still fail mid-flight via `StreamEvent::Error`.
    ///
    /// `options` carries the NEUTRAL per-call request knobs (reasoning effort,
    /// tool_choice, max_tokens, temperature). The kernel forwards them verbatim;
    /// it is the adapter's job to MAP each onto its wire format, and an adapter MAY
    /// IGNORE any option it does not support. `ChatOptions::default()` is a neutral
    /// request (all `None` + `ToolChoice::Auto`), so most test doubles just ignore
    /// `_options`.
    async fn chat_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDef],
        options: &ChatOptions,
    ) -> Result<BoxStream<'static, StreamEvent>, ProviderError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_effort_from_config_maps_levels() {
        assert_eq!(
            ReasoningEffort::from_config(Some("low")),
            Some(ReasoningEffort::Low)
        );
        assert_eq!(
            ReasoningEffort::from_config(Some("medium")),
            Some(ReasoningEffort::Medium)
        );
        assert_eq!(
            ReasoningEffort::from_config(Some("high")),
            Some(ReasoningEffort::High)
        );
        assert_eq!(
            ReasoningEffort::from_config(Some("xhigh")),
            Some(ReasoningEffort::XHigh)
        );
        assert_eq!(ReasoningEffort::XHigh.as_str(), "xhigh");
        assert_eq!(
            ReasoningEffort::from_config(Some("MAX")),
            Some(ReasoningEffort::Max),
            "case-insensitive"
        );
        // off / empty / unset / unknown → no opinion (None), never a panic.
        assert_eq!(ReasoningEffort::from_config(Some("off")), None);
        assert_eq!(ReasoningEffort::from_config(Some("")), None);
        assert_eq!(ReasoningEffort::from_config(None), None);
        assert_eq!(ReasoningEffort::from_config(Some("bogus")), None);
    }

    #[test]
    fn chat_options_default_is_neutral() {
        let o = ChatOptions::default();
        assert_eq!(
            o.reasoning_effort, None,
            "default reasoning_effort must be None"
        );
        assert_eq!(o.max_tokens, None, "default max_tokens must be None");
        assert_eq!(o.temperature, None, "default temperature must be None");
        assert_eq!(
            o.tool_choice,
            ToolChoice::Auto,
            "default tool_choice must be Auto"
        );

        // serde round-trips losslessly.
        let json = serde_json::to_string(&o).unwrap();
        let back: ChatOptions = serde_json::from_str(&json).unwrap();
        assert_eq!(o, back, "default ChatOptions must serde round-trip");

        // A fully-populated value round-trips too.
        let full = ChatOptions {
            reasoning_effort: Some(ReasoningEffort::High),
            max_tokens: Some(1000),
            temperature: Some(0.2),
            tool_choice: ToolChoice::Required,
            rate_limit_retry_owner: RateLimitRetryOwner::Provider,
            request_recovery: None,
            prefer_no_thinking: false,
            reasoning_loop_guard: None,
        };
        let back: ChatOptions =
            serde_json::from_str(&serde_json::to_string(&full).unwrap()).unwrap();
        assert_eq!(full, back, "populated ChatOptions must serde round-trip");

        let mut runtime = full;
        runtime.prefer_no_thinking = true;
        runtime.rate_limit_retry_owner = RateLimitRetryOwner::Kernel;
        runtime.request_recovery = Some(RequestRecoveryBudget::new(
            6,
            std::time::Duration::from_secs(300),
        ));
        let json = serde_json::to_string(&runtime).unwrap();
        assert!(!json.contains("rate_limit_retry_owner"));
        assert!(!json.contains("request_recovery"));
        assert!(!json.contains("prefer_no_thinking"));
        let back: ChatOptions = serde_json::from_str(&json).unwrap();
        assert!(back.request_recovery.is_none());
        assert_eq!(
            back.rate_limit_retry_owner,
            RateLimitRetryOwner::Provider,
            "runtime retry ownership must not leak into persisted/wire options"
        );
    }

    #[test]
    fn reasoning_effort_and_tool_choice_serialize_to_stable_tags() {
        assert_eq!(
            serde_json::to_string(&ReasoningEffort::Low).unwrap(),
            "\"Low\""
        );
        assert_eq!(
            serde_json::to_string(&ReasoningEffort::Medium).unwrap(),
            "\"Medium\""
        );
        assert_eq!(
            serde_json::to_string(&ReasoningEffort::High).unwrap(),
            "\"High\""
        );
        assert_eq!(
            serde_json::to_string(&ToolChoice::Auto).unwrap(),
            "\"Auto\""
        );
        assert_eq!(
            serde_json::to_string(&ToolChoice::Required).unwrap(),
            "\"Required\""
        );
        assert_eq!(
            serde_json::to_string(&ToolChoice::None).unwrap(),
            "\"None\""
        );
        assert_eq!(
            serde_json::to_string(&ToolChoice::Specific("todowrite".into())).unwrap(),
            r#"{"Specific":"todowrite"}"#
        );
    }
}
