//! A generic, reusable **approval gate** for risky tool calls (L1 MECHANISM; policy
//! injected). The kernel deliberately keeps approval OUT of L0 (see
//! [`atomcode_kernel::tool`]); this is the composable [`ToolMiddleware`] a
//! specialization wires in to turn a tool's advisory `risk()` into an actual gate.
//!
//! For each call it: (1) lets a `Safe` call (arg-aware) through untouched; (2) for a
//! `Risky` call, returns `Ok` if the injected [`PermissionStore`] already granted it;
//! (3) otherwise round-trips the driver via `rt.request(kind, {tool, args})` and maps
//! the decision → allow-once (`Ok`) / allow-always (`Ok` + remember) / deny (`Err`,
//! which blocks the call). The driver owns the actual allow/deny UX; the store + the
//! request `kind` are injected. Register this BEFORE any arg-rewriting middleware so
//! the user approves the bytes that actually execute (see the [`ToolMiddleware`]
//! ordering contract).

use async_trait::async_trait;
use atomcode_kernel::middleware::{BeforeOutcome, ToolMiddleware};
use atomcode_kernel::request::RequestCtx;
use atomcode_kernel::tool::{RiskLevel, Tool, ToolCall};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// The default `AgentEvent::Request.kind` of an approval round-trip — what a driver
/// matches on to render the approval prompt (overridable via
/// [`ApprovalMiddleware::with_kind`]).
pub const APPROVAL_KIND: &str = "approval";

pub const MAX_COMMAND_EDIT_BYTES: usize = 16 * 1024;

/// Same invisible characters the browser spells out in its approval preview.
/// Never prefill an editor with escaped text in place of the real command.
pub fn valid_command_fragment(text: &str) -> bool {
    !text.chars().any(|c| {
        c.is_control()
            || matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' |
        '\u{180b}'..='\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' |
        '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}' | '\u{e0000}'..='\u{e007f}')
    })
}

pub fn editable_command(command: &str) -> bool {
    !command.trim().is_empty()
        && command.len() <= MAX_COMMAND_EDIT_BYTES
        && valid_command_fragment(command)
}

/// An edit withdraws the original proposal. It is never an allow decision.
pub fn command_edit_response(command: &str) -> serde_json::Value {
    if editable_command(command) {
        serde_json::json!({"decision":"edit_command", "command":command})
    } else {
        serde_json::json!({"decision":"deny"})
    }
}

/// The TYPED wire contract of the approval round-trip, so a driver never hand-rolls
/// the JSON shapes. Byte-compatible with what the middleware sends/parses:
/// the `Request.payload` deserializes into [`ApprovalRequest`]; the driver answers
/// `AgentCommand::Respond { value: serde_json::to_value(ApprovalResponse)? }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// The originating model tool-call id. Drivers use it to correlate an approval
    /// prompt with the later started/result events for the same call.
    #[serde(default)]
    pub call_id: String,
    /// The tool about to execute.
    pub tool: String,
    /// The EXACT argument bytes that will execute (approve-what-runs contract).
    pub args: String,
    /// Human-readable "why is this being asked" line shown above the options.
    /// `None` for a plain approval; set by gates that re-confirm despite a session
    /// grant (destructive / out-of-workspace / sensitive path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whether the driver may offer the session-wide "allow all Bash (incl.
    /// destructive)" option for THIS call. True only for a non-sensitive bash
    /// command (see [`crate::tools::Tool::allow_all_group`]); a sensitive target
    /// leaves it false so the blanket is never even offered — the floor is drawn
    /// here, not left to the front end. A driver that ignores the flag simply
    /// never shows the fourth button; answering it when unset fail-closes to deny.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_all_bash: bool,
}

