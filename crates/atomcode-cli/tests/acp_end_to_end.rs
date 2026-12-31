//! End-to-end integration test: an in-process ACP client drives the fully-wired
//! agent through `initialize → session/new → session/prompt` over a duplex
//! [`Channel`] (no subprocess, no network), backed by a scripted stub provider.
//!
//! Harness decision (Task 1 spike): the `agent-client-protocol` crate exposes
//! `Channel::duplex() -> (Channel, Channel)`, two endpoints wired to each other,
//! each implementing `ConnectTo<R>` for any role. We run the real agent
//! (`atomcode::acp::serve_over`) over one endpoint and a `Client.builder()` over
//! the other — the same handlers production uses, just over an in-memory pipe.
//!
//! The stub is `atomcode_kernel::testkit::MockProvider`, the kernel's own
//! scriptable `LlmProvider` (exported unconditionally — no feature flag). It is
//! injected via `AcpServeOptions.provider_factory`, so each session gets a
//! factory-built stub and the agent never touches the network. The fact that
//! `session/new` returns a sessionId at all proves the real
//! `prepare → assemble → spawn` pipeline ran with the injected stub.

use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol::schema::v1::{
    CloseSessionRequest, ContentBlock, CreateElicitationRequest, CreateElicitationResponse,
    DeleteSessionRequest, ElicitationAcceptAction, ElicitationAction, ElicitationCapabilities,
    ElicitationContentValue, ElicitationFormCapabilities, InitializeRequest, ListSessionsRequest,
    LoadSessionRequest, NewSessionRequest, PromptRequest, ResumeSessionRequest,
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectOption, SessionId, SessionNotification, SetSessionConfigOptionRequest,
    TextContent,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::{Channel, Client, ConnectionTo};
use atomcode::acp::engine::EngineConfig;
use atomcode::acp::{serve_over, AcpServeOptions};
use atomcode_coding::{CodingAgentConfig, CodingProviderFactory, ProviderBuildError};
use atomcode_kernel::provider::LlmProvider;
use atomcode_kernel::stream::{ProviderError, StreamEvent};
use atomcode_kernel::testkit::{MockProvider, RecordingProvider};

struct StubProviderFactory(Arc<dyn LlmProvider>);

impl CodingProviderFactory for StubProviderFactory {
    fn build(
        &self,
        _config: &CodingAgentConfig,
        _session_id: Option<&str>,
    ) -> Result<Arc<dyn LlmProvider>, ProviderBuildError> {
        Ok(Arc::clone(&self.0))
    }
}

/// A dummy, non-routable engine config. The provider is injected, so none of
/// these reach the network — `base_url` is never dialed.
fn dummy_engine() -> EngineConfig {
    let mut config = atomcode_coding::CodingAgentConfig::new(
        "test-key",
        "http://127.0.0.1:1",
        "stub-model",
        ".",
        atomcode_coding::config::product_dirs_from_env(),
    );
    config.context_window = 200_000;
    config.chat_options.max_tokens = Some(8192);
    EngineConfig::from_coding_config(config)
}

// Clients use Method not found to fall back to session/set_config_option.
// Bypass typed requests so the test can send methods absent from the schema.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn unsupported_requests_return_method_not_found_in_both_protocols() {
    use futures::{SinkExt, StreamExt};
    use serde_json::{json, Value};

    for initialize in [
        json!({"protocolVersion":1,"clientCapabilities":{}}),
        json!({"protocolVersion":2,"info":{"name":"fallback","version":"1"},"capabilities":{}}),
    ] {
        let (input, incoming) = futures::channel::mpsc::unbounded::<String>();
        let (outgoing, mut output) = futures::channel::mpsc::unbounded::<String>();
        let transport = agent_client_protocol::Lines::new(
            outgoing.sink_map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
            incoming.map(Ok::<_, std::io::Error>),
        );
        let task = tokio::spawn(serve_over(AcpServeOptions::default(), transport));
        for (id, method, params) in [
            (1, "initialize", initialize.clone()),
            (
                2,
                "session/set_model",
                json!({"sessionId":"s","modelId":"m"}),
            ),
            (3, "test/unknown", json!({})),
        ] {
            input
                .unbounded_send(
                    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string(),
                )
                .unwrap();
            let line = tokio::time::timeout(Duration::from_secs(5), output.next())
                .await
                .unwrap()
                .unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["id"], id, "{reply}");
            if method == "initialize" {
                assert_eq!(
                    reply["result"]["protocolVersion"], initialize["protocolVersion"],
                    "{reply}"
                );
            } else {
                assert_eq!(reply["error"]["code"], -32601, "{reply}");
            }
        }
        drop(input);
        task.await.unwrap().unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn codingplan_authentication_round_trips_in_both_protocols() {
    use futures::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;

    for version in [1, 2] {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("ATOMCODE_HOME", home.path());
        let cwd = tempfile::tempdir().unwrap();
        let login = home.path().join("login");
        std::fs::write(
            &login,
            r#"#!/bin/sh
if [ -f "$2.wait" ]; then
    touch "$2.started"
    exec sleep 60
fi
cp "$2" "${2%/*}/auth.toml"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&login, std::fs::Permissions::from_mode(0o700)).unwrap();
        let fixture = home.path().join("fixture.toml");
        std::fs::write(
            &fixture,
            "access_token = 'synthetic'\ntoken_type = 'Bearer'\n[user]\nid = 'fixture'\nusername = 'fixture'\n",
        ).unwrap();
        let mut config = dummy_engine().to_coding_config(cwd.path().to_owned());
        config.base_url = "https://llm-api.atomgit.com/v1".into();
        let engine = EngineConfig::from_coding_config(config).with_authentication(
            atomcode::acp::authentication::Authentication::new(
                login,
                fixture,
                home.path().to_owned(),
            ),
        );
        let (input, incoming) = futures::channel::mpsc::unbounded::<String>();
        let (outgoing, mut output) = futures::channel::mpsc::unbounded::<String>();
        let transport = agent_client_protocol::Lines::new(
            outgoing.sink_map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
            incoming.map(Ok::<_, std::io::Error>),
        );
        let task = tokio::spawn(serve_over(
            AcpServeOptions {
                engine: Some(engine),
                provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(MockProvider::new(
                    vec![],
                ))))),
                ..Default::default()
            },
            transport,
        ));
        let cancel_input = input.clone();
        let mut request = async |id, method: &str, params: Value| {
            input
                .unbounded_send(
                    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string(),
                )
                .unwrap();
            loop {
                let line = output.next().await.expect("ACP stream closed");
                let reply: Value = serde_json::from_str(&line).unwrap();
                if reply["id"] == id && reply.get("method").is_none() {
                    break reply;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            let (params, login_method, logout_method, method_id) = if version == 1 {
                (json!({"protocolVersion":1}), "authenticate", "logout", "id")
            } else {
                (json!({"protocolVersion":2,"info":{"name":"auth-fixture","version":"1"},"capabilities":{}}), "auth/login", "auth/logout", "methodId")
            };
            let initialized = request(1, "initialize", params).await;
            assert_eq!(initialized["result"]["authMethods"][0][method_id], "codingplan", "{initialized}");
            if version == 1 {
                assert!(initialized["result"]["agentCapabilities"]["auth"]["logout"].is_object());
            }
            let new = || json!({"cwd":cwd.path(),"mcpServers":[]});
            let auth_required = serde_json::to_value(agent_client_protocol::Error::auth_required()).unwrap();
            let before = request(2, "session/new", new()).await;
            assert_eq!(before["error"]["code"], auth_required["code"], "{before}");
            let wrong_method = request(3, login_method, json!({"methodId":"other"})).await;
            assert_eq!(wrong_method["error"]["code"], -32602, "{wrong_method}");
            assert!(!home.path().join("auth.toml").exists());
            let wait = home.path().join("fixture.toml.wait");
            let started = home.path().join("fixture.toml.started");
            std::fs::write(&wait, "").unwrap();
            let cancel = async {
                while !started.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                cancel_input.unbounded_send(json!({
                    "jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":4}
                }).to_string()).unwrap();
            };
            let (cancelled, ()) = tokio::join!(request(4, login_method, json!({"methodId":"codingplan"})), cancel);
            let cancelled_error = serde_json::to_value(agent_client_protocol::Error::request_cancelled()).unwrap();
            assert_eq!(cancelled["error"]["code"], cancelled_error["code"], "{cancelled}");
            assert!(!home.path().join("auth.toml").exists());
            std::fs::remove_file(wait).unwrap();
            let login = request(5, login_method, json!({"methodId":"codingplan"})).await;
            assert!(login["result"].is_object(), "{login}");
            let after = request(6, "session/new", new()).await;
            assert!(after["result"]["sessionId"].is_string(), "{after}");
            let logout = request(7, logout_method, json!({})).await;
            assert!(logout["result"].is_object(), "{logout}");
            assert!(!home.path().join("auth.toml").exists());
            let after_logout = request(8, "session/new", new()).await;
            assert_eq!(after_logout["error"]["code"], auth_required["code"], "{after_logout}");
        }).await.unwrap();
        drop((input, cancel_input));
        task.await.unwrap().unwrap();
    }
}

fn read_then_reply(cwd: &std::path::Path, reply: &str) -> MockProvider {
    MockProvider::new(read_then_reply_events(cwd, reply)).with_ctx_window(200_000)
}

fn read_then_reply_events(cwd: &std::path::Path, reply: &str) -> Vec<Vec<StreamEvent>> {
    std::fs::write(cwd.join("notes.txt"), "first line\nsecond line\n").unwrap();
    vec![
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: "read-notes".into(),
                name: "read_file".into(),
                arguments: r#"{"file_path":"notes.txt","offset":2}"#.into(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta(reply.into()),
            StreamEvent::Done { truncated: false },
        ],
    ]
}

fn assert_read_location(update: &serde_json::Value, cwd: &std::path::Path) {
    assert_eq!(update["title"], "Read notes.txt");
    assert_eq!(update["kind"], "read");
    assert_eq!(
        update["locations"][0]["path"],
        cwd.join("notes.txt").to_str().unwrap()
    );
    assert_eq!(update["locations"][0]["line"], 2);
}

// `#[serial]`: both tests in this binary mutate the process-global `ATOMCODE_HOME`
// (each to its own tempdir); libtest runs them on parallel threads, so without
// serialization one test's `prepare()` could read the other's `set_var` value and
// write its snapshot into the wrong tempdir. Serializing them closes that race.
#[tokio::test]
#[serial_test::serial]
async fn initialize_new_prompt_streams_and_stops() {
    // Isolate global config (memory/hooks/MCP) so `prepare` is fast & hermetic:
    // an empty ATOMCODE_HOME means no global memory.md, no hooks.json, no MCP.
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    // A clean working dir with no `.mcp.json` → no MCP servers spawned.
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    let stub = read_then_reply(cwd.path(), "hello");

    // 2. Build the agent over one duplex endpoint with the injected stub.
    let (agent_channel, client_channel) = Channel::duplex();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(stub)))),
        auto_approve: false,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    // Collect every session/update notification the client receives.
    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));

    let cwd_path = cwd.path().to_path_buf();
    let updates_for_handler = Arc::clone(&updates);
    // Clone for the move-closure below; the original stays available for the
    // post-flight assertions (session/list cwd check).
    let cwd_path_in_client = cwd_path.clone();

    // 3. In-process ACP CLIENT over the paired endpoint.
    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notif: SessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
            // initialize
            let init = conn
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            // session/new — capturing a sessionId proves prepare/assemble/spawn
            // ran with the INJECTED stub provider.
            let new = conn
                .send_request(NewSessionRequest::new(cwd_path_in_client.clone()))
                .block_task()
                .await?;
            let sid = new.session_id.clone();
            // session/prompt
            let prompt = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("hi"))],
                ))
                .block_task()
                .await?;
            // session/list: exactly the one live session, with its cwd.
            let listed = conn
                .send_request(ListSessionsRequest::new())
                .block_task()
                .await?;
            // session/close: teardown the session. The persisted history stays
            // (close releases resources; delete removes history).
            let closed = conn
                .send_request(CloseSessionRequest::new(sid.clone()))
                .block_task()
                .await?;
            // session/list after close: the persisted record is still history.
            let after_close = conn
                .send_request(ListSessionsRequest::new())
                .block_task()
                .await?;
            // session/delete: removes the persisted record.
            let deleted = conn
                .send_request(DeleteSessionRequest::new(sid.clone()))
                .block_task()
                .await?;
            // session/list after delete: history is empty again.
            let after_delete = conn
                .send_request(ListSessionsRequest::new())
                .block_task()
                .await?;
            Ok((
                init,
                sid,
                prompt,
                listed,
                closed,
                after_close,
                deleted,
                after_delete,
            ))
        });

    let (init, sid, prompt, listed, closed, after_close, deleted, after_delete) =
        tokio::time::timeout(Duration::from_secs(30), client_run)
            .await
            .expect("client interaction timed out")
            .expect("client run failed");

    // initialize: protocol echoed + image prompt capability advertised.
    let init_json = serde_json::to_value(&init).unwrap();
    assert_eq!(
        init.protocol_version,
        ProtocolVersion::V1,
        "protocol echoed"
    );
    assert_eq!(
        init_json["agentCapabilities"]["promptCapabilities"]["image"], true,
        "image prompt capability must be advertised: {init_json}"
    );

    // prompt: terminal end_turn stop reason.
    let prompt_json = serde_json::to_value(&prompt).unwrap();
    assert_eq!(
        prompt_json["stopReason"], "end_turn",
        "prompt must end with end_turn: {prompt_json}"
    );

    // streaming: an agent_message_chunk carrying exactly "hello" was received.
    let got = updates.lock().unwrap().clone();
    let hello = got
        .iter()
        .find(|u| u["sessionUpdate"] == "agent_message_chunk");
    let hello = hello.unwrap_or_else(|| panic!("no agent_message_chunk in updates: {got:?}"));
    assert_eq!(
        hello["content"]["text"], "hello",
        "streamed chunk text must be 'hello': {hello}"
    );

    let read = got
        .iter()
        .find(|u| u["sessionUpdate"] == "tool_call" && u["toolCallId"] == "read-notes")
        .expect("live read tool call");
    assert_read_location(read, cwd.path());

    // auto-title: the first real user prompt derives a display title and is
    // broadcast once via the stable `session_info_update` notification.
    // The title comes from the USER prompt ("hi"), not the agent's reply.
    let info = got
        .iter()
        .find(|u| u["sessionUpdate"] == "session_info_update")
        .unwrap_or_else(|| panic!("no session_info_update in updates: {got:?}"));
    assert_eq!(
        info["title"], "hi",
        "session_info_update must carry the derived title: {info}"
    );
    assert_eq!(
        got.iter()
            .filter(|u| u["sessionUpdate"] == "session_info_update")
            .count(),
        1,
        "session_info_update must be sent exactly once per session: {got:?}"
    );

    // session lifecycle: list shows the live session with its cwd; close tears
    // it down but keeps the persisted history; delete removes it from history.
    assert_eq!(
        listed.sessions.len(),
        1,
        "one live session after session/new"
    );
    let listed_sid = listed.sessions[0].session_id.clone();
    assert_eq!(
        listed_sid, sid,
        "listed session matches the created session"
    );
    assert_eq!(
        listed.sessions[0].cwd, cwd_path,
        "listed session carries its cwd"
    );
    serde_json::to_value(&closed).unwrap(); // close response is an empty object
    assert_eq!(
        after_close.sessions.len(),
        1,
        "close releases the runtime but the session stays in history"
    );
    assert_eq!(
        after_close.sessions[0].session_id, sid,
        "persisted history carries the same wire id"
    );
    serde_json::to_value(&deleted).unwrap(); // delete response is an empty object
    assert!(
        after_delete.sessions.is_empty(),
        "delete removes the session from history"
    );

    // 5. Clean shutdown: connect_with already returned (client connection closed),
    //    which drops the client endpoint; the agent connection then ends. Abort
    //    the agent task defensively so the test process exits promptly.
    agent_task.abort();
}

