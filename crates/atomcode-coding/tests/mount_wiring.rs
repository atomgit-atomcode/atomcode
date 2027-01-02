//! What a mount attributes a turn to: telemetry, the datalog, and the session's
//! own cost record.
//!
//! All three follow the model the mount was built for, which is what makes a
//! `/login` or `/model` switch honest — the tree is rebuilt (or patched) with the
//! new config, and everything downstream must report the model the person is now
//! on rather than the one the session started with.

mod support;

use std::path::Path;
use std::sync::Arc;

use atomcode_coding::{prepare, CodingAgentConfig, PrepareOptions, SessionMode};
use atomcode_kernel::message::Message;
use atomcode_kernel::provider::LlmProvider;
use support::{allow, mount_parts, quiet_options, turn};

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

#[tokio::test]
async fn obsolete_model_reasoning_budgets_do_not_install_a_deadline() {
    let project = tempfile::tempdir().unwrap();
    let source: atomcode_config::Config = toml::from_str(
        r#"
default_model = "custom/slow"
[provider_accounts.custom]
provider = "openai-compatible"
base_url = "https://example.invalid/v1"
[models."custom/slow"]
account = "custom"
model = "slow"
reasoning_timeout_secs = 900
[models."custom/unlimited"]
account = "custom"
model = "unlimited"
reasoning_timeout_secs = 0
"#,
    )
    .unwrap();
    for selection in ["custom/slow", "custom/unlimited"] {
        let runtime = atomcode_coding::CodingRuntimeConfig::from_config(
            &source,
            project.path(),
            atomcode_coding::config::product_dirs_from_env(),
            Some(selection),
            None,
            false,
            false,
        );
        let cfg = runtime.agent_config();
        assert!(cfg.chat_options.reasoning_effort.is_none());
        let mounted = support::mount(&cfg, quiet_options(), Arc::new(CannedProvider)).await;
        assert!(!mounted.dump().contains("reasoning_timeout"));
        assert!(!mounted.dump().contains("reasoning_recovery"));
        assert!(!mounted.dump().contains("reasoning_checkpoint"));
        mounted.shutdown().await;
    }
}

#[tokio::test]
async fn the_runtime_mounts_distinct_first_content_and_idle_budgets() {
    let project = tempfile::tempdir().unwrap();
    let mut cfg = atomcode_coding::CodingAgentConfig::new(
        "placeholder",
        "http://localhost",
        "timed",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    cfg.first_token_timeout = std::time::Duration::from_secs(600);
    cfg.stream_timeout = std::time::Duration::from_secs(120);
    cfg.round_cap_checkpoint = true;
    let dump = support::mount(&cfg, quiet_options(), Arc::new(CannedProvider))
        .await
        .dump();
    assert!(
        dump.contains("\"stream_first_content_ms\": 600000"),
        "{dump}"
    );
    assert!(dump.contains("\"stream_idle_ms\": 120000"), "{dump}");
    assert!(dump.contains("\"max_recoveries\": 3"), "{dump}");
}

#[tokio::test]
async fn the_configured_absolute_compaction_budget_reaches_the_existing_strategy_row() {
    let project = tempfile::tempdir().unwrap();
    let mut file: atomcode_config::config::Config =
        toml::from_str("[compaction]\ntoken_limit=200000").unwrap();
    let runtime = atomcode_coding::CodingRuntimeConfig::from_config(
        &file,
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
        None,
        None,
        false,
        false,
    );
    let cfg = runtime.agent_config();
    assert_eq!(cfg.compact_token_limit, Some(200_000));
    let mounted = support::mount(&cfg, quiet_options(), Arc::new(CannedProvider)).await;
    assert!(mounted.dump().contains("\"token_limit\": 200000"));
    mounted.shutdown().await;
    file.compaction.token_limit = None;
    let runtime = atomcode_coding::CodingRuntimeConfig::from_config(
        &file,
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
        None,
        None,
        false,
        false,
    );
    assert!(runtime.agent_config().compact_token_limit.is_none());
}

#[tokio::test]
async fn the_configured_stub_keep_budget_reaches_the_existing_strategy_row() {
    let project = tempfile::tempdir().unwrap();
    let file: atomcode_config::config::Config =
        toml::from_str("[compaction]\nstub_recent_budget=100000").unwrap();
    let runtime = atomcode_coding::CodingRuntimeConfig::from_config(
        &file,
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
        None,
        None,
        false,
        false,
    );
    let cfg = runtime.agent_config();
    assert_eq!(cfg.compact_stub_recent_budget, Some(100_000));
    let mounted = support::mount(&cfg, quiet_options(), Arc::new(CannedProvider)).await;
    assert!(
        mounted.dump().contains("\"stub_recent_budget\": 100000"),
        "{}",
        mounted.dump()
    );
    mounted.shutdown().await;
}

/// Answers with a little text and a usage report — enough for a metering
/// decorator to fold a `TokenUsage` and emit one `LlmChat`.
struct CannedProvider;

#[tokio::test]
#[serial_test::serial(atomcode_home)]
async fn team_capacity_is_not_the_task_concurrency_limit() {
    let project = tempfile::tempdir().unwrap();
    let mut file = atomcode_config::config::Config::default();
    file.subagent.max_concurrent = 1;
    file.team.max_members = 6;
    let mut cfg = atomcode_coding::CodingRuntimeConfig::from_config(
        &file,
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
        None,
        None,
        false,
        false,
    )
    .agent_config();
    cfg.subagent_config = Some(Arc::new(file));
    let mut opts = quiet_options();
    opts.subagents = atomcode_coding::SubagentPolicy::Enabled;

    let dump = support::mount(&cfg, opts, Arc::new(CannedProvider))
        .await
        .dump();

    assert!(
        dump.contains("team-in-process") && dump.contains("\"max_members\": 6"),
        "the team row must receive its own capacity:\n{dump}"
    );
    assert!(
        dump.contains("subagent-in-process") && dump.contains("\"max_concurrent\": 1"),
        "the task row must receive the execution limit:\n{dump}"
    );
}

#[async_trait::async_trait]
impl LlmProvider for CannedProvider {
    fn model_name(&self) -> &str {
        "canned"
    }
    async fn chat_stream(
        &self,
        _: &[Message],
        _: &[atomcode_kernel::tool::ToolDef],
        _: &atomcode_kernel::provider::ChatOptions,
    ) -> Result<
        futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
        atomcode_kernel::stream::ProviderError,
    > {
        use atomcode_kernel::stream::{StreamEvent, TokenUsage};
        Ok(Box::pin(futures::stream::iter(vec![
            StreamEvent::TextDelta("looks good".into()),
            StreamEvent::Usage(TokenUsage {
                prompt: 500,
                completion: 30,
                cached: 0,
            }),
            StreamEvent::Done { truncated: false },
        ])))
    }
}

/// A session launched before a provider was resolvable has no model name yet.
/// Once `/login` resolves one, the turn must be billed to THAT model — the
/// telemetry envelope is built with the mount, not frozen at prepare.
#[tokio::test]
#[serial_test::serial(atomcode_home)]
async fn telemetry_reports_the_model_the_mount_was_built_for() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let (telemetry, captured) = atomcode_telemetry::Telemetry::in_memory("test".into());
    let project = tempfile::tempdir().unwrap();
    // Onboarding: no resolvable provider, so no model name at prepare.
    let mut cfg = CodingAgentConfig::new(
        "k",
        "http://localhost",
        "",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    cfg.telemetry = Some(telemetry);
    let opts = quiet_options();
    let parts = prepare(&cfg, opts.clone()).await.unwrap();

    // `/login` resolves the real provider: the config picks up the model and the
    // tree is mounted with it.
    cfg.model = "swapped-model".to_string();
    let mut mounted = mount_parts(&parts, &cfg, &opts, Arc::new(CannedProvider)).await;
    let _ = turn(&mut mounted.handle, "hi", allow()).await;
    mounted.shutdown().await;

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let records = captured.lock().await;
    let chat = records
        .iter()
        .find(|r| matches!(r.event, atomcode_telemetry::Event::LlmChat { .. }))
        .expect("the turn must emit one LlmChat");
    assert_eq!(
        chat.envelope.model.as_deref(),
        Some("swapped-model"),
        "the model active at mount, not the one prepare saw"
    );
}

/// With `[datalog]` on, the turn is written where the person pointed it.
#[tokio::test]
#[serial_test::serial(atomcode_home)]
async fn the_configured_datalog_records_the_turn() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let project = tempfile::tempdir().unwrap();
    let datalog_root = home.path().join("custom-datalog");
    let mut cfg = CodingAgentConfig::new(
        "k",
        "http://localhost",
        "logged-model",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    cfg.datalog.enabled = true;
    cfg.datalog.dir = Some(datalog_root.display().to_string());

    let opts = quiet_options();
    let parts = prepare(&cfg, opts.clone()).await.unwrap();
    let mut mounted = mount_parts(&parts, &cfg, &opts, Arc::new(CannedProvider)).await;
    let _ = turn(&mut mounted.handle, "record this turn", allow()).await;
    mounted.shutdown().await;

    let project_dir = std::fs::read_dir(&datalog_root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let files: Vec<_> = std::fs::read_dir(project_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let markdown = files
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("md"))
        .expect("turn markdown");
    // `.cas.jsonl` shares the `jsonl` extension, so match on the full name.
    let name_ends = |path: &std::path::PathBuf, suffix: &str| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(suffix))
    };
    let jsonl = files
        .iter()
        .find(|p| name_ends(p, ".jsonl") && !name_ends(p, ".cas.jsonl"))
        .expect("per-round request jsonl");
    let cas = files
        .iter()
        .find(|p| name_ends(p, ".cas.jsonl"))
        .expect("content-addressed store");
    assert!(std::fs::read_to_string(markdown)
        .unwrap()
        .contains("**Response:**\nlooks good"));
    let request = std::fs::read_to_string(jsonl).unwrap();
    assert!(request.contains("\"model\":\"logged-model\""));
    // The record references message bodies by hash; the prompt text lives once in
    // the cas store. Rehydrate to confirm the full request is recoverable.
    let record: serde_json::Value = serde_json::from_str(request.lines().next().unwrap()).unwrap();
    let index =
        atomcode_capabilities::datalog::build_cas_index(&std::fs::read_to_string(cas).unwrap());
    let full = atomcode_capabilities::datalog::rehydrate_record(&record, &index);
    assert!(full["messages"].to_string().contains("record this turn"));
}

