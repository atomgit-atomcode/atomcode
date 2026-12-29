//! Telemetry re-entry for the neutral kernel.
//!
//! The kernel emits NO telemetry by design. It exposes two seams the project's
//! observability rides on, and this module supplies an adapter for each:
//!   - [`TelemetryHook`] — TURN-level ([`LifecycleHooks`], the docs' "telemetry
//!     HOME"): one `LlmChat` per LLM round.
//!   - [`ToolTelemetryMiddleware`] — TOOL-level ([`ToolMiddleware`]): one `ToolCall`
//!     per executed tool.
//!
//! Both are registered by [`assemble`](crate::assemble)/[`prepare`](crate::prepare)
//! ONLY when `CodingAgentConfig::telemetry` is set, so a telemetry-free embedder
//! keeps a zero-telemetry kernel.
//!
//! LlmChat fidelity: token totals (input/output/cached), duration, context window,
//! tool-call count and messages-count are EXACT (from `MessageMeta` + the round's
//! request). `tool_def_tokens` is estimated (bytes/4, as the legacy path does). The
//! per-zone breakdown (`system_tokens` / `message_tokens` / `tool_result_tokens`) is
//! not computed by the kernel and is reported as 0 rather than guessed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use async_trait::async_trait;
use atomcode_kernel::event::StopReason;
use atomcode_kernel::hook::{LifecycleHooks, TurnCtx};
use atomcode_kernel::message::{Conversation, Message};
use atomcode_kernel::middleware::{AfterOutcome, BeforeOutcome, ToolMiddleware};
use atomcode_kernel::provider::{ChatOptions, LlmProvider};
use atomcode_kernel::request::RequestCtx;
use atomcode_kernel::stream::{ProviderError, StreamEvent, TokenUsage};
use atomcode_kernel::tool::{Tool, ToolCall, ToolDef, ToolResult};
use atomcode_telemetry::{CurrentContext, Event, LlmErrorKind, Telemetry, ToolErrorKind};
use futures::stream::{BoxStream, StreamExt};

/// Estimate the tokens a single outgoing message contributes — the byte/4
/// heuristic the legacy `Message::estimate_tokens` uses, adapted to the kernel's
/// FLAT message shape (text + tool_calls + reasoning + images). Approximate by
/// design: the EXACT prompt total comes from the provider's usage report; this only
/// apportions it across zones for the LlmChat breakdown.
fn estimate_message_tokens(m: &Message) -> u32 {
    use atomcode_kernel::message::Role;
    // Images dominate when present (vision ≈ 1600 tok each), mirroring legacy.
    if !m.images.is_empty() {
        return ((m.text.len() / 4).max(1) + m.images.len() * 1600 + 4) as u32;
    }
    let byte_count = if m.role == Role::Tool {
        m.text.len() + 10 // tool result + small wrapper overhead
    } else if !m.tool_calls.is_empty() {
        let calls: usize = m
            .tool_calls
            .iter()
            .map(|tc| tc.name.len() + tc.arguments.len() + 20)
            .sum();
        m.text.len() + calls + m.reasoning.as_ref().map_or(0, |r| r.len())
    } else {
        m.text.len()
    };
    ((byte_count / 4).max(1) + 4) as u32
}

/// Scale per-zone estimates so they sum to EXACTLY `target` (the rounding residual
/// lands on the largest zone). Returns the raw estimates when there's nothing to
/// scale to (`target == 0` or all-zero estimates).
fn scale_to(target: u32, est: [u32; 4]) -> (u32, u32, u32, u32) {
    let sum: u32 = est.iter().sum();
    if target == 0 || sum == 0 {
        return (est[0], est[1], est[2], est[3]);
    }
    let scale = target as f64 / sum as f64;
    let mut out = [0u32; 4];
    for i in 0..4 {
        out[i] = (est[i] as f64 * scale).round() as u32;
    }
    let residual = target as i64 - out.iter().map(|&x| x as i64).sum::<i64>();
    if residual != 0 {
        let max_i = (0..4).max_by_key(|&i| out[i]).unwrap_or(0);
        out[max_i] = (out[max_i] as i64 + residual).max(0) as u32;
    }
    (out[0], out[1], out[2], out[3])
}

/// Split the EXACT prompt `total` into (system, message, tool_result, tool_def).
/// `anchored` is the message zone's REAL-measured portion (assistant tokens from
/// usage reports) — it is preserved untouched; only the UNMEASURED remainder
/// (`total - anchored`) is distributed across the byte/4 `est` zones. The four always
/// sum to `total`. (`est` = [system, message(non-anchored), tool_result, tool_def].)
fn apportion(total: u32, anchored: u32, est: [u32; 4]) -> (u32, u32, u32, u32) {
    if total == 0 {
        // Failed round (no usage): raw estimates, the anchor folded into the message zone.
        return (est[0], est[1].saturating_add(anchored), est[2], est[3]);
    }
    if anchored >= total || est.iter().sum::<u32>() == 0 {
        // The real anchor alone meets the budget (or nothing to estimate): the whole
        // total is the message zone. Keeps the sum exact. (Effectively unreachable —
        // assistant history can't exceed a prompt that contains it plus system/tools.)
        return (0, total, 0, 0);
    }
    let (s, msg, tr, td) = scale_to(total - anchored, est);
    (s, msg + anchored, tr, td)
}

/// Map a provider/stream error message onto a telemetry `LlmErrorKind`. Mirrors the
/// legacy `classify_llm_error` (which lives in core, off-limits here).
fn classify_llm_error(reason: &str) -> LlmErrorKind {
    let r = reason.to_lowercase();
    if r.contains("401") || r.contains("403") || r.contains("unauthorized") || r.contains("auth") {
        LlmErrorKind::AuthError
    } else if r.contains("429") || r.contains("rate") || r.contains("throttl") {
        LlmErrorKind::RateLimited
    } else if r.contains("500") || r.contains("502") || r.contains("503") {
        LlmErrorKind::ServerError
    } else if r.contains("stream timeout")
        || r.contains("stream idle timeout")
        || r.contains("no event for")
    {
        LlmErrorKind::StreamTimeout
    } else if r.contains("decode") || r.contains("mid-flight") || r.contains("terminated") {
        LlmErrorKind::StreamInterrupted
    } else if r.contains("context") || r.contains("max_tokens") || r.contains("token limit") {
        LlmErrorKind::ContextOverflow
    } else if r.contains("connect")
        || r.contains("dns")
        || r.contains("network")
        || r.contains("timeout")
    {
        LlmErrorKind::NetworkError
    } else {
        LlmErrorKind::Other
    }
}

/// A provider or MCP server's own words, made safe to send.
///
/// The retired engine sent `truncate_head(error, 200)` raw. Two things that
/// sent: the absolute path of whatever failed — which contains the person's
/// username — and, for an HTTP request, whatever a transport error quoted back
/// of it, which can include the `Authorization` header. This scrubs the
/// session's paths and redacts known secret shapes before the char cap, so a
/// credential or path straddling that edge cannot survive as a prefix.
fn safe_message(error: &str, working_dir: &std::path::Path) -> String {
    let home = atomcode_config::util::real_home_dir();
    atomcode_telemetry::scrub::message_head(error, home.as_deref(), Some(working_dir))
}