/// Persisted conversation lifecycle: create → prompt → close → list shows the
/// persisted history → `session/resume` reconnects to the SAME session (no
/// replay, per v1) → the next prompt continues on the restored context →
/// `session/delete` removes it from history. Error cases: unknown session ids,
/// non-ACP ids, and cwd mismatches all fail closed with JSON-RPC errors.
#[tokio::test]
#[serial_test::serial]
async fn resume_reconnects_to_persisted_session() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // Two scripted turns: turn 1 before close, turn 2 after resume.
    let stub = MockProvider::new(vec![
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: "initial-plan".into(),
                name: "todowrite".into(),
                arguments: r#"{"todos":[{"content":"Verify the restored session plan","status":"in_progress"}]}"#.into(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("first: should I proceed?".into()),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: "finish-plan".into(),
                name: "todowrite".into(),
                arguments: r#"{"action":"update","id":1,"status":"completed"}"#.into(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("second".into()),
            StreamEvent::Done { truncated: false },
        ],
    ])
    .with_ctx_window(200_000);

    let (agent_channel, client_channel) = Channel::duplex();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(stub)))),
        auto_approve: true,
        session_config_options: vec![SessionConfigOption::select(
            "model",
            "Model",
            "previous-default",
            vec![
                SessionConfigSelectOption::new("previous-default", "Previous default"),
                SessionConfigSelectOption::new("stub-model", "Current model"),
            ],
        )],
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let updates_for_handler = Arc::clone(&updates);
    let updates_in_client = Arc::clone(&updates);
    let cwd_path = cwd.path().to_path_buf();
    let wrong_cwd = tempfile::tempdir().expect("wrong cwd tempdir");
    let wrong_cwd_path = wrong_cwd.path().to_path_buf();

    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notif: SessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, move |conn: ConnectionTo<_>| async move {
            conn.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let new = conn
                .send_request(NewSessionRequest::new(cwd_path.clone()))
                .block_task()
                .await?;
            let sid = new.session_id.clone();

            // Turn 1 (before close).
            let first = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("one"))],
                ))
                .block_task()
                .await?;
            let first_json = serde_json::to_value(&first).unwrap();
            assert_eq!(first_json["stopReason"], "end_turn");

            conn.send_request(CloseSessionRequest::new(sid.clone()))
                .block_task()
                .await?;

            let manager = atomcode_capabilities::session::SessionManager::for_project(
                &cwd_path,
                &atomcode_coding::config::product_dirs_from_env(),
            );
            manager
                .rename(sid.0.strip_prefix("acp-").unwrap(), "Saved title")
                .unwrap();
            let before_resume = updates_in_client.lock().unwrap().len();

            // The closed session stays in history with the same wire id.
            let listed = conn
                .send_request(ListSessionsRequest::new())
                .block_task()
                .await?;
            assert_eq!(listed.sessions.len(), 1);
            assert_eq!(listed.sessions[0].session_id, sid);

            // resume: silent restore, `{}` (+ modes/config state).
            let resumed = conn
                .send_request(ResumeSessionRequest::new(sid.clone(), cwd_path.clone()))
                .block_task()
                .await?;
            let resumed = serde_json::to_value(&resumed).unwrap();
            assert_eq!(
                resumed["configOptions"][0]["currentValue"], "stub-model",
                "{resumed}",
            );

            // Turn 2 (after resume) — proves the live session was rebuilt.
            let second = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("two"))],
                ))
                .block_task()
                .await?;
            let second_json = serde_json::to_value(&second).unwrap();
            assert_eq!(second_json["stopReason"], "end_turn");
            {
                let updates = updates_in_client.lock().unwrap();
                let restored = &updates[before_resume..];
                let titles: Vec<_> = restored
                    .iter()
                    .filter_map(|update| {
                        (update["sessionUpdate"] == "session_info_update")
                            .then(|| update["title"].as_str())
                            .flatten()
                    })
                    .collect();
                assert_eq!(titles, ["Saved title"], "{restored:?}");
                let statuses: Vec<_> = restored
                    .iter()
                    .filter(|update| update["sessionUpdate"] == "plan")
                    .filter_map(|update| update["entries"][0]["status"].as_str())
                    .collect();
                assert_eq!(statuses, ["in_progress", "completed"], "{restored:?}");
            }

            // Error cases fail closed (no silent fresh):
            // - unknown session id;
            let unknown = conn
                .send_request(ResumeSessionRequest::new(
                    SessionId::new("acp-definitely-missing"),
                    cwd_path.clone(),
                ))
                .block_task()
                .await;
            assert!(unknown.is_err(), "unknown session must error");
            // - cwd mismatch;
            let mismatch = conn
                .send_request(ResumeSessionRequest::new(sid.clone(), wrong_cwd_path))
                .block_task()
                .await;
            assert!(mismatch.is_err(), "cwd mismatch must error");
            // - resuming the LIVE session is a lease conflict, not a takeover.
            let live = conn
                .send_request(ResumeSessionRequest::new(sid.clone(), cwd_path.clone()))
                .block_task()
                .await;
            assert!(live.is_err(), "resuming a live session must error");

            // Load replays history and returns the same runtime selection.
            conn.send_request(CloseSessionRequest::new(sid.clone()))
                .block_task()
                .await?;
            let before_load = updates_in_client.lock().unwrap().len();
            let missing = conn
                .send_request(LoadSessionRequest::new(
                    SessionId::new("acp-definitely-missing"),
                    cwd_path.clone(),
                ))
                .block_task()
                .await;
            assert!(missing.is_err(), "loading an unknown session must fail");
            let loaded = conn
                .send_request(LoadSessionRequest::new(sid.clone(), cwd_path.clone()))
                .block_task()
                .await?;
            let loaded = serde_json::to_value(&loaded).unwrap();
            assert_eq!(
                loaded["configOptions"][0]["currentValue"], "stub-model",
                "{loaded}"
            );

            // delete removes the history.
            conn.send_request(DeleteSessionRequest::new(sid.clone()))
                .block_task()
                .await?;
            let after_delete = conn
                .send_request(ListSessionsRequest::new())
                .block_task()
                .await?;
            assert!(after_delete.sessions.is_empty());
            // A restarted editor rebuilds its slash menu from the load notification.
            // Check after the following round trips: the ad follows the load response.
            let updates = updates_in_client.lock().unwrap();
            let restored = &updates[before_load..];
            let replay = restored
                .iter()
                .position(|u| {
                    u["sessionUpdate"] == "agent_message_chunk" && u["content"]["text"] == "second"
                })
                .expect("load replays the last assistant reply");
            let ads: Vec<_> = restored
                .iter()
                .enumerate()
                .filter(|(_, u)| u["sessionUpdate"] == "available_commands_update")
                .collect();
            assert_eq!(ads.len(), 1, "only the successful load advertises commands");
            assert!(ads[0].0 > replay, "commands must follow history replay");
            let initial = updates[..before_resume]
                .iter()
                .find(|u| u["sessionUpdate"] == "available_commands_update")
                .expect("session/new advertises commands");
            assert_eq!(ads[0].1["availableCommands"], initial["availableCommands"]);
            Ok(())
        });

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("resume client run timed out")
        .expect("resume client run failed");

    let got = updates.lock().unwrap().clone();
    let texts: Vec<&str> = got
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|u| u["content"]["text"].as_str())
        .collect();
    assert!(
        texts.iter().any(|t| *t == "first: should I proceed?"),
        "turn 1 streamed before close: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| *t == "second"),
        "turn 2 streamed after resume: {texts:?}"
    );

    agent_task.abort();
}

/// Both wires use the live host, including a rebuilt runtime on resume.
/// Check what actually reaches the next request as well as the local replies.
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial]
async fn undo_after_resume_and_consecutive_undo_keep_only_the_earlier_exchange() {
    use atomcode_kernel::session::SessionEvent;
    use futures::{SinkExt, StreamExt};
    use serde_json::{json, Value};

    for version in [1, 2] {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("ATOMCODE_HOME", home.path());
        let cwd = tempfile::tempdir().unwrap();
        let script = ["answer-A", "answer-B", "answer-C", "answer-D"].map(|answer| {
            vec![
                StreamEvent::TextDelta(answer.into()),
                StreamEvent::Done { truncated: false },
            ]
        });
        let stub = RecordingProvider::new(script.into()).with_ctx_window(200_000);
        let calls = stub.calls();
        let (input, incoming) = futures::channel::mpsc::unbounded::<String>();
        let (outgoing, mut output) = futures::channel::mpsc::unbounded::<String>();
        let transport = agent_client_protocol::Lines::new(
            outgoing.sink_map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
            incoming.map(Ok::<_, std::io::Error>),
        );
        let task = tokio::spawn(serve_over(
            AcpServeOptions {
                engine: Some(dummy_engine()),
                provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(stub)))),
                ..Default::default()
            },
            transport,
        ));
        let mut id = 0;
        let mut request = async |method: &str, params: Value| {
            id += 1;
            input
                .unbounded_send(
                    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string(),
                )
                .unwrap();
            let mut text = String::new();
            let mut result = None;
            // v2 acknowledges immediately and ends the turn with a separate update.
            let mut waiting_for_idle = version == 2 && method == "session/prompt";
            loop {
                let line = tokio::time::timeout(Duration::from_secs(15), output.next())
                    .await
                    .unwrap()
                    .unwrap();
                let msg: Value = serde_json::from_str(&line).unwrap();
                assert!(msg.get("error").is_none(), "{msg}");
                let update = &msg["params"]["update"];
                if update["sessionUpdate"] == "agent_message_chunk" {
                    text.push_str(update["content"]["text"].as_str().unwrap());
                }
                if waiting_for_idle && update["state"] == "idle" {
                    assert_eq!(update["stopReason"], "end_turn");
                    waiting_for_idle = false;
                }
                if msg["id"] == id && msg.get("method").is_none() {
                    if version == 1 && method == "session/prompt" {
                        assert_eq!(msg["result"]["stopReason"], "end_turn");
                    }
                    result = Some(msg["result"].clone());
                }
                if !waiting_for_idle {
                    if let Some(result) = result.take() {
                        break (result, text);
                    }
                }
            }
        };
        let init = if version == 1 {
            json!({"protocolVersion":1,"clientCapabilities":{}})
        } else {
            json!({"protocolVersion":2,"info":{"name":"undo-test","version":"1"},"capabilities":{}})
        };
        assert_eq!(
            request("initialize", init).await.0["protocolVersion"],
            version
        );
        let new = request("session/new", json!({"cwd":cwd.path(),"mcpServers":[]}))
            .await
            .0;
        let sid = new["sessionId"].as_str().unwrap();
        let prompt = |text: &str| json!({"sessionId":sid,"prompt":[{"type":"text","text":text}]});
        for letter in ["A", "B", "C"] {
            let (_, reply) = request("session/prompt", prompt(&format!("question-{letter}"))).await;
            assert_eq!(reply, format!("answer-{letter}"));
        }
        request("session/close", json!({"sessionId":sid})).await;
        let manager = atomcode_capabilities::session::SessionManager::for_project(
            cwd.path(),
            &atomcode_coding::config::product_dirs_from_env(),
        );
        let native = sid.strip_prefix("acp-").unwrap();
        let original = manager.load_events(native).unwrap();
        request(
            "session/resume",
            json!({"sessionId":sid,"cwd":cwd.path(),"mcpServers":[]}),
        )
        .await;
        for (command, expected) in [
            ("/undo", "undo: back to before `question-C`"),
            ("/undo 1", "undo: back to before `question-B`"),
            ("/undo 2", "undo: only 1 turn(s) to go back to"),
            ("question-D", "answer-D"),
        ] {
            let (_, reply) = request("session/prompt", prompt(command)).await;
            assert_eq!(reply, expected, "v{version} {command}");
        }
        drop(input);
        task.await.unwrap().unwrap();

        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 4, "local commands must not call the model");
        let messages = &calls[3].0;
        for kept in ["question-A", "answer-A", "question-D"] {
            assert!(messages.iter().any(|m| m.text == kept), "missing {kept}");
        }
        for removed in ["question-B", "answer-B", "question-C", "answer-C"] {
            assert!(
                !messages.iter().any(|m| m.text.contains(removed)),
                "leaked {removed}"
            );
        }
        let events = manager.load_events(native).unwrap();
        assert!(
            events.starts_with(&original),
            "undo must preserve the original log"
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.event, SessionEvent::Rewound { .. }))
                .count(),
            2
        );
    }
}

/// One editor on the raw wire, either protocol: what it was told is what the
/// server sent, not what a client library made of it.
struct Editor {
    version: u64,
    input: futures::channel::mpsc::UnboundedSender<String>,
    output: futures::channel::mpsc::UnboundedReceiver<String>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    id: u64,
}

impl Editor {
    async fn open(version: u64, factory: Arc<dyn CodingProviderFactory>) -> Self {
        use futures::{SinkExt, StreamExt};
        let (input, incoming) = futures::channel::mpsc::unbounded::<String>();
        let (outgoing, output) = futures::channel::mpsc::unbounded::<String>();
        let transport = agent_client_protocol::Lines::new(
            outgoing.sink_map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
            incoming.map(Ok::<_, std::io::Error>),
        );
        let task = tokio::spawn(serve_over(
            AcpServeOptions {
                engine: Some(dummy_engine()),
                provider_factory: Some(factory),
                ..Default::default()
            },
            transport,
        ));
        let mut editor = Self {
            version,
            input,
            output,
            task,
            id: 0,
        };
        let init = if version == 1 {
            serde_json::json!({"protocolVersion":1,"clientCapabilities":{}})
        } else {
            serde_json::json!({"protocolVersion":2,"info":{"name":"t","version":"1"},"capabilities":{}})
        };
        editor.request("initialize", init).await;
        editor
    }

    /// The result, the text said, and the plans shown (as their entries' texts).
    async fn request(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> (serde_json::Value, String, Vec<Vec<String>>) {
        use futures::StreamExt;
        self.id += 1;
        self.input
            .unbounded_send(
                serde_json::json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
                    .to_string(),
            )
            .unwrap();
        let (mut said, mut plans, mut result) = (String::new(), Vec::new(), None);
        // v2 acknowledges at once and ends the turn with a separate update.
        let mut running = self.version == 2 && method == "session/prompt";
        loop {
            let line = tokio::time::timeout(Duration::from_secs(15), self.output.next())
                .await
                .expect("the server answers")
                .expect("the server is still there");
            let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert!(msg.get("error").is_none(), "{method}: {msg}");
            let update = &msg["params"]["update"];
            match update["sessionUpdate"].as_str() {
                Some("agent_message_chunk") => {
                    said.push_str(update["content"]["text"].as_str().unwrap())
                }
                Some("plan" | "plan_update") => {
                    let entries = update
                        .get("entries")
                        .or_else(|| update["plan"].get("entries"))
                        .and_then(|entries| entries.as_array())
                        .unwrap_or_else(|| panic!("a plan has entries: {update}"));
                    plans.push(
                        entries
                            .iter()
                            .map(|entry| entry["content"].as_str().unwrap().to_string())
                            .collect(),
                    );
                }
                _ => {}
            }
            if running && update["state"] == "idle" {
                running = false;
            }
            if msg["id"] == self.id && msg.get("method").is_none() {
                result = Some(msg["result"].clone());
            }
            if !running {
                if let Some(result) = result.take() {
                    return (result, said, plans);
                }
            }
        }
    }

    async fn prompt(&mut self, sid: &str, text: &str) -> (String, Vec<Vec<String>>) {
        let (_, said, plans) = self
            .request(
                "session/prompt",
                serde_json::json!({"sessionId":sid,"prompt":[{"type":"text","text":text}]}),
            )
            .await;
        (said, plans)
    }

    async fn close(self) {
        drop(self.input);
        self.task.await.unwrap().unwrap();
    }
}

/// An undone plan is gone from everywhere it was: the editor's panel, `/todo`,
/// and what the model is told is current.
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial]
async fn an_undone_plan_leaves_the_editor_and_the_model() {
    let say = |text: &str| {
        vec![
            StreamEvent::TextDelta(text.into()),
            StreamEvent::Done { truncated: false },
        ]
    };
    let plan = |id: &str, arguments: &str| {
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: id.into(),
                name: "todowrite".into(),
                arguments: arguments.into(),
            }),
            StreamEvent::Done { truncated: false },
        ]
    };
    for version in [1, 2] {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("ATOMCODE_HOME", home.path());
        let cwd = tempfile::tempdir().unwrap();
        let stub = RecordingProvider::new(vec![
            plan(
                "a",
                r#"{"todos":[{"content":"step-A","status":"completed"}]}"#,
            ),
            say("answer-A"),
            plan(
                "b",
                r#"{"todos":[{"content":"step-A","status":"completed"},{"content":"step-B","status":"completed"}]}"#,
            ),
            say("answer-B"),
            say("answer-C"),
        ])
        .with_ctx_window(200_000);
        let calls = stub.calls();
        let mut editor = Editor::open(version, Arc::new(StubProviderFactory(Arc::new(stub)))).await;
        let new = editor
            .request(
                "session/new",
                serde_json::json!({"cwd":cwd.path(),"mcpServers":[]}),
            )
            .await
            .0;
        let sid = new["sessionId"].as_str().unwrap();
        for (text, said, plans) in [
            ("question-A", "answer-A", vec![vec!["step-A"]]),
            ("question-B", "answer-B", vec![vec!["step-A", "step-B"]]),
            (
                "/undo",
                "undo: back to before `question-B`",
                vec![vec!["step-A"]],
            ),
            ("/todo", "[x] step-A", vec![]),
            ("/undo", "undo: back to before `question-A`", vec![vec![]]),
            (
                "/todo",
                "no plan yet — ask the agent to outline steps with the todo tool.",
                vec![],
            ),
            ("/undo 1", "undo: only 0 turn(s) to go back to", vec![]),
            ("/undo abc", "undo: N must be a number, 1 or more", vec![]),
            ("question-C", "answer-C", vec![]),
        ] {
            if text == "question-C" {
                let (said, plans) = editor.prompt(sid, "/undo").await;
                assert!(
                    said.starts_with("undo failed: ") && !said.contains("UndoOutOfRange"),
                    "v{version}: nothing left to undo, in words: {said}"
                );
                assert!(plans.is_empty());
            }
            let got = editor.prompt(sid, text).await;
            assert_eq!(got.0, said, "v{version} {text}");
            assert_eq!(got.1, plans, "v{version} {text}: the plan shown");
        }
        editor.close().await;

        let calls = calls.lock().unwrap();
        let last = &calls.last().unwrap().0;
        assert!(last.iter().any(|message| message.text == "question-C"));
        for undone in ["step-A", "step-B"] {
            assert!(
                !last.iter().any(|message| message.text.contains(undone)),
                "v{version}: the model is still told of {undone}"
            );
        }
    }
}

