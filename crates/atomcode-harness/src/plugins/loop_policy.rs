//! Turn policy: the things a loop usually hardcodes.
//!
//! A round budget, a wall-clock deadline, provider retry, history compaction and
//! a no-progress guard are five separate opinions with five separate lifetimes.
//! In a builder-assembled agent they are five branches in one function. Here each
//! is a row, and the loop's own code says only "ask, then obey".

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use atomcode_capabilities::tools::bash::BashPollTool;
use atomcode_kernel::message::Message;
use atomcode_kernel::tool::ToolResult;
use atomcode_plexus::{Context, Listener, Next, Plugin, Waterfall};
use serde::Deserialize;
use serde_json::Value;

use crate::events::{
    AgentRequest, ModelRequest, ModelResponse, RequestError, ToolBatch, ToolExec, ToolsExecute,
    ToolsExecuteBatch, TurnProgress, TurnStopping,
};
use crate::seams::{
    Compaction, CompactionAsk, CompactionDecision, CompactionSvc, SessionSvc, StopReason,
};
use crate::session::InjectionOrigin;
use crate::session::SessionEvent;

fn parse<T: for<'de> Deserialize<'de> + Default>(config: &Value) -> Result<T, String> {
    if config.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))
}

// ---- round budget -------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RoundCapRow {
    /// Rounds allowed in one turn. **`0` means no limit**, which is the
    /// convention the coding engine already uses for the same knob
    /// (`parts.rs` / `assemble.rs`: `if cfg.max_rounds != 0 { builder.max_rounds(…) }`)
    /// — so a caller mapping its own config onto this row does not have to
    /// remember to translate, and a session that was unlimited before is still
    /// unlimited after.
    ///
    /// This matters more than it looks. `rounds` counts *completed* steps and the
    /// check is `rounds >= max_rounds`, so a literal reading of `0` stops the
    /// turn before its first request — a session that can do nothing at all. An
    /// unlimited engine assembled onto this row without the special case would
    /// be bricked, not merely capped.
    #[serde(default = "default_rounds")]
    max_rounds: u32,
    /// Stop the turn after this many seconds. `0` disables the deadline.
    #[serde(default)]
    max_seconds: u64,
    /// Ask the person before the budget cuts a turn off: going on grants another
    /// `max_rounds`, anything else — a stop, no answer, nobody to ask — ends it
    /// at the cap. For a front end that draws the question; off, the budget is a
    /// fuse.
    #[serde(default)]
    checkpoint: bool,
}

impl Default for RoundCapRow {
    fn default() -> Self {
        Self {
            max_rounds: default_rounds(),
            max_seconds: 0,
            checkpoint: false,
        }
    }
}

fn default_rounds() -> u32 {
    24
}

struct RoundCap {
    max_rounds: u32,
    max_seconds: u64,
    /// Where the person is asked, when the row asks at all.
    checkpoint: Option<Context>,
    /// Rounds granted past the budget, per session, for the turn they were
    /// granted in.
    granted: Mutex<HashMap<String, (u64, u32)>>,
}

impl RoundCap {
    fn fuse(max_rounds: u32, max_seconds: u64) -> Self {
        Self {
            max_rounds,
            max_seconds,
            checkpoint: None,
            granted: Mutex::new(HashMap::new()),
        }
    }

    fn release_grant(&self, session: &str, turn: Option<u64>) {
        let mut grants = self.granted.lock().expect("round grants poisoned");
        if turn.is_none_or(|turn| grants.get(session).is_some_and(|(t, _)| *t == turn)) {
            grants.remove(session);
        }
    }

    /// Put the budget to the person driving this agent. `Some` is the verdict;
    /// `None` means go on.
    async fn ask(&self, ctx: &Context, progress: &TurnProgress, cap: u32) -> Option<StopReason> {
        let scoped = crate::agent::scoped(ctx);
        let Some(log) = scoped.service::<SessionSvc>() else {
            return Some(StopReason::MaxRounds);
        };
        // A delegated child has nobody to ask, and a budget nobody can extend
        // is a fuse.
        let Some(requester) = ctx
            .service::<crate::seams::ToolDriverSvc>()
            .and_then(|driver| driver.requester(log.id()))
        else {
            return Some(StopReason::MaxRounds);
        };
        let answer = requester
            .request(
                atomcode_kernel::event::ROUND_CAP_CHECKPOINT_KIND,
                serde_json::json!({
                    "round": progress.rounds,
                    "cap": cap,
                    // What going on grants, so the front end can say "N more".
                    "base": self.max_rounds,
                }),
            )
            .await;
        if answer.get("continue").and_then(Value::as_bool) == Some(true) {
            let mut granted = self.granted.lock().expect("round grants poisoned");
            let entry = granted
                .entry(log.id().to_string())
                .or_insert((progress.turn, 0));
            entry.1 = entry.1.saturating_add(self.max_rounds);
            return None;
        }
        // No answer because the person pressed stop: the turn was cancelled,
        // not cut off.
        let cancelled = ctx
            .service::<crate::seams::AgentsSvc>()
            .and_then(|agents| agents.by_session(log.id()))
            .is_some_and(|agent| agent.cancelled());
        Some(if cancelled {
            StopReason::Cancelled
        } else {
            StopReason::MaxRounds
        })
    }

    /// This session's budget for this turn: the configured one plus whatever
    /// the person granted during it.
    fn cap_for(&self, ctx: &Context, turn: u64) -> u32 {
        let Some(log) = crate::agent::scoped(ctx).service::<SessionSvc>() else {
            return self.max_rounds;
        };
        let mut granted = self.granted.lock().expect("round grants poisoned");
        match granted.get(log.id()) {
            Some((granted_turn, extra)) if *granted_turn == turn => {
                self.max_rounds.saturating_add(*extra)
            }
            Some(_) => {
                granted.remove(log.id());
                self.max_rounds
            }
            None => self.max_rounds,
        }
    }
}

#[async_trait]
impl Listener<TurnStopping> for RoundCap {
    async fn call(&self, progress: &TurnProgress) -> Option<StopReason> {
        // A turn ending on its own is not cut off by a budget it happened to
        // reach on its last round.
        if !progress.continuing {
            return None;
        }
        // `0` is "no limit", not "stop now" — see `RoundCapRow::max_rounds`.
        // Spelled as a guard rather than by never mounting the listener, so the
        // row can still carry a deadline (`max_seconds`) with the round budget
        // switched off.
        if self.max_rounds > 0 {
            let cap = match &self.checkpoint {
                Some(ctx) => self.cap_for(ctx, progress.turn),
                None => self.max_rounds,
            };
            if progress.rounds >= cap {
                match &self.checkpoint {
                    Some(ctx) => {
                        if let Some(stop) = self.ask(ctx, progress, cap).await {
                            return Some(stop);
                        }
                    }
                    None => return Some(StopReason::MaxRounds),
                }
            }
        }
        if self.max_seconds > 0 && progress.elapsed.as_secs() >= self.max_seconds {
            return Some(StopReason::StoppedByPolicy);
        }
        None
    }
}

pub struct RoundCapPlugin;

#[async_trait]
impl Plugin for RoundCapPlugin {
    fn name(&self) -> &'static str {
        "round-cap"
    }
    fn uses(&self) -> &'static [&'static str] {
        // Only with `checkpoint`, and only to ask: whoever drives the agent, and
        // whether it was that person who stopped the turn.
        &["tool-driver", "agents"]
    }
    fn description(&self) -> &'static str {
        "end a turn after a round budget or a wall-clock deadline"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: RoundCapRow = parse(config)?;
        let mut cap = RoundCap::fuse(row.max_rounds, row.max_seconds);
        if row.checkpoint {
            cap.checkpoint = Some(ctx.clone());
        }
        let cap = Arc::new(cap);
        if row.checkpoint {
            let ending = cap.clone();
            let _ = ctx.on_emit::<crate::events::SessionEventCommitted>(move |fact| {
                if let SessionEvent::TurnEnd { turn, .. } = fact.event {
                    ending.release_grant(&fact.session, Some(turn));
                }
            });
            let removed = cap.clone();
            let _ = ctx.on_emit::<crate::events::AgentRemoved>(move |agent| {
                removed.release_grant(&agent.session, None);
            });
        }
        let _ = ctx.on_serial::<TurnStopping>(cap);
        Ok(())
    }
}

// ---- provider retry -----------------------------------------------------

#[derive(Debug, Deserialize)]
struct RetryRow {
    #[serde(default = "default_attempts")]
    attempts: u32,
    /// First wait; each retry doubles it.
    #[serde(default = "default_backoff")]
    backoff_ms: u64,
    /// Ceiling on the doubling, so a generous `attempts` never turns into a
    /// minutes-long wait.
    #[serde(default = "default_cap")]
    cap_ms: u64,
    /// Cumulative recovery waiting, not a deadline on inference or output.
    #[serde(default = "default_recovery_wait_secs")]
    recovery_wait_secs: u64,
}

impl Default for RetryRow {
    fn default() -> Self {
        Self {
            attempts: default_attempts(),
            backoff_ms: default_backoff(),
            cap_ms: default_cap(),
            recovery_wait_secs: default_recovery_wait_secs(),
        }
    }
}

fn default_recovery_wait_secs() -> u64 {
    300
}

fn default_attempts() -> u32 {
    6
}

fn default_backoff() -> u64 {
    3000
}

fn default_cap() -> u64 {
    30_000
}

/// The longest a server `Retry-After` may hold a retry. A hostile or
/// misconfigured hint must not park the turn for minutes. Longer hints stop
/// automatic recovery; they must never be shortened into an early retry.
const RETRY_AFTER_CAP: Duration = Duration::from_secs(60);

