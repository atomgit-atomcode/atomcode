//! What the runtime asks a model for beside the conversation: a name for the
//! session, and what the person may say next. Neither may hold the session up,
//! get lost, or go unbilled.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use atomcode_capabilities::session::{
    events::storage_id, SessionLease, SessionManager, SessionMeta,
};
use atomcode_coding::{
    CodingAgentConfig, CodingProviderFactory, CodingRuntime, CodingRuntimeEvent,
    CodingRuntimeStart, PrepareOptions, ProviderBuildError, RuntimeMode, SessionMode,
    StaticPluginHookSource, SubagentPolicy, UserInput,
};
use atomcode_harness::session::SessionEvent;
use atomcode_kernel::message::{Message, Role};
use atomcode_kernel::provider::{ChatOptions, LlmProvider};
use atomcode_kernel::stream::{ProviderError, StreamEvent, TokenUsage};
use atomcode_kernel::tool::{ToolCall, ToolDef};
use futures::stream::BoxStream;

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

const TITLE: &str = "修复登录";
const SUGGESTION: &str = "跑一下测试。";
/// Ends a turn with a question to the person, which is when a suggestion is asked for.
const ASKS: &str = "done. 要跑一下测试吗？";

/// Tells the three kinds of request apart and answers each its own way.
struct Model {
    /// A title is answered once per permit.
    titles: tokio::sync::Semaphore,
    asked: Mutex<Vec<&'static str>>,
}

impl Model {
    fn new(titles: usize) -> Arc<Self> {
        Arc::new(Self {
            titles: tokio::sync::Semaphore::new(titles),
            asked: Mutex::default(),
        })
    }

    fn asked(&self, kind: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|asked| **asked == kind).count()
    }
}

struct Provider(Arc<Model>);

#[async_trait::async_trait]
impl LlmProvider for Provider {
    fn model_name(&self) -> &str {
        "side"
    }

    async fn chat_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolDef],
        _options: &ChatOptions,
    ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
        let model = &self.0;
        let says = |kind: &str| messages.iter().any(|m| m.text.starts_with(kind));
        let last = messages.iter().rev().find(|m| !m.synthetic);
        let (kind, answer) = if says("You name conversations") {
            model.asked.lock().unwrap().push("title");
            model.titles.acquire().await.unwrap().forget();
            ("", StreamEvent::TextDelta(TITLE.into()))
        } else if says("Predict the short message") {
            ("suggestion", StreamEvent::TextDelta(SUGGESTION.into()))
        } else {
            let call = |name: &str, arguments: serde_json::Value| {
                StreamEvent::ToolCall(ToolCall {
                    id: "call".into(),
                    name: name.into(),
                    arguments: arguments.to_string(),
                })
            };
            let answer = match last {
                Some(m) if m.role == Role::User && m.text == "build it" => {
                    call("bash_start", serde_json::json!({ "command": "sleep 1" }))
                }
                Some(m) if m.role == Role::User && m.text == "delegate it" => call(
                    "task",
                    serde_json::json!({ "description": "look around", "task": "看一下目录" }),
                ),
                Some(m) if m.role == Role::User && m.text == "just do it" => {
                    StreamEvent::TextDelta("done".into())
                }
                _ => StreamEvent::TextDelta(ASKS.into()),
            };
            ("turn", answer)
        };
        if !kind.is_empty() {
            model.asked.lock().unwrap().push(kind);
        }
        Ok(Box::pin(futures::stream::iter(vec![
            answer,
            StreamEvent::Usage(TokenUsage {
                prompt: 10,
                completion: 2,
                cached: 0,
            }),
            StreamEvent::Done { truncated: false },
        ])))
    }
}

struct Factory(Arc<Model>);

impl CodingProviderFactory for Factory {
    fn build(
        &self,
        _config: &CodingAgentConfig,
        _session_id: Option<&str>,
    ) -> Result<Arc<dyn LlmProvider>, ProviderBuildError> {
        Ok(Arc::new(Provider(self.0.clone())))
    }
}

fn start(
    project: &std::path::Path,
    model: &Arc<Model>,
    session: SessionMode,
) -> CodingRuntimeStart {
    let mut agent = CodingAgentConfig::new(
        "key",
        "https://example.test/v1",
        "side",
        project,
        atomcode_coding::config::product_dirs_from_env(),
    );
    agent.subagent_config = Some(Arc::new(atomcode_config::config::Config::default()));
    agent.initial_mode = RuntimeMode::Auto;
    CodingRuntimeStart {
        agent,
        prepare: PrepareOptions {
            request_user_input: true,
            session,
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
            subagents: SubagentPolicy::Enabled,
            grants: None,
            rate_limit_source: None,
            front_end: None,
            restrict_undecided_projects: false,
            review_delegate: None,
            host_plugins: Default::default(),
            prompt_overrides: Default::default(),
            identity: Default::default(),
        },
        provider_factory: Arc::new(Factory(model.clone())),
        plugin_hooks: Arc::new(StaticPluginHookSource::default()),
        image_preprocessor: None,
    }
}

