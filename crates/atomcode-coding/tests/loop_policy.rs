//! Turn policy as rows: the round budget, provider retry, compaction and the
//! no-progress guard are none of the loop's business.

use atomcode_harness::agent::OnlySession;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use atomcode_harness::events::{AgentRequest, ModelRequest, ModelResponse, RequestError};
use atomcode_harness::seams::{AgentNoticeSinkSvc, CompactionSvc, StopReason};
use atomcode_harness::session::SessionEvent;
use atomcode_harness::{plugins, run_turn};
use atomcode_plexus::{App, ConfigTree, Layer, Next, Waterfall};

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

fn scratch(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("plexus-policy-{}-{tag}-{n}", std::process::id()));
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
         [[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 100, working_dir = {root:?} }}\n\n\
         [[patch]]\nid = \"skills\"\nconfig = {{ project_root = {root:?}, home = {home:?} }}\n\n\
         [[patch]]\nid = \"memory\"\nconfig = {{ project_root = {root:?} }}\n",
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

/// A model that answers once and stops.
///
/// Not an empty script: a response with neither text nor tool calls is now a
/// typed failure (`RequestError::empty`), because it cannot advance a turn and
/// silently accepting it produced empty assistant messages.
const NEVER_STOPS: &str = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [ { text = "ok" } ] }
"#;

/// Keeps calling a tool, so a round budget has something to bound.
fn always_calls(tool: &str, args: &str) -> String {
    let step = format!(r#"{{ text = "again", calls = [ {{ name = "{tool}", args = {args} }} ] }}"#);
    let steps = vec![step; 40].join(",\n  ");
    format!(
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [\n  {steps}\n] }}\n"
    )
}

async fn start(tree: ConfigTree) -> App {
    let mut app = App::new(atomcode_coding::on_harness::catalog(), tree);
    app.start().await.expect("must mount");
    app
}

#[tokio::test]
async fn the_round_budget_is_a_row_and_the_loop_only_has_a_fuse() {
    let dir = scratch("rounds");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let script = always_calls("read_file", r#"{ file_path = "a.txt" }"#);

    // With the row: the budget stops it, and says so.
    let capped = "[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 3 }\n\n\
                  [[remove]]\nid = \"repeat-fuse\"";
    let app = start(tree(&dir, &script, &[capped])).await;
    let outcome = run_turn(&app, "go").await.unwrap();
    assert_eq!(outcome.stop, StopReason::MaxRounds);
    assert_eq!(
        outcome.rounds, 4,
        "three work rounds and one text-only closing request"
    );
    drop(app);

    // Without it: the loop's own fuse is what stops it, named differently so a
    // missing policy is visible rather than looking like a normal ending. The
    // guard comes out too, so the fuse is the only thing left that can stop it.
    let no_cap = "[[remove]]\nid = \"round-cap\"\n\n[[remove]]\nid = \"tool-loop-guard\"\n\n[[remove]]\nid = \"repeat-fuse\"\n\n\
                  [[patch]]\nid = \"agent-loop\"\nconfig = { max_rounds = 5 }";
    let app = start(tree(&dir, &script, &[no_cap])).await;
    let outcome = run_turn(&app, "go").await.unwrap();
    assert_eq!(outcome.stop, StopReason::RunawayFuse);
    assert_eq!(outcome.rounds, 5);
}

/// The budget is a row, so it can be retuned on a *running* system — which is
/// what the front ends' `/patch` reaches. Mounted wide, then narrowed under the
/// running turn's feet: the turn must obey the patched value, not the one the
/// row was mounted with.
#[tokio::test]
async fn the_round_budget_is_reconfigurable_while_the_process_runs() {
    let dir = scratch("hot-rounds");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let script = always_calls("read_file", r#"{ file_path = "a.txt" }"#);

    // Wide enough that the mounted budget is not what ends this turn, and with
    // the other two stoppers out so `round-cap` is the only thing deciding.
    let wide = "[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 1000 }\n\n\
                [[remove]]\nid = \"repeat-fuse\"\n\n\
                [[remove]]\nid = \"tool-loop-guard\"";
    let mut app = start(tree(&dir, &script, &[wide])).await;

    app.patch(
        &Layer::from_toml("[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 4 }").unwrap(),
    )
    .await
    .expect("a running system takes a patch");

    let outcome = run_turn(&app, "go").await.unwrap();
    assert_eq!(outcome.stop, StopReason::MaxRounds);
    assert_eq!(
        outcome.rounds, 5,
        "four work rounds plus closing, not the 1000 it was mounted with"
    );
}

#[tokio::test]
async fn a_wall_clock_deadline_is_the_same_row_with_different_config() {
    let dir = scratch("deadline");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let script = always_calls("read_file", r#"{ file_path = "a.txt" }"#);
    // `max_seconds = 0` disables the deadline, so a turn that would trip an
    // enabled one runs on until the fuse. The two limits on this row are
    // independent, and neither is the loop's.
    let deadline =
        "[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 1000, max_seconds = 0 }\n\n\
                    [[remove]]\nid = \"tool-loop-guard\"\n\n[[remove]]\nid = \"repeat-fuse\"\n\n\
                    [[patch]]\nid = \"agent-loop\"\nconfig = { max_rounds = 10 }";
    let app = start(tree(&dir, &script, &[deadline])).await;
    let outcome = run_turn(&app, "go").await.unwrap();
    assert_eq!(outcome.stop, StopReason::RunawayFuse);
    assert_eq!(outcome.rounds, 10, "the loop's fuse, not the policy");

    // Turn the deadline on with a zero-second budget and it owns the decision
    // on the very first check.
    let immediate =
        "[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 1000, max_seconds = 1 }\n\n\
                     [[remove]]\nid = \"tool-loop-guard\"\n\n[[remove]]\nid = \"repeat-fuse\"";
    let app = start(tree(&dir, &script, &[immediate])).await;
    let outcome = run_turn(&app, "go").await.unwrap();
    assert!(
        matches!(
            outcome.stop,
            StopReason::StoppedByPolicy | StopReason::Stopped
        ),
        "a deadline that has not elapsed must not stop the turn early: {:?}",
        outcome.stop
    );
}

// ---- retry --------------------------------------------------------------

/// Fails the first `fail_times` requests, then succeeds. Registered *below*
/// the retry listener, so retrying re-runs it.
struct FlakyProvider {
    seen: Arc<std::sync::atomic::AtomicU32>,
    fail_times: u32,
    error: RequestError,
}

#[async_trait]
impl Waterfall<AgentRequest> for FlakyProvider {
    async fn handle(
        &self,
        _req: &mut ModelRequest,
        _next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        let n = self.seen.fetch_add(1, Ordering::SeqCst);
        if n < self.fail_times {
            return Err(self.error.clone());
        }
        Ok(ModelResponse {
            text: "recovered".into(),
            ..Default::default()
        })
    }
}

/// A transient failure the provider marked retryable.
fn transient(message: &str) -> RequestError {
    RequestError {
        retryable: true,
        http_status: Some(503),
        ..RequestError::message(message)
    }
}

/// An auth failure: retrying it burns time and money for nothing.
fn fatal(message: &str) -> RequestError {
    RequestError {
        retryable: false,
        http_status: Some(401),
        ..RequestError::message(message)
    }
}

async fn retry_case(
    fail_times: u32,
    error: RequestError,
    attempts: u32,
) -> (StopReason, String, u32) {
    let dir = scratch("retry");
    let row = format!(
        "[[patch]]\nid = \"llm-retry\"\nconfig = {{ attempts = {attempts}, backoff_ms = 1 }}\n"
    );
    let app = start(tree(&dir, NEVER_STOPS, &[row.as_str()])).await;
    let seen = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let _guard = app.context().on_waterfall::<AgentRequest>(
        Arc::new(FlakyProvider {
            seen: seen.clone(),
            fail_times,
            error,
        }),
        false,
    );
    let outcome = run_turn(&app, "go").await.unwrap();
    (
        outcome.stop,
        outcome.error.unwrap_or(outcome.text),
        seen.load(Ordering::SeqCst),
    )
}

#[tokio::test]
async fn retry_re_runs_the_request_rather_than_replaying_the_failure() {
    let (stop, text, attempts) = retry_case(2, transient("503 service unavailable"), 3).await;
    assert_eq!(stop, StopReason::Stopped);
    assert_eq!(text, "recovered");
    assert_eq!(attempts, 3, "two failures then a success — a real re-issue");
}

#[tokio::test]
async fn retry_gives_up_after_its_budget() {
    let (stop, error, attempts) = retry_case(99, transient("503 upstream down"), 3).await;
    assert_eq!(stop, StopReason::ProviderError);
    assert!(error.contains("503"), "{error}");
    assert_eq!(attempts, 3);
}

#[tokio::test]
async fn a_fatal_error_is_not_retried() {
    let (stop, error, attempts) = retry_case(99, fatal("401 invalid api key"), 3).await;
    assert_eq!(stop, StopReason::ProviderError);
    assert!(error.contains("401"), "{error}");
    assert_eq!(
        attempts, 1,
        "retrying an auth failure burns time and money for nothing"
    );
}

#[tokio::test]
async fn removing_the_retry_row_removes_the_retrying() {
    let dir = scratch("no-retry");
    let app = start(tree(&dir, NEVER_STOPS, &["[[remove]]\nid = \"llm-retry\""])).await;
    let seen = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let _guard = app.context().on_waterfall::<AgentRequest>(
        Arc::new(FlakyProvider {
            seen: seen.clone(),
            fail_times: 1,
            error: transient("503"),
        }),
        false,
    );
    let outcome = run_turn(&app, "go").await.unwrap();
    assert_eq!(outcome.stop, StopReason::ProviderError);
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

// ---- compaction ---------------------------------------------------------

#[tokio::test]
async fn compaction_is_a_seam_with_a_describable_provider() {
    let dir = scratch("compaction-seam");
    let app = start(tree(&dir, NEVER_STOPS, &[])).await;
    let compaction = app.context().service::<CompactionSvc>().unwrap();
    assert!(compaction.describe().contains("keep the last"));
    drop(app);

    let app = start(tree(
        &dir,
        NEVER_STOPS,
        &["[[remove]]\nid = \"compaction-tail\""],
    ))
    .await;
    assert!(!app.context().service_names().contains(&"compaction"));
}

#[tokio::test]
async fn compaction_cuts_the_projection_and_leaves_the_log_whole() {
    let dir = scratch("compaction");
    // The replay adapter reports 100 prompt tokens and a 128k window, so a
    // threshold this low makes every request cross it.
    let eager =
        "[[patch]]\nid = \"compaction-tail\"\nconfig = { threshold = 0.0000001, keep_turns = 1 }";
    let app = start(tree(&dir, NEVER_STOPS, &[eager])).await;

    run_turn(&app, "first question").await.unwrap();
    run_turn(&app, "second question").await.unwrap();
    run_turn(&app, "third question").await.unwrap();

    let log = app.context().only_session().unwrap();
    let compactions = log
        .events()
        .into_iter()
        .filter(|e| matches!(e.event, SessionEvent::Compacted { .. }))
        .count();
    assert!(compactions >= 1, "the threshold should have been crossed");

    let projected = log
        .derive_messages()
        .iter()
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        projected.contains("EARLIER IN THIS SESSION"),
        "the model sees a summary: {projected}"
    );
    assert!(
        projected.contains("first question"),
        "and the summary names what was asked"
    );

    // The facts are all still there — compaction is a projection decision.
    let raw = log
        .events()
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::UserMessage { .. }))
        .count();
    assert_eq!(raw, 3, "every user message is still in the log");
}

/// The window is what the trigger divides by, so the same conversation and the
/// same threshold must compact at one window and not at another.
///
/// The replay model reports 100 prompt tokens, so `0.0005` puts the bar at 64
/// of a 128k window — crossed — and at 500 of a 1M one — not crossed. Only the
/// window differs between the two runs.
///
/// This is the bug the row's `context_window` exists to prevent: a 1M-token
/// model whose window was never stated falls back to 128k, so it compacts at a
/// fraction of the context it actually had.
#[tokio::test]
async fn the_window_decides_whether_compaction_fires() {
    const THRESHOLD: &str = "0.0005";
    let script = |window: &str| {
        format!(
            "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\n\
             config = {{ context_window = {window}, script = [ {{ text = \"ok\" }} ] }}"
        )
    };
    let eager =
        format!("[[patch]]\nid = \"compaction-tail\"\nconfig = {{ threshold = {THRESHOLD}, keep_turns = 1 }}");

    let count_compactions = |log: &atomcode_harness::session::SessionLog| {
        log.events()
            .into_iter()
            .filter(|e| matches!(e.event, SessionEvent::Compacted { .. }))
            .count()
    };

    // 128k: 100 prompt tokens clears 64, so compaction fires.
    let dir = scratch("window-small");
    let app = start(tree(&dir, &script("128000"), &[&eager])).await;
    run_turn(&app, "first question").await.unwrap();
    run_turn(&app, "second question").await.unwrap();
    let small = app.context().only_session().unwrap();
    assert!(
        count_compactions(&small) >= 1,
        "a 128k window must compact well before a 1M one would"
    );
    drop(app);

    // 1M: the same 100 tokens is nowhere near 500, so nothing fires.
    let dir = scratch("window-large");
    let app = start(tree(&dir, &script("1000000"), &[&eager])).await;
    run_turn(&app, "first question").await.unwrap();
    run_turn(&app, "second question").await.unwrap();
    let large = app.context().only_session().unwrap();
    assert_eq!(
        count_compactions(&large),
        0,
        "a 1M window must not compact on the same history that a 128k one compacts"
    );
    assert!(
        large
            .derive_messages()
            .iter()
            .any(|m| m.text.contains("first question")),
        "and the history must still be whole"
    );
}

/// A model that pins a compaction budget smaller than its physical window is
/// measured against the budget: the same 100-token history that a 1M-window run
/// leaves whole is compacted by a run whose `effective_window` is 128k. The
/// physical window still governs overflow recovery; only pressure moves.
#[tokio::test]
async fn the_effective_window_compacts_a_big_physical_window_earlier() {
    const THRESHOLD: &str = "0.0005";
    // A 1M physical window, but the compaction budget is pinned to 128k: 100
    // prompt tokens clears 64 (128k * 0.0005), so compaction fires even though
    // the same history under the full 1M window would not.
    let script = "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\n\
                  config = { context_window = 1000000, effective_window = 128000, script = [ { text = \"ok\" } ] }";
    let eager = format!(
        "[[patch]]\nid = \"compaction-tail\"\nconfig = {{ threshold = {THRESHOLD}, keep_turns = 1 }}"
    );

    let count_compactions = |log: &atomcode_harness::session::SessionLog| {
        log.events()
            .into_iter()
            .filter(|e| matches!(e.event, SessionEvent::Compacted { .. }))
            .count()
    };

    let dir = scratch("effective-window");
    let app = start(tree(&dir, script, &[&eager])).await;
    run_turn(&app, "first question").await.unwrap();
    run_turn(&app, "second question").await.unwrap();
    let log = app.context().only_session().unwrap();
    assert!(
        count_compactions(&log) >= 1,
        "a 128k compaction budget must compact where the 1M physical window would not"
    );
}

fn compaction_cuts(log: &atomcode_harness::session::SessionLog) -> Vec<u64> {
    log.events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::Compacted { through, .. } => Some(through),
            _ => None,
        })
        .collect()
}

