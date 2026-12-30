//! Plan mode — read-only exploration, no edits.
//!
//! While active, the shared tool policy blocks shell execution and risky built-in
//! tools. Dedicated read-only tools (read_file, grep, list_*, symbols, web, …) stay
//! available.
//!
//! The flag is an `Arc<AtomicBool>` so `CodingRuntime::set_mode` can toggle it live
//! without a respawn — like the shared cwd handle.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use atomcode_capabilities::tools::{
    is_command_shell_tool, memory_writes, ApprovalRequest, PermissionDecision, PermissionStore,
    APPROVAL_KIND,
};
use atomcode_kernel::hook::{LifecycleHooks, TurnCtx};
use atomcode_kernel::message::Message;
use atomcode_kernel::middleware::{BeforeOutcome, ToolMiddleware};
use atomcode_kernel::request::RequestCtx;
use atomcode_kernel::tool::{RiskLevel, Tool, ToolCall};

/// Enforces plan mode (read-only exploration) while active. Share the `Arc<AtomicBool>`
/// with the driver to toggle it live.
///
/// Policy while active (mirrors codex `readOnlyHint` + Claude Code's prompt):
/// - shell execution and built-in **`Risky`** tools (edit/write) → **hard-blocked** (plan's local
///   read-only guarantee — the model must present a plan first);
/// - **MCP tools declared `readOnlyHint: true`** → **allowed** (an external read-only
///   query has no side effects and is exactly what planning research needs);
/// - **other MCP tools** (mutating / unannotated, incl. `trust: true` servers) →
///   **prompt** instead of hard-block, so the user can allow a needed external call or
///   deny a risky one. A trusted server can't silently write here because we prompt
///   regardless of trust.
pub struct PlanModeGate {
    active: Arc<AtomicBool>,
    /// Session grants for mutating MCP tools the user approved "always" while in plan
    /// mode — keyed by the tool's full name so a repeat call skips the prompt. Supplied
    /// by `CodingParts` (shared, not rebuilt in `assemble`) so it survives a respawn /
    /// model-swap, matching how the write gate and approval middleware persist grants.
    mcp_grants: Arc<dyn PermissionStore>,
}

impl PlanModeGate {
    pub fn new(active: Arc<AtomicBool>, mcp_grants: Arc<dyn PermissionStore>) -> Self {
        Self { active, mcp_grants }
    }
}

/// What plan mode says about one call. The judgement both shells — the kernel
/// middleware and the harness row — ask, so the two cannot drift.
#[derive(Debug, PartialEq, Eq)]
pub enum PlanVerdict {
    /// Plan mode has no opinion: it is off, or the call cannot change anything.
    Proceed,
    /// A mutating MCP tool the person already allowed for this session.
    Granted,
    /// A mutating MCP tool nobody has allowed yet: ask, with "always" available.
    AskMcp,
    /// A built-in mutating tool: refused, with the message the model reads.
    Blocked(String),
}

/// Plan mode grants an MCP tool as a whole, whatever its arguments.
fn plan_grant_key(name: &str, tool: &dyn Tool) -> String {
    atomcode_kernel::tool::grant_key(name, "", tool)
}

/// Plan mode's verdict on `call`.
///
/// Policy while active (mirrors codex `readOnlyHint` + Claude Code's prompt):
/// shell execution and built-in `Risky` tools are refused; an MCP tool declared
/// `readOnlyHint` runs; any other MCP tool is asked about, because an external call
/// may be exactly what the plan needs and a trusted server must still not write silently.
pub fn plan_verdict(
    active: bool,
    call: &ToolCall,
    tool: &Arc<dyn Tool>,
    mcp_grants: &dyn PermissionStore,
) -> PlanVerdict {
    if !active {
        return PlanVerdict::Proceed;
    }
    if call.name.starts_with("mcp__") {
        // A server-declared read-only external query can't modify anything. It is
        // `Safe`, so the approval step won't prompt for it either; a later guard
        // (e.g. the sensitive-path gate) may still fire if the args touch a secret
        // path, which is the intended exfiltration guard — same as outside plan mode.
        if tool.read_only_hint() {
            return PlanVerdict::Proceed;
        }
        if mcp_grants.is_granted(&plan_grant_key(&call.name, tool.as_ref())) {
            return PlanVerdict::Granted;
        }
        return PlanVerdict::AskMcp;
    }
    // Bash approval risk classifies known destructive commands, not read-only
    // execution. Apply the shell restriction before consulting that metadata.
    if is_command_shell_tool(&call.name) || call.name == "bash_kill" {
        return PlanVerdict::Blocked(format!(
            "plan mode is active. Shell tool `{}` is blocked. Use dedicated read-only \
             tools, such as read_file, grep, or list_directory. If you need shell access, \
             explain why in your plan and wait for the user to switch to build mode.",
            call.name
        ));
    }
    // Automation writes own mandatory consent and therefore skip the generic
    // risk prompt. That must not turn persistent mutations into read-only work:
    // plan mode blocks them before their internal approval can be reached.
    let persistent_automation = matches!(
        call.name.as_str(),
        "schedule_create" | "schedule_update" | "schedule_delete"
    );
    if persistent_automation || tool.risk(&call.arguments) == RiskLevel::Risky {
        return PlanVerdict::Blocked(format!(
            "plan mode is active — `{}` would modify the workspace and is blocked. Only \
             read-only tools are allowed: explore and present a plan for the user to approve \
             before making changes.",
            call.name
        ));
    }
    // Most memory writes run without asking, so risk does not show them.
    if call.name == "memory" && memory_writes(&call.arguments) {
        return PlanVerdict::Blocked(
            "plan mode is active — `memory` may only `list`. Changing memory waits until the \
             user switches to build mode."
                .into(),
        );
    }
    PlanVerdict::Proceed
}

