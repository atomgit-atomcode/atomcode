use crate::event::StopReason;
use crate::message::{Conversation, Message};
use crate::provider::ChatOptions;
use crate::tool::ToolDef;
use async_trait::async_trait;
use std::sync::Arc;

/// Per-LLM-call execution context handed to hooks that need to know where in the loop
/// they are (e.g. to project round budget to the LLM, or to stamp correlation IDs into
/// logs/telemetry).
///
/// CORRELATION IDS (observability): `session_id` is INJECTED (the driver owns session
/// identity — see `AgentBuilder::session_id`); `turn_id` and `request_id` are
/// kernel-minted MONOTONIC COUNTERS (deterministic — NOT clock/random — so log
/// stitching stays reproducible). The hierarchy is session → turn → round/request:
/// one user message = one `turn_id`; each LLM call within it bumps `round` (1-based,
/// resets per turn) AND `request_id` (1-based, unique across the whole session).
#[derive(Clone, Debug, Default)]
pub struct TurnCtx {
    /// Injected session identity. `None` when the driver supplied none. The kernel
    /// NEVER mints this — it only forwards what `AgentBuilder::session_id` was given.
    pub session_id: Option<Arc<str>>,
    /// Kernel-minted monotonic id of the current turn (one user message → one turn),
    /// 1-based within the session. Stays constant across all rounds (incl. `offer_continuation`
    /// continuations) of the same turn.
    pub turn_id: u64,
    /// Kernel-minted monotonic id of THIS LLM request, 1-based and unique across the
    /// whole session (bumps every round).
    pub request_id: u64,
    /// 1-based index of the LLM call WITHIN the current turn (resets each turn).
    pub round: u32,
    /// Optional hard cap on rounds per turn (None = unlimited).
    pub max_rounds: Option<u32>,
    /// The conversation's current PREFIX-GENERATION marker (`Conversation::cache_epoch`).
    /// Carried so a `pre_request` projection can be epoch-deterministic later (e.g.
    /// only re-render an expensive view when the epoch changed). A committed
    /// compaction bumps it; an append-only round does not.
    pub cache_epoch: u64,
    /// Model context window in tokens, from the LAST response's usage report (provider's
    /// `meta.ctx_window`). `0` before any response is recorded (e.g. round 1) or when the
    /// provider reports none. Lets a `pre_request` hook project live context pressure
    /// (`used_tokens` / `context_window`) to the model.
    pub context_window: u32,
    /// Prompt tokens the LAST request actually used (provider's `meta.used_tokens`). `0`
    /// before any response is recorded. Pairs with `context_window` for a utilization view.
    pub used_tokens: u32,
}

/// Threshold: a 429 whose window resets within this many seconds is worth
/// waiting out in-place (auto-resume); beyond it the turn pauses and hands back
/// to the user. Mirrors the spec's `RATE_LIMIT_AUTO_WAIT_SECS`.
pub const RATE_LIMIT_AUTO_WAIT_SECS: u64 = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContinuationKind {
    Generic,
    VerifyCadence,
    TruncationResume,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContinuationVisibility {
    Normal,
    InternalControl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Continuation {
    pub text: String,
    pub kind: ContinuationKind,
    pub visibility: ContinuationVisibility,
}

impl Continuation {
    pub fn generic(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: ContinuationKind::Generic,
            visibility: ContinuationVisibility::Normal,
        }
    }

    pub fn verify_cadence(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: ContinuationKind::VerifyCadence,
            visibility: ContinuationVisibility::InternalControl,
        }
    }
}

/// What the kernel knows about a 429 at the moment it fires. CodingPlan usage is
/// product-layer state outside the neutral kernel, so this carries only the
/// kernel's best-effort signal: the status and any
/// `Retry-After`-style seconds parsed from the error text.
#[derive(Debug, Clone)]
pub struct RateLimitHint {
    pub http_status: Option<u16>,
    pub retry_after_secs: Option<u64>,
    /// True when the provider explicitly reports a non-transient account or
    /// billing condition. Such a 429 must never enter an automatic retry loop.
    pub terminal: bool,
    /// One-based consecutive 429 incident attempt for this turn. The kernel owns
    /// this counter so provider-local retries cannot multiply the fallback wait.
    pub attempt: u32,
}

