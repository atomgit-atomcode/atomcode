use agent_client_protocol::schema::v1::{
    ContentBlock, ContentChunk, ImageContent as AcpImageContent, MessageId, SessionUpdate,
    TextContent, ToolCall as AcpToolCall, ToolCallId, ToolCallStatus, ToolCallUpdate,
    ToolCallUpdateFields, ToolKind, UsageUpdate,
};
use atomcode_kernel::event::AgentEvent;
use atomcode_kernel::message::CompactTrigger;

const POLICY_INTERVENTION_NOTICE: &str =
    "Credential protection blocked an unsafe shell operation. Complete the authenticated step in a separate terminal and then ask AtomCode to continue, skip the blocked step, or end the task. Do not paste credentials into chat.";

pub(crate) const COMPACTION_META_KEY: &str = "atomcode.compaction";

/// Whether this `code` marks the end of a compaction attempt the runtime could
/// not finish (it was reconfigured, shut down or found unavailable).
///
/// `CompactionCompletion::Interrupted` is not a `CompactionFailed`: the kernel
/// never came back with a result, so nothing was checkpointed and nothing was
/// lost. It is still the fact that ends the attempt — the ACP `/compact` wait
/// keys on it, and it reaches the client as `phase: interrupted` — and it is a
/// code rather than the notice's prose so neither side depends on one
/// language's wording.
pub(crate) fn is_compaction_interruption(code: Option<&str>) -> bool {
    code == Some(crate::host::COMPACTION_INTERRUPTED_CODE)
}

/// Human-readable label for a compaction trigger, appended to the notice text.
fn trigger_label(trigger: &CompactTrigger) -> String {
    match trigger {
        CompactTrigger::Auto { .. } => "auto".to_string(),
        CompactTrigger::Manual { focus: Some(focus) } if !focus.is_empty() => {
            format!("manual: {focus}")
        }
        CompactTrigger::Manual { .. } => "manual".to_string(),
        CompactTrigger::Overflow { attempt } => format!("overflow recovery attempt {attempt}"),
    }
}

/// Whether this compaction is one a person asked for.
///
/// Only those get a sentence the client shows as conversation. An `Auto` or
/// `Overflow` attempt is the kernel's own housekeeping: the daemon keeps it on
/// its live view and the TUI keeps it on a progress line, never in the
/// transcript. An ACP `agent_message_chunk` *is* the transcript — it lands in
/// the middle of whatever the model is answering — so those attempts stay off
/// the wire, exactly as they stay off the screen. Their effect remains
/// observable: the `usage_update` that follows reports the smaller context.
///
/// This covers the silent case without a second rule: an `Auto` compaction that
/// only stubbed stale tool output (`removed == 0`, the kernel's
/// `CompactionOutcome::is_silent_auto_tool_fold`) would otherwise repeat
/// "Compacted conversation (auto): … 0 messages removed." once per fold, in the
/// middle of a long turn. Being `Auto`, it is dropped like every other
/// background attempt — the discriminator is the trigger a person did not
/// choose, never the removal count, so a manual `/compact` that removed nothing
/// still gets its "Nothing to compact (manual)" sentence.
///
/// It is also what tells one compaction exchange from another: the `/compact`
/// wait ends only on a compaction it opened (`commands::compaction_end`), so a
/// background attempt finishing while that wait is in flight cannot be taken
/// for its answer.
pub(crate) fn is_manual_compaction(trigger: &CompactTrigger) -> bool {
    matches!(trigger, CompactTrigger::Manual { .. })
}

/// The trigger a compaction fact names, or `None` for anything else (including
/// the interruption `Error`, which carries no trigger because nothing about the
/// compaction reached the kernel to put one there).
fn compaction_trigger(ev: &AgentEvent) -> Option<&CompactTrigger> {
    match ev {
        AgentEvent::CompactionStarted { trigger }
        | AgentEvent::Compacted { trigger, .. }
        | AgentEvent::CompactionFailed { trigger, .. } => Some(trigger),
        _ => None,
    }
}