/// The trigger runs before every request of a turn, and pressure does not drop
/// between two rounds of the same turn when what is kept is itself large. A
/// history that was folded once has nothing new to fold until another turn
/// settles — so it is folded once, not once per round.
#[tokio::test]
async fn history_already_folded_is_not_folded_again() {
    let dir = scratch("fold-once");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let call =
        r#"{ text = "again", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] }"#;
    let script = format!(
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [\n  \
         {{ text = \"first answer\" }},\n  {call},\n  {call},\n  {call},\n  {call},\n  \
         {{ text = \"done\" }}\n] }}\n"
    );
    let eager = "[[patch]]\nid = \"compaction-tail\"\n\
                 config = { threshold = 0.0000001, keep_turns = 1 }\n\n\
                 [[remove]]\nid = \"repeat-fuse\"\n\n[[remove]]\nid = \"tool-loop-guard\"";
    let app = start(tree(&dir, &script, &[eager])).await;
    run_turn(&app, "first question").await.unwrap();
    run_turn(&app, "second question").await.unwrap();

    let cuts = compaction_cuts(&app.context().only_session().unwrap());
    assert_eq!(
        cuts.len(),
        1,
        "five requests in the second turn, one settled turn to fold: {cuts:?}"
    );
}

/// A summary is what the model knows of everything before it. A later
/// compaction that rebuilds its text from the raw log instead drops whatever
/// that summary said — a written one included, which is the one worth most.
#[tokio::test]
async fn a_later_compaction_keeps_what_the_earlier_summary_said() {
    let dir = scratch("keep-summary");
    let script = "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = { script = [ \
                  { text = \"a1\" }, { text = \"a2\" }, { text = \"a3\" }, { text = \"a4\" } ] }";
    let app = start(tree(&dir, script, &[])).await;
    run_turn(&app, "q1").await.unwrap();
    run_turn(&app, "q2").await.unwrap();
    let log = app.context().only_session().unwrap();
    let end_of_first_turn = log
        .events()
        .iter()
        .filter(|e| e.event.turn() <= 1)
        .map(|e| e.seq)
        .max()
        .unwrap();
    // What a written `/compact` leaves behind.
    atomcode_harness::session::apply_compaction(
        &app.context(),
        &log,
        atomcode_harness::seams::CompactionDecision::fold(
            end_of_first_turn,
            "WE-AGREED-TO-USE-POSTGRES",
        ),
    );
    run_turn(&app, "q3").await.unwrap();
    run_turn(&app, "q4").await.unwrap();

    let compaction = app.context().service::<CompactionSvc>().unwrap();
    let pressure = atomcode_harness::seams::CompactionAsk {
        history_limit: None,
        trigger: atomcode_kernel::message::CompactTrigger::Auto { utilization: 0.8 },
        window: 128_000,
        used_tokens: 102_400,
    };
    let decision = compaction
        .compact(&log, &pressure)
        .await
        .expect("turns settled since");
    atomcode_harness::session::apply_compaction(&app.context(), &log, decision);
    let projected = log
        .derive_messages()
        .iter()
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        projected.contains("WE-AGREED-TO-USE-POSTGRES"),
        "the earlier summary is gone: {projected}"
    );
    assert!(
        projected.contains("q2"),
        "what was asked since is listed: {projected}"
    );
    assert!(
        !projected.contains("- q1"),
        "what the earlier summary already stands for is not listed again: {projected}"
    );
}

/// A compaction strategy that says it would call a model and never finds
/// anything to commit — and counts how often `compact` was attempted.
struct Reluctant(Arc<AtomicU32>);

#[async_trait]
impl atomcode_harness::seams::Compaction for Reluctant {
    fn describe(&self) -> String {
        "asks a model, commits nothing".into()
    }
    fn calls_model(
        &self,
        _: &atomcode_harness::session::SessionLog,
        _: &atomcode_harness::seams::CompactionAsk,
    ) -> bool {
        true
    }
    async fn compact(
        &self,
        _: &atomcode_harness::session::SessionLog,
        _: &atomcode_harness::seams::CompactionAsk,
    ) -> Option<atomcode_harness::seams::CompactionDecision> {
        self.0.fetch_add(1, Ordering::SeqCst);
        None
    }
}

struct ReluctantRow(Arc<AtomicU32>, f32);

#[async_trait]
impl atomcode_plexus::Plugin for ReluctantRow {
    fn name(&self) -> &'static str {
        "compaction-reluctant"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    fn description(&self) -> &'static str {
        "a compaction that never commits"
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _: &serde_json::Value,
    ) -> Result<(), String> {
        let _ = ctx
            .provide::<CompactionSvc>(Arc::new(Reluctant(self.0.clone())))
            .map_err(|e| e.to_string())?;
        plugins::loop_policy::mount_compaction_trigger(ctx, self.1);
        Ok(())
    }
}

/// Pressure does not fall between two rounds of one turn, and the trigger runs
/// before each. A compaction that calls a model is tried once a turn — not once
/// a round, billed each time for finding nothing — and the start a driver was
/// shown for it is closed even though it committed nothing, or the driver
/// holds its work back for a compaction that is never going to finish.
#[tokio::test]
async fn a_slow_compaction_is_tried_once_a_turn_and_its_start_is_always_closed() {
    let dir = scratch("once-a-turn");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let call =
        r#"{ text = "again", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] }"#;
    let script = format!(
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [\n  \
         {call},\n  {call},\n  {call},\n  {call},\n  {{ text = \"done\" }}\n] }}\n"
    );
    let swap = "[[remove]]\nid = \"compaction-tail\"\n\n\
                [[insert]]\nid = \"compaction-reluctant\"\nname = \"compaction-reluctant\"\n\n\
                [[remove]]\nid = \"repeat-fuse\"\n\n[[remove]]\nid = \"tool-loop-guard\"";
    let compacts = Arc::new(AtomicU32::new(0));
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(ReluctantRow(compacts.clone(), 0.0000001)));
    let mut app = App::new(registry, tree(&dir, &script, &[swap]));
    app.start().await.expect("must mount");

    run_turn(&app, "first").await.unwrap();
    // The first request has no usage to measure; the four after it all do.
    assert_eq!(
        compacts.load(Ordering::SeqCst),
        1,
        "one compact attempt in the turn"
    );

    let events: Vec<SessionEvent> = app
        .context()
        .only_session()
        .unwrap()
        .events()
        .into_iter()
        .map(|e| e.event)
        .collect();
    let driven = plugins::handle::replay(&events, 128_000);
    let started = driven
        .iter()
        .position(|e| {
            matches!(
                e,
                atomcode_kernel::event::AgentEvent::CompactionStarted { .. }
            )
        })
        .expect("the driver was told a compaction started");
    assert!(
        driven[started..].iter().any(|e| matches!(
            e,
            atomcode_kernel::event::AgentEvent::Compacted {
                committed: false,
                ..
            }
        )),
        "and never that it finished"
    );
}

// ---- compaction written by the utility model -----------------------------

/// Swapping the strategy is a patch, not a rebuild: remove the model-free row,
/// insert the summarising one. One seam has one provider, so they replace.
fn swap_compaction(extra: &[&str]) -> Vec<String> {
    let mut rows = vec![
        "[[remove]]\nid = \"compaction-tail\"".to_string(),
        "[[insert]]\nid = \"compaction-summary\"\nname = \"compaction-summary\"\n\
         config = { threshold = 0.0000001, keep_turns = 1 }"
            .to_string(),
    ];
    rows.extend(extra.iter().map(|s| s.to_string()));
    rows
}

#[tokio::test]
async fn the_utility_model_writes_the_summary_when_the_summary_row_is_mounted() {
    let dir = scratch("summary-model");
    // A script per call, because the eager threshold compacts more than once.
    let utility = "[[insert]]\nid = \"llm-utility\"\nname = \"llm-utility-replay\"\n\
                   config = { script = [ { text = \"WE-AGREED-TO-USE-POSTGRES\" }, \
                                         { text = \"WE-AGREED-TO-USE-POSTGRES\" }, \
                                         { text = \"WE-AGREED-TO-USE-POSTGRES\" } ] }";
    let rows = swap_compaction(&[utility]);
    let extra: Vec<&str> = rows.iter().map(String::as_str).collect();
    let app = start(tree(&dir, NEVER_STOPS, &extra)).await;
    assert!(
        app.context().service_names().contains(&"compaction"),
        "the swap left the seam filled"
    );

    run_turn(&app, "first question").await.unwrap();
    run_turn(&app, "second question").await.unwrap();
    run_turn(&app, "third question").await.unwrap();

    let log = app.context().only_session().unwrap();
    let projected = log
        .derive_messages()
        .iter()
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        projected.contains("WE-AGREED-TO-USE-POSTGRES"),
        "the model's summary is what the continuation sees: {projected}"
    );
    assert!(
        !projected.contains("first question"),
        "and it replaced the raw list rather than joining it: {projected}"
    );
}

#[tokio::test]
async fn without_a_utility_model_the_summary_falls_back_to_the_model_free_list() {
    let dir = scratch("summary-fallback");
    // Mounted with no `llm-utility` row at all: the call resolves to nothing and
    // the model-free text stands, so a provider that is down degrades the
    // *quality* of the summary and nothing else.
    let rows = swap_compaction(&[]);
    let extra: Vec<&str> = rows.iter().map(String::as_str).collect();
    let app = start(tree(&dir, NEVER_STOPS, &extra)).await;

    run_turn(&app, "first question").await.unwrap();
    run_turn(&app, "second question").await.unwrap();
    run_turn(&app, "third question").await.unwrap();

    let log = app.context().only_session().unwrap();
    let projected = log
        .derive_messages()
        .iter()
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        projected.contains("EARLIER IN THIS SESSION"),
        "the fallback is the same block the model-free row would have written: {projected}"
    );
    assert!(
        projected.contains("first question"),
        "and it still names what was asked: {projected}"
    );
}

// ---- tool-loop guard ----------------------------------------------------

struct PendingPollTool;

#[async_trait]
impl atomcode_kernel::tool::Tool for PendingPollTool {
    fn name(&self) -> &str {
        "bash_poll"
    }
    fn description(&self) -> &str {
        "Scripted bounded background wait"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type":"object","properties":{"job_id":{"type":"string"},"wait_ms":{"type":"integer"}},"required":["job_id"]})
    }
    fn read_only_hint(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _: &str,
        ctx: &atomcode_kernel::tool::ToolContext,
    ) -> atomcode_kernel::tool::ToolResult {
        atomcode_capabilities::tools::bash::BashPollTool::report_pending(
            ctx.progress.source_id().unwrap(),
        );
        atomcode_kernel::tool::ToolResult {
            call_id: String::new(),
            content: "still waiting (localized)".into(),
            is_error: false,
            images: Vec::new(),
        }
    }
}

struct PendingPollRow;

#[async_trait]
impl atomcode_plexus::Plugin for PendingPollRow {
    fn name(&self) -> &'static str {
        "test-pending-poll"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _: &serde_json::Value,
    ) -> Result<(), String> {
        plugins::tools::mount(ctx, vec![Arc::new(PendingPollTool)])
    }
}

