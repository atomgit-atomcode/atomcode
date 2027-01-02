//! The product agent reached from outside its App: one connection, speaking the
//! handle protocol and host control, fed from every App the runtime builds
//! (`docs/adr/0021` §5, `docs/adr/0022` §3).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atomcode::host::{connect, connect_screen, ConfigFingerprintChange, HostConfig};
use atomcode_coding::front_end::FrontEnd;
use atomcode_coding::{
    CodingAgentConfig, CodingProviderFactory, CodingRuntime, CodingRuntimeStart, PrepareOptions,
    ProviderBuildError, ProviderUnavailableReason, RuntimeError, SessionMode,
    StaticPluginHookSource, SubagentPolicy,
};
use atomcode_harness::session::SessionEvent;
use atomcode_host_api::{HostCommand, HostConnection, HostError, HostEvent, HostReply};
// The `/mcp` criteria below spawn a `sh` server, so they are `#[cfg(unix)]` —
// and their wire types are gated the same way, because a Windows build would
// otherwise fire unused_imports for them.
#[cfg(unix)]
use atomcode_host_api::{McpAction, McpAuth, McpServerState, McpTransport};
use atomcode_kernel::event::{AgentCommand, AgentEvent};
use atomcode_kernel::message::{Message, Role};
use atomcode_kernel::provider::{ChatOptions, LlmProvider, ReasoningEffort};
use atomcode_kernel::stream::{ProviderError, StreamEvent, TokenUsage};
use atomcode_kernel::tool::{ToolCall, ToolDef};
use futures::stream::BoxStream;

#[derive(Default)]
struct Script {
    count: AtomicUsize,
    options: Mutex<Vec<ChatOptions>>,
    /// What each request showed the model, and which model it went to.
    requests: Mutex<Vec<(String, Vec<Message>)>>,
    /// The model of every provider the factory built.
    built: Mutex<Vec<String>>,
}

/// `answer N`, or a question for the person when told `ask me`.
struct Scripted {
    script: Arc<Script>,
    model: String,
}

#[async_trait::async_trait]
impl LlmProvider for Scripted {
    fn model_name(&self) -> &str {
        &self.model
    }

    async fn chat_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolDef],
        options: &ChatOptions,
    ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
        self.script.options.lock().unwrap().push(options.clone());
        self.script
            .requests
            .lock()
            .unwrap()
            .push((self.model.clone(), messages.to_vec()));
        let n = self.script.count.fetch_add(1, Ordering::SeqCst) + 1;
        let last = messages.iter().rev().find(|m| !m.synthetic);
        let first = match last {
            Some(m) if m.role == Role::User && m.text == "ask me" => {
                StreamEvent::ToolCall(ToolCall {
                    id: format!("call-{n}"),
                    name: "request_user_input".into(),
                    arguments: serde_json::json!({
                        "header": "Flavour",
                        "question": "Which one?",
                        "mode": "single",
                        "options": [{ "label": "vanilla" }, { "label": "pistachio" }],
                    })
                    .to_string(),
                })
            }
            Some(m) if m.role == Role::User && m.text == "delegate a team" => {
                StreamEvent::ToolCall(ToolCall {
                    id: format!("call-{n}"),
                    name: "team".into(),
                    arguments: serde_json::json!({
                        "action": "delegate",
                        "name": "scout",
                        "role": "explorer",
                        "task": "list what is here",
                    })
                    .to_string(),
                })
            }
            Some(m) if m.role == Role::User && m.text == "delegate one task" => {
                StreamEvent::ToolCall(ToolCall {
                    id: format!("call-{n}"),
                    name: "task".into(),
                    arguments: serde_json::json!({
                        "description": "Audit parser",
                        "task": "Read the parser and report."
                    })
                    .to_string(),
                })
            }
            // `write <path>`: the call a mode decides about — refused under
            // plan, asked about under ask, through under accept-edits.
            Some(m) if m.role == Role::User && m.text.starts_with("write ") => {
                StreamEvent::ToolCall(ToolCall {
                    id: format!("call-{n}"),
                    name: "write_file".into(),
                    arguments: serde_json::json!({
                        "file_path": &m.text[6..],
                        "content": "written\n",
                    })
                    .to_string(),
                })
            }
            Some(m) if m.role == Role::User && m.text.starts_with("打开网页 ") => {
                StreamEvent::ToolCall(ToolCall {
                    id: format!("call-{n}"),
                    name: "mcp__browser-use__browser_navigate".into(),
                    arguments: serde_json::json!({"url":m.text.strip_prefix("打开网页 ").unwrap()})
                        .to_string(),
                })
            }
            Some(m) if m.role == Role::User && m.text.starts_with("browser navigate ") => {
                StreamEvent::ToolCall(ToolCall {
                    id: format!("call-{n}"),
                    name: "mcp__browser-use__browser_navigate".into(),
                    arguments: serde_json::json!({"url": &m.text[17..]}).to_string(),
                })
            }
            Some(m) if m.role == Role::User && m.text.starts_with("browser download ") => {
                StreamEvent::ToolCall(ToolCall {
                    id: format!("call-{n}"),
                    name: "mcp__browser-use__browser_download".into(),
                    arguments: serde_json::json!({"url": &m.text[17..]}).to_string(),
                })
            }
            // A request that never answers: the only way out is a cancel.
            Some(m) if m.role == Role::User && m.text == "hang" => {
                return Ok(Box::pin(futures::stream::pending()));
            }
            // 运行时在一个回合自己结束之后采的那一次:它是一条独立的请求,
            // 不是对话里的一轮,认得出来是因为它带着自己的那段说明。
            Some(m) if m.text.starts_with("Predict the short message") => {
                StreamEvent::TextDelta("接着把登录那条补上".into())
            }
            Some(m) if m.role == Role::Tool => StreamEvent::TextDelta(format!("saw: {}", m.text)),
            // 结尾在问人,才有「接下来怎么答」可以建议。
            Some(m) if m.role == Role::User && m.text == "修一下登录" => {
                StreamEvent::TextDelta("改好了一处。登录那条要补上吗？".into())
            }
            _ => StreamEvent::TextDelta(format!("answer {n}")),
        };
        Ok(Box::pin(futures::stream::iter(vec![
            first,
            StreamEvent::Usage(TokenUsage {
                prompt: 10,
                completion: 2,
                cached: 0,
            }),
            StreamEvent::Done { truncated: false },
        ])))
    }
}

struct Factory(Arc<Script>);

impl CodingProviderFactory for Factory {
    fn build(
        &self,
        _config: &CodingAgentConfig,
        _session_id: Option<&str>,
    ) -> Result<Arc<dyn LlmProvider>, ProviderBuildError> {
        self.0.built.lock().unwrap().push(_config.model.clone());
        Ok(Arc::new(Scripted {
            script: self.0.clone(),
            model: _config.model.clone(),
        }))
    }
}

struct Env {
    _home: tempfile::TempDir,
    project: tempfile::TempDir,
    script: Arc<Script>,
}

fn env() -> Env {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    Env {
        _home: home,
        project: tempfile::tempdir().unwrap(),
        script: Arc::new(Script::default()),
    }
}

async fn connected(env: &Env) -> HostConnection {
    connected_with(env, SubagentPolicy::Disabled).await
}

async fn connected_with(env: &Env, subagents: SubagentPolicy) -> HostConnection {
    connected_as(env, subagents, None).await.0
}

async fn connected_as(
    env: &Env,
    subagents: SubagentPolicy,
    config: Option<Arc<dyn atomcode::host::HostConfig>>,
) -> (HostConnection, Arc<FrontEnd>) {
    connected_full(env, subagents, config, Vec::new()).await
}

/// `connected_as`, with the skill directories this runtime scans — empty for
/// every test that is not about skills, so none of them read the machine's own.
async fn connected_full(
    env: &Env,
    subagents: SubagentPolicy,
    config: Option<Arc<dyn atomcode::host::HostConfig>>,
    skill_dirs: Vec<std::path::PathBuf>,
) -> (HostConnection, Arc<FrontEnd>) {
    started(env, subagents, config, skill_dirs, false).await
}

/// `connected_full`, with MCP on and one project server behind it.
///
/// The `/mcp` criteria are about a session that HAS servers, so the server here
/// is a real one: `fs` in the project's own `.mcp.json` — the file both
/// answers are expected to point back at — with a stdio server behind it that
/// offers one tool. That means trusting the project, and the trust is this
/// test's own store (`ATOMCODE_MCP_TRUST_STORE`), never the machine's.
#[cfg(unix)]
async fn connected_mcp(env: &Env) -> (HostConnection, Arc<FrontEnd>) {
    std::fs::write(
        env.project.path().join(".mcp.json"),
        serde_json::json!({
            "mcpServers": {
                "fs": {
                    "command": "sh",
                    "args": ["-c", MCP_SERVER_SCRIPT],
                    "timeout_ms": 10_000,
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    // The store is a file under this test's own home, so the machine's real
    // trust store is neither read nor written; `#[serial]` on the two tests
    // below keeps them from racing each other on the variable.
    std::env::set_var(
        "ATOMCODE_MCP_TRUST_STORE",
        env._home.path().join("mcp_trust.json"),
    );
    atomcode_capabilities::mcp::trust::trust_project(
        env.project.path(),
        atomcode_coding::config::product_dirs_from_env().user(),
    )
    .unwrap();

    started(env, SubagentPolicy::Disabled, None, Vec::new(), true).await
}

/// A minimal MCP server over stdio, one `echo` tool, as the script `sh -c` runs.
///
/// A script rather than capabilities' test binary — cargo only builds that for
/// that crate's tests — and inline rather than a file of its own, so a test that
/// spawns it has nothing to clean up.
#[cfg(unix)]
const MCP_SERVER_SCRIPT: &str = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fs","version":"0"}}}\n' "$id" ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"echo back","inputSchema":{"type":"object","properties":{"message":{"type":"string"}},"required":["message"]}}]}}\n' "$id" ;;
    *'"method":"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"echo:from-server"}]}}\n' "$id" ;;
    *'"id":'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
  esac
done"#;

/// The tools `McpTools` says this server has on the model, once they are there.
///
/// The runtime is up before its servers are: `CodingRuntime::start` returns with
/// the connection still in flight, and a server's tools are published when it
/// lands. So this waits rather than reads, and fails on the test's own terms
/// instead of on a bare timeout.
#[cfg(unix)]
async fn tools_on_the_model(
    connection: &HostConnection,
    session: &str,
    server: &str,
) -> Vec<String> {
    // 15s: longer than the connect timeout the file sets (10s), so a slow but
    // healthy connect is not outrun by this wait, and short enough that a broken
    // one fails inside the default 30s slow-test threshold.
    for _ in 0..150 {
        let listed = connection
            .control
            .call(HostCommand::McpTools {
                session: session.into(),
                server: server.into(),
            })
            .await;
        if let Ok(HostReply::McpTools { tools }) = listed {
            if !tools.is_empty() {
                return tools;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("`{server}` never put a tool on the model");
}

async fn started(
    env: &Env,
    subagents: SubagentPolicy,
    config: Option<Arc<dyn atomcode::host::HostConfig>>,
    skill_dirs: Vec<std::path::PathBuf>,
    mcp: bool,
) -> (HostConnection, Arc<FrontEnd>) {
    started_with_vision(env, subagents, config, skill_dirs, mcp, None).await
}

async fn started_with_vision(
    env: &Env,
    subagents: SubagentPolicy,
    config: Option<Arc<dyn HostConfig>>,
    skill_dirs: Vec<std::path::PathBuf>,
    mcp: bool,
    image_preprocessor: Option<Arc<dyn atomcode_coding::runtime::ImagePreprocessor>>,
) -> (HostConnection, Arc<FrontEnd>) {
    // The configuration source goes to `connect`, not onto the front end: the
    // front end no longer carries it (2026-09-18, the adapter moved here).
    let (start, front_end) = scripted_start(env, subagents, skill_dirs, mcp, image_preprocessor);
    let agent = start.agent.clone();
    let runtime = CodingRuntime::start(start)
        .await
        .expect("the runtime starts");
    (
        connect(runtime, front_end.clone(), agent, config).expect("connects once"),
        front_end,
    )
}

fn scripted_start(
    env: &Env,
    subagents: SubagentPolicy,
    skill_dirs: Vec<std::path::PathBuf>,
    mcp: bool,
    image_preprocessor: Option<Arc<dyn atomcode_coding::runtime::ImagePreprocessor>>,
) -> (CodingRuntimeStart, Arc<FrontEnd>) {
    let front_end = FrontEnd::new();
    let mut agent = CodingAgentConfig::new(
        "key",
        "https://example.test/v1",
        "scripted",
        env.project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    agent.interactive = true;
    let start = CodingRuntimeStart {
        agent,
        prepare: PrepareOptions {
            prompt_overrides: Default::default(),
            request_user_input: true,
            session: SessionMode::Fresh,
            tools: true,
            read_only: false,
            skill_dirs: Some(skill_dirs),
            plugin_skill_dirs: Vec::new(),
            mcp,
            mcp_paused: false,
            extra_mcp_servers: Vec::new(),
            mcp_user_config: None,
            mcp_tokens: None,
            external_subagents: Vec::new(),
            memory: false,
            web: false,
            review: false,
            subagents,
            grants: None,
            rate_limit_source: None,
            front_end: Some(front_end.clone()),
            restrict_undecided_projects: false,
            review_delegate: None,
            host_plugins: Default::default(),
            identity: Default::default(),
        },
        provider_factory: Arc::new(Factory(env.script.clone())),
        plugin_hooks: Arc::new(StaticPluginHookSource::default()),
        image_preprocessor,
    };
    (start, front_end)
}

fn message(text: &str) -> AgentCommand {
    AgentCommand::SendMessage {
        text: text.into(),
        images: Vec::new(),
    }
}

/// 一条消息,带着驱动器自己给它的回执 —— 终端上 `AgentClient::send_with`
/// 就是这个形状(`crates/atomcode-tui/src/plugin.rs:338-366`)。
fn tagged(id: &str, text: &str) -> AgentCommand {
    AgentCommand::Tagged {
        id: id.to_string(),
        command: Box::new(message(text)),
    }
}

fn subscribe(session: &str) -> AgentCommand {
    AgentCommand::Subscribe {
        session: session.into(),
        from: 0,
    }
}

async fn through_turn(connection: &mut HostConnection) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), connection.events.recv()).await {
            Ok(Some(event)) => {
                let done = matches!(event, AgentEvent::TurnComplete { .. });
                seen.push(event);
                if done {
                    return seen;
                }
            }
            other => panic!("no end of turn: {other:?}; saw {seen:#?}"),
        }
    }
}

async fn quiet(connection: &mut HostConnection) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(400), connection.events.recv()).await
    {
        seen.push(event);
    }
    seen
}

fn user_messages(events: &[AgentEvent], session: &str) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Fact(c) if c.session == session => match &c.event {
                SessionEvent::UserMessage { text, .. } => Some(text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Events until `done`, or give up naming what came.
async fn until(
    connection: &mut HostConnection,
    done: impl Fn(&AgentEvent) -> bool,
) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), connection.events.recv()).await {
            Ok(Some(event)) => {
                let last = done(&event);
                seen.push(event);
                if last {
                    return seen;
                }
            }
            other => panic!("gave up: {other:?}; saw {seen:#?}"),
        }
    }
}

/// The product's front end reaches the team the way the harness's own pump
/// does (`docs/adr/0021` §9–10, `docs/adr/0023` §4, §5, §8): a message
/// addressed to a member is the person's and runs its turn, the catalog's
/// `stop` stops it, and its log can still be read by its session id after.
#[tokio::test]
async fn a_front_end_talks_to_a_member_stops_it_and_reads_it_after() {
    let env = env();
    let mut connection = connected_with(&env, SubagentPolicy::Enabled).await;
    let lead = connection.session.clone();
    let scout = format!("{lead}/scout");
    connection.commands.send(subscribe(&lead)).unwrap();
    connection
        .commands
        .send(message("delegate a team"))
        .unwrap();
    until(
        &mut connection,
        |e| matches!(e, AgentEvent::AgentAdded { description } if description.session == scout),
    )
    .await;
    quiet(&mut connection).await;

    connection
        .commands
        .send(AgentCommand::To {
            session: scout.clone(),
            command: Box::new(AgentCommand::Tagged {
                id: "to-scout".into(),
                command: Box::new(message("and look again")),
            }),
        })
        .unwrap();
    until(&mut connection, |e| {
        matches!(e, AgentEvent::Accepted { command, turn: Some(_), .. } if command == "to-scout")
    })
    .await;
    connection.commands.send(subscribe(&scout)).unwrap();
    let seen = until(&mut connection, |e| {
        matches!(e, AgentEvent::Fact(c) if c.session == scout
            && matches!(&c.event, SessionEvent::UserMessage { text, .. } if text == "and look again"))
    })
    .await;
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Described { description } if description.session == scout
                && description.commands.iter().any(|c| c.name == "stop")
        )),
        "a member offers `stop`: {seen:#?}"
    );
    quiet(&mut connection).await;

    connection
        .commands
        .send(AgentCommand::Invoke {
            id: "stop".into(),
            session: scout.clone(),
            name: "stop".into(),
            args: String::new(),
            images: Vec::new(),
        })
        .unwrap();
    until(&mut connection, |e| {
        matches!(e, AgentEvent::Invoked { id, output, .. } if id == "stop" && output == "Stopped `scout`")
    })
    .await;
    quiet(&mut connection).await;

    connection
        .commands
        .send(AgentCommand::Unsubscribe {
            session: scout.clone(),
        })
        .unwrap();
    connection.commands.send(subscribe(&scout)).unwrap();
    let kept = until(&mut connection, |e| {
        matches!(e, AgentEvent::Fact(c) if c.session == scout && matches!(c.event, SessionEvent::Stopped { .. }))
    })
    .await;
    assert_eq!(
        user_messages(&kept, &scout),
        vec!["and look again".to_string()],
        "the whole of it, from its kept log"
    );
}

#[tokio::test]
async fn a_front_end_hears_the_turn_and_the_facts_of_the_session_the_runtime_runs() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    assert!(!session.is_empty(), "the runtime's session is named");

    connection.commands.send(subscribe(&session)).unwrap();
    connection.commands.send(message("hello")).unwrap();
    let events = through_turn(&mut connection).await;
    let events = [events, quiet(&mut connection).await].concat();

    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Described { description } if description.session == session
        )),
        "{events:#?}"
    );
    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::TurnStarted { .. })));
    assert_eq!(user_messages(&events, &session), vec!["hello".to_string()]);
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Fact(c) if matches!(&c.event, SessionEvent::AssistantMessage { text, .. } if text == "answer 1")
        )),
        "{events:#?}"
    );
}

/// 一个回合以提问结束之后,宿主把「接下来也许会说什么」告诉屏幕。
///
/// 钉的是**宿主那一段**:运行时一直在采这一次样(交互式启动就开着),而此前
/// 它掉在 `translate` 的 `_ => None` 里 —— 每个回合白采一次,没有任何一处
/// 说它没生效。屏幕那一侧怎么画、按哪个键收下,由 `tui` 的 e2e 钉;两边都要
/// 有,因为屏幕那条用的是假宿主,它看不见这一段在不在。
#[tokio::test]
async fn a_finished_turn_offers_what_might_be_said_next() {
    let env = env();
    let mut agent = CodingAgentConfig::new(
        "key",
        "https://example.test/v1",
        "scripted",
        env.project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    agent.interactive = true;
    // 交互式启动时 `main.rs` 打开的就是这个;headless 关着,因为没人在看。
    agent.next_prompt_suggestions = true;
    let front_end = FrontEnd::new();
    let start = CodingRuntimeStart {
        agent: agent.clone(),
        prepare: PrepareOptions {
            prompt_overrides: Default::default(),
            request_user_input: true,
            session: SessionMode::Fresh,
            tools: true,
            read_only: false,
            skill_dirs: Some(Vec::new()),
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
            subagents: SubagentPolicy::Disabled,
            grants: None,
            rate_limit_source: None,
            front_end: Some(front_end.clone()),
            restrict_undecided_projects: false,
            review_delegate: None,
            host_plugins: Default::default(),
            identity: Default::default(),
        },
        provider_factory: Arc::new(Factory(env.script.clone())),
        plugin_hooks: Arc::new(StaticPluginHookSource::default()),
        image_preprocessor: None,
    };
    let runtime = CodingRuntime::start(start)
        .await
        .expect("the runtime starts");
    let mut connection = connect(runtime, front_end, agent, None).expect("connects once");
    let session = connection.session.clone();
    let mut watching = connection.control.subscribe();
    connection.commands.send(subscribe(&session)).unwrap();
    let _ = quiet(&mut connection).await;
    connection.commands.send(message("修一下登录")).unwrap();
    through_turn(&mut connection).await;

    let offered = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match watching.recv().await {
                Some(HostEvent::Suggested { session, text }) => return (session, text),
                Some(_) => continue,
                None => panic!("the host stopped talking"),
            }
        }
    })
    .await
    .expect("a finished turn never offered anything");

    assert_eq!(offered.1, "接着把登录那条补上");
    assert_eq!(
        offered.0, session,
        "一个会话里采到的建议不许挂在另一个会话上"
    );
}

