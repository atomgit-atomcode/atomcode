use agent_client_protocol::schema::v1::{
    ContentBlock, ContentChunk, ImageContent as AcpImageContent, MessageId, SessionUpdate,
    TextContent, ToolCall as AcpToolCall, ToolCallId, ToolCallStatus, ToolCallUpdate,
    ToolCallUpdateFields, ToolKind, UsageUpdate,
};
use atomcode_config::i18n::{t, Msg};
use atomcode_kernel::event::AgentEvent;
use atomcode_kernel::message::CompactTrigger;
use serde_json::{json, Map, Value};

use super::tool_display::{Kind, ToolDisplay};

fn kind_on_wire(kind: Kind) -> ToolKind {
    match kind {
        Kind::Read => ToolKind::Read,
        Kind::Edit => ToolKind::Edit,
        Kind::Delete => ToolKind::Delete,
        Kind::Move => ToolKind::Move,
        Kind::Search => ToolKind::Search,
        Kind::Execute => ToolKind::Execute,
        Kind::Think => ToolKind::Think,
        Kind::Fetch => ToolKind::Fetch,
        Kind::Other => ToolKind::Other,
    }
}

fn tool_locations(
    display: &ToolDisplay,
) -> Vec<agent_client_protocol::schema::v1::ToolCallLocation> {
    use agent_client_protocol::schema::v1::ToolCallLocation;
    display
        .locations
        .iter()
        .map(|location| ToolCallLocation::new(location.path.clone()).line(location.line))
        .collect()
}

pub(super) fn tool_call(id: &str, display: ToolDisplay, status: ToolCallStatus) -> AcpToolCall {
    let locations = tool_locations(&display);
    AcpToolCall::new(ToolCallId::new(id.to_owned()), display.title)
        .kind(kind_on_wire(display.kind))
        .locations(locations)
        .status(status)
        .raw_input(display.raw_input)
}

pub(super) fn permission_fields(display: ToolDisplay) -> ToolCallUpdateFields {
    let locations = tool_locations(&display);
    ToolCallUpdateFields::new()
        .title(display.title)
        .kind(kind_on_wire(display.kind))
        .locations((!locations.is_empty()).then_some(locations))
        .raw_input(display.raw_input)
}

/// Preserve native tool output for both live delivery and historical replay.
pub(crate) fn tool_result_contents(
    text: &str,
    images: &[atomcode_kernel::message::ImageContent],
) -> Vec<ToolCallContent> {
    let mut content: Vec<ToolCallContent> = vec![text.to_owned().into()];
    content.extend(images.iter().map(|image| {
        ContentBlock::Image(AcpImageContent::new(
            image.data.clone(),
            image.media_type.clone(),
        ))
        .into()
    }));
    content
}

/// Translate one kernel event to an optional v1 `session/update`.
///
/// `message_id` (v1-optional, per the protocol) is stamped onto message and
/// thought chunks: chunks sharing one id belong to the same message, a changed
/// id starts a new one. The caller allocates one id per LLM output round and
/// advances it at every kernel `Usage` event (see
/// [`crate::acp::dispatch::run_prompt_turn`]), so one model response's stream
/// is one message — the same convention the v2 chain already uses.
pub fn event_to_update(ev: &AgentEvent, message_id: Option<&str>) -> Option<SessionUpdate> {
    event_to_update_at(ev, message_id, None)
}

