//! Plan mode through the full assembly: file writes and shell execution are blocked.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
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
async fn plan_mode_blocks_writes_and_shell_execution_through_the_assembly() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());

    let mut cfg = CodingAgentConfig::new(
        "k",
        "http://unused",
        "test-model",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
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
        grants: None,
        rate_limit_source: None,
        front_end: None,
        restrict_undecided_projects: false,
        review_delegate: None,
        host_plugins: Default::default(),
        prompt_overrides: Default::default(),
        identity: Default::default(),
    };

    let parts = prepare(&cfg, opts.clone()).await.unwrap();
    // Activate plan mode before the turn, matching CodingRuntime::set_mode.
    parts.plan_mode.store(true, Ordering::Relaxed);

    // Use a harmless command that Bash's normal approval policy classifies as safe.
    let provider = Arc::new(RecordingProvider::new(vec![
        vec![
            StreamEvent::ToolCall(ToolCall {
                id: "c1".into(),
                name: "write_file".into(),
                arguments: r#"{"path":"x.txt","content":"hi"}"#.into(),
            }),
            StreamEvent::ToolCall(ToolCall {
                id: "c2".into(),
                name: "bash".into(),
                arguments: r#"{"command":"echo plan-shell"}"#.into(),
            }),
            StreamEvent::ToolCall(ToolCall {
                id: "c3".into(),
                name: "bash_start".into(),
                arguments: r#"{"command":"echo plan-shell","notify_on_exit":false}"#.into(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("here is my plan".into()),
            StreamEvent::Done { truncated: false },
        ],
    ]));

    let mut mounted = mount_parts(&parts, &cfg, &opts, provider).await;
    let h = &mut mounted.handle;
    h.commands
        .send(AgentCommand::SendMessage {
            text: "add a file".into(),
            images: vec![],
        })
        .unwrap();

    let mut results = HashMap::new();
    while let Some(ev) = h.events.recv().await {
        match ev {
            AgentEvent::ToolResult { result } => {
                results.insert(result.call_id, (result.is_error, result.content));
            }
            AgentEvent::TurnComplete { .. } => break,
            _ => {}
        }
    }
    h.commands.send(AgentCommand::Shutdown).unwrap();

    for (id, name) in [("c1", "write_file"), ("c2", "bash"), ("c3", "bash_start")] {
        let (is_error, content) = &results[id];
        assert!(*is_error, "plan mode must block {name}; got: {content:?}");
        assert!(
            content.contains("plan mode"),
            "the blocked result for {name} must explain plan mode; got: {content:?}"
        );
    }

    // The file must NOT have been written.
    assert!(
        !project.path().join("x.txt").exists(),
        "plan mode must not let a write through"
    );
}