/// How long to wait before retry number `attempt` (1-based).
///
/// A server `Retry-After` is authoritative — the gateway is saying exactly when
/// to come back. The caller refuses hints over `RETRY_AFTER_CAP`; zero is
/// floored to one second to avoid busy-spinning. Without a hint the wait
/// doubles from `base` and stops at `cap`, so a sustained-but-transient gateway
/// failure (a relay's momentary "no upstream available") gets a real window to
/// clear instead of three quick pokes.
pub(crate) fn retry_backoff(
    attempt: u32,
    base: Duration,
    cap: Duration,
    retry_after: Option<Duration>,
) -> Duration {
    if let Some(hint) = retry_after {
        return hint.max(Duration::from_secs(1));
    }
    // Bounded shift: a large configured `attempts` must not overflow `1 << n`.
    let shift = attempt.saturating_sub(1).min(20);
    base.saturating_mul(1u32 << shift).min(cap)
}

/// Only local backoff is randomized. Server deadlines remain authoritative.
/// Keep 80–100% of the original interval, including at the configured cap.
fn jittered_retry_backoff(delay: Duration, retry_after: Option<Duration>, sample: u64) -> Duration {
    if retry_after.is_some() {
        return delay;
    }
    let spread = delay / 5;
    let extra_ns = spread.as_nanos() * u128::from(sample % 1001) / 1000;
    let extra = Duration::new(
        (extra_ns / 1_000_000_000) as u64,
        (extra_ns % 1_000_000_000) as u32,
    );
    delay.saturating_sub(spread).saturating_add(extra)
}

/// A process-local correlation id, not a provider id, endpoint, or credential.
static RETRY_OBSERVATION_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct RetryObservation {
    id: u64,
    turn: u64,
    round: u32,
    started: tokio::time::Instant,
    retries: u32,
    reserved_wait: Duration,
    outcome: &'static str,
    error_kind: &'static str,
}
impl Drop for RetryObservation {
    fn drop(&mut self) {
        if self.retries == 0 {
            return;
        }
        tracing::info!(
            retry_id = self.id,
            turn = self.turn,
            round = self.round,
            scope = "provider_retry_pass",
            scheduled_retries = self.retries,
            reserved_wait_ms = self.reserved_wait.as_millis() as u64,
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            outcome = self.outcome,
            error_kind = self.error_kind,
            "provider retry outcome"
        );
    }
}

fn retry_error_kind(error: &RequestError) -> &'static str {
    if error.is_rate_limited() {
        "rate_limit"
    } else if error.context_overflow {
        "context_overflow"
    } else if error.partial.is_some() {
        "partial_response"
    } else if error.empty_response {
        "empty_response"
    } else if error.is_fatal() {
        "fatal"
    } else if error.retryable {
        "transient"
    } else {
        "non_retryable"
    }
}

struct Retry {
    ctx: Context,
    attempts: u32,
    base: Duration,
    cap: Duration,
    recovery_wait: Duration,
}

#[async_trait]
impl Waterfall<AgentRequest> for Retry {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        // A 429, overflow or continuation re-enters this row with the SAME
        // allowance. Never refill it just because a different handler retries.
        req.options.request_recovery.get_or_insert_with(|| {
            atomcode_kernel::provider::RequestRecoveryBudget::new(self.attempts, self.recovery_wait)
        });
        let mut observation = RetryObservation {
            id: RETRY_OBSERVATION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            turn: req.turn,
            round: req.round,
            started: tokio::time::Instant::now(),
            retries: 0,
            reserved_wait: Duration::ZERO,
            outcome: "interrupted",
            error_kind: "none",
        };
        let mut attempt = 1;
        loop {
            // `Next` is `Copy`, so delegating again genuinely re-runs the
            // request rather than replaying a stale answer.
            match next.run(req).await {
                Ok(response) => {
                    observation.outcome = "success";
                    return Ok(response);
                }
                Err(error) => {
                    // A bare 400 is resent once as it was; the overflow row
                    // reads the count and compacts if it comes back again.
                    // Without that row, a second one ends the request here.
                    let repeated_empty_bad_request =
                        error.is_empty_bad_request() && req.empty_bad_requests > 0;
                    observation.outcome = "failed";
                    observation.error_kind = retry_error_kind(&error);
                    // The provider already classified this. Deciding again from
                    // the message text is how a handler ends up retrying an
                    // auth failure or giving up on a transient one.
                    // An empty answer to a nudge the harness wrote is an answer:
                    // the model read the note and had nothing to add. It arrives
                    // marked retryable like any empty response, and retrying it
                    // spends the budget on a round that was already finished.
                    let nothing_to_add = error.empty_response && req.answering_a_nudge;
                    let worth_retrying = !error.is_fatal()
                        && error.code.as_deref() != Some(atomcode_kernel::provider::REQUEST_RECOVERY_EXHAUSTED_CODE)
                        && !nothing_to_add
                        && error.partial.is_none()
                        && !error.unexecuted_tool_output
                        && (error.retryable || error.empty_response)
                        // A rate limit and an overflow each have a dedicated
                        // handler that knows how to make the next attempt
                        // different; a blind retry here would just burn budget.
                        && !error.is_rate_limited()
                        && !error.context_overflow
                        && !repeated_empty_bad_request;
                    if attempt >= self.attempts || !worth_retrying {
                        let mut error = error;
                        if worth_retrying {
                            if let Err(why) = super::recovery::reserve_recovery_wait(
                                req,
                                Duration::ZERO,
                                "provider_retry",
                            ) {
                                error.message = format!("{} ({why})", error.message);
                            }
                        }
                        tracing::debug!(
                            local_attempt = attempt,
                            max_local_attempts = self.attempts,
                            retryable = worth_retrying,
                            http_status = error.http_status,
                            code = error.code.as_deref(),
                            "provider retry finished without another attempt"
                        );
                        return Err(error);
                    }
                    if error.retry_after.is_some_and(|hint| hint > RETRY_AFTER_CAP) {
                        tracing::info!(
                            attempt,
                            retry_after_secs = error.retry_after.unwrap().as_secs(),
                            "provider retry stopped: server wait exceeds automatic recovery allowance"
                        );
                        // Said the way the server said it; a screen reads it
                        // back to tell the person when to try again.
                        let secs = error.retry_after.unwrap().as_secs();
                        return Err(RequestError {
                            message: format!("{} (Retry-After: {secs}s)", error.message),
                            ..error
                        });
                    }
                    let baseline = retry_backoff(attempt, self.base, self.cap, error.retry_after);
                    // RandomState supplies process-seeded randomness without a new
                    // dependency or a seed derived from user/provider data.
                    use std::hash::BuildHasher;
                    let sample =
                        std::collections::hash_map::RandomState::new().hash_one(observation.id);
                    let wait = jittered_retry_backoff(baseline, error.retry_after, sample);
                    if let Err(why) =
                        super::recovery::reserve_recovery_wait(req, wait, "provider_retry")
                    {
                        return Err(RequestError {
                            message: format!("{} ({why})", error.message),
                            ..error
                        });
                    }
                    // A silent re-issue reads as "nothing happened" to a person
                    // watching a stalled turn. Logged, so every front end can
                    // show it and a replay can explain the gap.
                    //
                    // The provider's error verbatim, and the numbers apart from
                    // it: each screen says "retrying in 3s (1/2)" in its own
                    // language, and nobody has to parse it back out of a
                    // sentence. The error itself is the one thing that tells a
                    // dead proxy from a silent gateway, so it is never reduced
                    // to a category here.
                    observation.retries += 1;
                    observation.reserved_wait = observation.reserved_wait.saturating_add(wait);
                    observation.outcome = "interrupted";
                    tracing::info!(
                        retry_id = observation.id,
                        turn = req.turn,
                        round = req.round,
                        scheduled_retry = observation.retries,
                        error_kind = observation.error_kind,
                        wait_ms = wait.as_millis() as u64,
                        baseline_wait_ms = baseline.as_millis() as u64,
                        source = if error.retry_after.is_some() {
                            "server_hint"
                        } else {
                            "local_jitter"
                        },
                        "provider retry scheduled"
                    );
                    let shared = req.options.request_recovery.as_ref().map(|b| b.snapshot());
                    let (retry_number, max_retries) = match shared {
                        Some(state) if state.attempts > 0 => {
                            (state.attempts, state.max_attempts.saturating_sub(1))
                        }
                        _ => (attempt, self.attempts.saturating_sub(1)),
                    };
                    super::recovery::notice_with(
                        &self.ctx,
                        crate::session::NoticeKind::ProviderRetry,
                        error.message.clone(),
                        Some(crate::session::RetryAttempt {
                            attempt: retry_number,
                            max_attempts: max_retries,
                            // Jitter introduces fractions; do not show a
                            // countdown shorter than the actual wait.
                            backoff_secs: wait
                                .as_secs()
                                .saturating_add(u64::from(wait.subsec_nanos() != 0)),
                        }),
                    );
                    tokio::time::sleep(wait).await;
                    if error.is_empty_bad_request() {
                        req.empty_bad_requests += 1;
                    }
                    attempt += 1;
                    // The native provider boundary emits the actual shared
                    // attempt ordinal. A local retry sequence is not a new
                    // attempt until that boundary is reached.
                }
            }
        }
    }
}

pub struct RetryPlugin;

#[async_trait]
impl Plugin for RetryPlugin {
    fn name(&self) -> &'static str {
        "llm-retry"
    }
    fn description(&self) -> &'static str {
        "retry a transient provider failure with doubling backoff, honouring a real Retry-After"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: RetryRow = parse(config)?;
        let _ = ctx.on_waterfall::<AgentRequest>(
            Arc::new(Retry {
                ctx: ctx.clone(),
                attempts: row.attempts,
                base: Duration::from_millis(row.backoff_ms),
                cap: Duration::from_millis(row.cap_ms),
                recovery_wait: Duration::from_secs(row.recovery_wait_secs),
            }),
            true,
        );
        Ok(())
    }
}

