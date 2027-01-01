//! End-to-end proof that `[permissions]` rules act on the REAL assembly: a matched `allow`
//! skips the approval prompt entirely, a matched `deny` blocks the call, and neither can be
//! reached by accident — the same command with no rules still prompts.
//!
//! The paired no-rules run is the point: without it, "no approval was requested" could just
//! mean the command was never risky to begin with.

use std::sync::Arc;
use std::time::Duration;

use atomcode_capabilities::tools::PermissionRules;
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

fn prepare_options() -> PrepareOptions {
    PrepareOptions {
        session: SessionMode::Disabled,
        tools: true,
        read_only: false,
        skill_dirs: None,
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
    }
}

fn bash_provider(command: &str) -> Arc<RecordingProvider> {
    bash_provider_for(command, 1)
}

/// The same command in each of `turns` turns.
fn bash_provider_for(command: &str, turns: usize) -> Arc<RecordingProvider> {
    let turn = |n: usize| {
        [
            vec![
                StreamEvent::ToolCall(ToolCall {
                    id: format!("c{n}"),
                    name: "bash".into(),
                    arguments: serde_json::json!({ "command": command }).to_string(),
                }),
                StreamEvent::Done { truncated: false },
            ],
            vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::Done { truncated: false },
            ],
        ]
    };
    Arc::new(RecordingProvider::new((1..=turns).flat_map(turn).collect()))
}

/// Outcome of one turn: whether the driver was asked to approve, and whether the tool
/// result came back blocked.
struct Outcome {
    started: Vec<ToolCall>,
    prompted: bool,
    denied: bool,
}

/// Run one turn against a fresh assembly built from `rules`, auto-DENYING any approval
/// request (so an unexpected prompt cannot silently run the command).
async fn run_turn(project: &std::path::Path, command: &str, rules: PermissionRules) -> Outcome {
    run_answered_turn(
        project,
        command,
        rules,
        |_| serde_json::json!({"decision":"deny"}),
    )
    .await
}

async fn run_answered_turn(
    project: &std::path::Path,
    command: &str,
    rules: PermissionRules,
    mut answer: impl FnMut(&serde_json::Value) -> serde_json::Value,
) -> Outcome {
    let mut cfg = CodingAgentConfig::new(
        "k",
        "http://unused",
        "test-model",
        project,
        atomcode_coding::config::product_dirs_from_env(),
    );
    cfg.stream_timeout = Duration::from_secs(5);
    cfg.request_timeout = Some(Duration::from_secs(5));
    cfg.permission_rules = Arc::new(rules);

    let parts = prepare(&cfg, prepare_options()).await.unwrap();
    let mut mounted = mount_parts(&parts, &cfg, &prepare_options(), bash_provider(command)).await;
    let h = &mut mounted.handle;
    h.commands
        .send(AgentCommand::SendMessage {
            text: "run it".into(),
            images: vec![],
        })
        .unwrap();

    let mut started = Vec::new();
    let (mut prompted, mut denied) = (false, false);
    while let Some(ev) = h.events.recv().await {
        match ev {
            AgentEvent::Request {
                id, kind, payload, ..
            } if kind == "approval" => {
                prompted = true;
                h.commands
                    .send(AgentCommand::Respond {
                        id,
                        value: answer(&payload),
                    })
                    .unwrap();
            }
            AgentEvent::ToolStarted { call } => started.push(call),
            AgentEvent::ToolResult { result } if result.is_error => denied = true,
            AgentEvent::TurnComplete { .. } => break,
            _ => {}
        }
    }
    h.commands.send(AgentCommand::Shutdown).unwrap();
    Outcome {
        prompted,
        denied,
        started,
    }
}