/// A session that switches models keeps both models' spend, each under its own
/// name — the session's cost record is what `/cost` and the catalog read.
#[tokio::test]
#[serial_test::serial(atomcode_home)]
async fn a_sessions_cost_is_recorded_per_model_across_a_switch() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    let project = tempfile::tempdir().unwrap();
    let mut cfg = CodingAgentConfig::new(
        "k",
        "http://localhost",
        "model-a",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    cfg.provider_name = "provider-a".into();

    let opts = PrepareOptions {
        session: SessionMode::Fresh,
        ..quiet_options()
    };
    let mut parts = prepare(&cfg, opts.clone()).await.unwrap();
    let binding = parts.session.as_ref().unwrap();
    let manager = binding.manager.clone();
    let session_id = binding.id.clone();

    let mut first = mount_parts(&parts, &cfg, &opts, Arc::new(CannedProvider)).await;
    parts.publish_staged_session().unwrap();
    let _ = turn(&mut first.handle, "first", allow()).await;
    first.shutdown().await;

    cfg.provider_name = "provider-b".into();
    cfg.model = "model-b".into();
    let mut second = mount_parts(&parts, &cfg, &opts, Arc::new(CannedProvider)).await;
    let _ = turn(&mut second.handle, "second", allow()).await;
    second.shutdown().await;

    let report = atomcode_capabilities::session::aggregate_session_cost(
        &manager.read_meta(&session_id).unwrap(),
    );
    assert_eq!(report.models.len(), 2, "{report:?}");
    assert_eq!(report.models[0].provider_id, "provider-a");
    assert_eq!(report.models[0].model_id, "model-a");
    assert_eq!(report.models[1].provider_id, "provider-b");
    assert_eq!(report.models[1].model_id, "model-b");
}

/// A credential read from `config.toml` reaches what it configures without
/// entering the config tree, and nothing the agent can ask about itself says it.
///
/// A config tree is printable data — `--dump-config` renders every row's config
/// verbatim — so a key carried as row config is a key on somebody's screen. The
/// judge is the printed tree and every `describe_self` aspect, with a sentinel
/// standing in for the key (never a real one).
/// `[ui] ai_session_naming` 换的是**哪一个命名器挂上**,不是另起一个。
///
/// 这个开关此前的全部效果是:运行时在回合末**自己再问一次模型**要名字,答案
/// 走一条单独的运行时事件 —— 而默认屏幕根本没接那条事件。于是它默认
/// 打开的情况下,每个会话白烧一次模型请求,屏幕上一个字都不会变。
///
/// 现在它换的是填 `session-title` 那条缝的行。答案照旧作为一条 `Titled` 事实
/// 提交,所以会话目录、`/resume` 列表和窗口标题读到的是同一个名字 —— 一件事
/// 一个 owner。
///
/// **两半都要钉**:只钉「开了就挂模型命名器」的话,把这次 swap 写成无条件
/// 照样全绿 —— 而那样连关掉这个开关的人也要为每个会话多付一次模型请求。
#[tokio::test]
#[serial_test::serial(atomcode_home)]
async fn ai_session_naming_picks_the_namer_rather_than_starting_a_second_one() {
    // 这个开关也认环境变量,而它会盖掉配置里的值。
    std::env::remove_var("ATOMCODE_AI_SESSION_NAMING");
    let project = tempfile::tempdir().unwrap();

    let named_by = |on: bool| {
        let mut file = atomcode_config::config::Config::default();
        file.ui.ai_session_naming = on;
        let mut cfg = atomcode_coding::CodingRuntimeConfig::from_config(
            &file,
            project.path(),
            atomcode_coding::config::product_dirs_from_env(),
            None,
            None,
            false,
            false,
        )
        .agent_config();
        // 运行时是由 `install_subagent_tiers` 挂上这一份的;这里直接给,因为
        // 被测的是「读到的那份配置怎么改这棵树」,不是谁把它放上去的。
        cfg.subagent_config = Some(std::sync::Arc::new(file));
        cfg
    };

    let off = support::mount(&named_by(false), quiet_options(), Arc::new(CannedProvider))
        .await
        .dump();
    // 缝的 id 两边都叫 `session-title-first-prompt`;真正换掉的是填它的那个行
    // 的名字,dump 里写成 `id <- name`。
    assert!(
        off.contains("session-title-first-prompt <- session-title-first-prompt"),
        "关掉的时候读第一句话就够了,不问模型:\n{off}"
    );
    assert!(
        !off.contains("session-title-model"),
        "而且不许悄悄挂上问模型的那个:\n{off}"
    );

    let on = support::mount(&named_by(true), quiet_options(), Arc::new(CannedProvider))
        .await
        .dump();
    assert!(
        on.contains("session-title-first-prompt <- session-title-model"),
        "开着的时候是模型来起名字:\n{on}"
    );
    assert!(
        !on.contains("session-title-first-prompt <- session-title-first-prompt"),
        "一条缝一个命名器,不是两个都挂上:\n{on}"
    );
}