// ---- compaction ---------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct CompactionRow {
    /// Compact once the last request's prompt tokens exceed this fraction of
    /// the model's window.
    #[serde(default = "default_threshold")]
    pub(crate) threshold: f32,
    /// Turns to keep verbatim below the summary.
    #[serde(default = "default_keep")]
    pub(crate) keep_turns: u64,
    /// What the first request of a RESUMED session does about its stored
    /// history: `"off"` says nothing, `"prompt"` (the default) says once that
    /// the context came back heavy, `"auto"` also folds old tool output first —
    /// model-free, so no summary bill. Read from `[compaction].resume_policy`.
    #[serde(default = "default_resume_policy")]
    pub(crate) resume_policy: String,
}

impl Default for CompactionRow {
    fn default() -> Self {
        Self {
            threshold: default_threshold(),
            keep_turns: default_keep(),
            resume_policy: default_resume_policy(),
        }
    }
}

fn default_threshold() -> f32 {
    0.75
}

fn default_keep() -> u64 {
    2
}

fn default_resume_policy() -> String {
    "prompt".to_string()
}

/// `[compaction].resume_policy`, parsed once per row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ResumePolicy {
    /// Never look at a resumed session's size.
    Off,
    /// Say once that the context came back heavy. The default.
    #[default]
    Prompt,
    /// Also fold old tool output before the first request — model-free, so the
    /// fold costs no model call.
    Auto,
}

impl ResumePolicy {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "off" => Self::Off,
            "auto" => Self::Auto,
            // Anything unrecognised, empty included, is the default: a typo in
            // a policy string must not silence the hint silently.
            _ => Self::Prompt,
        }
    }
}

/// The span a compaction folds away, and what it is made of.
///
/// Shared by the model-free and the model-written strategy so the two agree on
/// *what* is compacted and on the material a summary is built from — the
/// boundary is a policy decision, and a second copy of it would be a second
/// answer to the same question.
///
/// Built from what the model already sees of the span, not from the raw log: an
/// earlier summary stands in for everything it replaced, and is carried rather
/// than rebuilt from the events under it. Rebuilding is what dropped a written
/// summary the moment a model-free fold ran after it.
pub struct CompactedSpan {
    pub through: crate::session::SeqNo,
    /// The summaries the model already had for this span, oldest first, verbatim.
    pub prior: Vec<String>,
    /// What was asked since the last fold, one line each, oldest first.
    pub prompts: Vec<String>,
    /// The tools used since the last fold, sorted, once each.
    pub tools: Vec<String>,
}

impl CompactedSpan {
    /// A span measured on messages rather than on the log: the summaries in them
    /// are carried, real prompts are listed, and the tools named.
    pub fn from_messages(through: crate::session::SeqNo, messages: &[Message]) -> Self {
        use atomcode_kernel::message::Role;
        let mut span = Self {
            through,
            prior: Vec::new(),
            prompts: Vec::new(),
            tools: Vec::new(),
        };
        for message in messages {
            match message.role {
                Role::System | Role::User
                    if message.synthetic
                        && (message.role == Role::System
                            || message.text.starts_with(
                                atomcode_capabilities::compaction::ANCHOR_SENTINEL,
                            )) =>
                {
                    span.prior.push(message.text.clone());
                }
                Role::User if !message.synthetic => span.prompts.push(truncate(&message.text, 200)),
                Role::Assistant => span
                    .tools
                    .extend(message.tool_calls.iter().map(|c| c.name.clone())),
                _ => {}
            }
        }
        span.tools.sort();
        span.tools.dedup();
        span
    }

    /// The span as plain text: the earlier summary, then what was asked and used
    /// since. No header and no closing instruction — each strategy wraps it in
    /// its own words.
    pub fn digest(&self) -> String {
        let mut out = String::new();
        for prior in &self.prior {
            out.push_str(prior.trim());
            out.push_str("\n\n");
        }
        if !self.prompts.is_empty() {
            if !self.prior.is_empty() {
                out.push_str("Asked since:\n");
            }
            for prompt in &self.prompts {
                out.push_str("- ");
                out.push_str(prompt);
                out.push('\n');
            }
        }
        if !self.tools.is_empty() {
            out.push_str(&format!("Tools used: {}\n", self.tools.join(", ")));
        }
        out
    }
}

const LISTED_HEADER: &str =
    "=== EARLIER IN THIS SESSION ===\nThese turns were compacted. What was asked:\n";
const LISTED_FOOTER: &str =
    "Ask again for any detail you need from before this point rather than assuming it.\n";
const TOOLS_LINE: &str = "Tools used: ";
/// Requests a listed summary names. Past this the oldest are counted, not listed:
/// a list that grows with every prompt of a long session is its own pressure.
const LISTED_MAX: usize = 40;

/// A listed summary taken apart: what was written before the list, the requests
/// it names, how many it had already stopped naming, and the tools.
fn split_listed(text: &str) -> (&str, Vec<String>, usize, Vec<String>) {
    let Some(at) = text.find(LISTED_HEADER) else {
        return (text.trim(), Vec::new(), 0, Vec::new());
    };
    let list = &text[at + LISTED_HEADER.len()..];
    let list = list.split(LISTED_FOOTER).next().unwrap_or(list);
    let (mut asked, mut omitted, mut tools) = (Vec::new(), 0, Vec::new());
    for line in list.lines() {
        if let Some(named) = line.strip_prefix(TOOLS_LINE) {
            tools.extend(named.split(", ").map(str::to_string));
        } else if let Some(count) = line
            .strip_prefix("- (")
            .and_then(|rest| rest.strip_suffix(" earlier requests not listed)"))
            .and_then(|n| n.parse::<usize>().ok())
        {
            omitted += count;
        } else if let Some(prompt) = line.strip_prefix("- ") {
            asked.push(prompt.to_string());
        }
    }
    (text[..at].trim(), asked, omitted, tools)
}

/// The model-free summary of a span: whatever earlier summary it carries, then
/// what was asked and the tools used. The floor every strategy falls back to.
///
/// An earlier *listed* summary is merged into one list rather than nested under
/// a second header; anything written is kept above it, word for word.
pub fn listed_summary(span: &CompactedSpan) -> String {
    let mut written = Vec::new();
    let mut asked = Vec::new();
    let mut omitted = 0;
    let mut tools = std::collections::BTreeSet::new();
    for prior in &span.prior {
        let (text, named, skipped, used) = split_listed(prior);
        if !text.is_empty() {
            written.push(text);
        }
        asked.extend(named);
        omitted += skipped;
        tools.extend(used);
    }
    asked.extend(span.prompts.iter().cloned());
    tools.extend(span.tools.iter().cloned());
    if asked.len() > LISTED_MAX {
        omitted += asked.len() - LISTED_MAX;
        asked.drain(..asked.len() - LISTED_MAX);
    }

    let mut out = String::new();
    for text in written {
        out.push_str(text);
        out.push_str("\n\n");
    }
    out.push_str(LISTED_HEADER);
    if omitted > 0 {
        out.push_str(&format!("- ({omitted} earlier requests not listed)\n"));
    }
    for prompt in &asked {
        out.push_str("- ");
        out.push_str(prompt);
        out.push('\n');
    }
    if !tools.is_empty() {
        let tools: Vec<_> = tools.into_iter().collect();
        out.push_str(TOOLS_LINE);
        out.push_str(&tools.join(", "));
        out.push('\n');
    }
    out.push_str(LISTED_FOOTER);
    out
}

/// The span a compaction would fold away at this depth. `None` when every turn
/// still fits inside `keep_turns`, when the last fold already reaches as far —
/// there is nothing new under it, and folding it again only rewrites the same
/// cut — or when nothing was asked or used since.
pub fn settled_span(log: &crate::session::SessionLog, keep_turns: u64) -> Option<CompactedSpan> {
    let cutoff = log.current_turn().saturating_sub(keep_turns);
    if cutoff == 0 {
        return None;
    }
    let mut span = log.read_events(|events| settled_span_from_events(events, cutoff))?;
    span.tools.sort();
    span.tools.dedup();
    Some(span)
}

fn settled_span_from_events(
    events: &[crate::session::LoggedEvent],
    cutoff: u64,
) -> Option<CompactedSpan> {
    let boundary = events
        .iter()
        .filter(|e| e.event.turn() <= cutoff)
        .map(|e| e.seq)
        .max()?;
    let (folded, summary) = events
        .iter()
        .rev()
        .find_map(|e| match &e.event {
            SessionEvent::Compacted {
                through, summary, ..
            } => Some((*through, Some(summary.clone()))),
            _ => None,
        })
        .unwrap_or((0, None));
    let undone: std::collections::HashSet<u64> = events
        .iter()
        .filter_map(|e| match e.event {
            SessionEvent::Interrupted { turn, undone: true } => Some(turn),
            _ => None,
        })
        .collect();

    let mut prior: Vec<String> = summary.into_iter().collect();
    let mut prompts = Vec::new();
    let mut tools = Vec::new();
    for logged in events
        .iter()
        .filter(|e| e.seq > folded && e.seq <= boundary)
    {
        match &logged.event {
            // A summary a resumed session was seeded with.
            SessionEvent::Injected {
                text,
                origin: InjectionOrigin::CompactionSummary,
                ..
            } => prior.push(text.clone()),
            SessionEvent::UserMessage { turn, text, .. } if !undone.contains(turn) => {
                prompts.push(truncate(text, 200));
            }
            SessionEvent::AssistantMessage {
                turn, tool_calls, ..
            } if !undone.contains(turn) => {
                tools.extend(tool_calls.iter().map(|c| c.name.clone()));
            }
            _ => {}
        }
    }
    if prompts.is_empty() && tools.is_empty() {
        return None;
    }
    Some(CompactedSpan {
        through: boundary,
        prior,
        prompts,
        tools,
    })
}

/// Summarize by listing what happened rather than by asking a model.
///
/// Model-free on purpose: a compactor that needs a model call cannot run when
/// the provider is the thing that is failing, and it makes every compaction a
/// billable, latency-bearing event.
struct TailCompaction {
    keep_turns: u64,
}

#[async_trait]
impl Compaction for TailCompaction {
    fn describe(&self) -> String {
        format!(
            "keep the last {} turn(s), summarize the rest",
            self.keep_turns
        )
    }