/// 问系统提示词,答的是这个会话真正跑着的那一份。
///
/// 屏幕那一侧只知道「我问了、宿主答了」—— 一个假宿主照样能让那条判据全绿。
/// 真正会断的是这一段:运行时得去它自己那棵树上把各行写的那几段渲染出来。
/// 而这条反过来也钉住了默认不带:一份几千字的东西不该跟着每一次状态刷新走。
#[tokio::test]
async fn the_system_prompt_comes_back_only_when_it_was_asked_for() {
    let env = env();
    let connection = connected(&env).await;
    let session = connection.session.clone();

    let asked = connection
        .control
        .call(HostCommand::Context {
            session: session.clone(),
            prompt: true,
        })
        .await;
    let Ok(HostReply::Context { system_prompt, .. }) = asked else {
        panic!("{asked:?}");
    };
    let prompt = system_prompt.expect("asked for the prompt and got none");
    assert!(
        !prompt.trim().is_empty(),
        "空的提示词说明渲染的是别的东西:{prompt:?}"
    );

    let plain = connection
        .control
        .call(HostCommand::Context {
            session,
            prompt: false,
        })
        .await;
    let Ok(HostReply::Context { system_prompt, .. }) = plain else {
        panic!("{plain:?}");
    };
    assert_eq!(system_prompt, None, "没问就不该带上");
}

#[tokio::test]
async fn a_new_session_is_a_session_change_and_the_rebuilt_app_feeds_the_same_channel() {
    let env = env();
    let mut connection = connected(&env).await;
    let first = connection.session.clone();
    let mut watching = connection.control.subscribe();
    connection.commands.send(message("first words")).unwrap();
    through_turn(&mut connection).await;

    let reply = connection
        .control
        .call(HostCommand::NewSession {
            session: first.clone(),
        })
        .await;
    let Ok(HostReply::SessionChanged { session: second }) = reply else {
        panic!("{reply:?}");
    };
    assert_ne!(second, first);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), watching.recv())
            .await
            .unwrap(),
        Some(HostEvent::SessionChanged {
            session: second.clone(),
            previous: Some(first.clone()),
        })
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::NewSession {
                session: first.clone()
            })
            .await,
        Err(HostError::NotFound),
        "a command for the replaced session names nothing live"
    );

    let _ = quiet(&mut connection).await;
    connection.commands.send(subscribe(&second)).unwrap();
    connection.commands.send(message("second words")).unwrap();
    let events = through_turn(&mut connection).await;
    let events = [events, quiet(&mut connection).await].concat();
    assert_eq!(
        user_messages(&events, &second),
        vec!["second words".to_string()],
        "the App built for the new session feeds the channel the front end holds: {events:#?}"
    );
}

#[tokio::test]
async fn resume_distinguishes_an_empty_session_from_a_missing_one() {
    use atomcode_capabilities::session::{SessionManager, SessionMeta};
    use atomcode_kernel::session::SessionHeader;
    let env = env();
    let mut connection = connected(&env).await;
    let source = connection.session.clone();
    let manager = SessionManager::for_project(
        env.project.path(),
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let target = "empty-resume-target";
    let lease = manager.acquire_lease(target).unwrap();
    let mut meta = SessionMeta::new(target, env.project.path().to_string_lossy().as_ref(), 1);
    meta.owner = atomcode_capabilities::session::manager::StorageOwner::Native;
    manager
        .create_event_session(&lease, &SessionHeader::new(target), &meta)
        .unwrap();
    drop(lease);
    for (target, empty) in [(target, true), ("missing-resume-target", false)] {
        let result = connection
            .control
            .call(HostCommand::Resume {
                session: source.clone(),
                target: target.into(),
            })
            .await;
        if empty {
            assert!(
                matches!(result, Err(HostError::Failed { message }) if message.contains("no messages"))
            );
        } else {
            assert_eq!(result, Err(HostError::NotFound));
        }
    }
    connection.commands.send(subscribe(&source)).unwrap();
    connection
        .commands
        .send(message("still on the original session"))
        .unwrap();
    let events = through_turn(&mut connection).await;
    assert_eq!(
        user_messages(&events, &source),
        vec!["still on the original session"]
    );
}

/// #1851: a first turn cut off by a crash (killed process, power loss) never
/// commits, so the index still counts no message — but the log holds the
/// turn. The session is listed, resumes, and shows what was said.
#[tokio::test]
async fn a_session_whose_first_turn_was_cut_off_is_listed_and_resumed() {
    use atomcode_capabilities::session::{SessionManager, SessionMeta};
    use atomcode_kernel::session::{LoggedEvent, SessionEvent, SessionHeader};
    let env = env();
    let mut connection = connected(&env).await;
    let source = connection.session.clone();
    let manager = SessionManager::for_project(
        env.project.path(),
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let target = "cut-off-first-turn";
    let lease = manager.acquire_lease(target).unwrap();
    let mut meta = SessionMeta::new(target, env.project.path().to_string_lossy().as_ref(), 1);
    meta.owner = atomcode_capabilities::session::manager::StorageOwner::Native;
    manager
        .create_event_session(&lease, &SessionHeader::new(target), &meta)
        .unwrap();
    let logged = |seq, event| LoggedEvent { seq, at: 0, event };
    manager
        .append_events(
            &lease,
            &[
                logged(1, SessionEvent::TurnStart { turn: 1 }),
                logged(
                    2,
                    SessionEvent::UserMessage {
                        turn: 1,
                        text: "remember mango".into(),
                        images: vec![],
                    },
                ),
                logged(
                    3,
                    SessionEvent::AssistantMessage {
                        turn: 1,
                        round: 1,
                        text: "noted, reading the files".into(),
                        reasoning: String::new(),
                        tool_calls: vec![],
                        reasoning_blocks: vec![],
                        meta: None,
                    },
                ),
            ],
        )
        .unwrap();
    drop(lease);
    assert_eq!(manager.read_meta(target).unwrap().message_count, 0);

    let Ok(HostReply::Sessions { sessions, .. }) = connection
        .control
        .call(HostCommand::ListSessions { working_dir: None })
        .await
    else {
        panic!("a listing");
    };
    assert!(
        sessions.iter().any(|s| s.id == target),
        "{target} is listed: {sessions:#?}"
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::Resume {
                session: source,
                target: target.into(),
            })
            .await,
        Ok(HostReply::SessionChanged {
            session: target.into()
        })
    );
    let _ = quiet(&mut connection).await;
    connection
        .commands
        .send(subscribe(&target.to_string()))
        .unwrap();
    let history = quiet(&mut connection).await;
    assert_eq!(
        user_messages(&history, &target.to_string()),
        vec!["remember mango".to_string()],
        "{history:#?}"
    );
}

#[tokio::test]
async fn an_empty_project_listing_explains_other_history_and_local_scan_issues() {
    use atomcode_capabilities::session::SessionManager;
    let env = env();
    let mut connection = connected(&env).await;
    connection
        .commands
        .send(message("stored elsewhere"))
        .unwrap();
    through_turn(&mut connection).await;
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let project = tempfile::tempdir().unwrap();
    let here = SessionManager::for_project(project.path(), &dirs);
    let elsewhere = SessionManager::for_project(env.project.path(), &dirs);
    std::fs::write(elsewhere.root().join("foreign.index"), b"{").unwrap();
    std::fs::create_dir_all(here.root()).unwrap();
    let bad_index = here.root().join("broken.index");
    for local_issue in [false, true] {
        if local_issue {
            std::fs::write(&bad_index, b"{").unwrap();
        }
        let Ok(HostReply::Sessions { sessions, hints }) = connection
            .control
            .call(HostCommand::ListSessions {
                working_dir: Some(project.path().display().to_string()),
            })
            .await
        else {
            panic!("expected a listing")
        };
        assert!(sessions.is_empty());
        assert!(hints.other_projects_have_history);
        assert_eq!(
            hints.scan_issue_path,
            local_issue.then(|| bad_index.display().to_string())
        );
    }
}

#[tokio::test]
async fn terminal_and_web_can_claim_a_recovered_draft_only_once() {
    use atomcode_coding::{CodingRuntimeEvent, QueuedAction};
    use atomcode_daemon::live_hub::{LiveViewEvent, LiveViewHub};

    let env = env();
    let mut first = connected(&env).await;
    let session = first.session.clone();
    first.commands.send(message("first")).unwrap();
    through_turn(&mut first).await;
    first
        .control
        .call(HostCommand::NewSession {
            session: session.clone(),
        })
        .await
        .unwrap();
    // Simulate a checkpoint left by a previous process. The crash tests in
    // runtime_criteria cover how it gets written.
    let manager = atomcode_capabilities::session::SessionManager::for_project(
        env.project.path(),
        &atomcode_coding::config::product_dirs_from_env(),
    );
    {
        let lease = manager.acquire_lease(&session).unwrap();
        manager
            .write_queued_inputs(
                &lease,
                &serde_json::json!({
                    "version": 1, "session_id": session,
                    "items": [{"receipt": "web-1", "input": {"text": "send once", "images": []}}]
                }),
            )
            .unwrap();
    }
    let (mut start, front) =
        scripted_start(&env, SubagentPolicy::Disabled, Vec::new(), false, None);
    start.prepare.session = SessionMode::Resume(session.clone());
    let config = start.agent.clone();
    let rt = CodingRuntime::start(start).await.unwrap();
    let hub = LiveViewHub::new();
    hub.bind_live_view(
        rt.handle.live_view().unwrap(),
        "mock".into(),
        "mock".into(),
        Arc::new(rt.handle.clone()),
    )
    .unwrap();
    let (mut terminal, _) = atomcode::background::connect(
        rt,
        front,
        config,
        None,
        Arc::new(|_| Box::pin(async { Err("unexpected spawn".into()) })),
    )
    .unwrap();
    terminal.commands.send(subscribe(&session)).unwrap();
    // A terminal can attach after the two event pumps have finished seeding.
    let mut watching = terminal.control.subscribe();
    let HostEvent::QueueChanged {
        items, session: id, ..
    } = watching
        .try_recv()
        .expect("an immediate seed for late subscribers")
    else {
        panic!("expected a queue snapshot");
    };
    assert_eq!(id, session);
    assert_eq!(items.len(), 1);
    assert!(items[0].recovered);
    let receipt = items[0].receipt.clone();
    let browser = hub.join().unwrap();
    assert!(browser.replay.iter().any(|o| matches!(&o.event,
        LiveViewEvent::Runtime(CodingRuntimeEvent::QueueChanged { items, .. })
            if items.len() == 1 && items[0].recovered && items[0].receipt == receipt
    )));
    let (tui, web) = tokio::join!(
        terminal.control.call(HostCommand::QueueDraft {
            session,
            receipt: receipt.clone(),
            discard: false
        }),
        hub.queued_action(receipt, QueuedAction::Steer)
    );
    match (tui, web.unwrap()) {
        (Ok(HostReply::Done), false) | (Err(HostError::Cancelled), true) => {}
        other => panic!("expected exactly one successful send: {other:?}"),
    }
    through_turn(&mut terminal).await;
    let requests = env.script.requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(
                |(_, messages)| user_texts_in(messages).last().map(String::as_str)
                    == Some("send once")
            )
            .count(),
        1
    );
}

#[tokio::test]
async fn a_stored_session_is_listed_and_resumed_with_its_history() {
    let env = env();
    let mut connection = connected(&env).await;
    let first = connection.session.clone();
    connection
        .commands
        .send(message("remember pineapple"))
        .unwrap();
    through_turn(&mut connection).await;

    let Ok(HostReply::Sessions { sessions, .. }) = connection
        .control
        .call(HostCommand::ListSessions { working_dir: None })
        .await
    else {
        panic!("a listing");
    };
    assert!(
        sessions.iter().any(|s| s.id == first),
        "{first} is listed: {sessions:#?}"
    );

    let Ok(HostReply::SessionChanged { session: second }) = connection
        .control
        .call(HostCommand::NewSession {
            session: first.clone(),
        })
        .await
    else {
        panic!("a new session");
    };
    assert_eq!(
        connection
            .control
            .call(HostCommand::Resume {
                session: second.clone(),
                target: "no-such-session".into(),
            })
            .await,
        Err(HostError::NotFound)
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::Resume {
                session: second,
                target: first.clone(),
            })
            .await,
        Ok(HostReply::SessionChanged {
            session: first.clone()
        })
    );
    let _ = quiet(&mut connection).await;
    connection.commands.send(subscribe(&first)).unwrap();
    let history = quiet(&mut connection).await;
    assert_eq!(
        user_messages(&history, &first),
        vec!["remember pineapple".to_string()],
        "{history:#?}"
    );
}

/// A `task` child whose turn ended is not kept: its report is in the lead's
/// conversation. One cut off with its process is, and stays readable.
#[tokio::test]
async fn a_resumed_lead_lists_and_replays_only_the_task_that_was_cut_off() {
    let env = env();
    let mut connection = connected_with(&env, SubagentPolicy::Enabled).await;
    let lead = connection.session.clone();
    connection
        .control
        .call(HostCommand::SetMode {
            session: lead.clone(),
            mode: atomcode_host_api::Mode::Auto,
        })
        .await
        .unwrap();
    connection.commands.send(subscribe(&lead)).unwrap();
    connection
        .commands
        .send(message("delegate one task"))
        .unwrap();
    through_turn(&mut connection).await;
    let cut_off = a_task_cut_off_under(&env, &lead);

    let Ok(HostReply::SessionChanged { session: fresh }) = connection
        .control
        .call(HostCommand::NewSession {
            session: lead.clone(),
        })
        .await
    else {
        panic!("a new session");
    };
    assert_eq!(
        connection
            .control
            .call(HostCommand::ListTaskSessions {
                session: lead.clone()
            })
            .await,
        Err(HostError::NotFound)
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::ListTaskSessions {
                session: fresh.clone()
            })
            .await,
        Ok(HostReply::TaskSessions {
            sessions: Vec::new()
        })
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::Resume {
                session: fresh,
                target: lead.clone()
            })
            .await,
        Ok(HostReply::SessionChanged {
            session: lead.clone()
        })
    );

    let reply = connection
        .control
        .call(HostCommand::ListTaskSessions { session: lead })
        .await;
    let Ok(HostReply::TaskSessions { sessions }) = reply else {
        panic!("retained tasks: {reply:?}");
    };
    let [task] = sessions.as_slice() else {
        panic!("retained tasks: {sessions:?}");
    };
    assert_eq!(
        (&task.id, task.label.as_deref()),
        (&cut_off, Some("Audit lexer"))
    );
    connection.commands.send(subscribe(&task.id)).unwrap();
    let history = until(&mut connection, |event| {
        matches!(event, AgentEvent::Fact(fact) if fact.session == task.id
            && matches!(fact.event, SessionEvent::UserMessage { .. }))
    })
    .await;
    assert_eq!(
        user_messages(&history, &task.id),
        ["Read the lexer and report."]
    );
}

/// What a process that died during a delegated task leaves in the store: the
/// child's log, begun and with no end of its turn.
fn a_task_cut_off_under(env: &Env, lead: &str) -> String {
    use atomcode_capabilities::session::{SessionManager, SessionMeta, StorageOwner};
    use atomcode_kernel::session::{LoggedEvent, SessionHeader};
    let store = SessionManager::for_project(
        env.project.path(),
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let id = "sub-cut-off";
    let lease = store.acquire_lease(id).unwrap();
    let mut header = SessionHeader::new(id);
    header.parent = Some(lead.to_string());
    header.label = Some("Audit lexer".into());
    let mut meta = SessionMeta::new(id, store.read_meta(lead).unwrap().working_dir, 1);
    meta.owner = StorageOwner::Native;
    meta.parent = header.parent.clone();
    store.create_event_session(&lease, &header, &meta).unwrap();
    let events = [
        SessionEvent::TurnStart { turn: 1 },
        SessionEvent::UserMessage {
            turn: 1,
            text: "Read the lexer and report.".into(),
            images: Vec::new(),
        },
    ];
    let logged: Vec<_> = (1..)
        .zip(events)
        .map(|(seq, event)| LoggedEvent { seq, at: 1, event })
        .collect();
    store.append_events(&lease, &logged).unwrap();
    id.to_string()
}

/// Interactive `/resume` must not strand a person merely because another
/// window owns the selected conversation. Keep that owner's lease intact and
/// switch this runtime to a committed native fork, matching atomcode-tuix and
/// CLI `--continue`.
#[tokio::test]
async fn a_busy_session_is_resumed_as_an_announced_fork() {
    let env = env();
    let mut owner = connected(&env).await;
    let source = owner.session.clone();
    owner.commands.send(message("remember pineapple")).unwrap();
    through_turn(&mut owner).await;

    let second = connected(&env).await;
    let previous = second.session.clone();
    let mut watching = second.control.subscribe();
    let Ok(HostReply::DoneWithNote { note }) = second
        .control
        .call(HostCommand::Resume {
            session: previous.clone(),
            target: source.clone(),
        })
        .await
    else {
        panic!("a busy resume creates an announced fork");
    };
    let changed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match watching.recv().await {
                Some(HostEvent::SessionChanged {
                    session,
                    previous: Some(was),
                }) if was == previous => return session,
                Some(_) => continue,
                None => panic!("the host stopped talking"),
            }
        }
    })
    .await
    .expect("the fork switch is announced");

    assert_ne!(changed, source);
    assert!(note.contains(&source), "{note}");
    assert!(note.contains(&changed), "{note}");

    let scan = atomcode_capabilities::session::SessionManager::scan_all(
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let fork = scan
        .entries
        .iter()
        .find(|entry| entry.id == changed)
        .expect("the fork is in the catalog");
    assert_eq!(fork.fork_root_id.as_deref(), Some(source.as_str()));

    // The first connection still owns and can use the original session.
    owner.commands.send(message("still here")).unwrap();
    through_turn(&mut owner).await;
}

/// A resumed session holds every fact it committed, in order and under the same
/// numbers — a question the person answered, the title, a compaction asked
/// for, the turns around them — chunks aside, which are not kept
/// (`docs/adr/0024`: resume is lossless).
#[tokio::test]
async fn a_resumed_session_holds_every_fact_it_committed() {
    let env = env();
    let mut connection = connected(&env).await;
    let first = connection.session.clone();
    let facts = |events: &[AgentEvent], session: &str| -> Vec<(u64, String)> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Fact(c) if c.session == session => Some(c),
                _ => None,
            })
            .filter(|c| !matches!(c.event, SessionEvent::AssistantChunk { .. }))
            .map(|c| {
                let kind = serde_json::to_value(&c.event).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_string();
                (c.seq, kind)
            })
            .collect()
    };

    connection.commands.send(message("ask me")).unwrap();
    let id = loop {
        match tokio::time::timeout(Duration::from_secs(10), connection.events.recv()).await {
            Ok(Some(AgentEvent::Request { id, .. })) => break id,
            Ok(Some(_)) => continue,
            other => panic!("no question: {other:?}"),
        }
    };
    connection
        .commands
        .send(AgentCommand::Respond {
            id,
            value: serde_json::json!({ "declined": false, "selected": ["pistachio"] }),
        })
        .unwrap();
    through_turn(&mut connection).await;
    connection.commands.send(message("hello")).unwrap();
    through_turn(&mut connection).await;
    connection
        .commands
        .send(AgentCommand::Compact { focus: None })
        .unwrap();
    let _ = quiet(&mut connection).await;

    connection.commands.send(subscribe(&first)).unwrap();
    let before = facts(&quiet(&mut connection).await, &first);
    for kind in ["tool_result_logged", "titled", "turn_end"] {
        assert!(
            before.iter().any(|(_, k)| k == kind),
            "`{kind}` is among the facts: {before:?}"
        );
    }

    let Ok(HostReply::SessionChanged { session: second }) = connection
        .control
        .call(HostCommand::NewSession {
            session: first.clone(),
        })
        .await
    else {
        panic!("a new session");
    };
    assert_eq!(
        connection
            .control
            .call(HostCommand::Resume {
                session: second,
                target: first.clone(),
            })
            .await,
        Ok(HostReply::SessionChanged {
            session: first.clone()
        })
    );
    let _ = quiet(&mut connection).await;
    connection.commands.send(subscribe(&first)).unwrap();
    let after = facts(&quiet(&mut connection).await, &first);
    assert_eq!(after, before);
}

