//! Subagents, and through them the two composability properties the realm
//! machinery exists for.
//!
//! Spatially: a child's tools, conversation and prompt are its own, and nothing
//! it installs reaches its parent or its siblings. Temporally: the child's whole
//! footprint is one fiber, so finishing reverts it.
//!
//! The property that matters most is the one that is *not* a check anywhere in
//! the subagent code: a policy the parent runs under still governs the child,
//! because realm visibility only runs one way.

use atomcode_harness::agent::OnlySession;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use atomcode_harness::events::{ToolExec, ToolsExecute};
use atomcode_harness::seams::{StopReason, SubagentsSvc, ToolsSvc};
use atomcode_harness::{bundle, plugins, run_turn};
use atomcode_kernel::tool::ToolResult;
use atomcode_plexus::{App, ConfigTree, Layer, Next, Waterfall};

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

fn scratch(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("plexus-sub-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn tree(root: &std::path::Path, script: &str, extra: &[&str]) -> ConfigTree {
    let quiet =
        "[[patch]]\nid = \"trace\"\nconfig = { stream = false, tools = false, summary = false }";
    let empty_home = root.join("__no_user_skills__");
    let _ = std::fs::create_dir_all(&empty_home);
    let scoped = format!(
        "[[patch]]\nid = \"fs\"\nconfig = {{ root = {root:?} }}\n\n\
         [[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 12, working_dir = {root:?} }}\n\n\
         [[patch]]\nid = \"skills\"\nconfig = {{ project_root = {root:?}, home = {home:?} }}\n\n\
         [[patch]]\nid = \"memory\"\nconfig = {{ project_root = {root:?} }}\n\n\
         [[patch]]\nid = \"subagent-in-process\"\ndisabled = false\n",
        root = root.to_string_lossy(),
        home = empty_home.to_string_lossy()
    );
    let mut layers = vec![bundle::base().unwrap()];
    for src in [script, quiet, scoped.as_str()] {
        layers.push(Layer::from_toml(src).unwrap());
    }
    for src in extra {
        layers.push(Layer::from_toml(src).unwrap());
    }
    ConfigTree::from_layers(layers).unwrap()
}

/// The parent delegates once, then reports. The child's own script is the
/// remainder of the same replay list, because both agents share the `llm` slot.
fn delegating_script(task: &str, child_steps: &str) -> String {
    format!(
        r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = {{ script = [
  {{ text = "Delegating.", calls = [ {{ name = "task", args = {{ task = "{task}" }} }} ] }},
  {child_steps}
  {{ text = "The subagent reported back." }},
] }}
"#
    )
}

const YOLO: &str = "[[patch]]\nid = \"approval\"\nconfig = { mode = \"yolo\" }";

async fn start(tree: ConfigTree) -> App {
    let mut app = App::new(plugins::catalog(), tree);
    app.start().await.expect("must mount");
    app
}

/// The parent's conversation — empty when nothing ever spoke as the parent,
/// which is what a child spawned directly, with no turn around it, sees.
fn parent_transcript(app: &App) -> String {
    app.context()
        .only_session()
        .map(|log| {
            log.derive_messages()
                .iter()
                .map(|m| m.text.clone())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn a_subagent_runs_in_its_own_realm_and_reports_back() {
    let dir = scratch("basic");
    std::fs::write(dir.join("a.txt"), "the answer is 42").unwrap();
    let script = delegating_script(
        "read a.txt",
        r#"{ text = "Looking.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "It says the answer is 42." },"#,
    );
    let app = start(tree(&dir, &script, &[YOLO])).await;
    let outcome = run_turn(&app, "find out what a.txt says").await.unwrap();

    assert_eq!(outcome.stop, StopReason::Stopped);
    let text = parent_transcript(&app);
    assert!(
        text.contains("It says the answer is 42."),
        "the child's conclusion reaches the parent: {text}"
    );
    assert!(
        text.contains("[subagent:"),
        "with an accounting line: {text}"
    );
    assert!(
        !text.contains("the answer is 42\n"),
        "but the child's raw tool output stays in the child: {text}"
    );
}

#[tokio::test]
async fn the_child_gets_a_reduced_tool_catalog_and_the_parent_keeps_its_own() {
    let dir = scratch("catalog");
    // `write_file` is not in the subagent's allowed list, so the child is not
    // offered it and the call fails inside the child's realm.
    let script = delegating_script(
        "write something",
        r#"{ text = "Writing.", calls = [ { name = "write_file", args = { file_path = "out.txt", content = "x" } } ] },
  { text = "I could not write." },"#,
    );
    let app = start(tree(&dir, &script, &[YOLO])).await;
    run_turn(&app, "delegate a write").await.unwrap();

    assert!(
        !dir.join("out.txt").exists(),
        "the child had no write tool, so nothing was written"
    );
    let text = parent_transcript(&app);
    // The child's own error stays in the child — only its conclusion crosses.
    assert!(
        !text.contains("unknown tool"),
        "the parent should not be reading the child's tool errors: {text}"
    );
    assert!(text.contains("I could not write."), "{text}");

    // The parent's own catalog is untouched: it still has the tool.
    assert!(app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .names()
        .contains(&"write_file".to_string()));
}

/// Counts every tool call it sees, wherever it is dispatched from.
struct CountingGate {
    seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl Waterfall<ToolsExecute> for CountingGate {
    async fn handle(&self, exec: &mut ToolExec, next: Next<'_, ToolsExecute>) -> ToolResult {
        self.seen.lock().unwrap().push(exec.call.name.clone());
        next.run(exec).await
    }
}

/// Refuses everything, unconditionally.
struct DenyEverything;

#[async_trait]
impl Waterfall<ToolsExecute> for DenyEverything {
    async fn handle(&self, exec: &mut ToolExec, _next: Next<'_, ToolsExecute>) -> ToolResult {
        ToolResult {
            call_id: exec.call.id.clone(),
            content: "Refused by the root policy".into(),
            is_error: true,
            images: vec![],
        }
    }
}

/// Holds every `read_file` until `expected` of them are in flight at once, or a
/// second passes. Records the most it ever saw together.
struct Rendezvous {
    expected: usize,
    in_flight: Arc<Mutex<usize>>,
    most: Arc<Mutex<usize>>,
    arrived: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Waterfall<ToolsExecute> for Rendezvous {
    async fn handle(&self, exec: &mut ToolExec, next: Next<'_, ToolsExecute>) -> ToolResult {
        if exec.call.name != "read_file" {
            return next.run(exec).await;
        }
        let now = {
            let mut n = self.in_flight.lock().unwrap();
            *n += 1;
            *n
        };
        {
            let mut most = self.most.lock().unwrap();
            *most = (*most).max(now);
        }
        self.arrived.notify_waiters();
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            while *self.in_flight.lock().unwrap() < self.expected {
                self.arrived.notified().await;
            }
        })
        .await;
        let result = next.run(exec).await;
        *self.in_flight.lock().unwrap() -= 1;
        result
    }
}

#[tokio::test]
async fn read_only_subagents_delegated_together_run_together() {
    let dir = scratch("parallel");
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    std::fs::write(dir.join("b.txt"), "beta").unwrap();
    // Both children's steps have the same shape, so which child takes which
    // entry from the shared replay list does not matter.
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { text = "Delegating twice.", calls = [
      { name = "task", args = { task = "read a.txt" } },
      { name = "task", args = { task = "read b.txt" } },
  ] },
  { text = "Looking.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "Looking.", calls = [ { name = "read_file", args = { file_path = "b.txt" } } ] },
  { text = "Read it." },
  { text = "Read it." },
  { text = "Both reported back." },
] }
"#;
    let app = start(tree(&dir, script, &[YOLO])).await;
    let most = Arc::new(Mutex::new(0));
    let _guard = app.context().on_waterfall::<ToolsExecute>(
        Arc::new(Rendezvous {
            expected: 2,
            in_flight: Arc::new(Mutex::new(0)),
            most: most.clone(),
            arrived: Arc::new(tokio::sync::Notify::new()),
        }),
        true,
    );
    let outcome = run_turn(&app, "read both").await.unwrap();

    assert_eq!(outcome.stop, StopReason::Stopped);
    assert_eq!(
        *most.lock().unwrap(),
        2,
        "two read-only delegations in one round must overlap, not queue"
    );
}

#[tokio::test]
async fn a_root_policy_still_governs_the_child() {
    let dir = scratch("root-policy");
    std::fs::write(dir.join("a.txt"), "content").unwrap();
    let script = delegating_script(
        "read a.txt",
        r#"{ text = "Looking.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "done" },"#,
    );
    let app = start(tree(&dir, &script, &[YOLO])).await;

    // Installed at the root, after mounting — exactly what a host-level gate
    // (credentials, audit, a kill switch) looks like.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let _guard = app
        .context()
        .on_waterfall::<ToolsExecute>(Arc::new(CountingGate { seen: seen.clone() }), true);

    run_turn(&app, "delegate").await.unwrap();

    let calls = seen.lock().unwrap().clone();
    assert!(
        calls.contains(&"task".to_string()),
        "the root gate sees the parent's call: {calls:?}"
    );
    assert!(
        calls.contains(&"read_file".to_string()),
        "and the child's, because a realm cannot escape upward: {calls:?}"
    );
}

#[tokio::test]
async fn a_root_denial_cannot_be_escaped_by_delegating() {
    let dir = scratch("root-deny");
    std::fs::write(dir.join("a.txt"), "secret").unwrap();
    let script = delegating_script(
        "read a.txt",
        r#"{ text = "Looking.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "I could not read it." },"#,
    );
    let app = start(tree(&dir, &script, &[YOLO])).await;
    let _guard = app
        .context()
        .on_waterfall::<ToolsExecute>(Arc::new(DenyEverything), true);

    run_turn(&app, "delegate").await.unwrap();
    let text = parent_transcript(&app);
    assert!(
        !text.contains("secret"),
        "spawning a subagent must not be a way around a root refusal: {text}"
    );
}

#[tokio::test]
async fn the_childs_conversation_never_enters_the_parents_log() {
    let dir = scratch("log");
    std::fs::write(dir.join("a.txt"), "child-only detail").unwrap();
    let script = delegating_script(
        "read a.txt",
        r#"{ text = "Looking.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "Summary only." },"#,
    );
    let app = start(tree(&dir, &script, &[YOLO])).await;
    run_turn(&app, "delegate").await.unwrap();

    let events = app.context().only_session().unwrap().events();
    let rendered = format!("{events:?}");
    assert!(
        !rendered.contains("child-only detail"),
        "the parent's log must not carry the child's intermediate reads"
    );
    assert!(
        parent_transcript(&app).contains("Summary only."),
        "only the child's conclusion crosses over"
    );
    // The accounting line reports how much the child did without carrying it.
    assert!(parent_transcript(&app).contains("round(s)"));
}

/// A task child's session is kept like any other, under its parent: its log
/// is readable by id after the child is gone, and it is not a session a person
/// picks up on its own (`docs/adr/0024` §1, §11).
#[tokio::test]
async fn a_childs_log_is_kept_under_its_parent() {
    let dir = scratch("kept-child");
    let sessions = scratch("kept-child-sessions");
    std::fs::write(dir.join("a.txt"), "child-only detail").unwrap();
    let script = delegating_script(
        "read a.txt",
        r#"{ text = "Looking.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "Summary only." },"#,
    );
    let kept = format!(
        "[[patch]]\nid = \"session-persistence-jsonl\"\nconfig = {{ root = {:?}, project_root = {:?} }}",
        sessions.to_string_lossy(),
        dir.to_string_lossy()
    );
    let app = start(tree(&dir, &script, &[YOLO, &kept])).await;
    run_turn(&app, "delegate").await.unwrap();
    let parent = app.context().only_session().unwrap().id().to_string();
    let store = app
        .context()
        .service::<atomcode_harness::seams::SessionPersistenceSvc>()
        .unwrap();

    let mut children = Vec::new();
    let mut read = Vec::new();
    for _ in 0..300 {
        children = store.children(&parent).await.unwrap();
        if let [child] = children.as_slice() {
            read = store.load(&child.id).await.unwrap();
            if read.iter().any(|e| {
                matches!(
                    e.event,
                    atomcode_harness::session::SessionEvent::TurnEnd { .. }
                )
            }) {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        children.len(),
        1,
        "one child, under its parent: {children:?}"
    );
    assert!(
        format!("{read:?}").contains("child-only detail"),
        "its whole conversation is kept: {read:?}"
    );
    assert_eq!(
        store.list().await.unwrap(),
        vec![parent],
        "and it is not listed beside its parent"
    );
}

#[tokio::test]
async fn the_child_leaves_nothing_behind() {
    let dir = scratch("cleanup");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let script = delegating_script(
        "read a.txt",
        r#"{ text = "Looking.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "done" },"#,
    );
    let app = start(tree(&dir, &script, &[YOLO])).await;
    let before = app.context().service_names();
    let parent_tools = app.context().service::<ToolsSvc>().unwrap().names();

    run_turn(&app, "delegate").await.unwrap();

    assert_eq!(
        app.context().service_names(),
        before,
        "the child's realm services are gone with its fiber"
    );
    assert_eq!(
        app.context().service::<ToolsSvc>().unwrap().names(),
        parent_tools,
        "and the parent's catalog is exactly as it was"
    );
}

#[tokio::test]
async fn delegation_is_a_row_and_removing_it_removes_the_tool() {
    let dir = scratch("row");
    let app = start(tree(
        &dir,
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = { script = [ { text = \"ok\" } ] }",
        &["[[patch]]\nid = \"subagent-in-process\"\ndisabled = true"],
    ))
    .await;
    assert!(!app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .names()
        .contains(&"task".to_string()));
    assert!(!app.context().service_names().contains(&"subagents"));
}

#[tokio::test]
async fn the_allowed_tool_set_is_configuration() {
    let dir = scratch("allow");
    std::fs::write(dir.join("a.txt"), "readable").unwrap();
    // Spawned directly, so the replay script belongs to the child alone and the
    // outcome can be asserted exactly rather than inferred from a report.
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { text = "Trying.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "I have no tool for that." },
] }
"#;
    // Narrow the child to a set that excludes `read_file`.
    let narrow = "[[patch]]\nid = \"subagent-in-process\"\ndisabled = false\n\
                  config = { allowed_tools = [\"list_directory\"], max_rounds = 6 }";
    let app = start(tree(&dir, script, &[YOLO, narrow])).await;
    let describe = app.context().service::<SubagentsSvc>().unwrap().describe();
    assert!(describe.contains("list_directory"), "{describe}");
    assert!(!describe.contains("read_file"), "{describe}");

    let outcome = app
        .context()
        .service::<SubagentsSvc>()
        .unwrap()
        .spawn(atomcode_harness::seams::Delegation {
            task: "read a.txt",
            instructions: "do the task",
            ..Default::default()
        })
        .await;
    assert_eq!(outcome.stop, StopReason::Stopped);
    assert_eq!(
        outcome.tool_calls, 1,
        "the child tried its one call and got nowhere"
    );
    assert_eq!(outcome.text, "I have no tool for that.");
    assert!(
        outcome.transcript_len > 0,
        "the child kept its own log, and the parent only hears the size"
    );
    assert!(
        !parent_transcript(&app).contains("readable"),
        "and the file it could not read never reached the parent either"
    );
}

/// **A child reaches exactly as far as its parent was allowed to — no further,
/// and no less.**
///
/// Reading the public internet is still reading, so `web_search` / `web_fetch`
/// are in the explore set. Leaving them out made "delegate the news roundup to
/// the cheap model" impossible for no reason anyone could state — which is how
/// it was found, by a person trying exactly that.
///
/// The judge is both halves. The set is resolved BY NAME against the parent's
/// live catalog at spawn, so the same list yields web tools in a tree that
/// mounted `tool-web` and nothing at all in one that did not. Only asserting
/// the first half would pass against a child that ignores its parent entirely.
#[tokio::test]
async fn a_child_gets_the_web_tools_only_where_its_parent_has_them() {
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [ { text = "nothing to do" } ] }
"#;
    let on = "[[patch]]\nid = \"subagent-in-process\"\ndisabled = false";
    let web = "[[patch]]\nid = \"tool-web\"\ndisabled = false";

    let with_web = start(tree(&scratch("web-on"), script, &[YOLO, on, web])).await;
    let said = with_web
        .context()
        .service::<SubagentsSvc>()
        .unwrap()
        .describe();
    assert!(
        said.contains("web_search") && said.contains("web_fetch"),
        "the parent mounted the web tools, so a delegated child may use them:\n{said}"
    );

    let without = start(tree(&scratch("web-off"), script, &[YOLO, on])).await;
    let said = without
        .context()
        .service::<SubagentsSvc>()
        .unwrap()
        .describe();
    assert!(
        !said.contains("web_search") && !said.contains("web_fetch"),
        "and a tree that never mounted them has none to hand down — naming a tool \
         in the child list is not the same as conjuring it:\n{said}"
    );
    // Local reading is unaffected either way, or the assertions above could be
    // passing because the child got no tools at all.
    assert!(said.contains("read_file"), "{said}");
}

/// A tool that takes half a minute unless its turn is stopped — a delegated
/// child's long job, without a shell (a delegated agent never has one).
struct WaitAWhile;

#[async_trait]
impl atomcode_kernel::tool::Tool for WaitAWhile {
    fn name(&self) -> &str {
        "wait_a_while"
    }
    fn description(&self) -> &str {
        "waits half a minute"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    fn risk(&self, _args: &str) -> atomcode_kernel::tool::RiskLevel {
        atomcode_kernel::tool::RiskLevel::Safe
    }
    async fn execute(&self, _args: &str, ctx: &atomcode_kernel::tool::ToolContext) -> ToolResult {
        let content = tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => "waited",
            _ = ctx.cancel.cancelled() => "stopped",
        };
        ToolResult {
            call_id: String::new(),
            content: content.into(),
            is_error: false,
            images: vec![],
        }
    }
}

struct WaitAWhileRow;

#[async_trait]
impl atomcode_plexus::Plugin for WaitAWhileRow {
    fn name(&self) -> &'static str {
        "test-wait-a-while"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    fn description(&self) -> &'static str {
        "a slow tool"
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _config: &serde_json::Value,
    ) -> Result<(), String> {
        ctx.service::<ToolsSvc>()
            .ok_or("no tools")?
            .register(Arc::new(WaitAWhile))
    }
}

/// A delegated task is part of the turn that delegated it: stopping that turn
/// stops the child's, and the tool comes back instead of waiting the child out
/// (`docs/adr/0023` §9).
#[tokio::test]
async fn stopping_the_parent_stops_its_delegated_child() {
    use atomcode_harness::seams::AgentsSvc;
    use atomcode_harness::session::SessionEvent;

    let dir = scratch("cascade");
    let script = delegating_script(
        "wait for a long time",
        r#"{ text = "Waiting.", calls = [ { name = "wait_a_while", args = {} } ] },"#,
    );
    let slow = "[[insert]]\nname = \"test-wait-a-while\"\n\n\
                [[patch]]\nid = \"subagent-in-process\"\ndisabled = false\n\
                config = { allowed_tools = [\"wait_a_while\"] }";
    let mut registry = plugins::catalog();
    registry.register(Arc::new(WaitAWhileRow));
    let mut app = App::new(registry, tree(&dir, &script, &[YOLO, slow]));
    app.start().await.expect("must mount");
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let started = std::time::Instant::now();

    let stop_the_parent = async {
        // Once the child is waiting on its tool, stop the parent's turn.
        loop {
            let waiting = agents.list().into_iter().any(|agent| {
                agent.parent().is_some()
                    && agent
                        .session()
                        .events()
                        .iter()
                        .any(|e| matches!(e.event, SessionEvent::ToolStarted { .. }))
            });
            if waiting {
                break;
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "the child never started its tool"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        for agent in agents.list() {
            if agent.parent().is_none() {
                agent.cancel();
            }
        }
    };
    let (outcome, ()) = tokio::join!(run_turn(&app, "delegate the wait"), stop_the_parent);
    let outcome = outcome.unwrap();

    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "the parent waited its child out: {:?}",
        started.elapsed()
    );
    assert_eq!(outcome.stop, StopReason::Cancelled);
    assert!(
        agents.list().iter().all(|agent| agent.parent().is_none()),
        "the child is gone"
    );
}

/// Stopped with the first of two tasks running and the second waiting for its slot, the
/// second never starts. It used to: the first one's end gave it the slot, and it ran to
/// its own end while the screen said "stopping".
#[tokio::test]
async fn stopping_the_parent_stops_the_task_still_waiting_for_a_slot() {
    use atomcode_harness::seams::AgentsSvc;
    use atomcode_harness::session::SessionEvent;

    let dir = scratch("queued-cascade");
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { text = "Both.", calls = [ { name = "task", args = { task = "one" } }, { name = "task", args = { task = "two" } } ] },
  { text = "Waiting.", calls = [ { name = "wait_a_while", args = {} } ] },
  { text = "Late.", calls = [ { name = "wait_a_while", args = {} } ] },
  { text = "Later." },
] }
"#;
    let slow = "[[insert]]\nname = \"test-wait-a-while\"\n\n\
                [[patch]]\nid = \"subagent-in-process\"\ndisabled = false\n\
                config = { allowed_tools = [\"wait_a_while\"], max_concurrent = 1 }";
    let mut registry = plugins::catalog();
    registry.register(Arc::new(WaitAWhileRow));
    let mut app = App::new(registry, tree(&dir, script, &[YOLO, slow]));
    app.start().await.expect("must mount");
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let results = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = results.clone();
    let _listening = app
        .context()
        .on_emit::<atomcode_harness::events::ToolResultEvent>(
            move |result: &atomcode_kernel::tool::ToolResult| {
                seen.lock().unwrap().push(result.content.clone());
            },
        );
    let started = std::time::Instant::now();
    let stop_the_parent = async {
        while !agents.list().into_iter().any(|agent| {
            agent.parent().is_some()
                && agent
                    .session()
                    .events()
                    .iter()
                    .any(|e| matches!(e.event, SessionEvent::ToolStarted { .. }))
        }) {
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        for agent in agents.list() {
            if agent.parent().is_none() {
                agent.cancel();
            }
        }
    };
    let (outcome, ()) = tokio::join!(run_turn(&app, "delegate both"), stop_the_parent);
    assert_eq!(outcome.unwrap().stop, StopReason::Cancelled);
    assert!(started.elapsed() < std::time::Duration::from_secs(15));
    let results = results.lock().unwrap();
    assert!(
        !results.iter().any(|said| said.contains("Late")),
        "{results:?}"
    );
    assert!(agents.list().iter().all(|agent| agent.parent().is_none()));
}

/// A delegated child never reads a sensitive path, whatever the approval mode:
/// nobody is watching it, and an automatic yes is not the person's
/// (`docs/adr/0023`, addendum).
#[tokio::test]
async fn a_delegated_child_never_reads_a_sensitive_path() {
    use atomcode_harness::events::ToolResultEvent;

    let dir = scratch("sensitive");
    std::fs::write(dir.join(".env"), "API_KEY=hunter2").unwrap();
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { text = "Reading.", calls = [ { name = "read_file", args = { file_path = ".env" } } ] },
  { text = "Done." },
] }
"#;
    let app = start(tree(&dir, script, &[YOLO])).await;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let spy = seen.clone();
    let _listening = app.context().on_emit::<ToolResultEvent>(
        move |result: &atomcode_kernel::tool::ToolResult| {
            spy.lock().unwrap().push(result.content.clone());
        },
    );

    let _ = app
        .context()
        .service::<SubagentsSvc>()
        .unwrap()
        .spawn(atomcode_harness::seams::Delegation {
            task: "read .env",
            instructions: "do the task",
            ..Default::default()
        })
        .await;

    let seen = seen.lock().unwrap().join("\n");
    assert!(
        !seen.contains("hunter2"),
        "the child read the secret: {seen}"
    );
    assert!(seen.contains("Refused"), "and was told why: {seen}");
}

#[tokio::test]
async fn relative_credential_reads_are_gated_for_the_lead_and_its_children() {
    use atomcode_harness::events::ToolResultEvent;

    for delegated in [false, true] {
        let dir = scratch(if delegated {
            "relative-child"
        } else {
            "relative-lead"
        });
        std::fs::write(dir.join("config.toml"), "api_key = 'REVIEW_FAKE_KEY'").unwrap();
        let dirs = format!(
            "[[patch]]\nid = \"product-dirs\"\nconfig = {{ user = {:?}, project_dir_name = \".ours\" }}",
            dir.to_string_lossy()
        );
        let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { text = "Reading.", calls = [ { name = "read_file", args = { file_path = "config.toml" } } ] },
  { text = "Done." },
] }
"#;
        let approval = if delegated {
            YOLO
        } else {
            "[[patch]]\nid = \"approval\"\nconfig = { mode = \"deny-risky\" }"
        };
        let app = start(tree(&dir, script, &[approval, &dirs])).await;
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let spy = seen.clone();
        let _listening = app.context().on_emit::<ToolResultEvent>(
            move |result: &atomcode_kernel::tool::ToolResult| {
                spy.lock().unwrap().push(result.content.clone());
            },
        );
        if delegated {
            let outcome = app
                .context()
                .service::<SubagentsSvc>()
                .unwrap()
                .spawn(atomcode_harness::seams::Delegation {
                    task: "read config.toml",
                    instructions: "do the task",
                    ..Default::default()
                })
                .await;
            assert!(
                outcome.error.is_none(),
                "delegation failed: {:?}",
                outcome.error
            );
        } else {
            run_turn(&app, "read config.toml").await.unwrap();
        }
        let seen = seen.lock().unwrap().join("\n");
        assert!(
            !seen.contains("REVIEW_FAKE_KEY"),
            "credentials leaked: {seen}"
        );
        assert!(seen.contains("Refused"), "read was not gated: {seen}");
    }
}

/// A child budget of zero rounds is no budget of its own, the way the product's
/// `[subagent] max_rounds` has always read it — not a budget of nothing.
#[tokio::test]
async fn a_child_budget_of_zero_rounds_is_no_budget() {
    let dir = scratch("unbounded");
    std::fs::write(dir.join("a.txt"), "one").unwrap();
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { text = "One.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "Two.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "Done." },
] }
"#;
    let unbounded =
        "[[patch]]\nid = \"subagent-in-process\"\ndisabled = false\nconfig = { max_rounds = 0 }";
    let app = start(tree(&dir, script, &[YOLO, unbounded])).await;
    let outcome = app
        .context()
        .service::<SubagentsSvc>()
        .unwrap()
        .spawn(atomcode_harness::seams::Delegation {
            task: "read twice",
            instructions: "do the task",
            ..Default::default()
        })
        .await;
    assert_eq!(outcome.stop, StopReason::Stopped, "{outcome:?}");
    assert_eq!(outcome.text, "Done.");
}

