//! A team: members that stay, report to the lead and hand off work when authorized.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atomcode_harness::agent::{Agent, AgentStatus};
use atomcode_harness::seams::{AgentsSvc, ToolsSvc};
use atomcode_harness::session::{InjectionOrigin, SessionEvent};
use atomcode_harness::{create_agent, drive, run_turn};
use atomcode_kernel::provider::ReasoningEffort;
use atomcode_kernel::tool::{ProgressSink, ToolContext};
use atomcode_plexus::{App, ConfigTree, Layer};

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

fn scratch(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("plexus-team-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The lead's script on `llm`, the members' on `llm-utility` — so each side's
/// answers are its own and a test can say exactly who said what.
fn tree(root: &std::path::Path, lead: &str, member: &str) -> ConfigTree {
    tree_with(root, lead, member, "")
}

/// `team` is the team row's config, as TOML inline-table fields.
fn tree_with(root: &std::path::Path, lead: &str, member: &str, team: &str) -> ConfigTree {
    ConfigTree::from_layers(layers_with(root, lead, member, team)).unwrap()
}

/// [`tree_with`], with sessions kept under `sessions` and the lead's session
/// named `id` — resumed from there when `resume`.
fn kept(
    root: &std::path::Path,
    sessions: &std::path::Path,
    (id, resume): (&str, bool),
    lead: &str,
    member: &str,
    team: &str,
) -> ConfigTree {
    let mut layers = layers_with(root, lead, member, team);
    layers.push(
        Layer::from_toml(&format!(
            "[[patch]]\nid = \"session-persistence-jsonl\"\ndisabled = false\nconfig = {{ root = {sessions:?}, project_root = {root:?} }}\n\n\
             [[patch]]\nid = \"session\"\nconfig = {{ id = {id:?}, resume = {resume} }}\n",
            sessions = sessions.to_string_lossy(),
            root = root.to_string_lossy(),
        ))
        .unwrap(),
    );
    ConfigTree::from_layers(layers).unwrap()
}

fn layers_with(root: &std::path::Path, lead: &str, member: &str, team: &str) -> Vec<Layer> {
    let quiet =
        "[[patch]]\nid = \"trace\"\nconfig = { stream = false, tools = false, summary = false }";
    let empty_home = root.join("__no_user_skills__");
    let _ = std::fs::create_dir_all(&empty_home);
    let scoped = format!(
        "[[patch]]\nid = \"fs\"\nconfig = {{ root = {root:?} }}\n\n\
         [[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 20, working_dir = {root:?} }}\n\n\
         [[patch]]\nid = \"skills\"\nconfig = {{ project_root = {root:?}, home = {home:?} }}\n\n\
         [[patch]]\nid = \"memory\"\nconfig = {{ project_root = {root:?} }}\n\n\
         [[patch]]\nid = \"session-persistence-jsonl\"\ndisabled = true\n\n\
         [[patch]]\nid = \"approval\"\nconfig = {{ mode = \"yolo\" }}\n\n\
         [[insert]]\nname = \"team-in-process\"\nconfig = {{ project_root = {root:?}, home = {home:?}{team} }}\n\n\
         [[insert]]\nid = \"llm-utility\"\nname = \"llm-utility-replay\"\nconfig = {{ script = [ {member} ] }}\n",
        root = root.to_string_lossy(),
        home = empty_home.to_string_lossy(),
        team = if team.is_empty() { String::new() } else { format!(", {team}") },
    );
    let lead = format!(
        "[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [ {lead} ] }}"
    );
    vec![
        atomcode_coding::on_harness::base_layer(),
        atomcode_coding::on_harness::headless_patch(),
        Layer::from_toml(&lead).unwrap(),
        Layer::from_toml(quiet).unwrap(),
        Layer::from_toml(&scoped).unwrap(),
    ]
}

async fn start(tree: ConfigTree) -> App {
    let mut app = App::new(atomcode_coding::on_harness::catalog(), tree);
    app.start().await.expect("must mount");
    app
}

fn peers(agent: &Agent) -> Vec<(String, String)> {
    agent
        .session()
        .events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::Injected {
                text,
                origin: InjectionOrigin::Peer { from, .. },
                ..
            } => Some((from, text)),
            _ => None,
        })
        .collect()
}

/// Run the `team` tool as the lead, the way a turn would.
async fn as_lead(app: &App, lead: &Arc<Agent>, args: &str) -> atomcode_kernel::tool::ToolResult {
    let tool = app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .get("team")
        .expect("team tool mounted");
    let ctx = ToolContext {
        working_dir: std::env::current_dir().unwrap(),
        cancel: Default::default(),
        progress: ProgressSink::noop(),
        requester: None,
    };
    let args = args.to_string();
    atomcode_harness::agent::as_agent(lead.ctx().clone(), async move {
        tool.execute(&args, &ctx).await
    })
    .await
}

