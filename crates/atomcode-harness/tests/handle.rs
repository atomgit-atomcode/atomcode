//! The driver-protocol front end.
//!
//! What is under test is not the translation table — it is the claim that a
//! program written against AtomCode's `AgentHandle` can drive *this* harness
//! and see a conversation it recognises: the right events, in the right order,
//! for the one conversation it asked about, with approvals it can actually
//! answer.

use atomcode_harness::agent::OnlySession;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use atomcode_harness::plugins;
use atomcode_harness::profile::Profiles;
use atomcode_harness::seams::AgentHandleSvc;
use atomcode_kernel::agent::AgentHandle;
use atomcode_kernel::event::{AgentCommand, AgentEvent, StopReason};
use atomcode_plexus::{App, ConfigTree};

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

fn scratch(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("plexus-handle-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn tree(root: &std::path::Path, script: &str, extra: &[&str]) -> ConfigTree {
    let empty_home = root.join("__no_user_skills__");
    let _ = std::fs::create_dir_all(&empty_home);
    let base = format!(
        "[[patch]]\nid = \"mcp\"\ndisabled = true\n\n\
         [[patch]]\nid = \"tool-web\"\ndisabled = true\n\n\
         [[patch]]\nid = \"session-persistence-jsonl\"\ndisabled = true\n\n\
         [[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 10, working_dir = {root:?} }}\n\n\
         [[patch]]\nid = \"skills\"\nconfig = {{ project_root = {root:?}, home = {home:?} }}\n\n\
         [[patch]]\nid = \"memory\"\nconfig = {{ project_root = {root:?} }}\n\n\
         [[patch]]\nid = \"fs\"\nconfig = {{ root = {root:?} }}\n",
        root = root.to_string_lossy(),
        home = empty_home.to_string_lossy()
    );
    let mut overlays: Vec<&str> = vec![base.as_str(), script];
    overlays.extend(extra);
    Profiles::builtin()
        .resolve("handle", &overlays)
        .unwrap_or_else(|e| panic!("handle: {e}"))
}

fn replay(steps: &str) -> String {
    format!("[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [ {steps} ] }}\n")
}

async fn start(tree: ConfigTree) -> App {
    let mut app = App::new(plugins::catalog(), tree);
    app.start().await.expect("must mount");
    app
}

fn handle_of(app: &App) -> AgentHandle {
    app.context()
        .service::<AgentHandleSvc>()
        .expect("the handle row provides `agent-handle`")
        .take()
        .expect("the handle has not been taken yet")
}

/// Read events until the turn ends, or give up. A test that hangs tells you
/// nothing; a test that times out names the events it did see.
async fn drain_turn(handle: &mut AgentHandle) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), handle.events.recv()).await {
            Ok(Some(event)) => {
                let terminal = matches!(event, AgentEvent::TurnComplete { .. });
                seen.push(event);
                if terminal {
                    return seen;
                }
            }
            Ok(None) => return seen,
            Err(_) => panic!("no TurnComplete within 10s; saw {seen:#?}"),
        }
    }
}

/// Drain a turn while approving whatever it asks about, keeping every event —
/// including the ones an approval round-trip would otherwise consume.
async fn drain_turn_approving(handle: &mut AgentHandle) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), handle.events.recv()).await {
            Ok(Some(event)) => {
                if let AgentEvent::Request { id, .. } = &event {
                    handle
                        .commands
                        .send(AgentCommand::Respond {
                            id: *id,
                            value: serde_json::json!({ "decision": "allow" }),
                        })
                        .unwrap();
                }
                let terminal = matches!(event, AgentEvent::TurnComplete { .. });
                seen.push(event);
                if terminal {
                    return seen;
                }
            }
            Ok(None) => return seen,
            Err(_) => panic!("no TurnComplete within 10s; saw {seen:#?}"),
        }
    }
}

/// The next event of a given shape, skipping whatever precedes it.
async fn next_request(handle: &mut AgentHandle) -> (u64, String, serde_json::Value) {
    loop {
        match tokio::time::timeout(Duration::from_secs(10), handle.events.recv()).await {
            Ok(Some(AgentEvent::Request { id, kind, payload })) => return (id, kind, payload),
            Ok(Some(_)) => continue,
            other => panic!("no Request arrived: {other:?}"),
        }
    }
}

fn names(events: &[AgentEvent]) -> Vec<&'static str> {
    events
        .iter()
        .map(|e| match e {
            AgentEvent::TurnStarted { .. } => "TurnStarted",
            AgentEvent::TextDelta(_) => "TextDelta",
            AgentEvent::Reasoning(_) => "Reasoning",
            AgentEvent::ToolBatchStarted { .. } => "ToolBatchStarted",
            AgentEvent::ToolBatchCompleted { .. } => "ToolBatchCompleted",
            AgentEvent::ToolStarted { .. } => "ToolStarted",
            AgentEvent::ToolResult { .. } => "ToolResult",
            AgentEvent::Usage(_) => "Usage",
            AgentEvent::Request { .. } => "Request",
            AgentEvent::Error { .. } => "Error",
            AgentEvent::Cancelled => "Cancelled",
            AgentEvent::TurnComplete { .. } => "TurnComplete",
            AgentEvent::Snapshot { .. } => "Snapshot",
            AgentEvent::Compacted { .. } => "Compacted",
            AgentEvent::CompactionStarted { .. } => "CompactionStarted",
            _ => "other",
        })
        .collect()
}