/// A child stops at its own round budget, which is a listener on its own realm
/// — asked on the tree, it never answered and a child ran as long as it liked.
#[tokio::test]
async fn a_child_stops_at_its_own_round_budget() {
    let dir = scratch("budget");
    std::fs::write(dir.join("a.txt"), "one").unwrap();
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { text = "One.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "Two.", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] },
  { text = "Done." },
] }
"#;
    let one =
        "[[patch]]\nid = \"subagent-in-process\"\ndisabled = false\nconfig = { max_rounds = 1 }";
    let app = start(tree(&dir, script, &[YOLO, one])).await;
    let outcome = app
        .context()
        .service::<SubagentsSvc>()
        .unwrap()
        .spawn(atomcode_harness::seams::Delegation {
            task: "read twice",
            instructions: "do the task",
            ..Default::default()
        })
        .await;
    assert_eq!(outcome.stop, StopReason::MaxRounds, "{outcome:?}");
}

/// A child is listed by what it was delegated to do, not by its minted
/// session id: the label the delegation carried is on its description from the
/// moment it exists — which is when a front end first lists it.
#[tokio::test]
async fn a_child_is_described_by_its_label() {
    use atomcode_harness::events::{AgentCreated, AgentInfo};
    use atomcode_harness::seams::AgentsSvc;

    let dir = scratch("labelled");
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [ { text = "Done." } ] }
"#;
    let app = start(tree(&dir, script, &[YOLO])).await;
    let seen = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let spy = seen.clone();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let _listening = app
        .context()
        .on_emit::<AgentCreated>(move |info: &AgentInfo| {
            let label = agents.get(info.id).and_then(|a| a.describe().label);
            spy.lock().unwrap().push(label);
        });

    let _ = app
        .context()
        .service::<SubagentsSvc>()
        .unwrap()
        .spawn(atomcode_harness::seams::Delegation {
            task: "You are auditing ONE file for real, concrete bugs",
            label: "Audit Chat.tsx",
            instructions: "do the task",
            ..Default::default()
        })
        .await;

    assert_eq!(
        *seen.lock().unwrap(),
        vec![Some("Audit Chat.tsx".to_string())]
    );
}