/// Translate the kernel's compaction lifecycle events into a display notice
/// plus the machine-readable facts a host needs (trigger, sizes, outcome).
///
/// The ACP schema has no dedicated `compaction` update variant, so both chains
/// ship the notice as an agent message chunk whose `_meta["atomcode.compaction"]`
/// carries the structured payload. Returning `None` means the event is not a
/// compaction fact the client should show: either it is not a compaction event
/// at all, or it is a background attempt no person asked for (see
/// [`is_manual_compaction`]).
pub(crate) fn compaction_notice(
    ev: &AgentEvent,
) -> Option<(String, serde_json::Map<String, serde_json::Value>)> {
    // A background compaction is not conversation: drop it before building a
    // sentence nobody asked for.
    if let Some(trigger) = compaction_trigger(ev) {
        if !is_manual_compaction(trigger) {
            return None;
        }
    }
    let mut facts = serde_json::Map::new();
    match ev {
        AgentEvent::CompactionStarted { trigger } => {
            facts.insert("phase".into(), "started".into());
            facts.insert(
                "trigger".into(),
                serde_json::to_value(trigger).unwrap_or(serde_json::Value::Null),
            );
            Some((
                format!("Compacting conversation ({})…", trigger_label(trigger)),
                facts,
            ))
        }
        AgentEvent::Compacted {
            diagnostic,
            trigger,
            epoch,
            removed,
            bytes_before,
            bytes_after,
            committed,
            ..
        } => {
            facts.insert("phase".into(), "completed".into());
            facts.insert(
                "trigger".into(),
                serde_json::to_value(trigger).unwrap_or(serde_json::Value::Null),
            );
            facts.insert("epoch".into(), (*epoch).into());
            facts.insert("removed".into(), (*removed).into());
            facts.insert("bytesBefore".into(), (*bytes_before).into());
            facts.insert("bytesAfter".into(), (*bytes_after).into());
            facts.insert("committed".into(), (*committed).into());
            if let Some(diagnostic) = diagnostic {
                facts.insert("diagnostic".into(), diagnostic.code().into());
            }
            let text = if *committed {
                format!(
                    "Compacted conversation ({}): {} → {} bytes, {} messages removed.",
                    trigger_label(trigger),
                    bytes_before,
                    bytes_after,
                    removed
                )
            } else if let Some(diagnostic) = diagnostic {
                format!(
                    "Compaction skipped ({}): {}; history unchanged at {} bytes.",
                    trigger_label(trigger),
                    diagnostic.code(),
                    bytes_before
                )
            } else {
                format!(
                    "Nothing to compact ({}); history unchanged at {} bytes.",
                    trigger_label(trigger),
                    bytes_before
                )
            };
            Some((text, facts))
        }
        AgentEvent::CompactionFailed { trigger, error } => {
            facts.insert("phase".into(), "failed".into());
            facts.insert(
                "trigger".into(),
                serde_json::to_value(trigger).unwrap_or(serde_json::Value::Null),
            );
            facts.insert("error".into(), error.message().into());
            Some((
                format!(
                    "Compaction failed ({}): {}",
                    trigger_label(trigger),
                    error.message()
                ),
                facts,
            ))
        }
        // The third way a compaction ends, and the one that produced no kernel
        // fact at all: the runtime went away underneath it. Skipped, a client
        // stayed on "Compacting conversation…" forever with no outcome — the
        // hole this whole mapping exists to close.
        AgentEvent::Error { message, code, .. } if is_compaction_interruption(code.as_deref()) => {
            facts.insert("phase".into(), "interrupted".into());
            facts.insert("error".into(), message.clone().into());
            Some((message.clone(), facts))
        }
        _ => None,
    }
}

/// Package one compaction fact as the standalone `agent_message_chunk` the v1
/// chain sends: the sentence for the person plus `_meta["atomcode.compaction"]`
/// for the host.
///
/// No `messageId` on this chain: the notice is not part of whatever model
/// output is streaming, and stamping the turn's id on it would append a
/// non-answer to the answer.
fn compaction_chunk(ev: &AgentEvent) -> Option<SessionUpdate> {
    let (text, facts) = compaction_notice(ev)?;
    let mut meta = serde_json::Map::new();
    meta.insert(COMPACTION_META_KEY.into(), facts.into());
    Some(SessionUpdate::AgentMessageChunk(
        ContentChunk::new(ContentBlock::Text(TextContent::new(text))).meta(meta),
    ))
}

