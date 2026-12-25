//! A WebUI hosted by the CLI/TUI may open a second conversation without
//! navigating the terminal's runtime.
//!
//! The embedded runtime belongs to the TUI and serves its own session. A
//! request naming another session used to be refused (`embedded runtime is
//! bound to session …`), which is why a single WebUI instance could not run two
//! conversations. It now gets a headless runtime of its own, exactly like the
//! daemon's parallel sessions, while the embedded session keeps its view.

use std::sync::Arc;

use atomcode_coding::{
    CodingRuntimeHandle, DriverCommand, RuntimePhase, RuntimeStatus, RuntimeUnavailable,
};
use atomcode_daemon::live_hub::{HubError, LiveRuntimeControl};
use atomcode_daemon::native_live::{EmbeddedSessions, Resumed};
use atomcode_kernel::message::SessionSnapshot;

struct IdleControl;

impl LiveRuntimeControl for IdleControl {
    fn status(&self) -> RuntimeStatus {
        RuntimeStatus {
            generation: 1,
            phase: RuntimePhase::Ready,
        }
    }

    fn dispatch(&self, _command: DriverCommand) -> Result<(), RuntimeUnavailable> {
        Err(RuntimeUnavailable)
    }

    fn handle(&self) -> Option<CodingRuntimeHandle> {
        None
    }
}

/// The terminal's session owner: its own session on screen and one in a
/// background slot. Remembers where it was asked to switch.
struct Terminal {
    switched_to: std::sync::Mutex<Vec<String>>,
    /// A question is on its screen, which it does not leave.
    asking: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl EmbeddedSessions for Terminal {
    fn owns(&self, session: &str) -> bool {
        matches!(session, "embedded-session" | "background-slot")
    }
    fn hidden(&self, _session: &str) -> bool {
        false
    }
    async fn switch(&self, _expected: String, session: String) -> Result<Resumed, HubError> {
        if self.asking.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(HubError::ActiveTurn);
        }
        self.switched_to.lock().unwrap().push(session.clone());
        Ok(Resumed {
            changed: atomcode_coding::SessionChanged {
                generation: atomcode_coding::RuntimeGeneration(1),
                session_id: Some(session),
                working_dir: std::path::PathBuf::new(),
            },
            forked_from: None,
        })
    }
}

async fn first_sse_event(mut response: reqwest::Response) -> serde_json::Value {
    let mut buffer = Vec::new();
    loop {
        let chunk = response
            .chunk()
            .await
            .unwrap()
            .expect("initial SSE snapshot");
        buffer.extend_from_slice(&chunk);
        if let Some(end) = buffer.windows(2).position(|bytes| bytes == b"\n\n") {
            let event = std::str::from_utf8(&buffer[..end]).unwrap();
            let payload = event.strip_prefix("data: ").expect("initial data event");
            return serde_json::from_str(payload).unwrap();
        }
    }
}

/// A model endpoint that holds every request until it is let go, counting the
/// ones that arrived: two counted at once is two conversations in flight.
struct HeldModel {
    arrived: Arc<std::sync::atomic::AtomicUsize>,
    release: tokio::sync::watch::Sender<bool>,
    base_url: String,
}