/// Regression for FIX #1: the kernel emits a trailing `TurnComplete` AFTER an
/// `Error` event. The turn loop must DRAIN that `TurnComplete` (not return on the
/// `Error`), otherwise it stays buffered in the session's events channel and
/// poisons the NEXT prompt on the same session (the second prompt would read the
/// stale `TurnComplete` first and finish instantly with no streamed content).
///
/// Turn 1 scripts a mid-stream `StreamEvent::Error` (cleanly fails the turn → an
/// `AgentEvent::Error` followed by `TurnComplete{ProviderError}`). Turn 2 on the
/// SAME session scripts a normal `"hello"` + end_turn. The test asserts turn 2 is
/// NOT poisoned: it ends `end_turn` AND streams the "hello" chunk.
#[tokio::test]
#[serial_test::serial]
async fn error_turn_does_not_poison_next_prompt_on_same_session() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // Turn 1: a mid-stream provider error (non-retryable). Turn 2: a normal stop.
    let stub = MockProvider::new(vec![
        vec![StreamEvent::Error(ProviderError {
            retryable: false,
            message: "scripted mid-stream failure".into(),
            http_status: None,
            code: None,
            retry_after_secs: None,
        })],
        vec![
            StreamEvent::TextDelta("hello".into()),
            StreamEvent::Done { truncated: false },
        ],
    ])
    .with_ctx_window(200_000);

    let (agent_channel, client_channel) = Channel::duplex();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(stub)))),
        auto_approve: false,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    // Collect notifications from the SECOND prompt to prove it streamed content.
    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let cwd_path = cwd.path().to_path_buf();
    let updates_for_handler = Arc::clone(&updates);

    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notif: SessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
            let _init = conn
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let new = conn
                .send_request(NewSessionRequest::new(cwd_path))
                .block_task()
                .await?;
            let sid = new.session_id.clone();
            // Prompt 1: expected to fail (the scripted mid-stream error). The ACP
            // server answers this with a JSON-RPC error; tolerate either form.
            let first = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("first"))],
                ))
                .block_task()
                .await;
            // Prompt 2 on the SAME session: must succeed and stream "hello".
            let second = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("second"))],
                ))
                .block_task()
                .await?;
            Ok((first.is_err(), second))
        });

    let (first_errored, second) = tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("client interaction timed out")
        .expect("client run failed");

    assert!(
        first_errored,
        "first prompt (scripted mid-stream error) should respond with a JSON-RPC error"
    );

    // The crux: prompt 2 is NOT poisoned by turn 1's trailing TurnComplete.
    let second_json = serde_json::to_value(&second).unwrap();
    assert_eq!(
        second_json["stopReason"], "end_turn",
        "second prompt must end with end_turn (not be poisoned by stale TurnComplete): {second_json}"
    );
    let got = updates.lock().unwrap().clone();
    let hello = got
        .iter()
        .find(|u| u["sessionUpdate"] == "agent_message_chunk");
    let hello =
        hello.unwrap_or_else(|| panic!("no agent_message_chunk from second prompt: {got:?}"));
    assert_eq!(
        hello["content"]["text"], "hello",
        "second prompt must stream 'hello': {hello}"
    );

    agent_task.abort();
}