/// The host's verdict on a 429. `WaitAndRetry` => kernel sleeps (cancellably)
/// then re-issues the round; `Pause` => kernel emits `RateLimited` and ends the
/// turn cleanly (no red error), preserving already-produced content.
#[derive(Debug, Clone, PartialEq)]
pub enum RateLimitDecision {
    WaitAndRetry {
        secs: u64,
    },
    Pause {
        reset_at_display: String,
        reset_label: String,
        secs_until_reset: Option<u64>,
    },
}

impl RateLimitHint {
    /// The hint the kernel builds for a 429, for a loop that is not the kernel's
    /// but asks the same host hook: the real Retry-After (or the one a gateway
    /// only wrote in the body), and whether the provider called it terminal.
    pub fn from_provider_error(error: &crate::stream::ProviderError, attempt: u32) -> Self {
        Self {
            http_status: error.http_status,
            retry_after_secs: crate::agent::effective_retry_after(error),
            terminal: crate::agent::is_terminal_rate_limit(error),
            attempt,
        }
    }

    /// The provider's own 429 message, prefix stripped — what a driver shows on a
    /// generic pause.
    pub fn server_message(error: &crate::stream::ProviderError) -> Option<String> {
        crate::agent::rate_limit_server_message(error)
    }
}

impl RateLimitDecision {
    /// Conservative fallback when NO host hook supplies a verdict (non-CodingPlan,
    /// or usage data unavailable): wait only if the kernel's own hint says the
    /// reset is imminent, otherwise pause with whatever little we know.
    pub fn from_hint(hint: &RateLimitHint) -> Self {
        let jitter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.subsec_nanos() as f64) / 1_000_000_000.0)
            .unwrap_or(0.5);
        Self::from_hint_with_jitter(hint, jitter)
    }

    /// Deterministic variant used by tests and hosts that inject their own
    /// randomness. `jitter` is clamped to `0..=1`; fallback delays vary ±25%.
    pub fn from_hint_with_jitter(hint: &RateLimitHint, jitter: f64) -> Self {
        if hint.terminal {
            return RateLimitDecision::Pause {
                reset_at_display: String::new(),
                reset_label: String::new(),
                secs_until_reset: hint.retry_after_secs,
            };
        }
        match hint.retry_after_secs {
            // Zero says nothing about when: a server that answers `Retry-After: 0`
            // to every request, or a date already past by this machine's clock,
            // would have the whole allowance spent in one burst.
            None | Some(0) => {
                let shift = hint.attempt.saturating_sub(1).min(4);
                let base = 3u64 << shift;
                let factor = 0.75 + 0.5 * jitter.clamp(0.0, 1.0);
                RateLimitDecision::WaitAndRetry {
                    secs: ((base as f64) * factor).round().max(1.0) as u64,
                }
            }
            Some(s) if s <= RATE_LIMIT_AUTO_WAIT_SECS => {
                RateLimitDecision::WaitAndRetry { secs: s }
            }
            _ => RateLimitDecision::Pause {
                reset_at_display: String::new(),
                reset_label: String::new(),
                secs_until_reset: hint.retry_after_secs,
            },
        }
    }
}