/// A session a newer build last wrote is listed and marked, and a resume of it
/// is refused before its log is opened; the others resume as ever
/// (`docs/adr/0024` §16).
#[tokio::test]
async fn a_session_a_newer_build_wrote_is_listed_and_refused() {
    let env = env();
    let mut connection = connected(&env).await;
    let first = connection.session.clone();
    connection
        .commands
        .send(message("remember pineapple"))
        .unwrap();
    through_turn(&mut connection).await;
    let Ok(HostReply::SessionChanged { session: second }) = connection
        .control
        .call(HostCommand::NewSession {
            session: first.clone(),
        })
        .await
    else {
        panic!("a new session");
    };
    connection.commands.send(message("remember plum")).unwrap();
    through_turn(&mut connection).await;
    let Ok(HostReply::SessionChanged { session: third }) = connection
        .control
        .call(HostCommand::NewSession {
            session: second.clone(),
        })
        .await
    else {
        panic!("a third session");
    };

    atomcode_capabilities::session::SessionManager::for_project(
        env.project.path(),
        &atomcode_coding::config::product_dirs_from_env(),
    )
    .update_meta(&first, |meta| {
        meta.format_version = atomcode_kernel::session::SESSION_FORMAT_VERSION + 1;
    })
    .unwrap();

    let Ok(HostReply::Sessions { sessions, .. }) = connection
        .control
        .call(HostCommand::ListSessions { working_dir: None })
        .await
    else {
        panic!("a listing");
    };
    let marked = |id: &str| {
        sessions
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("{id} is listed: {sessions:#?}"))
            .needs_newer_version
    };
    assert!(marked(&first));
    assert!(!marked(&second));

    assert!(matches!(
        connection
            .control
            .call(HostCommand::Resume {
                session: third.clone(),
                target: first.clone(),
            })
            .await,
        Err(HostError::Failed { .. })
    ));
    assert_eq!(
        connection
            .control
            .call(HostCommand::Resume {
                session: third,
                target: second.clone(),
            })
            .await,
        Ok(HostReply::SessionChanged { session: second })
    );
}

#[tokio::test]
async fn a_question_reaches_the_front_end_and_its_answer_goes_back() {
    let env = env();
    let mut connection = connected(&env).await;
    connection.commands.send(message("ask me")).unwrap();
    let (id, kind) = loop {
        match tokio::time::timeout(Duration::from_secs(10), connection.events.recv()).await {
            Ok(Some(AgentEvent::Request { id, kind, .. })) => break (id, kind),
            Ok(Some(_)) => continue,
            other => panic!("no question: {other:?}"),
        }
    };
    assert_eq!(kind, "request_user_input");
    connection
        .commands
        .send(AgentCommand::Respond {
            id,
            value: serde_json::json!({ "declined": false, "selected": ["pistachio"] }),
        })
        .unwrap();
    let events = through_turn(&mut connection).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::TextDelta(t) if t.contains("pistachio"))),
        "the answer reached the model: {events:#?}"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn reasoning_changes_reach_the_config_owner_and_report_write_failures() {
    struct Source {
        fail: bool,
        efforts: Mutex<Vec<Option<ReasoningEffort>>>,
        thinking: Mutex<Vec<bool>>,
        revision: AtomicUsize,
    }
    impl Source {
        fn save(&self) -> Result<Option<ConfigFingerprintChange>, String> {
            if self.fail {
                return Err("WRITE-FAILED".into());
            }
            let before = self.revision.fetch_add(1, Ordering::Relaxed);
            Ok(Some(ConfigFingerprintChange {
                before: before.to_string(),
                after: (before + 1).to_string(),
            }))
        }
    }
    impl HostConfig for Source {
        fn for_model(&self, _: &str) -> Result<CodingAgentConfig, String> {
            Err("unused".into())
        }
        fn current(&self) -> Result<CodingAgentConfig, String> {
            Err("FULL-RELOAD".into())
        }
        fn fingerprint(&self) -> Option<String> {
            Some(self.revision.load(Ordering::Relaxed).to_string())
        }
        fn set_reasoning_effort(
            &self,
            selection: &str,
            effort: Option<ReasoningEffort>,
        ) -> Result<Option<ConfigFingerprintChange>, String> {
            assert_eq!(selection, "scripted");
            self.efforts.lock().unwrap().push(effort);
            self.save()
        }
        fn set_thinking_enabled(
            &self,
            selection: &str,
            on: bool,
        ) -> Result<Option<ConfigFingerprintChange>, String> {
            assert_eq!(selection, "scripted");
            self.thinking.lock().unwrap().push(on);
            self.save()
        }
    }
    for fail in [false, true] {
        let env = env();
        let source = Arc::new(Source {
            fail,
            efforts: Mutex::new(Vec::new()),
            thinking: Mutex::new(Vec::new()),
            revision: AtomicUsize::new(0),
        });
        let (mut connection, _) = started(
            &env,
            SubagentPolicy::default(),
            Some(source.clone()),
            Vec::new(),
            false,
        )
        .await;
        let session = connection.session.clone();
        for level in [Some(ReasoningEffort::High), None] {
            let reply = connection
                .control
                .call(HostCommand::SetReasoningEffort {
                    session: session.clone(),
                    level,
                })
                .await
                .unwrap();
            assert_eq!(
                matches!(reply, HostReply::DoneWithNote { ref note } if note.contains("WRITE-FAILED")),
                fail
            );
        }
        for on in [true, false] {
            let reply = connection
                .control
                .call(HostCommand::SetThinking {
                    session: session.clone(),
                    on,
                })
                .await
                .unwrap();
            assert_eq!(
                matches!(reply, HostReply::DoneWithNote { ref note } if note.contains("WRITE-FAILED")),
                fail
            );
        }
        assert_eq!(
            *source.efforts.lock().unwrap(),
            [Some(ReasoningEffort::High), None]
        );
        assert_eq!(*source.thinking.lock().unwrap(), [true, false]);
        assert_eq!(
            connection
                .control
                .call(HostCommand::Reload {
                    session: session.clone()
                })
                .await,
            Ok(HostReply::Done),
            "our own settings writes must not cause a full reload"
        );
        source.revision.fetch_add(1, Ordering::Relaxed);
        connection
            .control
            .call(HostCommand::SetThinking {
                session: session.clone(),
                on: true,
            })
            .await
            .unwrap();
        assert_eq!(
            connection
                .control
                .call(HostCommand::Reload { session })
                .await,
            Err(HostError::Failed {
                message: "FULL-RELOAD".into()
            }),
            "saving a reasoning preference must not hide a preceding external change"
        );
        connection.commands.send(message("still works")).unwrap();
        through_turn(&mut connection).await;
    }
}

#[tokio::test]
async fn cost_follows_the_live_session_after_changing_directory() {
    let env = env();
    let mut connection = connected(&env).await;
    let other = tempfile::tempdir().unwrap();
    let changed = connection
        .control
        .call(HostCommand::ChangeDirectory {
            session: connection.session.clone(),
            directory: other.path().display().to_string(),
        })
        .await;
    let Ok(HostReply::SessionChanged { session }) = changed else {
        panic!("expected a new session in the other project: {changed:?}");
    };
    connection.commands.send(subscribe(&session)).unwrap();
    connection
        .commands
        .send(message("after changing project"))
        .unwrap();
    through_turn(&mut connection).await;
    let cost = connection.control.call(HostCommand::Cost { session }).await;
    assert!(matches!(cost, Ok(HostReply::Cost { .. })), "{cost:?}");
}

#[tokio::test]
async fn the_thinking_level_set_through_host_control_reaches_requests_and_is_described() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let _ = quiet(&mut connection).await;

    assert_eq!(
        connection
            .control
            .call(HostCommand::SetReasoningEffort {
                session: session.clone(),
                level: Some(ReasoningEffort::High),
            })
            .await,
        Ok(HostReply::Done)
    );
    let described = quiet(&mut connection).await;
    assert!(
        described.iter().any(|e| matches!(
            e,
            AgentEvent::Described { description }
                if description.reasoning_effort == Some(ReasoningEffort::High)
        )),
        "described again, with the level: {described:#?}"
    );

    connection.commands.send(message("think")).unwrap();
    through_turn(&mut connection).await;
    let options = env.script.options.lock().unwrap().clone();
    assert_eq!(
        options.last().and_then(|o| o.reasoning_effort),
        Some(ReasoningEffort::High)
    );
}

#[tokio::test]
async fn a_cancel_from_the_front_end_ends_the_running_turn() {
    let env = env();
    let mut connection = connected(&env).await;
    connection.commands.send(message("hang")).unwrap();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), connection.events.recv()).await {
            Ok(Some(AgentEvent::TurnStarted { .. })) => break,
            Ok(Some(_)) => continue,
            other => panic!("the turn never started: {other:?}"),
        }
    }
    connection.commands.send(AgentCommand::Cancel).unwrap();
    let ended = through_turn(&mut connection).await;
    assert!(
        matches!(ended.last(), Some(AgentEvent::TurnComplete { .. })),
        "{ended:#?}"
    );
}

#[tokio::test]
async fn a_compaction_asked_for_by_the_front_end_reports_back() {
    let env = env();
    let mut connection = connected(&env).await;
    connection.commands.send(message("hello")).unwrap();
    through_turn(&mut connection).await;

    connection
        .commands
        .send(AgentCommand::Tagged {
            id: "c".into(),
            command: Box::new(AgentCommand::Compact { focus: None }),
        })
        .unwrap();
    let mut seen = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), connection.events.recv()).await {
            Ok(Some(event)) => {
                let done = matches!(
                    event,
                    AgentEvent::Compacted { .. } | AgentEvent::CompactionFailed { .. }
                );
                seen.push(event);
                if done {
                    break;
                }
            }
            other => panic!("no compaction outcome: {other:?}; saw {seen:#?}"),
        }
    }
    assert!(
        seen.iter()
            .any(|e| matches!(e, AgentEvent::Accepted { command, .. } if command == "c")),
        "the command was taken: {seen:#?}"
    );
}

/// `docs/adr/0021` §8, one row at a time.
#[test]
fn runtime_errors_are_host_errors_by_the_table() {
    let cases: Vec<(RuntimeError, HostError)> = vec![
        (
            RuntimeError::Busy,
            HostError::Busy {
                reason: atomcode_i18n::screen::t(atomcode_i18n::screen::Msg::RuntimeBusy)
                    .into_owned(),
            },
        ),
        (RuntimeError::Cancelled, HostError::Cancelled),
        (
            RuntimeError::SessionInUse { id: "s".into() },
            HostError::SessionInUse { id: "s".into() },
        ),
        (RuntimeError::DeliveryFailed, HostError::Unavailable),
        (RuntimeError::Unavailable, HostError::Unavailable),
        (
            RuntimeError::ProviderUnavailable(ProviderUnavailableReason::AuthenticationRequired),
            HostError::ProviderUnavailable {
                reason: atomcode_host_api::ProviderUnavailableReason::AuthenticationRequired,
            },
        ),
        (
            RuntimeError::SnapshotUnavailable("gone".into()),
            HostError::NotFound,
        ),
        (
            RuntimeError::InvalidWorkingDirectory("nope".into()),
            HostError::InvalidWorkingDirectory {
                message: "nope".into(),
            },
        ),
        (
            RuntimeError::UndoOutOfRange {
                requested: 3,
                available: 1,
            },
            HostError::UndoOutOfRange {
                requested: 3,
                available: 1,
            },
        ),
        (
            RuntimeError::RewindPointUnavailable { turn_id: 7 },
            HostError::RewindPointNotFound { turn: 7 },
        ),
        (
            RuntimeError::CodeRewindUnavailable("no git".into()),
            HostError::CodeRewindUnavailable {
                message: "no git".into(),
            },
        ),
        (
            RuntimeError::RewindConfirmationExpired,
            HostError::RewindConfirmationExpired,
        ),
        (
            RuntimeError::RewindTakesOtherEdits {
                files: vec!["a.rs".into()],
                seen: "4f2a".into(),
            },
            HostError::RewindTakesOtherEdits {
                files: vec!["a.rs".into()],
                seen: "4f2a".into(),
            },
        ),
    ];
    for (runtime, host) in cases {
        assert_eq!(
            atomcode::host::refused(runtime.clone()),
            host,
            "{runtime:?}"
        );
    }
    assert!(matches!(
        atomcode::host::refused(RuntimeError::ReconfigureFailed("broke".into())),
        HostError::Failed { message } if message.contains("broke")
    ));
}

// ---- host control over the session ---------------------------------------

/// The last fact a subscriber has seen, from what came.
fn last_seen(events: &[AgentEvent], session: &str) -> u64 {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Fact(c) if c.session == session => Some(c.seq),
            _ => None,
        })
        .max()
        .unwrap_or(0)
}

fn system_text(messages: &[Message]) -> String {
    messages
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

fn user_texts_in(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == Role::User && !m.synthetic)
        .map(|m| m.text.clone())
        .collect()
}

/// An undo through host control takes the last prompt back and hands it over;
/// the next request does not show it. One based on a fact older than a turn
/// since is refused (`docs/adr/0021` §9, `docs/adr/0024` §17).
#[tokio::test]
async fn an_undo_through_host_control_hands_the_prompt_back_and_the_model_no_longer_sees_it() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    connection.commands.send(message("first thing")).unwrap();
    let seen = [
        through_turn(&mut connection).await,
        quiet(&mut connection).await,
    ]
    .concat();
    let before_second = last_seen(&seen, &session);
    // A numbered undo may already have picked a point when new input arrives.
    let Ok(HostReply::RewindPoints { points, .. }) = connection
        .control
        .call(HostCommand::RewindPoints {
            session: session.clone(),
        })
        .await
    else {
        panic!("no rewind points");
    };
    let selected = points[0].turn;
    connection.commands.send(message("second thing")).unwrap();
    let seen = [
        through_turn(&mut connection).await,
        quiet(&mut connection).await,
    ]
    .concat();
    let latest = last_seen(&seen, &session);

    for turn in [None, Some(selected)] {
        assert!(matches!(
            connection
                .control
                .call(HostCommand::Undo {
                    session: session.clone(),
                    turn,
                    based_on: before_second,
                })
                .await,
            Err(HostError::Stale { .. })
        ));
    }
    assert_eq!(
        connection
            .control
            .call(HostCommand::Undo {
                session: session.clone(),
                turn: None,
                based_on: latest,
            })
            .await,
        Ok(HostReply::Undone {
            prompt: Some("second thing".into()),
            restored_files: Vec::new(),
        })
    );
    let _ = quiet(&mut connection).await;
    connection.commands.send(message("third thing")).unwrap();
    through_turn(&mut connection).await;
    let (_, last) = env.script.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        user_texts_in(&last),
        vec!["first thing".to_string(), "third thing".to_string()]
    );
}

/// A turn stopped before the model answered can be taken back by its number —
/// what the screen does when Esc hands such a prompt back to the composer. The
/// turn is only the prompt and the interruption, and it must still be a point an
/// undo reaches; afterwards the model does not see the prompt, so resending it
/// does not ask the same thing twice.
#[tokio::test]
async fn a_turn_stopped_before_any_answer_can_be_undone_by_its_number() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    connection.commands.send(message("first thing")).unwrap();
    through_turn(&mut connection).await;
    let _ = quiet(&mut connection).await;

    // `hang` never answers: the stop lands before a word comes back.
    connection.commands.send(message("hang")).unwrap();
    let _ = until(&mut connection, |e| {
        matches!(e, AgentEvent::TurnStarted { .. })
    })
    .await;
    connection.commands.send(AgentCommand::Cancel).unwrap();
    let ended = until(&mut connection, |e| {
        matches!(e, AgentEvent::TurnComplete { .. })
    })
    .await;
    let seen = [ended, quiet(&mut connection).await].concat();
    // Named by the log, as the screen reads it: the host's `TurnComplete` does
    // not carry the turn.
    let turn = seen
        .iter()
        .find_map(|e| match e {
            AgentEvent::Fact(fact) => match fact.event {
                SessionEvent::TurnEnd { turn, .. } if fact.session == session => Some(turn),
                _ => None,
            },
            _ => None,
        })
        .expect("the stopped turn's end is in the log");
    let latest = last_seen(&seen, &session);

    assert_eq!(
        connection
            .control
            .call(HostCommand::Undo {
                session: session.clone(),
                turn: Some(turn),
                based_on: latest,
            })
            .await,
        Ok(HostReply::Undone {
            prompt: Some("hang".into()),
            restored_files: Vec::new(),
        })
    );
    let _ = quiet(&mut connection).await;
    connection.commands.send(message("third thing")).unwrap();
    through_turn(&mut connection).await;
    let (_, last) = env.script.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        user_texts_in(&last),
        vec!["first thing".to_string(), "third thing".to_string()]
    );
}

/// An undo that names a rewind point goes back to before THAT turn and hands
/// its prompt back — the turn is found in the log, not by counting prompts in
/// the conversation as it now stands. A turn that is no point is refused.
#[tokio::test]
async fn an_undo_to_a_named_point_goes_back_to_before_that_turn() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let mut latest = 0;
    for text in ["first thing", "second thing"] {
        connection.commands.send(message(text)).unwrap();
        let seen = [
            through_turn(&mut connection).await,
            quiet(&mut connection).await,
        ]
        .concat();
        latest = last_seen(&seen, &session);
    }
    let Ok(HostReply::RewindPoints { points, .. }) = connection
        .control
        .call(HostCommand::RewindPoints {
            session: session.clone(),
        })
        .await
    else {
        panic!("no rewind points");
    };
    let first = points
        .iter()
        .find(|point| point.prompt == "first thing")
        .expect("the first turn is a point")
        .turn;

    assert_eq!(
        connection
            .control
            .call(HostCommand::Undo {
                session: session.clone(),
                turn: Some(first + 100),
                based_on: latest,
            })
            .await,
        Err(HostError::RewindPointNotFound { turn: first + 100 })
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::Undo {
                session: session.clone(),
                turn: Some(first),
                based_on: latest,
            })
            .await,
        Ok(HostReply::Undone {
            prompt: Some("first thing".into()),
            restored_files: Vec::new(),
        })
    );
    let _ = quiet(&mut connection).await;
    connection.commands.send(message("third thing")).unwrap();
    through_turn(&mut connection).await;
    let (_, last) = env.script.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(user_texts_in(&last), vec!["third thing".to_string()]);
}

/// An undo on the session that is live is a *fact in its log*, not a new App:
/// the subscriber that is reading the session sees `Rewound` arrive on the
/// stream it already has, and nothing was rebuilt under it (`docs/adr/0022`
/// §4, `docs/adr/0024` §17).
///
/// This is the shape the screen depends on. An undo that rebuilt the App would
/// close the fact stream the screen is reading and open another one, and every
/// module riding it would have to be told to start again — which is the
/// same-session rebuild ADR 0022 rules out.
#[tokio::test]
async fn an_undo_reaches_the_subscriber_as_a_fact_and_rebuilds_nothing() {
    undone_live(&env(), Vec::new(), vec![message("first thing")]).await;
}

/// The same in a repository with changes in it, where every input is preceded
/// by what was observed about the workspace: that goes back with the input.
#[tokio::test]
async fn an_undo_in_a_dirty_repository_rebuilds_nothing_either() {
    let env = env();
    dirty_repository(&env);
    let mut connection = undone_live(&env, Vec::new(), vec![message("first thing")]).await;

    connection.commands.send(message("instead")).unwrap();
    through_turn(&mut connection).await;
    let requests = env.script.requests.lock().unwrap();
    let observed = |messages: &[Message]| {
        messages
            .iter()
            .filter(|m| atomcode_capabilities::worktree_status::is_start_reminder(&m.text))
            .count()
    };
    let (_, asked) = requests
        .iter()
        .rfind(|(_, messages)| messages.iter().any(|m| m.text == "instead"))
        .unwrap();
    assert_eq!(observed(asked), 1, "{asked:#?}");
}

/// The same when the input brought a skill with it, invoked by name or matched
/// to the task, in a repository with changes in it: the skill's text was for
/// that input. Not the first input: what the session is told once when it
/// starts stays, and is ahead of that one.
#[tokio::test]
async fn an_undo_takes_back_the_skill_its_input_brought() {
    let invoked = AgentCommand::Invoke {
        id: "skill".into(),
        session: String::new(),
        name: "skills".into(),
        args: "steps now".into(),
        images: Vec::new(),
    };
    for (input, body) in [
        (invoked, "SKILL BODY"),
        (
            message("排查一下为什么程序崩溃"),
            "Automatically loaded static skill",
        ),
    ] {
        let env = env();
        dirty_repository(&env);
        let skills = env.project.path().join("skills");
        std::fs::create_dir_all(skills.join("steps")).unwrap();
        std::fs::write(
            skills.join("steps/SKILL.md"),
            "---\nname: steps\ndescription: test\n---\nSKILL BODY",
        )
        .unwrap();
        let mut connection =
            undone_live(&env, vec![skills], vec![message("first thing"), input]).await;
        let had = |messages: &[Message]| messages.iter().any(|m| m.text.contains(body));
        let last = |env: &Env| {
            let requests = env.script.requests.lock().unwrap();
            let asked = requests
                .iter()
                .rfind(|(_, m)| m.iter().any(|m| m.text == "first thing"));
            asked.unwrap().1.clone()
        };
        assert!(had(&last(&env)), "the setup brought no {body}");
        connection.commands.send(message("instead")).unwrap();
        through_turn(&mut connection).await;
        let asked = last(&env);
        assert!(asked.iter().any(|m| m.text == "instead"));
        assert!(!had(&asked), "{asked:#?}");
    }
}