    async fn compact(
        &self,
        log: &crate::session::SessionLog,
        ask: &CompactionAsk,
    ) -> Option<CompactionDecision> {
        if let Some(stubbed) = super::compaction::stub_on_overflow(log, ask) {
            return Some(stubbed);
        }
        let span = settled_span(log, self.keep_turns)?;
        Some(CompactionDecision::fold(
            span.through,
            listed_summary(&span),
        ))
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.replace('\n', " ");
    }
    text.chars()
        .take(max)
        .collect::<String>()
        .replace('\n', " ")
        + "…"
}

/// Per-session stage attempts and their lock-free hints. Kept separate from the
/// request row so the cross-session contract can be tested without a Context.
struct CompactionGate {
    /// Attempts in each session’s current turn and context-pressure cycle.
    tried: Mutex<HashMap<String, (u64, [bool; 2])>>,
    /// Per-session, lock-free gate hints (one direct-mapped slot per session
    /// hash). A miss only costs the gate's lock or one projection; the map under
    /// the lock remains authoritative. A slot collision evicts another session's
    /// hint, which costs an optimization, never a decision.
    hint: GateHint,
}

/// Runs before the request goes out: if the last round's usage crossed the
/// threshold, ask the compaction provider for a decision and log it. The
/// resulting prompt is smaller *and* still fully derived from the log.
struct CompactBeforeRequest {
    ctx: Context,
    threshold: f32,
    token_limit: Option<u32>,
    /// Stage attempts and their per-session hints.
    gate: CompactionGate,
    /// `[compaction].resume_policy`, applied once per resumed session.
    resume_policy: ResumePolicy,
    /// Sessions whose resume check already ran. A resume is a fact of the
    /// session's start, not of every request after it: the check latches per
    /// session id so a long conversation is not re-advised every turn.
    resume_checked: Mutex<HashMap<String, ()>>,
}

/// Hint key for a session: hash in the high bits, low bit reserved for the
/// both-slots state.
fn session_key(session: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    session.hash(&mut hasher);
    hasher.finish() & !1
}

const GATE_HINT_SLOTS: usize = 16;

/// One direct-mapped atomic hint per session slot: the session key with the
/// both-slots bit. Different sessions keep their hints unless their hashes land
/// in the same slot; even then the map under the lock decides the gate.
struct GateHint([AtomicU64; GATE_HINT_SLOTS]);

impl GateHint {
    fn new() -> Self {
        Self(std::array::from_fn(|_| AtomicU64::new(0)))
    }
    fn slot(key: u64) -> usize {
        (key >> 1) as usize % GATE_HINT_SLOTS
    }
    fn set(&self, session: &str, both: bool) {
        let key = session_key(session);
        self.0[Self::slot(key)].store(key | if both { 1 } else { 0 }, Ordering::Relaxed);
    }
    fn hit(&self, session: &str) -> bool {
        let key = session_key(session);
        self.0[Self::slot(key)].load(Ordering::Relaxed) == (key | 1)
    }
}

impl CompactionGate {
    fn new() -> Self {
        Self {
            tried: Mutex::new(HashMap::new()),
            hint: GateHint::new(),
        }
    }

    /// Lower pressure rearms the session by dropping its entry. The hint is left
    /// as-is: a stale both bit only makes the next request take the lock and
    /// re-read the map, and `first_try` refreshes it. Clearing it here would pay
    /// a hash + atomic store on every low-pressure request.
    fn rearm(&self, session: &str) {
        let mut tried = self.tried.lock().expect("compaction attempts poisoned");
        tried.remove(session);
    }
}

impl CompactionGate {
    /// At most one attempt per stage per turn or pressure cycle. A no-op or
    /// failed summary must not bill again on every request while pressure stays
    /// high. A later provider report below the trigger rearms both stages.
    fn first_try(&self, session: &str, turn: u64, slow: bool) -> bool {
        let (first, both) = {
            let mut tried = self.tried.lock().expect("compaction attempts poisoned");
            let entry = if let Some(entry) = tried.get_mut(session) {
                entry
            } else {
                // The key is allocated only for a session this gate has not
                // seen (or one `rearm` removed); a turn keeps its entry, so
                // the common request path does not allocate.
                tried
                    .entry(session.to_string())
                    .or_insert((turn, [false; 2]))
            };
            if entry.0 != turn {
                *entry = (turn, [false; 2]);
            }
            let first = !std::mem::replace(&mut entry.1[usize::from(slow)], true);
            (first, entry.1.iter().all(|tried| *tried))
        };
        // The hint is advisory: publishing it after the unlock can race a
        // concurrent update. A stale true makes `both_tried` take the lock and
        // re-read the authoritative map, which then decides; a stale false
        // skips that fast-path read, so the request pays one `calls_model`
        // projection, but `first_try` below still makes the authoritative map
        // read under the lock before deciding. Neither state changes a gate
        // decision. Keeping the hash and atomic store outside the critical
        // section shortens the only serialized part of the request path.
        self.hint.set(session, both);
        first
    }

    /// Whether both stages were already attempted for this turn/cycle. Checked
    /// before `calls_model`, which projects the whole log: a long turn that stays
    /// above the threshold must not pay that projection on every request after
    /// both attempts are spent.
    ///
    /// `first_try` marks slot 0 for the fast stage (`slow == false`) and slot 1
    /// for the slow one; only an ask whose `calls_model` returns true takes the
    /// slow slot. The built-in tail strategy always answers false, and a
    /// model-backed summarizer only when the ask is not an overflow stub and it
    /// has a settled span to summarize.
    ///
    /// Both slots are therefore spent only after the verdict flips inside the
    /// turn: an always-true verdict spends only the slow stage, so every later
    /// request still asks and `first_try` refuses the spent slot; an
    /// always-false verdict only spends the fast one. Neither stable verdict
    /// trips this gate — both are still asked on every request — and the
    /// optimization pays off once the verdict flips and both slots are spent.
    ///
    /// Read-only: the turn reset belongs to `first_try`, which every request
    /// that gets past this check still reaches. A request that cannot hit the
    /// gate pays one session hash + one atomic load; otherwise one map lookup
    /// and no allocation.
    ///
    /// This deliberately does not cache `calls_model`'s last verdict: a verdict
    /// that flips — overflow starts needing the stub, or enough turns settle —
    /// is the signal to spend the other stage, and skipping it could send a
    /// request the stub was about to shrink. A verdict that never flips is
    /// therefore still asked for on every request; the projection is skipped
    /// only after both stages have been spent.
    fn both_tried(&self, session: &str, turn: u64) -> bool {
        if !self.hint.hit(session) {
            return false;
        }
        let tried = self.tried.lock().expect("compaction attempts poisoned");
        tried
            .get(session)
            .is_some_and(|entry| entry.0 == turn && entry.1.iter().all(|tried| *tried))
    }
}

#[async_trait]
impl Waterfall<AgentRequest> for CompactBeforeRequest {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        let (Some(session), Some(compaction)) = (
            crate::agent::scoped(&self.ctx).service::<SessionSvc>(),
            self.ctx.service::<CompactionSvc>(),
        ) else {
            return next.run(req).await;
        };

        // Context pressure is measured from what the provider last reported,
        // not estimated from the text: the provider is the authority on its own
        // tokenizer.
        //
        // Measured against the running agent's own model, asked each time: a
        // model may state a compaction budget smaller than what it can hold.
        let window = crate::agent::scoped(&self.ctx)
            .service::<crate::seams::LlmSvc>()
            .map(|p| p.compaction_window())
            .unwrap_or(0);
        let used = session.last_prompt_tokens();

        let trigger_tokens = self
            .token_limit
            .map_or(window as f32 * self.threshold, |limit| {
                (window as f32 * self.threshold).min(limit as f32)
            });
        if window == 0 || used == 0 {
            // The resumed-session check has its own path below: a resumed
            // session's first request reports no usage yet, and the pressure
            // threshold must not silence the one moment worth acting on.
            let response = next.run(req).await?;
            self.after_first_request(&session, &compaction, window)
                .await;
            return Ok(response);
        }
        if (used as f32) < trigger_tokens {
            // This must stay ahead of both_tried: a low request is the one that
            // rearms, and the gate would otherwise skip it with the table still
            // spent, silencing the trigger until the next turn.
            self.gate.rearm(session.id());
            let response = next.run(req).await?;
            self.after_first_request(&session, &compaction, window)
                .await;
            return Ok(response);
        }
        if self.gate.both_tried(session.id(), session.current_turn()) {
            let response = next.run(req).await?;
            self.after_first_request(&session, &compaction, window)
                .await;
            return Ok(response);
        }

        let ask = CompactionAsk {
            history_limit: None,
            trigger: atomcode_kernel::message::CompactTrigger::Auto {
                utilization: used as f32 / window as f32,
            },
            window,
            used_tokens: used,
        };
        let slow = compaction.calls_model(&session, &ask);
        if !self
            .gate
            .first_try(session.id(), session.current_turn(), slow)
        {
            let response = next.run(req).await?;
            self.after_first_request(&session, &compaction, window)
                .await;
            return Ok(response);
        }
        if slow {
            super::recovery::notice(
                &self.ctx,
                crate::session::NoticeKind::Compacting,
                atomcode_config::i18n::t(atomcode_config::i18n::Msg::CompactingHistory)
                    .into_owned(),
            );
        }
        let result = compaction.compact_attempt(&session, &ask).await;
        if result.decision.is_none() && result.diagnostic.is_none() {
            // Past the trigger with nothing done is the state a session that
            // can never be compacted sits in until it overflows; once per
            // stage and turn (the gate), so a long turn says it once.
            tracing::info!(
                session_id = session.id(),
                turn = session.current_turn(),
                used_tokens = used,
                context_window = window,
                slow,
                "context past the compaction trigger; nothing to compact"
            );
        }
        if result.decision.is_none() {
            if let Some(reason) = result.diagnostic {
                degraded_notice(&self.ctx, &session, reason);
            }
        }
        if let Some(decision) = result.decision {
            crate::session::apply_compaction(&self.ctx, &session, decision);
            // Re-project: the request must carry the compacted history, and it
            // must still be exactly what the log says.
            reproject(req, &session);
        }
        let response = next.run(req).await?;
        self.after_first_request(&session, &compaction, window)
            .await;
        Ok(response)
    }
}

