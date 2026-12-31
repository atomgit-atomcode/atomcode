//! Recovery policies: what to do when a model request fails in a way that
//! trying again *differently* would fix.
//!
//! Each is a listener on `agent/request`, and each knows exactly one failure
//! mode. They stack in a fixed order because the order is load-bearing:
//!
//! ```text
//! rate-limit  →  overflow  →  retry  →  [ the provider ]
//!  waits out      compacts     backs off
//! ```
//!
//! A rate limit must be handled outermost: waiting is the only thing that helps,
//! and compacting or backing off underneath it just burns the budget faster.
//! Overflow must be handled before a plain retry, because retrying an
//! over-window prompt unchanged is guaranteed to fail the same way.

use atomcode_config::i18n::{t, Msg};
use std::sync::Arc;

mod progress;
pub(crate) use progress::Progress;
use std::time::Duration;

use async_trait::async_trait;
use atomcode_kernel::message::{CompactTrigger, Message};
use atomcode_plexus::{Context, Next, Plugin, Waterfall};
use serde::Deserialize;
use serde_json::Value;

use crate::events::{AgentRequest, ModelRequest, ModelResponse, RequestError};
use crate::seams::{CompactionAsk, CompactionSvc, LlmSvc, SessionSvc};
use crate::session::{NoticeKind, SessionEvent};

fn parse<T: for<'de> Deserialize<'de> + Default>(config: &Value) -> Result<T, String> {
    if config.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))
}

/// Charge one existing recovery handler's whole wait to the logical request.
/// A missing retry row retains the standalone handler's historical behavior.
/// No mutex is held across sleep; cancellation drops the request and its budget.
pub fn reserve_recovery_wait(
    req: &ModelRequest,
    wait: Duration,
    reason: &str,
) -> Result<(), String> {
    let Some(budget) = &req.options.request_recovery else {
        return Ok(());
    };
    match budget.reserve_wait(wait) {
        Ok(state) => {
            tracing::info!(
                turn = req.turn,
                round = req.round,
                reason,
                attempts = state.attempts,
                max_attempts = state.max_attempts,
                wait_ms = wait.as_millis() as u64,
                reserved_wait_ms = state.reserved_wait.as_millis() as u64,
                max_wait_ms = state.max_wait.as_millis() as u64,
                "shared request recovery scheduled"
            );
            Ok(())
        }
        Err(limit) => {
            tracing::warn!(turn = req.turn, round = req.round, reason,
                attempts = limit.snapshot.attempts, max_attempts = limit.snapshot.max_attempts,
                reserved_wait_ms = limit.snapshot.reserved_wait.as_millis() as u64,
                max_wait_ms = limit.snapshot.max_wait.as_millis() as u64,
                requested_wait_ms = wait.as_millis() as u64,
                limit = ?limit.limit, "shared request recovery exhausted");
            Err(limit.to_string())
        }
    }
}

// ---- rate limiting ------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RateLimitRow {
    /// How many times to wait out a 429 before giving the turn back.
    #[serde(default = "default_waits")]
    max_waits: u32,
    /// A 429 whose window resets further out than this is not worth blocking
    /// on: the turn ends and the caller decides when to come back.
    #[serde(default = "default_ceiling")]
    max_wait_secs: u64,
    /// Used when the response carried no `Retry-After`.
    #[serde(default = "default_fallback")]
    fallback_secs: u64,
}

impl Default for RateLimitRow {
    fn default() -> Self {
        Self {
            max_waits: default_waits(),
            max_wait_secs: default_ceiling(),
            fallback_secs: default_fallback(),
        }
    }
}

fn default_waits() -> u32 {
    5
}

/// Beyond two minutes, waiting stops being self-healing and starts being a
/// hang. Mirrors the kernel's `RATE_LIMIT_AUTO_WAIT_SECS`.
fn default_ceiling() -> u64 {
    120
}

fn default_fallback() -> u64 {
    5
}

/// Tell a person, through the log.
///
/// Not `eprintln!`: in a full-screen UI stderr corrupts the display it was
/// meant to inform, and a state that only exists on stderr cannot be rendered
/// by a panel, replayed on resume, or constructed in a test.
pub(super) fn notice(ctx: &Context, notice: crate::session::NoticeKind, detail: String) {
    notice_with(ctx, notice, detail, None);
}

/// [`notice`], with where a retry stands when it is one.
pub(super) fn notice_with(
    ctx: &Context,
    notice: crate::session::NoticeKind,
    detail: String,
    retry: Option<crate::session::RetryAttempt>,
) {
    if let Some(session) = crate::agent::scoped(ctx).service::<SessionSvc>() {
        crate::session::commit(
            ctx,
            &session,
            crate::session::SessionEvent::Notice {
                turn: session.current_turn(),
                notice,
                detail,
                retry,
            },
        );
    }
}

/// Tell a person once, without recording it in the session log
/// ([`crate::seams::AgentNoticeSink`]). Dropped when nobody is there to see it.
pub(super) fn hint(ctx: &Context, session: &str, detail: String) {
    if let Some(sink) = crate::agent::scoped(ctx).service::<crate::seams::AgentNoticeSinkSvc>() {
        sink.hint(session, detail);
    }
}

struct RateLimit {
    ctx: Context,
    max_waits: u32,
    max_wait: Duration,
    fallback: Duration,
}