fn text_of(events: &[AgentEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

// ---- the shape a driver expects -----------------------------------------

#[tokio::test]
async fn a_message_produces_the_turn_a_driver_expects() {
    let dir = scratch("basic");
    let app = start(tree(&dir, &replay(r#"{ text = "Hello there." }"#), &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "hi".into(),
            images: Vec::new(),
        })
        .unwrap();
    let events = drain_turn(&mut handle).await;

    let seen = names(&events);
    assert_eq!(seen.first(), Some(&"TurnStarted"), "{seen:?}");
    assert_eq!(seen.last(), Some(&"TurnComplete"), "{seen:?}");
    assert_eq!(text_of(&events), "Hello there.");
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::TurnComplete {
                reason: StopReason::Stopped,
                ..
            })
        ),
        "{seen:?}"
    );
    // Usage rides along, so a driver can render a context meter without asking.
    assert!(seen.contains(&"Usage"), "{seen:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn withdrawing_one_queued_turn_preserves_the_next_request() {
    let dir = scratch("queued-turn");
    let app = start(tree(&dir, &replay(r#"{ text = "ok" }"#), &[])).await;
    let agents = app
        .context()
        .service::<atomcode_harness::seams::AgentsSvc>()
        .unwrap();
    let agent = agents.list().into_iter().next().unwrap();
    let withdrawn = agent.request_turn("withdrawn".into());
    let kept = agent.request_turn("kept".into());
    // No yield before dropping the receipt, so both inputs are still queued.
    drop(withdrawn);
    assert_eq!(
        kept.wait(Default::default()).await.unwrap(),
        StopReason::Stopped
    );
    let inputs: Vec<_> = agent
        .session()
        .events()
        .into_iter()
        .filter_map(|entry| match entry.event {
            atomcode_harness::session::SessionEvent::UserMessage { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(inputs, ["kept"]);
}

#[tokio::test]
async fn dropping_a_steer_withdraws_only_unclaimed_input() {
    use atomcode_harness::session::SessionEvent;
    let dir = scratch("drop-steer");
    let script = replay(
        r#"{ calls = [{name="write_file",args={file_path="a",content="a"}}] },
        { calls = [{name="write_file",args={file_path="b",content="b"}}] },
        { text="finished" }"#,
    );
    let app = start(tree(&dir, &script, &[])).await;
    let mut handle = handle_of(&app);
    let agent = app
        .context()
        .service::<atomcode_harness::seams::AgentsSvc>()
        .unwrap()
        .list()
        .pop()
        .unwrap();
    handle.commands.send(message("original")).unwrap();
    let (first, _, _) = next_request(&mut handle).await;
    let withdrawn = agent.request_steer("withdrawn".into());
    let claimed = agent.request_steer("folded".into());
    drop(withdrawn);
    let allow = |id| AgentCommand::Respond {
        id,
        value: serde_json::json!({"decision":"allow"}),
    };
    handle.commands.send(allow(first)).unwrap();
    let (second, _, _) = next_request(&mut handle).await;
    drop(claimed);
    handle.commands.send(allow(second)).unwrap();
    let events = drain_turn(&mut handle).await;
    assert!(matches!(
        events.last(),
        Some(AgentEvent::TurnComplete {
            reason: StopReason::Stopped,
            ..
        })
    ));
    let users: Vec<_> = agent
        .session()
        .events()
        .into_iter()
        .filter_map(|entry| match entry.event {
            SessionEvent::UserMessage { turn, text, .. } => Some((turn, text)),
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 2);
    assert_eq!(
        users,
        [
            (users[0].0, "original".into()),
            (users[0].0, "folded".into())
        ]
    );
}

#[tokio::test]
async fn tool_calls_arrive_started_then_resulted() {
    let dir = scratch("tools");
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    let script = replay(
        r#"{ text = "Reading.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
           { text = "Done." }"#,
    );
    let app = start(tree(&dir, &script, &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "read it".into(),
            images: Vec::new(),
        })
        .unwrap();
    let events = drain_turn(&mut handle).await;
    let seen = names(&events);

    let started = seen.iter().position(|n| *n == "ToolStarted");
    let result = seen.iter().position(|n| *n == "ToolResult");
    assert!(started.is_some() && result.is_some(), "{seen:?}");
    assert!(
        started < result,
        "a driver renders the call before its result: {seen:?}"
    );
    // One call is not a batch: a grouped block for a single row is noise.
    assert!(!seen.contains(&"ToolBatchStarted"), "{seen:?}");
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolResult { result } if result.content.contains("alpha")
        )),
        "the result carries what the tool produced"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_round_of_several_calls_is_one_batch() {
    use atomcode_harness::events::{ToolExec, ToolsExecute};
    use atomcode_harness::session::SessionEvent;

    #[derive(Default)]
    struct HoldFirst(tokio::sync::Notify);

    #[async_trait::async_trait]
    impl atomcode_plexus::Waterfall<ToolsExecute> for HoldFirst {
        async fn handle(
            &self,
            exec: &mut ToolExec,
            _next: atomcode_plexus::Next<'_, ToolsExecute>,
        ) -> atomcode_kernel::tool::ToolResult {
            if exec.call.arguments.contains("a.txt") {
                self.0.notified().await;
            }
            atomcode_kernel::tool::ToolResult {
                call_id: exec.call.id.clone(),
                content: exec.call.arguments.clone(),
                is_error: false,
                images: Vec::new(),
            }
        }
    }

    let dir = scratch("batch");
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    std::fs::write(dir.join("b.txt"), "beta").unwrap();
    let script = replay(
        r#"{ text = "Both.", calls = [
             { name = "read_file", args = { file_path = "a.txt" } },
             { name = "read_file", args = { file_path = "b.txt" } },
           ] },
           { text = "Done." }"#,
    );
    let app = start(tree(&dir, &script, &[])).await;
    let hold = std::sync::Arc::new(HoldFirst::default());
    let _listener = app
        .context()
        .on_waterfall::<ToolsExecute>(hold.clone(), false);
    let mut handle = handle_of(&app);
    let (session, log) = only_session(&app);
    handle
        .commands
        .send(AgentCommand::Subscribe { session, from: 0 })
        .unwrap();

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "read both".into(),
            images: Vec::new(),
        })
        .unwrap();
    let mut events = tokio::time::timeout(Duration::from_secs(10), async {
        let mut events = Vec::new();
        loop {
            let event = handle.events.recv().await.expect("event stream is open");
            let finished = matches!(&event, AgentEvent::Fact(fact) if
                matches!(fact.event, SessionEvent::ToolExecutionFinished { .. }));
            assert!(!matches!(&event, AgentEvent::ToolResult { .. }));
            events.push(event);
            if finished {
                break events;
            }
        }
    })
    .await
    .expect("the second call finishes while the first is still held");
    hold.0.notify_one();
    events.extend(drain_turn(&mut handle).await);
    let seen = names(&events);

    let opened = events.iter().find_map(|e| match e {
        AgentEvent::ToolBatchStarted { batch_id, calls } => Some((batch_id.clone(), calls.clone())),
        _ => None,
    });
    let Some((batch_id, calls)) = opened else {
        panic!("a batch should open: {seen:?}")
    };
    assert_eq!(calls.len(), 2);
    assert!(
        calls.iter().all(|c| c.parallel_safe),
        "two reads are read-only, and the label a UI shows must be true"
    );

    let closed = events.iter().find_map(|e| match e {
        AgentEvent::ToolBatchCompleted {
            batch_id,
            ok,
            total,
            ..
        } => Some((batch_id.clone(), *ok, *total)),
        _ => None,
    });
    assert_eq!(
        closed,
        Some((batch_id, 2, 2)),
        "the batch closes with the tally it opened for: {seen:?}"
    );
    let mut finished = Vec::new();
    let mut recorded = Vec::new();
    for event in &events {
        if let AgentEvent::Fact(fact) = event {
            match &fact.event {
                SessionEvent::ToolExecutionFinished { call_id, .. } => {
                    assert!(recorded.is_empty());
                    finished.push(call_id);
                }
                SessionEvent::ToolResultLogged { call_id, .. } => recorded.push(call_id),
                _ => {}
            }
        }
    }
    assert_eq!(finished.len(), 2);
    assert_eq!(recorded.len(), 2);
    assert_eq!(finished, [&calls[1].id, &calls[0].id]);
    assert_eq!(recorded, [&calls[0].id, &calls[1].id]);
    assert!(log.events().iter().all(|fact| !fact.event.is_transient()));
}

// ---- approval: the round-trip a driver has to answer --------------------

#[tokio::test]
async fn a_risky_call_is_asked_about_with_the_bytes_that_will_run() {
    let dir = scratch("approve");
    let script = replay(
        r#"{ text = "Writing.", calls = [ { name = "write_file", args = { file_path = "out.txt", content = "written" } } ] },
           { text = "Done." }"#,
    );
    let app = start(tree(&dir, &script, &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "write it".into(),
            images: Vec::new(),
        })
        .unwrap();

    let (id, kind, payload) = next_request(&mut handle).await;
    assert_eq!(kind, "approval");
    assert_eq!(payload["tool"], "write_file");
    // The exact argument bytes, not a rendering of them: approving one call and
    // running another is the failure this contract exists to prevent.
    let args: serde_json::Value = serde_json::from_str(payload["args"].as_str().unwrap()).unwrap();
    assert_eq!(args["content"], "written");

    handle
        .commands
        .send(AgentCommand::Respond {
            id,
            value: serde_json::json!({ "decision": "allow" }),
        })
        .unwrap();
    drain_turn(&mut handle).await;

    assert_eq!(
        std::fs::read_to_string(dir.join("out.txt")).unwrap(),
        "written",
        "an approved call runs"
    );

    // And the decision is a fact, not only a round-trip that happened. This is
    // the path a daemon, an ACP session and every remote driver take — the
    // question goes out as an `approval` request and the answer comes back on
    // the agent's command stream — so a client that connects *later* has no way
    // to learn what was allowed unless the log has it. The driver protocol is
    // untouched: same request, same `{"decision": …}` response.
    let logged: Vec<_> = app
        .context()
        .only_session()
        .unwrap()
        .events()
        .into_iter()
        .map(|e| e.event)
        .collect();
    let asked: Vec<_> = logged
        .iter()
        .filter_map(|e| match e {
            atomcode_harness::session::SessionEvent::Asked { question, .. } => Some(question),
            _ => None,
        })
        .collect();
    assert_eq!(asked.len(), 1, "the question reached the log: {logged:?}");
    assert_eq!(
        asked[0].about.as_ref().map(|a| a.tool.as_str()),
        Some("write_file"),
        "with the call it is about"
    );
    let answered: Vec<_> = logged
        .iter()
        .filter_map(|e| match e {
            atomcode_harness::session::SessionEvent::Answered { answer, by, .. } => {
                Some((answer, by))
            }
            _ => None,
        })
        .collect();
    assert_eq!(answered.len(), 1, "and so did the answer: {logged:?}");
    assert_eq!(
        answered[0].0.as_deref(),
        Some(atomcode_harness::seams::ANSWER_ALLOW),
        "as the value the person chose, not this row's `PermissionDecision`"
    );
    assert_eq!(
        answered[0].1, "the connected driver",
        "and which front end answered — the driver's own name for itself"
    );
}

/// In auto mode nobody is asked: no approval goes out to the driver, the call
/// runs, and the log still has the exchange — answered by
/// [`ANSWERED_BY_MODE`], read from the mode itself, so a screen can tell it
/// from a person's choice and no answer can claim it.
///
/// [`ANSWERED_BY_MODE`]: atomcode_harness::seams::ANSWERED_BY_MODE
#[tokio::test]
async fn in_auto_mode_nobody_is_asked_and_the_log_says_so() {
    let dir = scratch("by-mode");
    let script = replay(
        r#"{ text = "Writing.", calls = [ { name = "write_file", args = { file_path = "out.txt", content = "written" } } ] },
           { text = "Done." }"#,
    );
    let app = start(tree(&dir, &script, &[])).await;
    let modes = atomcode_harness::seams::Modes {
        plan: Default::default(),
        accept_edits: Default::default(),
        auto: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
    };
    let _ = app
        .context()
        .provide::<atomcode_harness::seams::ModesSvc>(std::sync::Arc::new(modes));
    let mut handle = handle_of(&app);
    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "write it".into(),
            images: Vec::new(),
        })
        .unwrap();
    let seen = drain_turn(&mut handle).await;
    assert!(
        !seen.iter().any(|e| matches!(e, AgentEvent::Request { .. })),
        "nobody was asked: {seen:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("out.txt")).unwrap(),
        "written"
    );
    let logged: Vec<_> = app
        .context()
        .only_session()
        .unwrap()
        .events()
        .into_iter()
        .map(|e| e.event)
        .collect();
    let asked = logged
        .iter()
        .filter(|e| matches!(e, atomcode_harness::session::SessionEvent::Asked { .. }))
        .count();
    let answered: Vec<_> = logged
        .iter()
        .filter_map(|e| match e {
            atomcode_harness::session::SessionEvent::Answered { answer, by, .. } => {
                Some((answer.clone(), by.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(asked, 1, "{logged:?}");
    assert_eq!(
        answered,
        vec![(
            Some(atomcode_harness::seams::ANSWER_ALLOW.to_string()),
            atomcode_harness::seams::ANSWERED_BY_MODE.to_string()
        )]
    );
}

#[tokio::test]
async fn a_refused_call_does_not_run_and_the_model_is_told() {
    let dir = scratch("deny");
    let script = replay(
        r#"{ text = "Writing.", calls = [ { name = "write_file", args = { file_path = "out.txt", content = "no" } } ] },
           { text = "Understood." }"#,
    );
    let app = start(tree(&dir, &script, &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "write it".into(),
            images: Vec::new(),
        })
        .unwrap();
    let (id, _, _) = next_request(&mut handle).await;
    handle
        .commands
        .send(AgentCommand::Respond {
            id,
            value: serde_json::json!({ "decision": "deny" }),
        })
        .unwrap();
    let events = drain_turn(&mut handle).await;

    assert!(!dir.join("out.txt").exists(), "a refused call must not run");
    // Refusing is *returning a result*: history stays pairable and the model
    // learns why, instead of the turn dying with a dangling call.
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolResult { result } if result.is_error
        )),
        "the refusal reaches the model as the call's result"
    );
}

#[tokio::test]
async fn an_unanswered_question_is_a_refusal_not_a_wait() {
    let dir = scratch("silent");
    let script = replay(
        r#"{ text = "Writing.", calls = [ { name = "write_file", args = { file_path = "out.txt", content = "no" } } ] },
           { text = "Understood." }"#,
    );
    // A driver that has gone away must not hold a turn open forever.
    let impatient = "[[patch]]\nid = \"ui\"\nconfig = { ask_timeout_secs = 1 }\n";
    let app = start(tree(&dir, &script, &[impatient])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "write it".into(),
            images: Vec::new(),
        })
        .unwrap();
    let events = drain_turn(&mut handle).await;

    assert!(
        !dir.join("out.txt").exists(),
        "no answer is never consent: {:?}",
        names(&events)
    );
}

#[tokio::test]
async fn allow_always_stops_it_being_asked_twice() {
    let dir = scratch("always");
    let call = r#"{ name = "write_file", args = { file_path = "out.txt", content = "x" } }"#;
    let script = replay(&format!(
        r#"{{ text = "One.", calls = [ {call} ] }},
           {{ text = "Two.", calls = [ {call} ] }},
           {{ text = "Done." }}"#
    ));
    let app = start(tree(&dir, &script, &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "write twice".into(),
            images: Vec::new(),
        })
        .unwrap();
    let (id, _, _) = next_request(&mut handle).await;
    handle
        .commands
        .send(AgentCommand::Respond {
            id,
            value: serde_json::json!({ "decision": "allow_always" }),
        })
        .unwrap();
    let events = drain_turn(&mut handle).await;

    let asked = names(&events).iter().filter(|n| **n == "Request").count();
    assert_eq!(
        asked,
        0,
        "the identical call must not be asked about again: {:?}",
        names(&events)
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ToolResult { .. }))
            .count(),
        2,
        "both calls ran"
    );
}

// ---- lifecycle ----------------------------------------------------------

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn malformed_tool_names_get_one_retry_despite_changing_suffixes() {
    let dir = scratch("malformed-tool-name");
    std::fs::write(dir.join("input.txt"), "CORRECTED_CALL_RAN").unwrap();
    let script = replay(
        r#"{ calls = [ { name = "todowriteitr=1</arg_value>", args = {} } ] },
           { calls = [ { name = "todowriteitr=2</arg_value>", args = {} } ] },
           { calls = [ { name = "read_file</arg_key>", args = {} } ] },
           { calls = [ { name = "read_file", args = { file_path = "input.txt" } },
                       { name = "todowriteitr=3</arg_value>", args = {} } ] },
           { text = "Corrected." }"#,
    );
    let app = start(tree(&dir, &script, &[])).await;
    let mut handle = handle_of(&app);
    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "Update the list".into(),
            images: Vec::new(),
        })
        .unwrap();
    let events = drain_turn(&mut handle).await;
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::TurnComplete {
                reason: StopReason::ToolLoopDetected,
                ..
            })
        ),
        "{events:?}"
    );
    let errors: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolResult { result, .. } if result.is_error => {
                Some(result.content.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[0].contains("Retry using an exact name"));
    assert!(errors[1].contains("malformed tool names again"));
    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "Continue".into(),
            images: Vec::new(),
        })
        .unwrap();
    let next = drain_turn(&mut handle).await;
    assert!(
        next.iter().any(|event| matches!(event,
            AgentEvent::ToolResult { result }
                if !result.is_error && result.content.contains("CORRECTED_CALL_RAN")
        )),
        "{next:?}"
    );
    assert!(
        matches!(
            next.last(),
            Some(AgentEvent::TurnComplete {
                reason: StopReason::Stopped,
                ..
            })
        ),
        "{next:?}"
    );
}