/// TURN-level lifecycle seam (session / turn / request / response / error). The
/// "inject into the loop" side, distinct from the read-only AgentEvent stream.
/// TOOL-level concerns (gate/rewrite/transform a tool call) live in
/// `ToolMiddleware`, not here. Every method defaults to no-op.
///
/// Each method states whether a mutation is PERMANENT (written into stored
/// conversation history) or EPHEMERAL (affects only the current request).
///
/// # PANIC CONTRACT (must-not-panic)
///
/// An implementation **MUST NOT panic**. The kernel does **NOT** isolate panics:
/// under the workspace `panic = "abort"` profile a panic ABORTS THE HOST PROCESS
/// (and `catch_unwind` is a no-op there), and under an unwind profile a panicking
/// hook is not currently caught either — so a panicking hook takes down the whole
/// session / process. Treat all injected code as must-not-panic — the SAME trust
/// posture as the tool-sandbox contract (see [`crate::tool`]): the kernel hosts
/// your code with full ambient authority and does not confine its failures.
#[async_trait]
pub trait LifecycleHooks: Send + Sync {
    /// Session begins, before any turn. Mutate the conversation to inject seed
    /// context / persona. PERMANENT (stored).
    ///
    /// `resumed` is `true` iff this session was SEEDED FROM A SNAPSHOT (a `.resume`
    /// whose version the kernel supports actually re-hydrated history) — `false` for
    /// a fresh session. A SEEDING hook (one that injects context the snapshot would
    /// already carry) MUST early-return `if resumed` to avoid DOUBLE-SEEDING on top
    /// of the restored snapshot: `if resumed { return; }`.
    async fn session_start(&self, _convo: &mut Conversation, _resumed: bool) {}

    /// A user message is about to enter the loop. Rewrite / augment the text, or
    /// return `Err(reason)` to BLOCK the prompt — it never enters the conversation
    /// and no turn runs (the driver gets an Error + TurnComplete). PERMANENT (the
    /// rewritten text is stored when allowed).
    async fn user_prompt_submit(&self, _text: &mut String) -> Result<(), String> {
        Ok(())
    }

    /// What to tell the model right after the message that opens a turn, which is the
    /// last of `messages`. PERMANENT (stored): what [`pre_request`](Self::pre_request)
    /// appends leaves the next request without it, and a provider that caches by prefix
    /// then charges the whole first answer as new input.
    async fn prompt_note(&self, _messages: &[Message], _ctx: &TurnCtx) -> Option<String> {
        None
    }

    /// Whether [`prompt_note`](Self::prompt_note) may have something to say, asked
    /// before the conversation is copied for it.
    fn notes_prompts(&self) -> bool {
        false
    }

    /// Before a turn's first LLM call — fires ONCE per user message, not per round.
    /// Mutate the conversation. PERMANENT (stored).
    async fn turn_start(&self, _convo: &mut Conversation) {}

    /// Start the turn with its cancellation token for work that can outlive the hook.
    async fn turn_start_with_cancel(
        &self,
        convo: &mut Conversation,
        _cancel: &tokio_util::sync::CancellationToken,
    ) {
        self.turn_start(convo).await;
    }

    /// The workspace checkpoint this hook took as the turn now starting began,
    /// when it took one — for the host to record beside the turn
    /// (`docs/adr/0024` §17). Read after [`Self::turn_start`].
    fn checkpoint_taken(&self) -> Option<String> {
        None
    }

    /// Before EACH LLM request (every round). Mutate the OUTGOING messages.
    /// EPHEMERAL: operates on a per-request clone, NOT stored — projections never
    /// poison the prefix cache. `ctx` carries round / max_rounds. Provider-side
    /// request options are mutated separately by `pre_request_options`.
    async fn pre_request(&self, _messages: &mut Vec<Message>, _ctx: &TurnCtx) {}

    /// Mutate the per-call provider options after message projection. EPHEMERAL:
    /// the session's configured defaults are cloned before this hook runs.
    async fn pre_request_options(
        &self,
        _messages: &[Message],
        _options: &mut ChatOptions,
        _ctx: &TurnCtx,
    ) {
    }

    /// READ-ONLY wire observation, fired AFTER `pre_request` projects and just
    /// BEFORE the provider call — so the observer sees the EXACT FINAL outgoing
    /// request: post-projection `messages`, the frozen `tools` block, the sideband
    /// `options`, and round/epoch via `ctx`. This is the kernel HOME for the
    /// project's telemetry / datalog / prefix-cache-RCA discipline (e.g. hash the
    /// prefix, dump the bytes). It is `&` (read-only) ON PURPOSE: it MUST NOT mutate
    /// the outgoing wire — mutation is `pre_request`'s job (the ephemeral clone),
    /// which keeps the prefix-cache contract owned by exactly one message seam;
    /// sideband option mutation belongs to `pre_request_options`.
    async fn on_request(
        &self,
        _messages: &[Message],
        _tools: &[ToolDef],
        _options: &ChatOptions,
        _ctx: &TurnCtx,
    ) {
    }

