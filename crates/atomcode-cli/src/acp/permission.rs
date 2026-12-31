//! Approval round-trip: maps kernel `AgentEvent::Request { kind: "approval" }`
//! to ACP `session/request_permission` and feeds the chosen option back as
//! `AgentCommand::Respond`.
//!
//! The wire shapes are read from
//! `atomcode_capabilities::tools::approval::{ApprovalRequest, ApprovalResponse}`.
//! Payload fields: `call_id: String`, `tool: String`, `args: String`.
//! Response JSON: `{"decision": "allow"|"allow_always"|"deny", "remember": bool}`.
//!
//! This module only needs to PRODUCE the response JSON and READ the request
//! payload — both shapes are matched exactly as the kernel's
//! `PermissionDecision::from_value` parses them.

use agent_client_protocol::schema::v1::{
    PermissionOption, PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
    SessionId, ToolCallId, ToolCallUpdate,
};
use agent_client_protocol::schema::v2::{
    PermissionOption as V2PermissionOption, PermissionOptionKind as V2PermissionOptionKind,
    RequestPermissionOutcome as V2RequestPermissionOutcome,
    RequestPermissionRequest as V2RequestPermissionRequest, RequestPermissionSubject,
    SessionId as V2SessionId, ToolCallPermissionSubject,
};
use agent_client_protocol::{Client, ConnectionTo};
use atomcode_config::i18n::{t, Msg};
use atomcode_i18n::screen;
use atomcode_kernel::event::AgentCommand;
use tokio::sync::mpsc;

pub(super) fn approval_display<'a>(
    payload: &'a serde_json::Value,
    cwd: Option<&std::path::Path>,
) -> (&'a str, super::tool_display::ToolDisplay) {
    let field = |key| payload.get(key).and_then(serde_json::Value::as_str);
    (
        field("call_id").unwrap_or_default(),
        super::tool_display::ToolDisplay::from_arguments(
            field("tool").unwrap_or("unknown"),
            field("args").unwrap_or_default(),
            cwd,
        ),
    )
}

fn approval_preview(
    payload: &serde_json::Value,
    display: &super::tool_display::ToolDisplay,
) -> Option<String> {
    let name = payload.get("tool")?.as_str()?;
    super::tool_display::proposed_edit(name, display.raw_input.as_ref())
}

/// The three standard permission options, each with a stable `option_id` string
/// that `outcome_to_decision` maps back to the kernel's decision JSON.
///
/// There is deliberately NO "always reject" option: the kernel's
/// `PermissionDecision` has no deny-remember variant (only
/// allow / allow-always / deny), so a `reject_always` label would promise
/// persistence the kernel cannot deliver and the same call would prompt again
/// on the next turn.
pub fn permission_options(once: bool) -> Vec<PermissionOption> {
    let mut options = vec![
        PermissionOption::new(
            "allow_once",
            t(Msg::AcpAllowOnce),
            PermissionOptionKind::AllowOnce,
        ),
        PermissionOption::new(
            "allow_always",
            screen::t(screen::Msg::AskAlwaysAllow),
            PermissionOptionKind::AllowAlways,
        ),
        PermissionOption::new(
            "reject_once",
            t(Msg::AcpRejectOnce),
            PermissionOptionKind::RejectOnce,
        ),
    ];
    if once {
        options.retain(|opt| opt.option_id.0.as_ref() != "allow_always");
    }
    options
}

/// The v2 schema's `PermissionOption` type — same three option ids as the v1
/// set, but the v2 types are distinct (per the protocol version's own schema;
/// the v2 `PermissionOptionKind` additionally carries a `RejectAlways` variant
/// the kernel cannot honour — deliberately not offered, mirroring the v1
/// rationale in [`permission_options`]).
pub fn v2_permission_options(once: bool) -> Vec<V2PermissionOption> {
    let mut options = vec![
        V2PermissionOption::new(
            "allow_once",
            t(Msg::AcpAllowOnce),
            V2PermissionOptionKind::AllowOnce,
        ),
        V2PermissionOption::new(
            "allow_always",
            screen::t(screen::Msg::AskAlwaysAllow),
            V2PermissionOptionKind::AllowAlways,
        ),
        V2PermissionOption::new(
            "reject_once",
            t(Msg::AcpRejectOnce),
            V2PermissionOptionKind::RejectOnce,
        ),
    ];
    if once {
        options.retain(|opt| opt.option_id.0.as_ref() != "allow_always");
    }
    options
}