/// The refusal a person's "no" to a mutating MCP tool becomes.
pub fn plan_mcp_denied(name: &str) -> String {
    format!(
        "plan mode: `{name}` was not approved — present a plan and switch to build mode to run it."
    )
}

#[async_trait]
impl ToolMiddleware for PlanModeGate {
    async fn before(
        &self,
        call: &mut ToolCall,
        tool: &Arc<dyn Tool>,
        rt: &RequestCtx,
    ) -> BeforeOutcome {
        match plan_verdict(
            self.active.load(Ordering::Relaxed),
            call,
            tool,
            self.mcp_grants.as_ref(),
        ) {
            PlanVerdict::Proceed => return BeforeOutcome::Proceed,
            PlanVerdict::Blocked(message) => return BeforeOutcome::deny(message),
            PlanVerdict::Granted => {
                return BeforeOutcome::Allow {
                    reason: Some("approved this session".into()),
                }
            }
            PlanVerdict::AskMcp => {}
        }
        {
            // Mutating / unannotated MCP tool: prompt instead of hard-blocking. Owns the
            // decision (returns Allow/Deny) so the generic ApprovalMiddleware after it
            // never double-prompts — same pattern as the write gate.
            let payload = serde_json::to_value(ApprovalRequest {
                call_id: call.id.clone(),
                tool: tool.name().to_string(),
                args: call.arguments.clone(),
                reason: None,
                allow_all_bash: false,
            })
            .unwrap_or(serde_json::Value::Null);
            return match PermissionDecision::from_value(&rt.request(APPROVAL_KIND, payload).await) {
                PermissionDecision::AllowOnce => BeforeOutcome::Allow {
                    reason: Some("approved once (plan mode)".into()),
                },
                PermissionDecision::AllowAlways | PermissionDecision::AllowAlwaysAll => {
                    self.mcp_grants
                        .grant(&plan_grant_key(&call.name, tool.as_ref()));
                    BeforeOutcome::Allow {
                        reason: Some("approved always (plan mode)".into()),
                    }
                }
                PermissionDecision::Deny => BeforeOutcome::deny(plan_mcp_denied(&call.name)),
            };
        }
    }
}

/// The standing plan-mode reminder BODY. Kept OUT of the system prompt (so toggling plan
/// mode never perturbs the cached prefix) and carried instead as an EPHEMERAL per-request
/// tail by [`PlanModeReminderHook`], which wraps it via the shared
/// [`system_reminder`](atomcode_capabilities::reminder::system_reminder) constructor so the
/// `<system-reminder>` convention lives in ONE place. The [`PlanModeGate`] blocks mutating
/// TOOLS, but nothing stops the model from writing the implementation straight into its
/// reply — this keeps it planning. (Ported from core's `plan_mode_turn_reminder`.)
pub(crate) const PLAN_MODE_REMINDER_BODY: &str = "\
PLAN MODE is active. Do NOT create, edit, or delete files, and do NOT write out the \
implementation — not even as code blocks in your reply. Investigate with dedicated read-only \
tools. Shell execution is blocked, including for read-only commands. Do not retry a blocked \
command through another tool. If shell access is needed, say so in your plan. Present a concise \
implementation plan and STOP, waiting for the user to review and switch to build mode.";

/// Injects the wrapped [`PLAN_MODE_REMINDER_BODY`] as an ephemeral request tail while plan
/// mode is active.
/// Shares the same `Arc<AtomicBool>` as the [`PlanModeGate`] so they toggle together.
/// Cache-safe: the tail is appended in `pre_request` (not stored), so the cached prefix is
/// untouched and an OFF↔ON toggle only changes ephemeral bytes past the prefix.
pub struct PlanModeReminderHook {
    active: Arc<AtomicBool>,
}

impl PlanModeReminderHook {
    pub fn new(active: Arc<AtomicBool>) -> Self {
        Self { active }
    }
}