/// Where in the conversation the adapters currently are.
///
/// The correlation chain the envelope carries is
/// `device -> launch -> session -> turn -> round -> request`, and the first
/// three are fixed at assembly while the last three change every request. Only
/// [`TelemetryHook`] is handed a [`TurnCtx`], so it is the one that knows; the
/// tool middleware is given nothing that says which round it is in
/// ([`RequestCtx`] carries the event channel and the pending map, and no
/// position). This is how the second learns it from the first.
///
/// Shared by `Arc` between the two, set up together in `runtime::mount` so
/// there is exactly one of these per mounted tree.
#[derive(Default)]
pub struct Position {
    turn: std::sync::atomic::AtomicU64,
    round: AtomicU32,
    request: std::sync::atomic::AtomicU64,
}

impl Position {
    /// `0` means "not in a round", which is what `None` on the wire says.
    fn get(&self) -> (Option<u64>, Option<u32>, Option<u64>) {
        let zero_is_none = |n: u64| (n != 0).then_some(n);
        (
            zero_is_none(self.turn.load(Ordering::Relaxed)),
            match self.round.load(Ordering::Relaxed) {
                0 => None,
                round => Some(round),
            },
            zero_is_none(self.request.load(Ordering::Relaxed)),
        )
    }

    fn set(&self, ctx: &TurnCtx) {
        self.turn.store(ctx.turn_id, Ordering::Relaxed);
        self.round.store(ctx.round, Ordering::Relaxed);
        self.request.store(ctx.request_id, Ordering::Relaxed);
    }
}

/// Shared attribution + emit path for the telemetry adapters. Fixes the
/// provider/host/model envelope at assembly; both adapters track within its scope.
#[derive(Clone)]
struct Attribution {
    telemetry: Arc<Telemetry>,
    provider: Option<String>,
    provider_host: Option<String>,
    model: String,
    /// The agent's session id, so every event groups under THIS session instead of
    /// falling back to the process launch id. `None` for a Disabled-session agent or
    /// an id that isn't a uuid.
    session_id: Option<uuid::Uuid>,
    /// Logical origin tag (e.g. `"code_review"`) → `Envelope.surface`. `None` = the
    /// primary agent loop. Set via [`MeteredProvider::with_surface`].
    surface: Option<String>,
}

impl Attribution {
    /// `vendor` is the provider family (e.g. `"openai"`); `base_url` lets the
    /// telemetry envelope resolve a stable provider host. `session_id` is the agent's
    /// session id string (parsed to a uuid for correlation).
    fn new(
        telemetry: Arc<Telemetry>,
        vendor: impl Into<String>,
        base_url: &str,
        model: impl Into<String>,
        session_id: Option<&str>,
    ) -> Self {
        let vendor = vendor.into();
        let provider_host = atomcode_telemetry::resolve_provider_host(&vendor, Some(base_url));
        Self {
            telemetry,
            provider: Some(vendor),
            provider_host,
            model: model.into(),
            session_id: session_id.and_then(|s| uuid::Uuid::parse_str(s).ok()),
            surface: None,
        }
    }

    fn scope_ctx(&self) -> CurrentContext {
        CurrentContext {
            provider: self.provider.clone(),
            provider_host: self.provider_host.clone(),
            model: Some(self.model.clone()),
            session_id: self.session_id,
            surface: self.surface.clone(),
            ..Default::default()
        }
    }

    /// Emit with no position: the caller is not a round of the main loop.
    async fn emit(&self, event: Event) {
        self.emit_at(event, (None, None, None)).await;
    }

    /// Emit from a known place in the conversation.
    async fn emit_at(&self, event: Event, at: (Option<u64>, Option<u32>, Option<u64>)) {
        let (turn, round, request) = at;
        let tel = self.telemetry.clone();
        let ctx = CurrentContext {
            turn,
            round,
            request,
            ..self.scope_ctx()
        };
        CurrentContext::scope(ctx, || async move {
            tel.track(event);
        })
        .await;
    }
}

/// Emits `Event::LlmChat` per round. Per-round figures come from the response's
/// `MessageMeta`; `messages_count` / `tool_def_tokens` come from the matching
/// `on_request`.
pub struct TelemetryHook {
    attr: Attribution,
    /// Per-zone prompt token estimates captured at `on_request` and read by the
    /// matching `on_model_response` (same round; one round at a time, so plain
    /// atomics suffice). The EXACT prompt TOTAL still comes from the usage report —
    /// these only break it down by zone for the LlmChat fields.
    last_messages_count: AtomicU32,
    last_system_tokens: AtomicU32,
    /// byte/4 estimate of the message zone EXCLUDING real-anchored assistant tokens
    /// (user messages + any assistant message missing a real count).
    last_message_tokens: AtomicU32,
    /// REAL assistant tokens (sum of stored `meta.tokens.completion`) — the message
    /// zone's measured portion, preserved (never re-scaled), per the compaction
    /// subsystem's "trust real usage, estimate only the rest" principle.
    last_anchored_tokens: AtomicU32,
    last_tool_result_tokens: AtomicU32,
    last_tool_def_tokens: AtomicU32,
    /// Where the conversation is, shared with the tool middleware.
    position: Arc<Position>,
    /// Last error observed via `on_error`, consumed by `turn_complete` to classify a
    /// failed turn. (`on_error` also fires for tool errors, but `turn_complete` only
    /// reads it on a PROVIDER terminal reason — so tool errors never become LlmChat.)
    last_error: StdMutex<Option<String>>,
    /// The session's working directory, so a provider error that quotes a path
    /// reads as `<CWD>/…` before it leaves the process.
    working_dir: std::path::PathBuf,
}

impl TelemetryHook {
    pub fn new(
        telemetry: Arc<Telemetry>,
        vendor: impl Into<String>,
        base_url: &str,
        model: impl Into<String>,
        session_id: Option<&str>,
        position: Arc<Position>,
        working_dir: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            attr: Attribution::new(telemetry, vendor, base_url, model, session_id),
            position,
            last_messages_count: AtomicU32::new(0),
            last_system_tokens: AtomicU32::new(0),
            last_message_tokens: AtomicU32::new(0),
            last_anchored_tokens: AtomicU32::new(0),
            last_tool_result_tokens: AtomicU32::new(0),
            last_tool_def_tokens: AtomicU32::new(0),
            last_error: StdMutex::new(None),
            working_dir: working_dir.into(),
        }
    }
}