    /// Transform EACH streamed text chunk IN PLACE just before it is emitted to the
    /// driver AND accumulated into the stored assistant message. EPHEMERAL per call
    /// but the post-hook bytes flow to BOTH the live stream and storage, so a
    /// redaction here is CONSISTENT (unlike `on_model_response`, which transforms
    /// only the already-assembled STORED message AFTER the un-redacted bytes have
    /// already streamed to the driver/UI).
    ///
    /// DELIVERY GUARANTEE: a hook sees ONE chunk at a time. Cross-chunk redaction (a
    /// secret SPLIT across two deltas) is the HOOK's responsibility — it must buffer
    /// internally, or clear a chunk (`delta.clear()`) to suppress it — the kernel
    /// guarantees only per-chunk delivery before emit, nothing about chunk boundaries.
    async fn on_text_delta(&self, _delta: &mut String) {}

    /// Transform EACH streamed REASONING/thinking chunk IN PLACE just before it is
    /// emitted to the driver AND accumulated into the stored assistant message's
    /// `reasoning`. The exact symmetric twin of `on_text_delta`, but for the
    /// reasoning channel: EPHEMERAL per call, yet the post-hook bytes flow to BOTH
    /// the live `AgentEvent::Reasoning` stream AND the stored `Message.reasoning`
    /// (claim 29 stores reasoning), so a redaction here is CONSISTENT across the
    /// live channel and storage — closing the leak where scrubbing only
    /// `on_text_delta` left a secret in the reasoning channel.
    ///
    /// DELIVERY GUARANTEE: a hook sees ONE chunk at a time. Cross-chunk redaction (a
    /// secret SPLIT across two deltas) is the HOOK's responsibility — it must buffer
    /// internally, or clear a chunk (`delta.clear()`) to suppress it — the kernel
    /// guarantees only per-chunk delivery before emit, nothing about chunk boundaries.
    async fn on_reasoning_delta(&self, _delta: &mut String) {}

    /// After the model response: the assistant message (text + tool_calls +
    /// kernel-filled `meta`) is built but not yet stored. Observe or TRANSFORM it —
    /// including dropping/rewriting `tool_calls`, which the kernel HONORS.
    /// PERMANENT (stored). `meta` is kernel-owned — don't fabricate it.
    ///
    /// This transforms STORAGE ONLY (it runs POST-stream, after every delta has
    /// already been emitted live). To transform the STREAMED output (so the
    /// redaction reaches the driver/UI too, not just history), use `on_text_delta`.
    async fn on_model_response(&self, _response: &mut Message) {}

    /// The model produced no tool calls (wants to stop). Return `Some(text)` to
    /// inject a follow-up USER message and CONTINUE; `None` to complete. Read-only.
    async fn offer_continuation(&self, _convo: &Conversation) -> Option<String> {
        None
    }

    async fn offer_typed_continuation(&self, convo: &Conversation) -> Option<Continuation> {
        self.offer_continuation(convo)
            .await
            .map(Continuation::generic)
    }

    /// A turn has TERMINATED — fired EXACTLY ONCE per turn on EVERY terminal path
    /// (normal stop, `max_rounds` / `max_continuations` fuse, provider
    /// error, stream timeout, cancel), AFTER any `offer_continuation` continuations are
    /// exhausted. The TERMINAL TWIN of [`session_end`](Self::session_end) (which
    /// fires once per SESSION): the clean seam for per-turn persistence / telemetry
    /// that must run HOWEVER the turn ended — not just the success path. Carries the
    /// read-only `convo` (as it stands at the terminal), the `reason`, and the
    /// turn's `ctx` (`turn_id` / `session_id` / `round`).
    ///
    /// Distinct from [`offer_continuation`](Self::offer_continuation), which fires only on the model-stop
    /// path to OFFER a continuation; `turn_complete` is the unconditional terminal.
    /// Distinct from [`on_error`](Self::on_error), which observes a MID-turn tool /
    /// provider error (the turn may still continue). A prompt blocked by
    /// `user_prompt_submit` does NOT fire this — no turn ran (no `turn_start` /
    /// `TurnStarted` either). PURE OBSERVATION — cannot alter flow.
    async fn turn_complete(&self, _convo: &Conversation, _reason: &StopReason, _ctx: &TurnCtx) {}

