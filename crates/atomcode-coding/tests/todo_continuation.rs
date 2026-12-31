//! A long task keeps going to the end of its list, and "继续" resumes what a
//! stopped turn left open.
//!
//! Reported: on a long multi-item task (5–10 todos, >30 min) the agent stopped
//! by itself around the fifth item; telling it to continue produced one sentence
//! and stopped again, in a loop.
//!
//! Two paths made that happen:
//! - the completion nudge had a flat per-execution budget of three, however much
//!   work happened between stops, so a six-item plan ended cleanly with items
//!   still open after the fourth stop;
//! - a person's "继续" opened a fresh execution with no todo call of its own, so
//!   the stop was never nudged: a weak model answered with one sentence and the
//!   turn ended again.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use atomcode_capabilities::tools::todo::{derive_current_todos, TodoStatus};
use atomcode_capabilities::ProductDirs;
use atomcode_coding::{
    CodingAgentConfig, CodingProviderFactory, CodingRuntime, CodingRuntimeEvent,
    CodingRuntimeStart, PrepareOptions, ProviderBuildError, StaticPluginHookSource, UserInput,
};
use atomcode_kernel::message::Message;
use atomcode_kernel::provider::{ChatOptions, LlmProvider};
use atomcode_kernel::stream::{ProviderError, StreamEvent, TokenUsage};
use atomcode_kernel::tool::{ToolCall, ToolDef};
use futures::stream::BoxStream;

#[derive(Clone)]
struct ScriptStep {
    text: String,
    calls: Vec<(String, String)>,
}

fn step(text: &str) -> ScriptStep {
    ScriptStep {
        text: text.into(),
        calls: Vec::new(),
    }
}

fn call(name: &str, arguments: serde_json::Value) -> ScriptStep {
    ScriptStep {
        text: String::new(),
        calls: vec![(name.into(), arguments.to_string())],
    }
}

struct ScriptProvider {
    steps: Vec<ScriptStep>,
    cursor: AtomicUsize,
    requests: Mutex<Vec<Vec<Message>>>,
}

#[async_trait::async_trait]
impl LlmProvider for ScriptProvider {
    fn model_name(&self) -> &str {
        "scripted-long-task"
    }

    async fn chat_stream(
        &self,
        messages: &[Message],
        _: &[ToolDef],
        _: &ChatOptions,
    ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
        self.requests.lock().unwrap().push(messages.to_vec());
        let index = self.cursor.fetch_add(1, Ordering::SeqCst);
        let step = self
            .steps
            .get(index)
            .cloned()
            .unwrap_or_else(|| step("(script exhausted)"));
        let mut events = Vec::new();
        for word in step.text.split_inclusive(' ') {
            events.push(StreamEvent::TextDelta(word.to_string()));
        }
        for (i, (name, arguments)) in step.calls.iter().enumerate() {
            events.push(StreamEvent::ToolCall(ToolCall {
                id: format!("call-{index}-{i}"),
                name: name.clone(),
                arguments: arguments.clone(),
            }));
        }
        events.push(StreamEvent::Usage(TokenUsage {
            prompt: 100,
            completion: 20,
            ..Default::default()
        }));
        events.push(StreamEvent::Done { truncated: false });
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

struct Factory(Arc<ScriptProvider>);

impl CodingProviderFactory for Factory {
    fn build(
        &self,
        _: &CodingAgentConfig,
        _: Option<&str>,
    ) -> Result<Arc<dyn LlmProvider>, ProviderBuildError> {
        Ok(self.0.clone())
    }
}

struct Fixture {
    runtime: CodingRuntime,
    script: Arc<ScriptProvider>,
    _home: tempfile::TempDir,
    _project: tempfile::TempDir,
}

async fn start(steps: Vec<ScriptStep>) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("prompt.txt"), "work item input\n").unwrap();
    let script = Arc::new(ScriptProvider {
        steps,
        cursor: AtomicUsize::new(0),
        requests: Mutex::new(Vec::new()),
    });
    let runtime = CodingRuntime::start(CodingRuntimeStart {
        agent: CodingAgentConfig::new(
            "test-key",
            "https://example.test/v1",
            "scripted-long-task",
            project.path(),
            ProductDirs::new(home.path(), ".todo-continuation"),
        ),
        prepare: PrepareOptions {
            skill_dirs: Some(Vec::new()),
            mcp: false,
            mcp_paused: false,
            memory: false,
            web: false,
            review: false,
            ..Default::default()
        },
        provider_factory: Arc::new(Factory(script.clone())),
        plugin_hooks: Arc::new(StaticPluginHookSource::default()),
        image_preprocessor: None,
    })
    .await
    .unwrap();
    Fixture {
        runtime,
        script,
        _home: home,
        _project: project,
    }
}