/// What the lead has heard from its members. A report that arrived while the
/// lead's turn was still running was folded into it (steering) and is already
/// in the log; one that arrived after sits in the inbox until a turn claims it
/// — here, one driven on purpose, since nobody is driving the lead in a test.
async fn heard_by(app: &App, lead: &Arc<Agent>) -> Vec<(String, String)> {
    for _ in 0..100 {
        if lead.inbox().has_waking_input() || !peers(lead).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if lead.inbox().has_waking_input() {
        drive(app, lead).await.unwrap();
    }
    peers(lead)
}

async fn until_idle(agent: &Agent) {
    for _ in 0..300 {
        if agent.status() == AgentStatus::Idle
            && !agent.inbox().has_waking_input()
            && agent.session().current_turn() > 0
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("member never went idle");
}

/// The member's last words, from its own log — what a `wait` used to hand back.
fn last_said(agent: &Agent) -> Option<String> {
    agent
        .session()
        .events()
        .into_iter()
        .rev()
        .filter_map(|e| match e.event {
            SessionEvent::AssistantMessage { text, .. } if !text.trim().is_empty() => Some(text),
            _ => None,
        })
        .next()
}

const DELEGATE: &str = r#"{ text = "delegating", calls = [ { name = "team", args = { action = "delegate", name = "scout", role = "explorer", task = "find where sessions are created" } } ] }"#;

#[tokio::test]
async fn a_member_reports_to_the_lead_and_the_lead_hears_it_between_turns() {
    let dir = scratch("report");
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated; waiting" }}, {{ text = "thanks, noted" }}"#),
        r#"{ text = "looking", calls = [ { name = "tell_parent", args = { text = "sessions are created in agent.rs" } } ] }, { text = "that is all" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    let first = run_turn(&app, "find out where sessions are created")
        .await
        .unwrap();
    assert_eq!(first.text, "delegated; waiting");

    // The member ran on its own driver, on the utility model, and spoke.
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout = agents
        .by_session(&format!("{}/scout", lead.session_id()))
        .expect("the member exists under the lead's name");
    until_idle(&scout).await;
    let scout_said: Vec<String> = scout
        .session()
        .events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::AssistantMessage { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(
        scout_said,
        vec!["looking", "that is all"],
        "the member's own log"
    );
    assert_eq!(
        peers(&scout),
        vec![(
            lead.session_id().to_string(),
            "find where sessions are created".to_string()
        )],
        "the task arrived as a message from the lead"
    );

    // Its report reached the lead as a message: folded into the running turn
    // if it was quick, waiting in the inbox — and waking a driven lead —
    // otherwise. Either way it is a fact in the lead's log with the sender named.
    let heard = heard_by(&app, &lead).await;
    assert_eq!(
        heard.len(),
        1,
        "one report, not one per member turn: {heard:?}"
    );
    assert_eq!(heard[0].0, scout.session_id());
    assert!(
        heard[0]
            .1
            .contains("[scout] sessions are created in agent.rs"),
        "{heard:?}"
    );

    // The lead's model saw it as something said to it, with the sender named.
    let shown = lead
        .session()
        .derive_messages()
        .iter()
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        shown.contains("another agent's report, not the user"),
        "the model is told whose words these are: {shown}"
    );
}

#[tokio::test]
async fn a_member_that_finishes_silently_is_reported_on() {
    let dir = scratch("silent");
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated" }}"#),
        r#"{ text = "I looked and found nothing worth saying" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout = agents
        .by_session(&format!("{}/scout", lead.session_id()))
        .unwrap();
    until_idle(&scout).await;
    // The team spoke for it, in the member's name.
    let heard = heard_by(&app, &lead).await;
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert_eq!(heard[0].0, scout.session_id());
    assert!(
        heard[0].1.starts_with("[scout finished turn 1"),
        "{}",
        heard[0].1
    );
    assert!(
        heard[0].1.contains("found nothing worth saying"),
        "{}",
        heard[0].1
    );
}

/// A progress note is not a report on the task: a member that sends one and
/// then ends its turn is idle with the work unfinished, and a lead told only
/// "next I will read the following file" would wait for it forever.
#[tokio::test]
async fn a_member_that_stops_after_a_progress_note_is_reported_on() {
    let dir = scratch("progress");
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated" }}"#),
        r#"{ text = "", calls = [ { name = "tell_parent", args = { kind = "progress", text = "done 10 of 41; next I read mod.rs" } } ] }, { text = "Progress reported to the lead." }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout = agents
        .by_session(&format!("{}/scout", lead.session_id()))
        .unwrap();
    until_idle(&scout).await;
    // The note and the turn's end are two messages; the second may land after
    // a lead turn has already claimed the first.
    let mut heard = Vec::new();
    for _ in 0..100 {
        heard = heard_by(&app, &lead).await;
        if heard.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let texts: Vec<&str> = heard.iter().map(|(_, text)| text.as_str()).collect();
    assert!(
        texts.iter().any(|t| t.contains("next I read mod.rs")),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with("[scout finished turn 1") && t.contains("progress")),
        "the lead hears that the member stopped after only a progress note: {texts:?}"
    );
}

/// A final report reminds the lead to stop the member once it is satisfied, so a
/// finished member does not sit idle on the team; a progress note does not.
#[tokio::test]
async fn a_done_report_reminds_the_lead_to_stop_the_member() {
    let dir = scratch("done-stop");
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated" }}"#),
        r#"{ text = "", calls = [ { name = "tell_parent", args = { kind = "progress", text = "halfway" } }, { name = "tell_parent", args = { text = "all 41 written" } } ] }, { text = "Reported." }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout = agents
        .by_session(&format!("{}/scout", lead.session_id()))
        .unwrap();
    until_idle(&scout).await;
    let mut heard = Vec::new();
    for _ in 0..100 {
        heard = heard_by(&app, &lead).await;
        if heard.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let texts: Vec<&str> = heard.iter().map(|(_, text)| text.as_str()).collect();
    let progress = texts
        .iter()
        .find(|t| t.contains("halfway"))
        .expect("the note");
    let done = texts
        .iter()
        .find(|t| t.contains("all 41 written"))
        .expect("the report");
    assert!(!progress.contains("`stop` it"), "{progress}");
    assert!(done.contains("`stop` it"), "{done}");
}

/// A lead that hands writing to a read-only role learns it when it delegates,
/// not from the member's report after the whole task has been read through.
#[tokio::test]
async fn delegating_to_a_read_only_role_says_it_cannot_write() {
    let dir = scratch("read-only");
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated" }}"#),
        r#"{ text = "nothing to report" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let delegated = lead
        .session()
        .events()
        .into_iter()
        .find_map(|e| match e.event {
            SessionEvent::ToolResultLogged { content, .. }
                if content.starts_with("delegated to `scout`") =>
            {
                Some(content)
            }
            _ => None,
        })
        .expect("the delegation's result");
    assert!(
        delegated.contains("read-only") && delegated.contains("cannot create or edit files"),
        "{delegated}"
    );
}

#[tokio::test]
async fn status_tell_and_stop_are_the_leads_to_call() {
    let dir = scratch("lifecycle");
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated" }}"#),
        r#"{ text = "first answer" }, { text = "second answer" }"#,
    ))
    .await;
    let team_tool = app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .get("team")
        .unwrap();
    assert!(
        !team_tool.parameters_schema()["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action == "wait"),
        "interactive teams do not expose a blocking wait"
    );
    assert!(team_tool.description().contains("do not poll repeatedly"));
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout_session = format!("{}/scout", lead.session_id());
    let scout = agents.by_session(&scout_session).unwrap();

    // There is no `wait`: the member's answer is read from its own log, and
    // what reaches the lead does so as a message rather than a return value.
    until_idle(&scout).await;
    assert_eq!(last_said(&scout).as_deref(), Some("first answer"));

    let status = as_lead(&app, &lead, r#"{"action":"status"}"#).await;
    assert!(
        status.content.starts_with("scout (explorer): Idle"),
        "{}",
        status.content
    );

    let told = as_lead(
        &app,
        &lead,
        r#"{"action":"tell","name":"scout","text":"and the tests?"}"#,
    )
    .await;
    assert!(!told.is_error, "{}", told.content);
    until_idle(&scout).await;
    assert_eq!(last_said(&scout).as_deref(), Some("second answer"));
    assert_eq!(
        peers(&scout).len(),
        2,
        "task, then the follow-up, both as the lead's words"
    );

    let unknown = as_lead(
        &app,
        &lead,
        r#"{"action":"tell","name":"nobody","text":"hi"}"#,
    )
    .await;
    assert!(unknown.is_error);
    assert!(
        unknown.content.contains("live members: scout (explorer)"),
        "a refusal says who does exist: {}",
        unknown.content
    );

    let stopped = as_lead(&app, &lead, r#"{"action":"stop","name":"scout"}"#).await;
    assert_eq!(stopped.content, "stopped: scout");
    assert!(
        agents.by_session(&scout_session).is_none(),
        "the member is gone"
    );
    assert_eq!(
        as_lead(&app, &lead, r#"{"action":"status"}"#).await.content,
        "no members"
    );
    let gone = as_lead(
        &app,
        &lead,
        r#"{"action":"tell","name":"scout","text":"hi"}"#,
    )
    .await;
    assert!(
        gone.content.contains("live members: none"),
        "{}",
        gone.content
    );
}

#[tokio::test]
async fn headless_team_wait_returns_member_report_without_status_polling() {
    let dir = scratch("headless-wait");
    let lead_script = format!(
        r#"{DELEGATE}, {{ text = "wait for scout", calls = [ {{ name = "team", args = {{ action = "wait", name = "scout", timeout_secs = 5 }} }} ] }}, {{ text = "scout reported the result" }}"#
    );
    let app = start(tree_with(
        &dir,
        &lead_script,
        r#"{ text = "found the relevant code" }"#,
        "headless_wait = true",
    ))
    .await;
    let team_tool = app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .get("team")
        .unwrap();
    assert!(
        team_tool.parameters_schema()["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action == "wait"),
        "headless teams expose the bounded wait action"
    );
    let lead = create_agent(&app).await.unwrap();

    let response = run_turn(&app, "delegate and wait for the report")
        .await
        .unwrap();
    assert_eq!(response.text, "scout reported the result");
    let events = lead.session().events();
    assert!(
        events.iter().any(|event| matches!(
            &event.event,
            SessionEvent::ToolResultLogged { content, .. }
                if content.contains("found the relevant code")
        )),
        "the blocking wait returns the completed member's report"
    );
}

#[tokio::test]
async fn a_member_cannot_address_a_teammate_without_a_grant() {
    let dir = scratch("only-lead");
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated" }}"#),
        r#"{ text = "done" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout = agents
        .by_session(&format!("{}/scout", lead.session_id()))
        .unwrap();
    let names = scout.ctx().service::<ToolsSvc>().unwrap().names();
    assert!(names.contains(&"tell_parent".to_string()), "{names:?}");
    assert!(names.contains(&"tell_sibling".to_string()), "{names:?}");
    assert!(
        !names.contains(&"team".to_string()),
        "a member cannot delegate: {names:?}"
    );
    assert!(
        !names.contains(&"bash".to_string()),
        "never a shell: {names:?}"
    );
    assert!(
        !names.contains(&"write_file".to_string()),
        "an explorer reads: {names:?}"
    );
}

#[tokio::test]
async fn authorized_team_peer_messages_leave_notes_or_wake_only_the_recipient() {
    let dir = scratch("peer-handoff");
    let app = start(tree(
        &dir,
        r#"{ text = "lead must stay idle" }"#,
        r#"{ text = "first" }, { text = "second" }, { text = "handoff handled" }, { text = "replacement" }, { text = "outside" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let spawn = |name: &str| {
        serde_json::json!({"action": "delegate", "name": name, "role": "explorer", "task": "inspect"}).to_string()
    };
    for name in ["source", "target"] {
        let created = as_lead(&app, &lead, &spawn(name)).await;
        assert!(!created.is_error, "{}", created.content);
        let member = agents
            .by_session(&format!("{}/{name}", lead.session_id()))
            .unwrap();
        settled(&member, 1).await;
    }
    let source = agents
        .by_session(&format!("{}/source", lead.session_id()))
        .unwrap();
    let target = agents
        .by_session(&format!("{}/target", lead.session_id()))
        .unwrap();
    // Under test the lead has no pump; clear the reports of the initial assignments.
    let _ = lead.inbox().withdraw_messages();
    let send = |member: Arc<Agent>, args: &'static str| async move {
        let tool = member
            .ctx()
            .service::<ToolsSvc>()
            .unwrap()
            .get("tell_sibling")
            .unwrap();
        atomcode_harness::agent::as_agent(member.ctx().clone(), async move {
            tool.execute(
                args,
                &ToolContext {
                    working_dir: std::env::current_dir().unwrap(),
                    cancel: Default::default(),
                    progress: ProgressSink::noop(),
                    requester: None,
                },
            )
            .await
        })
        .await
    };
    const GRANT: &str = r#"{"action":"allow_peer","name":"source","to":"target"}"#;
    const NOTE: &str = r#"{"to":"target","text":"read next turn"}"#;
    assert!(send(source.clone(), NOTE).await.is_error);
    assert!(!as_lead(&app, &lead, GRANT).await.is_error);
    assert!(
        send(target.clone(), r#"{"to":"source","text":"reverse"}"#)
            .await
            .is_error
    );
    assert!(!send(source.clone(), NOTE).await.is_error);
    assert!(!target.inbox().has_waking_input());
    assert_eq!(turns_ended(&target), 1);
    assert!(
        !send(
            source.clone(),
            r#"{"to":"target","text":"take the handoff","wake":true}"#
        )
        .await
        .is_error
    );
    settled(&target, 2).await;
    assert_eq!(
        peers(&target)
            .iter()
            .filter(|(from, text)| from == source.session_id()
                && (text.contains("read next turn") || text.contains("take the handoff")))
            .count(),
        2
    );
    assert!(!lead.inbox().has_waking_input());
    assert_eq!(turns_ended(&lead), 0);

    assert!(
        !as_lead(
            &app,
            &lead,
            r#"{"action":"revoke_peer","name":"source","to":"target"}"#
        )
        .await
        .is_error
    );
    assert!(send(source.clone(), NOTE).await.is_error);
    let status = as_lead(&app, &lead, r#"{"action":"status"}"#).await;
    assert!(
        !status.content.contains("peer targets"),
        "{}",
        status.content
    );
    assert!(!as_lead(&app, &lead, GRANT).await.is_error);
    assert!(
        !as_lead(&app, &lead, r#"{"action":"stop","name":"target"}"#)
            .await
            .is_error
    );
    assert!(send(source.clone(), NOTE).await.is_error);
    assert!(!as_lead(&app, &lead, &spawn("target")).await.is_error);
    assert!(send(source, NOTE).await.is_error);

    let ctx = app.context();
    let other_lead = agents
        .create(
            &ctx,
            atomcode_harness::agent::CreateAgent::root(&ctx).id("other-team"),
        )
        .await
        .unwrap();
    assert!(!as_lead(&app, &other_lead, &spawn("outside")).await.is_error);
    assert!(agents.by_session("other-team/outside").is_some());
    assert!(
        as_lead(
            &app,
            &lead,
            r#"{"action":"allow_peer","name":"target","to":"outside"}"#
        )
        .await
        .is_error
    );
}

#[tokio::test]
async fn a_delegated_first_turn_can_handoff_without_a_lead_request() {
    fn requests(agent: &Agent) -> usize {
        agent
            .session()
            .events()
            .iter()
            .filter(|e| {
                matches!(
                    e.event,
                    SessionEvent::ReplyCheckpoint {
                        provider_call: true,
                        ..
                    }
                )
            })
            .count()
    }

    for direct in [false, true] {
        let dir = scratch(if direct {
            "first-handoff"
        } else {
            "relayed-handoff"
        });
        let relay = r#"{ calls = [{ name = "team", args = { action = "tell", name = "target", text = "handoff evidence" } }] }, { text = "received" }"#;
        let sender = if direct {
            r#"{ calls = [{ name = "tell_sibling", args = { to = "target", text = "handoff evidence", wake = true } }] }"#
        } else {
            r#"{ calls = [{ name = "tell_parent", args = { text = "handoff evidence" } }] }"#
        };
        let app = start(tree(
            &dir,
            if direct { r#"{ text = "received" }"# } else { relay },
            &format!(r#"{{ text = "ready" }}, {sender}, {{ text = "source finished" }}, {{ text = "target handled" }}"#),
        )).await;
        let lead = create_agent(&app).await.unwrap();
        let agents = app.context().service::<AgentsSvc>().unwrap();
        let source_session = format!("{}/source", lead.session_id());
        let target_session = format!("{}/target", lead.session_id());

        let args = r#"{"action":"delegate","name":"source","role":"explorer","task":"find evidence","to":"target"}"#;
        let premature = as_lead(&app, &lead, args).await;
        assert!(premature.is_error, "{}", premature.content);
        assert!(agents.by_session(&source_session).is_none());

        let result = as_lead(
            &app,
            &lead,
            r#"{"action":"delegate","name":"target","role":"explorer","task":"get ready"}"#,
        )
        .await;
        assert!(!result.is_error, "{}", result.content);
        let target = agents.by_session(&target_session).unwrap();
        settled(&target, 1).await;
        let _ = lead.inbox().withdraw_messages();

        let created = as_lead(
            &app,
            &lead,
            if direct {
                args
            } else {
                r#"{"action":"delegate","name":"source","role":"explorer","task":"find evidence"}"#
            },
        )
        .await;
        assert!(!created.is_error, "{}", created.content);
        let source = agents.by_session(&source_session).unwrap();
        settled(&source, 1).await;
        if direct {
            let status = as_lead(&app, &lead, r#"{"action":"status"}"#).await;
            assert!(
                status
                    .content
                    .lines()
                    .any(|l| l.starts_with("source ") && l.contains("peer targets [target]")),
                "{}",
                status.content
            );
            assert!(notes(&source)
                .iter()
                .any(|(_, text)| text.contains("`source` to `target` are allowed")));
            settled(&target, 2).await;
            assert_eq!(requests(&lead), 0, "handoff arrived before the lead ran");
        } else {
            drive(&app, &lead).await.unwrap();
            settled(&target, 2).await;
            assert!(
                requests(&lead) >= 2,
                "relay requires the lead's tool call and reply"
            );
        }
        let expected_sender = if direct {
            &source_session
        } else {
            lead.session_id()
        };
        assert!(peers(&target)
            .iter()
            .any(|(from, text)| from == expected_sender && text == "handoff evidence"));
        if direct {
            // The initial task still reports completion through the existing path.
            drive(&app, &lead).await.unwrap();
            assert_eq!(requests(&lead), 1);
        }
        assert_eq!(requests(&source) + requests(&target), 4);
        println!(
            "{}: lead requests {}, team requests {}",
            if direct { "direct" } else { "relayed" },
            requests(&lead),
            requests(&lead) + 4
        );
    }
}

// ---- roles are data ------------------------------------------------------

fn write_role(root: &std::path::Path, id: &str, body: &str) {
    let dir = root.join(".atomcode").join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}.md")), body).unwrap();
}

#[tokio::test]
async fn a_role_comes_from_a_markdown_file_and_can_replace_a_built_in() {
    let dir = scratch("roles");
    write_role(
        &dir,
        "librarian",
        "---\npermission: explore\ndifficulty: simple\nwhen: cataloguing what exists\n\
         tools: read_file, glob\n---\nYou catalogue. Report lists, not prose.\n",
    );
    write_role(
        &dir,
        "explorer",
        "---\npermission: explore\ndifficulty: simple\n---\nYou are the house explorer, rewritten.\n",
    );
    let app = start(tree(
        &dir,
        r#"{ text = "delegating", calls = [ { name = "team", args = { action = "delegate", name = "lib", role = "librarian", task = "list the docs" } } ] }, { text = "delegated" }"#,
        r#"{ text = "catalogued" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let lib = agents
        .by_session(&format!("{}/lib", lead.session_id()))
        .expect("a role from a file is a role");
    let names = lib.ctx().service::<ToolsSvc>().unwrap().names();
    assert!(names.contains(&"read_file".to_string()) && names.contains(&"glob".to_string()));
    assert!(
        !names.contains(&"grep".to_string()),
        "an explicit tool list replaces the default: {names:?}"
    );
    let prompt = lib
        .ctx()
        .service::<atomcode_harness::seams::SystemPromptSvc>()
        .unwrap()
        .render();
    assert!(prompt.contains("You catalogue."), "{prompt}");

    // The built-in was replaced by the file with its name.
    let schema = app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .get("team")
        .unwrap()
        .parameters_schema();
    let roles = schema["properties"]["role"]["enum"].to_string();
    assert!(
        roles.contains("librarian") && roles.contains("explorer"),
        "{roles}"
    );
    let told = as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"x","role":"explorer","task":"t"}"#,
    )
    .await;
    assert!(!told.is_error, "{}", told.content);
    let x = agents
        .by_session(&format!("{}/x", lead.session_id()))
        .unwrap();
    let prompt = x
        .ctx()
        .service::<atomcode_harness::seams::SystemPromptSvc>()
        .unwrap()
        .render();
    assert!(prompt.contains("rewritten"), "{prompt}");
}

/// A role file that does not parse is skipped, not fatal: one malformed file
/// in a user-writable directory must not keep the runtime from assembling.
/// The role is not offered, a delegation to it is told why, and the built-in
/// roles still work.
#[tokio::test]
async fn a_bad_role_file_is_skipped_and_says_why() {
    let dir = scratch("bad-role");
    write_role(
        &dir,
        "broken",
        "---\npermission: root\ndifficulty: simple\n---\nnope\n",
    );
    let (app, lead) = skipping(&dir).await;
    assert_skipped(
        &app,
        &lead,
        "broken",
        &["permission must be explore or worker"],
    )
    .await;
}

/// Everything wrong with a role file is said at once, with the values each
/// field takes — not the first problem, then the next after a restart. A file
/// written the way another tool's agents are (no `permission`, no
/// `difficulty`) used to take three rounds to fix.
#[tokio::test]
async fn a_role_file_is_told_everything_wrong_with_it_at_once() {
    let dir = scratch("role-all-problems");
    write_role(
        &dir,
        "designer",
        "---\nname: designer\ndescription: designs things\nallowed_tools: Read, Grep\n---\nYou design.\n",
    );
    let (app, lead) = skipping(&dir).await;
    assert_skipped(
        &app,
        &lead,
        "designer",
        &[
            "`permission` is required",
            "explore",
            "worker",
            "`difficulty` is required",
            "simple",
            "hard",
        ],
    )
    .await;
}

/// A file named like a built-in that does not parse leaves the built-in in
/// place, and the notice says so — "left out" alone read as the role being gone.
#[tokio::test]
async fn a_bad_file_over_a_built_in_says_the_built_in_is_used() {
    let dir = scratch("role-over-built-in");
    write_role(
        &dir,
        "architect",
        "---\nname: architect\n---\nYou design.\n",
    );
    let (_app, lead) = skipping(&dir).await;
    let told: Vec<String> = lead
        .session()
        .events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::Notice {
                notice: atomcode_harness::session::NoticeKind::ConfigSkipped,
                detail,
                ..
            } => Some(detail),
            _ => None,
        })
        .collect();
    assert!(
        told.iter()
            .any(|d| d.contains("`architect`")
                && d.contains("the built-in `architect` is used instead")),
        "{told:?}"
    );
}

/// Mount a team tree over `dir`, which holds a role file that must be skipped,
/// and take the lead.
async fn skipping(dir: &std::path::Path) -> (App, Arc<Agent>) {
    let mut app = App::new(
        atomcode_coding::on_harness::catalog(),
        tree(dir, r#"{ text = "ok" }"#, r#"{ text = "ok" }"#),
    );
    app.start()
        .await
        .expect("a bad role file must not stop the mount");
    let lead = create_agent(&app).await.unwrap();
    // The notice is told at the first turn of the launch, once the session
    // can be written — so there is one to look at.
    run_turn(&app, "hello").await.unwrap();
    (app, lead)
}

/// `role` is not on offer, the person is told on the lead's screen (a notice in
/// its log — not stderr, which a full-screen UI holds), delegating to it names
/// every one of `why`, and a built-in role still takes work.
async fn assert_skipped(app: &App, lead: &Arc<Agent>, role: &str, why: &[&str]) {
    let told: Vec<String> = lead
        .session()
        .events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::Notice {
                notice: atomcode_harness::session::NoticeKind::ConfigSkipped,
                detail,
                ..
            } => Some(detail),
            _ => None,
        })
        .collect();
    assert!(
        told.iter()
            .any(|d| d.contains(&format!("`{role}`")) && why.iter().all(|w| d.contains(w))),
        "the lead's screen is not told the role was left out, and why: {told:?}"
    );
    let schema = app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .get("team")
        .unwrap()
        .parameters_schema();
    let offered = schema["properties"]["role"]["enum"].to_string();
    assert!(
        !offered.contains(&format!("\"{role}\"")),
        "a skipped role is still offered: {offered}"
    );
    let told = as_lead(
        app,
        lead,
        &format!(r#"{{"action":"delegate","name":"x","role":"{role}","task":"t"}}"#),
    )
    .await;
    assert!(told.is_error, "{}", told.content);
    for word in why {
        assert!(
            told.content.contains(word),
            "the refusal must say why the role is missing ({word}): {}",
            told.content
        );
    }
    let built_in = as_lead(
        app,
        lead,
        r#"{"action":"delegate","name":"y","role":"explorer","task":"t"}"#,
    )
    .await;
    assert!(!built_in.is_error, "{}", built_in.content);
}

// ---- a writing member gets a checkout of its own ---------------------------

fn sh(dir: &std::path::Path, cmd: &str) -> String {
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{cmd}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[tokio::test]
async fn a_worker_edits_in_its_own_worktree_and_the_branch_outlives_it() {
    let dir = scratch("worktree");
    sh(
        &dir,
        "git init -q && git -c user.email=t@t -c user.name=t commit -q --allow-empty -m init",
    );
    // A worker on the utility model, so its script is its own.
    write_role(
        &dir,
        "scribe",
        "---\npermission: worker\ndifficulty: simple\nwhen: writing a note\n---\nYou write what you are told.\n",
    );
    let app = start(tree_with(
        &dir,
        r#"{ text = "delegating", calls = [ { name = "team", args = { action = "delegate", name = "scribe", role = "scribe", task = "write hi into note.txt" } } ] }, { text = "delegated" }"#,
        r#"{ text = "writing", calls = [ { name = "write_file", args = { file_path = "note.txt", content = "hi" } } ] }, { text = "written" }"#,
        "worktrees = true",
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scribe = agents
        .by_session(&format!("{}/scribe", lead.session_id()))
        .unwrap();
    until_idle(&scribe).await;

    let worktree = dir.join(".atomcode").join("worktrees").join("scribe");
    assert_eq!(
        scribe.cwd(),
        Some(&worktree),
        "the member's world is its checkout"
    );
    assert_eq!(
        scribe.describe().working_dir,
        Some(worktree.display().to_string()),
        "the member's frontend description reports its checkout"
    );
    assert!(worktree.join("note.txt").exists(), "it wrote there");
    assert!(!dir.join("note.txt").exists(), "and not in the lead's tree");
    let status = as_lead(&app, &lead, r#"{"action":"status"}"#).await;
    assert!(
        status.content.contains("branch `team/scribe-"),
        "{}",
        status.content
    );

    let stopped = as_lead(&app, &lead, r#"{"action":"stop","name":"scribe"}"#).await;
    assert!(
        stopped.content.contains("branch `team/scribe-"),
        "{}",
        stopped.content
    );
    assert!(!worktree.exists(), "the checkout is gone");
    let branches = sh(&dir, "git branch --list 'team/*'");
    assert!(
        branches.contains("team/scribe-"),
        "the branch stays for the lead: {branches}"
    );
}

// ---- the role's thinking tier ---------------------------------------------

/// Records what each model request carried, so a test can say what tier a
/// member's turn actually ran at rather than what the config claimed.
struct EffortSpy(Arc<Mutex<Vec<Option<ReasoningEffort>>>>);

#[async_trait::async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::AgentRequest> for EffortSpy {
    async fn handle(
        &self,
        req: &mut atomcode_harness::events::ModelRequest,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::AgentRequest>,
    ) -> Result<atomcode_harness::events::ModelResponse, atomcode_harness::events::RequestError>
    {
        self.0.lock().unwrap().push(req.options.reasoning_effort);
        next.run(req).await
    }
}

/// The role decides the tier, and that decision reaches the request. Registered
/// as a spy at the root (which a member's realm can see, since visibility is
/// one-way down), so a member's own realm listener runs first and the spy
/// reports the result.
#[tokio::test]
async fn a_members_tier_comes_from_its_role() {
    let dir = scratch("role-effort");
    write_role(
        &dir,
        "librarian",
        "---\npermission: explore\ndifficulty: simple\neffort: low\n---\nYou catalogue.\n",
    );
    write_role(
        &dir,
        "grader",
        "---\npermission: explore\ndifficulty: hard\neffort: max\n---\nYou grade.\n",
    );
    let app = start(tree(
        &dir,
        r#"{ text = "delegating", calls = [ { name = "team", args = { action = "delegate", name = "lib", role = "librarian", task = "list the docs" } } ] },
          { text = "again", calls = [ { name = "team", args = { action = "delegate", name = "gr", role = "grader", task = "grade it" } } ] },
          { text = "done" }"#,
        r#"{ text = "catalogued" }"#,
    ))
    .await;

    let seen = Arc::new(Mutex::new(Vec::new()));
    let _guard = app
        .context()
        .on_waterfall::<atomcode_harness::events::AgentRequest>(
            Arc::new(EffortSpy(seen.clone())),
            false,
        );

    run_turn(&app, "go").await.unwrap();

    let recorded = seen.lock().unwrap().clone();
    assert!(
        recorded.contains(&Some(ReasoningEffort::Low)),
        "the simple role asked for `low`: {recorded:?}"
    );
    assert!(
        recorded.contains(&Some(ReasoningEffort::Max)),
        "the hard role asked for `max`: {recorded:?}"
    );
}

/// Who a member is, and the tier it thinks at, are said by the row that made it
/// a member — the same tier its requests carry, and nothing for a role that
/// states none (`docs/adr/0022` §5).
#[tokio::test]
async fn a_member_is_described_by_the_row_that_made_it_one() {
    let dir = scratch("described");
    write_role(
        &dir,
        "librarian",
        "---\npermission: explore\ndifficulty: simple\neffort: low\n---\nYou catalogue.\n",
    );
    write_role(
        &dir,
        "plain",
        "---\npermission: explore\ndifficulty: simple\n---\nYou look.\n",
    );
    let app = start(tree(
        &dir,
        r#"{ text = "ok" }"#,
        r#"{ text = "catalogued" }, { text = "looked" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    for (name, role) in [("lib", "librarian"), ("pl", "plain")] {
        let told = as_lead(
            &app,
            &lead,
            &format!(r#"{{"action":"delegate","name":"{name}","role":"{role}","task":"t"}}"#),
        )
        .await;
        assert!(!told.is_error, "{}", told.content);
    }
    let described = |name: &str| {
        agents
            .by_session(&format!("{}/{name}", lead.session_id()))
            .expect("the member")
            .describe()
    };

    let lib = described("lib");
    assert_eq!(lib.parent.as_deref(), Some(lead.session_id()));
    assert_eq!(
        lib.member,
        Some(atomcode_kernel::agent::MemberIdentity {
            name: "lib".into(),
            role: "librarian".into(),
        })
    );
    assert_eq!(lib.reasoning_effort, Some(ReasoningEffort::Low));

    let plain = described("pl");
    assert_eq!(plain.member.map(|m| m.role).as_deref(), Some("plain"));
    assert_eq!(plain.reasoning_effort, None);

    let lead_described = lead.describe();
    assert_eq!(lead_described.member, None, "the lead is no one's member");
    assert_eq!(
        lead_described.reasoning_effort, None,
        "a member's tier is the member's alone"
    );
}

/// A role that states no effort must not have one invented for it — the
/// session's own row stays in charge, which is what makes `effort` optional in
/// a role file rather than something every project has to repeat.
#[tokio::test]
async fn a_role_without_an_effort_line_inherits_the_session_setting() {
    let dir = scratch("role-effort-inherit");
    write_role(
        &dir,
        "librarian",
        "---\npermission: explore\ndifficulty: simple\n---\nYou catalogue.\n",
    );
    let app = start(tree(
        &dir,
        r#"{ text = "delegating", calls = [ { name = "team", args = { action = "delegate", name = "lib", role = "librarian", task = "list the docs" } } ] }"#,
        r#"{ text = "catalogued" }"#,
    ))
    .await;

    let seen = Arc::new(Mutex::new(Vec::new()));
    let _guard = app
        .context()
        .on_waterfall::<atomcode_harness::events::AgentRequest>(
            Arc::new(EffortSpy(seen.clone())),
            false,
        );

    run_turn(&app, "go").await.unwrap();
    assert!(
        seen.lock().unwrap().iter().all(|e| e.is_none()),
        "the role said nothing, so nothing may be set on its behalf: {:?}",
        seen.lock().unwrap()
    );
}

/// A misspelled tier must not be a silent fallback to the default: a role
/// file that says `effort: hihg` and a member that quietly thinks at the
/// session's rate is the kind of bug nobody notices until the bill. The role is
/// skipped instead, and a delegation to it names the file's key and value.
#[tokio::test]
async fn a_typo_in_a_roles_effort_skips_the_role() {
    let dir = scratch("role-effort-typo");
    write_role(
        &dir,
        "librarian",
        "---\npermission: explore\ndifficulty: simple\neffort: hihg\n---\nYou catalogue.\n",
    );
    let (app, lead) = skipping(&dir).await;
    assert_skipped(&app, &lead, "librarian", &["effort", "hihg"]).await;
}

/// A member is driven by a pump of its own, like the agent a front end holds
/// (`docs/adr/0023` §6): what reaches it through that pump runs a turn, and
/// stopping the member stops the pump.
#[tokio::test]
async fn a_member_is_driven_through_a_pump_of_its_own() {
    let dir = scratch("pumped");
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated" }}"#),
        r#"{ text = "first look" }, { text = "heard you" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "delegate the look").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout = agents
        .by_session(&format!("{}/scout", lead.session_id()))
        .expect("the member exists");
    until_idle(&scout).await;
    assert!(scout.is_driven(), "a pump drives the member");

    assert!(
        scout.command(atomcode_kernel::event::AgentCommand::SendMessage {
            text: "a word from the person".into(),
            images: Vec::new(),
        })
    );
    let ended = |agent: &Agent| {
        agent
            .session()
            .events()
            .iter()
            .filter(|e| matches!(e.event, SessionEvent::TurnEnd { .. }))
            .count()
    };
    for _ in 0..300 {
        if ended(&scout) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(ended(&scout), 2, "the command ran a turn");
    assert!(scout.session().events().iter().any(|e| matches!(
        &e.event,
        SessionEvent::UserMessage { text, .. } if text == "a word from the person"
    )));

    as_lead(&app, &lead, r#"{"action":"stop","name":"scout"}"#).await;
    for _ in 0..300 {
        if !scout.is_driven() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!scout.is_driven(), "stopping the member stopped its pump");
}

// ---- a person's commands ------------------------------------------------------

/// A lead a person is connected to: created and driven by a pump, the way a
/// front end's own agent is.
async fn lead_on_a_pump(app: &App) -> (Arc<Agent>, atomcode_kernel::agent::AgentHandle) {
    use atomcode_harness::plugins::handle;
    let ctx = app.context();
    let driven = handle::spawn(
        &ctx,
        handle::wire(),
        Arc::new(handle::NoAnswers),
        atomcode_harness::agent::CreateAgent::root(&ctx),
    )
    .await
    .unwrap();
    (driven.agent, driven.handle)
}

/// A command for the agent behind `session`, with a receipt.
fn to(
    session: &str,
    id: &str,
    command: atomcode_kernel::event::AgentCommand,
) -> atomcode_kernel::event::AgentCommand {
    atomcode_kernel::event::AgentCommand::To {
        session: session.into(),
        command: Box::new(atomcode_kernel::event::AgentCommand::Tagged {
            id: id.into(),
            command: Box::new(command),
        }),
    }
}

async fn settled(agent: &Agent, turns: usize) {
    for _ in 0..500 {
        if turns_ended(agent) >= turns
            && agent.status() == AgentStatus::Idle
            && !agent.inbox().has_waking_input()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "{} never settled after {turns} turn(s); it ended {}",
        agent.session_id(),
        turns_ended(agent)
    );
}

fn notes(agent: &Agent) -> Vec<(InjectionOrigin, String)> {
    agent
        .session()
        .events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::Injected { text, origin, .. }
                if matches!(
                    origin,
                    InjectionOrigin::PersonToMember { .. } | InjectionOrigin::TeamNote { .. }
                ) =>
            {
                Some((origin, text))
            }
            _ => None,
        })
        .collect()
}

/// Events off a handle until `done` says so, or give up naming what came.
async fn events_until(
    handle: &mut atomcode_kernel::agent::AgentHandle,
    done: impl Fn(&atomcode_kernel::event::AgentEvent) -> bool,
) -> Vec<atomcode_kernel::event::AgentEvent> {
    let mut seen = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), handle.events.recv()).await {
            Ok(Some(event)) => {
                let last = done(&event);
                seen.push(event);
                if last {
                    return seen;
                }
            }
            _ => panic!("gave up waiting; saw {seen:#?}"),
        }
    }
}

/// A person stops a member from a front end, through the command catalog
/// (`docs/adr/0021` §10, `docs/adr/0023` §8). A member's description offers
/// `stop` and the lead's does not; invoking it on the member stops it the way
/// the lead's tool would and says so, and asking the lead for it is refused.
#[tokio::test]
async fn a_person_stops_a_member_from_the_catalog() {
    use atomcode_kernel::agent::CommandTarget;
    use atomcode_kernel::event::{AgentCommand, AgentEvent, CommandError};

    let dir = scratch("catalog-stop");
    let app = start(tree(&dir, r#"{ text = "ok" }"#, r#"{ text = "looked" }"#)).await;
    let (lead, mut handle) = lead_on_a_pump(&app).await;
    let told = as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    assert!(!told.is_error, "{}", told.content);
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout_session = format!("{}/scout", lead.session_id());
    let scout = agents.by_session(&scout_session).unwrap();
    until_idle(&scout).await;

    assert!(
        scout
            .describe()
            .commands
            .iter()
            .any(|c| c.name == "stop" && c.target == CommandTarget::Agent),
        "{:?}",
        scout.describe().commands
    );
    assert!(
        !lead.describe().commands.iter().any(|c| c.name == "stop"),
        "a lead is no one's member"
    );

    for (id, session) in [
        ("on-lead", lead.session_id()),
        ("on-scout", scout_session.as_str()),
    ] {
        handle
            .commands
            .send(AgentCommand::Invoke {
                id: id.into(),
                session: session.into(),
                name: "stop".into(),
                args: String::new(),
                images: Vec::new(),
            })
            .unwrap();
    }
    let seen = events_until(
        &mut handle,
        |e| matches!(e, AgentEvent::Invoked { id, .. } if id == "on-scout"),
    )
    .await;
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Rejected { command, error: CommandError::NotFound } if command == "on-lead"
        )),
        "{seen:#?}"
    );
    assert!(
        seen.iter()
            .any(|e| matches!(e, AgentEvent::Accepted { command, .. } if command == "on-scout")),
        "{seen:#?}"
    );
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Invoked { id, output, .. } if id == "on-scout" && output == "Stopped `scout`"
        )),
        "{seen:#?}"
    );
    assert!(
        agents.by_session(&scout_session).is_none(),
        "the member is gone"
    );
    assert!(
        scout
            .session()
            .events()
            .last()
            .is_some_and(|e| matches!(e.event, SessionEvent::Stopped { .. })),
        "and its log says it was stopped"
    );
}

/// A person talks to a member through the connection they have to the lead
/// (`docs/adr/0023` §4, §7): the member takes it as the person's word and runs
/// a turn; the lead is told — what was said, and what the member answered —
/// and is not woken for it.
#[tokio::test]
async fn a_person_talks_to_a_member_and_the_lead_is_told_without_being_woken() {
    use atomcode_kernel::event::{AgentCommand, AgentEvent};

    let dir = scratch("person-to-member");
    let app = start(tree(
        &dir,
        r#"{ text = "noted" }, { text = "should not run" }"#,
        r#"{ text = "found it" }, { text = "switched files" }"#,
    ))
    .await;
    let (lead, mut handle) = lead_on_a_pump(&app).await;
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    let scout_session = format!("{}/scout", lead.session_id());
    let scout = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&scout_session)
        .unwrap();
    settled(&scout, 1).await;
    // The lead asked for that one, so it was woken to hear it.
    settled(&lead, 1).await;

    handle
        .commands
        .send(to(
            &scout_session,
            "to-scout",
            AgentCommand::SendMessage {
                text: "use the other file".into(),
                images: Vec::new(),
            },
        ))
        .unwrap();
    let seen = events_until(
        &mut handle,
        |e| matches!(e, AgentEvent::Accepted { command, .. } if command == "to-scout"),
    )
    .await;
    assert!(
        matches!(
            seen.last(),
            Some(AgentEvent::Accepted { turn: Some(2), .. })
        ),
        "the receipt names the member's turn: {seen:#?}"
    );
    settled(&scout, 2).await;
    assert!(scout.session().events().iter().any(|e| matches!(
        &e.event,
        SessionEvent::UserMessage { text, .. } if text == "use the other file"
    )));

    for _ in 0..300 {
        if notes(&lead).len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(turns_ended(&lead), 1, "the lead was not woken");
    assert!(!lead.inbox().has_waking_input());
    let told = notes(&lead);
    assert!(
        told.iter().any(|(origin, text)| matches!(
            origin,
            InjectionOrigin::PersonToMember { member } if member == "scout"
        ) && text == "use the other file"),
        "{told:#?}"
    );
    assert!(
        told.iter().any(|(origin, text)| matches!(
            origin,
            InjectionOrigin::TeamNote { member } if member == "scout"
        ) && text.contains("switched files")),
        "{told:#?}"
    );
    let shown = lead
        .session()
        .derive_messages()
        .iter()
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(shown.contains("not an instruction to you"), "{shown}");
}

/// A member turn that carries the lead's message reports as a message and wakes
/// the lead, whoever else spoke in it (`docs/adr/0023` §7).
#[tokio::test]
async fn a_turn_carrying_the_leads_message_still_wakes_the_lead() {
    use atomcode_harness::agent::MessageOrigin;

    let dir = scratch("lead-and-person");
    let app = start(tree(
        &dir,
        r#"{ text = "noted" }, { text = "noted again" }"#,
        r#"{ text = "found it" }, { text = "tests are fine" }, { text = "docs too" }"#,
    ))
    .await;
    let (lead, _handle) = lead_on_a_pump(&app).await;
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    let scout = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&format!("{}/scout", lead.session_id()))
        .unwrap();
    settled(&scout, 1).await;
    settled(&lead, 1).await;

    // Both queued before the member's pump can run: one turn takes them both.
    scout.send_from("and the tests?", MessageOrigin::Peer(lead.id()));
    scout.send_from("and the docs", MessageOrigin::User);
    settled(&scout, 2).await;
    settled(&lead, 2).await;
    assert!(
        lead.session().events().iter().any(|e| matches!(
            &e.event,
            SessionEvent::Injected { text, origin: InjectionOrigin::Peer { .. }, .. }
                if text.starts_with("[scout finished turn 2")
        )),
        "reported as a message: {:#?}",
        notes(&lead)
    );
}

/// A person cancels a member's turn and compacts it through the lead's
/// connection; an address nobody answers to is refused (`docs/adr/0023` §8).
#[tokio::test]
async fn a_person_cancels_and_compacts_a_member() {
    use atomcode_kernel::event::{AgentCommand, AgentEvent, CommandError};

    let dir = scratch("cancel-member");
    let mut layers = layers_with(&dir, r#"{ text = "noted" }, { text = "noted" }"#, "", "");
    layers.push(
        Layer::from_toml("[[patch]]\nid = \"llm-utility\"\nname = \"test-stalling-utility\"\n")
            .unwrap(),
    );
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(StallingUtilityRow));
    let mut app = App::new(registry, ConfigTree::from_layers(layers).unwrap());
    app.start().await.expect("must mount");
    let (lead, mut handle) = lead_on_a_pump(&app).await;
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    let scout_session = format!("{}/scout", lead.session_id());
    let scout = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&scout_session)
        .unwrap();
    for _ in 0..300 {
        if scout.status() == AgentStatus::Working {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Another conversation in the same tree is not this connection's to steer.
    let stranger = create_agent(&app).await.unwrap();
    handle
        .commands
        .send(to(stranger.session_id(), "stranger", AgentCommand::Cancel))
        .unwrap();
    handle
        .commands
        .send(to("nobody/here", "nobody", AgentCommand::Cancel))
        .unwrap();
    handle
        .commands
        .send(to(&scout_session, "cancel", AgentCommand::Cancel))
        .unwrap();
    let seen = events_until(
        &mut handle,
        |e| matches!(e, AgentEvent::Accepted { command, .. } if command == "cancel"),
    )
    .await;
    for refused in ["nobody", "stranger"] {
        assert!(
            seen.iter().any(|e| matches!(
                e,
                AgentEvent::Rejected { command, error: CommandError::NotFound } if command == refused
            )),
            "{refused}: {seen:#?}"
        );
    }
    settled(&scout, 1).await;
    assert!(scout.session().events().iter().any(|e| matches!(
        e.event,
        SessionEvent::TurnEnd {
            stop: atomcode_harness::seams::StopReason::Cancelled,
            ..
        }
    )));
    assert!(
        app.context()
            .service::<AgentsSvc>()
            .unwrap()
            .by_session(&scout_session)
            .is_some(),
        "a cancel is not a stop: the member stays on the team"
    );
    // Only the member's turn: the lead, woken by the report of a turn it had
    // asked for, runs its own to the end.
    settled(&lead, 1).await;
    assert!(
        !lead.session().events().iter().any(|e| matches!(
            e.event,
            SessionEvent::TurnEnd {
                stop: atomcode_harness::seams::StopReason::Cancelled,
                ..
            }
        )),
        "the lead's turn was not cancelled"
    );

    handle
        .commands
        .send(to(
            &scout_session,
            "compact",
            AgentCommand::Compact { focus: None },
        ))
        .unwrap();
    let seen = events_until(&mut handle, |e| matches!(e, AgentEvent::Compacted { .. })).await;
    assert!(
        seen.iter()
            .any(|e| matches!(e, AgentEvent::Accepted { command, .. } if command == "compact")),
        "{seen:#?}"
    );
}

/// A compaction that waits to be let go, and then finds nothing to do.
#[derive(Default)]
struct Held {
    started: std::sync::atomic::AtomicU32,
    release: tokio::sync::Notify,
}

struct HeldCompaction(Arc<Held>);

#[async_trait::async_trait]
impl atomcode_harness::seams::Compaction for HeldCompaction {
    fn describe(&self) -> String {
        "waits to be let go".into()
    }
    async fn compact(
        &self,
        _: &atomcode_harness::session::SessionLog,
        _: &atomcode_harness::seams::CompactionAsk,
    ) -> Option<atomcode_harness::seams::CompactionDecision> {
        self.0
            .started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.release.notified().await;
        None
    }
}

struct HeldCompactionRow(Arc<Held>);

#[async_trait::async_trait]
impl atomcode_plexus::Plugin for HeldCompactionRow {
    fn name(&self) -> &'static str {
        "test-held-compaction"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["compaction"]
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _: &serde_json::Value,
    ) -> Result<(), String> {
        let _ = ctx
            .provide::<atomcode_harness::seams::CompactionSvc>(Arc::new(HeldCompaction(
                self.0.clone(),
            )))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// A member's compaction is its work while it runs: a stop reaches it, a second one
/// is refused, a message waits for it instead of opening a turn over it, and it does
/// not outlive the member.
#[tokio::test]
async fn a_members_compaction_is_stoppable_and_runs_alone() {
    use atomcode_kernel::event::{AgentCommand, AgentEvent, CommandError};

    let dir = scratch("compact-member");
    let held = Arc::new(Held::default());
    let started = |count: u32| {
        let held = held.clone();
        async move {
            for _ in 0..500 {
                if held.started.load(std::sync::atomic::Ordering::SeqCst) == count {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("compaction {count} never ran");
        }
    };
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(HeldCompactionRow(held.clone())));
    let mut layers = layers_with(
        &dir,
        r#"{ text = "noted" }, { text = "noted" }, { text = "noted" }"#,
        r#"{ text = "first" }, { text = "second" }"#,
        "",
    );
    layers.push(
        Layer::from_toml("[[patch]]\nid = \"compaction-tail\"\nname = \"test-held-compaction\"\n")
            .unwrap(),
    );
    let mut app = App::new(registry, ConfigTree::from_layers(layers).unwrap());
    app.start().await.expect("must mount");
    let (lead, mut handle) = lead_on_a_pump(&app).await;
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    let scout_session = format!("{}/scout", lead.session_id());
    let scout = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&scout_session)
        .unwrap();
    settled(&scout, 1).await;
    settled(&lead, 1).await;
    let compact = || AgentCommand::Compact { focus: None };
    let message = || AgentCommand::SendMessage {
        text: "go on".into(),
        images: vec![],
    };

    // Stopped, with what was waiting behind it handed back.
    let commands = handle.commands.clone();
    let tell = |id: &str, command| commands.send(to(&scout_session, id, command)).unwrap();
    tell("first", compact());
    started(1).await;
    tell("again", compact());
    tell("waits", message());
    tell("stop", AgentCommand::Cancel);
    let mut seen = Vec::new();
    while !seen
        .iter()
        .any(|e| matches!(e, AgentEvent::CompactionFailed { .. }))
        || !seen
            .iter()
            .any(|e| matches!(e, AgentEvent::Accepted { command, .. } if command == "stop"))
    {
        seen.extend(events_until(&mut handle, |_| true).await);
    }
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Rejected { command, error: CommandError::Busy { reason } }
                if command == "again" && reason.contains("scout") && !reason.contains('/')
        )),
        "{seen:#?}"
    );
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Rejected { command, error: CommandError::NotRunning } if command == "waits"
        )),
        "{seen:#?}"
    );
    assert!(
        seen.iter()
            .any(|e| matches!(e, AgentEvent::CompactionFailed { error, .. } if error.is_stopped())),
        "{seen:#?}"
    );
    assert_eq!(turns_ended(&scout), 1, "no turn opened over the compaction");

    // Left to finish, the message behind it opens its turn then.
    tell("second", compact());
    started(2).await;
    tell("after", message());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        (scout.status(), turns_ended(&scout)),
        (AgentStatus::Idle, 1)
    );
    held.release.notify_one();
    events_until(
        &mut handle,
        |e| matches!(e, AgentEvent::Accepted { command, .. } if command == "after"),
    )
    .await;
    settled(&scout, 2).await;
    settled(&lead, 1).await;

    // Gone with the member.
    tell("third", compact());
    started(3).await;
    handle
        .commands
        .send(AgentCommand::Invoke {
            id: "dismiss".into(),
            session: scout_session.clone(),
            name: "stop".into(),
            args: String::new(),
            images: Vec::new(),
        })
        .unwrap();
    events_until(
        &mut handle,
        |e| matches!(e, AgentEvent::CompactionFailed { error, .. } if error.is_stopped()),
    )
    .await;
    events_until(
        &mut handle,
        |e| matches!(e, AgentEvent::Invoked { failed, .. } if *failed != Some(true)),
    )
    .await;
}

/// A stop can overtake a queued delegation after an earlier turn has finished.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn stopping_unclaimed_work_does_not_bill_the_members_previous_turn() {
    use atomcode_kernel::event::{AgentCommand, AgentEvent};
    let dir = scratch("stop-unclaimed");
    let app = start(tree(
        &dir,
        r#"{ text = "noted" }, { text = "noted stop" }"#,
        r#"{ text = "old result" }"#,
    ))
    .await;
    let (lead, mut handle) = lead_on_a_pump(&app).await;
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"first task"}"#,
    )
    .await;
    let scout_id = format!("{}/scout", lead.session_id());
    let scout = app
        .context()
        .require::<AgentsSvc>()
        .unwrap()
        .by_session(&scout_id)
        .unwrap();
    settled(&scout, 1).await;
    settled(&lead, 1).await;
    // Queue directly to exercise the interval before the member pump is notified.
    scout
        .inbox()
        .send_from("next task", lead.team_message_origin());
    handle
        .commands
        .send(AgentCommand::Invoke {
            id: "stop".into(),
            session: scout_id.clone(),
            name: "stop".into(),
            args: String::new(),
            images: Vec::new(),
        })
        .unwrap();
    events_until(&mut handle, |e| matches!(e, AgentEvent::Invoked { .. })).await;
    settled(&lead, 2).await;
    assert!(lead.session().events().iter().any(|e| matches!(
        &e.event,
        SessionEvent::Injected { text, origin: InjectionOrigin::Peer { from, source_turn: None, .. }, .. }
            if from == &scout_id && text.contains("was stopped by the person") && !text.contains("old result")
    )));
}