/// Draft v2 end-to-end: a `Client.v2()` drives the SAME wired agent (the
/// protocol router negotiates v2 on this connection) through initialize →
/// session/new → session/prompt. The v2 lifecycle is exercised: `session/prompt`
/// acks immediately with `{}`, then `state_update` notifications stream
/// `running` → chunks → `idle` with `end_turn`.
#[tokio::test]
#[serial_test::serial]
async fn v2_client_negotiates_and_runs_prompt_lifecycle() {
    const PNG: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    let stub = RecordingProvider::new(read_then_reply_events(cwd.path(), "hello-v2"))
        .with_ctx_window(200_000)
        .with_vision();
    let calls = stub.calls();
    let mut config = dummy_engine().to_coding_config(cwd.path().to_owned());
    config.supports_vision = true;

    let (agent_channel, client_channel) = Channel::duplex();
    let opts = AcpServeOptions {
        engine: Some(EngineConfig::from_coding_config(config)),
        provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(stub)))),
        auto_approve: false,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let updates_for_handler = Arc::clone(&updates);
    // Clone for the move-closure below; the original stays available for the
    // post-flight assertions.
    let updates_in_client = Arc::clone(&updates);
    let cwd_path = cwd.path().to_path_buf();

    use agent_client_protocol::schema::v2::{
        CloseSessionRequest as V2CloseSessionRequest, ContentBlock as V2ContentBlock,
        ImageContent as V2ImageContent, InitializeRequest as V2InitializeRequest, MediaType,
        NewSessionRequest as V2NewSessionRequest, OtherReplayFrom,
        PromptRequest as V2PromptRequest, ReplayFrom, ReplayFromStart,
        ResumeSessionRequest as V2ResumeSessionRequest, TextContent as V2TextContent,
        UpdateSessionNotification,
    };

    let client_run = Client
        .v2()
        .on_receive_notification(
            move |notif: UpdateSessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(
            client_channel,
            move |cx: ConnectionTo<agent_client_protocol::Agent>| async move {
                // initialize negotiates v2.
                let init = cx
                    .send_request(V2InitializeRequest::new(
                        ProtocolVersion::V2,
                        agent_client_protocol::schema::v2::Implementation::new(
                            "acp-test-client",
                            "1.0",
                        ),
                    ))
                    .block_task()
                    .await?;
                assert_eq!(init.protocol_version, ProtocolVersion::V2, "echo v2");

                let new = cx
                    .send_request(V2NewSessionRequest::new(cwd_path.clone()))
                    .block_task()
                    .await?;
                let sid = new.session_id.clone();

                // A slash command with an image is routed as a model prompt.
                // The ACK is immediate and completion arrives via updates.
                let prompt = cx
                    .send_request(V2PromptRequest::new(
                        sid.clone(),
                        vec![
                            V2ContentBlock::Text(V2TextContent::new("/compact")),
                            V2ContentBlock::Image(V2ImageContent::new(
                                PNG,
                                MediaType::new("image/png"),
                            )),
                        ],
                    ))
                    .block_task()
                    .await?;
                serde_json::to_value(&prompt).unwrap(); // empty ack object

                // Wait for the idle state_update with end_turn.
                tokio::time::timeout(Duration::from_secs(15), async {
                    loop {
                        let got = updates_in_client.lock().unwrap().clone();
                        if let Some(idle) = got
                            .iter()
                            .find(|u| u["sessionUpdate"] == "state_update" && u["state"] == "idle")
                        {
                            break idle.clone();
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("timed out waiting for v2 idle state update");

                // close the v2 session.
                let _closed = cx
                    .send_request(V2CloseSessionRequest::new(sid.clone()))
                    .block_task()
                    .await?;

                // resume WITH `replayFrom: start`: the persisted conversation
                // is replayed as full-content `user_message` / `agent_message`
                // updates BEFORE the `{}` response.
                let replay = cx
                    .send_request(
                        V2ResumeSessionRequest::new(sid.clone(), cwd_path.clone())
                            .replay_from(ReplayFrom::Start(ReplayFromStart::default())),
                    )
                    .block_task()
                    .await?;
                serde_json::to_value(&replay).unwrap();

                // close again to free the lease, then silent restore still works.
                let _closed_again = cx
                    .send_request(V2CloseSessionRequest::new(sid.clone()))
                    .block_task()
                    .await?;
                let resumed = cx
                    .send_request(V2ResumeSessionRequest::new(sid.clone(), cwd_path.clone()))
                    .block_task()
                    .await?;
                serde_json::to_value(&resumed).unwrap();

                // An unknown replay cursor (e.g. a future "checkpoint") must be
                // REJECTED before any restore side effect, not treated as
                // "replay from start".
                let unknown_cursor = cx
                    .send_request(
                        V2ResumeSessionRequest::new(sid.clone(), cwd_path.clone()).replay_from(
                            ReplayFrom::Other(OtherReplayFrom::new(
                                "checkpoint",
                                Default::default(),
                            )),
                        ),
                    )
                    .block_task()
                    .await;
                assert!(
                    unknown_cursor.is_err(),
                    "unknown replayFrom cursor must be rejected"
                );
                Ok(())
            },
        );

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("v2 client run timed out")
        .expect("v2 client run failed");

    {
        let calls = calls.lock().unwrap();
        let (messages, _, _) = calls.first().expect("the prompt reached the model");
        let user = messages
            .iter()
            .find(|m| m.role == atomcode_kernel::message::Role::User && m.text == "/compact")
            .expect("the slash text reached the model");
        assert_eq!(user.images.len(), 1);
        assert_eq!(user.images[0].data, PNG);
    }
    let got = updates.lock().unwrap().clone();
    let reads: Vec<_> = got
        .iter()
        .filter(|u| {
            u["sessionUpdate"] == "tool_call_update"
                && u["toolCallId"] == "read-notes"
                && u["status"] == "in_progress"
        })
        .collect();
    assert_eq!(
        reads.len(),
        2,
        "the live and replayed reads must both have a location"
    );
    for read in reads {
        assert_read_location(read, cwd.path());
    }
    let running = got
        .iter()
        .find(|u| u["sessionUpdate"] == "state_update" && u["state"] == "running");
    assert!(running.is_some(), "running state_update seen: {got:?}");
    let hello = got
        .iter()
        .find(|u| u["sessionUpdate"] == "agent_message_chunk");
    assert_eq!(
        hello.and_then(|u| u["content"]["text"].as_str()),
        Some("hello-v2")
    );
    let idle = got
        .iter()
        .find(|u| u["sessionUpdate"] == "state_update" && u["state"] == "idle")
        .expect("idle state_update seen");
    assert_eq!(idle["stopReason"], "end_turn");

    // The `replayFrom: start` resume must have replayed the persisted
    // conversation as full-content message updates before the `{}` response.
    let replay_user = got.iter().find(|u| u["sessionUpdate"] == "user_message");
    assert_eq!(
        replay_user.and_then(|u| u["content"][0]["text"].as_str()),
        Some("/compact"),
        "replay must include the persisted user message: {got:?}"
    );
    let replay_agent = got.iter().find(|u| u["sessionUpdate"] == "agent_message");
    assert_eq!(
        replay_agent.and_then(|u| u["content"][0]["text"].as_str()),
        Some("hello-v2"),
        "replay must include the persisted agent reply: {got:?}"
    );

    agent_task.abort();
}

#[tokio::test]
#[serial_test::serial]
async fn v2_reports_automatic_compaction_before_updated_usage() {
    use agent_client_protocol::schema::v2 as acp;
    use atomcode_kernel::{stream::TokenUsage, tool::ToolCall};
    use tokio::sync::Notify;

    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    let lines: String = (0..200)
        .map(|n| format!("needle number {n} in a haystack of text\n"))
        .collect();
    std::fs::write(cwd_path.join("hay.txt"), lines).unwrap();
    let usage = |prompt| {
        StreamEvent::Usage(TokenUsage {
            prompt,
            ..Default::default()
        })
    };
    let answer = |text: &str, prompt| {
        vec![
            StreamEvent::TextDelta(text.into()),
            usage(prompt),
            StreamEvent::Done { truncated: false },
        ]
    };
    let provider = MockProvider::new(vec![
        vec![
            StreamEvent::ToolCall(ToolCall {
                id: "grep-haystack".into(),
                name: "grep".into(),
                arguments: r#"{"pattern":"needle","path":"hay.txt","max_results":200}"#.into(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        answer("Found the matching lines.", 3000),
        answer("Noted.", 150_000),
        answer("Continuing.", 3000),
    ])
    .with_ctx_window(200_000);
    let mut config = dummy_engine().to_coding_config(cwd_path.clone());
    config.compact_stub_recent_budget = Some(128);
    let (agent, client) = Channel::duplex();
    let agent_task = tokio::spawn(serve_over(
        AcpServeOptions {
            engine: Some(EngineConfig::from_coding_config(config)),
            provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(provider)))),
            ..Default::default()
        },
        agent,
    ));
    let idle = Arc::new(Notify::new());
    let saw_idle = idle.clone();
    let updates = Arc::new(std::sync::Mutex::new(Vec::new()));
    let received = updates.clone();
    let client_run = Client
        .v2()
        .on_receive_notification(
            move |notification: acp::UpdateSessionNotification, _| {
                let update = serde_json::to_value(notification.update).unwrap();
                let is_idle =
                    update["sessionUpdate"] == "state_update" && update["state"] == "idle";
                received.lock().unwrap().push(update);
                if is_idle {
                    saw_idle.notify_one();
                }
                async { Ok(()) }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client, move |cx: ConnectionTo<_>| async move {
            cx.send_request(acp::InitializeRequest::new(
                ProtocolVersion::V2,
                acp::Implementation::new("compaction-fixture", "1"),
            ))
            .block_task()
            .await?;
            let session = cx
                .send_request(acp::NewSessionRequest::new(cwd_path))
                .block_task()
                .await?
                .session_id;
            for text in ["search for needle", "remember that", "carry on"] {
                cx.send_request(acp::PromptRequest::new(
                    session.clone(),
                    vec![acp::ContentBlock::Text(acp::TextContent::new(text))],
                ))
                .block_task()
                .await?;
                idle.notified().await;
            }
            cx.send_request(acp::CloseSessionRequest::new(session))
                .block_task()
                .await?;
            Ok(())
        });
    tokio::time::timeout(Duration::from_secs(20), client_run)
        .await
        .expect("ACP compaction exchange timed out")
        .expect("ACP compaction exchange failed");

    let updates = updates.lock().unwrap();
    let (index, facts) = updates
        .iter()
        .enumerate()
        .map(|(index, update)| (index, &update["_meta"]["atomcode.compaction"]))
        .find(|(_, facts)| facts["trigger"] == "auto" && facts["committed"] == true)
        .unwrap_or_else(|| panic!("missing committed automatic compaction: {updates:?}"));
    assert_eq!(facts["phase"], "finished");
    assert!(facts["bytesAfter"].as_u64().unwrap() < facts["bytesBefore"].as_u64().unwrap());
    assert!(updates[..index]
        .iter()
        .any(|update| update["sessionUpdate"] == "usage_update" && update["used"] == 150_000));
    assert!(updates[index + 1..]
        .iter()
        .any(|update| update["sessionUpdate"] == "usage_update" && update["used"] == 3000));
    agent_task.abort();
}

/// Session config options over the wired agent: `session/new` advertises the
/// execution modes plus the `mode` / `reasoning_effort` config options, and
/// `session/set_config_option` switches the runtime mode and reloads the
/// provider for the effort — both on a real kernel session.
#[tokio::test]
#[serial_test::serial]
async fn session_config_options_mode_and_effort() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // One user turn is enough: both config switches happen before the prompt.
    let stub = MockProvider::new(vec![vec![
        StreamEvent::TextDelta("hello".into()),
        StreamEvent::Done { truncated: false },
    ]])
    .with_ctx_window(200_000);

    let (agent_channel, client_channel) = Channel::duplex();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(stub)))),
        auto_approve: false,
        session_config_options: vec![
            // The CLI entry point builds these from the kernel mode catalog and
            // the `/effort` ladder; mirror that shape here.
            SessionConfigOption::select(
                "mode",
                "Mode",
                "build",
                [
                    ("build", "Build"),
                    ("accept_edits", "AcceptEdits"),
                    ("bypass", "Auto"),
                    ("plan", "Plan"),
                ]
                .into_iter()
                .map(|(value, name)| {
                    SessionConfigSelectOption::new(value.to_string(), name.to_string())
                })
                .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::Mode),
            SessionConfigOption::select(
                "reasoning_effort",
                "Reasoning effort",
                "off",
                atomcode::acp::options::REASONING_EFFORT_TIERS
                    .into_iter()
                    .map(|(value, name)| {
                        SessionConfigSelectOption::new(
                            value.to_string(),
                            atomcode_config::i18n::t(name),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        ],
        session_model_resolver: None,
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let cwd_path = cwd.path().to_path_buf();
    let cwd_path_in_client = cwd_path.clone();
    let updates_for_handler = Arc::clone(&updates);
    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notif: SessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
            let init = conn
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            serde_json::to_value(&init).unwrap();

            let new = conn
                .send_request(NewSessionRequest::new(cwd_path_in_client))
                .block_task()
                .await?;
            let sid = new.session_id.clone();

            // The session setup advertises the four execution modes.
            let new_json = serde_json::to_value(&new).unwrap();
            assert_eq!(
                new_json["modes"]["currentModeId"], "build",
                "session setup must advertise the current mode: {new_json}"
            );
            let mode_ids: Vec<String> = new_json["modes"]["availableModes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect();
            assert_eq!(
                mode_ids,
                ["build", "accept_edits", "bypass", "plan"],
                "all kernel execution modes advertised"
            );
            let option_ids: Vec<String> = new
                .config_options
                .as_ref()
                .unwrap()
                .iter()
                .map(|o| o.id.0.as_ref().to_string())
                .collect();
            assert!(
                option_ids.contains(&"mode".to_string())
                    && option_ids.contains(&"reasoning_effort".to_string()),
                "catalog must carry mode + reasoning_effort: {option_ids:?}"
            );

            // Mode switch through the config-option channel (the same
            // validation + broadcast path as `session/set_mode`).
            let set_mode = conn
                .send_request(SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    "mode",
                    SessionConfigOptionValue::value_id("plan"),
                ))
                .block_task()
                .await?;
            let set_mode_json = serde_json::to_value(&set_mode).unwrap();
            let mode_option = set_mode_json["configOptions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["id"] == "mode")
                .unwrap();
            assert_eq!(mode_option["currentValue"], "plan", "{set_mode_json}");

            // Effort switch on the real runtime: the provider reload completes.
            let set_effort = conn
                .send_request(SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    "reasoning_effort",
                    SessionConfigOptionValue::value_id("max"),
                ))
                .block_task()
                .await?;
            let set_effort_json = serde_json::to_value(&set_effort).unwrap();
            let effort_option = set_effort_json["configOptions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["id"] == "reasoning_effort")
                .unwrap();
            assert_eq!(effort_option["currentValue"], "max", "{set_effort_json}");

            // The session still runs a normal turn after both switches.
            let prompt = conn
                .send_request(PromptRequest::new(
                    sid,
                    vec![ContentBlock::Text(TextContent::new("hi"))],
                ))
                .block_task()
                .await?;
            Ok((set_mode_json, set_effort_json, prompt))
        });

    let (set_mode_json, set_effort_json, prompt) =
        tokio::time::timeout(Duration::from_secs(30), client_run)
            .await
            .expect("config-option client run timed out")
            .expect("config-option client run failed");

    // The prompt terminal is still a normal end_turn after the switches.
    let prompt_json = serde_json::to_value(&prompt).unwrap();
    assert_eq!(
        prompt_json["stopReason"], "end_turn",
        "turn after mode/effort switches must complete: {prompt_json}"
    );

    // Both updates were broadcast: the mode switch as `current_mode_update`
    // and each option change as `config_option_update`.
    let got = updates.lock().unwrap().clone();
    assert!(
        got.iter()
            .any(|u| u["sessionUpdate"] == "current_mode_update" && u["currentModeId"] == "plan"),
        "current_mode_update for the mode switch: {got:?}"
    );
    let option_updates: Vec<_> = got
        .iter()
        .filter(|u| u["sessionUpdate"] == "config_option_update")
        .collect();
    assert_eq!(option_updates.len(), 2, "two config_option_update: {got:?}");
    // The last catalog broadcast reflects both applied values.
    let last = option_updates
        .last()
        .and_then(|u| serde_json::from_value::<serde_json::Value>(u["configOptions"].clone()).ok())
        .unwrap();
    let last_options = last.as_array().unwrap();
    let mode_option = last_options.iter().find(|o| o["id"] == "mode").unwrap();
    assert_eq!(mode_option["currentValue"], "plan");
    let effort_option = last_options
        .iter()
        .find(|o| o["id"] == "reasoning_effort")
        .unwrap();
    assert_eq!(effort_option["currentValue"], "max");

    serde_json::to_value(&set_mode_json).unwrap();
    serde_json::to_value(&set_effort_json).unwrap();
    agent_task.abort();
}

/// Slash commands + plan updates over the wired agent: `session/new`
/// advertises `available_commands_update`, a model turn that calls `todowrite`
/// re-emits the derived ACP `plan`, `/status` and `/todo` execute locally
/// without consuming the model script, and a normal prompt afterwards still
/// runs.
#[tokio::test]
#[serial_test::serial]
async fn slash_commands_and_plan_updates() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // MockProvider pops one script per `chat_stream` CALL. The tool-carrying turn
    // needs two scripts (the ToolCall, then the post-tool continuation; the
    // kernel makes one more closing call), and the final script proves slash
    // turns (which never reach the model) did not burn the queue.
    let stub: Arc<MockProvider> = Arc::new(MockProvider::new(vec![
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: "call-todo-1".into(),
                name: "todowrite".into(),
                arguments: r#"{"todos":[{"content":"step a","status":"pending"},{"content":"step b","status":"in_progress"}]}"#
                    .into(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("planned".into()),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("still alive".into()),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("still alive".into()),
            StreamEvent::Done { truncated: false },
        ],
    ])
    .with_ctx_window(200_000));

    let (agent_channel, client_channel) = Channel::duplex();
    let stub_provider: Arc<dyn LlmProvider> = stub.clone();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(stub_provider))),
        auto_approve: true,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let cwd_path = cwd.path().to_path_buf();
    let cwd_path_in_client = cwd_path.clone();
    let updates_for_handler = Arc::clone(&updates);
    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notif: SessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
            let init = conn
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            serde_json::to_value(&init).unwrap();

            let new = conn
                .send_request(NewSessionRequest::new(cwd_path_in_client))
                .block_task()
                .await?;
            let sid = new.session_id.clone();

            // Turn 1: the model calls `todowrite`; the completed tool call must
            // surface as a `plan` update before the turn finishes.
            let planned = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("plan it"))],
                ))
                .block_task()
                .await?;
            serde_json::to_value(&planned).unwrap();

            // `/status` runs locally and ends the turn without a model call.
            let status = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("/status"))],
                ))
                .block_task()
                .await?;
            let status_json = serde_json::to_value(&status).unwrap();
            assert_eq!(
                status_json["stopReason"], "end_turn",
                "slash command ends the turn: {status_json}"
            );

            // `/todo` reports the derived plan text (accumulated across turns).
            conn.send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::Text(TextContent::new("/todo"))],
            ))
            .block_task()
            .await?;

            // The person's own edits change the list, and are no model call either.
            for edit in ["/todo add step c", "/todo", "/todo clear"] {
                conn.send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new(edit))],
                ))
                .block_task()
                .await?;
            }

            // Turn 2: the model script is still intact after the slash turns.
            let again = conn
                .send_request(PromptRequest::new(
                    sid,
                    vec![ContentBlock::Text(TextContent::new("again"))],
                ))
                .block_task()
                .await?;
            let again_json = serde_json::to_value(&again).unwrap();
            assert_eq!(
                again_json["stopReason"], "end_turn",
                "turn after slash commands must complete: {again_json}"
            );
            Ok(())
        });

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("slash/plan client run timed out")
        .expect("slash/plan client run failed");

    let got = updates.lock().unwrap().clone();

    // session/new advertised the slash surface from the single command table.
    let commands = got
        .iter()
        .find(|u| u["sessionUpdate"] == "available_commands_update")
        .unwrap_or_else(|| panic!("no available_commands_update in updates: {got:?}"));
    let command_names: Vec<&str> = commands["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    for name in ["status", "plan", "todo", "help"] {
        assert!(
            command_names.contains(&name),
            "missing /{name}: {command_names:?}"
        );
    }

    // The model's `todowrite` call re-emitted the derived plan.
    let plan = got
        .iter()
        .find(|u| u["sessionUpdate"] == "plan")
        .unwrap_or_else(|| panic!("no plan update in updates: {got:?}"));
    let entries = plan["entries"].as_array().unwrap();
    assert_eq!(entries[0]["content"], "step a");
    assert_eq!(entries[0]["status"], "pending");
    assert_eq!(entries[1]["content"], "step b");
    assert_eq!(entries[1]["status"], "in_progress");

    // So did each edit by hand.
    let plans: Vec<Vec<&str>> = got
        .iter()
        .filter(|u| u["sessionUpdate"] == "plan")
        .map(|u| {
            let entries = u["entries"].as_array().unwrap();
            entries
                .iter()
                .map(|e| e["content"].as_str().unwrap())
                .collect()
        })
        .collect();
    assert_eq!(
        plans,
        [
            vec!["step a", "step b"],
            vec!["step a", "step b", "step c"],
            vec![]
        ]
    );

    // Slash command replies streamed as agent message chunks.
    let texts: Vec<String> = got
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|u| u["content"]["text"].as_str().map(str::to_string))
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("mode:")),
        "/status reply missing session status: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("step b")),
        "/todo reply missing derived plan: {texts:?}"
    );
    assert!(
        texts.contains(&"still alive".to_string()),
        "turn 2 reached the model: {texts:?}"
    );

    agent_task.abort();
}

/// What the agent offers is advertised on this channel too.
///
/// The bug: this channel advertised fifteen names of its own and nothing else,
/// so `policy`, `goal`, `worktree` — everything a row registered — did not
/// exist for an ACP client. It was not a missing lookup. The description is
/// pushed to whoever **subscribes** (`harness/src/feed.rs`), subscribing needs
/// `FrontEnd::app`, and that is filled by the `front-end-feed` row — which only
/// mounts when the runtime was **built with** a front end. This channel made
/// its front end *after* starting the runtime, so the row never mounted, the
/// app was never filled, every subscribe was refused, and no description ever
/// arrived. Three layers down from where it looked.
#[tokio::test]
#[serial_test::serial]
async fn the_commands_the_agent_registered_are_advertised_here_too() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    let stub: Arc<MockProvider> = Arc::new(
        MockProvider::new(vec![vec![
            StreamEvent::TextDelta("ok".into()),
            StreamEvent::Done { truncated: false },
        ]])
        .with_ctx_window(200_000),
    );

    let (agent_channel, client_channel) = Channel::duplex();
    let stub_provider: Arc<dyn LlmProvider> = stub.clone();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(stub_provider))),
        auto_approve: true,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let cwd_path_in_client = cwd.path().to_path_buf();
    let updates_for_handler = Arc::clone(&updates);
    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notif: SessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
            conn.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            conn.send_request(NewSessionRequest::new(cwd_path_in_client))
                .block_task()
                .await?;
            Ok(())
        });

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("advertise client run timed out")
        .expect("advertise client run failed");

    let got = updates.lock().unwrap().clone();
    let commands = got
        .iter()
        .find(|u| u["sessionUpdate"] == "available_commands_update")
        .unwrap_or_else(|| panic!("no available_commands_update: {got:?}"));
    let names: Vec<&str> = commands["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();

    // This channel's own, as before.
    assert!(names.contains(&"status"), "{names:?}");
    // And the agent's — registered by rows, never named in this crate.
    for name in ["policy", "init"] {
        assert!(
            names.contains(&name),
            "the agent registered /{name} and this channel must say so: {names:?}"
        );
    }
    assert!(
        names.windows(2).all(|w| w[0] <= w[1]),
        "still one sorted list: {names:?}"
    );

    agent_task.abort();
}