#[tokio::test]
async fn a_cancelled_turn_ends_and_the_next_one_still_runs() {
    let dir = scratch("cancel");
    // Several tool rounds, so the cancel lands inside the turn wherever the
    // scheduler happens to be — a one-round script would make this a race
    // between a channel send and the loop's own progress. Each round reads a
    // *different* file, so the tool-loop guard has nothing to fire on and the
    // only thing that can end this turn early is the cancel.
    let files = ["a", "b", "c", "d", "e", "f", "g", "h"];
    for name in files {
        std::fs::write(dir.join(format!("{name}.txt")), name).unwrap();
    }
    let script = replay(
        &files
            .iter()
            .map(|name| {
                format!(
                    r#"{{ text = "Reading {name}.", calls = [ {{ name = "read_file", args = {{ file_path = "{name}.txt" }} }} ] }}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",\n"),
    );
    let app = start(tree(&dir, &script, &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "go".into(),
            images: Vec::new(),
        })
        .unwrap();
    // Cancel once the turn is demonstrably under way, so this is a real
    // interruption rather than a race with the first request.
    loop {
        match tokio::time::timeout(Duration::from_secs(10), handle.events.recv()).await {
            Ok(Some(AgentEvent::ToolResult { .. })) => break,
            Ok(Some(_)) => continue,
            other => panic!("the turn never reached a tool result: {other:?}"),
        }
    }
    handle.commands.send(AgentCommand::Cancel).unwrap();
    let first = drain_turn(&mut handle).await;

    assert!(
        matches!(
            first.last(),
            Some(AgentEvent::TurnComplete {
                reason: StopReason::Cancelled,
                ..
            })
        ),
        "the turn must end because it was cancelled, not because it ran out: {:?}",
        names(&first)
    );
    assert!(
        names(&first).contains(&"Cancelled"),
        "a driver is told the turn was interrupted, not that it simply ended"
    );

    // The whole point: a cancel stops a turn, it does not retire the agent.
    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "again".into(),
            images: Vec::new(),
        })
        .unwrap();
    let second = drain_turn(&mut handle).await;
    assert!(
        matches!(
            second.last(),
            Some(AgentEvent::TurnComplete {
                reason: StopReason::Stopped,
                ..
            })
        ),
        "{:?}",
        names(&second)
    );
}

/// Everything the handle says for `window`, or until it goes quiet for good.
async fn collect_for(handle: &mut AgentHandle, window: Duration) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + window;
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, handle.events.recv()).await {
        seen.push(event);
    }
    seen
}

/// A stop takes back what was queued behind the turn it stops.
///
/// A person who typed while the agent worked and then pressed stop used to
/// watch it stop and start straight back up on what they had typed: the
/// message sat in the inbox, and the end of the stopped turn is exactly when a
/// waiting message opens the next one. The engine this replaced cleared its
/// steer buffer on cancel, and front ends still drop their steering panel on
/// that understanding.
#[tokio::test]
async fn a_stop_takes_back_what_was_waiting_behind_the_turn() {
    let dir = scratch("stand-down");
    // Parked on an approval: nothing the turn does can claim the second
    // message before the stop lands, so what happens to it is the pump's doing
    // alone.
    let script = replay(
        r#"{ text = "Writing.", calls = [ { name = "write_file", args = { file_path = "out.txt", content = "x" } } ] },
           { text = "Answering what was typed." }"#,
    );
    let app = start(tree(&dir, &script, &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "write it".into(),
            images: Vec::new(),
        })
        .unwrap();
    next_request(&mut handle).await;
    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "and then this".into(),
            images: Vec::new(),
        })
        .unwrap();
    handle.commands.send(AgentCommand::Cancel).unwrap();

    let stopped = drain_turn(&mut handle).await;
    assert!(
        matches!(
            stopped.last(),
            Some(AgentEvent::TurnComplete {
                reason: StopReason::Cancelled,
                ..
            })
        ),
        "{:?}",
        names(&stopped)
    );
    let after = collect_for(&mut handle, Duration::from_millis(500)).await;
    assert!(
        !names(&after).contains(&"TurnStarted"),
        "the agent started again on what was queued before the stop: {:?}",
        names(&after)
    );
    assert!(
        !std::fs::exists(dir.join("out.txt")).unwrap(),
        "the refused write must not have run"
    );
}

/// A stop sent right behind a message stops the turn that message starts.
///
/// Enter then esc. The message lands in the inbox and the pump spawns a turn
/// for it; the cancel arrives before that turn has opened — before the pump
/// has even spawned it, as often as not. It used to be dropped either way (an
/// idle agent has no turn to stop, and a turn opening mints a fresh token), and
/// the turn ran in full while the driver had been told it was cancelled.
#[tokio::test]
async fn a_stop_right_behind_a_message_stops_that_message_s_turn() {
    // Many tries, because which of the two windows it lands in is the
    // scheduler's choice; either must stop the turn.
    for attempt in 0..10 {
        let dir = scratch(&format!("enter-esc-{attempt}"));
        let script = replay(
            r#"{ text = "Writing.", calls = [ { name = "write_file", args = { file_path = "out.txt", content = "x" } } ] },
               { text = "Done." }"#,
        );
        let app = start(tree(&dir, &script, &[])).await;
        let mut handle = handle_of(&app);

        handle
            .commands
            .send(AgentCommand::SendMessage {
                text: "write it".into(),
                images: Vec::new(),
            })
            .unwrap();
        handle.commands.send(AgentCommand::Cancel).unwrap();
        handle.commands.send(AgentCommand::Snapshot).unwrap();

        let seen = collect_for(&mut handle, Duration::from_millis(300)).await;
        let said = names(&seen);
        assert!(
            !said.contains(&"Request"),
            "attempt {attempt}: the stopped turn went on to ask for approval: {said:?}"
        );
        assert!(
            !seen.iter().any(|e| matches!(
                e,
                AgentEvent::TurnComplete {
                    reason: StopReason::Stopped,
                    ..
                }
            )),
            "attempt {attempt}: the turn ran to its end: {said:?}"
        );
        assert!(
            said.contains(&"Snapshot"),
            "attempt {attempt}: the snapshot behind the stop is owed an answer: {said:?}"
        );
        drop(app);
    }
}

/// A tool that does not observe its cancel — the kind that keeps a turn alive
/// after everyone has agreed it should end (an MCP server that will answer in
/// its own time, a walk over a network mount).
struct NeverReturns;

#[async_trait::async_trait]
impl atomcode_kernel::tool::Tool for NeverReturns {
    fn name(&self) -> &str {
        "never_returns"
    }
    fn description(&self) -> &str {
        "Never comes back."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }
    fn read_only_hint(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _args: &str,
        _ctx: &atomcode_kernel::tool::ToolContext,
    ) -> atomcode_kernel::tool::ToolResult {
        std::future::pending().await
    }
}

struct NeverReturnsRow;

#[async_trait::async_trait]
impl atomcode_plexus::Plugin for NeverReturnsRow {
    fn name(&self) -> &'static str {
        "test-never-returns"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _config: &serde_json::Value,
    ) -> Result<(), String> {
        let tools = ctx
            .require::<atomcode_harness::seams::ToolsSvc>()
            .map_err(|e| e.to_string())?;
        tools.register(std::sync::Arc::new(NeverReturns))?;
        Ok(())
    }
}

/// A turn that will not end does not outlive the pump that drove it.
///
/// Stopping is cooperative, and a tool may simply not take part. The pump used
/// to wait for such a turn without limit — so the runtime owner above it gave up
/// after five seconds and aborted *the pump*, which left the turn itself running:
/// a task with no driver, still able to call tools and write to a session that
/// may since have been undone or replaced.
#[tokio::test]
async fn a_turn_that_will_not_end_does_not_outlive_its_pump() {
    let dir = scratch("orphan-turn");
    let mut registry = plugins::catalog();
    registry.register(std::sync::Arc::new(NeverReturnsRow));
    let tree = tree(
        &dir,
        &replay(
            r#"{ text = "Going.", calls = [ { name = "never_returns", args = { } } ] },
               { text = "unreachable" }"#,
        ),
        &[r#"[[insert]]
name = "test-never-returns"
"#],
    );
    let mut app = App::new(registry, tree);
    app.start().await.expect("must mount");
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "go".into(),
            images: Vec::new(),
        })
        .unwrap();
    loop {
        match tokio::time::timeout(Duration::from_secs(5), handle.events.recv()).await {
            Ok(Some(AgentEvent::ToolStarted { .. })) => break,
            Ok(Some(_)) => continue,
            other => panic!("the tool never started: {other:?}"),
        }
    }

    handle.commands.send(AgentCommand::Shutdown).unwrap();
    tokio::time::timeout(Duration::from_secs(8), handle.task)
        .await
        .expect("the pump waited on a turn that was never going to end")
        .expect("the pump panicked");
}

/// A compaction whose summary never comes back, mounted as a row so the pump
/// can be watched with one in flight.
struct NeverSummarises;

#[async_trait::async_trait]
impl atomcode_harness::seams::Compaction for NeverSummarises {
    fn describe(&self) -> String {
        "never answers".into()
    }
    async fn compact(
        &self,
        _log: &atomcode_harness::session::SessionLog,
        _ask: &atomcode_harness::seams::CompactionAsk,
    ) -> Option<atomcode_harness::seams::CompactionDecision> {
        std::future::pending().await
    }
}

struct NeverSummarisesRow;

