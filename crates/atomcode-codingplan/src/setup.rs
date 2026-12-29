// crates/atomcode-core/src/coding_plan/setup.rs
//
// Orchestrator for the 4-step CodingPlan flow. Single `run` entrypoint
// shared by the CLI subcommand and the TUI slash command; both render
// the returned `SetupReport` their own way (stdout vs. body scrollback).
//
// Failure policy (matches product spec D5):
//
//   Step 1 Login  — if not logged in and OAuth fails → bail out (nothing
//                   downstream works without a token).
//   Step 2 Claim  — `duplicate=true` means "already claimed / in review"
//                   — report it as a skip, NOT an error, and continue.
//                   Transport/5xx errors → bail (server is in a bad state).
//   Step 3 Models — empty list or request failure → bail. The whole point
//                   of the flow is setting up providers; without models
//                   we have nothing to install. If a duplicate claim does
//                   not identify the held tier, status must confirm it before
//                   fetching models.
//   Step 4 Status — warn-only. The plan is already set up; a failed
//                   status fetch just means we can't show the quota
//                   widget. User can retry with `/codingplan` later.
//
// Provider mutation (D2 + D4):
//
//   - All previously-created `AtomGit*` entries are wiped before inserts.
//     Since CodingPlan is the authoritative source of truth for the
//     model list, keeping stale names around would confuse `/model`.
//   - Single model → one provider named `AtomGit`.
//   - Multiple models → one provider per model, named
//     `AtomGit-{display_model_name}` with `/` → `-` (keeps config.toml
//     section names clean — `[providers.AtomGit-moonshotai-Kimi-K2]`).
//   - A valid non-CodingPlan default is preserved. A CodingPlan selection is
//     preserved by model identity when still available; otherwise use the first
//     available model in API order.

use anyhow::{Context, Result};
use atomcode_config::i18n::{t as pt, Msg as PMsg};
use std::sync::Arc;

use super::client::{is_auth_expired, Client};
#[cfg(test)]
use super::types::RateLimitWindow;
use super::types::{ModelEntry, PlanType, StatusResponse};
use atomcode_auth as auth;
// Single source of truth for the CodingPlan provider-name predicate.
use atomcode_config::config::is_codingplan_provider_name;
use atomcode_config::config::provider::{
    ModelProfileConfig, ProviderAccountConfig, ProviderConfig,
};
use atomcode_config::config::Config;

/// Resolve the LLM gateway base URL for CodingPlan-managed providers, used
/// when the `models-v3` payload doesn't carry a per-model `base_url`.
///
/// Resolved by [`atomcode_config::endpoints::codingplan_llm_base_url`]: the
/// `ATOMCODE_CODINGPLAN_LLM_BASE_URL` override, else the deployment profile's
/// default. Cached there, so every provider registered by
/// `step_models_and_register` lands on the same host even if the env changes
/// mid-flight.
///
/// Whether requests to this gateway are *signed* is a separate question owned
/// by `gateway_crypto::is_atomgit_gateway` — signing engages only for the
/// vendor gateway hosts and only in an official build.
///
/// Returns `String` because callers need an owned URL
/// (e.g. `ProviderConfig::base_url: Option<String>`).
fn codingplan_llm_base_url() -> String {
    atomcode_config::endpoints::codingplan_llm_base_url().to_string()
}

/// Provider type for the AtomGit LLM gateway (it's OpenAI-compatible).
const PROVIDER_TYPE: &str = "openai";

/// Minimum context window enforced for every CodingPlan model, regardless of the
/// server-declared (or omitted) value. The AtomGit gateway reports a
/// conservative 64k for several models; we floor at 128k so the client doesn't
/// compact/refuse long turns the gateway can actually serve. A larger server
/// window (e.g. Claude's 200k) is kept as-is.
const MIN_CONTEXT_WINDOW: usize = 128_000;

/// Prefix used for every coding-plan-managed provider name. Resolved by
/// `atomcode_config` so the write side and the recognition side
/// (`is_codingplan_provider_name`) can never disagree about it.
fn provider_prefix() -> &'static str {
    atomcode_config::endpoints::codingplan_provider_prefix()
}

/// Result of one orchestrator step. Distinct from `Result` because
/// "already done / idempotent skip" is a first-class outcome, not an
/// error — the report needs to tell the user "you already claimed this
/// last week" in the same place it'd tell them "just claimed".
#[derive(Debug, Clone)]
pub enum StepResult<T> {
    /// Step ran and completed with the carried payload.
    Ok(T),
    /// Step was idempotent-skipped (already logged in, already claimed).
    /// The string is a human-readable reason for display.
    Skipped(String),
    /// Step failed. The string is a human-readable error.
    Err(String),
}

impl<T> StepResult<T> {
    pub fn is_err(&self) -> bool {
        matches!(self, StepResult::Err(_))
    }
    pub fn is_ok_or_skipped(&self) -> bool {
        !self.is_err()
    }
}

/// Describes how the auto-detected vision_preprocessor_provider was
/// (or was not) updated by `step_models_and_register`. Surfaces in
/// `SetupReport::render` so the user can see what happened to that
/// config knob across the /codingplan flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisionPreprocessorOutcome {
    /// Field was None and remains None (no VL/OCR in list).
    UnchangedNone,
    /// Field was a non-AtomGit user-supplied value; preserved.
    /// Carries the value for display.
    UserSupplied(String),
    /// Field was None or a stale AtomGit-* key; auto-pointed at a
    /// vision-capable provider in the freshly-installed list.
    /// Carries the new key.
    AutoSet(String),
    /// Field was an AtomGit-* key but the new list has no VL/OCR
    /// candidate, so the field was cleared to None to avoid pointing
    /// at a wiped provider key.
    Cleared,
}

impl SetupReport {
    /// Render as a multi-line plain-text block for stdout / TUI body.
    /// Shared by the CLI subcommand and the `/codingplan` slash command
    /// so the visual contract stays consistent.
    pub fn render(&self) -> String {
        use atomcode_config::i18n::{t, Msg};

        let mut out = String::new();
        out.push_str(&t(Msg::CpSetupHeader));

        // Step 1: login
        match &self.login {
            StepResult::Ok(info) => {
                let who = info.display_name.as_deref().unwrap_or(&info.username);
                let email = info.email.as_deref().unwrap_or("—");
                out.push_str(&t(Msg::CpLoggedIn {
                    who,
                    username: &info.username,
                    email,
                }));
            }
            StepResult::Skipped(reason) => {
                out.push_str(&t(Msg::CpStepSkipped { reason }));
            }
            StepResult::Err(msg) => {
                out.push_str(&t(Msg::CpLoginFailed { error: msg }));
            }
        }

        // Step 2: claim. When `claim_attempts` is populated (production
        // path), emit one row per *successful* tier — refused / errored
        // intermediates (e.g. "Max 套餐尚未开放") are suppressed so the
        // happy-path output collapses to a single "Pro 生效" line. If
        // no tier succeeded, fall through to a single failure row using
        // `self.claim` so the user still gets a signal. When empty
        // (login-cascade suppression OR legacy test fixtures), fall
        // back to the legacy single-row path.
        if !self.claim_attempts.is_empty() {
            let mut any_success = false;
            for attempt in &self.claim_attempts {
                let tier = attempt.tier.as_str();
                match &attempt.outcome {
                    TierOutcome::Claimed { plan_name, .. } => {
                        // A fresh claim can use the requested tier when an older
                        // gateway omits the name.
                        let plan = if plan_name.is_empty() {
                            format!("CodingPlan {tier}")
                        } else {
                            plan_name.clone()
                        };
                        out.push_str(&t(Msg::CpClaimTierSucceeded { plan: &plan }));
                        any_success = true;
                    }
                    TierOutcome::AlreadyHeld { plan_name, .. } => {
                        let plan = if PlanType::from_plan_name(plan_name).is_some() {
                            Some(plan_name.as_str())
                        } else if let StepResult::Ok(status) = &self.status {
                            status
                                .codingplan_free
                                .as_ref()
                                .map(|plan| plan.plan_name.as_str())
                                .filter(|name| PlanType::from_plan_name(name).is_some())
                        } else {
                            None
                        };
                        if let Some(plan) = plan {
                            out.push_str(&t(Msg::CpClaimTierAlreadyHeld { plan }));
                            any_success = true;
                        }
                    }
                    TierOutcome::Refused { .. } | TierOutcome::Errored { .. } => {
                        // Silently skipped — failures in the
                        // tier cascade are noise once any other tier
                        // succeeds, and even an all-fail run gets one
                        // consolidated row below instead of three.
                    }
                }
            }
            if !any_success {
                if let StepResult::Err(msg) = &self.claim {
                    // Pick the freshest non-empty source for the body:
                    // overall Err first, then walk attempts in reverse
                    // so the last tier's server message wins. Avoids a
                    // dangling `— ` when the overall Err was scrubbed
                    // empty by the cascade builder.
                    let body = if !msg.is_empty() {
                        msg.clone()
                    } else {
                        self.claim_attempts
                            .iter()
                            .rev()
                            .find_map(|a| match &a.outcome {
                                TierOutcome::Refused { message } if !message.is_empty() => {
                                    Some(format!("{}: {}", a.tier.as_str(), message))
                                }
                                TierOutcome::Errored { error } if !error.is_empty() => {
                                    Some(format!("{}: {}", a.tier.as_str(), error))
                                }
                                _ => None,
                            })
                            .unwrap_or_default()
                    };
                    if body.is_empty() {
                        // Truly nothing to say — render the prefix
                        // without a trailing em-dash body. Edge case:
                        // every tier responded success=false with no
                        // message AND no error text.
                        out.push_str(&t(Msg::CpClaimFailedBare));
                    } else {
                        out.push_str(&t(Msg::CpClaimFailed {
                            error: &truncate_inline(&body, 150),
                        }));
                    }
                }
            }
        } else {
            match &self.claim {
                StepResult::Ok(info) => {
                    let fallback = t(Msg::CpClaimSuccessFallback);
                    let message = if info.message.is_empty() {
                        fallback.as_ref()
                    } else {
                        info.message.as_str()
                    };
                    out.push_str(&t(Msg::CpClaimed {
                        message,
                        plan_type: info.plan_type.as_str(),
                    }));
                }
                StepResult::Skipped(reason) if reason == CASCADE_FROM_UPSTREAM_FAIL => {
                    // Cascade from login failure — suppressed.
                }
                StepResult::Skipped(reason) => {
                    out.push_str(&t(Msg::CpAlreadyClaimed { reason }));
                }
                StepResult::Err(msg) => {
                    out.push_str(&t(Msg::CpClaimFailed { error: msg }));
                }
            }
        }

        // Step 3: models. When the cascade marker is present (claim
        // failed upstream), skip the row entirely — printing
        // "Models step skipped — claim failed" right after the claim
        // failure line is just noise. Same for the status row below.
        match &self.models {
            StepResult::Ok(info) => {
                let model_count = info.provider_names.len();
                // Distinct folded accounts across the registered models (usually
                // 1 = AtomGit; 2 when the plan mixes openai + claude wire models).
                let account_count = info
                    .display_names
                    .iter()
                    .map(|name| {
                        let wire = info
                            .all_models
                            .iter()
                            .find(|m| &m.display_model_name == name)
                            .and_then(|m| m.provider_type.as_deref())
                            .unwrap_or("openai");
                        atomcode_config::config::codingplan_group_account_id(wire)
                    })
                    .collect::<std::collections::BTreeSet<_>>()
                    .len();
                out.push_str(&t(Msg::CpAddedProviders {
                    accounts: account_count,
                    models: model_count,
                }));
                // Build a quick lookup of which display names made it
                // into the registered provider list — anything in
                // `all_models` but NOT in this set is locked behind
                // the user's plan tier.
                let registered: std::collections::HashSet<&str> =
                    info.display_names.iter().map(|s| s.as_str()).collect();
                // Locked models render FIRST so the upgrade prompt is the
                // first thing the eye lands on under "Added N providers:".
                // Visual cue is an `×` prefix matching the existing
                // failure rows (`× CodingPlan Max claim failed — …`)
                // plus the explicit `(requires Pro plan or higher)` suffix —
                // both plain text, so every renderer (alt-screen /
                // retained / plain) and every terminal font carries
                // the meaning. An earlier U+0336 combining strikethrough
                // pass was dropped after a user report that fonts in
                // the wild silently skip the overlay glyph; the SGR 9
                // approach before that was eaten by the TUI's CSI
                // sanitizer (`tuix::sanitize::scrub_controls`). The
                // prefix-plus-suffix combo doesn't depend on either.
                let locked: Vec<&ModelEntry> = info
                    .all_models
                    .iter()
                    .filter(|m| {
                        !m.plan_available && !registered.contains(m.display_model_name.as_str())
                    })
                    .collect();
                for m in &locked {
                    out.push_str(&t(Msg::CpLocked {
                        name: &m.display_model_name,
                    }));
                }
                let default_suffix_cow = t(Msg::CpDefaultSuffix);
                // Label each row by its (folded) account rather than the internal
                // per-model key, so the report reads as "account · model" and
                // matches the account+model schema `/login` now persists.
                let account_for = |model_name: &str| -> &'static str {
                    let wire = info
                        .all_models
                        .iter()
                        .find(|m| m.display_model_name == model_name)
                        .and_then(|m| m.provider_type.as_deref())
                        .unwrap_or("openai");
                    atomcode_config::config::codingplan_group_account_id(wire)
                };
                // Map a registered selection key (e.g. `AtomGit-Qwen-…`) to the
                // friendly `account · model` label; fall back to the raw key for
                // a user-supplied value that isn't in this run's list.
                let friendly = |key: &str| -> String {
                    match info.provider_names.iter().position(|p| p == key) {
                        Some(i) => {
                            let model = &info.display_names[i];
                            format!("{} · {}", account_for(model), model)
                        }
                        None => key.to_string(),
                    }
                };
                for (pname, model) in info.provider_names.iter().zip(info.display_names.iter()) {
                    let suffix = if pname == &info.default_provider {
                        default_suffix_cow.as_ref()
                    } else {
                        ""
                    };
                    out.push_str(&t(Msg::CpProviderRow {
                        provider: account_for(model),
                        model,
                        default_suffix: suffix,
                    }));
                }
                // Vision-preprocessor outcome line.
                match &info.vision_preprocessor {
                    VisionPreprocessorOutcome::AutoSet(k) => {
                        let label = friendly(k);
                        out.push_str(&t(Msg::CpVisionAuto { kind: &label }));
                    }
                    VisionPreprocessorOutcome::UserSupplied(k) => {
                        let label = friendly(k);
                        out.push_str(&t(Msg::CpVisionUserSupplied { kind: &label }));
                    }
                    VisionPreprocessorOutcome::Cleared => {
                        out.push_str(&t(Msg::CpVisionCleared));
                    }
                    VisionPreprocessorOutcome::UnchangedNone => {
                        // No-op: nothing to say when both the previous and
                        // new state are "no preprocessor configured".
                    }
                }
            }
            StepResult::Skipped(reason) if reason == CASCADE_FROM_UPSTREAM_FAIL => {
                // Suppress — claim failure line above is the explanation.
            }
            StepResult::Skipped(reason) => {
                out.push_str(&t(Msg::CpModelsSkipped { reason }));
            }
            StepResult::Err(msg) => {
                out.push_str(&t(Msg::CpModelsFailed { error: msg }));
            }
        }

        // Step 4: status
        match &self.status {
            StepResult::Ok(s) => {
                out.push_str(&t(Msg::CpStatusHeader));
                if let Some(plan) = &s.codingplan_free {
                    if plan.expires_at.is_empty() {
                        // Backend sends null claimed_at/expires_at while a
                        // fresh claim is still propagating. Don't render an
                        // empty date with `(0d / 0d remaining)` zeros — say
                        // "pending activation" so the user knows to wait.
                        out.push_str(&t(Msg::CpPlanPending {
                            plan: &plan.plan_name,
                        }));
                    } else {
                        out.push_str(&t(Msg::CpPlanActive {
                            plan: &plan.plan_name,
                            expires_at: &plan.expires_at,
                            remaining_days: plan.remaining_days,
                            total_days: plan.total_days,
                        }));
                    }
                }
                if !s.rate_limit_windows.is_empty() {
                    for w in s.rate_limit_windows.iter().filter(|w| w.show_enable == 1) {
                        // All visible windows are short rolling (≤5h) —
                        // standard usage line.
                        out.push_str(&t(Msg::CpUsageLine {
                            usage: &w.display_desc(),
                            reset_at: &w.reset_at_display,
                            duration: &format_duration_secs(w.seconds_until_reset),
                        }));
                    }
                } else {
                    // Backward-compat path for old server responses.
                    //
                    // `window_quota_exhausted=true` and `current_usage` are
                    // independent fields on the legacy response, and the
                    // server can — and visibly does — set BOTH simultaneously
                    // (typically `current_usage.usage_status_desc=0%` for a
                    // freshly-reset short window plus the exhaustion flag for
                    // a separately-tracked longer window). Rendering both
                    // produces the contradictory `用量 0% / ⚠额度已满` pair
                    // the user reported as "v4.23.2 怎么还是这么展示". When
                    // both fire, the user-actionable message is the
                    // exhaustion warning; the usage line at 0% reads as
                    // "you're fine" and just confuses things. Surface the
                    // warning alone — same precedence the new
                    // `rate_limit_windows` path already encodes (it picks
                    // exactly one row per visible window).
                    if s.window_quota_exhausted {
                        if let Some(hint) = &s.window_quota_hint {
                            out.push_str(&t(Msg::CpWindowQuotaHint { hint }));
                        } else {
                            out.push_str(&t(Msg::CpWindowQuotaExhausted));
                        }
                    } else if let Some(u) = &s.current_usage {
                        out.push_str(&t(Msg::CpUsageLine {
                            usage: &u.display_desc(),
                            reset_at: &u.reset_at_display,
                            duration: &format_duration_secs(u.seconds_until_reset),
                        }));
                    }
                }
            }
            StepResult::Skipped(reason) if reason == CASCADE_FROM_UPSTREAM_FAIL => {
                // Suppress — cascade from claim failure.
            }
            StepResult::Skipped(reason) => {
                out.push_str(&t(Msg::CpStatusFetchSkipped { reason }));
            }
            StepResult::Err(msg) => {
                // Truncate the error chain so a server-side parse failure
                // doesn't dump the entire response body inline. The cause
                // chain commonly includes the raw JSON via anyhow's
                // `with_context(format!("(body: {})", body))`, easily
                // 200+ chars; the diagnostic value beyond ~150 is low.
                out.push_str(&t(Msg::CpStatusFetchFailed {
                    error: &truncate_inline(msg, 150),
                }));
            }
        }

        out
    }

    /// True iff every persist-relevant step (login + claim + models)
    /// either succeeded outright or was skipped non-fatally (server
    /// reported `duplicate=true`, model list already current, etc.).
    /// Callers use this to decide whether to persist config changes
    /// to disk.
    ///
    /// `claim` MUST be in the predicate: when claim returns `Err`
    /// (e.g. backend 500 like the AtomGit `claim-v2` transaction-
    /// rollback bug), `run()` short-circuits and parks `models` as
    /// `Skipped(CASCADE_FROM_UPSTREAM_FAIL)` so the report stays
    /// focused on the actual failure. Without the claim check the
    /// gate flipped to `true` on every claim-failure path —
    /// triggering `save_and_reload` to rewrite `config.toml`
    /// unconditionally. That clobbered any manual edits the user
    /// made between TUI startup and `/codingplan`, and read as
    /// "claim failed but it still wrote models to my config".
    pub fn should_persist_config(&self) -> bool {
        self.login.is_ok_or_skipped()
            && self.claim.is_ok_or_skipped()
            && self.models.is_ok_or_skipped()
    }
}

/// Display-friendly summary of each step's outcome. Returned by `run`
/// so the caller can render however it wants (plain stdout, TUI body
/// scrollback, future JSON output for scripting).
#[derive(Debug, Clone)]
pub struct SetupReport {
    pub login: StepResult<LoginInfo>,
    pub claim: StepResult<ClaimInfo>,
    /// Per-tier cascade history. Populated by `step_claim` with one
    /// entry per tier actually attempted (in cascade order Max → Pro
    /// → Lite). Empty when the cascade never ran (e.g. login failed
    /// upstream — claim is `Skipped(CASCADE_FROM_UPSTREAM_FAIL)`) or
    /// when a legacy test fixture wants the old single-row claim
    /// summary. `render` walks this to emit one row per tier so
    /// refused / errored intermediate tiers are visible, not hidden
    /// behind a single "claim failed" summary.
    pub claim_attempts: Vec<TierAttempt>,
    pub models: StepResult<ModelsInfo>,
    pub status: StepResult<StatusResponse>,
    /// True when any API call rejected the stored bearer token
    /// (401/403). `is_logged_in()` only checks "does auth.toml exist"
    /// and `get_valid_token` only refreshes when the recorded
    /// `expires_in` says so — neither catches a server-side revocation
    /// or a refresh-token that the broker no longer accepts. Shells
    /// (TUI `/codingplan`, CLI `atomcode codingplan`) read this flag
    /// to drive an inline re-OAuth + retry instead of leaving the user
    /// staring at a "claim failed — run `atomcode login` again" line
    /// when `/login` would have fixed it in one step.
    pub auth_expired: bool,
}