pub fn tool_kind(name: &str) -> ToolKind {
    let n = name.to_ascii_lowercase();
    if n.contains("read") || n.contains("cat") {
        ToolKind::Read
    } else if n.contains("edit")
        || n.contains("write")
        || n.contains("replace")
        || n.contains("apply")
    {
        ToolKind::Edit
    } else if n.contains("delete") || n.contains("rm") {
        ToolKind::Delete
    } else if n.contains("move") || n.contains("mv") || n.contains("rename") {
        ToolKind::Move
    } else if n.contains("grep") || n.contains("search") || n.contains("glob") || n.contains("find")
    {
        ToolKind::Search
    } else if n.contains("fetch") || n.contains("http") || n.contains("web") {
        ToolKind::Fetch
    } else if n.contains("bash") || n.contains("shell") || n.contains("exec") || n.contains("run") {
        ToolKind::Execute
    } else {
        ToolKind::Other
    }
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
    let msg = message_id.map(MessageId::new);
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
        AgentEvent::ToolStarted { call } => Some(SessionUpdate::ToolCall(
            AcpToolCall::new(ToolCallId::new(call.id.clone()), call.name.clone())
                .kind(tool_kind(&call.name))
                .status(ToolCallStatus::InProgress)
                .raw_input(crate::acp::replay::raw_input_from_arguments(
                    &call.arguments,
                )),
        )),
        AgentEvent::ToolResult { result } => {
            let status = if result.is_error {
                ToolCallStatus::Failed
            } else {
                ToolCallStatus::Completed
            };
            // The protocol's `diff` content block (structured old/new text)
            // is NOT emitted here: the kernel `ToolResult` carries only a
            // string `content`, with no structured old/new pair, so there is
            // nothing to map. Edit tools render their changes as text in the
            // result; a true `diff` block needs an event-side structure first
            // (tracked as a later-phase item in the ACP roadmap).
            let fields = ToolCallUpdateFields::new()
                .status(status)
                .content(tool_result_contents(&result.content, &result.images));
            Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                ToolCallId::new(result.call_id.clone()),
                fields,
            )))
        }
        AgentEvent::PolicyIntervention { .. } => Some(SessionUpdate::AgentMessageChunk(
            ContentChunk::new(ContentBlock::Text(TextContent::new(
                POLICY_INTERVENTION_NOTICE.to_string(),
            )))
            .message_id(msg),
        )),
        // `used` and `size` are the protocol-required, non-null token counts.
        // `cost` (optional) is deliberately NOT populated: the kernel
        // `MessageMeta` carries token usage but no price, and there is no
        // pricing table on this path — fabricating a currency amount would be
        // misleading. See `commands.rs::usage_text` ("cost requires a pricing
        // table") for the same stance on the text side.
        AgentEvent::Usage(meta) => Some(SessionUpdate::UsageUpdate(UsageUpdate::new(
            u64::from(meta.used_tokens),
            u64::from(meta.ctx_window),
        ))),
        // Compaction lifecycle facts used to fall through here silently, so a
        // client saw the next `usage_update.used` drop with no explanation. The
        // notice is a standalone chunk (no `messageId`): it must not append to
        // whatever model output is currently streaming. Only compactions a
        // person asked for are said at all — see [`is_manual_compaction`].
        AgentEvent::CompactionStarted { .. }
        | AgentEvent::Compacted { .. }
        | AgentEvent::CompactionFailed { .. } => compaction_chunk(ev),
        // A compaction the runtime could not finish is a fact of the same
        // lifecycle, and the only one that otherwise left the client with a
        // "Compacting…" and no outcome at all.
        AgentEvent::Error { code, .. } if is_compaction_interruption(code.as_deref()) => {
            compaction_chunk(ev)
        }
        _ => None,
    }
}

use agent_client_protocol::schema::v1::StopReason as AcpStop;
use agent_client_protocol::schema::v1::ToolCallContent;
use atomcode_kernel::event::StopReason as KStop;

