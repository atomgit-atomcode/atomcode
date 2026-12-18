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

#[tokio::test]
async fn a_second_session_gets_its_own_runtime_while_the_tui_keeps_its_view() {
    let profile = tempfile::tempdir().unwrap();
    let project = profile.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::env::set_var("ATOMCODE_HOME", profile.path());
    std::fs::write(
        atomcode_config::Config::default_path(),
        r#"
default_provider = "local-test"

[providers.local-test]
type = "openai"
model = "test"
base_url = "http://127.0.0.1:1/v1"
api_key = "test"
"#,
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

    // A session in one of the terminal's background slots is the terminal's
    // too: switching to it brings it to the terminal's front, as before —
    // opening it beside would collide with the lease the slot holds.
    let owner: Arc<Terminal> = Arc::new(Terminal {
        switched_to: Default::default(),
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
    assert_eq!(*owner.switched_to.lock().unwrap(), ["background-slot"]);

    // Serving the other conversations moved the registry's "current" session,
    // but a request that names none — the phone's stop, an unscoped answer,
    // the terminal echoing its input — is still about the terminal's.
    assert_eq!(
        atomcode_daemon::native_live::binding()
            .expect("the terminal's binding")
            .session_id,
        "embedded-session"
    );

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