#[derive(Debug, Clone)]
pub struct LoginInfo {
    pub username: String,
    pub display_name: Option<String>,
    pub email: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ClaimInfo {
    pub message: String,
    /// true when server reported `duplicate=true` — surfaces in the
    /// rendered report as "(already claimed)" rather than "(just claimed)".
    pub duplicate: bool,
    /// The CodingPlan tier the cascade landed on. `Max` if the
    /// highest-tier claim succeeded, `Pro` / `Lite` for fallbacks.
    /// Threaded into `step_models_and_register` as the `?plan_type=`
    /// argument so the model list comes back with availability gated
    /// to the user's actual entitlement.
    pub plan_type: PlanType,
}

/// Per-tier outcome captured while `step_claim` walks the cascade.
/// Surfaces in `SetupReport::render` as one row per attempted tier so
/// the user can see exactly why the cascade stopped where it did — a
/// single "claim failed: Lite: 暂无开放" line hid the Max / Pro tier
/// rejections users wanted to see.
#[derive(Debug, Clone)]
pub enum TierOutcome {
    /// `success=true` on this tier — cascade winner. `plan_name` is the
    /// server's view of the user's actual plan (e.g. "CodingPlan Pro");
    /// empty on legacy gateways, in which case the renderer falls back
    /// to the requested tier.
    Claimed { message: String, plan_name: String },
    /// `duplicate=true` — user already held this (or a higher) tier;
    /// cascade treats this as winner and stops. `plan_name` as above.
    AlreadyHeld { message: String, plan_name: String },
    /// `2xx success=false duplicate=false` — per-tier refusal (e.g.
    /// `额度已满` / `暂无开放`). Cascade walks past to the next tier.
    Refused { message: String },
    /// Transport / 5xx / parse failure. Cascade aborts.
    Errored { error: String },
}

#[derive(Debug, Clone)]
pub struct TierAttempt {
    pub tier: PlanType,
    pub outcome: TierOutcome,
}

#[derive(Debug, Clone)]
pub struct ModelsInfo {
    /// Model names of the **available** subset, in server order.
    /// Parallel to `provider_names` — these are the entries that
    /// actually got registered as providers.
    pub display_names: Vec<String>,
    /// Provider keys actually inserted into Config (available only).
    pub provider_names: Vec<String>,
    /// Effective `default_provider` after refresh (may be a preserved custom provider).
    pub default_provider: String,
    /// Outcome of vision_preprocessor_provider auto-config. Drives the
    /// "Vision preprocessor → ..." line in the rendered report.
    pub vision_preprocessor: VisionPreprocessorOutcome,
    /// Full v2 model list — including `plan_available=false` entries
    /// that we didn't register as providers. Renderer iterates this
    /// to show locked models with strikethrough so users see what
    /// upgrading the plan would unlock.
    pub all_models: Vec<ModelEntry>,
}

/// How a catalog refresh decides the active default model.
///
/// Interactive `/login` (TUI + CLI) uses [`AdoptServerDefault`](Self::AdoptServerDefault):
/// the user asked to (re-)login, so we reset the default to the server's primary model
/// (list-first) — the historical behavior. Background / cross-client sync (daemon/webui)
/// uses [`PreservePrevious`](Self::PreservePrevious): a refresh triggered by ANOTHER client
/// must not clobber the model this client is on (see commit a63f6591, "reconcile auth and
/// provider state across clients").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultModelPolicy {
    /// Reset the active default to the server's primary (list-first) model.
    AdoptServerDefault,
    /// Keep the previously-selected model when it still exists in the new list.
    PreservePrevious,
}

/// Entry point. Mutates `config` in place (providers + default_provider);
/// the caller is responsible for persisting it to disk after a successful
/// run. This keeps the core free of I/O concerns — tests can call `run`
/// against a `Config::default()` without touching the filesystem.
///
/// `default_policy` controls whether the active default is reset to the server's
/// primary model (interactive login) or the user's previous choice is preserved
/// (background sync) — see [`DefaultModelPolicy`].
///
/// Emits exactly one `TakeCodingplan { Success | Fail }` event at each exit path.
///
/// `user_dir` is the user tree the login is read from and saved to.
pub fn run(
    config: &mut Config,
    user_dir: &std::path::Path,
    tel: Option<&Arc<atomcode_telemetry::Telemetry>>,
    default_policy: DefaultModelPolicy,
) -> Result<SetupReport> {
    // Step 1: login
    let login = step_login(user_dir, tel);
    if login.is_err() {
        // No point continuing — every downstream call needs a token.
        if let Some(t) = tel {
            t.track(atomcode_telemetry::Event::TakeCodingplan {
                type_: atomcode_telemetry::CodingplanResult::Fail,
                error_kind: Some(atomcode_telemetry::CodingplanErrorKind::AuthError),
                error_data: Some(
                    serde_json::json!({
                        "step": "login",
                        "message": pt(PMsg::PlanLogged),
                    })
                    .to_string(),
                ),
            });
        }
        // Use the cascade sentinel so format() suppresses the three
        // "Foo failed — skipped: login failed" rows that used to spam
        // the report. The login-failure line above is the only thing
        // worth showing; the rest is implied.
        return Ok(SetupReport {
            login,
            claim: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            claim_attempts: Vec::new(),
            models: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: false,
        });
    }

    // Step 2: claim — cascade Max → Pro → Lite, first success wins.
    let (claim, claim_attempts, claim_auth_expired) = step_claim(user_dir);
    if claim.is_err() {
        // Claim failed at every tier — adding providers / fetching
        // status both make no sense without an active plan. Bail
        // with cascade markers for models/status; `claim_attempts`
        // still carries every tier's outcome so the renderer shows
        // the per-tier rows that explain WHY the cascade gave up.
        return Ok(SetupReport {
            login,
            claim,
            claim_attempts,
            models: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: claim_auth_expired,
        });
    }

    // Step 3: models — critical. Without models there's nothing to set up.
    let (plan, fetched_status) = match resolve_models_plan(&claim, &claim_attempts, || {
        fetch_status(user_dir)
    }) {
        Ok(resolved) => resolved,
        Err(error) => {
            let (message, error_kind, reason) = error.details();
            if let Some(t) = tel {
                t.track(atomcode_telemetry::Event::TakeCodingplan {
                    type_: atomcode_telemetry::CodingplanResult::Fail,
                    error_kind: Some(error_kind),
                    error_data: Some(
                        serde_json::json!({"step": "resolve_plan", "reason": reason}).to_string(),
                    ),
                });
            }
            return Ok(SetupReport {
                login,
                claim,
                claim_attempts,
                models: StepResult::Err(atomcode_config::i18n::t(message).into_owned()),
                status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
                auth_expired: error.auth_expired(),
            });
        }
    };
    let (models, models_auth_expired) =
        step_models_and_register(user_dir, config, plan, default_policy);
    if models.is_err() {
        if let Some(t) = tel {
            t.track(atomcode_telemetry::Event::TakeCodingplan {
                type_: atomcode_telemetry::CodingplanResult::Fail,
                error_kind: Some(atomcode_telemetry::CodingplanErrorKind::NetworkError),
                error_data: Some(
                    serde_json::json!({
                        "step": "models",
                        "message": pt(PMsg::PlanFailedFetchModelList),
                    })
                    .to_string(),
                ),
            });
        }
        // Same cascade pattern: the models-failure line above is the
        // explanation; "Status fetch failed — skipped: models step
        // failed" adds nothing.
        return Ok(SetupReport {
            login,
            claim,
            claim_attempts,
            models,
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: models_auth_expired,
        });
    }

    // Step 4: status — warn-only. A 401 here is rare (claim+models
    // both passed) but still worth surfacing so a retry has a chance
    // to capture the warm token.
    let (status, status_auth_expired) = match fetched_status {
        Some(status) => (StepResult::Ok(status), false),
        None => step_status(user_dir),
    };

    // All critical steps (login + models) succeeded. Emit success event.
    if let Some(t) = tel {
        t.track(atomcode_telemetry::Event::TakeCodingplan {
            type_: atomcode_telemetry::CodingplanResult::Success,
            error_kind: None,
            error_data: Some(
                serde_json::json!({
                    "step": null,
                })
                .to_string(),
            ),
        });
    }

    Ok(SetupReport {
        login,
        claim,
        claim_attempts,
        models,
        status,
        auth_expired: status_auth_expired,
    })
}

#[derive(Debug)]
enum ModelsPlanError {
    Status(anyhow::Error),
    NoActivePlan,
    UnknownPlan,
}

impl ModelsPlanError {
    fn auth_expired(&self) -> bool {
        matches!(self, Self::Status(error) if is_auth_expired(error))
    }

    fn details(
        &self,
    ) -> (
        atomcode_config::i18n::Msg<'static>,
        atomcode_telemetry::CodingplanErrorKind,
        &'static str,
    ) {
        use atomcode_config::i18n::Msg;
        use atomcode_telemetry::CodingplanErrorKind;

        match self {
            Self::Status(_) if self.auth_expired() => (
                Msg::CpPlanStatusAuthExpired,
                CodingplanErrorKind::AuthExpired,
                "status_auth_expired",
            ),
            Self::Status(error) => {
                let kind = if error.downcast_ref::<reqwest::Error>().is_some() {
                    CodingplanErrorKind::NetworkError
                } else {
                    CodingplanErrorKind::ExecutionFailed
                };
                (Msg::CpPlanStatusUnavailable, kind, "status_unavailable")
            }
            Self::NoActivePlan => (
                Msg::CpPlanNotActive,
                CodingplanErrorKind::ExecutionFailed,
                "no_active_plan",
            ),
            Self::UnknownPlan => (
                Msg::CpPlanUnknownTier,
                CodingplanErrorKind::ExecutionFailed,
                "unknown_plan_tier",
            ),
        }
    }
}

/// Resolve the tier for models-v3. A duplicate response can be returned on
/// the initial Max attempt even when the account holds Lite or Pro.
fn resolve_models_plan(
    claim: &StepResult<ClaimInfo>,
    attempts: &[TierAttempt],
    fetch_status: impl FnOnce() -> Result<StatusResponse>,
) -> std::result::Result<(PlanType, Option<StatusResponse>), ModelsPlanError> {
    if let StepResult::Ok(info) = claim {
        return Ok((info.plan_type, None));
    }
    if let Some(TierOutcome::AlreadyHeld { plan_name, .. }) =
        attempts.last().map(|attempt| &attempt.outcome)
    {
        if let Some(plan) = PlanType::from_plan_name(plan_name) {
            return Ok((plan, None));
        }
    }

    let status = fetch_status().map_err(ModelsPlanError::Status)?;
    let plan = plan_in_force(&status).map_err(|reason| match reason {
        RefreshSkip::NoActivePlan => ModelsPlanError::NoActivePlan,
        _ => ModelsPlanError::UnknownPlan,
    })?;
    Ok((plan, Some(status)))
}

/// Why a background refresh did not ask for the model list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshSkip {
    /// The configuration holds no CodingPlan models: there is nothing to keep
    /// current for the existing-catalogue-only refresh API.
    NotSetUp,
    NotSignedIn,
    /// The account holds no plan in force (never claimed, or expired).
    NoActivePlan,
    /// The plan's name maps to no tier models-v3 takes.
    UnknownPlan,
}

/// What [`refresh_models`] came to.
#[derive(Debug)]
pub enum RefreshOutcome {
    /// `config` is untouched.
    Skipped(RefreshSkip),
    /// A request failed; `config` is untouched.
    Failed { error: String, auth_expired: bool },
    /// The list was installed into `config` under
    /// [`DefaultModelPolicy::PreservePrevious`]; persist it with
    /// [`merge_successful_config`] under the same policy.
    Refreshed(SetupReport),
}

/// Bring the CodingPlan model list in `config` up to date with the plan the
/// account already holds.
///
/// The background counterpart of [`run`]: never signs in and never claims —
/// a refresh must not acquire a plan on the person's behalf. The tier comes
/// from status-v2, so models-v3 is asked about the plan actually held, and the
/// person's model is kept while it is still served.
pub fn refresh_models(config: &mut Config, user_dir: &std::path::Path) -> RefreshOutcome {
    if codingplan_model_names(config, &[]).is_empty() {
        return RefreshOutcome::Skipped(RefreshSkip::NotSetUp);
    }
    if !auth::is_logged_in(user_dir) {
        return RefreshOutcome::Skipped(RefreshSkip::NotSignedIn);
    }
    let client = match Client::from_stored_auth(user_dir) {
        Ok(c) => c,
        Err(e) => {
            return RefreshOutcome::Failed {
                auth_expired: is_auth_expired(&e),
                error: pt(PMsg::PlanBuildClient {
                    error: &format!("{:#}", e),
                })
                .into_owned(),
            }
        }
    };
    fetch_catalog(config, user_dir, &client)
}

pub(crate) fn fetch_catalog(
    config: &mut Config,
    user_dir: &std::path::Path,
    client: &Client,
) -> RefreshOutcome {
    let failed = |what: &str, e: anyhow::Error| RefreshOutcome::Failed {
        auth_expired: is_auth_expired(&e),
        error: format!("{what}: {e:#}"),
    };
    let status = match client.status_v2() {
        Ok(s) => s,
        Err(e) => return failed("status-v2", e),
    };
    let plan_type = match plan_in_force(&status) {
        Ok(tier) => tier,
        Err(skip) => return RefreshOutcome::Skipped(skip),
    };
    let all_models = match client.list_models_v3(plan_type) {
        Ok(v) => v,
        Err(e) => return failed(&pt(PMsg::PlanListModelsV32), e),
    };
    install_models(
        config,
        status,
        all_models,
        plan_type,
        signed_in_as(user_dir),
    )
}

/// The tier a refresh asks models-v3 about: the plan in force, or why there
/// is none to ask about.
fn plan_in_force(status: &StatusResponse) -> std::result::Result<PlanType, RefreshSkip> {
    let plan = status
        .codingplan_free
        .as_ref()
        .ok_or(RefreshSkip::NoActivePlan)?;
    PlanType::from_plan_name(&plan.plan_name).ok_or(RefreshSkip::UnknownPlan)
}

fn signed_in_as(user_dir: &std::path::Path) -> String {
    auth::get_stored_auth(user_dir)
        .map(|info| info.user.username)
        .unwrap_or_default()
}

/// Install a fetched models-v3 list — [`refresh_models`] without the network.
///
/// Never claims; the caller supplies the plan already in force and the list it
/// was served. Exposed so the startup sync can persist a first-install list
/// through the same merge path as a refresh.
pub(crate) fn install_models(
    config: &mut Config,
    status: StatusResponse,
    all_models: Vec<ModelEntry>,
    plan_type: PlanType,
    username: String,
) -> RefreshOutcome {
    let mut prepared = config.clone();
    let models = register_models(
        &mut prepared,
        all_models,
        plan_type,
        DefaultModelPolicy::PreservePrevious,
    );
    if let StepResult::Err(error) = models {
        return RefreshOutcome::Failed {
            error,
            auth_expired: false,
        };
    }
    *config = prepared;
    RefreshOutcome::Refreshed(SetupReport {
        login: StepResult::Skipped(
            pt(PMsg::PlanAlreadyLogged {
                username: &username.to_string(),
            })
            .into_owned(),
        ),
        claim: StepResult::Skipped(
            pt(PMsg::PlanPlanForce {
                plan_type: &plan_type.as_str().to_string(),
            })
            .into_owned(),
        ),
        claim_attempts: Vec::new(),
        models,
        status: StepResult::Ok(status),
        auth_expired: false,
    })
}

/// The CodingPlan models a configuration offers, by display name. `also`
/// names provider keys to count as CodingPlan even when their name does not
/// say so (a server-sent `provider_account`).
pub(crate) fn codingplan_model_names(
    config: &Config,
    also: &[String],
) -> std::collections::BTreeSet<String> {
    config
        .logical_models()
        .into_iter()
        .filter(|(key, _)| is_codingplan_provider_name(key) || also.contains(key))
        .map(|(_, model)| model.model)
        .collect()
}

/// Which CodingPlan models a refresh added and took away, by display name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogChange {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

