//! Read-only display projection from one native event-log read. Never persisted.
use atomcode_capabilities::session::{SessionManager, SessionResult, TurnRecord};
use atomcode_kernel::session::{LoggedEvent, SessionEvent};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Serialize)]
pub(super) struct TranscriptTurn {
    #[serde(skip_serializing_if = "Option::is_none")]
    file_changes: Option<atomcode_capabilities::session::events::TurnFiles>,
    #[serde(flatten)]
    record: TurnRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    steps: Option<Vec<Step>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    user_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_images: Option<Vec<crate::ImageData>>,
    /// How the turn's last reply opens; the record holds everything it said, joined.
    #[serde(skip)]
    last_reply: Option<String>,
}
#[derive(Serialize)]
struct Step {
    text: String,
    reasoning: String,
    tools: Vec<Tool>,
}
#[derive(Serialize)]
struct Tool {
    id: String,
    name: String,
    args: String,
    result: Option<String>,
    is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dsh_presentation: Option<serde_json::Value>,
}

pub(super) fn load(
    manager: &SessionManager,
    id: &str,
    selected: &[u64],
    call_id: Option<&str>,
    detail: bool,
    include_images: bool,
) -> SessionResult<Vec<TranscriptTurn>> {
    if !manager.is_event_session(id) {
        if call_id.is_some() {
            return Ok(vec![]);
        }
        // Legacy records contain merged text only. Do not invent boundaries.
        return Ok(manager
            .load_transcript_records(id)?
            .into_iter()
            .filter(|r| selected.is_empty() || selected.contains(&r.turn_id))
            .map(|mut record| {
                let shown = crate::MessageInfo::from_kernel(
                    &atomcode_kernel::message::Message::user(&record.user),
                );
                record.user = shown.content;
                TranscriptTurn {
                    file_changes: None,
                    record,
                    steps: None,
                    user_truncated: false,
                    user_images: shown.images,
                    last_reply: None,
                }
            })
            .collect());
    }
    let events = manager.load_events(id)?;
    let matching_turn;
    let selected = if let Some(call_id) = call_id {
        let mut matches = events.iter().filter_map(|entry| match &entry.event {
            SessionEvent::ToolResultLogged {
                turn, call_id: id, ..
            } if id == call_id => Some(*turn),
            _ => None,
        });
        let Some(turn) = matches.next() else {
            return Ok(vec![]);
        };
        if matches.any(|other| other != turn) {
            return Ok(vec![]);
        }
        matching_turn = [turn];
        &matching_turn[..]
    } else {
        selected
    };
    let records = atomcode_capabilities::session::events::turn_records(id, &events);
    let mut changes: HashMap<_, _> = events
        .iter()
        .filter_map(|logged| {
            let turn = logged.event.turn();
            if !selected.is_empty() && !selected.contains(&turn) {
                return None;
            }
            atomcode_capabilities::session::events::TurnFiles::from_event(&logged.event)
                .map(|files| (turn, files))
        })
        .collect();
    let replies: HashMap<_, _> = events
        .iter()
        .filter_map(|logged| match &logged.event {
            SessionEvent::AssistantMessage { turn, text, .. }
            | SessionEvent::PartialReply { turn, text, .. } => {
                (!text.trim().is_empty()).then_some((*turn, text))
            }
            _ => None,
        })
        .collect();
    let (identities, mut shown): (Vec<_>, Vec<_>) =
        project_user_display(&events, selected, include_images)
            .into_iter()
            .map(|(turn, raw, info)| ((turn, raw), info))
            .unzip();
    if include_images {
        let sidecar = std::fs::read(manager.root().join(format!("{id}.images.json")))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<crate::ImageSidecar>(&bytes).ok())
            .unwrap_or_default();
        for ((turn, raw), info) in identities.iter().zip(shown.iter_mut()) {
            if selected.is_empty() || selected.contains(turn) {
                crate::attach_native_display_images(info, manager, id, raw);
            }
        }
        crate::attach_image_sets(&mut shown, sidecar.sets);
    }
    let mut user_display = HashMap::new();
    for (identity, info) in identities.into_iter().zip(shown) {
        user_display.entry(identity).or_insert(info);
    }
    let mut steps = if detail || !selected.is_empty() {
        project_selected_steps(id, &events, selected)
    } else {
        HashMap::new()
    };
    Ok(records
        .into_iter()
        .filter(|r| selected.is_empty() || selected.contains(&r.turn_id))
        .map(|mut record| {
            let shown = user_display
                .remove(&(record.turn_id, record.user.clone()))
                .unwrap_or_else(|| {
                    crate::MessageInfo::from_kernel(&atomcode_kernel::message::Message::user(
                        &record.user,
                    ))
                });
            record.user = shown.content;
            let parts = if detail || !selected.is_empty() {
                Some(steps.remove(&record.turn_id).unwrap_or_default())
            } else {
                None
            };
            TranscriptTurn {
                last_reply: replies.get(&record.turn_id).map(|text| {
                    let mut opening = text.chars().take(161).collect();
                    truncate_preview(&mut opening);
                    opening
                }),
                file_changes: changes.remove(&record.turn_id),
                user_images: if include_images { shown.images } else { None },
                record,
                steps: parts,
                user_truncated: false,
            }
        })
        .collect())
}