#[async_trait]
impl Waterfall<AgentRequest> for RateLimit {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        let mut waits = 0;
        loop {
            match next.run(req).await {
                Ok(response) => return Ok(response),
                Err(error) if error.is_rate_limited() && waits < self.max_waits => {
                    // A real `Retry-After` is authoritative; a guess is only a
                    // fallback. Waiting less than the server asked for is how a
                    // client gets its limit extended. Zero names no time at
                    // all, and would burn every wait at once.
                    let wait = error
                        .retry_after
                        .filter(|wait| !wait.is_zero())
                        .unwrap_or(self.fallback);
                    if wait > self.max_wait {
                        // The window resets further out than this turn should
                        // block for. Hand it back rather than hang.
                        return Err(RequestError {
                            message: format!(
                                "{} (resets in {}s — longer than this harness waits)",
                                error.message,
                                wait.as_secs()
                            ),
                            ..error
                        });
                    }
                    if let Err(why) = reserve_recovery_wait(req, wait, "rate_limit") {
                        return Err(RequestError {
                            message: format!("{} ({why})", error.message),
                            ..error
                        });
                    }
                    waits += 1;
                    notice_with(
                        &self.ctx,
                        NoticeKind::RateLimited,
                        format!(
                            "rate limited; waiting {}s ({waits}/{})",
                            wait.as_secs(),
                            self.max_waits
                        ),
                        Some(crate::session::RetryAttempt {
                            attempt: waits,
                            max_attempts: self.max_waits,
                            backoff_secs: wait.as_secs(),
                        }),
                    );
                    tokio::time::sleep(wait).await;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

pub struct RateLimitPlugin;

#[async_trait]
impl Plugin for RateLimitPlugin {
    fn name(&self) -> &'static str {
        "llm-rate-limit"
    }
    fn description(&self) -> &'static str {
        "wait out a 429, honouring a real Retry-After"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: RateLimitRow = parse(config)?;
        // Prepended: waiting has to happen outside every other recovery, or
        // they each burn an attempt against a limit that has not lifted.
        let _ = ctx.on_waterfall::<AgentRequest>(
            Arc::new(RateLimit {
                ctx: ctx.clone(),
                max_waits: row.max_waits,
                max_wait: Duration::from_secs(row.max_wait_secs),
                fallback: Duration::from_secs(row.fallback_secs),
            }),
            true,
        );
        Ok(())
    }
}

// ---- context overflow ---------------------------------------------------

#[derive(Debug, Deserialize)]
struct OverflowRow {
    /// Compact-and-retry passes before surfacing the overflow. Each pass cuts
    /// more, so a bounded ladder either fits or proves it cannot.
    #[serde(default = "default_attempts")]
    max_attempts: u32,
}

impl Default for OverflowRow {
    fn default() -> Self {
        Self {
            max_attempts: default_attempts(),
        }
    }
}

fn default_attempts() -> u32 {
    3
}

/// The next step a person can actually take when every safe compaction rung
/// has been exhausted and the request still does not fit.
const OVERFLOW_RECOVERY_STEPS: &str =
    "Run /compact to summarize earlier turns, clear or start a new session, or switch to a model with a larger context window before retrying.";

/// Compact and retry when the history no longer fits.
///
/// Distinct from the threshold-driven compaction, which acts on *measured*
/// pressure from the last request. This one acts on the request about to go
/// out: before sending, when its estimate is already past what the model can
/// take — a gateway that answers an over-window request with an empty success
/// never says it overflowed — and after, on the provider's own verdict, the
/// only signal that is never wrong.
///
/// A request that does not fit is first offered the summary the threshold would
/// have asked for: with a large output reserve, or one large tool result, the
/// input line is reached before the threshold is, and folding tool output is
/// what the model loses most by.
///
/// Each pass asks the compaction strategy at the next rung of its ladder. A rung
/// with nothing to do costs an attempt and no request: resending unchanged
/// history is guaranteed to fail the same way.
struct OverflowLadder {
    ctx: Context,
    max_attempts: u32,
}

/// Before a turn is given up, a summary that failed at least this long ago is
/// asked for once more.
const LAST_CHANCE_SUMMARY_AGE: Duration = Duration::from_secs(60);

impl OverflowLadder {
    /// What the session's messages may take of `window`, exclusive: reprojection
    /// restores the non-synthetic system prefix outside the session, and a fold
    /// invalidates the measured prompt anchor.
    fn history_limit(&self, req: &ModelRequest, window: u32) -> Option<u32> {
        (window > 0).then(|| {
            let prefix = req
                .messages
                .iter()
                .take_while(|m| m.role == atomcode_kernel::message::Role::System && !m.synthetic)
                .fold(0u32, |sum, m| sum.saturating_add(m.estimate_tokens()));
            atomcode_kernel::agent::effective_input_limit(window, self.output_reserve(req))
                .saturating_sub(prefix)
        })
    }

    /// The completion `req` asks for: its own cap, or the one its adapter sends
    /// in place of none.
    fn output_reserve(&self, req: &ModelRequest) -> Option<u32> {
        req.options.max_tokens.or_else(|| {
            crate::agent::scoped(&self.ctx)
                .service::<LlmSvc>()
                .and_then(|p| p.default_max_output_tokens())
        })
    }

    /// Have the older conversation summarized before any tool output is given up
    /// for a request that would not fit. Does nothing when no summary would be
    /// written, or would shed too little. True when the history changed.
    async fn summarize_first(&self, req: &mut ModelRequest, window: u32) -> bool {
        let scoped = crate::agent::scoped(&self.ctx);
        let (Some(session), Some(compaction), Some(provider)) = (
            scoped.service::<SessionSvc>(),
            self.ctx.service::<CompactionSvc>(),
            scoped.service::<LlmSvc>(),
        ) else {
            return false;
        };
        // A failing summarizer is not asked again on every request of its turn.
        if session.failed_summary().is_some() {
            return false;
        }
        let used_tokens = u32::try_from(self.projected(&req.messages)).unwrap_or(u32::MAX);
        let ask = CompactionAsk {
            history_limit: self.history_limit(req, window),
            trigger: CompactTrigger::Auto {
                utilization: used_tokens as f32 / window as f32,
            },
            window: provider.compaction_window(),
            used_tokens,
        };
        if !compaction.calls_model(&session, &ask) {
            return false;
        }
        notice(
            &self.ctx,
            NoticeKind::Compacting,
            t(Msg::CompactingHistory).into_owned(),
        );
        let result = compaction.compact_attempt(&session, &ask).await;
        match (result.decision, result.diagnostic) {
            (Some(decision), _) => {
                crate::session::apply_compaction(&self.ctx, &session, decision);
                super::loop_policy::reproject(req, &session);
                true
            }
            (None, Some(reason)) => {
                super::loop_policy::degraded_notice(&self.ctx, &session, reason);
                false
            }
            (None, None) => false,
        }
    }

    /// Climb until a rung commits something, or say why nothing can.
    async fn shrink(
        &self,
        req: &mut ModelRequest,
        attempt: &mut u32,
        diagnostic: &mut Option<atomcode_kernel::message::CompactionDiagnostic>,
        what: &str,
        refused: bool,
    ) -> Result<(), String> {
        let (Some(session), Some(compaction)) = (
            crate::agent::scoped(&self.ctx).service::<SessionSvc>(),
            self.ctx.service::<CompactionSvc>(),
        ) else {
            return Err(format!(
                "no compaction provider is mounted, so this cannot recover; {}; {OVERFLOW_RECOVERY_STEPS}",
                self.request_sizes(req)
            ));
        };
        let window = crate::agent::scoped(&self.ctx)
            .service::<crate::seams::LlmSvc>()
            .map(|p| p.context_window())
            .unwrap_or(0);
        let history_limit = self.history_limit(req, window);
        let used_tokens = session.last_prompt_tokens();
        while *attempt < self.max_attempts
            || (self.max_attempts > 2 && session.release_failed_summary(LAST_CHANCE_SUMMARY_AGE))
        {
            *attempt = (*attempt).min(self.max_attempts - 1);
            // A provider that refused every earlier rung has shown the size
            // estimates wrong; its last rung keeps nothing back on their word.
            let rung = if refused && *attempt >= 2 {
                *attempt + 1
            } else {
                *attempt
            };
            let ask = CompactionAsk {
                history_limit,
                trigger: CompactTrigger::Overflow {
                    attempt: u8::try_from(rung).unwrap_or(u8::MAX),
                },
                window,
                used_tokens,
            };
            *attempt += 1;
            if compaction.calls_model(&session, &ask) {
                notice(
                    &self.ctx,
                    NoticeKind::Compacting,
                    t(Msg::CompactingHistory).into_owned(),
                );
            }
            let result = compaction.compact_attempt(&session, &ask).await;
            *diagnostic = result.diagnostic.or(*diagnostic);
            if let Some(decision) = result.decision {
                if decision.through != 0 {
                    // A completed summary supersedes an earlier failed one;
                    // tool-only savings do not prove the summarizer recovered.
                    *diagnostic = result.diagnostic;
                }
                let action = if decision.through == 0 {
                    t(Msg::OverflowToolOutputReduced)
                } else if result.diagnostic
                    == Some(atomcode_kernel::message::CompactionDiagnostic::SummaryIncomplete)
                {
                    t(Msg::OverflowPartialExcerpts)
                } else {
                    t(Msg::OverflowSummaryDone)
                };
                let before = self.projected(&req.messages);
                crate::session::apply_compaction(&self.ctx, &session, decision);
                super::loop_policy::reproject(req, &session);
                // Part of the conversation is now excerpts rather than a
                // summary: said to the person. Everything else the ladder does
                // is on record only.
                if result.diagnostic
                    == Some(atomcode_kernel::message::CompactionDiagnostic::SummaryIncomplete)
                    && action == t(Msg::OverflowPartialExcerpts)
                {
                    notice(
                        &self.ctx,
                        NoticeKind::CompactionDegraded,
                        t(Msg::OverflowKeptExcerpts).into_owned(),
                    );
                }
                notice(
                    &self.ctx,
                    NoticeKind::OverflowCompacted,
                    t(Msg::OverflowReduced {
                        what,
                        action: &action,
                        before,
                        after: self.projected(&req.messages),
                        step: *attempt,
                        max: self.max_attempts,
                    })
                    .into_owned(),
                );
                return Ok(());
            }
        }
        let why = match *diagnostic {
            Some(atomcode_kernel::message::CompactionDiagnostic::SummaryFailed) => {
                "AI summary failed or returned invalid/incomplete content"
            }
            Some(atomcode_kernel::message::CompactionDiagnostic::SummaryTimedOut) => {
                "AI summary first-response or idle timeout"
            }
            Some(atomcode_kernel::message::CompactionDiagnostic::SummaryContextExceeded) => {
                "AI summary input cannot fit the model window"
            }
            Some(atomcode_kernel::message::CompactionDiagnostic::SummaryIncomplete) => {
                "AI summary was empty, truncated, or incomplete"
            }
            Some(atomcode_kernel::message::CompactionDiagnostic::SummaryRequestFailed) => {
                "AI summary request failed after bounded retries"
            }
            Some(atomcode_kernel::message::CompactionDiagnostic::SummaryAuthenticationFailed) => {
                "AI summary authentication or access denied; check credentials and model access"
            }
            Some(atomcode_kernel::message::CompactionDiagnostic::SummaryRequestRejected) => {
                "AI summary request rejected; check model, parameters and service restrictions"
            }
            Some(atomcode_kernel::message::CompactionDiagnostic::SummaryRateLimited) => {
                "AI summary rate limited; wait before retrying"
            }
            Some(atomcode_kernel::message::CompactionDiagnostic::NotSmaller) => {
                "compaction did not reduce context"
            }
            None => "no further safe reduction is available",
        };
        Err(format!(
            "{why}; {}; {OVERFLOW_RECOVERY_STEPS}",
            self.request_sizes(req)
        ))
    }

    fn request_sizes(&self, req: &ModelRequest) -> String {
        let provider = crate::agent::scoped(&self.ctx).service::<crate::seams::LlmSvc>();
        let model = provider
            .as_ref()
            .map(|p| p.model_name())
            .unwrap_or("unknown");
        let window = provider.as_ref().map(|p| p.context_window()).unwrap_or(0);
        let limit = atomcode_kernel::agent::effective_input_limit(window, self.output_reserve(req));
        let output = self
            .output_reserve(req)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "default".into());
        format!("model={model}, context_window={window} tokens, usable_input={limit} tokens, max_output={output} tokens, estimated_messages={} tokens", self.projected(&req.messages))
    }

    /// What `messages` will cost as a request: the last request as the provider
    /// measured it plus what was appended since, estimated ([`PromptAnchor`]),
    /// or the whole estimate when there is no measurement to build on. A whole
    /// estimate counts prior thinking only where the adapter sends it back.
    ///
    /// [`PromptAnchor`]: crate::session::PromptAnchor
    fn projected(&self, messages: &[Message]) -> u64 {
        match self.sized(messages) {
            Sized::Measured(projection) => projection.size,
            Sized::Estimated(size) => size,
        }
    }

    fn sized(&self, messages: &[Message]) -> Sized {
        let provider = crate::agent::scoped(&self.ctx).service::<LlmSvc>();
        let estimated = estimate(messages, provider.as_deref());
        let Some(provider) = provider else {
            return Sized::Estimated(estimated);
        };
        crate::agent::scoped(&self.ctx)
            .service::<SessionSvc>()
            .and_then(|session| session.prompt_anchor())
            .and_then(|anchor| anchor.project(&provider, estimated))
            .map_or(Sized::Estimated(estimated), Sized::Measured)
    }

    /// Whether `req` is large enough for an unexplained refusal to be about its
    /// size. Half, because the configured window may be more than the service
    /// really has.
    fn plausibly_full(&self, req: &ModelRequest, window: u32) -> bool {
        let limit = atomcode_kernel::agent::effective_input_limit(window, self.output_reserve(req));
        window == 0 || self.projected(&req.messages).saturating_mul(2) >= u64::from(limit)
    }

    /// Whether `req` is past what the model can take beside its completion.
    /// The estimate's margin covers what was estimated: all of a whole
    /// estimate ([`effective_input_limit`]), only the part appended since a
    /// measurement ([`measured_input_limit`]).
    ///
    /// [`effective_input_limit`]: atomcode_kernel::agent::effective_input_limit
    /// [`measured_input_limit`]: atomcode_kernel::agent::measured_input_limit
    fn would_not_fit(&self, req: &ModelRequest, window: u32) -> bool {
        let max_tokens = self.output_reserve(req);
        let (size, limit) = match self.sized(&req.messages) {
            Sized::Measured(projection) => (
                projection.size,
                atomcode_kernel::agent::measured_input_limit(
                    window,
                    max_tokens,
                    projection.unmeasured,
                ),
            ),
            Sized::Estimated(size) => (
                size,
                atomcode_kernel::agent::effective_input_limit(window, max_tokens),
            ),
        };
        size >= u64::from(limit)
    }

    /// The log position a request about to be sent was assembled at: what a
    /// measurement of it holds for, until something is taken out after it.
    fn position(&self) -> Option<crate::session::SeqNo> {
        crate::agent::scoped(&self.ctx)
            .service::<SessionSvc>()
            .map(|session| session.last_seq())
    }

    /// Remember what the provider measured the request it just answered at. A
    /// response without usage keeps the previous anchor: what was appended
    /// since it is still only estimated, which is what the anchor is for.
    fn anchor(
        &self,
        req: &ModelRequest,
        through: Option<crate::session::SeqNo>,
        response: &ModelResponse,
    ) {
        let Some(usage) = response.usage.as_ref().filter(|usage| usage.prompt > 0) else {
            return;
        };
        let (Some(session), Some(provider), Some(through)) = (
            crate::agent::scoped(&self.ctx).service::<SessionSvc>(),
            crate::agent::scoped(&self.ctx).service::<LlmSvc>(),
            through,
        ) else {
            return;
        };
        session.set_prompt_anchor(Some(crate::session::PromptAnchor {
            provider: Arc::downgrade(&provider),
            measured: u64::from(usage.prompt),
            estimated: estimate(&req.messages, Some(provider.as_ref())),
            through,
        }));
    }

    /// The provider just said the request did not fit, so whatever the anchor
    /// projected ran low: size the retries by the whole estimate.
    fn forget_anchor(&self) {
        if let Some(session) = crate::agent::scoped(&self.ctx).service::<SessionSvc>() {
            session.set_prompt_anchor(None);
        }
    }
}

#[async_trait]
impl Waterfall<AgentRequest> for OverflowLadder {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        // Before sending: an estimate past the usable window is a request that
        // fails, or worse, comes back empty. Only once something has been
        // answered — a first prompt too large on its own is nothing a
        // compaction can shrink.
        let window = crate::agent::scoped(&self.ctx)
            .service::<crate::seams::LlmSvc>()
            .map(|p| p.context_window())
            .unwrap_or(0);
        let answered = req
            .messages
            .iter()
            .any(|m| m.role == atomcode_kernel::message::Role::Assistant);
        let mut diagnostic = None;
        if window > 0 && answered {
            let mut attempt = 0;
            let before = self.projected(&req.messages);
            let mut changed = false;
            if self.would_not_fit(req, window) {
                changed = self.summarize_first(req, window).await;
            }
            while self.would_not_fit(req, window) {
                if let Err(why) = self
                    .shrink(
                        req,
                        &mut attempt,
                        &mut diagnostic,
                        &t(Msg::OverflowWouldNotFit),
                        false,
                    )
                    .await
                {
                    let outcome = if changed {
                        "Conversation history was reduced but still exceeds the input budget."
                    } else {
                        "Conversation history was retained."
                    };
                    return Err(RequestError {
                        context_overflow: true,
                        code: Some("context_length_exceeded".into()),
                        ..RequestError::message(format!(
                            "The request still exceeds the usable context window after safe compaction ({why}; estimated_messages_before={before} tokens). {outcome}"
                        ))
                    });
                }
                changed = true;
            }
        }