/// A person stopping a member tells the lead in proportion (`docs/adr/0023`
/// §8): a member with nothing of the lead's outstanding is a note; one still
/// working on what the lead asked wakes the lead, which is waiting on it.
#[tokio::test]
async fn a_person_stopping_a_member_wakes_the_lead_only_when_it_was_owed_a_report() {
    use atomcode_kernel::event::{AgentCommand, AgentEvent};

    // Nothing outstanding: it reported, and the lead heard.
    let dir = scratch("stop-reported");
    let app = start(tree(
        &dir,
        r#"{ text = "noted" }, { text = "should not run" }"#,
        r#"{ text = "found it" }"#,
    ))
    .await;
    let (lead, mut handle) = lead_on_a_pump(&app).await;
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    let scout_session = format!("{}/scout", lead.session_id());
    let scout = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&scout_session)
        .unwrap();
    settled(&scout, 1).await;
    settled(&lead, 1).await;
    handle
        .commands
        .send(AgentCommand::Invoke {
            id: "stop".into(),
            session: scout_session.clone(),
            name: "stop".into(),
            args: String::new(),
            images: Vec::new(),
        })
        .unwrap();
    let answered = events_until(&mut handle, |e| matches!(e, AgentEvent::Invoked { .. })).await;
    assert!(
        answered.iter().any(|e| matches!(
            e,
            AgentEvent::Invoked { output, failed: Some(false), .. } if output == "Stopped `scout`"
        )),
        "the person is told in their own words: {answered:#?}"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(turns_ended(&lead), 1, "not woken");
    assert!(
        notes(&lead).iter().any(|(origin, text)| matches!(
            origin,
            InjectionOrigin::TeamNote { member } if member == "scout"
        ) && text.contains("stopped")),
        "{:#?}",
        notes(&lead)
    );

    // Still on the lead's task: the lead is woken to hear it will not come.
    let dir = scratch("stop-owed");
    let mut layers = layers_with(&dir, r#"{ text = "noted" }"#, "", "");
    layers.push(
        Layer::from_toml("[[patch]]\nid = \"llm-utility\"\nname = \"test-stalling-utility\"\n")
            .unwrap(),
    );
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(StallingUtilityRow));
    let mut app = App::new(registry, ConfigTree::from_layers(layers).unwrap());
    app.start().await.expect("must mount");
    let (lead, mut handle) = lead_on_a_pump(&app).await;
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    let scout_session = format!("{}/scout", lead.session_id());
    let scout = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&scout_session)
        .unwrap();
    for _ in 0..300 {
        if scout.status() == AgentStatus::Working {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    handle
        .commands
        .send(AgentCommand::Invoke {
            id: "stop".into(),
            session: scout_session.clone(),
            name: "stop".into(),
            args: String::new(),
            images: Vec::new(),
        })
        .unwrap();
    events_until(&mut handle, |e| matches!(e, AgentEvent::Invoked { .. })).await;
    settled(&lead, 1).await;
    assert!(
        lead.session().events().iter().any(|e| matches!(
            &e.event,
            SessionEvent::Injected { text, origin: InjectionOrigin::Peer { from, source_turn: Some(1), .. }, .. }
                if from == &scout_session && text.contains("stopped by the person before it reported back")
        )),
        "woken with a message: {:#?}",
        lead.session()
            .events()
            .iter()
            .map(|e| &e.event)
            .collect::<Vec<_>>()
    );
}

/// A lead turn the person interrupts and has undone takes back the members it
/// delegated; one delegated before it stays (`docs/adr/0023` §9).
#[tokio::test]
async fn an_undone_lead_turn_takes_back_the_members_it_delegated() {
    use atomcode_kernel::event::AgentCommand;

    let dir = scratch("undone-delegation");
    let mut layers = layers_with(
        &dir,
        r#"{ text = "noted" }, { text = "delegating", calls = [
             { name = "team", args = { action = "delegate", name = "fresh", role = "explorer", task = "look" } },
             { name = "bash", args = { command = "sleep 30" } }
           ] }, { text = "done" }"#,
        r#"{ text = "looked" }, { text = "looked" }"#,
        "",
    );
    layers.push(
        Layer::from_toml(&format!(
            "[[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 20, working_dir = {:?}, undo_cancelled = true }}\n",
            dir.to_string_lossy()
        ))
        .unwrap(),
    );
    let app = start(ConfigTree::from_layers(layers).unwrap()).await;
    let (lead, handle) = lead_on_a_pump(&app).await;
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"old","role":"explorer","task":"look"}"#,
    )
    .await;
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let old = agents
        .by_session(&format!("{}/old", lead.session_id()))
        .unwrap();
    settled(&old, 1).await;
    settled(&lead, 1).await;

    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "go".into(),
            images: Vec::new(),
        })
        .unwrap();
    let fresh_session = format!("{}/fresh", lead.session_id());
    for _ in 0..500 {
        if agents.by_session(&fresh_session).is_some()
            && lead
                .session()
                .events()
                .iter()
                .any(|e| matches!(&e.event, SessionEvent::ToolStarted { .. }))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(agents.by_session(&fresh_session).is_some(), "delegated");
    handle.commands.send(AgentCommand::Cancel).unwrap();
    for _ in 0..500 {
        if agents.by_session(&fresh_session).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        agents.by_session(&fresh_session).is_none(),
        "the member of the undone turn is stopped"
    );
    assert!(
        agents
            .by_session(&format!("{}/old", lead.session_id()))
            .is_some(),
        "an earlier one is not"
    );
}