/// Map an ACP option_id to the kernel's `ApprovalResponse` JSON.
///
/// `allow_once`   → `{"decision":"allow"}`
/// `allow_always` → `{"decision":"allow","remember":true}`
/// anything else  → `{"decision":"deny"}` (fail closed — covers `reject_once`,
///                  cancelled outcomes, and unknown ids)
pub fn outcome_to_decision(option_id: &str) -> serde_json::Value {
    match option_id {
        "allow_once" => serde_json::json!({"decision": "allow"}),
        "allow_always" => serde_json::json!({"decision": "allow", "remember": true}),
        _ => serde_json::json!({"decision": "deny"}),
    }
}

/// Handle a kernel approval round-trip.
///
/// Called by the session event reader when the kernel emits
/// `AgentEvent::Request { kind: "approval", payload }`.
///
/// 1. Extracts `tool` and `call_id` from the payload.
/// 2. Sends `session/request_permission` to the ACP client via `cx`.
/// 3. Maps the client's chosen option_id back to the kernel's `ApprovalResponse` JSON.
/// 4. Answers the kernel with `AgentCommand::Respond { id: req_id, value: decision }`.
///
/// `Cancelled` outcome (and any unrecognised option) → deny (fail closed).
pub async fn handle_approval(
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
    commands: &mpsc::UnboundedSender<AgentCommand>,
    req_id: u64,
    payload: serde_json::Value,
    cwd: Option<&std::path::Path>,
) -> Result<(), agent_client_protocol::Error> {
    let (id, display) = approval_display(&payload, cwd);
    let preview = approval_preview(&payload, &display);
    let mut fields = super::translate::permission_fields(display);
    if let Some(preview) = preview {
        fields = fields.content(super::translate::tool_result_contents(&preview, &[]));
    }
    let tc = ToolCallUpdate::new(ToolCallId::new(id.to_owned()), fields);

    // The `session/request_permission` round-trip must NEVER propagate its error:
    // this runs inside the spawned prompt turn, and returning `Err` there tears the
    // WHOLE ACP connection down (server exits, the Zed thread is wiped). A round-trip
    // failure — the client cancelled/ESC'd the prompt, sent an unexpected message, or
    // hit a transient error — is a single-call event, not a reason to kill the session.
    // On ANY failure, fail closed (deny) so the kernel still gets a decision and unparks
    // (otherwise it reports "no decision received … internal channel failure"), and the
    // turn continues. eprintln goes to stderr (the ACP log channel; stdout is JSON-RPC).
    let decision = match cx
        .send_request(RequestPermissionRequest::new(
            session_id.clone(),
            tc,
            permission_options(payload["requires_explicit_approval"] == true),
        ))
        .block_task()
        .await
    {
        Ok(resp) => match resp.outcome {
            RequestPermissionOutcome::Selected(sel) => {
                outcome_to_decision(sel.option_id.0.as_ref())
            }
            // Cancelled or any future non-exhaustive variant → fail closed.
            _ => serde_json::json!({"decision": "deny"}),
        },
        Err(e) => {
            eprintln!("acp: request_permission round-trip failed ({e}); denying this call");
            serde_json::json!({"decision": "deny"})
        }
    };

    let _ = commands.send(AgentCommand::Respond {
        id: req_id,
        value: decision,
    });
    Ok(())
}