async fn next(runtime: &mut CodingRuntime) -> CodingRuntimeEvent {
    tokio::time::timeout(Duration::from_secs(20), runtime.events.recv())
        .await
        .expect("the runtime said nothing")
        .expect("the runtime ended")
        .event
}

/// Send `text` and hear everything up to the end of its turn.
async fn turn(runtime: &mut CodingRuntime, text: &str) -> Vec<CodingRuntimeEvent> {
    runtime.handle.submit(UserInput::from(text)).await.unwrap();
    rest_of_turn(runtime).await
}

async fn rest_of_turn(runtime: &mut CodingRuntime) -> Vec<CodingRuntimeEvent> {
    let mut seen = Vec::new();
    while !matches!(seen.last(), Some(CodingRuntimeEvent::TurnFinished(_))) {
        seen.push(next(runtime).await);
    }
    seen
}

async fn named(runtime: &mut CodingRuntime) -> (String, String) {
    loop {
        if let CodingRuntimeEvent::SessionNamed { session_id, name } = next(runtime).await {
            return (session_id, name);
        }
    }
}

async fn suggested(runtime: &mut CodingRuntime) -> String {
    loop {
        if let CodingRuntimeEvent::NextPromptSuggested { text, .. } = next(runtime).await {
            return text;
        }
    }
}

async fn stop(runtime: CodingRuntime) {
    runtime.handle.shutdown().await.unwrap();
    let _ = runtime.task.await;
}

fn store(project: &std::path::Path) -> SessionManager {
    SessionManager::for_project(project, &atomcode_coding::config::product_dirs_from_env())
}

fn free(store: &SessionManager, id: &str) -> SessionLease {
    store
        .acquire_lease(id)
        .expect("nobody holds the session while its title is awaited")
}

fn titles(store: &SessionManager, id: &str) -> Vec<(String, bool)> {
    let events = store.load_events(&storage_id(id)).unwrap();
    events
        .into_iter()
        .filter_map(|logged| match logged.event {
            SessionEvent::Titled {
                title, user_set, ..
            } => Some((title, user_set)),
            _ => None,
        })
        .collect()
}