/// Both guards used to stop a real, silent build after a few successful polls.
/// Preserve the immediate-poll fuse, but let bounded live waits reach the round cap.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn bounded_background_waits_are_not_tool_loops_but_busy_polls_still_are() {
    for (wait, expected) in [
        ("", StopReason::MaxRounds),
        (", wait_ms = 60000", StopReason::MaxRounds),
        (", wait_ms = 0", StopReason::ToolLoopDetected),
        (", wait_ms = 1", StopReason::ToolLoopDetected),
    ] {
        for guard in ["tool-loop-guard", "repeat-fuse", "both"] {
            let dir = scratch("pending-poll");
            let script = always_calls("bash_poll", &format!("{{ job_id = \"bg-1\"{wait} }}"));
            let other = if guard == "tool-loop-guard" {
                "repeat-fuse"
            } else {
                "tool-loop-guard"
            };
            let remove = if guard == "both" {
                String::new()
            } else {
                format!("[[remove]]\nid = \"{other}\"\n")
            };
            let rows = format!(
                "[[patch]]\nid = \"tool-bash-world\"\nname = \"test-pending-poll\"\n\n\
                 [[patch]]\nid = \"round-cap\"\nconfig = {{ max_rounds = 8 }}\n\n\
                 {remove}"
            );
            let mut registry = atomcode_coding::on_harness::catalog();
            registry.register(Arc::new(PendingPollRow));
            let mut app = App::new(registry, tree(&dir, &script, &[&rows]));
            app.start().await.unwrap();
            let outcome = run_turn(&app, "watch the build").await.unwrap();
            assert_eq!(outcome.stop, expected, "guard {guard}, wait args {wait}");
            let messages = app.context().only_session().unwrap().derive_messages();
            if expected == StopReason::MaxRounds {
                assert!(!messages
                    .iter()
                    .any(|m| m.text.contains("Do NOT call `bash_poll`")
                        || m.text.contains("SAME tool call")));
            }
        }
    }
}

#[tokio::test]
async fn the_guard_warns_then_ends_a_turn_that_is_not_progressing() {
    let dir = scratch("guard");
    std::fs::write(dir.join("a.txt"), "same content every time").unwrap();
    let script = always_calls("read_file", r#"{ file_path = "a.txt" }"#);
    // Round budget above the guard's threshold, so the guard is what stops it.
    let rows = "[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 20 }\n\n\
                [[remove]]\nid = \"repeat-fuse\"\n\n\
                [[patch]]\nid = \"tool-loop-guard\"\nconfig = { warn_after = 2, stop_after = 3 }";
    let app = start(tree(&dir, &script, &[rows])).await;
    let outcome = run_turn(&app, "go").await.unwrap();

    assert_eq!(outcome.stop, StopReason::ToolLoopDetected);
    let text = app
        .context()
        .only_session()
        .unwrap()
        .derive_messages()
        .iter()
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("Change approach"),
        "the model gets a warning before the turn is taken away: {text}"
    );
    assert!(text.contains("Stopping"), "{text}");
}