fn dirty_repository(env: &Env) {
    assert!(std::process::Command::new("git")
        .args(["init", "-q", "--template="])
        .current_dir(env.project.path())
        .status()
        .unwrap()
        .success());
    std::fs::write(env.project.path().join("new.txt"), "new").unwrap();
}

/// Say each of `inputs`, undo the last, and hold that it was one fact in the
/// log and no rebuild.
async fn undone_live(
    env: &Env,
    skills: Vec<std::path::PathBuf>,
    inputs: Vec<AgentCommand>,
) -> HostConnection {
    let (mut connection, front_end) =
        connected_full(env, SubagentPolicy::Disabled, None, skills).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let mut seen = Vec::new();
    for mut input in inputs {
        if let AgentCommand::Invoke { session: to, .. } = &mut input {
            to.clone_from(&session);
        }
        connection.commands.send(input).unwrap();
        seen.extend(through_turn(&mut connection).await);
    }
    seen.extend(quiet(&mut connection).await);
    let latest = last_seen(&seen, &session);
    let apps = front_end.apps_fed();

    assert!(matches!(
        connection
            .control
            .call(HostCommand::Undo {
                session: session.clone(),
                turn: None,
                based_on: latest,
            })
            .await,
        Ok(HostReply::Undone { .. })
    ));

    let seen = quiet(&mut connection).await;
    let rewound: Vec<(u64, atomcode_kernel::session::RewindScope)> = seen
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Fact(c) if c.session == session => match &c.event {
                SessionEvent::Rewound { to, scope, .. } => Some((*to, *scope)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        rewound.len(),
        1,
        "the undo arrived once, as a fact on the stream that was already \
         open:\n{seen:#?}"
    );
    let (to, scope) = rewound[0];
    assert_eq!(
        scope,
        atomcode_kernel::session::RewindScope::Conversation,
        "{seen:#?}"
    );
    assert!(
        to > 0 && to <= latest,
        "it names the point it went back to, inside the log the subscriber \
         has: {to} against {latest}"
    );
    assert_eq!(
        front_end.apps_fed(),
        apps,
        "an undo on the live session rebuilt nothing"
    );
    connection
}

/// Every fact an undo puts in the log reaches the subscriber — also when the
/// log could not say the change live and the App was rebuilt around it — so a
/// screen that has seen everything it was sent can undo again.
///
/// An undo right after an undo: the first leaves a reminder that rides with
/// the next message, so going back to before *that* message keeps the reminder
/// and is no prefix of the log. The runtime then appends the change to the
/// store (`Rewound` and the conversation committed again) and rebuilds the App
/// on it. Those facts were never pushed to the front end: the screen's last
/// fact stayed before them, and the next undo — based on it — was refused as
/// `Stale` while the person could see the whole conversation (a real session,
/// seq 94710–94956, refused with `Stale { current: 94956 }`).
#[tokio::test]
async fn an_undo_the_log_could_not_say_live_still_reaches_the_subscriber() {
    let env = env();
    let (mut connection, front_end) = connected_as(&env, SubagentPolicy::Disabled, None).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let mut seen = Vec::new();
    for text in ["first thing", "second thing"] {
        connection.commands.send(message(text)).unwrap();
        seen.extend(through_turn(&mut connection).await);
    }
    seen.extend(quiet(&mut connection).await);
    let undo = |based_on| HostCommand::Undo {
        session: session.clone(),
        turn: None,
        based_on,
    };
    assert!(matches!(
        connection
            .control
            .call(undo(last_seen(&seen, &session)))
            .await,
        Ok(HostReply::Undone { .. })
    ));
    seen.extend(quiet(&mut connection).await);
    connection.commands.send(message("third thing")).unwrap();
    seen.extend(through_turn(&mut connection).await);
    seen.extend(quiet(&mut connection).await);
    let apps = front_end.apps_fed();

    let undone = connection
        .control
        .call(undo(last_seen(&seen, &session)))
        .await;
    assert!(
        matches!(&undone, Ok(HostReply::Undone { prompt: Some(p), .. }) if p == "third thing"),
        "{undone:?}"
    );
    assert!(
        front_end.apps_fed() > apps,
        "the setup no longer reaches the rebuilt branch, so this criterion \
         judges nothing: the second undo was said live"
    );
    seen.extend(quiet(&mut connection).await);
    let sent = last_seen(&seen, &session);
    let logged = front_end
        .app()
        .and_then(|app| atomcode_harness::feed::Feed::find(&app, &session))
        .expect("the session is live")
        .session()
        .events()
        .last()
        .map(|logged| logged.seq)
        .unwrap();

    let again = connection.control.call(undo(sent)).await;
    assert!(
        matches!(&again, Ok(HostReply::Undone { prompt: Some(p), .. }) if p == "first thing"),
        "an undo based on everything the subscriber was sent is not stale: {again:?}"
    );
    assert_eq!(
        sent, logged,
        "the subscriber was sent every fact the log holds"
    );
}

/// The turns a rewind can go back to are listed, and a rewind of the
/// conversation to one of them takes it and everything after it back; a turn
/// that is not a point is refused.
#[tokio::test]
async fn a_rewind_through_host_control_goes_back_to_a_listed_turn() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let mut seen = Vec::new();
    for text in ["one", "two", "three"] {
        connection.commands.send(message(text)).unwrap();
        seen.extend(through_turn(&mut connection).await);
    }
    seen.extend(quiet(&mut connection).await);
    let Ok(HostReply::RewindPoints { points, .. }) = connection
        .control
        .call(HostCommand::RewindPoints {
            session: session.clone(),
        })
        .await
    else {
        panic!("rewind points");
    };
    assert_eq!(
        points.iter().map(|p| p.prompt.as_str()).collect::<Vec<_>>(),
        vec!["three", "two", "one"],
        "newest first: {points:#?}"
    );
    let two = points.iter().find(|p| p.prompt == "two").unwrap().turn;
    let based_on = last_seen(&seen, &session);

    assert_eq!(
        connection
            .control
            .call(HostCommand::Rewind {
                session: session.clone(),
                turn: 999,
                scope: atomcode_kernel::session::RewindScope::Conversation,
                based_on,
                agreed: None,
            })
            .await,
        Err(HostError::RewindPointNotFound { turn: 999 })
    );
    let rewound = connection
        .control
        .call(HostCommand::Rewind {
            session: session.clone(),
            turn: two,
            scope: atomcode_kernel::session::RewindScope::Conversation,
            based_on,
            agreed: None,
        })
        .await;
    assert!(
        matches!(&rewound, Ok(HostReply::Undone { prompt: Some(p), .. }) if p == "two"),
        "{rewound:?}"
    );
    let _ = quiet(&mut connection).await;
    connection.commands.send(message("four")).unwrap();
    through_turn(&mut connection).await;
    let (_, last) = env.script.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        user_texts_in(&last),
        vec!["one".to_string(), "four".to_string()]
    );
}

/// A project that is a git repository with Code Rewind opted in — what a
/// workspace checkpoint needs to exist at all.
fn env_with_code_rewind() -> Env {
    let env = env();
    std::env::set_var("ATOMCODE_CODE_REWIND", "1");
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(env.project.path())
        .status()
        .unwrap();
    assert!(status.success(), "the project is a git repository");
    env
}

async fn workspace_with_intervening_edit() -> (Env, HostConnection, u64) {
    let env = env_with_code_rewind();
    let notes = env.project.path().join("notes.txt");
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let mut seen = Vec::new();
    for text in ["one", "two"] {
        connection.commands.send(message(text)).unwrap();
        seen.extend(through_turn(&mut connection).await);
        seen.extend(quiet(&mut connection).await);
        if text == "one" {
            std::fs::write(&notes, "mine\n").unwrap();
        }
    }
    (env, connection, last_seen(&seen, &session))
}

/// A file the person changed between two turns: the host names it instead of taking it
/// back, and goes back once the same command says the person agreed.
#[tokio::test]
async fn a_workspace_rewind_asks_about_edits_made_between_turns() {
    use atomcode_kernel::session::RewindScope;
    let (env, connection, based_on) = workspace_with_intervening_edit().await;
    let notes = env.project.path().join("notes.txt");
    let session = connection.session.clone();
    let rewind = |agreed: Option<String>| HostCommand::Rewind {
        session: session.clone(),
        turn: 1,
        scope: RewindScope::Both,
        based_on,
        agreed,
    };
    let refused = connection.control.call(rewind(None)).await;
    let Err(HostError::RewindTakesOtherEdits { files, seen }) = refused else {
        panic!("the edit between the turns is asked about: {refused:?}");
    };
    assert_eq!(files, ["notes.txt"]);
    assert_eq!(
        connection
            .control
            .call(rewind(Some("another list".into())))
            .await,
        Err(HostError::RewindTakesOtherEdits {
            files,
            seen: seen.clone(),
        }),
        "agreeing to something else is not agreeing to this"
    );
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "mine\n");
    let rewound = connection.control.call(rewind(Some(seen))).await;
    assert!(
        matches!(&rewound, Ok(HostReply::Undone { prompt: Some(p), restored_files }) if p == "one" && restored_files == &["notes.txt"]),
        "{rewound:?}"
    );
    assert!(!notes.exists());
}

/// The same trees and paths are not enough to identify the pending operation.
/// These connections have distinct live sessions and separate project directories.
#[tokio::test]
async fn a_rewind_confirmation_belongs_to_one_session_scope_and_conversation_revision() {
    use atomcode_kernel::session::RewindScope;
    let (env, mut connection, based_on) = workspace_with_intervening_edit().await;
    let session = connection.session.clone();
    let request = |c: &HostConnection, based_on, scope, agreed| HostCommand::Rewind {
        session: c.session.clone(),
        turn: 1,
        scope,
        based_on,
        agreed,
    };
    let asked = |reply| {
        let Err(HostError::RewindTakesOtherEdits { files, seen }) = reply else {
            panic!("expected a fresh question, got {reply:?}");
        };
        assert_eq!(files, ["notes.txt"]);
        seen
    };
    let seen = asked(
        connection
            .control
            .call(request(&connection, based_on, RewindScope::Code, None))
            .await,
    );
    let both = asked(
        connection
            .control
            .call(request(
                &connection,
                based_on,
                RewindScope::Both,
                Some(seen.clone()),
            ))
            .await,
    );
    assert_ne!(both, seen);
    assert_eq!(
        connection
            .control
            .call(request(
                &connection,
                based_on,
                RewindScope::Conversation,
                Some(seen.clone())
            ))
            .await,
        Err(HostError::RewindConfirmationExpired)
    );

    // Only conversation facts changed. The caller has already refreshed based_on.
    connection.commands.send(message("chat only")).unwrap();
    let mut events = through_turn(&mut connection).await;
    events.extend(quiet(&mut connection).await);
    let now = last_seen(&events, &session);
    assert!(now > based_on);
    let again = asked(
        connection
            .control
            .call(request(
                &connection,
                now,
                RewindScope::Both,
                Some(both.clone()),
            ))
            .await,
    );
    assert_ne!(both, again);
    assert_eq!(
        std::fs::read_to_string(env.project.path().join("notes.txt")).unwrap(),
        "mine\n"
    );

    let (other, second, seq) = workspace_with_intervening_edit().await;
    assert_ne!(second.session, session);
    let other_seen = asked(
        second
            .control
            .call(request(&second, seq, RewindScope::Code, Some(seen.clone())))
            .await,
    );
    assert_ne!(seen, other_seen);
    assert_eq!(
        std::fs::read_to_string(other.project.path().join("notes.txt")).unwrap(),
        "mine\n"
    );
}

/// The workspace checkpoint a turn started from is a fact in the session's log,
/// and so is a rewind that took the workspace back (`docs/adr/0024` §17).
///
/// Both are what makes an undo of the *files* readable after the fact: the log
/// is the authority, and a restore that left no trace in it would be a change
/// to the person's working tree that the session cannot account for.
#[tokio::test]
async fn a_turn_logs_the_checkpoint_it_started_from_and_so_does_a_workspace_rewind() {
    use atomcode_kernel::session::RewindScope;
    let env = env_with_code_rewind();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let mut seen = Vec::new();
    for text in ["one", "two"] {
        connection.commands.send(message(text)).unwrap();
        seen.extend(through_turn(&mut connection).await);
    }
    seen.extend(quiet(&mut connection).await);

    let checkpoints: Vec<(u64, String)> = seen
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Fact(c) if c.session == session => match &c.event {
                SessionEvent::Checkpointed { turn, id } => Some((*turn, id.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        checkpoints.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
        vec![1, 2],
        "one checkpoint per turn, as the turn starts: {checkpoints:#?}"
    );
    assert!(
        checkpoints.iter().all(|(_, id)| !id.is_empty()),
        "and each names what a restore would go back to: {checkpoints:#?}"
    );

    let Ok(HostReply::RewindPoints { points, .. }) = connection
        .control
        .call(HostCommand::RewindPoints {
            session: session.clone(),
        })
        .await
    else {
        panic!("rewind points");
    };
    let one = points.iter().find(|p| p.prompt == "one").unwrap().turn;
    let based_on = last_seen(&seen, &session);
    let rewound = connection
        .control
        .call(HostCommand::Rewind {
            session: session.clone(),
            turn: one,
            scope: RewindScope::Both,
            based_on,
            agreed: None,
        })
        .await;
    assert!(
        matches!(&rewound, Ok(HostReply::Undone { prompt: Some(p), .. }) if p == "one"),
        "{rewound:?}"
    );

    let seen = quiet(&mut connection).await;
    let scopes: Vec<RewindScope> = seen
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Fact(c) if c.session == session => match &c.event {
                SessionEvent::Rewound { scope, .. } => Some(*scope),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert!(
        scopes.contains(&RewindScope::Conversation) && scopes.contains(&RewindScope::Code),
        "a rewind of both says so twice — once for the conversation and once \
         for the workspace, which are two different things to have taken \
         back: {scopes:?}"
    );
}

/// The runtime's own capabilities are commands in the catalog, run by a person
/// from the front end (`docs/adr/0021` §3, §10): a goal, a loop, the queue that
/// puts a line in front of the next turn, and the way out of a policy
/// intervention.
///
/// They are not host controls and not tools: the model never sees them, and the
/// host contract has no variant for any of them — a capability that arrives as a
/// row arrives with its commands.
#[tokio::test]
async fn the_runtimes_own_capabilities_are_commands_in_the_catalog() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let described = quiet(&mut connection).await;
    let offered: Vec<String> = described
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Described { description } if description.session == session => Some(
                description
                    .commands
                    .iter()
                    .map(|c| c.name.clone())
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .last()
        .unwrap_or_default();
    for name in ["goal", "loop", "queue", "policy"] {
        assert!(
            offered.contains(&name.to_string()),
            "`{name}` is on offer: {offered:?}"
        );
    }

    // The queue is the one whose effect the model itself shows: what was queued
    // rides in front of the next turn.
    connection
        .commands
        .send(AgentCommand::Invoke {
            id: "q".into(),
            session: session.clone(),
            name: "queue".into(),
            args: "先看 README".into(),
            images: Vec::new(),
        })
        .unwrap();
    let seen = until(
        &mut connection,
        |e| matches!(e, AgentEvent::Invoked { id, .. } if id == "q"),
    )
    .await;
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Invoked { id, output, .. } if id == "q" && !output.is_empty()
        )),
        "it says what it did: {seen:#?}"
    );
    connection.commands.send(message("go on")).unwrap();
    through_turn(&mut connection).await;
    let (_, asked) = env.script.requests.lock().unwrap().last().cloned().unwrap();
    assert!(
        asked.iter().any(|m| m.text.contains("先看 README")),
        "what was queued reached the model: {:#?}",
        user_texts_in(&asked)
    );

    // Nothing is stuck at a policy boundary, and that judgement is the row's:
    // the host contract has no error for it.
    connection
        .commands
        .send(AgentCommand::Invoke {
            id: "p".into(),
            session: session.clone(),
            name: "policy".into(),
            args: "skip".into(),
            images: Vec::new(),
        })
        .unwrap();
    let seen = until(
        &mut connection,
        |e| matches!(e, AgentEvent::Invoked { id, .. } if id == "p"),
    )
    .await;
    // The answer is words for a person, not a contract error: a command that
    // could not be carried out says why in the same place its result would be.
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Invoked { id, output, .. } if id == "p" && output.contains("No policy decision")
        )),
        "the row says nothing is waiting: {seen:#?}"
    );
}

/// A host configuration the test edits: `model` is what `current` resolves to,
/// and `edits` is what a host would read off the file to tell whether it moved.
struct Editable {
    dir: std::path::PathBuf,
    model: Mutex<String>,
    edits: Mutex<u64>,
}

impl Editable {
    fn new(dir: &std::path::Path) -> Arc<Self> {
        Arc::new(Self {
            dir: dir.to_path_buf(),
            model: Mutex::new("scripted".into()),
            edits: Mutex::new(0),
        })
    }

    /// The configuration now names `model` — an edit a person made.
    fn edit(&self, model: &str) {
        *self.model.lock().unwrap() = model.to_string();
        *self.edits.lock().unwrap() += 1;
    }
}

impl HostConfig for Editable {
    fn for_model(&self, model: &str) -> Result<CodingAgentConfig, String> {
        let mut config = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            model,
            &self.dir,
            atomcode_coding::config::product_dirs_from_env(),
        );
        config.interactive = true;
        Ok(config)
    }
    fn current(&self) -> Result<CodingAgentConfig, String> {
        self.for_model(&self.model.lock().unwrap().clone())
    }
    fn fingerprint(&self) -> Option<String> {
        Some(self.edits.lock().unwrap().to_string())
    }
}

