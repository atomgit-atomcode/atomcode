//! Disposable state bootstrap for a bounded transcript. Never persisted or sent
//! to a model. Old transcript bodies are not transported just to seed sidebars.
//!
//! It lives here — beside the todo tool it recognizes and the kernel vocabulary
//! it folds — rather than in a front end: a host seeding the up-arrow history or
//! a sidebar from stored facts needs it too, and a host should not have to
//! depend on a screen's history module for pure session logic.

use atomcode_kernel::session::{Committed, InjectionOrigin, LoggedEvent, SessionEvent};
use std::collections::HashSet;

/// Fold the facts a bounded transcript still shows into the disposable state a
/// fresh screen needs: turn boundaries, todo calls, error results for those
/// calls, skill/summary indexes and compaction counters — with every old body
/// (prompt text, answer text, reasoning) dropped.
pub fn state_seed(session: &str, events: &[LoggedEvent]) -> Vec<Committed> {
    let mut todo_calls = HashSet::new();
    events
        .iter()
        .filter_map(|entry| {
            let event = match &entry.event {
                SessionEvent::TurnStart { .. }
                | SessionEvent::TurnEnd { .. }
                | SessionEvent::Usage { .. }
                | SessionEvent::StepEnd { .. }
                | SessionEvent::RequestHeader { .. }
                | SessionEvent::Rewound { .. }
                | SessionEvent::Interrupted { .. }
                | SessionEvent::Titled { .. } => entry.event.clone(),
                SessionEvent::AssistantMessage {
                    turn,
                    round,
                    tool_calls,
                    ..
                } => {
                    let calls: Vec<_> = tool_calls
                        .iter()
                        .filter(|c| crate::tools::todo::is_todo_call(&c.name))
                        .cloned()
                        .collect();
                    if calls.is_empty() {
                        return None;
                    }
                    todo_calls.extend(calls.iter().map(|c| c.id.clone()));
                    SessionEvent::AssistantMessage {
                        turn: *turn,
                        round: *round,
                        text: String::new(),
                        reasoning: String::new(),
                        tool_calls: calls,
                        reasoning_blocks: vec![],
                        meta: None,
                    }
                }
                SessionEvent::ToolResultLogged {
                    turn,
                    round,
                    call_id,
                    is_error: true,
                    ..
                } if todo_calls.contains(call_id) => SessionEvent::ToolResultLogged {
                    turn: *turn,
                    round: *round,
                    call_id: call_id.clone(),
                    content: String::new(),
                    is_error: true,
                    images: vec![],
                },
                SessionEvent::Injected {
                    turn,
                    origin:
                        origin @ (InjectionOrigin::Skill { .. }
                        | InjectionOrigin::CompactionSummary),
                    ..
                } => SessionEvent::Injected {
                    turn: *turn,
                    origin: origin.clone(),
                    text: String::new(),
                },
                SessionEvent::Compacted {
                    turn, through, from, ..
                } => SessionEvent::Compacted {
                    turn: *turn,
                    through: *through,
                    from: *from,
                    // Preserve the summary/no-op distinction used by status
                    // counters without transporting the actual summary body.
                    summary: if atomcode_kernel::session::is_context_summary(&entry.event) {
                        "[display seed]".into()
                    } else {
                        String::new()
                    },
                },
                _ => return None,
            };
            Some(Committed {
                session: session.into(),
                seq: entry.seq,
                at: entry.at,
                event,
            })
        })
        .collect()
}