/// A child's own model, with its own window: every round says a good deal and
/// reads a file, and it reports the prompt it was sent as its measured usage.
struct SmallWindow {
    window: u32,
    budget: Option<u32>,
    rounds: AtomicU32,
    largest: Mutex<u64>,
}

#[async_trait]
impl atomcode_kernel::provider::LlmProvider for SmallWindow {
    fn model_name(&self) -> &str {
        "small-window"
    }

    fn context_window(&self) -> u32 {
        self.window
    }

    fn compaction_window(&self) -> u32 {
        self.budget.unwrap_or(self.window)
    }

    async fn chat_stream(
        &self,
        messages: &[atomcode_kernel::message::Message],
        _: &[atomcode_kernel::tool::ToolDef],
        _: &atomcode_kernel::provider::ChatOptions,
    ) -> Result<
        futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
        atomcode_kernel::stream::ProviderError,
    > {
        use atomcode_kernel::stream::{StreamEvent, TokenUsage};
        let sent: u64 = messages
            .iter()
            .map(|m| u64::from(m.estimate_tokens()))
            .sum();
        {
            let mut largest = self.largest.lock().unwrap();
            *largest = (*largest).max(sent);
        }
        let round = self.rounds.fetch_add(1, Ordering::SeqCst);
        let mut events = Vec::new();
        if round < 8 {
            events.push(StreamEvent::TextDelta(
                format!("notes on round {round}: ").repeat(400),
            ));
            events.push(StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
                id: format!("small-{round}"),
                name: "read_file".into(),
                arguments: format!(r#"{{"file_path":"f{round}.txt"}}"#),
            }));
        } else {
            events.push(StreamEvent::TextDelta("the child is done".into()));
        }
        events.push(StreamEvent::Usage(TokenUsage {
            prompt: u32::try_from(sent).unwrap_or(u32::MAX),
            completion: 20,
            ..Default::default()
        }));
        events.push(StreamEvent::Done { truncated: false });
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

/// Keeps the windows it was asked to compact against; compacts nothing.
struct AskedWindows(Arc<Mutex<Vec<u32>>>);

#[async_trait]
impl atomcode_harness::seams::Compaction for AskedWindows {
    fn describe(&self) -> String {
        "records what it is asked".into()
    }
    async fn compact(
        &self,
        _: &atomcode_harness::session::SessionLog,
        ask: &atomcode_harness::seams::CompactionAsk,
    ) -> Option<atomcode_harness::seams::CompactionDecision> {
        self.0.lock().unwrap().push(ask.window);
        None
    }
}

struct AskedWindowsRow(Arc<Mutex<Vec<u32>>>);

#[async_trait]
impl atomcode_plexus::Plugin for AskedWindowsRow {
    fn name(&self) -> &'static str {
        "compaction-asked-windows"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    fn description(&self) -> &'static str {
        "records the window each compaction is asked against"
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _: &serde_json::Value,
    ) -> Result<(), String> {
        let _ = ctx
            .provide::<atomcode_harness::seams::CompactionSvc>(Arc::new(AskedWindows(
                self.0.clone(),
            )))
            .map_err(|e| e.to_string())?;
        plugins::loop_policy::mount_compaction_trigger(ctx, 0.0000001);
        Ok(())
    }
}