impl CompactBeforeRequest {
    /// The resumed-session check, run after a request has landed.
    ///
    /// Why after, and not ahead of the first request: that request is already
    /// on the wire with the whole stored history — no check placed before it
    /// could un-send anything — and the report it carries is the first
    /// authoritative size the resumed session has. Acting after it lands still
    /// beats waiting for the pressure threshold: the NEXT request rides whatever
    /// the fold left, instead of the whole history again.
    ///
    /// Latched per session: a resume is a fact of the session's start, not of
    /// every request after it. The latch is only set once the resume is
    /// confirmed, so a flag that never resolves to a resume does not spend the
    /// session's one chance at being told.
    async fn after_first_request(
        &self,
        session: &crate::session::SessionLog,
        compaction: &Arc<dyn Compaction>,
        window: u32,
    ) {
        if self.resume_policy == ResumePolicy::Off
            || self
                .resume_checked
                .lock()
                .expect("resume checks poisoned")
                .contains_key(session.id())
        {
            return;
        }
        // Only a session that actually resumed. A fresh session takes the
        // untouched path and keeps its latch unspent.
        if !crate::agent::scoped(&self.ctx)
            .service::<crate::seams::SessionDefaultsSvc>()
            .is_some_and(|d| d.resume)
        {
            return;
        }
        // Confirmed resume: this session's one check is spent, whatever comes
        // of it below.
        self.resume_checked
            .lock()
            .expect("resume checks poisoned")
            .insert(session.id().to_string(), ());
        if window == 0 {
            return;
        }
        // The size of the STORED projection, not the last report: a resumed
        // session's log still carries the previous runtime's final `Usage`, and
        // reading that would measure the old session's last request, not the
        // history that just came back. The estimate of the projection is the one
        // number that answers "how heavy is what I resumed into", and an
        // estimate is the right trade: the word it buys ("your history came back
        // heavy") only has to be roughly right, and `auto`'s fold is decided by
        // the strategy against the log itself, not by this number.
        let used: u32 = session
            .derive_messages()
            .iter()
            .map(Message::estimate_tokens)
            .sum();
        if used == 0 {
            return;
        }
        let utilization = used as f32 / window as f32;
        // "Heavy" is the same pressure the threshold above measures against: a
        // resumed session that comes back under it is not worth interrupting.
        if utilization < self.threshold {
            return;
        }
        let detail = atomcode_config::i18n::t(atomcode_config::i18n::Msg::ResumedHeavy {
            percent: (utilization * 100.0).round() as u32,
        })
        .into_owned();
        if self.resume_policy == ResumePolicy::Prompt {
            super::recovery::hint(&self.ctx, session.id(), detail);
            return;
        }
        // `Auto`: fold so the NEXT request rides less than the whole history. No
        // gate is consulted — this is the one-shot resume moment, latched above —
        // and the ask carries the resumed utilization so a strategy that can
        // answer model-free does. The fold is bound to be MODEL-FREE: a strategy
        // that would call a model for this ask is skipped and the prompt's word
        // stands instead, so `auto` never produces a summary bill.
        let ask = CompactionAsk {
            history_limit: None,
            trigger: atomcode_kernel::message::CompactTrigger::Auto { utilization },
            window,
            used_tokens: used,
        };
        if compaction.calls_model(session, &ask) {
            // Would call a model — `auto` promises no summary bill, so fall back
            // to the prompt rather than incur the call.
            super::recovery::hint(&self.ctx, session.id(), detail);
            return;
        }
        let result = compaction.compact_attempt(session, &ask).await;
        if let Some(decision) = result.decision {
            crate::session::apply_compaction(&self.ctx, session, decision);
            return;
        }
        // Nothing foldable model-free: the person still deserves to know the
        // history came back heavy, so the prompt's word stands instead of silence.
        super::recovery::hint(&self.ctx, session.id(), detail);
    }
}

/// Say that a summary could not be written and the history stands as it was.
pub(crate) fn degraded_notice(
    ctx: &Context,
    session: &crate::session::SessionLog,
    reason: atomcode_kernel::message::CompactionDiagnostic,
) {
    // Nothing old enough to fold is not a failure, and asking again changes
    // nothing.
    if reason == atomcode_kernel::message::CompactionDiagnostic::NotSmaller {
        tracing::info!(session_id = session.id(), "nothing to compact");
        return;
    }
    let bytes = session
        .derive_messages()
        .iter()
        .map(Message::compaction_size)
        .sum();
    super::recovery::notice(
        ctx,
        crate::session::NoticeKind::CompactionDegraded,
        atomcode_config::i18n::format_compaction_diagnostic(reason.code(), bytes, bytes, false),
    );
}

/// The request carries what the log now says, and nothing else: the system
/// prompt it opened with, then the conversation as projected.
pub(crate) fn reproject(req: &mut ModelRequest, session: &crate::session::SessionLog) {
    let mut messages: Vec<Message> = req
        .messages
        .iter()
        .take_while(|m| m.role == atomcode_kernel::message::Role::System && !m.synthetic)
        .cloned()
        .collect();
    if req.omitted_reasoning_rounds.is_empty() {
        messages.extend(session.derive_messages());
    } else {
        session.read_events(|events| {
            let omitted = super::truncation::omitted_reasoning_sources(req, events);
            messages.extend(
                crate::session::derive_traced(events)
                    .into_iter()
                    .filter(|message| !omitted.contains(&message.source))
                    .map(|message| message.message),
            );
        });
    }
    req.messages = messages;
}

pub struct CompactionPlugin;

#[async_trait]
impl Plugin for CompactionPlugin {
    fn name(&self) -> &'static str {
        "compaction-tail"
    }
    fn uses(&self) -> &'static [&'static str] {
        // It reads its own slot back through the context (so a later patch can
        // replace the strategy under it) and asks the model adapter for the
        // context window it is compacting against. `agent-notice-sink` is
        // where the trigger says a resumed session came back heavy.
        &["compaction", "llm", "agent-notice-sink"]
    }
    fn provides(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    fn description(&self) -> &'static str {
        "model-free history compaction: keep recent turns, summarize the rest"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: CompactionRow = parse(config)?;
        let _ = ctx
            .provide::<CompactionSvc>(Arc::new(TailCompaction {
                keep_turns: row.keep_turns,
            }))
            .map_err(|e| e.to_string())?;
        mount_compaction_trigger_with_policy(
            ctx,
            row.threshold,
            None,
            ResumePolicy::parse(&row.resume_policy),
        );
        Ok(())
    }
}

/// Mount the automatic-compaction trigger.
///
/// *When* to compact is one decision, and it lives here rather than inside a
/// strategy: a deployment that swaps the strategy for a model-written one still
/// wants compaction to fire at the same pressure. Both rows call this, and a
/// replacement strategy that forgot to would be a strategy that never runs.
pub fn mount_compaction_trigger(ctx: &Context, threshold: f32) {
    mount_compaction_trigger_with_limit(ctx, threshold, None);
}

/// Use the same bounded trigger with an optional earlier absolute token budget.
/// The provider's physical context window remains unchanged.
pub fn mount_compaction_trigger_with_limit(
    ctx: &Context,
    threshold: f32,
    token_limit: Option<u32>,
) {
    mount_compaction_trigger_with_policy(ctx, threshold, token_limit, ResumePolicy::default());
}

/// [`mount_compaction_trigger_with_limit`], with the resumed-session policy.
/// The policy only ever acts on the FIRST request of a resumed session; every
/// other request takes the same path as before.
pub fn mount_compaction_trigger_with_policy(
    ctx: &Context,
    threshold: f32,
    token_limit: Option<u32>,
    resume_policy: ResumePolicy,
) {
    let _ = ctx.on_waterfall::<AgentRequest>(
        Arc::new(CompactBeforeRequest {
            ctx: ctx.clone(),
            threshold,
            token_limit,
            gate: CompactionGate::new(),
            resume_policy,
            resume_checked: Mutex::new(HashMap::new()),
        }),
        false,
    );
}

// ---- tool-loop guard ----------------------------------------------------

#[derive(Debug, Deserialize)]
struct GuardRow {
    /// Warn the model after this many identical calls with identical results.
    #[serde(default = "default_warn")]
    warn_after: u32,
    /// End the turn after this many.
    #[serde(default = "default_stop")]
    stop_after: u32,
}

impl Default for GuardRow {
    fn default() -> Self {
        Self {
            warn_after: default_warn(),
            stop_after: default_stop(),
        }
    }
}

fn default_warn() -> u32 {
    3
}

fn default_stop() -> u32 {
    4
}

/// One session's run of identical calls. Kept per session: a lead, its members
/// and its `task` children all run through this one guard, and a run or a trip
/// that is not keyed by session lets one agent's calls stop another's turn.
#[derive(Default)]
struct LoopState {
    /// Hash of the (call signature, result) repeated consecutively this turn.
    last: u64,
    count: u32,
    tripped: bool,
}

/// What a guard keys on: the session whose turn this is.
fn guarded_session(ctx: &Context) -> String {
    crate::agent::scoped(ctx)
        .service::<SessionSvc>()
        .map(|session| session.id().to_owned())
        .unwrap_or_default()
}