#[tokio::test]
async fn the_guard_tells_a_repeating_todo_update_that_the_same_status_will_not_change_again() {
    let dir = scratch("guard-todo");
    // Seed a real item before repeating a no-op status update. Updating id 4
    // in an empty plan tests invalid arguments, not repeated valid updates.
    let repeated = r#"{ text = "again", calls = [ { name = "todowrite", args = { action = "update", id = 1, status = "completed" } } ] }"#;
    let script = format!("[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [{{ text = \"create plan\", calls = [{{ name = \"todowrite\", args = {{ todos = [{{ content = \"verify result\", status = \"completed\" }}] }} }}] }}, {}] }}", vec![repeated; 40].join(","));
    let rows = "[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 20 }\n\n\
                [[remove]]\nid = \"repeat-fuse\"\n\n\
                [[patch]]\nid = \"tool-loop-guard\"\nconfig = { warn_after = 3, stop_after = 5 }";
    let app = start(tree(&dir, &script, &[rows])).await;
    let outcome = run_turn(&app, "go").await.unwrap();

    assert_eq!(outcome.stop, StopReason::ToolLoopDetected);
    let text = app
        .context()
        .only_session()
        .unwrap()
        .derive_messages()
        .iter()
        .map(|message| message.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("reported Todo #1 as `completed`"),
        "the soft correction must name the status the repeated result reported: {text}"
    );
    assert!(text.contains("no logical state change"), "{text}");
    assert!(text.contains("Do NOT call `todowrite`"), "{text}");
}

/// A stop leaves the guard clean: the turn a person sends to get unstuck is
/// judged on its own — it runs the same rounds again, warns at its own pace,
/// and is not stopped on arrival by the previous turn's count. Issue #1633 saw
/// the opposite loop: after a stop the model re-entered the same state and the
/// next message hit the fuse again with nothing new said.
#[tokio::test]
async fn a_turn_after_a_stop_is_judged_fresh_by_the_guard() {
    let dir = scratch("guard-fresh-turn");
    let script = always_calls(
        "todowrite",
        r#"{ action = "update", id = 4, status = "completed" }"#,
    );
    let rows = "[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 20 }\n\n\
                [[remove]]\nid = \"repeat-fuse\"\n\n\
                [[patch]]\nid = \"tool-loop-guard\"\nconfig = { warn_after = 3, stop_after = 5 }";
    let app = start(tree(&dir, &script, &[rows])).await;

    let first = run_turn(&app, "go").await.unwrap();
    assert_eq!(first.stop, StopReason::ToolLoopDetected);
    assert_eq!(
        first.rounds, 5,
        "warned at 3, stopped at 5: one stop per turn's own count"
    );

    // The next turn on the same session starts from zero: had the count or the
    // tripped flag leaked across turns, this message would have been stopped
    // on the first call instead of running the full sequence again.
    let second = run_turn(&app, "again").await.unwrap();
    assert_eq!(second.stop, StopReason::ToolLoopDetected);
    assert_eq!(second.rounds, 5, "the second turn counts from zero");
}

/// Both guards see a busy poll. Whichever stops the turn first, the other
/// must not count a person's next request as one more poll in that turn.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn continuing_after_a_busy_poll_starts_both_guards_from_zero() {
    for (exact, batch) in [(5, 6), (6, 5)] {
        let dir = scratch("continue-poll");
        let script = always_calls("bash_poll", r#"{ job_id = "bg-1", wait_ms = 0 }"#);
        let rows = format!(
            r#"
[[patch]]
id = "tool-bash-world"
name = "test-pending-poll"
[[patch]]
id = "tool-loop-guard"
config = {{ warn_after = 3, stop_after = {exact} }}
[[patch]]
id = "repeat-fuse"
config = {{ nudge_at = 3, stop_at = {batch} }}
"#
        );
        let mut registry = atomcode_coding::on_harness::catalog();
        registry.register(Arc::new(PendingPollRow));
        let mut app = App::new(registry, tree(&dir, &script, &[&rows]));
        app.start().await.unwrap();
        for prompt in ["watch the build", "continue"] {
            let outcome = run_turn(&app, prompt).await.unwrap();
            assert_eq!(outcome.stop, StopReason::ToolLoopDetected);
            assert_eq!(outcome.rounds, 5, "{prompt}: exact={exact}, batch={batch}");
        }
    }
}

#[tokio::test]
async fn the_guard_does_not_fire_when_results_differ() {
    let dir = scratch("guard-progress");
    // Each call appends, so the result differs every time — that is progress,
    // not a loop, and the guard must not confuse the two. Counted rather than
    // timed: BSD `date` (macOS) has no `%N`, so two calls in the same second
    // answered the same and the guard, rightly, stopped the turn.
    let script = always_calls(
        "bash",
        r#"{ command = "echo x >> ticks && wc -l < ticks" }"#,
    );
    let rows = "[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 5 }\n\n\
                [[remove]]\nid = \"repeat-fuse\"\n\n\
                [[patch]]\nid = \"tool-loop-guard\"\nconfig = { warn_after = 2, stop_after = 3 }\n\n\
                [[patch]]\nid = \"approval\"\nconfig = { mode = \"yolo\" }";
    let app = start(tree(&dir, &script, &[rows])).await;
    let outcome = run_turn(&app, "go").await.unwrap();
    assert_eq!(
        outcome.stop,
        StopReason::MaxRounds,
        "a changing result is progress; the round budget is what should stop this"
    );
}

#[tokio::test]
async fn every_policy_row_can_be_removed_at_once() {
    let dir = scratch("no-policy");
    let strip = r#"
[[remove]]
id = "round-cap"
[[remove]]
id = "llm-retry"
[[remove]]
id = "compaction-tail"
[[remove]]
id = "tool-loop-guard"
"#;
    let app = start(tree(&dir, NEVER_STOPS, &[strip])).await;
    let outcome = run_turn(&app, "go").await.unwrap();
    // An empty script answers with no tool calls, so the turn ends normally.
    assert_eq!(outcome.stop, StopReason::Stopped);
    assert!(
        !app.context().service_names().contains(&"compaction"),
        "the compaction seam goes with its only provider"
    );
}

struct BudgetBatchProbe(Arc<AtomicU32>);

#[async_trait]
impl Waterfall<atomcode_harness::events::ToolsExecuteBatch> for BudgetBatchProbe {
    async fn handle(
        &self,
        batch: &mut atomcode_harness::events::ToolBatch,
        next: Next<'_, atomcode_harness::events::ToolsExecuteBatch>,
    ) -> Vec<atomcode_kernel::tool::ToolResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        next.run(batch).await
    }
}

struct BudgetProbe {
    seen: Arc<AtomicU32>,
    work: u32,
    fail_closing: bool,
    closing_started: Option<Arc<tokio::sync::Notify>>,
}