/// One trigger serves the whole tree, so what it measures against has to be
/// the running agent's model: a child is not held to its parent's compaction
/// budget, and its own budget is not lost.
#[tokio::test]
async fn a_child_on_its_own_model_is_compacted_against_that_models_budget() {
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { context_window = 1000000, effective_window = 256000, script = [
  { text = "Delegating.", calls = [ { name = "task", args = { task = "look around" } } ] },
  { text = "The subagent reported back." },
] }
"#;
    let swap = "[[remove]]\nid = \"compaction-tail\"\n\n\
                [[insert]]\nid = \"compaction-asked-windows\"\nname = \"compaction-asked-windows\"";
    for (budget, expected) in [(None, 400_000), (Some(90_000), 90_000)] {
        let dir = scratch("child-budget");
        for n in 0..8 {
            std::fs::write(dir.join(format!("f{n}.txt")), format!("file {n}\n")).unwrap();
        }
        let asked = Arc::new(Mutex::new(Vec::new()));
        let mut registry = plugins::catalog();
        registry.register(Arc::new(AskedWindowsRow(asked.clone())));
        let mut app = App::new(registry, tree(&dir, script, &[YOLO, swap]));
        app.start().await.expect("must mount");
        let child = Arc::new(SmallWindow {
            window: 400_000,
            budget,
            rounds: AtomicU32::new(0),
            largest: Mutex::new(0),
        });
        let _delegated = app
            .context()
            .provide::<atomcode_harness::seams::DelegatedLlmSvc>(child.clone())
            .expect("delegated model");
        let _ = run_turn(&app, "delegate").await;

        assert!(child.rounds.load(Ordering::SeqCst) > 1, "the child ran");
        let asked: std::collections::BTreeSet<u32> = asked.lock().unwrap().drain(..).collect();
        assert_eq!(
            asked,
            [expected, 256_000].into_iter().collect(),
            "the child's window and the parent's, each its own"
        );
    }
}