/// A command the agent registered runs **in the agent**, and the exchange ends
/// where the command does.
///
/// `Invoke` produces no turn terminal. A command that only answers is done when
/// it answers; one that also queues a message for the model has a turn
/// starting, whose facts belong to *this* request. Ending too early leaves them
/// to land on the next prompt — the failure the rest of this file keeps
/// guarding against. So `Invoked` says which it was, and this pins both shapes.
#[tokio::test]
#[serial_test::serial]
async fn an_agent_command_runs_in_the_agent_and_ends_where_it_ends() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // Scripts for the turn `/init` starts. `/policy` must not touch them: a
    // command that only answers costs no model call.
    let script = || {
        vec![
            StreamEvent::TextDelta("wrote AGENTS.md".into()),
            StreamEvent::Done { truncated: false },
        ]
    };
    let stub: Arc<MockProvider> =
        Arc::new(MockProvider::new(vec![script(), script(), script()]).with_ctx_window(200_000));

    let (agent_channel, client_channel) = Channel::duplex();
    let stub_provider: Arc<dyn LlmProvider> = stub.clone();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(stub_provider))),
        auto_approve: true,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let cwd_path_in_client = cwd.path().to_path_buf();
    let updates_for_handler = Arc::clone(&updates);
    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notif: SessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
            conn.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let new = conn
                .send_request(NewSessionRequest::new(cwd_path_in_client))
                .block_task()
                .await?;
            let sid = new.session_id.clone();

            let answered = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("/policy"))],
                ))
                .block_task()
                .await?;
            let answered = serde_json::to_value(&answered).unwrap();
            assert_eq!(
                answered["stopReason"], "end_turn",
                "a command that only answers ends its own request: {answered}"
            );

            let queued = conn
                .send_request(PromptRequest::new(
                    sid,
                    vec![ContentBlock::Text(TextContent::new("/init"))],
                ))
                .block_task()
                .await?;
            let queued = serde_json::to_value(&queued).unwrap();
            assert_eq!(
                queued["stopReason"], "end_turn",
                "and one that queues work waits for it: {queued}"
            );
            Ok(())
        });

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("agent-command client run timed out")
        .expect("agent-command client run failed");

    let got = updates.lock().unwrap().clone();
    let texts: Vec<String> = got
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|u| u["content"]["text"].as_str().map(str::to_string))
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("策略") || t.contains("policy")),
        "what the command answered came back as text: {texts:?}"
    );
    // The turn `/init` queued ran **inside that request**: its output is here
    // rather than waiting to surprise the next prompt.
    assert!(
        texts.contains(&"wrote AGENTS.md".to_string()),
        "the queued turn ran and was reported: {texts:?}"
    );

    agent_task.abort();
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial]
async fn goal_continuation_updates_arrive_without_another_prompt() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use agent_client_protocol::schema::v1::{SessionUpdate, StopReason};
    use atomcode_kernel::message::Message;
    use atomcode_kernel::provider::ChatOptions;
    use atomcode_kernel::tool::ToolDef;
    use futures::{stream::BoxStream, FutureExt};
    use tokio::sync::Notify;

    const CONTINUATION: &str = "goal continuation output";
    const NEXT_REPLY: &str = "ordinary prompt output";

    struct GoalProvider {
        script: MockProvider,
        continuation_started: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for GoalProvider {
        fn model_name(&self) -> &str {
            self.script.model_name()
        }

        fn context_window(&self) -> u32 {
            self.script.context_window()
        }

        async fn chat_stream(
            &self,
            messages: &[Message],
            tools: &[ToolDef],
            options: &ChatOptions,
        ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
            if messages.iter().any(|message| {
                message
                    .text
                    .starts_with("Goal not yet met: needs one more round")
            }) {
                self.continuation_started.notify_one();
            }
            self.script.chat_stream(messages, tools, options).await
        }
    }

    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    let continuation_started = Arc::new(Notify::new());
    let continuation_received = Arc::new(Notify::new());
    let ordinary_reply_received = Arc::new(AtomicBool::new(false));
    let script = [
        "first goal round output",
        "Verdict: no needs one more round",
        CONTINUATION,
        "Verdict: yes observed work complete",
        NEXT_REPLY,
    ]
    .map(|text| {
        vec![
            StreamEvent::TextDelta(text.into()),
            StreamEvent::Done { truncated: false },
        ]
    });
    let provider = GoalProvider {
        script: MockProvider::new(Vec::from(script)).with_ctx_window(200_000),
        continuation_started: continuation_started.clone(),
    };
    let provider_requests = provider.script.received.clone();
    let (agent, client) = Channel::duplex();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(provider)))),
        ..Default::default()
    };
    let agent_task = tokio::spawn(serve_over(opts, agent));
    let received = continuation_received.clone();
    let ordinary = ordinary_reply_received.clone();
    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notif: SessionNotification, _| {
                if let SessionUpdate::AgentMessageChunk(chunk) = notif.update {
                    match chunk.content {
                        ContentBlock::Text(text) if text.text == CONTINUATION => {
                            received.notify_one()
                        }
                        ContentBlock::Text(text) if text.text == NEXT_REPLY => {
                            ordinary.store(true, Ordering::Relaxed)
                        }
                        _ => {}
                    }
                }
                async { Ok(()) }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client, |conn: ConnectionTo<_>| async move {
            conn.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let sid = conn
                .send_request(NewSessionRequest::new(cwd_path))
                .block_task()
                .await?
                .session_id;
            let goal = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new(
                        "/goal finish the task",
                    ))],
                ))
                .block_task()
                .await?;

            tokio::time::timeout(Duration::from_secs(5), continuation_started.notified())
                .await
                .unwrap_or_else(|_| {
                    let request_count = provider_requests.lock().unwrap().len();
                    panic!(
                        "the runtime never started the goal continuation; \
                         /goal stop reason: {:?}; provider requests: {request_count}",
                        goal.stop_reason
                    );
                });
            let streamed_without_prompt =
                tokio::time::timeout(Duration::from_secs(5), continuation_received.notified())
                    .await
                    .is_ok();

            let next = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("ordinary prompt"))],
                ))
                .block_task()
                .await?;
            let next_streamed_before_response = ordinary_reply_received.load(Ordering::Relaxed);
            let continuation_seen_by_next_response = streamed_without_prompt
                || continuation_received.notified().now_or_never().is_some();
            conn.send_request(CloseSessionRequest::new(sid))
                .block_task()
                .await?;
            Ok((
                streamed_without_prompt,
                continuation_seen_by_next_response,
                next.stop_reason,
                next_streamed_before_response,
            ))
        });

    let (
        streamed_without_prompt,
        continuation_seen_by_next_response,
        next_stop,
        next_streamed_before_response,
    ) = tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("goal ACP exchange timed out")
        .expect("goal ACP exchange failed");
    agent_task.abort();

    assert!(
        streamed_without_prompt
            && next_stop == StopReason::EndTurn
            && next_streamed_before_response,
        "goal continuation delivered without another prompt: {streamed_without_prompt}; \
         goal continuation delivered by the ordinary prompt response: {continuation_seen_by_next_response}; \
         ordinary prompt stop reason: {next_stop:?}; \
         ordinary output delivered before its response: {next_streamed_before_response}"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial]
async fn v2_loop_wakeup_streams_without_another_prompt() {
    use agent_client_protocol::schema::v2;

    const WAKEUP: &str = "output from the scheduled wakeup";
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    let script = ["output from the first loop round", WAKEUP].map(|text| {
        vec![
            StreamEvent::TextDelta(text.into()),
            StreamEvent::Done { truncated: false },
        ]
    });
    let provider = MockProvider::new(Vec::from(script)).with_ctx_window(200_000);
    let (agent, client) = Channel::duplex();
    let agent_task = tokio::spawn(serve_over(
        AcpServeOptions {
            engine: Some(dummy_engine()),
            provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(provider)))),
            ..Default::default()
        },
        agent,
    ));
    let wakeup = Arc::new(tokio::sync::Notify::new());
    let seen = wakeup.clone();
    let client_run = Client
        .v2()
        .on_receive_notification(
            move |notification: v2::UpdateSessionNotification, _| {
                if let v2::SessionUpdate::AgentMessageChunk(chunk) = notification.update {
                    if let v2::ContentBlock::Text(text) = chunk.content {
                        if text.text == WAKEUP {
                            seen.notify_one();
                        }
                    }
                }
                async { Ok(()) }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client, |cx: ConnectionTo<_>| async move {
            cx.send_request(v2::InitializeRequest::new(
                ProtocolVersion::V2,
                v2::Implementation::new("loop-test", "1"),
            ))
            .block_task()
            .await?;
            let sid = cx
                .send_request(v2::NewSessionRequest::new(cwd_path))
                .block_task()
                .await?
                .session_id;
            cx.send_request(v2::PromptRequest::new(
                sid.clone(),
                vec![v2::ContentBlock::Text(v2::TextContent::new(
                    "/loop 10s check for changes",
                ))],
            ))
            .block_task()
            .await?;
            wakeup.notified().await;
            cx.send_request(v2::CloseSessionRequest::new(sid))
                .block_task()
                .await?;
            Ok(())
        });

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("no scheduled loop output without a second prompt")
        .expect("loop ACP exchange failed");
    agent_task.await.unwrap().unwrap();
}

/// Per-LLM-round message ids: two model calls in ONE turn must stream their
/// text with DIFFERENT `messageId` values (v1 semantics: chunks sharing an id
/// belong to one message; a changed id starts a new one). The old
/// implementation stamped one id per whole turn, which merged multi-round
/// output into a single message on the client.
#[tokio::test]
#[serial_test::serial]
async fn message_ids_advance_per_model_round_within_a_turn() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // One turn, two model calls: round 1 emits text + a tool call, round 2
    // emits text again after the tool result. Both texts must carry different
    // messageIds. Extra scripts keep the kernel's post-tool closing calls fed
    // (a tool-carrying turn consumes more model calls than its visible rounds).
    let stub: Arc<MockProvider> = Arc::new(
        MockProvider::new(vec![
            vec![
                StreamEvent::TextDelta("first round".into()),
                StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                    id: "call-msg-id-1".into(),
                    name: "todowrite".into(),
                    arguments: r#"{"todos":[{"content":"step a","status":"pending"}]}"#.into(),
                }),
                StreamEvent::Done { truncated: false },
            ],
            vec![
                StreamEvent::TextDelta("second round".into()),
                StreamEvent::Done { truncated: false },
            ],
            vec![
                StreamEvent::TextDelta("closing".into()),
                StreamEvent::Done { truncated: false },
            ],
            vec![
                StreamEvent::TextDelta("closing".into()),
                StreamEvent::Done { truncated: false },
            ],
        ])
        .with_ctx_window(200_000),
    );

    let (agent_channel, client_channel) = Channel::duplex();
    let stub_provider: Arc<dyn LlmProvider> = stub.clone();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(stub_provider))),
        auto_approve: true,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let cwd_path = cwd.path().to_path_buf();
    let updates_for_handler = Arc::clone(&updates);

    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notif: SessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
            let _init = conn
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let new = conn
                .send_request(NewSessionRequest::new(cwd_path))
                .block_task()
                .await?;
            let prompt = conn
                .send_request(PromptRequest::new(
                    new.session_id.clone(),
                    vec![ContentBlock::Text(TextContent::new("do it"))],
                ))
                .block_task()
                .await?;
            Ok(prompt)
        });

    let prompt = tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("client interaction timed out")
        .expect("client run failed");
    let json = serde_json::to_value(&prompt).unwrap();
    assert_eq!(json["stopReason"], "end_turn", "{json}");

    let got = updates.lock().unwrap().clone();
    let rounds: Vec<(String, String)> = got
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .map(|u| {
            (
                u["content"]["text"].as_str().unwrap_or("").to_string(),
                u["messageId"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    // The two visible rounds must both be present with non-empty messageIds,
    // and (the crux) they must NOT share one id.
    let first = rounds
        .iter()
        .find(|(text, _)| text == "first round")
        .unwrap_or_else(|| panic!("no 'first round' chunk: {got:?}"))
        .clone();
    let second = rounds
        .iter()
        .find(|(text, _)| text == "second round")
        .unwrap_or_else(|| panic!("no 'second round' chunk: {got:?}"))
        .clone();
    assert!(
        !first.1.is_empty() && !second.1.is_empty(),
        "messageIds must be present on text chunks: {got:?}"
    );
    assert_ne!(
        first.1, second.1,
        "chunks of different model rounds must carry different messageIds: {got:?}"
    );

    agent_task.abort();
}

/// `request_user_input` → `elicitation/create` (form) round-trip (P1-3).
///
/// The client advertises `clientCapabilities.elicitation.form`; the stub model
/// calls the `request_user_input` tool; the agent forwards it as an ACP
/// `elicitation/create` (form) request; the client answers `accept` with a
/// selected option; the kernel receives the `UserInputResponse` and the turn
/// continues to a normal `end_turn`.
#[tokio::test]
#[serial_test::serial]
async fn request_user_input_maps_to_elicitation_create() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // Turn: the model asks a structured question via `request_user_input`,
    // then (after the tool result) streams a normal reply. Extra scripts keep
    // the kernel's post-tool closing calls fed.
    let stub: Arc<MockProvider> = Arc::new(MockProvider::new(vec![
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: "call-ask-1".into(),
                name: "request_user_input".into(),
                arguments: r#"{"header":"Pick","question":"Which option?","mode":"single","options":[{"label":"A"},{"label":"B"}]}"#
                    .into(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("chose B".into()),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("closing".into()),
            StreamEvent::Done { truncated: false },
        ],
    ])
    .with_ctx_window(200_000));

    let (agent_channel, client_channel) = Channel::duplex();
    let stub_provider: Arc<dyn LlmProvider> = stub.clone();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(stub_provider))),
        auto_approve: true,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    // The client records the elicitation requests it receives.
    let elicitations: Arc<std::sync::Mutex<Vec<CreateElicitationRequest>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let elicitations_for_handler = Arc::clone(&elicitations);

    let cwd_path = cwd.path().to_path_buf();
    let client_run = Client
        .builder()
        .on_receive_request(
            {
                let elicitations = Arc::clone(&elicitations_for_handler);
                async move |req: CreateElicitationRequest, responder, _cx| {
                    elicitations.lock().unwrap().push(req.clone());
                    // Accept the form with the "B" option (the `answer`
                    // property our schema builds for a single choice).
                    let content = std::collections::BTreeMap::from([(
                        "answer".to_string(),
                        ElicitationContentValue::String("B".to_string()),
                    )]);
                    responder.respond(CreateElicitationResponse::new(ElicitationAction::Accept(
                        ElicitationAcceptAction::new().content(content),
                    )))
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
            let init = conn
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                        agent_client_protocol::schema::v1::ClientCapabilities::new().elicitation(
                            ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
                        ),
                    ),
                )
                .block_task()
                .await?;
            serde_json::to_value(&init).unwrap();

            let new = conn
                .send_request(NewSessionRequest::new(cwd_path))
                .block_task()
                .await?;
            let sid = new.session_id.clone();
            let prompt = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("ask me something"))],
                ))
                .block_task()
                .await?;
            Ok((prompt, sid))
        });

    let (prompt, sid) = tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("elicitation client run timed out")
        .expect("elicitation client run failed");

    // The turn completed normally after the structured answer was fed back.
    let prompt_json = serde_json::to_value(&prompt).unwrap();
    assert_eq!(
        prompt_json["stopReason"], "end_turn",
        "prompt must end with end_turn after the elicitation round-trip: {prompt_json}"
    );

    // The agent forwarded exactly one form-mode elicitation request.
    let got = elicitations.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "exactly one elicitation/create: {got:?}");
    let got_json = serde_json::to_value(&got[0]).unwrap();
    assert_eq!(
        got_json["mode"], "form",
        "elicitation must use form mode: {got_json}"
    );
    assert_eq!(
        got_json["message"], "Which option?",
        "elicitation message must carry the question: {got_json}"
    );
    assert_eq!(
        got_json["requestedSchema"]["properties"]["answer"]["enum"],
        serde_json::json!(["A", "B"]),
        "form schema must expose the options: {got_json}"
    );
    assert_eq!(
        got_json["sessionId"],
        sid.0.as_ref(),
        "elicitation must be session-scoped: {got_json}"
    );

    agent_task.abort();
}

/// `request_user_input` fail-closed when the client does not advertise
/// `clientCapabilities.elicitation.form` (P2-1 regression).
///
/// The model calls the `request_user_input` tool, but the agent must NOT emit
/// `elicitation/create` to a client that cannot render it. The round-trip is
/// answered with `Null` (the tool's "unsupported environment" result) and the
/// turn still reaches a normal `end_turn`. This guards the form gate in
/// `handle_request_user_input` against regressing to always-send.
#[tokio::test]
#[serial_test::serial]
async fn request_user_input_fails_closed_without_form_capability() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // Same turn shape as the form round-trip test: ask a structured question,
    // then stream a normal reply.
    let stub: Arc<MockProvider> = Arc::new(MockProvider::new(vec![
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: "call-ask-1".into(),
                name: "request_user_input".into(),
                arguments: r#"{"header":"Pick","question":"Which option?","mode":"single","options":[{"label":"A"},{"label":"B"}]}"#
                    .into(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("answered anyway".into()),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("closing".into()),
            StreamEvent::Done { truncated: false },
        ],
    ])
    .with_ctx_window(200_000));

    let (agent_channel, client_channel) = Channel::duplex();
    let stub_provider: Arc<dyn LlmProvider> = stub.clone();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(stub_provider))),
        auto_approve: true,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    // Record any elicitation requests: the agent must send exactly zero.
    let elicitations: Arc<std::sync::Mutex<Vec<CreateElicitationRequest>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let elicitations_for_handler = Arc::clone(&elicitations);

    let cwd_path = cwd.path().to_path_buf();
    let client_run = Client
        .builder()
        .on_receive_request(
            {
                let elicitations = Arc::clone(&elicitations_for_handler);
                async move |req: CreateElicitationRequest, responder, _cx| {
                    // Record any (unexpected) request; answer accept with "B" so
                    // the turn still terminates if this path is ever reached.
                    elicitations.lock().unwrap().push(req.clone());
                    let content = std::collections::BTreeMap::from([(
                        "answer".to_string(),
                        ElicitationContentValue::String("B".to_string()),
                    )]);
                    responder.respond(CreateElicitationResponse::new(ElicitationAction::Accept(
                        ElicitationAcceptAction::new().content(content),
                    )))
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
            // NOTE: no `clientCapabilities.elicitation.form` advertisement.
            let init = conn
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            serde_json::to_value(&init).unwrap();

            let new = conn
                .send_request(NewSessionRequest::new(cwd_path))
                .block_task()
                .await?;
            let sid = new.session_id.clone();
            let prompt = conn
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("ask me something"))],
                ))
                .block_task()
                .await?;
            Ok((prompt, sid))
        });

    let (prompt, _sid) = tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("fail-closed client run timed out")
        .expect("fail-closed client run failed");

    // The turn completes normally (fail-closed, not an error) even though the
    // structured question could not be shown to the client.
    let prompt_json = serde_json::to_value(&prompt).unwrap();
    assert_eq!(
        prompt_json["stopReason"], "end_turn",
        "prompt must end with end_turn after fail-closed elicitation: {prompt_json}"
    );

    // The agent must never emit `elicitation/create` without form support.
    assert!(
        elicitations.lock().unwrap().is_empty(),
        "elicitation/create must not be sent without form capability"
    );

    agent_task.abort();
}