/// The driver's answer. `decision` is `"allow"` / `"allow_always"` / `"deny"`
/// (anything else fail-closes to deny); `remember: true` upgrades an `"allow"` to
/// allow-always. See [`PermissionDecision::from_value`] for the parse rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalResponse {
    pub decision: String,
    #[serde(default)]
    pub remember: bool,
    /// `Some("all")` for the session-wide "allow all Bash" answer; `None` otherwise.
    /// Kept so a re-encoded response round-trips back through
    /// [`PermissionDecision::from_value`] as the same decision it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<String>,
}

impl ApprovalResponse {
    pub fn allow() -> Self {
        Self {
            decision: "allow".into(),
            remember: false,
            grant_scope: None,
        }
    }
    pub fn allow_always() -> Self {
        Self {
            decision: "allow_always".into(),
            remember: false,
            grant_scope: None,
        }
    }
    /// The session-wide "allow all Bash (incl. destructive)" answer, in the wire
    /// shape [`PermissionDecision::from_value`] reads back as [`PermissionDecision::AllowAlwaysAll`].
    pub fn allow_all_bash() -> Self {
        Self {
            decision: "allow".into(),
            remember: true,
            grant_scope: Some("all".into()),
        }
    }
    pub fn deny() -> Self {
        Self {
            decision: "deny".into(),
            remember: false,
            grant_scope: None,
        }
    }
}

/// Sentinel key for the session-scoped "allow all Bash (incl. destructive)" grant,
/// stored in the shared allow-all `PermissionStore` and checked by both Bash gates.
pub const BASH_ALLOW_ALL_KEY: &str = "bash::*";

/// The decision a driver returns for an approval round-trip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Allow this one call.
    AllowOnce,
    /// Allow AND remember — the store caches the grant so the identical call is not
    /// asked again this session.
    AllowAlways,
    /// Allow AND remember for ALL Bash this session (the explicit "allow all Bash,
    /// incl. destructive" option). Recorded in the shared allow-all store under
    /// [`BASH_ALLOW_ALL_KEY`]; honored by both BashWorkspaceGate and ApprovalMiddleware.
    AllowAlwaysAll,
    /// Deny — the middleware blocks the call with `Err`.
    Deny,
}

impl PermissionDecision {
    /// Parse a driver `Respond` value. Accepts `{"decision":"allow"|"allow_always"|
    /// "deny", "remember":bool}`. Anything unrecognized / `Null` (a crashed or
    /// timed-out driver) is treated as `Deny` — FAIL CLOSED.
    pub fn from_value(v: &serde_json::Value) -> Self {
        // Only the native approval seam that offered a bound proposal handles
        // this action. Every other gate must refuse it, rather than approve once.
        if v.get("save_project_rule").and_then(|v| v.as_bool()) == Some(true) {
            return Self::Deny;
        }
        let decision = v.get("decision").and_then(|x| x.as_str()).unwrap_or("deny");
        let remember = v.get("remember").and_then(|x| x.as_bool()).unwrap_or(false);
        let scope = v.get("grant_scope").and_then(|x| x.as_str()).unwrap_or("");
        match decision {
            "allow" if remember && scope == "all" => PermissionDecision::AllowAlwaysAll,
            "allow_always" => PermissionDecision::AllowAlways,
            "allow" if remember => PermissionDecision::AllowAlways,
            "allow" => PermissionDecision::AllowOnce,
            _ => PermissionDecision::Deny,
        }
    }
}

/// Parse the wire string used by the daemon's permission endpoints
/// (`/chat/permission`, `/live/permission`) into a decision. Mirrors the
/// retired `core::tool::parse_permission_decision` wire mapping.
pub fn parse_permission_decision(s: &str) -> PermissionDecision {
    match s {
        "allow" => PermissionDecision::AllowOnce,
        "always_allow" => PermissionDecision::AllowAlways,
        // The session-wide "allow all Bash (incl. destructive)" answer. A distinct
        // wire word (not `allow`+remember+grant_scope) so the daemon's string-keyed
        // endpoints carry it without growing new fields, mirroring `allow_persist`.
        "allow_all_bash" => PermissionDecision::AllowAlwaysAll,
        _ => PermissionDecision::Deny,
    }
}