/// A child on a model of its own is sized against that model's window, not
/// its parent's: the conversation's long-context model must not let a child
/// on a small one be sent more than it can take.
#[tokio::test]
async fn a_child_on_its_own_model_is_kept_within_that_models_window() {
    let dir = scratch("child-window");
    for n in 0..8 {
        std::fs::write(dir.join(format!("f{n}.txt")), format!("file {n}\n")).unwrap();
    }
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { context_window = 1000000, script = [
  { text = "Delegating.", calls = [ { name = "task", args = { task = "look around" } } ] },
  { text = "The subagent reported back." },
] }
"#;
    let app = start(tree(&dir, script, &[YOLO])).await;
    let child = Arc::new(SmallWindow {
        window: 8_000,
        budget: None,
        rounds: AtomicU32::new(0),
        largest: Mutex::new(0),
    });
    let _delegated = app
        .context()
        .provide::<atomcode_harness::seams::DelegatedLlmSvc>(child.clone())
        .expect("delegated model");
    let _ = run_turn(&app, "delegate").await;

    assert!(
        child.rounds.load(Ordering::SeqCst) > 0,
        "the child ran on its own model"
    );
    let largest = *child.largest.lock().unwrap();
    assert!(
        largest < 8_000,
        "the child was sent {largest} estimated tokens against its 8000-token window"
    );
    // This bundle has no summarizer, so the child outgrows what the overflow
    // stub can shed; what stops it names the child's model, not the parent's.
    let text = parent_transcript(&app);
    assert!(
        text.contains("model=small-window, context_window=8000"),
        "{text}"
    );
}