#[async_trait]
impl Waterfall<AgentRequest> for BudgetProbe {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        _: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        use atomcode_kernel::{provider::ToolChoice, tool::ToolCall};
        let n = self.seen.fetch_add(1, Ordering::SeqCst);
        if req.options.tool_choice == ToolChoice::None {
            if let Some(started) = &self.closing_started {
                started.notify_one();
                return std::future::pending().await;
            }
            assert!(req.tools.is_empty());
            assert!(req
                .messages
                .iter()
                .any(|m| m.text.contains("configured round budget")));
            if self.fail_closing {
                return Err(fatal("closing failed"));
            }
            return Ok(ModelResponse {
                text: "Budget reached. Read completed; more work remains.".into(),
                // A provider that ignores tool_choice must never apply this write.
                tool_calls: vec![ToolCall {
                    id: "forbidden".into(),
                    name: "write_file".into(),
                    arguments: r#"{"file_path":"forbidden.txt","content":"bad"}"#.into(),
                }],
                ..Default::default()
            });
        }
        if n >= self.work {
            return Ok(ModelResponse {
                text: "finished".into(),
                ..Default::default()
            });
        }
        Ok(ModelResponse {
            text: "working".into(),
            tool_calls: vec![ToolCall {
                id: format!("read-{n}"),
                name: "read_file".into(),
                arguments: r#"{"file_path":"a.txt"}"#.into(),
            }],
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn a_round_budget_closes_once_without_executing_tools_even_if_the_provider_ignores_it() {
    for fail_closing in [false, true] {
        let dir = scratch("budget-closing");
        std::fs::write(dir.join("a.txt"), "ok").unwrap();
        let app = start(tree(
            &dir,
            NEVER_STOPS,
            &["[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 1 }"],
        ))
        .await;
        let seen = Arc::new(AtomicU32::new(0));
        let batches = Arc::new(AtomicU32::new(0));
        let _batch_guard = app
            .context()
            .on_waterfall::<atomcode_harness::events::ToolsExecuteBatch>(
                Arc::new(BudgetBatchProbe(batches.clone())),
                Default::default(),
            );
        let _guard = app.context().on_waterfall::<AgentRequest>(
            Arc::new(BudgetProbe {
                seen: seen.clone(),
                work: 10,
                fail_closing,
                closing_started: None,
            }),
            Default::default(),
        );
        let result = run_turn(&app, "go").await.unwrap();
        assert_eq!(seen.load(Ordering::SeqCst), 2);
        assert_eq!(
            batches.load(Ordering::SeqCst),
            1,
            "only the work request may enter tool execution, regardless of tool approval"
        );
        assert!(!dir.join("forbidden.txt").exists());
        assert_eq!(
            result.stop,
            if fail_closing {
                StopReason::ProviderError
            } else {
                StopReason::MaxRounds
            }
        );
        if !fail_closing {
            assert!(result.text.contains("more work remains"));
        }
    }
}

#[tokio::test]
async fn an_unlimited_coding_turn_can_pass_three_hundred_rounds() {
    assert_eq!(atomcode_coding::on_harness::RUNAWAY_FUSE_ROUNDS, 0);
    let dir = scratch("unlimited-301");
    std::fs::write(dir.join("a.txt"), "ok").unwrap();
    let rows = "[[patch]]\nid = \"agent-loop\"\nconfig = { max_rounds = 0 }\n\n[[remove]]\nid = \"tool-loop-guard\"\n\n[[remove]]\nid = \"repeat-fuse\"";
    let app = start(tree(&dir, NEVER_STOPS, &[rows])).await;
    let seen = Arc::new(AtomicU32::new(0));
    let _guard = app.context().on_waterfall::<AgentRequest>(
        Arc::new(BudgetProbe {
            seen: seen.clone(),
            work: 301,
            fail_closing: false,
            closing_started: None,
        }),
        Default::default(),
    );
    let result = run_turn(&app, "go").await.unwrap();
    assert_eq!(result.stop, StopReason::Stopped);
    assert_eq!(result.rounds, 302);
    assert_eq!(seen.load(Ordering::SeqCst), 302);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn closing_is_cancellable_and_does_not_consume_queued_input() {
    let dir = scratch("cancel-closing");
    std::fs::write(dir.join("a.txt"), "ok").unwrap();
    let app = start(tree(
        &dir,
        NEVER_STOPS,
        &["[[patch]]\nid = \"round-cap\"\nconfig = { max_rounds = 1 }"],
    ))
    .await;
    let seen = Arc::new(AtomicU32::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let _guard = app.context().on_waterfall::<AgentRequest>(
        Arc::new(BudgetProbe {
            seen,
            work: 10,
            fail_closing: false,
            closing_started: Some(started.clone()),
        }),
        Default::default(),
    );
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    agent.send("go");
    let drive = atomcode_harness::drive(&app, &agent);
    let cancel = async {
        started.notified().await;
        agent.send("next request");
        agent.cancel();
    };
    let (result, _) = tokio::join!(drive, cancel);
    assert_eq!(result.unwrap().stop, StopReason::Cancelled);
    assert_eq!(
        agent.inbox().claim().message.as_deref(),
        Some("next request")
    );
}

struct PressureCycle(AtomicU32);
#[async_trait]
impl Waterfall<AgentRequest> for PressureCycle {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        let mut response = next.run(req).await?;
        let index = self.0.fetch_add(1, Ordering::SeqCst);
        response.usage = Some(atomcode_kernel::stream::TokenUsage {
            prompt: if index == 1 { 10 } else { 100 },
            completion: 1,
            cached: 0,
        });
        Ok(response)
    }
}

/// Reports a scheduled prompt size for each response, so one turn can cross the
/// trigger, spend both stages, fall below it and rise again. The schedule must
/// cover every response; a missing entry fails the test instead of silently
/// falling back to high pressure.
struct ScheduledPressure(AtomicU32, &'static [u32]);
#[async_trait]
impl Waterfall<AgentRequest> for ScheduledPressure {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        let mut response = next.run(req).await?;
        let index = self.0.fetch_add(1, Ordering::SeqCst) as usize;
        response.usage = Some(atomcode_kernel::stream::TokenUsage {
            prompt: self
                .1
                .get(index)
                .copied()
                .expect("ScheduledPressure needs an entry for every response"),
            completion: 1,
            cached: 0,
        });
        Ok(response)
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn automatic_compaction_rearms_after_pressure_falls_and_grows_in_one_turn() {
    let dir = scratch("pressure-cycles");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let call =
        r#"{ text = "again", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] }"#;
    let script = format!(
        r#"[[patch]]
id = "llm"
name = "llm-replay"
config = {{ script = [ {call}, {call}, {call}, {call}, {{ text = "done" }} ] }}
"#
    );
    let swap = r#"[[remove]]
id = "compaction-tail"
[[insert]]
id = "compaction-reluctant"
name = "compaction-reluctant"
[[remove]]
id = "repeat-fuse"
[[remove]]
id = "tool-loop-guard"
"#;
    let compacts = Arc::new(AtomicU32::new(0));
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(ReluctantRow(compacts.clone(), 0.0005)));
    let mut app = App::new(registry, tree(&dir, &script, &[swap]));
    app.start().await.unwrap();
    let _guard = app
        .context()
        .on_waterfall::<AgentRequest>(Arc::new(PressureCycle(AtomicU32::new(0))), false);
    run_turn(&app, "one long task").await.unwrap();
    assert_eq!(
        compacts.load(Ordering::SeqCst),
        2,
        "falling below the trigger must permit the next pressure cycle in the same turn"
    );
}

/// A strategy that counts what the trigger asks and can stop claiming a model
/// after `true_for` asks: `1` flips the verdict inside one turn, `u32::MAX`
/// keeps it stable.
struct CountingVerdict {
    asked: Arc<AtomicU32>,
    attempts: Arc<AtomicU32>,
    true_for: u32,
}

#[async_trait]
impl atomcode_harness::seams::Compaction for CountingVerdict {
    fn describe(&self) -> String {
        format!("claims a model for its first {} ask(s)", self.true_for)
    }
    fn calls_model(
        &self,
        _: &atomcode_harness::session::SessionLog,
        _: &atomcode_harness::seams::CompactionAsk,
    ) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst) < self.true_for
    }
    async fn compact(
        &self,
        _: &atomcode_harness::session::SessionLog,
        _: &atomcode_harness::seams::CompactionAsk,
    ) -> Option<atomcode_harness::seams::CompactionDecision> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        None
    }
}

struct VerdictRow {
    asked: Arc<AtomicU32>,
    attempts: Arc<AtomicU32>,
    true_for: u32,
    threshold: f32,
}

#[async_trait]
impl atomcode_plexus::Plugin for VerdictRow {
    fn name(&self) -> &'static str {
        "compaction-verdict"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    fn description(&self) -> &'static str {
        "a counted model verdict"
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _: &serde_json::Value,
    ) -> Result<(), String> {
        let _ = ctx
            .provide::<CompactionSvc>(Arc::new(CountingVerdict {
                asked: self.asked.clone(),
                attempts: self.attempts.clone(),
                true_for: self.true_for,
            }))
            .map_err(|e| e.to_string())?;
        plugins::loop_policy::mount_compaction_trigger(ctx, self.threshold);
        Ok(())
    }
}

/// Four tool rounds, a closing answer and one more turn's answer: the first
/// request has no usage, the four after it do.
async fn verdict_app(
    dir: &std::path::Path,
    asked: &Arc<AtomicU32>,
    attempts: &Arc<AtomicU32>,
    true_for: u32,
) -> App {
    verdict_app_with_rounds(dir, asked, attempts, true_for, 4, 0.0000001).await
}

/// A turn of `rounds` tool rounds plus the closing answer, followed by one more
/// turn's answer. The first request has no usage; the responses after it drive
/// the trigger. `threshold` is the fraction of the context window that counts as
/// pressure (the trigger is `window * threshold`), not a raw prompt-token count.
async fn verdict_app_with_rounds(
    dir: &std::path::Path,
    asked: &Arc<AtomicU32>,
    attempts: &Arc<AtomicU32>,
    true_for: u32,
    rounds: usize,
    threshold: f32,
) -> App {
    let call =
        r#"{ text = "again", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] }"#;
    let mut steps = vec![call; rounds];
    steps.push(r#"{ text = "done" }"#);
    steps.push(r#"{ text = "next" }"#);
    let script = format!(
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ context_window = 128000, script = [\n  \
         {}\n] }}\n",
        steps.join(",\n  ")
    );
    let swap = "[[remove]]\nid = \"compaction-tail\"\n\n\
                [[insert]]\nid = \"compaction-verdict\"\nname = \"compaction-verdict\"\n\n\
                [[remove]]\nid = \"repeat-fuse\"\n\n[[remove]]\nid = \"tool-loop-guard\"";
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(VerdictRow {
        asked: asked.clone(),
        attempts: attempts.clone(),
        true_for,
        threshold,
    }));
    let mut app = App::new(registry, tree(dir, &script, &[swap]));
    app.start().await.expect("must mount");
    app
}

async fn verdict_app_with_script(
    dir: &std::path::Path,
    asked: &Arc<AtomicU32>,
    attempts: &Arc<AtomicU32>,
    true_for: u32,
    threshold: f32,
    script: &str,
) -> App {
    let swap = "[[remove]]\nid = \"compaction-tail\"\n\n\
                [[insert]]\nid = \"compaction-verdict\"\nname = \"compaction-verdict\"\n\n\
                [[remove]]\nid = \"repeat-fuse\"\n\n[[remove]]\nid = \"tool-loop-guard\"";
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(VerdictRow {
        asked: asked.clone(),
        attempts: attempts.clone(),
        true_for,
        threshold,
    }));
    let mut app = App::new(registry, tree(dir, script, &[swap]));
    app.start().await.expect("must mount");
    app
}