/// Replay original user facts, including turns omitted by compaction. Images are
/// display-only and never copied into the model's reconstructed conversation.
fn project_user_display(
    events: &[LoggedEvent],
    selected: &[u64],
    include_images: bool,
) -> Vec<(u64, String, crate::MessageInfo)> {
    events
        .iter()
        .filter_map(|logged| match &logged.event {
            SessionEvent::UserMessage { turn, text, images } => {
                let mut info = crate::MessageInfo::from_kernel(
                    &atomcode_kernel::message::Message::user_with_images(
                        text,
                        if include_images && (selected.is_empty() || selected.contains(turn)) {
                            images.clone()
                        } else {
                            vec![]
                        },
                    ),
                );
                info.source_seq = Some(logged.seq);
                Some((*turn, text.clone(), info))
            }
            _ => None,
        })
        .collect()
}

/// Index-only transport projection: do not send merged tool output or reasoning
/// just to populate the navigation rail. The event log remains authoritative.
pub(super) fn summarize(turns: &mut [TranscriptTurn]) {
    for turn in turns {
        turn.user_images = None;
        turn.user_truncated = truncate_preview(&mut turn.record.user);
        if let Some(reply) = turn.last_reply.take() {
            turn.record.assistant = reply;
        }
        truncate_preview(&mut turn.record.assistant);
        turn.record.reasoning.clear();
        turn.record.tools.clear();
        turn.steps = None;
    }
}

fn truncate_preview(text: &mut String) -> bool {
    if let Some((offset, _)) = text.char_indices().nth(160) {
        text.truncate(offset);
        text.push('…');
        true
    } else {
        false
    }
}

#[cfg(test)]
fn project_steps(events: &[LoggedEvent], selected: Option<u64>) -> HashMap<u64, Vec<Step>> {
    project_selected_steps("session", events, selected.as_slice())
}