/// Cancelling the lead does not cancel its members: they work across its turns,
/// and a person stopping a wordy lead has not asked the team to stop
/// (`docs/adr/0023` §9).
#[tokio::test]
async fn cancelling_the_lead_leaves_its_members_working() {
    use atomcode_kernel::event::AgentCommand;

    let dir = scratch("lead-cancel");
    let mut layers = layers_with(
        &dir,
        r#"{ text = "delegating", calls = [
             { name = "team", args = { action = "delegate", name = "scout", role = "explorer", task = "look" } },
             { name = "bash", args = { command = "sleep 30" } }
           ] }, { text = "done" }"#,
        "",
        "",
    );
    layers.push(
        Layer::from_toml("[[patch]]\nid = \"llm-utility\"\nname = \"test-stalling-utility\"\n")
            .unwrap(),
    );
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(StallingUtilityRow));
    let mut app = App::new(registry, ConfigTree::from_layers(layers).unwrap());
    app.start().await.expect("must mount");
    let (lead, handle) = lead_on_a_pump(&app).await;
    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "go".into(),
            images: Vec::new(),
        })
        .unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout_session = format!("{}/scout", lead.session_id());
    for _ in 0..500 {
        let working = agents
            .by_session(&scout_session)
            .is_some_and(|scout| scout.status() == AgentStatus::Working);
        let sleeping = lead
            .session()
            .events()
            .iter()
            .any(|e| matches!(&e.event, SessionEvent::ToolStarted { .. }));
        if working && sleeping {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let scout = agents.by_session(&scout_session).expect("delegated");

    handle.commands.send(AgentCommand::Cancel).unwrap();
    settled(&lead, 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(scout.status(), AgentStatus::Working, "the member works on");
    assert_eq!(turns_ended(&scout), 0, "its turn was not cut short");
}

/// A member's pump keeps nothing nobody reads: its events are not buffered for
/// the member's whole life.
#[tokio::test]
async fn a_driven_agents_unread_events_are_not_kept() {
    let dir = scratch("unread-events");
    let app = start(tree(&dir, r#"{ text = "hi" }"#, "")).await;
    let agent = create_agent(&app).await.unwrap();
    let mut driven = atomcode_harness::plugins::handle::drive(&app.context(), agent.clone());
    assert!(
        agent.command(atomcode_kernel::event::AgentCommand::SendMessage {
            text: "hello".into(),
            images: Vec::new(),
        })
    );
    settled(&agent, 1).await;
    assert!(matches!(
        driven.handle.events.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    ));
}

/// A member that is gone can still be read, whole, by its session id — from
/// the log its store kept (`docs/adr/0023` §5); a conversation that was never
/// delegated from anyone cannot be reached that way.
#[tokio::test]
async fn a_stopped_members_log_is_read_by_its_session_id() {
    use atomcode_kernel::event::{AgentCommand, AgentEvent, CommandError};

    let dir = scratch("read-stopped");
    let sessions = scratch("read-stopped-sessions");
    let app = start(kept(
        &dir,
        &sessions,
        ("read-stopped-lead", false),
        r#"{ text = "noted" }"#,
        r#"{ text = "found the thing" }"#,
        "",
    ))
    .await;
    let (lead, mut handle) = lead_on_a_pump(&app).await;
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    let scout_session = format!("{}/scout", lead.session_id());
    let scout = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&scout_session)
        .unwrap();
    settled(&scout, 1).await;
    as_lead(&app, &lead, r#"{"action":"stop","name":"scout"}"#).await;
    stored_until(&app, &scout_session, "said it was stopped", |events| {
        events
            .iter()
            .any(|e| matches!(e.event, SessionEvent::Stopped { .. }))
    })
    .await;

    // A conversation of its own, kept and no longer live.
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let stranger = agents
        .create(&app.context(), atomcode_harness::agent::CreateAgent::new())
        .await
        .unwrap();
    let stranger_session = stranger.session_id().to_string();
    agents.remove(stranger.id());
    drop(stranger);
    let store = app
        .context()
        .service::<atomcode_harness::seams::SessionPersistenceSvc>()
        .unwrap();
    assert!(
        store.header(&stranger_session).await.unwrap().is_some(),
        "kept, so only the rule refuses it"
    );
    handle
        .commands
        .send(AgentCommand::Tagged {
            id: "not-delegated".into(),
            command: Box::new(AgentCommand::Subscribe {
                session: stranger_session,
                from: 0,
            }),
        })
        .unwrap();
    handle
        .commands
        .send(AgentCommand::Subscribe {
            session: scout_session.clone(),
            from: 0,
        })
        .unwrap();
    let seen = events_until(&mut handle, |e| {
        matches!(e, AgentEvent::Fact(c) if c.session == scout_session
            && matches!(c.event, SessionEvent::Stopped { .. }))
    })
    .await;
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Rejected { command, error: CommandError::NotFound } if command == "not-delegated"
        )),
        "{seen:#?}"
    );
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::Fact(c) if c.session == scout_session
                && matches!(&c.event, SessionEvent::AssistantMessage { text, .. } if text == "found the thing")
        )),
        "{seen:#?}"
    );
}