#[async_trait::async_trait]
impl atomcode_plexus::Plugin for NeverSummarisesRow {
    fn name(&self) -> &'static str {
        "test-never-summarises"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _config: &serde_json::Value,
    ) -> Result<(), String> {
        let _ = ctx
            .provide::<atomcode_harness::seams::CompactionSvc>(std::sync::Arc::new(NeverSummarises))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// A summary can be stopped, and the pump goes on reading while one is written.
///
/// `/compact` used to run inside the pump: for as long as the model took, the
/// pump read no commands at all — so the one command that could stop it could
/// not even be taken off the channel, and everything behind it (a snapshot the
/// runtime waits on for its own terminal) waited too.
#[tokio::test]
async fn a_summary_is_stoppable_and_the_pump_keeps_reading_while_it_runs() {
    let dir = scratch("compact-stop");
    let mut registry = plugins::catalog();
    registry.register(std::sync::Arc::new(NeverSummarisesRow));
    let tree = tree(
        &dir,
        &replay(r#"{ text = "unused" }"#),
        &[r#"[[patch]]
id = "compaction-tail"
name = "test-never-summarises"
"#],
    );
    let mut app = App::new(registry, tree);
    app.start().await.expect("must mount");
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::Compact { focus: None })
        .unwrap();
    loop {
        match tokio::time::timeout(Duration::from_secs(5), handle.events.recv()).await {
            Ok(Some(AgentEvent::CompactionStarted { .. })) => break,
            Ok(Some(_)) => continue,
            other => panic!("the compaction never started: {other:?}"),
        }
    }

    // Read while it is being written: a snapshot queued behind it, and the stop.
    handle.commands.send(AgentCommand::Snapshot).unwrap();
    handle.commands.send(AgentCommand::Cancel).unwrap();

    let mut said = Vec::new();
    let mut stopped = false;
    let mut snapshotted = false;
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_secs(5), handle.events.recv()).await
    {
        match event {
            AgentEvent::CompactionFailed { .. } => stopped = true,
            AgentEvent::Snapshot { .. } => snapshotted = true,
            other => said.push(other),
        }
        if stopped && snapshotted {
            break;
        }
    }
    assert!(stopped, "the summary was never stopped: {:?}", names(&said));
    assert!(
        snapshotted,
        "the snapshot queued behind it was never answered: {:?}",
        names(&said)
    );
}

/// A stop ends the compaction that runs and the one waiting behind it, and both are
/// reported as stopped: neither failed.
#[tokio::test]
async fn a_compaction_still_waiting_its_turn_is_stopped_not_failed() {
    let dir = scratch("compact-stop-queued");
    let mut registry = plugins::catalog();
    registry.register(std::sync::Arc::new(NeverSummarisesRow));
    let tree = tree(
        &dir,
        &replay(r#"{ text = "unused" }"#),
        &[r#"[[patch]]
id = "compaction-tail"
name = "test-never-summarises"
"#],
    );
    let mut app = App::new(registry, tree);
    app.start().await.expect("must mount");
    let mut handle = handle_of(&app);
    for focus in [None, Some("the second".to_string())] {
        handle
            .commands
            .send(AgentCommand::Compact { focus })
            .unwrap();
    }
    handle
        .commands
        .send(AgentCommand::Tagged {
            id: "stop".into(),
            command: Box::new(AgentCommand::Cancel),
        })
        .unwrap();

    let mut said = Vec::new();
    let mut ended = Vec::new();
    let mut accepted = false;
    while ended.len() < 2 || !accepted {
        match tokio::time::timeout(Duration::from_secs(5), handle.events.recv()).await {
            Ok(Some(AgentEvent::CompactionFailed { error, .. })) => ended.push(error),
            Ok(Some(AgentEvent::Accepted { command, .. })) if command == "stop" => accepted = true,
            Ok(Some(other)) => said.push(other),
            _ => panic!(
                "ended {ended:?}, stop accepted {accepted}: {:?}",
                names(&said)
            ),
        }
    }
    assert!(ended.iter().all(|error| error.is_stopped()), "{ended:?}");
}

/// A turn that is being stopped does not get to ask.
///
/// The stop refuses the questions already waiting. One asked *after* it — a
/// hook that was still running when the person pressed stop finishes, and the
/// call it gated goes to approval — used to go out to the driver and wait for
/// an answer from someone who had already said stop, holding the turn (and the
/// screen's "stopping") open until they answered it.
#[tokio::test]
async fn a_turn_being_stopped_does_not_get_to_ask() {
    use atomcode_harness::seams::{AgentsSvc, ApprovalSvc, Decision, ToolsSvc};

    let dir = scratch("ask-after-stop");
    let app = start(tree(&dir, &replay(r#"{ text = "unused" }"#), &[])).await;
    let mut handle = handle_of(&app);
    let agent = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .list()
        .into_iter()
        .next()
        .expect("the handle drives an agent");
    // Where a late hook leaves things: the turn is stopping, and a call it
    // gated is about to be decided.
    agent.begin_turn();
    agent.interrupt();

    let ctx = agent.ctx().clone();
    let tool = ctx
        .service::<ToolsSvc>()
        .unwrap()
        .get("write_file")
        .expect("write_file is mounted");
    let policy = ctx.service::<ApprovalSvc>().unwrap();
    let call = atomcode_kernel::tool::ToolCall {
        id: "late".into(),
        name: "write_file".into(),
        arguments: r#"{"file_path":"out.txt","content":"x"}"#.into(),
    };
    let decided = tokio::time::timeout(
        Duration::from_secs(2),
        atomcode_harness::agent::as_agent(ctx, async move { policy.decide(&call, &tool).await }),
    )
    .await;
    assert!(
        matches!(decided, Ok(Decision::Deny(_))),
        "a stopping turn's question must be refused, not left waiting: {decided:?}"
    );
    let said = collect_for(&mut handle, Duration::from_millis(100)).await;
    assert!(
        !names(&said).contains(&"Request"),
        "and nobody is asked it: {:?}",
        names(&said)
    );
    agent.end_turn();
}

#[tokio::test]
async fn shutdown_closes_the_stream_and_ends_the_task() {
    let dir = scratch("shutdown");
    let app = start(tree(&dir, &replay(r#"{ text = "ok" }"#), &[])).await;
    let mut handle = handle_of(&app);

    handle.commands.send(AgentCommand::Shutdown).unwrap();
    // A driver reading to the end must actually see an end: the projection
    // listener holds a sender, so nothing closes unless it is revoked.
    let closed = tokio::time::timeout(Duration::from_secs(10), async {
        while handle.events.recv().await.is_some() {}
    })
    .await;
    assert!(closed.is_ok(), "the event stream never closed");
    assert!(
        tokio::time::timeout(Duration::from_secs(10), handle.task)
            .await
            .is_ok(),
        "the handle's task never finished"
    );
}

#[tokio::test]
async fn a_snapshot_answers_with_the_conversation() {
    let dir = scratch("snapshot");
    let app = start(tree(&dir, &replay(r#"{ text = "Hello." }"#), &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "hi".into(),
            images: Vec::new(),
        })
        .unwrap();
    drain_turn(&mut handle).await;
    handle.commands.send(AgentCommand::Snapshot).unwrap();

    let snapshot = loop {
        match tokio::time::timeout(Duration::from_secs(10), handle.events.recv()).await {
            Ok(Some(AgentEvent::Snapshot { snapshot })) => break snapshot,
            Ok(Some(_)) => continue,
            other => panic!("no snapshot: {other:?}"),
        }
    };
    let texts: Vec<_> = snapshot.messages.iter().map(|m| m.text.clone()).collect();
    assert!(texts.iter().any(|t| t == "hi"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "Hello."), "{texts:?}");
}

// ---- provenance ---------------------------------------------------------

#[tokio::test]
async fn a_synthetic_message_runs_a_turn_without_becoming_something_the_user_said() {
    let dir = scratch("synthetic");
    let app = start(tree(&dir, &replay(r#"{ text = "Continuing." }"#), &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendSyntheticMessage {
            text: "carry on".into(),
        })
        .unwrap();
    let events = drain_turn(&mut handle).await;
    assert_eq!(text_of(&events), "Continuing.", "it really ran a turn");

    let log = app.context().only_session().unwrap();
    let logged = log.events();
    assert!(
        logged.iter().any(|e| matches!(
            &e.event,
            atomcode_harness::session::SessionEvent::Injected { text, .. } if text == "carry on"
        )),
        "the harness's own prompt is logged as the harness's"
    );
    assert!(
        !logged.iter().any(|e| matches!(
            &e.event,
            atomcode_harness::session::SessionEvent::UserMessage { text, .. } if text == "carry on"
        )),
        "and never as something the user typed"
    );
    // It is still model-visible — hiding it from the model would make the turn
    // an empty request.
    assert!(
        log.derive_messages().iter().any(|m| m.text == "carry on"),
        "a synthetic prompt still reaches the model"
    );
}

/// A job this conversation started elsewhere reports back: it runs a turn like
/// anything else that wakes the agent, and the log says WHOSE words they are —
/// the session that sent them, never the person.
///
/// The provenance is the whole point of the command: the same words sent as a
/// `SendMessage` would be read, replayed and obeyed as something the user said,
/// which is what a driver writing `deliver_home` used to do.
#[tokio::test]
async fn a_note_from_another_session_is_logged_as_that_sessions_and_runs_a_turn() {
    let dir = scratch("peer-note");
    let app = start(tree(&dir, &replay(r#"{ text = "Noted." }"#), &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::PeerNote {
            from: "bg-7".into(),
            text: "the review came back".into(),
        })
        .unwrap();
    let events = drain_turn(&mut handle).await;
    assert_eq!(text_of(&events), "Noted.", "it really ran a turn");

    let log = app.context().only_session().unwrap();
    let logged = log.events();
    assert!(
        logged.iter().any(|e| matches!(
            &e.event,
            atomcode_harness::session::SessionEvent::Injected {
                text,
                origin: atomcode_harness::session::InjectionOrigin::Peer { from, outside, .. },
                ..
            } if text == "the review came back" && from == "bg-7" && *outside
        )),
        "the note is logged as the sending session's, named by session id"
    );
    assert!(
        !logged.iter().any(|e| matches!(
            &e.event,
            atomcode_harness::session::SessionEvent::UserMessage { text, .. }
                if text == "the review came back"
        )),
        "and never as something the person typed"
    );
    // Still model-visible, and framed as another session's word rather than the
    // person's: hiding it would leave the turn it woke with nothing to answer.
    assert!(
        log.derive_messages()
            .iter()
            .any(|m| m.text.contains("the review came back") && m.text.contains("bg-7")),
        "a peer note reaches the model, and says who sent it"
    );
}

// ---- one conversation ---------------------------------------------------

#[tokio::test]
async fn a_delegated_child_does_not_appear_in_the_parents_stream() {
    let dir = scratch("subagent");
    // The parent delegates once; the child answers with words no one else
    // says. Every listener above them sees both logs — that is what one-way
    // realm visibility means — so the session filter is the only thing keeping
    // the driver's transcript to one conversation.
    //
    // The replay cursor is shared, so the middle entry is the child's answer.
    let script = replay(
        r#"{ text = "Delegating.", calls = [ { name = "task", args = { task = "look", instructions = "look around" } } ] },
           { text = "CHILDONLY." },
           { text = "Parent done." }"#,
    );
    let delegating = "[[patch]]\nid = \"subagent-in-process\"\ndisabled = false\n";
    let app = start(tree(&dir, &script, &[delegating])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "delegate".into(),
            images: Vec::new(),
        })
        .unwrap();
    // Delegation is a risky call like any other, and this front end is the one
    // being asked.
    let events = drain_turn_approving(&mut handle).await;
    let seen = names(&events);

    assert_eq!(
        seen.iter().filter(|n| **n == "TurnStarted").count(),
        1,
        "the child's turn is the child's: {seen:?}"
    );
    assert_eq!(
        seen.iter().filter(|n| **n == "TurnComplete").count(),
        1,
        "{seen:?}"
    );
    assert!(
        !text_of(&events).contains("CHILDONLY"),
        "the child's own words must not stream into the parent's transcript: {:?}",
        text_of(&events)
    );
    // The parent still learns what the child produced — through the tool
    // result, which is the only channel delegation is supposed to have.
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolResult { result } if result.content.contains("CHILDONLY")
        )),
        "delegation reports back through its result"
    );
}

/// A hint carries no session on the wire, so only the driver's own
/// conversation may use the channel: a child's would read as the parent's.
#[tokio::test]
async fn a_hint_reaches_the_driver_only_from_its_own_conversation() {
    use atomcode_harness::seams::{AgentNoticeSinkSvc, AgentsSvc};
    let dir = scratch("hint");
    let app = start(tree(&dir, &replay(r#"{ text = "Hi." }"#), &[])).await;
    let mut handle = handle_of(&app);
    let lead = app.context().only_session().unwrap();
    let _child = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .create(
            &app.context(),
            atomcode_harness::agent::CreateAgent::new()
                .id("the-child")
                .parent(lead.id()),
        )
        .await
        .unwrap();

    let sink = app.context().service::<AgentNoticeSinkSvc>().unwrap();
    sink.hint("the-child", "about the child".into());
    sink.hint(lead.id(), "about the lead".into());
    handle.commands.send(message("hi")).unwrap();
    let hints: Vec<String> = drain_turn(&mut handle)
        .await
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::Hint(detail) => Some(detail),
            _ => None,
        })
        .collect();
    assert_eq!(hints, ["about the lead"]);
    assert!(
        !lead.events().iter().any(|logged| matches!(
            logged.event,
            atomcode_harness::session::SessionEvent::Notice { .. }
        )),
        "a hint is not a fact of the session"
    );
}

// ---- the fold, on its own -----------------------------------------------

/// Some gateways send the usage report with the prompt left at zero. The context
/// is then as last measured, as in a round without a report, and not empty.
#[test]
fn a_report_without_a_prompt_does_not_empty_the_context() {
    let usage = |round, prompt| atomcode_harness::session::SessionEvent::Usage {
        turn: 1,
        round,
        usage: atomcode_kernel::stream::TokenUsage {
            prompt,
            completion: 7,
            cached: 0,
        },
    };
    let used: Vec<_> = atomcode_harness::plugins::handle::replay(
        &[usage(1, 32_000), usage(2, 0), usage(3, 33_000)],
        128_000,
    )
    .into_iter()
    .filter_map(|event| match event {
        AgentEvent::Usage(meta) => Some((meta.used_tokens, meta.utilization, meta.tokens.prompt)),
        _ => None,
    })
    .collect();
    assert_eq!(
        used,
        [
            (32_000, 0.25, 32_000),
            (32_000, 0.25, 0),
            (33_000, 33_000.0 / 128_000.0, 33_000)
        ]
    );
}

#[test]
fn the_projection_is_a_pure_fold_over_the_log() {
    use atomcode_harness::plugins::handle::replay as project;
    use atomcode_harness::seams::StopReason as Harness;
    use atomcode_harness::session::SessionEvent as Fact;
    use atomcode_kernel::tool::ToolCall;

    let call = |id: &str, name: &str| ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: "{}".into(),
    };
    let events = project(
        &[
            Fact::TurnStart { turn: 1 },
            Fact::UserMessage {
                turn: 1,
                text: "hi".into(),
                images: Vec::new(),
            },
            Fact::AssistantChunk {
                turn: 1,
                round: 1,
                delta: "He".into(),
                reasoning: false,
            },
            Fact::AssistantChunk {
                turn: 1,
                round: 1,
                delta: "llo".into(),
                reasoning: false,
            },
            Fact::AssistantMessage {
                turn: 1,
                round: 1,
                text: "Hello".into(),
                reasoning: String::new(),
                tool_calls: vec![call("a", "read_file"), call("b", "read_file")],
                reasoning_blocks: Vec::new(),
                meta: None,
            },
            // Both calls got past the gates, so both are recorded as started.
            // The assistant message above says only that the model ASKED — a
            // refused call would have a result here and no start, which is the
            // whole reason this is a fact rather than a derivation.
            Fact::ToolStarted {
                turn: 1,
                round: 1,
                call: call("a", "read_file"),
            },
            Fact::ToolStarted {
                turn: 1,
                round: 1,
                call: call("b", "read_file"),
            },
            Fact::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "a".into(),
                content: "ok".into(),
                is_error: false,
                images: Vec::new(),
            },
            Fact::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "b".into(),
                content: "boom".into(),
                is_error: true,
                images: Vec::new(),
            },
            Fact::StepEnd {
                turn: 1,
                step: 1,
                tool_calls: 2,
            },
            Fact::TurnEnd {
                turn: 1,
                stop: Harness::Cancelled,
                error: None,
            },
        ],
        1000,
    );

    assert_eq!(
        names(&events),
        vec![
            "TurnStarted",
            "TextDelta",
            "TextDelta",
            // The log holds no `Usage` for this round — the fixture's provider
            // reported none — and the round happened all the same. A driver
            // that counts rounds by `Usage` (ACP starts a message per round)
            // must hear of it, so the fold reports one with what it knows.
            "Usage",
            "ToolBatchStarted",
            "ToolStarted",
            "ToolStarted",
            "ToolResult",
            "ToolResult",
            "ToolBatchCompleted",
            "Cancelled",
            "TurnComplete",
        ]
    );
    // The tally counts what succeeded, not what was attempted.
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolBatchCompleted {
            ok: 1,
            total: 2,
            ..
        }
    )));
    // A user message is what the driver just sent; echoing it back would render
    // it twice.
    assert!(!names(&events).contains(&"TextDelta_user"));
}

#[test]
fn a_call_that_never_ran_never_reads_as_started() {
    use atomcode_harness::plugins::handle::replay as project;
    use atomcode_harness::session::SessionEvent as Fact;
    use atomcode_kernel::tool::ToolCall;

    // A gate refused it: the model asked, a result came back, and in between
    // nothing started. The driver must be told exactly that.
    //
    // This used to be impossible to express. `ToolStarted` was derived from the
    // assistant message, which is committed before approval, plan mode, the
    // workspace gates or a user's hook have had a say — so every refused call
    // read as one that began and instantly failed, and a write read as under
    // way before the person was asked to allow it.
    let events = project(
        &[
            Fact::AssistantMessage {
                turn: 1,
                round: 1,
                text: String::new(),
                reasoning: String::new(),
                tool_calls: vec![ToolCall {
                    id: "a".into(),
                    name: "bash".into(),
                    arguments: "{}".into(),
                }],
                reasoning_blocks: Vec::new(),
                meta: None,
            },
            Fact::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "a".into(),
                content: "Refused: the user declined".into(),
                is_error: true,
                images: Vec::new(),
            },
        ],
        1000,
    );

    // `Usage` because the round is reported whether or not the provider counted
    // tokens; what this scenario is about is the absent `ToolStarted`.
    assert_eq!(names(&events), vec!["Usage", "ToolResult"]);
}

#[test]
fn a_failure_never_projects_as_a_clean_stop() {
    use atomcode_harness::plugins::handle::replay as project;
    use atomcode_harness::seams::StopReason as Harness;
    use atomcode_harness::session::SessionEvent as Fact;

    // Once the reason with no counterpart in the driver's vocabulary, folded into
    // `ProviderError` on the way out. There is one `StopReason` now
    // (`docs/adr/0021` §6), so the driver is told the cause itself — and it must
    // still be impossible to read as success.
    let events = project(
        &[Fact::TurnEnd {
            turn: 1,
            stop: Harness::InvariantViolated,
            error: Some("model-visible content is not in the log".into()),
        }],
        1000,
    );
    assert_eq!(names(&events), vec!["Error", "TurnComplete"]);
    assert!(matches!(
        events.last(),
        Some(AgentEvent::TurnComplete {
            reason: StopReason::InvariantViolated,
            ..
        })
    ));
}

/// A retry reaches a driver with its numbers, and the provider's error as its
/// reason — so a screen that says "N 秒后重试(a/b)" around it says it once. A
/// log written before the numbers were kept has a finished sentence and none:
/// that is shown as it was written, not wrapped in a second "retrying" with
/// zeros in it.
#[test]
fn a_provider_retry_reaches_a_driver_with_its_numbers() {
    use atomcode_harness::plugins::handle::replay as project;
    use atomcode_harness::session::{NoticeKind, RetryAttempt, SessionEvent as Fact};

    let events = project(
        &[Fact::Notice {
            turn: 1,
            notice: NoticeKind::ProviderRetry,
            detail: "connection refused".into(),
            retry: Some(RetryAttempt {
                attempt: 1,
                max_attempts: 2,
                backoff_secs: 3,
            }),
        }],
        1000,
    );
    assert!(
        matches!(
            events.as_slice(),
            [AgentEvent::ProviderRetry {
                attempt: 1,
                max_attempts: 2,
                backoff_secs: 3,
                reason,
            }] if reason == "connection refused"
        ),
        "{events:?}"
    );

    let old = "connection refused; retrying in 3s (1/2)";
    let events = project(
        &[Fact::Notice {
            turn: 1,
            notice: NoticeKind::ProviderRetry,
            detail: old.into(),
            retry: None,
        }],
        1000,
    );
    assert!(
        matches!(events.as_slice(), [AgentEvent::Warning(w)] if w == old),
        "{events:?}"
    );
}

/// The `handle` profile, but with a store and a session that can be resumed.
fn resumable(
    home: &std::path::Path,
    root: &std::path::Path,
    id: &str,
    resume: bool,
    script: &str,
) -> ConfigTree {
    let empty_home = root.join("__no_user_skills__");
    let _ = std::fs::create_dir_all(&empty_home);
    let sessions = home.join("sessions");
    let _ = std::fs::create_dir_all(&sessions);
    let base = format!(
        "[[patch]]\nid = \"mcp\"\ndisabled = true\n\n\
         [[patch]]\nid = \"tool-web\"\ndisabled = true\n\n\
         [[patch]]\nid = \"session-persistence-jsonl\"\nconfig = {{ root = {sessions:?} }}\n\n\
         [[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 10, working_dir = {root:?} }}\n\n\
         [[patch]]\nid = \"skills\"\nconfig = {{ project_root = {root:?}, home = {home:?} }}\n\n\
         [[patch]]\nid = \"memory\"\nconfig = {{ project_root = {root:?} }}\n\n\
         [[patch]]\nid = \"fs\"\nconfig = {{ root = {root:?} }}\n\n\
         [[patch]]\nid = \"session\"\nconfig = {{ id = {id:?}, resume = {resume} }}\n",
        root = root.to_string_lossy(),
        home = empty_home.to_string_lossy()
    );
    Profiles::builtin()
        .resolve("handle", &[base.as_str(), script])
        .unwrap_or_else(|e| panic!("handle: {e}"))
}

async fn persisted(app: &App, id: &str, want: usize) {
    let store = app
        .context()
        .service::<atomcode_harness::seams::SessionPersistenceSvc>()
        .expect("the persistence row is mounted");
    for _ in 0..100 {
        if store.load(id).await.map(|e| e.len()).unwrap_or(0) >= want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the log never reached {want} facts on disk");
}

#[tokio::test]
async fn a_resume_is_silent_for_a_driver_and_the_log_is_where_history_comes_from() {
    // **Not a bug, and this is the test that says so.** `session/resume` is
    // specified as a silent restore — see `atomcode-cli/tests/acp_end_to_end.rs`,
    // "resume: silent restore, `{}` … (no replay, per v1)" — so a driver that
    // attaches to a session that already exists is told *nothing* about the
    // facts already in it. Whichever front end needs the history replays it
    // itself, from the log: `atomcode-tuix` does it through `replay_on_start`,
    // and `atomcode-tui` folds the log into its screen (`plugin.rs`'s `Facts`).
    //
    // Pinned because the empty answer here looks exactly like the bug fixed next
    // door on the same day — `atui --resume` drew a blank screen for the same
    // reason (nobody folded the restored prefix) — and the two are one keystroke
    // apart: making this replay would turn a documented protocol into an
    // undocumented one, and a driver that keeps its own copy would render the
    // conversation twice.
    let home = scratch("resume-home");
    let root = scratch("resume-work");
    let id = "fixed-id";

    {
        let app = start(resumable(
            &home,
            &root,
            id,
            false,
            &replay(r#"{ text = "It is 42." }"#),
        ))
        .await;
        let mut handle = handle_of(&app);
        handle
            .commands
            .send(AgentCommand::SendMessage {
                text: "remember the number 42".into(),
                images: vec![],
            })
            .unwrap();
        let _ = drain_turn(&mut handle).await;
        persisted(&app, id, 6).await;
        drop(handle);
        drop(app);
    }

    let app = start(resumable(
        &home,
        &root,
        id,
        true,
        &replay(r#"{ text = "still 42." }"#),
    ))
    .await;
    let mut handle = handle_of(&app);

    let mut seen: Vec<AgentEvent> = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_secs(3), handle.events.recv()).await
    {
        let terminal = matches!(event, AgentEvent::TurnComplete { .. });
        seen.push(event);
        if terminal {
            break;
        }
    }
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e, AgentEvent::TextDelta(t) if t.contains("42"))),
        "the resumed turn's own answer must not be replayed to a driver by the \
         handle — history is the log's to give, not this stream's: {:#?}",
        names(&seen)
    );
}

/// The handle says why a turn ended in the log's own words. The pump used to
/// translate between two `StopReason`s and fold a runaway fuse, a stopping
/// policy and a broken invariant into `MaxRounds` / `ProviderError`, so a front
/// end read one reason in the log and another here (`docs/adr/0021` §6).
#[test]
fn the_handle_reports_the_logged_stop_reason_unfolded() {
    use atomcode_harness::session::SessionEvent;
    for stop in [
        StopReason::RunawayFuse,
        StopReason::StoppedByPolicy,
        StopReason::InvariantViolated,
        StopReason::MaxRounds,
    ] {
        let events = atomcode_harness::plugins::handle::replay(
            &[
                SessionEvent::TurnStart { turn: 1 },
                SessionEvent::TurnEnd {
                    turn: 1,
                    stop,
                    error: None,
                },
            ],
            0,
        );
        let reported: Vec<StopReason> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnComplete { reason, .. } => Some(*reason),
                _ => None,
            })
            .collect();
        assert_eq!(reported, vec![stop], "{stop:?}: {events:?}");
    }
}