async fn until(store: &SessionManager, id: &str, ok: impl Fn(&SessionMeta) -> bool) -> SessionMeta {
    for _ in 0..500 {
        let meta = store.read_meta(id).unwrap();
        if ok(&meta) {
            return meta;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never came: {:?}", store.read_meta(id).unwrap());
}

/// A page's `/chat` ends its runtime with the turn, and a short turn ends
/// before the title is there. It used to be cancelled, and paid for again on
/// every turn after.
#[tokio::test]
async fn a_title_that_comes_after_the_runtime_ended_is_kept() {
    let project = tempfile::tempdir().unwrap();
    let model = Model::new(0);
    let mut runtime = CodingRuntime::start(start(project.path(), &model, SessionMode::Fresh))
        .await
        .unwrap();
    let id = runtime.session.clone().unwrap().id;
    turn(&mut runtime, "登录老是失败，帮我看看").await;
    stop(runtime).await;
    assert_eq!(model.asked("title"), 1);

    let store = store(project.path());
    drop(free(&store, &id));
    assert_ne!(store.read_meta(&id).unwrap().name, TITLE);
    model.titles.add_permits(1);
    until(&store, &id, |meta| meta.name == TITLE).await;
    assert!(
        titles(&store, &id).is_empty(),
        "the log had no owner to write it"
    );

    // The next turn of the same conversation has the name, and asks for none.
    let mut runtime = CodingRuntime::start(start(
        project.path(),
        &model,
        SessionMode::Resume(id.clone()),
    ))
    .await
    .unwrap();
    turn(&mut runtime, "继续").await;
    stop(runtime).await;
    assert_eq!(model.asked("title"), 1);
    assert_eq!(titles(&store, &id), [(TITLE.to_owned(), false)]);
    assert_eq!(store.read_meta(&id).unwrap().name, TITLE);
}

/// What happened to the session meanwhile is the person's, and stays.
#[tokio::test]
async fn a_title_that_comes_late_replaces_no_name_and_revives_no_session() {
    let project = tempfile::tempdir().unwrap();
    let model = Model::new(0);
    let mut ids = Vec::new();
    for _ in 0..2 {
        let mut runtime = CodingRuntime::start(start(project.path(), &model, SessionMode::Fresh))
            .await
            .unwrap();
        ids.push(runtime.session.clone().unwrap().id);
        turn(&mut runtime, "登录老是失败，帮我看看").await;
        stop(runtime).await;
    }
    let store = store(project.path());
    store.rename(&ids[0], "我的会话").unwrap();
    store.delete(&free(&store, &ids[1])).unwrap();

    model.titles.add_permits(2);
    // Both answers were taken, and whatever they led to is done.
    for _ in 0..200 {
        if model.titles.available_permits() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(store.read_meta(&ids[0]).unwrap().name, "我的会话");
    assert!(store.read_meta(&ids[1]).is_err());
}

/// A `task` child is not in any list of sessions: a name for it is a request
/// for nothing.
#[tokio::test]
async fn only_the_persons_session_is_named_by_the_model() {
    let project = tempfile::tempdir().unwrap();
    let model = Model::new(9);
    let mut runtime = CodingRuntime::start(start(project.path(), &model, SessionMode::Fresh))
        .await
        .unwrap();
    turn(&mut runtime, "delegate it").await;
    stop(runtime).await;
    assert!(model.asked("turn") >= 3, "the child never ran");
    assert_eq!(model.asked("title"), 1);
}

/// A page reads no log: it hears a new name from the runtime, whoever gave it.
#[tokio::test]
async fn a_new_name_is_announced_and_the_persons_reaches_the_live_log() {
    let project = tempfile::tempdir().unwrap();
    let model = Model::new(1);
    let mut runtime = CodingRuntime::start(start(project.path(), &model, SessionMode::Fresh))
        .await
        .unwrap();
    let id = runtime.session.clone().unwrap().id;
    runtime
        .handle
        .submit(UserInput::from("登录老是失败，帮我看看"))
        .await
        .unwrap();
    assert_eq!(named(&mut runtime).await, (id.clone(), TITLE.to_owned()));

    let elsewhere = runtime.handle.name_session("another".into(), "x".into());
    assert!(
        elsewhere.await.is_err(),
        "not the session this runtime runs"
    );
    runtime
        .handle
        .name_session(id.clone(), "我的会话".into())
        .await
        .unwrap();
    assert_eq!(named(&mut runtime).await, (id.clone(), "我的会话".into()));
    stop(runtime).await;
    let store = store(project.path());
    assert_eq!(
        titles(&store, &id),
        [(TITLE.to_owned(), false), ("我的会话".to_owned(), true)]
    );
    assert_eq!(store.read_meta(&id).unwrap().name, "我的会话");
}

/// While a command the model waits for still runs, there is nothing for the
/// person to say: its end starts the next turn, and that one is asked about.
#[cfg(unix)]
#[tokio::test]
async fn what_to_say_next_is_suggested_when_the_work_is_over_and_billed() {
    let project = tempfile::tempdir().unwrap();
    let model = Model::new(1);
    let mut start = start(project.path(), &model, SessionMode::Fresh);
    start.agent.next_prompt_suggestions = true;
    start.agent.background_wakeups = true;
    let mut runtime = CodingRuntime::start(start).await.unwrap();
    let id = runtime.session.clone().unwrap().id;

    turn(&mut runtime, "build it").await;
    assert_eq!(model.asked("suggestion"), 0);
    assert!(runtime.handle.goes_on_by_itself());

    let woken = rest_of_turn(&mut runtime).await;
    assert!(!woken
        .iter()
        .any(|event| matches!(event, CodingRuntimeEvent::NextPromptSuggested { .. })));
    assert_eq!(suggested(&mut runtime).await, "跑一下测试");
    assert_eq!(model.asked("suggestion"), 1);
    assert!(!runtime.handle.goes_on_by_itself());
    stop(runtime).await;

    // The title and the suggestion, 12 tokens each, apart from the turns.
    let billed = |meta: &SessionMeta| -> u64 {
        let stats = meta.detached_model_usage.iter();
        stats.map(|stat| stat.tokens.total()).sum()
    };
    let store = store(project.path());
    until(&store, &id, |meta| billed(meta) == 24).await;
}

/// A reply that only reports leaves nothing to answer, so nothing is asked or paid.
#[tokio::test]
async fn a_reply_that_asks_nothing_gets_no_suggestion() {
    let project = tempfile::tempdir().unwrap();
    let model = Model::new(1);
    let mut start = start(project.path(), &model, SessionMode::Fresh);
    start.agent.next_prompt_suggestions = true;
    let mut runtime = CodingRuntime::start(start).await.unwrap();
    turn(&mut runtime, "just do it").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(model.asked("suggestion"), 0);

    turn(&mut runtime, "hello").await;
    assert_eq!(suggested(&mut runtime).await, "跑一下测试");
    assert_eq!(model.asked("suggestion"), 1);
    stop(runtime).await;
}

/// `[ui] next_prompt_suggestions = false`: nothing is asked, so nothing is paid.
#[tokio::test]
async fn suggestions_the_person_turned_off_are_not_asked_for() {
    let project = tempfile::tempdir().unwrap();
    let model = Model::new(1);
    let mut start = start(project.path(), &model, SessionMode::Fresh);
    start.agent.next_prompt_suggestions = true;
    let on = start.agent.clone();
    Arc::make_mut(start.agent.subagent_config.as_mut().unwrap())
        .ui
        .next_prompt_suggestions = false;
    let mut runtime = CodingRuntime::start(start).await.unwrap();
    turn(&mut runtime, "hello").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(model.asked("suggestion"), 0);

    // Turned on again in the settings of the same running session.
    runtime.handle.reprepare_config(on).await.unwrap();
    turn(&mut runtime, "hello again").await;
    assert_eq!(suggested(&mut runtime).await, "跑一下测试");
    stop(runtime).await;
}
