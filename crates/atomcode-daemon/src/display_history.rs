//! Disposable paging over the current display projection. No runtime or storage
//! mutation. Cursors validate the omitted prefix, so appends are safe while
//! compaction/rewind cannot silently splice two different histories together.
use crate::MessageInfo;
use atomcode_config::i18n::{t, Msg};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const TURNS: usize = 8;
const BYTES: usize = 2 * 1024 * 1024;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Cursor {
    pub session: String,
    pub before: usize,
    pub digest: String,
}

fn digest(messages: &[MessageInfo]) -> String {
    let mut hash = Sha256::new();
    for message in messages {
        // Serialize one message at a time rather than allocating the full log.
        hash.update(serde_json::to_vec(message).expect("display message serializes"));
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

/// Where each message of a live snapshot stands in what its log projects to, or
/// `None` when the two are not the same conversation.
///
/// Runtime-only system context may come first, and has no place. A note left for
/// the agent between turns, as when the person switches modes, is in the log
/// before the runtime's next snapshot holds it: it is passed over. Nothing else
/// may differ.
pub(crate) fn places_in_log(
    live: &[atomcode_kernel::message::Message],
    log: &[&atomcode_kernel::message::Message],
) -> Option<Vec<Option<usize>>> {
    use atomcode_kernel::message::{Message, Role};
    let note = |m: &Message| m.synthetic && matches!(m.role, Role::User | Role::System);
    let same = |a: &Message, b: &Message| {
        a.role == b.role
            && a.display_text() == b.display_text()
            && a.tool_calls == b.tool_calls
            && a.tool_call_id == b.tool_call_id
    };
    let mut places = vec![None; live.len()];
    let mut left = log.len();
    for (index, message) in live.iter().enumerate().rev() {
        while left > 0 && note(log[left - 1]) {
            // What a person said is not a note that reads the same.
            if message.synthetic && same(log[left - 1], message) {
                break;
            }
            left -= 1;
        }
        if left == 0 {
            let context = live[..=index].iter().all(|m| m.role == Role::System);
            return context.then_some(places);
        }
        if !same(log[left - 1], message) {
            return None;
        }
        left -= 1;
        places[index] = Some(left);
    }
    log[..left].iter().all(|m| note(m)).then_some(places)
}

/// The messages of a live snapshot found in its log, by their index in the
/// snapshot, or `None` when it is not the same conversation.
///
/// The snapshot stops where a turn that still runs began. What that turn has
/// done is in the log already, and a page is told it as it happens.
pub(crate) fn traced_snapshot(
    live: &atomcode_kernel::message::SessionSnapshot,
    events: &[atomcode_kernel::session::LoggedEvent],
) -> Option<Vec<(usize, atomcode_kernel::session::TracedMessage)>> {
    use atomcode_kernel::session::SessionEvent;
    let trace = |events| {
        let mut traced: Vec<_> = atomcode_kernel::session::derive_traced(events)
            .into_iter()
            .map(Some)
            .collect();
        let log: Vec<_> = traced.iter().flatten().map(|item| &item.message).collect();
        let places = places_in_log(&live.messages, &log)?;
        let placed = places.into_iter().enumerate();
        Some(
            placed
                .filter_map(|(index, place)| Some((index, traced[place?].take()?)))
                .collect(),
        )
    };
    trace(events).or_else(|| {
        let began = events
            .iter()
            .rposition(|logged| matches!(logged.event, SessionEvent::TurnStart { .. }))?;
        let ended = |logged: &atomcode_kernel::session::LoggedEvent| {
            matches!(logged.event, SessionEvent::TurnEnd { .. })
        };
        (!events[began..].iter().any(ended))
            .then(|| trace(&events[..began]))
            .flatten()
    })
}

/// Whether the stored conversation can be shown for the live one: an in-flight
/// tail must remain in the live snapshot.
pub(crate) fn matches_snapshot(
    live: &atomcode_kernel::message::SessionSnapshot,
    stored: &atomcode_kernel::message::SessionSnapshot,
) -> bool {
    let log: Vec<_> = stored.messages.iter().collect();
    places_in_log(&live.messages, &log).is_some_and(|places| {
        live.messages.iter().zip(places).all(|(a, place)| {
            place.is_none_or(|place| {
                a.synthetic == log[place].synthetic
                    && a.internal_origin == log[place].internal_origin
            })
        })
    })
}

/// Whether a turn begins at a message. One sent into a running turn carries that
/// turn's ID, and a page never starts at it: the turn is shown as one.
fn opens_turn(messages: &[MessageInfo], index: usize) -> bool {
    let by_person = |m: &MessageInfo| m.role == "user" && !m.synthetic;
    by_person(&messages[index])
        && (messages[index].turn_id.is_none()
            || messages[..index]
                .iter()
                .rev()
                .find(|m| by_person(m))
                .is_none_or(|before| before.turn_id != messages[index].turn_id))
}

pub(crate) fn window(
    session: &str,
    messages: &mut Vec<MessageInfo>,
    cursor: Option<&Cursor>,
) -> Result<Option<Cursor>, std::borrow::Cow<'static, str>> {
    let end = if let Some(c) = cursor {
        if c.session != session
            || c.before == 0
            || c.before >= messages.len()
            || messages[c.before].role != "user"
            || messages[c.before].synthetic
            || digest(&messages[..c.before]) != c.digest
        {
            return Err(t(Msg::WebHistoryChangedReopenSessionRefreshHistory));
        }
        c.before
    } else {
        messages.len()
    };
    let mut start = 0;
    let mut count = 0;
    let mut bytes = 0usize;
    // Turn boundaries keep an assistant's tool calls/results together.
    for i in (0..end).rev() {
        bytes = bytes.saturating_add(serde_json::to_vec(&messages[i]).map_or(BYTES, |v| v.len()));
        if opens_turn(messages, i) {
            count += 1;
            start = i;
            if count >= TURNS || bytes >= BYTES {
                break;
            }
        }
    }
    // An internal preamble is not an older conversation page.
    let older = messages[..start]
        .iter()
        .any(|m| m.role == "user" && !m.synthetic)
        .then(|| Cursor {
            session: session.into(),
            before: start,
            digest: digest(&messages[..start]),
        });
    messages.truncate(end);
    messages.drain(..start);
    Ok(older)
}

/// Render-free prefix for the existing todo reducer. Human prompts, prose,
/// images and normal tool outputs are never sent just to restore task state.
pub(crate) fn state_seed(messages: &[MessageInfo]) -> Vec<serde_json::Value> {
    let mut ids = std::collections::HashSet::new();
    let mut seed = Vec::new();
    let mut human_boundary = false;
    for m in messages {
        if m.role == "user" {
            if !m.synthetic {
                human_boundary = true;
            }
        } else if m.role == "assistant" {
            let calls: Vec<_> = m
                .tool_calls
                .iter()
                .flatten()
                .filter(|c| atomcode_capabilities::tools::todo::is_todo_call(&c.name))
                .collect();
            if !calls.is_empty() {
                if human_boundary {
                    seed.push(serde_json::json!({"role":"user", "content":""}));
                    human_boundary = false;
                }
                ids.extend(calls.iter().map(|c| c.id.clone()));
                seed.push(
                    serde_json::json!({"role":"assistant", "content":"", "tool_calls":calls}),
                );
            }
        } else if let Some(result) = &m.tool_result {
            if ids.contains(&result.call_id) {
                seed.push(serde_json::json!({"role":"tool", "content":"", "tool_result":{"call_id":result.call_id, "summary":"", "success":result.success}}));
            }
        }
    }
    if human_boundary {
        seed.push(serde_json::json!({"role":"user", "content":""}));
    }
    seed
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::message::Message;
    #[test]
    fn state_seed_keeps_todos_across_interruption() {
        let messages = [
            Message::assistant(
                "",
                vec![atomcode_kernel::tool::ToolCall {
                    id: "plan".into(),
                    name: "todowrite".into(),
                    arguments: r#"{"todos":[{"content":"keep","status":"in_progress"}]}"#.into(),
                }],
            ),
            Message::user_interruption(),
            Message::user("continue"),
        ]
        .iter()
        .map(MessageInfo::from_kernel)
        .collect::<Vec<_>>();
        let seed = state_seed(&messages);
        assert_eq!(seed[0]["tool_calls"][0]["id"], "plan");
        assert_eq!(seed.len(), 2);
    }

    #[test]
    fn runtime_context_matches_but_live_changes_never_get_replaced() {
        use atomcode_kernel::message::SessionSnapshot;
        let stored = SessionSnapshot::new(vec![
            Message::user("question"),
            Message::assistant("answer", vec![]),
        ]);
        let mut live = stored.clone();
        live.messages.insert(0, Message::system("runtime context"));
        assert!(matches_snapshot(&live, &stored));
        live.messages.push(Message::user("in flight"));
        assert!(!matches_snapshot(&live, &stored));
        live.messages.pop();
        live.messages[2].text = "changed answer".into();
        assert!(!matches_snapshot(&live, &stored));
        live.messages[0] = Message::user("different conversation");
        assert!(!matches_snapshot(&live, &stored));
    }

    /// Switching modes in the terminal left a note in the log alone, and a page
    /// opened then was shown the conversation without its times and turns.
    #[test]
    fn a_note_the_runtime_has_not_told_yet_does_not_part_it_from_its_log() {
        use atomcode_kernel::message::SessionSnapshot;
        let note = |text: &str| Message::synthetic_user(text);
        let said = |messages: &[&Message]| {
            SessionSnapshot::new(messages.iter().map(|m| (*m).clone()).collect())
        };
        let (context, one, done) = (
            &Message::system("runtime context"),
            &Message::user("one"),
            &Message::assistant("done", vec![]),
        );
        let (two, mode, model) = (&Message::user("two"), &note("mode"), &note("model"));
        let places = |live: &SessionSnapshot, log: &SessionSnapshot| {
            places_in_log(&live.messages, &log.messages.iter().collect::<Vec<_>>())
        };

        let live = said(&[context, one, done, two, done]);
        for (log, expected) in [
            (said(&[one, done, two, done, mode, model]), [0, 1, 2, 3]),
            (said(&[one, done, mode, two, done]), [0, 1, 3, 4]),
            (said(&[mode, one, done, two, done]), [1, 2, 3, 4]),
        ] {
            assert!(matches_snapshot(&live, &log));
            assert_eq!(places(&live, &log).unwrap()[0], None);
            assert_eq!(
                places(&live, &log).unwrap()[1..],
                expected.map(Some),
                "{log:?}"
            );
        }
        // One of two that read the same is there.
        let live = said(&[one, done, mode]);
        assert!(matches_snapshot(&live, &said(&[one, done, mode, mode])));

        // A person's words that read like a note are not taken for it.
        let typed = &Message::user("mode");
        assert!(!matches_snapshot(
            &said(&[one, done, typed]),
            &said(&[one, done, mode])
        ));
        let log = said(&[one, done, typed, mode]);
        assert_eq!(
            places(&said(&[one, done, typed]), &log),
            Some(vec![Some(0), Some(1), Some(2)])
        );
        // What was said since is not a note, nor is anything the log lacks.
        for (live, log) in [
            (said(&[one, done]), said(&[one, done, two])),
            (said(&[one, done]), said(&[one, done, mode, two, done])),
            (said(&[one, done, mode]), said(&[one, done])),
            (said(&[two, done]), said(&[one, done, two, done])),
            (said(&[one, context, done]), said(&[one, done])),
        ] {
            assert!(!matches_snapshot(&live, &log), "{live:?} {log:?}");
        }
    }

    #[test]
    fn internal_preamble_does_not_create_an_older_page() {
        let mut reminder = Message::user("internal reminder");
        reminder.synthetic = true;
        let mut messages = [
            Message::system("context"),
            reminder,
            Message::user("question"),
            Message::assistant("answer", vec![]),
        ]
        .iter()
        .map(MessageInfo::from_kernel)
        .collect();
        assert!(window("one", &mut messages, None).unwrap().is_none());
        assert_eq!(messages[0].content, "question");
    }

    #[test]
    fn a_page_never_starts_inside_a_turn() {
        let mut messages: Vec<_> = (0..10u64)
            .flat_map(|turn| {
                // Turn 2 took in two more messages while it ran.
                (0..if turn == 2 { 3 } else { 1 }).flat_map(move |n| {
                    let mut user = MessageInfo::from_kernel(&Message::user(format!("u{turn}.{n}")));
                    user.turn_id = Some(turn + 1);
                    [
                        user,
                        MessageInfo::from_kernel(&Message::assistant("a", vec![])),
                    ]
                })
            })
            .collect();
        let cursor = window("one", &mut messages, None).unwrap();
        assert_eq!(messages[0].content, "u2.0");
        assert_eq!(messages.len(), 20);
        assert!(cursor.is_some());
    }

    #[test]
    fn paging_preserves_turns_and_rejects_changed_prefixes() {
        let make = || {
            (0..25)
                .flat_map(|i| {
                    [
                        Message::user(format!("u{i}")),
                        Message::assistant(format!("a{i}"), vec![]),
                    ]
                })
                .map(|m| MessageInfo::from_kernel(&m))
                .collect::<Vec<_>>()
        };
        let mut messages = make();
        let cursor = window("one", &mut messages, None).unwrap().unwrap();
        assert_eq!(messages.len(), 16);
        assert_eq!(messages[0].content, "u17");
        let mut all = make();
        all.push(MessageInfo::from_kernel(&Message::user("new")));
        let next = window("one", &mut all, Some(&cursor)).unwrap().unwrap();
        assert_eq!(all[0].content, "u9");
        assert_eq!(all.last().unwrap().content, "a16");
        let mut changed = make();
        changed[0].content = "changed".into();
        assert!(window("one", &mut changed, Some(&next)).is_err());
        assert!(window("other", &mut make(), Some(&cursor)).is_err());
    }
}