/// Session-scoped grant cache. The middleware consults it before round-tripping and
/// records `AllowAlways` grants into it. Pluggable so a specialization can back it
/// with anything (in-memory, persisted, per-project policy, …).
pub trait PermissionStore: Send + Sync {
    /// Has this exact `(tool, args)` key already been granted "always"?
    fn is_granted(&self, key: &str) -> bool;
    /// Record an "always" grant for this key.
    fn grant(&self, key: &str);
    /// Forget every grant whose key starts with `prefix`; those calls ask again.
    fn revoke(&self, prefix: &str);
}

/// Default in-memory grant cache — one session's "remember" set.
#[derive(Default)]
pub struct InMemoryPermissionStore {
    granted: Mutex<HashSet<String>>,
}

impl InMemoryPermissionStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl PermissionStore for InMemoryPermissionStore {
    fn is_granted(&self, key: &str) -> bool {
        // Poison-recover instead of unwrap: an approval gate runs in the tool path and
        // MUST NOT panic (the kernel runs panic=abort). The critical section only touches
        // an infallible HashSet, so the guarded set is never left inconsistent.
        self.granted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    }
    fn grant(&self, key: &str) {
        self.granted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string());
    }
    fn revoke(&self, prefix: &str) {
        self.granted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|key| !key.starts_with(prefix));
    }
}

/// An exact rule and destination shown before an explicit project-save action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRuleProposal {
    pub rule: String,
    pub file: String,
}

/// Host-owned project settings. The proposal is captured before asking; response
/// bytes never choose the rule or destination that will be written.
#[async_trait]
pub trait ProjectRuleStore: Send + Sync {
    fn explanation(&self, call: &ToolCall) -> String;
    async fn propose(&self, call: &ToolCall) -> Option<ProjectRuleProposal>;
    async fn save(&self, call: &ToolCall, proposal: &ProjectRuleProposal) -> Result<(), String>;
}

/// The generic approval gate. Clone-cheap (Arc-backed store).
pub struct ApprovalMiddleware {
    store: Arc<dyn PermissionStore>,
    /// Shared session-scoped allow-all store — checked before the per-call store for `bash`.
    /// Defaults to the same instance as `store` when not explicitly injected.
    allow_all: Arc<dyn PermissionStore>,
    kind: String,
}

impl ApprovalMiddleware {
    /// Build over an injected store. `kind` defaults to `"approval"` (the driver
    /// matches `AgentEvent::Request.kind` on it).
    pub fn new(store: Arc<dyn PermissionStore>) -> Self {
        Self {
            allow_all: store.clone(),
            store,
            kind: APPROVAL_KIND.to_string(),
        }
    }
    /// Convenience: gate with a fresh in-memory store.
    pub fn in_memory() -> Self {
        Self::new(Arc::new(InMemoryPermissionStore::new()))
    }
    /// The grant store this gate remembers "always" answers in. Shared so a host
    /// that answers the same questions through another shell (a harness tree's
    /// approval seam) remembers into the same set — the key shape is the same.
    pub fn store(&self) -> Arc<dyn PermissionStore> {
        Arc::clone(&self.store)
    }
    /// Like [`new`] but with a shared allow-all store consulted for `bash` calls.
    pub fn with_allow_all_store(
        store: Arc<dyn PermissionStore>,
        allow_all: Arc<dyn PermissionStore>,
        kind: String,
    ) -> Self {
        Self {
            store,
            allow_all,
            kind,
        }
    }
    /// Override the round-trip request `kind`.
    pub fn with_kind(mut self, kind: impl Into<String>) -> Self {
        self.kind = kind.into();
        self
    }
    /// Key under which an `AllowAlways` grant is cached. The SCOPE comes from the
    /// tool (`Tool::always_grant_scope`), NOT blindly from the raw args: a
    /// file-mutation tool reports a tool-wide scope so "Always" covers every later
    /// edit this session (v1 parity), while `bash` keeps the default per-command
    /// scope so approving one destructive command never blanket-approves others.
    fn grant_key(call: &ToolCall, tool: &dyn Tool) -> String {
        atomcode_kernel::tool::grant_key(
            &call.name,
            &tool.always_grant_scope(&call.arguments),
            tool,
        )
    }
}