/// A reload reads the configuration again, and an edited one is applied: the
/// requests after it go to the model the configuration names now
/// (`docs/adr/0021` §2).
///
/// The other half of `a_reload_reads_the_skills_on_disk_again_without_rebuilding`:
/// a reload is cheap when the configuration stood still, and a full rebuild when
/// it moved — because everything the graph is built from (permission rules,
/// hooks, tools) comes out of it, and taking those one at a time is not
/// something this host claims to do.
#[tokio::test]
async fn a_reload_after_the_configuration_changed_runs_on_what_it_says_now() {
    let env = env();
    let config = Editable::new(env.project.path());
    let (mut connection, front_end) =
        connected_as(&env, SubagentPolicy::Disabled, Some(config.clone())).await;
    let session = connection.session.clone();
    connection.commands.send(message("hello")).unwrap();
    through_turn(&mut connection).await;
    let apps = front_end.apps_fed();
    let model_used = |env: &Env| -> String {
        env.script
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .0
            .clone()
    };
    assert_eq!(model_used(&env), "scripted");

    // Nothing was edited: the reload leaves the graph where it is.
    assert_eq!(
        connection
            .control
            .call(HostCommand::Reload {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Done)
    );
    assert_eq!(
        front_end.apps_fed(),
        apps,
        "a reload of an unchanged configuration rebuilt nothing"
    );

    config.edit("glm-5");
    assert_eq!(
        connection
            .control
            .call(HostCommand::Reload {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Done)
    );
    connection.commands.send(message("which model")).unwrap();
    through_turn(&mut connection).await;
    assert_eq!(
        model_used(&env),
        "glm-5",
        "the configuration as it reads now is what the session runs on"
    );
}

/// A file-like source: its fingerprint is its content (the default model), and
/// `/model` writes the selection into it, the way `ConfigFile` does.
struct FileLike {
    dir: std::path::PathBuf,
    model: Mutex<String>,
    /// Writing the selection fails — a read-only or locked file.
    read_only: bool,
}
impl HostConfig for FileLike {
    fn for_model(&self, model: &str) -> Result<CodingAgentConfig, String> {
        let mut config = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            model,
            &self.dir,
            atomcode_coding::config::product_dirs_from_env(),
        );
        config.interactive = true;
        Ok(config)
    }
    fn current(&self) -> Result<CodingAgentConfig, String> {
        self.for_model(&self.model.lock().unwrap().clone())
    }
    fn fingerprint(&self) -> Option<String> {
        Some(self.model.lock().unwrap().clone())
    }
    fn set_default_model(&self, model: &str) -> Result<(), String> {
        if self.read_only {
            return Err("read-only".into());
        }
        *self.model.lock().unwrap() = model.into();
        Ok(())
    }
}

/// `/model` to another model, then `/login` writes the server default back —
/// a file that reads exactly as the one fingerprinted at start. The reload
/// after it still has to put the session on what the file says: the switch
/// already left the running model somewhere the fingerprint does not describe.
/// It used to be a no-op, and the session stayed on the model it was switched to.
#[tokio::test]
async fn a_reload_after_a_model_switch_follows_the_file_even_when_it_reads_as_before() {
    let env = env();
    let config = Arc::new(FileLike {
        dir: env.project.path().to_path_buf(),
        model: Mutex::new("glm5.3-flash".into()),
        read_only: false,
    });
    let (mut connection, _fe) =
        connected_as(&env, SubagentPolicy::Disabled, Some(config.clone())).await;
    let session = connection.session.clone();
    let model_used = |env: &Env| -> String {
        env.script
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .0
            .clone()
    };
    connection
        .control
        .call(HostCommand::SwitchModel {
            session: session.clone(),
            model: "deepseek-flash".into(),
        })
        .await
        .unwrap();
    connection.commands.send(message("a")).unwrap();
    through_turn(&mut connection).await;
    assert_eq!(model_used(&env), "deepseek-flash");
    // `/login` (AdoptServerDefault) writes the file back to the server default —
    // the same content the host fingerprinted at startup.
    *config.model.lock().unwrap() = "glm5.3-flash".into();
    connection
        .control
        .call(HostCommand::Reload {
            session: session.clone(),
        })
        .await
        .unwrap();
    connection.commands.send(message("b")).unwrap();
    through_turn(&mut connection).await;
    assert_eq!(
        model_used(&env),
        "glm5.3-flash",
        "the reload after /login follows the file"
    );
}

/// Resolves a model id to a configuration naming it, the way a host's config
/// file would.
struct Models(std::path::PathBuf);

impl HostConfig for Models {
    fn for_model(&self, model: &str) -> Result<CodingAgentConfig, String> {
        if model == "missing" {
            return Err("no model `missing` is configured".into());
        }
        let mut config = CodingAgentConfig::new(
            "key",
            if model == "gateway-test" {
                "https://llm-api.atomgit.com/v1"
            } else {
                "https://example.test/v1"
            },
            model,
            &self.0,
            atomcode_coding::config::product_dirs_from_env(),
        );
        config.interactive = true;
        Ok(config)
    }
    fn current(&self) -> Result<CodingAgentConfig, String> {
        self.for_model("scripted-again")
    }
}

/// The catalog can retain its startup selection while the runtime swaps only
/// the provider. Host control must report the live selection, even for aliases
/// that send the very same model name to different accounts.
#[tokio::test]
async fn the_model_catalog_reports_the_runtime_selection_after_same_wire_switches() {
    struct Catalog;
    #[async_trait::async_trait]
    impl atomcode_harness::seams::Models for Catalog {
        fn list(&self) -> Vec<atomcode_harness::seams::ModelInfo> {
            Vec::new()
        }
        fn current(&self) -> Option<String> {
            Some("stale/startup".into())
        }
        async fn provider(&self, _: &str) -> Result<Arc<dyn LlmProvider>, String> {
            Err("not needed for this catalog".into())
        }
    }
    struct SameWire(std::path::PathBuf);
    impl HostConfig for SameWire {
        fn for_model(&self, id: &str) -> Result<CodingAgentConfig, String> {
            let mut config = Models(self.0.clone()).for_model("deepseek-flash")?;
            config.provider_name = id.into();
            Ok(config)
        }
        fn current(&self) -> Result<CodingAgentConfig, String> {
            self.for_model("a/ds")
        }
    }
    let env = env();
    let (connection, front_end) = connected_as(
        &env,
        SubagentPolicy::Disabled,
        Some(Arc::new(SameWire(env.project.path().to_path_buf()))),
    )
    .await;
    let _catalog = front_end
        .app()
        .unwrap()
        .provide::<atomcode_harness::seams::ModelsSvc>(Arc::new(Catalog))
        .unwrap();
    for id in ["a/ds", "b/ds", "a/ds"] {
        connection
            .control
            .call(HostCommand::SwitchModel {
                session: connection.session.clone(),
                model: id.into(),
            })
            .await
            .unwrap();
        match connection
            .control
            .call(HostCommand::Models {
                session: connection.session.clone(),
            })
            .await
            .unwrap()
        {
            HostReply::Models { current, .. } => assert_eq!(current.as_deref(), Some(id)),
            other => panic!("{other:?}"),
        }
    }
}

/// A model switched through host control is the one the next request goes to;
/// one the host cannot resolve is refused. Signing out takes the model away and
/// signing in reapplies the saved configuration while keeping the session.
#[tokio::test]
async fn the_model_is_switched_signed_out_and_in_through_host_control_on_the_same_session() {
    let env = env();
    let (mut connection, front_end) = connected_as(
        &env,
        SubagentPolicy::Disabled,
        Some(Arc::new(Models(env.project.path().to_path_buf()))),
    )
    .await;
    let session = connection.session.clone();
    connection.commands.send(message("hello")).unwrap();
    through_turn(&mut connection).await;
    let last_model = || {
        env.script
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .0
            .clone()
    };
    let apps = front_end.apps_fed();

    assert!(matches!(
        connection
            .control
            .call(HostCommand::SwitchModel {
                session: session.clone(),
                model: "missing".into(),
            })
            .await,
        Err(HostError::Failed { .. })
    ));
    assert_eq!(
        connection
            .control
            .call(HostCommand::SwitchModel {
                session: session.clone(),
                model: "glm-5".into(),
            })
            .await,
        Ok(HostReply::Done)
    );
    connection.commands.send(message("which model")).unwrap();
    through_turn(&mut connection).await;
    assert_eq!(last_model(), "glm-5");

    assert_eq!(
        connection
            .control
            .call(HostCommand::SignOut {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Done)
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::Readiness {
                session: session.clone(),
            })
            .await,
        Ok(atomcode::host::readiness_for(None))
    );
    connection
        .commands
        .send(message("still on my external model"))
        .unwrap();
    through_turn(&mut connection).await;
    assert_eq!(last_model(), "glm-5");

    assert_eq!(
        connection
            .control
            .call(HostCommand::SwitchModel {
                session: session.clone(),
                model: "gateway-test".into(),
            })
            .await,
        Ok(HostReply::Done)
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::SignOut {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Done)
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::Readiness {
                session: session.clone()
            })
            .await,
        Ok(atomcode::host::readiness_for(Some(
            ProviderUnavailableReason::SignedOut
        )))
    );
    let asked = env.script.requests.lock().unwrap().len();
    connection.commands.send(message("anyone there")).unwrap();
    let _ = quiet(&mut connection).await;
    assert_eq!(
        env.script.requests.lock().unwrap().len(),
        asked,
        "signed out: nothing reached a model"
    );

    // The gateway is offline, but a configured external model is still selectable.
    assert_eq!(
        connection
            .control
            .call(HostCommand::SwitchModel {
                session: session.clone(),
                model: "external".into(),
            })
            .await,
        Ok(HostReply::Done)
    );
    connection.commands.send(message("carry on")).unwrap();
    through_turn(&mut connection).await;
    assert_eq!(last_model(), "external");

    assert_eq!(
        connection
            .control
            .call(HostCommand::SignIn {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Done)
    );
    connection.commands.send(message("back again")).unwrap();
    through_turn(&mut connection).await;
    assert_eq!(
        env.script
            .requests
            .lock()
            .unwrap()
            .last()
            .map(|(m, _)| m.clone()),
        Some("scripted-again".to_string()),
        "signed in with the configuration as it is now"
    );
    assert_eq!(
        front_end.apps_fed(),
        apps + 1,
        "signing in reapplies the full configuration to the same session"
    );
}

/// The screen is told which model it is talking to again when that changes
/// (`docs/adr/0021` §2, `docs/adr/0022` §5).
///
/// A front end learns the model from `Described`, and it is described once on
/// subscribing. Without a second one, `/model` would be a screen that still
/// names the model the session started on — the one place where the runtime
/// knows the truth and the person is looking at the opposite.
#[tokio::test]
async fn a_switched_model_is_described_again_on_the_session_that_is_open() {
    let env = env();
    let (mut connection, _front_end) = connected_as(
        &env,
        SubagentPolicy::Disabled,
        Some(Arc::new(Models(env.project.path().to_path_buf()))),
    )
    .await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let described = quiet(&mut connection).await;
    let model_in = |events: &[AgentEvent]| -> Vec<Option<String>> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Described { description } if description.session == session => {
                    Some(description.model.clone())
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        model_in(&described),
        vec![Some("scripted".to_string())],
        "described once on subscribing, with the model it started on: \
         {described:#?}"
    );

    assert_eq!(
        connection
            .control
            .call(HostCommand::SwitchModel {
                session: session.clone(),
                model: "glm-5".into(),
            })
            .await,
        Ok(HostReply::Done)
    );
    let described = quiet(&mut connection).await;
    let after = model_in(&described);
    // At least one, and every one of them naming the model it is on now. Not a
    // count: a switch reconfigures the provider *and* reapplies the thinking
    // level, and each of those is something the session is described by — so
    // pinning one description here would pin which of them happens to fire.
    assert!(
        !after.is_empty() && after.iter().all(|m| m.as_deref() == Some("glm-5")),
        "described again, with the model it is on now: {described:#?}"
    );
}

/// The MCP servers are listed, their tools can be withdrawn, and the
/// A reload reads the skills on disk again, and with nothing to reconnect it
/// does not rebuild what the session runs in (`docs/adr/0022` §2).
///
/// The skill written after the session started is the whole point: a person
/// writes one, or installs a plugin, and reloads — and the model is told about
/// it on the next request. Rebuilding would have reached the same answer and
/// taken every MCP connection and in-flight screen state with it.
#[tokio::test]
async fn a_reload_reads_the_skills_on_disk_again_without_rebuilding() {
    let env = env();
    let skills = env.project.path().join("skills");
    std::fs::create_dir_all(&skills).unwrap();
    let (mut connection, front_end) =
        connected_full(&env, SubagentPolicy::Disabled, None, vec![skills.clone()]).await;
    let session = connection.session.clone();
    connection.commands.send(message("hello")).unwrap();
    through_turn(&mut connection).await;
    let apps = front_end.apps_fed();
    let asked = |env: &Env| -> Vec<Message> {
        env.script
            .requests
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap()
            .1
    };
    assert!(
        !system_text(&asked(&env)).contains("tea-break"),
        "the skill does not exist yet"
    );

    std::fs::write(
        skills.join("tea-break.md"),
        "---\nname: tea-break\ndescription: stop and make tea\n---\nboil water\n",
    )
    .unwrap();
    assert_eq!(
        connection
            .control
            .call(HostCommand::Reload {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Done)
    );

    connection
        .commands
        .send(message("what can you do"))
        .unwrap();
    through_turn(&mut connection).await;
    let prompt = system_text(&asked(&env));
    assert!(
        prompt.contains("tea-break") && prompt.contains("stop and make tea"),
        "the reloaded skill is in the prompt, with what it is for:\n{prompt}"
    );
    assert_eq!(
        front_end.apps_fed(),
        apps,
        "a reload with nothing to reconnect rebuilt nothing"
    );
}

/// How much the agent may do without asking is a host control, and plan mode
/// means a write is refused rather than asked about
/// (`docs/plans/2026-09-18-tui-panels-and-commands-inventory.md` A1).
///
/// The four the contract names are what a *person* chooses; this runtime calls
/// them something else, and the mapping is what this judges — a mode that
/// arrived as the wrong one would still report `Done`.
#[tokio::test]
async fn the_mode_a_person_picks_is_the_one_the_session_runs_in() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    assert_eq!(
        connection
            .control
            .call(HostCommand::SetMode {
                session: session.clone(),
                mode: atomcode_host_api::Mode::Plan,
            })
            .await,
        Ok(HostReply::Done)
    );

    // In plan mode a write is refused by the mode itself: the scripted model
    // asks to write, and the turn comes back having been told no — without a
    // question reaching the person, which is what "refused, not asked about"
    // means.
    let planned = env.project.path().join("planned.txt");
    connection
        .commands
        .send(message(&format!("write {}", planned.display())))
        .unwrap();
    through_turn(&mut connection).await;
    assert!(
        !planned.exists(),
        "plan mode let a write through: the mode a person picked did not reach \
         the session"
    );

    // The other half, and what makes the judgement above mean something:
    // without it, a runtime that refused every write would pass.
    assert_eq!(
        connection
            .control
            .call(HostCommand::SetMode {
                session: session.clone(),
                mode: atomcode_host_api::Mode::Auto,
            })
            .await,
        Ok(HostReply::Done)
    );
    let allowed = env.project.path().join("allowed.txt");
    connection
        .commands
        .send(message(&format!("write {}", allowed.display())))
        .unwrap();
    through_turn(&mut connection).await;
    assert!(
        allowed.exists(),
        "with nothing in the way the same write lands"
    );
}

/// The host can be *asked* which mode the session is in, and the answer is what
/// the runtime is actually doing rather than what this adapter last heard.
///
/// The reading half exists because a pushed change can predate the subscription
/// — a host's own startup flag seeds the mode before any front end connects —
/// and a front end that only listened would draw an unattended session as an
/// ordinary one. So the assertion is a round trip on the *runtime*: set a mode,
/// have the runtime act on it, and read back the mode that made it act.
#[tokio::test]
async fn the_mode_a_session_is_in_can_be_read_back_from_the_runtime() {
    let env = env();
    let connection = connected(&env).await;
    let session = connection.session.clone();

    // A fresh session is in the contract's `Ask` — this runtime's `Build` —
    // which is the mapping a reader must not skip.
    assert_eq!(
        connection
            .control
            .call(HostCommand::Mode {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Mode {
            temporary_project_access: false,
            mode: Some(atomcode_host_api::Mode::Ask),
        })
    );

    // It follows a write, and reads off the runtime rather than off a copy the
    // adapter kept for itself.
    connection
        .control
        .call(HostCommand::SetMode {
            session: session.clone(),
            mode: atomcode_host_api::Mode::Auto,
        })
        .await
        .expect("auto is settable");
    assert_eq!(
        connection
            .control
            .call(HostCommand::Mode {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Mode {
            temporary_project_access: false,
            mode: Some(atomcode_host_api::Mode::Auto),
        })
    );

    // And it is addressed: a session this host does not hold is not silently
    // answered with nothing's mode.
    assert_eq!(
        connection
            .control
            .call(HostCommand::Mode {
                session: "not-the-live-one".into(),
            })
            .await,
        Err(HostError::NotFound)
    );
}

/// A mode change reaches every front end watching this host, and it is the
/// *mode a person chose* that arrives rather than the runtime's own name for it.
///
/// The screen draws the execution mode on its status row, and the mode is
/// session state rather than a fact in the log — so this broadcast is the only
/// road it has. The name is the half that would rot silently: the runtime calls
/// the default `Build` and the contract calls it `Ask`, and a subscriber handed
/// the runtime's word would be handed a mode no front end can map back.
#[tokio::test]
async fn a_mode_change_is_broadcast_to_watchers_in_the_contracts_own_words() {
    let env = env();
    let connection = connected(&env).await;
    let session = connection.session.clone();
    let mut watching = connection.control.subscribe();

    assert_eq!(
        connection
            .control
            .call(HostCommand::SetMode {
                session: session.clone(),
                mode: atomcode_host_api::Mode::Plan,
            })
            .await,
        Ok(HostReply::Done)
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), watching.recv())
            .await
            .unwrap(),
        Some(HostEvent::ModeChanged {
            session: session.clone(),
            mode: atomcode_host_api::Mode::Plan,
        }),
        "a watcher was not told the mode moved"
    );

    // And the runtime's `Build` arrives as the contract's `Ask` — the mapping
    // that would otherwise be a mode no front end recognises.
    connection
        .control
        .call(HostCommand::SetMode {
            session: session.clone(),
            mode: atomcode_host_api::Mode::Ask,
        })
        .await
        .expect("the default mode is settable");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), watching.recv())
            .await
            .unwrap(),
        Some(HostEvent::ModeChanged {
            session,
            mode: atomcode_host_api::Mode::Ask,
        }),
        "the runtime's `Build` did not come back as the contract's `Ask`"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn retitle_rejects_a_late_model_after_rename_or_session_change() {
    use atomcode_harness::{feed::Feed, seams::LlmUtilitySvc};
    #[derive(Default)]
    struct DelayedTitle(tokio::sync::Notify, tokio::sync::Notify);
    #[async_trait::async_trait]
    impl LlmProvider for DelayedTitle {
        fn model_name(&self) -> &str {
            "delayed-title"
        }
        async fn chat_stream(
            &self,
            _: &[Message],
            _: &[ToolDef],
            _: &ChatOptions,
        ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
            self.0.notify_one();
            self.1.notified().await;
            Ok(Box::pin(futures::stream::iter([
                StreamEvent::TextDelta("late result".into()),
                StreamEvent::Done { truncated: false },
            ])))
        }
    }
    let env = env();
    std::fs::write(
        env._home.path().join("config.toml"),
        "[ui]\nai_session_naming = true\n",
    )
    .unwrap();
    let (connection, front) = connected_as(&env, SubagentPolicy::Disabled, None).await;
    let session = connection.session.clone();
    let control = &connection.control;
    let app = front.app().unwrap();
    let provider = Arc::new(DelayedTitle::default());
    let _service = app.provide::<LlmUtilitySvc>(provider.clone()).unwrap();
    let agent = Feed::find(&app, &session).unwrap();
    let log = agent.session();
    // Pre-name it so the first-prompt policy cannot consume our delayed call.
    let rename = |name: &str| HostCommand::Rename {
        session: session.clone(),
        title: name.into(),
    };
    control.call(rename("original")).await.unwrap();
    atomcode_harness::session::commit(
        agent.ctx(),
        &log,
        SessionEvent::UserMessage {
            turn: 1,
            text: "a new topic".into(),
            images: vec![],
        },
    );
    for action in [
        rename("manual"),
        HostCommand::NewSession {
            session: session.clone(),
        },
    ] {
        let pending = control.call(HostCommand::Retitle {
            session: session.clone(),
        });
        tokio::pin!(pending);
        tokio::select! {
            result = &mut pending => panic!("expected a pending title, got {result:?}"),
            _ = provider.0.notified() => {}
        }
        control.call(action).await.unwrap();
        provider.1.notify_one();
        assert!(matches!(pending.await, Err(HostError::Failed { .. })));
        assert_eq!(log.title().as_deref(), Some("manual"));
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn retitle_persists_the_newest_prompt_as_an_explicit_choice() {
    let env = env();
    std::fs::write(
        env._home.path().join("config.toml"),
        "[ui]\nai_session_naming = false\n",
    )
    .unwrap();
    let (mut connection, front) = connected_as(&env, SubagentPolicy::Disabled, None).await;
    let session = connection.session.clone();
    let retitle = || HostCommand::Retitle {
        session: session.clone(),
    };
    assert!(matches!(
        connection.control.call(retitle()).await,
        Err(HostError::Failed { .. })
    ));
    for text in ["first topic", "current topic"] {
        connection.commands.send(message(text)).unwrap();
        through_turn(&mut connection).await;
    }
    let control = &connection.control;
    control
        .call(HostCommand::Rename {
            session: session.clone(),
            title: "old choice".into(),
        })
        .await
        .unwrap();
    assert!(
        matches!(control.call(retitle()).await, Ok(HostReply::DoneWithNote { note }) if note.contains("current topic"))
    );
    let Ok(HostReply::SessionChanged { session: second }) = control
        .call(HostCommand::NewSession {
            session: session.clone(),
        })
        .await
    else {
        panic!("new session")
    };
    let Ok(HostReply::Sessions { sessions, .. }) = control
        .call(HostCommand::ListSessions { working_dir: None })
        .await
    else {
        panic!("session catalog")
    };
    assert!(
        sessions
            .iter()
            .any(|s| s.id == session && s.title.as_deref() == Some("current topic")),
        "{sessions:?}"
    );
    control
        .call(HostCommand::Resume {
            session: second,
            target: session.clone(),
        })
        .await
        .unwrap();
    let log = atomcode_harness::feed::Feed::find(&front.app().unwrap(), &session)
        .unwrap()
        .session();
    assert_eq!(log.title().as_deref(), Some("current topic"));
    assert!(log.read_events(|events| events.iter().any(|entry| matches!(&entry.event, SessionEvent::Titled { title, user_set: true, .. } if title == "current topic"))));
}

/// The catalog a person picks a model from, the name they give the session, and
/// the tools one MCP server put on the model — three things the host knows and
/// the screen could not reach
/// (`docs/plans/2026-09-18-tui-panels-and-commands-inventory.md` A4, A11, A12).
///
/// Before this, `/model` could only take an id typed from memory, a session kept
/// whatever name its first message gave it, and `/mcp` could say a server was
/// connected but not what came of it.
#[tokio::test]
async fn the_model_catalog_a_rename_and_one_servers_tools_are_host_controls() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    connection.commands.send(message("hello")).unwrap();
    through_turn(&mut connection).await;
    quiet(&mut connection).await;

    // The catalog: what this host has configured, with the one in use marked.
    let listed = connection
        .control
        .call(HostCommand::Models {
            session: session.clone(),
        })
        .await;
    match listed {
        Ok(HostReply::Models { models, current }) => {
            assert!(
                models.iter().any(|m| m.id == "scripted"),
                "the model this conversation runs on is in the catalog: {models:#?}"
            );
            assert_eq!(current.as_deref(), Some("scripted"));
        }
        // A host with no catalog says so rather than pretending to have none.
        // Asserted against the table, not one language's words: this binary
        // does not set a locale, so it draws in whichever this build defaults
        // to (`atomcode-i18n`'s `Locale::En`).
        Err(HostError::Failed { message }) => {
            assert_eq!(
                message,
                atomcode_i18n::screen::t(atomcode_i18n::screen::Msg::HostNoModelCatalog),
                "{message}"
            );
        }
        other => panic!("unexpected: {other:?}"),
    }

    // A name is a fact, so it reaches every front end reading the session.
    assert_eq!(
        connection
            .control
            .call(HostCommand::Rename {
                session: session.clone(),
                title: "配置重构".into(),
            })
            .await,
        Ok(HostReply::Done)
    );
    let seen = quiet(&mut connection).await;
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Fact(c) if c.session == session
                && matches!(&c.event, SessionEvent::Titled { title, .. } if title == "配置重构")
        )),
        "the new name arrives as a fact: {seen:#?}"
    );
    // An empty name is refused rather than stored: a session with no name is
    // one a person cannot find again.
    assert!(matches!(
        connection
            .control
            .call(HostCommand::Rename {
                session: session.clone(),
                title: "   ".into(),
            })
            .await,
        Err(HostError::Failed { .. })
    ));

    // No MCP in this runtime, so the tools of a server it does not have are
    // none — and the question is answered rather than refused.
    assert_eq!(
        connection
            .control
            .call(HostCommand::McpTools {
                session: session.clone(),
                server: "fs".into(),
            })
            .await,
        Ok(HostReply::McpTools { tools: Vec::new() })
    );
}