/// ACP has no dedicated compaction update. Attach its facts to a thought chunk
/// so clients can react to the lifecycle without parsing the display text.
pub(super) fn compaction_notice(ev: &AgentEvent) -> Option<(String, Map<String, Value>)> {
    let (trigger, text, mut facts) = match ev {
        AgentEvent::CompactionStarted { trigger } => (
            trigger,
            if matches!(trigger, CompactTrigger::Manual { .. }) {
                t(Msg::AcpCompactingRequested).into_owned()
            } else {
                t(Msg::AcpCompacting).into_owned()
            },
            json!({"phase": "started"}),
        ),
        AgentEvent::Compacted {
            trigger,
            removed,
            bytes_before,
            bytes_after,
            committed,
            ..
        } => (
            trigger,
            if *committed {
                t(Msg::AcpCompacted {
                    removed: &removed.to_string(),
                    before: &bytes_before.to_string(),
                    after: &bytes_after.to_string(),
                })
                .into_owned()
            } else {
                t(Msg::AcpCompactNoChange).into_owned()
            },
            json!({
                "phase": "finished",
                "committed": committed,
                "removed": removed,
                "bytesBefore": bytes_before,
                "bytesAfter": bytes_after,
            }),
        ),
        AgentEvent::CompactionFailed { trigger, error } if error.is_stopped() => (
            trigger,
            t(Msg::AcpCompactionStopped).into_owned(),
            json!({"phase": "failed", "committed": false, "stopped": true}),
        ),
        AgentEvent::CompactionFailed { trigger, .. } => (
            trigger,
            t(Msg::AcpCompactionFailed).into_owned(),
            json!({"phase": "failed", "committed": false}),
        ),
        _ => return None,
    };
    facts["trigger"] = json!(match trigger {
        CompactTrigger::Auto { .. } => "auto",
        CompactTrigger::Manual { .. } => "manual",
        CompactTrigger::Overflow { .. } => "overflow",
    });
    Some((
        text,
        Map::from_iter([("atomcode.compaction".into(), facts)]),
    ))
}

/// Per-call statistics. A zero cached count also represents missing provider
/// data, and context occupancy can outlive the call that measured it.
pub(super) fn usage_meta(
    tokens: atomcode_kernel::stream::TokenUsage,
) -> Option<Map<String, Value>> {
    if tokens.cached == 0 || tokens.cached > tokens.prompt {
        return None;
    }
    Some(Map::from_iter([(
        "atomcode.usage".into(),
        json!({
            "promptTokens": tokens.prompt,
            "cachedTokens": tokens.cached,
            "cacheHitRate": f64::from(tokens.cached) / f64::from(tokens.prompt),
        }),
    )]))
}

pub(super) fn event_to_update_at(
    ev: &AgentEvent,
    message_id: Option<&str>,
    cwd: Option<&std::path::Path>,
) -> Option<SessionUpdate> {
    let msg = message_id.map(MessageId::new);
    if let Some((text, meta)) = compaction_notice(ev) {
        return Some(SessionUpdate::AgentThoughtChunk(
            ContentChunk::new(ContentBlock::Text(TextContent::new(text)))
                .message_id(msg)
                .meta(meta),
        ));
    }
    match ev {
        AgentEvent::TextDelta(s) => Some(SessionUpdate::AgentMessageChunk(
            ContentChunk::new(ContentBlock::Text(TextContent::new(s.clone())))
                .message_id(msg.clone()),
        )),
        // What a catalog command answered, said the way the model's own words
        // are said: the client typed a slash command and gets text back in the
        // channel it would have got a reply in.
        AgentEvent::Invoked { output, .. } if !output.is_empty() => {
            Some(SessionUpdate::AgentMessageChunk(
                ContentChunk::new(ContentBlock::Text(TextContent::new(output.clone())))
                    .message_id(msg.clone()),
            ))
        }
        AgentEvent::Reasoning(s) => Some(SessionUpdate::AgentThoughtChunk(
            ContentChunk::new(ContentBlock::Text(TextContent::new(s.clone())))
                .message_id(msg.clone()),
        )),
        AgentEvent::ToolStarted { call } => Some(SessionUpdate::ToolCall(tool_call(
            &call.id,
            ToolDisplay::from_arguments(&call.name, &call.arguments, cwd),
            ToolCallStatus::InProgress,
        ))),
        AgentEvent::ToolProgress { call_id, message } => {
            Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                ToolCallId::new(call_id.clone()),
                ToolCallUpdateFields::new().content(tool_result_contents(message, &[])),
            )))
        }
        AgentEvent::ToolResult { result } => Some(tool_result_update(result, Vec::new(), true)),
        AgentEvent::PolicyIntervention { .. } => Some(SessionUpdate::AgentMessageChunk(
            ContentChunk::new(ContentBlock::Text(TextContent::new(
                t(Msg::AcpCredentialBlocked).to_string(),
            )))
            .message_id(msg),
        )),
        // `used` and `size` are the protocol-required, non-null token counts.
        // `cost` (optional) is deliberately NOT populated: the kernel
        // `MessageMeta` carries token usage but no price, and there is no
        // pricing table on this path — fabricating a currency amount would be
        // misleading. See `commands.rs::usage_text` ("cost requires a pricing
        // table") for the same stance on the text side.
        AgentEvent::Usage(meta) => Some(SessionUpdate::UsageUpdate(
            UsageUpdate::new(u64::from(meta.used_tokens), u64::from(meta.ctx_window))
                .meta(usage_meta(meta.tokens)),
        )),
        _ => None,
    }
}