impl Fixture {
    async fn turn(&mut self, prompt: &str) -> Vec<CodingRuntimeEvent> {
        self.runtime
            .handle
            .submit(UserInput::from(prompt))
            .await
            .unwrap();
        let mut events = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let event = self.runtime.events.recv().await.unwrap().event;
                let finished = matches!(event, CodingRuntimeEvent::TurnFinished(_));
                events.push(event);
                if finished {
                    break;
                }
            }
        })
        .await
        .expect("the turn finished");
        events
    }

    async fn todos(&self) -> Vec<atomcode_capabilities::tools::todo::TodoItem> {
        let snapshot = self.runtime.handle.snapshot().await.unwrap();
        derive_current_todos(&snapshot.messages)
    }

    fn nudges_in_requests(&self) -> usize {
        self.script
            .requests
            .lock()
            .unwrap()
            .iter()
            .flat_map(|request| request.iter())
            .filter(|m| {
                m.synthetic
                    && m.text
                        .trim_start()
                        .starts_with("Before you finish: the task list still has open items")
            })
            .count()
    }
}

fn work_on_item() -> ScriptStep {
    call(
        "read_file",
        serde_json::json!({ "file_path": "prompt.txt" }),
    )
}

#[tokio::test]
async fn a_six_item_plan_runs_to_the_end_without_intervention() {
    let items = [
        "inspect the parser module",
        "fix the parser bug",
        "run the parser tests",
        "update parser docs",
        "check parser edge cases",
        "summarize parser changes",
    ];
    let todos: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, content)| {
            serde_json::json!({
                "content": content,
                "status": if i == 0 { "in_progress" } else { "pending" },
            })
        })
        .collect();
    // Plan six items; then for each item: do some tool work, mark it completed,
    // and stop with a sentence (the weak-model pattern that used to end the turn
    // once the three-nudge budget ran out).
    let mut steps = vec![call("todowrite", serde_json::json!({ "todos": todos }))];
    for i in 1..=6 {
        steps.push(work_on_item());
        steps.push(call(
            "todowrite",
            serde_json::json!({ "action": "update", "id": i, "status": "completed" }),
        ));
        steps.push(step(&format!("第 {i} 项已完成。")));
    }
    let mut fixture = start(steps).await;

    fixture.turn("完成全部六项任务").await;

    let todos = fixture.todos().await;
    assert_eq!(todos.len(), 6);
    assert!(
        todos.iter().all(|t| t.status == TodoStatus::Completed),
        "every item must be completed without the person stepping in: {todos:?}"
    );
    assert!(
        fixture.nudges_in_requests() >= 5,
        "the turn must keep nudging past the third stop instead of closing with items open: {} nudges",
        fixture.nudges_in_requests()
    );
    fixture.runtime.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn saying_continue_resumes_the_remaining_items_instead_of_stopping() {
    let steps = vec![
        call(
            "todowrite",
            serde_json::json!({
                "todos": [
                    { "content": "inspect the parser module", "status": "in_progress" },
                    { "content": "fix the parser bug", "status": "pending" },
                ]
            }),
        ),
        step("第 1 项已完成。是否继续第 2 项？"),
        // After `继续`: the model answers one sentence and stops.
        step("好的，继续处理剩余任务。"),
        call(
            "todowrite",
            serde_json::json!({ "action": "update", "id": 1, "status": "completed" }),
        ),
        work_on_item(),
        call(
            "todowrite",
            serde_json::json!({ "action": "update", "id": 2, "status": "completed" }),
        ),
        step("全部完成。"),
    ];
    let mut fixture = start(steps).await;

    // First turn plans two items, then stops on a question with item 2 open.
    fixture.turn("实现并验证两项任务").await;
    let todos = fixture.todos().await;
    assert_eq!(todos.len(), 2);
    assert!(
        todos.iter().any(|t| t.status != TodoStatus::Completed),
        "the first turn left work open: {todos:?}"
    );
    assert_eq!(
        fixture.nudges_in_requests(),
        0,
        "a question waits for the person, no nudge"
    );

    // The person says "继续"; the one-sentence reply must be nudged on to the
    // remaining items rather than ending the turn there.
    fixture.turn("继续").await;
    let todos = fixture.todos().await;
    assert!(
        todos.iter().all(|t| t.status == TodoStatus::Completed),
        "after `继续` the remaining items must be completed: {todos:?}"
    );
    assert!(
        fixture.nudges_in_requests() >= 1,
        "the one-sentence answer after `继续` must be nudged to continue"
    );
    fixture.runtime.handle.shutdown().await.unwrap();
}

/// The plan is written in one turn and only updated in the next: each item done
/// there is progress, so stopping after every one of them still reaches the end.
#[tokio::test]
async fn a_resumed_plan_runs_to_the_end_when_the_model_stops_after_every_item() {
    let todos: Vec<_> = (1..=6)
        .map(|i| {
            serde_json::json!({
                "content": format!("item number {i}"),
                "status": if i == 1 { "in_progress" } else { "pending" },
            })
        })
        .collect();
    let mut steps = vec![
        call("todowrite", serde_json::json!({ "todos": todos })),
        step("计划好了。是否开始？"),
        step("好的，继续处理。"),
    ];
    for i in 1..=6 {
        steps.push(work_on_item());
        steps.push(call(
            "todowrite",
            serde_json::json!({ "action": "update", "id": i, "status": "completed" }),
        ));
        steps.push(step(&format!("第 {i} 项已完成。")));
    }
    let mut fixture = start(steps).await;
    fixture.turn("实现六项任务").await;
    fixture.turn("继续").await;
    let todos = fixture.todos().await;
    let done = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    assert_eq!(done, 6, "the resumed plan stopped early: {todos:?}");
    fixture.runtime.handle.shutdown().await.unwrap();
}
