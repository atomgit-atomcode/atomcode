//! What a person is told the conversation takes of the window
//! (`atomcode_kernel::session::context_tokens`).

use atomcode_kernel::message::MessageMeta;
use atomcode_kernel::session::{
    compaction_sizes, context_tokens, LoggedEvent, RewindScope, SessionEvent,
};
use atomcode_kernel::stream::TokenUsage;

/// The system prompt and the tool definitions: in every request, never in the log.
const FIXED: u32 = 24_000;

fn log(events: Vec<SessionEvent>) -> Vec<LoggedEvent> {
    (1..)
        .zip(events)
        .map(|(seq, event)| LoggedEvent { seq, at: 0, event })
        .collect()
}

/// Text the local estimate counts at about `tokens`.
fn words(tokens: usize) -> String {
    "word".repeat(tokens)
}

fn usage(turn: u64, prompt: u32) -> SessionEvent {
    SessionEvent::Usage {
        turn,
        round: 1,
        usage: TokenUsage {
            prompt,
            completion: 100,
            cached: 0,
        },
    }
}

fn answer(turn: u64, reasoning: usize, meta: Option<MessageMeta>) -> SessionEvent {
    SessionEvent::AssistantMessage {
        turn,
        round: 1,
        text: "done".into(),
        reasoning: words(reasoning),
        // Prior thinking is only sent back, and only estimated, beside a call.
        tool_calls: (reasoning > 0)
            .then(|| atomcode_kernel::tool::ToolCall {
                id: format!("call-{turn}"),
                name: "read_file".into(),
                arguments: "{}".into(),
            })
            .into_iter()
            .collect(),
        reasoning_blocks: vec![],
        meta,
    }
}

/// One turn: `said` tokens of question, a request counted at `prompt`.
fn turn(turn: u64, said: usize, prompt: u32) -> Vec<SessionEvent> {
    vec![
        SessionEvent::TurnStart { turn },
        SessionEvent::UserMessage {
            turn,
            text: words(said),
            images: vec![],
        },
        usage(turn, prompt),
        answer(turn, 0, None),
    ]
}

fn compacted(turn: u64, through: u64) -> SessionEvent {
    SessionEvent::Compacted {
        turn,
        from: 0,
        through,
        summary: words(500),
    }
}

fn undo(turn: u64, to: u64) -> SessionEvent {
    SessionEvent::Rewound {
        turn,
        to,
        scope: RewindScope::Conversation,
    }
}

fn near(events: &[LoggedEvent], expected: u32) {
    let got = context_tokens(events);
    assert!(
        got.abs_diff(expected) <= 200,
        "expected about {expected}, got {got}"
    );
}

#[test]
fn it_is_the_last_request_as_the_provider_counted_it() {
    assert_eq!(context_tokens(&[]), 0);
    let mut events = turn(1, 1_000, FIXED + 1_000);
    events.extend(turn(2, 5_000, FIXED + 6_100));
    assert_eq!(context_tokens(&log(events.clone())), FIXED + 6_100);

    // A gateway that sends the report without the figure has not emptied the
    // window, and neither has a reply that was stopped before any report.
    events.push(usage(3, 0));
    events.push(SessionEvent::PartialReply {
        turn: 3,
        round: 1,
        text: "half".into(),
        reasoning: String::new(),
    });
    assert_eq!(context_tokens(&log(events)), FIXED + 6_100);
}

/// 39.1K of which 24K is the system prompt and the tools: compacting fifteen
/// thousand tokens of talk to five hundred leaves some 25K, not 2.5K.
#[test]
fn a_compaction_leaves_the_system_prompt_and_the_tools_standing() {
    let mut events = turn(1, 100, FIXED + 100);
    events.extend(turn(2, 15_000, FIXED + 15_100));
    events.push(compacted(2, 8));
    near(&log(events.clone()), FIXED + 500);

    // One reading is enough for that.
    let mut one = turn(1, 15_000, FIXED + 15_000);
    one.push(compacted(1, 4));
    near(&log(one), FIXED + 500);

    // And the next request is the authority again.
    events.extend(turn(3, 10, FIXED + 900));
    assert_eq!(context_tokens(&log(events)), FIXED + 900);
}

/// A compaction inside a turn is reported while the turn goes on: the request
/// after it may have been counted by then, and is not what the compaction left.
#[test]
fn what_a_compaction_left_is_not_what_came_after_it() {
    let mut events = turn(1, 100, FIXED + 100);
    assert_eq!(compaction_sizes(&log(events.clone())), None);
    events.extend(turn(2, 15_000, FIXED + 15_100));
    events.extend([compacted(2, 4), compacted(2, 8)]);
    let sizes = compaction_sizes(&log(events.clone())).unwrap();
    assert_eq!(sizes.0, FIXED + 15_100, "one decision, however many facts");
    assert!(sizes.1.abs_diff(FIXED + 500) <= 200, "{sizes:?}");

    events.extend(turn(3, 10, FIXED + 40_000));
    assert_eq!(compaction_sizes(&log(events)), Some(sizes));

    // Nothing reported yet: there is nothing to say.
    let unread = log(vec![SessionEvent::TurnStart { turn: 1 }, compacted(1, 1)]);
    assert_eq!(compaction_sizes(&unread), None);
}

/// Thinking the adapter does not send back is in the local estimate and not in
/// the reading. Taking it off at face value would leave less than the fixed part.
#[test]
fn what_went_is_priced_the_way_the_provider_counted_it() {
    let mut events = turn(1, 100, FIXED + 100);
    for at in 2..=5 {
        events.extend([
            SessionEvent::TurnStart { turn: at },
            SessionEvent::UserMessage {
                turn: at,
                text: words(10_000),
                images: vec![],
            },
            usage(at, FIXED + 100 + 10_000 * (at as u32 - 1)),
            answer(at, 15_000, None),
        ]);
    }
    events.push(compacted(5, 20));
    let got = context_tokens(&log(events));
    assert!(
        (FIXED..FIXED + 2_000).contains(&got),
        "about the fixed part, got {got}"
    );
}

#[test]
fn an_undo_goes_back_to_the_reading_before() {
    let mut events = turn(1, 1_000, FIXED + 1_000);
    events.extend(turn(2, 7_000, FIXED + 8_000));
    events.push(undo(2, 5));
    assert_eq!(context_tokens(&log(events.clone())), FIXED + 1_000);

    // All of it taken back: nothing has been measured of what is left.
    events.push(undo(1, 1));
    assert_eq!(context_tokens(&log(events)), 0);

    // An undone compaction folds nothing any more.
    let mut events = turn(1, 15_000, FIXED + 15_000);
    events.push(compacted(1, 4));
    events.push(undo(1, 5));
    assert_eq!(context_tokens(&log(events)), FIXED + 15_000);

    // Files put back, the conversation as it was.
    let mut events = turn(1, 1_000, FIXED + 1_000);
    events.push(SessionEvent::Rewound {
        turn: 1,
        to: 1,
        scope: RewindScope::Code,
    });
    assert_eq!(context_tokens(&log(events)), FIXED + 1_000);
}

/// A stored conversation brought over from an older version has its readings on
/// its answers.
#[test]
fn the_reading_on_an_answer_counts() {
    let read = |used_tokens| {
        Some(MessageMeta {
            used_tokens,
            ..Default::default()
        })
    };
    let mut events = turn(1, 1_000, 0);
    events.push(answer(1, 0, read(40_000)));
    events.push(answer(1, 0, read(0)));
    assert_eq!(context_tokens(&log(events)), 40_000);
}