// ---- receipts and turn numbers (docs/adr/0021 §7) ------------------------

/// Sends one command through the handle while the agent's first request is in
/// flight — how a person types while the model is answering.
struct SendsThroughHandleMidTurn {
    commands: tokio::sync::mpsc::UnboundedSender<AgentCommand>,
    command: std::sync::Mutex<Option<AgentCommand>>,
}

#[async_trait::async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::AgentRequest>
    for SendsThroughHandleMidTurn
{
    async fn handle(
        &self,
        req: &mut atomcode_harness::events::ModelRequest,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::AgentRequest>,
    ) -> Result<atomcode_harness::events::ModelResponse, atomcode_harness::events::RequestError>
    {
        let taken = self.command.lock().unwrap().take();
        if let Some(command) = taken {
            let _ = self.commands.send(command);
            // Let the pump queue it before this step decides whether to go on.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        next.run(req).await
    }
}

fn tagged(id: &str, command: AgentCommand) -> AgentCommand {
    AgentCommand::Tagged {
        id: id.into(),
        command: Box::new(command),
    }
}

fn message(text: &str) -> AgentCommand {
    AgentCommand::SendMessage {
        text: text.into(),
        images: Vec::new(),
    }
}

#[tokio::test]
async fn a_tagged_message_is_accepted_into_the_turn_that_answers_it() {
    let dir = scratch("receipt");
    let app = start(tree(&dir, &replay(r#"{ text = "Hello." }"#), &[])).await;
    let mut handle = handle_of(&app);

    handle.commands.send(tagged("a", message("hi"))).unwrap();
    let events = drain_turn(&mut handle).await;

    let started = events.iter().find_map(|e| match e {
        AgentEvent::TurnStarted { turn } => Some(*turn),
        _ => None,
    });
    let accepted = events.iter().find_map(|e| match e {
        AgentEvent::Accepted {
            command,
            turn,
            steered,
        } if command == "a" => Some((*turn, *steered)),
        _ => None,
    });
    let closed = events.iter().find_map(|e| match e {
        AgentEvent::TurnComplete { turn, .. } => Some(*turn),
        _ => None,
    });
    let turn = started
        .flatten()
        .expect("TurnStarted carries the log's turn number");
    assert_eq!(accepted, Some((Some(turn), false)), "{events:#?}");
    assert_eq!(closed, Some(Some(turn)), "{events:#?}");
}

/// The attribution a driver could not make before: a message typed while the
/// model was answering was folded in, and only the order of events said which
/// terminal answered it.
#[tokio::test]
async fn a_message_steered_into_a_running_turn_says_which_turn_answers_it() {
    let dir = scratch("steer-receipt");
    let app = start(tree(
        &dir,
        &replay(r#"{ text = "first" }, { text = "second" }"#),
        &[],
    ))
    .await;
    let mut handle = handle_of(&app);
    let _guard = app
        .context()
        .on_waterfall::<atomcode_harness::events::AgentRequest>(
            std::sync::Arc::new(SendsThroughHandleMidTurn {
                commands: handle.commands.clone(),
                command: std::sync::Mutex::new(Some(tagged("b", message("also this")))),
            }),
            false,
        );

    handle
        .commands
        .send(tagged("a", message("do this")))
        .unwrap();
    let events = drain_turn(&mut handle).await;

    let accepted: Vec<(String, Option<u64>, bool)> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Accepted {
                command,
                turn,
                steered,
            } => Some((command.clone(), *turn, *steered)),
            _ => None,
        })
        .collect();
    let closed: Vec<Option<u64>> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnComplete { turn, .. } => Some(*turn),
            _ => None,
        })
        .collect();
    assert_eq!(closed.len(), 1, "one turn: {events:#?}");
    let turn = closed[0];
    assert!(turn.is_some(), "{events:#?}");
    assert_eq!(
        accepted,
        vec![
            ("a".to_string(), turn, false),
            ("b".to_string(), turn, true)
        ],
        "{events:#?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Steered { turn: t, .. } if *t == turn)),
        "{events:#?}"
    );
}

/// Every turn a driver is told began is closed exactly once, under the same
/// number — however it ends: on its own, cancelled, failed, or with the driver
/// shutting the handle down under it.
#[tokio::test]
async fn every_turn_started_is_closed_once_under_its_number() {
    let dir = scratch("turn-numbers");
    // Failures from the third request on: the cancelled turn may or may not get
    // as far as its request, and the ones after it fail either way.
    let app = start(tree(
        &dir,
        &replay(
            r#"{ text = "one" }, { text = "two" }, { fail = "down" }, { fail = "down" }, { fail = "down" }"#,
        ),
        &[],
    ))
    .await;
    let mut handle = handle_of(&app);
    let commands = handle.commands.clone();
    let mid_turn = |command: AgentCommand| {
        app.context()
            .on_waterfall::<atomcode_harness::events::AgentRequest>(
                std::sync::Arc::new(SendsThroughHandleMidTurn {
                    commands: commands.clone(),
                    command: std::sync::Mutex::new(Some(command)),
                }),
                false,
            )
    };

    let mut all = Vec::new();
    handle.commands.send(message("first")).unwrap();
    all.extend(drain_turn(&mut handle).await);
    handle.commands.send(message("second")).unwrap();
    all.extend(drain_turn(&mut handle).await);
    // Cancelled while its request is in flight.
    let cancelling = mid_turn(AgentCommand::Cancel);
    handle.commands.send(message("third")).unwrap();
    all.extend(drain_turn(&mut handle).await);
    cancelling.dispose();
    // Failed.
    handle.commands.send(message("fourth")).unwrap();
    all.extend(drain_turn(&mut handle).await);
    // Shut down under a running turn.
    let _shutting = mid_turn(AgentCommand::Shutdown);
    handle.commands.send(message("fifth")).unwrap();
    all.extend(drain_turn(&mut handle).await);
    assert!(
        tokio::time::timeout(Duration::from_secs(10), handle.events.recv())
            .await
            .expect("the stream ends")
            .is_none(),
        "nothing after the last turn closed"
    );

    let started: Vec<Option<u64>> = all
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnStarted { turn } => Some(*turn),
            _ => None,
        })
        .collect();
    let closed: Vec<(Option<u64>, StopReason)> = all
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnComplete { turn, reason, .. } => Some((*turn, *reason)),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 5, "{all:#?}");
    assert!(started.iter().all(Option::is_some), "{started:?}");
    assert_eq!(
        started,
        closed.iter().map(|(turn, _)| *turn).collect::<Vec<_>>(),
        "each start closed once, in order, same number"
    );
    let mut unique = started.clone();
    unique.dedup();
    assert_eq!(unique.len(), 5, "five different turns: {started:?}");
    assert_eq!(
        closed[3].1,
        StopReason::ProviderError,
        "the fourth turn is the failed one: {closed:?}"
    );
}