fn digest(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

struct ToolLoopGuard {
    ctx: Context,
    state: Mutex<HashMap<String, LoopState>>,
    warn_after: u32,
    stop_after: u32,
}

/// A bounded wait on a live job is not a busy loop. The tool owns liveness;
/// neither stdout nor a diagnostic appended after the status can change it.
fn pending_background_wait(
    call: &atomcode_kernel::tool::ToolCall,
    result: &ToolResult,
    live: bool,
) -> bool {
    if !live || call.name != "bash_poll" || result.is_error {
        return false;
    }
    let Ok(args) = serde_json::from_str::<Value>(&call.arguments) else {
        return false;
    };
    if args
        .get("wait_ms")
        .filter(|wait| !wait.is_null())
        .is_some_and(|wait| !wait.as_u64().is_some_and(|ms| ms >= 1000))
    {
        return false;
    }
    true
}

/// The exact-repeat guard has stronger evidence than a generic "you repeated
/// yourself" reminder: this call already completed successfully with this same
/// model-visible result. Say that explicitly for state-update tools, otherwise a
/// weak model can read the unchanged result as a reason to submit the update yet
/// again. `todowrite` stays stateless and the session log stays authoritative;
/// this only explains what the successful repeated calls have already proved.
fn exact_repeat_warning(exec: &ToolExec, result: &ToolResult, count: u32) -> String {
    if exec.call.name == "todowrite" && !result.is_error {
        let correction = serde_json::from_str::<Value>(&exec.call.arguments)
            .ok()
            .and_then(|args| {
                match args.get("action").and_then(Value::as_str) {
                    Some("update") => {
                        let id = args.get("id")?.as_u64()?;
                        let status = args.get("status")?.as_str()?.trim();
                        (!status.is_empty()).then(|| {
                            format!(
                                "The unchanged result above has already reported Todo #{id} as \
                                 `{status}`. Because this update only sets that status, this \
                                 repeat made no logical state change."
                            )
                        })
                    }
                    // Replacing a list with the identical list is idempotent. `add` is
                    // deliberately excluded: repeating it really can append another item.
                    None if args.get("todos").is_some() => Some(
                        "The unchanged result above has already reported this full todo list. \
                         Replacing it with the identical list again made no logical state change."
                            .to_string(),
                    ),
                    Some("add") | Some(_) | None => None,
                }
            });
        if let Some(correction) = correction {
            return format!(
                "\n\n[tool-loop guard] This is identical successful `todowrite` call {count}. \
                 {correction} Do NOT call `todowrite` with these arguments again this turn. \
                 Continue with the next action, or finish without another tool call."
            );
        }
    }

    format!(
        "\n\n[tool-loop guard] This is call {count} with the same arguments and the same \
         result. The result above is unchanged, so another identical call will not make \
         progress. Do NOT call `{}` with these arguments again this turn. Change approach, \
         use different arguments, or finish without another tool call.",
        exec.call.name
    )
}

#[async_trait]
impl Waterfall<ToolsExecute> for ToolLoopGuard {
    async fn handle(&self, exec: &mut ToolExec, next: Next<'_, ToolsExecute>) -> ToolResult {
        let signature = format!("{}::{}", exec.call.name, exec.call.arguments);
        let (mut result, live) = if exec.call.name == "bash_poll" {
            let (result, pending) = BashPollTool::observe_pending(next.run(exec)).await;
            let live = pending.contains(&exec.call.id);
            if live && !result.is_error {
                BashPollTool::report_pending(&exec.call.id);
            }
            (result, live)
        } else {
            (next.run(exec).await, false)
        };
        let session = guarded_session(&self.ctx);
        let mut states = self.state.lock().expect("loop guard poisoned");
        let state = states.entry(session).or_default();
        if pending_background_wait(&exec.call, &result, live) {
            state.count = 0;
            return result;
        }
        let key = digest(format!("{signature}=>{}", result.content));
        // Only consecutive repetition counts: a call that made progress in
        // between is not a loop, and starting over here keeps it that way.
        if state.count == 0 || state.last != key {
            state.last = key;
            state.count = 0;
        }
        state.count += 1;
        let count = state.count;
        if count >= self.stop_after {
            state.tripped = true;
            result.is_error = true;
            result.content = format!(
                "[tool-loop guard] `{}` returned the same result {count} times. Stopping: \
                 repeating it will not make progress.",
                exec.call.name
            );
        } else if count >= self.warn_after {
            let warning = exact_repeat_warning(exec, &result, count);
            result.content.push_str(&warning);
        }
        result
    }
}

#[async_trait]
impl Listener<TurnStopping> for ToolLoopGuard {
    async fn call(&self, _progress: &TurnProgress) -> Option<StopReason> {
        let session = guarded_session(&self.ctx);
        let states = self.state.lock().expect("loop guard poisoned");
        states
            .get(&session)
            .is_some_and(|state| state.tripped)
            .then_some(StopReason::ToolLoopDetected)
    }
}

/// The coarse fuse: the same calls, round after round, whatever they returned.
///
/// The exact guard above needs the *results* to match too, which is the right
/// bar for "this is definitely stuck". It misses the case that actually burns a
/// budget: a call whose output varies slightly every time — a timestamp, a
/// counter, a directory listing that keeps changing — issued identically for
/// round after round. Nothing matches, so nothing trips, and the turn runs to
/// its cap.
///
/// So this one keys on the call signature alone, with a higher threshold: nudge
/// first, and only stop if the nudge does not change anything.
///
/// **Waiting is not looping.** A round whose calls ran for `poll_after` or
/// longer is not counted: that is the model watching something that takes time
/// — the same `sh -c 'while …; do sleep 55; done; grep …'` every round while a
/// 1237-case regression creeps from 1115 to 1147 — and it was stopped at round
/// six of a job that was going fine. A loop this fuse exists for burns a round
/// in seconds; one that spends minutes per round is spending neither tokens nor
/// the budget fast, and still meets every other stop (round cap, runaway fuse,
/// a person).
/// Successful bounded background waits are also excluded even when they return
/// sooner: output or exit can wake one before `poll_after`.
struct RepeatFuse {
    ctx: Context,
    nudge_at: u32,
    stop_at: u32,
    /// `None`: every round counts, however long it ran.
    poll_after: Option<std::time::Duration>,
    /// Per session, for the same reason as the exact guard's.
    state: Mutex<HashMap<String, RepeatState>>,
    malformed: Mutex<HashMap<String, MalformedRound>>,
}

struct MalformedRound {
    turn: u64,
    step: u32,
    repeated: bool,
}

#[derive(Default)]
struct RepeatState {
    /// Hash of the round's signature, retained only for this turn.
    signature: u64,
    rounds: u32,
    nudged: bool,
    /// The session owed the nudge, said once its round's results are logged.
    owed: Option<Arc<crate::session::SessionLog>>,
}

const REPEAT_NUDGE: &str = "\
You have issued the SAME tool call with the SAME arguments several rounds in a row. Stop \
repeating it and change your approach. If you are trying to ask the user something, do not \
print it with a shell command — end your turn with a plain-text question. If the task is done, \
reply with a short summary and no tool calls. If you are blocked, say what you need.";

#[async_trait]
impl Waterfall<ToolsExecuteBatch> for RepeatFuse {
    async fn handle(
        &self,
        batch: &mut ToolBatch,
        next: Next<'_, ToolsExecuteBatch>,
    ) -> Vec<ToolResult> {
        // A round with no tool calls is not a repeat of anything — it is the
        // model talking. Counting it made three plain answers in a row look
        // like a loop.
        if batch.calls.is_empty() {
            return next.run(batch).await;
        }
        let signature = digest(atomcode_kernel::agent::round_tool_signature(&batch.calls));
        let session_id = guarded_session(&self.ctx);
        let rounds = {
            let mut states = self.state.lock().expect("repeat fuse poisoned");
            let state = states.entry(session_id.clone()).or_default();
            if state.signature == signature {
                state.rounds += 1;
            } else {
                state.signature = signature;
                state.rounds = 1;
                state.nudged = false;
            }
            state.rounds
        };

        let started = tokio::time::Instant::now();
        let (mut results, pending, rejected) =
            if batch.calls.iter().any(|call| call.name == "bash_poll") {
                let (results, pending) = BashPollTool::observe_pending(next.run(batch)).await;
                (results, pending, Default::default())
            } else if batch
                .calls
                .iter()
                .all(|call| crate::exec::malformed_tool_name(&call.name))
            {
                let (results, rejected) =
                    crate::exec::observe_malformed_rejections(next.run(batch)).await;
                (results, Default::default(), rejected)
            } else {
                (
                    next.run(batch).await,
                    Default::default(),
                    Default::default(),
                )
            };
        if let Some(session) = crate::agent::scoped(&self.ctx).service::<SessionSvc>() {
            let mut malformed = self.malformed.lock().expect("repeat fuse poisoned");
            // A mixed batch can still make progress. Count only fully rejected
            // rounds, so a fresh id or a changing garbage suffix buys no retry.
            if results.len() == batch.calls.len()
                && rejected.len() == batch.calls.len()
                && results
                    .iter()
                    .all(|result| result.is_error && rejected.contains(&result.call_id))
            {
                let repeated = malformed.get(session.id()).is_some_and(|previous| {
                    previous.turn == batch.turn && previous.step.checked_add(1) == Some(batch.step)
                });
                malformed.insert(
                    session.id().to_owned(),
                    MalformedRound {
                        turn: batch.turn,
                        step: batch.step,
                        repeated,
                    },
                );
                if repeated {
                    for result in &mut results {
                        result.content = "Stopped after the model returned malformed tool names again. These calls were not executed.".into();
                    }
                    return results;
                }
            } else {
                malformed.remove(session.id());
            }
        }

        // It waited: a watch, not a loop. Not counted, and not nudged — the
        // same call next round starts the count afresh.
        if self
            .poll_after
            .is_some_and(|after| started.elapsed() >= after)
            || batch.calls.iter().any(|call| {
                results.iter().any(|result| {
                    result.call_id == call.id
                        && pending_background_wait(call, result, pending.contains(&call.id))
                })
            })
        {
            let mut states = self.state.lock().expect("repeat fuse poisoned");
            if let Some(state) = states
                .get_mut(&session_id)
                .filter(|state| state.signature == signature)
            {
                state.rounds = 0;
            }
            return results;
        }

        if rounds >= self.nudge_at {
            let mut states = self.state.lock().expect("repeat fuse poisoned");
            let state = states.entry(session_id).or_default();
            if !state.nudged {
                state.nudged = true;
                // Owed, not said: this batch's results are logged only after
                // the waterfall returns, and a nudge committed now would sit
                // between the calls and their results — the request a provider
                // rejects with "insufficient tool messages following
                // tool_calls message". Said at the round's `StepEnd` instead.
                state.owed = crate::agent::scoped(&self.ctx).service::<SessionSvc>();
            }
        }
        results
    }
}

impl RepeatFuse {
    /// Say the owed nudge, once the round that earned it has logged its results.
    fn on_committed(&self, committed: &crate::session::Committed) {
        // Another guard can end the turn before this one reaches its limit.
        // Neither the count nor an outstanding nudge belongs to the next turn.
        if matches!(committed.event, SessionEvent::TurnEnd { .. }) {
            self.state
                .lock()
                .expect("repeat fuse poisoned")
                .remove(&committed.session);
            self.malformed
                .lock()
                .expect("repeat fuse poisoned")
                .remove(&committed.session);
            return;
        }
        if !matches!(committed.event, SessionEvent::StepEnd { .. }) {
            return;
        }
        // Taken under the lock, said outside it: committing re-enters this
        // listener through `SessionEventCommitted`.
        let session = {
            let mut states = self.state.lock().expect("repeat fuse poisoned");
            states
                .get_mut(&committed.session)
                .and_then(|state| state.owed.take())
        };
        let Some(session) = session else {
            return;
        };
        // Logged as a fact with provenance, like every other thing the harness
        // tells the model on its own initiative.
        crate::session::commit(
            &self.ctx,
            &session,
            SessionEvent::Injected {
                turn: session.current_turn(),
                text: REPEAT_NUDGE.to_string(),
                origin: InjectionOrigin::Continuation,
            },
        );
    }
}

#[async_trait]
impl Listener<TurnStopping> for RepeatFuse {
    async fn call(&self, progress: &TurnProgress) -> Option<StopReason> {
        if let Some(session) = crate::agent::scoped(&self.ctx).service::<SessionSvc>() {
            let malformed = self.malformed.lock().expect("repeat fuse poisoned");
            if malformed.get(session.id()).is_some_and(|round| {
                round.turn == progress.turn && round.step == progress.rounds && round.repeated
            }) {
                return Some(StopReason::ToolLoopDetected);
            }
        }
        let session = guarded_session(&self.ctx);
        let states = self.state.lock().expect("repeat fuse poisoned");
        states
            .get(&session)
            .is_some_and(|state| state.rounds >= self.stop_at)
            .then_some(StopReason::ToolLoopDetected)
    }
}

pub struct RepeatFusePlugin;

#[async_trait]
impl Plugin for RepeatFusePlugin {
    fn name(&self) -> &'static str {
        "repeat-fuse"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    fn description(&self) -> &'static str {
        "nudge, then stop, when the same calls repeat regardless of what they return"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        #[derive(Deserialize)]
        struct Row {
            #[serde(default = "default_nudge_at")]
            nudge_at: u32,
            #[serde(default = "default_stop_at")]
            stop_at: u32,
            /// A round that ran this long is a wait, not a repeat; `0`
            /// disables this elapsed-time exemption. Live bounded background
            /// waits remain exempt independently of their duration.
            #[serde(default = "default_poll_after_secs")]
            poll_after_secs: u64,
        }
        fn default_nudge_at() -> u32 {
            3
        }
        fn default_stop_at() -> u32 {
            6
        }
        fn default_poll_after_secs() -> u64 {
            60
        }
        let (nudge_at, stop_at, poll_after_secs) = if config.is_null() {
            (
                default_nudge_at(),
                default_stop_at(),
                default_poll_after_secs(),
            )
        } else {
            let row: Row =
                serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?;
            (row.nudge_at, row.stop_at, row.poll_after_secs)
        };
        if nudge_at >= stop_at {
            return Err("nudge_at must be lower than stop_at".into());
        }
        let fuse = Arc::new(RepeatFuse {
            ctx: ctx.clone(),
            nudge_at,
            stop_at,
            poll_after: (poll_after_secs > 0)
                .then(|| std::time::Duration::from_secs(poll_after_secs)),
            state: Mutex::new(HashMap::new()),
            malformed: Mutex::new(HashMap::new()),
        });
        let _ = ctx.on_waterfall::<ToolsExecuteBatch>(fuse.clone(), false);
        let _ = ctx.on_serial::<TurnStopping>(fuse.clone());
        let _ = ctx.on_emit::<crate::events::SessionEventCommitted>(move |committed| {
            fuse.on_committed(committed)
        });
        Ok(())
    }
}

