//! What happens to queued messages when the runtime goes: killed, which needs a
//! separate process, or stopped in order.
use super::*;
use atomcode_coding::{QueuedAction, QueuedPreview, SubmitReceipt};
use std::{fs, path::Path, time::Duration};

fn previews(rt: &CodingRuntime) -> Vec<QueuedPreview> {
    rt.handle
        .live_view()
        .unwrap()
        .events
        .into_iter()
        .rev()
        .find_map(|e| match e.event {
            CodingRuntimeEvent::QueueChanged { items, .. } => Some(items),
            _ => None,
        })
        .unwrap_or_default()
}

async fn producer(project: &Path, phase: &str) {
    let recorder = Arc::new(Recorder::default());
    let mut rt = CodingRuntime::start(start_attended(project, &recorder, SessionMode::Fresh))
        .await
        .unwrap();
    turn(&mut rt, "BASE-911").await;
    rt.handle
        .submit(UserInput::from("hold queue turn"))
        .await
        .unwrap();
    for (i, text) in ["half", "中间一条", "UNSENT-901\nnext line"]
        .iter()
        .enumerate()
    {
        let ack = rt
            .handle
            .enqueue(format!("tui-{i}"), UserInput::from(*text))
            .await
            .unwrap();
        assert!(matches!(ack, SubmitReceipt::Queued { .. }));
    }
    while !matches!(rt.events.recv().await.unwrap().event,
        CodingRuntimeEvent::QueueChanged { items, .. } if items.len() == 3)
    {}
    match phase {
        "removed" => assert!(rt
            .handle
            .queued_action("tui-1".into(), QueuedAction::Remove)
            .await
            .unwrap()),
        "started" => {
            recorder.release_queue_turn.notify_one();
            while !matches!(rt.events.recv().await.unwrap().event,
                CodingRuntimeEvent::Agent(atomcode_kernel::event::AgentEvent::TextDelta(t)) if t.contains("I was saying"))
            {
            }
        }
        _ => {}
    }
    fs::write(
        project.join("id.tmp"),
        rt.session.as_ref().unwrap().id.as_str(),
    )
    .unwrap();
    fs::rename(project.join("id.tmp"), project.join("ready")).unwrap();
    std::thread::park_timeout(Duration::from_secs(20));
    panic!("test process was not terminated");
}

// Use real time for the child process handshake.
#[tokio::test]
#[serial_test::serial(engine)]
async fn queued_inputs_survive_process_death_as_drafts() {
    if let Ok(dir) = std::env::var("ATOMCODE_TEST_QUEUE_PROJECT") {
        producer(
            Path::new(&dir),
            &std::env::var("ATOMCODE_TEST_QUEUE_PHASE").unwrap(),
        )
        .await;
        return;
    }
    for (phase, expected) in [
        ("queued", vec!["half", "中间一条", "UNSENT-901\nnext line"]),
        ("started", vec!["中间一条", "UNSENT-901\nnext line"]),
        ("removed", vec!["half", "UNSENT-901\nnext line"]),
    ] {
        let e = env();
        let p = e.project.path();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "queue_recovery::queued_inputs_survive_process_death_as_drafts",
                "--nocapture",
            ])
            .env("ATOMCODE_TEST_QUEUE_PROJECT", p)
            .env("ATOMCODE_TEST_QUEUE_PHASE", phase)
            .spawn()
            .unwrap();
        for _ in 0..1000 {
            if p.join("ready").is_file() {
                break;
            }
            assert!(child.try_wait().unwrap().is_none(), "child exited early");
            std::thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        let id = fs::read_to_string(p.join("ready")).expect("child did not reach the checkpoint");
        let manager =
            SessionManager::for_project(p, &atomcode_coding::config::product_dirs_from_env());
        let log = fs::read_to_string(manager.events_path(&id).unwrap()).unwrap();
        assert!(log.contains("BASE-911"));
        assert!(!log.contains("UNSENT-901"));
        let recorder = Arc::new(Recorder::default());
        let open = || {
            CodingRuntime::start(start_attended(
                p,
                &recorder,
                SessionMode::Resume(id.clone()),
            ))
        };
        for pass in 0..2 {
            let mut rt = open().await.unwrap();
            let drafts = previews(&rt);
            assert_eq!(
                drafts.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
                expected,
                "{phase} pass {pass}"
            );
            assert!(drafts.iter().all(|item| item.recovered));
            assert!(!rt.handle.has_unfinished_work());
            assert!(recorder.requests.lock().unwrap().is_empty());
            if pass == 0 && phase == "queued" {
                let old = drafts[0].receipt.clone();
                assert!(rt
                    .handle
                    .enqueue(old.clone(), UserInput::from("other"))
                    .await
                    .is_err());
                let fresh = rt.handle.fresh_session().await.unwrap();
                while rt.events.recv().await.unwrap().generation != fresh.generation.0 {}
                assert!(previews(&rt).is_empty());
                assert!(!rt
                    .handle
                    .queued_action(old.clone(), QueuedAction::Remove)
                    .await
                    .unwrap());
                let resumed = rt.handle.resume_session(id.clone()).await.unwrap();
                loop {
                    let e = rt.events.recv().await.unwrap();
                    if e.generation == resumed.generation.0
                        && matches!(e.event, CodingRuntimeEvent::QueueChanged { .. })
                    {
                        break;
                    }
                }
                let back = previews(&rt);
                assert_eq!(
                    back.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
                    expected
                );
                assert!(back.iter().all(|i| i.recovered));
                assert!(!rt
                    .handle
                    .queued_action(old, QueuedAction::Remove)
                    .await
                    .unwrap());
                assert!(recorder.requests.lock().unwrap().is_empty());
            }
            if pass == 1 {
                turn(&mut rt, "unrelated").await;
                assert_eq!(previews(&rt), drafts);
                assert!(recorder
                    .last_turn_request()
                    .iter()
                    .all(|m| !m.text.contains("UNSENT-901")));
                for draft in &drafts[..drafts.len() - 1] {
                    assert!(rt
                        .handle
                        .queued_action(draft.receipt.clone(), QueuedAction::Remove)
                        .await
                        .unwrap());
                }
                let send = || {
                    rt.handle
                        .queued_action(drafts.last().unwrap().receipt.clone(), QueuedAction::Steer)
                };
                let (a, b) = tokio::join!(send(), send());
                assert_ne!(a.unwrap(), b.unwrap());
                while !matches!(
                    rt.events.recv().await.unwrap().event,
                    CodingRuntimeEvent::TurnFinished(_)
                ) {}
                assert_eq!(
                    user_texts(&recorder.last_turn_request()).last().unwrap(),
                    "UNSENT-901\nnext line"
                );
                assert_eq!(recorder.requests.lock().unwrap().len(), 2);
            }
            rt.handle.shutdown().await.unwrap();
            rt.task.await.unwrap();
        }
        let rt = open().await.unwrap();
        assert!(previews(&rt).is_empty());
        rt.handle.shutdown().await.unwrap();
        rt.task.await.unwrap();
    }
}