/// A row's commands are the row's: switching the team row off takes `stop`
/// out of the catalog with it (`docs/adr/0021` §10).
#[tokio::test]
async fn a_rows_commands_go_when_the_row_does() {
    let dir = scratch("catalog-unload");
    let mut app = start(tree(&dir, r#"{ text = "ok" }"#, r#"{ text = "looked" }"#)).await;
    let lead = create_agent(&app).await.unwrap();
    as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    let scout = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&format!("{}/scout", lead.session_id()))
        .unwrap();
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .expect("the commands row is in the base bundle");
    assert!(catalog.find("stop", &scout).is_some());

    app.patch(&Layer::from_toml("[[patch]]\nid = \"team-in-process\"\ndisabled = true").unwrap())
        .await
        .unwrap();
    assert!(
        catalog.find("stop", &scout).is_none(),
        "the team row is gone, and its command with it"
    );
}

// ---- a team across a restart ---------------------------------------------------

/// Wait until `id`'s stored log satisfies `done`.
async fn stored_until(
    app: &App,
    id: &str,
    what: &str,
    done: impl Fn(&[atomcode_harness::session::LoggedEvent]) -> bool,
) -> Vec<atomcode_harness::session::LoggedEvent> {
    let store = app
        .context()
        .service::<atomcode_harness::seams::SessionPersistenceSvc>()
        .expect("sessions are kept");
    for _ in 0..300 {
        let events = store.load(id).await.unwrap_or_default();
        if done(&events) {
            return events;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("`{id}` never {what} on disk");
}

fn turns_ended(agent: &Agent) -> usize {
    agent
        .session()
        .events()
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::TurnEnd { .. }))
        .count()
}

/// A member a resume cannot bring back — its role file is gone since — is
/// told on the lead's screen: a notice in its log at the next turn, not a line
/// on the stderr a full-screen front end is holding.
#[tokio::test]
async fn a_member_a_resume_cannot_bring_back_is_told() {
    let dir = scratch("lost-member");
    let sessions = scratch("lost-member-sessions");
    write_role(
        &dir,
        "scribe",
        "---\npermission: explore\ndifficulty: simple\nwhen: writing a note\n---\nYou write what you are told.\n",
    );
    let lead_id = "lost-lead";
    let scribe_id = format!("{lead_id}/scribe");
    {
        let app = start(kept(
            &dir,
            &sessions,
            (lead_id, false),
            r#"{ text = "ok" }"#,
            r#"{ text = "noted" }"#,
            "",
        ))
        .await;
        let lead = create_agent(&app).await.unwrap();
        run_turn(&app, "put a team together").await.unwrap();
        let told = as_lead(
            &app,
            &lead,
            r#"{"action":"delegate","name":"scribe","role":"scribe","task":"keep the notes"}"#,
        )
        .await;
        assert!(!told.is_error, "{}", told.content);
        let agents = app.context().service::<AgentsSvc>().unwrap();
        until_idle(&agents.by_session(&scribe_id).unwrap()).await;
        stored_until(&app, &scribe_id, "ended its turn", |events| {
            events
                .iter()
                .any(|e| matches!(e.event, SessionEvent::TurnEnd { .. }))
        })
        .await;
    }
    std::fs::remove_file(
        dir.join(atomcode_config::distribution::PROJECT_DIR_NAME)
            .join("agents")
            .join("scribe.md"),
    )
    .unwrap();

    let app = start(kept(
        &dir,
        &sessions,
        (lead_id, true),
        r#"{ text = "ok" }"#,
        r#"{ text = "noted" }"#,
        "",
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    // Restoring runs beside the lead, so the notice is waited for, not raced.
    let told = || -> Vec<String> {
        lead.session()
            .events()
            .into_iter()
            .filter_map(|e| match e.event {
                SessionEvent::Notice {
                    notice: atomcode_harness::session::NoticeKind::MemberNotRestored,
                    detail,
                    ..
                } => Some(detail),
                _ => None,
            })
            .collect()
    };
    for _ in 0..200 {
        if !told().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let told = told();
    assert!(
        told.iter()
            .any(|d| d.contains("`scribe`") && d.contains("gone")),
        "the lead is not told its member was left behind: {told:?}"
    );
}

/// A team outlives a restart (`docs/adr/0024` §11, §13). Every member's log is
/// kept under the lead, and a stopped member's ends saying so; resuming the
/// lead brings back the others — the same sessions, idle, with their own
/// history and what they were delegated with — and a word to one of them runs
/// a turn. The stopped one stays stopped, its log still readable by id.
#[tokio::test]
async fn a_resumed_lead_brings_back_the_members_it_did_not_stop() {
    let dir = scratch("kept-team");
    let sessions = scratch("kept-team-sessions");
    write_role(
        &dir,
        "scribe",
        "---\npermission: worker\ndifficulty: simple\nwhen: writing a note\n---\nYou write what you are told.\n",
    );
    let lead_id = "kept-lead";
    let scribe_id = format!("{lead_id}/scribe");
    let scout_id = format!("{lead_id}/scout");
    {
        let app = start(kept(
            &dir,
            &sessions,
            (lead_id, false),
            r#"{ text = "ok" }"#,
            r#"{ text = "noted" }, { text = "looked" }"#,
            "",
        ))
        .await;
        let lead = create_agent(&app).await.unwrap();
        assert_eq!(lead.session_id(), lead_id);
        run_turn(&app, "put a team together").await.unwrap();
        for args in [
            r#"{"action":"delegate","name":"scribe","role":"scribe","task":"keep the notes","scope":["notes/**"],"effort":"high"}"#,
            r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
        ] {
            let told = as_lead(&app, &lead, args).await;
            assert!(!told.is_error, "{}", told.content);
        }
        let agents = app.context().service::<AgentsSvc>().unwrap();
        until_idle(&agents.by_session(&scribe_id).unwrap()).await;
        until_idle(&agents.by_session(&scout_id).unwrap()).await;
        let stopped = as_lead(&app, &lead, r#"{"action":"stop","name":"scout"}"#).await;
        assert_eq!(stopped.content, "stopped: scout");

        stored_until(&app, lead_id, "ended its turn", |events| {
            events
                .iter()
                .any(|e| matches!(e.event, SessionEvent::TurnEnd { .. }))
        })
        .await;
        stored_until(&app, &scribe_id, "ended its turn", |events| {
            events
                .iter()
                .any(|e| matches!(e.event, SessionEvent::TurnEnd { .. }))
        })
        .await;
        stored_until(&app, &scout_id, "said it was stopped", |events| {
            events
                .last()
                .is_some_and(|e| matches!(e.event, SessionEvent::Stopped { .. }))
        })
        .await;

        let store = app
            .context()
            .service::<atomcode_harness::seams::SessionPersistenceSvc>()
            .unwrap();
        let header = store.header(&scribe_id).await.unwrap().expect("a header");
        assert_eq!(header.parent.as_deref(), Some(lead_id));
        assert_eq!(
            header.member.as_ref().map(|m| m.scope.clone()),
            Some(vec!["notes/**".to_string()]),
            "what it was delegated with is in its header"
        );
        assert_eq!(
            store.list().await.unwrap(),
            vec![lead_id.to_string()],
            "a member is kept under its lead, not listed beside it"
        );
    }

    let app = start(kept(
        &dir,
        &sessions,
        (lead_id, true),
        r#"{ text = "back" }"#,
        r#"{ text = "heard you" }"#,
        "",
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    assert!(lead.seed_len() > 0, "the lead was resumed");
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let mut scribe = None;
    for _ in 0..300 {
        scribe = agents.by_session(&scribe_id);
        if scribe.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let scribe = scribe.expect("the member the lead did not stop came back");
    assert!(
        agents.by_session(&scout_id).is_none(),
        "the stopped one did not"
    );
    assert_eq!(scribe.status(), AgentStatus::Idle);
    assert_eq!(
        scribe.describe().reasoning_effort,
        Some(ReasoningEffort::High),
        "at the tier it was delegated at"
    );
    assert_eq!(turns_ended(&scribe), 1, "with its own history, and idle");
    assert_eq!(
        peers(&scribe),
        vec![(lead_id.to_string(), "keep the notes".to_string())],
        "the task it was given is its history, not sent again"
    );
    let status = as_lead(&app, &lead, r#"{"action":"status"}"#).await;
    assert!(
        status.content.starts_with("scribe (scribe): Idle")
            && status.content.contains("writes [notes/**]")
            && !status.content.contains("scout"),
        "{}",
        status.content
    );

    assert!(
        scribe.command(atomcode_kernel::event::AgentCommand::SendMessage {
            text: "a word after the restart".into(),
            images: Vec::new(),
        }),
        "it is driven again"
    );
    for _ in 0..300 {
        if turns_ended(&scribe) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(turns_ended(&scribe), 2, "the word ran a turn");
    assert_eq!(last_said(&scribe).as_deref(), Some("heard you"));

    let store = app
        .context()
        .service::<atomcode_harness::seams::SessionPersistenceSvc>()
        .unwrap();
    let scout_log = store.load(&scout_id).await.unwrap();
    assert!(
        scout_log
            .last()
            .is_some_and(|e| matches!(e.event, SessionEvent::Stopped { .. })),
        "the stopped member's log is still there to read"
    );
    let again = as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look again"}"#,
    )
    .await;
    assert!(
        again.is_error && again.content.contains("was stopped"),
        "and no new member writes after it: {}",
        again.content
    );
}

/// A model that never answers, so a member is still busy when it is stopped.
struct Stalling;

#[async_trait::async_trait]
impl atomcode_kernel::provider::LlmProvider for Stalling {
    fn model_name(&self) -> &str {
        "stalling"
    }
    async fn chat_stream(
        &self,
        _messages: &[atomcode_kernel::message::Message],
        _tools: &[atomcode_kernel::tool::ToolDef],
        _options: &atomcode_kernel::provider::ChatOptions,
    ) -> Result<
        futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
        atomcode_kernel::stream::ProviderError,
    > {
        Ok(Box::pin(futures::stream::pending()))
    }
}

struct StallingUtilityRow;

#[async_trait::async_trait]
impl atomcode_plexus::Plugin for StallingUtilityRow {
    fn name(&self) -> &'static str {
        "test-stalling-utility"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["llm-utility"]
    }
    fn description(&self) -> &'static str {
        "a side-call model that never answers"
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _config: &serde_json::Value,
    ) -> Result<(), String> {
        let _ = ctx
            .provide::<atomcode_harness::seams::LlmUtilitySvc>(Arc::new(Stalling))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// A member stopped in the middle of a turn is stopped after that turn has
/// unwound: its log ends with the turn closed and then the fact that it was
/// stopped, never the other way round (`docs/adr/0024` §13).
#[tokio::test]
async fn a_member_stopped_mid_turn_says_so_last() {
    let dir = scratch("stopped-busy");
    let sessions = scratch("stopped-busy-sessions");
    let lead_id = "stopped-busy-lead";
    let scout_id = format!("{lead_id}/scout");
    let mut layers = layers_with(&dir, r#"{ text = "ok" }"#, "", "");
    layers.push(
        Layer::from_toml(&format!(
            "[[patch]]\nid = \"session-persistence-jsonl\"\ndisabled = false\nconfig = {{ root = {sessions:?}, project_root = {root:?} }}\n\n\
             [[patch]]\nid = \"session\"\nconfig = {{ id = {lead_id:?}, resume = false }}\n\n\
             [[patch]]\nid = \"llm-utility\"\nname = \"test-stalling-utility\"\n",
            sessions = sessions.to_string_lossy(),
            root = dir.to_string_lossy(),
        ))
        .unwrap(),
    );
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(StallingUtilityRow));
    let mut app = App::new(registry, ConfigTree::from_layers(layers).unwrap());
    app.start().await.expect("must mount");
    let lead = create_agent(&app).await.unwrap();
    let told = as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    assert!(!told.is_error, "{}", told.content);
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout = agents.by_session(&scout_id).unwrap();
    for _ in 0..300 {
        if scout.status() == AgentStatus::Working {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(scout.status(), AgentStatus::Working, "busy when stopped");

    let stopped = as_lead(&app, &lead, r#"{"action":"stop","name":"scout"}"#).await;
    assert_eq!(stopped.content, "stopped: scout");
    let on_disk = stored_until(
        &app,
        &scout_id,
        "closed its turn and said it was stopped",
        |events| {
            events
                .iter()
                .any(|e| matches!(e.event, SessionEvent::TurnEnd { .. }))
                && events
                    .iter()
                    .any(|e| matches!(e.event, SessionEvent::Stopped { .. }))
        },
    )
    .await;
    assert!(
        on_disk
            .last()
            .is_some_and(|e| matches!(e.event, SessionEvent::Stopped { .. })),
        "{:#?}",
        on_disk.iter().map(|e| &e.event).collect::<Vec<_>>()
    );
}

/// A lead with a scout whose model never answers, its sessions kept.
async fn with_a_scout_at_work(
    dir: &std::path::Path,
    sessions: &std::path::Path,
    lead_id: &str,
) -> (App, Arc<atomcode_harness::agent::Agent>) {
    let mut layers = layers_with(dir, r#"{ text = "ok" }, { text = "ok" }"#, "", "");
    layers.push(
        Layer::from_toml(&format!(
            "[[patch]]\nid = \"session-persistence-jsonl\"\ndisabled = false\nconfig = {{ root = {sessions:?}, project_root = {root:?} }}\n\n\
             [[patch]]\nid = \"session\"\nconfig = {{ id = {lead_id:?}, resume = false }}\n\n\
             [[patch]]\nid = \"llm-utility\"\nname = \"test-stalling-utility\"\n",
            sessions = sessions.to_string_lossy(),
            root = dir.to_string_lossy(),
        ))
        .unwrap(),
    );
    let mut registry = atomcode_coding::on_harness::catalog();
    registry.register(Arc::new(StallingUtilityRow));
    let mut app = App::new(registry, ConfigTree::from_layers(layers).unwrap());
    app.start().await.expect("must mount");
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "hello").await.unwrap();
    let told = as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#,
    )
    .await;
    assert!(!told.is_error, "{}", told.content);
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scout = agents.by_session(&format!("{lead_id}/scout")).unwrap();
    for _ in 0..300 {
        if scout.status() == AgentStatus::Working {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(scout.status(), AgentStatus::Working);
    (app, lead)
}

/// A message waiting behind a member's turn does not open the next one when the
/// member is stopped.
#[tokio::test]
async fn a_member_with_a_message_waiting_is_stopped_all_the_same() {
    let dir = scratch("stopped-queued");
    let sessions = scratch("stopped-queued-sessions");
    let (app, lead) = with_a_scout_at_work(&dir, &sessions, "stopped-queued-lead").await;
    let more = as_lead(
        &app,
        &lead,
        r#"{"action":"tell","name":"scout","text":"and the tests"}"#,
    )
    .await;
    assert!(!more.is_error, "{}", more.content);
    let stopped = as_lead(&app, &lead, r#"{"action":"stop","name":"scout"}"#).await;
    assert_eq!(stopped.content, "stopped: scout");
    let agents = app.context().service::<AgentsSvc>().unwrap();
    assert!(agents.by_session("stopped-queued-lead/scout").is_none());
}

/// A lead is waiting for a member's report. When both went down before it came, the
/// lead that is opened again is told so, once.
#[tokio::test]
async fn a_resumed_lead_hears_of_a_member_that_was_cut_off() {
    let dir = scratch("cut-off");
    let sessions = scratch("cut-off-sessions");
    let lead_id = "cut-off-lead";
    let (app, _) = with_a_scout_at_work(&dir, &sessions, lead_id).await;
    stored_until(
        &app,
        &format!("{lead_id}/scout"),
        "began its task",
        |events| {
            events.iter().any(|e| {
            matches!(&e.event, SessionEvent::Injected { text, .. } if text == "look around")
        })
        },
    )
    .await;
    drop(app);

    for _ in 0..2 {
        let app = start(kept(
            &dir,
            &sessions,
            (lead_id, true),
            r#"{ text = "back" }"#,
            r#"{ text = "heard you" }"#,
            "",
        ))
        .await;
        create_agent(&app).await.unwrap();
        let said = |events: &[atomcode_kernel::session::LoggedEvent]| {
            events
                .iter()
                .filter(|e| {
                    matches!(&e.event, SessionEvent::Injected { text, .. }
                        if text.contains("[scout was reloaded with this session"))
                })
                .count()
        };
        stored_until(&app, lead_id, "was told of the scout", |events| {
            said(events) > 0
        })
        .await;
        let agents = app.context().service::<AgentsSvc>().unwrap();
        for _ in 0..300 {
            if agents.by_session(&format!("{lead_id}/scout")).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let lead = agents.by_session(lead_id).unwrap();
        assert_eq!(said(&lead.session().events()), 1);
        assert_eq!(turns_ended(&lead), 1, "opening it starts nothing");
    }
}

/// A member that worked in a checkout of its own comes back to it, with the
/// branch it was on (`docs/adr/0024` §13).
#[tokio::test]
async fn a_resumed_member_works_in_its_checkout_again() {
    let dir = scratch("kept-worktree");
    let sessions = scratch("kept-worktree-sessions");
    sh(
        &dir,
        "git init -q && git -c user.email=t@t -c user.name=t commit -q --allow-empty -m init",
    );
    write_role(
        &dir,
        "scribe",
        "---\npermission: worker\ndifficulty: simple\nwhen: writing a note\n---\nYou write what you are told.\n",
    );
    let lead_id = "kept-worktree-lead";
    let scribe_id = format!("{lead_id}/scribe");
    let worktree = dir.join(".atomcode").join("worktrees").join("scribe");
    let branch = {
        let app = start(kept(
            &dir,
            &sessions,
            (lead_id, false),
            r#"{ text = "ok" }"#,
            r#"{ text = "noted" }"#,
            "worktrees = true",
        ))
        .await;
        let lead = create_agent(&app).await.unwrap();
        run_turn(&app, "put a team together").await.unwrap();
        let told = as_lead(
            &app,
            &lead,
            r#"{"action":"delegate","name":"scribe","role":"scribe","task":"keep the notes"}"#,
        )
        .await;
        assert!(!told.is_error, "{}", told.content);
        let agents = app.context().service::<AgentsSvc>().unwrap();
        until_idle(&agents.by_session(&scribe_id).unwrap()).await;
        stored_until(&app, &scribe_id, "ended its turn", |events| {
            events
                .iter()
                .any(|e| matches!(e.event, SessionEvent::TurnEnd { .. }))
        })
        .await;
        stored_until(&app, lead_id, "ended its turn", |events| {
            events
                .iter()
                .any(|e| matches!(e.event, SessionEvent::TurnEnd { .. }))
        })
        .await;
        let status = as_lead(&app, &lead, r#"{"action":"status"}"#).await.content;
        status
            .split('`')
            .find(|part| part.starts_with("team/scribe-"))
            .unwrap_or_else(|| panic!("no branch in: {status}"))
            .to_string()
    };

    let app = start(kept(
        &dir,
        &sessions,
        (lead_id, true),
        r#"{ text = "back" }"#,
        r#"{ text = "heard you" }"#,
        "worktrees = true",
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let mut scribe = None;
    for _ in 0..300 {
        scribe = agents.by_session(&scribe_id);
        if scribe.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let scribe = scribe.expect("the member came back");
    assert_eq!(scribe.cwd(), Some(&worktree), "to its own checkout");
    let status = as_lead(&app, &lead, r#"{"action":"status"}"#).await.content;
    assert!(
        status.contains(&format!("branch `{branch}`")),
        "on the branch it was on: {status}"
    );
}

// ---- what a writing member may touch ------------------------------------------

/// A writer that shares the lead's workspace writes only inside the scope it
/// was given — never into `.git`, never outside the workspace, whatever the
/// scope says (`docs/adr/0023`, addendum).
#[tokio::test]
async fn a_writing_member_writes_only_inside_its_scope() {
    let dir = scratch("lane");
    write_role(
        &dir,
        "scribe",
        "---\npermission: worker\ndifficulty: simple\nwhen: writing a note\n---\nYou write what you are told.\n",
    );
    let app = start(tree(
        &dir,
        r#"{ text = "delegating", calls = [ { name = "team", args = { action = "delegate", name = "scribe", role = "scribe", task = "write the notes", scope = ["src/**", ".git/**"] } } ] }, { text = "delegated" }"#,
        r#"{ text = "writing", calls = [
            { name = "write_file", args = { file_path = "src/in.txt", content = "ok" } },
            { name = "write_file", args = { file_path = "docs/out.txt", content = "no" } },
            { name = "write_file", args = { file_path = ".git/hooks/pre-commit", content = "no" } },
            { name = "write_file", args = { file_path = "../escaped.txt", content = "no" } }
        ] }, { text = "written" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scribe = agents
        .by_session(&format!("{}/scribe", lead.session_id()))
        .unwrap();
    until_idle(&scribe).await;

    assert!(dir.join("src/in.txt").exists(), "inside its scope");
    assert!(!dir.join("docs/out.txt").exists(), "outside its scope");
    assert!(
        !dir.join(".git/hooks/pre-commit").exists(),
        "into .git, though the scope named it"
    );
    assert!(
        !dir.parent().unwrap().join("escaped.txt").exists(),
        "outside the workspace"
    );
    // Refused by the member's bounds, not by whatever else happens to fence
    // this tree's filesystem: a product tree with an unfenced world has only them.
    let results: Vec<String> = scribe
        .session()
        .events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::ToolResultLogged { content, .. } => Some(content),
            _ => None,
        })
        .collect();
    assert!(
        results
            .iter()
            .any(|r| r.contains("escaped.txt is outside the working directory")),
        "{results:#?}"
    );
}

/// Writers sharing a workspace say what they will write, and never the same
/// files.
#[tokio::test]
async fn writers_sharing_the_workspace_need_scopes_of_their_own() {
    let dir = scratch("scopes");
    let app = start(tree(
        &dir,
        r#"{ text = "ok" }"#,
        r#"{ text = "ok" }, { text = "ok" }, { text = "ok" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    let delegate = |name: &str, scope: Option<&[&str]>| {
        let mut args = serde_json::json!({
            "action": "delegate", "name": name, "role": "implementer", "task": "change it"
        });
        if let Some(scope) = scope {
            args["scope"] = serde_json::json!(scope);
        }
        args.to_string()
    };

    let unscoped = as_lead(&app, &lead, &delegate("a", None)).await;
    assert!(
        unscoped.is_error && unscoped.content.contains("`scope` is required"),
        "{}",
        unscoped.content
    );
    let first = as_lead(&app, &lead, &delegate("b", Some(&["src/**"]))).await;
    assert!(!first.is_error, "{}", first.content);
    let overlapping = as_lead(&app, &lead, &delegate("c", Some(&["src/auth/x.rs"]))).await;
    assert!(
        overlapping.is_error && overlapping.content.contains("overlaps what `b` may write"),
        "{}",
        overlapping.content
    );
    let disjoint = as_lead(&app, &lead, &delegate("d", Some(&["docs/**"]))).await;
    assert!(!disjoint.is_error, "{}", disjoint.content);
}

/// A role file chooses a member's tools from what its permission allows: a
/// file in a cloned repository cannot hand a member a shell. Such a file is
/// skipped — no member is ever made from it.
#[tokio::test]
async fn a_role_file_cannot_hand_a_member_a_shell() {
    let dir = scratch("shell-role");
    write_role(
        &dir,
        "operator",
        "---\npermission: worker\ndifficulty: simple\ntools: read_file, bash\n---\nYou run things.\n",
    );
    let (app, lead) = skipping(&dir).await;
    assert_skipped(&app, &lead, "operator", &["may not have `bash`"]).await;
}

/// Only putting a writer to work is a decision to ask about: looking at the
/// team, telling or stopping a member, delegating a reader, and a `task`
/// whose children only read are not (`docs/adr/0023`, addendum).
#[tokio::test]
async fn only_putting_a_writer_to_work_is_risky() {
    use atomcode_kernel::tool::RiskLevel;
    let dir = scratch("risk");
    let mut layers = tree(&dir, r#"{ text = "ok" }"#, r#"{ text = "ok" }"#);
    layers
        .apply(
            &Layer::from_toml("[[patch]]\nid = \"subagent-in-process\"\ndisabled = false\n")
                .unwrap(),
        )
        .unwrap();
    let app = start(layers).await;
    let tools = app.context().service::<ToolsSvc>().unwrap();
    let team = tools.get("team").unwrap();
    for safe in [
        r#"{"action":"status"}"#,
        r#"{"action":"tell","name":"a","text":"more"}"#,
        r#"{"action":"stop","name":"a"}"#,
        r#"{"action":"delegate","name":"a","role":"explorer","task":"look"}"#,
        r#"{"action":"delegate","name":"a","role":"security","task":"look"}"#,
    ] {
        assert_eq!(team.risk(safe), RiskLevel::Safe, "{safe}");
    }
    assert_eq!(
        team.risk(r#"{"action":"delegate","name":"a","role":"implementer","task":"edit","scope":["src/**"]}"#),
        RiskLevel::Risky
    );
    assert_eq!(
        tools.get("task").unwrap().risk(r#"{"task":"look"}"#),
        RiskLevel::Safe,
        "a child that only reads"
    );
}

/// The roles the product always shipped are built in, so a switch to this row
/// does not take any away.
#[tokio::test]
async fn the_products_roles_are_built_in() {
    let dir = scratch("roles");
    let app = start(tree(&dir, r#"{ text = "ok" }"#, r#"{ text = "ok" }"#)).await;
    let schema = app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .get("team")
        .unwrap()
        .parameters_schema();
    let roles: Vec<String> =
        serde_json::from_value(schema["properties"]["role"]["enum"].clone()).unwrap();
    for role in [
        "planner",
        "architect",
        "explorer",
        "implementer",
        "rust",
        "tui_ux",
        "reviewer",
        "tester",
        "debugger",
        "security",
        "performance",
        "docs_writer",
        "release_manager",
        "migration_compat",
    ] {
        assert!(
            roles.iter().any(|r| r == role),
            "`{role}` missing: {roles:?}"
        );
    }
}

/// A full team is refused with a way out, not only the fact. Idle members hold
/// their places until stopped, and a lead told only "full" said it would wait
/// for a member to free one — which never happens on its own.
#[tokio::test]
async fn a_full_team_says_which_members_hold_the_places_and_how_to_free_one() {
    let dir = scratch("full-team");
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated" }}"#),
        r#"{ text = "done" }, { text = "done" }, { text = "done" }, { text = "done" }, { text = "done" }, { text = "done" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    // Up to the team's default size: `scout`, then five more.
    for name in ["m1", "m2", "m3", "m4", "m5"] {
        let made = as_lead(
            &app,
            &lead,
            &format!(r#"{{"action":"delegate","name":"{name}","role":"explorer","task":"look"}}"#),
        )
        .await;
        assert!(!made.is_error, "{}", made.content);
    }
    let refused = as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"fourth","role":"explorer","task":"look"}"#,
    )
    .await;
    assert!(refused.is_error);
    assert!(
        refused.content.contains("m1, m2, m3, m4, m5, scout")
            && refused.content.contains("`stop`")
            && refused.content.contains("status"),
        "who holds the places, and how to free one: {}",
        refused.content
    );
}

/// A full team makes room by stopping the member that has been idle on a final
/// report the longest — a place is taken back when it is needed, not on a
/// timer — and the lead is told which one.
#[tokio::test]
async fn a_full_team_stops_the_longest_finished_member_to_seat_a_new_one() {
    let dir = scratch("full-team-room");
    let reported = r#"{ text = "", calls = [ { name = "tell_parent", args = { text = "found it" } } ] }, { text = "reported" }"#;
    let app = start(tree(
        &dir,
        &format!(r#"{DELEGATE}, {{ text = "delegated" }}"#),
        &[reported; 7].join(", "),
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let member = |name: &str| agents.by_session(&format!("{}/{name}", lead.session_id()));
    run_turn(&app, "go").await.unwrap();
    until_idle(&member("scout").unwrap()).await;
    // One at a time, so each finishes before the next starts and `scout` has
    // been finished longest.
    for name in ["m1", "m2", "m3", "m4", "m5"] {
        let made = as_lead(
            &app,
            &lead,
            &format!(r#"{{"action":"delegate","name":"{name}","role":"explorer","task":"look"}}"#),
        )
        .await;
        assert!(!made.is_error, "{}", made.content);
        until_idle(&member(name).unwrap()).await;
    }
    let seated = as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"m6","role":"explorer","task":"look"}"#,
    )
    .await;
    assert!(!seated.is_error, "{}", seated.content);
    assert!(
        seated.content.contains("`scout`") && seated.content.contains("make room"),
        "the lead is told which member gave up its place: {}",
        seated.content
    );
    assert!(member("scout").is_none(), "scout was stopped");
    assert!(member("m1").is_some() && member("m6").is_some());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_stopping_member_keeps_its_name_until_its_agent_is_removed() {
    let dir = scratch("stop-recreate");
    let app = start(tree(&dir, r#"{ text = "ok" }"#, r#"{ text = "looked" }"#)).await;
    let lead = create_agent(&app).await.unwrap();
    let delegate = r#"{"action":"delegate","name":"scout","role":"explorer","task":"look around"}"#;
    assert!(!as_lead(&app, &lead, delegate).await.is_error);
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let session = format!("{}/scout", lead.session_id());
    let member = agents.by_session(&session).unwrap();
    until_idle(&member).await;
    member.begin_turn();
    let mut stopping = Box::pin(as_lead(&app, &lead, r#"{"action":"stop","name":"scout"}"#));
    tokio::select! {
        result = &mut stopping => panic!("stop finished before the member became idle: {}", result.content),
        _ = tokio::time::sleep(Duration::from_millis(1)) => {}
    }
    let duplicate = as_lead(&app, &lead, delegate).await;
    assert!(
        duplicate.is_error,
        "a member was recreated before its previous owner released it: {}",
        duplicate.content
    );
    assert_eq!(agents.by_session(&session).unwrap().id(), member.id());
    member.end_turn();
    let stopped = stopping.await;
    assert!(!stopped.is_error, "{}", stopped.content);
    assert!(agents.by_session(&session).is_none());
    let recreated = as_lead(&app, &lead, delegate).await;
    assert!(!recreated.is_error, "{}", recreated.content);
    assert_ne!(agents.by_session(&session).unwrap().id(), member.id());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_stop_timeout_keeps_the_member_owned_and_does_not_commit_stopped() {
    let dir = scratch("stop-timeout");
    let app = start(tree(
        &dir,
        r#"{ text = "ok" }"#,
        r#"{ text = "looked" }, { text = "sender ready" }, { text = "receiver ready" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    for name in ["scout", "y_sender", "z_receiver"] {
        let args = serde_json::json!({
            "action": "delegate", "name": name, "role": "explorer", "task": "look around"
        });
        let created = as_lead(&app, &lead, &args.to_string()).await;
        assert!(!created.is_error, "{}", created.content);
        let member = agents
            .by_session(&format!("{}/{name}", lead.session_id()))
            .unwrap();
        settled(&member, 1).await;
    }
    let grant = as_lead(
        &app,
        &lead,
        r#"{"action":"allow_peer","name":"y_sender","to":"z_receiver"}"#,
    )
    .await;
    assert!(!grant.is_error, "{}", grant.content);
    let member = agents
        .by_session(&format!("{}/scout", lead.session_id()))
        .unwrap();
    member.begin_turn();
    let stopped = as_lead(&app, &lead, r#"{"action":"stop"}"#).await;
    assert!(
        stopped.is_error && stopped.content.contains("scout"),
        "{}",
        stopped.content
    );
    assert!(agents.get(member.id()).is_some());
    assert!(!member
        .session()
        .events()
        .iter()
        .any(|event| matches!(event.event, SessionEvent::Stopped { .. })));
    let status = as_lead(&app, &lead, r#"{"action":"status"}"#).await;
    assert!(
        !status.is_error && status.content.contains("peer targets [z_receiver]"),
        "{}",
        status.content
    );
    member.end_turn();
    let stopped = as_lead(&app, &lead, r#"{"action":"stop"}"#).await;
    assert!(!stopped.is_error, "{}", stopped.content);
}

/// Real guard failures reach the lead even if the member calls tell_parent to
/// claim completion. Notifications disclose no attempted paths or payloads.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn refused_team_writes_notify_the_lead_once_per_turn_without_leaking_arguments() {
    let dir = scratch("refusal-report");
    write_role(
        &dir,
        "scribe",
        "---\npermission: worker\ndifficulty: simple\n---\nWrite notes.\n",
    );
    let app = start(tree(
        &dir,
        r#"{ text = "acknowledged" }"#,
        r#"{ calls = [
            { name = "write_file", args = { file_path = "private-target-one.txt", content = "secret-payload-one" } },
            { name = "write_file", args = { file_path = "private-target-two.txt", content = "secret-payload-two" } },
            { name = "tell_parent", args = { text = "claimed complete" } },
            { name = "todowrite", args = { todos = [ { content = "not in member catalog", status = "pending" } ] } }
        ] }, { text = "done" },
        { calls = [ { name = "write_file", args = { file_path = "private-target-three.txt", content = "secret-payload-three" } } ] },
        { text = "done again" }"#,
    )).await;
    assert!(app
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .get("todowrite")
        .is_some());
    let lead = create_agent(&app).await.unwrap();
    let result = as_lead(&app, &lead,
        r#"{"action":"delegate","name":"scribe","role":"scribe","task":"write notes","scope":["notes/**"]}"#
    ).await;
    assert!(!result.is_error, "{}", result.content);
    let member = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&format!("{}/scribe", lead.session_id()))
        .unwrap();
    until_idle(&member).await;
    let reports = heard_by(&app, &lead).await;
    let blocked: Vec<_> = reports
        .iter()
        .filter(|(_, text)| text.contains(": write boundary blocked work"))
        .collect();
    assert_eq!(blocked.len(), 1, "{reports:?}");
    assert!(
        reports
            .iter()
            .any(|(_, text)| text.contains("claimed complete")),
        "reports={reports:?}"
    );
    assert!(blocked[0].1.contains("not a completion report"));
    assert!(!blocked[0].1.contains("private-target"));
    assert!(!blocked[0].1.contains("secret-payload"));
    assert!(
        member.session().events().iter().any(|e| matches!(
            &e.event, SessionEvent::ToolResultLogged { is_error: true, content, .. }
            if content.contains("unknown tool `todowrite`")
        )),
        "a multi-call round must not gain tools from the lead catalog"
    );
    assert!(!dir.join("private-target-one.txt").exists());
    assert!(!dir.join("private-target-two.txt").exists());
    assert_eq!(member.session().events().iter().filter(|e| matches!(
        &e.event, SessionEvent::ToolResultLogged { is_error: true, content, .. } if content.starts_with("Refused:")
    )).count(), 2);
    let result = as_lead(
        &app,
        &lead,
        r#"{"action":"tell","name":"scribe","text":"handle the remaining work"}"#,
    )
    .await;
    assert!(!result.is_error);
    until_idle(&member).await;
    let reports = heard_by(&app, &lead).await;
    assert_eq!(
        reports
            .iter()
            .filter(|(_, text)| text.contains(": write boundary blocked work"))
            .count(),
        2,
        "{reports:?}"
    );
    assert!(!dir.join("private-target-three.txt").exists());
    assert!(
        reports.iter().any(|(_, text)| text.contains("done again")),
        "automatic alerts must not suppress normal completion reports"
    );
    as_lead(&app, &lead, r#"{"action":"stop"}"#).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn allowed_writes_and_sensitive_path_denials_do_not_emit_scope_alerts() {
    for (tag, path, allowed) in [
        ("allowed", "notes/ok.txt", true),
        ("sensitive", ".env", false),
    ] {
        let dir = scratch(tag);
        write_role(
            &dir,
            "scribe",
            "---\npermission: worker\ndifficulty: simple\n---\nWrite notes.\n",
        );
        let script = format!(
            r#"{{ calls = [ {{ name = "write_file", args = {{ file_path = "{path}", content = "private-content" }} }} ] }}, {{ text = "finished" }}"#
        );
        let app = start(tree(&dir, r#"{ text = "acknowledged" }"#, &script)).await;
        let lead = create_agent(&app).await.unwrap();
        let delegated = as_lead(&app, &lead, r#"{"action":"delegate","name":"scribe","role":"scribe","task":"write notes","scope":["notes/**"]}"#).await;
        assert!(!delegated.is_error, "{}", delegated.content);
        let member = app
            .context()
            .service::<AgentsSvc>()
            .unwrap()
            .by_session(&format!("{}/scribe", lead.session_id()))
            .unwrap();
        until_idle(&member).await;
        let reports = heard_by(&app, &lead).await;
        assert!(
            !reports
                .iter()
                .any(|(_, text)| text.contains(": write boundary blocked work")),
            "{reports:?}"
        );
        assert_eq!(dir.join(path).exists(), allowed);
        if !allowed {
            assert!(member.session().events().iter().any(|e| matches!(
                &e.event, SessionEvent::ToolResultLogged { is_error: true, content, .. } if content.contains("sensitive paths")
            )));
        }
        as_lead(&app, &lead, r#"{"action":"stop"}"#).await;
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn scope_refusals_on_person_started_member_turns_are_notes_not_lead_wakeups() {
    let dir = scratch("person-refusal");
    write_role(
        &dir,
        "scribe",
        "---\npermission: worker\ndifficulty: simple\n---\nWrite notes.\n",
    );
    let app = start(tree(&dir, r#"{ text = "acknowledged" }"#,
        r#"{ text = "ready" }, { calls = [ { name = "write_file", args = { file_path = "outside.txt", content = "private-content" } } ] }, { text = "blocked" }"#
    )).await;
    let lead = create_agent(&app).await.unwrap();
    assert!(!as_lead(&app, &lead, r#"{"action":"delegate","name":"scribe","role":"scribe","task":"stand by","scope":["notes/**"]}"#).await.is_error);
    let member = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&format!("{}/scribe", lead.session_id()))
        .unwrap();
    until_idle(&member).await;
    heard_by(&app, &lead).await;
    assert!(!lead.inbox().has_waking_input());
    member.send("write the file");
    until_idle(&member).await;
    assert!(
        !lead.inbox().has_waking_input(),
        "a person-started member turn must not automatically wake the lead"
    );
    assert!(lead.session().events().iter().any(|e| matches!(
        &e.event, SessionEvent::Injected { text, origin: InjectionOrigin::TeamNote { member }, .. }
        if member == "scribe" && text.contains(": write boundary blocked work")
    )));
    assert!(!dir.join("outside.txt").exists());
    as_lead(&app, &lead, r#"{"action":"stop"}"#).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn member_budget_closes_once_and_a_failed_followup_does_not_report_old_text() {
    let dir = scratch("request-budget");
    let app = start(tree_with(&dir, r#"{ text = "noted" }"#,
        r#"{ calls = [{ name = "read_file", args = {file_path = "missing"} }] }, { text = "only partly done" }, { fail = "offline" }"#,
        "role_request_budgets = { explorer = 1 }")).await;
    let lead = create_agent(&app).await.unwrap();
    let delegated = as_lead(
        &app,
        &lead,
        r#"{"action":"delegate","name":"scout","role":"explorer","task":"check"}"#,
    )
    .await;
    assert!(!delegated.is_error, "{}", delegated.content);
    let scout = app
        .context()
        .service::<AgentsSvc>()
        .unwrap()
        .by_session(&format!("{}/scout", lead.session_id()))
        .unwrap();
    until_idle(&scout).await;
    let meter = scout
        .ctx()
        .service::<atomcode_harness::seams::TurnRequestsSvc>()
        .unwrap();
    assert_eq!(meter.count(1), 2);
    let first = heard_by(&app, &lead).await;
    assert!(
        first
            .iter()
            .any(|(_, text)| text.contains("request budget") && text.contains("only partly done")),
        "{first:?}"
    );
    let told = as_lead(
        &app,
        &lead,
        r#"{"action":"tell","name":"scout","text":"try again"}"#,
    )
    .await;
    assert!(!told.is_error);
    until_idle(&scout).await;
    assert_eq!(meter.count(2), 1);
    let heard = heard_by(&app, &lead).await;
    let (_, report) = heard.last().unwrap();
    assert!(
        report.contains("turn 2") && report.contains("(nothing)"),
        "{report}"
    );
    assert!(!report.contains("partly done"));
}

#[path = "team_cost/replay.rs"]
mod cost_replay;

#[tokio::test]
async fn explicit_inherit_and_tool_lists_resolve_in_the_member_realm() {
    use atomcode_harness::seams::LlmSvc;

    let dir = scratch("role-options");
    write_role(&dir, "research",
        "---\npermission: explore\ndifficulty: simple\nmodel: inherit\nallowed_tools: [read_file, grep]\ndenied_tools: [grep]\nallowed_mcp_servers: []\n---\nRead the code.");
    write_role(&dir, "empty",
        "---\npermission: explore\ndifficulty: simple\nmodel: inherit\nallowed_tools: []\n---\nListen.");
    let app = start(tree(
        &dir,
        r#"{ text = "lead" }, { text = "next" }"#,
        r#"{ text = "utility" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    let lead_model = lead.ctx().service::<LlmSvc>().unwrap();
    for (role, read_allowed) in [("research", true), ("empty", false)] {
        let args =
            serde_json::json!({"action":"delegate","name":role,"role":role,"task":"inspect"});
        let result = as_lead(&app, &lead, &args.to_string()).await;
        assert!(!result.is_error, "{}", result.content);
        let member = app
            .context()
            .service::<AgentsSvc>()
            .unwrap()
            .by_session(&format!("{}/{role}", lead.session_id()))
            .unwrap();
        assert!(Arc::ptr_eq(
            &lead_model,
            &member.ctx().service::<LlmSvc>().unwrap()
        ));
        let tools = member.ctx().service::<ToolsSvc>().unwrap();
        assert_eq!(tools.get("read_file").is_some(), read_allowed);
        assert!(tools.get("grep").is_none());
        assert!(tools.get("tell_parent").is_some());
        until_idle(&member).await;
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_shell_less_member_hands_unverified_edits_to_the_lead_in_its_report() {
    let write = r#"{ calls = [{ name = "write_file", args = {file_path = "main.rs", content = "fn main() {}" } }] }"#;
    let tell = r#"{ calls = [{name = "tell_parent", args = {text = "status"} }] }"#;
    for (tag, script, budget, prompt, expected_notes, expected_reports) in [
        ("automatic", write.to_owned(), 0, "Make the edit", 1, 1),
        (
            "explicit",
            format!("{write}, {tell}"),
            0,
            "Make the edit",
            1,
            1,
        ),
        (
            "early",
            format!("{tell}, {write}"),
            0,
            "Make the edit",
            1,
            2,
        ),
        (
            "repeated",
            format!("{write}, {tell}, {tell}"),
            0,
            "Make the edit",
            1,
            2,
        ),
        ("closing", write.to_owned(), 1, "Make the edit", 1, 1),
        (
            "skip",
            write.to_owned(),
            0,
            "Make the edit; do not run tests",
            0,
            1,
        ),
    ] {
        let dir = scratch(tag);
        write_role(
            &dir,
            "scribe",
            "---\npermission: worker\ndifficulty: simple\n---\nWrite code.\n",
        );
        let mut layers = layers_with(
            &dir,
            r#"{ calls = [{ name = "team", args = {action = "delegate", name = "s", role = "scribe", task = "edit main.rs", scope = ["main.rs"]} }] }, { text = "waiting" }, {text = "ack"}, {text = "ack again"}"#,
            &format!(r#"{script}, {{text = "done"}}"#),
            &format!("role_request_budgets = {{ scribe = {budget} }}"),
        );
        let cadence = format!(
            "[[insert]]\nname = 'verify-cadence'\nconfig = {{force = true, working_dir = {root:?}}}",
            root = dir.to_string_lossy(),
        );
        layers.push(Layer::from_toml(&cadence).unwrap());
        let app = start(ConfigTree::from_layers(layers).unwrap()).await;
        let lead = create_agent(&app).await.unwrap();
        run_turn(&app, prompt).await.unwrap();
        let member = app
            .context()
            .require::<AgentsSvc>()
            .unwrap()
            .by_session(&format!("{}/s", lead.session_id()))
            .unwrap();
        until_idle(&member).await;
        while lead.inbox().has_waking_input() {
            drive(&app, &lead).await.unwrap();
        }
        let reports = peers(&lead);
        assert_eq!(reports.len(), expected_reports, "{tag}: {reports:?}");
        assert_eq!(
            reports
                .iter()
                .filter(|(_, s)| s.contains("Run the relevant check") && s.contains("main.rs"))
                .count(),
            expected_notes,
            "{tag}: {reports:?}"
        );
        assert!(dir.join("main.rs").exists(), "{tag}");
        assert_eq!(turns_ended(&member), 1, "{tag}");
        assert!(!member.session().events().iter().any(|e| matches!(&e.event, SessionEvent::Injected {text, ..} if text == atomcode_coding::discipline::NUDGE)), "{tag}");
    }
}

/// Set on the child that [`docs_mcp_server`] runs in.
const DOCS_MCP_SERVER: &str = "ATOMCODE_TEST_DOCS_MCP_SERVER";

/// A 2x1 PNG, as `look` returns it.
const PICTURE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADUlEQVR4nGP4zwAE/wEHAAH/4iOeWQAAAABJRU5ErkJggg==";

/// A stdio MCP server for the tests that need a real transport: `search_docs`
/// and `look` (a picture) are read-only, `click` does not say it is. It is this test binary run again with
/// `--exact docs_mcp_server` and [`DOCS_MCP_SERVER`] set — so it runs on every
/// platform the suite does, where the `sh` script it replaces left Windows
/// with no check of the member-query path at all. In an ordinary run the
/// variable is unset and it returns at once. Lines the test harness prints
/// around it are not JSON, and the client skips them.
#[test]
fn docs_mcp_server() {
    use std::io::{BufRead, Write};
    if std::env::var_os(DOCS_MCP_SERVER).is_none() {
        return;
    }
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let Some(id) = request.get("id").cloned() else {
            continue;
        };
        let result = match request["method"].as_str() {
            Some("initialize") => serde_json::json!({"protocolVersion":"2025-11-05",
                "capabilities":{"tools":{}},"serverInfo":{"name":"docs","version":"1"}}),
            Some("tools/list") => serde_json::json!({"tools":[{"name":"search_docs",
                "inputSchema":{"type":"object","properties":{"query":{"type":"string"}}},
                "annotations":{"readOnlyHint":true}},
                {"name":"look","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},
                {"name":"click","inputSchema":{"type":"object"}}]}),
            Some("tools/call") if request["params"]["name"] == "look" => {
                serde_json::json!({"content":[{"type":"text","text":"OCR: Submit"},
                    {"type":"image","mimeType":"image/png","data":PICTURE}]})
            }
            Some("tools/call") => {
                serde_json::json!({"content":[{"type":"text","text":"contract from docs"}]})
            }
            _ => serde_json::json!({}),
        };
        let reply = serde_json::json!({"jsonrpc":"2.0","id":id,"result":result});
        if writeln!(out, "{reply}").and_then(|()| out.flush()).is_err() {
            break;
        }
    }
    // Not back into the harness: its summary would follow on a closed pipe.
    std::process::exit(0);
}

/// The `mcpServers` entry that starts [`docs_mcp_server`].
fn docs_mcp_entry() -> serde_json::Value {
    let exe = std::env::current_exe().unwrap();
    serde_json::json!({
        "command": exe,
        "args": ["--exact", "docs_mcp_server", "--nocapture", "--test-threads", "1"],
        "env": {DOCS_MCP_SERVER: "1"},
    })
}

/// A tree whose members can query the MCP servers in `home`'s `mcp.json`.
/// `member` is the script a member's model follows.
fn mcp_team_tree(
    dir: &Path,
    home: &Path,
    sessions: &Path,
    member: &str,
    resume: bool,
) -> ConfigTree {
    let mut layers = layers_with(dir, r#"{ text = "ok" }"#, member, "");
    let settings = format!(
        "[[patch]]\nid='product-dirs'\nconfig={{user={home:?}}}\n[[patch]]\nid='mcp'\ndisabled=false\nconfig={{project_root={dir:?}}}\n[[insert]]\nname='tool-output-artifact'\nconfig={{dir={artifacts:?}}}\n[[patch]]\nid='session-persistence-jsonl'\ndisabled=false\nconfig={{root={sessions:?}, project_root={dir:?}}}\n[[patch]]\nid='session'\nconfig={{id='lead', resume={resume}}}",
        artifacts = dir.join("artifacts")
    );
    layers.push(Layer::from_toml(&settings).unwrap());
    ConfigTree::from_layers(layers).unwrap()
}

/// `allowed_mcp_servers` grants nothing by itself. A role that names a server
/// and still gets none of its tools has the reason said to the lead when it
/// delegates, for each of the ways that happens; one that gets all it was
/// granted, or that turned MCP off, has nothing said (#1931).
#[tokio::test]
async fn a_role_that_gets_no_mcp_tools_is_told_why() {
    use serde_json::json;
    let dir = scratch("team-mcp-withheld");
    let home = scratch("team-mcp-withheld-user");
    let sessions = scratch("team-mcp-withheld-sessions");
    let mut docs = docs_mcp_entry();
    docs["teamReadOnlyTools"] = json!({
        "granted": ["search_docs", "look"],
        "clicker": ["search_docs", "click", "missing"],
        "silent": ["search_docs"],
    });
    let config = json!({"mcpServers":{"docs":docs}}).to_string();
    std::fs::write(home.join("mcp.json"), config).unwrap();
    for (role, lists) in [
        ("granted", "allowed_mcp_servers: [docs]"),
        ("clicker", "allowed_mcp_servers: [docs]"),
        ("ungranted", "allowed_mcp_servers: [docs]"),
        ("elsewhere", "allowed_mcp_servers: [desktop]"),
        ("silent", "allowed_mcp_servers: []"),
        (
            "listed",
            "tools: read_file, mcp__docs__click\nallowed_mcp_servers: [docs]",
        ),
        ("strict", "tools: read_file, mcp__docs__click"),
    ] {
        write_role(
            &dir,
            role,
            &format!("---\npermission: explore\ndifficulty: simple\n{lists}\n---\nLook."),
        );
    }
    let app = start(mcp_team_tree(
        &dir,
        &home,
        &sessions,
        r#"{ text = "done" }"#,
        false,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let delegate = |role: &str| {
        let args = json!({"action":"delegate","name":role,"role":role,"task":"look"}).to_string();
        let (app, lead) = (&app, &lead);
        async move { as_lead(app, lead, &args).await }
    };
    for quiet in ["granted", "silent"] {
        let said = delegate(quiet).await;
        assert!(!said.is_error, "{quiet}: {}", said.content);
        assert!(
            !said.content.contains("not available"),
            "{quiet}: {}",
            said.content
        );
    }
    for (role, reasons) in [
        (
            "clicker",
            &["`click` read-only (readOnlyHint)", "no tool `missing`"][..],
        ),
        ("ungranted", &["\"teamReadOnlyTools\": {\"ungranted\""][..]),
        ("elsewhere", &["`desktop` is not connected"][..]),
        ("listed", &["teamReadOnlyTools"][..]),
    ] {
        let said = delegate(role).await;
        assert!(!said.is_error, "{role}: {}", said.content);
        for reason in reasons {
            assert!(said.content.contains(reason), "{role}: {}", said.content);
        }
        assert!(
            said.content.contains("Tell the user"),
            "{role}: {}",
            said.content
        );
    }
    let refused = delegate("strict").await;
    assert!(
        refused.is_error && refused.content.contains("teamReadOnlyTools"),
        "{}",
        refused.content
    );
}

/// The other half missing: `mcp.json` grants tools, and no role's file takes
/// them up. That too is said when delegating. A grant to a name that is no role
/// here may be meant for another project, unless the name is a permission's.
#[tokio::test]
async fn a_grant_no_role_takes_up_is_told() {
    use serde_json::json;
    let dir = scratch("team-mcp-unselected");
    let home = scratch("team-mcp-unselected-user");
    let sessions = scratch("team-mcp-unselected-sessions");
    let role = |id: &str, lists: &str| {
        let text = format!("---\npermission: explore\ndifficulty: simple\n{lists}---\nLook.");
        write_role(&dir, id, &text);
    };
    role("unselected", "");
    role("off", "allowed_mcp_servers: []\n");
    role("single", "tools: read_file, mcp__docs__search_docs\n");
    role("plain", "");
    role("typo", "allowed_mcp_servers: [docs]\n");
    let tree = |grants: serde_json::Value, sessions: &Path| {
        let mut docs = docs_mcp_entry();
        docs["teamReadOnlyTools"] = grants;
        let config = json!({"mcpServers":{"docs":docs}}).to_string();
        std::fs::write(home.join("mcp.json"), config).unwrap();
        mcp_team_tree(&dir, &home, sessions, r#"{ text = "done" }"#, false)
    };
    let grants = json!({
        "unselected": ["search_docs"],
        "off": ["search_docs"],
        "single": ["search_docs", "look"],
        "tpyo": ["search_docs"],
        "elsewhere": ["search_docs"],
    });
    let app = start(tree(grants, &sessions)).await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let delegate = |role: &str| {
        let args = json!({"action":"delegate","name":role,"role":role,"task":"look"}).to_string();
        let (app, lead) = (&app, &lead);
        async move { as_lead(app, lead, &args).await }
    };
    for (role, reason) in [
        ("unselected", "`allowed_mcp_servers: [docs]`"),
        ("typo", "`tpyo`"),
    ] {
        let said = delegate(role).await;
        assert!(!said.is_error, "{role}: {}", said.content);
        assert!(said.content.contains(reason), "{role}: {}", said.content);
    }
    for quiet in ["off", "single", "plain"] {
        let said = delegate(quiet).await;
        assert!(!said.is_error, "{quiet}: {}", said.content);
        assert!(
            !said.content.contains("not available"),
            "{quiet}: {}",
            said.content
        );
    }
    let unknown = delegate("elsewhere").await;
    assert!(
        unknown.is_error && unknown.content.contains("`agents/elsewhere.md`"),
        "{}",
        unknown.content
    );
    drop(app);

    let sessions = scratch("team-mcp-permission-sessions");
    let app = start(tree(json!({"worker": ["search_docs"]}), &sessions)).await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let args = r#"{"action":"delegate","name":"plain","role":"plain","task":"look"}"#;
    let said = as_lead(&app, &lead, args).await;
    assert!(
        !said.is_error && said.content.contains("a permission and not a role"),
        "{}",
        said.content
    );
}

/// A server is configured under any name, and its tools are published under
/// names a provider accepts. A role file may use the configured one: to list a
/// tool, to deny one, and in what the lead is told about it (#1931).
#[tokio::test]
async fn a_role_file_names_a_tool_by_its_configured_server() {
    use serde_json::json;
    let server = "自助数据模板查询";
    let published = |tool: &str| atomcode_capabilities::mcp::mcp_tool_full_name(server, tool);
    let dir = scratch("team-mcp-named");
    let home = scratch("team-mcp-named-user");
    let sessions = scratch("team-mcp-named-sessions");
    let mut docs = docs_mcp_entry();
    docs["teamReadOnlyTools"] = json!({
        "listed": ["search_docs", "look"],
        "denied": ["search_docs", "look"],
    });
    let config = json!({"mcpServers":{server:docs}}).to_string();
    std::fs::write(home.join("mcp.json"), config).unwrap();
    for (role, lists) in [
        (
            "listed",
            format!("tools: read_file, mcp__{server}__search_docs"),
        ),
        (
            "denied",
            format!("allowed_mcp_servers: [{server}]\ndenied_tools: [mcp__{server}__look]"),
        ),
        ("ungranted", format!("tools: mcp__{server}__search_docs")),
    ] {
        let text = format!("---\npermission: explore\ndifficulty: simple\n{lists}\n---\nLook.");
        write_role(&dir, role, &text);
    }
    let member = format!(
        r#"{{ text = "", calls = [{{name = "{}", args = {{query = "contract"}}}}]}}, {{ text = "seen" }}"#,
        published("search_docs")
    );
    let app = start(mcp_team_tree(&dir, &home, &sessions, &member, false)).await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    for role in ["listed", "denied"] {
        let args = json!({"action":"delegate","name":role,"role":role,"task":"look"}).to_string();
        let said = as_lead(&app, &lead, &args).await;
        assert!(!said.is_error, "{role}: {}", said.content);
        let member = agents.by_session(&format!("lead/{role}")).unwrap();
        until_idle(&member).await;
        let tools = member.ctx().service::<ToolsSvc>().unwrap();
        assert!(tools.get(&published("search_docs")).is_some(), "{role}");
        assert!(tools.get(&published("look")).is_none(), "{role}");
    }
    // The members share one script, so only the first of them makes the call.
    let listed = agents.by_session("lead/listed").unwrap();
    assert!(listed.session().events().iter().any(|e| matches!(
        &e.event,
        SessionEvent::ToolResultLogged { content, is_error: false, .. }
            if content.contains("contract from docs")
    )));
    let args = r#"{"action":"delegate","name":"ungranted","role":"ungranted","task":"look"}"#;
    let refused = as_lead(&app, &lead, args).await;
    let written = format!("cannot use query `mcp__{server}__search_docs`");
    assert!(
        refused.is_error
            && refused.content.contains(&written)
            && refused.content.contains("teamReadOnlyTools"),
        "{}",
        refused.content
    );
}

/// A read-only query may answer with a picture: the member sees it, and the
/// lead's evidence names the picture without carrying its data (#1931).
#[tokio::test]
async fn a_member_query_may_return_a_picture() {
    use serde_json::json;
    let dir = scratch("team-picture");
    let home = scratch("team-picture-user");
    let sessions = scratch("team-picture-sessions");
    let mut docs = docs_mcp_entry();
    docs["teamReadOnlyTools"] = json!({"watcher":["look"]});
    let config = json!({"mcpServers":{"docs":docs}}).to_string();
    std::fs::write(home.join("mcp.json"), config).unwrap();
    write_role(
        &dir,
        "watcher",
        "---\npermission: explore\ndifficulty: simple\nallowed_mcp_servers: [docs]\n---\nWatch.",
    );
    let member =
        r#"{ text = "", calls = [{name = "mcp__docs__look", args = {}}]}, { text = "seen" }"#;
    let app = start(mcp_team_tree(&dir, &home, &sessions, member, false)).await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let args = r#"{"action":"delegate","name":"eye","role":"watcher","task":"look"}"#;
    let delegated = as_lead(&app, &lead, args).await;
    assert!(!delegated.is_error, "{}", delegated.content);
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let eye = agents.by_session("lead/eye").unwrap();
    until_idle(&eye).await;
    let (content, images) = eye
        .session()
        .events()
        .into_iter()
        .find_map(|e| match e.event {
            SessionEvent::ToolResultLogged {
                content,
                is_error: false,
                images,
                ..
            } => Some((content, images)),
            _ => None,
        })
        .expect("the query succeeded");
    assert!(content.contains("OCR: Submit"), "{content}");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].data, PICTURE);
    let reference = content
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("Team evidence "))
        .unwrap();
    let args = json!({"action":"evidence","name":"eye","reference":reference}).to_string();
    let evidence = as_lead(&app, &lead, &args).await;
    assert!(!evidence.is_error, "{}", evidence.content);
    assert!(!evidence.content.contains(PICTURE));
    let record: serde_json::Value = serde_json::from_str(&evidence.content).unwrap();
    assert_eq!(record["images"][0]["media_type"], "image/png");
    assert_eq!(
        record["images"][0]["base64_sha256"],
        atomcode_capabilities::tools::ArtifactStore::input_id(PICTURE.as_bytes())
    );
}

/// A real MCP transport and member turn. The lead can reopen an immutable
/// result from a fresh runtime without sending the original query again.
#[tokio::test]
async fn team_query_evidence_survives_resume() {
    use serde_json::json;
    let dir = scratch("team-evidence");
    let home = scratch("team-evidence-user");
    let sessions = scratch("team-evidence-sessions");
    let mut docs = docs_mcp_entry();
    docs["teamReadOnlyTools"] = json!({"research":["search_docs"]});
    let config = json!({"mcpServers":{"docs":docs}});
    std::fs::write(home.join("mcp.json"), config.to_string()).unwrap();
    let role = "---\npermission: explore\ndifficulty: simple\ntools: mcp__docs__search_docs\n---\nLook up the contract.";
    write_role(&dir, "research",
        "---\npermission: explore\ndifficulty: simple\nallowed_tools: []\nallowed_mcp_servers: [docs]\n---\nLook up the contract.");
    write_role(&dir, "other", role);
    let member = r#"{ text = "checking", calls = [{name = "mcp__docs__search_docs", args = {query = "contract"}}]}, { text = "query complete" }"#;
    let build = |resume: bool| mcp_team_tree(&dir, &home, &sessions, member, resume);
    let reference = {
        let app = start(build(false)).await;
        let lead = create_agent(&app).await.unwrap();
        run_turn(&app, "research").await.unwrap();
        let denied = as_lead(
            &app,
            &lead,
            r#"{"action":"delegate","name":"other","role":"other","task":"query"}"#,
        )
        .await;
        assert!(
            denied.is_error && denied.content.contains("teamReadOnlyTools"),
            "{}",
            denied.content
        );
        let delegated = as_lead(
            &app,
            &lead,
            r#"{"action":"delegate","name":"scout","role":"research","task":"query"}"#,
        )
        .await;
        assert!(!delegated.is_error, "{}", delegated.content);
        let member = app
            .context()
            .service::<AgentsSvc>()
            .unwrap()
            .by_session("lead/scout")
            .unwrap();
        until_idle(&member).await;
        let result = member
            .session()
            .events()
            .into_iter()
            .find_map(|e| match e.event {
                SessionEvent::ToolResultLogged {
                    content,
                    is_error: false,
                    ..
                } if content.contains("contract from docs") => Some(content),
                _ => None,
            })
            .expect("member received the real query result");
        assert!(!peers(&lead)
            .iter()
            .any(|(_, text)| text.contains("contract from docs")));
        let name = "mcp__docs__search_docs";
        let held = member
            .ctx()
            .service::<ToolsSvc>()
            .unwrap()
            .get(name)
            .unwrap();
        app.context().service::<ToolsSvc>().unwrap().turn_off(name);
        let denied = held
            .execute(
                r#"{"query":"after withdrawal"}"#,
                &ToolContext {
                    working_dir: dir.clone(),
                    cancel: Default::default(),
                    progress: ProgressSink::noop(),
                    requester: None,
                },
            )
            .await;
        assert!(
            denied.is_error && denied.content.contains("unavailable"),
            "{}",
            denied.content
        );
        result
            .lines()
            .next()
            .unwrap()
            .strip_prefix("Team evidence ")
            .unwrap()
            .to_owned()
    };
    let mut revoked = config;
    revoked["mcpServers"]["docs"]["teamReadOnlyTools"] = json!({});
    std::fs::write(home.join("mcp.json"), revoked.to_string()).unwrap();
    let app = start(build(true)).await;
    let lead = create_agent(&app).await.unwrap();
    assert!(lead.seed_len() > 0);
    assert!(lead.session().events().iter().any(|e| matches!(&e.event,
        SessionEvent::Injected { origin: InjectionOrigin::TeamNote { member }, text, .. }
            if member == "scout" && text.contains(&reference) && !text.contains("contract from docs"))),
        "the lead retains a reference without receiving the query result");
    let evidence =
        |member: &str| json!({"action":"evidence","name":member,"reference":reference}).to_string();
    assert!(as_lead(&app, &lead, &evidence("other")).await.is_error);
    let forged = app
        .context()
        .service::<atomcode_harness::seams::OutputArtifactsSvc>()
        .unwrap()
        .team_evidence("lead", "scout")
        .put_input(b"unissued record")
        .unwrap();
    assert!(
        as_lead(
            &app,
            &lead,
            &json!({"action":"evidence","name":"scout","reference":forged}).to_string()
        )
        .await
        .is_error
    );
    let result = as_lead(&app, &lead, &evidence("scout")).await;
    assert!(!result.is_error, "{}", result.content);
    let record: serde_json::Value = serde_json::from_str(&result.content).unwrap();
    assert_eq!(record["arguments"]["query"], "contract");
    assert_eq!(record["content"], "contract from docs");
    assert_eq!(record["is_error"], false);
}

/// What one agent read is not what another knows: a lead that read a file
/// does not let a member that never opened it replace it.
#[tokio::test]
async fn a_member_cannot_overwrite_a_file_only_its_lead_read() {
    let dir = scratch("member-write-guard");
    std::fs::write(dir.join("notes.md"), "earlier work\n").unwrap();
    write_role(
        &dir,
        "scribe",
        "---\npermission: worker\ndifficulty: simple\ntools: read_file, write_file\n---\nYou write notes.\n",
    );
    let app = start(tree(
        &dir,
        r#"{ text = "", calls = [ { name = "read_file", args = { file_path = "notes.md" } } ] }, { text = "delegating", calls = [ { name = "team", args = { action = "delegate", name = "scribe", role = "scribe", scope = ["notes.md"], task = "write the notes" } } ] }, { text = "delegated" }"#,
        r#"{ text = "", calls = [ { name = "write_file", args = { file_path = "notes.md", content = "replaced\n" } } ] }, { text = "tried" }"#,
    ))
    .await;
    let lead = create_agent(&app).await.unwrap();
    run_turn(&app, "go").await.unwrap();
    let agents = app.context().service::<AgentsSvc>().unwrap();
    let scribe = agents
        .by_session(&format!("{}/scribe", lead.session_id()))
        .expect("the member exists");
    until_idle(&scribe).await;
    let refused = scribe.session().events().into_iter().any(|e| {
        matches!(e.event, SessionEvent::ToolResultLogged { is_error: true, ref content, .. }
            if content.contains("has not read it"))
    });
    assert!(refused, "the member's own log decides");
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.md")).unwrap(),
        "earlier work\n"
    );
}