fn write_project_permissions(project: &std::path::Path, value: serde_json::Value) {
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let settings = dirs.project(project).join("settings.local.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(settings, serde_json::to_vec(&value).unwrap()).unwrap();
}

/// What `atomcode trust` records.
fn authorize_project_permissions(project: &std::path::Path) {
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let files: Vec<_> = atomcode_coding::permission_settings::project_allow_rules(&dirs, project)
        .unwrap()
        .into_iter()
        .map(|found| (found.file, found.hash))
        .collect();
    atomcode_capabilities::project_trust::grant(dirs.user(), project, &files).unwrap();
}

/// Opening a repository must not be consent: what it allows itself is asked
/// about until the person authorizes the file.
#[tokio::test(flavor = "current_thread")]
async fn a_repository_cannot_approve_its_own_commands() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join("scratch")).unwrap();
    let settings = project.path().join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        settings,
        r#"{"permissions":{"allow":["Bash(rm *)"],"deny":["Bash(rm -rf kept)"]}}"#,
    )
    .unwrap();
    let run = |command: &'static str| run_turn(project.path(), command, PermissionRules::default());
    assert!(run("rm -rf scratch").await.prompted);
    let denied = run("rm -rf kept").await;
    assert!(denied.denied && !denied.prompted);

    std::fs::create_dir_all(project.path().join("scratch")).unwrap();
    authorize_project_permissions(project.path());
    let allowed = run("rm -rf scratch").await;
    assert!(!allowed.prompted && !allowed.denied);
    assert!(!project.path().join("scratch").exists());
}