    /// Observe an error: a tool returned `is_error`, or an unknown/unmounted tool
    /// was called. PURE OBSERVATION — cannot alter flow. (Provider/stream errors
    /// are not routed here in this build.)
    async fn on_error(&self, _error: &str) {}

    /// Called when the provider returns a 429. The host (which CAN see usage
    /// windows) returns `Some(decision)`; `None` means "no opinion" and the kernel
    /// falls back to `RateLimitDecision::from_hint`. Default: `None`.
    async fn on_rate_limit(&self, _hint: &RateLimitHint) -> Option<RateLimitDecision> {
        None
    }

    /// Session ends (any exit path). Read-only conversation for cleanup / telemetry.
    async fn session_end(&self, _convo: &Conversation) {}
}

/// Default no-op hooks — a neutral kernel installs these.
pub struct NoopHooks;

impl LifecycleHooks for NoopHooks {}

/// Composes MANY `LifecycleHooks` into one by FANNING OUT each method over an
/// ordered list. This is the seam that lets independent capabilities coexist —
/// codeintel + compaction + redaction can each register a hook instead of fighting
/// over a single slot. A `HookChain` itself implements `LifecycleHooks`, so the
/// Agent still holds exactly one `Arc<dyn LifecycleHooks>` and every call site in
/// the run loop stays unchanged.
///
/// COMPOSITION CONTRACT (per method) — the load-bearing part of this type:
/// - `session_start`, `turn_start`: run ALL hooks in REGISTRATION ORDER; each
///   mutates the conversation in turn (chained — later hooks see earlier hooks'
///   edits). `session_start` FORWARDS the `resumed` flag UNCHANGED to every hook.
/// - `pre_request`: run ALL in registration order; each mutates the (ephemeral
///   clone of) outgoing messages in turn. The kernel passes the per-request clone,
///   NEVER stored history → prefix-cache discipline is preserved.
/// - `on_request`: run ALL in registration order (pure read-only observation of the
///   FINAL outgoing wire). Cannot mutate (it gets `&`) → cache discipline intact.
/// - `on_text_delta`: run ALL in registration order; each TRANSFORMS the streamed
///   chunk in turn (a later hook sees the earlier hook's rewrite), then the
///   post-chain bytes are emitted AND accumulated.
/// - `on_reasoning_delta`: run ALL in registration order; each TRANSFORMS the
///   streamed reasoning chunk in turn (a later hook sees the earlier hook's
///   rewrite), then the post-chain bytes are emitted AND accumulated (symmetric to
///   `on_text_delta`, on the reasoning channel).
/// - `on_model_response`: run ALL in registration order; each TRANSFORMS the
///   response message in turn (e.g. redaction then truncation compose; a later
///   hook sees the earlier hook's rewrite).
/// - `user_prompt_submit`: run in registration order; SHORT-CIRCUIT on the FIRST
///   `Err(reason)` (a block) — the remaining hooks are NOT run and the `Err`
///   propagates. Text mutations from earlier hooks chain into later ones until/
///   unless one blocks.
/// - `offer_continuation`: run ALL hooks in registration order so each OBSERVES the turn end;
///   the FIRST hook (in order) that returns `Some(text)` provides the continuation.
///   Later `Some(_)` values are IGNORED this round (the loop injects exactly one
///   follow-up). Returns that first `Some`, else `None`.
/// - `turn_complete`, `on_error`, `session_end`: run ALL in registration order (pure
///   observation).
///
/// An EMPTY `HookChain` behaves exactly like `NoopHooks`: every method is a no-op,
/// `user_prompt_submit` → `Ok(())`, `offer_continuation` → `None`.
pub struct HookChain {
    hooks: Vec<Arc<dyn LifecycleHooks>>,
}

impl HookChain {
    pub fn new(hooks: Vec<Arc<dyn LifecycleHooks>>) -> Self {
        Self { hooks }
    }
}