/// Pressure does not fall between the rounds of a turn. Once both stages have
/// been spent, the trigger must stop asking the strategy — `calls_model`
/// projects the whole log — and only a new turn (or a pressure drop) may rearm
/// it. The verdict flips after the first ask so both stage slots get marked
/// inside one turn; the stable-verdict case is pinned separately below.
#[tokio::test]
async fn a_spent_turn_stops_asking_the_strategy_until_the_next_turn() {
    let dir = scratch("fast-path");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let asked = Arc::new(AtomicU32::new(0));
    let attempts = Arc::new(AtomicU32::new(0));
    let app = verdict_app(&dir, &asked, &attempts, 1).await;

    run_turn(&app, "first").await.unwrap();
    assert_eq!(
        asked.load(Ordering::SeqCst),
        2,
        "the two stages spend one ask each inside the turn"
    );
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "and each attempt reaches the strategy once"
    );

    run_turn(&app, "second").await.unwrap();
    assert_eq!(
        asked.load(Ordering::SeqCst),
        3,
        "a new turn rearms the trigger instead of leaving it silent"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

/// A verdict that never flips is still asked for on every request: the trigger
/// cannot know it changed without asking, and caching the last answer would
/// skip a flip that may be the stub a shrinking request depends on. The fast
/// path only stops asking once both stages are spent, which a stable verdict
/// never reaches — this pins that cost so a future "optimization" cannot make
/// the trigger deaf to the stub.
///
/// Not the same case as `a_spent_turn_stops_asking_the_strategy_until_the_next_turn`:
/// that verdict flips after one ask (2 asks / 2 attempts); this one never flips,
/// so every request still asks (`asked` grows) while only the slow stage is
/// attempted (`attempts == 1`). `asked` counts `calls_model`; `attempts` counts
/// `compact` — different counters for different stages.
#[tokio::test]
async fn a_stable_verdict_is_still_asked_each_request() {
    let dir = scratch("stable-verdict");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let asked = Arc::new(AtomicU32::new(0));
    let attempts = Arc::new(AtomicU32::new(0));
    let app = verdict_app(&dir, &asked, &attempts, u32::MAX).await;

    run_turn(&app, "first").await.unwrap();
    assert_eq!(
        asked.load(Ordering::SeqCst),
        4,
        "one ask per request after the first, whether or not the stage is spent"
    );
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "the slow stage is still attempted only once"
    );
}

/// The fast path and the pressure rearm meet: after both stages are spent, a
/// high request is skipped without asking; a drop below the trigger then removes
/// the entry, so the next high request asks the strategy again in the same turn.
/// Without the gate that skipped ask would run (4 asks); without the rearm the
/// last ask would stay silent (2 asks). The 3/3 pinned here is the only count
/// that needs both paths.
#[tokio::test]
async fn a_pressure_drop_rearms_the_fast_path_inside_one_turn() {
    let dir = scratch("fast-path-rearm");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let asked = Arc::new(AtomicU32::new(0));
    let attempts = Arc::new(AtomicU32::new(0));
    // Five tool rounds and the closing answer. The first request has no usage;
    // each response then sets the pressure the next request sees: high, high,
    // high (gate skips), low (entry removed), high (asks again).
    let app = verdict_app_with_rounds(&dir, &asked, &attempts, 1, 5, 0.0005).await;
    let _guard = app.context().on_waterfall::<AgentRequest>(
        Arc::new(ScheduledPressure(
            AtomicU32::new(0),
            &[100, 100, 100, 10, 100, 100],
        )),
        false,
    );

    run_turn(&app, "first").await.unwrap();
    assert_eq!(
        asked.load(Ordering::SeqCst),
        3,
        "the gate skipped one high request, the drop rearmed, and the rise asked again"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_zero_round_turn_builds_a_valid_script() {
    let dir = scratch("zero-rounds");
    let asked = Arc::new(AtomicU32::new(0));
    let attempts = Arc::new(AtomicU32::new(0));
    let app = verdict_app_with_rounds(&dir, &asked, &attempts, 1, 0, 0.0005).await;
    // The second turn must see a usage-bearing request, and the trigger is
    // 0.0005 * 128_000 = 64 tokens. Report 100 explicitly instead of relying
    // on the replay provider's own hardcoded prompt count, so this test is
    // about the zero-round script and not about that fixture.
    let _guard = app.context().on_waterfall::<AgentRequest>(
        Arc::new(ScheduledPressure(AtomicU32::new(0), &[100, 100])),
        false,
    );

    let outcome = run_turn(&app, "first").await.unwrap();
    assert_eq!(outcome.steps, 1, "the closing answer is one model step");
    assert!(outcome.text.contains("done"), "{:?}", outcome.text);
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert_eq!(attempts.load(Ordering::SeqCst), 0);

    // The second turn's request carries the first response's scheduled usage:
    // a usage-bearing request must still reach the trigger, so the zero
    // counters above are not a dead-test artifact.
    let second = run_turn(&app, "second").await.unwrap();
    assert_eq!(second.steps, 1, "the second turn is one model step");
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "a usage-bearing request asks the strategy"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

/// Two root sessions share one trigger row. A spends both stages; B's own first
/// turn must still be asked and attempted instead of inheriting A's gate.
#[tokio::test]
async fn a_second_session_still_gets_its_own_attempt() {
    let dir = scratch("two-sessions");
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let call =
        r#"{ text = "again", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] }"#;
    // A: four tool rounds + closing; B: one tool round + closing.
    let script = format!(
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ context_window = 128000, script = [\n  \
         {call},\n  {call},\n  {call},\n  {call},\n  {{ text = \"a done\" }},\n  {call},\n  {{ text = \"b done\" }}\n] }}\n"
    );
    let asked = Arc::new(AtomicU32::new(0));
    let attempts = Arc::new(AtomicU32::new(0));
    let app = verdict_app_with_script(&dir, &asked, &attempts, 1, 0.0000001, &script).await;

    let a = atomcode_harness::create_agent(&app).await.unwrap();
    let b = atomcode_harness::create_agent(&app).await.unwrap();
    assert_ne!(a.session_id(), b.session_id());
    // Both agents reach their first turn's gate; a gate keyed only by turn
    // would see A's spent slots and skip B.

    a.send("first");
    atomcode_harness::drive(&app, &a).await.unwrap();
    assert_eq!(a.session().current_turn(), 1);
    assert_eq!(b.session().current_turn(), 0);
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);

    b.send("second");
    atomcode_harness::drive(&app, &b).await.unwrap();
    assert_eq!(b.session().current_turn(), 1);
    assert_eq!(
        asked.load(Ordering::SeqCst),
        3,
        "the second session must still be asked instead of inheriting A's gate"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

/// Each agent's repeats are its own. Two agents on one tree — a lead and its
/// members, or a parent and a `task` child — share both guards, and a count or
/// a trip that is not keyed by session lets one agent's calls stop another's
/// turn.
#[tokio::test]
async fn one_agents_repeats_never_stop_another_agents_turn() {
    for guard in ["tool-loop-guard", "repeat-fuse"] {
        let dir = scratch("per-agent-guard");
        std::fs::write(dir.join("a.txt"), "same content every time").unwrap();
        let call = r#"{ text = "again", calls = [ { name = "read_file", args = { file_path = "a.txt" } } ] }"#;
        let script = format!(
            "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [{call}, {call}, {{ text = \"first done\" }}, {call}, {call}, {{ text = \"second done\" }}] }}"
        );
        let (other, limits) = if guard == "tool-loop-guard" {
            ("repeat-fuse", "warn_after = 2, stop_after = 3")
        } else {
            (
                "tool-loop-guard",
                "nudge_at = 2, stop_at = 3, poll_after_secs = 0",
            )
        };
        let rows = format!(
            "[[patch]]\nid = \"round-cap\"\nconfig = {{ max_rounds = 20 }}\n\n\
             [[remove]]\nid = \"{other}\"\n\n\
             [[patch]]\nid = \"{guard}\"\nconfig = {{ {limits} }}"
        );
        let app = start(tree(&dir, &script, &[&rows])).await;
        let first = atomcode_harness::create_agent(&app).await.unwrap();
        let second = atomcode_harness::create_agent(&app).await.unwrap();
        first.send("go");
        let outcome = atomcode_harness::drive(&app, &first).await.unwrap();
        assert_ne!(outcome.stop, StopReason::ToolLoopDetected, "guard {guard}");
        second.send("go");
        let outcome = atomcode_harness::drive(&app, &second).await.unwrap();
        assert_ne!(
            outcome.stop,
            StopReason::ToolLoopDetected,
            "guard {guard}: the second agent repeated twice, under the limit of three"
        );
        assert_eq!(outcome.text, "second done", "guard {guard}");
    }
}

/// `write_file` replaces a whole file. Over one this conversation has never
/// read, edited or written, it is refused and nothing changes; read it once
/// and the same write goes through. A file that does not exist yet is created
/// as before.
#[tokio::test]
async fn overwriting_a_file_this_conversation_never_read_is_refused() {
    let dir = scratch("write-guard");
    std::fs::write(dir.join("notes.md"), "## 1. kept\nearlier work\n").unwrap();
    let script = r###"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { text = "", calls = [ { name = "write_file", args = { file_path = "notes.md", content = "## 1. new\n" } } ] },
  { text = "", calls = [ { name = "write_file", args = { file_path = "fresh.md", content = "fresh\n" } } ] },
  { text = "", calls = [ { name = "read_file", args = { file_path = "notes.md" } } ] },
  { text = "", calls = [ { name = "write_file", args = { file_path = "notes.md", content = "## 1. new\n" } } ] },
  { text = "done" },
] }
"###;
    let rows = "[[patch]]\nid = \"approval\"\nconfig = { mode = \"yolo\" }";
    let app = start(tree(&dir, script, &[rows])).await;
    let outcome = run_turn(&app, "go").await.unwrap();
    assert_eq!(outcome.text, "done");

    let results: Vec<(bool, String)> = app
        .context()
        .only_session()
        .unwrap()
        .events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::ToolResultLogged {
                is_error, content, ..
            } => Some((is_error, content)),
            _ => None,
        })
        .collect();
    assert!(results[0].0, "{:?}", results[0]);
    assert!(
        results[0].1.contains("has not read it") && results[0].1.contains("read_file"),
        "the refusal says what to do: {}",
        results[0].1
    );
    assert!(!results[1].0, "a new file is created: {:?}", results[1]);
    assert!(
        !results[3].0,
        "after a read the write goes through: {:?}",
        results[3]
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.md")).unwrap(),
        "## 1. new\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("fresh.md")).unwrap(),
        "fresh\n"
    );
}

// ---- the resumed session's first request ---------------------------------

/// A compaction strategy that records whether the trigger consulted it on a
/// resumed session's first request, and what the ask carried.
/// A compaction strategy that counts how often the trigger consulted it and
/// commits nothing — the shape a fold that could not find anything takes, so
/// `auto`'s "could not fold, but tells" path is observable.
struct ResumeProbe;

#[async_trait]
impl atomcode_harness::seams::Compaction for ResumeProbe {
    fn describe(&self) -> String {
        "probes the resumed-session check".into()
    }
    fn calls_model(
        &self,
        _: &atomcode_harness::session::SessionLog,
        _: &atomcode_harness::seams::CompactionAsk,
    ) -> bool {
        true
    }
    async fn compact(
        &self,
        _: &atomcode_harness::session::SessionLog,
        _: &atomcode_harness::seams::CompactionAsk,
    ) -> Option<atomcode_harness::seams::CompactionDecision> {
        None
    }
}

struct ResumeProbeRow {
    policy: &'static str,
}

#[async_trait]
impl atomcode_plexus::Plugin for ResumeProbeRow {
    fn name(&self) -> &'static str {
        "compaction-resume-probe"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    fn description(&self) -> &'static str {
        "a compaction that probes the resumed-session check"
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _: &serde_json::Value,
    ) -> Result<(), String> {
        let _ = ctx
            .provide::<CompactionSvc>(Arc::new(ResumeProbe))
            .map_err(|e| e.to_string())?;
        plugins::loop_policy::mount_compaction_trigger_with_policy(
            ctx,
            0.5,
            None,
            plugins::loop_policy::ResumePolicy::parse(self.policy),
        );
        Ok(())
    }
}

/// A resume probe that COUNTS every model-touching seam call, so a test can pin
/// that `auto` never invokes a model. `calls_model` reports the configured
/// verdict (model-free=false / model-writing=true) WITHOUT counting itself — the
/// count of interest is whether `compact_attempt` (the real fold) ever runs,
/// because that is the call that would produce a summary bill.
struct ResumeCountProbe {
    calls_model_verdict: bool,
    attempts: Arc<AtomicU32>,
}

#[async_trait]
impl atomcode_harness::seams::Compaction for ResumeCountProbe {
    fn describe(&self) -> String {
        "counts the resumed-session fold attempts".into()
    }
    fn calls_model(
        &self,
        _: &atomcode_harness::session::SessionLog,
        _: &atomcode_harness::seams::CompactionAsk,
    ) -> bool {
        self.calls_model_verdict
    }
    async fn compact(
        &self,
        _: &atomcode_harness::session::SessionLog,
        _: &atomcode_harness::seams::CompactionAsk,
    ) -> Option<atomcode_harness::seams::CompactionDecision> {
        // The real fold runs here — count it: under `auto` this must never happen
        // when `calls_model` says yes (no summary bill).
        self.attempts.fetch_add(1, Ordering::SeqCst);
        None
    }
}

struct ResumeCountProbeRow {
    policy: &'static str,
    calls_model_verdict: bool,
    attempts: Arc<AtomicU32>,
}

#[async_trait]
impl atomcode_plexus::Plugin for ResumeCountProbeRow {
    // Same plugin name as ResumeProbeRow so the shared `resume_rows` fixture
    // (which inserts/patches by this id) mounts this counting probe unchanged.
    fn name(&self) -> &'static str {
        "compaction-resume-probe"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    fn description(&self) -> &'static str {
        "a counted resume-probe compaction"
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _: &serde_json::Value,
    ) -> Result<(), String> {
        let _ = ctx
            .provide::<CompactionSvc>(Arc::new(ResumeCountProbe {
                calls_model_verdict: self.calls_model_verdict,
                attempts: self.attempts.clone(),
            }))
            .map_err(|e| e.to_string())?;
        plugins::loop_policy::mount_compaction_trigger_with_policy(
            ctx,
            0.5,
            None,
            plugins::loop_policy::ResumePolicy::parse(self.policy),
        );
        Ok(())
    }
}

fn resume_count_registry(
    policy: &'static str,
    calls_model_verdict: bool,
    attempts: &Arc<AtomicU32>,
) -> atomcode_plexus::PluginRegistry {
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(ResumeCountProbeRow {
        policy,
        calls_model_verdict,
        attempts: attempts.clone(),
    }));
    registry
}