#[tokio::test]
#[serial_test::serial(atomcode_home)]
async fn a_configured_credential_never_enters_the_config_tree() {
    const SENTINEL: &str = "sentinel-web-search-key-for-this-test";
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    std::env::remove_var("EXA_API_KEY");
    let project = tempfile::tempdir().unwrap();
    let mut file = atomcode_config::config::Config::default();
    file.web_search.api_key = Some(SENTINEL.into());
    file.lsp.enabled = true;
    file.lsp.servers.insert(
        "rs".into(),
        atomcode_config::lsp_registry::LspServerConfig {
            command: "unused-lsp-credential-test".into(),
            args: vec![],
            root_markers: vec![],
            options: atomcode_config::lsp_registry::LspOptions {
                init_options: Some(serde_json::json!({"token":SENTINEL})),
                ..Default::default()
            },
        },
    );
    let cfg = atomcode_coding::CodingRuntimeConfig::from_config(
        &file,
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
        None,
        None,
        false,
        false,
    )
    .agent_config();
    assert_eq!(
        cfg.web_search_api_key.as_deref(),
        Some(SENTINEL),
        "the key was read, so the absences below are not passing by absence"
    );

    let opts = PrepareOptions {
        web: true,
        ..quiet_options()
    };
    let mounted = support::mount(&cfg, opts, Arc::new(CannedProvider)).await;
    assert!(
        mounted
            .context()
            .service::<atomcode_harness::seams::ToolsSvc>()
            .unwrap()
            .get("lsp")
            .is_some(),
        "the credential-bearing LSP instance really mounted"
    );
    let dump = mounted.dump();
    assert!(
        dump.contains("tool-web-keyed"),
        "the keyed web row is what mounted:\n{dump}"
    );
    assert!(
        !dump.contains(SENTINEL),
        "the key is in the printable config tree"
    );

    let describe = mounted
        .context()
        .service::<atomcode_harness::seams::ToolsSvc>()
        .unwrap()
        .get("describe_self")
        .expect("describe_self is mounted");
    let ctx = atomcode_kernel::tool::ToolContext {
        working_dir: project.path().to_path_buf(),
        cancel: Default::default(),
        progress: atomcode_kernel::tool::ProgressSink::noop(),
        requester: None,
    };
    for aspect in [
        "all",
        "session",
        "services",
        "tools",
        "models",
        "operations",
        "settings",
    ] {
        let said = describe
            .execute(&format!(r#"{{"aspect":"{aspect}"}}"#), &ctx)
            .await;
        assert!(
            !said.content.contains(SENTINEL),
            "`describe_self` aspect `{aspect}` says the key"
        );
    }
    mounted.shutdown().await;
}

/// A checkout a person stepped into bounds **changes**, not reading.
///
/// `/worktree` is already a deliberate step into a tree of one's own, so a
/// mutation outside that tree is refused whether or not anyone is there to ask.
/// The other half is the point of the shape: reads stay open, because a
/// dependency cache, a sibling repository and `~` are things a checkout has to
/// be able to look at — a fence on the read side would refuse the lookup long
/// before anyone could be asked about the change.
///
/// Read here through the mounted `fs` service rather than through a tool call,
/// because this is a property of the world the mount built: it holds whatever
/// path a tool hands over, so it is the boundary itself being asserted.
#[tokio::test]
#[serial_test::serial(atomcode_home)]
async fn a_checkout_bounds_the_write_and_leaves_the_read_alone() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());

    // A real repository: `.git` as a FILE is what a linked worktree has, and
    // that is the fact the mount reads to decide it is one.
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(repo.path().join("a.txt"), "a").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "first"]);
    let checkout = repo.path().join("checkout");
    git(&[
        "worktree",
        "add",
        "-b",
        "here",
        checkout.to_str().expect("path"),
    ]);
    assert!(
        checkout.join(".git").is_file(),
        "the fixture is a linked worktree, which is what the rule keys on"
    );

    // Outside the checkout. NOT under the temp dir: that is deliberately still
    // writable, so a sample there would pass while proving the opposite.
    let sibling = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/checkout-fence")
        .join(format!("{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sibling);
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::write(sibling.join("seen.txt"), "readable").unwrap();

    let cfg = atomcode_coding::CodingRuntimeConfig::from_config(
        &atomcode_config::config::Config::default(),
        &checkout,
        atomcode_coding::config::product_dirs_from_env(),
        None,
        None,
        false,
        true,
    )
    .agent_config();
    let opts = PrepareOptions {
        tools: true,
        ..quiet_options()
    };
    let mounted = support::mount(&cfg, opts, Arc::new(CannedProvider)).await;
    let world = mounted
        .context()
        .service::<atomcode_harness::seams::FsSvc>()
        .expect("an fs world is mounted");
    let _ = std::fs::create_dir_all(checkout.join("src"));

    // Writes inside the checkout land.
    world
        .write_text(Path::new("src/made.txt"), "mine")
        .await
        .expect("a write inside the checkout");

    // Reads outside it still work — the half that makes this livable.
    assert_eq!(
        world
            .read_text(&sibling.join("seen.txt"))
            .await
            .expect("reading outside the checkout"),
        "readable"
    );

    // And a change outside it is refused, with the file untouched.
    for target in [sibling.join("seen.txt"), sibling.join("new.txt")] {
        let refused = world.write_text(&target, "changed").await;
        assert!(
            refused.as_ref().is_err_and(|e| e.is_denied()),
            "{target:?} must be refused: {refused:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(sibling.join("seen.txt")).unwrap(),
        "readable",
        "the refused write changed nothing"
    );
    assert!(!sibling.join("new.txt").exists());

    mounted.shutdown().await;
    let _ = std::fs::remove_dir_all(&sibling);
}

/// `[tools.output] threshold_bytes` reaches the row that cuts oversized tool
/// results, beside the directory it already had; unset, the row is as written.
///
/// A deployment an editor extension starts cannot always be given an
/// environment, so the file has to reach the row on its own. A wholesale
/// `[[patch]]` that dropped `dir` would stop the row mounting at all, so both
/// fields are checked.
#[tokio::test]
async fn a_configured_output_threshold_reaches_the_row_that_cuts() {
    let project = tempfile::tempdir().unwrap();
    let row_of = |mounted: &support::Mounted| {
        mounted
            .row_configs()
            .into_iter()
            .find(|(id, _)| id == "tool-output-artifact")
            .expect("the row that spills tool output is mounted")
            .1
    };
    let dir = project.path().join(".atomcode").join("artifacts");
    let cfg_from = |file: &atomcode_config::config::Config| {
        atomcode_coding::CodingRuntimeConfig::from_config(
            file,
            project.path(),
            atomcode_coding::config::product_dirs_from_env(),
            None,
            None,
            false,
            false,
        )
        .agent_config()
    };

    let mut file = atomcode_config::config::Config::default();
    file.tools.output.threshold_bytes = Some(204_800);
    let mounted = support::mount(&cfg_from(&file), quiet_options(), Arc::new(CannedProvider)).await;
    let row = row_of(&mounted);
    assert_eq!(row["threshold_bytes"], 204_800, "{row}");
    assert_eq!(row["dir"], dir.to_string_lossy().as_ref(), "{row}");
    mounted.stop();

    let unset = atomcode_config::config::Config::default();
    let mounted =
        support::mount(&cfg_from(&unset), quiet_options(), Arc::new(CannedProvider)).await;
    let row = row_of(&mounted);
    assert!(row.get("threshold_bytes").is_none(), "{row}");
    assert_eq!(row["dir"], dir.to_string_lossy().as_ref(), "{row}");
    mounted.stop();
}

#[tokio::test]
async fn search_defaults_reach_the_shipping_tools_and_project_overrides_are_scoped() {
    let project = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    std::fs::create_dir_all(dirs.project(project.path())).unwrap();
    std::fs::write(
        dirs.project(project.path()).join("search.toml"),
        "respect_gitignore=false\nfollow_symlinks=true\n",
    )
    .unwrap();
    let mut file = atomcode_config::Config::default();
    file.tools.search.include_hidden = true;
    let mut cfg = atomcode_coding::CodingRuntimeConfig::from_config(
        &file,
        project.path(),
        dirs.clone(),
        None,
        None,
        false,
        true,
    )
    .agent_config();
    assert!(cfg.tool_search.include_hidden);
    #[cfg(unix)]
    let linked = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    std::fs::write(linked.path().join("linked.txt"), "needle").unwrap();
    for root in [project.path(), elsewhere.path()] {
        #[cfg(unix)]
        std::os::unix::fs::symlink(linked.path(), root.join("linked")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(root.join(".hidden/hidden.txt"), "needle").unwrap();
        std::fs::write(root.join("ignored.txt"), "needle").unwrap();
    }
    for (root, includes_ignored) in [(project.path(), true), (elsewhere.path(), false)] {
        cfg.working_dir = root.into();
        let mounted = support::mount(&cfg, quiet_options(), Arc::new(CannedProvider)).await;
        let tools = mounted
            .context()
            .service::<atomcode_harness::seams::ToolsSvc>()
            .unwrap();
        let ctx = atomcode_kernel::tool::ToolContext {
            working_dir: root.into(),
            cancel: Default::default(),
            progress: Default::default(),
            requester: None,
        };
        for (name, args) in [
            ("glob", r#"{"pattern":"**/*.txt"}"#),
            ("grep", r#"{"pattern":"needle","context":0}"#),
        ] {
            let tool = tools.get(name).unwrap();
            let result = tool.execute(args, &ctx).await;
            assert!(!result.is_error, "{}", result.content);
            assert!(
                result.content.contains("hidden.txt"),
                "{name}: {}",
                result.content
            );
            assert_eq!(
                result.content.contains("ignored.txt"),
                includes_ignored,
                "{name}: {}",
                result.content
            );
            #[cfg(unix)]
            assert_eq!(
                result.content.contains("linked.txt"),
                includes_ignored,
                "{name}: follow_symlinks must use the current project's setting: {}",
                result.content
            );
            if !includes_ignored {
                let args = if name == "glob" {
                    r#"{"pattern":"**/*.txt","respect_gitignore":false}"#
                } else {
                    r#"{"pattern":"needle","respect_gitignore":false}"#
                };
                let result = tool.execute(args, &ctx).await;
                assert!(result.content.contains("ignored.txt"), "{}", result.content);
            }
        }
        mounted.shutdown().await;
    }
}

/// A real edit retains the driver's diff while the next request and replay use
/// the same short receipt; repeated whole-file reads retire the stale version.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn recent_context_cleanup_keeps_the_ui_diff_and_replays_the_model_view() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };
    struct Editor {
        step: AtomicUsize,
        seen: Mutex<Vec<Vec<Message>>>,
    }
    #[async_trait::async_trait]
    impl LlmProvider for Editor {
        fn model_name(&self) -> &str {
            "context-cleanup"
        }
        async fn chat_stream(
            &self,
            messages: &[Message],
            _: &[atomcode_kernel::tool::ToolDef],
            _: &atomcode_kernel::provider::ChatOptions,
        ) -> Result<
            futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
            atomcode_kernel::stream::ProviderError,
        > {
            use atomcode_kernel::{stream::StreamEvent, tool::ToolCall};
            self.seen.lock().unwrap().push(messages.to_vec());
            let step = self.step.fetch_add(1, Ordering::SeqCst);
            let call = match step {
                0 | 2 => Some(("read_file", serde_json::json!({"file_path":"a.txt"}))),
                1 => Some((
                    "edit_file",
                    serde_json::json!({"file_path":"a.txt","old_string":"original","new_string":"updated"}),
                )),
                _ => None,
            };
            let mut events = Vec::new();
            if let Some((name, args)) = call {
                events.push(StreamEvent::ToolCall(ToolCall {
                    id: format!("cleanup-{step}"),
                    name: name.into(),
                    arguments: args.to_string(),
                }));
            } else {
                events.push(StreamEvent::TextDelta("done".into()));
            }
            events.push(StreamEvent::Done { truncated: false });
            Ok(Box::pin(futures::stream::iter(events)))
        }
    }
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("a.txt"),
        format!("original {}\n", "kept ".repeat(30)),
    )
    .unwrap();
    let cfg = CodingAgentConfig::new(
        "k",
        "http://localhost",
        "context-cleanup",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    let provider = Arc::new(Editor {
        step: AtomicUsize::new(0),
        seen: Mutex::new(Vec::new()),
    });
    let mut mounted = support::mount(
        &cfg,
        PrepareOptions {
            tools: true,
            ..quiet_options()
        },
        provider.clone(),
    )
    .await;
    let turn = support::turn(&mut mounted.handle, "edit then read", support::allow()).await;
    assert!(turn.error.is_none(), "{turn:?}");
    let edit = turn
        .tool_results
        .iter()
        .find(|r| r.call_id == "cleanup-1")
        .expect("edit result");
    assert!(!edit.is_error, "{}", edit.content);
    assert!(
        edit.content.contains("@@ "),
        "the driver keeps the actual diff"
    );
    let seen = provider.seen.lock().unwrap();
    let last = seen.last().unwrap();
    let receipt = last
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("cleanup-1"))
        .unwrap();
    assert!(
        receipt.text.starts_with("Edited ") && !receipt.text.contains("@@ "),
        "{}",
        receipt.text
    );
    assert!(last
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("cleanup-0"))
        .unwrap()
        .text
        .contains("Superseded"));
    let receipt_text = receipt.text.clone();
    drop(seen);
    let log = mounted
        .context()
        .service::<atomcode_harness::seams::AgentsSvc>()
        .unwrap()
        .list()[0]
        .session();
    let events = log.events();
    let decoded: Vec<_> = events
        .iter()
        .map(|logged| atomcode_kernel::session::LoggedEvent {
            seq: logged.seq,
            at: logged.at,
            event: serde_json::from_str(&serde_json::to_string(&logged.event).unwrap()).unwrap(),
        })
        .collect();
    let records = atomcode_capabilities::session::events::turn_records(log.id(), &decoded);
    assert!(
        records
            .iter()
            .flat_map(|turn| &turn.tools)
            .any(|tool| tool.name == "edit_file" && tool.result.contains("@@ ")),
        "presentation readers retain the original diff after replay"
    );
    let replay = atomcode_kernel::session::derive_messages(&decoded);
    assert_eq!(
        replay
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some("cleanup-1"))
            .unwrap()
            .text,
        receipt_text
    );
    mounted.shutdown().await;
}

/// The production mount must project schemas, rather than merely test a helper.
#[cfg(feature = "atomgit")]
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial(atomgit_env)]
async fn atomgit_discovery_loads_full_schemas_without_changing_the_executable_catalog() {
    use atomcode_kernel::{
        stream::StreamEvent,
        tool::{ToolCall, ToolDef},
    };
    use std::sync::Mutex;
    struct Recorder(Mutex<Vec<Vec<ToolDef>>>);
    #[async_trait::async_trait]
    impl LlmProvider for Recorder {
        fn model_name(&self) -> &str {
            "discovery-test"
        }
        async fn chat_stream(
            &self,
            _: &[Message],
            tools: &[ToolDef],
            _: &atomcode_kernel::provider::ChatOptions,
        ) -> Result<
            futures::stream::BoxStream<'static, StreamEvent>,
            atomcode_kernel::stream::ProviderError,
        > {
            let mut requests = self.0.lock().unwrap();
            requests.push(tools.to_vec());
            let event = if requests.len() == 1 && tools.iter().any(|t| t.name == "builtin_search") {
                StreamEvent::ToolCall(ToolCall {
                    id: "discover".into(),
                    name: "builtin_search".into(),
                    arguments: r#"{"query":"atomgit_issue","limit":1}"#.into(),
                })
            } else {
                StreamEvent::TextDelta("done".into())
            };
            Ok(Box::pin(futures::stream::iter(vec![
                event,
                StreamEvent::Done { truncated: false },
            ])))
        }
    }
    let project = tempfile::tempdir().unwrap();
    let mut cfg = CodingAgentConfig::new(
        "k",
        "http://localhost",
        "discovery-test",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    let mut eager: Vec<ToolDef> = Vec::new();
    let mut lazy: Vec<ToolDef> = Vec::new();
    for enabled in [false, true] {
        let mut file = atomcode_config::config::Config::default();
        file.tools.atomgit.tool_search = enabled;
        let runtime = atomcode_coding::CodingRuntimeConfig::from_config(
            &file,
            project.path(),
            cfg.dirs.clone(),
            None,
            None,
            false,
            false,
        );
        assert_eq!(runtime.agent_config().atomgit_tool_search, enabled);
        cfg.atomgit_tool_search = enabled;
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        let mut mounted = support::mount(&cfg, quiet_options(), recorder.clone()).await;
        let catalog = mounted
            .context()
            .service::<atomcode_harness::seams::ToolsSvc>()
            .unwrap()
            .defs();
        for name in ["atomgit_repo", "atomgit_issue", "atomgit_pr", "atomgit_api"] {
            assert!(catalog.iter().any(|t| t.name == name));
        }
        turn(&mut mounted.handle, "inspect issue capabilities", allow()).await;
        let requests = recorder.0.lock().unwrap().clone();
        if enabled {
            assert!(requests.len() >= 2);
            assert!(!requests[0].iter().any(|t| t.name.starts_with("atomgit_")));
            assert!(requests[0]
                .iter()
                .any(|t| t.name == "builtin_search" && t.description.contains("atomgit_issue")));
            let original = eager.iter().find(|t| t.name == "atomgit_issue").unwrap();
            assert!(
                requests[1].contains(original),
                "search must expose the same complete schema as eager loading"
            );
            assert_eq!(
                requests[1]
                    .iter()
                    .filter(|t| t.name.starts_with("atomgit_"))
                    .count(),
                1
            );
            lazy = requests[0].clone();
        } else {
            assert!(!requests[0].iter().any(|t| t.name == "builtin_search"));
            assert_eq!(
                requests[0]
                    .iter()
                    .filter(|t| t.name.starts_with("atomgit_"))
                    .count(),
                4
            );
            eager = requests[0].clone();
        }
        mounted.shutdown().await;
    }
    let eager_bytes = serde_json::to_vec(&eager).unwrap().len();
    let lazy_bytes = serde_json::to_vec(&lazy).unwrap().len();
    eprintln!(
        "production builtin tool JSON bytes: eager={eager_bytes}, lazy={lazy_bytes}, saved={}",
        eager_bytes - lazy_bytes
    );
    assert!(lazy_bytes < eager_bytes);
    let unaffected = |tools: Vec<ToolDef>| {
        tools
            .into_iter()
            .filter(|t| {
                !t.name.starts_with("atomgit_")
                    && !matches!(
                        t.name.as_str(),
                        "builtin_search"
                            | "debug"
                            | "import_patch"
                            | "apply_patch"
                            | "team"
                            | "trace_callers"
                            | "trace_callees"
                            | "trace_chain"
                            | "blast_radius"
                            | "file_dependencies"
                            | "list_sessions"
                            | "session_reference"
                    )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(unaffected(eager), unaffected(lazy));
}

/// What every session pays before the person has said anything: the system prompt
/// and the tool schemas of the first request. It grows a sentence at a time, so
/// the ceiling is here to make the next growth a decision. Raise it knowingly —
/// or offer a rarely used tool on demand (`mcp_tool_search::ON_DEMAND`).
///
/// The model name is one that gets every weak-model restatement, the longest
/// prompt there is. Windows adds its own shell tools and text.
#[cfg(all(feature = "atomgit", not(windows)))]
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial(atomgit_env)]
async fn the_first_request_stays_within_its_size_ceiling() {
    use std::sync::Mutex;
    const CEILING_BYTES: usize = 61_000;
    #[derive(Default)]
    struct First(Mutex<Option<(usize, Vec<(String, usize)>)>>);
    #[async_trait::async_trait]
    impl LlmProvider for First {
        fn model_name(&self) -> &str {
            "qwen-test"
        }
        async fn chat_stream(
            &self,
            messages: &[Message],
            tools: &[atomcode_kernel::tool::ToolDef],
            _: &atomcode_kernel::provider::ChatOptions,
        ) -> Result<
            futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
            atomcode_kernel::stream::ProviderError,
        > {
            use atomcode_kernel::stream::StreamEvent;
            self.0.lock().unwrap().get_or_insert_with(|| {
                (
                    messages.iter().map(|m| m.text.len()).sum(),
                    tools
                        .iter()
                        .map(|t| (t.name.clone(), serde_json::to_vec(t).unwrap().len()))
                        .collect(),
                )
            });
            Ok(Box::pin(futures::stream::iter(vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::Done { truncated: false },
            ])))
        }
    }
    let project = tempfile::tempdir().unwrap();
    let cfg = CodingAgentConfig::new(
        "k",
        "http://localhost",
        "qwen-test",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    let first = Arc::new(First::default());
    let mut mounted = support::mount(&cfg, quiet_options(), first.clone()).await;
    turn(&mut mounted.handle, "hello", allow()).await;
    mounted.shutdown().await;
    let (text, mut tools) = first.0.lock().unwrap().take().expect("one request");
    let names = tools.iter().map(|(name, _)| name.as_str());
    for deferred in [
        "debug",
        "import_patch",
        "apply_patch",
        "atomgit_issue",
        "team",
        "trace_callers",
        "session_reference",
    ] {
        assert!(!names.clone().any(|name| name == deferred), "{deferred}");
    }
    for resident in [
        "bash",
        "read_file",
        "edit_file",
        "search_replace",
        "grep",
        "builtin_search",
    ] {
        assert!(names.clone().any(|name| name == resident), "{resident}");
    }
    let schemas: usize = tools.iter().map(|(_, bytes)| bytes).sum();
    tools.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    tools.truncate(8);
    assert!(
        text + schemas <= CEILING_BYTES,
        "first request: {text} bytes of messages + {schemas} of tool schemas > {CEILING_BYTES}; largest tools: {tools:?}"
    );
}

#[cfg(feature = "atomgit")]
#[tokio::test(flavor = "current_thread", start_paused = true)]
#[serial_test::serial(atomgit_env)]
async fn atomgit_discovery_follows_the_admitted_catalog_when_env_overrides_disabled_config() {
    struct RestoreEnv(Option<std::ffi::OsString>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var("ATOMCODE_ATOMGIT", value),
                None => std::env::remove_var("ATOMCODE_ATOMGIT"),
            }
        }
    }
    let _restore = RestoreEnv(std::env::var_os("ATOMCODE_ATOMGIT"));
    std::env::set_var("ATOMCODE_ATOMGIT", "1");
    let project = tempfile::tempdir().unwrap();
    let mut cfg = CodingAgentConfig::new(
        "k",
        "http://localhost",
        "canned",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    cfg.atomgit_enabled = false;
    let mounted = support::mount(&cfg, quiet_options(), Arc::new(CannedProvider)).await;
    let catalog = mounted
        .context()
        .service::<atomcode_harness::seams::ToolsSvc>()
        .unwrap()
        .defs();
    assert!(
        catalog.iter().any(|tool| tool.name == "atomgit_repo"),
        "the environment enables registration"
    );
    assert!(
        catalog.iter().any(|tool| tool.name == "builtin_search"),
        "discovery must follow the actually admitted tools, not a stale configuration flag"
    );
    mounted.shutdown().await;
}

#[tokio::test]
async fn host_automation_tools_mount_on_the_lead_without_widening_delegation() {
    struct AutomationBackend;
    impl atomcode_capabilities::tools::automation::AutomationService for AutomationBackend {
        fn call(
            &self,
            _: &str,
            _: serde_json::Value,
            _: &Path,
            _: &tokio_util::sync::CancellationToken,
        ) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"tasks":[]}))
        }
    }
    let project = tempfile::tempdir().unwrap();
    let mut cfg = CodingAgentConfig::new(
        "placeholder",
        "http://localhost",
        "test",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    cfg.automation = Some(Arc::new(AutomationBackend));
    let mut options = quiet_options();
    options.tools = true;
    options.subagents = atomcode_coding::SubagentPolicy::Enabled;
    let mounted = support::mount(&cfg, options, Arc::new(CannedProvider)).await;
    let tools = mounted
        .context()
        .service::<atomcode_harness::seams::ToolsSvc>()
        .unwrap();
    for name in [
        "schedule_create",
        "schedule_list",
        "schedule_update",
        "schedule_delete",
    ] {
        assert!(tools.get(name).is_some(), "lead tool {name} is missing");
    }
    let delegated = mounted
        .context()
        .service::<atomcode_harness::seams::SubagentsSvc>()
        .unwrap();
    assert!(
        !delegated.describe().contains("schedule_"),
        "{}",
        delegated.describe()
    );
    mounted.shutdown().await;
}