        let mut attempt = 0;
        // Whether a bare 400 may be blamed on the window, judged on the request
        // as it was first refused, before anything was folded.
        let mut plausibly_full = None;
        loop {
            let through = self.position();
            match next.run(req).await {
                Ok(response) => {
                    self.anchor(req, through, &response);
                    return Ok(response);
                }
                // A bare 400 after the resend `llm-retry` already gave it: the
                // likeliest cause left is a window the gateway would not name.
                Err(mut error)
                    if error.context_overflow
                        || (error.is_empty_bad_request() && req.empty_bad_requests > 0) =>
                {
                    let bare = !error.context_overflow;
                    let blame_window = !bare
                        || *plausibly_full.get_or_insert_with(|| self.plausibly_full(req, window));
                    if bare {
                        tracing::info!(
                            turn = req.turn,
                            round = req.round,
                            "empty HTTP 400 after a resend; compacting as for a context overflow"
                        );
                        error.context_overflow = true;
                    }
                    self.forget_anchor();
                    if attempt < self.max_attempts {
                        if let Err(why) =
                            reserve_recovery_wait(req, Duration::ZERO, "context_overflow")
                        {
                            return Err(RequestError {
                                message: format!("{} ({why})", error.message),
                                ..error
                            });
                        }
                    }
                    if let Err(why) = self
                        .shrink(
                            req,
                            &mut attempt,
                            &mut diagnostic,
                            &t(Msg::OverflowRefused),
                            true,
                        )
                        .await
                    {
                        // Nothing left to fold, and the request was far from
                        // the window: the refusal stands as the service gave
                        // it, not as a full context.
                        if !blame_window {
                            error.context_overflow = false;
                            return Err(error);
                        }
                        return Err(RequestError {
                            message: format!("{} ({why})", error.message),
                            ..error
                        });
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// How a request was sized: from a measurement, or estimated whole.
enum Sized {
    Measured(crate::session::Projection),
    Estimated(u64),
}

/// The byte estimate of `messages` as `provider` would send them: prior
/// thinking counts only where the adapter puts it back on the wire.
fn estimate(
    messages: &[Message],
    provider: Option<&dyn atomcode_kernel::provider::LlmProvider>,
) -> u64 {
    let replays_reasoning = provider.is_none_or(|p| p.replays_reasoning());
    messages
        .iter()
        .map(|m| u64::from(m.estimate_wire_tokens(replays_reasoning)))
        .sum()
}

pub struct OverflowPlugin;

#[async_trait]
impl Plugin for OverflowPlugin {
    fn name(&self) -> &'static str {
        "compaction-overflow"
    }
    fn uses(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    fn description(&self) -> &'static str {
        "compact and retry when the provider says the history no longer fits"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: OverflowRow = parse(config)?;
        let _ = ctx.on_waterfall::<AgentRequest>(
            Arc::new(OverflowLadder {
                ctx: ctx.clone(),
                max_attempts: row.max_attempts,
            }),
            false,
        );
        Ok(())
    }
}

// ---- liveness -----------------------------------------------------------

#[derive(Debug, Deserialize)]
struct TimeoutRow {
    /// Optional whole-request ceiling in seconds; `0` disables it.
    #[serde(default = "default_request_secs")]
    request_secs: u64,
}

impl Default for TimeoutRow {
    fn default() -> Self {
        Self {
            request_secs: default_request_secs(),
        }
    }
}

fn default_request_secs() -> u64 {
    0
}

/// An opt-in ceiling on one model request, including retries. The default is
/// disabled: content-idle watchdogs detect stalls without killing a long stream
/// that keeps making progress. Cancellation remains owned by the agent loop.
struct RequestTimeout {
    limit: Duration,
}

#[async_trait]
impl Waterfall<AgentRequest> for RequestTimeout {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        match tokio::time::timeout(self.limit, next.run(req)).await {
            Ok(result) => result,
            Err(_) => Err(RequestError {
                retryable: true,
                ..RequestError::message(format!(
                    "the model request exceeded {}s",
                    self.limit.as_secs()
                ))
            }),
        }
    }
}

pub struct RequestTimeoutPlugin;

#[async_trait]
impl Plugin for RequestTimeoutPlugin {
    fn name(&self) -> &'static str {
        "llm-request-timeout"
    }
    fn description(&self) -> &'static str {
        "optionally bound the total duration of one model request"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: TimeoutRow = parse(config)?;
        if row.request_secs == 0 {
            return Ok(());
        }
        // Outermost, so the ceiling covers the waits and retries below it too —
        // a bound that each retry resets is not a bound.
        let _ = ctx.on_waterfall::<AgentRequest>(
            Arc::new(RequestTimeout {
                limit: Duration::from_secs(row.request_secs),
            }),
            true,
        );
        Ok(())
    }
}

// ---- reasoning hygiene --------------------------------------------------

/// Strips filler from the reasoning channel.
///
/// It matters more than it looks: reasoning is echoed back to a thinking model
/// on the next request, so a placeholder that survives becomes part of the
/// conversation the model reasons about — and it costs prefix-cacheable tokens
/// to say nothing.
struct ReasoningFilter;

#[async_trait]
impl Waterfall<AgentRequest> for ReasoningFilter {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        let mut response = next.run(req).await?;
        if response.reasoning_blocks.is_empty()
            && atomcode_kernel::stream::is_reasoning_placeholder(&response.reasoning)
        {
            response.reasoning.clear();
        }
        Ok(response)
    }
}

pub struct ReasoningFilterPlugin;

#[async_trait]
impl Plugin for ReasoningFilterPlugin {
    fn name(&self) -> &'static str {
        "reasoning-filter"
    }
    fn description(&self) -> &'static str {
        "drop placeholder reasoning before it is stored and echoed back"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let _ = ctx.on_waterfall::<AgentRequest>(Arc::new(ReasoningFilter), false);
        Ok(())
    }
}