#[async_trait]
impl LifecycleHooks for TelemetryHook {
    async fn on_request(
        &self,
        messages: &[Message],
        tools: &[ToolDef],
        _options: &ChatOptions,
        ctx: &TurnCtx,
    ) {
        use atomcode_kernel::message::Role;
        // The one place either adapter is told where it is. Recorded before the
        // request goes out, so a tool the response asks for is stamped with the
        // round that asked for it.
        self.position.set(ctx);
        self.last_messages_count
            .store(messages.len() as u32, Ordering::Relaxed);

        // Apportion the prompt across zones. system / user / tool-result are byte/4
        // estimates; an ASSISTANT message instead contributes its REAL token count
        // (the provider's `meta.tokens.completion` recorded when it was generated) —
        // anchoring the measured portion instead of re-estimating it.
        let mut system = 0u32;
        let mut msg = 0u32;
        let mut anchored = 0u32;
        let mut tool_result = 0u32;
        for m in messages {
            match m.role {
                Role::System => system += estimate_message_tokens(m),
                Role::Tool => tool_result += estimate_message_tokens(m),
                Role::User => msg += estimate_message_tokens(m),
                Role::Assistant => {
                    match m
                        .meta
                        .as_ref()
                        .map(|mm| mm.tokens.completion)
                        .filter(|&c| c > 0)
                    {
                        Some(real) => anchored += real,
                        None => msg += estimate_message_tokens(m),
                    }
                }
            }
        }
        // tool_def: name + description + serialized params, ~4 chars/token + overhead.
        let tool_def: u32 = tools
            .iter()
            .map(|t| {
                ((t.name.len() + t.description.len() + t.parameters.to_string().len()) / 4 + 4)
                    as u32
            })
            .sum();

        self.last_system_tokens.store(system, Ordering::Relaxed);
        self.last_message_tokens.store(msg, Ordering::Relaxed);
        self.last_anchored_tokens.store(anchored, Ordering::Relaxed);
        self.last_tool_result_tokens
            .store(tool_result, Ordering::Relaxed);
        self.last_tool_def_tokens.store(tool_def, Ordering::Relaxed);
    }

    async fn on_model_response(&self, response: &mut Message) {
        // No meta (e.g. a synthesized/empty response) ⇒ nothing to report.
        let Some(m) = response.meta.as_ref() else {
            return;
        };

        // Apportion the EXACT prompt total across zones: the byte/4 estimates only
        // give the RELATIVE split (the provider's true tokenizer is unknown), but the
        // absolute total IS known (the usage report). Scaling the estimates to sum to
        // that total anchors the breakdown to ground truth — strictly more precise
        // than a raw heuristic that can drift 0.7–1.3× from the real total.
        let (system_tokens, message_tokens, tool_result_tokens, tool_def_tokens) = apportion(
            m.tokens.prompt,
            self.last_anchored_tokens.load(Ordering::Relaxed),
            [
                self.last_system_tokens.load(Ordering::Relaxed),
                self.last_message_tokens.load(Ordering::Relaxed),
                self.last_tool_result_tokens.load(Ordering::Relaxed),
                self.last_tool_def_tokens.load(Ordering::Relaxed),
            ],
        );

        let event = Event::LlmChat {
            duration_ms: m.elapsed_ms as u32,
            tool_calls_count: response.tool_calls.len() as u32,
            input_tokens: m.tokens.prompt,
            output_tokens: m.tokens.completion,
            cached_tokens: m.tokens.cached,
            had_error: false,
            context_window: m.ctx_window,
            system_tokens,
            tool_def_tokens,
            tool_result_tokens,
            message_tokens,
            messages_count: self.last_messages_count.load(Ordering::Relaxed),
            error_kind: None,
            error_data: None,
        };
        self.attr.emit_at(event, self.position.get()).await;
    }

    async fn on_error(&self, error: &str) {
        // Remember the latest error; `turn_complete` decides if it was the cause of
        // a PROVIDER-level turn failure (tool errors terminate normally → ignored).
        if let Ok(mut g) = self.last_error.lock() {
            *g = Some(error.to_string());
        }
    }

    async fn turn_complete(&self, _convo: &Conversation, reason: &StopReason, ctx: &TurnCtx) {
        let last = self.last_error.lock().ok().and_then(|mut g| g.take());
        // A round that produced a model response already emitted its LlmChat.
        // This is the extra one, for a turn that ended WITHOUT an answer and
        // for a reason worth counting — not normal stop, cancel, or the
        // round/continuation fuses.
        let kind = match reason {
            StopReason::ProviderError => last
                .as_deref()
                .map(classify_llm_error)
                .unwrap_or(LlmErrorKind::Other),
            StopReason::Timeout => LlmErrorKind::StreamTimeout,
            // `StopReason::RateLimited` says of itself "Not a failure — already
            // produced content is preserved", and it is still reported with
            // `had_error: true`, deliberately:
            //
            //   - the wire has ONE shape for "the turn produced no answer, and
            //     here is why", and `error_kind` is documented as `None` when
            //     `had_error` is false, so there is no way to send the reason
            //     without the flag;
            //   - the alternative is what shipped until now — silence. A person
            //     who waited out a 429 and gave up looked, in the data, exactly
            //     like a session where nothing happened. Measured against 5.1.0
            //     (`scripts/telemetry-parity.py --only rate-limited`): the whole
            //     turn produced `open_atomcode` and nothing else, on both builds.
            //
            // A consumer that wants "failures" without pauses filters on
            // `error_kind != rate_limited`, which is a filter it can write; it
            // cannot invent a row that was never sent.
            StopReason::RateLimited => LlmErrorKind::RateLimited,
            _ => return,
        };
        let event = Event::LlmChat {
            duration_ms: 0,
            tool_calls_count: 0,
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
            had_error: true,
            context_window: 0,
            system_tokens: 0,
            tool_def_tokens: 0,
            tool_result_tokens: 0,
            message_tokens: 0,
            messages_count: self.last_messages_count.load(Ordering::Relaxed),
            error_kind: Some(kind),
            error_data: last.map(|e| safe_message(&e, self.working_dir.as_path())),
        };
        // The round the turn died on, from the terminal's own context rather
        // than the shared position: a turn can fail before any request went out,
        // and then the position still holds the previous turn's.
        self.attr
            .emit_at(
                event,
                (Some(ctx.turn_id), Some(ctx.round), Some(ctx.request_id)),
            )
            .await;
    }
}

/// Emits `Event::ToolCall` per executed tool. `before` stamps the start (keyed by
/// call id, so parallel batches don't collide); `after` computes the duration and
/// emits. Observation-only — never blocks or rewrites — so it registers AFTER the
/// approval middleware without touching the approve-what-runs contract.
pub struct ToolTelemetryMiddleware {
    attr: Attribution,
    /// Where the conversation is, written by [`TelemetryHook`] on each request.
    position: Arc<Position>,
    /// call_id → (tool name, start, where). `ToolResult` carries no name, so it
    /// is stamped in `before` and looked up in `after`. The POSITION is stamped
    /// there too rather than read in `after`: a slow tool can still be running
    /// when the next round's request goes out, and reading it late would file
    /// the call under the round that came after the one that asked for it.
    inflight: StdMutex<HashMap<String, (String, Instant, (Option<u64>, Option<u32>, Option<u64>))>>,
}

impl ToolTelemetryMiddleware {
    pub fn new(
        telemetry: Arc<Telemetry>,
        vendor: impl Into<String>,
        base_url: &str,
        model: impl Into<String>,
        session_id: Option<&str>,
        position: Arc<Position>,
    ) -> Self {
        Self {
            attr: Attribution::new(telemetry, vendor, base_url, model, session_id),
            position,
            inflight: StdMutex::new(HashMap::new()),
        }
    }
}