/// capabilities reloaded, all for the session that is live.
#[tokio::test]
async fn mcp_and_a_reload_are_host_controls_on_the_live_session() {
    let env = env();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    assert_eq!(
        connection
            .control
            .call(HostCommand::McpStatus {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::McpServers {
            servers: Vec::new()
        })
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::WithdrawMcpTools {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Done)
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::Reload {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Done)
    );
    assert!(matches!(
        connection
            .control
            .call(HostCommand::Reload {
                session: "some-other-session".into(),
            })
            .await,
        Err(HostError::NotFound)
    ));
    connection.commands.send(message("still here")).unwrap();
    through_turn(&mut connection).await;
}

/// `/mcp`'s list: every configured server, with where it came from and how many
/// tools the model got from it.
///
/// `McpStatus` cannot answer this: it reports only what the running session
/// actually has, so a server switched off in the file is not in it at all — and
/// the tool count is the model's, not the file's.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn mcp_manage_lists_servers_with_source_and_tool_count() {
    let env = env();
    let (connection, _front_end) = connected_mcp(&env).await;
    let session = connection.session.clone();

    // The count this asserts on is the model's own, read from the session that
    // has it — so this waits for the connection rather than sleeping past it.
    let tools = tools_on_the_model(&connection, &session, "fs").await;

    let Ok(HostReply::McpRows { rows, .. }) = connection
        .control
        .call(HostCommand::McpManage {
            session: session.clone(),
        })
        .await
    else {
        panic!("the management list answers with rows");
    };
    let row = rows
        .iter()
        .find(|row| row.name == "fs")
        .unwrap_or_else(|| panic!("the `.mcp.json` server is listed: {rows:#?}"));
    assert_eq!(
        row.source, "project",
        "it came from this project's own file"
    );
    assert_eq!(
        row.state,
        McpServerState::Connected,
        "the server that answered is the state the row reports"
    );
    assert_eq!(
        row.tool_count,
        tools.len(),
        "the row counts what the model has: {tools:?}"
    );
    // The file it is defined in, so a screen can say where the switch lives.
    let defined_in = env.project.path().join(".mcp.json").display().to_string();
    assert_eq!(
        row.config_path.as_deref(),
        Some(defined_in.as_str()),
        "the row says which file it is defined in"
    );
}

/// `/mcp`'s detail: how that server is reached, and whether it authenticates —
/// the two things a person reads before deciding whether to touch it.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn mcp_detail_reports_transport_and_auth() {
    let env = env();
    let (connection, _front_end) = connected_mcp(&env).await;
    let session = connection.session.clone();
    // The same session the list test judges, so "the same server" is the server
    // that is actually up rather than one the mapping invented.
    let tools = tools_on_the_model(&connection, &session, "fs").await;

    let Ok(HostReply::McpDetail { detail }) = connection
        .control
        .call(HostCommand::McpDetail {
            session: session.clone(),
            server: "fs".into(),
        })
        .await
    else {
        panic!("the detail answers");
    };
    assert_eq!(detail.name, "fs");
    match &detail.transport {
        McpTransport::Stdio { command, args, .. } => {
            assert_eq!(command, "sh", "the program the file names");
            assert!(!args.is_empty(), "and the arguments it is run with");
        }
        other => panic!("a `command` in the file is a stdio server: {other:?}"),
    }
    assert!(
        matches!(&detail.auth, McpAuth::None),
        "this entry configures no OAuth: {:?}",
        detail.auth
    );
    assert_ne!(
        detail.state,
        McpServerState::Disabled,
        "it is enabled in the file"
    );
    assert_eq!(
        detail.tool_count,
        tools.len(),
        "the detail counts what the model has: {tools:?}"
    );
    let defined_in = env.project.path().join(".mcp.json").display().to_string();
    assert_eq!(detail.config_path.as_deref(), Some(defined_in.as_str()));

    // A name nothing configures is `NotFound` rather than a page of blanks: the
    // list is where a person finds the names that do exist.
    assert_eq!(
        connection
            .control
            .call(HostCommand::McpDetail {
                session,
                server: "not-a-server".into(),
            })
            .await,
        Err(HostError::NotFound)
    );
}

/// `/mcp`'s switch: disabling a server writes the file it is defined in, and
/// takes its tools off the session.
///
/// The answer is the refreshed list rather than a receipt, so this judges what
/// the action left behind — and the write is claimed from disk rather than from
/// the interface: a page that said "off" while the file still said "on" would
/// switch the server straight back on at the next start.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn mcp_act_disable_writes_config_and_withdraws() {
    let env = env();
    let (connection, _front_end) = connected_mcp(&env).await;
    let session = connection.session.clone();
    // A tool on the model is the premise of "withdraws": switching off a server
    // that never connected would make the zero below mean nothing.
    let tools = tools_on_the_model(&connection, &session, "fs").await;

    let defined_in = env.project.path().join(".mcp.json");
    // The scaffolding wrote this entry enabled, so the flag found afterwards is
    // this action's writing and not a fixture's.
    let before: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&defined_in).unwrap()).unwrap();
    assert_eq!(before["mcpServers"]["fs"]["disabled"].as_bool(), None);

    let Ok(HostReply::McpRows { rows, .. }) = connection
        .control
        .call(HostCommand::McpAct {
            session: session.clone(),
            server: "fs".into(),
            action: McpAction::Disable,
        })
        .await
    else {
        panic!("the action answers with the refreshed list");
    };
    let row = rows
        .iter()
        .find(|row| row.name == "fs")
        .unwrap_or_else(|| panic!("the `.mcp.json` server is still listed: {rows:#?}"));
    assert_eq!(row.state, McpServerState::Disabled);
    assert_eq!(
        row.tool_count, 0,
        "no tool of it is on the model after the switch: {tools:?}"
    );

    // On disk: the other half of the claim, and the half a restart reads.
    let written = std::fs::read_to_string(&defined_in).expect("the file it was defined in");
    let after: serde_json::Value = serde_json::from_str(&written).expect("still JSON");
    assert_eq!(
        after["mcpServers"]["fs"]["disabled"].as_bool(),
        Some(true),
        "the switch reached the file: {written}"
    );
}

/// Reason text should help users recover without launching a sign-in flow on their behalf.
#[test]
fn provider_readiness_explains_recovery_without_automatically_signing_in() {
    use atomcode::host::readiness_for;

    assert_eq!(
        readiness_for(None),
        HostReply::Readiness {
            ready: true,
            why: None,
            fix: None
        }
    );

    for reason in [
        ProviderUnavailableReason::NotConfigured,
        ProviderUnavailableReason::AuthenticationRequired,
        ProviderUnavailableReason::UnsupportedBuild,
    ] {
        match readiness_for(Some(reason.clone())) {
            HostReply::Readiness { ready, why, fix } => {
                assert!(!ready, "{reason:?}");
                let why = why.expect("an unavailable provider owes the user a reason");
                assert!(!why.trim().is_empty(), "{reason:?}");
                assert!(fix.is_none(), "{reason:?}");
                if reason != ProviderUnavailableReason::UnsupportedBuild {
                    assert!(why.contains("/login") && why.contains("/provider"), "{why}");
                }
            }
            other => panic!("{reason:?} answered with {other:?}"),
        }
    }
}

/// A listed turn says **which** files it changed, not just how many.
///
/// The panel that offers these turns answers "is this the one?" with
/// `parser.rs +484`; `3 files` does not answer it. The contract carried only a
/// count for a while, and the per-file summary the ledger already had was
/// thrown away with a `.len()` on this side.
#[tokio::test]
async fn a_listed_turn_says_which_files_it_changed() {
    use atomcode_capabilities::project_trust::directory::Decision;
    check_listed_write(Decision::Trusted).await;
    check_listed_write(Decision::Restricted).await;
}

#[tokio::test]
async fn explicit_auto_only_lifts_directory_review_for_this_session_until_exit() {
    use atomcode_capabilities::project_trust::directory::{self, Decision};
    use atomcode_host_api::Mode;
    let env = env_with_code_rewind();
    let project = env.project.path().canonicalize().unwrap();
    let dirs = atomcode_capabilities::ProductDirs::new(
        atomcode_config::config::Config::config_dir(),
        atomcode_config::distribution::PROJECT_DIR_NAME,
    );
    directory::set(&dirs, &project, &project, Decision::Restricted).unwrap();
    let saved = directory::list(&dirs).unwrap();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let control = connection.control.clone();
    let enable = HostCommand::EnableAutoForProject {
        session: session.clone(),
    };
    let read = HostCommand::Mode {
        session: session.clone(),
    };
    // An inherited Auto and an explicit selection can have the same mode flag.
    control
        .call(HostCommand::SetMode {
            session: session.clone(),
            mode: Mode::Auto,
        })
        .await
        .unwrap();
    assert!(matches!(
        control.call(read.clone()).await,
        Ok(HostReply::Mode {
            temporary_project_access: false,
            ..
        })
    ));
    control.call(enable.clone()).await.unwrap();
    assert_eq!(
        control.call(read.clone()).await,
        Ok(HostReply::Mode {
            mode: Some(Mode::Auto),
            temporary_project_access: true
        })
    );
    assert_eq!(directory::list(&dirs).unwrap(), saved);
    let written = project.join("auto.txt");
    connection
        .commands
        .send(message(&format!("write {}", written.display())))
        .unwrap();
    let request_or_end = |event: &AgentEvent| {
        matches!(
            event,
            AgentEvent::Request { .. } | AgentEvent::TurnComplete { .. }
        )
    };
    assert!(matches!(
        until(&mut connection, request_or_end).await.last(),
        Some(AgentEvent::TurnComplete { .. })
    ));
    assert_eq!(std::fs::read_to_string(&written).unwrap(), "written\n");
    control
        .call(HostCommand::SetMode {
            session: session.clone(),
            mode: Mode::Ask,
        })
        .await
        .unwrap();
    assert_eq!(
        control.call(read).await,
        Ok(HostReply::Mode {
            mode: Some(Mode::Ask),
            temporary_project_access: false
        })
    );
    let guarded = project.join("guarded.txt");
    connection
        .commands
        .send(message(&format!("write {}", guarded.display())))
        .unwrap();
    let Some(AgentEvent::Request { id, payload, .. }) =
        until(&mut connection, request_or_end).await.pop()
    else {
        panic!("approval not restored")
    };
    assert_eq!(payload["requires_explicit_approval"], true);
    assert!(!guarded.exists());
    connection
        .commands
        .send(AgentCommand::Respond {
            id,
            value: serde_json::json!({"decision":"deny"}),
        })
        .unwrap();
    through_turn(&mut connection).await;
    control.call(enable).await.unwrap();
    let HostReply::SessionChanged { session: other } = control
        .call(HostCommand::NewSession { session })
        .await
        .unwrap()
    else {
        panic!("session did not change")
    };
    assert!(matches!(
        control.call(HostCommand::Mode { session: other }).await,
        Ok(HostReply::Mode {
            temporary_project_access: false,
            mode: Some(Mode::Ask)
        })
    ));
    assert_eq!(directory::list(&dirs).unwrap(), saved);
}