// ---- partial streams ----------------------------------------------------

#[derive(Debug, Deserialize)]
struct StreamRow {
    /// How many times a turn may preserve a broken stream's output and carry
    /// on. Low on purpose: a stream that keeps breaking mid-flight is a signal
    /// about the connection, not something to paper over indefinitely.
    /// Reasoning-only failures use this same counter, capped at two recoveries.
    #[serde(default = "default_recoveries")]
    max_recoveries: u32,
}

impl Default for StreamRow {
    fn default() -> Self {
        Self {
            max_recoveries: default_recoveries(),
        }
    }
}

fn default_recoveries() -> u32 {
    3
}

const RESUME_NUDGE: &str = "\
The previous response was cut off mid-stream. The preserved assistant message and any \
interrupted tool results above are authoritative — continue from that saved progress. Do not \
repeat tool calls that already completed, and do not restart the task.";

const UNDISPATCHED_RESUME_NUDGE: &str = "\
The previous model response was interrupted before any local tool call from that attempt \
was dispatched. Its incomplete tool calls were discarded and did not execute. Continue \
from the preserved conversation and reissue any still-needed unexecuted calls. Do not \
repeat earlier tool calls whose results are already recorded.";

/// Keeps what a broken stream produced, instead of discarding it.
///
/// The failure this addresses is quiet: a stream drops after the model has
/// written half an answer and issued two tool calls. Treating that as a plain
/// error throws all of it away, and the retry pays for the same tokens again —
/// or worse, re-runs side-effecting calls that already happened.
///
/// So the partial output is committed as a real assistant message, a nudge
/// explains the situation, and the turn continues from there. Bounded, because
/// a connection that keeps breaking is not something to keep absorbing.
struct StreamRecovery {
    ctx: Context,
    max_recoveries: u32,
    progress: Arc<Progress>,
}