#[tokio::test]
async fn a_command_that_cannot_act_is_rejected_on_the_spot() {
    let dir = scratch("rejected");
    let app = start(tree(&dir, &replay(r#"{ text = "unused" }"#), &[])).await;
    let mut handle = handle_of(&app);

    handle
        .commands
        .send(tagged("c", AgentCommand::Cancel))
        .unwrap();
    handle
        .commands
        .send(tagged(
            "r",
            AgentCommand::Respond {
                id: 999,
                value: serde_json::json!({ "decision": "allow" }),
            },
        ))
        .unwrap();
    handle
        .commands
        .send(tagged("k", AgentCommand::Compact { focus: None }))
        .unwrap();

    let mut receipts = Vec::new();
    while receipts.len() < 3 {
        match tokio::time::timeout(Duration::from_secs(5), handle.events.recv()).await {
            Ok(Some(AgentEvent::Accepted { command, turn, .. })) => {
                receipts.push(format!("{command}: accepted {turn:?}"))
            }
            Ok(Some(AgentEvent::Rejected { command, error })) => {
                receipts.push(format!("{command}: rejected {error:?}"))
            }
            Ok(Some(_)) => continue,
            other => panic!("receipts stopped at {receipts:?}: {other:?}"),
        }
    }
    assert_eq!(
        receipts,
        vec![
            "c: rejected NotRunning".to_string(),
            "r: rejected StaleQuestion".to_string(),
            "k: accepted None".to_string(),
        ]
    );
}

// ---- the session fact stream (docs/adr/0022 §1) --------------------------

fn only_session(
    app: &App,
) -> (
    String,
    std::sync::Arc<atomcode_harness::session::SessionLog>,
) {
    let agents = app
        .context()
        .service::<atomcode_harness::seams::AgentsSvc>()
        .expect("agents");
    let agent = agents
        .list()
        .into_iter()
        .next()
        .expect("the handle's agent");
    (agent.session_id().to_string(), agent.session())
}

fn fact_seqs(events: &[AgentEvent], session: &str) -> Vec<u64> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Fact(c) if c.session == session => Some(c.seq),
            _ => None,
        })
        .collect()
}

/// What a subscriber was sent against what the log holds once the turn is
/// over: every durable fact exactly once and in log order, and beyond them only
/// the chunks it saw streaming — a settled round's chunks leave the log, so
/// they are the one thing a subscriber may have seen that the log no longer
/// has.
fn assert_history_then_live(
    events: &[AgentEvent],
    session: &str,
    log: &atomcode_harness::session::SessionLog,
) {
    let facts: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Fact(c) if c.session == session => Some(c),
            _ => None,
        })
        .collect();
    let seqs: Vec<u64> = facts.iter().map(|c| c.seq).collect();
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "every fact once, in log order: {seqs:?}"
    );
    let logged: Vec<u64> = log.events().iter().map(|l| l.seq).collect();
    assert!(!logged.is_empty());
    let durable: Vec<u64> = facts
        .iter()
        .filter(|c| !c.event.is_transient())
        .map(|c| c.seq)
        .collect();
    assert_eq!(
        durable, logged,
        "the durable facts are the log's: {events:#?}"
    );
}