/// A headless world can read exactly the effective skill bundles. Rebuilding
/// without them revokes those grants; a flat skill never grants its parent.
#[tokio::test]
async fn loaded_skill_resources_are_readable_in_a_fenced_mount_and_revoked_on_rebuild() {
    let project = tempfile::tempdir().unwrap();
    let bundles = tempfile::tempdir().unwrap();
    let bundle = bundles.path().join("ask");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(
        bundle.join("SKILL.md"),
        "---\nname: ask\ndescription: offline docs\n---\nRead docs-zh.json.\n",
    )
    .unwrap();
    let resource = bundle.join("docs-zh.json");
    std::fs::write(&resource, "offline docs").unwrap();
    let flat = bundles.path().join("flat.md");
    std::fs::write(
        &flat,
        "---\nname: flat\ndescription: flat skill\n---\nText.\n",
    )
    .unwrap();
    let neighbor = bundles.path().join("unrelated.json");
    std::fs::write(&neighbor, "private").unwrap();
    let cfg = CodingAgentConfig::new(
        "k",
        "http://unused",
        "test",
        project.path(),
        atomcode_coding::config::product_dirs_from_env(),
    );
    assert!(!cfg.is_attended());
    let opts = PrepareOptions {
        tools: true,
        skill_dirs: Some(vec![]),
        plugin_skill_dirs: vec![(
            bundles.path().into(),
            "docs".into(),
            atomcode_capabilities::skills::TemplateKind::Skill,
        )],
        ..quiet_options()
    };
    let mounted = support::mount(&cfg, opts, Arc::new(CannedProvider)).await;
    let fs = mounted
        .context()
        .service::<atomcode_harness::seams::FsSvc>()
        .unwrap();
    assert_eq!(fs.read_text(&resource).await.unwrap(), "offline docs");
    assert!(fs.read_text(&flat).await.is_ok());
    assert!(fs.read_text(&neighbor).await.is_err());
    assert!(fs.write_text(&resource, "changed").await.is_err());
    mounted.shutdown().await;
    let next = support::mount(
        &cfg,
        PrepareOptions {
            tools: true,
            skill_dirs: Some(vec![]),
            ..quiet_options()
        },
        Arc::new(CannedProvider),
    )
    .await;
    let fs = next
        .context()
        .service::<atomcode_harness::seams::FsSvc>()
        .unwrap();
    assert!(fs.read_text(&resource).await.is_err());
    next.shutdown().await;
}