/// The fail-closed `Deny` for a DEGRADED approval round-trip — a `Null` response, which
/// the kernel emits when the driver's oneshot sender was dropped, the bounded round-trip
/// timed out, or the turn was cancelled (see `RequestCtx::request` / `cancel_pending`). A
/// genuine user "deny" arrives as `{"decision":"deny"}` (non-null); this is NOT that. We
/// fail closed either way, but surface the difference — in the deny reason the model and
/// the UI see — so an internal channel failure can be told apart from a real user
/// denial (issue #173). SHARED by every gate that round-trips the driver so the contract +
/// wording can never drift between copies.
pub fn approval_channel_failure_deny(tool_name: &str) -> BeforeOutcome {
    BeforeOutcome::deny(format!(
        "approval unresolved for '{tool_name}': no decision received (driver disconnected, \
         timed out, or cancelled) — internal channel failure, not a user denial"
    ))
}

/// Round-trip the driver for an approval decision on `call` under request `kind`, built
/// from the exported typed [`ApprovalRequest`] contract so the wire shape can never drift.
/// Returns the parsed [`PermissionDecision`], or `Err(BeforeOutcome::Deny)` when the
/// round-trip DEGRADED to `Null` (fail closed via [`approval_channel_failure_deny`]). The
/// decision→outcome MAPPING stays with each caller (they diverge: the generic gate
/// remembers `AllowAlways` in its store and maps allow→`Proceed`, while a hook-forced ask
/// maps allow→`Allow` to short-circuit downstream gates), so only the shared round-trip +
/// degraded-path handling is factored here.
pub async fn request_approval_decision(
    rt: &RequestCtx,
    kind: &str,
    call: &ToolCall,
    tool_name: &str,
) -> Result<PermissionDecision, BeforeOutcome> {
    let payload = serde_json::to_value(ApprovalRequest {
        call_id: call.id.clone(),
        tool: tool_name.to_string(),
        args: call.arguments.clone(),
        reason: None,
        allow_all_bash: false,
    })
    .unwrap_or(serde_json::Value::Null);
    let response = rt.request(kind, payload).await;
    if response.is_null() {
        return Err(approval_channel_failure_deny(tool_name));
    }
    Ok(PermissionDecision::from_value(&response))
}