/// `additionalDirectories` (stable v1 capability): the initialize response
/// advertises it, `session/new` accepts the extra roots, `session/list`
/// reports them back on `SessionInfo.additionalDirectories`, and a relative
/// root is rejected with invalid params (protocol MUST: absolute paths only).
#[tokio::test]
#[serial_test::serial]
async fn additional_directories_round_trip_and_validation() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    let stub: Arc<MockProvider> = Arc::new(
        MockProvider::new(vec![vec![
            StreamEvent::TextDelta("ok".into()),
            StreamEvent::Done { truncated: false },
        ]])
        .with_ctx_window(200_000),
    );

    let (agent_channel, client_channel) = Channel::duplex();
    let stub_provider: Arc<dyn LlmProvider> = stub.clone();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(stub_provider))),
        auto_approve: false,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    let cwd_path = cwd.path().to_path_buf();
    let client_run =
        Client
            .builder()
            .connect_with(client_channel, |conn: ConnectionTo<_>| async move {
                let init = conn
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let init_json = serde_json::to_value(&init).unwrap();
                assert!(
                    init_json["agentCapabilities"]["sessionCapabilities"]["additionalDirectories"]
                        .is_object(),
                    "initialize must advertise additionalDirectories: {init_json}"
                );

                // session/new with two extra roots → accepted; list reports them.
                let new = conn
                    .send_request(
                        NewSessionRequest::new(cwd_path.clone()).additional_directories(vec![
                            std::path::PathBuf::from("/shared-lib"),
                            std::path::PathBuf::from("/docs"),
                        ]),
                    )
                    .block_task()
                    .await?;
                let sid = new.session_id.clone();
                let listed = conn
                    .send_request(ListSessionsRequest::new())
                    .block_task()
                    .await?;
                assert_eq!(listed.sessions.len(), 1);
                assert_eq!(
                    listed.sessions[0].additional_directories,
                    vec![
                        std::path::PathBuf::from("/shared-lib"),
                        std::path::PathBuf::from("/docs")
                    ],
                    "session/list must report the extra roots"
                );

                // A relative additionalDirectories entry → invalid params.
                let bad = conn
                    .send_request(
                        NewSessionRequest::new(cwd_path.clone()).additional_directories(vec![
                            std::path::PathBuf::from("relative/path"),
                        ]),
                    )
                    .block_task()
                    .await;
                assert!(
                    bad.is_err(),
                    "relative additionalDirectories entry must be rejected"
                );

                // Cleanup: close the accepted session so the tempdir can go away.
                let _closed = conn
                    .send_request(CloseSessionRequest::new(sid))
                    .block_task()
                    .await?;
                Ok(())
            });

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("additionalDirectories client run timed out")
        .expect("additionalDirectories client run failed");

    agent_task.abort();
}

/// The terminal asks whether to trust a project; an editor has no such
/// question, so a project without a choice keeps its usual approvals there. A
/// project the person has restricted asks, once per call, even here.
#[tokio::test]
#[serial_test::serial]
async fn only_a_restricted_project_asks_about_each_change_in_an_editor() {
    use agent_client_protocol::schema::v1::{
        PermissionOptionId, RequestPermissionOutcome, RequestPermissionRequest,
        RequestPermissionResponse, SelectedPermissionOutcome,
    };
    use atomcode_capabilities::project_trust::directory::{self, Decision};

    for (choice, offered) in [
        (None, vec![]),
        (
            Some(Decision::Restricted),
            vec!["allow_once", "reject_once"],
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("ATOMCODE_HOME", home.path());
        let cwd = tempfile::tempdir().unwrap();
        let root = cwd.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        if let Some(choice) = choice {
            let dirs = atomcode_coding::config::product_dirs_from_env();
            directory::set(&dirs, &root, &root, choice).unwrap();
        }
        let file = root.join("made.txt");
        let script = vec![
            vec![
                StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                    id: "write".into(),
                    name: "write_file".into(),
                    arguments: serde_json::json!({"file_path": file, "content": "x"}).to_string(),
                }),
                StreamEvent::Done { truncated: false },
            ],
            vec![
                StreamEvent::TextDelta("written".into()),
                StreamEvent::Done { truncated: false },
            ],
        ];
        let (agent, client) = Channel::duplex();
        let agent_task = tokio::spawn(serve_over(
            AcpServeOptions {
                engine: Some(dummy_engine()),
                provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(
                    MockProvider::new(script).with_ctx_window(200_000),
                )))),
                auto_approve: true,
                ..Default::default()
            },
            agent,
        ));
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let asking = asked.clone();
        let client_run = Client
            .builder()
            .on_receive_request(
                move |request: RequestPermissionRequest,
                      responder: agent_client_protocol::Responder<RequestPermissionResponse>,
                      _| {
                    asking.lock().unwrap().extend(
                        request
                            .options
                            .iter()
                            .map(|option| option.option_id.0.to_string()),
                    );
                    async move {
                        responder.respond(RequestPermissionResponse::new(
                            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                                PermissionOptionId::new("allow_once"),
                            )),
                        ))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(client, |cx: ConnectionTo<_>| async move {
                cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let session = cx
                    .send_request(NewSessionRequest::new(root))
                    .block_task()
                    .await?
                    .session_id;
                cx.send_request(PromptRequest::new(
                    session.clone(),
                    vec![ContentBlock::Text(TextContent::new("write it"))],
                ))
                .block_task()
                .await?;
                cx.send_request(CloseSessionRequest::new(session))
                    .block_task()
                    .await?;
                Ok(())
            });
        tokio::time::timeout(Duration::from_secs(30), client_run)
            .await
            .expect("the turn did not end")
            .unwrap();
        agent_task.await.unwrap().unwrap();
        assert_eq!(*asked.lock().unwrap(), offered, "{choice:?}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "x");
    }
}

#[cfg(unix)]
fn live_shell_provider() -> MockProvider {
    let script = vec![
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: "shell-output".into(),
                name: "bash".into(),
                arguments: serde_json::json!({
                    "command": "printf 'stdout-live\n'; printf 'stderr-live\n' >&2; while [ ! -f release ]; do sleep 0.05; done",
                    "timeout": 15,
                }).to_string(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![StreamEvent::TextDelta("shell exited".into()), StreamEvent::Done { truncated: false }],
    ];
    MockProvider::new(script).with_ctx_window(200_000)
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn foreground_bash_streams_stdout_and_stderr_before_the_command_exits() {
    v1_foreground_bash_output(false).await;
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn zed_v1_displays_shell_output_before_the_command_exits() {
    v1_foreground_bash_output(true).await;
}

#[cfg(unix)]
async fn v1_foreground_bash_output(zed: bool) {
    use tokio::sync::Notify;

    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    let release = cwd_path.join("release");
    let (agent, client) = Channel::duplex();
    let agent_task = tokio::spawn(serve_over(
        AcpServeOptions {
            engine: Some(dummy_engine()),
            provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(
                live_shell_provider(),
            )))),
            auto_approve: true,
            ..Default::default()
        },
        agent,
    ));
    let streamed = Arc::new(Notify::new());
    let seen = streamed.clone();
    let zed_output = std::sync::Mutex::new(String::new());
    let client_run = Client.builder()
        .on_receive_notification(
            move |notification: SessionNotification, _| {
                let update = serde_json::to_value(notification.update).unwrap();
                if update["messageId"] == "shell-output-shell-output" {
                    assert!(zed, "other v1 clients use their standard tool cards");
                    let mut zed_output = zed_output.lock().unwrap();
                    zed_output.push_str(update["content"]["text"].as_str().unwrap());
                    if zed_output.contains("stdout-live") && zed_output.contains("[stderr] stderr-live") {
                        seen.notify_one();
                    }
                }
                if !zed && update["toolCallId"] == "shell-output" && update.get("status").is_none() {
                    if let Some(text) = update["content"][0]["content"]["text"].as_str() {
                        if text.contains("stdout-live") && text.contains("[stderr] stderr-live") {
                            seen.notify_one();
                        }
                    }
                }
                async { Ok(()) }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client, |cx: ConnectionTo<_>| async move {
            let init = InitializeRequest::new(ProtocolVersion::V1);
            let init = if zed {
                init.client_info(agent_client_protocol::schema::v1::Implementation::new("zed", "test"))
            } else {
                init
            };
            cx.send_request(init).block_task().await?;
            let session = cx.send_request(NewSessionRequest::new(cwd_path))
                .block_task().await?.session_id;
            let prompt = cx.send_request(PromptRequest::new(
                session.clone(),
                vec![ContentBlock::Text(TextContent::new("run the fixture"))],
            )).block_task();
            tokio::pin!(prompt);
            tokio::select! {
                result = &mut prompt => panic!("prompt completed before the live output: {result:?}"),
                _ = streamed.notified() => {}
            }
            // The process cannot exit normally until the client receives
            // both previews and creates this file.
            std::fs::write(release, "").unwrap();
            let result = prompt.await?;
            assert_eq!(result.stop_reason, agent_client_protocol::schema::v1::StopReason::EndTurn);
            cx.send_request(CloseSessionRequest::new(session)).block_task().await?;
            Ok(())
        });

    tokio::time::timeout(Duration::from_secs(10), client_run)
        .await
        .expect("stdout/stderr did not reach the ACP client")
        .expect("Bash ACP exchange failed");
    agent_task.await.unwrap().unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn v2_streams_shell_output_in_a_display_terminal() {
    use agent_client_protocol::schema::v2 as acp;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use tokio::sync::Notify;

    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_path_buf();
    let release = cwd_path.join("release");
    let (agent, client) = Channel::duplex();
    let agent_task = tokio::spawn(serve_over(
        AcpServeOptions {
            engine: Some(dummy_engine()),
            provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(
                live_shell_provider(),
            )))),
            auto_approve: true,
            ..Default::default()
        },
        agent,
    ));
    let completed = Arc::new(Notify::new());
    let tool_completed = completed.clone();
    let updates = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = updates.clone();
    let client_run = Client
        .v2()
        .on_receive_notification(
            move |notification: acp::UpdateSessionNotification, _| {
                let update = serde_json::to_value(notification.update).unwrap();
                let is_shell_call = update["toolCallId"] == "shell-output";
                let is_shell_terminal = update["terminalId"] == "shell-output";
                if is_shell_terminal {
                    let data = STANDARD
                        .decode(update["output"]["data"].as_str().unwrap())
                        .unwrap();
                    let output = String::from_utf8(data).unwrap();
                    if output.contains("stdout-live") && output.contains("[stderr] stderr-live") {
                        std::fs::write(&release, "").unwrap();
                    }
                }
                if is_shell_call || is_shell_terminal {
                    let done = update["status"] == "completed";
                    observed.lock().unwrap().push(update);
                    if done {
                        tool_completed.notify_one();
                    }
                }
                async { Ok(()) }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client, |cx: ConnectionTo<_>| async move {
            cx.send_request(acp::InitializeRequest::new(
                ProtocolVersion::V2,
                acp::Implementation::new("terminal-fixture", "1"),
            ))
            .block_task()
            .await?;
            let session = cx
                .send_request(acp::NewSessionRequest::new(acp::AbsolutePath::new(
                    cwd_path,
                )))
                .block_task()
                .await?
                .session_id;
            cx.send_request(acp::PromptRequest::new(
                session.clone(),
                vec![acp::ContentBlock::Text(acp::TextContent::new(
                    "run the fixture",
                ))],
            ))
            .block_task()
            .await?;
            completed.notified().await;
            cx.send_request(acp::CloseSessionRequest::new(session))
                .block_task()
                .await?;
            Ok(())
        });
    tokio::time::timeout(Duration::from_secs(10), client_run)
        .await
        .expect("v2 terminal output did not arrive")
        .unwrap();
    agent_task.await.unwrap().unwrap();
    let updates = updates.lock().unwrap();
    let has_terminal = |update: &serde_json::Value| {
        update["content"].as_array().is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block["type"] == "terminal" && block["terminalId"] == "shell-output")
        })
    };
    let attached = updates.iter().position(has_terminal).unwrap();
    let output = updates
        .iter()
        .position(|u| u["terminalId"] == "shell-output")
        .unwrap();
    let completed = updates
        .iter()
        .position(|u| u["status"] == "completed")
        .unwrap();
    assert!(attached < output && output < completed);
    assert!(has_terminal(&updates[completed]));
}