pub(super) fn tool_result_update(
    result: &atomcode_kernel::tool::ToolResult,
    edits: Vec<atomcode_kernel::tool::ToolFileEdit>,
    announced: bool,
) -> SessionUpdate {
    use agent_client_protocol::schema::v1::Diff;

    let mut content = tool_result_contents(&result.content, &result.images);
    if !result.is_error {
        content.extend(edits.into_iter().map(|edit| {
            Diff::new(edit.path, edit.after)
                .old_text(edit.before)
                .into()
        }));
    }
    let status = if result.is_error {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    };
    let id = ToolCallId::new(result.call_id.clone());
    if !announced {
        // Policy or catalog lookup can return a result before dispatch. A v1
        // update needs a record on the client, even for a call that never ran.
        return SessionUpdate::ToolCall(
            AcpToolCall::new(id, t(Msg::AcpToolCall))
                .status(status)
                .content(content),
        );
    }
    SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        id,
        ToolCallUpdateFields::new().status(status).content(content),
    ))
}

use agent_client_protocol::schema::v1::StopReason as AcpStop;
use agent_client_protocol::schema::v1::ToolCallContent;
use atomcode_kernel::event::StopReason as KStop;

pub fn stop_reason(r: KStop) -> Result<AcpStop, std::borrow::Cow<'static, str>> {
    match r {
        KStop::Stopped => Ok(AcpStop::EndTurn),
        KStop::MaxRounds
        | KStop::MaxContinuations
        | KStop::RepeatLoop
        | KStop::ToolLoopDetected => Ok(AcpStop::MaxTurnRequests),
        KStop::Cancelled => Ok(AcpStop::Cancelled),
        KStop::PromptRejected | KStop::PolicyDenied => Ok(AcpStop::Refusal),
        KStop::ProviderError => Err(t(Msg::AcpStopProvider)),
        KStop::InternalError => Err(t(Msg::AcpStopInternal)),
        KStop::Timeout => Err(t(Msg::AcpStopTimeout)),
        _ => Err(t(Msg::AcpStopOther)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::event::AgentEvent;

    fn tag(u: &agent_client_protocol::schema::v1::SessionUpdate) -> String {
        serde_json::to_value(u).unwrap()["sessionUpdate"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn text_delta_maps_to_agent_message_chunk() {
        let u = event_to_update(&AgentEvent::TextDelta("hi".into()), None).unwrap();
        assert_eq!(tag(&u), "agent_message_chunk");
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["content"]["text"], "hi");
    }

    #[test]
    fn message_id_is_stamped_on_message_and_thought_chunks() {
        let u = event_to_update(&AgentEvent::TextDelta("hi".into()), Some("m1")).unwrap();
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["messageId"], "m1");
        assert_eq!(v["sessionUpdate"], "agent_message_chunk");

        let u = event_to_update(&AgentEvent::Reasoning("why".into()), Some("m1")).unwrap();
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["messageId"], "m1");
        assert_eq!(v["sessionUpdate"], "agent_thought_chunk");
    }

    #[test]
    fn reasoning_maps_to_agent_thought_chunk() {
        let u = event_to_update(&AgentEvent::Reasoning("why".into()), None).unwrap();
        assert_eq!(tag(&u), "agent_thought_chunk");
    }

    #[test]
    fn usage_without_reliable_cache_counts_keeps_original_wire_shape() {
        for (prompt, cached) in [(0, 0), (100, 0), (0, 10), (100, 101)] {
            let mut meta = atomcode_kernel::message::MessageMeta {
                used_tokens: 4200,
                ctx_window: 200_000,
                ..Default::default()
            };
            meta.tokens.prompt = prompt;
            meta.tokens.cached = cached;
            let update = event_to_update(&AgentEvent::Usage(meta), None).unwrap();
            assert_eq!(
                serde_json::to_value(update).unwrap(),
                json!({
                    "sessionUpdate": "usage_update", "used": 4200, "size": 200_000
                })
            );
        }
    }

    #[test]
    fn usage_maps_to_session_usage_update() {
        let meta = atomcode_kernel::message::MessageMeta {
            tokens: atomcode_kernel::stream::TokenUsage {
                prompt: 100,
                completion: 50,
                cached: 75,
            },
            elapsed_ms: 100,
            reasoning_elapsed_ms: 10,
            ctx_window: 200_000,
            used_tokens: 4_200,
            utilization: 0.02,
            round: 1,
            turn_id: 1,
            request_id: 1,
            provider_response_id: None,
            provider_model: None,
            session_id: None,
            finish_reason: "stop".into(),
        };
        let u = event_to_update(&AgentEvent::Usage(meta), None).unwrap();
        assert_eq!(tag(&u), "usage_update");
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["used"], 4200);
        assert_eq!(v["size"], 200_000);
        assert_eq!(
            v["_meta"]["atomcode.usage"],
            serde_json::json!({
                "promptTokens": 100, "cachedTokens": 75, "cacheHitRate": 0.75
            })
        );
    }

    #[test]
    fn policy_intervention_exposes_safe_recovery_without_secret_material() {
        let event = AgentEvent::PolicyIntervention {
            intervention: atomcode_kernel::event::PolicyIntervention::credential_shell_blocked(),
        };
        let update = event_to_update(&event, None).expect("policy recovery notice");
        let value = serde_json::to_value(update).unwrap();
        let text = value["content"]["text"].as_str().unwrap();
        assert!(text.contains("另一个终端"));
        assert!(text.contains("跳过"));
        assert!(!text.contains("TOKEN="));
    }

    #[test]
    fn tool_started_maps_to_tool_call_with_kind() {
        use atomcode_kernel::tool::ToolCall;
        let call = ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let u = event_to_update(&AgentEvent::ToolStarted { call }, None).unwrap();
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["sessionUpdate"], "tool_call");
        assert_eq!(v["toolCallId"], "c1");
        assert_eq!(v["kind"], "execute");
    }

    #[test]
    fn replay_tool_images_match_live_wire_content() {
        let images = vec![atomcode_kernel::message::ImageContent {
            data: "IMAGE".into(),
            media_type: "image/png".into(),
        }];
        let entries = vec![crate::acp::replay::ReplayEntry::ToolCall {
            id: "image-call".into(),
            name: "browser_take_screenshot".into(),
            arguments: "{}".into(),
            result: Some(crate::acp::replay::ReplayToolResult {
                content: "captured".into(),
                is_error: false,
                images: images.clone(),
            }),
        }];
        let updates = crate::acp::dispatch::replay_entries_to_v1_updates(
            &entries,
            &std::sync::atomic::AtomicU64::new(0),
        );
        let replay = serde_json::to_value(updates.last().unwrap()).unwrap();
        let event = AgentEvent::ToolResult {
            result: atomcode_kernel::tool::ToolResult {
                call_id: "image-call".into(),
                content: "captured".into(),
                is_error: false,
                images,
            },
        };
        let live = serde_json::to_value(event_to_update(&event, None).unwrap()).unwrap();
        assert_eq!(replay["content"], live["content"]);
        assert_eq!(replay["content"].as_array().unwrap().len(), 2);
        assert_eq!(replay["content"][1]["content"]["data"], "IMAGE");
    }

    #[test]
    fn tool_result_images_preserve_order_bytes_mime_and_error_status() {
        let event = AgentEvent::ToolResult {
            result: atomcode_kernel::tool::ToolResult {
                call_id: "image-call".into(),
                content: "captured".into(),
                is_error: true,
                images: vec![
                    atomcode_kernel::message::ImageContent {
                        data: "FIRST".into(),
                        media_type: "image/png".into(),
                    },
                    atomcode_kernel::message::ImageContent {
                        data: "SECOND".into(),
                        media_type: "image/jpeg".into(),
                    },
                ],
            },
        };
        let value = serde_json::to_value(event_to_update(&event, None).unwrap()).unwrap();
        assert_eq!(value["toolCallId"], "image-call");
        assert_eq!(value["status"], "failed");
        let blocks = value["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0]["content"]["text"], "captured");
        assert_eq!(blocks[1]["content"]["type"], "image");
        assert_eq!(blocks[1]["content"]["data"], "FIRST");
        assert_eq!(blocks[1]["content"]["mimeType"], "image/png");
        assert_eq!(blocks[2]["content"]["data"], "SECOND");
        assert_eq!(blocks[2]["content"]["mimeType"], "image/jpeg");
    }

    #[test]
    fn tool_result_maps_to_update_with_status() {
        use atomcode_kernel::tool::ToolResult;
        let result = ToolResult {
            call_id: "c1".into(),
            content: "ok".into(),
            is_error: false,
            images: vec![],
        };
        let u = event_to_update(&AgentEvent::ToolResult { result }, None).unwrap();
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["sessionUpdate"], "tool_call_update");
        assert_eq!(v["toolCallId"], "c1");
        assert_eq!(v["status"], "completed");
    }

    #[test]
    fn tool_kind_inference() {
        use agent_client_protocol::schema::v1::ToolKind;
        let tool_kind = |name| kind_on_wire(ToolDisplay::from_arguments(name, "", None).kind);
        assert_eq!(tool_kind("read_file"), ToolKind::Read);
        assert_eq!(tool_kind("edit_file"), ToolKind::Edit);
        assert_eq!(tool_kind("bash"), ToolKind::Execute);
        assert_eq!(tool_kind("grep"), ToolKind::Search);
        assert_eq!(tool_kind("web_fetch"), ToolKind::Fetch);
        assert_eq!(tool_kind("todowrite"), ToolKind::Think);
        assert_eq!(
            tool_kind("mcp__browser__terminal_information"),
            ToolKind::Other
        );
        assert_eq!(tool_kind("totally_unknown"), ToolKind::Other);
    }

    #[test]
    fn stop_reason_mapping() {
        use agent_client_protocol::schema::v1::StopReason as Acp;
        use atomcode_kernel::event::StopReason as K;
        assert_eq!(stop_reason(K::Stopped).unwrap(), Acp::EndTurn);
        assert_eq!(stop_reason(K::InternalError), Err(t(Msg::AcpStopInternal)));
        assert_eq!(stop_reason(K::MaxRounds).unwrap(), Acp::MaxTurnRequests);
        assert_eq!(
            stop_reason(K::MaxContinuations).unwrap(),
            Acp::MaxTurnRequests
        );
        assert_eq!(
            stop_reason(K::ToolLoopDetected).unwrap(),
            Acp::MaxTurnRequests
        );
        assert_eq!(stop_reason(K::RepeatLoop).unwrap(), Acp::MaxTurnRequests);
        assert_eq!(stop_reason(K::Cancelled).unwrap(), Acp::Cancelled);
        assert_eq!(stop_reason(K::PromptRejected).unwrap(), Acp::Refusal);
        assert_eq!(stop_reason(K::PolicyDenied).unwrap(), Acp::Refusal);
        assert!(stop_reason(K::ProviderError).is_err());
        assert!(stop_reason(K::Timeout).is_err());
    }
}