#[tokio::test]
async fn architecture_topology_follows_standard_config_and_host_can_disable_it() {
    use atomcode_harness::seams::{SystemPromptSvc, ToolsSvc};
    let project = tempfile::tempdir().unwrap();
    for enabled in [false, true] {
        let file: atomcode_config::Config =
            toml::from_str(&format!("[coding]\narchitecture_topology = {enabled}\n")).unwrap();
        let runtime = atomcode_coding::CodingRuntimeConfig::from_config(
            &file,
            project.path(),
            atomcode_coding::config::product_dirs_from_env(),
            None,
            None,
            false,
            false,
        );
        let cfg = runtime.agent_config();
        assert_eq!(cfg.architecture_topology, enabled);
        let app = support::mount(&cfg, quiet_options(), Arc::new(CannedProvider)).await;
        assert_eq!(
            app.context()
                .service::<ToolsSvc>()
                .unwrap()
                .names()
                .contains(&"repo_architecture".into()),
            enabled
        );
        assert_eq!(
            app.context()
                .service::<SystemPromptSvc>()
                .unwrap()
                .render()
                .contains("`repo_architecture`"),
            enabled
        );
        app.shutdown().await;
        if enabled {
            let mut opts = quiet_options();
            opts.host_plugins = atomcode_coding::HostPlugins::new()
                .with_layer(atomcode_coding::host::Layer::new().disable("architecture-topology"));
            let app = support::mount(&cfg, opts, Arc::new(CannedProvider)).await;
            assert!(!app
                .context()
                .service::<ToolsSvc>()
                .unwrap()
                .names()
                .contains(&"repo_architecture".into()));
            app.shutdown().await;
        }
    }
    assert!(
        !atomcode_config::Config::default()
            .coding
            .architecture_topology
    );
}