async fn check_listed_write(trust: atomcode_capabilities::project_trust::directory::Decision) {
    use atomcode_capabilities::project_trust::directory::{self, Decision};
    let env = env_with_code_rewind();
    let project = env.project.path().canonicalize().unwrap();
    directory::set(
        &atomcode_capabilities::ProductDirs::new(
            atomcode_config::config::Config::config_dir(),
            atomcode_config::distribution::PROJECT_DIR_NAME,
        ),
        &project,
        &project,
        trust,
    )
    .unwrap();
    let mut connection = connected(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    // Auto writes directly in a trusted project and asks once in a restricted one.
    assert_eq!(
        connection
            .control
            .call(HostCommand::SetMode {
                session: session.clone(),
                mode: atomcode_host_api::Mode::Auto,
            })
            .await,
        Ok(HostReply::Done)
    );
    let written = env.project.path().join("a.txt");
    connection
        .commands
        .send(message(&format!("write {}", written.display())))
        .unwrap();
    let request_or_end = |event: &AgentEvent| {
        matches!(
            event,
            AgentEvent::Request { .. } | AgentEvent::TurnComplete { .. }
        )
    };
    if trust == Decision::Restricted {
        let Some(AgentEvent::Request { id, kind, payload }) =
            until(&mut connection, request_or_end).await.pop()
        else {
            panic!("the write finished without asking for approval");
        };
        let args = payload["args"]
            .as_str()
            .and_then(|args| serde_json::from_str::<serde_json::Value>(args).ok());
        let expected_write = kind == "approval"
            && payload["requires_explicit_approval"] == true
            && payload["tool"] == "write_file"
            && args == Some(serde_json::json!({"file_path": written, "content": "written\n"}));
        assert!(
            !written.try_exists().unwrap(),
            "file written before approval"
        );
        let decision = if expected_write { "allow" } else { "deny" };
        connection
            .commands
            .send(AgentCommand::Respond {
                id,
                value: serde_json::json!({"decision": decision}),
            })
            .unwrap();
        assert!(expected_write, "unexpected request: {kind} {payload}");
    }
    let Some(AgentEvent::TurnComplete {
        turn: Some(write_turn),
        ..
    }) = until(&mut connection, request_or_end).await.pop()
    else {
        panic!("unexpected approval request or missing write turn");
    };
    assert_eq!(std::fs::read_to_string(&written).unwrap(), "written\n");
    // A second turn, so the first one's checkpoint has a later tree to be
    // compared against.
    connection.commands.send(message("two")).unwrap();
    assert!(matches!(
        until(&mut connection, request_or_end).await.last(),
        Some(AgentEvent::TurnComplete { .. })
    ));
    quiet(&mut connection).await;

    let Ok(HostReply::RewindPoints { points, .. }) = connection
        .control
        .call(HostCommand::RewindPoints {
            session: session.clone(),
        })
        .await
    else {
        panic!("rewind points");
    };
    assert!(
        points.iter().any(|point| point.turn == write_turn
            && point.changes.iter().any(|file| file.path == "a.txt")),
        "a.txt must be listed on the write turn: {points:#?}"
    );
}

/// Throwing a stored session away — what the resume panel's second Delete does.
///
/// Two refusals matter more than the deletion itself: the session being had is
/// refused (a runtime is writing to those files, and a person cannot have meant
/// "delete the conversation I am in"), and a name nothing stored is `NotFound`
/// rather than a silent success.
#[tokio::test]
async fn a_stored_session_is_deleted_but_never_the_live_one() {
    let env = env();
    let mut connection = connected(&env).await;
    let live = connection.session.clone();
    connection.commands.send(message("first words")).unwrap();
    through_turn(&mut connection).await;

    // A second session, so there is one to delete that is not the live one.
    let Ok(HostReply::SessionChanged { session: second }) = connection
        .control
        .call(HostCommand::NewSession {
            session: live.clone(),
        })
        .await
    else {
        panic!("a new session");
    };
    let _ = quiet(&mut connection).await;
    connection.commands.send(subscribe(&second)).unwrap();
    connection.commands.send(message("second words")).unwrap();
    through_turn(&mut connection).await;

    assert_eq!(
        connection
            .control
            .call(HostCommand::DeleteSession {
                session: second.clone(),
            })
            .await,
        Err(HostError::SessionInUse { id: second.clone() }),
        "the session being had is refused"
    );
    assert_eq!(
        connection
            .control
            .call(HostCommand::DeleteSession {
                session: "nothing-stored-under-this".into(),
            })
            .await,
        Err(HostError::NotFound),
        "and a name nothing stored is not a silent success"
    );

    assert_eq!(
        connection
            .control
            .call(HostCommand::DeleteSession {
                session: live.clone(),
            })
            .await,
        Ok(HostReply::Done),
        "the one that is only on disk goes"
    );
    let Ok(HostReply::Sessions { sessions, .. }) = connection
        .control
        .call(HostCommand::ListSessions { working_dir: None })
        .await
    else {
        panic!("a listing");
    };
    assert!(
        !sessions.iter().any(|s| s.id == live),
        "and it is gone from the listing: {sessions:#?}"
    );
}

/// What a stored session last talked about — the resume panel's preview.
///
/// Read out of the log, not by opening the session: looking at a conversation
/// must not start it. Both halves of the exchange, and the person's own words
/// are what tell them whether this is the one.
#[tokio::test]
async fn a_stored_session_says_what_it_last_talked_about() {
    let env = env();
    let mut connection = connected(&env).await;
    let first = connection.session.clone();
    connection
        .commands
        .send(message("port the quantizer to the NPU"))
        .unwrap();
    through_turn(&mut connection).await;

    // Move off it, so what is previewed is a session on disk rather than the
    // live one.
    let Ok(HostReply::SessionChanged { session: _ }) = connection
        .control
        .call(HostCommand::NewSession {
            session: first.clone(),
        })
        .await
    else {
        panic!("a new session");
    };
    let _ = quiet(&mut connection).await;

    let Ok(HostReply::SessionPreview { lines }) = connection
        .control
        .call(HostCommand::PreviewSession {
            session: first.clone(),
        })
        .await
    else {
        panic!("a preview");
    };
    let shown = lines.join("\n");
    assert!(
        shown.contains("port the quantizer to the NPU"),
        "the person's own words are in it: {shown}"
    );
    assert!(
        lines.len() >= 2,
        "and both halves of the exchange: {lines:#?}"
    );
    // Which model it was with, first — the thing a person checks before
    // deciding to go back to a conversation. Read off the log's own
    // `RequestHeader`, so a session that switched models shows the one it
    // ended on. (The PROVIDER is deliberately absent: it is not a fact
    // anywhere, and guessing one from the model's name would be inventing it.)
    let asked_model = env
        .script
        .requests
        .lock()
        .unwrap()
        .first()
        .map(|(model, _)| model.clone())
        .expect("a request went out");
    assert!(
        lines[0].contains(&asked_model),
        "the model leads the preview (wanted {asked_model}): {lines:#?}"
    );

    assert_eq!(
        connection
            .control
            .call(HostCommand::PreviewSession {
                session: "nothing-stored-under-this".into(),
            })
            .await,
        Err(HostError::NotFound),
        "a name nothing stored is not an empty preview"
    );
}

/// What was typed into this project before comes back on the up-arrow, even
/// from a session that has since been closed.
///
/// The gap this closes: a new session started in the same project knew nothing
/// about what had been typed into it yesterday, so the history began empty
/// every morning. Folded from the sessions own logs rather than kept in a file
/// beside them, which is what makes an undone turn stay undone here.
#[tokio::test]
async fn what_was_typed_in_this_project_before_is_offered_again() {
    let env = env();
    let mut connection = connected(&env).await;
    let first = connection.session.clone();

    connection
        .commands
        .send(message("teach the parser about raw strings"))
        .unwrap();
    through_turn(&mut connection).await;

    let Ok(HostReply::SessionChanged { session: second }) = connection
        .control
        .call(HostCommand::NewSession {
            session: first.clone(),
        })
        .await
    else {
        panic!("a new session");
    };
    let _ = quiet(&mut connection).await;
    connection.commands.send(message("now the lexer")).unwrap();
    through_turn(&mut connection).await;

    let Ok(HostReply::History { entries }) = connection
        .control
        .call(HostCommand::History {
            session: second.clone(),
            limit: 200,
        })
        .await
    else {
        panic!("a history");
    };
    assert!(
        entries.iter().any(|line| line.contains("raw strings")),
        "the earlier session's line is offered: {entries:#?}"
    );
    assert!(
        !entries.iter().any(|line| line.contains("now the lexer")),
        "and this session's own is not, the composer already folds it: {entries:#?}"
    );
}

/// `/sync`: this session, shared. A viewer that joins the hub sees the same
/// conversation — the words typed here included.
///
/// The three joints are what this pins: the runtime is handed to the hub (so a
/// viewer can join at all), its events reach the hub (so the viewer sees the
/// turn), and what is typed here is echoed (so the viewer sees the question,
/// not only the answer). The last one is the one that goes quietly wrong: the
/// browser learns about a person's own message from the hub, never from the
/// facts.
#[tokio::test]
async fn a_shared_session_is_the_same_conversation_for_a_viewer() {
    let env = env();
    // A configuration with a model in it: sharing names the selection the hub
    // binds, and a runtime with none has nothing to share.
    let config_path = env._home.path().join("config.toml");
    std::fs::write(
        &config_path,
        r#"
default_model = "custom/a"

[provider_accounts.custom]
provider = "openai-compatible"
base_url = "https://example.invalid/v1"
api_key = "k"

[models."custom/a"]
account = "custom"
model = "vendor-a"
"#,
    )
    .unwrap();

    let mut connection = connected(&env).await;
    atomcode::tui_share::attach(&config_path)
        .await
        .expect("the session is shared");
    assert!(atomcode::tui_share::sharing());

    // A viewer joins, the way the browser does.
    let join = atomcode_daemon::native_live::join().expect("a viewer can join");
    let mut seen = join.receiver;

    connection.commands.send(message("shared words")).unwrap();
    through_turn(&mut connection).await;

    let mut echoed = false;
    let mut events = 0usize;
    while let Ok(observation) = seen.try_recv() {
        events += 1;
        if let atomcode_daemon::live_hub::LiveViewEvent::InputAccepted { input, .. } =
            &observation.event
        {
            echoed |= input.text == "shared words";
        }
    }
    assert!(echoed, "the viewer sees what was typed here");
    // 远端那一侧的「模式」徽标读的是 daemon 里的一个全局值,不是事件流。挂上时
    // 它就该对,之后跟着换——否则手机上写着 build,而这台机器在 plan 里。
    assert_eq!(
        atomcode_daemon::live_current_approval_mode(),
        atomcode_coding::RuntimeMode::Build,
        "挂上时就是这个会话真正在的模式"
    );
    connection
        .control
        .call(HostCommand::SetMode {
            session: connection.session.clone(),
            mode: atomcode_host_api::Mode::Plan,
        })
        .await
        .expect("switching mode");
    let mut badge = atomcode_daemon::live_current_approval_mode();
    for _ in 0..50 {
        if badge == atomcode_coding::RuntimeMode::Plan {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        badge = atomcode_daemon::live_current_approval_mode();
    }
    assert_eq!(
        badge,
        atomcode_coding::RuntimeMode::Plan,
        "换了模式,远端的徽标跟着换"
    );

    assert!(events > 1, "and the turn it started: {events} events");

    assert!(
        atomcode::tui_share::detach().expect("stops"),
        "and it can be stopped"
    );
    assert!(!atomcode::tui_share::sharing());
}

/// 出厂 `--tui` 那条接线上,一句中途插进去的话拿得到它自己的回执。
///
/// TUI 的 steer 面板按回执对账:被某个回合收下(`AgentEvent::Accepted`,
/// `crates/atomcode-tui/src/plugin.rs:4179-4190`)就摘行,被停止收走
/// (`Rejected { NotRunning }`,同文件 `4203-4219`)就交还输入框。终端上 TUI 发的
/// 正是 `AgentCommand::Tagged { id: "tui-N" }`(`plugin.rs:338-366`)。
///
/// 这一条量前半:回执里"折进了正在跑的哪个回合"是不是真话 —— `steered` 与
/// `turn` 都得有,而且要和开回合的那句分得开。
#[tokio::test]
async fn a_mid_turn_submit_is_acknowledged_by_the_turn_that_folds_it() {
    let env = env();
    let mut connection = connected(&env).await;

    // 一个停在等人答话上的回合:模型要一个答案,回合就走不下去 —— 这是"回合在
    // 跑、而还有空档能插话"的确定性写法,比等一个 sleep 稳。
    connection.commands.send(tagged("tui-1", "ask me")).unwrap();
    let mut said = Vec::new();
    let id = loop {
        match tokio::time::timeout(Duration::from_secs(10), connection.events.recv()).await {
            Ok(Some(AgentEvent::Request { id, .. })) => break id,
            Ok(Some(event)) => said.push(event),
            other => panic!("no question: {other:?}"),
        }
    };

    // 回合中插一句,再把那个答案给回去:下一个 step 才会来领它。
    connection
        .commands
        .send(tagged("tui-2", "QUEUED-b2"))
        .unwrap();
    connection
        .commands
        .send(AgentCommand::Respond {
            id,
            value: serde_json::json!({ "declined": false, "selected": ["pistachio"] }),
        })
        .unwrap();

    said.extend(
        until(&mut connection, |e| {
            matches!(
                e,
                AgentEvent::Accepted { command, steered: true, turn: Some(_), .. }
                    if command == "tui-2"
            )
        })
        .await,
    );
    said.extend(through_turn(&mut connection).await);

    let claimed: Vec<(String, Option<u64>, bool)> = said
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
    assert!(
        claimed
            .iter()
            .any(|(command, turn, steered)| command == "tui-1" && !*steered && turn.is_some()),
        "开回合的那句要说「我开的」(`steered: false`)并带回回合号;\
         它和下面那句必须分得开,而旧回执两边都是 `turn: None, steered: false`。\
         这条出厂接线上实际收到的:\n{claimed:#?}\n全部事件:\n{said:#?}"
    );
}

/// 被停止收走的那句,回执会有人认领 —— 面板靠这一条把话交还输入框。
///
/// 这正是出厂路径上一直缺的一条:`Moment::withdrawn` 只有 `Rejected` 一个来源
/// (`crates/atomcode-tui/src/plugin.rs:4203-4219` → `host.rs` 的
/// `withdraw_queued`),没有它,停止时排队的几行是被 `clear_steering` 丢掉,
/// 而不是交还。
#[tokio::test]
async fn a_stop_answers_the_send_it_withdrew_on_the_shipped_front_end() {
    let env = env();
    let mut connection = connected(&env).await;

    // 一个不会结束的回合:provider 对 `hang` 的流永不产出,所以后面那一句一定
    // 还在 inbox 里等着 —— 停止收走的正是它。`turn: Some(..)` 是"有回合把它
    // 收下了"的诚实信号,比等投影出来的 `TurnStarted` 稳。
    connection.commands.send(tagged("tui-1", "hang")).unwrap();
    let mut said = until(
        &mut connection,
        |e| matches!(e, AgentEvent::Accepted { command, turn: Some(_), .. } if command == "tui-1"),
    )
    .await;

    connection
        .commands
        .send(tagged("tui-2", "QUEUED-b2"))
        .unwrap();
    connection.commands.send(AgentCommand::Cancel).unwrap();
    said.extend(
        until(&mut connection, |e| {
            matches!(e, AgentEvent::TurnComplete { .. })
        })
        .await,
    );
    said.extend(quiet(&mut connection).await);

    let refused: Vec<(String, String)> = said
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Rejected { command, error } => {
                Some((command.clone(), format!("{error:?}")))
            }
            _ => None,
        })
        .collect();
    assert!(
        refused
            .iter()
            .any(|(command, error)| command == "tui-2" && error.contains("NotRunning")),
        "被收走的那句该被 `Rejected {{ NotRunning }}` 认领,不然驱动器手里那本\
         `Moment::withdrawn` 永远是空的,面板上的话就是丢而不是交还。\
         这条出厂接线上实际收到的:\n{refused:#?}\n全部事件:\n{said:#?}"
    );
    // 而且它是被收走的,不是被某个回合收下的:认领它的只能是停止。若这里出现
    // 一条 `Accepted`,面板会把它当"已经给过模型"摘掉 —— 话照样丢。
    assert!(
        !said
            .iter()
            .any(|e| matches!(e, AgentEvent::Accepted { command, .. } if command == "tui-2")),
        "它没被任何回合收下:\n{said:#?}"
    );
    assert!(
        !refused.iter().any(|(command, _)| command == "tui-1"),
        "还在跑的那句不是被收走的:\n{refused:#?}"
    );
}

/// A factory whose first build is refused the way a source build refuses the
/// AtomGit gateway, and every later one serves.
struct GatewayGap {
    script: Arc<Script>,
    refused: std::sync::atomic::AtomicBool,
}

impl CodingProviderFactory for GatewayGap {
    fn build(
        &self,
        config: &CodingAgentConfig,
        _session_id: Option<&str>,
    ) -> Result<Arc<dyn LlmProvider>, ProviderBuildError> {
        if !self.refused.swap(true, Ordering::SeqCst) {
            return Err(ProviderBuildError::SourceBuildGatewayUnsupported {
                base_url: config.base_url.clone(),
            });
        }
        Ok(Arc::new(Scripted {
            script: self.script.clone(),
            model: config.model.clone(),
        }))
    }
}

/// A host whose runtime starts with no provider that can serve, and the
/// handle to give it one later.
async fn started_without_a_provider(
    env: &Env,
) -> (HostConnection, atomcode_coding::CodingRuntimeHandle) {
    started_without_a_provider_on(env, false).await
}