/// Read events until a fact with `seq` of `session` has arrived, the turn has
/// ended, and nothing more is queued.
async fn drain_turn_and_facts(handle: &mut AgentHandle) -> Vec<AgentEvent> {
    let mut seen = drain_turn(handle).await;
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(200), handle.events.recv()).await
    {
        seen.push(event);
    }
    seen
}

#[tokio::test]
async fn a_subscriber_gets_the_history_then_live_facts_with_no_gap_or_repeat() {
    let dir = scratch("facts");
    let app = start(tree(
        &dir,
        &replay(r#"{ text = "one" }, { text = "two" }"#),
        &[],
    ))
    .await;
    let mut handle = handle_of(&app);

    handle.commands.send(message("first")).unwrap();
    let before = drain_turn(&mut handle).await;
    assert!(
        fact_seqs(&before, "").is_empty()
            && !before.iter().any(|e| matches!(e, AgentEvent::Fact(_))),
        "no facts without a subscription: {before:#?}"
    );

    let (session, log) = only_session(&app);
    handle
        .commands
        .send(AgentCommand::Subscribe {
            session: session.clone(),
            from: 0,
        })
        .unwrap();
    handle.commands.send(message("second")).unwrap();
    let after = drain_turn_and_facts(&mut handle).await;

    assert_history_then_live(&after, &session, &log);
    assert!(
        after.iter().any(|e| matches!(e, AgentEvent::Fact(c)
            if c.session == session && c.event.is_transient())),
        "the second turn's chunks arrived live: {after:#?}"
    );
}

#[tokio::test]
async fn subscribing_while_a_turn_runs_misses_and_repeats_nothing() {
    let dir = scratch("facts-mid-turn");
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[])).await;
    let mut handle = handle_of(&app);
    let (session, log) = only_session(&app);
    let _guard = app
        .context()
        .on_waterfall::<atomcode_harness::events::AgentRequest>(
            std::sync::Arc::new(SendsThroughHandleMidTurn {
                commands: handle.commands.clone(),
                command: std::sync::Mutex::new(Some(AgentCommand::Subscribe {
                    session: session.clone(),
                    from: 0,
                })),
            }),
            false,
        );

    handle.commands.send(message("go")).unwrap();
    let events = drain_turn_and_facts(&mut handle).await;

    assert_history_then_live(&events, &session, &log);
}

#[tokio::test]
async fn a_subscription_starts_at_the_seq_it_asks_for() {
    let dir = scratch("facts-from");
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[])).await;
    let mut handle = handle_of(&app);
    handle.commands.send(message("go")).unwrap();
    drain_turn(&mut handle).await;
    let (session, log) = only_session(&app);
    let all: Vec<u64> = log.events().iter().map(|l| l.seq).collect();
    let from = all[all.len() / 2];

    handle
        .commands
        .send(AgentCommand::Subscribe {
            session: session.clone(),
            from,
        })
        .unwrap();
    let mut facts = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(300), handle.events.recv()).await
    {
        facts.push(event);
    }
    let expected: Vec<u64> = all.into_iter().filter(|s| *s >= from).collect();
    assert_eq!(fact_seqs(&facts, &session), expected);
}

#[tokio::test]
async fn subscribing_to_a_session_nobody_has_is_not_found() {
    let dir = scratch("facts-missing");
    let app = start(tree(&dir, &replay(r#"{ text = "unused" }"#), &[])).await;
    let mut handle = handle_of(&app);
    handle
        .commands
        .send(tagged(
            "s",
            AgentCommand::Subscribe {
                session: "no-such-session".into(),
                from: 0,
            },
        ))
        .unwrap();
    loop {
        match tokio::time::timeout(Duration::from_secs(5), handle.events.recv()).await {
            Ok(Some(AgentEvent::Rejected { command, error })) => {
                assert_eq!(command, "s");
                assert_eq!(error, atomcode_kernel::event::CommandError::NotFound);
                break;
            }
            Ok(Some(_)) => continue,
            other => panic!("no rejection: {other:?}"),
        }
    }
}

// ---- agents, described and pushed (docs/adr/0022 §5) ----------------------

/// Everything a subscriber was told about agents, in order, facts left out.
fn about_agents(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Described { description } => {
                Some(format!("described {}", description.session))
            }
            AgentEvent::AgentAdded { description } => {
                Some(format!("added {}", description.session))
            }
            AgentEvent::AgentRemoved { session } => Some(format!("removed {session}")),
            AgentEvent::StatusChanged { session, status } => Some(format!("{session} {status:?}")),
            _ => None,
        })
        .collect()
}

/// Whatever is queued now, without waiting on a turn.
async fn drain_quiet(handle: &mut AgentHandle) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(200), handle.events.recv()).await
    {
        seen.push(event);
    }
    seen
}

#[tokio::test]
async fn a_subscription_starts_with_the_agent_described_and_where_it_stands() {
    let dir = scratch("described");
    let effort = "[[patch]]\nid = \"reasoning-effort\"\nconfig = { level = \"high\" }\n";
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[effort])).await;
    let mut handle = handle_of(&app);
    handle.commands.send(message("go")).unwrap();
    drain_turn(&mut handle).await;
    let (session, _) = only_session(&app);

    handle
        .commands
        .send(AgentCommand::Subscribe {
            session: session.clone(),
            from: 0,
        })
        .unwrap();
    let events = drain_quiet(&mut handle).await;

    let Some(AgentEvent::Described { description }) = events.first() else {
        panic!("the description comes first: {events:#?}");
    };
    assert_eq!(description.session, session);
    assert_eq!(description.parent, None);
    assert_eq!(description.member, None);
    assert_eq!(description.model.as_deref(), Some("replay"));
    assert_eq!(
        description.reasoning_effort,
        Some(atomcode_kernel::provider::ReasoningEffort::High),
        "the level is said by the row that applies it"
    );
    assert!(description.compaction);
    assert!(
        matches!(
            events.get(1),
            Some(AgentEvent::StatusChanged { session: s, status: atomcode_kernel::agent::AgentStatus::Idle }) if *s == session
        ),
        "then where it stands, before any fact: {events:#?}"
    );
    assert!(matches!(events.get(2), Some(AgentEvent::Fact(_))));
}

#[tokio::test]
async fn describing_an_agent_can_commit_during_subscription_and_refresh() {
    use atomcode_harness::{events::DescribeAgent, feed::Feed, session::InjectionOrigin};

    let dir = scratch("describe-commit");
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[])).await;
    let ctx = app.context();
    let (session, _) = only_session(&app);
    let agent = Feed::find(&ctx, &session).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let feed = Feed::new(tx);
    let _attached = feed.attach(&ctx);
    let _describe = agent.ctx().on_emit::<DescribeAgent>({
        let agent = agent.clone();
        move |_| agent.note("from describe", InjectionOrigin::Reminder)
    });

    let before = agent.session().last_seq();
    feed.subscribe(&ctx, &agent, before + 1);
    assert!(matches!(rx.try_recv(), Ok(AgentEvent::Described { .. })));
    assert!(matches!(
        rx.try_recv(),
        Ok(AgentEvent::StatusChanged { .. })
    ));
    assert!(matches!(rx.try_recv(), Ok(AgentEvent::Fact(fact)) if fact.seq == before + 1));
    assert!(rx.try_recv().is_err());

    feed.redescribe(&ctx);
    assert!(matches!(rx.try_recv(), Ok(AgentEvent::Fact(fact)) if fact.seq == before + 2));
    assert!(matches!(rx.try_recv(), Ok(AgentEvent::Described { .. })));
    assert!(rx.try_recv().is_err());

    let _unsubscribe = agent.ctx().on_emit::<DescribeAgent>({
        let feed = feed.clone();
        let session = session.clone();
        move |_| feed.unsubscribe(&session)
    });
    feed.subscribe(&ctx, &agent, 1);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn an_idle_edit_listener_can_leave_a_note_without_interleaving_edits() {
    use atomcode_harness::{
        agent::BetweenTurns, events::SessionEventCommitted, feed::Feed, session::InjectionOrigin,
    };

    let dir = scratch("idle-note-reentry");
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[])).await;
    let (session, _) = only_session(&app);
    let agent = Feed::find(&app.context(), &session).unwrap();
    let _listen = agent.ctx().on_emit::<SessionEventCommitted>({
        let agent = agent.clone();
        move |_| {
            agent.cancel();
            agent.end_turn();
            agent.note("nested", InjectionOrigin::Reminder);
            assert_eq!(
                agent.commit_between_turns(|_| unreachable!("nested edit must be refused")),
                Err(BetweenTurns::Publishing)
            );
        }
    });
    let before = agent.session().last_seq();
    agent.note("original", InjectionOrigin::Reminder);

    assert_eq!(agent.session().last_seq(), before + 1);
    assert_eq!(
        agent.claim_injections(),
        [("nested".into(), InjectionOrigin::Reminder)]
    );
}

#[tokio::test]
async fn a_status_listener_can_cancel_the_turn_it_observes() {
    use atomcode_harness::{events::AgentStatusChanged, feed::Feed};
    use atomcode_kernel::agent::AgentStatus;

    let dir = scratch("status-reentry");
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[])).await;
    let (session, _) = only_session(&app);
    let agent = Feed::find(&app.context(), &session).unwrap();
    let changes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let _cancel = agent.ctx().on_emit::<AgentStatusChanged>({
        let agent = agent.clone();
        move |change| {
            if change.status != AgentStatus::Idle {
                agent.cancel();
            }
        }
    });
    let _observe = agent.ctx().on_emit::<AgentStatusChanged>({
        let changes = changes.clone();
        move |change| changes.lock().unwrap().push(change.status)
    });
    let token = agent.begin_turn();
    assert!(token.is_cancelled());
    agent.end_turn();
    assert_eq!(
        *changes.lock().unwrap(),
        [
            AgentStatus::Working,
            AgentStatus::Stopping,
            AgentStatus::Idle
        ]
    );
    assert!(!agent.cancelled());
}

#[tokio::test]
async fn cancelling_an_idle_agent_does_not_wait_for_an_idle_edit() {
    use atomcode_harness::feed::Feed;
    use std::sync::{mpsc, Arc, Barrier};

    let dir = scratch("idle-cancel");
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[])).await;
    let (session, _) = only_session(&app);
    let agent = Feed::find(&app.context(), &session).unwrap();
    let editing = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let edit = std::thread::spawn({
        let agent = agent.clone();
        let editing = editing.clone();
        let release = release.clone();
        move || {
            agent
                .commit_between_turns(|_| {
                    editing.wait();
                    release.wait();
                    Vec::new()
                })
                .unwrap()
        }
    });
    editing.wait();
    let (stopped, stop) = mpsc::channel();
    let cancel = std::thread::spawn(move || {
        agent.cancel();
        stopped.send(()).unwrap();
    });
    let completed = stop.recv_timeout(Duration::from_secs(2));
    release.wait();
    edit.join().unwrap();
    cancel.join().unwrap();
    assert_eq!(completed, Ok(()));
}

