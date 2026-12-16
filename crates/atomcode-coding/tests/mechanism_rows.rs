//! Rows that used to be flags, strings, or hardcoded middleware: permission
//! rules, plan mode, session titles, the human-question seam, telemetry and a
//! cost ceiling.

use atomcode_harness::agent::OnlySession;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use atomcode_capabilities::tools::{OpenTarget, Opener};
use atomcode_harness::seams::{
    OpenerSvc, Question, SessionTitleSvc, StopReason, ToolsSvc, UserQuestions, UserQuestionsSvc,
    ANSWER_ALLOW, ANSWER_ALWAYS, ANSWER_DENY,
};
use atomcode_harness::{bundle, run_turn};
use atomcode_plexus::{App, ConfigTree, Context, Layer, Plugin};
use serde_json::Value;

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

fn scratch(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("plexus-rows-{}-{tag}-{n}", std::process::id()));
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
         [[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 20, working_dir = {root:?} }}\n\n\
         [[patch]]\nid = \"skills\"\nconfig = {{ project_root = {root:?}, home = {home:?} }}\n\n\
         [[patch]]\nid = \"memory\"\nconfig = {{ project_root = {root:?} }}\n\n\
         [[patch]]\nid = \"permissions\"\nconfig = {{ allow = [], deny = [], root = {root:?} }}\n",
        root = root.to_string_lossy(),
        home = empty_home.to_string_lossy()
    );
    let mut layers = vec![
        atomcode_coding::on_harness::base_layer(),
        atomcode_coding::on_harness::headless_patch(),
    ];
    for src in [script, quiet, scoped.as_str()] {
        layers.push(Layer::from_toml(src).unwrap());
    }
    for src in extra {
        layers.push(Layer::from_toml(src).unwrap());
    }
    ConfigTree::from_layers(layers).unwrap()
}

fn script_one(tool: &str, args: &str) -> String {
    format!(
        r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = {{ script = [
  {{ text = "working", calls = [ {{ name = "{tool}", args = {args} }} ] }},
  {{ text = "done" }},
] }}
"#
    )
}

async fn start(tree: ConfigTree) -> App {
    let mut app = App::new(atomcode_coding::on_harness::catalog(), tree);
    app.start().await.expect("must mount");
    app
}

fn transcript(app: &App) -> String {
    app.context()
        .only_session()
        .unwrap()
        .derive_messages()
        .iter()
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

fn write_script(target: &std::path::Path) -> String {
    script_one(
        "write_file",
        &format!(
            r#"{{ file_path = {:?}, content = "written" }}"#,
            target.to_string_lossy()
        ),
    )
}

// ---- permission rules ---------------------------------------------------

#[tokio::test]
async fn an_allow_rule_settles_a_call_the_approval_row_would_have_refused() {
    let dir = scratch("allow");
    let target = dir.join("out.txt");
    let script = write_script(&target);

    // Baseline: deny-risky refuses the write.
    let app = start(tree(&dir, &script, &[])).await;
    run_turn(&app, "write").await.unwrap();
    assert!(!target.exists(), "the shipped default refuses it");
    drop(app);

    // One allow rule, and the approval row never gets asked.
    let allow = format!(
        "[[patch]]\nid = \"permissions\"\nconfig = {{ allow = [\"write_file\"], deny = [], root = {:?} }}\n",
        dir.to_string_lossy()
    );
    let app = start(tree(&dir, &script, &[allow.as_str()])).await;
    run_turn(&app, "write").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "written",
        "an allow rule pre-authorizes the call for every gate downstream"
    );
}