/// [`started_without_a_provider`], connected the way the full-screen UI
/// connects (`connect_screen`) when `screen`.
async fn started_without_a_provider_on(
    env: &Env,
    screen: bool,
) -> (HostConnection, atomcode_coding::CodingRuntimeHandle) {
    let front_end = FrontEnd::new();
    let mut agent = CodingAgentConfig::new(
        "key",
        "https://llm-api.atomgit.com/v1",
        "scripted",
        env.project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    agent.interactive = true;
    let start = CodingRuntimeStart {
        agent: agent.clone(),
        prepare: PrepareOptions {
            prompt_overrides: Default::default(),
            request_user_input: true,
            session: SessionMode::Fresh,
            tools: true,
            read_only: false,
            skill_dirs: Some(Vec::new()),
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
            subagents: SubagentPolicy::Disabled,
            grants: None,
            rate_limit_source: None,
            front_end: Some(front_end.clone()),
            restrict_undecided_projects: false,
            review_delegate: None,
            host_plugins: Default::default(),
            identity: Default::default(),
        },
        provider_factory: Arc::new(GatewayGap {
            script: env.script.clone(),
            refused: Default::default(),
        }),
        plugin_hooks: Arc::new(StaticPluginHookSource::default()),
        image_preprocessor: None,
    };
    let runtime = CodingRuntime::start_with_bootstrap(
        start,
        atomcode_coding::ProviderBootstrap::RecoverAuthentication,
    )
    .await
    .expect("a runtime waiting for a provider still starts");
    let handle = runtime.handle.clone();
    let connection = if screen {
        connect_screen(runtime, front_end, agent, None)
    } else {
        connect(runtime, front_end, agent, None)
    };
    (connection.expect("connects once"), handle)
}

fn errors(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Error { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

/// A screen that opened while no provider could serve still shows its session
/// once one can.
///
/// The screen subscribes when it opens. With no provider there is no App yet,
/// and the subscription used to be refused — which the screen showed as a bare
/// "the agent cannot take commands now" under the real reason, and never asked
/// again. So after `/model` found a provider that serves, the turn ran and the
/// screen was sent none of the session's facts: not even the person's own
/// message.
#[tokio::test]
async fn a_screen_that_opened_before_any_provider_is_fed_once_one_serves() {
    let env = env();
    let (mut connection, handle) = started_without_a_provider(&env).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    let opening = quiet(&mut connection).await;
    assert_eq!(
        errors(&opening).len(),
        1,
        "the reason, said once, and no refusal of the subscription: {opening:#?}"
    );

    let serves = CodingAgentConfig::new(
        "key",
        "https://example.test/v1",
        "ready",
        ".",
        atomcode_coding::config::product_dirs_from_env(),
    );
    handle.reassemble_provider(serves).await.unwrap();
    connection.commands.send(message("hello")).unwrap();
    let turn = through_turn(&mut connection).await;
    assert_eq!(
        user_messages(&turn, &session),
        vec!["hello".to_string()],
        "the session's facts reach the screen that asked before: {turn:#?}"
    );
    assert!(
        turn.iter()
            .any(|e| matches!(e, AgentEvent::Described { .. })),
        "and it is told what it follows first: {turn:#?}"
    );
}

/// Why no provider serves is said once in the conversation.
///
/// A connection that asks nothing (ACP) hears it as the runtime's line. Asking
/// `Readiness` then is a question about now and is answered with the reason,
/// but it adds no second line. A turn typed meanwhile is refused in the same
/// words, not in the runtime's English.
#[tokio::test]
async fn why_no_provider_serves_is_said_once_and_a_refused_turn_says_the_same() {
    let env = env();
    let (mut connection, _handle) = started_without_a_provider(&env).await;
    let said = errors(&quiet(&mut connection).await);
    assert_eq!(said.len(), 1, "{said:?}");

    let readiness = connection
        .control
        .call(HostCommand::Readiness {
            session: connection.session.clone(),
        })
        .await
        .unwrap();
    match readiness {
        HostReply::Readiness {
            ready: false,
            why: Some(why),
            ..
        } => assert_eq!(vec![why], said, "the answer is the same sentence"),
        other => panic!("not ready, with the reason: {other:?}"),
    }
    assert!(
        errors(&quiet(&mut connection).await).is_empty(),
        "and asking added no second line"
    );

    connection.commands.send(message("hello")).unwrap();
    let refused = errors(&quiet(&mut connection).await);
    assert_eq!(refused, said, "the refusal is the sentence already said");
}

/// The full-screen UI does not get the startup reason as a line at the top of
/// an empty conversation: it asks `Readiness` and keeps the answer on its
/// status row, so the runtime's startup event counts as said. The page opens
/// as it does anywhere else, with the reason under it.
#[tokio::test]
async fn the_screen_hears_why_no_provider_serves_from_readiness_not_as_a_line() {
    let env = env();
    let (mut connection, _handle) = started_without_a_provider_on(&env, true).await;
    let said = errors(&quiet(&mut connection).await);
    assert!(said.is_empty(), "no line at the top: {said:?}");

    match connection
        .control
        .call(HostCommand::Readiness {
            session: connection.session.clone(),
        })
        .await
        .unwrap()
    {
        HostReply::Readiness {
            ready: false,
            why: Some(why),
            ..
        } => assert!(!why.trim().is_empty()),
        other => panic!("not ready, with the reason: {other:?}"),
    }

    // A turn typed meanwhile is still refused out loud.
    connection.commands.send(message("hello")).unwrap();
    assert_eq!(errors(&quiet(&mut connection).await).len(), 1);
}

/// A provider that comes back by a reload and then goes again is said again.
///
/// `/login` and onboarding bring a provider back through `Reload` — a
/// reprepare, which reports `Reconfigured` and not `ProviderChanged`. The
/// "said once" memory was only cleared by the latter, so after a reload the
/// same reason going again was taken for the one already said, and the screen
/// never heard that the provider had gone.
#[tokio::test]
async fn a_provider_back_by_a_reload_that_goes_again_is_said_again() {
    let env = env();
    let (mut connection, handle) = started_without_a_provider(&env).await;
    assert_eq!(errors(&quiet(&mut connection).await).len(), 1);

    let serves = CodingAgentConfig::new(
        "key",
        "https://example.test/v1",
        "ready",
        env.project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    handle.reprepare_config(serves).await.unwrap();
    let _ = quiet(&mut connection).await;

    handle
        .deactivate_provider(ProviderUnavailableReason::UnsupportedBuild)
        .await
        .unwrap();
    let said = errors(&quiet(&mut connection).await);
    assert_eq!(said.len(), 1, "going again is news: {said:?}");
}

/// `/model` switches, but the selection cannot be written down (the note says
/// so: switched for this run). An unrelated reload afterwards — a plugin
/// installed, MCP reloaded — must not pull the session back to the file's old
/// model partway through the run: the file did not change, so nothing is
/// re-read.
#[tokio::test]
async fn a_switch_that_could_not_be_written_down_survives_an_unrelated_reload() {
    let env = env();
    let config = Arc::new(FileLike {
        dir: env.project.path().to_path_buf(),
        model: Mutex::new("glm5.3-flash".into()),
        read_only: true,
    });
    let (mut connection, _fe) =
        connected_as(&env, SubagentPolicy::Disabled, Some(config.clone())).await;
    let session = connection.session.clone();
    let model_used = |env: &Env| -> String {
        env.script
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .0
            .clone()
    };
    let switched = connection
        .control
        .call(HostCommand::SwitchModel {
            session: session.clone(),
            model: "deepseek-flash".into(),
        })
        .await
        .unwrap();
    assert!(
        matches!(switched, HostReply::DoneWithNote { .. }),
        "the note says it was not kept: {switched:?}"
    );
    connection
        .control
        .call(HostCommand::Reload {
            session: session.clone(),
        })
        .await
        .unwrap();
    connection.commands.send(message("a")).unwrap();
    through_turn(&mut connection).await;
    assert_eq!(
        model_used(&env),
        "deepseek-flash",
        "still on the model it was switched to"
    );
}

/// Explicit login must adopt the saved default even when a capability-only
/// reload intentionally preserves a runtime selection and the file is unchanged.
#[tokio::test]
async fn signing_in_adopts_the_saved_default_even_when_the_fingerprint_is_unchanged() {
    let env = env();
    let config = Arc::new(FileLike {
        dir: env.project.path().to_path_buf(),
        model: Mutex::new("lumen-alpha".into()),
        read_only: true,
    });
    let (mut connection, front_end) =
        connected_as(&env, SubagentPolicy::Disabled, Some(config)).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    quiet(&mut connection).await;
    connection
        .control
        .call(HostCommand::SwitchModel {
            session: session.clone(),
            model: "glm5.3-flash".into(),
        })
        .await
        .unwrap();
    connection.commands.send(message("before login")).unwrap();
    through_turn(&mut connection).await;
    let apps = front_end.apps_fed();
    assert_eq!(
        env.script.requests.lock().unwrap().last().unwrap().0,
        "glm5.3-flash"
    );

    assert_eq!(
        connection
            .control
            .call(HostCommand::SignIn {
                session: session.clone(),
            })
            .await,
        Ok(HostReply::Done)
    );
    connection.commands.send(message("after login")).unwrap();
    let seen = through_turn(&mut connection).await;
    assert_eq!(
        env.script.requests.lock().unwrap().last().unwrap().0,
        "lumen-alpha"
    );
    assert!(
        env.script
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .1
            .iter()
            .any(|message| message.role == Role::User && message.text == "before login"),
        "login keeps the conversation history"
    );
    assert_eq!(front_end.apps_fed(), apps + 1);
    assert_eq!(connection.session, session);
    assert!(
        seen.iter()
            .any(|e| matches!(e, AgentEvent::Described { description }
        if description.model.as_deref() == Some("lumen-alpha"))),
        "the screen learns the new model: {seen:#?}"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_image_skill_invocation_is_one_receipted_user_message() {
    let env = env();
    let skills = env.project.path().join("picture-skills");
    std::fs::create_dir_all(skills.join("picture-probe")).unwrap();
    std::fs::write(
        skills.join("picture-probe/SKILL.md"),
        "---\nname: picture-probe\ndescription: inspect pictures\n---\nPICTURE_SKILL_CONTEXT",
    )
    .unwrap();
    let (mut connection, _) =
        connected_full(&env, SubagentPolicy::Disabled, None, vec![skills]).await;
    let session = connection.session.clone();
    connection.commands.send(subscribe(&session)).unwrap();
    connection
        .commands
        .send(AgentCommand::Invoke {
            id: "picture-command".into(),
            session: session.clone(),
            name: "skills".into(),
            args: "picture-probe inspect [Image #1]".into(),
            images: vec![atomcode_kernel::message::ImageContent {
                media_type: "image/png".into(),
                data: "cGljdHVyZQ==".into(),
            }],
        })
        .unwrap();
    let seen = [
        through_turn(&mut connection).await,
        quiet(&mut connection).await,
    ]
    .concat();
    let users: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Fact(fact) => match &fact.event {
                SessionEvent::UserMessage { images, text, .. } => Some((images, text)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 1, "{seen:#?}");
    assert_eq!(users[0].0.len(), 1);
    assert!(users[0].1.contains("picture-probe"));
    assert_eq!(seen.iter().filter(|e| matches!(e, AgentEvent::Invoked { id, failed: Some(false), queued: true, .. } if id == "picture-command")).count(), 1, "{seen:#?}");
    assert_eq!(seen.iter().filter(|e| matches!(e, AgentEvent::Accepted { command, .. } if command == "picture-command")).count(), 1, "{seen:#?}");
    connection.commands.send(AgentCommand::Shutdown).unwrap();
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn cancelling_an_image_skill_does_not_wait_for_the_vision_helper() {
    struct WaitingVision(Arc<tokio::sync::Notify>);
    #[async_trait::async_trait]
    impl atomcode_coding::runtime::ImagePreprocessor for WaitingVision {
        async fn preprocess(
            &self,
            _text: String,
            _images: Vec<atomcode_kernel::message::ImageContent>,
            _vision: bool,
            _session: Option<String>,
        ) -> (
            atomcode_coding::UserInput,
            Option<atomcode_coding::runtime::VisionNotice>,
        ) {
            self.0.notify_one();
            std::future::pending().await
        }
    }
    let env = env();
    let skills = env.project.path().join("cancel-picture-skills");
    std::fs::create_dir_all(skills.join("picture-probe")).unwrap();
    std::fs::write(
        skills.join("picture-probe/SKILL.md"),
        "---\nname: picture-probe\ndescription: inspect pictures\n---\nCANCEL_SKILL_CONTEXT",
    )
    .unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let (mut connection, _) = started_with_vision(
        &env,
        SubagentPolicy::Disabled,
        None,
        vec![skills],
        false,
        Some(Arc::new(WaitingVision(entered.clone()))),
    )
    .await;
    let session = connection.session.clone();
    connection
        .commands
        .send(AgentCommand::Invoke {
            id: "cancel-picture".into(),
            session,
            name: "skills".into(),
            args: "picture-probe inspect".into(),
            images: vec![atomcode_kernel::message::ImageContent {
                media_type: "image/png".into(),
                data: "not-sent".into(),
            }],
        })
        .unwrap();
    entered.notified().await;
    connection.commands.send(AgentCommand::Cancel).unwrap();
    let seen = until(&mut connection, |event| matches!(event, AgentEvent::Invoked { id, failed: Some(true), queued: false, .. } if id == "cancel-picture")).await;
    assert!(!seen.iter().any(|event| matches!(event, AgentEvent::Fact(fact) if matches!(fact.event, SessionEvent::UserMessage { .. }))));
    assert!(env.script.requests.lock().unwrap().is_empty());
    connection.commands.send(AgentCommand::Shutdown).unwrap();
}

/// Browser setup uses the host's configured product tree and rejects stale
/// sessions before resolving or launching any executable. No GUI is involved.
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial(atomcode_home)]
async fn browser_setup_is_addressed_and_does_not_mutate_the_live_runtime() {
    use atomcode_host_api::BrowserAction;
    let env = env();
    let connection = connected(&env).await;
    let session = connection.session.clone();
    assert_eq!(
        connection
            .control
            .call(HostCommand::Browser {
                session: "not-this-session".into(),
                action: BrowserAction::Enable,
            })
            .await,
        Err(HostError::NotFound)
    );
    let before = env.script.built.lock().unwrap().len();
    for action in [BrowserAction::Status, BrowserAction::Disable] {
        let reply = connection
            .control
            .call(HostCommand::Browser {
                session: session.clone(),
                action,
            })
            .await
            .unwrap();
        assert!(matches!(reply, HostReply::DoneWithNote { note } if note.contains("Browser Use")));
    }
    assert!(!env._home.path().join("mcp.json").exists());
    assert_eq!(
        env.script.built.lock().unwrap().len(),
        before,
        "no implicit runtime rebuild"
    );
}

/// A real browser MCP mutation goes through the actual runtime approval seam.
/// Denial must prevent even the first local HTTP request.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(atomcode_home)]
#[ignore = "requires an explicitly installed browser backend; local controlled acceptance"]
async fn a_real_browser_navigation_can_be_denied_before_external_effects() {
    browser_navigation_denial(false).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial(atomcode_home)]
#[ignore = "requires ATOMCODE_BROWSER_ORIGIN_TEST_ROOT, pinned runtime and Chrome; controlled runtime approval"]
async fn a_scoped_browser_navigation_can_be_denied_before_external_effects() {
    tokio::time::resume();
    browser_navigation_denial(true).await;
}

#[cfg(unix)]
async fn browser_navigation_denial(scoped: bool) {
    let env = env();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let command = if scoped {
        atomcode::browser_cmd::BrowserCli::Enable {
            server: None,
            node: None,
            scope: atomcode::browser_cmd::OriginArgs {
                origin_backend: Some(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../integrations/browser-origin-scope/backend.cjs")
                        .canonicalize()
                        .unwrap(),
                ),
                backend_root: Some(
                    std::env::var_os("ATOMCODE_BROWSER_ORIGIN_TEST_ROOT")
                        .expect("explicit installed package root")
                        .into(),
                ),
                allowed_origins: vec![format!("http://{address}")],
                ..Default::default()
            },
        }
    } else {
        atomcode::browser_cmd::BrowserCli::Enable {
            server: Some(
                std::env::var_os("ATOMCODE_BROWSER_TEST_SERVER")
                    .expect("explicit installed cli.js")
                    .into(),
            ),
            node: None,
            scope: Default::default(),
        }
    };
    atomcode::browser_cmd::execute(&dirs, command)
        .await
        .unwrap();
    let (mut connection, _) = started(
        &env,
        SubagentPolicy::Disabled,
        None,
        vec![dirs.user().join("skills")],
        true,
    )
    .await;
    let session = connection.session.clone();
    assert!(tools_on_the_model(&connection, &session, "browser-use")
        .await
        .iter()
        .any(|name| name.contains("browser_navigate")));
    connection
        .control
        .call(HostCommand::SetMode {
            session,
            mode: atomcode_host_api::Mode::Ask,
        })
        .await
        .unwrap();
    connection
        .commands
        .send(message(&format!("打开网页 http://{address}/")))
        .unwrap();
    let (id, kind) = loop {
        match tokio::time::timeout(Duration::from_secs(15), connection.events.recv()).await {
            Ok(Some(AgentEvent::Request { id, kind, .. })) => break (id, kind),
            Ok(Some(_)) => continue,
            other => panic!("no browser approval: {other:?}"),
        }
    };
    assert_eq!(kind, "approval");
    assert!(
        env.script
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|(_, messages)| messages.iter().any(|message| message
                .text
                .contains("Use only the configured `browser-use` MCP tools"))),
        "ordinary webpage request automatically loads installed browser guidance"
    );
    connection
        .commands
        .send(AgentCommand::Respond {
            id,
            value: serde_json::json!({"decision":"deny"}),
        })
        .unwrap();
    through_turn(&mut connection).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "denied browser navigation reached the web server"
    );
    // The same ordinary-language task can execute after a normal Allow once.
    // A local fixture independently witnesses the browser request.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let served = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        let n = socket.read(&mut request).await.unwrap();
        assert!(request[..n].starts_with(b"GET / HTTP/1.1"));
        let page = b"<html><title>Automatic browser acceptance</title><body>Local browser fixture</body></html>";
        let header = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", page.len());
        socket.write_all(header.as_bytes()).await.unwrap();
        socket.write_all(page).await.unwrap();
    });
    connection
        .commands
        .send(message(&format!("打开网页 http://{address}/")))
        .unwrap();
    let id = loop {
        match tokio::time::timeout(Duration::from_secs(15), connection.events.recv()).await {
            Ok(Some(AgentEvent::Request { id, kind, .. })) => {
                assert_eq!(kind, "approval");
                break id;
            }
            Ok(Some(_)) => continue,
            other => panic!("no browser approval for allowed task: {other:?}"),
        }
    };
    connection
        .commands
        .send(AgentCommand::Respond {
            id,
            value: serde_json::json!({"decision":"allow"}),
        })
        .unwrap();
    let ended = through_turn(&mut connection).await;
    assert!(ended.iter().any(|event| matches!(event, AgentEvent::ToolStarted { call } if call.name == "mcp__browser-use__browser_navigate")));
    assert!(
        ended
            .iter()
            .any(|event| matches!(event, AgentEvent::ToolResult { result } if !result.is_error)),
        "allowed ordinary-language task completes through real browser tools"
    );
    tokio::time::timeout(Duration::from_secs(5), served)
        .await
        .unwrap()
        .unwrap();
    connection.commands.send(AgentCommand::Shutdown).unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial(atomcode_home)]
async fn browser_origin_setup_is_host_local_and_never_implicitly_reloads() {
    use atomcode_host_api::BrowserAction;
    use std::os::unix::fs::PermissionsExt;
    tokio::time::resume();
    let env = env();
    let connection = connected(&env).await;
    let before = env.script.built.lock().unwrap().len();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let script = env._home.path().join("scope backend.cjs");
    std::fs::write(&script, "fixture").unwrap();
    let package = env._home.path().join("installed package");
    std::fs::create_dir(&package).unwrap();
    std::fs::write(package.join("cli.js"), "fixture").unwrap();
    let node = env._home.path().join("scope node");
    let put_node = |count: usize| {
        let report = serde_json::json!({"version":1,"kind":"doctor","browser_launched":false,"capability":"atomcode/browser-origin-scope","mcp":"0.0.85","playwright":"1.66.0-alpha-2026-11-09","allowed_origin_count":count,"downloads":"deny-artifacts","uploads":"deny","full_cdp_access":"deny"});
        std::fs::write(&node,format!("#!/bin/sh\nif [ \"$#\" = 1 ] && [ \"$1\" = --version ]; then echo v22.0.0; exit 0; fi\nfor arg do if [ \"$arg\" = --doctor ]; then printf '%s' '{report}'; exit 0; fi; done\necho 'Version 0.0.85'\n")).unwrap();
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    put_node(1);
    atomcode::browser_cmd::execute(
        &dirs,
        atomcode::browser_cmd::BrowserCli::Enable {
            server: None,
            node: Some(node.clone()),
            scope: atomcode::browser_cmd::OriginArgs {
                origin_backend: Some(script),
                backend_root: Some(package),
                allowed_origins: vec!["https://initial.test".into()],
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    let policy_file = env._home.path().join("trusted browser policy.json");
    std::fs::write(&policy_file, r#"{"version":2,"origins":{"https://download.test":{"access":"allow","downloads":"allow"}}}"#).unwrap();
    let report = serde_json::json!({"version":2,"kind":"doctor","browser_launched":false,"capability":"atomcode/browser-origin-scope","mcp":"0.0.85","playwright":"1.66.0-alpha-2026-11-09","allowed_origin_count":1,"downloads":"controlled-http-unauthenticated","uploads":"deny","full_cdp_access":"deny"});
    std::fs::write(&node, format!("#!/bin/sh\nif [ \"$#\" = 1 ] && [ \"$1\" = --version ]; then echo v22.0.0; exit 0; fi\nprintf '%s' '{report}'\n")).unwrap();
    let reply = connection
        .control
        .call(HostCommand::Browser {
            session: connection.session.clone(),
            action: BrowserAction::EnablePolicyFile {
                path: policy_file.to_str().unwrap().into(),
            },
        })
        .await
        .unwrap();
    assert!(matches!(reply, HostReply::DoneWithNote { .. }));
    let source: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dirs.user().join("mcp.json")).unwrap())
            .unwrap();
    assert_eq!(source["mcpServers"]["browser-use"]["originScope"], 2);
    assert_eq!(
        source["mcpServers"]["browser-use"]["requiredExperimentalCapabilities"]
            ["atomcode/browser-origin-scope"],
        2
    );
    assert_eq!(
        env.script.built.lock().unwrap().len(),
        before,
        "policy setup must not reload the runtime"
    );
    // The same host/slash path accepts v3 without widening an existing filter.
    std::fs::write(
        &policy_file,
        r#"{"version":3,"origins":{"https://upload.test":{"access":"allow","uploads":"allow"}}}"#,
    )
    .unwrap();
    let report = serde_json::json!({"version":3,"kind":"doctor","browser_launched":false,"capability":"atomcode/browser-origin-scope","mcp":"0.0.85","playwright":"1.66.0-alpha-2026-11-09","allowed_origin_count":1,"downloads":"deny-artifacts","uploads":"controlled-staged-http-unauthenticated","full_cdp_access":"deny"});
    std::fs::write(&node, format!("#!/bin/sh\nif [ \"$#\" = 1 ] && [ \"$1\" = --version ]; then echo v22.0.0; exit 0; fi\nprintf '%s' '{report}'\n")).unwrap();
    let reply = connection
        .control
        .call(HostCommand::Browser {
            session: connection.session.clone(),
            action: BrowserAction::EnablePolicyFile {
                path: policy_file.to_str().unwrap().into(),
            },
        })
        .await
        .unwrap();
    assert!(matches!(reply, HostReply::DoneWithNote { .. }));
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dirs.user().join("mcp.json")).unwrap())
            .unwrap();
    assert_eq!(saved["mcpServers"]["browser-use"]["originScope"], 3);
    assert_eq!(
        saved["mcpServers"]["browser-use"]["requiredExperimentalCapabilities"]
            ["atomcode/browser-origin-scope"],
        3
    );
    assert_eq!(
        saved["mcpServers"]["browser-use"]["allowedTools"],
        source["mcpServers"]["browser-use"]["allowedTools"]
    );
    assert_eq!(env.script.built.lock().unwrap().len(), before);
    for (action, count, expected) in [
        (
            BrowserAction::EnableScoped {
                origins: vec!["https://next.test".into()],
            },
            1,
            Some(serde_json::json!(["https://next.test"])),
        ),
        (
            BrowserAction::Enable,
            1,
            Some(serde_json::json!(["https://next.test"])),
        ),
        (
            BrowserAction::EnableScoped { origins: vec![] },
            0,
            Some(serde_json::json!([])),
        ),
        (BrowserAction::EnableUnrestricted, 0, None),
    ] {
        put_node(count);
        let reply = connection
            .control
            .call(HostCommand::Browser {
                session: connection.session.clone(),
                action,
            })
            .await
            .unwrap();
        assert!(matches!(reply, HostReply::DoneWithNote { .. }));
        let source: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dirs.user().join("mcp.json")).unwrap())
                .unwrap();
        let actual = source["mcpServers"]["browser-use"]["env"]["ATOMCODE_BROWSER_ORIGIN_POLICY"]
            .as_str()
            .map(|raw| serde_json::from_str::<serde_json::Value>(raw).unwrap()["origins"].clone());
        assert_eq!(actual, expected);
        assert_eq!(
            env.script.built.lock().unwrap().len(),
            before,
            "no implicit runtime rebuild"
        );
    }
}

/// Download acceptance at the real runtime boundary, with a scripted provider
/// and an independently observed local HTTP effect. No credentials or GUI.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial(atomcode_home)]
#[ignore = "requires ATOMCODE_BROWSER_ORIGIN_TEST_ROOT and pinned Node backend; actual runtime download cancellation"]
async fn a_scoped_download_is_denied_before_dispatch_and_cancelled_without_publication() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tokio::time::resume(); // Actual subprocess and socket I/O.
    let env = env();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let held = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let server = {
        let hits = hits.clone();
        let held = held.clone();
        let release = release.clone();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 4096];
            let n = socket.read(&mut bytes).await.unwrap();
            assert!(bytes[..n].starts_with(b"GET /held "));
            hits.fetch_add(1, Ordering::SeqCst);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\npartial",
                )
                .await
                .unwrap();
            held.notify_one();
            release.notified().await;
            // Cancellation may already have closed the socket. Never retry it.
            let _ = socket.write_all(b"-late").await;
            drop(socket);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(
                tokio::time::timeout(Duration::from_millis(100), listener.accept())
                    .await
                    .is_err(),
                "automatic download replay"
            );
        })
    };
    let policy_file = env._home.path().join("download-policy.json");
    std::fs::write(&policy_file, serde_json::json!({"version":2,"origins":{origin.clone():{"access":"allow","downloads":"allow"}}}).to_string()).unwrap();
    atomcode::browser_cmd::execute(
        &dirs,
        atomcode::browser_cmd::BrowserCli::Enable {
            server: None,
            node: None,
            scope: atomcode::browser_cmd::OriginArgs {
                origin_backend: Some(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../integrations/browser-origin-scope/backend.cjs")
                        .canonicalize()
                        .unwrap(),
                ),
                backend_root: Some(
                    std::env::var_os("ATOMCODE_BROWSER_ORIGIN_TEST_ROOT")
                        .expect("explicit pinned backend")
                        .into(),
                ),
                origin_policy_file: Some(policy_file),
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    let (mut connection, _) = started(&env, SubagentPolicy::Disabled, None, vec![], true).await;
    let session = connection.session.clone();
    assert!(tools_on_the_model(&connection, &session, "browser-use")
        .await
        .iter()
        .any(|name| name.contains("browser_download")));
    connection
        .control
        .call(HostCommand::SetMode {
            session,
            mode: atomcode_host_api::Mode::Ask,
        })
        .await
        .unwrap();
    for decision in ["deny", "allow"] {
        connection
            .commands
            .send(message(&format!("browser download {origin}/held")))
            .unwrap();
        let id = loop {
            match tokio::time::timeout(Duration::from_secs(15), connection.events.recv()).await {
                Ok(Some(AgentEvent::Request { id, kind, .. })) => {
                    assert_eq!(kind, "approval");
                    break id;
                }
                Ok(Some(_)) => {}
                other => panic!("no download approval: {other:?}"),
            }
        };
        connection
            .commands
            .send(AgentCommand::Respond {
                id,
                value: serde_json::json!({"decision":decision}),
            })
            .unwrap();
        if decision == "deny" {
            let ended = through_turn(&mut connection).await;
            assert!(!ended
                .iter()
                .any(|event| matches!(event, AgentEvent::ToolStarted { .. })));
            assert_eq!(hits.load(Ordering::SeqCst), 0);
            continue;
        }
        tokio::time::timeout(Duration::from_secs(10), held.notified())
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        connection.commands.send(AgentCommand::Cancel).unwrap();
        let ended = through_turn(&mut connection).await;
        assert!(
            ended
                .iter()
                .any(|event| matches!(event, AgentEvent::Cancelled)),
            "{ended:#?}"
        );
        assert_eq!(
            ended
                .iter()
                .filter(|event| matches!(event, AgentEvent::TurnComplete { .. }))
                .count(),
            1
        );
        release.notify_one();
        server.await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let artifacts = dirs
            .user()
            .join("integrations/browser-use/origin-artifacts");
        assert_eq!(
            std::fs::read_dir(artifacts.join("files")).unwrap().count(),
            0
        );
        assert_eq!(
            std::fs::read_dir(artifacts.join("download-staging"))
                .unwrap()
                .count(),
            0
        );
        break;
    }
    connection.commands.send(AgentCommand::Shutdown).unwrap();
}

#[tokio::test]
async fn an_explicit_fork_changes_the_host_session_and_keeps_source_addressing_strict() {
    let env = env();
    let mut connection = connected(&env).await;
    let source = connection.session.clone();
    connection
        .commands
        .send(message("remember this before forking"))
        .unwrap();
    through_turn(&mut connection).await;
    let mut watching = connection.control.subscribe();
    let result = connection
        .control
        .call(HostCommand::ForkSession {
            session: source.clone(),
        })
        .await
        .unwrap();
    assert!(matches!(result, HostReply::DoneWithNote { .. }));
    let Some(HostEvent::SessionChanged {
        session: branch,
        previous,
    }) = tokio::time::timeout(Duration::from_secs(5), watching.recv())
        .await
        .unwrap()
    else {
        panic!("expected session change");
    };
    assert_ne!(branch, source);
    assert_eq!(previous, Some(source.clone()));
    assert!(connection
        .control
        .call(HostCommand::ForkSession { session: source })
        .await
        .is_err());
    connection
        .commands
        .send(message("continue the branch"))
        .unwrap();
    through_turn(&mut connection).await;
}