#[tokio::test]
async fn a_new_turn_waits_for_the_previous_idle_announcement() {
    use atomcode_harness::{events::AgentStatusChanged, feed::Feed};
    use atomcode_kernel::agent::AgentStatus;
    use std::sync::{mpsc, Arc, Barrier};

    let dir = scratch("ordered-status");
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[])).await;
    let (session, _) = only_session(&app);
    let agent = Feed::find(&app.context(), &session).unwrap();
    agent.begin_turn();

    let idle_reached = Arc::new(Barrier::new(2));
    let release_idle = Arc::new(Barrier::new(2));
    let slow_listener = agent.ctx().on_emit::<AgentStatusChanged>({
        let idle_reached = idle_reached.clone();
        let release_idle = release_idle.clone();
        move |change| {
            if change.status == AgentStatus::Idle {
                idle_reached.wait();
                release_idle.wait();
            }
        }
    });
    let closing = std::thread::spawn({
        let agent = agent.clone();
        move || agent.end_turn()
    });
    idle_reached.wait();

    let (started, start) = mpsc::channel();
    let (opened, open) = mpsc::channel();
    let opening = std::thread::spawn(move || {
        started.send(()).unwrap();
        agent.begin_turn();
        opened.send(()).unwrap();
    });
    start.recv().unwrap();
    let premature = open.recv_timeout(Duration::from_millis(100));
    release_idle.wait();
    closing.join().unwrap();
    opening.join().unwrap();
    slow_listener.dispose();
    assert_eq!(premature, Err(mpsc::RecvTimeoutError::Timeout));
    assert_eq!(open.try_recv(), Ok(()));
}

#[tokio::test]
async fn a_panicking_status_listener_leaves_no_old_notifications() {
    use atomcode_harness::{events::AgentStatusChanged, feed::Feed};
    use atomcode_kernel::agent::AgentStatus;
    use std::sync::{Arc, Mutex};

    let dir = scratch("status-listener-panic");
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[])).await;
    let (session, _) = only_session(&app);
    let agent = Feed::find(&app.context(), &session).unwrap();
    let panicking = agent.ctx().on_emit::<AgentStatusChanged>({
        let agent = agent.clone();
        move |change| {
            if change.status == AgentStatus::Working {
                agent.cancel();
                panic!("fixture listener");
            }
        }
    });
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| agent.begin_turn())).is_err());
    panicking.dispose();
    assert_eq!(agent.status(), AgentStatus::Stopping);
    assert!(agent.cancelled());

    let changes = Arc::new(Mutex::new(Vec::new()));
    let _observe = agent.ctx().on_emit::<AgentStatusChanged>({
        let changes = changes.clone();
        move |change| changes.lock().unwrap().push(change.status)
    });
    agent.end_turn();
    agent.begin_turn();
    assert_eq!(
        *changes.lock().unwrap(),
        [AgentStatus::Idle, AgentStatus::Working]
    );
}

#[tokio::test]
async fn status_moves_with_the_turn_and_an_idle_cancel_moves_nothing() {
    let dir = scratch("status");
    let app = start(tree(&dir, &replay(r#"{ text = "one" }"#), &[])).await;
    let mut handle = handle_of(&app);
    let (session, _) = only_session(&app);
    handle
        .commands
        .send(AgentCommand::Subscribe {
            session: session.clone(),
            from: 0,
        })
        .unwrap();
    // Nothing is running: a cancel now stops nothing, and must not leave the
    // agent reading as stopping until its next turn.
    handle
        .commands
        .send(tagged("c", AgentCommand::Cancel))
        .unwrap();
    handle.commands.send(message("go")).unwrap();
    let events = drain_turn_and_facts(&mut handle).await;

    assert_eq!(
        about_agents(&events),
        vec![
            format!("described {session}"),
            format!("{session} Idle"),
            format!("{session} Working"),
            format!("{session} Idle"),
        ],
        "{events:#?}"
    );
}

#[tokio::test]
async fn a_subscribed_sessions_members_are_added_moved_and_removed_and_no_one_elses() {
    let dir = scratch("members");
    let app = start(tree(&dir, &replay(r#"{ text = "unused" }"#), &[])).await;
    let mut handle = handle_of(&app);
    let (session, _) = only_session(&app);
    let ctx = app.context();
    let agents = ctx
        .service::<atomcode_harness::seams::AgentsSvc>()
        .expect("agents");
    let child = |parent: &str, id: &str| {
        atomcode_harness::agent::CreateAgent::new()
            .id(id)
            .parent(parent)
            .persist(false)
    };

    // One member before the subscription, one after; a stranger with a member
    // of its own that this subscriber must never hear of.
    let early = agents.create(&ctx, child(&session, "early")).await.unwrap();
    let stranger = agents
        .create(
            &ctx,
            atomcode_harness::agent::CreateAgent::new()
                .id("stranger")
                .persist(false),
        )
        .await
        .unwrap();
    handle
        .commands
        .send(AgentCommand::Subscribe {
            session: session.clone(),
            from: 0,
        })
        .unwrap();
    let picture = drain_quiet(&mut handle).await;
    assert_eq!(
        about_agents(&picture),
        vec![
            format!("described {session}"),
            format!("{session} Idle"),
            "added early".to_string(),
            "early Idle".to_string(),
        ],
        "a member already there is part of the picture: {picture:#?}"
    );

    let late = agents.create(&ctx, child(&session, "late")).await.unwrap();
    let not_mine = agents
        .create(&ctx, child(stranger.session_id(), "not-mine"))
        .await
        .unwrap();
    late.begin_turn();
    not_mine.begin_turn();
    stranger.begin_turn();
    late.cancel();
    late.end_turn();
    agents.remove(early.id());
    agents.remove(not_mine.id());
    let live = drain_quiet(&mut handle).await;
    assert_eq!(
        about_agents(&live),
        vec![
            "added late".to_string(),
            "late Idle".to_string(),
            "late Working".to_string(),
            "late Stopping".to_string(),
            "late Idle".to_string(),
            "removed early".to_string(),
        ],
        "{live:#?}"
    );

    // Unsubscribed, nothing more — and a member removed meanwhile is simply
    // not there when the subscriber comes back.
    handle
        .commands
        .send(AgentCommand::Unsubscribe {
            session: session.clone(),
        })
        .unwrap();
    let _ = drain_quiet(&mut handle).await;
    late.begin_turn();
    agents.remove(late.id());
    assert_eq!(
        about_agents(&drain_quiet(&mut handle).await),
        Vec::<String>::new()
    );
    handle
        .commands
        .send(AgentCommand::Subscribe {
            session: session.clone(),
            from: u64::MAX,
        })
        .unwrap();
    let again = drain_quiet(&mut handle).await;
    assert_eq!(
        about_agents(&again),
        vec![format!("described {session}"), format!("{session} Idle")],
        "{again:#?}"
    );
}

/// A catalog command is answered under its own id. Nothing registers one yet, so
/// the catalog a subscriber is shown is empty and no name is found.
#[tokio::test]
async fn a_command_the_catalog_does_not_have_is_not_found_under_its_own_id() {
    let dir = scratch("invoke");
    let app = start(tree(&dir, &replay(r#"{ text = "unused" }"#), &[])).await;
    let mut handle = handle_of(&app);
    let (session, _) = only_session(&app);
    handle
        .commands
        .send(AgentCommand::Subscribe {
            session: session.clone(),
            from: 0,
        })
        .unwrap();
    handle
        .commands
        .send(AgentCommand::Invoke {
            id: "i-1".into(),
            session: session.clone(),
            name: "goal".into(),
            args: "ship it".into(),
            images: Vec::new(),
        })
        .unwrap();
    let events = drain_quiet(&mut handle).await;

    // The catalog does not offer `goal` — which is what makes the refusal below
    // mean something. Not "the catalog is empty": rows that own a capability
    // register their own commands (`docs/adr/0021` §10), so what is on offer
    // depends on which rows are mounted, and a judgement that counted them
    // would break every time one registered something.
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Described { description }
                if description.commands.iter().all(|c| c.name != "goal")
        )),
        "{events:#?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Rejected { command, error }
                if command == "i-1" && *error == atomcode_kernel::event::CommandError::NotFound
        )),
        "{events:#?}"
    );
}

/// A turn the person did NOT open — a `/goal` round the runtime continued, a
/// `/loop` wake — still folds a message typed into it, and the driver has to be
/// told: a screen's steering panel is up from the keypress until `Steered` says
/// the model has been handed it.
///
/// The projection's rule is "the first user message of a turn is what the
/// driver just sent, so say nothing". That holds only for a turn a user message
/// opened. In a continuation-opened turn the first user message is a fold, and
/// staying silent leaves the panel up over a transcript that is already drawing
/// the same sentence.
#[tokio::test]
async fn a_message_folded_into_a_turn_the_harness_opened_is_announced_as_steering() {
    let dir = scratch("steer-continuation");
    let app = start(tree(
        &dir,
        &replay(r#"{ text = "first" }, { text = "second" }"#),
        &[],
    ))
    .await;
    let mut handle = handle_of(&app);
    let _guard = app
        .context()
        .on_waterfall::<atomcode_harness::events::AgentRequest>(
            std::sync::Arc::new(SendsThroughHandleMidTurn {
                commands: handle.commands.clone(),
                command: std::sync::Mutex::new(Some(tagged("b", message("also this")))),
            }),
            false,
        );

    // Opened by the harness, the way a goal continuation opens one.
    handle
        .commands
        .send(AgentCommand::SendSyntheticMessage {
            text: "keep working toward the goal".into(),
        })
        .unwrap();
    let events = drain_turn(&mut handle).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Steered { inputs, .. }
                if inputs.iter().any(|i| i.text == "also this"))),
        "a fold into a continuation-opened turn must be announced: {events:#?}"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn live_tool_observations_belong_only_to_the_driven_session() {
    let dir = scratch("tool-observation");
    let app = start(tree(&dir, &replay(r#"{ text = "unused" }"#), &[])).await;
    let mut handle = handle_of(&app);
    let agents = app
        .context()
        .service::<atomcode_harness::seams::AgentsSvc>()
        .unwrap();
    let agent = agents.list().into_iter().next().unwrap();
    let before = agent.session().events().len();
    for session in [
        "another-session".to_string(),
        agent.session_id().to_string(),
    ] {
        agent.ctx().emit::<atomcode_harness::events::ToolCallChunk>(
            &atomcode_harness::events::ToolChunk {
                session,
                index: 0,
                id: Some("call".into()),
                name: Some("read_file".into()),
                arguments: "{}".into(),
            },
        );
    }
    let mut streamed = Vec::new();
    while let Ok(event) = handle.events.try_recv() {
        if let AgentEvent::ToolCallStreaming { arguments, .. } = event {
            streamed.push(arguments);
        }
    }
    assert_eq!(streamed, vec!["{}"]);
    assert_eq!(agent.session().events().len(), before);
    handle.commands.send(AgentCommand::Shutdown).unwrap();
    handle.task.await.unwrap();
}

#[test]
fn only_the_verification_step_hides_its_streamed_reply() {
    use atomcode_harness::session::{InjectionOrigin, SessionEvent};
    let nudge = || SessionEvent::Injected {
        turn: 1,
        origin: InjectionOrigin::InternalNudge,
        text: "internal".into(),
    };
    let chunk = |round, text: &str| SessionEvent::AssistantChunk {
        turn: 1,
        round,
        delta: text.into(),
        reasoning: false,
    };
    let events = plugins::handle::replay(
        &[
            nudge(),
            SessionEvent::StepStart { turn: 1, step: 2 },
            chunk(2, "verification"),
            SessionEvent::StepEnd {
                turn: 1,
                step: 2,
                tool_calls: 1,
            },
            SessionEvent::StepStart { turn: 1, step: 3 },
            nudge(),
            chunk(3, "closing answer"),
        ],
        128_000,
    );
    let visible: Vec<_> = events
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::InternalContinuation { origin } => Some(origin),
            AgentEvent::TextDelta(text) => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(visible, ["verify_cadence", "closing answer"]);
}