#[async_trait]
impl LifecycleHooks for PlanModeReminderHook {
    async fn pre_request(&self, messages: &mut Vec<Message>, _ctx: &TurnCtx) {
        if self.active.load(Ordering::Relaxed) {
            messages.push(atomcode_capabilities::reminder::synthetic_system_reminder(
                PLAN_MODE_REMINDER_BODY,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_capabilities::tools::InMemoryPermissionStore;
    use atomcode_kernel::testkit::{EchoTool, RiskyWriteTool};
    use atomcode_kernel::tool::{ToolContext, ToolResult};

    fn rt() -> RequestCtx {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        RequestCtx::new(tx, None)
    }

    fn grants() -> Arc<dyn PermissionStore> {
        Arc::new(InMemoryPermissionStore::new())
    }

    /// An rt whose approval requests time out fast (no driver answers in tests),
    /// degrading to `Null` → `Deny` — so the prompt path resolves instead of hanging.
    fn rt_timeout() -> RequestCtx {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        RequestCtx::new(tx, Some(std::time::Duration::from_millis(20)))
    }

    /// A `Safe`, read-only tool with an `mcp__*` name — mimics an MCP tool the server
    /// annotated `readOnlyHint: true`.
    struct ReadOnlyMcpTool;
    #[async_trait]
    impl Tool for ReadOnlyMcpTool {
        fn name(&self) -> &str {
            "mcp__docs__query"
        }
        fn description(&self) -> &str {
            "read-only query"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        fn read_only_hint(&self) -> bool {
            true
        }
        async fn execute(&self, _args: &str, _ctx: &ToolContext) -> ToolResult {
            ToolResult {
                call_id: String::new(),
                content: String::new(),
                is_error: false,
                images: vec![],
            }
        }
    }

    #[test]
    fn internally_approved_automation_still_cannot_mutate_in_plan_mode() {
        struct Backend;
        impl atomcode_capabilities::tools::automation::AutomationService for Backend {
            fn call(
                &self,
                _: &str,
                _: serde_json::Value,
                _: &std::path::Path,
                _: &tokio_util::sync::CancellationToken,
            ) -> Result<serde_json::Value, String> {
                panic!("plan verdict must not execute automation");
            }
        }
        for tool in atomcode_capabilities::tools::automation::automation_tools(Arc::new(Backend)) {
            let call = ToolCall {
                id: "plan-automation".into(),
                name: tool.name().into(),
                arguments: "{}".into(),
            };
            assert_eq!(
                plan_verdict(false, &call, &tool, grants().as_ref()),
                PlanVerdict::Proceed
            );
            let verdict = plan_verdict(true, &call, &tool, grants().as_ref());
            if tool.read_only_hint() {
                assert_eq!(verdict, PlanVerdict::Proceed);
            } else {
                assert!(
                    matches!(verdict, PlanVerdict::Blocked(_)),
                    "{}: {verdict:?}",
                    call.name
                );
            }
        }
    }

    #[test]
    fn memory_can_be_listed_but_not_changed_in_plan_mode() {
        let dirs = atomcode_capabilities::ProductDirs::new("unused", ".ours");
        let tool: Arc<dyn Tool> = Arc::new(atomcode_capabilities::tools::MemoryTool::new(dirs));
        for (arguments, changes) in [
            (r#"{"action":"list"}"#, false),
            (r#"{"action":"remember","content":"x"}"#, true),
            (r#"{"action":"pin","id":"m-1"}"#, true),
            (r#"{"action":"forget","keyword":"x"}"#, true),
            (
                r#"{"action":"remember","scope":"global","content":"x"}"#,
                true,
            ),
        ] {
            let call = ToolCall {
                id: "plan-memory".into(),
                name: "memory".into(),
                arguments: arguments.into(),
            };
            let verdict = |active| plan_verdict(active, &call, &tool, grants().as_ref());
            assert_eq!(verdict(false), PlanVerdict::Proceed, "{arguments}");
            assert_eq!(
                matches!(verdict(true), PlanVerdict::Blocked(_)),
                changes,
                "{arguments}"
            );
        }
    }

    #[tokio::test]
    async fn blocks_risky_only_when_active() {
        let flag = Arc::new(AtomicBool::new(false));
        let gate = PlanModeGate::new(flag.clone(), grants());
        let risky: Arc<dyn Tool> = Arc::new(RiskyWriteTool); // always Risky
        let safe: Arc<dyn Tool> = Arc::new(EchoTool); // Safe
        let mut call = ToolCall {
            id: "c".into(),
            name: "risky_write".into(),
            arguments: "{}".into(),
        };

        // Inactive: nothing blocked.
        assert!(!gate.before(&mut call, &risky, &rt()).await.is_deny());

        // Active: Risky blocked, Safe allowed.
        flag.store(true, Ordering::Relaxed);
        assert!(gate.before(&mut call, &risky, &rt()).await.is_deny());
        let mut safe_call = ToolCall {
            id: "c".into(),
            name: "echo".into(),
            arguments: "{}".into(),
        };
        assert!(!gate.before(&mut safe_call, &safe, &rt()).await.is_deny());
    }

    /// A read-only MCP tool (`readOnlyHint: true`) is ALLOWED in plan mode — an external
    /// read-only query can't modify anything, and it's exactly what planning research needs.
    #[tokio::test]
    async fn read_only_mcp_allowed_in_plan_mode() {
        let flag = Arc::new(AtomicBool::new(true));
        let gate = PlanModeGate::new(flag, grants());
        let ro: Arc<dyn Tool> = Arc::new(ReadOnlyMcpTool);
        let mut call = ToolCall {
            id: "c".into(),
            name: "mcp__docs__query".into(),
            arguments: "{}".into(),
        };
        let out = gate.before(&mut call, &ro, &rt()).await;
        assert!(
            !out.is_deny(),
            "read-only MCP must be allowed in plan mode, got {out:?}"
        );
    }

    /// A mutating / unannotated MCP tool is NOT hard-blocked in plan mode — it PROMPTS
    /// (Claude Code parity). With no driver to answer, the prompt times out → deny, but
    /// the deny reason proves it went through the approval path ("not approved"), not the
    /// hard-block path ("blocked").
    #[tokio::test]
    async fn mutating_mcp_prompts_not_hard_blocked_in_plan_mode() {
        let flag = Arc::new(AtomicBool::new(true));
        let gate = PlanModeGate::new(flag, grants());
        let safe: Arc<dyn Tool> = Arc::new(EchoTool); // read_only_hint()==false, mcp__ name
        let mut call = ToolCall {
            id: "c".into(),
            name: "mcp__docs__delete".into(),
            arguments: "{}".into(),
        };
        let out = gate.before(&mut call, &safe, &rt_timeout()).await;
        assert!(out.is_deny(), "un-answered prompt degrades to deny");
        assert!(
            out.deny_reason().unwrap().contains("not approved"),
            "must reach the PROMPT path, not the hard-block path: {:?}",
            out.deny_reason()
        );
    }

    /// The "always allow" grant lives in a store supplied by `CodingParts`, so it
    /// survives a respawn (model-swap / MCP-reload) that rebuilds the gate. Two gates
    /// sharing ONE store model that: a grant seen by the second gate skips the prompt.
    #[tokio::test]
    async fn always_grant_survives_gate_rebuild_via_shared_store() {
        let flag = Arc::new(AtomicBool::new(true));
        let store = grants();
        // First gate records an "always" grant (as the AllowAlways arm would).
        store.grant(&plan_grant_key("mcp__docs__delete", &EchoTool));
        // A freshly-built gate (post-respawn) sharing the SAME store honors it — and
        // short-circuits BEFORE rt.request, so the no-timeout rt() can't hang.
        let gate = PlanModeGate::new(flag, store);
        let safe: Arc<dyn Tool> = Arc::new(EchoTool);
        let mut call = ToolCall {
            id: "c".into(),
            name: "mcp__docs__delete".into(),
            arguments: "{}".into(),
        };
        let out = gate.before(&mut call, &safe, &rt()).await;
        assert!(
            matches!(out, BeforeOutcome::Allow { .. }),
            "shared grant must skip the prompt after a respawn, got {out:?}"
        );
    }

    #[tokio::test]
    async fn reminder_tail_only_when_active_prefix_unchanged() {
        let flag = Arc::new(AtomicBool::new(false));
        let hook = PlanModeReminderHook::new(flag.clone());
        let mut msgs = vec![Message::system("sys"), Message::user("hi")];
        let before = msgs.clone();

        // Build mode: nothing injected — the last user turn stays clean + cacheable.
        hook.pre_request(&mut msgs, &TurnCtx::default()).await;
        assert_eq!(msgs, before, "build mode must not inject a plan reminder");

        // Plan mode: exactly one ephemeral tail; the cached prefix is byte-identical.
        flag.store(true, Ordering::Relaxed);
        hook.pre_request(&mut msgs, &TurnCtx::default()).await;
        assert_eq!(msgs.len(), 3, "exactly one reminder tail appended");
        assert_eq!(
            msgs[..2],
            before[..],
            "the cached prefix must be byte-identical"
        );
        assert!(msgs[2].synthetic, "runtime reminders must carry provenance");
        assert!(
            msgs[2].text.contains("PLAN MODE"),
            "tail carries the plan reminder: {:?}",
            msgs[2].text
        );
        assert!(
            msgs[2].text.to_lowercase().contains("stop"),
            "must tell the model to STOP after planning"
        );
    }
}