/// A user message big enough that the session's stored projection clears the
/// probe's 0.5 threshold: the resume check is deliberately silent under it, so
/// a test that writes a few dozen tokens of history proves nothing about a
/// heavy resume. ~40k tokens of text, well past the line.
fn heavy_prompt(tag: &str) -> String {
    let mut text = format!("question {tag}: ");
    while text.len() < 160_000 {
        text.push_str("the earlier conversation carried a great deal of work. ");
    }
    text
}

fn resumed_notice(log: &atomcode_harness::session::SessionLog) -> Option<String> {
    log.events().into_iter().find_map(|e| match e.event {
        SessionEvent::Notice {
            notice: atomcode_kernel::session::NoticeKind::ResumedContextHeavy,
            detail,
            ..
        } => Some(detail),
        _ => None,
    })
}

/// A test sink that CAPTURES the non-persisted display notices instead of
/// sending them to a driver.
///
/// The resumed-session hint is now non-persisted: it goes through the
/// `agent-notice-sink` seam rather than the session log, so a test can no longer
/// read it from `log.events()`. This sink stands in for the driver handle's event
/// channel and records every hint, so the tests pin the same facts
/// (the hint was shown, and shown exactly once) against the captured notices.
struct CapturingNoticeSink {
    captured: Mutex<Vec<String>>,
}

impl atomcode_harness::seams::AgentNoticeSink for CapturingNoticeSink {
    fn describe(&self) -> String {
        "a test sink that captures non-persisted display notices".into()
    }
    fn hint(&self, _session: &str, detail: String) {
        self.captured
            .lock()
            .expect("captured poisoned")
            .push(detail);
    }
}

/// Register `sink` as the `agent-notice-sink` on an app's ROOT context. The root
/// context outlives every plugin, so the seam is filled before the compaction
/// trigger runs and stays filled for the whole app lifetime.
fn install_notice_sink(app: &App, sink: Arc<CapturingNoticeSink>) {
    let _ = app
        .context()
        .provide::<AgentNoticeSinkSvc>(sink)
        .expect("must provide the notice sink");
}

/// The non-persisted notices `sink` captured, in emission order.
fn captured_notices(sink: &CapturingNoticeSink) -> Vec<String> {
    sink.captured.lock().expect("captured poisoned").clone()
}

/// A resumed session's first request is the one that rides the whole stored
/// history at the cold rate, and the pressure threshold is measured against a
/// window the session may not have lived up to yet. These tests build the real
/// shape: one app writes a session to the durable store, a SECOND app resumes
/// that id — the only path that gives the resumed session's first request a
/// stored history to be heavy about.
fn resume_rows(id: &str, store: &str) -> Vec<String> {
    vec![
        "[[remove]]\nid = \"compaction-tail\"".to_string(),
        "[[insert]]\nid = \"compaction-resume-probe\"\nname = \"compaction-resume-probe\""
            .to_string(),
        format!("[[patch]]\nid = \"session-persistence-jsonl\"\nconfig = {{ root = {store:?} }}"),
        format!("[[patch]]\nid = \"session\"\nconfig = {{ id = {id:?}, resume = true }}"),
    ]
}

fn probe_registry(policy: &'static str) -> atomcode_plexus::PluginRegistry {
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(ResumeProbeRow { policy }));
    registry
}