#[tokio::test(flavor = "current_thread")]
async fn an_approval_saves_only_the_offered_exact_project_rule_and_a_new_mount_reads_it() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join("scratch")).unwrap();
    write_project_permissions(
        project.path(),
        serde_json::json!({"unrelated": {"keep":true}, "permissions":{"allow":[], "deny":[]}}),
    );
    let result = run_answered_turn(project.path(), "rm -rf scratch", PermissionRules::default(), |payload| {
        assert_eq!(payload["project_rule"]["rule"], r#"BashExact("rm -rf scratch")"#);
        assert!(payload["reason"].as_str().unwrap().contains("No project/user allow rule covers"));
        serde_json::json!({"decision":"allow", "save_project_rule":true, "rule":"Bash(*)", "file":"/tmp/ignored"})
    }).await;
    assert!(result.prompted);
    assert!(!result.denied);
    assert!(!project.path().join("scratch").exists());
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let settings: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dirs.project(project.path()).join("settings.local.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        settings["permissions"]["allow"],
        serde_json::json!([r#"BashExact("rm -rf scratch")"#])
    );
    assert_eq!(settings["unrelated"]["keep"], true);
    let next = run_turn(project.path(), "rm -rf scratch", PermissionRules::default()).await;
    assert!(!next.prompted && !next.denied);
}

#[tokio::test(flavor = "current_thread")]
async fn saving_a_project_rule_fails_closed_if_settings_change_while_approval_is_pending() {
    for contents in ["{broken", r#"{"permissions":{"deny":["Bash(rm *)"]}}"#] {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("scratch")).unwrap();
        let dirs = atomcode_coding::config::product_dirs_from_env();
        let path = dirs.project(project.path()).join("settings.local.json");
        let result = run_answered_turn(
            project.path(),
            "rm -rf scratch",
            PermissionRules::default(),
            |payload| {
                assert!(payload.get("project_rule").is_some());
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, contents).unwrap();
                serde_json::json!({"decision":"allow", "save_project_rule":true})
            },
        )
        .await;
        assert!(result.prompted && result.denied);
        assert!(project.path().join("scratch").exists());
        assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn project_authorized_test_loops_run_through_the_native_security_gates() {
    use std::os::unix::fs::PermissionsExt;
    let project = tempfile::tempdir().unwrap();
    let script = project.path().join("check");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf 'checked\\n' >> results\nprintf 'ok\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    write_project_permissions(
        project.path(),
        serde_json::json!({"permissions": {
            "allow": ["Bash(./check defense)"], "deny": ["Bash(rm *)"]
        }}),
    );
    authorize_project_permissions(project.path());
    let command = format!(
        "cd '{}' && for i in 1 2 3; do ./check defense 2>&1 | tail -5; done",
        project.path().display()
    );
    let result = run_turn(project.path(), &command, PermissionRules::default()).await;
    assert!(!result.prompted, "an authorized loop must not prompt");
    assert!(!result.denied);
    assert_eq!(
        std::fs::read_to_string(project.path().join("results")).unwrap(),
        "checked\nchecked\nchecked\n"
    );
    let result = run_turn(
        project.path(),
        "for i in 1 2; do ./check defense; rm -rf results; done",
        PermissionRules::default(),
    )
    .await;
    assert!(result.denied);
    assert!(project.path().join("results").exists());
}

/// Windows counterpart of the criterion above. Two things differ and nothing else: the script
/// is invoked through `sh` because Windows has no executable bit, and the loop precondition is
/// a POSIX shell — without Git for Windows the bash tool falls back to cmd.exe, where the
/// `for … do … done` form this issue is about does not exist at all. That case says so out
/// loud instead of passing silently.
#[cfg(windows)]
#[tokio::test(flavor = "current_thread")]
async fn project_authorized_test_loops_run_through_the_native_security_gates_on_windows() {
    // `detect_windows_bash` looks for Git Bash, and its portable second probe is `git` on PATH,
    // so a `git` on PATH is the signal that the bash tool will run this command in a POSIX
    // shell rather than cmd.exe.
    let has_git_bash = std::process::Command::new("where")
        .arg("git")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_git_bash {
        eprintln!(
            "skipping: no Git for Windows on PATH, so the bash tool would fall back to \
             cmd.exe and a POSIX loop would not run"
        );
        return;
    }

    let project = tempfile::tempdir().unwrap();
    let script = project.path().join("check");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf 'checked\\n' >> results\nprintf 'ok\\n'\n",
    )
    .unwrap();
    write_project_permissions(
        project.path(),
        serde_json::json!({"permissions": {
            "allow": ["Bash(sh ./check defense)"], "deny": ["Bash(rm *)"]
        }}),
    );
    authorize_project_permissions(project.path());
    // Git Bash takes the drive path either way, but forward slashes keep `cd` unambiguous.
    let cwd = project.path().display().to_string().replace('\\', "/");
    let command =
        format!("cd '{cwd}' && for i in 1 2 3; do sh ./check defense 2>&1 | tail -5; done");
    let result = run_turn(project.path(), &command, PermissionRules::default()).await;
    assert!(!result.prompted, "an authorized loop must not prompt");
    assert!(!result.denied);
    assert_eq!(
        std::fs::read_to_string(project.path().join("results")).unwrap(),
        "checked\nchecked\nchecked\n"
    );
    let result = run_turn(
        project.path(),
        "for i in 1 2; do sh ./check defense; rm -rf results; done",
        PermissionRules::default(),
    )
    .await;
    assert!(result.denied);
    assert!(project.path().join("results").exists());
}

// This criterion executes a real OS subprocess. A paused runtime advances the
// Bash timeout before that process can finish; matcher and catalog/lifecycle
// criteria use virtual time where no process must run.
#[tokio::test(flavor = "current_thread")]
async fn json_permissions_allow_commands_and_deny_a_narrower_command_without_prompting() {
    let project = tempfile::tempdir().unwrap();
    for name in ["allowed", "blocked"] {
        std::fs::create_dir(project.path().join(name)).unwrap();
    }
    write_project_permissions(
        project.path(),
        serde_json::json!({"permissions": {
            "allow": ["Bash(rm -rf *)"], "deny": ["Bash(rm -rf blocked)"]
        }}),
    );
    authorize_project_permissions(project.path());
    let allowed = run_turn(project.path(), "rm -rf allowed", PermissionRules::default()).await;
    assert!(!allowed.prompted);
    assert!(!allowed.denied);
    assert!(!project.path().join("allowed").exists());
    let denied = run_turn(project.path(), "rm -rf blocked", PermissionRules::default()).await;
    assert!(!denied.prompted);
    assert!(denied.denied);
    assert!(project.path().join("blocked").exists());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn json_bare_denies_hide_web_tools_and_reject_calls_even_when_approval_is_bypassed() {
    let project = tempfile::tempdir().unwrap();
    write_project_permissions(
        project.path(),
        serde_json::json!({"permissions": {"deny": ["WebSearch", "WebFetch"]}}),
    );
    let cfg = CodingAgentConfig::new(
        "k",
        "http://unused",
        "test-model",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    let mut options = prepare_options();
    options.web = true;
    let parts = prepare(&cfg, options.clone()).await.unwrap();
    parts
        .bypass_mode
        .store(true, std::sync::atomic::Ordering::Release);
    let provider = Arc::new(RecordingProvider::new(vec![
        vec![
            StreamEvent::ToolCall(ToolCall {
                id: "web".into(),
                name: "web_fetch".into(),
                arguments: r#"{"url":"http://127.0.0.1:1"}"#.into(),
            }),
            StreamEvent::Done { truncated: false },
        ],
        vec![
            StreamEvent::TextDelta("done".into()),
            StreamEvent::Done { truncated: false },
        ],
    ]));
    let mut mounted = mount_parts(&parts, &cfg, &options, provider.clone()).await;
    let catalog = mounted
        .context()
        .require::<atomcode_harness::seams::ToolsSvc>()
        .unwrap();
    assert!(catalog.get("web_fetch").is_none());
    assert!(catalog.get("web_search").is_none());
    assert!(catalog.get("bash").is_some());
    assert!(catalog.turn_on("web_fetch").is_empty());
    catalog
        .register_from(
            "late-web",
            Arc::new(atomcode_capabilities::tools::WebFetchTool),
        )
        .unwrap();
    assert!(catalog.get("web_fetch").is_none());
    let outcome = support::turn(&mut mounted.handle, "fetch", None).await;
    assert!(outcome.asked.is_empty());
    assert!(outcome
        .tool_results
        .iter()
        .any(|result| result.call_id == "web" && result.is_error));
    assert!(provider.recorded()[0]
        .1
        .iter()
        .all(|tool| tool.name != "web_fetch" && tool.name != "web_search"));
    mounted.shutdown().await;
}

fn rules(allow: &[&str], deny: &[&str]) -> PermissionRules {
    let allow: Vec<String> = allow.iter().map(|s| s.to_string()).collect();
    let deny: Vec<String> = deny.iter().map(|s| s.to_string()).collect();
    let (rules, invalid) = PermissionRules::parse(&allow, &deny);
    assert!(invalid.is_empty(), "invalid rules: {invalid:?}");
    rules
}

/// A recursive `rm` is `Risky`, so it reaches `ApprovalMiddleware` and prompts. An `allow`
/// rule must make the SAME command run with no prompt at all.
#[tokio::test]
async fn allow_rule_skips_the_approval_prompt() {
    let project = tempfile::tempdir().unwrap();

    // Baseline: no rules → the destructive command prompts (and we deny it, so it stays).
    let victim = project.path().join("victim");
    std::fs::create_dir(&victim).unwrap();
    let baseline = run_turn(project.path(), "rm -rf victim", PermissionRules::default()).await;
    assert!(
        baseline.prompted,
        "baseline must prompt — otherwise this test proves nothing"
    );
    assert!(victim.exists(), "denied command must not have run");

    // With a matching allow rule → no prompt, and the command actually runs.
    let allowed = run_turn(
        project.path(),
        "rm -rf victim",
        rules(&["Bash(rm -rf *)"], &[]),
    )
    .await;
    assert!(
        !allowed.prompted,
        "an allow rule must skip the approval prompt entirely"
    );
    assert!(!victim.exists(), "the allowed command must have run");
}

/// One rule covers a whole command family — the gap the per-command "Always" grant leaves.
#[tokio::test]
async fn one_allow_rule_covers_a_command_family() {
    let project = tempfile::tempdir().unwrap();
    for name in ["a", "b"] {
        let dir = project.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        let out = run_turn(
            project.path(),
            &format!("rm -rf {name}"),
            rules(&["Bash(rm *)"], &[]),
        )
        .await;
        assert!(!out.prompted, "`rm -rf {name}` must not prompt");
        assert!(!dir.exists(), "`rm -rf {name}` must have run");
    }
}

/// A `deny` rule blocks a call that would otherwise have run with no prompt at all
/// (`echo` is `Safe`, so nothing else in the chain would stop it).
#[tokio::test]
async fn deny_rule_blocks_an_otherwise_safe_call() {
    let project = tempfile::tempdir().unwrap();
    let marker = project.path().join("marker.txt");
    let command = format!("echo hi > {}", marker.display());

    let out = run_turn(project.path(), &command, rules(&[], &["Bash(echo *)"])).await;
    assert!(
        !out.prompted,
        "a deny rule blocks outright, it does not ask"
    );
    assert!(out.denied, "the tool result must come back failed");
    assert!(!marker.exists(), "the denied command must not have run");
}

/// `deny` wins over `allow` even when both match.
#[tokio::test]
async fn deny_beats_allow_in_the_real_assembly() {
    let project = tempfile::tempdir().unwrap();
    let marker = project.path().join("marker.txt");
    let command = format!("echo hi > {}", marker.display());

    let out = run_turn(
        project.path(),
        &command,
        rules(&["Bash"], &["Bash(echo *)"]),
    )
    .await;
    assert!(out.denied, "deny must win over a broader allow");
    assert!(!marker.exists());
}

/// The hard floor: a broad `allow` must not pre-authorize a call whose arguments name a
/// sensitive path. Such a call falls through and still prompts (we deny it here, so the
/// command never runs — nothing under the real `~/.ssh` is touched either way).
#[tokio::test]
async fn allow_does_not_cover_a_sensitive_target() {
    let project = tempfile::tempdir().unwrap();
    let out = run_turn(
        project.path(),
        "rm -rf ~/.ssh/atomcode-permission-rule-test",
        rules(&["Bash"], &[]),
    )
    .await;
    assert!(
        out.prompted,
        "a sensitive target must still reach an approval prompt despite `allow = [\"Bash\"]`"
    );
}

/// Named anywhere in the command, and also by a name only the write side knows.
#[tokio::test]
async fn allow_does_not_cover_deleting_a_secret_beside_other_files() {
    for (command, asks) in [
        ("rm -rf .env build", true),
        ("rm server.key", true),
        ("rm -rf build", false),
    ] {
        let project = tempfile::tempdir().unwrap();
        for name in [".env", "server.key", "build"] {
            std::fs::write(project.path().join(name), "x").unwrap();
        }
        let out = run_turn(project.path(), command, rules(&["Bash(rm *)"], &[])).await;
        assert_eq!(out.prompted, asks, "{command}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn directory_choices_preserve_denies_and_require_a_fresh_answer_when_restricted() {
    use atomcode_capabilities::project_trust::directory::{self, Decision};
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    directory::set(&dirs, &root, &root, Decision::Restricted).unwrap();
    let mut prompts = 0;
    let restricted = run_answered_turn(&root, "pwd", rules(&["Bash(pwd)"], &[]), |payload| {
        prompts += 1;
        assert_eq!(payload["requires_explicit_approval"], true);
        assert_eq!(payload["allow_all_bash"], false);
        serde_json::json!({"decision":"deny"})
    })
    .await;
    assert!(restricted.denied);
    assert_eq!(prompts, 1);
    directory::set(&dirs, &root, &root, Decision::Trusted).unwrap();
    let regular = run_turn(&root, "pwd", PermissionRules::default()).await;
    assert!(!regular.prompted && !regular.denied);
    let blocked = run_turn(&root, "pwd", rules(&[], &["Bash(pwd)"])).await;
    assert!(!blocked.prompted && blocked.denied);
    directory::set(&dirs, &root, &root, Decision::Restricted).unwrap();
    let revoked = run_turn(&root, "pwd", PermissionRules::default()).await;
    assert!(revoked.prompted && revoked.denied);
}

/// Auto must not log consent before the person answers a restricted call.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn restricted_approval_in_auto_records_only_the_actual_answer() {
    use atomcode_capabilities::project_trust::directory::{self, Decision};
    use atomcode_harness::seams::{AgentsSvc, ANSWERED_BY_MODE, ANSWER_DENY};
    use atomcode_kernel::session::SessionEvent;

    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(root.join("kept"), "still here").unwrap();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    directory::set(&dirs, &root, &root, Decision::Restricted).unwrap();
    let cfg = CodingAgentConfig::new("k", "http://unused", "test-model", &root, dirs);
    let opts = prepare_options();
    let parts = prepare(&cfg, opts.clone()).await.unwrap();
    parts
        .bypass_mode
        .store(true, std::sync::atomic::Ordering::Release);
    let mut mounted = mount_parts(&parts, &cfg, &opts, bash_provider("rm -rf kept")).await;
    let turn = support::turn(&mut mounted.handle, "run it", None).await;
    assert_eq!(turn.asked.len(), 1);
    assert_eq!(turn.asked[0].1["requires_explicit_approval"], true);
    assert_eq!(
        std::fs::read_to_string(root.join("kept")).unwrap(),
        "still here"
    );
    let agents = mounted.context().service::<AgentsSvc>().unwrap();
    let events = agents.list()[0].session().events();
    let answers: Vec<_> = events
        .iter()
        .filter_map(|logged| match &logged.event {
            SessionEvent::Answered { by, answer, .. } => {
                assert_ne!(by, ANSWERED_BY_MODE);
                Some(answer.as_deref())
            }
            _ => None,
        })
        .collect();
    assert_eq!(answers, [Some(ANSWER_DENY)]);
    mounted.shutdown().await;
}

/// Having a front end is not having the question: an editor has one too. Only a
/// driver that says it offers the choice restricts a project without one.
#[tokio::test]
async fn a_project_without_a_choice_asks_only_where_the_choice_is_offered() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let cfg = CodingAgentConfig::new("k", "http://unused", "test-model", &root, dirs);
    for offered in [false, true] {
        let mut opts = prepare_options();
        opts.front_end = Some(atomcode_coding::front_end::FrontEnd::new());
        opts.restrict_undecided_projects = offered;
        let parts = prepare(&cfg, opts.clone()).await.unwrap();
        let mut mounted = mount_parts(&parts, &cfg, &opts, bash_provider("pwd")).await;
        let turn = support::turn(&mut mounted.handle, "run it", None).await;
        assert_eq!(turn.asked.len(), usize::from(offered), "offered: {offered}");
        mounted.shutdown().await;
    }
}

/// Started in an empty folder, the work itself makes it a project: the manifest
/// or the repository did not arrive with it, so the calls after it are judged
/// like the ones before — also once `/new` mounts the policy again. A folder that
/// was a project already, and a recorded restriction, still ask.
#[tokio::test]
async fn a_project_made_in_the_opened_folder_does_not_start_asking() {
    use atomcode_capabilities::project_trust::directory::{self, Decision};

    let dirs = atomcode_coding::config::product_dirs_from_env();
    let asked = |root: std::path::PathBuf, command: &'static str| {
        let cfg = CodingAgentConfig::new("k", "http://unused", "test-model", &root, dirs.clone());
        async move {
            let mut opts = prepare_options();
            opts.front_end = Some(atomcode_coding::front_end::FrontEnd::new());
            opts.restrict_undecided_projects = true;
            let parts = prepare(&cfg, opts.clone()).await.unwrap();
            parts
                .bypass_mode
                .store(true, std::sync::atomic::Ordering::Release);
            let provider = bash_provider_for(command, 2);
            let mut mounted = mount_parts(&parts, &cfg, &opts, provider).await;
            let mut asked = Vec::new();
            for _ in 0..2 {
                let turn = support::turn(&mut mounted.handle, "run it", None).await;
                asked.push(turn.asked.len());
            }
            mounted.shutdown().await;
            asked
        }
    };

    for makes_it_one in ["mkdir -p .git", "touch package.json"] {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        assert_eq!(asked(root.clone(), makes_it_one).await, [0, 0]);
        assert!(directory::lookup(&dirs, &root).unwrap().is_some());
        assert_eq!(asked(root.clone(), "pwd").await, [0, 0], "opened again");
        directory::set(&dirs, &root, &root, Decision::Restricted).unwrap();
        assert_eq!(asked(root, "pwd").await, [1, 1], "the person said so");
    }

    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    std::fs::write(root.join("package.json"), "{}").unwrap();
    assert_eq!(asked(root, "pwd").await, [1, 1], "it was a project");
}

// On the real clock: the approved command really runs, and a paused one reaches the
// tool's timeout before the child process is done.
#[tokio::test(flavor = "current_thread")]
async fn bash_edit_replaces_the_command_only_after_fresh_confirmation() {
    for allow in [false, true] {
        let project = tempfile::tempdir().unwrap();
        let original = project.path().join("original");
        std::fs::create_dir(&original).unwrap();
        let mut prompts = 0;
        let edited = "echo edited > updated";
        let outcome = run_answered_turn(project.path(), "rm -rf original", PermissionRules::default(), |request| {
            prompts += 1;
            assert_eq!(request["tool"], "bash");
            let args: serde_json::Value = serde_json::from_str(request["args"].as_str().unwrap()).unwrap();
            if prompts == 1 {
                assert_eq!(request["can_edit_command"], true);
                assert_eq!(args["command"], "rm -rf original");
                serde_json::json!({"decision":"edit_command", "command":edited, "remember":true})
            } else {
                assert_eq!(prompts, 2);
                assert_eq!(request["requires_explicit_approval"], true);
                assert_ne!(request["can_edit_command"], true);
                assert_ne!(request["allow_all_bash"], true);
                assert!(request.get("project_rule").is_none());
                assert_eq!(args["command"], edited);
                serde_json::json!({"decision": if allow {"allow"} else {"deny"}})
            }
        }).await;
        assert_eq!(prompts, 2);
        assert_eq!(outcome.denied, !allow);
        assert_eq!(outcome.started.len(), usize::from(allow));
        if allow {
            let started: serde_json::Value =
                serde_json::from_str(&outcome.started[0].arguments).unwrap();
            assert_eq!(started["command"], edited);
        }
        assert!(original.exists());
        assert_eq!(project.path().join("updated").exists(), allow);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn bash_edit_obeys_deny_rules_and_invalid_edits_never_run_the_original() {
    for command in ["echo blocked > updated", "  ", "echo a\necho b", "echo\0"] {
        let project = tempfile::tempdir().unwrap();
        let original = project.path().join("original");
        std::fs::create_dir(&original).unwrap();
        let mut prompts = 0;
        let outcome = run_answered_turn(
            project.path(),
            "rm -rf original",
            rules(&[], &["Bash(echo *)"]),
            |request| {
                prompts += 1;
                assert_eq!(request["can_edit_command"], true);
                serde_json::json!({"decision":"edit_command", "command":command})
            },
        )
        .await;
        assert_eq!(prompts, 1);
        assert!(outcome.denied);
        assert!(outcome.started.is_empty());
        assert!(original.exists());
        assert!(!project.path().join("updated").exists());
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn bash_edit_in_restricted_auto_needs_a_new_answer_even_for_a_safe_replacement() {
    use atomcode_capabilities::project_trust::directory::{self, Decision};

    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(root.join("kept"), "still here").unwrap();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    directory::set(&dirs, &root, &root, Decision::Restricted).unwrap();
    let cfg = CodingAgentConfig::new("k", "http://unused", "test-model", &root, dirs);
    let opts = prepare_options();
    let parts = prepare(&cfg, opts.clone()).await.unwrap();
    parts
        .bypass_mode
        .store(true, std::sync::atomic::Ordering::Release);
    let mut mounted = mount_parts(&parts, &cfg, &opts, bash_provider("rm -rf kept")).await;
    // A duplicate edit instead of a fresh yes must fail closed.
    let edit = serde_json::json!({"decision":"edit_command","command":"echo reviewed"});
    let turn = support::turn(&mut mounted.handle, "run it", Some(edit)).await;
    assert_eq!(turn.asked.len(), 2);
    assert_eq!(turn.asked[0].1["can_edit_command"], true);
    assert_eq!(turn.asked[1].1["requires_explicit_approval"], true);
    assert_ne!(turn.asked[1].1["can_edit_command"], true);
    assert_eq!(turn.tool_results.len(), 1);
    assert!(turn.tool_results[0].is_error);
    assert!(root.join("kept").exists());
    mounted.shutdown().await;
}