async fn held_model() -> HeldModel {
    use axum::response::IntoResponse;
    let arrived = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (release, released) = tokio::sync::watch::channel(false);
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post({
            let arrived = arrived.clone();
            move |_: axum::body::Bytes| {
                let arrived = arrived.clone();
                let mut released = released.clone();
                async move {
                    arrived.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = released.wait_for(|go| *go).await;
                    let chunk = serde_json::json!({
                        "choices": [{ "delta": { "content": "done" }, "finish_reason": "stop" }]
                    });
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                    )
                        .into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    HeldModel {
        arrived,
        release,
        base_url: format!("http://{addr}/v1"),
    }
}

/// Poll `probe` until it holds, for at most ten seconds.
async fn eventually<F, Fut>(what: &str, mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !probe().await {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_second_session_gets_its_own_runtime_while_the_tui_keeps_its_view() {
    let profile = tempfile::tempdir().unwrap();
    let project = profile.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::env::set_var("ATOMCODE_HOME", profile.path());
    let model = held_model().await;
    std::fs::write(
        atomcode_config::Config::default_path(),
        format!(
            r#"
default_provider = "local-test"

[providers.local-test]
type = "openai"
model = "test"
base_url = "{}"
api_key = "test"
"#,
            model.base_url
        ),
    )
    .unwrap();

    // The TUI shares its own session before the browser opens.
    let embedded_dir = project.clone();
    let binding = atomcode_daemon::native_live::register_embedded_runtime(
        "embedded-session".into(),
        embedded_dir.clone(),
        "local-test".into(),
        "fingerprint".into(),
        SessionSnapshot::new(Vec::new()),
        Arc::new(IdleControl),
    )
    .expect("the embedded runtime registers before any headless one exists");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(atomcode_daemon::run_server(atomcode_daemon::ServerOpts {
        host: addr.ip().to_string(),
        port: addr.port(),
        cli_override: atomcode_telemetry::CliOverride { disabled: true },
        idle_timeout_secs: 0,
        startup_mode: atomcode_telemetry::SessionMode::Webui,
        webui_tokens: None,
        working_dir_override: Some(project.clone()),
        quiet: true,
        prebound_listener: Some(listener),
        owner_shutdown: None,
        app_user_id: None,
        daemon_token_file: None,
    }));

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap();

    // The browser opens a fresh conversation, which is the second session.
    let created: serde_json::Value = client
        .post(format!("http://{addr}/sessions"))
        .json(&serde_json::json!({ "working_dir": project }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let second = created["id"].as_str().unwrap().to_string();
    assert_ne!(second, "embedded-session");

    // Before the fix this answered 404 with "embedded runtime is bound to
    // session …", so the second tab could never start.
    let second_view = client
        .get(format!("http://{addr}/live?session_id={second}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        second_view.status(),
        reqwest::StatusCode::OK,
        "the second session must join its own runtime"
    );
    let second_snapshot = first_sse_event(second_view).await;
    assert_eq!(second_snapshot["type"], "snapshot");
    assert_eq!(second_snapshot["session_id"], second.as_str());

    // Both conversations this process serves can be switched to as they are; a
    // session neither of its runtimes is in cannot, whatever lease it is under.
    assert!(atomcode_daemon::native_live::opens_in_place(
        "embedded-session"
    ));
    assert!(atomcode_daemon::native_live::opens_in_place(&second));
    assert!(!atomcode_daemon::native_live::opens_in_place(
        "background-slot"
    ));
    let bucket = atomcode_capabilities::session::SessionManager::project_hash(
        &project,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let holder: serde_json::Value = client
        .get(format!(
            "http://{addr}/projects/{bucket}/sessions/{second}/activity"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(holder["activity"], "open", "{holder}");
    assert_eq!(holder["opens_in_place"], true, "{holder}");

    // An unscoped request still means the TUI's view, even though serving the
    // second session moved the registry's current session there.
    let embedded_view = client
        .get(format!("http://{addr}/live"))
        .send()
        .await
        .unwrap();
    assert_eq!(embedded_view.status(), reqwest::StatusCode::OK);
    let embedded_snapshot = first_sse_event(embedded_view).await;
    assert_eq!(embedded_snapshot["session_id"], "embedded-session");

    // What the page actually does in sync mode: "new conversation" creates the
    // session with `sync`, then switches to it. Neither may move the terminal —
    // it shares only its own session — and the new one runs beside it.
    let created = client
        .post(format!("http://{addr}/sessions"))
        .json(&serde_json::json!({ "working_dir": project, "sync": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        created.status(),
        reqwest::StatusCode::CREATED,
        "a sync-mode new conversation is not a request to move the terminal"
    );
    let third = created.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let switched: serde_json::Value = client
        .post(format!("http://{addr}/live/switch_session"))
        .json(&serde_json::json!({ "session_id": third }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(switched["ok"], true, "{switched}");
    assert_eq!(switched["session_id"], third.as_str());
    // No runtime moved, so no stream will announce it: the page must open the
    // new session's stream itself.
    assert_eq!(switched["moved_from"], serde_json::Value::Null);
    let terminal = || {
        atomcode_daemon::native_live::embedded_binding()
            .expect("the terminal is still sharing")
            .session_id
    };
    assert_eq!(terminal(), "embedded-session", "the terminal stayed put");
    // Back to the terminal's own session: that is the shared one, already there.
    let back: serde_json::Value = client
        .post(format!("http://{addr}/live/switch_session"))
        .json(&serde_json::json!({ "session_id": "embedded-session" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(back["ok"], true, "{back}");
    assert_eq!(back["session_id"], "embedded-session");
    assert_eq!(back["moved_from"], serde_json::Value::Null);

    // A session in one of the terminal's background slots is the terminal's
    // too: switching to it brings it to the terminal's front, as before —
    // opening it beside would collide with the lease the slot holds.
    let owner: Arc<Terminal> = Arc::new(Terminal {
        switched_to: Default::default(),
        asking: Default::default(),
    });
    let weak: std::sync::Weak<dyn EmbeddedSessions> = Arc::downgrade(&owner) as _;
    atomcode_daemon::native_live::register_embedded_sessions(weak);
    let slot: serde_json::Value = client
        .post(format!("http://{addr}/live/switch_session"))
        .json(&serde_json::json!({ "session_id": "background-slot" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slot["ok"], true, "{slot}");
    assert_eq!(slot["session_id"], "background-slot");
    assert_eq!(slot["moved_from"], "embedded-session");
    assert_eq!(*owner.switched_to.lock().unwrap(), ["background-slot"]);

    // A page that follows the terminal takes it along, to a session nobody runs
    // and to one the WebUI has been running beside it — whose runtime lets go
    // first, or the terminal would find the lease held and open a copy.
    let switch = |session: String, follow: &'static str| {
        let client = client.clone();
        async move {
            client
                .post(format!("http://{addr}/live/switch_session"))
                .json(&serde_json::json!({ "session_id": session, "follow": follow }))
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    let moves = || owner.switched_to.lock().unwrap().split_off(1);
    let idle = client
        .post(format!("http://{addr}/sessions"))
        .json(&serde_json::json!({ "working_dir": project, "sync": true }))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let followed = switch(idle.clone(), "when_free").await;
    assert_eq!(followed["ok"], true, "{followed}");
    assert_eq!(followed["session_id"], idle.as_str());
    assert_eq!(followed["moved_from"], "embedded-session");
    assert_eq!(moves(), [idle]);

    // With a question on its screen the terminal stays, and the page goes on
    // beside it; asking for the terminal itself says why it does not come.
    let asked = client
        .post(format!("http://{addr}/sessions"))
        .json(&serde_json::json!({ "working_dir": project }))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let asking = |now| owner.asking.store(now, std::sync::atomic::Ordering::SeqCst);
    asking(true);
    let alone = switch(asked.clone(), "when_free").await;
    assert_eq!(alone["ok"], true, "{alone}");
    assert_eq!(alone["session_id"], asked.as_str());
    assert_eq!(alone["forked_from"], serde_json::Value::Null);
    assert_eq!(alone["moved_from"], serde_json::Value::Null);
    assert!(atomcode_daemon::native_live::binding_in(&asked).is_some());
    let refused = switch(asked.clone(), "now").await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["active_turn"], true);
    // Back to the terminal's own session, to answer: joined where it is.
    let back = switch("embedded-session".into(), "when_free").await;
    assert_eq!(back["ok"], true, "{back}");
    assert_eq!(back["session_id"], "embedded-session");
    assert!(moves().is_empty(), "the terminal stayed put");
    asking(false);
    // Answered, it follows again — also to the session a page just looked at and
    // left: an idle one has no event that would tell the stream nobody reads it.
    let left = client
        .get(format!("http://{addr}/live?session_id={asked}"))
        .send()
        .await
        .unwrap();
    assert_eq!(first_sse_event(left).await["terminal"], "beside");
    eventually("the terminal follows to a session left by its page", || {
        let followed = switch(asked.clone(), "when_free");
        async move { followed.await["moved_from"] == "embedded-session" }
    })
    .await;
    assert_eq!(moves(), [asked]);

    // Another window watches this one: navigating there joins it and leaves the
    // terminal alone; only asking for it in the terminal hands it over.
    let watching = client
        .get(format!("http://{addr}/live?session_id={third}"))
        .send()
        .await
        .unwrap();
    let joined = switch(third.clone(), "when_free").await;
    assert_eq!(joined["ok"], true, "{joined}");
    assert_eq!(joined["moved_from"], serde_json::Value::Null);
    assert!(moves().is_empty(), "the terminal stayed put");
    assert_eq!(first_sse_event(watching).await["terminal"], "beside");
    let handed = switch(third.clone(), "now").await;
    assert_eq!(handed["ok"], true, "{handed}");
    assert_eq!(handed["moved_from"], "embedded-session");
    assert_eq!(moves(), [third.clone()]);
    assert!(
        atomcode_daemon::native_live::binding_in(&third).is_none(),
        "its runtime beside the terminal is gone"
    );

    // Serving the other conversations moved the registry's "current" session,
    // but a request that names none — the phone's stop, an unscoped answer,
    // the terminal echoing its input — is still about the terminal's.
    assert_eq!(
        atomcode_daemon::native_live::binding()
            .expect("the terminal's binding")
            .session_id,
        "embedded-session"
    );

    // The approval mode is one conversation's alone. Before, a tab switching
    // its own session to Plan switched the live view — the terminal's runtime —
    // and left its own session as it was.
    let mode = |query: String| {
        let client = client.clone();
        async move {
            client
                .get(format!("http://{addr}/approval_mode{query}"))
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()["mode"]
                .clone()
        }
    };
    let terminal_mode = mode(String::new()).await;
    let set: serde_json::Value = client
        .post(format!("http://{addr}/approval_mode"))
        .json(&serde_json::json!({ "mode": "plan", "session_id": second }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set["ok"], true, "{set}");
    assert_eq!(set["mode"], "plan");
    eventually("the session's view shows its new mode", || {
        let mode = mode(format!("?session_id={second}"));
        async move { mode.await == "plan" }
    })
    .await;
    assert_ne!(terminal_mode, "plan");
    assert_eq!(
        mode(String::new()).await,
        terminal_mode,
        "the terminal's mode stayed"
    );

    // Exercise the real stream and mode routes together. The unit test
    // mode_request_applies_plan_after_joining_a_stream_started_in_build
    // fixes the exact interleaving independently of HTTP scheduling.
    let fresh = client
        .post(format!("http://{addr}/sessions"))
        .json(&serde_json::json!({ "working_dir": project }))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let stream = tokio::spawn(
        client
            .get(format!("http://{addr}/live?session_id={fresh}"))
            .send(),
    );
    let set: serde_json::Value = client
        .post(format!("http://{addr}/approval_mode"))
        .json(&serde_json::json!({ "mode": "plan", "session_id": fresh }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set["ok"], true, "{set}");
    assert_eq!(set["mode"], "plan");
    assert_eq!(
        stream.await.unwrap().unwrap().status(),
        reqwest::StatusCode::OK
    );
    eventually("the runtime runs in the mode that was answered", || {
        let mode = mode(format!("?session_id={fresh}"));
        async move { mode.await == "plan" }
    })
    .await;

    // Two conversations beside the terminal talk to the model at the same
    // time, and `/health` counts both — not only the terminal's idle one.
    let health = || {
        let client = client.clone();
        async move {
            client
                .get(format!("http://{addr}/health"))
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    for session in [&second, &third] {
        let sent: serde_json::Value = client
            .post(format!("http://{addr}/live/message"))
            .json(&serde_json::json!({ "message": "hello", "session_id": session }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sent["accepted"], true, "{sent}");
    }
    eventually("both requests reach the model together", || {
        let arrived = model.arrived.clone();
        async move { arrived.load(std::sync::atomic::Ordering::SeqCst) >= 2 }
    })
    .await;
    assert_eq!(health().await["active_live"], 2);
    let delete = |session: String| {
        let request = client.delete(format!(
            "http://{addr}/projects/{bucket}/sessions/{session}"
        ));
        async move {
            let response = request.send().await.unwrap();
            let status = response.status();
            (status, response.json::<serde_json::Value>().await.unwrap())
        }
    };
    // One that is working is not deleted from under its turn.
    let (status, busy_delete) = delete(second.clone()).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT, "{busy_delete}");
    assert_eq!(busy_delete["code"], "SESSION_BUSY", "{busy_delete}");
    // Nor is it handed to the terminal: that would cut its turn short.
    let handed = switch(second.clone(), "now").await;
    assert_eq!(handed["ok"], false, "{handed}");
    assert_eq!(handed["active_turn"], true, "{handed}");
    let joined = switch(second.clone(), "when_free").await;
    assert_eq!(joined["ok"], true, "{joined}");
    assert_eq!(joined["moved_from"], serde_json::Value::Null);
    assert!(moves().is_empty());
    assert_eq!(health().await["active_live"], 2, "both still run");
    // A message queued in one conversation is taken back from that one. The
    // terminal's, which a request naming no session is about, never had it.
    let queued: serde_json::Value = client
        .post(format!("http://{addr}/live/message"))
        .json(&serde_json::json!({
            "message": "then this",
            "session_id": second,
            "client_input_id": "web-queued",
            "queue": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(queued["disposition"], "queued", "{queued}");
    let remove = |session: Option<&String>| {
        let request = client
            .post(format!("http://{addr}/live/queue/action"))
            .json(&serde_json::json!({
                "client_input_id": "web-queued",
                "action": "remove",
                "session_id": session,
            }));
        async move {
            request
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    assert_eq!(remove(None).await["applied"], false);
    assert_eq!(remove(Some(&third)).await["applied"], false);
    let removed = remove(Some(&second)).await;
    assert_eq!(removed["applied"], true, "{removed}");
    // Stopping one stops that one: the other is still waiting on the model.
    let stopped: serde_json::Value = client
        .post(format!("http://{addr}/live/stop"))
        .json(&serde_json::json!({ "session_id": second }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stopped["accepted"], true, "{stopped}");
    eventually("only the stopped conversation ends", || {
        let health = health();
        async move { health.await["active_live"] == 1 }
    })
    .await;
    // An idle one beside the terminal is held only by this daemon's own runtime:
    // deleting it works, also while another conversation is running.
    let (status, deleted) = delete(fresh.clone()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{deleted}");
    assert!(atomcode_daemon::native_live::binding_in(&fresh).is_none());
    // So does one that was just stopped, though the model has still not answered
    // what its first prompt asked in the background (a name for it).
    let (status, deleted) = delete(second.clone()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{deleted}");
    assert_eq!(terminal(), "embedded-session");
    assert_eq!(health().await["active_live"], 1);
    model.release.send(true).unwrap();
    eventually("the other conversation finishes its turn", || {
        let health = health();
        async move { health.await["active_live"] == 0 }
    })
    .await;

    // A session another atomcode holds is opened as a copy, as switching to
    // one always did, instead of failing with "already in use".
    let busy = client
        .post(format!("http://{addr}/sessions"))
        .json(&serde_json::json!({ "working_dir": project }))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let elsewhere = atomcode_capabilities::session::SessionManager::for_project(
        &project,
        &atomcode_coding::config::product_dirs_from_env(),
    )
    .acquire_lease(&busy)
    .expect("another process holds the session");
    // A second opener must not be able to write to a pending copy before
    // the first opener either transfers the lease or discards the copy.
    let manager = atomcode_capabilities::session::SessionManager::for_project(
        &project,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let pending = atomcode_daemon::native_live::session_to_open_beside(&busy, &project).unwrap();
    let pending_id = pending.id.clone();
    assert_eq!(pending.forked_from.as_deref(), Some(busy.as_str()));
    assert!(manager.read_meta(&pending_id).is_ok());
    assert!(matches!(
        manager.acquire_lease(&pending_id),
        Err(atomcode_capabilities::session::SessionStoreError::SessionInUse { .. })
    ));
    pending.discard_copy();
    assert!(matches!(
        manager.read_meta(&pending_id),
        Err(atomcode_capabilities::session::SessionStoreError::NotFound { .. })
    ));
    assert!(manager.read_meta(&busy).is_ok());
    let copied: serde_json::Value = client
        .post(format!("http://{addr}/live/switch_session"))
        .json(&serde_json::json!({ "session_id": busy }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(copied["ok"], true, "{copied}");
    assert_eq!(copied["forked_from"], busy.as_str());
    assert_ne!(copied["session_id"], busy.as_str());
    // After the response the runtime alone must still hold the copy.
    assert!(matches!(
        manager.acquire_lease(copied["session_id"].as_str().unwrap()),
        Err(atomcode_capabilities::session::SessionStoreError::SessionInUse { .. })
    ));

    // Held elsewhere but refused for another reason (here: no provider to run
    // it on): that refusal is the answer, and no copy is left on disk.
    // Every conversation on disk, by id, in whichever form it has yet: a new
    // one is a snapshot until it is first opened, then an event log.
    let sessions_on_disk = || {
        fn walk(dir: &std::path::Path, ids: &mut std::collections::BTreeSet<String>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, ids);
                } else if path.extension().is_some_and(|ext| {
                    ["events", "index", "meta", "snapshot"]
                        .iter()
                        .any(|kind| ext == *kind)
                }) {
                    let name = path.file_name().unwrap().to_string_lossy();
                    ids.insert(name.split('.').next().unwrap().to_string());
                }
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        walk(
            &atomcode_capabilities::session::SessionManager::sessions_root(
                &atomcode_coding::config::product_dirs_from_env(),
            ),
            &mut ids,
        );
        ids
    };
    // A session never copied before: copying a source again takes back its
    // earlier unused copy, so the one above would hide a new copy in the count.
    let held = client
        .post(format!("http://{addr}/sessions"))
        .json(&serde_json::json!({ "working_dir": project }))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let held_elsewhere = atomcode_capabilities::session::SessionManager::for_project(
        &project,
        &atomcode_coding::config::product_dirs_from_env(),
    )
    .acquire_lease(&held)
    .expect("another process holds the session");
    let config_path = atomcode_config::Config::default_path();
    let config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(&config_path, "default_provider = \"local-test\"\n").unwrap();
    let before = sessions_on_disk();
    assert!(before.contains(&held));
    let refused: serde_json::Value = client
        .post(format!("http://{addr}/live/switch_session"))
        .json(&serde_json::json!({ "session_id": held }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("not found"),
        "{refused}"
    );
    assert_eq!(sessions_on_disk(), before, "no copy was made for it");
    std::fs::write(&config_path, config).unwrap();
    drop(held_elsewhere);
    drop(elsewhere);
    assert_eq!(terminal(), "embedded-session");

    // The escape hatch: a wedged conversation beside the terminal can be
    // released, the terminal's own runtime cannot — named or not.
    let release = |body: serde_json::Value| {
        let client = client.clone();
        async move {
            client
                .post(format!("http://{addr}/live/release"))
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    let refused = release(serde_json::json!({})).await;
    assert_eq!(refused["released"], false);
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("in-process TUI"));
    let refused = release(serde_json::json!({ "session_id": "embedded-session" })).await;
    assert_eq!(refused["released"], false);
    let released = release(serde_json::json!({ "session_id": third })).await;
    assert_eq!(released["released"], true, "{released}");
    assert_eq!(terminal(), "embedded-session");

    // Sharing can still be (re)attached after a headless runtime exists: only
    // a runtime on the *same* session is in the way.
    atomcode_daemon::native_live::unregister_embedded_runtime(&binding)
        .expect("the embedded view detaches");
    atomcode_daemon::native_live::register_embedded_runtime(
        "embedded-session".into(),
        embedded_dir,
        "local-test".into(),
        "fingerprint".into(),
        SessionSnapshot::new(Vec::new()),
        Arc::new(IdleControl),
    )
    .expect("a headless runtime for another session does not block sharing");

    server.abort();
}