#[tokio::test]
async fn no_tools_does_not_advertise_a_disk_skill_catalog() {
    use atomcode_kernel::stream::StreamEvent;
    use atomcode_kernel::testkit::RecordingProvider;
    let project = tempfile::tempdir().unwrap();
    let dirs =
        atomcode_capabilities::ProductDirs::new(project.path().join("user"), ".test-product");
    let skill = dirs.user().join("skills/no-tools-catalog-sentinel");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: no-tools-catalog-sentinel\ndescription: unique-catalog-sentinel-do-not-advertise\n---\nUse this skill.\n").unwrap();
    std::fs::write(
        project.path().join("AGENTS.md"),
        "Project instruction sentinel: keep-user-instructions.\n",
    )
    .unwrap();
    let cfg = CodingAgentConfig::new(
        "placeholder",
        "http://localhost",
        "lumen-alpha",
        project.path(),
        dirs,
    );
    let mut opts = quiet_options();
    opts.tools = false;
    opts.skill_dirs = Some(vec![skill.parent().unwrap().to_path_buf()]);
    let provider = Arc::new(RecordingProvider::new(vec![vec![
        StreamEvent::TextDelta("done".into()),
        StreamEvent::Done { truncated: false },
    ]]));
    let mut mounted = support::mount(&cfg, opts, provider.clone()).await;
    let result = turn(&mut mounted.handle, "hello", allow()).await;
    assert!(result.error.is_none(), "{:?}", result.error);
    let requests = provider.recorded();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].1.is_empty());
    let prompt = format!("{:?}", requests[0].0);
    assert!(!prompt.contains("no-tools-catalog-sentinel"), "{prompt}");
    assert!(!prompt.contains("unique-catalog-sentinel"), "{prompt}");
    assert!(prompt.contains("keep-user-instructions"), "{prompt}");
    mounted.shutdown().await;
}