#[async_trait]
impl Waterfall<AgentRequest> for StreamRecovery {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        let mut recovered = false;
        loop {
            let mut error = match next.run(req).await {
                Ok(response) => {
                    if recovered {
                        notice(
                            &self.ctx,
                            NoticeKind::StreamRecovered,
                            atomcode_config::i18n::t(
                                atomcode_config::i18n::Msg::StreamRecoverySucceeded,
                            )
                            .into_owned(),
                        );
                    }
                    return Ok(response);
                }
                Err(error) => error,
            };
            let Some(session) = crate::agent::scoped(&self.ctx).service::<SessionSvc>() else {
                return Err(error);
            };
            let confirmed = self.progress.confirmed(&session);
            let transport = error.code.as_deref()
                == Some(atomcode_kernel::stream::STREAM_TRANSPORT_INTERRUPTED_CODE);
            let idle = error.code.as_deref() == Some(super::agent_loop::STREAM_IDLE_CODE);
            // A gateway relaying its upstream's 5xx inside the open stream breaks
            // a started reply just as a dropped connection does. Only once
            // something streamed: before that it is a plain retry, which
            // `llm-retry` owns.
            let server_failed =
                atomcode_kernel::stream::is_server_failure_status(error.http_status)
                    && !error.context_overflow
                    && (error.partial.is_some() || error.unexecuted_tool_output);
            let interrupted = (error.http_status.is_none() && (transport || idle)) || server_failed;
            let has_text = error
                .partial
                .as_ref()
                .is_some_and(|p| !p.text.trim().is_empty());
            let proven_undispatched = error.unexecuted_tool_output
                && error.tool_dispatch == crate::events::ToolDispatchProof::NotDispatched;
            // A reasoning-only attempt has no answer to continue, but can be
            // requested again if neither this attempt nor prior tool work is
            // uncertain. Spend the SAME per-turn budget, with a lower ceiling.
            let reasoning_only = !has_text
                && !error.unexecuted_tool_output
                && error.tool_dispatch == crate::events::ToolDispatchProof::NotDispatched
                && error.partial.as_ref().is_some_and(|p| {
                    p.tool_calls.is_empty()
                        && (!p.reasoning.trim().is_empty() || !p.reasoning_blocks.is_empty())
                });
            let reasoning_retry = reasoning_only && self.progress.restart_safe(&session);
            let max_recoveries = if reasoning_only {
                self.max_recoveries.min(2)
            } else {
                self.max_recoveries
            };
            let eligible = interrupted
                && (!error.unexecuted_tool_output || proven_undispatched)
                && (has_text || confirmed || proven_undispatched || reasoning_retry);
            let turn = session.current_turn();
            // Each failed attempt is preserved once, including the final failure.
            if let Some(partial) = &error.partial {
                if !partial.text.is_empty()
                    || !partial.reasoning.is_empty()
                    || !partial.reasoning_blocks.is_empty()
                {
                    crate::session::commit(
                        &self.ctx,
                        &session,
                        SessionEvent::AssistantMessage {
                            turn,
                            round: req.round,
                            text: partial.text.clone(),
                            reasoning: partial.reasoning.clone(),
                            tool_calls: Vec::new(),
                            reasoning_blocks: partial.reasoning_blocks.clone(),
                            meta: crate::agent::scoped(&self.ctx).service::<LlmSvc>().map(
                                |provider| {
                                    let mut meta = super::agent_loop::response_meta(
                                        &session,
                                        provider.as_ref(),
                                        partial,
                                        turn,
                                        req.round,
                                        Duration::ZERO,
                                    );
                                    meta.finish_reason = "error".into();
                                    meta
                                },
                            ),
                        },
                    );
                }
            }
            let attempt = eligible
                .then(|| {
                    self.progress
                        .recover(&session, max_recoveries, confirmed || reasoning_retry)
                })
                .flatten();
            let Some(attempt) = attempt else {
                if interrupted {
                    use atomcode_config::i18n::{t, Msg};
                    let why = if error.unexecuted_tool_output && !proven_undispatched {
                        Msg::StreamRecoveryUnsafeTools
                    } else if !has_text && !confirmed && !proven_undispatched && !reasoning_retry {
                        Msg::StreamRecoveryNoProgress
                    } else {
                        Msg::StreamRecoveryExhausted { max_recoveries }
                    };
                    tracing::warn!(
                        turn,
                        max_recoveries,
                        eligible,
                        unexecuted_tool_output = error.unexecuted_tool_output,
                        tool_dispatch = ?error.tool_dispatch,
                        "stream continuation stopped"
                    );
                    // An attempt that showed nothing is still resent whole by
                    // `llm-retry`; "nothing was attempted" would be untrue.
                    if !(matches!(why, Msg::StreamRecoveryNoProgress)
                        && error.retryable
                        && error.partial.is_none())
                    {
                        error.message = format!("{}\n{}", t(why), error.message);
                    }
                }
                return Err(error);
            };
            let delay_secs = (1u64 << (attempt - 1).min(3)).min(8);
            if let Err(why) =
                reserve_recovery_wait(req, Duration::from_secs(delay_secs), "stream_continuation")
            {
                error.message = format!("{} ({why})", error.message);
                return Err(error);
            }
            notice(
                &self.ctx,
                NoticeKind::ProviderRetry,
                atomcode_config::i18n::t(atomcode_config::i18n::Msg::StreamRecoveryRetry {
                    attempt,
                    max_recoveries,
                    delay_secs,
                })
                .into_owned(),
            );
            // The agent loop owns cancellation and drops this entire waterfall,
            // including its sleep, before another request can be started.
            tokio::time::sleep(Duration::from_secs(delay_secs)).await;
            crate::session::commit(
                &self.ctx,
                &session,
                SessionEvent::Injected {
                    turn,
                    text: if proven_undispatched || reasoning_retry {
                        UNDISPATCHED_RESUME_NUDGE
                    } else {
                        RESUME_NUDGE
                    }
                    .to_string(),
                    origin: crate::session::InjectionOrigin::Continuation,
                },
            );
            super::loop_policy::reproject(req, &session);
            recovered = true;
        }
    }
}