#[async_trait]
impl ToolMiddleware for ApprovalMiddleware {
    async fn before(
        &self,
        call: &mut ToolCall,
        tool: &Arc<dyn Tool>,
        rt: &RequestCtx,
    ) -> BeforeOutcome {
        // Arg-aware: a Safe call needs no approval.
        if tool.risk(&call.arguments) == RiskLevel::Safe {
            return BeforeOutcome::Proceed;
        }
        // Shared allow-all short-circuit: if the user has granted "allow all Bash" this
        // session, skip the round-trip entirely for any command-shell tool (bash / bash_start).
        if matches!(call.name.as_str(), "bash" | "bash_start")
            && self.allow_all.is_granted(BASH_ALLOW_ALL_KEY)
        {
            return BeforeOutcome::Proceed;
        }
        // Session grant cache: an identical risky call already approved-always.
        let key = Self::grant_key(call, tool.as_ref());
        if self.store.is_granted(&key) {
            return BeforeOutcome::Proceed;
        }
        match request_approval_decision(rt, &self.kind, call, tool.name()).await {
            Err(degraded) => degraded, // Null → fail closed (channel failure, not a user deny).
            Ok(PermissionDecision::AllowOnce) => BeforeOutcome::Proceed,
            Ok(PermissionDecision::AllowAlways) => {
                self.store.grant(&key);
                BeforeOutcome::Proceed
            }
            Ok(PermissionDecision::AllowAlwaysAll) => {
                self.allow_all.grant(BASH_ALLOW_ALL_KEY);
                BeforeOutcome::Proceed
            }
            Ok(PermissionDecision::Deny) => {
                // Deny reason goes back to the model as the tool result; it made the call, so
                // don't echo its full arguments back (token waste + the arg preview already
                // renders in the tool header). Name the tool and the policy — that's the signal.
                BeforeOutcome::deny(format!("denied by approval policy: {}", tool.name()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::write::WriteFileTool;
    use atomcode_kernel::event::AgentEvent;
    use atomcode_kernel::tool::ToolCall;
    use std::time::Duration;
    use tokio::sync::mpsc::unbounded_channel;

    #[test]
    fn project_save_is_refused_by_gates_that_did_not_offer_it() {
        assert_eq!(
            PermissionDecision::from_value(
                &serde_json::json!({"decision":"allow", "save_project_rule":true})
            ),
            PermissionDecision::Deny
        );
        assert_eq!(
            parse_permission_decision("allow_project"),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn parse_permission_decision_maps_daemon_wire() {
        assert_eq!(
            parse_permission_decision("allow"),
            PermissionDecision::AllowOnce
        );
        assert_eq!(
            parse_permission_decision("always_allow"),
            PermissionDecision::AllowAlways
        );
        assert_eq!(parse_permission_decision("deny"), PermissionDecision::Deny);
        assert_eq!(
            parse_permission_decision("garbage"),
            PermissionDecision::Deny
        );
    }

    /// The daemon's string-keyed endpoints carry the session-wide blanket as its own
    /// wire word, and it re-encodes (for `/live`) back to the SAME decision — the
    /// round-trip a driver relies on when a response is projected as an `ApprovalResponse`.
    #[test]
    fn allow_all_bash_wire_is_a_distinct_word_that_roundtrips() {
        assert_eq!(
            parse_permission_decision("allow_all_bash"),
            PermissionDecision::AllowAlwaysAll
        );
        // `ApprovalResponse::allow_all_bash()` serializes to the shape
        // `from_value` reads back as `AllowAlwaysAll` (allow + remember + scope "all").
        let value = serde_json::to_value(ApprovalResponse::allow_all_bash()).unwrap();
        assert_eq!(value["grant_scope"], "all");
        assert_eq!(
            PermissionDecision::from_value(&value),
            PermissionDecision::AllowAlwaysAll
        );
        // The plain answers still omit the scope, so an ordinary allow is never mistaken
        // for the blanket.
        let plain = serde_json::to_value(ApprovalResponse::allow_always()).unwrap();
        assert!(plain.get("grant_scope").is_none());
    }

    /// The eligibility flag rides the request only when true, so a driver that never
    /// learned about it sees the same three-answer prompt it always did.
    #[test]
    fn approval_request_omits_allow_all_bash_unless_offered() {
        let off = serde_json::to_value(ApprovalRequest {
            call_id: "c".into(),
            tool: "write_file".into(),
            args: "{}".into(),
            reason: None,
            allow_all_bash: false,
        })
        .unwrap();
        assert!(
            off.get("allow_all_bash").is_none(),
            "omitted when false: {off}"
        );

        let on = serde_json::to_value(ApprovalRequest {
            call_id: "c".into(),
            tool: "bash".into(),
            args: "{}".into(),
            reason: None,
            allow_all_bash: true,
        })
        .unwrap();
        assert_eq!(on["allow_all_bash"], true);
    }

    fn risky_call() -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: "write_file".into(),
            arguments: r#"{"file_path":"a.txt","content":"x"}"#.into(),
        }
    }
    fn safe_call() -> ToolCall {
        // read_file is Safe; use a risk-Safe tool's args. We reuse the write tool's
        // risk via a Safe arg? No — write is always Risky. Use ReadFileTool instead.
        ToolCall {
            id: "2".into(),
            name: "read_file".into(),
            arguments: r#"{"file_path":"a.txt"}"#.into(),
        }
    }

    /// REGRESSION: "总是 / Always" must be tool-wide for file-mutation tools (v1
    /// parity) — approving one edit auto-approves every later edit this session —
    /// while `bash` stays per-command so approving one destructive command never
    /// blanket-approves another. The bug: the grant key included the full args, so
    /// each distinct edit re-prompted ("Always" degraded to "allow once").
    #[test]
    fn always_grant_is_tool_wide_for_edits_and_bash_but_per_command_for_secrets() {
        use crate::tools::bash::BashTool;
        use crate::tools::edit::EditFileTool;

        // edit_file: two DIFFERENT edits collapse to the SAME grant key.
        let edit: Arc<dyn Tool> = Arc::new(EditFileTool::default());
        let a = ToolCall {
            id: "1".into(),
            name: "edit_file".into(),
            arguments: r#"{"file_path":"a.rs","old_string":"x","new_string":"y"}"#.into(),
        };
        let b = ToolCall {
            id: "2".into(),
            name: "edit_file".into(),
            arguments: r#"{"file_path":"b.rs","old_string":"p","new_string":"q"}"#.into(),
        };
        assert_eq!(
            ApprovalMiddleware::grant_key(&a, edit.as_ref()),
            ApprovalMiddleware::grant_key(&b, edit.as_ref()),
            "edit_file 'Always' must grant the whole tool, not just one exact call"
        );

        // bash: two DIFFERENT ordinary commands SHARE a grant key. "Always" is a decision
        // about this session's shell, and a per-command key made the option useless — the
        // next command always re-prompted.
        let bash: Arc<dyn Tool> = Arc::new(BashTool::default());
        let c1 = ToolCall {
            id: "3".into(),
            name: "bash".into(),
            arguments: r#"{"command":"rm -rf foo"}"#.into(),
        };
        let c2 = ToolCall {
            id: "4".into(),
            name: "bash".into(),
            arguments: r#"{"command":"rm -rf bar"}"#.into(),
        };
        assert_eq!(
            ApprovalMiddleware::grant_key(&c1, bash.as_ref()),
            ApprovalMiddleware::grant_key(&c2, bash.as_ref()),
            "bash 'Always' must cover the session, not just the one exact command"
        );

        // …but a SENSITIVE target keeps its own per-command key, so a session-wide bash
        // grant can never pre-approve a later secret access.
        let secret = ToolCall {
            id: "5".into(),
            name: "bash".into(),
            arguments: r#"{"command":"cat ~/.ssh/id_rsa"}"#.into(),
        };
        assert_ne!(
            ApprovalMiddleware::grant_key(&c1, bash.as_ref()),
            ApprovalMiddleware::grant_key(&secret, bash.as_ref()),
            "a sensitive bash target must not share the tool-wide grant"
        );
    }

    #[test]
    fn decision_parsing_fails_closed() {
        use serde_json::json;
        assert_eq!(
            PermissionDecision::from_value(&json!({"decision":"allow"})),
            PermissionDecision::AllowOnce
        );
        assert_eq!(
            PermissionDecision::from_value(&json!({"decision":"allow","remember":true})),
            PermissionDecision::AllowAlways
        );
        assert_eq!(
            PermissionDecision::from_value(&json!({"decision":"allow_always"})),
            PermissionDecision::AllowAlways
        );
        assert_eq!(
            PermissionDecision::from_value(&json!({"decision":"deny"})),
            PermissionDecision::Deny
        );
        assert_eq!(
            PermissionDecision::from_value(&serde_json::Value::Null),
            PermissionDecision::Deny
        );
        assert_eq!(
            PermissionDecision::from_value(&json!({})),
            PermissionDecision::Deny
        );
    }

    #[tokio::test]
    async fn safe_call_passes_without_round_trip() {
        let (tx, _rx) = unbounded_channel::<AgentEvent>();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(50)));
        let mw = ApprovalMiddleware::in_memory();
        let tool: Arc<dyn Tool> = Arc::new(crate::tools::read::ReadFileTool::default());
        let mut call = safe_call();
        // Safe → Proceed without ever awaiting the driver (which never responds here).
        assert!(!mw.before(&mut call, &tool, &rt).await.is_deny());
    }

    #[tokio::test]
    async fn pre_granted_risky_call_passes() {
        let (tx, _rx) = unbounded_channel::<AgentEvent>();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(50)));
        let store = Arc::new(InMemoryPermissionStore::new());
        let call = risky_call();
        let tool: Arc<dyn Tool> = Arc::new(WriteFileTool::default());
        store.grant(&ApprovalMiddleware::grant_key(&call, tool.as_ref()));
        let mw = ApprovalMiddleware::new(store);
        let mut c = call;
        assert!(!mw.before(&mut c, &tool, &rt).await.is_deny());
    }

    #[tokio::test]
    async fn risky_call_denied_when_driver_silent() {
        // No driver drains the request → the bounded round-trip times out → Null →
        // Deny → Err (fail closed). The deny reason must mark this as an INTERNAL
        // channel failure (not a user denial) for observability (issue #173).
        let (tx, _rx) = unbounded_channel::<AgentEvent>();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(20)));
        let mw = ApprovalMiddleware::in_memory();
        let tool: Arc<dyn Tool> = Arc::new(WriteFileTool::default());
        let mut call = risky_call();
        let res = mw.before(&mut call, &tool, &rt).await;
        assert!(res.is_deny(), "silent driver must fail closed");
        let reason = res.deny_reason().unwrap();
        assert!(
            reason.contains("internal channel failure") && reason.contains("not a user"),
            "a degraded (Null) round-trip must be distinguishable from a user deny: {reason}"
        );
    }

    #[tokio::test]
    async fn approval_allows_all_bash_after_allow_all_grant() {
        let allow_all = std::sync::Arc::new(InMemoryPermissionStore::new());
        allow_all.grant(BASH_ALLOW_ALL_KEY);
        let mw = ApprovalMiddleware::with_allow_all_store(
            std::sync::Arc::new(InMemoryPermissionStore::new()),
            allow_all.clone(),
            APPROVAL_KIND.to_string(),
        );
        // A risky bash call is allowed WITHOUT any round-trip (rt would panic if used).
        let tool: Arc<dyn Tool> = Arc::new(crate::tools::bash::BashTool::default());
        let mut call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: r#"{"command":"git push --force origin main"}"#.into(),
        };
        let (tx, _rx) = unbounded_channel();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(1)));
        assert!(matches!(
            mw.before(&mut call, &tool, &rt).await,
            BeforeOutcome::Proceed
        ));
    }

    /// BUG 1 regression: `bash_start` (background shell) must be covered by the allow-all
    /// bypass — `is_command_shell_tool` returns true for both "bash" and "bash_start".
    #[tokio::test]
    async fn approval_allows_all_bash_start_after_allow_all_grant() {
        let allow_all = std::sync::Arc::new(InMemoryPermissionStore::new());
        allow_all.grant(BASH_ALLOW_ALL_KEY);
        let mw = ApprovalMiddleware::with_allow_all_store(
            std::sync::Arc::new(InMemoryPermissionStore::new()),
            allow_all.clone(),
            APPROVAL_KIND.to_string(),
        );
        // A risky bash_start call is allowed WITHOUT any round-trip (rt would time out → Deny
        // if the bypass did NOT fire — asserting Proceed proves the bypass covers bash_start).
        let tool: Arc<dyn Tool> = Arc::new(crate::tools::bash::BashStartTool::default());
        let mut call = ToolCall {
            id: "2".into(),
            name: "bash_start".into(),
            arguments: r#"{"command":"rm -rf /tmp/danger"}"#.into(),
        };
        let (tx, _rx) = unbounded_channel();
        let rt = RequestCtx::new(tx, Some(Duration::from_millis(1)));
        assert!(
            matches!(
                mw.before(&mut call, &tool, &rt).await,
                BeforeOutcome::Proceed
            ),
            "allow-all grant must bypass risky bash_start just like bash"
        );
    }

    #[test]
    fn approval_request_serializes_reason_only_when_present() {
        let mut req = ApprovalRequest {
            call_id: "c".into(),
            tool: "bash".into(),
            args: "{}".into(),
            reason: None,
            allow_all_bash: false,
        };
        let v = serde_json::to_value(&req).unwrap();
        assert!(v.get("reason").is_none(), "reason omitted when None: {v}");
        req.reason = Some("此命令写到工作区外".into());
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(
            v.get("reason").and_then(|r| r.as_str()),
            Some("此命令写到工作区外")
        );
    }

    #[test]
    fn from_value_maps_grant_scope_all_to_allow_always_all() {
        use serde_json::json;
        // New: allow + remember + grant_scope:"all" → AllowAlwaysAll.
        assert_eq!(
            PermissionDecision::from_value(
                &json!({"decision":"allow","remember":true,"grant_scope":"all"})
            ),
            PermissionDecision::AllowAlwaysAll
        );
        // Back-compat: remember without scope stays AllowAlways.
        assert_eq!(
            PermissionDecision::from_value(&json!({"decision":"allow","remember":true})),
            PermissionDecision::AllowAlways
        );
        // Unknown scope → AllowAlways (not AllowAlwaysAll).
        assert_eq!(
            PermissionDecision::from_value(
                &json!({"decision":"allow","remember":true,"grant_scope":"tool"})
            ),
            PermissionDecision::AllowAlways
        );
        // grant_scope only upgrades an allow: deny stays deny.
        assert_eq!(
            PermissionDecision::from_value(&json!({"decision":"deny","grant_scope":"all"})),
            PermissionDecision::Deny
        );
    }

    /// The exported typed contract must stay byte-compatible with the wire shapes
    /// the middleware actually sends / the parser actually accepts.
    #[test]
    fn typed_contract_matches_wire_shapes() {
        // Request side: what the middleware emits parses as ApprovalRequest.
        let payload = serde_json::to_value(ApprovalRequest {
            call_id: "call_1".into(),
            tool: "bash".into(),
            args: "{\"cmd\":\"ls\"}".into(),
            reason: None,
            allow_all_bash: false,
        })
        .unwrap();
        assert_eq!(
            payload,
            serde_json::json!({ "call_id": "call_1", "tool": "bash", "args": "{\"cmd\":\"ls\"}" })
        );

        // Older approval payloads without call_id still parse; they simply cannot
        // correlate a pre-execution prompt with a later ToolStarted row.
        let legacy: ApprovalRequest =
            serde_json::from_value(serde_json::json!({ "tool": "bash", "args": "{}" })).unwrap();
        assert_eq!(legacy.call_id, "");

        // Response side: each constructor round-trips through from_value exactly.
        let v = serde_json::to_value(ApprovalResponse::allow()).unwrap();
        assert_eq!(
            PermissionDecision::from_value(&v),
            PermissionDecision::AllowOnce
        );
        let v = serde_json::to_value(ApprovalResponse::allow_always()).unwrap();
        assert_eq!(
            PermissionDecision::from_value(&v),
            PermissionDecision::AllowAlways
        );
        let v = serde_json::to_value(ApprovalResponse {
            decision: "allow".into(),
            remember: true,
            grant_scope: None,
        })
        .unwrap();
        assert_eq!(
            PermissionDecision::from_value(&v),
            PermissionDecision::AllowAlways
        );
        let v = serde_json::to_value(ApprovalResponse::deny()).unwrap();
        assert_eq!(PermissionDecision::from_value(&v), PermissionDecision::Deny);
        assert_eq!(APPROVAL_KIND, "approval");
    }
}