/// The list names tools; what makes a name fit to be on it is the tool behind it.
#[tokio::test]
async fn a_read_only_catalog_holds_only_tools_that_read() {
    use atomcode_coding::read_only::READ_ONLY_TOOLS;
    use atomcode_harness::seams::{SystemPromptSvc, ToolsSvc};
    use atomcode_kernel::tool::RiskLevel;
    let project = tempfile::tempdir().unwrap();
    let dirs =
        atomcode_capabilities::ProductDirs::new(project.path().join("user"), ".test-product");
    let mut cfg = CodingAgentConfig::new(
        "placeholder",
        "http://localhost",
        "lumen-alpha",
        project.path(),
        dirs,
    );
    cfg.architecture_topology = true;
    let mut opts = PrepareOptions::default().into_read_only();
    opts.prompt_overrides.append = Some("Answer in French.".into());
    let app = support::mount(&cfg, opts, Arc::new(CannedProvider)).await;
    let tools = app.context().service::<ToolsSvc>().unwrap();
    let mut names = tools.names();
    names.sort();
    let mut expected: Vec<String> = READ_ONLY_TOOLS.iter().map(|n| n.to_string()).collect();
    expected.sort();
    assert_eq!(names, expected, "a listed tool is missing or misspelled");
    for name in &names {
        let tool = tools.get(name).unwrap();
        // The agent's own list, and a scan of manifests that declares no hint.
        let known = ["todowrite", "repo_architecture"].contains(&name.as_str());
        assert!(
            tool.read_only_hint() || known,
            "{name} may change something"
        );
        assert_eq!(tool.risk("{}"), RiskLevel::Safe, "{name}");
    }
    let prompt = app.context().service::<SystemPromptSvc>().unwrap().render();
    assert!(prompt.contains("Answer in French.\n\nThis is a read-only run."));
    app.shutdown().await;
}

/// One request a [`Speaker`] was asked.
#[derive(Clone)]
struct Asked {
    model: String,
    messages: Vec<Message>,
    tools: Vec<String>,
    options: atomcode_kernel::provider::ChatOptions,
}

impl Asked {
    fn is_summary(&self) -> bool {
        self.messages.first().is_some_and(|m| {
            m.text
                .starts_with("You are an anchored context summarization assistant")
        }) || self.replays()
    }
    fn replays(&self) -> bool {
        self.messages
            .last()
            .is_some_and(|m| m.text.starts_with("This is a maintenance task"))
    }
}

/// Answers at length under its own name, and keeps what each model was asked.
struct Speaker {
    model: String,
    asked: Arc<std::sync::Mutex<Vec<Asked>>>,
}

#[async_trait::async_trait]
impl LlmProvider for Speaker {
    fn model_name(&self) -> &str {
        &self.model
    }
    fn context_window(&self) -> u32 {
        256_000
    }
    async fn chat_stream(
        &self,
        messages: &[Message],
        tools: &[atomcode_kernel::tool::ToolDef],
        options: &atomcode_kernel::provider::ChatOptions,
    ) -> Result<
        futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
        atomcode_kernel::stream::ProviderError,
    > {
        use atomcode_kernel::stream::{StreamEvent, TokenUsage};
        let asked = Asked {
            model: self.model.clone(),
            messages: messages.to_vec(),
            tools: tools.iter().map(|tool| tool.name.clone()).collect(),
            options: options.clone(),
        };
        let text = if asked.is_summary() {
            format!("## Goal\n- summary by {}", self.model)
        } else {
            "a long answer ".repeat(2_000)
        };
        self.asked.lock().unwrap().push(asked);
        Ok(Box::pin(futures::stream::iter(vec![
            StreamEvent::TextDelta(text),
            StreamEvent::Usage(TokenUsage {
                prompt: 1_000,
                completion: 10,
                cached: 0,
            }),
            StreamEvent::Done { truncated: false },
        ])))
    }
}

struct SpeakerFactory(Arc<std::sync::Mutex<Vec<Asked>>>);