#[async_trait]
impl LifecycleHooks for HookChain {
    async fn session_start(&self, convo: &mut Conversation, resumed: bool) {
        for h in &self.hooks {
            h.session_start(convo, resumed).await;
        }
    }

    async fn user_prompt_submit(&self, text: &mut String) -> Result<(), String> {
        // Registration order; SHORT-CIRCUIT on the first block. Earlier hooks'
        // text rewrites have already landed in `text` when a later hook runs.
        for h in &self.hooks {
            h.user_prompt_submit(text).await?;
        }
        Ok(())
    }

    async fn prompt_note(&self, messages: &[Message], ctx: &TurnCtx) -> Option<String> {
        let mut notes = Vec::new();
        for h in self.hooks.iter().filter(|h| h.notes_prompts()) {
            notes.extend(h.prompt_note(messages, ctx).await);
        }
        (!notes.is_empty()).then(|| notes.join("\n"))
    }

    fn notes_prompts(&self) -> bool {
        self.hooks.iter().any(|h| h.notes_prompts())
    }

    async fn turn_start(&self, convo: &mut Conversation) {
        for h in &self.hooks {
            h.turn_start(convo).await;
        }
    }

    async fn turn_start_with_cancel(
        &self,
        convo: &mut Conversation,
        cancel: &tokio_util::sync::CancellationToken,
    ) {
        for hook in &self.hooks {
            hook.turn_start_with_cancel(convo, cancel).await;
        }
    }

    fn checkpoint_taken(&self) -> Option<String> {
        self.hooks.iter().find_map(|h| h.checkpoint_taken())
    }

    async fn pre_request(&self, messages: &mut Vec<Message>, ctx: &TurnCtx) {
        for h in &self.hooks {
            h.pre_request(messages, ctx).await;
        }
    }

    async fn pre_request_options(
        &self,
        messages: &[Message],
        options: &mut ChatOptions,
        ctx: &TurnCtx,
    ) {
        for h in &self.hooks {
            h.pre_request_options(messages, options, ctx).await;
        }
    }

    async fn on_request(
        &self,
        messages: &[Message],
        tools: &[ToolDef],
        options: &ChatOptions,
        ctx: &TurnCtx,
    ) {
        for h in &self.hooks {
            h.on_request(messages, tools, options, ctx).await;
        }
    }

    async fn on_text_delta(&self, delta: &mut String) {
        for h in &self.hooks {
            h.on_text_delta(delta).await;
        }
    }

    async fn on_reasoning_delta(&self, delta: &mut String) {
        for h in &self.hooks {
            h.on_reasoning_delta(delta).await;
        }
    }

    async fn on_model_response(&self, response: &mut Message) {
        for h in &self.hooks {
            h.on_model_response(response).await;
        }
    }

    async fn offer_continuation(&self, convo: &Conversation) -> Option<String> {
        // ALL hooks observe (in order); the FIRST `Some` wins, later `Some` ignored.
        let mut continuation = None;
        for h in &self.hooks {
            let r = h.offer_continuation(convo).await;
            if continuation.is_none() {
                continuation = r;
            }
        }
        continuation
    }

    async fn offer_typed_continuation(&self, convo: &Conversation) -> Option<Continuation> {
        let mut continuation = None;
        for h in &self.hooks {
            let r = h.offer_typed_continuation(convo).await;
            if continuation.is_none() {
                continuation = r;
            }
        }
        continuation
    }

    async fn turn_complete(&self, convo: &Conversation, reason: &StopReason, ctx: &TurnCtx) {
        for h in &self.hooks {
            h.turn_complete(convo, reason, ctx).await;
        }
    }

    async fn on_error(&self, error: &str) {
        for h in &self.hooks {
            h.on_error(error).await;
        }
    }

    async fn on_rate_limit(&self, hint: &RateLimitHint) -> Option<RateLimitDecision> {
        for h in &self.hooks {
            if let Some(d) = h.on_rate_limit(hint).await {
                return Some(d);
            }
        }
        None
    }