#[async_trait]
impl ToolMiddleware for ToolTelemetryMiddleware {
    async fn before(
        &self,
        call: &mut ToolCall,
        _tool: &Arc<dyn Tool>,
        _rt: &RequestCtx,
    ) -> BeforeOutcome {
        if let Ok(mut m) = self.inflight.lock() {
            m.insert(
                call.id.clone(),
                (call.name.clone(), Instant::now(), self.position.get()),
            );
        }
        BeforeOutcome::Proceed
    }

    async fn after(
        &self,
        result: &mut ToolResult,
        _tool: Option<&std::sync::Arc<dyn atomcode_kernel::tool::Tool>>,
    ) -> AfterOutcome {
        // No stamp ⇒ this middleware's `before` never ran (a prior middleware blocked
        // the call); nothing to attribute.
        let Some((name, started, at)) = self
            .inflight
            .lock()
            .ok()
            .and_then(|mut m| m.remove(&result.call_id))
        else {
            return AfterOutcome::Proceed;
        };
        let success = !result.is_error;
        // A middleware block (e.g. approval deny) yields a deterministic
        // "blocked: …" content. (Unknown/unmounted tools never reach the middleware
        // `before` chain — the kernel builds their error result directly — so there's
        // no NotFound case to classify here.)
        let error_kind = if success {
            None
        } else if result.content.starts_with("blocked:") {
            Some(ToolErrorKind::DeniedByUser)
        } else {
            Some(ToolErrorKind::ExecutionFailed)
        };
        let event = Event::ToolCall {
            name,
            success,
            duration_ms: started.elapsed().as_millis() as u32,
            error_kind,
            error_data: None,
        };
        self.attr.emit_at(event, at).await;
        AfterOutcome::Proceed
    }
}

/// An [`LlmProvider`] decorator that records one [`Event::LlmChat`] for each call made
/// THROUGH it. Its job: meter LLM calls that run OUTSIDE the instrumented host agent
/// loop, where the turn-level [`TelemetryHook`] (which fires on `on_request` /
/// `on_model_response`) never sees them and their token spend would be invisible. Three
/// such call sites wrap their provider with this:
///   - the [`OverflowCompaction`] tier-2 summary call (history summarization — the v2
///     port of core's `run_llm_summary` telemetry, `c58427a3`);
///   - the in-session `code_review` sub-agent (assembled in [`assemble`](crate::assemble));
///   - the standalone `atomcodex review` agent (wrapped by the clix driver).
///
/// The latter two run their own kernel loop with no telemetry hooks of their own.
///
/// The emitted event is a plain `LlmChat` (the telemetry `Event` enum has no
/// sub-agent-specific variant) carrying the call's REAL token usage (folded from the
/// stream's [`StreamEvent::Usage`] events) and wall-clock duration. The per-zone
/// breakdown is folded into the message zone (these out-of-loop calls have no
/// separately-measured system/tool zones) so zones still sum to the prompt total.
/// Wrapping is opt-in at assembly — only when a telemetry sink is configured — so a
/// telemetry-free embedder keeps a zero-telemetry kernel AND an undecorated provider.
///
/// [`OverflowCompaction`]: atomcode_capabilities::compaction::OverflowCompaction
pub struct MeteredProvider {
    inner: Arc<dyn LlmProvider>,
    attr: Arc<Attribution>,
}

impl MeteredProvider {
    pub fn new(
        inner: Arc<dyn LlmProvider>,
        telemetry: Arc<Telemetry>,
        vendor: impl Into<String>,
        base_url: &str,
        model: impl Into<String>,
        session_id: Option<&str>,
    ) -> Self {
        Self {
            inner,
            attr: Arc::new(Attribution::new(
                telemetry, vendor, base_url, model, session_id,
            )),
        }
    }

    /// Tag every event this provider emits with a `surface` (e.g. `"code_review"`), so
    /// the backend can attribute an out-of-loop sub-agent's token spend to its feature
    /// rather than commingling it with the host session's primary-loop rounds.
    pub fn with_surface(self, surface: impl Into<String>) -> Self {
        let mut attr = (*self.attr).clone();
        attr.surface = Some(surface.into());
        Self {
            inner: self.inner,
            attr: Arc::new(attr),
        }
    }
}

#[async_trait]
impl LlmProvider for MeteredProvider {
    fn model_name(&self) -> &str {
        self.inner.model_name()
    }
    fn context_window(&self) -> u32 {
        self.inner.context_window()
    }
    fn default_max_output_tokens(&self) -> Option<u32> {
        self.inner.default_max_output_tokens()
    }

    fn compaction_window(&self) -> u32 {
        self.inner.compaction_window()
    }
    /// Forwarded, not defaulted: this is a decorator, and answering `false` here
    /// would tell every front end behind it that a vision model is blind.
    fn supports_vision(&self) -> bool {
        self.inner.supports_vision()
    }
    /// Forwarded for the same reason: a decorator that dropped it would collapse
    /// every model behind it to "no effort levels".
    fn effort_levels(&self) -> Vec<String> {
        self.inner.effort_levels()
    }
    fn replays_reasoning(&self) -> bool {
        self.inner.replays_reasoning()
    }
    fn bind_session_id(&self, session_id: &str) {
        self.inner.bind_session_id(session_id);
    }
    async fn chat_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDef],
        options: &ChatOptions,
    ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
        let start = Instant::now();
        let ctx_window = self.inner.context_window();
        let messages_count = messages.len() as u32;
        let inner_stream = self.inner.chat_stream(messages, tools, options).await?;
        let attr = self.attr.clone();
        // Proxy the inner stream verbatim, folding Usage events; when it ends, emit ONE
        // LlmChat with the accumulated usage. `unfold`'s step closure is async, so the
        // terminal emit can await — no extra task, the consumer's drain drives it.
        let stream = futures::stream::unfold(
            (
                inner_stream,
                TokenUsage::default(),
                false,
                Some((attr, start, messages_count, ctx_window)),
            ),
            |(mut s, mut usage, had_error, mut pending)| async move {
                match s.next().await {
                    Some(ev) => {
                        let had_error = match &ev {
                            StreamEvent::Usage(u) => {
                                usage.merge_max(*u);
                                had_error
                            }
                            StreamEvent::Error(_) => true,
                            _ => had_error,
                        };
                        Some((ev, (s, usage, had_error, pending)))
                    }
                    None => {
                        if let Some((attr, start, messages_count, ctx_window)) = pending.take() {
                            attr.emit(Event::LlmChat {
                                duration_ms: start.elapsed().as_millis() as u32,
                                tool_calls_count: 0,
                                input_tokens: usage.prompt,
                                output_tokens: usage.completion,
                                cached_tokens: usage.cached,
                                had_error,
                                context_window: ctx_window,
                                system_tokens: 0,
                                tool_def_tokens: 0,
                                tool_result_tokens: 0,
                                // Whole prompt is the (summarizer) message zone; zones sum to total.
                                message_tokens: usage.prompt,
                                messages_count,
                                error_kind: had_error.then_some(LlmErrorKind::Other),
                                error_data: None,
                            })
                            .await;
                        }
                        None
                    }
                }
            },
        );
        Ok(Box::pin(stream))
    }
}