#[tokio::test]
async fn a_deny_rule_beats_an_otherwise_permissive_tree() {
    let dir = scratch("deny");
    std::fs::write(dir.join("a.txt"), "content").unwrap();
    let deny = format!(
        "[[patch]]\nid = \"permissions\"\nconfig = {{ allow = [], deny = [\"read_file\"], root = {:?} }}\n\n\
         [[patch]]\nid = \"approval\"\nconfig = {{ mode = \"yolo\" }}",
        dir.to_string_lossy()
    );
    let app = start(tree(
        &dir,
        &script_one("read_file", r#"{ file_path = "a.txt" }"#),
        &[deny.as_str()],
    ))
    .await;
    run_turn(&app, "read").await.unwrap();
    let text = transcript(&app);
    assert!(
        text.contains("denied by a `[permissions] deny` rule"),
        "{text}"
    );
    assert!(!text.contains("content"), "the read must not happen");
}

#[tokio::test]
async fn an_unparseable_rule_fails_the_row_instead_of_leaving_a_gap() {
    let dir = scratch("bad-rule");
    let bad =
        "[[patch]]\nid = \"permissions\"\nconfig = { allow = [\"Bash(unclosed\"], deny = [] }";
    let mut app = App::new(
        atomcode_coding::on_harness::catalog(),
        tree(&dir, &script_one("read_file", "{}"), &[bad]),
    );
    let err = app.start().await.unwrap_err().to_string();
    assert!(err.contains("unparseable permission rules"), "{err}");
    assert!(err.contains("Bash(unclosed"), "{err}");
}

// ---- plan mode ----------------------------------------------------------

#[tokio::test]
async fn plan_mode_allows_reads_and_refuses_everything_else() {
    let dir = scratch("plan");
    std::fs::write(dir.join("a.txt"), "readable").unwrap();

    let reading = start(tree(
        &dir,
        &script_one("read_file", r#"{ file_path = "a.txt" }"#),
        &[bundle::PLAN],
    ))
    .await;
    run_turn(&reading, "look").await.unwrap();
    assert!(transcript(&reading).contains("readable"));
    let prompt = reading
        .context()
        .service::<atomcode_harness::seams::SystemPromptSvc>()
        .unwrap()
        .render();
    assert!(prompt.starts_with("PLAN MODE IS ACTIVE"), "{prompt}");
    drop(reading);

    // Even with approval wide open: plan mode is not an approval policy.
    let target = dir.join("out.txt");
    let yolo = "[[patch]]\nid = \"approval\"\nconfig = { mode = \"yolo\" }";
    let writing = start(tree(&dir, &write_script(&target), &[bundle::PLAN, yolo])).await;
    run_turn(&writing, "write").await.unwrap();
    assert!(!target.exists());
    assert!(transcript(&writing).contains("plan mode is active"));
}

// ---- session title ------------------------------------------------------

#[tokio::test]
async fn a_session_is_named_from_its_first_prompt_without_a_model_call() {
    let dir = scratch("title");
    let app = start(tree(
        &dir,
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = { script = [ { text = \"ok\" } ] }",
        &[],
    ))
    .await;
    run_turn(&app, "make the build stop failing on windows please")
        .await
        .unwrap();
    run_turn(&app, "and then update the changelog")
        .await
        .unwrap();

    let ctx = app.context();
    let title = ctx
        .service::<SessionTitleSvc>()
        .unwrap()
        .title(&ctx.only_session().unwrap())
        .await
        .unwrap();
    assert_eq!(title, "make the build stop failing on windows please");
    drop(app);

    let shorter = "[[patch]]\nid = \"session-title-first-prompt\"\nconfig = { max_words = 3, max_bytes = 80 }";
    let app = start(tree(
        &dir,
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = { script = [ { text = \"ok\" } ] }",
        &[shorter],
    ))
    .await;
    run_turn(&app, "make the build stop failing").await.unwrap();
    let ctx = app.context();
    let title = ctx
        .service::<SessionTitleSvc>()
        .unwrap()
        .title(&ctx.only_session().unwrap())
        .await
        .unwrap();
    assert_eq!(title, "make the build");
}

// ---- user questions -----------------------------------------------------

/// A human who allows every call, once.
struct AlwaysYes;

#[async_trait]
impl UserQuestions for AlwaysYes {
    fn describe(&self) -> String {
        "scripted human (always yes)".into()
    }
    async fn ask(&self, _question: &Question) -> Option<String> {
        Some(ANSWER_ALLOW.into())
    }
}

struct AlwaysYesPlugin;

#[async_trait]
impl Plugin for AlwaysYesPlugin {
    fn name(&self) -> &'static str {
        "user-questions-always-yes"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["user-questions"]
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let _ = ctx
            .provide::<UserQuestionsSvc>(Arc::new(AlwaysYes))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[tokio::test]
async fn with_nobody_to_ask_an_interactive_approval_refuses() {
    let dir = scratch("unattended");
    let target = dir.join("out.txt");
    let app = start(tree(&dir, &write_script(&target), &[bundle::INTERACTIVE])).await;
    run_turn(&app, "write").await.unwrap();
    assert!(!target.exists(), "silence is not consent");
    assert!(transcript(&app).contains("the user declined"));
}

#[tokio::test]
async fn a_human_provider_turns_the_same_approval_row_interactive() {
    let dir = scratch("interactive");
    let target = dir.join("out.txt");
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(AlwaysYesPlugin));

    let swap =
        "[[patch]]\nid = \"user-questions-unattended\"\nname = \"user-questions-always-yes\"";
    let mut app = App::new(
        registry,
        tree(&dir, &write_script(&target), &[bundle::INTERACTIVE, swap]),
    );
    app.start().await.unwrap();
    run_turn(&app, "write").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "written",
        "the approval policy did not change — only who it asks"
    );
}

// ---- telemetry and budget ----------------------------------------------

#[tokio::test]
async fn telemetry_is_a_listener_that_writes_one_line_per_turn() {
    let dir = scratch("telemetry");
    let log = dir.join("metrics.jsonl");
    let row = format!(
        "[[patch]]\nid = \"telemetry\"\ndisabled = false\nconfig = {{ path = {:?} }}\n",
        log.to_string_lossy()
    );
    let app = start(tree(
        &dir,
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = { script = [ { text = \"ok\" } ] }",
        &[row.as_str()],
    ))
    .await;
    run_turn(&app, "one").await.unwrap();
    run_turn(&app, "two").await.unwrap();

    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    let first: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first["turn"], 1);
    assert_eq!(first["stop"], "Stopped");
    assert_eq!(
        first["tokens"]["prompt"], 100,
        "it reads the shared projection rather than counting again"
    );
}

#[tokio::test]
async fn a_token_budget_ends_a_turn_the_round_budget_would_have_allowed() {
    let dir = scratch("budget");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    // The replay adapter reports 100 prompt tokens per round.
    let rows = "[[patch]]\nid = \"token-budget\"\nconfig = { max_prompt_tokens = 50 }\n\n\
                [[remove]]\nid = \"repeat-fuse\"\n\n\
                [[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 20 }";
    let script = format!(
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [\n  {}\n] }}\n",
        [r#"{ text = "again", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] }"#; 10].join(",\n  ")
    );
    let app = start(tree(&dir, &script, &[rows])).await;
    let outcome = run_turn(&app, "go").await.unwrap();
    assert_eq!(outcome.stop, StopReason::StoppedByPolicy);
    assert_eq!(outcome.rounds, 1, "the ceiling is checked every round");
}

#[tokio::test]
async fn the_todo_row_mounts_the_task_list() {
    let dir = scratch("todo");
    let app = start(tree(
        &dir,
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = { script = [ { text = \"ok\" } ] }",
        &[],
    ))
    .await;
    assert!(app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .names()
        .contains(&"todowrite".to_string()));
}

// ---- sensitive paths --------------------------------------------------------

fn read_script(path: &std::path::Path) -> String {
    script_one(
        "read_file",
        &format!(r#"{{ file_path = {:?} }}"#, path.to_string_lossy()),
    )
}

fn secret_at(dir: &std::path::Path, rel: &str) -> PathBuf {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "hunter2").unwrap();
    path
}

#[tokio::test]
async fn a_safe_tool_reading_a_key_is_refused_by_default() {
    let dir = scratch("sensitive-deny");
    let key = secret_at(&dir, ".ssh/id_rsa");
    let app = start(tree(&dir, &read_script(&key), &[])).await;
    run_turn(&app, "read it").await.unwrap();
    let text = transcript(&app);
    assert!(
        text.contains("sensitive path"),
        "refused with the reason: {text}"
    );
    assert!(
        !text.contains("hunter2"),
        "and the secret never reached the model: {text}"
    );
}

#[tokio::test]
async fn an_env_template_is_not_a_secret() {
    let dir = scratch("sensitive-template");
    let template = secret_at(&dir, ".env.example");
    let app = start(tree(&dir, &read_script(&template), &[])).await;
    run_turn(&app, "read it").await.unwrap();
    assert!(transcript(&app).contains("hunter2"));
}

#[tokio::test]
async fn yolo_lets_a_sensitive_read_through() {
    let dir = scratch("sensitive-yolo");
    let key = secret_at(&dir, ".aws/credentials");
    let app = start(tree(
        &dir,
        &read_script(&key),
        &["[[patch]]\nid = \"approval\"\nconfig = { mode = \"yolo\" }"],
    ))
    .await;
    run_turn(&app, "read it").await.unwrap();
    assert!(transcript(&app).contains("hunter2"));
}

/// A human who counts what they were asked, and allows each one.
struct CountingYes(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl UserQuestions for CountingYes {
    fn describe(&self) -> String {
        "scripted human (counting)".into()
    }
    async fn ask(&self, question: &Question) -> Option<String> {
        self.0.lock().unwrap().push(question.prompt.clone());
        Some(ANSWER_ALLOW.into())
    }
}

struct CountingYesPlugin(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl Plugin for CountingYesPlugin {
    fn name(&self) -> &'static str {
        "user-questions-counting"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["user-questions"]
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let _ = ctx
            .provide::<UserQuestionsSvc>(Arc::new(CountingYes(self.0.clone())))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[tokio::test]
async fn interactive_approval_is_asked_about_the_sensitive_read_and_only_that() {
    let dir = scratch("sensitive-ask");
    let key = secret_at(&dir, ".ssh/id_ed25519");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(CountingYesPlugin(asked.clone())));
    let swap = "[[patch]]\nid = \"user-questions-unattended\"\nname = \"user-questions-counting\"";
    let mut app = App::new(
        registry,
        tree(&dir, &read_script(&key), &[bundle::INTERACTIVE, swap]),
    );
    app.start().await.unwrap();
    run_turn(&app, "read it").await.unwrap();
    assert!(transcript(&app).contains("hunter2"), "yes means yes");
    let questions = asked.lock().unwrap().clone();
    assert_eq!(
        questions.len(),
        1,
        "asked once, by the gate, not again by approval: {questions:?}"
    );
    assert!(
        questions[0].contains("sensitive path"),
        "and the question says why: {}",
        questions[0]
    );
}

/// A human who allows the first call for good, and would refuse afterwards.
///
/// The refusal is the point: if the grant is not remembered, the second write
/// is asked about and denied, and the test says so in the transcript.
struct AlwaysThenNo(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl UserQuestions for AlwaysThenNo {
    fn describe(&self) -> String {
        "scripted human (always, then no)".into()
    }
    async fn ask(&self, question: &Question) -> Option<String> {
        let mut asked = self.0.lock().unwrap();
        asked.push(question.prompt.clone());
        if asked.len() == 1 {
            Some(ANSWER_ALWAYS.into())
        } else {
            Some(ANSWER_DENY.into())
        }
    }
}

struct AlwaysThenNoPlugin(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl Plugin for AlwaysThenNoPlugin {
    fn name(&self) -> &'static str {
        "user-questions-always-then-no"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["user-questions"]
    }
    fn description(&self) -> &'static str {
        "scripted human: allow_always once, then deny"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let _ = ctx
            .provide::<UserQuestionsSvc>(Arc::new(AlwaysThenNo(self.0.clone())))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[tokio::test]
async fn always_allow_is_asked_once_and_remembered_for_the_scope() {
    let dir = scratch("always");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(AlwaysThenNoPlugin(asked.clone())));
    let swap =
        "[[patch]]\nid = \"user-questions-unattended\"\nname = \"user-questions-always-then-no\"";
    // Two writes in one turn. `write_file` reports a tool-wide grant scope, so
    // an "always" on the first covers the second.
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { text = "one", calls = [ { name = "write_file", args = { file_path = "a.txt", content = "a" } } ] },
  { text = "two", calls = [ { name = "write_file", args = { file_path = "b.txt", content = "b" } } ] },
  { text = "done" },
] }
"#;
    let mut app = App::new(registry, tree(&dir, script, &[bundle::INTERACTIVE, swap]));
    app.start().await.unwrap();
    run_turn(&app, "write both").await.unwrap();

    let questions = asked.lock().unwrap().clone();
    assert_eq!(
        questions.len(),
        1,
        "asked once; the second write is covered by the grant: {questions:?}"
    );
    assert!(
        dir.join("a.txt").exists() && dir.join("b.txt").exists(),
        "both writes ran"
    );
}

#[tokio::test]
async fn an_answer_nobody_offered_is_a_refusal() {
    struct Yes;
    #[async_trait]
    impl UserQuestions for Yes {
        fn describe(&self) -> String {
            "a human answering a question that was never asked".into()
        }
        async fn ask(&self, _question: &Question) -> Option<String> {
            // What the old prompt took as consent. It is not one of the
            // answers any more, and consent is only ever the words offered
            // for it.
            Some("yes".into())
        }
    }
    struct YesPlugin;
    #[async_trait]
    impl Plugin for YesPlugin {
        fn name(&self) -> &'static str {
            "user-questions-stale-yes"
        }
        fn provides(&self) -> &'static [&'static str] {
            &["user-questions"]
        }
        fn description(&self) -> &'static str {
            "scripted human answering with a word nobody offered"
        }
        async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
            let _ = ctx
                .provide::<UserQuestionsSvc>(Arc::new(Yes))
                .map_err(|e| e.to_string())?;
            Ok(())
        }
    }

    let dir = scratch("stale-yes");
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(YesPlugin));
    let swap = "[[patch]]\nid = \"user-questions-unattended\"\nname = \"user-questions-stale-yes\"";
    let script = script_one("write_file", r#"{ file_path = "a.txt", content = "a" }"#);
    let mut app = App::new(registry, tree(&dir, &script, &[bundle::INTERACTIVE, swap]));
    app.start().await.unwrap();
    run_turn(&app, "write it").await.unwrap();
    assert!(!dir.join("a.txt").exists(), "unrecognised is not consent");
    assert!(
        transcript(&app).contains("not one of the values this approval offered"),
        "an unoffered word is refused as unoffered, not put in the person's mouth"
    );
}

// ---- open_file workspace pre-approval -----------------------------------
//
// `tool-open-file-workspace` is the first of coding's kernel `ToolMiddleware`
// gates to wear the harness shell. Its whole observable effect is a NEGATIVE:
// the human is not asked. So it needs both directions — a test that only proves
// "not asked" is also passed by a row that does nothing at all.

/// An opener that records instead of launching a GUI app.
#[derive(Default)]
struct Recording(Mutex<Vec<OpenTarget>>);

#[async_trait]
impl Opener for Recording {
    fn describe(&self) -> String {
        "a recording opener (nothing is launched)".into()
    }
    async fn open(&self, target: &OpenTarget) -> Result<String, String> {
        self.0.lock().unwrap().push(target.clone());
        Ok("recorded".into())
    }
}

struct RecordingPlugin(Arc<Recording>);

#[async_trait]
impl Plugin for RecordingPlugin {
    fn name(&self) -> &'static str {
        "opener-recording"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["opener"]
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let _ = ctx
            .provide::<OpenerSvc>(self.0.clone())
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn open_script(path: &std::path::Path) -> String {
    script_one(
        "open_file",
        &format!(r#"{{ file_path = {:?} }}"#, path.to_string_lossy()),
    )
}

/// Mount the gate row, an interactive approval, a human who counts, and an
/// opener that launches nothing. Returns what the human was asked.
async fn asked_about_opening(
    dir: &std::path::Path,
    workspace: &std::path::Path,
    target: &std::path::Path,
) -> Vec<String> {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(CountingYesPlugin(asked.clone())));
    registry.register(Arc::new(RecordingPlugin(Arc::new(Recording::default()))));
    // `tool-open-file` and an `opener` live in `REPL_APP`, which would also mount a
    // front end that reads stdin. Insert just the two rows this needs instead — the
    // recording opener fills the `opener` seam, so nothing is launched.
    let insert = format!(
        "[[insert]]\nname = \"opener-recording\"\n\n\
         [[insert]]\nname = \"tool-open-file\"\n\n\
         [[insert]]\nname = \"tool-open-file-workspace\"\nconfig = {{ working_dir = {ws:?} }}",
        ws = workspace.to_string_lossy()
    );
    let swap_human =
        "[[patch]]\nid = \"user-questions-unattended\"\nname = \"user-questions-counting\"";
    let mut app = App::new(
        registry,
        tree(
            dir,
            &open_script(target),
            &[bundle::INTERACTIVE, swap_human, &insert],
        ),
    );
    app.start().await.unwrap();
    run_turn(&app, "open it").await.unwrap();
    let out = asked.lock().unwrap().clone();
    out
}

#[tokio::test]
async fn an_open_file_inside_the_workspace_is_not_asked_about() {
    let dir = scratch("open-inside");
    let target = dir.join("note.txt");
    std::fs::write(&target, "hello").unwrap();
    let asked = asked_about_opening(&dir, &dir, &target).await;
    assert!(
        asked.is_empty(),
        "an in-workspace target is pre-approved, so nobody is asked: {asked:?}"
    );
}

#[tokio::test]
async fn an_open_file_outside_the_workspace_is_still_asked_about() {
    // The negative control for the test above. `open_file` is `RiskLevel::Risky`,
    // so silence here would mean the row had pre-approved everything — which
    // reads identically to "the row works" unless something is asked.
    let dir = scratch("open-outside");
    let elsewhere = scratch("open-outside-elsewhere");
    let target = elsewhere.join("note.txt");
    std::fs::write(&target, "hello").unwrap();
    let asked = asked_about_opening(&dir, &dir, &target).await;
    assert_eq!(
        asked.len(),
        1,
        "a target outside the workspace still reaches the human: {asked:?}"
    );
}

// ---- oversized output spills to an artifact -----------------------------
//
// `bash` is risky, so these run with the default (unattended) approval that
// allows safe calls only — which would refuse the call before it ever produced
// output. `yolo` is what makes the RESULT, not the authorization, the thing
// under test.

fn bash_script(command: &str) -> String {
    script_one("bash", &format!(r#"{{ command = {command:?} }}"#))
}

/// Mount the spill row over a scratch artifact dir and run one bash call.
/// Returns (the transcript, the artifact dir).
async fn spilled(dir: &std::path::Path, command: &str) -> (String, PathBuf) {
    let artifacts = dir.join("artifacts");
    let registry = atomcode_coding::on_harness::catalog();
    let insert = format!(
        "[[insert]]\nname = \"tool-output-artifact\"\nconfig = {{ dir = {a:?} }}",
        a = artifacts.to_string_lossy()
    );
    let yolo = "[[patch]]\nid = \"approval\"\nconfig = { mode = \"yolo\" }";
    // `start()` builds its own App from `atomcode_coding::on_harness::catalog()`, which would drop the
    // registration above — the row is not in the catalog yet.
    let mut app = App::new(registry, tree(dir, &bash_script(command), &[yolo, &insert]));
    app.start().await.unwrap();
    run_turn(&app, "run it").await.unwrap();
    (transcript(&app), artifacts)
}

#[tokio::test]
async fn an_oversized_tool_result_is_shown_head_and_tail_and_saved_whole() {
    let dir = scratch("artifact-big");
    // Sized **from the threshold itself**, not from a number typed beside it.
    //
    // It used to say "16 KiB is the threshold; 40 000 bytes clears it". Then
    // `69fdc7cae` widened the budget to 50 KiB — for a good reason, the model
    // was working around "output truncated" on ordinary diffs — and 40 000
    // bytes stopped being oversized. Nothing was wrong with the row and
    // nothing was wrong with the widening; the judgement had simply been
    // measuring against a number that no longer existed, and it went red
    // saying the feature was broken. Read the constant and it cannot happen
    // again: whatever the budget becomes, this is over it.
    //
    // Comfortably over, and still far from the 4 MiB artifact ceiling — that
    // is a different branch, with no artifact id.
    let oversized = atomcode_capabilities::tools::output_artifact::THRESHOLD_BYTES + 8 * 1024;
    let (text, artifacts) = spilled(&dir, &format!("printf 'x%.0s' $(seq 1 {oversized})")).await;
    assert!(
        text.contains("output truncated"),
        "an oversized result says it was cut: {}",
        &text[..text.len().min(400)]
    );
    assert!(
        text.contains("fetch_output(artifact_id="),
        "and says how to read the rest: {}",
        &text[..text.len().min(400)]
    );
    let saved: Vec<_> = std::fs::read_dir(&artifacts)
        .map(|d| {
            d.flatten()
                .filter(|e| e.file_name() != ".gitignore")
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(saved.len(), 1, "the whole output is on disk: {saved:?}");
    // The sentinel guards the dir on its own terms: present with the wildcard
    // body after this spill.
    assert_eq!(
        std::fs::read_to_string(artifacts.join(".gitignore")).unwrap(),
        "*\n",
        "the git sentinel is written on first spill"
    );
}

#[tokio::test]
async fn a_failed_shell_keeps_its_status_and_full_log_when_previewed() {
    let dir = scratch("artifact-failed-shell");
    let padding = atomcode_capabilities::tools::output_artifact::THRESHOLD_BYTES + 8 * 1024;
    let command = format!(
        "printf 'x%.0s' $(seq 1 {padding}); printf '\\nE_COMPILE_PREVIEW_PROBE\\n'; \
         printf 'y%.0s' $(seq 1 {padding}); exit 23"
    );
    let (text, artifacts) = spilled(&dir, &command).await;
    assert!(text.contains("fetch_output(artifact_id="), "{text}");
    assert!(text.contains("[exit code 23]"), "{text}");
    assert!(
        !text.contains("E_COMPILE_PREVIEW_PROBE"),
        "the middle of this log should require fetching the artifact"
    );

    let entries: Vec<_> = std::fs::read_dir(&artifacts)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name() != ".gitignore")
        .collect();
    assert_eq!(entries.len(), 1);
    let id = entries[0].file_name().into_string().unwrap();
    let store = atomcode_capabilities::tools::ArtifactStore::new(&artifacts);
    let middle = store.get(&id, padding, 128).unwrap().unwrap();
    assert!(String::from_utf8(middle)
        .unwrap()
        .contains("E_COMPILE_PREVIEW_PROBE"));
    let saved = std::fs::read_to_string(entries[0].path()).unwrap();
    assert_eq!(saved.matches('x').count(), padding + 1); // "exit code" has one x.
    assert_eq!(saved.matches('y').count(), padding);
    assert!(
        saved.ends_with("[exit code 23]"),
        "status must also be saved"
    );
}

#[tokio::test]
async fn both_shell_rows_offer_native_tail_without_changing_execution() {
    for row in ["tool-bash", "tool-bash-world"] {
        let dir = scratch(row);
        let artifacts = dir.join("artifacts");
        let other = if row == "tool-bash" {
            "tool-bash-world"
        } else {
            "tool-bash"
        };
        let config = format!(
            "[[patch]]\nid = {other:?}\ndisabled = true\n\n\
             [[patch]]\nid = {row:?}\ndisabled = false\n\n\
             [[patch]]\nid = \"approval\"\nconfig = {{ mode = \"yolo\" }}\n\n\
             [[insert]]\nname = \"tool-output-artifact\"\nconfig = {{ dir = {:?} }}",
            artifacts.to_string_lossy()
        );
        let script = script_one(
            "bash",
            r#"{command = "echo first; echo last; exit 23", output_tail_lines = 1}"#,
        );
        let app = start(tree(&dir, &script, &[&config])).await;
        run_turn(&app, "run it").await.unwrap();
        let text = transcript(&app);
        assert!(text.contains("[exit code 23]"), "{text}");
        assert!(!text.contains("first"), "{text}");
        assert!(text.contains("fetch_output(artifact_id="), "{text}");
        assert_eq!(
            std::fs::read_dir(&artifacts)
                .unwrap()
                .filter(|e| e.as_ref().unwrap().file_name() != ".gitignore")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn a_small_tool_result_is_left_alone() {
    // The negative control. Without it, a row that truncated everything — or one
    // that did nothing and let some other layer do the cutting — reads the same.
    let dir = scratch("artifact-small");
    let (text, artifacts) = spilled(&dir, "echo hello").await;
    assert!(text.contains("hello"), "the output is there: {text}");
    assert!(
        !text.contains("output truncated"),
        "and nothing was cut: {text}"
    );
    assert!(
        !artifacts.exists() || std::fs::read_dir(&artifacts).unwrap().next().is_none(),
        "nothing was written to the store either"
    );
}

// ---- the card is a fact --------------------------------------------------
//
// Asking a person used to be the one thing on screen that was not in the log:
// the question went out through `user-questions`, the answer came back as a
// tool result, and what the person decided was written nowhere. So a remounted
// panel lost the answer and a resumed session redrew an approved call with no
// sign anyone had been asked. These hold the two halves of the fix — the fact
// is committed, and it carries enough of the card to redraw it.

/// Every question this session put, with what came back.
///
/// Both halves of the exchange, in log order: a client connecting midway needs
/// the question to be there while it is still waiting, and the answer to say
/// what was decided.
fn logged_answers(app: &App) -> Vec<(Question, Option<String>, String)> {
    use atomcode_harness::session::SessionEvent;
    let mut out: Vec<(Question, Option<String>, String)> = Vec::new();
    for logged in app.context().only_session().unwrap().events() {
        match logged.event {
            SessionEvent::Asked { question, .. } => out.push((question, None, String::new())),
            SessionEvent::Answered { answer, by, .. } => {
                if let Some(last) = out.last_mut() {
                    last.1 = answer;
                    last.2 = by;
                }
            }
            _ => {}
        }
    }
    out
}

/// A human who records the whole question (prompt AND options) and allows.
struct Recorder(Arc<Mutex<Vec<(String, Vec<String>)>>>);

#[async_trait]
impl UserQuestions for Recorder {
    fn describe(&self) -> String {
        "scripted human (records the card)".into()
    }
    async fn ask(&self, question: &Question) -> Option<String> {
        self.0.lock().unwrap().push((
            question.prompt.clone(),
            question.options.iter().map(|o| o.value.clone()).collect(),
        ));
        Some(ANSWER_ALLOW.into())
    }
}

struct RecorderPlugin(Arc<Mutex<Vec<(String, Vec<String>)>>>);

#[async_trait]
impl Plugin for RecorderPlugin {
    fn name(&self) -> &'static str {
        "user-questions-recorder"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["user-questions"]
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let _ = ctx
            .provide::<UserQuestionsSvc>(Arc::new(Recorder(self.0.clone())))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[tokio::test]
async fn an_approval_is_a_fact_the_log_can_redraw() {
    let dir = scratch("approval-logged");
    let target = dir.join("out.txt");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(RecorderPlugin(asked.clone())));
    let swap = "[[patch]]\nid = \"user-questions-unattended\"\nname = \"user-questions-recorder\"";
    let tool = script_one(
        "write_file",
        &format!(
            r#"{{ file_path = {:?}, content = "written" }}"#,
            target.to_string_lossy()
        ),
    );
    let mut app = App::new(registry, tree(&dir, &tool, &[bundle::INTERACTIVE, swap]));
    app.start().await.unwrap();
    run_turn(&app, "write it").await.unwrap();

    let cards = logged_answers(&app);
    assert_eq!(cards.len(), 1, "one answered question, one fact: {cards:?}");
    let (question, answer, by) = &cards[0];
    assert_eq!(
        answer.as_deref(),
        Some(ANSWER_ALLOW),
        "the answer is the value the seam returned, verbatim — a screen \
         translates it, a log records it"
    );
    assert_eq!(
        by, "scripted human (records the card)",
        "and which front end gave it: the record is worth less without it the \
         moment two clients can answer one session"
    );
    // Everything a card needs to be drawn again: what was asked, the answers
    // that were offered (a bare `allow` means nothing without them), and the
    // call under review.
    assert!(
        question.prompt.contains("write_file"),
        "the card names the tool: {question:?}"
    );
    assert_eq!(
        question.values(),
        vec![
            ANSWER_ALLOW.to_string(),
            ANSWER_ALWAYS.to_string(),
            ANSWER_DENY.to_string()
        ],
        "and the options the person chose between"
    );
    let about = question
        .about
        .as_ref()
        .expect("an approval is about a call");
    assert_eq!(about.tool, "write_file");
    assert!(
        about.arguments.contains("out.txt"),
        "the bytes that ran, not a paraphrase: {about:?}"
    );
}

#[tokio::test]
async fn a_declined_question_is_logged_as_declined_and_not_as_absent() {
    // The negative control, and the reason `answer` is an Option rather than
    // just the value: "nobody answered" and "nobody was asked" are different
    // things to a person reading back, and a log that folded them together
    // would redraw a call nobody allowed as one that was never offered.
    let dir = scratch("decline-logged");
    let target = dir.join("out.txt");
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(DeclinesPlugin));
    let swap = "[[patch]]\nid = \"user-questions-unattended\"\nname = \"user-questions-declines\"";
    let tool = script_one(
        "write_file",
        &format!(
            r#"{{ file_path = {:?}, content = "written" }}"#,
            target.to_string_lossy()
        ),
    );
    let mut app = App::new(registry, tree(&dir, &tool, &[bundle::INTERACTIVE, swap]));
    app.start().await.unwrap();
    run_turn(&app, "write it").await.unwrap();

    assert!(!target.exists(), "a declined call does not run");
    let cards = logged_answers(&app);
    assert_eq!(cards.len(), 1, "asked and closed with nothing: {cards:?}");
    assert_eq!(
        cards[0].1, None,
        "a refusal is recorded as the absence of an answer"
    );
    assert_eq!(
        cards[0].2, "scripted human (declines)",
        "and the client that closed it is named"
    );
    assert!(
        cards[0].0.prompt.contains("write_file"),
        "and the question is still there, so the card can say what was refused"
    );
}

/// A person who says no, by returning nothing.
struct Declines;

#[async_trait]
impl UserQuestions for Declines {
    fn describe(&self) -> String {
        "scripted human (declines)".into()
    }
    async fn ask(&self, _question: &Question) -> Option<String> {
        None
    }
}

struct DeclinesPlugin;

#[async_trait]
impl Plugin for DeclinesPlugin {
    fn name(&self) -> &'static str {
        "user-questions-declines"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["user-questions"]
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let _ = ctx
            .provide::<UserQuestionsSvc>(Arc::new(Declines))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}