pub struct StreamRecoveryPlugin;

#[async_trait]
impl Plugin for StreamRecoveryPlugin {
    fn name(&self) -> &'static str {
        "llm-stream-recovery"
    }
    fn uses(&self) -> &'static [&'static str] {
        &["tool-driver", "llm"]
    }
    fn provides(&self) -> &'static [&'static str] {
        &["stream-recovery-progress"]
    }
    fn description(&self) -> &'static str {
        "keep what a broken stream produced and continue from it"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: StreamRow = parse(config)?;
        let progress = Arc::new(Progress::default());
        let _ = ctx
            .provide::<Progress>(progress.clone())
            .map_err(|e| e.to_string())?;
        let observed = progress.clone();
        let _ = ctx.on_emit::<crate::events::SessionEventCommitted>(
            move |committed: &crate::session::Committed| match &committed.event {
                SessionEvent::TurnStart { turn } | SessionEvent::UserMessage { turn, .. } => {
                    observed.reset(&committed.session, *turn, false)
                }
                SessionEvent::TurnEnd { turn, .. } => {
                    observed.reset(&committed.session, *turn, true)
                }
                _ => {}
            },
        );
        let _ = ctx.on_waterfall::<AgentRequest>(
            Arc::new(StreamRecovery {
                ctx: ctx.clone(),
                max_recoveries: row.max_recoveries,
                progress,
            }),
            false,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seams::{Compaction, CompactionDecision};
    use atomcode_capabilities::compaction::{OverflowCompaction, StubCompaction};
    use atomcode_kernel::message::CompactionDiagnostic;
    use atomcode_kernel::provider::ChatOptions;
    use atomcode_kernel::stream::{ProviderError, StreamEvent};
    use atomcode_kernel::tool::{ToolCall, ToolDef};
    use futures::stream::BoxStream;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FixedWindow(u32);

    #[async_trait]
    impl atomcode_kernel::provider::LlmProvider for FixedWindow {
        fn model_name(&self) -> &str {
            "fixed-window"
        }
        fn context_window(&self) -> u32 {
            self.0
        }
        async fn chat_stream(
            &self,
            _: &[Message],
            _: &[ToolDef],
            _: &ChatOptions,
        ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
            Err(ProviderError {
                message: "the test request does not reach the model".into(),
                ..Default::default()
            })
        }
    }

    struct TruncatedSummary {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl atomcode_kernel::provider::LlmProvider for TruncatedSummary {
        fn model_name(&self) -> &str {
            "truncated-summary"
        }
        async fn chat_stream(
            &self,
            _: &[Message],
            _: &[ToolDef],
            _: &ChatOptions,
        ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(Box::pin(futures::stream::iter(vec![
                StreamEvent::TextDelta("incomplete summary".into()),
                StreamEvent::Done { truncated: true },
            ])))
        }
    }

    struct StrategyCompaction(OverflowCompaction);

    #[async_trait]
    impl Compaction for StrategyCompaction {
        fn describe(&self) -> String {
            "test overflow strategy".into()
        }
        async fn compact(
            &self,
            log: &crate::session::SessionLog,
            ask: &CompactionAsk,
        ) -> Option<CompactionDecision> {
            self.compact_attempt(log, ask).await.decision
        }
        async fn compact_attempt(
            &self,
            log: &crate::session::SessionLog,
            ask: &CompactionAsk,
        ) -> crate::seams::CompactionAttempt {
            let strategy = self
                .0
                .clone()
                .with_overflow_budget(ask.history_limit, true)
                .with_held_summary(log.failed_summary());
            crate::plugins::compaction::attempt_with_strategy(&strategy, log, ask).await
        }
        fn calls_model(&self, log: &crate::session::SessionLog, ask: &CompactionAsk) -> bool {
            crate::plugins::compaction::strategy_would_summarize(
                &self
                    .0
                    .clone()
                    .with_overflow_budget(ask.history_limit, true)
                    .with_held_summary(log.failed_summary()),
                log,
                ask,
            )
        }
    }

    fn realm(
        window: u32,
        summary_calls: Arc<AtomicUsize>,
    ) -> (
        atomcode_plexus::App,
        Context,
        Arc<crate::session::SessionLog>,
    ) {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::empty(),
        );
        let ctx = app.context();
        let _ = ctx
            .provide::<SessionSvc>(Arc::new(crate::session::SessionLog::new("overflow-test")))
            .unwrap();
        let _ = ctx
            .provide::<LlmSvc>(Arc::new(FixedWindow(window)))
            .unwrap();
        let strategy = OverflowCompaction::new(
            StubCompaction::default(),
            Some(Arc::new(TruncatedSummary {
                calls: summary_calls,
            })),
        );
        let _ = ctx
            .provide::<CompactionSvc>(Arc::new(StrategyCompaction(strategy)))
            .unwrap();
        let log = ctx.service::<SessionSvc>().expect("session log");
        (app, ctx, log)
    }

    fn request(log: &crate::session::SessionLog) -> ModelRequest {
        ModelRequest {
            messages: log.derive_messages(),
            tools: Vec::new(),
            options: ChatOptions::default(),
            turn: log.current_turn(),
            round: 0,
            answering_a_nudge: false,
            omitted_reasoning_rounds: Vec::new(),
            empty_bad_requests: 0,
            images: Default::default(),
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn overflow_ladder_falls_back_when_the_summary_is_incomplete() {
        let witness = Arc::new(AtomicUsize::new(0));
        let (app, ctx, log) = realm(8_000, witness.clone());
        for turn in 1..=8u64 {
            log.next_turn();
            log.append(SessionEvent::TurnStart { turn });
            log.append(SessionEvent::UserMessage {
                turn,
                text: format!("request {turn}"),
                images: Vec::new(),
            });
            let call_id = format!("call-{turn}");
            log.append(SessionEvent::AssistantMessage {
                turn,
                round: 1,
                text: format!("analysis {turn}: {}", "a".repeat(4_000)),
                reasoning: String::new(),
                tool_calls: vec![ToolCall {
                    id: call_id.clone(),
                    name: "bash".into(),
                    arguments: "{}".into(),
                }],
                reasoning_blocks: Vec::new(),
                meta: None,
            });
            log.append(SessionEvent::ToolResultLogged {
                turn,
                round: 1,
                call_id,
                content: format!("output {turn}\n{}", "z".repeat(3_000)),
                is_error: false,
                images: Vec::new(),
            });
        }
        let latest = log.next_turn();
        log.append(SessionEvent::TurnStart { turn: latest });
        log.append(SessionEvent::UserMessage {
            turn: latest,
            text: "latest request".into(),
            images: Vec::new(),
        });

        let ladder = OverflowLadder {
            ctx: ctx.clone(),
            max_attempts: 3,
        };
        let mut req = request(&log);
        let before = ladder.projected(&req.messages);
        assert!(ladder.would_not_fit(&req, 8_000), "fixture must overflow");
        let mut attempt = 0;
        let mut diagnostic = None;
        while ladder.would_not_fit(&req, 8_000) {
            ladder
                .shrink(
                    &mut req,
                    &mut attempt,
                    &mut diagnostic,
                    "the request would not fit",
                    false,
                )
                .await
                .expect("an incomplete summary must fall back, not fail the ladder");
        }
        let after = ladder.projected(&req.messages);
        assert!(after < before, "request must shrink: {before} → {after}");
        assert!(!ladder.would_not_fit(&req, 8_000));
        assert!(
            witness.load(Ordering::SeqCst) >= 1,
            "summary path was exercised"
        );
        assert_eq!(diagnostic, Some(CompactionDiagnostic::SummaryIncomplete));
        assert!(req.messages.iter().any(|m| m.text == "latest request"));
        assert!(log.events().iter().any(|e| matches!(&e.event,
            SessionEvent::Notice { detail, .. } if detail.contains("partial dialogue excerpts")
        )));
        drop(app);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn overflow_reserves_system_and_actual_output_before_committing_a_fold() {
        let witness = Arc::new(AtomicUsize::new(0));
        let (_app, ctx, log) = realm(64_000, witness.clone());
        let turn = log.next_turn();
        log.append(SessionEvent::TurnStart { turn });
        log.append(SessionEvent::UserMessage {
            turn,
            text: "Keep the agreed schema".into(),
            images: vec![],
        });
        log.append(SessionEvent::AssistantMessage {
            turn,
            round: 1,
            text: "decision: retain fields".repeat(8_000),
            reasoning: String::new(),
            tool_calls: vec![],
            reasoning_blocks: vec![],
            meta: None,
        });
        let turn = log.next_turn();
        log.append(SessionEvent::TurnStart { turn });
        log.append(SessionEvent::UserMessage {
            turn,
            text: "continue".into(),
            images: vec![],
        });
        let ladder = OverflowLadder {
            ctx,
            max_attempts: 3,
        };
        let mut req = request(&log);
        // 64k - 16k margin - 32k output - ~15,950 system leaves < 50
        // tokens. Neither summary fits. Do not consume the user's history.
        req.messages.insert(0, Message::system("x".repeat(63_800)));
        let before = log.derive_messages();
        for (output, fits) in [(32_000, false), (16_000, true)] {
            req.options.max_tokens = Some(output);
            let mut attempt = 2;
            let mut diagnostic = None;
            assert!(ladder.would_not_fit(&req, 64_000));
            let result = ladder
                .shrink(&mut req, &mut attempt, &mut diagnostic, "preflight", false)
                .await;
            assert_eq!(result.is_ok(), fits, "{result:?}");
            assert_eq!(diagnostic, Some(CompactionDiagnostic::SummaryIncomplete));
            if fits {
                assert!(!ladder.would_not_fit(&req, 64_000));
            } else {
                assert_eq!(log.derive_messages(), before);
                assert!(!log
                    .events()
                    .iter()
                    .any(|e| matches!(e.event, SessionEvent::Compacted { .. })));
            }
        }
        // The second rung of the same turn folds on what the first one learned.
        assert_eq!(witness.load(Ordering::SeqCst), 1);
    }

    /// A model that declares the output cap it sends, and writes summaries.
    struct Summarizer {
        output: Option<u32>,
        fails: bool,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl atomcode_kernel::provider::LlmProvider for Summarizer {
        fn model_name(&self) -> &str {
            "summarizer"
        }
        fn context_window(&self) -> u32 {
            128_000
        }
        fn default_max_output_tokens(&self) -> Option<u32> {
            self.output
        }
        async fn chat_stream(
            &self,
            _: &[Message],
            _: &[ToolDef],
            _: &ChatOptions,
        ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let text = if self.fails { "" } else { "## Goal\n- go on" };
            Ok(Box::pin(futures::stream::iter(vec![
                StreamEvent::TextDelta(text.into()),
                StreamEvent::Done { truncated: false },
            ])))
        }
    }

    /// One turn of `rounds` tool rounds of about 5K tokens each, the last
    /// result not yet answered.
    fn long_turn(
        model: Summarizer,
        rounds: u32,
    ) -> (
        atomcode_plexus::App,
        OverflowLadder,
        Arc<crate::session::SessionLog>,
    ) {
        let app = atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::empty(),
        );
        let ctx = app.context();
        let log = Arc::new(crate::session::SessionLog::new("line-test"));
        let model: Arc<dyn atomcode_kernel::provider::LlmProvider> = Arc::new(model);
        let _ = ctx.provide::<SessionSvc>(log.clone()).unwrap();
        let _ = ctx.provide::<LlmSvc>(model.clone()).unwrap();
        let _ = ctx
            .provide::<CompactionSvc>(Arc::new(StrategyCompaction(OverflowCompaction::new(
                StubCompaction::default(),
                Some(model),
            ))))
            .unwrap();
        let turn = log.next_turn();
        log.append(SessionEvent::TurnStart { turn });
        log.append(SessionEvent::UserMessage {
            turn,
            text: "long task".into(),
            images: vec![],
        });
        for round in 1..=rounds {
            let call_id = format!("call-{round}");
            log.append(SessionEvent::AssistantMessage {
                turn,
                round,
                text: String::new(),
                reasoning: String::new(),
                tool_calls: vec![ToolCall {
                    id: call_id.clone(),
                    name: "bash".into(),
                    arguments: "{}".into(),
                }],
                reasoning_blocks: vec![],
                meta: None,
            });
            log.append(SessionEvent::ToolResultLogged {
                turn,
                round,
                call_id,
                content: format!("output {round}\n{}", "z".repeat(20_000)),
                is_error: false,
                images: vec![],
            });
        }
        let ladder = OverflowLadder {
            ctx,
            max_attempts: 3,
        };
        (app, ladder, log)
    }

    #[test]
    fn the_output_an_adapter_sends_by_default_is_reserved() {
        // ~85K of 128K: fits beside the generic 16K default, not beside 32K.
        for (output, fits) in [(None, true), (Some(32_000), false)] {
            let model = Summarizer {
                output,
                fails: false,
                calls: Default::default(),
            };
            let (_app, ladder, log) = long_turn(model, 17);
            let mut req = request(&log);
            assert_eq!(!ladder.would_not_fit(&req, 128_000), fits, "{output:?}");
            // The request's own cap still wins.
            req.options.max_tokens = Some(4_000);
            assert!(!ladder.would_not_fit(&req, 128_000));
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_request_past_the_line_is_summarized_before_tool_output_is_folded() {
        let calls = Arc::new(AtomicUsize::new(0));
        let model = Summarizer {
            output: Some(32_000),
            fails: false,
            calls: calls.clone(),
        };
        let (_app, ladder, log) = long_turn(model, 18);
        let mut req = request(&log);
        let newest = req.messages.last().cloned().unwrap();
        assert!(ladder.would_not_fit(&req, 128_000));
        assert!(ladder.summarize_first(&mut req, 128_000).await);
        assert!(!ladder.would_not_fit(&req, 128_000));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(req.messages.last(), Some(&newest));
        let events = log.events();
        assert!(events
            .iter()
            .any(|e| matches!(e.event, SessionEvent::Compacted { .. })));
        assert!(!events
            .iter()
            .any(|e| matches!(e.event, SessionEvent::MessagesRewritten { .. })));
        // What it kept is the recent part: there is nothing left to summarize.
        assert!(!ladder.summarize_first(&mut req, 128_000).await);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_summary_that_fails_ahead_of_the_ladder_is_not_billed_again_that_turn() {
        let calls = Arc::new(AtomicUsize::new(0));
        let model = Summarizer {
            output: Some(32_000),
            fails: true,
            calls: calls.clone(),
        };
        let (_app, ladder, log) = long_turn(model, 18);
        let mut req = request(&log);
        let before = req.messages.clone();
        assert!(!ladder.summarize_first(&mut req, 128_000).await);
        let billed = calls.load(Ordering::SeqCst);
        assert!(billed > 0);
        assert_eq!(req.messages, before, "history is kept");
        assert!(!ladder.summarize_first(&mut req, 128_000).await);
        assert_eq!(calls.load(Ordering::SeqCst), billed);
        // The ladder still makes room, and leaves the newest result alone.
        let (mut attempt, mut diagnostic) = (0, None);
        ladder
            .shrink(&mut req, &mut attempt, &mut diagnostic, "preflight", false)
            .await
            .unwrap();
        assert!(!ladder.would_not_fit(&req, 128_000));
        assert_eq!(req.messages.last(), before.last());
        // Nor on the rung that summarizes, however often the turn comes back.
        for _ in 0..3 {
            let mut attempt = 2;
            let _ = ladder
                .shrink(&mut req, &mut attempt, &mut diagnostic, "preflight", false)
                .await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), billed);
        // Before giving the turn up, a failure that is a while ago is retried once.
        for (round, text) in [(19, "x".repeat(300_000)), (20, "newest".into())] {
            log.append(SessionEvent::AssistantMessage {
                turn: log.current_turn(),
                round,
                text,
                reasoning: String::new(),
                tool_calls: vec![],
                reasoning_blocks: vec![],
                meta: None,
            });
        }
        let mut attempt = 3;
        let _ = ladder
            .shrink(&mut req, &mut attempt, &mut diagnostic, "preflight", false)
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), billed, "too soon");
        tokio::time::advance(LAST_CHANCE_SUMMARY_AGE).await;
        let mut attempt = 3;
        let _ = ladder
            .shrink(&mut req, &mut attempt, &mut diagnostic, "preflight", false)
            .await;
        assert!(calls.load(Ordering::SeqCst) > billed);
        assert!(log.failed_summary().is_some(), "and holds again");
        // The hold ends by itself, and at once with the turn.
        tokio::time::advance(Duration::from_secs(5 * 60)).await;
        assert!(log.failed_summary().is_none());
        log.note_summary(Some(
            atomcode_kernel::message::CompactionDiagnostic::SummaryTimedOut,
        ));
        assert!(log.failed_summary().is_some());
        log.append(SessionEvent::TurnStart {
            turn: log.next_turn(),
        });
        assert!(log.failed_summary().is_none());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn overflow_ladder_exhaustion_names_an_actionable_next_step() {
        let witness = Arc::new(AtomicUsize::new(0));
        let (_app, ctx, log) = realm(8_000, witness);
        let turn = log.next_turn();
        log.append(SessionEvent::TurnStart { turn });
        log.append(SessionEvent::UserMessage {
            turn,
            text: format!("protected first request {}", "x".repeat(40_000)),
            images: Vec::new(),
        });
        let ladder = OverflowLadder {
            ctx: ctx.clone(),
            max_attempts: 3,
        };
        let mut req = request(&log);
        assert!(ladder.would_not_fit(&req, 8_000));
        let mut attempt = 0;
        let mut diagnostic = None;
        let error = ladder
            .shrink(
                &mut req,
                &mut attempt,
                &mut diagnostic,
                "the request would not fit",
                false,
            )
            .await
            .expect_err("a protected over-window prompt cannot be compacted");
        assert!(error.contains("/compact"), "{error}");
        assert!(error.contains("new session"), "{error}");
        assert!(error.contains("larger context window"), "{error}");
        assert!(error.contains("context_window=8000"), "{error}");
        assert_eq!(diagnostic, None);
    }
}