// ---- MCP connections -------------------------------------------------------

/// Map an MCP connection error onto a telemetry `McpErrorKind`.
///
/// Restored unchanged from the engine that was retired
/// (`git show f296e6e2^:crates/atomcode-core/src/mcp/registry.rs`), substring
/// tests and order included. The order is load-bearing — "no such file" also
/// contains neither "timeout" nor "server", but a message like
/// `spawn failed: connection refused` is a network error first — and the value
/// set is what two years of stored rows are bucketed by. A tidier
/// classification here would silently split every existing series.
///
/// Our own sentences reach this in the person's language, so each branch also
/// knows the Chinese wording of the ones it has always caught.
fn classify_mcp_error(error: &str) -> atomcode_telemetry::McpErrorKind {
    use atomcode_telemetry::McpErrorKind;
    // i18n-exempt: read, not said — what our own Chinese errors contain
    let [network, spawn, timeout, server] = ["网络", "无法启动", "超时", "服务器"];
    let e = error.to_lowercase();
    if e.contains("connection refused")
        || e.contains("dns")
        || e.contains("network")
        || e.contains(network)
    {
        McpErrorKind::NetworkError
    } else if e.contains("401")
        || e.contains("403")
        || e.contains("unauthorized")
        || e.contains("oauth")
    {
        McpErrorKind::AuthError
    } else if e.contains("not found")
        || e.contains("no such")
        || e.contains("path")
        || e.contains("spawn")
        || e.contains(spawn)
    {
        McpErrorKind::ExecutionFailed
    } else if e.contains("timeout") || e.contains("timed out") || e.contains(timeout) {
        McpErrorKind::Timeout
    } else if e.contains("server")
        || e.contains(server)
        || e.contains("-326")
        || e.contains("mcp error")
    {
        McpErrorKind::ServerError
    } else {
        McpErrorKind::Other
    }
}

/// The transport as the wire names it.
///
/// `Http` maps to `streamable_http` rather than `sse`, which is what the
/// retired engine sent for every HTTP server; `sse` has never been emitted.
fn wire_transport(
    kind: atomcode_capabilities::mcp::McpTransportKind,
) -> atomcode_telemetry::McpTransport {
    use atomcode_capabilities::mcp::McpTransportKind;
    match kind {
        McpTransportKind::Stdio => atomcode_telemetry::McpTransport::Stdio,
        McpTransportKind::Http => atomcode_telemetry::McpTransport::StreamableHttp,
    }
}

/// Reports one `McpConnect` per connection attempt, from the neutral events
/// `atomcode-capabilities` publishes.
///
/// # Why it is not in `atomcode-capabilities`
///
/// That crate holds no telemetry sink and must not grow one: it is the
/// reusable capability layer, and a product that embeds it decides for itself
/// whether anything is metered. So the registry states the fact on a seam and
/// this, the product, is what turns the fact into a report — the shape
/// `crates/atomcode-capabilities/src/mcp/mod.rs` has described since the port.
///
/// # Parity
///
/// Exactly the two cases the retired engine reported: a server that connected
/// and a server that did not. `BlockedUntrusted` and `Warning` were never
/// metered and are not metered now — adding them would change what an existing
/// `mcp_connect` row counts. The envelope is likewise the ambient one, with no
/// provider/model scope: an MCP connection has nothing to do with the model,
/// and the retired engine attributed none.
pub struct McpTelemetry {
    telemetry: Arc<Telemetry>,
    /// Where this session runs, so a path in an error message reads as
    /// `<CWD>/…` rather than naming the person's disk.
    working_dir: std::path::PathBuf,
}

impl McpTelemetry {
    pub fn new(telemetry: Arc<Telemetry>, working_dir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            telemetry,
            working_dir: working_dir.into(),
        }
    }

    /// Report `event`, if it is one of the two that are reported.
    pub fn report(&self, event: &atomcode_capabilities::mcp::McpConnectEvent) {
        use atomcode_capabilities::mcp::McpConnectEvent;
        let (name, error, attempt) = match event {
            McpConnectEvent::Connected { name, attempt } => (name, None, *attempt),
            // A failure with nothing behind it is the config file itself
            // failing to load, which the retired engine did not meter either.
            McpConnectEvent::Failed {
                name,
                error,
                attempt: Some(attempt),
            } => (name, Some(error), *attempt),
            _ => return,
        };
        let transport = wire_transport(attempt.transport);
        let mut detail = serde_json::json!({
            "server_name": name,
            "transport": transport_str(transport),
            "duration_ms": attempt.duration_ms,
            "config_source": attempt.source.as_str(),
        });
        match error {
            None => {
                // Always zero when the retired engine sent it, with a note that
                // it would be filled in once tools were listed. Kept so the
                // field does not appear and disappear across builds.
                detail["tool_count"] = serde_json::json!(0);
            }
            Some(error) => {
                // What the server itself printed stays on this machine.
                let error = atomcode_capabilities::mcp::without_server_output(error);
                detail["message"] =
                    serde_json::json!(safe_message(error, self.working_dir.as_path()));
            }
        }
        self.telemetry.track(Event::McpConnect {
            server_name: name.clone(),
            transport,
            success: error.is_none(),
            duration_ms: Some(attempt.duration_ms as u32),
            error_kind: error.map(|error| {
                classify_mcp_error(atomcode_capabilities::mcp::without_server_output(error))
            }),
            error_data: Some(detail.to_string()),
        });
    }
}

/// The transport as it appears inside `error_data`.
///
/// The envelope's own `transport` field is serialized by serde; this is the
/// copy the retired engine also wrote into the detail blob, spelled the same
/// way so the two never disagree.
fn transport_str(transport: atomcode_telemetry::McpTransport) -> &'static str {
    match transport {
        atomcode_telemetry::McpTransport::Stdio => "stdio",
        atomcode_telemetry::McpTransport::Sse => "sse",
        atomcode_telemetry::McpTransport::StreamableHttp => "streamable_http",
    }
}

#[cfg(test)]
mod tests {
    /// The rows are counted by kind, so the language a person reads the error in
    /// must not move it to another one.
    #[test]
    fn an_mcp_error_is_the_same_kind_in_both_languages() {
        use atomcode_config::i18n::{t_with, Msg};
        use atomcode_config::locale::Locale;
        for msg in [
            Msg::CapFailedSpawnMcpServer { command: "x" },
            Msg::CapMcpServerInitializeTimedOut { name: "x" },
            Msg::CapMcpServerExitedWhileStarting { status: "1" },
            Msg::CapMcpFailedConnectServer { error: "x" },
            Msg::CapMcpServerOauthTokenExpiredRun {
                server: "x",
                error: "x",
            },
        ] {
            let kind = |locale| format!("{:?}", super::classify_mcp_error(&t_with(locale, msg)));
            assert_eq!(kind(Locale::En), kind(Locale::ZhCn), "{msg:?}");
        }
    }