impl CatalogChange {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

/// What `report` changes about the CodingPlan models `before` offered.
pub fn catalog_change(before: &Config, report: &SetupReport) -> CatalogChange {
    let StepResult::Ok(models) = &report.models else {
        return CatalogChange::default();
    };
    let was = codingplan_model_names(before, &models.provider_names);
    let now: std::collections::BTreeSet<String> = models.display_names.iter().cloned().collect();
    CatalogChange {
        added: now.difference(&was).cloned().collect(),
        removed: was.difference(&now).cloned().collect(),
    }
}

/// Sentinel reason used when downstream steps are skipped because an
/// earlier required step failed (login / claim / models). `format()`
/// recognises this exact string and renders nothing — the upstream
/// failure line above already explains why nothing came after it.
const CASCADE_FROM_UPSTREAM_FAIL: &str = "__cascade_upstream_fail__";

fn step_login(
    user_dir: &std::path::Path,
    tel: Option<&Arc<atomcode_telemetry::Telemetry>>,
) -> StepResult<LoginInfo> {
    if auth::is_logged_in(user_dir) {
        // Already authed — surface the stored identity so the report
        // shows *who* we're running as, not a bare "skipped". When
        // display-name and username differ (the common case), show
        // both so the user can tell them apart: `TheoCui(saulcy)`.
        if let Some(info) = auth::get_stored_auth(user_dir) {
            let display = match info.user.name.as_deref() {
                Some(name) if !name.is_empty() && name != info.user.username => {
                    format!("{}({})", name, info.user.username)
                }
                _ => info.user.username.clone(),
            };
            return StepResult::Skipped(
                pt(PMsg::PlanAlreadyLogged2 {
                    display: &display.to_string(),
                })
                .into_owned(),
            );
        }
        // Weird: is_logged_in said yes but stored auth is None. Treat
        // as "login succeeded, details unavailable" rather than failing.
        return StepResult::Skipped(pt(PMsg::PlanAlreadyLogged3).into());
    }
    // Not logged in — run OAuth. This prints to stdout + opens a browser.
    // Callers in TUI context must have already suspended raw mode before
    // calling `run`.
    match auth::login(user_dir, tel).and_then(|a| auth::save_auth(user_dir, &a).map(|_| a)) {
        Ok(auth_info) => StepResult::Ok(LoginInfo {
            username: auth_info.user.username.clone(),
            display_name: auth_info.user.name.clone(),
            email: auth_info.user.email.clone(),
        }),
        Err(e) => StepResult::Err(
            pt(PMsg::PlanLoginFailed {
                error: &format!("{:#}", e),
            })
            .into_owned(),
        ),
    }
}

/// Walk `PlanType::CASCADE_ORDER` (Max → Pro → Lite), POSTing
/// `claim-v2` for each tier, and stop at the first that lands the
/// user with an entitlement. Two outcomes count as "stop":
///
///   * `success=true`              — fresh claim of this tier.
///   * `duplicate=true`            — user already holds this tier (or
///                                   higher). Treat as success and use
///                                   this tier as the working tier;
///                                   trying lower tiers wouldn't help.
///
/// `success=false && duplicate=false` for a 2xx response is a per-tier
/// "you can't have this" signal (e.g. quota exhausted at the Max tier
/// but Pro/Lite slots still open). Try the next tier with the message
/// preserved as the "last error" we'll show if everything below also
/// fails.
///
/// Transport / 5xx errors abort the whole cascade — those mean the
/// server is in a bad state, not "this tier is unavailable", so
/// retrying lower tiers would just stack identical failures.
/// Walk the cascade and capture every tier's outcome.
///
/// Returns `(overall, attempts, auth_expired)`:
/// * `overall` — the legacy single-summary view of what happened
///   (`Ok` / `Skipped` / `Err`). Drives `should_persist_config` and
///   the downstream `step_models_and_register` plan-type selection.
/// * `attempts` — every tier actually attempted, in cascade order.
///   Renderer walks this to emit one row per tier (refused /
///   errored / claimed) so users can see the full picture instead
///   of just the winner.
/// * `auth_expired` — true iff the failure was a 401/403 from
///   `claim-v2` (or stored credentials require reauthentication). Bubbled
///   up to `SetupReport.auth_expired` so the shell knows to
///   re-OAuth and retry instead of just printing the failure.
fn step_claim(user_dir: &std::path::Path) -> (StepResult<ClaimInfo>, Vec<TierAttempt>, bool) {
    let client = match Client::from_stored_auth(user_dir) {
        Ok(c) => c,
        Err(e) => {
            let auth_expired = is_auth_expired(&e);
            return (
                StepResult::Err(
                    pt(PMsg::PlanBuildClient {
                        error: &format!("{:#}", e),
                    })
                    .into_owned(),
                ),
                Vec::new(),
                auth_expired,
            );
        }
    };
    let mut attempts: Vec<TierAttempt> = Vec::with_capacity(PlanType::CASCADE_ORDER.len());
    let mut last_msg = String::new();
    for &tier in PlanType::CASCADE_ORDER {
        match client.claim_v2(tier) {
            Ok(resp) => {
                if resp.duplicate {
                    attempts.push(TierAttempt {
                        tier,
                        outcome: TierOutcome::AlreadyHeld {
                            message: resp.message.clone(),
                            plan_name: resp.plan_name.clone(),
                        },
                    });
                    let skipped = StepResult::Skipped(if resp.message.is_empty() {
                        pt(PMsg::PlanAlreadyClaimedUnderReviewUsing {
                            tier: &tier.as_str().to_string(),
                        })
                        .into_owned()
                    } else {
                        format!("{} ({})", resp.message, tier.as_str())
                    });
                    return (skipped, attempts, false);
                }
                if resp.success {
                    attempts.push(TierAttempt {
                        tier,
                        outcome: TierOutcome::Claimed {
                            message: resp.message.clone(),
                            plan_name: resp.plan_name.clone(),
                        },
                    });
                    let ok = StepResult::Ok(ClaimInfo {
                        message: if resp.message.is_empty() {
                            pt(PMsg::PlanClaimed {
                                tier: &tier.as_str().to_string(),
                            })
                            .into_owned()
                        } else {
                            resp.message
                        },
                        duplicate: false,
                        plan_type: tier,
                    });
                    return (ok, attempts, false);
                }
                // 2xx + success=false + duplicate=false: per-tier
                // refusal (quota / not eligible / 暂无开放).
                attempts.push(TierAttempt {
                    tier,
                    outcome: TierOutcome::Refused {
                        message: resp.message.clone(),
                    },
                });
                last_msg = if resp.message.is_empty() {
                    pt(PMsg::PlanClaimRefused {
                        tier: &tier.as_str().to_string(),
                    })
                    .into_owned()
                } else {
                    format!("{}: {}", tier.as_str(), resp.message)
                };
            }
            Err(e) => {
                // Transport / 5xx / parse failure — bail. These don't
                // get more useful when retried at a lower tier. Capture
                // the auth-expired bit BEFORE flattening `e` to a string
                // so the shell layer can retry with a fresh OAuth.
                let auth_expired = is_auth_expired(&e);
                let err_text = format!("{:#}", e);
                attempts.push(TierAttempt {
                    tier,
                    outcome: TierOutcome::Errored {
                        error: err_text.clone(),
                    },
                });
                return (
                    StepResult::Err(
                        pt(PMsg::PlanClaimRequest {
                            tier: &tier.as_str().to_string(),
                            error: &err_text.to_string(),
                        })
                        .into_owned(),
                    ),
                    attempts,
                    auth_expired,
                );
            }
        }
    }
    // Surface the server's last response message verbatim — already in
    // the user's language. The render layer wraps it in a localized
    // prefix (`× CodingPlan 套餐配置失败 — …`), so a hardcoded English
    // diagnostic wrapper here ("claim failed at every tier — …") would
    // bleed into zh-CN output. Empty → empty; render guards the dangling
    // em-dash.
    let overall = StepResult::Err(last_msg.clone());
    (overall, attempts, false)
}

fn step_models_and_register(
    user_dir: &std::path::Path,
    config: &mut Config,
    plan_type: PlanType,
    default_policy: DefaultModelPolicy,
) -> (StepResult<ModelsInfo>, bool) {
    let client = match Client::from_stored_auth(user_dir) {
        Ok(c) => c,
        Err(e) => {
            let auth_expired = is_auth_expired(&e);
            return (
                StepResult::Err(
                    pt(PMsg::PlanBuildClient {
                        error: &format!("{:#}", e),
                    })
                    .into_owned(),
                ),
                auth_expired,
            );
        }
    };
    let all_models = match client.list_models_v3(plan_type) {
        Ok(v) => v,
        Err(e) => {
            let auth_expired = is_auth_expired(&e);
            return (
                StepResult::Err(
                    pt(PMsg::PlanListModelsV3 {
                        error: &format!("{:#}", e),
                    })
                    .into_owned(),
                ),
                auth_expired,
            );
        }
    };
    (
        register_models(config, all_models, plan_type, default_policy),
        false,
    )
}

/// Install a fetched models-v3 list into `config` as CodingPlan providers.
/// No network: [`step_models_and_register`] and [`refresh_models`] fetch, this
/// decides what the list means for the configuration.
fn register_models(
    config: &mut Config,
    all_models: Vec<ModelEntry>,
    plan_type: PlanType,
    default_policy: DefaultModelPolicy,
) -> StepResult<ModelsInfo> {
    if all_models.is_empty() {
        return StepResult::Err(pt(PMsg::PlanServerReturnedEmptyModelListSet).into());
    }

    // Available subset — only these become providers. Locked ones
    // (`plan_available=false`) survive in `all_models` for the
    // strikethrough-display path; registering them as providers would
    // give the user something they can `/model` into that 403s on the
    // first request.
    let available: Vec<&ModelEntry> = all_models.iter().filter(|m| m.plan_available).collect();
    if available.is_empty() {
        return StepResult::Err(
            pt(PMsg::PlanModelsAvailablePlanServerReturnedLocked {
                plan_type: &plan_type.as_str().to_string(),
                all_models: &all_models.len().to_string(),
            })
            .into_owned(),
        );
    }

    // Use the canonical active selection (default_model → default_provider) so a
    // new-schema default is preserved and the report marks the right model.
    let previous_default = config.effective_model_selection().unwrap_or_default();
    let previous_model = config
        .logical_models()
        .get(&previous_default)
        .map(|m| m.model.clone());

    // Wipe any stale AtomGit* entries so we don't accumulate old names.
    let stale: Vec<String> = config
        .providers
        .keys()
        .filter(|k| is_codingplan_provider_name(k))
        .cloned()
        .collect();
    for k in stale {
        config.providers.remove(&k);
    }

    let names: Vec<String> = available
        .iter()
        .map(|m| m.display_model_name.clone())
        .collect();
    // Per-entry explicit `provider_account` wins when the server sends one.
    // The provider (selection) name is the composite `{account}-{model}` so
    // several models can share one explicit account without id collisions;
    // the fold layer strips the model suffix to recover the account id.
    // Absent keeps the historical `AtomGit` / `AtomGit-{display_model_name}`
    // naming so older payloads and existing users are unaffected.
    let provider_names: Vec<String> = available
        .iter()
        .map(|m| {
            m.provider_account
                .clone()
                .filter(|name| !name.trim().is_empty())
                .map(|name| {
                    format!(
                        "{}-{}",
                        name,
                        sanitize_model_for_name(&m.display_model_name)
                    )
                })
                .unwrap_or_else(|| {
                    if available.len() == 1 {
                        provider_prefix().to_string()
                    } else {
                        format!(
                            "{}-{}",
                            provider_prefix(),
                            sanitize_model_for_name(&m.display_model_name)
                        )
                    }
                })
        })
        .collect();
    for (pname, m) in provider_names.iter().zip(available.iter()) {
        let pc = build_codingplan_provider(m);
        config.providers.insert(pname.clone(), pc);
    }
    // A non-CodingPlan custom provider is preserved under both policies (never clobbered
    // by a CodingPlan refresh); the report must mirror the persisted default exactly.
    let previous_is_custom_provider = previous_is_custom_selection(config, &previous_default);
    let default_provider = match default_policy {
        // Interactive login resets to the server's primary (list-first) model.
        DefaultModelPolicy::AdoptServerDefault if !previous_is_custom_provider => provider_names
            .first()
            .cloned()
            .unwrap_or_else(|| provider_prefix().to_string()),
        // Background sync (or a preserved custom provider) keeps the previous selection.
        DefaultModelPolicy::AdoptServerDefault | DefaultModelPolicy::PreservePrevious => {
            refreshed_default_provider(
                config,
                &previous_default,
                previous_model.as_deref(),
                &names,
                &provider_names,
            )
        }
    };
    config.default_provider = default_provider.clone();

    // Auto-detect a vision_preprocessor candidate from the freshly
    // installed list. Precedence:
    //   - User-supplied non-AtomGit value: leave alone.
    //   - None / AtomGit-* (i.e. previous /codingplan run): replace
    //     with first VL/OCR model's provider key from the new list,
    //     or clear to None when the new list has no VL candidate.
    let vl_idx = available
        .iter()
        .position(|model| model_entry_supports_vision(model));
    let new_vl_key = vl_idx.map(|i| provider_names[i].clone());

    let vision_preprocessor = {
        let current = config.vision_preprocessor_provider.clone();
        let user_supplied_non_atomgit = current
            .as_deref()
            .map(|k| !k.is_empty() && !is_codingplan_provider_name(k))
            .unwrap_or(false);

        if user_supplied_non_atomgit {
            VisionPreprocessorOutcome::UserSupplied(current.unwrap())
        } else {
            match new_vl_key {
                Some(k) => {
                    config.vision_preprocessor_provider = Some(k.clone());
                    VisionPreprocessorOutcome::AutoSet(k)
                }
                None => {
                    if current.is_some() {
                        config.vision_preprocessor_provider = None;
                        VisionPreprocessorOutcome::Cleared
                    } else {
                        VisionPreprocessorOutcome::UnchangedNone
                    }
                }
            }
        }
    };

    StepResult::Ok(ModelsInfo {
        display_names: names,
        provider_names,
        default_provider,
        vision_preprocessor,
        all_models,
    })
}

/// A selection the user configured themselves (legacy `[providers.*]` OR new-schema
/// `[models.*]`) that is not CodingPlan-managed.
fn previous_is_custom_selection(config: &Config, previous: &str) -> bool {
    !previous.is_empty()
        && !is_codingplan_provider_name(previous)
        && config.selection_exists(previous)
}

fn refreshed_default_provider(
    config: &Config,
    previous_default: &str,
    previous_model: Option<&str>,
    model_names: &[String],
    provider_names: &[String],
) -> String {
    // The person's own selection, legacy `[providers]` or new-schema `[models]`,
    // stays theirs — the same test the policy branch used to route here, so the
    // report names the model the merge actually keeps.
    if previous_is_custom_selection(config, previous_default) {
        return previous_default.to_string();
    }
    if is_codingplan_provider_name(previous_default) {
        if let Some(index) = previous_model
            .and_then(|model| model_names.iter().position(|candidate| candidate == model))
        {
            return provider_names[index].clone();
        }
        if config.providers.contains_key(previous_default) {
            return previous_default.to_string();
        }
    }
    provider_names
        .first()
        .cloned()
        .unwrap_or_else(|| provider_prefix().to_string())
}

/// Merge a successful catalog refresh into the latest disk snapshot.
///
/// The network request runs without holding the config lock. Callers invoke
/// this inside `ConfigStore::update` so unrelated concurrent edits survive.
pub fn merge_successful_config(
    latest: &mut Config,
    prepared: &Config,
    report: &SetupReport,
    default_policy: DefaultModelPolicy,
) -> Result<()> {
    let StepResult::Ok(models) = &report.models else {
        anyhow::bail!(pt(PMsg::PlanCodingplanModelRefreshNotComplete));
    };
    let providers = models
        .provider_names
        .iter()
        .map(|name| {
            prepared
                .providers
                .get(name)
                .map(|provider| (name.clone(), provider.clone()))
                .ok_or_else(|| {
                    anyhow::anyhow!(pt(PMsg::PlanPreparedProviderMissing {
                        name: &format!("{:?}", name)
                    }))
                })
        })
        .collect::<Result<Vec<_>>>()?;
    let previous_default = latest.effective_model_selection().unwrap_or_default();
    let previous_model = latest
        .logical_models()
        .get(&previous_default)
        .map(|m| m.model.clone());

    latest
        .providers
        .retain(|name, _| !is_codingplan_provider_name(name));
    latest.providers.extend(providers);
    // A non-CodingPlan provider the user configured themselves (their own API key)
    // is preserved under BOTH policies — `/login` refreshes CodingPlan models but must
    // never clobber a custom provider selection.
    let previous_is_custom_provider = previous_is_custom_selection(latest, &previous_default);
    match default_policy {
        DefaultModelPolicy::AdoptServerDefault if !previous_is_custom_provider => {
            // Interactive login: force the active selection to the server's primary
            // (list-first) model. Set BOTH the legacy `default_provider` and the
            // canonical `default_model`, otherwise `persist_codingplan_as_new_schema`
            // below keeps a still-valid old `default_model` and syncs the provider
            // back to it — the model wouldn't actually change.
            if let Some(server_default) = models.provider_names.first() {
                latest.default_provider = server_default.clone();
                latest.default_model = Some(server_default.clone());
            }
        }
        DefaultModelPolicy::AdoptServerDefault | DefaultModelPolicy::PreservePrevious => {
            latest.default_provider = refreshed_default_provider(
                latest,
                &previous_default,
                previous_model.as_deref(),
                &models.display_names,
                &models.provider_names,
            );
        }
    }

    // Materialize the flat CodingPlan providers onto disk in the new
    // account+model schema (one account per wire format).
    persist_codingplan_as_new_schema(latest);

    // Keep the user's chosen VL preprocessor if it STILL RESOLVES — even a CodingPlan
    // model they deliberately selected. The old code treated any CodingPlan-named
    // selection as "not custom" and overwrote it from the server every sync (the bug:
    // `AtomGit-qwen3.8-27b` kept reverting). Only fill an EMPTY or now-dangling slot
    // from the server's suggestion. Checked AFTER `persist_codingplan_as_new_schema`
    // so the freshly-folded CodingPlan models are in place to resolve against.
    let keep_current = latest
        .vision_preprocessor_provider
        .as_deref()
        .is_some_and(|name| {
            !name.is_empty() && latest.provider_config_for_selection(name).is_some()
        });
    if !keep_current {
        latest.vision_preprocessor_provider = prepared.vision_preprocessor_provider.clone();
    }
    Ok(())
}

/// Carry over what only a person sets on a CodingPlan model. The entry is written anew
/// from the server's list, in the background too, and a `system_prompt` or a smaller
/// `effective_window` was gone from `config.toml` a while after it was put there.
/// Everything the server has a say in stays the server's.
fn keep_own_model_settings(fresh: &mut ModelProfileConfig, own: &ModelProfileConfig) {
    fn keep<T: Clone>(fresh: &mut Option<T>, own: &Option<T>) {
        if fresh.is_none() {
            fresh.clone_from(own);
        }
    }
    keep(&mut fresh.display_name, &own.display_name);
    keep(&mut fresh.system_prompt, &own.system_prompt);
    keep(&mut fresh.effective_window, &own.effective_window);
    keep(&mut fresh.note, &own.note);
    keep(&mut fresh.thinking_type, &own.thinking_type);
    keep(&mut fresh.thinking_keep, &own.thinking_keep);
    keep(&mut fresh.reasoning_history, &own.reasoning_history);
    keep(&mut fresh.thinking_enabled, &own.thinking_enabled);
    keep(&mut fresh.thinking_budget, &own.thinking_budget);
    keep(&mut fresh.retry_max_attempts, &own.retry_max_attempts);
    keep(
        &mut fresh.response_header_timeout_secs,
        &own.response_header_timeout_secs,
    );
}

/// The same for the account the models hang on.
fn keep_own_account_settings(fresh: &mut ProviderAccountConfig, own: &ProviderAccountConfig) {
    if fresh.display_name.is_none() {
        fresh.display_name.clone_from(&own.display_name);
    }
    if fresh.user_agent.is_none() {
        fresh.user_agent.clone_from(&own.user_agent);
    }
    if fresh.headers.is_empty() {
        fresh.headers = own.headers.clone();
    }
    fresh.skip_tls_verify |= own.skip_tls_verify;
}

/// Move the just-merged flat `AtomGit*` providers out of `[providers.*]` and
/// into the new `provider_accounts` + `models` schema, grouped by wire format
/// (openai → `AtomGit`, claude → `AtomGit-anthropic`).
///
/// The grouping is delegated to [`Config::logical_accounts`] /
/// [`Config::logical_models`] — the same read-only projection the UI already
/// shows — so the persisted shape is byte-identical to the projection and a
/// re-login is a no-op transition (model ids stay the legacy provider keys, so
/// the active selection never resets). Idempotent: prior new-schema CodingPlan
/// entries are dropped and rewritten each run.
fn persist_codingplan_as_new_schema(config: &mut Config) {
    if !config
        .providers
        .keys()
        .any(|k| is_codingplan_provider_name(k))
    {
        return;
    }
    // Remember the prior per-model `supports_vision` before dropping the entries.
    // A refresh whose flat provider OMITS the field (`None` = server has no opinion
    // this time — the background auto-sync response can lack it even though the full
    // interactive login carried it) must NOT null a capability we already know: that
    // would demote a VL model (e.g. `qwen3.8-27b`, whose name the heuristic doesn't
    // recognise) to text-only and silently route its images through the VL detour.
    // Restored below ONLY where the fresh value is `None`; an EXPLICIT fresh value
    // (`Some(true)`/`Some(false)`) stays authoritative. Keyed by (account, wire model)
    // — NOT the model id: the id changes when the model count transitions (the last
    // remaining model folds to the bare prefix), which an id key would miss. The
    // (account, model) pair is stable across that transition AND unique per provider
    // (a same-named model under a different wire protocol has a different account), so
    // it can't cross-contaminate two providers that happen to share a wire model name.
    // Filter by ACCOUNT (not the model id) so the snapshot covers exactly the set the
    // rebuild below restores into (`filter(|(_, m)| is_codingplan_provider_name(&m.account))`).
    // The two must use the same predicate or a model present in one set but not the other
    // silently misses the restore.
    let prior_supports_vision: std::collections::HashMap<(String, String), bool> = config
        .models
        .iter()
        .filter(|(_, m)| is_codingplan_provider_name(&m.account))
        .filter_map(|(_, m)| {
            m.supports_vision
                .map(|v| ((m.account.clone(), m.model.clone()), v))
        })
        .collect();
    // Same preservation for the gateway-advertised `reasoning_effort_levels`: a later
    // refresh that OMITS the field falls back to the client builtin, which would revert
    // the richer persisted server list. Remember the prior NON-EMPTY list keyed by
    // (account, wire model); restored below only when the fold fell back to the builtin.
    let prior_effort_levels: std::collections::HashMap<(String, String), Vec<String>> = config
        .models
        .iter()
        .filter(|(_, m)| is_codingplan_provider_name(&m.account))
        .filter_map(|(_, m)| {
            m.reasoning_effort_levels
                .as_ref()
                .filter(|levels| !levels.is_empty())
                .map(|levels| ((m.account.clone(), m.model.clone()), levels.clone()))
        })
        .collect();
    // The user selects an effort, the server supplies the supported levels.
    // Model ids can change when the catalogue grows from one model to many.
    let prior_efforts: std::collections::HashMap<_, _> = config
        .models
        .values()
        .filter(|m| is_codingplan_provider_name(&m.account))
        .filter_map(|m| {
            Some((
                (m.account.clone(), m.model.clone()),
                m.reasoning_effort.clone()?,
            ))
        })
        .collect();
    // What the person wrote on these entries themselves, which the server never sends.
    let own_models: std::collections::HashMap<_, _> = config
        .models
        .values()
        .filter(|m| is_codingplan_provider_name(&m.account))
        .map(|m| ((m.account.clone(), m.model.clone()), m.clone()))
        .collect();
    let own_accounts: std::collections::HashMap<_, _> = config
        .provider_accounts
        .iter()
        .filter(|(id, _)| is_codingplan_provider_name(id))
        .map(|(id, a)| (id.clone(), a.clone()))
        .collect();
    // Drop any prior new-schema CodingPlan entries FIRST, so the freshly-merged
    // flat providers are the sole (authoritative) source for the projection.
    // Otherwise `logical_models`' new-schema precedence would mask updated
    // server data (context_window, capability rank, dropped models) on re-login.
    config
        .provider_accounts
        .retain(|k, _| !is_codingplan_provider_name(k));
    config.models.retain(|k, _| !is_codingplan_provider_name(k));
    // Now snapshot the folded projection — only the flat providers contribute.
    let accounts: Vec<(String, _)> = config
        .logical_accounts()
        .into_iter()
        .filter(|(id, _)| is_codingplan_provider_name(id))
        .collect();
    let models: Vec<(String, _)> = config
        .logical_models()
        .into_iter()
        .filter(|(_, m)| is_codingplan_provider_name(&m.account))
        .collect();

    config
        .providers
        .retain(|k, _| !is_codingplan_provider_name(k));
    for (id, mut a) in accounts {
        if let Some(own) = own_accounts.get(&id) {
            keep_own_account_settings(&mut a, own);
        }
        config.provider_accounts.insert(id, a);
    }
    for (id, mut m) in models {
        // Fresh server silence (`None`) shouldn't erase a capability we already knew.
        if m.supports_vision.is_none() {
            if let Some(&prior) = prior_supports_vision.get(&(m.account.clone(), m.model.clone())) {
                m.supports_vision = Some(prior);
            }
        }
        // Effort levels: ONLY for a model whose silence-fallback is a concrete NON-EMPTY
        // builtin list (currently just deepseek-v4-flash) — that's the only case where a
        // refresh omitting the field folds back to a WRONG concrete list, reverting the
        // richer persisted server list. When the folded value equals that builtin (the
        // signal this refresh carried no server list) we restore the prior server list.
        // Models with NO builtin (builtin == None) reflect the fold directly, so an
        // EXPLICIT server `[]` (effort removed) is honored, not masked by a stale prior.
        // (Residual: the server re-sending exactly the builtin list is treated as silence
        // — contrived, and merely keeps an equal-or-wider prior, never a crash.)
        if let Some(builtin) = atomcode_config::config::codingplan_builtin_effort_levels(&m.model) {
            let key = (m.account.clone(), m.model.clone());
            if m.reasoning_effort_levels.as_deref() == Some(builtin.as_slice()) {
                if let Some(prior) = prior_effort_levels.get(&key) {
                    if prior != &builtin {
                        m.reasoning_effort_levels = Some(prior.clone());
                    }
                }
            }
        }
        if let Some(effort) = prior_efforts.get(&(m.account.clone(), m.model.clone())) {
            m.reasoning_effort = atomcode_config::config::clamp_effort_to_levels(
                Some(effort),
                m.reasoning_effort_levels.as_deref(),
            );
        }
        if let Some(own) = own_models.get(&(m.account.clone(), m.model.clone())) {
            keep_own_model_settings(&mut m, own);
        }
        config.models.insert(id, m);
    }

    // Promote the active selection to the canonical `default_model`, but never
    // clobber a still-valid non-CodingPlan choice the user made themselves.
    let default_model_valid = config
        .default_model
        .as_deref()
        .is_some_and(|m| config.logical_models().contains_key(m));
    if !default_model_valid && is_codingplan_provider_name(&config.default_provider) {
        config.default_model = Some(config.default_provider.clone());
    }
    // Keep the legacy `default_provider` in lock-step with the canonical
    // `default_model` so the two never disagree — otherwise the login report and
    // legacy readers show one model while `effective_model_selection` resolves
    // another (e.g. report says glm-5.1-fallback but the runtime runs deepseek).
    // Only sync a VALID default_model, so a stale one can't clobber an otherwise
    // valid legacy `default_provider`.
    if let Some(dm) = config.default_model.clone() {
        if config.logical_models().contains_key(&dm) {
            config.default_provider = dm;
        }
    }
}

fn fetch_status(user_dir: &std::path::Path) -> Result<StatusResponse> {
    Client::from_stored_auth(user_dir)
        .context(pt(PMsg::PlanBuildClient2))?
        .status_v2()
        .context("status-v2")
}

fn step_status(user_dir: &std::path::Path) -> (StepResult<StatusResponse>, bool) {
    match fetch_status(user_dir) {
        Ok(status) => (StepResult::Ok(status), false),
        Err(error) => (
            StepResult::Err(format!("{error:#}")),
            is_auth_expired(&error),
        ),
    }
}

/// Truncate a single-line message to at most `max` chars, appending `…`
/// when shortened. Char-boundary safe (won't split a UTF-8 codepoint).
/// Used when rendering error messages whose source includes a server
/// response body — useful diagnostic prefix, useless multi-KB tail.
fn truncate_inline(msg: &str, max: usize) -> String {
    if msg.chars().count() <= max {
        return msg.to_string();
    }
    let mut out: String = msg.chars().take(max).collect();
    out.push('…');
    out
}

/// Format a duration in seconds as a short human-readable label —
/// `90s`, `5m`, `2h 30m`, `3d 4h`. Replaces the previous "{N}s" which
/// was unreadable for anything past a minute (e.g. "in 86340s" instead
/// of "in 23h 59m").
///
/// Pick the rate-limit window that is *actually blocking* the user, if any.
///
/// `pub` so the `/status` rendering in atomcode-tuix can share the same
/// formatter — keeps the `用量 重置于 ...（2h 后）` line consistent
/// between `/login`'s CodingPlan setup output and `/status`'s
/// CodingPlan section. (Pre-fix they diverged: setup said `2h`, status
/// said `5984s`.)
pub fn format_duration_secs(secs: i64) -> String {
    if secs < 0 {
        return "—".into();
    }
    let s = secs as u64;
    if s < 60 {
        return format!("{}s", s);
    }
    let (m, sr) = (s / 60, s % 60);
    if m < 60 {
        return if sr == 0 {
            format!("{}m", m)
        } else {
            format!("{}m {}s", m, sr)
        };
    }
    let (h, mr) = (m / 60, m % 60);
    if h < 24 {
        return if mr == 0 {
            format!("{}h", h)
        } else {
            format!("{}h {}m", h, mr)
        };
    }
    let (d, hr) = (h / 24, h % 24);
    if hr == 0 {
        format!("{}d", d)
    } else {
        format!("{}d {}h", d, hr)
    }
}

/// Decide the config-key name for each model. Single model → bare
/// `AtomGit` (keeps the name tidy for the common case); 2+ models →
/// `AtomGit-{name with / replaced by -}`.
#[cfg(test)]
fn provider_names_for(model_names: &[String]) -> Vec<String> {
    if model_names.len() == 1 {
        vec![provider_prefix().to_string()]
    } else {
        model_names
            .iter()
            .map(|m| format!("{}-{}", provider_prefix(), sanitize_model_for_name(m)))
            .collect()
    }
}

/// Turn `moonshotai/Kimi-K2-Instruct` → `moonshotai-Kimi-K2-Instruct`.
/// Only swaps `/`; other punctuation stays verbatim (model names in the
/// wild use `.` and digits freely, and TOML keys handle those fine).
fn sanitize_model_for_name(model: &str) -> String {
    model.replace('/', "-")
}

/// Build a ProviderConfig from a model-list entry. The server's
/// per-model fields take precedence; missing fields fall back to the
/// historical fallbacks ([`codingplan_llm_base_url`] / `PROVIDER_TYPE`), and the
/// context window is floored at [`MIN_CONTEXT_WINDOW`], so older `models-v3`
/// payloads without the new columns continue to work without code changes.
///
/// `api_key` is carried through only when the payload supplies one, for a
/// gateway that authenticates with a key instead of the OAuth bearer. Absent —
/// the case for every model the hosted service returns — it stays `None` and
/// `create_provider()` loads the OAuth token at runtime via `auth.toml`, so the
/// login token is still never written into the user's `config.toml`.
fn build_codingplan_provider(entry: &ModelEntry) -> ProviderConfig {
    ProviderConfig {
        api_key_is_resolved: false,
        headers: Default::default(),
        provider_type: entry
            .provider_type
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| PROVIDER_TYPE.to_string()),
        api_key: entry.api_key.clone().filter(|key| !key.trim().is_empty()),
        model: entry.display_model_name.clone(),
        base_url: Some(
            entry
                .base_url
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(codingplan_llm_base_url),
        ),
        system_prompt: None,
        // Prefer the gateway's explicit per-model capability. `None` is kept
        // for older models-v3 payloads so the existing model-name heuristic
        // remains the backward-compatible fallback at provider resolution.
        supports_vision: entry.supports_vision,
        user_agent: None,
        // `context_window: 0` from a misconfigured row would degrade
        // every request to a zero-token window; treat that as
        // "missing" and fall back rather than ship a broken provider.
        // Floored at `MIN_CONTEXT_WINDOW` so conservative gateway values
        // (e.g. 64k) don't needlessly cap long turns; a larger server
        // window is kept as-is.
        context_window: entry
            .context_window
            .filter(|n| *n > 0)
            .unwrap_or(0)
            .max(MIN_CONTEXT_WINDOW),
        // Match model discovery's output-budget precedence. Reject values that
        // cannot be represented by the runtime's u32 instead of wrapping them.
        max_tokens: entry
            .max_output_tokens
            .filter(|&n| n > 0 && u32::try_from(n).is_ok())
            .or_else(|| {
                entry
                    .max_tokens
                    .filter(|&n| n > 0 && u32::try_from(n).is_ok())
            }),
        thinking_type: None,
        thinking_keep: None,
        reasoning_history: None,
        reasoning_effort: None,
        // Prefer the gateway's advertised per-model list (non-empty) verbatim; fall back
        // to the client builtin when the server omits it or sends an empty list (older /
        // production servers, or models with no effort switching).
        reasoning_effort_levels: entry
            .reasoning_effort_levels
            .as_deref()
            .filter(|levels| !levels.is_empty())
            .map(<[String]>::to_vec)
            .or_else(|| {
                atomcode_config::config::codingplan_builtin_effort_levels(&entry.display_model_name)
            }),
        // Display alias / description advertised by the gateway. An empty
        // string is treated as "not sent" so a misconfigured row never
        // blanks a picker label; `None` falls back to the raw model name.
        alias: entry.alias.clone().filter(|a| !a.is_empty()),
        desc: entry.desc.clone().filter(|d| !d.is_empty()),
        alias_en: entry.alias_en.clone().filter(|a| !a.is_empty()),
        desc_en: entry.desc_en.clone().filter(|d| !d.is_empty()),
        thinking_enabled: None,
        thinking_budget: None,
        skip_tls_verify: false,
        ephemeral: false,
        // Server-driven capability rank for subagent strong/weak routing (None ⇒ not
        // participating). Threaded verbatim so re-ranking models needs no client release.
        capable_model: entry.capable_model,
        retry_max_attempts: None,
        response_header_timeout_secs: None,
    }
}