pub struct ToolLoopGuardPlugin;

#[async_trait]
impl Plugin for ToolLoopGuardPlugin {
    fn name(&self) -> &'static str {
        "tool-loop-guard"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    fn description(&self) -> &'static str {
        "warn, then stop, when the same call keeps returning the same result"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: GuardRow = parse(config)?;
        if row.warn_after >= row.stop_after {
            return Err("warn_after must be lower than stop_after".into());
        }
        let guard = Arc::new(ToolLoopGuard {
            ctx: ctx.clone(),
            state: Mutex::new(HashMap::new()),
            warn_after: row.warn_after,
            stop_after: row.stop_after,
        });
        let _ = ctx.on_waterfall::<ToolsExecute>(guard.clone(), false);
        let _ = ctx.on_serial::<TurnStopping>(guard.clone());
        // TurnStopping short-circuits when another policy stops the turn.
        let _ = ctx.on_emit::<crate::events::SessionEventCommitted>(move |committed| {
            if matches!(committed.event, SessionEvent::TurnEnd { .. }) {
                guard
                    .state
                    .lock()
                    .expect("loop guard poisoned")
                    .remove(&committed.session);
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod focused_policy_tests {
    use super::{
        exact_repeat_warning, jittered_retry_backoff, pending_background_wait, retry_backoff,
    };
    use crate::events::{Authorization, ToolExec};
    use atomcode_kernel::tool::{ToolCall, ToolResult};
    use std::time::Duration;

    #[test]
    fn settled_span_excludes_undone_and_recent_prompts() {
        use crate::session::{SessionEvent, SessionLog};
        let log = SessionLog::new("settled");
        for prompt in ["kept", "undone"] {
            let turn = log.next_turn();
            log.append(SessionEvent::UserMessage {
                turn,
                text: prompt.into(),
                images: vec![],
            });
        }
        let boundary = log.append(SessionEvent::Interrupted {
            turn: 2,
            undone: true,
        });
        let turn = log.next_turn();
        log.append(SessionEvent::UserMessage {
            turn,
            text: "recent".into(),
            images: vec![],
        });
        assert!(super::settled_span(&log, 3).is_none());
        let span = super::settled_span(&log, 1).unwrap();
        assert_eq!(span.through, boundary);
        assert_eq!(span.prompts, ["kept"]);
    }

    const BASE: Duration = Duration::from_secs(3);
    const CAP: Duration = Duration::from_secs(30);

    #[test]
    fn jitter_is_bounded_and_still_varies_at_the_cap() {
        for baseline in [Duration::ZERO, BASE, CAP, Duration::MAX] {
            let floor = baseline - baseline / 5;
            assert_eq!(jittered_retry_backoff(baseline, None, 0), floor);
            assert_eq!(jittered_retry_backoff(baseline, None, 1000), baseline);
            for seed in [1, 500, 999, u64::MAX] {
                let wait = jittered_retry_backoff(baseline, None, seed);
                assert!(wait >= floor && wait <= baseline);
            }
        }
        assert!(jittered_retry_backoff(CAP, None, 0) < CAP);
    }

    #[test]
    fn jitter_never_changes_server_waits_including_the_zero_hint_floor() {
        for hint in [
            Duration::ZERO,
            Duration::from_secs(20),
            Duration::from_secs(6000),
        ] {
            let baseline = retry_backoff(1, BASE, CAP, Some(hint));
            for seed in [0, 500, 1000, u64::MAX] {
                assert_eq!(jittered_retry_backoff(baseline, Some(hint), seed), baseline);
            }
        }
    }

    #[test]
    fn doubling_backoff_grows_and_stops_at_the_cap() {
        // 1-based attempt → 3, 6, 12, 24, then pinned at the cap.
        assert_eq!(retry_backoff(1, BASE, CAP, None), Duration::from_secs(3));
        assert_eq!(retry_backoff(2, BASE, CAP, None), Duration::from_secs(6));
        assert_eq!(retry_backoff(3, BASE, CAP, None), Duration::from_secs(12));
        assert_eq!(retry_backoff(4, BASE, CAP, None), Duration::from_secs(24));
        assert_eq!(retry_backoff(5, BASE, CAP, None), CAP);
        assert_eq!(retry_backoff(6, BASE, CAP, None), CAP);
        // A large configured count must neither overflow the shift nor pass the cap.
        assert_eq!(retry_backoff(100, BASE, CAP, None), CAP);
    }

    #[test]
    fn a_retry_after_hint_is_never_shortened() {
        // The server's word beats the schedule…
        assert_eq!(
            retry_backoff(1, BASE, CAP, Some(Duration::from_secs(20))),
            Duration::from_secs(20)
        );
        // …a zero hint is floored so the client never busy-spins…
        assert_eq!(
            retry_backoff(3, BASE, CAP, Some(Duration::ZERO)),
            Duration::from_secs(1)
        );
        // …and the delay calculation must never shorten a server hint.
        // The handler refuses this wait before scheduling it.
        assert_eq!(
            retry_backoff(1, BASE, CAP, Some(Duration::from_secs(6000))),
            Duration::from_secs(6000)
        );
    }

    fn exec(name: &str, arguments: &str) -> ToolExec {
        ToolExec {
            call: ToolCall {
                id: "call-1".to_string(),
                name: name.to_string(),
                arguments: arguments.to_string(),
            },
            turn: 1,
            round: 3,
            authorization: Authorization::default(),
            working_dir: std::path::PathBuf::from("."),
        }
    }

    #[test]
    fn only_successful_bounded_waits_on_live_jobs_are_polling() {
        for (name, args, live, is_error, pending) in [
            ("bash_poll", r#"{"job_id":"bg-1"}"#, true, false, true),
            ("bash_poll", r#"{"wait_ms":null}"#, true, false, true),
            (
                "bash_poll",
                r#"{"wait_ms":18446744073709551615}"#,
                true,
                false,
                true,
            ),
            ("bash_poll", r#"{"wait_ms":0}"#, true, false, false),
            ("bash_poll", r#"{"wait_ms":999}"#, true, false, false),
            ("bash_poll", r#"{"wait_ms":1000}"#, true, false, true),
            ("bash_poll", "{}", false, false, false),
            ("bash_poll", "{}", true, true, false),
            ("read_file", "{}", true, false, false),
            ("bash_poll", r#"{"wait_ms":-1}"#, true, false, false),
            ("bash_poll", "invalid", true, false, false),
        ] {
            let exec = exec(name, args);
            let result = ToolResult {
                call_id: exec.call.id.clone(),
                content: if live {
                    "localized output"
                } else {
                    "status: running"
                }
                .into(),
                is_error,
                images: Vec::new(),
            };
            assert_eq!(
                pending_background_wait(&exec.call, &result, live),
                pending,
                "{name} {args}"
            );
        }
    }

    #[test]
    fn repeated_todo_update_says_the_same_status_will_not_change_state_again() {
        let exec = exec(
            "todowrite",
            r#"{"action":"update","id":4,"status":"completed"}"#,
        );
        let warning = exact_repeat_warning(
            &exec,
            &ToolResult {
                call_id: "call-1".to_string(),
                content: "#4 → completed".to_string(),
                is_error: false,
                images: Vec::new(),
            },
            3,
        );

        assert!(
            warning.contains("reported Todo #4 as `completed`"),
            "{warning}"
        );
        assert!(warning.contains("no logical state change"), "{warning}");
        assert!(warning.contains("Do NOT call `todowrite`"), "{warning}");
    }

    #[test]
    fn a_failed_todo_call_does_not_claim_that_the_state_was_applied() {
        let exec = exec(
            "todowrite",
            r#"{"action":"update","id":99,"status":"completed"}"#,
        );
        let warning = exact_repeat_warning(
            &exec,
            &ToolResult {
                call_id: "call-1".to_string(),
                content: "unknown task".to_string(),
                is_error: true,
                images: Vec::new(),
            },
            3,
        );

        assert!(!warning.contains("already `completed`"), "{warning}");
        assert!(warning.contains("Change approach"), "{warning}");
    }

    #[test]
    fn repeated_todo_add_is_not_described_as_a_no_op() {
        let exec = exec("todowrite", r#"{"action":"add","content":"run tests"}"#);
        let warning = exact_repeat_warning(
            &exec,
            &ToolResult {
                call_id: "call-1".to_string(),
                content: "Added task: run tests".to_string(),
                is_error: false,
                images: Vec::new(),
            },
            3,
        );

        assert!(!warning.contains("no logical state change"), "{warning}");
        assert!(warning.contains("Change approach"), "{warning}");
    }
}

/// 轮次预算的语义。单独一个模块，因为上面的判据只需要纯函数与数据，
/// 而这个判据要 `RoundCap` 与 `TurnProgress`。
#[cfg(test)]
mod round_budget_tests {
    use super::{RoundCap, TurnProgress};
    use crate::seams::StopReason;
    use atomcode_plexus::Listener;
    use std::time::Duration;

    #[test]
    fn grants_expire_only_for_the_ending_turn_or_removed_agent() {
        let cap = RoundCap::fuse(5, 0);
        cap.granted
            .lock()
            .unwrap()
            .extend([("a".into(), (2, 5)), ("b".into(), (1, 5))]);
        cap.release_grant("a", Some(1));
        assert_eq!(cap.granted.lock().unwrap().len(), 2);
        cap.release_grant("a", Some(2));
        assert!(cap.granted.lock().unwrap().contains_key("b"));
        cap.release_grant("b", None);
        assert!(cap.granted.lock().unwrap().is_empty());
    }

    /// **`0` 是「不限」，不是「立刻停」。**
    ///
    /// coding 引擎对同一个旋钮就是这么定义的（`parts.rs` / `assemble.rs`:
    /// `if cfg.max_rounds != 0 { builder.max_rounds(…) }`）。而这里的判断是
    /// `rounds >= max_rounds`，`rounds` 数的是**已完成**的步数 —— 所以照字面读
    /// `0` 会在回合的第一个请求之前就把它停掉：一个什么也做不了的会话。
    ///
    /// 这不是理论风险，是把「原引擎不限轮次」的配置映射过来时的必经之路：忘了
    /// 特判就把会话废掉，而不是仅仅收紧上限。所以判据钉住两个方向：`0` 必须**永
    /// 不**因轮次而停，正数必须在**恰好**那么多轮时停（不能因为加了 `> 0` 而把
    /// 正数路径也改宽）。
    #[tokio::test]
    async fn zero_rounds_means_unlimited_and_a_positive_cap_still_fires() {
        let at = |rounds: u32| TurnProgress {
            turn: 1,
            rounds,
            tool_calls: 0,
            used_tokens: 0,
            elapsed: Duration::ZERO,
            continuing: true,
        };
        let unlimited = RoundCap::fuse(0, 0);
        // Swept rather than checked at one value: "stopped at round 0" and
        // "stopped at round 10 000" are the two ways an unlimited budget can
        // still be wrong, and only one of them is near the boundary.
        for rounds in [0u32, 1, 2, 24, 25, 10_000] {
            assert_eq!(
                unlimited.call(&at(rounds)).await,
                None,
                "`max_rounds = 0` must never stop a turn for its round count, \
                 but it did at {rounds} rounds"
            );
        }

        let capped = RoundCap::fuse(5, 0);
        assert_eq!(capped.call(&at(4)).await, None, "one under the budget");
        assert_eq!(
            capped.call(&at(5)).await,
            Some(StopReason::MaxRounds),
            "the budget is inclusive: the sixth round must not start"
        );

        // And a deadline still works with the round budget switched off — the
        // pair is why this is a guard in `call` rather than a row that is simply
        // not mounted when `0`.
        let deadline_only = RoundCap::fuse(0, 30);
        let mut late = at(3);
        late.elapsed = Duration::from_secs(31);
        assert_eq!(
            deadline_only.call(&late).await,
            Some(StopReason::StoppedByPolicy),
            "an unlimited round budget must not disable the deadline"
        );
    }
}

#[cfg(test)]
mod hint_tests {
    use super::{session_key, GateHint};

    #[test]
    fn the_gate_hint_is_per_session() {
        let hint = GateHint::new();
        let a = "session-a";
        let b = (0..1_000)
            .map(|i| format!("session-b{i}"))
            .find(|b| GateHint::slot(session_key(a)) != GateHint::slot(session_key(b)))
            .expect("a session with a distinct hint slot");

        hint.set(a, true);
        assert!(hint.hit(a));
        assert!(!hint.hit(&b));

        hint.set(&b, true);
        assert!(
            hint.hit(a),
            "another session must not evict this one's hint"
        );
        assert!(hint.hit(&b));

        hint.set(a, false);
        assert!(!hint.hit(a));
        assert!(hint.hit(&b));
    }
}

#[cfg(test)]
mod gate_tests {
    use super::{session_key, CompactionGate, GateHint};

    #[test]
    fn a_slot_collision_only_loses_the_hint() {
        let a = "session-a";
        let b = (0..1_000)
            .map(|i| format!("session-collide{i}"))
            .find(|b| GateHint::slot(session_key(a)) == GateHint::slot(session_key(b)))
            .expect("a colliding session key");
        let gate = CompactionGate::new();

        assert!(gate.first_try(a, 7, true));
        assert!(gate.first_try(a, 7, false));
        assert!(gate.both_tried(a, 7));

        // B's first_try writes the same hint slot and evicts A's hint.
        assert!(gate.first_try(&b, 7, true));
        assert!(!gate.both_tried(a, 7));

        // The map under the lock is still authoritative: A's slots stay spent.
        assert!(!gate.first_try(a, 7, true));
        assert!(!gate.first_try(a, 7, false));
    }

    #[test]
    fn a_rearm_behind_a_stale_hint_still_reopens_the_gate() {
        let gate = CompactionGate::new();

        assert!(gate.first_try("s", 3, false));
        assert!(gate.first_try("s", 3, true));
        assert!(gate.both_tried("s", 3));

        // rearm keeps the hint set on purpose; the map under the lock must
        // still answer false so the next request can compact again.
        gate.rearm("s");
        assert!(!gate.both_tried("s", 3));
        assert!(gate.first_try("s", 3, false));
        assert!(gate.first_try("s", 3, true));
        assert!(gate.both_tried("s", 3));
    }

    #[test]
    fn sessions_do_not_silence_each_other() {
        let gate = CompactionGate::new();

        assert!(gate.first_try("a", 7, true));
        assert!(gate.first_try("a", 7, false));
        assert!(gate.both_tried("a", 7));

        assert!(!gate.both_tried("b", 7));
        assert!(gate.first_try("b", 7, true));
        assert!(gate.first_try("b", 7, false));
        assert!(gate.both_tried("b", 7));

        // B spending both does not reset A's spent slots.
        assert!(!gate.first_try("a", 7, true));
        assert!(!gate.first_try("a", 7, false));

        // A new turn rearms A; B's own turn stays spent.
        assert!(gate.first_try("a", 8, true));
        assert!(!gate.first_try("b", 7, true));

        gate.rearm("a");
        assert!(!gate.both_tried("a", 8));
        assert!(gate.first_try("a", 8, true));
    }
}