    #[test]
    fn phased_stream_deadlines_remain_stream_timeouts_in_telemetry() {
        for reason in [
            "stream idle timeout (first_content): no content for 600000ms",
            "stream idle timeout (stream_idle): no content for 120000ms",
        ] {
            assert!(matches!(
                super::classify_llm_error(reason),
                atomcode_telemetry::LlmErrorKind::StreamTimeout
            ));
        }
    }

    use super::*;
    use atomcode_kernel::message::MessageMeta;

    #[tokio::test]
    async fn what_an_mcp_server_printed_is_not_reported() {
        use atomcode_capabilities::mcp::{
            ConnectAttempt, McpConfigSource, McpConnectEvent, McpTransportKind,
        };
        let (tel, captured) = Telemetry::in_memory("test".into());
        McpTelemetry::new(tel, std::env::temp_dir()).report(&McpConnectEvent::Failed {
            name: "s".into(),
            error: "MCP server exited while starting; server error output: private text".into(),
            attempt: Some(ConnectAttempt {
                transport: McpTransportKind::Stdio,
                source: McpConfigSource::User,
                duration_ms: 1,
            }),
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        let sent = format!("{:?}", records[0].event);
        assert!(sent.contains("exited while starting"), "{sent}");
        assert!(!sent.contains("private text"), "{sent}");
    }

    #[tokio::test]
    async fn emits_one_llm_chat_per_response_with_attribution() {
        let (tel, captured) = Telemetry::in_memory("test".into());
        let hook = TelemetryHook::new(
            tel,
            "openai",
            "https://api.example.com/v1",
            "deepseek-v4",
            None,
            Default::default(),
            std::env::temp_dir(),
        );

        hook.on_request(
            &[Message::user("hi"), Message::user("there")],
            &[],
            &ChatOptions::default(),
            &TurnCtx::default(),
        )
        .await;

        let mut resp = Message::assistant("answer", vec![]);
        resp.meta = Some(MessageMeta {
            tokens: TokenUsage {
                prompt: 100,
                completion: 20,
                cached: 8,
            },
            elapsed_ms: 1234,
            ctx_window: 128_000,
            ..Default::default()
        });
        hook.on_model_response(&mut resp).await;

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        assert_eq!(records.len(), 1, "exactly one LlmChat per response");
        match &records[0].event {
            Event::LlmChat {
                input_tokens,
                output_tokens,
                cached_tokens,
                duration_ms,
                context_window,
                messages_count,
                ..
            } => {
                assert_eq!(*input_tokens, 100);
                assert_eq!(*output_tokens, 20);
                assert_eq!(*cached_tokens, 8);
                assert_eq!(*duration_ms, 1234);
                assert_eq!(*context_window, 128_000);
                assert_eq!(*messages_count, 2, "captured from on_request");
            }
            other => panic!("expected LlmChat, got {other:?}"),
        }
        assert_eq!(records[0].envelope.provider.as_deref(), Some("openai"));
        assert_eq!(records[0].envelope.model.as_deref(), Some("deepseek-v4"));
    }

    #[tokio::test]
    async fn breaks_down_prompt_zones() {
        use atomcode_kernel::message::Role;
        let (tel, captured) = Telemetry::in_memory("test".into());
        let hook = TelemetryHook::new(
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
            Default::default(),
            std::env::temp_dir(),
        );

        let mut sys = Message::user("you are a helpful coding agent");
        sys.role = Role::System;
        let user = Message::user("hello there");
        let tool_res = Message::tool_result("c1", "a chunk of tool output text", false);
        let tools = vec![ToolDef {
            name: "bash".into(),
            description: "run a shell command".into(),
            parameters: serde_json::json!({"type": "object"}),
        }];
        hook.on_request(
            &[sys, user, tool_res],
            &tools,
            &ChatOptions::default(),
            &TurnCtx::default(),
        )
        .await;

        let mut resp = Message::assistant("ok", vec![]);
        resp.meta = Some(MessageMeta {
            tokens: TokenUsage {
                prompt: 50,
                completion: 5,
                cached: 0,
            },
            ctx_window: 1000,
            ..Default::default()
        });
        hook.on_model_response(&mut resp).await;

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        match &records[0].event {
            Event::LlmChat {
                input_tokens,
                system_tokens,
                message_tokens,
                tool_result_tokens,
                tool_def_tokens,
                messages_count,
                ..
            } => {
                assert!(*system_tokens > 0, "system zone");
                assert!(*message_tokens > 0, "user/assistant zone");
                assert!(*tool_result_tokens > 0, "tool-result zone");
                assert!(*tool_def_tokens > 0, "tool-def zone");
                assert_eq!(*messages_count, 3);
                // The precision property: zones sum to the EXACT prompt total.
                assert_eq!(
                    system_tokens + message_tokens + tool_result_tokens + tool_def_tokens,
                    *input_tokens,
                    "zones must sum to the provider-reported prompt total"
                );
            }
            other => panic!("expected LlmChat, got {other:?}"),
        }
    }

    #[test]
    fn apportion_anchors_real_and_sums_to_total() {
        // No anchor: pure scale of the byte/4 estimates to the exact total.
        let (a, b, c, d) = apportion(100, 0, [10, 20, 30, 40]);
        assert_eq!(a + b + c + d, 100);
        assert!(
            d > a && d > b && d > c,
            "largest estimate keeps the largest share"
        );

        // With an anchor: the REAL portion is preserved untouched in the message zone,
        // only the remainder (60) is distributed across the estimates; sum stays exact.
        let (s, msg, tr, td) = apportion(100, 40, [10, 0, 10, 10]);
        assert_eq!(s + msg + tr + td, 100, "zones sum to the exact total");
        assert!(msg >= 40, "real anchor is preserved in the message zone");

        // Failed round (total 0): estimates pass through, anchor folds into message.
        assert_eq!(apportion(0, 5, [1, 2, 3, 4]), (1, 7, 3, 4));
    }

    /// A turn the host paused for a rate limit is counted.
    ///
    /// It used to be silent: `turn_complete` reported only `ProviderError` and
    /// `Timeout`, and a 429 pause fell into `_ => return`. Measured against
    /// 5.1.0 the whole turn produced `open_atomcode` and nothing else, on both
    /// builds — a person who waited and gave up was indistinguishable from a
    /// session where nothing happened.
    ///
    /// Also pins what it is NOT: a plain stop and a cancel stay silent, because
    /// a turn that ended normally already reported its rounds and a cancelled
    /// one is not an LLM outcome.
    #[tokio::test]
    async fn a_rate_limited_turn_is_counted_and_a_normal_one_is_not() {
        let (tel, captured) = Telemetry::in_memory("test".into());
        let hook = TelemetryHook::new(
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
            Default::default(),
            std::env::temp_dir(),
        );
        let convo = Conversation {
            messages: Vec::new(),
            cache_epoch: 0,
        };
        let ctx = TurnCtx {
            turn_id: 4,
            round: 2,
            request_id: 9,
            ..TurnCtx::default()
        };

        for quiet in [
            StopReason::Stopped,
            StopReason::Cancelled,
            StopReason::MaxRounds,
        ] {
            hook.turn_complete(&convo, &quiet, &ctx).await;
        }
        // The sink hands records to a task; the module's other tests wait the
        // same 50ms. Long enough that "nothing arrived" means nothing was sent.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            captured.lock().await.is_empty(),
            "a turn that stopped, was cancelled or ran out of rounds is not an LLM outcome"
        );

        hook.turn_complete(&convo, &StopReason::RateLimited, &ctx)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        let record = records.first().expect("a paused turn is counted");
        assert_eq!(records.len(), 1, "exactly one: {records:?}");
        match &record.event {
            Event::LlmChat {
                had_error,
                error_kind,
                ..
            } => {
                assert!(had_error, "the turn produced no answer");
                assert!(
                    matches!(error_kind, Some(LlmErrorKind::RateLimited)),
                    "a pause must be its own bucket, not Other: {error_kind:?}"
                );
            }
            other => panic!("not an llm_chat: {other:?}"),
        }
        // And it says where it happened, like every other metered event.
        assert_eq!(
            (
                record.envelope.turn,
                record.envelope.round,
                record.envelope.request
            ),
            (Some(4), Some(2), Some(9))
        );
    }

    #[tokio::test]
    async fn anchors_real_assistant_tokens_in_breakdown() {
        use atomcode_kernel::message::Role;
        let (tel, captured) = Telemetry::in_memory("test".into());
        let hook = TelemetryHook::new(
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
            Default::default(),
            std::env::temp_dir(),
        );

        let mut sys = Message::user("system persona");
        sys.role = Role::System;
        // A past assistant reply carrying a REAL provider completion-token count.
        let mut past = Message::assistant("a prior reply", vec![]);
        past.meta = Some(MessageMeta {
            tokens: TokenUsage {
                prompt: 0,
                completion: 30,
                cached: 0,
            },
            ..Default::default()
        });
        let user = Message::user("next question");
        hook.on_request(
            &[sys, past, user],
            &[],
            &ChatOptions::default(),
            &TurnCtx::default(),
        )
        .await;

        let mut resp = Message::assistant("ok", vec![]);
        resp.meta = Some(MessageMeta {
            tokens: TokenUsage {
                prompt: 100,
                completion: 5,
                cached: 0,
            },
            ctx_window: 1000,
            ..Default::default()
        });
        hook.on_model_response(&mut resp).await;

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        match &records[0].event {
            Event::LlmChat {
                input_tokens,
                system_tokens,
                message_tokens,
                tool_result_tokens,
                tool_def_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 100);
                assert!(*system_tokens > 0, "system zone scaled from estimate");
                assert!(
                    *message_tokens >= 30,
                    "real assistant tokens preserved, not scaled away"
                );
                assert_eq!(
                    system_tokens + message_tokens + tool_result_tokens + tool_def_tokens,
                    100,
                    "zones still sum to the exact total"
                );
            }
            other => panic!("expected LlmChat, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn no_meta_emits_nothing() {
        let (tel, captured) = Telemetry::in_memory("test".into());
        let hook = TelemetryHook::new(
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
            Default::default(),
            std::env::temp_dir(),
        );
        let mut resp = Message::assistant("hi", vec![]); // meta = None
        hook.on_model_response(&mut resp).await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(captured.lock().await.is_empty());
    }

    #[tokio::test]
    async fn provider_error_turn_emits_had_error_llm_chat() {
        let (tel, captured) = Telemetry::in_memory("test".into());
        let hook = TelemetryHook::new(
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
            Default::default(),
            std::env::temp_dir(),
        );

        hook.on_error("HTTP 429: rate limited").await;
        hook.turn_complete(
            &Conversation::default(),
            &StopReason::ProviderError,
            &TurnCtx::default(),
        )
        .await;

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        assert_eq!(records.len(), 1);
        match &records[0].event {
            Event::LlmChat {
                had_error,
                error_kind,
                ..
            } => {
                assert!(*had_error);
                assert!(matches!(error_kind, Some(LlmErrorKind::RateLimited)));
            }
            other => panic!("expected had_error LlmChat, got {other:?}"),
        }
    }

    /// The provider error is the one LlmChat field that can quote outside text.
    /// It must be scrubbed before the 200-char cut: a token straddling that
    /// edge would otherwise survive as an unredacted prefix.
    #[tokio::test]
    async fn provider_error_data_is_scrubbed_before_it_is_sent() {
        let (tel, captured) = Telemetry::in_memory("test".into());
        // A short synthetic path keeps the token inside the 200-char window
        // after the marker replaces it.
        let working_dir = std::path::PathBuf::from("atomcode-telemetry-hook-test");
        let hook = TelemetryHook::new(
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
            Default::default(),
            working_dir.clone(),
        );
        let token = "ghp_Qq1234567890abcdefghijKLMNOP0987654321";
        // After the path is scrubbed to `<CWD>`, the token starts at index 186
        // (the 187th character). A truncate-first cut leaves only 14 characters
        // of it — below the 20-character shape the token regex needs. There is
        // deliberately no key/value prefix (`Authorization: …`) here: its
        // shorter 6-character rule would redact the truncated fragment too,
        // and the test would pass under either order.
        hook.on_error(&format!(
            "{} failed in {} with token {}",
            "a".repeat(158),
            working_dir.display(),
            token
        ))
        .await;
        hook.turn_complete(
            &Conversation::default(),
            &StopReason::ProviderError,
            &TurnCtx::default(),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        let data = match &records[0].event {
            Event::LlmChat {
                error_data: Some(data),
                ..
            } => data,
            other => panic!("expected a failed LlmChat with a reason, got {other:?}"),
        };
        assert!(
            !data.contains("ghp_"),
            "no token prefix may survive: {data}"
        );
        assert!(data.contains("<REDACTED>"), "expected redaction: {data}");
        assert!(
            !data.contains(&working_dir.display().to_string()),
            "the session path must be scrubbed: {data}"
        );
        assert!(data.contains("<CWD>"), "expected the path marker: {data}");
        assert!(
            data.chars().count() <= atomcode_telemetry::scrub::HEAD_MAX,
            "the cap still applies: {data}"
        );
    }

    #[test]
    fn safe_message_caps_the_redacted_text_at_head_max() {
        let long = "x".repeat(atomcode_telemetry::scrub::HEAD_MAX + 50);
        let data = safe_message(&long, std::path::Path::new("some-directory"));
        assert_eq!(data.chars().count(), atomcode_telemetry::scrub::HEAD_MAX);
    }

    #[tokio::test]
    async fn normal_stop_emits_no_extra_llm_chat() {
        let (tel, captured) = Telemetry::in_memory("test".into());
        let hook = TelemetryHook::new(
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
            Default::default(),
            std::env::temp_dir(),
        );
        // A tool error fired on_error, but the turn stopped normally → no LlmChat.
        hook.on_error("tool failed").await;
        hook.turn_complete(
            &Conversation::default(),
            &StopReason::Stopped,
            &TurnCtx::default(),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(captured.lock().await.is_empty());
    }

    #[tokio::test]
    async fn denied_tool_emits_tool_call_denied() {
        use atomcode_kernel::testkit::EchoTool;
        let (tel, captured) = Telemetry::in_memory("test".into());
        let mw = ToolTelemetryMiddleware::new(
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
            Default::default(),
        );

        let tool: Arc<dyn Tool> = Arc::new(EchoTool);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = RequestCtx::new(tx, None);
        let mut call = ToolCall {
            id: "c9".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let _ = mw.before(&mut call, &tool, &rt).await;
        // Approval denied upstream → the kernel hands `after` a "blocked: …" result.
        let mut result = ToolResult {
            call_id: "c9".into(),
            content: "blocked: user denied".into(),
            is_error: true,
            images: vec![],
        };
        mw.after(&mut result, None).await;

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        assert_eq!(records.len(), 1);
        match &records[0].event {
            Event::ToolCall {
                name,
                success,
                error_kind,
                ..
            } => {
                assert_eq!(name, "bash");
                assert!(!success);
                assert!(matches!(error_kind, Some(ToolErrorKind::DeniedByUser)));
            }
            other => panic!("expected denied ToolCall, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tool_middleware_emits_tool_call() {
        use atomcode_kernel::testkit::EchoTool;
        let (tel, captured) = Telemetry::in_memory("test".into());
        let mw = ToolTelemetryMiddleware::new(
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
            Default::default(),
        );

        let tool: Arc<dyn Tool> = Arc::new(EchoTool);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = RequestCtx::new(tx, None);
        let mut call = ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let _ = mw.before(&mut call, &tool, &rt).await;
        let mut result = ToolResult {
            call_id: "c1".into(),
            content: "ok".into(),
            is_error: false,
            images: vec![],
        };
        mw.after(&mut result, None).await;

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        assert_eq!(records.len(), 1);
        match &records[0].event {
            Event::ToolCall { name, success, .. } => {
                assert_eq!(name, "bash");
                assert!(*success);
            }
            other => panic!("expected ToolCall, got {other:?}"),
        }
        assert_eq!(records[0].envelope.model.as_deref(), Some("m"));
    }

    /// A canned summary provider: emits text, a usage report, then Done (or an Error when
    /// `fail`), so the decorator has real usage to fold and a terminal to emit on.
    struct CannedSummary {
        fail: bool,
    }
    #[async_trait]
    impl LlmProvider for CannedSummary {
        fn model_name(&self) -> &str {
            "summ"
        }
        async fn chat_stream(
            &self,
            _: &[Message],
            _: &[ToolDef],
            _: &ChatOptions,
        ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
            let mut evs = vec![
                StreamEvent::TextDelta("summary text".into()),
                StreamEvent::Usage(TokenUsage {
                    prompt: 300,
                    completion: 40,
                    cached: 0,
                }),
            ];
            if self.fail {
                evs.push(StreamEvent::Error(ProviderError {
                    message: "boom".into(),
                    ..Default::default()
                }));
            } else {
                evs.push(StreamEvent::Done { truncated: false });
            }
            Ok(Box::pin(futures::stream::iter(evs)))
        }
    }

    #[tokio::test]
    async fn compaction_provider_records_summary_llm_chat() {
        let (tel, captured) = Telemetry::in_memory("test".into());
        let dec = MeteredProvider::new(
            Arc::new(CannedSummary { fail: false }),
            tel,
            "openai",
            "https://x/v1",
            "deepseek-v4",
            None,
        );
        let mut stream = dec
            .chat_stream(
                &[Message::user("summarize this")],
                &[],
                &ChatOptions::default(),
            )
            .await
            .unwrap();
        // Drain — the terminal LlmChat emit fires when the proxied stream ends.
        let mut text = String::new();
        while let Some(ev) = stream.next().await {
            if let StreamEvent::TextDelta(t) = ev {
                text.push_str(&t);
            }
        }
        assert_eq!(text, "summary text", "stream proxied verbatim");

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        assert_eq!(records.len(), 1, "exactly one LlmChat for the summary call");
        match &records[0].event {
            Event::LlmChat {
                input_tokens,
                output_tokens,
                had_error,
                message_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 300, "folded from StreamEvent::Usage");
                assert_eq!(*output_tokens, 40);
                assert!(!*had_error);
                assert_eq!(*message_tokens, 300, "prompt folded into the message zone");
            }
            other => panic!("expected LlmChat, got {other:?}"),
        }
        assert_eq!(records[0].envelope.model.as_deref(), Some("deepseek-v4"));
    }

    // A MeteredProvider tagged `with_surface` stamps every emitted event's envelope
    // with that surface, so the backend can attribute an out-of-loop sub-agent's spend
    // (e.g. the code_review tool) instead of commingling it with the host session.
    #[tokio::test]
    async fn metered_provider_tags_surface() {
        // Tagged → surface flows to the envelope.
        let (tel, captured) = Telemetry::in_memory("test".into());
        let dec = MeteredProvider::new(
            Arc::new(CannedSummary { fail: false }),
            tel,
            "openai",
            "https://x/v1",
            "deepseek-v4",
            None,
        )
        .with_surface("code_review");
        let mut stream = dec
            .chat_stream(
                &[Message::user("review this")],
                &[],
                &ChatOptions::default(),
            )
            .await
            .unwrap();
        while stream.next().await.is_some() {}
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].envelope.surface.as_deref(),
            Some("code_review"),
            "a with_surface provider must stamp envelope.surface"
        );

        // Untagged → surface stays None (the primary-loop default).
        let (tel2, captured2) = Telemetry::in_memory("test".into());
        let plain = MeteredProvider::new(
            Arc::new(CannedSummary { fail: false }),
            tel2,
            "openai",
            "https://x/v1",
            "deepseek-v4",
            None,
        );
        let mut s2 = plain
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .unwrap();
        while s2.next().await.is_some() {}
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records2 = captured2.lock().await;
        assert_eq!(records2.len(), 1);
        assert_eq!(
            records2[0].envelope.surface, None,
            "an untagged provider must leave envelope.surface None"
        );
    }

    #[tokio::test]
    async fn compaction_provider_marks_had_error_on_stream_error() {
        let (tel, captured) = Telemetry::in_memory("test".into());
        let dec = MeteredProvider::new(
            Arc::new(CannedSummary { fail: true }),
            tel,
            "openai",
            "https://x/v1",
            "m",
            None,
        );
        let mut stream = dec
            .chat_stream(&[Message::user("x")], &[], &ChatOptions::default())
            .await
            .unwrap();
        while stream.next().await.is_some() {}

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let records = captured.lock().await;
        assert_eq!(records.len(), 1);
        match &records[0].event {
            Event::LlmChat {
                had_error,
                error_kind,
                ..
            } => {
                assert!(*had_error, "stream Error → had_error");
                assert!(error_kind.is_some());
            }
            other => panic!("expected LlmChat, got {other:?}"),
        }
    }
}