#[tokio::test]
#[serial_test::serial]
async fn edit_permission_shows_proposal_and_successful_writes_report_diffs() {
    use agent_client_protocol::schema::v1::{
        PermissionOptionId, RequestPermissionOutcome, RequestPermissionRequest,
        RequestPermissionResponse, SelectedPermissionOutcome,
    };

    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().unwrap();
    // Sensitive-path classification reliably exercises the approval round trip,
    // including when the workspace is under a trusted temporary directory.
    let file = cwd.path().canonicalize().unwrap().join(".env");
    let new_file = cwd.path().canonicalize().unwrap().join("note.txt");
    let unread_file = cwd.path().canonicalize().unwrap().join("unread.txt");
    let original = "unchanged\nold line\nfooter\n";
    let updated = "unchanged\nnew line\nfooter\n";
    std::fs::write(&file, original).unwrap();
    std::fs::write(&unread_file, original).unwrap();
    let edit = |id: &str, path: &std::path::Path, before: &str| {
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: id.into(),
                name: "edit_file".into(),
                arguments: serde_json::json!({
                    "file_path":path, "old_string":before, "new_string":"new line",
                })
                .to_string(),
            }),
            StreamEvent::Done { truncated: false },
        ]
    };
    let reply = || {
        vec![
            StreamEvent::TextDelta("done".into()),
            StreamEvent::Done { truncated: false },
        ]
    };
    let write = |id: &str, path: &std::path::Path, content: &str| {
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: id.into(),
                name: "write_file".into(),
                arguments: serde_json::json!({"file_path": path, "content": content}).to_string(),
            }),
            StreamEvent::Done { truncated: false },
        ]
    };
    let script = vec![
        edit("applied-edit", &file, "old line"),
        reply(),
        edit("failed-edit", &file, "missing line"),
        reply(),
        write("created-file", &new_file, "first\n"),
        reply(),
        write("overwritten-file", &new_file, "second\n"),
        reply(),
        edit("edited-note", &new_file, "second"),
        reply(),
        write("blocked-file", &unread_file, "must not be written"),
        reply(),
    ];
    let (agent, client) = Channel::duplex();
    let agent_task = tokio::spawn(serve_over(
        AcpServeOptions {
            engine: Some(dummy_engine()),
            provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(
                MockProvider::new(script).with_ctx_window(200_000),
            )))),
            ..Default::default()
        },
        agent,
    ));
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let updates = events.clone();
    let proposals = events.clone();
    let cwd_path = cwd.path().to_owned();
    let client_run = Client
        .builder()
        .on_receive_notification(
            move |notification: SessionNotification, _| {
                updates
                    .lock()
                    .unwrap()
                    .push(serde_json::to_value(notification.update).unwrap());
                async { Ok(()) }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            move |request: RequestPermissionRequest,
                  responder: agent_client_protocol::Responder<RequestPermissionResponse>,
                  _| {
                proposals
                    .lock()
                    .unwrap()
                    .push(serde_json::to_value(request.tool_call).unwrap());
                async move {
                    responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                            PermissionOptionId::new("allow_once"),
                        )),
                    ))
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(client, |cx: ConnectionTo<_>| async move {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd_path))
                .block_task()
                .await?
                .session_id;
            for text in [
                "edit the notes",
                "try another edit",
                "create a note",
                "rewrite the note",
                "edit the note",
                "try overwriting the unread file",
            ] {
                cx.send_request(PromptRequest::new(
                    session.clone(),
                    vec![ContentBlock::Text(TextContent::new(text))],
                ))
                .block_task()
                .await?;
            }
            cx.send_request(CloseSessionRequest::new(session))
                .block_task()
                .await?;
            Ok(())
        });
    tokio::time::timeout(Duration::from_secs(15), client_run)
        .await
        .unwrap()
        .unwrap();
    agent_task.await.unwrap().unwrap();

    let events = events.lock().unwrap();
    let proposal = events
        .iter()
        .find(|event| event["toolCallId"] == "applied-edit" && event.get("sessionUpdate").is_none())
        .unwrap_or_else(|| panic!("edit approval prompt missing: {events:#?}"));
    let proposal_text = proposal["content"][0]["content"]["text"].as_str().unwrap();
    assert!(
        proposal_text.contains("Proposed replacement fragment"),
        "{proposal}"
    );
    assert!(
        proposal_text.contains("Before:\nold line") && proposal_text.contains("After:\nnew line"),
        "{proposal}"
    );
    // The approval covered the write, not showing the whole credential file.
    let completed = events
        .iter()
        .find(|event| event["toolCallId"] == "applied-edit" && event["status"] == "completed")
        .unwrap();
    assert!(completed["content"]
        .as_array()
        .into_iter()
        .flatten()
        .all(|block| block["type"] != "diff"));
    let failed = events
        .iter()
        .find(|event| event["toolCallId"] == "failed-edit" && event["status"] == "failed")
        .unwrap();
    assert!(failed["content"]
        .as_array()
        .unwrap()
        .iter()
        .all(|block| block["type"] != "diff"));
    assert_eq!(std::fs::read_to_string(file).unwrap(), updated);
    for (id, before, after) in [
        ("created-file", None, "first\n"),
        ("overwritten-file", Some("first\n"), "second\n"),
        ("edited-note", Some("second\n"), "new line\n"),
    ] {
        let completed = events
            .iter()
            .find(|event| event["toolCallId"] == id && event["status"] == "completed")
            .unwrap();
        let diff = completed["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|block| block["type"] == "diff")
            .expect("actual completed file diff");
        assert_eq!(diff["path"], new_file.to_str().unwrap());
        assert_eq!(
            diff.get("oldText").and_then(serde_json::Value::as_str),
            before
        );
        assert_eq!(diff["newText"], after);
    }
    assert_eq!(std::fs::read_to_string(new_file).unwrap(), "new line\n");
    let blocked: Vec<_> = events
        .iter()
        .filter(|event| event["toolCallId"] == "blocked-file")
        .collect();
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert_eq!(blocked[0]["sessionUpdate"], "tool_call");
    assert_eq!(blocked[0]["status"], "failed");
    let content = blocked[0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{content:?}");
    assert!(content[0]["content"]["text"]
        .as_str()
        .unwrap()
        .contains("this conversation has not read it"));
    assert_eq!(std::fs::read_to_string(unread_file).unwrap(), original);
}

/// v2 approval shape (P2-4 方案 A): a Risky tool call (destructive bash)
/// triggers a `session/request_permission` built from the **v2** schema —
/// required `title` plus structured `subject.toolCall` plus the three standard
/// options — instead of the v1 wire shape; the client's `allow_once` feeds the
/// kernel and the turn ends normally with `end_turn`.
#[tokio::test]
#[serial_test::serial]
async fn v2_approval_uses_v2_request_shape() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // Destructive bash → Risky → approval round-trip. The target path does not
    // exist, so the (allowed) tool call is harmless. Extra scripts keep the
    // kernel's post-tool closing calls fed.
    let stub: Arc<MockProvider> = Arc::new(
        MockProvider::new(vec![
            vec![
                StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                    id: "call-rm-1".into(),
                    name: "bash".into(),
                    arguments: r#"{"command":"rm -rf /tmp/atomcode-e2e-nonexistent"}"#.into(),
                }),
                StreamEvent::Done { truncated: false },
            ],
            vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::Done { truncated: false },
            ],
            vec![
                StreamEvent::TextDelta("closing".into()),
                StreamEvent::Done { truncated: false },
            ],
        ])
        .with_ctx_window(200_000),
    );

    let (agent_channel, client_channel) = Channel::duplex();
    let stub_provider: Arc<dyn LlmProvider> = stub.clone();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(stub_provider))),
        auto_approve: false, // REQUIRED: approvals must round-trip to the client
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    use agent_client_protocol::schema::v2::{
        CloseSessionRequest as V2CloseSessionRequest, ContentBlock as V2ContentBlock,
        InitializeRequest as V2InitializeRequest, NewSessionRequest as V2NewSessionRequest,
        PermissionOptionId as V2PermissionOptionId, PromptRequest as V2PromptRequest,
        RequestPermissionOutcome as V2RequestPermissionOutcome,
        RequestPermissionRequest as V2RequestPermissionRequest,
        RequestPermissionResponse as V2RequestPermissionResponse,
        SelectedPermissionOutcome as V2SelectedPermissionOutcome, TextContent as V2TextContent,
        UpdateSessionNotification,
    };

    // The client records the permission request it receives.
    let permission: Arc<std::sync::Mutex<Option<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(None));
    let permission_for_handler = Arc::clone(&permission);
    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let updates_for_handler = Arc::clone(&updates);
    // Clone for the move-closure below; the original stays available for the
    // post-flight assertions.
    let updates_in_client = Arc::clone(&updates);

    let cwd_path = cwd.path().to_path_buf();
    let client_run = Client
        .v2()
        .on_receive_request(
            {
                let permission = Arc::clone(&permission_for_handler);
                async move |req: V2RequestPermissionRequest, responder, _cx| {
                    *permission.lock().unwrap() = Some(serde_json::to_value(&req).unwrap());
                    responder.respond(V2RequestPermissionResponse::new(
                        V2RequestPermissionOutcome::Selected(V2SelectedPermissionOutcome::new(
                            V2PermissionOptionId::new("allow_once"),
                        )),
                    ))
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            move |notif: UpdateSessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(
            client_channel,
            move |cx: ConnectionTo<agent_client_protocol::Agent>| async move {
                let init = cx
                    .send_request(V2InitializeRequest::new(
                        ProtocolVersion::V2,
                        agent_client_protocol::schema::v2::Implementation::new(
                            "acp-test-client",
                            "1.0",
                        ),
                    ))
                    .block_task()
                    .await?;
                serde_json::to_value(&init).unwrap();

                let new = cx
                    .send_request(V2NewSessionRequest::new(cwd_path))
                    .block_task()
                    .await?;
                let sid = new.session_id.clone();

                let prompt = cx
                    .send_request(V2PromptRequest::new(
                        sid.clone(),
                        vec![V2ContentBlock::Text(V2TextContent::new("delete that"))],
                    ))
                    .block_task()
                    .await?;
                serde_json::to_value(&prompt).unwrap(); // empty ack

                // Wait for the idle state_update with end_turn.
                tokio::time::timeout(Duration::from_secs(15), async {
                    loop {
                        let got = updates_in_client.lock().unwrap().clone();
                        if let Some(idle) = got
                            .iter()
                            .find(|u| u["sessionUpdate"] == "state_update" && u["state"] == "idle")
                        {
                            break idle.clone();
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("timed out waiting for v2 approval-turn idle state update");

                // close the v2 session so the tempdir can go away.
                let _closed = cx
                    .send_request(V2CloseSessionRequest::new(sid.clone()))
                    .block_task()
                    .await?;
                Ok(())
            },
        );

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("v2 approval client run timed out")
        .expect("v2 approval client run failed");

    // The client received exactly one v2-shaped permission request.
    let got = permission
        .lock()
        .unwrap()
        .clone()
        .expect("no session/request_permission was received");
    assert_eq!(
        got["title"], "Run rm -rf /tmp/atomcode-e2e-nonexistent",
        "v2 title must describe the command: {got}"
    );
    assert_eq!(
        got["subject"]["toolCall"]["title"], got["title"],
        "the approval subject and request must share a title: {got}"
    );
    assert_eq!(
        got["subject"]["toolCall"]["rawInput"]["command"],
        "rm -rf /tmp/atomcode-e2e-nonexistent"
    );
    let options: Vec<String> = got["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["optionId"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        options,
        vec!["allow_once", "allow_always", "reject_once"],
        "v2 approval must offer exactly the three standard options: {got}"
    );

    // The turn completed normally after the allowed tool call.
    let got_updates = updates.lock().unwrap().clone();
    let idle = got_updates
        .iter()
        .find(|u| u["sessionUpdate"] == "state_update" && u["state"] == "idle")
        .expect("idle state_update missing");
    assert_eq!(
        idle["stopReason"], "end_turn",
        "v2 turn must end with end_turn after approval: {idle}"
    );

    agent_task.abort();
}

/// v2 config options + command surface end-to-end: `session/new` advertises the
/// config catalog as `config_options`; right after, the agent broadcasts the
/// slash-command surface as `available_commands_update` (v2 `Text` input).
/// `session/set_config_option` applies the `mode` select, broadcasts the full
/// updated catalog as `config_option_update`, and returns it in the response —
/// all through the v2 wire shape (`configId`, not v1 `id`).
#[tokio::test]
#[serial_test::serial]
async fn v2_config_options_and_available_commands() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    // No model round-trip needed: the config switch only rebuilds config.
    let stub = MockProvider::new(vec![]).with_ctx_window(200_000);

    let (agent_channel, client_channel) = Channel::duplex();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(stub)))),
        auto_approve: false,
        session_config_options: vec![
            SessionConfigOption::select(
                "mode",
                "Mode",
                "build",
                [
                    ("build", "Build"),
                    ("accept_edits", "AcceptEdits"),
                    ("bypass", "Auto"),
                    ("plan", "Plan"),
                ]
                .into_iter()
                .map(|(value, name)| {
                    SessionConfigSelectOption::new(value.to_string(), name.to_string())
                })
                .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::Mode),
            SessionConfigOption::select(
                "reasoning_effort",
                "Reasoning effort",
                "off",
                [
                    ("off", "Off (API default)"),
                    ("high", "High"),
                    ("max", "Max"),
                ]
                .into_iter()
                .map(|(value, name)| {
                    SessionConfigSelectOption::new(value.to_string(), name.to_string())
                })
                .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        ],
        session_model_resolver: None,
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    use agent_client_protocol::schema::v2::{
        CloseSessionRequest as V2CloseSessionRequest, InitializeRequest as V2InitializeRequest,
        NewSessionRequest as V2NewSessionRequest, SessionConfigId as V2SessionConfigId,
        SessionConfigOptionValue as V2SessionConfigOptionValue,
        SetSessionConfigOptionRequest as V2SetSessionConfigOptionRequest,
        UpdateSessionNotification,
    };

    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let cwd_path = cwd.path().to_path_buf();
    let cwd_path_in_client = cwd_path.clone();
    let updates_for_handler = Arc::clone(&updates);
    let client_run = Client
        .v2()
        .on_receive_notification(
            move |notif: UpdateSessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, |cx: ConnectionTo<_>| async move {
            let init = cx
                .send_request(V2InitializeRequest::new(
                    ProtocolVersion::V2,
                    agent_client_protocol::schema::v2::Implementation::new(
                        "acp-test-client",
                        "1.0",
                    ),
                ))
                .block_task()
                .await?;
            assert_eq!(init.protocol_version, ProtocolVersion::V2, "echo v2");

            let new = cx
                .send_request(V2NewSessionRequest::new(cwd_path_in_client))
                .block_task()
                .await?;
            let sid = new.session_id.clone();

            // `session/new` advertises the config catalog in the v2 shape:
            // `config_id` (not v1 `id`) with the mode select current value.
            let new_json = serde_json::to_value(&new).unwrap();
            let option_ids: Vec<String> = new_json["configOptions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| o["configId"].as_str().unwrap().to_string())
                .collect();
            assert!(
                option_ids.contains(&"mode".to_string())
                    && option_ids.contains(&"reasoning_effort".to_string()),
                "v2 catalog must carry mode + reasoning_effort: {option_ids:?}"
            );

            // `session/set_config_option` on the v2 wire: apply `mode = plan`.
            let set_mode = cx
                .send_request(V2SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    V2SessionConfigId::new("mode"),
                    V2SessionConfigOptionValue::id(
                        agent_client_protocol::schema::v2::SessionConfigValueId::new("plan"),
                    ),
                ))
                .block_task()
                .await?;
            let set_mode_json = serde_json::to_value(&set_mode).unwrap();
            let mode_option = set_mode_json["configOptions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["configId"] == "mode")
                .unwrap();
            assert_eq!(mode_option["currentValue"], "plan", "{set_mode_json}");

            // close so the tempdir can go away.
            let _closed = cx
                .send_request(V2CloseSessionRequest::new(sid.clone()))
                .block_task()
                .await?;
            Ok(())
        });

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("v2 config client run timed out")
        .expect("v2 config client run failed");

    let got = updates.lock().unwrap().clone();
    // Slash-command surface advertised right after setup, on the v2 wire
    // (`Text` input type).
    let commands = got
        .iter()
        .find(|u| u["sessionUpdate"] == "available_commands_update")
        .expect("available_commands_update broadcast after new");
    let names: Vec<&str> = commands["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"model") && names.contains(&"effort"),
        "slash commands advertised: {names:?}"
    );
    let model = commands["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "model")
        .unwrap();
    assert_eq!(
        model["input"]["type"], "text",
        "v2 command input must be the text tagged union: {model}"
    );

    // Exactly one config_option_update with the mode select now `plan`.
    let option_updates: Vec<_> = got
        .iter()
        .filter(|u| u["sessionUpdate"] == "config_option_update")
        .collect();
    assert_eq!(
        option_updates.len(),
        1,
        "one config_option_update for the mode switch: {got:?}"
    );
    let updated_mode = option_updates[0]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["configId"] == "mode")
        .unwrap();
    assert_eq!(updated_mode["currentValue"], "plan");

    agent_task.abort();
}

/// v2 `plan_update`: a model turn that calls `todowrite` re-emits the derived
/// todo list as `plan_update` with a stable `planId` and `type: "items"` content.
#[tokio::test]
#[serial_test::serial]
async fn v2_plan_update_from_todo() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    let stub: Arc<MockProvider> = Arc::new(
        MockProvider::new(vec![
            vec![
                StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                    id: "call-todo-1".into(),
                    name: "todowrite".into(),
                    arguments: r#"{"todos":[{"content":"step a","status":"pending"},{"content":"step b","status":"in_progress"}]}"#
                        .into(),
                }),
                StreamEvent::Done { truncated: false },
            ],
            vec![
                StreamEvent::TextDelta("planned".into()),
                StreamEvent::Done { truncated: false },
            ],
            vec![
                StreamEvent::TextDelta("closing".into()),
                StreamEvent::Done { truncated: false },
            ],
        ])
        .with_ctx_window(200_000),
    );

    let (agent_channel, client_channel) = Channel::duplex();
    let stub_provider: Arc<dyn LlmProvider> = stub.clone();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(stub_provider))),
        auto_approve: true,
        ..Default::default()
    };
    let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });

    use agent_client_protocol::schema::v2::{
        CloseSessionRequest as V2CloseSessionRequest, ContentBlock as V2ContentBlock,
        InitializeRequest as V2InitializeRequest, NewSessionRequest as V2NewSessionRequest,
        PromptRequest as V2PromptRequest, TextContent as V2TextContent, UpdateSessionNotification,
    };

    let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let cwd_path = cwd.path().to_path_buf();
    let cwd_path_in_client = cwd_path.clone();
    let updates_for_handler = Arc::clone(&updates);
    let updates_in_client = Arc::clone(&updates);
    let client_run = Client
        .v2()
        .on_receive_notification(
            move |notif: UpdateSessionNotification, _cx| {
                let updates = Arc::clone(&updates_for_handler);
                async move {
                    updates
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&notif.update).unwrap());
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_channel, |cx: ConnectionTo<_>| async move {
            let init = cx
                .send_request(V2InitializeRequest::new(
                    ProtocolVersion::V2,
                    agent_client_protocol::schema::v2::Implementation::new(
                        "acp-test-client",
                        "1.0",
                    ),
                ))
                .block_task()
                .await?;
            assert_eq!(init.protocol_version, ProtocolVersion::V2, "echo v2");

            let new = cx
                .send_request(V2NewSessionRequest::new(cwd_path_in_client.clone()))
                .block_task()
                .await?;
            let sid = new.session_id.clone();

            let prompt = cx
                .send_request(V2PromptRequest::new(
                    sid.clone(),
                    vec![V2ContentBlock::Text(V2TextContent::new("plan it"))],
                ))
                .block_task()
                .await?;
            serde_json::to_value(&prompt).unwrap(); // empty ack

            // Wait for the idle state_update (turn terminal).
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    let got = updates_in_client.lock().unwrap().clone();
                    if got
                        .iter()
                        .any(|u| u["sessionUpdate"] == "state_update" && u["state"] == "idle")
                    {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("timed out waiting for v2 plan-turn idle state update");

            cx.send_request(V2CloseSessionRequest::new(sid.clone()))
                .block_task()
                .await?;
            let before_resume = updates_in_client.lock().unwrap().len();
            cx.send_request(
                agent_client_protocol::schema::v2::ResumeSessionRequest::new(
                    sid.clone(),
                    cwd_path_in_client,
                ),
            )
            .block_task()
            .await?;
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if updates_in_client.lock().unwrap()[before_resume..]
                        .iter()
                        .any(|update| update["sessionUpdate"] == "plan_update")
                    {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("v2 resume must publish the existing plan without a new prompt");
            cx.send_request(V2CloseSessionRequest::new(sid))
                .block_task()
                .await?;
            Ok(())
        });

    tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .expect("v2 plan client run timed out")
        .expect("v2 plan client run failed");

    let got = updates.lock().unwrap().clone();
    let plans: Vec<_> = got
        .iter()
        .filter(|u| u["sessionUpdate"] == "plan_update")
        .collect();
    assert_eq!(
        plans.len(),
        2,
        "one live plan and one restored plan: {got:?}"
    );
    let plan = plans[0];
    assert_eq!(plans[1], plan, "resume must preserve the plan id and items");
    assert_eq!(plan["plan"]["type"], "items", "plan content type: {plan}");
    assert!(
        plan["plan"]["planId"]
            .as_str()
            .unwrap()
            .starts_with("plan-"),
        "plan_update must carry a stable planId: {plan}"
    );
    let entries = plan["plan"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "two todo entries: {plan}");
    assert_eq!(entries[0]["content"], "step a");
    assert_eq!(entries[1]["status"], "in_progress");

    agent_task.abort();
}

/// Transport EOF must finish the accepted native turn before serve_over returns.
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial]
async fn v2_disconnect_finishes_inflight_native_turn_and_releases_lease() {
    use agent_client_protocol::schema::v2;
    use atomcode_kernel::message::Message;
    use atomcode_kernel::provider::ChatOptions;
    use atomcode_kernel::tool::ToolDef;
    use futures::{stream, StreamExt};

    struct PendingProvider;
    #[async_trait::async_trait]
    impl LlmProvider for PendingProvider {
        fn model_name(&self) -> &str {
            "pending"
        }
        async fn chat_stream(
            &self,
            _: &[Message],
            _: &[ToolDef],
            _: &ChatOptions,
        ) -> Result<futures::stream::BoxStream<'static, StreamEvent>, ProviderError> {
            Ok(
                stream::once(async { StreamEvent::TextDelta("IN_FLIGHT".into()) })
                    .chain(stream::pending())
                    .boxed(),
            )
        }
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().unwrap();
    let (agent, client) = Channel::duplex();
    let opts = AcpServeOptions {
        engine: Some(dummy_engine()),
        provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(PendingProvider)))),
        ..Default::default()
    };
    let agent_task = tokio::spawn(serve_over(opts, agent));
    let seen = Arc::new(tokio::sync::Notify::new());
    let observed = seen.clone();
    let cwd_path = cwd.path().to_path_buf();
    let client_run = Client
        .v2()
        .on_receive_notification(
            move |notification: v2::UpdateSessionNotification, _| {
                let observed = observed.clone();
                async move {
                    if serde_json::to_string(&notification.update)
                        .unwrap()
                        .contains("IN_FLIGHT")
                    {
                        observed.notify_one();
                    }
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(
            client,
            move |cx: ConnectionTo<agent_client_protocol::Agent>| async move {
                cx.send_request(v2::InitializeRequest::new(
                    ProtocolVersion::V2,
                    v2::Implementation::new("disconnect-test", "1"),
                ))
                .block_task()
                .await?;
                let id = cx
                    .send_request(v2::NewSessionRequest::new(cwd_path))
                    .block_task()
                    .await?
                    .session_id;
                cx.send_request(v2::PromptRequest::new(
                    id.clone(),
                    vec![v2::ContentBlock::Text(v2::TextContent::new(
                        "start pending stream",
                    ))],
                ))
                .block_task()
                .await?;
                seen.notified().await;
                // No session/cancel or session/close: the transport ends here.
                Ok(id)
            },
        );
    let id = tokio::time::timeout(Duration::from_secs(30), client_run)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(6), agent_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let manager = atomcode_capabilities::session::SessionManager::for_project(cwd.path(), &dirs);
    let native = id.0.strip_prefix("acp-").unwrap();
    let events = manager.load_events(native).unwrap();
    assert!(
        events.iter().any(|fact| matches!(
            &fact.event,
            atomcode_kernel::session::SessionEvent::TurnEnd {
                stop: atomcode_kernel::event::StopReason::Cancelled,
                ..
            }
        )),
        "EOF must commit the accepted turn's cancellation"
    );
    let _lease = manager
        .acquire_lease(native)
        .expect("serve_over must release native lease");
}

/// Raw line EOF, with no SDK request-drop cancellation or permission response.
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial]
async fn v1_pending_permission_eof_fails_closed_and_releases_native_session() {
    pending_permission_eof(1, false).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial]
async fn v2_pending_permission_eof_fails_closed_and_releases_native_session() {
    pending_permission_eof(2, false).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial]
async fn v1_goal_continuation_permission_is_delivered_and_eof_fails_closed() {
    pending_permission_eof(1, true).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial]
async fn v2_goal_continuation_permission_is_delivered_and_eof_fails_closed() {
    pending_permission_eof(2, true).await;
}

async fn pending_permission_eof(version: u64, goal: bool) {
    use atomcode_kernel::session::SessionEvent;
    use futures::{SinkExt, StreamExt};
    use serde_json::json;

    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().unwrap();
    let sentinel = cwd.path().join("permission-eof-sentinel");
    std::fs::write(&sentinel, "MUST_SURVIVE").unwrap();
    let mut script = vec![
        vec![
            StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: "pending-permission-eof".into(),
                name: "bash".into(),
                arguments: json!({"command":"rm -rf ./permission-eof-sentinel"}).to_string(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("denied".into()),
            StreamEvent::Done { truncated: false },
        ],
    ];
    let prompt = if goal {
        // The same client sends only one prompt. Its autonomous continuation
        // must reach the client with a permission request after a negative verdict.
        script.splice(
            ..0,
            [
                "nothing removed yet",
                "Verdict: no the sentinel is still present",
            ]
            .map(|text| {
                vec![
                    StreamEvent::TextDelta(text.into()),
                    StreamEvent::Done { truncated: false },
                ]
            }),
        );
        "/goal remove the local sentinel"
    } else {
        "remove the local sentinel"
    };
    let stub = MockProvider::new(script).with_ctx_window(200_000);
    // Each side owns only raw JSON lines, not a protocol Client or SentRequest.
    // Dropping input is a true half-close; output remains available throughout.
    let (input, incoming) = futures::channel::mpsc::unbounded::<String>();
    let (outgoing, mut output) = futures::channel::mpsc::unbounded::<String>();
    let transport = agent_client_protocol::Lines::new(
        outgoing.sink_map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "fixture output closed")
        }),
        incoming.map(Ok::<_, std::io::Error>),
    );
    let agent_task = tokio::spawn(serve_over(
        AcpServeOptions {
            engine: Some(dummy_engine()),
            provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(stub)))),
            auto_approve: false,
            ..Default::default()
        },
        transport,
    ));
    let mut wire = Vec::<serde_json::Value>::new();
    let initialize = if version == 1 {
        json!({"protocolVersion":1,"clientInfo":{"name":"raw-permission-eof","version":"1"},"clientCapabilities":{}})
    } else {
        json!({"protocolVersion":2,"info":{"name":"raw-permission-eof","version":"1"},"capabilities":{}})
    };
    input
        .unbounded_send(
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":initialize}).to_string(),
        )
        .unwrap();
    loop {
        let line = tokio::time::timeout(Duration::from_secs(15), output.next())
            .await
            .unwrap()
            .unwrap();
        let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
        let done = msg["id"] == 1 && msg.get("method").is_none();
        assert!(msg.get("error").is_none(), "{msg}");
        wire.push(msg);
        if done {
            break;
        }
    }
    input
        .unbounded_send(
            json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{
                "cwd":cwd.path(),"mcpServers":[]
            }})
            .to_string(),
        )
        .unwrap();
    let id = loop {
        let line = tokio::time::timeout(Duration::from_secs(15), output.next())
            .await
            .unwrap()
            .unwrap();
        let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert!(msg.get("error").is_none(), "{msg}");
        let id = if msg["id"] == 2 && msg.get("method").is_none() {
            Some(msg["result"]["sessionId"].as_str().unwrap().to_owned())
        } else {
            None
        };
        wire.push(msg);
        if let Some(id) = id {
            break id;
        }
    };
    input
        .unbounded_send(
            json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
                "sessionId":id,"prompt":[{"type":"text","text":prompt}]
            }})
            .to_string(),
        )
        .unwrap();
    loop {
        let line = tokio::time::timeout(Duration::from_secs(15), output.next())
            .await
            .unwrap_or_else(|error| panic!("no permission before EOF: {error}; wire={wire:#?}"))
            .unwrap();
        let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
        let permission = msg["method"] == "session/request_permission";
        assert!(msg.get("error").is_none(), "{msg}");
        if permission {
            assert!(msg.get("id").is_some());
            assert!(serde_json::to_string(&msg["params"])
                .unwrap()
                .contains("permission-eof-sentinel"));
        }
        wire.push(msg);
        if permission {
            break;
        }
    }
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "MUST_SURVIVE");
    drop(input); // No approval answer, cancel, close or delete request.
    tokio::time::timeout(Duration::from_secs(6), agent_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    while let Some(line) = output.next().await {
        wire.push(serde_json::from_str(&line).unwrap());
    }
    assert_eq!(
        wire.iter()
            .filter(|msg| msg["method"] == "session/request_permission")
            .count(),
        1
    );
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "MUST_SURVIVE");
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let manager = atomcode_capabilities::session::SessionManager::for_project(cwd.path(), &dirs);
    let native = id.strip_prefix("acp-").unwrap();
    let events = manager.load_events(native).unwrap();
    assert!(
        !events
            .iter()
            .any(|fact| matches!(fact.event, SessionEvent::ToolStarted { .. })),
        "unanswered approval dispatched a tool"
    );
    let results: Vec<_> = events
        .iter()
        .filter_map(|fact| match &fact.event {
            SessionEvent::ToolResultLogged {
                call_id,
                is_error,
                content,
                ..
            } if call_id == "pending-permission-eof" => Some((*is_error, content)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results.len(),
        1,
        "pending call must have one terminal result: {events:#?}"
    );
    assert!(
        results[0].0,
        "unanswered approval must fail closed: {results:?}"
    );
    let terminals: Vec<_> = events
        .iter()
        .filter_map(|fact| match &fact.event {
            SessionEvent::TurnEnd { stop, .. } => Some(stop),
            _ => None,
        })
        .collect();
    use atomcode_kernel::event::StopReason;
    let expected: &[&StopReason] = if goal {
        &[&StopReason::Stopped, &StopReason::Cancelled]
    } else {
        &[&StopReason::Cancelled]
    };
    assert_eq!(terminals, expected, "native turn terminals: {events:#?}");
    let _lease = manager
        .acquire_lease(native)
        .expect("EOF must release pending-approval session lease");
}

/// A client-injected MCP server this agent does not advertise must not be
/// silently dropped: both protocol versions report it by name in the
/// session/new response `_meta.atomcode.ignoredMcpServers`.
#[tokio::test]
#[serial_test::serial]
async fn session_new_reports_ignored_mcp_servers_in_meta() {
    let home = tempfile::tempdir().expect("home tempdir");
    std::env::set_var("ATOMCODE_HOME", home.path());
    let cwd = tempfile::tempdir().expect("cwd tempdir");

    for version in [1u64, 2u64] {
        let stub = MockProvider::new(vec![vec![
            StreamEvent::TextDelta("ok".into()),
            StreamEvent::Done { truncated: false },
        ]])
        .with_ctx_window(200_000);
        let (agent_channel, client_channel) = Channel::duplex();
        let opts = AcpServeOptions {
            engine: Some(dummy_engine()),
            provider_factory: Some(Arc::new(StubProviderFactory(Arc::new(stub)))),
            auto_approve: false,
            ..Default::default()
        };
        let agent_task = tokio::spawn(async move { serve_over(opts, agent_channel).await });
        let cwd_path = cwd.path().to_path_buf();

        let client_run = async move {
            if version == 1 {
                use agent_client_protocol::schema::v1::{McpServer, McpServerSse};
                Client
                    .builder()
                    .connect_with(client_channel, move |conn: ConnectionTo<_>| async move {
                        let _init = conn
                            .send_request(InitializeRequest::new(ProtocolVersion::V1))
                            .block_task()
                            .await?;
                        let new = conn
                            .send_request(NewSessionRequest::new(cwd_path).mcp_servers(vec![
                                McpServer::Sse(McpServerSse::new(
                                    "events",
                                    "https://events.example.com/mcp",
                                )),
                            ]))
                            .block_task()
                            .await?;
                        let wire = serde_json::to_value(&new).unwrap();
                        assert_eq!(
                            wire["_meta"]["atomcode.ignoredMcpServers"],
                            serde_json::json!(["events"]),
                            "v1 session/new must surface the ignored server name: {wire}"
                        );
                        Ok(())
                    })
                    .await
            } else {
                use agent_client_protocol::schema::v2::{
                    Implementation, InitializeRequest as V2InitializeRequest, McpServer,
                    NewSessionRequest as V2NewSessionRequest,
                };
                let other: McpServer =
                    serde_json::from_value(serde_json::json!({"type": "sse", "name": "events"}))
                        .unwrap();
                Client
                    .v2()
                    .connect_with(
                        client_channel,
                        move |conn: ConnectionTo<_>| async move {
                            let _init = conn
                                .send_request(V2InitializeRequest::new(
                                    ProtocolVersion::V2,
                                    Implementation::new("acp-meta-test", "1.0"),
                                ))
                                .block_task()
                                .await?;
                            let new = conn
                                .send_request(
                                    V2NewSessionRequest::new(cwd_path)
                                        .mcp_servers(vec![other]),
                                )
                                .block_task()
                                .await?;
                            let wire = serde_json::to_value(&new).unwrap();
                            assert_eq!(
                                wire["_meta"]["atomcode.ignoredMcpServers"],
                                serde_json::json!(["events"]),
                                "v2 session/new must surface the server name, not the transport discriminator: {wire}"
                            );
                            Ok(())
                        },
                    )
                    .await
            }
        };

        tokio::time::timeout(Duration::from_secs(30), client_run)
            .await
            .expect("ignored-mcp-meta client run timed out")
            .expect("ignored-mcp-meta client run failed");
        agent_task.abort();
    }
}