/// With `prompt` (the default) the resumed session's first request says once
/// that the context came back heavy — and says nothing at all on a session that
/// did not resume, or on a second turn of the same resumed session.
#[tokio::test]
async fn a_resumed_session_is_told_once_its_context_came_back_heavy() {
    let dir = scratch("resume-prompt");
    let store = dir.join("sessions");
    std::fs::create_dir_all(&store).unwrap();
    let id = format!("resume-prompt-{}", std::process::id());

    // App one: a fresh session with real history, written to the durable store.
    // The history must be big enough to clear the probe's 0.5 threshold — the
    // check is deliberately silent under it, and a test that writes 43 tokens
    // of history proves nothing about a heavy resume.
    let writer_rows = resume_rows(&id, store.to_str().unwrap());
    let writer_rows: Vec<&str> = writer_rows.iter().map(String::as_str).collect();
    let mut app = App::new(
        probe_registry("prompt"),
        tree(&dir, NEVER_STOPS, &writer_rows),
    );
    app.start().await.expect("must mount");
    run_turn(&app, &heavy_prompt("first")).await.unwrap();
    run_turn(&app, &heavy_prompt("second")).await.unwrap();
    let wrote = app.context().only_session().unwrap();
    assert!(
        wrote.events().iter().any(|e| matches!(
            e.event,
            SessionEvent::Usage { usage, .. } if usage.prompt > 0
        )),
        "the writing session must have reported usage for the store to carry"
    );
    drop(app);

    // App two: the SAME session id, resumed. Its first request is the moment
    // under test. The hint is non-persisted, so a capturing sink stands in for
    // the driver handle's event channel and records what the person is told.
    let resumed_rows = resume_rows(&id, store.to_str().unwrap());
    let resumed_rows: Vec<&str> = resumed_rows.iter().map(String::as_str).collect();
    let sink = Arc::new(CapturingNoticeSink {
        captured: Mutex::new(Vec::new()),
    });
    let mut app = App::new(
        probe_registry("prompt"),
        tree(&dir, NEVER_STOPS, &resumed_rows),
    );
    install_notice_sink(&app, sink.clone());
    app.start().await.expect("must mount");
    // Diagnostic: what the resumed tree actually says about resuming, and what
    // the log carried into the first request.
    let resume_flag = app
        .context()
        .service::<atomcode_harness::seams::SessionDefaultsSvc>()
        .map(|d| d.resume);
    run_turn(&app, "back after a long gap").await.unwrap();
    let log = app.context().only_session().unwrap();
    let events_before = log.events().len();
    let est = log
        .derive_messages()
        .iter()
        .map(atomcode_kernel::message::Message::estimate_tokens)
        .sum::<u32>();
    let captured = captured_notices(&sink);
    let notice = captured.first().cloned().unwrap_or_else(|| {
        panic!(
            "the resumed session's first request is told the history came back heavy; \
             resume_flag={resume_flag:?}, events_after={events_before}, \
             est_tokens={est}, captured={captured:?}"
        )
    });
    assert!(
        notice.contains("already uses") && notice.contains("/compact"),
        "the notice says how full it is and what to do: {notice}"
    );
    // Non-persisted: the hint is NOT in the session log — that is the whole point
    // (a display fact must not couple to the session format version).
    assert!(
        resumed_notice(&log).is_none(),
        "the non-persisted hint must not be written to the session log"
    );

    // The latch is per session: a second turn does not say it again.
    run_turn(&app, "and again").await.unwrap();
    assert_eq!(
        captured_notices(&sink).len(),
        1,
        "the resume check latches per session: said once, not per turn"
    );
    drop(app);

    // A session that did NOT resume takes the untouched path: no notice at all.
    let dir = scratch("resume-fresh");
    let sink = Arc::new(CapturingNoticeSink {
        captured: Mutex::new(Vec::new()),
    });
    let mut app = App::new(probe_registry("prompt"), tree(&dir, NEVER_STOPS, &[]));
    install_notice_sink(&app, sink.clone());
    app.start().await.expect("must mount");
    run_turn(&app, "a fresh start").await.unwrap();
    assert!(
        captured_notices(&sink).is_empty(),
        "a fresh session is not told about a resume that did not happen"
    );
}

/// `off` is the whole opt-out: a resumed heavy session is neither told nor
/// asked, and the first request rides exactly as it did before this check
/// existed.
#[tokio::test]
async fn resume_policy_off_says_nothing_about_a_heavy_resumed_session() {
    let dir = scratch("resume-off");
    let store = dir.join("sessions");
    std::fs::create_dir_all(&store).unwrap();
    let id = format!("resume-off-{}", std::process::id());

    let writer_rows = resume_rows(&id, store.to_str().unwrap());
    let writer_rows: Vec<&str> = writer_rows.iter().map(String::as_str).collect();
    let mut app = App::new(probe_registry("off"), tree(&dir, NEVER_STOPS, &writer_rows));
    app.start().await.expect("must mount");
    run_turn(&app, &heavy_prompt("first")).await.unwrap();
    run_turn(&app, &heavy_prompt("second")).await.unwrap();
    drop(app);

    let resumed_rows = resume_rows(&id, store.to_str().unwrap());
    let resumed_rows: Vec<&str> = resumed_rows.iter().map(String::as_str).collect();
    let sink = Arc::new(CapturingNoticeSink {
        captured: Mutex::new(Vec::new()),
    });
    let mut app = App::new(
        probe_registry("off"),
        tree(&dir, NEVER_STOPS, &resumed_rows),
    );
    install_notice_sink(&app, sink.clone());
    app.start().await.expect("must mount");
    run_turn(&app, "back after a long gap").await.unwrap();
    assert!(
        captured_notices(&sink).is_empty(),
        "`off` says nothing, even to a resumed session"
    );
}

/// `auto` is bound to be MODEL-FREE: when the strategy would call a model for
/// the resumed session's fold, `auto` does NOT incur that call — it falls back to
/// the prompt's word instead, so `auto` never produces a summary bill. The
/// counting probe's `calls_model` says yes; the contract pinned here is that the
/// real fold (`compact_attempt`) never runs and the person is still told.
#[tokio::test]
async fn resume_policy_auto_never_calls_a_model_and_falls_back_to_the_prompt() {
    let dir = scratch("resume-auto-nomodel");
    let store = dir.join("sessions");
    std::fs::create_dir_all(&store).unwrap();
    let id = format!("resume-auto-nomodel-{}", std::process::id());

    let writer_rows = resume_rows(&id, store.to_str().unwrap());
    let writer_rows: Vec<&str> = writer_rows.iter().map(String::as_str).collect();
    let attempts = Arc::new(AtomicU32::new(0));
    let mut app = App::new(
        resume_count_registry("auto", true, &attempts),
        tree(&dir, NEVER_STOPS, &writer_rows),
    );
    app.start().await.expect("must mount");
    run_turn(&app, &heavy_prompt("first")).await.unwrap();
    run_turn(&app, &heavy_prompt("second")).await.unwrap();
    drop(app);

    let resumed_rows = resume_rows(&id, store.to_str().unwrap());
    let resumed_rows: Vec<&str> = resumed_rows.iter().map(String::as_str).collect();
    let sink = Arc::new(CapturingNoticeSink {
        captured: Mutex::new(Vec::new()),
    });
    let mut app = App::new(
        resume_count_registry("auto", true, &attempts),
        tree(&dir, NEVER_STOPS, &resumed_rows),
    );
    install_notice_sink(&app, sink.clone());
    app.start().await.expect("must mount");
    run_turn(&app, "back after a long gap").await.unwrap();
    let log = app.context().only_session().unwrap();
    // The strategy would call a model, so `auto` must NOT run the fold: zero
    // model-touching attempts, and the person is still told the history is heavy.
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        0,
        "`auto` must not invoke the model fold even when the strategy would call one (no summary bill)"
    );
    // The hint is non-persisted, so the capturing sink — not the log — is what
    // proves the person was told.
    assert!(
        !captured_notices(&sink).is_empty(),
        "a model-free `auto` that cannot fold model-free still tells the person the history is heavy"
    );
    // No "Compacting" start notice either: that notice announces a model call,
    // which `auto` just refused to make. It is a persisted notice, so the log is
    // the right place to check it.
    let compacting = log
        .events()
        .iter()
        .filter(|e| {
            matches!(
                e.event,
                SessionEvent::Notice {
                    notice: atomcode_kernel::session::NoticeKind::Compacting,
                    ..
                }
            )
        })
        .count();
    assert_eq!(
        compacting, 0,
        "`auto` refused the model call, so no Compacting start notice is emitted"
    );
}

/// `auto` folds model-free when the strategy CAN answer without a model: the
/// fold runs (the probe commits nothing, so the word still stands) — proving the
/// model-free path is actually exercised, not just short-circuited.
#[tokio::test]
async fn resume_policy_auto_folds_model_free_when_the_strategy_can() {
    let dir = scratch("resume-auto-modelfree");
    let store = dir.join("sessions");
    std::fs::create_dir_all(&store).unwrap();
    let id = format!("resume-auto-modelfree-{}", std::process::id());

    let writer_rows = resume_rows(&id, store.to_str().unwrap());
    let writer_rows: Vec<&str> = writer_rows.iter().map(String::as_str).collect();
    let attempts = Arc::new(AtomicU32::new(0));
    let mut app = App::new(
        resume_count_registry("auto", false, &attempts),
        tree(&dir, NEVER_STOPS, &writer_rows),
    );
    app.start().await.expect("must mount");
    run_turn(&app, &heavy_prompt("first")).await.unwrap();
    run_turn(&app, &heavy_prompt("second")).await.unwrap();
    drop(app);

    let resumed_rows = resume_rows(&id, store.to_str().unwrap());
    let resumed_rows: Vec<&str> = resumed_rows.iter().map(String::as_str).collect();
    let sink = Arc::new(CapturingNoticeSink {
        captured: Mutex::new(Vec::new()),
    });
    let mut app = App::new(
        resume_count_registry("auto", false, &attempts),
        tree(&dir, NEVER_STOPS, &resumed_rows),
    );
    install_notice_sink(&app, sink.clone());
    app.start().await.expect("must mount");
    run_turn(&app, "back after a long gap").await.unwrap();
    // The strategy answers model-free, so the fold runs exactly once (and commits
    // nothing, so the word stands). The model-free path is genuinely exercised.
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "`auto` runs the model-free fold once when the strategy can answer without a model"
    );
    // The hint is non-persisted, so the capturing sink — not the log — is what
    // proves the person was told.
    assert!(
        !captured_notices(&sink).is_empty(),
        "a model-free fold that commits nothing still tells the person the history is heavy"
    );
}

/// A refused write is not a read: retrying it unchanged is refused again,
/// rather than getting through on the strength of its own first attempt.
#[tokio::test]
async fn retrying_a_refused_overwrite_is_refused_again() {
    let dir = scratch("write-guard-retry");
    std::fs::write(dir.join("notes.md"), "earlier work\n").unwrap();
    let write = r#"{ text = "", calls = [ { name = "write_file", args = { file_path = "notes.md", content = "x\n" } } ] }"#;
    let script = format!(
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [{write}, {write}, {{ text = \"done\" }}] }}"
    );
    let rows = "[[patch]]\nid = \"approval\"\nconfig = { mode = \"yolo\" }";
    let app = start(tree(&dir, &script, &[rows])).await;
    run_turn(&app, "go").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.md")).unwrap(),
        "earlier work\n"
    );
}