pub fn stop_reason(r: KStop) -> Result<AcpStop, &'static str> {
    match r {
        KStop::Stopped => Ok(AcpStop::EndTurn),
        KStop::MaxRounds
        | KStop::MaxContinuations
        | KStop::RepeatLoop
        | KStop::ToolLoopDetected => Ok(AcpStop::MaxTurnRequests),
        KStop::Cancelled => Ok(AcpStop::Cancelled),
        KStop::PromptRejected | KStop::PolicyDenied => Ok(AcpStop::Refusal),
        KStop::ProviderError => Err("provider error"),
        KStop::InternalError => Err("internal agent error"),
        KStop::Timeout => Err("turn timed out"),
        _ => Err("turn ended abnormally"),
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
    fn usage_maps_to_session_usage_update() {
        let meta = atomcode_kernel::message::MessageMeta {
            tokens: atomcode_kernel::stream::TokenUsage {
                prompt: 100,
                completion: 50,
                cached: 0,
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
    }

    #[test]
    fn policy_intervention_exposes_safe_recovery_without_secret_material() {
        let event = AgentEvent::PolicyIntervention {
            intervention: atomcode_kernel::event::PolicyIntervention::credential_shell_blocked(),
        };
        let update = event_to_update(&event, None).expect("policy recovery notice");
        let value = serde_json::to_value(update).unwrap();
        let text = value["content"]["text"].as_str().unwrap();
        assert!(text.contains("separate terminal"));
        assert!(text.contains("skip"));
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
        assert_eq!(tool_kind("read_file"), ToolKind::Read);
        assert_eq!(tool_kind("edit_file"), ToolKind::Edit);
        assert_eq!(tool_kind("bash"), ToolKind::Execute);
        assert_eq!(tool_kind("grep"), ToolKind::Search);
        assert_eq!(tool_kind("web_fetch"), ToolKind::Fetch);
        assert_eq!(tool_kind("totally_unknown"), ToolKind::Other);
    }

    fn compaction_meta(u: &agent_client_protocol::schema::v1::SessionUpdate) -> serde_json::Value {
        serde_json::to_value(u).unwrap()["_meta"]["atomcode.compaction"].clone()
    }

    #[test]
    fn compaction_started_forwards_a_notice_with_the_trigger() {
        let event = AgentEvent::CompactionStarted {
            trigger: CompactTrigger::Manual {
                focus: Some("the API notes".into()),
            },
        };
        let u =
            event_to_update(&event, Some("m1")).expect("compaction started must not be dropped");
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["sessionUpdate"], "agent_message_chunk");
        let text = v["content"]["text"].as_str().unwrap();
        assert!(text.contains("Compacting"));
        assert!(text.contains("the API notes"));
        let meta = compaction_meta(&u);
        assert_eq!(meta["phase"], "started");
        assert_eq!(meta["trigger"]["Manual"]["focus"], "the API notes");
    }

    /// A background attempt is the kernel's own housekeeping, not conversation.
    /// The daemon keeps it on its live view and the TUI on a progress line; a
    /// chunk here would land in the middle of whatever the model is answering.
    #[test]
    fn a_background_compaction_stays_off_the_conversation() {
        let auto = AgentEvent::CompactionStarted {
            trigger: CompactTrigger::Auto { utilization: 0.75 },
        };
        assert!(
            event_to_update(&auto, Some("m1")).is_none(),
            "an auto compaction is not a message the client should show"
        );
        let overflow = AgentEvent::Compacted {
            diagnostic: None,
            trigger: CompactTrigger::Overflow { attempt: 2 },
            epoch: 5,
            removed: 2,
            bytes_before: 900,
            bytes_after: 400,
            committed: true,
            snapshot: None,
        };
        assert!(
            event_to_update(&overflow, None).is_none(),
            "an overflow recovery is not a message either"
        );
    }

    /// The silent case named by the kernel's `is_silent_auto_tool_fold`: an
    /// `Auto` fold that stubbed tool output and removed no message. Left on the
    /// wire, a long turn would insert one "0 messages removed" notice per fold
    /// into the client's transcript — twice, once for the start and once for the
    /// outcome. The trigger, not the removal count, is what keeps it off.
    #[test]
    fn a_silent_auto_tool_fold_never_reaches_the_transcript() {
        let started = AgentEvent::CompactionStarted {
            trigger: CompactTrigger::Auto { utilization: 0.8 },
        };
        assert!(event_to_update(&started, Some("m1")).is_none());

        let folded = AgentEvent::Compacted {
            diagnostic: None,
            trigger: CompactTrigger::Auto { utilization: 0.8 },
            epoch: 7,
            removed: 0,
            bytes_before: 1200,
            bytes_after: 900,
            committed: true,
            snapshot: None,
        };
        assert!(
            event_to_update(&folded, Some("m1")).is_none(),
            "a silent tool fold must not become a conversation message"
        );

        let nothing_to_do = AgentEvent::Compacted {
            diagnostic: None,
            trigger: CompactTrigger::Auto { utilization: 0.8 },
            epoch: 7,
            removed: 0,
            bytes_before: 1200,
            bytes_after: 1200,
            committed: false,
            snapshot: None,
        };
        assert!(
            event_to_update(&nothing_to_do, None).is_none(),
            "an uncommitted auto attempt says nothing either"
        );
    }

    /// A manual `/compact` that folded nothing is still a person's exchange and
    /// still gets its sentence: suppressing by `removed == 0` instead of by
    /// trigger would swallow it.
    #[test]
    fn a_manual_compaction_that_removed_nothing_is_still_said() {
        let event = AgentEvent::Compacted {
            diagnostic: None,
            trigger: CompactTrigger::Manual { focus: None },
            epoch: 7,
            removed: 0,
            bytes_before: 1200,
            bytes_after: 1200,
            committed: false,
            snapshot: None,
        };
        let u = event_to_update(&event, None).expect("a manual no-op is a visible outcome");
        let text = serde_json::to_value(&u).unwrap()["content"]["text"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(text.contains("Nothing to compact"));
        assert!(text.contains("manual"));
        assert!(!text.contains("auto"));
    }

    #[test]
    fn compacted_forwards_before_and_after_bytes_with_the_trigger() {
        let event = AgentEvent::Compacted {
            diagnostic: None,
            trigger: CompactTrigger::Manual { focus: None },
            epoch: 3,
            removed: 2,
            bytes_before: 1000,
            bytes_after: 250,
            committed: true,
            snapshot: None,
        };
        let u = event_to_update(&event, None).expect("compacted must not be dropped");
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["sessionUpdate"], "agent_message_chunk");
        let text = v["content"]["text"].as_str().unwrap();
        assert!(text.contains("1000"));
        assert!(text.contains("250"));
        let meta = compaction_meta(&u);
        assert_eq!(meta["phase"], "completed");
        assert_eq!(
            meta["trigger"]["Manual"],
            serde_json::json!({ "focus": null })
        );
        assert_eq!(meta["bytesBefore"], 1000);
        assert_eq!(meta["bytesAfter"], 250);
        assert_eq!(meta["removed"], 2);
        assert_eq!(meta["committed"], true);
    }

    #[test]
    fn compacted_refusal_reports_the_diagnostic() {
        let event = AgentEvent::Compacted {
            diagnostic: Some(atomcode_kernel::message::CompactionDiagnostic::SummaryFailed),
            trigger: CompactTrigger::Manual { focus: None },
            epoch: 3,
            removed: 0,
            bytes_before: 900,
            bytes_after: 900,
            committed: false,
            snapshot: None,
        };
        let u = event_to_update(&event, None).expect("refused compaction must not be dropped");
        let value = serde_json::to_value(&u).unwrap();
        let text = value["content"]["text"].as_str().unwrap();
        assert!(text.contains("summary_failed"));
        let meta = compaction_meta(&u);
        assert_eq!(meta["diagnostic"], "summary_failed");
        assert_eq!(meta["committed"], false);
        assert_eq!(meta["trigger"]["Manual"]["focus"], serde_json::Value::Null);
    }

    #[test]
    fn compaction_failed_forwards_the_error_and_trigger() {
        let event = AgentEvent::CompactionFailed {
            trigger: CompactTrigger::Manual { focus: None },
            error: atomcode_kernel::checkpoint::CompactionCheckpointError::new("disk full"),
        };
        let u = event_to_update(&event, None).expect("compaction failure must not be dropped");
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["sessionUpdate"], "agent_message_chunk");
        assert!(v["content"]["text"].as_str().unwrap().contains("disk full"));
        let meta = compaction_meta(&u);
        assert_eq!(meta["phase"], "failed");
        assert_eq!(meta["error"], "disk full");
        assert_eq!(meta["trigger"]["Manual"]["focus"], serde_json::Value::Null);
    }

    /// The third ending: the runtime went away mid-summary, so the kernel never
    /// answered. Before this mapping the client's last word on the compaction
    /// was "Compacting conversation (…)" — for good.
    #[test]
    fn a_compaction_the_runtime_could_not_finish_is_still_a_visible_outcome() {
        let event = AgentEvent::Error {
            message: "the compaction was interrupted — the context is as long as it was".into(),
            http_status: None,
            code: Some(crate::host::COMPACTION_INTERRUPTED_CODE.into()),
            retryable: None,
            retry_after_secs: None,
            ends_turn: false,
        };
        let u = event_to_update(&event, Some("m1")).expect("interruption must not be dropped");
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["sessionUpdate"], "agent_message_chunk");
        assert!(
            v.get("messageId").is_none(),
            "the notice is not part of the streaming answer: {v}"
        );
        let meta = compaction_meta(&u);
        assert_eq!(meta["phase"], "interrupted");
        assert!(meta["error"].as_str().unwrap().contains("interrupted"));

        // An ordinary host warning is still not a compaction fact — the notice
        // may not swallow every `Error` that crosses the channel.
        let warning = AgentEvent::Error {
            message: "the turn was not written down".into(),
            http_status: None,
            code: None,
            retryable: None,
            retry_after_secs: None,
            ends_turn: false,
        };
        assert!(event_to_update(&warning, Some("m1")).is_none());
    }

    #[test]
    fn stop_reason_mapping() {
        use agent_client_protocol::schema::v1::StopReason as Acp;
        use atomcode_kernel::event::StopReason as K;
        assert_eq!(stop_reason(K::Stopped).unwrap(), Acp::EndTurn);
        assert_eq!(stop_reason(K::InternalError), Err("internal agent error"));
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