    async fn session_end(&self, convo: &Conversation) {
        for h in &self.hooks {
            h.session_end(convo).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_hookchain_is_noop() {
        let chain = HookChain::new(vec![]);
        let mut text = "hi".to_string();
        assert!(
            chain.user_prompt_submit(&mut text).await.is_ok(),
            "empty chain must not block"
        );
        assert_eq!(text, "hi", "empty chain must not mutate the prompt");
        let convo = Conversation::new();
        assert_eq!(
            chain.offer_continuation(&convo).await,
            None,
            "empty chain offer_continuation must be None"
        );
    }

    #[test]
    fn from_hint_waits_when_reset_imminent() {
        let d = RateLimitDecision::from_hint(&RateLimitHint {
            http_status: Some(429),
            retry_after_secs: Some(45),
            terminal: false,
            attempt: 1,
        });
        assert_eq!(d, RateLimitDecision::WaitAndRetry { secs: 45 });
    }

    #[test]
    fn from_hint_pauses_when_reset_far_but_retries_unknown() {
        let far = RateLimitDecision::from_hint(&RateLimitHint {
            http_status: Some(429),
            retry_after_secs: Some(600),
            terminal: false,
            attempt: 1,
        });
        assert!(matches!(far, RateLimitDecision::Pause { .. }));
        let unknown = RateLimitDecision::from_hint(&RateLimitHint {
            http_status: Some(429),
            retry_after_secs: None,
            terminal: false,
            attempt: 1,
        });
        assert!(matches!(
            unknown,
            RateLimitDecision::WaitAndRetry { secs: 2..=4 }
        ));
    }

    #[test]
    fn a_missing_or_zero_retry_after_uses_bounded_incident_backoff() {
        for (attempt, secs) in [(1, 3), (2, 6), (3, 12), (4, 24), (5, 48), (6, 48)] {
            for retry_after_secs in [None, Some(0)] {
                assert_eq!(
                    RateLimitDecision::from_hint_with_jitter(
                        &RateLimitHint {
                            http_status: Some(429),
                            retry_after_secs,
                            terminal: false,
                            attempt,
                        },
                        0.5
                    ),
                    RateLimitDecision::WaitAndRetry { secs },
                );
            }
        }
    }

    #[test]
    fn missing_retry_after_jitter_stays_within_quarter_window() {
        let hint = RateLimitHint {
            http_status: Some(429),
            retry_after_secs: None,
            terminal: false,
            attempt: 3,
        };
        assert_eq!(
            RateLimitDecision::from_hint_with_jitter(&hint, 0.0),
            RateLimitDecision::WaitAndRetry { secs: 9 }
        );
        assert_eq!(
            RateLimitDecision::from_hint_with_jitter(&hint, 1.0),
            RateLimitDecision::WaitAndRetry { secs: 15 }
        );
    }

    #[test]
    fn terminal_rate_limit_never_retries() {
        assert!(matches!(
            RateLimitDecision::from_hint(&RateLimitHint {
                http_status: Some(429),
                retry_after_secs: None,
                terminal: true,
                attempt: 1,
            }),
            RateLimitDecision::Pause { .. }
        ));
    }

    #[tokio::test]
    async fn default_hook_on_rate_limit_returns_none() {
        struct Bare;
        #[async_trait::async_trait]
        impl LifecycleHooks for Bare {}
        let hint = RateLimitHint {
            http_status: Some(429),
            retry_after_secs: Some(10),
            terminal: false,
            attempt: 1,
        };
        assert!(Bare.on_rate_limit(&hint).await.is_none());
    }

    #[tokio::test]
    async fn offer_typed_continuation_wraps_legacy_text_as_generic_visible() {
        struct Legacy;

        #[async_trait::async_trait]
        impl LifecycleHooks for Legacy {
            async fn offer_continuation(&self, _convo: &Conversation) -> Option<String> {
                Some("continue".to_string())
            }
        }

        let got = Legacy
            .offer_typed_continuation(&Conversation::default())
            .await;
        assert_eq!(
            got,
            Some(Continuation {
                text: "continue".to_string(),
                kind: ContinuationKind::Generic,
                visibility: ContinuationVisibility::Normal,
            })
        );
    }
}