/// How a runtime with a turn running and two messages queued is ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// Shut down with the turn still running.
    Shutdown,
    /// A driver leaving for good: it says so, stops the turn, shuts down.
    Leave,
    /// The person stops the turn, and only later closes the program.
    StopFirst,
}

/// Leaving is not a stop. A stop hands the queue back to the composer; when the
/// program itself goes the composer goes too, so the words stay with the
/// session — and are not handed back as well, which would be a second copy.
#[tokio::test]
#[serial_test::serial(engine)]
async fn an_orderly_end_keeps_the_queue_and_a_stop_hands_it_back() {
    for end in [End::Shutdown, End::Leave, End::StopFirst] {
        let e = env();
        let p = e.project.path();
        let recorder = Arc::new(Recorder::default());
        let mut rt = CodingRuntime::start(start_attended(p, &recorder, SessionMode::Fresh))
            .await
            .unwrap();
        let id = rt.session.as_ref().unwrap().id.clone();
        turn(&mut rt, "BASE").await;
        rt.handle
            .submit(UserInput::from("hold queue turn"))
            .await
            .unwrap();
        for (receipt, text) in [("tui-1", "first"), ("web-2", "second")] {
            let ack = rt
                .handle
                .enqueue(receipt.into(), UserInput::from(text))
                .await
                .unwrap();
            assert!(matches!(ack, SubmitReceipt::Queued { .. }), "{end:?}");
        }
        if end == End::Leave {
            rt.handle.keep_queue().await.unwrap();
        }
        if end != End::Shutdown {
            rt.handle.cancel().await.unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                while !matches!(
                    rt.events.recv().await.unwrap().event,
                    CodingRuntimeEvent::TurnFinished(_)
                ) {}
            })
            .await
            .expect("the turn stops");
        }
        // Only a stop answers them, after the turn it ended.
        let mut handed_back = Vec::new();
        if end == End::StopFirst {
            tokio::time::timeout(Duration::from_secs(10), async {
                while handed_back.len() < 2 {
                    if let CodingRuntimeEvent::Agent(
                        atomcode_kernel::event::AgentEvent::Rejected { command, .. },
                    ) = rt.events.recv().await.unwrap().event
                    {
                        handed_back.push(command);
                    }
                }
            })
            .await
            .expect("a stop hands the queue back");
        }
        rt.handle.shutdown().await.unwrap();
        while let Some(envelope) = rt.events.recv().await {
            if let CodingRuntimeEvent::Agent(atomcode_kernel::event::AgentEvent::Rejected {
                command,
                ..
            }) = envelope.event
            {
                handed_back.push(command);
            }
        }
        rt.task.await.unwrap();

        let recorder = Arc::new(Recorder::default());
        let rt = CodingRuntime::start(start_attended(
            p,
            &recorder,
            SessionMode::Resume(id.clone()),
        ))
        .await
        .unwrap();
        let drafts = previews(&rt);
        let texts: Vec<_> = drafts.iter().map(|item| item.text.as_str()).collect();
        if end == End::StopFirst {
            assert_eq!(handed_back, ["tui-1", "web-2"], "{end:?}");
            assert!(texts.is_empty(), "{end:?}: handed back once: {texts:?}");
        } else {
            assert!(handed_back.is_empty(), "{end:?}: {handed_back:?}");
            assert_eq!(texts, ["first", "second"], "{end:?}");
            assert!(drafts.iter().all(|item| item.recovered));
        }
        assert!(
            recorder.requests.lock().unwrap().is_empty(),
            "{end:?}: opening the session runs nothing"
        );
        rt.handle.shutdown().await.unwrap();
        rt.task.await.unwrap();
    }
}