/// Resolve the effective image-input capability advertised by models-v3.
/// An explicit server value is authoritative; older payloads without the field
/// retain the historical model-name heuristic.
fn model_entry_supports_vision(entry: &ModelEntry) -> bool {
    entry.supports_vision.unwrap_or_else(|| {
        atomcode_config::util::model_name_suggests_vision(&entry.display_model_name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Build a `ModelEntry` for tests that only care about the
    /// model name and want every other field to take its fallback
    /// (`base_url` → [`codingplan_llm_base_url`], `provider_type` →
    /// `PROVIDER_TYPE`, `context_window` → [`MIN_CONTEXT_WINDOW`] floor,
    /// `plan_available: true`).
    /// Lets the bulk of the test suite stay short while the
    /// per-field-override behaviour gets its own dedicated tests
    /// further down.
    fn entry(display_model_name: &str) -> super::super::types::ModelEntry {
        super::super::types::ModelEntry {
            display_model_name: display_model_name.to_string(),
            plan_available: true,
            capable_model: None,
            ..Default::default()
        }
    }

    fn blank_config() -> Config {
        Config::default()
    }

    #[test]
    fn model_output_budget_deserializes_and_keeps_server_values() {
        for (fields, expected) in [
            (serde_json::json!({}), None),
            (
                serde_json::json!({"max_tokens": null, "max_output_tokens": null}),
                None,
            ),
            (
                serde_json::json!({"max_tokens": 0, "max_output_tokens": 0}),
                None,
            ),
            (serde_json::json!({"max_tokens": 4096}), Some(4096)),
            (
                serde_json::json!({"max_output_tokens": 393216}),
                Some(393216),
            ),
            (
                serde_json::json!({"max_tokens": 4096, "max_output_tokens": 65536}),
                Some(65536),
            ),
            (
                serde_json::json!({"max_tokens": 4096, "max_output_tokens": 0}),
                Some(4096),
            ),
            (serde_json::json!({"max_tokens": 4294967296_u64}), None),
        ] {
            let mut payload = serde_json::json!({
                "display_model_name": "test-model", "context_window": 512000,
                "plan_available": true
            });
            payload
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            let served: ModelEntry = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(
                build_codingplan_provider(&served).max_tokens,
                expected,
                "{payload}"
            );
        }
    }

    #[test]
    fn model_output_budget_survives_refresh_save_and_resolution() {
        for policy in [
            DefaultModelPolicy::AdoptServerDefault,
            DefaultModelPolicy::PreservePrevious,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let mut latest = blank_config();
            // Both login and background refresh must replace a stale budget,
            // including removing it when the server no longer supplies one.
            for budget in [Some(4096), Some(393216), None] {
                let mut prepared = latest.clone();
                let served: ModelEntry = serde_json::from_value(serde_json::json!({
                    "display_model_name": "test-model", "context_window": 512000,
                    "plan_available": true, "max_tokens": budget
                }))
                .unwrap();
                let models = run_register(&mut prepared, vec![served]);
                let report = SetupReport {
                    login: StepResult::Skipped("test".into()),
                    claim: StepResult::Skipped("test".into()),
                    claim_attempts: Vec::new(),
                    models: StepResult::Ok(models),
                    status: StepResult::Skipped("test".into()),
                    auth_expired: false,
                };
                merge_successful_config(&mut latest, &prepared, &report, policy).unwrap();
                latest.save(&path).unwrap();
                latest = Config::load(&path).unwrap();
                assert_eq!(latest.models[px()].max_tokens, budget);
                assert_eq!(latest.resolve_model(Some(px())).unwrap().max_tokens, budget);
                assert_eq!(
                    latest
                        .provider_config_for_selection(px())
                        .unwrap()
                        .max_tokens,
                    budget
                );
            }
        }
    }

    /// The configured provider prefix. Expectations derive from it rather than
    /// naming a vendor, so a build whose `HOSTED_*` values were replaced still
    /// exercises the same rules.
    fn px() -> &'static str {
        provider_prefix()
    }

    /// `<prefix>-<suffix>` — the shape `provider_names_for` writes.
    fn pxn(suffix: &str) -> String {
        format!("{}-{}", provider_prefix(), suffix)
    }

    #[test]
    fn single_model_uses_bare_prefix() {
        let names = vec!["moonshotai/Kimi-K2-Instruct".into()];
        let p = provider_names_for(&names);
        assert_eq!(p, vec![px().to_string()]);
    }

    #[test]
    fn multiple_models_expand_to_prefix_suffixes() {
        let names = vec![
            "moonshotai/Kimi-K2-Instruct".into(),
            "anthropic/claude-3.5-sonnet".into(),
            "openai/gpt-5".into(),
        ];
        let p = provider_names_for(&names);
        assert_eq!(
            p,
            vec![
                pxn("moonshotai-Kimi-K2-Instruct"),
                pxn("anthropic-claude-3.5-sonnet"),
                pxn("openai-gpt-5"),
            ]
        );
    }

    #[test]
    fn sanitize_replaces_slash_only() {
        // `/` becomes `-`; `.` and digits stay (valid in TOML keys).
        assert_eq!(
            sanitize_model_for_name("anthropic/claude-3.5-sonnet"),
            "anthropic-claude-3.5-sonnet"
        );
    }

    #[test]
    fn is_codingplan_name_matches_prefix_and_exact() {
        assert!(is_codingplan_provider_name("AtomGit"));
        assert!(is_codingplan_provider_name("AtomGit-foo"));
        assert!(is_codingplan_provider_name("AtomGit-moonshotai-Kimi-K2"));
        assert!(!is_codingplan_provider_name("AtomGitPlus"));
        assert!(!is_codingplan_provider_name("atomgit")); // case-sensitive
        assert!(!is_codingplan_provider_name("claude"));
    }

    #[test]
    fn step_models_wipes_stale_atomgit_entries() {
        // Simulate a user who previously ran `/login` (old MiniMax entry)
        // and a manual `/provider` session (custom Anthropic entry). After
        // coding-plan setup, only fresh AtomGit* entries should remain;
        // the manual Anthropic one stays.
        let mut config = blank_config();
        config.providers.insert(
            px().to_string(),
            build_codingplan_provider(&entry("stale-MiniMax")),
        );
        config.providers.insert(
            pxn("legacy"),
            build_codingplan_provider(&entry("another-stale")),
        );
        config.providers.insert(
            "claude".to_string(),
            build_codingplan_provider(&entry("anthropic/claude-3.5")),
        );

        // Manually drive the "install" side without network — mirror
        // what step_models_and_register does after a successful API call.
        let names = vec!["meta-llama/Llama-3-70B".to_string()];
        let stale: Vec<String> = config
            .providers
            .keys()
            .filter(|k| is_codingplan_provider_name(k))
            .cloned()
            .collect();
        for k in stale {
            config.providers.remove(&k);
        }
        let provider_names = provider_names_for(&names);
        for (pname, m) in provider_names.iter().zip(names.iter()) {
            config
                .providers
                .insert(pname.clone(), build_codingplan_provider(&entry(m)));
        }
        config.default_provider = provider_names[0].clone();

        assert_eq!(
            config.providers.len(),
            2,
            "claude + one fresh CodingPlan entry"
        );
        assert!(
            config.providers.contains_key("claude"),
            "unrelated entry kept"
        );
        assert!(
            config.providers.contains_key(px()),
            "fresh CodingPlan entry added"
        );
        assert!(
            !config.providers.contains_key(&pxn("legacy")),
            "stale removed"
        );
        let fresh = &config.providers[px()];
        assert_eq!(fresh.model, "meta-llama/Llama-3-70B");
        assert_eq!(
            fresh.base_url.as_deref(),
            Some(codingplan_llm_base_url().as_str())
        );
        assert_eq!(fresh.provider_type, PROVIDER_TYPE);
        assert_eq!(config.default_provider, px());
    }

    #[test]
    fn codingplan_llm_base_url_matches_the_configured_gateway() {
        // What this pins is the resolution contract, not a hostname: the env
        // override wins when set, otherwise the value is whatever `endpoints`
        // resolves. Naming a host here would break any build that retargets the
        // gateway — which is the whole point of that module.
        //
        // Whether requests to the resulting gateway are *signed* is a separate
        // question owned by `gateway_crypto::is_atomgit_gateway`, tested there.
        //
        // OnceLock caches across test threads, so this reflects whatever the env
        // was at the FIRST call site in the process. That's deliberate: it
        // mirrors production, where the value is fixed for one `atomcode` run.
        let actual = codingplan_llm_base_url();
        let env_override = std::env::var("ATOMCODE_CODINGPLAN_LLM_BASE_URL")
            .ok()
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .filter(|v| !v.is_empty());
        if let Some(want) = env_override {
            assert_eq!(actual, want, "env override must win when set");
        } else {
            assert_eq!(
                actual,
                atomcode_config::endpoints::codingplan_llm_base_url(),
                "must resolve through endpoints, not a local default"
            );
        }
        // A gateway URL the adapter can append `/chat/completions` to.
        assert!(
            actual.starts_with("http://") || actual.starts_with("https://"),
            "gateway must be an absolute URL: {actual}"
        );
        assert!(
            !actual.ends_with('/'),
            "trailing slash would double up: {actual}"
        );
    }

    #[test]
    fn build_provider_uses_canonical_defaults() {
        // All optional server fields missing → fall back to the
        // historical constants. Pins the back-compat path for
        // older `models-v3` builds that don't yet emit `base_url`,
        // `type`, or `context_window`.
        let p = build_codingplan_provider(&entry("foo/bar"));
        assert_eq!(p.provider_type, "openai");
        assert_eq!(
            p.base_url.as_deref(),
            Some(codingplan_llm_base_url().as_str())
        );
        // Missing window → fallback, floored at MIN_CONTEXT_WINDOW.
        assert_eq!(p.context_window, 128_000);
        assert!(
            p.api_key.is_none(),
            "token loaded at runtime from auth.toml"
        );
        assert!(!p.ephemeral);
    }

    #[test]
    fn build_provider_sets_official_deepseek_effort_levels() {
        let deepseek = build_codingplan_provider(&entry("deepseek-v4-flash"));
        assert_eq!(deepseek.reasoning_effort, None);
        assert_eq!(
            deepseek.reasoning_effort_levels.as_deref(),
            Some(["high".to_string(), "max".to_string()].as_slice())
        );

        let glm = build_codingplan_provider(&entry("GLM-5.2"));
        assert_eq!(glm.reasoning_effort_levels, None);
    }

    // models-v3 now advertises per-model `reasoning_effort_levels`. A NON-EMPTY server
    // list is persisted verbatim and overrides the client builtin (deepseek -> [high,max]);
    // an EMPTY list means "no effort switching" and falls back to the builtin (which is
    // None for a non-builtin model), never persisting a bare empty vec.
    #[test]
    fn build_provider_prefers_server_effort_levels_over_builtin() {
        let served = super::super::types::ModelEntry {
            reasoning_effort_levels: Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "xhigh".to_string(),
            ]),
            ..entry("deepseek-v4-flash")
        };
        assert_eq!(
            build_codingplan_provider(&served)
                .reasoning_effort_levels
                .as_deref(),
            Some(["low".to_string(), "medium".to_string(), "xhigh".to_string()].as_slice()),
            "a non-empty server list must be persisted and win over the builtin"
        );

        let empty = super::super::types::ModelEntry {
            reasoning_effort_levels: Some(Vec::new()),
            ..entry("GLM-5.2")
        };
        assert_eq!(
            build_codingplan_provider(&empty).reasoning_effort_levels,
            None,
            "an empty server list is not persisted as an empty vec"
        );
    }

    // The exact models-v3 payload shape from the (pre-prod) gateway must deserialize,
    // carrying `reasoning_effort_levels` through to the `ModelEntry`.
    #[test]
    fn model_entry_deserializes_server_reasoning_effort_levels() {
        let e: super::super::types::ModelEntry = serde_json::from_value(serde_json::json!({
            "display_model_name": "deepseek-v4-flash",
            "type": "openai",
            "plan_available": true,
            "reasoning_effort_levels": ["low", "medium", "xhigh"]
        }))
        .unwrap();
        assert_eq!(
            e.reasoning_effort_levels.as_deref(),
            Some(["low".to_string(), "medium".to_string(), "xhigh".to_string()].as_slice())
        );
        // Absent field (older/production server) → None, so the builtin fallback applies.
        let old: super::super::types::ModelEntry = serde_json::from_value(serde_json::json!({
            "display_model_name": "deepseek-v4-flash", "type": "openai", "plan_available": true
        }))
        .unwrap();
        assert_eq!(old.reasoning_effort_levels, None);
    }

    // Same class as the supports_vision revert: once the server list is persisted, a
    // LATER refresh whose flat provider OMITS `reasoning_effort_levels` (the background
    // auto-sync response can lack it) must NOT revert the richer persisted list to the
    // client builtin. The fold falls back to the builtin on silence; we restore the
    // prior server list keyed by (account, wire model).
    #[test]
    fn persist_preserves_server_effort_levels_when_a_later_refresh_omits_them() {
        let mut cfg = blank_config();
        cfg.provider_accounts.insert(
            "AtomGit".into(),
            serde_json::from_value(serde_json::json!({
                "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1"
            }))
            .unwrap(),
        );
        // A prior full login persisted the gateway's richer list.
        cfg.models.insert(
            pxn("deepseek-v4-flash"),
            serde_json::from_value(serde_json::json!({
                "account": "AtomGit", "model": "deepseek-v4-flash",
                "context_window": 1_000_000,
                "reasoning_effort_levels": ["low", "medium", "xhigh"]
            }))
            .unwrap(),
        );
        // This refresh's flat provider carries NO server list → falls back to the builtin
        // [high, max] (server silent this sync).
        let fresh = build_codingplan_provider(&entry("deepseek-v4-flash"));
        assert_eq!(
            fresh.reasoning_effort_levels.as_deref(),
            Some(["high".to_string(), "max".to_string()].as_slice()),
            "no server list → builtin fallback"
        );
        cfg.providers.insert(pxn("deepseek-v4-flash"), fresh);

        persist_codingplan_as_new_schema(&mut cfg);

        assert_eq!(
            cfg.models[&pxn("deepseek-v4-flash")]
                .reasoning_effort_levels
                .as_deref(),
            Some(["low".to_string(), "medium".to_string(), "xhigh".to_string()].as_slice()),
            "a fieldless refresh must not revert the persisted server list to the builtin"
        );
    }

    // What a person wrote on a managed model or its account is theirs: the background
    // refresh rewrites the entries every so often and used to drop it.
    #[test]
    fn persist_keeps_what_the_person_set_on_a_managed_model() {
        let mut cfg = blank_config();
        cfg.provider_accounts.insert(
            "AtomGit".into(),
            serde_json::from_value(serde_json::json!({
                "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1",
                "display_name": "work", "headers": { "X-Team": "a" }
            }))
            .unwrap(),
        );
        let own = serde_json::json!({
            "account": "AtomGit", "model": "GLM-5.2", "context_window": 1_000,
            "display_name": "mine", "system_prompt": "be brief", "effective_window": 100_000,
            "note": "good at Rust", "thinking_type": "enabled", "thinking_keep": "all",
            "reasoning_history": "all", "thinking_enabled": true, "thinking_budget": 9,
            "retry_max_attempts": 2, "response_header_timeout_secs": 30
        });
        cfg.models
            .insert(pxn("GLM-5.2"), serde_json::from_value(own.clone()).unwrap());
        let mut fresh = build_codingplan_provider(&entry("GLM-5.2"));
        fresh.context_window = 200_000;
        cfg.providers.insert(pxn("GLM-5.2"), fresh);

        persist_codingplan_as_new_schema(&mut cfg);

        let kept = serde_json::to_value(&cfg.models[&pxn("GLM-5.2")]).unwrap();
        for (key, value) in own.as_object().unwrap() {
            if key == "context_window" {
                assert_eq!(
                    kept[key], 200_000,
                    "the server's own fields are the server's"
                );
            } else {
                assert_eq!(&kept[key], value, "{key}");
            }
        }
        let account = &cfg.provider_accounts["AtomGit"];
        assert_eq!(account.display_name.as_deref(), Some("work"));
        assert!(!account.headers.is_empty());
    }

    // Guard: for a model with NO builtin fallback (e.g. GLM-5.2), the fold reflects the
    // server directly — an EXPLICIT server `[]` (effort removed) folds to `None` and must
    // be honored, NOT masked by restoring a stale prior list. Preservation is only for
    // models whose silence-fallback is a concrete builtin list (which would wrongly revert).
    #[test]
    fn persist_honors_server_removing_effort_for_a_non_builtin_model() {
        let mut cfg = blank_config();
        cfg.provider_accounts.insert(
            "AtomGit".into(),
            serde_json::from_value(serde_json::json!({
                "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1"
            }))
            .unwrap(),
        );
        // GLM once had a server-advertised list persisted.
        cfg.models.insert(
            pxn("GLM-5.2"),
            serde_json::from_value(serde_json::json!({
                "account": "AtomGit", "model": "GLM-5.2",
                "reasoning_effort_levels": ["low", "high"]
            }))
            .unwrap(),
        );
        // This refresh the server sends GLM an EMPTY list (effort removed).
        let served = super::super::types::ModelEntry {
            reasoning_effort_levels: Some(Vec::new()),
            ..entry("GLM-5.2")
        };
        cfg.providers
            .insert(pxn("GLM-5.2"), build_codingplan_provider(&served));

        persist_codingplan_as_new_schema(&mut cfg);

        assert_eq!(
            cfg.models[&pxn("GLM-5.2")].reasoning_effort_levels,
            None,
            "server removing effort (via []) on a non-builtin model must be honored, not reverted"
        );
    }

    // Guard: a FRESH server list (differing from the builtin) is authoritative — it must
    // override a stale prior, not be masked by the preservation.
    #[test]
    fn persist_lets_a_fresh_server_effort_list_override_a_prior() {
        let mut cfg = blank_config();
        cfg.provider_accounts.insert(
            "AtomGit".into(),
            serde_json::from_value(serde_json::json!({
                "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1"
            }))
            .unwrap(),
        );
        cfg.models.insert(
            pxn("deepseek-v4-flash"),
            serde_json::from_value(serde_json::json!({
                "account": "AtomGit", "model": "deepseek-v4-flash",
                "reasoning_effort": "medium",
                "reasoning_effort_levels": ["low", "medium", "xhigh"]
            }))
            .unwrap(),
        );
        // Fresh refresh advertises a DIFFERENT (narrowed) list.
        let served = super::super::types::ModelEntry {
            reasoning_effort_levels: Some(vec!["low".to_string(), "max".to_string()]),
            ..entry("deepseek-v4-flash")
        };
        cfg.providers
            .insert(pxn("deepseek-v4-flash"), build_codingplan_provider(&served));

        persist_codingplan_as_new_schema(&mut cfg);

        assert_eq!(
            cfg.models[&pxn("deepseek-v4-flash")].reasoning_effort,
            None,
            "a withdrawn effort must not be sent after refresh"
        );
        assert_eq!(
            cfg.models[&pxn("deepseek-v4-flash")]
                .reasoning_effort_levels
                .as_deref(),
            Some(["low".to_string(), "max".to_string()].as_slice()),
            "a fresh server list wins over the prior"
        );
    }

    // End-to-end: a server-advertised effort list must reach `config.models` (persisted to
    // config.toml) through register → fold, overriding the builtin the whole way.
    #[test]
    fn server_effort_levels_persist_into_config_models_through_the_fold() {
        let mut cfg = blank_config();
        let served = super::super::types::ModelEntry {
            reasoning_effort_levels: Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "xhigh".to_string(),
            ]),
            ..entry("deepseek-v4-flash")
        };
        // Two models keeps the id in the `<prefix>-<model>` form.
        run_register(&mut cfg, vec![served, entry("GLM-5.2")]);
        persist_codingplan_as_new_schema(&mut cfg);

        assert_eq!(
            cfg.models[&pxn("deepseek-v4-flash")]
                .reasoning_effort_levels
                .as_deref(),
            Some(["low".to_string(), "medium".to_string(), "xhigh".to_string()].as_slice()),
            "the server's effort list must land in config.models, not the builtin [high,max]"
        );
    }

    #[test]
    fn build_provider_floors_conservative_server_window() {
        // The gateway reports a conservative 64k for several models; we floor
        // at 128k so long turns aren't needlessly capped.
        let e = super::super::types::ModelEntry {
            context_window: Some(64_000),
            ..entry("GLM-5.2")
        };
        assert_eq!(build_codingplan_provider(&e).context_window, 128_000);
        // A larger server window is kept as-is (never shrunk).
        let big = super::super::types::ModelEntry {
            context_window: Some(200_000),
            ..entry("claude")
        };
        assert_eq!(build_codingplan_provider(&big).context_window, 200_000);
    }

    #[test]
    fn build_provider_preserves_explicit_vision_capability() {
        let enabled = super::super::types::ModelEntry {
            supports_vision: Some(true),
            ..entry("plain-model-name")
        };
        assert_eq!(
            build_codingplan_provider(&enabled).supports_vision,
            Some(true)
        );

        // An explicit server opt-out is authoritative even when the model name
        // would otherwise trigger the local vision-name heuristic.
        let disabled = super::super::types::ModelEntry {
            supports_vision: Some(false),
            ..entry("Qwen3-VL-8B-Instruct")
        };
        assert_eq!(
            build_codingplan_provider(&disabled).supports_vision,
            Some(false)
        );
        let legacy = entry("Qwen3-VL-8B-Instruct");
        assert_eq!(build_codingplan_provider(&legacy).supports_vision, None);
    }

    #[test]
    fn build_provider_uses_server_overrides_when_present() {
        // Per-model server fields take precedence over the
        // hard-coded fallbacks. Mirrors the new wire shape:
        // `base_url`, `type`, `context_window` all populated.
        let e = super::super::types::ModelEntry {
            id: 2052994857682014210,
            is_infinity: 2,
            is_atomcode_exclusive: 1,
            display_model_name: "GLM-5.1".into(),
            base_url: Some("https://custom.example.com/v1".into()),
            provider_account: None,
            provider_type: Some("claude".into()),
            context_window: Some(128_000),
            max_tokens: Some(4096),
            max_output_tokens: None,
            supports_vision: Some(true),
            plan_available: true,
            capable_model: None,
            reasoning_effort_levels: None,
            alias: None,
            desc: None,
            alias_en: None,
            desc_en: None,
            api_key: None,
        };
        let p = build_codingplan_provider(&e);
        assert_eq!(p.model, "GLM-5.1");
        assert_eq!(p.provider_type, "claude");
        assert_eq!(p.base_url.as_deref(), Some("https://custom.example.com/v1"));
        assert_eq!(p.context_window, 128_000);
        assert_eq!(p.max_tokens, Some(4096));
        assert_eq!(p.supports_vision, Some(true));
    }

    #[test]
    fn build_provider_treats_empty_or_zero_overrides_as_missing() {
        // Defensive: a malformed server row (empty string base_url /
        // type, zero context window) shouldn't ship a provider that
        // refuses every request. Fall back to constants instead.
        let e = super::super::types::ModelEntry {
            display_model_name: "weird".into(),
            base_url: Some(String::new()),
            provider_type: Some(String::new()),
            context_window: Some(0),
            plan_available: true,
            capable_model: None,
            ..Default::default()
        };
        let p = build_codingplan_provider(&e);
        assert_eq!(p.provider_type, "openai");
        assert_eq!(
            p.base_url.as_deref(),
            Some(codingplan_llm_base_url().as_str())
        );
        // Zero treated as missing → fallback, floored at MIN_CONTEXT_WINDOW.
        assert_eq!(p.context_window, 128_000);
    }

    #[test]
    fn model_entry_deserialises_new_wire_shape() {
        // The exact JSON payload from the spec —
        // every new field must parse without error.
        let raw = r#"[{
            "id": 2052994857682014210,
            "is_infinity": 2,
            "is_atomcode_exclusive": 1,
            "display_model_name": "GLM-5.1",
            "base_url": "https://api-ai.gitcode.com/v1",
            "type": "openai",
            "context_window": 64000,
            "supports_vision": true,
            "plan_available": true
        }]"#;
        let list: Vec<super::super::types::ModelEntry> =
            serde_json::from_str(raw).expect("payload deserialises");
        assert_eq!(list.len(), 1);
        let m = &list[0];
        assert_eq!(m.id, 2052994857682014210);
        assert_eq!(m.is_infinity, 2);
        assert_eq!(m.is_atomcode_exclusive, 1);
        assert_eq!(m.display_model_name, "GLM-5.1");
        assert_eq!(m.base_url.as_deref(), Some("https://api-ai.gitcode.com/v1"));
        assert_eq!(m.provider_type.as_deref(), Some("openai"));
        assert_eq!(m.context_window, Some(64_000));
        assert_eq!(m.supports_vision, Some(true));
        assert!(m.plan_available);
    }

    #[test]
    fn model_entry_deserialises_legacy_wire_shape() {
        // Older server build with only the v2-minimum fields. New
        // fields default to `None` / `0` so older payloads keep
        // working — the orchestrator falls back to the constants.
        let raw = r#"[{
            "id": 1,
            "is_atomcode_exclusive": 0,
            "display_model_name": "legacy/model",
            "plan_available": true
        }]"#;
        let list: Vec<super::super::types::ModelEntry> =
            serde_json::from_str(raw).expect("legacy payload deserialises");
        let m = &list[0];
        assert_eq!(m.display_model_name, "legacy/model");
        assert!(m.base_url.is_none());
        assert!(m.provider_type.is_none());
        assert!(m.context_window.is_none());
        assert!(m.supports_vision.is_none());
        assert_eq!(m.is_infinity, 0);
    }

    /// Render exercise: every step Ok. Verifies the three-line output
    /// structure the user sees on a fresh happy-path run.
    #[test]
    fn render_happy_path_has_all_checkmarks() {
        let report = SetupReport {
            login: StepResult::Ok(LoginInfo {
                username: "theo".into(),
                display_name: Some("Theo".into()),
                email: Some("theo@example.com".into()),
            }),
            claim: StepResult::Ok(ClaimInfo {
                message: "领取成功".into(),
                duplicate: false,
                plan_type: PlanType::Max,
            }),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec!["moonshotai/Kimi-K2-Instruct".into()],
                provider_names: vec![px().to_string()],
                default_provider: px().to_string(),
                vision_preprocessor: VisionPreprocessorOutcome::UnchangedNone,
                all_models: vec![],
            }),
            status: StepResult::Ok(crate::types::StatusResponse {
                codingplan_free: Some(crate::types::PlanInfo {
                    plan_name: "CodingPlan Free".into(),
                    status: 1,
                    claimed_at: "2026-04-22".into(),
                    expires_at: "2026-05-22".into(),
                    remaining_days: 29,
                    total_days: 30,
                    apply_id: 1,
                }),
                current_usage: Some(crate::types::UsageInfo {
                    placeholder: false,
                    window_token_limit: 50000,
                    window_tokens_used: 0,
                    usage_percent: 0.0,
                    window_hours: 1,
                    reset_at: "2026-04-23T12:13:14".into(),
                    reset_at_display: "12:13".into(),
                    seconds_until_reset: 693,
                    reset_label: String::new(),
                    usage_status_desc: String::new(),
                }),
                audit_status: 1,
                expires_at: Some("2026-05-22".into()),
                window_quota_exhausted: false,
                window_quota_hint: None,
                rate_limit_windows: vec![],
            }),
            auth_expired: false,
        };
        let out = report.render();
        assert!(out.contains("✓ Logged in as Theo"));
        assert!(out.contains("theo@example.com"));
        assert!(out.contains("CodingPlan claimed"));
        assert!(out.contains("Kimi-K2-Instruct"));
        assert!(out.contains(px()));
        assert!(out.contains("(default)"));
        assert!(out.contains("CodingPlan Free"));
        assert!(out.contains("12:13"));
        assert!(report.should_persist_config());
    }

    /// Render exercise: claim returned duplicate=true. Must render as
    /// a skipped checkmark, NOT a failure — user already had the plan.
    #[test]
    fn render_claim_duplicate_renders_as_success() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in as theo".into()),
            claim: StepResult::Skipped("already claimed / in review".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec!["a/b".into()],
                provider_names: vec![px().to_string()],
                default_provider: px().to_string(),
                vision_preprocessor: VisionPreprocessorOutcome::UnchangedNone,
                all_models: vec![],
            }),
            status: StepResult::Err("request timeout".into()),
            auth_expired: false,
        };
        let out = report.render();
        assert!(out.contains("✓ already logged in"));
        assert!(out.contains("already claimed"));
        assert!(!out.contains("× CodingPlan claim"), "duplicate ≠ failure");
        // Status failed but it's warn-only: ⚠ prefix, NOT ✗.
        assert!(out.contains("⚠ Status fetch failed"));
        assert!(!out.contains("× Status"));
        // Login skipped + models ok ⇒ config should still be persisted.
        assert!(report.should_persist_config());
    }

    /// Regression: when a fresh claim hasn't activated yet the backend
    /// returns `claimed_at: null, expires_at: null, total_days: 0,
    /// remaining_days: 0`. Pre-fix the render line came out as
    /// `Plan: CodingPlan Free  ·  expires  (0d / 0d remaining)` — empty
    /// gap in the middle + bogus zeros, looked like a parser bug. Now
    /// the empty-expiry case shows a meaningful "pending activation"
    /// state instead.
    #[test]
    fn render_status_pending_activation_omits_zero_expiry() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: "claimed".into(),
                duplicate: false,
                plan_type: PlanType::Max,
            }),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec!["a/b".into()],
                provider_names: vec![px().to_string()],
                default_provider: px().to_string(),
                vision_preprocessor: VisionPreprocessorOutcome::UnchangedNone,
                all_models: vec![],
            }),
            status: StepResult::Ok(crate::types::StatusResponse {
                codingplan_free: Some(crate::types::PlanInfo {
                    plan_name: "CodingPlan Free".into(),
                    status: 0,
                    claimed_at: String::new(),
                    expires_at: String::new(),
                    remaining_days: 0,
                    total_days: 0,
                    apply_id: 0,
                }),
                current_usage: None,
                audit_status: 0,
                expires_at: None,
                window_quota_exhausted: false,
                window_quota_hint: None,
                rate_limit_windows: vec![],
            }),
            auth_expired: false,
        };
        let out = report.render();
        assert!(
            out.contains("Plan: CodingPlan Free"),
            "plan name still shown: {}",
            out
        );
        assert!(
            out.contains("pending activation"),
            "must surface pending state to user: {}",
            out
        );
        assert!(
            !out.contains("(0d / 0d"),
            "bogus zero countdown must not render: {}",
            out
        );
        assert!(
            !out.contains("expires  ("),
            "empty expires-date with double space must not render: {}",
            out
        );
    }

    /// Render exercise: login failed. Downstream steps are pre-marked
    /// with the cascade sentinel; format() suppresses them so only the
    /// login-failure line appears. Config must NOT be persisted.
    #[test]
    fn render_login_failed_blocks_persist_and_suppresses_cascade() {
        let report = SetupReport {
            login: StepResult::Err("browser handshake timed out".into()),
            claim: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            claim_attempts: Vec::new(),
            models: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: false,
        };
        let out = report.render();
        assert!(out.contains("× Login failed"));
        // Cascade rows must NOT appear.
        assert!(
            !out.contains("CodingPlan claim"),
            "no cascade claim row on login fail"
        );
        assert!(
            !out.contains("Models step"),
            "no cascade models row on login fail"
        );
        assert!(
            !out.contains("Status fetch"),
            "no cascade status row on login fail"
        );
        // Login Err ⇒ should_persist_config = false (login.is_ok_or_skipped() is false).
        assert!(
            !report.should_persist_config(),
            "don't write config on login failure"
        );
    }

    /// Regression: claim returned Err (e.g. AtomGit `claim-v2` 500
    /// with the Spring `UnexpectedRollbackException` payload). `run()`
    /// short-circuits and stamps the cascade sentinel into `models` /
    /// `status`. Before this fix, `should_persist_config` only
    /// checked `login` and `models` — both `is_ok_or_skipped()` =
    /// `true` here — so the gate flipped open and `save_and_reload`
    /// rewrote `config.toml`. Surfaced to the user as "claim failed
    /// but models still got written to my config". Now the predicate
    /// also requires `claim.is_ok_or_skipped()` so any real claim
    /// failure blocks the persist.
    #[test]
    fn claim_err_blocks_persist() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Err(
                "claim Pro request: claim-v2 returned 500 Internal Server Error \
                 — Transaction rolled back because it has been marked as rollback-only"
                    .into(),
            ),
            claim_attempts: Vec::new(),
            models: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: false,
        };
        assert!(
            !report.should_persist_config(),
            "claim Err must block save_and_reload — config rewrite was overwriting \
             manual edits between TUI startup and /codingplan",
        );
        // Sanity-check: the duplicate-claim Skipped path (server says
        // "already claimed") must STILL persist so two-runs-in-a-row
        // /codingplan keeps working as a model-list sync.
        let dup = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Skipped("already claimed / using Max".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec!["a/b".into()],
                provider_names: vec![px().to_string()],
                default_provider: px().to_string(),
                vision_preprocessor: VisionPreprocessorOutcome::UnchangedNone,
                all_models: vec![],
            }),
            status: StepResult::Err("status fetch timeout".into()),
            auth_expired: false,
        };
        assert!(
            dup.should_persist_config(),
            "duplicate-claim Skipped must still allow persist (it's the model-sync path)",
        );
    }

    /// `auth_expired = true` MUST NOT flip `should_persist_config()`
    /// open on its own — the gate already requires every critical step
    /// to be `is_ok_or_skipped`, and that's where the actual safety
    /// lives. `auth_expired` is a side-channel for the shell to decide
    /// "retry with fresh OAuth"; it's orthogonal to "is this report
    /// good enough to write to disk". Regression guard: a future
    /// refactor that ANDs `auth_expired` into the predicate would
    /// double-gate (claim Err + auth_expired both block) but a future
    /// refactor that ORs it the wrong way would open the persist gate
    /// on an auth-expired-but-otherwise-skipped report. Lock the
    /// orthogonality in.
    #[test]
    fn auth_expired_alone_does_not_change_persist_gate() {
        // All-Skipped report (login skipped, no claim attempted, etc.)
        // with auth_expired=true. Persist gate is driven by the step
        // outcomes — Skipped counts as "ok or skipped" — so this should
        // still allow persist.
        let allow = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Skipped("already claimed".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec!["a/b".into()],
                provider_names: vec![px().to_string()],
                default_provider: px().to_string(),
                vision_preprocessor: VisionPreprocessorOutcome::UnchangedNone,
                all_models: vec![],
            }),
            status: StepResult::Skipped("ok".into()),
            auth_expired: true,
        };
        assert!(
            allow.should_persist_config(),
            "auth_expired must not gate persist when every critical step \
             is ok/skipped — it's a side-channel for retry, not safety",
        );

        // Claim Err report. Persist gate already false, auth_expired
        // doesn't matter.
        let block = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Err("auth failed".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: true,
        };
        assert!(
            !block.should_persist_config(),
            "claim Err already blocks persist — auth_expired doesn't \
             relax it",
        );
    }

    /// Per-tier cascade rendering: Max refused (额度已满) → Pro
    /// refused (额度已满) → Lite claimed. Only the winning tier
    /// surfaces — intermediate refusals like "Max 套餐尚未开放" are
    /// noise once a higher tier succeeds, and users will pay for
    /// upgrades on the web rather than via the CLI cascade.
    #[test]
    fn render_per_tier_cascade_shows_only_winning_tier() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in as Code_dh".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: "claimed".into(),
                duplicate: false,
                plan_type: PlanType::Lite,
            }),
            claim_attempts: vec![
                TierAttempt {
                    tier: PlanType::Max,
                    outcome: TierOutcome::Refused {
                        message: "额度已满".into(),
                    },
                },
                TierAttempt {
                    tier: PlanType::Pro,
                    outcome: TierOutcome::Refused {
                        message: "额度已满".into(),
                    },
                },
                TierAttempt {
                    tier: PlanType::Lite,
                    outcome: TierOutcome::Claimed {
                        message: "领取成功".into(),
                        plan_name: String::new(),
                    },
                },
            ],
            models: StepResult::Skipped("models step not exercised here".into()),
            status: StepResult::Skipped("status not exercised here".into()),
            auth_expired: false,
        };
        let out = report.render();
        // Lite must surface as 生效 / active (the winner).
        assert!(
            out.contains("CodingPlan Lite 生效") || out.contains("CodingPlan Lite active"),
            "Lite success row missing: {}",
            out
        );
        // Max + Pro refusal rows must NOT appear — the cascade
        // intermediates are suppressed by design ("Max 套餐尚未开放"
        // was spamming every successful run before this change).
        assert!(
            !out.contains("CodingPlan Max"),
            "Max refusal row must be suppressed: {}",
            out
        );
        assert!(
            !out.contains("CodingPlan Pro"),
            "Pro refusal row must be suppressed: {}",
            out
        );
        // 「领取」字样应彻底消失 — neither successes nor failures
        // should still carry the old claim wording.
        assert!(
            !out.contains("领取"),
            "no '领取' wording should remain in rendered output: {}",
            out
        );
        // The legacy single-line summary must NOT appear when
        // claim_attempts is populated — would be a duplicate row.
        assert!(
            !out.contains("CodingPlan claimed"),
            "legacy claim-summary row must be suppressed when per-tier rows present: {}",
            out
        );
    }

    /// When the server returns `plan_name`, the success row shows the
    /// user's *actual* plan ("CodingPlan Pro") rather than the requested
    /// cascade tier ("Max"). Fixes the misleading "CodingPlan Max 生效"
    /// line that appeared while the status block below showed Pro.
    #[test]
    fn render_success_row_uses_server_plan_name_over_requested_tier() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Skipped("already claimed — using Max".into()),
            claim_attempts: vec![TierAttempt {
                tier: PlanType::Max,
                outcome: TierOutcome::AlreadyHeld {
                    message: "已领取".into(),
                    plan_name: "CodingPlan Pro".into(),
                },
            }],
            models: StepResult::Skipped("models step not exercised here".into()),
            status: StepResult::Skipped("status not exercised here".into()),
            auth_expired: false,
        };
        let out = report.render();
        assert!(
            out.contains("CodingPlan Pro 生效") || out.contains("CodingPlan Pro active"),
            "server plan_name (Pro) must drive the 生效 row: {}",
            out
        );
        assert!(
            !out.contains("CodingPlan Max"),
            "requested tier (Max) must not surface when plan_name is present: {}",
            out
        );
    }

    #[test]
    fn render_duplicate_claim_uses_the_plan_from_status_when_claim_omits_it() {
        let mut report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Skipped("already claimed".into()),
            claim_attempts: vec![TierAttempt {
                tier: PlanType::Max,
                outcome: TierOutcome::AlreadyHeld {
                    message: String::new(),
                    plan_name: String::new(),
                },
            }],
            models: StepResult::Skipped("models step not exercised here".into()),
            status: StepResult::Ok(status_with_plan(Some("CodingPlan Lite"))),
            auth_expired: false,
        };
        let out = report.render();
        assert!(out.contains("CodingPlan Lite 生效") || out.contains("CodingPlan Lite active"));
        assert!(!out.contains("CodingPlan Max"));

        report.status = StepResult::Err("status unavailable".into());
        assert!(!report.render().contains("✓ CodingPlan"));
    }

    /// Legacy gateway: no `plan_name` → fall back to the requested
    /// cascade tier so old servers keep rendering "CodingPlan Lite 生效".
    #[test]
    fn render_success_row_falls_back_to_tier_when_plan_name_empty() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: "claimed".into(),
                duplicate: false,
                plan_type: PlanType::Lite,
            }),
            claim_attempts: vec![TierAttempt {
                tier: PlanType::Lite,
                outcome: TierOutcome::Claimed {
                    message: "领取成功".into(),
                    plan_name: String::new(),
                },
            }],
            models: StepResult::Skipped("models step not exercised here".into()),
            status: StepResult::Skipped("status not exercised here".into()),
            auth_expired: false,
        };
        let out = report.render();
        assert!(
            out.contains("CodingPlan Lite 生效") || out.contains("CodingPlan Lite active"),
            "empty plan_name must fall back to requested tier (Lite): {}",
            out
        );
    }

    /// Per-tier cascade where every tier refused — winning tier is
    /// `None`, overall claim is `Err`. Per-tier failure rows are
    /// suppressed; a single consolidated failure line surfaces so the
    /// user still gets a signal that no plan was activated.
    #[test]
    fn render_per_tier_cascade_all_refused() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            // Bare server message — no English wrapper. Mirrors the
            // new try_claim_with_cascade() output shape.
            claim: StepResult::Err("Lite: 暂无开放".into()),
            claim_attempts: vec![
                TierAttempt {
                    tier: PlanType::Max,
                    outcome: TierOutcome::Refused {
                        message: "暂无开放".into(),
                    },
                },
                TierAttempt {
                    tier: PlanType::Pro,
                    outcome: TierOutcome::Refused {
                        message: "暂无开放".into(),
                    },
                },
                TierAttempt {
                    tier: PlanType::Lite,
                    outcome: TierOutcome::Refused {
                        message: "暂无开放".into(),
                    },
                },
            ],
            models: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: false,
        };
        let out = report.render();
        // No per-tier failure rows — `Max/Pro/Lite` strings must not
        // appear anywhere in the output.
        for tier in &["Max", "Pro", "Lite"] {
            let needle = format!("CodingPlan {}", tier);
            assert!(
                !out.contains(&needle),
                "{} tier row must be suppressed in all-refused case: {}",
                tier,
                out
            );
        }
        // 「领取」字样应彻底消失.
        assert!(
            !out.contains("领取"),
            "no '领取' wording should remain in rendered output: {}",
            out
        );
        // BUT we must still emit a single consolidated failure line so
        // the user knows the step didn't succeed — driven by the
        // overall `claim` Err falling through to CpClaimFailed.
        assert!(
            out.contains("CodingPlan 套餐配置失败") || out.contains("CodingPlan tier setup failed"),
            "consolidated failure row must appear when no tier succeeds: {}",
            out
        );
        // Models row also suppressed (cascade sentinel).
        assert!(
            !out.contains("Models step"),
            "cascade-from-claim-fail must hide models row: {}",
            out
        );
    }

    /// Per-tier cascade where Max errored (5xx). Per-tier failure
    /// rows are suppressed, but the overall `claim` Err falls through
    /// to a single consolidated failure line — and that line must
    /// truncate a long error so a 500-char stack trace doesn't blow
    /// up the row.
    #[test]
    fn render_all_errored_consolidated_row_truncates_long_message() {
        let long_err = "x".repeat(500);
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Err(format!("claim Max request: {}", long_err)),
            claim_attempts: vec![TierAttempt {
                tier: PlanType::Max,
                outcome: TierOutcome::Errored {
                    error: long_err.clone(),
                },
            }],
            models: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: false,
        };
        let out = report.render();
        // No per-tier "Max" row.
        assert!(
            !out.contains("CodingPlan Max"),
            "per-tier Max row must be suppressed: {}",
            out
        );
        // Consolidated failure row is present (driven by claim Err).
        assert!(
            out.contains("CodingPlan 套餐配置失败") || out.contains("CodingPlan tier setup failed"),
            "consolidated failure row must appear: {}",
            out
        );
        // The full 500-char error must NOT appear verbatim — truncated.
        assert!(
            !out.contains(&long_err),
            "long error must be truncated, not pasted whole: {}",
            out
        );
    }

    /// All-fail with no server detail anywhere — overall Err is empty
    /// AND every TierAttempt has empty message/error. Render must
    /// emit the bare-prefix variant (no dangling `— `).
    #[test]
    fn render_all_failed_with_no_detail_uses_bare_prefix() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Err(String::new()),
            claim_attempts: vec![
                TierAttempt {
                    tier: PlanType::Max,
                    outcome: TierOutcome::Refused {
                        message: String::new(),
                    },
                },
                TierAttempt {
                    tier: PlanType::Pro,
                    outcome: TierOutcome::Refused {
                        message: String::new(),
                    },
                },
                TierAttempt {
                    tier: PlanType::Lite,
                    outcome: TierOutcome::Refused {
                        message: String::new(),
                    },
                },
            ],
            models: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: false,
        };
        let out = report.render();
        // Prefix renders.
        assert!(
            out.contains("CodingPlan 套餐配置失败") || out.contains("CodingPlan tier setup failed"),
            "bare failure prefix must appear: {}",
            out
        );
        // No dangling em-dash — body is empty so the suffix is skipped.
        assert!(
            !out.contains("套餐配置失败 — ") && !out.contains("tier setup failed — "),
            "must not render `— ` with empty body: {:?}",
            out
        );
    }

    /// Render exercise: multi-model report. Verifies each provider
    /// name gets its own bullet + `(default)` marks only the first.
    #[test]
    fn render_multi_model_lists_all_providers_with_default_mark() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in as theo".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: String::new(),
                duplicate: false,
                plan_type: PlanType::Max,
            }),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec![
                    "moonshotai/Kimi-K2-Instruct".into(),
                    "anthropic/claude-3.5-sonnet".into(),
                    "openai/gpt-5".into(),
                ],
                provider_names: vec![
                    pxn("moonshotai-Kimi-K2-Instruct"),
                    pxn("anthropic-claude-3.5-sonnet"),
                    pxn("openai-gpt-5"),
                ],
                default_provider: pxn("moonshotai-Kimi-K2-Instruct"),
                vision_preprocessor: VisionPreprocessorOutcome::UnchangedNone,
                all_models: vec![
                    entry("moonshotai/Kimi-K2-Instruct"),
                    super::super::types::ModelEntry {
                        provider_type: Some("claude".into()),
                        ..entry("anthropic/claude-3.5-sonnet")
                    },
                    entry("openai/gpt-5"),
                ],
            }),
            status: StepResult::Err("status endpoint 500".into()),
            auth_expired: false,
        };
        let out = report.render();
        // Two folded accounts (openai=AtomGit, claude=AtomGit-anthropic), 3 models.
        assert!(out.contains("Added 2 accounts · 3 models"));
        assert!(out.contains(&format!(
            "{}  ·  moonshotai/Kimi-K2-Instruct  (default)",
            px()
        )));
        assert!(out.contains(&format!(
            "{}-anthropic  ·  anthropic/claude-3.5-sonnet\n",
            px()
        )));
        assert!(
            !out.contains("anthropic/claude-3.5-sonnet  (default)"),
            "only first is default"
        );
    }

    /// Render exercise: claim failed. The cascade markers on models +
    /// status must render as nothing — the claim-failed line is the
    /// explanation, repeating it twice more is noise.
    #[test]
    fn render_claim_failed_suppresses_cascade_rows() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in as theo".into()),
            claim: StepResult::Err("今日codingplan申请额度已满，请明天再试".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
            auth_expired: false,
        };
        let out = report.render();
        assert!(out.contains("× CodingPlan tier setup failed"));
        assert!(out.contains("今日codingplan申请额度已满"));
        // The cascade rows must NOT appear.
        assert!(
            !out.contains("Models step skipped"),
            "no cascade row for models"
        );
        assert!(
            !out.contains("Status fetch skipped"),
            "no cascade row for status"
        );
        assert!(
            !out.contains("Added "),
            "must not say 'Added N providers' on claim fail"
        );
        // The huge JSON body that used to leak through here must NOT appear.
        assert!(!out.contains("invalid type: null"));
        assert!(!out.contains("plan_name"));
    }

    /// Non-cascade Skipped reasons still render — only the sentinel
    /// (`__cascade_upstream_fail__`) is suppressed.
    #[test]
    fn render_skipped_with_non_cascade_reason_still_shows() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in as theo".into()),
            claim: StepResult::Skipped("already claimed".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Skipped("models cached locally".into()),
            status: StepResult::Skipped("server returned 503; using cached".into()),
            auth_expired: false,
        };
        let out = report.render();
        assert!(out.contains("Models step skipped — models cached locally"));
        assert!(out.contains("Status fetch skipped — server returned 503"));
    }

    /// Render exercise: status fetch failed with a multi-KB body chain.
    /// Output must be truncated to keep the report readable.
    #[test]
    fn render_status_error_truncates_long_message() {
        let huge = format!(
            "status: parse status response (body: {}): invalid type",
            "x".repeat(1000),
        );
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: "ok".into(),
                duplicate: false,
                plan_type: PlanType::Max,
            }),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec!["a/b".into()],
                provider_names: vec![px().to_string()],
                default_provider: px().to_string(),
                vision_preprocessor: VisionPreprocessorOutcome::UnchangedNone,
                all_models: vec![],
            }),
            status: StepResult::Err(huge),
            auth_expired: false,
        };
        let out = report.render();
        // Find the status line and check its length is bounded.
        let line = out
            .lines()
            .find(|l| l.contains("Status fetch failed"))
            .unwrap();
        // 150 chars + ellipsis + prefix + leading spaces ⇒ comfortably under 250.
        assert!(
            line.chars().count() < 250,
            "line still ~{} chars long",
            line.chars().count()
        );
        assert!(line.contains('…'), "truncation marker present");
    }

    #[test]
    fn format_duration_secs_human_readable() {
        assert_eq!(format_duration_secs(0), "0s");
        assert_eq!(format_duration_secs(45), "45s");
        assert_eq!(format_duration_secs(60), "1m");
        assert_eq!(format_duration_secs(90), "1m 30s");
        assert_eq!(format_duration_secs(3600), "1h");
        assert_eq!(format_duration_secs(3660), "1h 1m");
        assert_eq!(format_duration_secs(86400), "1d");
        assert_eq!(format_duration_secs(90060), "1d 1h");
        assert_eq!(format_duration_secs(-1), "—");
    }

    #[test]
    fn truncate_inline_passes_short_strings_through() {
        assert_eq!(truncate_inline("short", 10), "short");
        assert_eq!(truncate_inline("exactly_ten", 11), "exactly_ten");
    }

    #[test]
    fn truncate_inline_appends_ellipsis_when_long() {
        let r = truncate_inline("abcdefghijklmnop", 5);
        assert_eq!(r, "abcde…");
    }

    #[test]
    fn truncate_inline_handles_unicode_safely() {
        // 5 CJK chars = 5 chars (regardless of byte count). No char-boundary panic.
        let r = truncate_inline("一二三四五六七八", 5);
        assert_eq!(r, "一二三四五…");
    }

    // ── Vision-preprocessor auto-config tests ────────────────────────────

    fn vl_model_entry(model: &str) -> super::super::types::ModelEntry {
        super::super::types::ModelEntry {
            id: 1,
            display_model_name: model.to_string(),
            // Tests in this section drive `run_register` directly with
            // a curated `Vec<ModelEntry>` — they're testing the
            // post-availability-filter logic, so every entry counts as
            // "available". The split-by-`plan_available` happens
            // upstream in the real `step_models_and_register`.
            plan_available: true,
            capable_model: None,
            // The new wire-shape optional fields default to None/0 —
            // these tests only care about the model name and the
            // availability flag, so let them fall back to the
            // constants via `Default`.
            ..Default::default()
        }
    }

    /// Helper that mirrors `step_models_and_register`'s wipe-and-insert
    /// + auto-detect body, sans network call. Tests the precedence logic
    /// in isolation.
    fn run_register(
        config: &mut Config,
        models: Vec<super::super::types::ModelEntry>,
    ) -> ModelsInfo {
        let previous_default = config.default_provider.clone();
        let previous_model = config
            .providers
            .get(&previous_default)
            .map(|provider| provider.model.clone());
        let stale: Vec<String> = config
            .providers
            .keys()
            .filter(|k| is_codingplan_provider_name(k))
            .cloned()
            .collect();
        for k in stale {
            config.providers.remove(&k);
        }
        let names: Vec<String> = models
            .iter()
            .map(|m| m.display_model_name.clone())
            .collect();
        let provider_names = provider_names_for(&names);
        for (pname, m) in provider_names.iter().zip(models.iter()) {
            config
                .providers
                .insert(pname.clone(), build_codingplan_provider(m));
        }
        let default_provider = refreshed_default_provider(
            config,
            &previous_default,
            previous_model.as_deref(),
            &names,
            &provider_names,
        );
        config.default_provider = default_provider.clone();

        let vl_idx = models
            .iter()
            .position(|model| model_entry_supports_vision(model));
        let new_vl_key = vl_idx.map(|i| provider_names[i].clone());
        let vision_preprocessor = {
            let current = config.vision_preprocessor_provider.clone();
            let user_supplied_non_atomgit = current
                .as_deref()
                .map(|k| !k.is_empty() && !is_codingplan_provider_name(k))
                .unwrap_or(false);
            if user_supplied_non_atomgit {
                VisionPreprocessorOutcome::UserSupplied(current.unwrap())
            } else {
                match new_vl_key {
                    Some(k) => {
                        config.vision_preprocessor_provider = Some(k.clone());
                        VisionPreprocessorOutcome::AutoSet(k)
                    }
                    None => {
                        if current.is_some() {
                            config.vision_preprocessor_provider = None;
                            VisionPreprocessorOutcome::Cleared
                        } else {
                            VisionPreprocessorOutcome::UnchangedNone
                        }
                    }
                }
            }
        };

        ModelsInfo {
            display_names: names,
            provider_names,
            default_provider,
            vision_preprocessor,
            // Test helper doesn't exercise the locked-model rendering
            // path; mirror the input slice into all_models so the
            // shape stays consistent if any future assertion peeks.
            all_models: models,
        }
    }

    #[test]
    fn catalog_refresh_preserves_valid_non_codingplan_default() {
        let mut config = blank_config();
        config.providers.insert(
            "custom".into(),
            build_codingplan_provider(&vl_model_entry("custom-model")),
        );
        config.default_provider = "custom".into();

        let report = run_register(&mut config, vec![vl_model_entry("new-plan-model")]);

        assert_eq!(config.default_provider, "custom");
        assert_eq!(report.default_provider, "custom");
    }

    #[test]
    fn catalog_refresh_preserves_selected_codingplan_model_when_still_available() {
        let mut config = blank_config();
        config.providers.insert(
            pxn("old-key"),
            build_codingplan_provider(&vl_model_entry("selected-model")),
        );
        config.default_provider = pxn("old-key");

        let report = run_register(
            &mut config,
            vec![
                vl_model_entry("first-model"),
                vl_model_entry("selected-model"),
            ],
        );

        assert_eq!(
            config.default_provider,
            pxn("selected-model"),
            "refresh should keep the selected model even if provider keys are rebuilt"
        );
        assert_eq!(report.default_provider, pxn("selected-model"));
    }

    fn status_with_plan(plan_name: Option<&str>) -> StatusResponse {
        serde_json::from_value(match plan_name {
            Some(name) => serde_json::json!({ "codingplan_free": { "plan_name": name } }),
            None => serde_json::json!({ "codingplan_free": null }),
        })
        .unwrap()
    }

    /// A configuration already set up with `models`, on `selected`.
    fn set_up_on(models: &[&str], selected: &str) -> Config {
        let mut config = blank_config();
        let listed = models.iter().map(|m| entry(m)).collect();
        assert!(register_models(
            &mut config,
            listed,
            PlanType::Pro,
            DefaultModelPolicy::AdoptServerDefault,
        )
        .is_ok_or_skipped());
        config.default_provider = pxn(selected);
        config
    }

    /// Refresh `on_disk` against `served` the way the background refresh
    /// does, and return what it reported and the configuration it saved.
    fn refresh_against(on_disk: &Config, served: &[&str]) -> (CatalogChange, Config) {
        let mut prepared = on_disk.clone();
        let RefreshOutcome::Refreshed(report) = install_models(
            &mut prepared,
            status_with_plan(Some("CodingPlan Pro")),
            served.iter().map(|m| entry(m)).collect(),
            PlanType::Pro,
            "theo".into(),
        ) else {
            panic!("a served list must refresh");
        };
        assert!(report.should_persist_config());
        let change = catalog_change(on_disk, &report);
        let mut saved = on_disk.clone();
        merge_successful_config(
            &mut saved,
            &prepared,
            &report,
            DefaultModelPolicy::PreservePrevious,
        )
        .unwrap();
        (change, saved)
    }

    #[test]
    fn a_refresh_asks_about_the_plan_in_force_and_skips_without_one() {
        assert_eq!(
            plan_in_force(&status_with_plan(None)),
            Err(RefreshSkip::NoActivePlan)
        );
        assert_eq!(
            plan_in_force(&status_with_plan(Some("CodingPlan Free"))),
            Err(RefreshSkip::UnknownPlan)
        );
        assert_eq!(
            plan_in_force(&status_with_plan(Some("CodingPlan Lite"))),
            Ok(PlanType::Lite)
        );
    }

    #[test]
    fn a_duplicate_claim_queries_models_for_the_held_plan() {
        let claim = StepResult::Skipped("already held".into());
        for (name, expected) in [
            ("CodingPlan Lite", PlanType::Lite),
            ("CodingPlan Pro", PlanType::Pro),
            ("CodingPlan Max", PlanType::Max),
        ] {
            let attempts = [TierAttempt {
                tier: PlanType::Max,
                outcome: TierOutcome::AlreadyHeld {
                    message: String::new(),
                    plan_name: name.into(),
                },
            }];
            let (tier, status) = resolve_models_plan(&claim, &attempts, || {
                panic!("a known plan does not need a status request")
            })
            .unwrap();
            assert_eq!(tier, expected);
            assert!(status.is_none());
        }
    }

    #[test]
    fn a_duplicate_without_a_known_plan_checks_status_before_syncing_models() {
        let claim = StepResult::Skipped("already held".into());
        for plan_name in ["", "CodingPlan Free"] {
            let attempts = [TierAttempt {
                tier: PlanType::Max,
                outcome: TierOutcome::AlreadyHeld {
                    message: String::new(),
                    plan_name: plan_name.into(),
                },
            }];
            let (tier, status) = resolve_models_plan(&claim, &attempts, || {
                Ok(status_with_plan(Some("CodingPlan Lite")))
            })
            .unwrap();
            assert_eq!(tier, PlanType::Lite);
            assert!(status.is_some());

            let missing = resolve_models_plan(&claim, &attempts, || Ok(status_with_plan(None)));
            assert!(matches!(missing, Err(ModelsPlanError::NoActivePlan)));
            let unknown = resolve_models_plan(&claim, &attempts, || {
                Ok(status_with_plan(Some("CodingPlan Free")))
            });
            assert!(matches!(unknown, Err(ModelsPlanError::UnknownPlan)));

            let expired = resolve_models_plan(&claim, &attempts, || {
                Err(super::super::client::AuthExpired { status: 401 }.into())
            })
            .unwrap_err();
            assert!(expired.auth_expired());
            assert!(matches!(
                expired.details(),
                (
                    _,
                    atomcode_telemetry::CodingplanErrorKind::AuthExpired,
                    "status_auth_expired"
                )
            ));
        }
    }

    #[test]
    fn an_unconfirmed_duplicate_reports_a_localized_failure_without_an_active_plan_row() {
        use atomcode_config::i18n::{t_with, Locale};
        use atomcode_telemetry::CodingplanErrorKind;

        for (error, expected_reason, expected_zh) in [
            (
                ModelsPlanError::NoActivePlan,
                "no_active_plan",
                "当前没有生效",
            ),
            (
                ModelsPlanError::UnknownPlan,
                "unknown_plan_tier",
                "无法识别",
            ),
            (
                ModelsPlanError::Status(anyhow::anyhow!("bad payload")),
                "status_unavailable",
                "暂时无法查询",
            ),
        ] {
            let (message, kind, reason) = error.details();
            assert!(matches!(kind, CodingplanErrorKind::ExecutionFailed));
            assert_eq!(reason, expected_reason);
            let report = SetupReport {
                login: StepResult::Skipped("already logged in".into()),
                claim: StepResult::Skipped("already claimed".into()),
                claim_attempts: vec![TierAttempt {
                    tier: PlanType::Max,
                    outcome: TierOutcome::AlreadyHeld {
                        message: String::new(),
                        plan_name: String::new(),
                    },
                }],
                models: StepResult::Err(t_with(Locale::ZhCn, message).into_owned()),
                status: StepResult::Skipped(CASCADE_FROM_UPSTREAM_FAIL.into()),
                auth_expired: false,
            };
            let out = report.render();
            assert!(out.contains(expected_zh));
            assert!(!out.contains("✓ CodingPlan"));
            assert!(!report.should_persist_config());
        }
    }

    #[test]
    fn a_fresh_claim_queries_models_for_the_claimed_tier() {
        let claim = StepResult::Ok(ClaimInfo {
            message: "claimed".into(),
            duplicate: false,
            plan_type: PlanType::Pro,
        });
        let (tier, status) = resolve_models_plan(&claim, &[], || {
            panic!("a fresh claim does not need a status request before fetching models")
        })
        .unwrap();
        assert_eq!(tier, PlanType::Pro);
        assert!(status.is_none());
    }

    #[test]
    fn a_refresh_leaves_a_configuration_without_codingplan_alone() {
        // Answered before any request: no sign-in, no network, no write.
        let home = tempfile::tempdir().unwrap();
        let mut config = blank_config();
        assert!(matches!(
            refresh_models(&mut config, home.path()),
            RefreshOutcome::Skipped(RefreshSkip::NotSetUp)
        ));
    }

    #[test]
    fn a_startup_install_fills_an_empty_configuration() {
        let mut config = blank_config();
        let RefreshOutcome::Refreshed(report) = install_models(
            &mut config,
            status_with_plan(Some("CodingPlan Pro")),
            vec![entry("GLM-5.3"), entry("qwen-x")],
            PlanType::Pro,
            "theo".into(),
        ) else {
            panic!("a served list must install into an empty configuration");
        };
        assert!(report.should_persist_config());
        assert!(config.providers.contains_key(&pxn("GLM-5.3")));
    }

    #[test]
    fn a_refresh_keeps_the_chosen_model_and_reports_what_was_added() {
        let on_disk = set_up_on(&["glm-5", "kimi-k2"], "kimi-k2");
        let (change, saved) = refresh_against(&on_disk, &["glm-5", "qwen-4", "kimi-k2"]);
        assert_eq!(
            change,
            CatalogChange {
                added: vec!["qwen-4".into()],
                removed: vec![],
            }
        );
        assert_eq!(
            saved.effective_model_selection(),
            Some(pxn("kimi-k2")),
            "a background refresh never moves a person off a model still served"
        );
    }

    #[test]
    fn a_refresh_falls_back_to_the_server_default_only_when_the_model_is_gone() {
        let on_disk = set_up_on(&["glm-5", "kimi-k2"], "kimi-k2");
        let (change, saved) = refresh_against(&on_disk, &["qwen-4", "glm-5"]);
        assert_eq!(
            change,
            CatalogChange {
                added: vec!["qwen-4".into()],
                removed: vec!["kimi-k2".into()],
            }
        );
        assert_eq!(saved.effective_model_selection(), Some(pxn("qwen-4")));
    }

    #[test]
    fn an_unchanged_list_reports_no_change() {
        let on_disk = set_up_on(&["glm-5", "kimi-k2"], "glm-5");
        let (change, saved) = refresh_against(&on_disk, &["glm-5", "kimi-k2"]);
        assert!(change.is_empty());
        assert_eq!(saved.effective_model_selection(), Some(pxn("glm-5")));
    }

    #[test]
    fn a_refresh_with_nothing_available_leaves_the_configuration_alone() {
        let mut config = set_up_on(&["glm-5"], "glm-5");
        let before = format!("{config:?}");
        let mut locked = entry("glm-5");
        locked.plan_available = false;
        assert!(matches!(
            install_models(
                &mut config,
                status_with_plan(Some("CodingPlan Pro")),
                vec![locked],
                PlanType::Pro,
                String::new(),
            ),
            RefreshOutcome::Failed { .. }
        ));
        assert_eq!(format!("{config:?}"), before);
    }

    #[test]
    fn a_missing_prepared_provider_leaves_the_latest_config_intact() {
        let mut prepared = blank_config();
        let models = run_register(&mut prepared, vec![entry("first"), entry("missing")]);
        let missing = models.provider_names[1].clone();
        assert!(prepared.providers.remove(&missing).is_some());
        let report = SetupReport {
            login: StepResult::Skipped("test".into()),
            claim: StepResult::Skipped("test".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(models),
            status: StepResult::Skipped("test".into()),
            auth_expired: false,
        };
        let mut latest = set_up_on(&["previous", "selected"], "selected");
        let before = format!("{latest:?}");

        let error = merge_successful_config(
            &mut latest,
            &prepared,
            &report,
            DefaultModelPolicy::PreservePrevious,
        )
        .unwrap_err();
        assert!(error.to_string().contains(&missing));
        assert_eq!(format!("{latest:?}"), before);
    }

    #[test]
    fn successful_refresh_merges_into_latest_snapshot_without_losing_concurrent_default() {
        let mut prepared = blank_config();
        let models = run_register(&mut prepared, vec![vl_model_entry("plan-model")]);
        let report = SetupReport {
            login: StepResult::Skipped("test".into()),
            claim: StepResult::Skipped("test".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(models),
            status: StepResult::Skipped("test".into()),
            auth_expired: false,
        };
        let mut latest = blank_config();
        latest.providers.insert(
            "custom".into(),
            build_codingplan_provider(&vl_model_entry("custom-model")),
        );
        latest.default_provider = "custom".into();

        merge_successful_config(
            &mut latest,
            &prepared,
            &report,
            DefaultModelPolicy::PreservePrevious,
        )
        .unwrap();

        assert_eq!(latest.default_provider, "custom");
        assert!(latest.providers.contains_key("custom"));
        // The CodingPlan entry is now persisted in the new account+model
        // schema, not as a flat `[providers.*]` entry (single model → bare
        // prefix as the id).
        assert!(latest.provider_accounts.contains_key(px()));
        assert!(latest.models.contains_key(px()));
        assert!(!latest.providers.contains_key(px()));
        // The user's concurrent non-CodingPlan default is untouched.
        assert_eq!(latest.default_model, None);
    }

    #[test]
    fn interactive_login_adopts_server_default_over_a_codingplan_pin() {
        // prepared carries the fresh catalog; "first-model" is the server's primary
        // (list-first) model.
        let mut prepared = blank_config();
        let models = run_register(
            &mut prepared,
            vec![
                vl_model_entry("first-model"),
                vl_model_entry("second-model"),
            ],
        );
        let report = SetupReport {
            login: StepResult::Skipped("test".into()),
            claim: StepResult::Skipped("test".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(models),
            status: StepResult::Skipped("test".into()),
            auth_expired: false,
        };
        // latest: the user previously pinned the SECOND (non-first) CodingPlan model,
        // which still exists in the new list.
        let mut latest = blank_config();
        run_register(
            &mut latest,
            vec![
                vl_model_entry("first-model"),
                vl_model_entry("second-model"),
            ],
        );
        latest.default_provider = pxn("second-model");
        latest.default_model = Some(pxn("second-model"));

        merge_successful_config(
            &mut latest,
            &prepared,
            &report,
            DefaultModelPolicy::AdoptServerDefault,
        )
        .unwrap();

        // AdoptServerDefault resets to the server's first model, overriding the pin —
        // in BOTH the legacy `default_provider` and the canonical `default_model`, so
        // `persist_codingplan_as_new_schema` can't sync the provider back to the old pin.
        assert_eq!(latest.default_provider, pxn("first-model"));
        assert_eq!(
            latest.default_model.as_deref(),
            Some(pxn("first-model").as_str())
        );
    }

    #[test]
    fn interactive_login_still_preserves_a_custom_non_codingplan_provider() {
        // Even under AdoptServerDefault, a user's own (non-CodingPlan) provider is never
        // clobbered — `/login` refreshes CodingPlan models but respects a custom pick.
        let mut prepared = blank_config();
        let models = run_register(&mut prepared, vec![vl_model_entry("plan-model")]);
        let report = SetupReport {
            login: StepResult::Skipped("test".into()),
            claim: StepResult::Skipped("test".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(models),
            status: StepResult::Skipped("test".into()),
            auth_expired: false,
        };
        let mut latest = blank_config();
        latest.providers.insert(
            "custom".into(),
            build_codingplan_provider(&vl_model_entry("custom-model")),
        );
        latest.default_provider = "custom".into();

        merge_successful_config(
            &mut latest,
            &prepared,
            &report,
            DefaultModelPolicy::AdoptServerDefault,
        )
        .unwrap();

        assert_eq!(latest.default_provider, "custom");
        assert_eq!(latest.default_model, None);
    }

    /// A user who ran the public build before switching to one with a different
    /// prefix arrives with `AtomGit-*` keys in `config.toml`. Login must adopt
    /// them rather than leaving a dead entry selected.
    ///
    /// Driven through `refreshed_default_provider` with a hand-built key list,
    /// because the prefix resolves once per process: in-test it is the default,
    /// so a full `run_register` would write `AtomGit-*` again and the two
    /// prefixes could never differ. The list here is what a build carrying a
    /// different prefix would generate.
    ///
    /// This is what recognising the historical prefix buys. `is_codingplan_
    /// provider_name` gates both the `retain` that wipes stale entries and the
    /// branch below that re-points by model name; without it the old key
    /// survives the wipe *and* stays the default, pointing at the previous
    /// gateway.
    #[test]
    fn a_default_written_under_the_historical_prefix_repoints_by_model_name() {
        let mut config = blank_config();
        config
            .providers
            .insert(pxn("GLM-5.2"), build_codingplan_provider(&entry("GLM-5.2")));

        let model_names = vec!["GLM-5.2".to_string(), "Qwen".to_string()];
        let provider_names = vec!["Longyuan-GLM-5.2".to_string(), "Longyuan-Qwen".to_string()];

        let resolved = refreshed_default_provider(
            &config,
            "AtomGit-GLM-5.2",
            Some("GLM-5.2"),
            &model_names,
            &provider_names,
        );
        assert_eq!(resolved, "Longyuan-GLM-5.2");
    }

    /// The model the user was on is gone from the new catalogue — fall to the
    /// first entry rather than keeping a key that no longer resolves.
    #[test]
    fn a_historical_default_whose_model_vanished_falls_to_the_first_entry() {
        let config = blank_config();
        let resolved = refreshed_default_provider(
            &config,
            "AtomGit-Retired",
            Some("Retired"),
            &["GLM-5.2".to_string()],
            &["Longyuan-GLM-5.2".to_string()],
        );
        assert_eq!(resolved, "Longyuan-GLM-5.2");
    }

    /// A user's own non-CodingPlan default is never touched by any of this.
    #[test]
    fn a_custom_default_survives_the_refresh() {
        let mut config = blank_config();
        config.providers.insert(
            "my-ollama".into(),
            build_codingplan_provider(&entry("llama")),
        );
        let resolved = refreshed_default_provider(
            &config,
            "my-ollama",
            Some("llama"),
            &["GLM-5.2".to_string()],
            &["Longyuan-GLM-5.2".to_string()],
        );
        assert_eq!(resolved, "my-ollama");
    }

    #[test]
    fn model_without_a_key_persists_none_so_the_oauth_token_is_used() {
        // The hosted service sends no `api_key`, and the login token must keep
        // out of `config.toml`.
        assert_eq!(build_codingplan_provider(&entry("GLM-5.2")).api_key, None);
    }

    #[test]
    fn model_with_a_key_carries_it_onto_the_provider() {
        // A gateway that authenticates with a key rather than the OAuth bearer.
        let keyed = super::super::types::ModelEntry {
            api_key: Some("sk-gateway".into()),
            ..entry("GLM-5.2")
        };
        assert_eq!(
            build_codingplan_provider(&keyed).api_key.as_deref(),
            Some("sk-gateway")
        );
    }

    #[test]
    fn an_env_reference_is_stored_verbatim_for_later_expansion() {
        // `resolved_api_key` expands `$VAR` at request time, so a payload can
        // point at a variable instead of writing the secret to disk.
        let keyed = super::super::types::ModelEntry {
            api_key: Some("$LLM_GATEWAY_KEY".into()),
            ..entry("GLM-5.2")
        };
        assert_eq!(
            build_codingplan_provider(&keyed).api_key.as_deref(),
            Some("$LLM_GATEWAY_KEY")
        );
    }

    #[test]
    fn a_blank_key_is_treated_as_absent() {
        // An empty column would otherwise persist `Some("")`, which reads as
        // "configured" downstream and suppresses the OAuth path.
        for blank in ["", "   "] {
            let keyed = super::super::types::ModelEntry {
                api_key: Some(blank.into()),
                ..entry("GLM-5.2")
            };
            assert_eq!(build_codingplan_provider(&keyed).api_key, None, "{blank:?}");
        }
    }

    #[test]
    fn a_payload_without_the_key_column_still_deserializes() {
        // Older / hosted `models-v3` responses have no such field.
        let e: super::super::types::ModelEntry =
            serde_json::from_value(serde_json::json!({"display_model_name": "GLM-5.2"})).unwrap();
        assert_eq!(e.api_key, None);
    }

    #[test]
    fn persist_folds_flat_codingplan_into_grouped_new_schema() {
        let mut cfg = blank_config();
        cfg.providers
            .insert(pxn("GLM-5.2"), build_codingplan_provider(&entry("GLM-5.2")));
        cfg.providers
            .insert(pxn("Qwen"), build_codingplan_provider(&entry("Qwen")));
        // A claude-wire model must land in its own account (an account carries
        // exactly one wire format).
        let claude_entry = super::super::types::ModelEntry {
            provider_type: Some("claude".into()),
            ..entry("anthropic/claude-3.5")
        };
        cfg.providers.insert(
            pxn("anthropic-claude-3.5"),
            build_codingplan_provider(&claude_entry),
        );
        cfg.default_provider = pxn("GLM-5.2");

        persist_codingplan_as_new_schema(&mut cfg);

        // Two openai models collapse into one account; claude gets its own.
        assert!(cfg.provider_accounts.contains_key(px()));
        assert!(cfg.provider_accounts.contains_key(&pxn("anthropic")));
        assert_eq!(cfg.provider_accounts[px()].provider, "openai");
        assert_eq!(
            cfg.provider_accounts[&pxn("anthropic")].provider,
            "anthropic"
        );
        // Model ids stay = legacy provider keys; only the parent account folds.
        assert_eq!(cfg.models[&pxn("GLM-5.2")].account, px());
        assert_eq!(cfg.models[&pxn("Qwen")].account, px());
        assert_eq!(
            cfg.models[&pxn("anthropic-claude-3.5")].account,
            pxn("anthropic")
        );
        // Flat providers are gone.
        assert!(!cfg.providers.keys().any(|k| is_codingplan_provider_name(k)));
        // The active selection is promoted to the canonical default_model.
        assert_eq!(cfg.default_model.as_deref(), Some(pxn("GLM-5.2").as_str()));
        // And it still resolves through the single boundary.
        assert_eq!(cfg.resolve_model(None).unwrap().model, "GLM-5.2");
    }

    #[test]
    fn persist_relogin_refreshes_stale_new_schema_entries() {
        // Simulate a re-login: config already holds last run's new-schema
        // entry (stale window), and merge has just re-inserted the fresh flat
        // provider with an updated window + a dropped sibling model.
        let mut cfg = blank_config();
        cfg.provider_accounts.insert(
            "AtomGit".into(),
            serde_json::from_value(serde_json::json!({
                "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1"
            }))
            .unwrap(),
        );
        cfg.models.insert(
            pxn("GLM-5.2"),
            serde_json::from_value(serde_json::json!({
                "account": "AtomGit", "model": "GLM-5.2", "context_window": 64000
            }))
            .unwrap(),
        );
        cfg.models.insert(
            pxn("Dropped"),
            serde_json::from_value(serde_json::json!({
                "account": "AtomGit", "model": "Dropped", "context_window": 8000
            }))
            .unwrap(),
        );
        // Fresh flat provider from this login: GLM window bumped to 200k, and
        // no "Dropped" model this time.
        let mut fresh = build_codingplan_provider(&entry("GLM-5.2"));
        fresh.context_window = 200_000;
        cfg.providers.insert(pxn("GLM-5.2"), fresh);

        persist_codingplan_as_new_schema(&mut cfg);

        // Fresh data wins; the dropped model is gone.
        assert_eq!(cfg.models[&pxn("GLM-5.2")].context_window, 200_000);
        assert!(!cfg.models.contains_key(&pxn("Dropped")));
        assert!(!cfg.providers.contains_key(&pxn("GLM-5.2")));
    }

    // A prior login wrote `supports_vision: true` (server-sent then). A later refresh
    // whose flat provider OMITS the field (`None` = server has no opinion this time,
    // e.g. the background auto-sync response) must NOT null the known capability —
    // otherwise it falls back to the name heuristic and a VL model like "qwen3.8-27b"
    // is wrongly demoted to text-only, silently sending images through the VL detour.
    #[test]
    fn persist_preserves_known_supports_vision_when_fresh_data_omits_it() {
        let mut cfg = blank_config();
        cfg.provider_accounts.insert(
            "AtomGit".into(),
            serde_json::from_value(serde_json::json!({
                "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1"
            }))
            .unwrap(),
        );
        cfg.models.insert(
            pxn("qwen3.8-27b"),
            serde_json::from_value(serde_json::json!({
                "account": "AtomGit", "model": "qwen3.8-27b",
                "context_window": 64000, "supports_vision": true
            }))
            .unwrap(),
        );
        // This refresh's flat provider carries NO supports_vision (server silent).
        let fresh = build_codingplan_provider(&entry("qwen3.8-27b"));
        assert_eq!(fresh.supports_vision, None, "entry() omits supports_vision");
        cfg.providers.insert(pxn("qwen3.8-27b"), fresh);

        persist_codingplan_as_new_schema(&mut cfg);

        assert_eq!(
            cfg.models[&pxn("qwen3.8-27b")].supports_vision,
            Some(true),
            "server silence must not erase the last-known capability"
        );
    }

    // Guard: when the fresh server data has an EXPLICIT opinion, the server stays
    // authoritative — an explicit `false` overrides a prior `true`.
    #[test]
    fn persist_lets_server_explicitly_override_supports_vision() {
        let mut cfg = blank_config();
        cfg.provider_accounts.insert(
            "AtomGit".into(),
            serde_json::from_value(serde_json::json!({
                "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1"
            }))
            .unwrap(),
        );
        cfg.models.insert(
            pxn("m"),
            serde_json::from_value(serde_json::json!({
                "account": "AtomGit", "model": "m", "context_window": 64000, "supports_vision": true
            }))
            .unwrap(),
        );
        let mut fresh = build_codingplan_provider(&entry("m"));
        fresh.supports_vision = Some(false); // server explicitly says NO this time
        cfg.providers.insert(pxn("m"), fresh);

        persist_codingplan_as_new_schema(&mut cfg);

        assert_eq!(
            cfg.models[&pxn("m")].supports_vision,
            Some(false),
            "an explicit server value wins over the prior local value"
        );
    }

    // The prior->fresh id can CHANGE when the model count transitions: with 2+ models
    // the id is `<prefix>-<model>`, but the last remaining model folds to the BARE
    // prefix (`provider_names_for`). Keying the capability snapshot by id would then
    // miss on that transition. Keying by (account, wire model) — stable across the
    // count change AND unique per provider (a same-named model under a different wire
    // protocol has a different account) — restores it correctly.
    #[test]
    fn persist_preserves_supports_vision_across_model_count_transition() {
        let mut cfg = blank_config();
        cfg.provider_accounts.insert(
            "AtomGit".into(),
            serde_json::from_value(serde_json::json!({
                "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1"
            }))
            .unwrap(),
        );
        // Prior era had 2+ models, so this model's id was the `<prefix>-<model>` form.
        cfg.models.insert(
            pxn("qwen3.8-27b"),
            serde_json::from_value(serde_json::json!({
                "account": "AtomGit", "model": "qwen3.8-27b",
                "context_window": 64000, "supports_vision": true
            }))
            .unwrap(),
        );
        // This refresh has only ONE model left → it folds to the BARE prefix id, and
        // the fresh flat provider omits supports_vision (server silent).
        let fresh = build_codingplan_provider(&entry("qwen3.8-27b"));
        assert_eq!(fresh.supports_vision, None);
        cfg.providers.insert(px().to_string(), fresh);

        persist_codingplan_as_new_schema(&mut cfg);

        // The single remaining model now lives under the bare-prefix id.
        assert_eq!(
            cfg.models[px()].supports_vision,
            Some(true),
            "capability must survive the id change caused by the model-count transition"
        );
    }

    // A user who deliberately picked a CodingPlan model as their VL preprocessor must
    // keep it across a sync. The old code treated any CodingPlan-named selection as
    // "not custom" and overwrote it from the server every refresh (the reported bug:
    // `AtomGit-qwen3.8-27b` kept reverting).
    #[test]
    fn merge_keeps_user_codingplan_vision_preprocessor_that_still_exists() {
        let mut prepared = blank_config();
        let models = run_register(
            &mut prepared,
            vec![vl_model_entry("qwen-vl"), vl_model_entry("other-vl")],
        );
        // The server's own auto-suggestion is a DIFFERENT model.
        prepared.vision_preprocessor_provider = Some(pxn("other-vl"));
        let report = SetupReport {
            login: StepResult::Skipped("test".into()),
            claim: StepResult::Skipped("test".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(models),
            status: StepResult::Skipped("test".into()),
            auth_expired: false,
        };

        let mut latest = blank_config();
        run_register(
            &mut latest,
            vec![vl_model_entry("qwen-vl"), vl_model_entry("other-vl")],
        );
        // The user deliberately chose the CodingPlan VL model.
        latest.vision_preprocessor_provider = Some(pxn("qwen-vl"));

        merge_successful_config(
            &mut latest,
            &prepared,
            &report,
            DefaultModelPolicy::PreservePrevious,
        )
        .unwrap();

        assert_eq!(
            latest.vision_preprocessor_provider.as_deref(),
            Some(pxn("qwen-vl").as_str()),
            "the user's still-valid CodingPlan VL preprocessor must survive the sync"
        );
    }

    // Guard: a VL preprocessor pointing at a model that no longer exists in the fresh
    // catalog is dangling — it should be replaced by the server's suggestion, not kept.
    #[test]
    fn merge_replaces_dangling_vision_preprocessor() {
        let mut prepared = blank_config();
        let models = run_register(&mut prepared, vec![vl_model_entry("fresh-vl")]);
        prepared.vision_preprocessor_provider = Some(px().into()); // single model → bare prefix
        let report = SetupReport {
            login: StepResult::Skipped("test".into()),
            claim: StepResult::Skipped("test".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(models),
            status: StepResult::Skipped("test".into()),
            auth_expired: false,
        };

        let mut latest = blank_config();
        // Points at a CodingPlan model absent from the fresh catalog.
        latest.vision_preprocessor_provider = Some(pxn("gone-vl"));

        merge_successful_config(
            &mut latest,
            &prepared,
            &report,
            DefaultModelPolicy::PreservePrevious,
        )
        .unwrap();

        assert_eq!(
            latest.vision_preprocessor_provider.as_deref(),
            Some(px()),
            "a dangling VL preprocessor is replaced by the server's suggestion"
        );
    }

    #[test]
    fn vision_preprocessor_auto_set_when_none_and_list_has_vl() {
        let mut config = blank_config();
        let models = vec![
            vl_model_entry("moonshotai/Kimi-K2-Instruct"),
            vl_model_entry("Qwen/Qwen3-VL-32B-Instruct"),
            vl_model_entry("deepseek/deepseek-v4-flash"),
        ];
        let info = run_register(&mut config, models);
        let expected = pxn("Qwen-Qwen3-VL-32B-Instruct");
        assert_eq!(
            info.vision_preprocessor,
            VisionPreprocessorOutcome::AutoSet(expected.clone())
        );
        assert_eq!(config.vision_preprocessor_provider, Some(expected));
    }

    #[test]
    fn vision_preprocessor_uses_explicit_server_capability() {
        let mut config = blank_config();
        let models = vec![super::super::types::ModelEntry {
            supports_vision: Some(true),
            ..vl_model_entry("model-without-vision-name")
        }];
        let info = run_register(&mut config, models);
        // A single model registers under the bare prefix, so the expectation is
        // `px()` rather than a literal — see `single_model_uses_bare_prefix`.
        assert_eq!(
            info.vision_preprocessor,
            VisionPreprocessorOutcome::AutoSet(px().into())
        );
        assert_eq!(config.vision_preprocessor_provider.as_deref(), Some(px()));
    }

    #[test]
    fn vision_preprocessor_respects_explicit_server_opt_out() {
        let mut config = blank_config();
        let models = vec![super::super::types::ModelEntry {
            supports_vision: Some(false),
            ..vl_model_entry("Qwen/Qwen3-VL-32B-Instruct")
        }];
        let info = run_register(&mut config, models);
        assert_eq!(
            info.vision_preprocessor,
            VisionPreprocessorOutcome::UnchangedNone
        );
        assert_eq!(config.vision_preprocessor_provider, None);
    }

    #[test]
    fn vision_preprocessor_unchanged_none_when_list_has_no_vl() {
        let mut config = blank_config();
        let models = vec![vl_model_entry("moonshotai/Kimi-K2-Instruct")];
        let info = run_register(&mut config, models);
        assert_eq!(
            info.vision_preprocessor,
            VisionPreprocessorOutcome::UnchangedNone
        );
        assert_eq!(config.vision_preprocessor_provider, None);
    }

    #[test]
    fn vision_preprocessor_overwrites_stale_atomgit_value() {
        let mut config = blank_config();
        config.vision_preprocessor_provider = Some(pxn("Qwen-Qwen2-VL-72B"));
        let models = vec![
            vl_model_entry("Kimi-K2-Instruct"),
            vl_model_entry("Qwen/Qwen3-VL-32B-Instruct"),
        ];
        let info = run_register(&mut config, models);
        let expected = pxn("Qwen-Qwen3-VL-32B-Instruct");
        assert_eq!(
            info.vision_preprocessor,
            VisionPreprocessorOutcome::AutoSet(expected.clone())
        );
        assert_eq!(config.vision_preprocessor_provider, Some(expected));
    }

    #[test]
    fn vision_preprocessor_cleared_when_stale_atomgit_and_list_has_no_vl() {
        let mut config = blank_config();
        config.vision_preprocessor_provider = Some(pxn("Qwen-Qwen2-VL-72B"));
        let models = vec![vl_model_entry("moonshotai/Kimi-K2-Instruct")];
        let info = run_register(&mut config, models);
        assert_eq!(info.vision_preprocessor, VisionPreprocessorOutcome::Cleared);
        assert_eq!(config.vision_preprocessor_provider, None);
    }

    #[test]
    fn vision_preprocessor_preserves_user_set_non_atomgit() {
        let mut config = blank_config();
        config.vision_preprocessor_provider = Some("Qwen3-VL-32B-Instruct".into());
        let models = vec![
            vl_model_entry("Kimi-K2-Instruct"),
            vl_model_entry("Qwen/Qwen3-VL-32B-Instruct"),
        ];
        let info = run_register(&mut config, models);
        assert_eq!(
            info.vision_preprocessor,
            VisionPreprocessorOutcome::UserSupplied("Qwen3-VL-32B-Instruct".into())
        );
        assert_eq!(
            config.vision_preprocessor_provider.as_deref(),
            Some("Qwen3-VL-32B-Instruct")
        );
    }

    #[test]
    fn vision_preprocessor_recognises_pure_ocr_model_name() {
        let mut config = blank_config();
        let models = vec![
            vl_model_entry("Kimi-K2-Instruct"),
            vl_model_entry("PaddleOCR-2.0"),
        ];
        let info = run_register(&mut config, models);
        let expected = pxn("PaddleOCR-2.0");
        assert_eq!(
            info.vision_preprocessor,
            VisionPreprocessorOutcome::AutoSet(expected.clone())
        );
        assert_eq!(config.vision_preprocessor_provider, Some(expected));
    }

    #[test]
    fn render_includes_vision_preprocessor_auto_set_line() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: String::new(),
                duplicate: false,
                plan_type: PlanType::Max,
            }),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec![
                    "Kimi-K2-Instruct".into(),
                    "Qwen/Qwen3-VL-32B-Instruct".into(),
                ],
                provider_names: vec![pxn("Kimi-K2-Instruct"), pxn("Qwen-Qwen3-VL-32B-Instruct")],
                default_provider: pxn("Kimi-K2-Instruct"),
                vision_preprocessor: VisionPreprocessorOutcome::AutoSet(pxn(
                    "Qwen-Qwen3-VL-32B-Instruct",
                )),
                all_models: vec![],
            }),
            status: StepResult::Skipped("status check skipped for this test".into()),
            auth_expired: false,
        };
        let out = report.render();
        // Friendly account · model label, not the internal selection key.
        assert!(
            out.contains(&format!(
                "Vision preprocessor → {} · Qwen/Qwen3-VL-32B-Instruct",
                px()
            )),
            "render must include the auto-detected line: {out}",
        );
        assert!(out.contains("(auto-detected)"));
    }

    #[test]
    fn render_includes_vision_preprocessor_cleared_line_when_stale_dropped() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: String::new(),
                duplicate: false,
                plan_type: PlanType::Max,
            }),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec!["Kimi-K2-Instruct".into()],
                provider_names: vec![pxn("Kimi-K2-Instruct")],
                default_provider: pxn("Kimi-K2-Instruct"),
                vision_preprocessor: VisionPreprocessorOutcome::Cleared,
                all_models: vec![],
            }),
            status: StepResult::Skipped("test skip".into()),
            auth_expired: false,
        };
        let out = report.render();
        assert!(out.contains("Vision preprocessor cleared"));
    }

    #[test]
    fn render_includes_vision_preprocessor_user_supplied_line() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: String::new(),
                duplicate: false,
                plan_type: PlanType::Max,
            }),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec![
                    "Kimi-K2-Instruct".into(),
                    "Qwen/Qwen3-VL-32B-Instruct".into(),
                ],
                provider_names: vec![pxn("Kimi-K2-Instruct"), pxn("Qwen-Qwen3-VL-32B-Instruct")],
                default_provider: pxn("Kimi-K2-Instruct"),
                vision_preprocessor: VisionPreprocessorOutcome::UserSupplied(
                    "Qwen3-VL-32B-Instruct".into(),
                ),
                all_models: vec![],
            }),
            status: StepResult::Skipped("test skip".into()),
            auth_expired: false,
        };
        let out = report.render();
        assert!(out.contains("Vision preprocessor → Qwen3-VL-32B-Instruct"));
        assert!(out.contains("(user setting kept)"));
    }

    #[test]
    fn render_omits_vision_preprocessor_line_when_unchanged_none() {
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: String::new(),
                duplicate: false,
                plan_type: PlanType::Max,
            }),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec!["Kimi-K2-Instruct".into()],
                provider_names: vec![pxn("Kimi-K2-Instruct")],
                default_provider: pxn("Kimi-K2-Instruct"),
                vision_preprocessor: VisionPreprocessorOutcome::UnchangedNone,
                all_models: vec![],
            }),
            status: StepResult::Skipped("test skip".into()),
            auth_expired: false,
        };
        let out = report.render();
        assert!(!out.contains("Vision preprocessor"));
    }

    // ── rate_limit_windows rendering tests ─────────────────────────────

    fn blank_status_response() -> crate::types::StatusResponse {
        crate::types::StatusResponse {
            codingplan_free: None,
            current_usage: None,
            audit_status: 0,
            expires_at: None,
            window_quota_exhausted: false,
            window_quota_hint: None,
            rate_limit_windows: vec![],
        }
    }

    fn status_only_report(s: crate::types::StatusResponse) -> SetupReport {
        SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Skipped("already claimed".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Skipped("models not exercised".into()),
            status: StepResult::Ok(s),
            auth_expired: false,
        }
    }

    #[test]
    fn render_uses_rate_limit_windows_when_present() {
        // rate_limit_windows populated → prefers new field over current_usage.
        let s = crate::types::StatusResponse {
            rate_limit_windows: vec![RateLimitWindow {
                rule_index: 0,
                show_enable: 1,
                window_size_seconds: 18000,
                window_hours: 5,
                call_limit: 1000,
                calls_used: 20,
                usage_percent: 2.0,
                quota_exhausted: false,
                reset_at: "2026-05-26T18:09:30".into(),
                reset_at_display: "18:09".into(),
                seconds_until_reset: 16080,
                reset_label: String::new(),
                usage_status_desc: "当前时间窗口用量约 2%".into(),
            }],
            ..blank_status_response()
        };
        let out = status_only_report(s).render();
        assert!(
            out.contains("About 2% of the current window used"),
            "usage_status_desc missing: {}",
            out
        );
        assert!(out.contains("18:09"), "reset_at_display missing: {}", out);
    }

    #[test]
    fn render_falls_back_to_current_usage_when_windows_empty() {
        // rate_limit_windows empty → backward-compat path using current_usage.
        let s = crate::types::StatusResponse {
            current_usage: Some(crate::types::UsageInfo {
                placeholder: false,
                window_token_limit: 0,
                window_tokens_used: 0,
                usage_percent: 5.0,
                window_hours: 5,
                reset_at: "2026-05-26T18:09:30".into(),
                reset_at_display: "18:09".into(),
                seconds_until_reset: 16080,
                reset_label: String::new(),
                usage_status_desc: "当前时间窗口用量约 5%".into(),
            }),
            rate_limit_windows: vec![], // empty → backward-compat path
            ..blank_status_response()
        };
        let out = status_only_report(s).render();
        assert!(
            out.contains("About 5% of the current window used"),
            "fallback usage missing: {}",
            out
        );
        assert!(out.contains("18:09"), "reset_at_display missing: {}", out);
    }

    #[test]
    fn render_rate_limit_window_hidden_when_show_enable_zero() {
        // show_enable=0 windows must be skipped; only show_enable=1 rendered.
        let s = crate::types::StatusResponse {
            rate_limit_windows: vec![
                RateLimitWindow {
                    rule_index: 0,
                    show_enable: 1,
                    window_size_seconds: 18000,
                    window_hours: 5,
                    call_limit: 1000,
                    calls_used: 50,
                    usage_percent: 5.0,
                    quota_exhausted: false,
                    reset_at: "2026-05-26T18:09:30".into(),
                    reset_at_display: "18:09".into(),
                    seconds_until_reset: 16080,
                    reset_label: String::new(),
                    usage_status_desc: "visible window".into(),
                },
                RateLimitWindow {
                    rule_index: 1,
                    show_enable: 0, // must NOT render
                    window_size_seconds: 2592000,
                    window_hours: 720,
                    call_limit: 16000,
                    calls_used: 5000,
                    usage_percent: 31.0,
                    quota_exhausted: false,
                    reset_at: "2026-06-20T23:09:30".into(),
                    reset_at_display: "23:09".into(),
                    seconds_until_reset: 2194080,
                    reset_label: String::new(),
                    usage_status_desc: "hidden window".into(),
                },
            ],
            ..blank_status_response()
        };
        let out = status_only_report(s).render();
        assert!(
            out.contains("visible window"),
            "show_enable=1 window missing: {}",
            out
        );
        assert!(
            !out.contains("hidden window"),
            "show_enable=0 window must not render: {}",
            out
        );
        assert!(
            !out.contains("23:09"),
            "hidden window reset_at must not appear: {}",
            out
        );
    }

    /// Locked models (plan_available=false on a higher tier) must
    /// surface in the rendered report with a distinctive `×` prefix
    /// + the explicit "(requires Pro plan or higher)" suffix, the whole row
    /// wrapped in SGR 31 (terminal-theme red), and appended to the
    /// same `Added N provider(s)` bullet list as the available models
    /// so users see the full slate at a glance. Pins the v2 spec's
    /// "若不可用的模型也展示出来" requirement.
    ///
    /// Three layered signals — colour, prefix glyph, suffix text —
    /// because each can fail independently:
    ///   * SGR 31 only fires when the renderer's sanitizer keeps SGR
    ///     (plain) — retained's strict strip pathway drops the colour
    ///     but the glyph + text still carry the meaning.
    ///   * The `×` glyph (U+00D7 MULTIPLICATION SIGN) is Latin-1 and
    ///     present in every terminal font (unlike U+2717 ✗ which is
    ///     missing from macOS Terminal.app's default font).
    ///   * The "(requires Pro plan or higher)" suffix is plain ASCII / CJK
    ///     and survives even font-fallback-tofu rendering.
    ///
    /// Earlier attempts at strikethrough (SGR 9 then U+0336
    /// combining mark) were both dropped — SGR 9 was eaten by the
    /// universal CSI sanitizer, and U+0336 was silently skipped by
    /// some fonts in the wild — so this test also pins that those
    /// markers do NOT regress back into the template.
    #[test]
    fn render_shows_locked_models_with_prefix_marker() {
        let avail = super::super::types::ModelEntry {
            id: 1,
            display_model_name: "lite/foo".into(),
            plan_available: true,
            capable_model: None,
            ..Default::default()
        };
        let locked = super::super::types::ModelEntry {
            id: 2,
            display_model_name: "max/super-secret".into(),
            plan_available: false,
            capable_model: None,
            ..Default::default()
        };
        let report = SetupReport {
            login: StepResult::Skipped("already logged in".into()),
            claim: StepResult::Ok(ClaimInfo {
                message: "claimed".into(),
                duplicate: false,
                plan_type: PlanType::Lite,
            }),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(ModelsInfo {
                display_names: vec!["lite/foo".into()],
                provider_names: vec![px().to_string()],
                default_provider: px().to_string(),
                vision_preprocessor: VisionPreprocessorOutcome::UnchangedNone,
                all_models: vec![avail, locked],
            }),
            status: StepResult::Skipped("test skip".into()),
            auth_expired: false,
        };
        let out = report.render();
        // Plan tier appears next to claim line.
        assert!(
            out.contains("(CodingPlan Lite)"),
            "claim row must show tier:\n{out}"
        );
        // Available model: standard provider line.
        assert!(out.contains(px()) && out.contains("lite/foo"));
        // Locked model: `×` prefix immediately before the name, plus
        // the explicit `(requires Pro plan or higher)` suffix, all wrapped
        // in SGR 31 (red fg) → SGR 39 (default fg) so the terminal
        // renders the whole row in the theme's red.
        assert!(
            out.contains("\x1b[31m× max/super-secret"),
            "locked model must open with SGR 31 + × prefix:\n{out}"
        );
        assert!(out.contains("(requires Pro plan or higher)\x1b[39m"));
        // Strikethrough is intentionally NOT used (SGR 9 was eaten by
        // the renderer's CSI sanitizer; U+0336 was font-dependent and
        // silently dropped on some setups). Lock those decisions in.
        assert!(
            !out.contains("\x1b[9m"),
            "locked-model line must not emit SGR 9 strikethrough:\n{out}"
        );
        assert!(
            !out.contains('\u{0336}'),
            "locked-model line must not emit U+0336 combining strikethrough:\n{out}"
        );
        // Locked model appears INSIDE the providers bullet list — its
        // line must come after the "Added N provider(s):" header and
        // before the next top-level section (Vision preprocessor /
        // CodingPlan status). The strikethrough + suffix already mark
        // it as unavailable; no separate "locked model" header.
        assert!(
            !out.contains("locked model"),
            "no separate locked-model section expected:\n{out}"
        );
        let added_idx = out.find("Added 1 account").expect("Added header");
        let locked_idx = out.find("max/super-secret").expect("locked model line");
        let avail_idx = out.find("lite/foo").expect("available model line");
        assert!(
            locked_idx > added_idx,
            "locked model must render after the Added header:\n{out}"
        );
        assert!(
            locked_idx < avail_idx,
            "locked model must render BEFORE available providers (top-of-list upgrade prompt):\n{out}"
        );
    }

    // ---------- /login and the model the person is on ----------
    //
    // Driven through the real merge and a disk round-trip (`ConfigStore`), the
    // way `/login` lands: the question is what the FILE says the active model is
    // afterwards, because that is what every front end follows.

    fn report_for(prepared: &mut Config, names: &[&str]) -> SetupReport {
        let models = run_register(prepared, names.iter().map(|n| vl_model_entry(n)).collect());
        SetupReport {
            login: StepResult::Skipped("t".into()),
            claim: StepResult::Skipped("t".into()),
            claim_attempts: Vec::new(),
            models: StepResult::Ok(models),
            status: StepResult::Skipped("t".into()),
            auth_expired: false,
        }
    }

    /// What the server hands out, its default first.
    const SERVER: [&str; 3] = ["glm5.3-flash", "deepseek-flash", "qwen-x"];

    /// The disk after one earlier interactive login (new schema).
    fn after_a_first_login() -> Config {
        let mut latest = blank_config();
        let mut prepared = blank_config();
        let report = report_for(&mut prepared, &SERVER);
        merge_successful_config(
            &mut latest,
            &prepared,
            &report,
            DefaultModelPolicy::AdoptServerDefault,
        )
        .unwrap();
        latest
    }

    /// `/login` again, through disk, the way the TUIs save it.
    fn log_in_again(latest: Config) -> Config {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        latest.save(&path).unwrap();
        let latest = Config::load(&path).unwrap();
        let mut prepared = latest.clone();
        let report = report_for(&mut prepared, &SERVER);
        atomcode_config::ConfigStore::new(path.clone())
            .update(|l| {
                merge_successful_config(
                    l,
                    &prepared,
                    &report,
                    DefaultModelPolicy::AdoptServerDefault,
                )
            })
            .unwrap();
        Config::load(&path).unwrap()
    }

    fn active(c: &Config) -> String {
        c.resolve_model(None)
            .map(|r| r.selection_id)
            .unwrap_or_else(|e| format!("ERR {e}"))
    }

    /// On an AtomGit model the person switched to themselves, `/login` puts them
    /// back on the server's default — whichever way the switch was written
    /// (`default_model` only, as the new screen's `/model` does; or both fields,
    /// as the classic screen's does).
    #[test]
    fn a_login_moves_an_atomgit_model_switch_back_to_the_server_default() {
        let mut switched = after_a_first_login();
        switched.default_model = Some(pxn("deepseek-flash"));
        assert_eq!(active(&switched), pxn("deepseek-flash"));
        assert_eq!(active(&log_in_again(switched)), pxn("glm5.3-flash"));

        let mut both = after_a_first_login();
        both.default_model = Some(pxn("deepseek-flash"));
        both.default_provider = pxn("deepseek-flash");
        assert_eq!(active(&log_in_again(both)), pxn("glm5.3-flash"));
    }

    /// The same, when the person's own model is named only by `default_provider`
    /// (no `default_model`): it is still theirs after `/login`, and the login
    /// report marks it — not an AtomGit model — as the default.
    #[test]
    fn a_login_keeps_an_own_model_named_only_by_default_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        after_a_first_login().save(&path).unwrap();
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str(
            r#"
[provider_accounts.mine]
provider = "openai-compatible"
base_url = "https://example.invalid/v1"
api_key = "k"

[models."mine/a"]
account = "mine"
model = "a"
context_window = 128000
"#,
        );
        std::fs::write(&path, text).unwrap();
        let mut own = Config::load(&path).unwrap();
        own.default_model = None;
        own.default_provider = "mine/a".into();
        assert_eq!(active(&own), "mine/a");

        let mut prepared = own.clone();
        let report = report_for(&mut prepared, &SERVER);
        match &report.models {
            StepResult::Ok(models) => assert_eq!(models.default_provider, "mine/a"),
            other => panic!("{other:?}"),
        }
        assert_eq!(active(&log_in_again(own)), "mine/a");
    }

    /// A model of the person's own, added the new way (`[provider_accounts]` +
    /// `[models]`, what the `/provider` panel writes), is theirs: `/login` does
    /// not move them off it. It used to — only the legacy `[providers]` table
    /// was asked whether a selection was the person's own.
    #[test]
    fn a_login_keeps_a_model_of_the_persons_own_in_the_new_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        after_a_first_login().save(&path).unwrap();
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str(
            r#"
[provider_accounts.mine]
provider = "openai-compatible"
base_url = "https://example.invalid/v1"
api_key = "k"

[models."mine/a"]
account = "mine"
model = "a"
context_window = 128000
"#,
        );
        std::fs::write(&path, text).unwrap();
        let mut own = Config::load(&path).unwrap();
        own.default_model = Some("mine/a".into());
        assert_eq!(active(&own), "mine/a");
        assert_eq!(active(&log_in_again(own)), "mine/a");
    }
}
