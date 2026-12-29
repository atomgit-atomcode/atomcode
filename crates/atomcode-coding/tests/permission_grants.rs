//! Verify that permission grants survive agent re-assembly (model swaps/reloads).

#[path = "support/non_temp.rs"]
mod non_temp;

use std::sync::Arc;
use std::time::Duration;

mod support;

use atomcode_coding::{prepare, CodingAgentConfig, PrepareOptions, SessionMode};
use atomcode_kernel::event::{AgentCommand, AgentEvent};
use atomcode_kernel::stream::StreamEvent;
use atomcode_kernel::testkit::RecordingProvider;
use atomcode_kernel::tool::ToolCall;
use support::mount_parts;

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

#[tokio::test]
async fn always_allow_grants_survive_reassembly() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let outside_dir = non_temp::tempdir();
    std::env::set_var("ATOMCODE_HOME", home.path());

    let mut cfg = CodingAgentConfig::new(
        "k",
        "http://unused",
        "test-model",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    // A person is at the screen: a write next door is a question they can answer
    // with "always", which is what this is about. With nobody there the world is
    // fenced instead and the write never gets as far as asking.
    cfg.interactive = true;
    cfg.stream_timeout = Duration::from_secs(5);
    cfg.request_timeout = Some(Duration::from_secs(5));
    let opts = PrepareOptions {
        session: SessionMode::Disabled,
        tools: true,
        read_only: false,
        skill_dirs: Some(vec![project.path().join("skills")]),
        plugin_skill_dirs: Vec::new(),
        mcp: false,
        mcp_paused: false,
        extra_mcp_servers: Vec::new(),
        mcp_user_config: None,
        mcp_tokens: None,
        external_subagents: Vec::new(),
        memory: false,
        web: false,
        review: false,
        subagents: atomcode_coding::SubagentPolicy::Disabled,
        request_user_input: true,
        grants: Some(Default::default()),
        rate_limit_source: None,
        front_end: None,
        restrict_undecided_projects: false,
        review_delegate: None,
        host_plugins: Default::default(),
        prompt_overrides: Default::default(),
        identity: Default::default(),
    };
    let parts = prepare(&cfg, opts.clone()).await.unwrap();

    // Out-of-workspace write path
    let out_file = outside_dir.path().join("out.txt");
    let out_file_str = out_file.to_str().unwrap().to_string();

    // 1. Initial run: Model calls write_file (outside workspace, so WriteApprovalGate prompts).
    // The driver will approve with AllowAlways (decision: "allow_always").
    let provider1 = Arc::new(RecordingProvider::new(vec![
        vec![
            StreamEvent::ToolCall(ToolCall {
                id: "c1".into(),
                name: "write_file".into(),
                arguments: format!(r#"{{"file_path":{:?},"content":"hello"}}"#, out_file_str),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("done writing".into()),
            StreamEvent::Done { truncated: false },
        ],
    ]));

    let mut mounted_h1 = mount_parts(&parts, &cfg, &opts, provider1).await;
    let h1 = &mut mounted_h1.handle;

    h1.commands
        .send(AgentCommand::SendMessage {
            text: "write outside file".into(),
            images: vec![],
        })
        .unwrap();

    // Handle approval request and reply with AllowAlways
    let mut seen_approval = false;
    while let Some(ev) = h1.events.recv().await {
        match ev {
            AgentEvent::Request { id, kind, .. } if kind == "approval" => {
                seen_approval = true;
                h1.commands
                    .send(AgentCommand::Respond {
                        id,
                        value: serde_json::json!({
                            "decision": "allow_always",
                            "remember": false
                        }),
                    })
                    .unwrap();
            }
            AgentEvent::TurnComplete { .. } => break,
            _ => {}
        }
    }
    h1.commands.send(AgentCommand::Shutdown).unwrap();

    assert!(
        seen_approval,
        "Must have prompted for approval in the first run"
    );
    assert!(out_file.exists(), "The file should have been written");

    // 2. A config reload or model switch builds a new agent on the SAME parts: the
    // answer still holds.
    assert!(
        !asks_to_write(&parts, &cfg, &opts, &out_file).await,
        "Must NOT prompt for approval in the second run (grant should be remembered)"
    );
    assert!(
        out_file.exists(),
        "The file should have been written in the second run"
    );

    // 3. Another runtime of the same session is given the same answers. One that is
    // not asks for itself.
    let next = prepare(&cfg, opts.clone()).await.unwrap();
    assert!(!asks_to_write(&next, &cfg, &opts, &out_file).await);
    assert!(out_file.exists());
    let opts = PrepareOptions {
        grants: None,
        ..opts
    };
    let other = prepare(&cfg, opts.clone()).await.unwrap();
    assert!(asks_to_write(&other, &cfg, &opts, &out_file).await);
}

/// Whether writing `file` was asked about. The answer, if it was, is no.
async fn asks_to_write(
    parts: &atomcode_coding::CodingParts,
    cfg: &CodingAgentConfig,
    opts: &PrepareOptions,
    file: &std::path::Path,
) -> bool {
    let _ = std::fs::remove_file(file);
    let provider = Arc::new(RecordingProvider::new(vec![
        vec![
            StreamEvent::ToolCall(ToolCall {
                id: "c2".into(),
                name: "write_file".into(),
                arguments: serde_json::json!({"file_path": file, "content": "hello again"})
                    .to_string(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("done writing again".into()),
            StreamEvent::Done { truncated: false },
        ],
    ]));
    let mut mounted = mount_parts(parts, cfg, opts, provider).await;
    let handle = &mut mounted.handle;
    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "write outside file again".into(),
            images: vec![],
        })
        .unwrap();
    let mut asked = false;
    while let Some(event) = handle.events.recv().await {
        match event {
            AgentEvent::Request { id, kind, .. } if kind == "approval" => {
                asked = true;
                handle
                    .commands
                    .send(AgentCommand::Respond {
                        id,
                        value: serde_json::json!({"decision": "deny"}),
                    })
                    .unwrap();
            }
            AgentEvent::TurnComplete { .. } => break,
            _ => {}
        }
    }
    handle.commands.send(AgentCommand::Shutdown).unwrap();
    asked
}