fn project_selected_steps(
    session: &str,
    events: &[LoggedEvent],
    selected: &[u64],
) -> HashMap<u64, Vec<Step>> {
    let mut results = HashMap::new();
    let mut started = HashMap::new();
    // A repeated model call ID is legal across rounds. A display receipt names
    // the exact log entry and survives only while that receipt is visible.
    let mut presentations = HashMap::new();
    for logged in atomcode_kernel::session::visible_extension_facts(events) {
        let SessionEvent::ExtensionFact {
            turn,
            ns,
            agent,
            event_type,
            origin,
            data,
            ..
        } = &logged.event
        else {
            continue;
        };
        if ns != "atomcode.dsh.presentation"
            || event_type != "tool/result.meta"
            || (!selected.is_empty() && !selected.contains(turn))
            || atomcode_capabilities::session::events::storage_id(agent) != session
        {
            continue;
        }
        if let (Some(seq), Some(call), Some(tool), Some(owner), Some(digest)) = (
            origin["resultSeq"].as_u64(),
            origin["callId"].as_str(),
            origin["tool"].as_str(),
            origin["publisher"]["name"].as_str(),
            origin["publisher"]["digest"].as_str(),
        ) {
            if seq < logged.seq {
                presentations
                    .entry((seq, *turn, call, tool))
                    .and_modify(|item| *item = None)
                    .or_insert(Some((owner, digest, data)));
            }
        }
    }
    let mut visible_sources = HashMap::new();
    let mut starts = HashMap::new();
    let mut ends = HashMap::new();
    if !presentations.is_empty() {
        for entry in atomcode_kernel::session::events_after_rewinds(events) {
            match &entry.event {
                SessionEvent::TurnStart { turn } => {
                    starts.insert(*turn, entry);
                }
                SessionEvent::TurnEnd { turn, stop, .. } => {
                    ends.insert(*turn, (entry, stop));
                }
                SessionEvent::AssistantMessage { .. } | SessionEvent::ToolResultLogged { .. } => {
                    visible_sources.insert(entry.seq, entry.at);
                }
                _ => {}
            }
        }
    }
    for logged in events
        .iter()
        .filter(|e| selected.is_empty() || selected.contains(&e.event.turn()))
    {
        match &logged.event {
            SessionEvent::ToolResultLogged {
                turn,
                round,
                call_id,
                content,
                is_error,
                ..
            } => {
                results.insert(
                    (*turn, *round, call_id.as_str()),
                    (content, *is_error, logged.seq),
                );
            }
            SessionEvent::ToolStarted { turn, round, call } => {
                started.insert((*turn, *round, call.id.as_str()), call);
            }
            _ => {}
        }
    }
    let mut steps: HashMap<u64, Vec<Step>> = HashMap::new();
    for logged in events
        .iter()
        .filter(|e| selected.is_empty() || selected.contains(&e.event.turn()))
    {
        match &logged.event {
            SessionEvent::AssistantMessage {
                turn,
                round,
                text,
                reasoning,
                tool_calls,
                ..
            } => {
                let tools = tool_calls
                    .iter()
                    .map(|asked| {
                        let key = (*turn, *round, asked.id.as_str());
                        let call = started.get(&key).copied().unwrap_or(asked);
                        let result = results.get(&key);
                        Tool {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            args: call.arguments.clone(),
                            result: result.map(|(text, _, _)| (*text).clone()),
                            is_error: result.map(|(_, failed, _)| *failed),
                            dsh_presentation: result.and_then(|(_, failed, seq)| {
                                if *failed
                                    || !visible_sources.contains_key(seq)
                                    || !visible_sources.contains_key(&logged.seq)
                                {
                                    return None;
                                }
                                presentations
                                    .get(&(*seq, *turn, call.id.as_str(), call.name.as_str()))
                                    .copied()
                                    .flatten()
                                    .map(|(owner,digest,meta)| {
                                        let window = starts.get(turn).zip(ends.get(turn)).and_then(|(start,(end,stop))| {
                                            (start.seq < logged.seq && logged.seq < *seq && *seq < end.seq).then(|| serde_json::json!({
                                                "round":round,"start":{"seq":start.seq,"at":start.at},
                                                "asked":{"seq":logged.seq,"at":logged.at},"result":{"seq":seq,"at":visible_sources[seq]},
                                                "end":{"seq":end.seq,"at":end.at,"stop":stop}
                                            }))
                                        });
                                        serde_json::json!({"owner":owner,"digest":digest,"meta":meta,"window":window})
                                    })
                            }),
                        }
                    })
                    .collect::<Vec<_>>();
                if !text.is_empty() || !reasoning.is_empty() || !tools.is_empty() {
                    steps.entry(*turn).or_default().push(Step {
                        text: text.clone(),
                        reasoning: reasoning.clone(),
                        tools,
                    });
                }
            }
            SessionEvent::PartialReply {
                turn,
                text,
                reasoning,
                ..
            } => {
                if !text.is_empty() || !reasoning.is_empty() {
                    steps.entry(*turn).or_default().push(Step {
                        text: text.clone(),
                        reasoning: reasoning.clone(),
                        tools: vec![],
                    });
                }
            }
            _ => {}
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::tool::ToolCall;
    fn log(event: SessionEvent) -> LoggedEvent {
        LoggedEvent {
            seq: 0,
            at: 0,
            event,
        }
    }
    fn call(args: &str) -> ToolCall {
        ToolCall {
            id: "same".into(),
            name: "Bash".into(),
            arguments: args.into(),
        }
    }
    fn assistant(turn: u64, round: u32, text: &str, calls: Vec<ToolCall>) -> SessionEvent {
        SessionEvent::AssistantMessage {
            turn,
            round,
            text: text.into(),
            reasoning: String::new(),
            tool_calls: calls,
            reasoning_blocks: vec![],
            meta: None,
        }
    }
    /// The navigation previews the answer, not what was said on the way to it.
    #[test]
    fn the_navigation_index_carries_how_the_last_reply_opens() {
        use atomcode_capabilities::session::{SessionMeta, StorageOwner};
        let root = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(root.path());
        let id = "last-reply";
        let lease = manager.acquire_lease(id).unwrap();
        let mut meta = SessionMeta::new(id, "/test", 1);
        meta.owner = StorageOwner::Native;
        manager
            .create_event_session(
                &lease,
                &atomcode_kernel::session::SessionHeader::new(id),
                &meta,
            )
            .unwrap();
        let answer = format!("## Done\n{}", "答".repeat(500));
        let end = |turn| SessionEvent::TurnEnd {
            turn,
            stop: atomcode_kernel::event::StopReason::Stopped,
            error: None,
        };
        let events: Vec<_> = [
            SessionEvent::TurnStart { turn: 1 },
            assistant(1, 1, "Let me look.", vec![]),
            assistant(1, 2, &answer, vec![]),
            assistant(1, 3, " \n", vec![]),
            end(1),
            SessionEvent::TurnStart { turn: 2 },
            assistant(2, 1, "Looking again.", vec![]),
            SessionEvent::PartialReply {
                turn: 2,
                round: 2,
                text: "Half an ans".into(),
                reasoning: String::new(),
            },
            end(2),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, event)| LoggedEvent {
            seq: i as u64 + 1,
            at: i as u64 + 1,
            event,
        })
        .collect();
        manager.append_events(&lease, &events).unwrap();
        let load = || load(&manager, id, &[], None, false, false).unwrap();
        let mut turns = load();
        summarize(&mut turns);
        let opening = turns[0].record.assistant.as_str();
        assert!(opening.starts_with("## Done\n答"), "{opening}");
        assert_eq!(opening.chars().count(), 161);
        assert_eq!(turns[1].record.assistant, "Half an ans");
        let whole = serde_json::to_value(load()).unwrap();
        assert!(whole[0]["assistant"]
            .as_str()
            .unwrap()
            .starts_with("Let me look."));
        assert!(whole[0].get("last_reply").is_none());
    }
    #[test]
    fn turn_files_survive_more_than_a_hundred_turns_without_a_rewind_ledger() {
        use atomcode_capabilities::session::{
            events::TurnFiles, FileChangeSummary, SessionMeta, StorageOwner,
        };
        let root = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(root.path());
        let id = "turn-files";
        let lease = manager.acquire_lease(id).unwrap();
        let mut meta = SessionMeta::new(id, "/test", 1);
        meta.owner = StorageOwner::Native;
        manager
            .create_event_session(
                &lease,
                &atomcode_kernel::session::SessionHeader::new(id),
                &meta,
            )
            .unwrap();
        let mut events = Vec::new();
        for turn in 1..=101 {
            let files = match turn {
                1 => TurnFiles::Measured {
                    files: vec![FileChangeSummary {
                        path: "real.txt".into(),
                        additions: 2,
                        deletions: 1,
                        binary: false,
                    }],
                },
                100 => {
                    TurnFiles::Summarized(atomcode_capabilities::session::rewind::RewindTotals {
                        count: 25000,
                        additions: 7,
                        deletions: 6,
                        binary: 5,
                    })
                }
                101 => TurnFiles::Unavailable,
                _ => TurnFiles::Measured { files: Vec::new() },
            };
            for event in [
                SessionEvent::TurnStart { turn },
                SessionEvent::UserMessage {
                    turn,
                    text: "change it".into(),
                    images: vec![],
                },
                assistant(turn, 1, "changed imaginary.txt", vec![]),
                files.into_event(id, turn),
                SessionEvent::TurnEnd {
                    turn,
                    stop: atomcode_kernel::event::StopReason::Stopped,
                    error: None,
                },
            ] {
                events.push(LoggedEvent {
                    seq: events.len() as u64 + 1,
                    at: turn,
                    event,
                });
            }
        }
        manager.append_events(&lease, &events).unwrap();
        let mut turns = load(&manager, id, &[], None, false, false).unwrap();
        summarize(&mut turns);
        let wire = serde_json::to_value(turns).unwrap();
        assert_eq!(wire[0]["file_changes"]["files"][0]["path"], "real.txt");
        assert_eq!(wire[1]["file_changes"]["files"], serde_json::json!([]));
        assert_eq!(
            wire[99]["file_changes"],
            serde_json::json!({
                "status": "summarized", "count": 25000,
                "additions": 7, "deletions": 6, "binary": 5
            })
        );
        assert_eq!(wire[100]["file_changes"]["status"], "unavailable");
        let detail = load(&manager, id, &[1], None, true, true).unwrap();
        assert_eq!(
            serde_json::to_value(detail).unwrap()[0]["file_changes"],
            wire[0]["file_changes"]
        );
    }

    #[test]
    fn original_images_match_native_source_identity_and_text_not_prompt_order() {
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(dir.path());
        let lease = manager.acquire_lease("pictures").unwrap();
        let text = "look [Image #1]\n\n[图片内容（由 vl 识别）]\na picture";
        manager
            .write_display_images(
                &lease,
                7,
                text,
                vec![atomcode_kernel::message::ImageContent {
                    media_type: "image/png".into(),
                    data: "eA==".into(),
                }],
            )
            .unwrap();
        let events = vec![LoggedEvent {
            seq: 7,
            at: 1,
            event: SessionEvent::UserMessage {
                turn: 2,
                text: text.into(),
                images: vec![],
            },
        }];
        let (_, _, mut info) = project_user_display(&events, &[2], true).pop().unwrap();
        assert_eq!(info.content, "look [Image #1]");
        crate::attach_native_display_images(&mut info, &manager, "pictures", text);
        assert_eq!(info.images.as_ref().unwrap()[0].data, "eA==");
        let mut missing =
            crate::MessageInfo::from_kernel(&atomcode_kernel::message::Message::user(text));
        missing.source_seq = Some(8);
        crate::attach_native_display_images(&mut missing, &manager, "pictures", text);
        assert!(missing.images.as_ref().unwrap()[0].missing);
        missing.source_seq = Some(7);
        crate::attach_native_display_images(
            &mut missing,
            &manager,
            "pictures",
            "different message at reused sequence",
        );
        assert!(missing.images.as_ref().unwrap()[0].missing);
    }

    #[test]
    fn summary_wire_shape_keeps_existing_fields_without_loading_steps() {
        let record = TurnRecord {
            v: 1,
            started_at: None,
            ts: 0,
            iso: String::new(),
            session_id: "s".into(),
            turn_id: 1,
            undone: true,
            user: "prompt".into(),
            assistant: "merged reply".into(),
            reasoning: String::new(),
            tools: vec![],
            usage: Default::default(),
        };
        let wire = serde_json::to_value(TranscriptTurn {
            file_changes: None,
            record,
            steps: None,
            user_truncated: false,
            user_images: None,
            last_reply: None,
        })
        .unwrap();
        assert_eq!(wire["user"], "prompt");
        assert_eq!(wire["assistant"], "merged reply");
        assert_eq!(wire["undone"], true);
        assert!(wire.get("steps").is_none());
        assert!(wire.get("usage").is_some());
    }

    #[test]
    fn navigation_summary_is_bounded_unicode_safe_and_excludes_tool_payloads() {
        let record = TurnRecord {
            v: 1,
            started_at: Some(1),
            ts: 2,
            iso: String::new(),
            session_id: "s".into(),
            turn_id: 3,
            undone: false,
            user: "测".repeat(1000),
            assistant: "答".repeat(1000),
            reasoning: "private reasoning".into(),
            tools: vec![atomcode_capabilities::session::transcript::ToolRecord {
                name: "Bash".into(),
                args: "large arguments".into(),
                result: "large output".into(),
                is_error: false,
            }],
            usage: Default::default(),
        };
        let mut turns = vec![TranscriptTurn {
            file_changes: None,
            record,
            steps: Some(vec![]),
            user_truncated: false,
            user_images: Some(vec![crate::ImageData {
                media_type: "image/png".into(),
                data: "eA==".into(),
                missing: false,
            }]),
            last_reply: None,
        }];
        summarize(&mut turns);
        let wire = serde_json::to_value(&turns[0]).unwrap();
        assert_eq!(wire["turn_id"], 3);
        assert_eq!(wire["started_at"], 1);
        assert_eq!(wire["user_truncated"], true);
        assert_eq!(wire["user"].as_str().unwrap().chars().count(), 161);
        assert_eq!(wire["assistant"].as_str().unwrap().chars().count(), 161);
        assert!(wire["tools"].as_array().unwrap().is_empty());
        assert!(wire.get("reasoning").is_none());
        assert!(wire.get("steps").is_none());
        assert!(
            wire.get("user_images").is_none(),
            "navigation must not include image payloads"
        );
    }

    #[test]
    fn a_detail_batch_projects_only_selected_turns_in_original_order() {
        let events = vec![
            log(assistant(1, 1, "first", vec![])),
            log(assistant(2, 1, "not requested", vec![])),
            log(assistant(3, 1, "third", vec![])),
            log(assistant(1, 2, "first continued", vec![])),
        ];
        let steps = project_selected_steps("session", &events, &[1, 3]);
        assert_eq!(steps.len(), 2);
        assert_eq!(
            steps[&1]
                .iter()
                .map(|step| step.text.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "first continued"]
        );
        assert_eq!(steps[&3][0].text, "third");
    }

    #[test]
    fn display_receipts_follow_one_visible_result_in_the_recorded_session() {
        let mut events = vec![
            log(assistant(1, 1, "first", vec![call("1")])),
            log(SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "same".into(),
                content: "ok".into(),
                is_error: false,
                images: vec![],
            }),
            log(assistant(1, 2, "second", vec![call("2")])),
            log(SessionEvent::ToolResultLogged {
                turn: 1,
                round: 2,
                call_id: "same".into(),
                content: "ok".into(),
                is_error: false,
                images: vec![],
            }),
            log(SessionEvent::ExtensionFact {
                turn: 1,
                ns: "atomcode.dsh.presentation".into(),
                agent: "session".into(),
                fact_id: "receipt".into(),
                origin: serde_json::json!({"resultSeq":4,"callId":"same","tool":"Bash","publisher":{"name":"fixture","digest":"revision"}}),
                event_type: "tool/result.meta".into(),
                data: serde_json::json!({"badge":42}),
            }),
        ];
        for (i, event) in events.iter_mut().enumerate() {
            event.seq = i as u64 + 1;
        }
        events.insert(
            0,
            LoggedEvent {
                seq: 0,
                at: 0,
                event: SessionEvent::TurnStart { turn: 1 },
            },
        );
        events.push(LoggedEvent {
            seq: 6,
            at: 10,
            event: SessionEvent::TurnEnd {
                turn: 1,
                stop: atomcode_kernel::event::StopReason::Stopped,
                error: None,
            },
        });
        let steps = project_selected_steps("session", &events, &[1]);
        assert!(steps[&1][0].tools[0].dsh_presentation.is_none());
        assert_eq!(
            steps[&1][1].tools[0].dsh_presentation.as_ref().unwrap()["meta"]["badge"],
            42
        );
        let window = &steps[&1][1].tools[0].dsh_presentation.as_ref().unwrap()["window"];
        assert_eq!(window["round"], 2);
        assert_eq!(window["asked"]["seq"], 3);
        assert_eq!(window["result"]["seq"], 4);
        assert_eq!(window["end"]["stop"], "Stopped");
        assert!(
            project_selected_steps("other", &events, &[1])[&1][1].tools[0]
                .dsh_presentation
                .is_none()
        );
        events.push(LoggedEvent {
            seq: 7,
            at: 0,
            event: SessionEvent::Rewound {
                turn: 1,
                to: 3,
                scope: atomcode_kernel::session::RewindScope::Conversation,
            },
        });
        assert!(
            project_selected_steps("session", &events, &[1])[&1][1].tools[0]
                .dsh_presentation
                .is_none()
        );
    }

    #[test]
    fn ordered_steps_keep_text_tool_pairing_and_actual_approved_arguments() {
        let events = vec![
            log(assistant(1, 1, "Inspect first", vec![call("requested")])),
            log(SessionEvent::ToolStarted {
                turn: 1,
                round: 1,
                call: call("approved"),
            }),
            log(SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "same".into(),
                content: "first result".into(),
                is_error: false,
                images: vec![],
            }),
            log(assistant(1, 2, "Then verify", vec![call("second")])),
            log(SessionEvent::ToolResultLogged {
                turn: 1,
                round: 2,
                call_id: "same".into(),
                content: "second result".into(),
                is_error: true,
                images: vec![],
            }),
            log(SessionEvent::PartialReply {
                turn: 1,
                round: 3,
                text: "Partial tail".into(),
                reasoning: String::new(),
            }),
            log(assistant(2, 1, "Other turn", vec![call("third")])),
        ];
        let mut projected = project_steps(&events, Some(1));
        assert_eq!(projected.len(), 1);
        let steps = projected.remove(&1).unwrap();
        assert_eq!(
            steps.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            ["Inspect first", "Then verify", "Partial tail"]
        );
        assert_eq!(steps[0].tools[0].args, "approved");
        assert_eq!(steps[0].tools[0].result.as_deref(), Some("first result"));
        assert_eq!(steps[1].tools[0].result.as_deref(), Some("second result"));
        assert_eq!(steps[1].tools[0].is_error, Some(true));
        let projected = project_steps(&events, None);
        assert!(
            projected[&2][0].tools[0].result.is_none(),
            "unfinished calls are not fabricated as complete"
        );
    }
}