impl atomcode_coding::CodingProviderFactory for SpeakerFactory {
    fn build(
        &self,
        config: &CodingAgentConfig,
        _session_id: Option<&str>,
    ) -> Result<Arc<dyn LlmProvider>, atomcode_coding::ProviderBuildError> {
        Ok(Arc::new(Speaker {
            model: config.provider_name.clone(),
            asked: self.0.clone(),
        }))
    }
}

/// A member's history is summarized by the model the member runs on, which is
/// billed for it and reads it back from its own cache. `[compaction].summary_model`
/// still decides for everyone.
#[tokio::test]
#[serial_test::serial(atomcode_home)]
async fn a_member_is_summarized_by_the_model_it_runs_on() {
    use atomcode_harness::agent::AgentStatus;
    use atomcode_harness::seams::{AgentsSvc, CompactionAsk, CompactionSvc, ToolsSvc};

    let home = tempfile::tempdir().unwrap();
    std::env::set_var("ATOMCODE_HOME", home.path());
    // One account: a model may only delegate to what it can already spend on.
    let registry: Arc<atomcode_config::config::Config> = Arc::new(
        toml::from_str(
            r#"
default_model = "talk"
[provider_accounts.custom]
provider = "openai-compatible"
base_url = "https://example.invalid/v1"
api_key = "k"
[models.talk]
account = "custom"
model = "talk-wire"
[models.other]
account = "custom"
model = "other-wire"
"#,
        )
        .unwrap(),
    );

    for (summary_model, member_model, writer, replays) in [
        (None, Some("other"), "other", true),
        (None, None, "talk", true),
        // Named as the conversation's own, it is that for a member on it as well.
        (Some("talk"), None, "talk", true),
        (Some("talk"), Some("other"), "talk", false),
        (Some("other"), None, "other", false),
    ] {
        let case = format!("summary_model {summary_model:?}, member on {member_model:?}");
        let project = tempfile::tempdir().unwrap();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let factory = Arc::new(SpeakerFactory(asked.clone()));
        let mut cfg = CodingAgentConfig::new(
            "k",
            "https://talk.example/v1",
            "talk-wire",
            project.path(),
            atomcode_coding::config::product_dirs_from_env(),
        );
        cfg.provider_name = "talk".into();
        cfg.subagent_config = Some(registry.clone());
        cfg.compact_summary_model = summary_model.map(str::to_owned);
        atomcode_coding::install_subagent_tiers(factory, &mut cfg, &registry);
        let opts = PrepareOptions {
            session: SessionMode::Fresh,
            subagents: atomcode_coding::SubagentPolicy::Enabled,
            ..quiet_options()
        };
        let mut parts = prepare(&cfg, opts.clone()).await.unwrap();
        let binding = parts.session.as_ref().unwrap();
        let (manager, session_id) = (binding.manager.clone(), binding.id.clone());
        let conversation = Arc::new(Speaker {
            model: "talk".into(),
            asked: asked.clone(),
        });
        let mounted = mount_parts(&parts, &cfg, &opts, conversation).await;
        parts.publish_staged_session().unwrap();

        let ctx = mounted.context();
        let agents = ctx.service::<AgentsSvc>().unwrap();
        let lead = agents.by_session(&session_id).expect("the lead");
        let team = ctx.service::<ToolsSvc>().unwrap().get("team").unwrap();
        let mut args = serde_json::json!({
            "action": "delegate", "name": "mate", "role": "planner",
            "task": "look around", "effort": "high",
        });
        if let Some(model) = member_model {
            args["model"] = model.into();
        }
        let as_lead = async |args: serde_json::Value| {
            let tool_ctx = atomcode_kernel::tool::ToolContext {
                working_dir: project.path().to_path_buf(),
                cancel: Default::default(),
                progress: atomcode_kernel::tool::ProgressSink::noop(),
                requester: None,
            };
            let team = team.clone();
            let result = atomcode_harness::agent::as_agent(lead.ctx().clone(), async move {
                team.execute(&args.to_string(), &tool_ctx).await
            })
            .await;
            assert!(!result.is_error, "{case}: {}", result.content);
        };
        as_lead(args).await;
        let mate = agents
            .by_session(&format!("{session_id}/mate"))
            .expect("the member");
        for turn in 1..=6 {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
            while mate.status() != AgentStatus::Idle
                || mate.inbox().has_waking_input()
                || mate.session().current_turn() < turn
            {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "{case}: turn {turn}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            if turn < 6 {
                let text = format!("go on {turn}");
                as_lead(serde_json::json!({ "action": "tell", "name": "mate", "text": text }))
                    .await;
            }
        }

        let billed = || -> std::collections::BTreeMap<String, u64> {
            manager
                .read_meta(&session_id)
                .unwrap()
                .detached_model_usage
                .iter()
                .map(|stat| (stat.provider_id.clone(), stat.tokens.total()))
                .collect()
        };
        let (before, asked_before) = (billed(), asked.lock().unwrap().len());
        let attempt = ctx
            .service::<CompactionSvc>()
            .unwrap()
            .compact_attempt(
                &mate.session(),
                &CompactionAsk {
                    history_limit: None,
                    trigger: atomcode_kernel::message::CompactTrigger::Manual { focus: None },
                    window: 32_000,
                    used_tokens: 30_000,
                },
            )
            .await;
        assert_eq!(attempt.diagnostic, None, "{case}");
        let note = attempt.decision.expect("a summary").summary;
        assert!(
            note.contains(&format!("summary by {writer}")),
            "{case}: {note}"
        );

        let all = asked.lock().unwrap().clone();
        // The lead may be answering the member's report meanwhile.
        let summaries: Vec<_> = all[asked_before..]
            .iter()
            .filter(|asked| asked.is_summary())
            .collect();
        let [summary] = summaries.as_slice() else {
            panic!("{case}: one summary request, got {}", summaries.len());
        };
        assert_eq!(summary.model, writer, "{case}");
        assert_eq!(summary.replays(), replays, "{case}");
        if replays {
            // Everything a cached prefix is found by is what the member last sent.
            let sent = all[..asked_before]
                .iter()
                .rev()
                .find(|asked| asked.messages.iter().any(|m| m.text.contains("go on 5")))
                .expect("the member's last request");
            let (_, prefix) = summary.messages.split_last().unwrap();
            assert!(prefix.len() > 1, "{case}");
            assert!(sent.messages.starts_with(prefix), "{case}");
            assert_eq!(summary.model, sent.model, "{case}");
            assert_eq!(summary.tools, sent.tools, "{case}");
            assert!(!summary.options.prefer_no_thinking, "{case}");
            assert_eq!(
                summary.options.reasoning_effort, sent.options.reasoning_effort,
                "{case}"
            );
            assert_eq!(
                summary.options.reasoning_effort,
                Some(atomcode_kernel::provider::ReasoningEffort::High),
                "{case}"
            );
        } else {
            assert!(summary.options.prefer_no_thinking, "{case}");
        }

        // Once, and to whoever wrote it.
        let after = billed();
        for id in ["talk", "other"] {
            let spent = after.get(id).unwrap_or(&0) - before.get(id).unwrap_or(&0);
            assert_eq!(spent, if id == writer { 1_010 } else { 0 }, "{case}: {id}");
        }
        mounted.shutdown().await;
    }
}