/// Handle a kernel approval round-trip with the **v2** `session/request_permission`
/// wire shape.
///
/// The v2 draft defines its own `RequestPermissionRequest` (required `title`,
/// optional `description`/`subject`) distinct from the v1 shape; this v2 handler
/// sends the tool display title and a `ToolCallPermissionSubject` so v2-native
/// clients get the request in the shape their schema expects. The v1 chain's
/// [`handle_approval`] is untouched.
///
/// Fail-closed semantics are identical to the v1 path: the round-trip must NEVER
/// propagate its error (it runs inside the spawned prompt turn — returning `Err`
/// tears the whole ACP connection down). On ANY failure — client cancelled,
/// unexpected response, or a transport error — the kernel is answered with
/// `{"decision":"deny"}` and the turn continues.
pub async fn handle_approval_v2(
    cx: &ConnectionTo<Client>,
    session_id: &V2SessionId,
    commands: &mpsc::UnboundedSender<AgentCommand>,
    req_id: u64,
    payload: serde_json::Value,
    cwd: Option<&std::path::Path>,
) -> Result<(), agent_client_protocol::Error> {
    let (id, display) = approval_display(&payload, cwd);
    let title = display.title.clone();
    let preview = approval_preview(&payload, &display);
    let mut update = super::v2::tool_update(id, display);
    if let Some(preview) = preview {
        update = update.content(super::v2::tool_result_contents(&preview, &[]));
    }
    let subject =
        RequestPermissionSubject::ToolCall(Box::new(ToolCallPermissionSubject::new(update)));
    let request = V2RequestPermissionRequest::new(
        session_id.clone(),
        title,
        v2_permission_options(payload["requires_explicit_approval"] == true),
    )
    .subject(subject);

    let decision = match cx.send_request(request).block_task().await {
        Ok(resp) => match resp.outcome {
            V2RequestPermissionOutcome::Selected(sel) => {
                outcome_to_decision(sel.option_id.0.as_ref())
            }
            // Cancelled or any future non-exhaustive variant → fail closed.
            _ => serde_json::json!({"decision": "deny"}),
        },
        Err(e) => {
            eprintln!("acp: v2 request_permission round-trip failed ({e}); denying this call");
            serde_json::json!({"decision": "deny"})
        }
    };

    let _ = commands.send(AgentCommand::Respond {
        id: req_id,
        value: decision,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_mapping_is_fail_closed() {
        assert_eq!(
            outcome_to_decision("allow_once"),
            serde_json::json!({"decision":"allow"})
        );
        assert_eq!(
            outcome_to_decision("allow_always"),
            serde_json::json!({"decision":"allow","remember":true})
        );
        assert_eq!(
            outcome_to_decision("reject_once"),
            serde_json::json!({"decision":"deny"})
        );
        assert_eq!(
            outcome_to_decision("anything_else"),
            serde_json::json!({"decision":"deny"})
        );
    }

    #[test]
    fn three_options_offered_without_always_reject() {
        assert_eq!(permission_options(true).len(), 2);
        let opts = permission_options(false);
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[0].option_id.0.as_ref(), "allow_once");
        assert_eq!(opts[1].option_id.0.as_ref(), "allow_always");
        assert_eq!(opts[2].option_id.0.as_ref(), "reject_once");
        // The kernel cannot remember a rejection, so "always reject" must not
        // be offered (it would prompt again on the next identical call).
        assert!(opts
            .iter()
            .all(|o| o.option_id.0.as_ref() != "reject_always"));
    }

    #[test]
    fn v2_options_offer_same_three_ids_with_v2_kinds() {
        assert_eq!(v2_permission_options(true).len(), 2);
        let opts = v2_permission_options(false);
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[0].option_id.0.as_ref(), "allow_once");
        assert_eq!(opts[1].option_id.0.as_ref(), "allow_always");
        assert_eq!(opts[2].option_id.0.as_ref(), "reject_once");
        // The v2 kind enum has a RejectAlways variant the kernel cannot
        // honour — it must NOT be offered, mirroring the v1 rationale.
        assert!(opts
            .iter()
            .all(|o| o.option_id.0.as_ref() != "reject_always"));
        // Kinds must serialize to the v2 wire names (snake_case, same as v1).
        let kinds: Vec<String> = opts
            .iter()
            .map(|o| {
                serde_json::to_value(&o.kind)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(kinds, vec!["allow_once", "allow_always", "reject_once"]);
    }

    #[test]
    fn v2_selected_option_feeds_same_decision_mapping() {
        // The v2 response's `SelectedPermissionOutcome` carries the same
        // `option_id` the v1 path maps — the shared `outcome_to_decision`
        // must produce the same kernel JSON for v2 selections.
        assert_eq!(
            outcome_to_decision("allow_once"),
            serde_json::json!({"decision":"allow"})
        );
        assert_eq!(
            outcome_to_decision("allow_always"),
            serde_json::json!({"decision":"allow","remember":true})
        );
    }
}
