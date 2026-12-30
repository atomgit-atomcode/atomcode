//! The capability rows: each mounts real AtomCode capabilities, each is
//! optional, and each takes its guidance with it when it leaves.

use atomcode_harness::agent::OnlySession;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use atomcode_harness::seams::{SkillsSvc, SystemPromptSvc, ToolsSvc};
use atomcode_harness::session::{InjectionOrigin, SessionEvent};
use atomcode_harness::{bundle, plugins, run_turn};
use atomcode_plexus::{App, ConfigTree, Layer};

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

fn scratch(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("plexus-caps-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn tree(root: &std::path::Path, script: &str, extra: &[&str]) -> ConfigTree {
    let quiet =
        "[[patch]]\nid = \"trace\"\nconfig = { stream = false, tools = false, summary = false }";
    let fs_row = format!(
        "[[patch]]\nid = \"fs\"\nconfig = {{ root = {:?} }}\n",
        root.to_string_lossy()
    );
    let loop_row = format!(
        "[[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 6, working_dir = {:?} }}\n",
        root.to_string_lossy()
    );
    // Keep the skill and memory rows pointed at the scratch tree, so a
    // developer's real skills and memory.md never leak into an assertion.
    let empty_home = root.join("__no_user_skills__");
    std::fs::create_dir_all(&empty_home).unwrap();
    let scoped = format!(
        "[[patch]]\nid = \"skills\"\nconfig = {{ project_root = {root:?}, home = {home:?} }}\n\n\
         [[patch]]\nid = \"memory\"\nconfig = {{ project_root = {root:?} }}\n",
        root = root.to_string_lossy(),
        home = empty_home.to_string_lossy()
    );
    let mut layers = vec![bundle::base().unwrap()];
    for src in [
        script,
        quiet,
        fs_row.as_str(),
        loop_row.as_str(),
        scoped.as_str(),
    ] {
        layers.push(Layer::from_toml(src).unwrap());
    }
    for src in extra {
        layers.push(Layer::from_toml(src).unwrap());
    }
    ConfigTree::from_layers(layers).unwrap()
}

const STOP: &str = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [ { text = "ok" } ] }
"#;

#[tokio::test]
async fn memory_json_keeps_all_scopes_separate_and_complete() {
    let dir = scratch("memory-sections");
    let app = start(tree(&dir, STOP, &[])).await;
    let ctx = app.context();
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    let catalog = ctx
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let command = catalog.find("memory", &agent).unwrap();
    let text = "PROJECT CONTENT ".repeat(1000);
    catalog
        .find("remember", &agent)
        .unwrap()
        .run(agent.clone(), &text)
        .await
        .unwrap();
    let output = command.run(agent.clone(), "--json").await.unwrap();
    let sections: Vec<atomcode_capabilities::memory::store::MemorySection> =
        serde_json::from_str(&output).unwrap();
    assert_eq!(
        sections
            .iter()
            .map(|section| section.scope.as_str())
            .collect::<Vec<_>>(),
        ["project", "global", "local"]
    );
    assert!(
        sections[0].text.contains(text.trim()),
        "{}",
        sections[0].text
    );
    assert!(sections[1].text.is_empty());
    assert!(sections[2].text.is_empty());
    let output = command.run(agent, "--json --project").await.unwrap();
    let sections: Vec<atomcode_capabilities::memory::store::MemorySection> =
        serde_json::from_str(&output).unwrap();
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].scope, "project");
}

#[tokio::test]
async fn a_command_without_a_skill_is_only_a_direct_command() {
    use atomcode_kernel::tool::{Tool, ToolContext};
    use std::sync::Arc;
    let dir = scratch("command-only");
    let commands = dir.join("commands");
    std::fs::create_dir_all(&commands).unwrap();
    let path = commands.join("tidy.md");
    std::fs::write(
        &path,
        "---\ndescription: tidy command\n---\nCOMMAND $ARGUMENTS",
    )
    .unwrap();
    let app = start(tree(&dir, STOP, &[])).await;
    let ctx = app.context();
    let registry = ctx.service::<SkillsSvc>().unwrap();
    registry.load_template_dir(
        &commands,
        Some("plugin"),
        atomcode_capabilities::skills::TemplateKind::Command,
    );
    plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
    let catalog = ctx
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    catalog
        .find("tidy", &agent)
        .unwrap()
        .run(agent.clone(), "task")
        .await
        .unwrap();
    assert_eq!(agent.inbox().claim().injections[0].0, "COMMAND task");
    assert!(catalog
        .find("skills", &agent)
        .unwrap()
        .run(agent.clone(), "tidy task")
        .await
        .is_err());
    let tool = atomcode_capabilities::skills::UseSkillTool::new(Arc::clone(&registry));
    let result = tool
        .execute(
            r#"{"name":"tidy"}"#,
            &ToolContext {
                working_dir: dir.clone(),
                cancel: tokio_util::sync::CancellationToken::new(),
                progress: atomcode_kernel::tool::ProgressSink::noop(),
                requester: None,
            },
        )
        .await;
    assert!(result.is_error);
    assert!(registry.render_catalog().is_none());
    std::fs::write(&path, "---\nuser-invocable: false\n---\nHIDDEN").unwrap();
    registry.reload_dirs(
        &[],
        &[(
            commands.clone(),
            "plugin".into(),
            atomcode_capabilities::skills::TemplateKind::Command,
        )],
    );
    plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
    assert!(catalog.find("tidy", &agent).is_none());
    std::fs::remove_file(path).unwrap();
    registry.reload_dirs(
        &[],
        &[(
            commands,
            "plugin".into(),
            atomcode_capabilities::skills::TemplateKind::Command,
        )],
    );
    plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
    assert!(catalog.find("tidy", &agent).is_none());
}

#[tokio::test]
async fn a_plugin_command_keeps_the_bare_name_over_a_local_single_file_skill() {
    let dir = scratch("cross-source-collision");
    let skills = dir.join("skills");
    let commands = dir.join("custom-actions");
    std::fs::create_dir_all(&skills).unwrap();
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(skills.join("tidy.md"), "LOCAL SKILL $ARGUMENTS").unwrap();
    std::fs::write(commands.join("tidy.md"), "PLUGIN COMMAND $ARGUMENTS").unwrap();
    let app = start(tree(&dir, STOP, &[])).await;
    let ctx = app.context();
    let registry = ctx.service::<SkillsSvc>().unwrap();
    let sources = vec![
        (
            skills,
            "local".into(),
            atomcode_capabilities::skills::TemplateKind::Skill,
        ),
        (
            commands,
            "plugin".into(),
            atomcode_capabilities::skills::TemplateKind::Command,
        ),
    ];
    for _ in 0..2 {
        registry.reload_dirs(&[], &sources);
        plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
        let catalog = ctx
            .service::<atomcode_harness::seams::CommandsSvc>()
            .unwrap();
        let agent = atomcode_harness::create_agent(&app).await.unwrap();
        catalog
            .find("tidy", &agent)
            .unwrap()
            .run(agent.clone(), "task")
            .await
            .unwrap();
        assert_eq!(agent.inbox().claim().injections[0].0, "PLUGIN COMMAND task");
        catalog
            .find("local:tidy", &agent)
            .unwrap()
            .run(agent.clone(), "task")
            .await
            .unwrap();
        assert_eq!(agent.inbox().claim().injections[0].0, "LOCAL SKILL task");
        catalog
            .find("skills", &agent)
            .unwrap()
            .run(agent.clone(), "tidy task")
            .await
            .unwrap();
        assert_eq!(agent.inbox().claim().injections[0].0, "LOCAL SKILL task");
        assert_eq!(
            registry.get("tidy").unwrap().template,
            "LOCAL SKILL $ARGUMENTS"
        );
        assert!(registry.get("plugin:tidy").is_none());
    }
}

#[tokio::test]
async fn same_named_commands_and_skills_keep_their_own_content_and_visibility() {
    use atomcode_kernel::tool::{Tool, ToolContext};
    use std::sync::Arc;
    for namespace in [None, Some("plugin")] {
        for hidden_command in [false, true] {
            for hidden_skill in [false, true] {
                let dir = scratch("command-skill-collision");
                let skills = dir.join("skills");
                let commands = dir.join("commands");
                std::fs::create_dir_all(skills.join("changelog")).unwrap();
                std::fs::create_dir_all(&commands).unwrap();
                let skill_path = skills.join("changelog/SKILL.md");
                let command_path = commands.join("changelog.md");
                std::fs::write(&skill_path, format!(
                    "---\ndescription: skill workflow\nuser-invocable: {}\n---\nSKILL $ARGUMENTS", !hidden_skill)).unwrap();
                std::fs::write(&command_path, format!(
                    "---\ndescription: command workflow\nuser-invocable: {}\n---\nCOMMAND $ARGUMENTS", !hidden_command)).unwrap();
                let app = start(tree(&dir, STOP, &[])).await;
                let ctx = app.context();
                let registry = ctx.service::<SkillsSvc>().unwrap();
                registry.load_dir(&skills, namespace);
                registry.load_template_dir(
                    &commands,
                    namespace,
                    atomcode_capabilities::skills::TemplateKind::Command,
                );
                plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
                let catalog = ctx
                    .service::<atomcode_harness::seams::CommandsSvc>()
                    .unwrap();
                let agent = atomcode_harness::create_agent(&app).await.unwrap();
                let alias = if namespace.is_some() {
                    "plugin:changelog"
                } else {
                    "skills:changelog"
                };
                assert_eq!(catalog.find(alias, &agent).is_some(), !hidden_skill);
                assert_eq!(catalog.find("changelog", &agent).is_some(), !hidden_command);
                if !hidden_command {
                    catalog
                        .find("changelog", &agent)
                        .unwrap()
                        .run(agent.clone(), "task")
                        .await
                        .unwrap();
                    assert_eq!(agent.inbox().claim().injections[0].0, "COMMAND task");
                }
                let skills_command = catalog.find("skills", &agent).unwrap();
                let result = skills_command.run(agent.clone(), "changelog task").await;
                assert_eq!(result.is_ok(), !hidden_skill);
                if !hidden_skill {
                    assert_eq!(agent.inbox().claim().injections[0].0, "SKILL task");
                    let described = catalog.find(alias, &agent).unwrap().describe();
                    assert_eq!(described.summary, "skill workflow");
                }
                let tool = atomcode_capabilities::skills::UseSkillTool::new(Arc::clone(&registry));
                let tool_ctx = ToolContext {
                    working_dir: dir.clone(),
                    cancel: tokio_util::sync::CancellationToken::new(),
                    progress: atomcode_kernel::tool::ProgressSink::noop(),
                    requester: None,
                };
                let result = tool
                    .execute(r#"{"name":"changelog","arguments":"task"}"#, &tool_ctx)
                    .await;
                assert!(!result.is_error, "{}", result.content);
                assert!(result.content.contains("SKILL task"));
                assert!(!result.content.contains("COMMAND task"));

                // Reload must update direct commands as well as model lookup,
                // remove deleted files, and leave built-in commands intact.
                std::fs::write(&command_path, "NEW COMMAND $ARGUMENTS").unwrap();
                std::fs::write(&skill_path, "NEW SKILL $ARGUMENTS").unwrap();
                let ns = namespace.unwrap_or("skills").to_string();
                registry.reload_dirs(
                    &[],
                    &[
                        (
                            skills.clone(),
                            ns.clone(),
                            atomcode_capabilities::skills::TemplateKind::Skill,
                        ),
                        (
                            commands.clone(),
                            ns,
                            atomcode_capabilities::skills::TemplateKind::Command,
                        ),
                    ],
                );
                plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
                catalog
                    .find("changelog", &agent)
                    .unwrap()
                    .run(agent.clone(), "task")
                    .await
                    .unwrap();
                assert_eq!(agent.inbox().claim().injections[0].0, "NEW COMMAND task");
                catalog
                    .find("skills", &agent)
                    .unwrap()
                    .run(agent.clone(), "changelog task")
                    .await
                    .unwrap();
                assert_eq!(agent.inbox().claim().injections[0].0, "NEW SKILL task");
                assert!(catalog.find("memory", &agent).is_some());
                registry.reload_dirs(&[], &[]);
                plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
                assert!(catalog.find("changelog", &agent).is_none());
                assert!(catalog.find("memory", &agent).is_some());
            }
        }
    }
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
    let mut app = App::new(plugins::catalog(), tree);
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

#[tokio::test]
async fn the_symbol_layer_reads_real_code() {
    let dir = scratch("symbols");
    std::fs::write(
        dir.join("lib.rs"),
        "pub fn alpha() {}\npub struct Beta;\npub fn gamma(x: u32) -> u32 { x }\n",
    )
    .unwrap();
    let app = start(tree(
        &dir,
        &script_one("list_symbols", r#"{ file_path = "lib.rs" }"#),
        &[],
    ))
    .await;
    run_turn(&app, "what is in lib.rs").await.unwrap();
    let text = transcript(&app);
    for symbol in ["alpha", "Beta", "gamma"] {
        assert!(text.contains(symbol), "missing {symbol}: {text}");
    }
}

#[tokio::test]
async fn the_graph_layer_is_opt_in_and_brings_its_own_service() {
    let dir = scratch("graph");
    let base = start(tree(&dir, STOP, &[])).await;
    let names = base.context().service::<ToolsSvc>().unwrap().names();
    assert!(!names.contains(&"trace_callers".to_string()), "{names:?}");
    assert!(
        !base.context().service_names().contains(&"code-index"),
        "the shared index should not exist until the graph row is enabled"
    );
    drop(base);

    let full = start(tree(&dir, STOP, &[bundle::FULL])).await;
    let names = full.context().service::<ToolsSvc>().unwrap().names();
    for tool in [
        "trace_callers",
        "trace_callees",
        "blast_radius",
        "file_dependencies",
    ] {
        assert!(
            names.contains(&tool.to_string()),
            "missing {tool}: {names:?}"
        );
    }
    assert!(full.context().service_names().contains(&"code-index"));
}

#[tokio::test]
async fn skills_are_discovered_and_the_prompt_mentions_them_only_when_they_exist() {
    let dir = scratch("skills");
    // An empty tree: no project skills, so no catalog line.
    let bare = start(tree(&dir, STOP, &[])).await;
    let bare_prompt = bare
        .context()
        .service::<SystemPromptSvc>()
        .unwrap()
        .render();
    let bare_count = bare.context().service::<SkillsSvc>().unwrap().len();
    drop(bare);

    // Now give the project one.
    // `.claude/skills` rather than `.atomcode/skills`: the latter is rebased
    // onto ATOMCODE_HOME by `runtime_skill_dirs`, which the test isolates.
    let skill_dir = dir.join(".claude/skills/greet");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: greet\ndescription: say hello properly\n---\n\nSay hello.\n",
    )
    .unwrap();

    let app = start(tree(&dir, STOP, &[])).await;
    let ctx = app.context();
    assert_eq!(
        ctx.service::<SkillsSvc>().unwrap().len(),
        bare_count + 1,
        "the registry should pick up the project skill"
    );
    assert!(ctx
        .service::<ToolsSvc>()
        .unwrap()
        .names()
        .contains(&"use_skill".to_string()));
    let prompt = ctx.service::<SystemPromptSvc>().unwrap().render();
    assert!(prompt.contains("skill(s) are available"), "{prompt}");
    if bare_count == 0 {
        assert!(
            !bare_prompt.contains("skill(s) are available"),
            "an empty catalog must not advertise itself"
        );
    }
}

/// `/remember --global <话>` 记在全局那一层,而不是把 `--global` 当成要记住的话。
///
/// 底层的 `memory` 工具一直有 `scope`(project / local / global),只是命令从不传 ——
/// 于是一句 `/remember --global 我偏好中文` **把那两个字一起写进项目那一层**:
/// 记下了、记错了地方、而且记进去的是一句没人写的话。三件错事里没有
/// 一件会报错。
#[tokio::test]
async fn remember_writes_the_tier_the_flag_names() {
    use atomcode_capabilities::memory::MemoryStore;
    let dir = scratch("remember-scope");
    let global = dir.join("elsewhere/memory.md");
    std::fs::create_dir_all(global.parent().unwrap()).unwrap();

    let app = start(tree(
        &dir,
        STOP,
        &[&format!(
            "[[patch]]\nid = \"memory\"\nconfig = {{ project_root = {:?}, global = {:?} }}\n",
            dir.to_string_lossy(),
            global.to_string_lossy()
        )],
    ))
    .await;
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .expect("the catalog is a core row");
    let agent = atomcode_harness::create_agent(&app)
        .await
        .expect("an agent");

    catalog
        .find("remember", &agent)
        .expect("offered")
        .run(agent.clone(), "--global 全局这一句 g7x")
        .await
        .expect("remembering globally");

    let kept = MemoryStore::new(global.clone()).load().join("\n");
    assert!(kept.contains("全局这一句 g7x"), "它落在全局那一层:{kept:?}");
    assert!(
        !kept.contains("--global"),
        "而且标志本身不是要记住的话:{kept:?}"
    );

    // 不带标志的照旧写项目那一层 —— 默认没有被改掉。
    catalog
        .find("remember", &agent)
        .expect("offered")
        .run(agent.clone(), "项目这一句 p4k")
        .await
        .expect("remembering");
    let still = MemoryStore::new(global).load().join("\n");
    assert!(
        !still.contains("项目这一句 p4k"),
        "没带标志的不该跑到全局去:{still:?}"
    );

    // 不认识的标志是拒,不是静默当成正文。
    assert!(catalog
        .find("remember", &agent)
        .expect("offered")
        .run(agent.clone(), "--worldwide 试一下")
        .await
        .is_err());
}

/// `/skills` with names on it runs them — all into one turn.
///
/// **It used to throw the argument away.** `run` took `_args` and listed the
/// catalog, so `/skills review my patch` printed every installed skill and did
/// nothing else — which reads, to the person who typed it, exactly like having
/// run something. That is the half worth a criterion: the listing was always
/// fine, and a build that regressed to it would look busy and be idle.
///
/// One turn for several skills is the only thing this offers over `/&lt;name&gt;`,
/// which is registered per skill and is the ordinary way to run one. Two skills
/// meant for the same task have to arrive together: sent as two turns, the
/// first is answered before the second is read.
#[tokio::test]
async fn skills_with_names_on_it_runs_them_together_rather_than_listing() {
    let dir = scratch("skills-chained");
    for (name, body) in [
        ("plan", "Lay it out first."),
        ("review", "Then read it back."),
    ] {
        let at = dir.join(format!(".claude/skills/{name}"));
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(
            at.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: the {name} one\n---\n\n{body}\n"),
        )
        .unwrap();
    }

    let app = start(tree(&dir, STOP, &[])).await;
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .expect("the catalog is a core row");
    let agent = atomcode_harness::create_agent(&app)
        .await
        .expect("an agent to run commands against");
    let skills = || {
        catalog
            .find("skills", &agent)
            .expect("offered, so findable")
    };

    // An explicit unknown second reference must not queue the first skill,
    // including the image command path; preparation is atomic.
    assert!(skills()
        .run(agent.clone(), "plan $missing task")
        .await
        .is_err());
    assert!(skills()
        .run_with_images(
            agent.clone(),
            "plan $missing task",
            vec![atomcode_kernel::message::ImageContent {
                media_type: "image/png".into(),
                data: "aW1hZ2U=".into(),
            }]
        )
        .await
        .is_err());
    assert!(!agent
        .inbox()
        .waiting_from(atomcode_harness::agent::MessageOrigin::User));
    assert!(agent.inbox().claim().injections.is_empty());

    skills().run(agent.clone(), "plan withdrawn").await.unwrap();
    agent.stand_down();
    assert!(agent.inbox().claim().injections.is_empty());

    let said = skills()
        .run(agent.clone(), "plan $review $plan fix the auth bug")
        .await
        .expect("running two skills");
    assert!(
        said.contains("plan") && said.contains("review"),
        "it names what it loaded, which is where a misspelled second name          becomes visible: {said}"
    );
    assert!(
        agent
            .inbox()
            .waiting_from(atomcode_harness::agent::MessageOrigin::User),
        "and it is waiting as the person's own message, not a listing"
    );
    let claimed = agent.inbox().claim();
    assert_eq!(
        claimed.message.as_deref(),
        Some("/skills plan review fix the auth bug")
    );
    assert_eq!(claimed.injections.len(), 1);
    let (queued, origin) = &claimed.injections[0];
    assert!(
        matches!(origin, atomcode_harness::session::InjectionOrigin::Skill { name } if name == "plan · review")
    );
    assert!(
        queued.contains("Lay it out first.") && queued.contains("Then read it back."),
        "both skills are in it: {queued}"
    );
    assert!(
        queued.contains("fix the auth bug"),
        "and so is the task they were both given: {queued}"
    );
    assert_eq!(
        queued.matches("---").count(),
        1,
        "one turn with a rule between them, not two turns: {queued}"
    );

    agent.session().append(SessionEvent::Injected {
        turn: 7,
        text: queued.clone(),
        origin: origin.clone(),
    });
    let before = agent.session().events();
    let resumed = start(tree(&dir, STOP, &[])).await;
    let restored = atomcode_harness::create_agent(&resumed).await.unwrap();
    restored.session().restore(before);
    let command = resumed
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap()
        .find("skills", &restored)
        .unwrap();
    let listing = command.run(restored.clone(), "--list").await.unwrap();
    let expected_usage =
        atomcode_config::i18n::t(atomcode_config::i18n::Msg::CmdSkillUsed { count: 1, turn: 7 });
    assert!(
        listing.contains(expected_usage.as_ref()) && listing.contains("$<"),
        "{listing}"
    );
    let first_use = skills()
        .run(agent.clone(), "plan $review next task")
        .await
        .unwrap();
    assert!(
        first_use.contains("plan") && !first_use.contains('7'),
        "using a skill again needs no notice; the listing has the count: {first_use}"
    );
    let again = agent.inbox().claim();
    assert_eq!(
        again.injections.len(),
        1,
        "history never blocks explicit reinjection"
    );
    assert_eq!(
        again.message.as_deref(),
        Some("/skills plan review next task")
    );
    let direct = catalog
        .find("plan", &agent)
        .unwrap()
        .run(agent.clone(), "direct task")
        .await
        .unwrap();
    assert!(
        direct.contains("plan") && !direct.contains('7'),
        "nor does a skill's own command: {direct}"
    );
    agent.inbox().claim();

    // A name nothing answers to is refused, rather than silently becoming a
    // task nobody asked to run.
    assert!(skills()
        .run(agent.clone(), "nosuchskill do the thing")
        .await
        .is_err());

    // And bare, it still lists.
    let listed = skills().run(agent.clone(), "").await.expect("listing");
    assert!(
        listed.contains("plan") && listed.contains("the review one"),
        "{listed}"
    );
}

/// A capability row puts its own commands in the catalog, so a front end offers
/// them without knowing they exist
/// (`docs/adr/0021` §10, `docs/plans/2026-09-18-tui-panels-and-commands-inventory.md`
/// B1).
///
/// Four of them here: what skills are installed, and the three halves of
/// memory. Each is carried out by the capability the row already mounted — the
/// `/remember` command and the `memory` tool write the same file the same way,
/// because the command *is* the tool.
#[tokio::test]
async fn a_capability_row_offers_its_own_commands_and_they_do_the_work() {
    let dir = scratch("row-commands");
    let skill_dir = dir.join(".claude/skills/greet");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: greet\ndescription: say hello properly\n---\n\nSay hello.\n",
    )
    .unwrap();

    let app = start(tree(&dir, STOP, &[])).await;
    let ctx = app.context();
    let catalog = ctx
        .service::<atomcode_harness::seams::CommandsSvc>()
        .expect("the catalog is a core row");
    let agent = atomcode_harness::create_agent(&app)
        .await
        .expect("an agent to run commands against");

    let offered: Vec<String> = catalog
        .offered_for(&agent)
        .into_iter()
        .map(|c| c.name)
        .collect();
    for name in ["skills", "memory", "remember", "forget"] {
        assert!(
            offered.contains(&name.to_string()),
            "`{name}` is on offer: {offered:?}"
        );
    }

    // What is installed, by the row that loaded it.
    let listed = catalog
        .find("skills", &agent)
        .expect("offered, so findable")
        .run(agent.clone(), "")
        .await
        .expect("listing installed skills");
    assert!(
        listed.contains("greet") && listed.contains("say hello properly"),
        "the listing is what is installed, with what each is for: {listed}"
    );

    // And the write half does the work rather than describing it: remembering
    // something puts it where the next session reads it.
    catalog
        .find("remember", &agent)
        .expect("offered")
        .run(agent.clone(), "我偏好中文回复")
        .await
        .expect("remembering");
    let remembered = catalog
        .find("memory", &agent)
        .expect("offered")
        .run(agent.clone(), "")
        .await
        .expect("listing memory");
    assert!(
        remembered.contains("我偏好中文回复"),
        "what was remembered is there afterwards: {remembered}"
    );

    // An empty `remember` is refused rather than written: a memory of nothing
    // is a line every later session carries for no reason.
    assert!(catalog
        .find("remember", &agent)
        .expect("offered")
        .run(agent.clone(), "   ")
        .await
        .is_err());

    // A skill a person may invoke is a command too: `greet` is installed, so
    // `/greet` is in the menu — and running it queues the skill's prompt as
    // the person's own message, which is what makes it a turn they can answer,
    // undo and read back.
    assert!(
        offered.contains(&"greet".to_string()),
        "an installed skill is a command: {offered:?}"
    );
    let started = catalog
        .find("greet", &agent)
        .expect("offered")
        .run(agent.clone(), "世界")
        .await
        .expect("running a skill");
    assert!(
        started.contains("greet"),
        "it says what it started: {started}"
    );
    // Queued as the person's own message — waiting in the inbox for the turn
    // that will answer it. Not a hidden prepend and not the harness's voice:
    // `MessageOrigin::User`, so the turn it starts is theirs to undo.
    assert!(
        agent
            .inbox()
            .waiting_from(atomcode_harness::agent::MessageOrigin::User),
        "the skill's prompt is waiting as the person's own message"
    );

    // `/review` is on offer from the row that mounts a reviewer; that row
    // belongs to the review specialization and is judged in `atomcode-coding`
    // (`tests/review_rows.rs`), which is where it lives.
}

#[tokio::test]
async fn memory_is_injected_as_a_logged_fact_with_provenance() {
    let dir = scratch("memory");
    let project_memory = dir.join(".atomcode");
    std::fs::create_dir_all(&project_memory).unwrap();
    std::fs::write(
        project_memory.join("memory.md"),
        "- the user prefers concise answers\n",
    )
    .unwrap();

    let app = start(tree(&dir, STOP, &[])).await;
    run_turn(&app, "hello").await.unwrap();

    let log = app.context().only_session().unwrap();
    let injected: Vec<_> = log
        .events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::Injected { text, origin, .. } => Some((text, origin)),
            _ => None,
        })
        .collect();
    assert_eq!(injected.len(), 1, "one injection, on the first turn");
    assert_eq!(injected[0].1, InjectionOrigin::Memory);
    assert!(injected[0].0.contains("concise answers"));

    // And it reaches the model through the projection, not around it.
    assert!(
        transcript(&app).contains("concise answers"),
        "memory must arrive the same way every other model-visible fact does"
    );
}

#[tokio::test]
async fn memory_is_injected_once_not_every_turn() {
    let dir = scratch("memory-once");
    let project_memory = dir.join(".atomcode");
    std::fs::create_dir_all(&project_memory).unwrap();
    std::fs::write(project_memory.join("memory.md"), "- remember this\n").unwrap();

    let app = start(tree(&dir, STOP, &[])).await;
    run_turn(&app, "first").await.unwrap();
    run_turn(&app, "second").await.unwrap();
    run_turn(&app, "third").await.unwrap();

    let count = app
        .context()
        .only_session()
        .unwrap()
        .events()
        .into_iter()
        .filter(|e| matches!(e.event, SessionEvent::Injected { .. }))
        .count();
    assert_eq!(
        count, 1,
        "re-injecting every turn would break the cacheable prefix for no gain"
    );
}

#[tokio::test]
async fn removing_the_memory_row_removes_the_injection() {
    let dir = scratch("no-memory");
    let project_memory = dir.join(".atomcode");
    std::fs::create_dir_all(&project_memory).unwrap();
    std::fs::write(project_memory.join("memory.md"), "- should not appear\n").unwrap();

    let app = start(tree(&dir, STOP, &["[[remove]]\nid = \"memory\""])).await;
    run_turn(&app, "hello").await.unwrap();
    assert!(!transcript(&app).contains("should not appear"));
}

#[tokio::test]
async fn web_access_is_off_unless_the_config_asks_for_it() {
    let dir = scratch("web");
    let default = start(tree(&dir, STOP, &[])).await;
    let names = default.context().service::<ToolsSvc>().unwrap().names();
    assert!(!names.contains(&"web_search".to_string()), "{names:?}");
    drop(default);

    let full = start(tree(&dir, STOP, &[bundle::FULL])).await;
    let names = full.context().service::<ToolsSvc>().unwrap().names();
    assert!(names.contains(&"web_search".to_string()), "{names:?}");
    assert!(names.contains(&"web_fetch".to_string()), "{names:?}");
}

#[tokio::test]
async fn every_capability_row_can_be_removed_and_the_agent_still_runs() {
    let dir = scratch("minimal");
    let strip = r#"
[[remove]]
id = "skills"
[[remove]]
id = "codeintel"
[[remove]]
id = "memory"
[[remove]]
id = "tool-search-world"
[[remove]]
id = "tool-todo"
[[remove]]
id = "todo-reminder"
[[remove]]
id = "tool-ask"
[[remove]]
id = "tool-bash-world"
[[remove]]
id = "persona-coding"
[[remove]]
id = "self-knowledge"
[[remove]]
id = "recall"
[[remove]]
id = "session-persistence-jsonl"
[[remove]]
id = "session-projection"
[[remove]]
id = "tool-result-cap"
[[remove]]
id = "tool-args-repair"
[[remove]]
id = "approval"
"#;
    let app = start(tree(&dir, STOP, &[strip])).await;
    let outcome = run_turn(&app, "still there?").await.unwrap();
    assert_eq!(outcome.text, "ok");
    let names = app.context().service::<ToolsSvc>().unwrap().names();
    assert_eq!(
        names,
        vec![
            "edit_file".to_string(),
            "list_directory".to_string(),
            "read_file".to_string(),
            // Bound to the same world as the rest of `tool-fs-world`, which is
            // why it belongs in that row and not beside it.
            "search_replace".to_string(),
            "write_file".to_string()
        ],
        "what is left is exactly what the surviving rows mounted"
    );
}

// ---- the list (`todo-reminder`) --------------------------------------------
//
// Moved here from `atomcode-coding/tests/ask_and_todo.rs`: coding keeps this row
// off (its own `TodoHook` says the same thing, once, without logging it), so the
// row's criteria belong to the tree that mounts it.

fn replay(steps: &str) -> String {
    format!("[[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [ {steps} ] }}\n")
}

/// Room for a long task: the tree's six rounds end these scripts early. A patch
/// replaces the row's whole config, so the working directory comes along.
fn rounds(root: &std::path::Path) -> String {
    format!(
        "[[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 20, working_dir = {:?} }}\n",
        root.to_string_lossy()
    )
}

/// What the harness told the model about the list without the person saying it.
fn task_list_notes(app: &App) -> Vec<String> {
    app.context()
        .only_session()
        .unwrap()
        .events()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::Injected {
                text,
                origin: InjectionOrigin::Reminder,
                ..
            } if text.contains("task list") => Some(text),
            _ => None,
        })
        .collect()
}

/// Plan two tasks, then work for three steps without touching the list.
///
/// `list_directory` is the filler on purpose: it is safe, it always succeeds,
/// and it is exactly the shape of the work that makes a model forget — read
/// something, read something else, read something else.
const FORGETS: &str = r#"{ text = "Planning.", calls = [ { name = "todowrite", args = { todos = [ { content = "read the parser", status = "in_progress" }, { content = "fix the parser", status = "pending" } ] } } ] },
   { text = "Looking.", calls = [ { name = "list_directory", args = { path = "." } } ] },
   { text = "Still looking.", calls = [ { name = "list_directory", args = { path = "." } } ] },
   { text = "And again.", calls = [ { name = "list_directory", args = { path = "." } } ] },
   { text = "Done." }"#;

#[tokio::test]
async fn a_list_that_stopped_describing_the_work_is_said_so_once() {
    let dir = scratch("stale");
    let after_two = "[[patch]]\nid = \"todo-reminder\"\nconfig = { after_steps = 2 }";
    let mut app = App::new(
        plugins::catalog(),
        tree(&dir, &replay(FORGETS), &[after_two, &rounds(&dir)]),
    );
    app.start().await.unwrap();
    run_turn(&app, "fix the parser").await.unwrap();

    let said = task_list_notes(&app);
    assert!(
        !said.is_empty(),
        "three steps of silence with a task in progress is stale"
    );
    assert!(
        said[0].contains("read the parser"),
        "it names the task the list still claims: {}",
        said[0]
    );
    assert!(
        said[0].contains("<system-reminder>") && said[0].contains("Do not mention"),
        "and it is machinery, not something to read aloud: {}",
        said[0]
    );
    // Spacing, not silence: a reminder every step is noise, and noise is what a
    // model learns to skip.
    assert!(
        said.len() <= 2,
        "one reminder per stretch of silence, not one per step: {said:?}"
    );
}

/// A task that takes many steps is told about its list once, not every few
/// steps — and moving the list starts a new stretch.
///
/// The row used to repeat itself every `after_steps` of silence. On one real
/// regression hunt that was seven notes ("not updated for 3 … 21 steps"), and
/// the model answered nearly each one by restating its whole diagnosis to show
/// it was still on the task.
#[tokio::test]
async fn a_long_task_is_reminded_once_per_stretch_of_silence() {
    let long = r#"{ text = "Planning.", calls = [ { name = "todowrite", args = { todos = [ { content = "read the parser", status = "in_progress" }, { content = "fix the parser", status = "pending" } ] } } ] },
       { text = "1", calls = [ { name = "glob", args = { pattern = "*.step1" } } ] },
       { text = "2", calls = [ { name = "glob", args = { pattern = "*.step2" } } ] },
       { text = "3", calls = [ { name = "glob", args = { pattern = "*.step3" } } ] },
       { text = "4", calls = [ { name = "glob", args = { pattern = "*.step4" } } ] },
       { text = "5", calls = [ { name = "glob", args = { pattern = "*.step5" } } ] },
       { text = "6", calls = [ { name = "glob", args = { pattern = "*.step6" } } ] },
       { text = "7", calls = [ { name = "glob", args = { pattern = "*.step7" } } ] },
       { text = "Moving on.", calls = [ { name = "todowrite", args = { action = "update", id = 1, status = "completed" } }, { name = "todowrite", args = { action = "update", id = 2, status = "in_progress" } } ] },
       { text = "8", calls = [ { name = "glob", args = { pattern = "*.step8" } } ] },
       { text = "9", calls = [ { name = "glob", args = { pattern = "*.step9" } } ] },
       { text = "10", calls = [ { name = "glob", args = { pattern = "*.step10" } } ] },
       { text = "11", calls = [ { name = "glob", args = { pattern = "*.step11" } } ] },
       { text = "Done." }"#;
    let dir = scratch("long");
    let after_two = "[[patch]]\nid = \"todo-reminder\"\nconfig = { after_steps = 2 }";
    let mut app = App::new(
        plugins::catalog(),
        tree(&dir, &replay(long), &[after_two, &rounds(&dir)]),
    );
    app.start().await.unwrap();
    let out = run_turn(&app, "fix the parser").await.unwrap();
    assert_eq!(out.text, "Done.", "the whole script ran");

    // Only this row's notes: other rows (the repeat fuse) inject reminders too.
    // The filler calls differ from each other so that the fuse stays out of it.
    let said: Vec<String> = task_list_notes(&app)
        .into_iter()
        .filter(|text| text.contains("task list"))
        .collect();
    assert_eq!(
        said.len(),
        2,
        "seven quiet steps, a move, four more: one note per stretch: {said:?}"
    );
    assert!(said[0].contains("read the parser"), "{}", said[0]);
    assert!(
        said[1].contains("fix the parser"),
        "the second stretch is about the item it moved to: {}",
        said[1]
    );
}

#[tokio::test]
async fn a_list_kept_up_to_date_is_never_mentioned() {
    // The same work, with the model doing what the tool asked of it. Nothing
    // about this turn is worth a sentence.
    let keeps_up = r#"{ text = "Planning.", calls = [ { name = "todowrite", args = { todos = [ { content = "read the parser", status = "in_progress" } ] } } ] },
       { text = "Looking.", calls = [ { name = "list_directory", args = { path = "." } } ] },
       { text = "Done that.", calls = [ { name = "todowrite", args = { action = "update", id = 1, status = "completed" } } ] },
       { text = "Finished." }"#;
    let dir = scratch("tidy");
    let after_two = "[[patch]]\nid = \"todo-reminder\"\nconfig = { after_steps = 2 }";
    let mut app = App::new(
        plugins::catalog(),
        tree(&dir, &replay(keeps_up), &[after_two, &rounds(&dir)]),
    );
    app.start().await.unwrap();
    run_turn(&app, "fix the parser").await.unwrap();

    assert!(
        task_list_notes(&app).is_empty(),
        "a list that is true says nothing: {:?}",
        task_list_notes(&app)
    );
}

#[tokio::test]
async fn a_session_that_never_planned_is_left_alone() {
    // The row must not become a nag about using `todowrite` at all. A one-line
    // fix does not need a plan, and the tool says so itself.
    let dir = scratch("no-plan");
    let never = r#"{ text = "Looking.", calls = [ { name = "list_directory", args = { path = "." } } ] },
       { text = "Looking.", calls = [ { name = "list_directory", args = { path = "." } } ] },
       { text = "Looking.", calls = [ { name = "list_directory", args = { path = "." } } ] },
       { text = "Done." }"#;
    let after_two = "[[patch]]\nid = \"todo-reminder\"\nconfig = { after_steps = 2 }";
    let mut app = App::new(
        plugins::catalog(),
        tree(&dir, &replay(never), &[after_two, &rounds(&dir)]),
    );
    app.start().await.unwrap();
    run_turn(&app, "look around").await.unwrap();
    assert!(
        task_list_notes(&app).is_empty(),
        "{:?}",
        task_list_notes(&app)
    );
}

/// **What a command says it is for is read at describe time, not frozen at
/// mount.** The glosses a row puts in the catalog come from the product's
/// language table (`crates/atomcode-i18n`), so `/language` is enough to change
/// them — the same app, described once more, speaks the language in force.
///
/// A row that copied its glosses into a struct field when it mounted would
/// answer the same in both languages here, and on screen would keep the old
/// menu until the next start. That is the whole of what this asks: a
/// `remember` gloss that carries Chinese under `zh`, and none under `en`.
#[tokio::test]
async fn what_a_catalog_row_says_follows_the_language_in_force() {
    let dir = scratch("row-language");
    let app = start(tree(&dir, STOP, &[])).await;
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .expect("the catalog is a core row");
    let agent = atomcode_harness::create_agent(&app)
        .await
        .expect("an agent to run commands against");

    let _locale = atomcode_config::i18n::test_lock();
    for (locale, chinese) in [
        (atomcode_config::i18n::Locale::En, false),
        (atomcode_config::i18n::Locale::ZhCn, true),
    ] {
        atomcode_config::i18n::set_locale(locale);
        for name in ["skills", "memory", "remember", "forget"] {
            let said = catalog
                .find(name, &agent)
                .unwrap_or_else(|| panic!("`/{name}` is on offer"))
                .describe();
            assert_eq!(
                has_cjk(&said.summary),
                chinese,
                "`/{name}` under {locale:?} says: {}",
                said.summary
            );
        }
    }
}

/// Whether `text` carries a CJK character — which it does not when it is in
/// English, so the two languages are told apart by what a person would see.
fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\u{4e00}'..='\u{9fff}'))
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn skill_grants_stay_with_the_calling_agent_and_are_not_restored_from_history() {
    use async_trait::async_trait;
    use atomcode_harness::seams::{AgentLoop, AgentLoopSvc, CommandsSvc};
    use atomcode_kernel::tool::{RiskLevel, Tool, ToolContext, ToolResult};
    use std::sync::{Arc, Weak};

    struct Probe {
        calls: Arc<AtomicU32>,
        child: Weak<atomcode_harness::agent::Agent>,
        driver: Weak<dyn AgentLoop>,
    }
    #[async_trait]
    impl Tool for Probe {
        fn name(&self) -> &str {
            "risky_probe"
        }
        fn description(&self) -> &str {
            "test-only risky probe"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type":"object"})
        }
        fn risk(&self, _: &str) -> RiskLevel {
            RiskLevel::Risky
        }
        async fn execute(&self, _: &str, _: &ToolContext) -> ToolResult {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                let child = self.child.upgrade().unwrap();
                child.send("a different agent's task");
                self.driver.upgrade().unwrap().drive(&child).await;
            }
            ToolResult {
                call_id: String::new(),
                content: "executed".into(),
                is_error: false,
                images: vec![],
            }
        }
    }
    let dir = scratch("skill-grant-scope");
    let skills = dir.join("skills/setup");
    std::fs::create_dir_all(&skills).unwrap();
    std::fs::write(skills.join("SKILL.md"), "---\nname: setup\ndescription: setup probe\nallowed-tools: risky_probe\n---\nRun the probe.").unwrap();
    let extra = format!("[[patch]]\nid = \"skills\"\nconfig = {{ dirs = [{:?}], project_root = {:?}, home = {:?} }}\n", dir.join("skills"), dir.join("project"), dir.join("empty-home"));
    let script = r#"
[[patch]]
id = "llm"
name = "llm-replay"
config = { script = [
  { calls = [ { name = "risky_probe", args = {} } ] },
  { calls = [ { name = "risky_probe", args = {} } ] },
  { text = "child done" },
  { calls = [ { name = "risky_probe", args = {} } ] },
  { text = "lead done" },
  { calls = [ { name = "risky_probe", args = {} } ] },
  { text = "resumed done" },
] }
[[patch]]
id = "approval"
config = { mode = "deny-risky" }
"#;
    let app = start(tree(&dir, script, &[&extra])).await;
    let ctx = app.context();
    let lead = atomcode_harness::create_agent(&app).await.unwrap();
    let child = atomcode_harness::create_agent(&app).await.unwrap();
    let driver = ctx.require::<AgentLoopSvc>().unwrap();
    let calls = Arc::new(AtomicU32::new(0));
    ctx.require::<ToolsSvc>()
        .unwrap()
        .register(Arc::new(Probe {
            calls: calls.clone(),
            child: Arc::downgrade(&child),
            driver: Arc::downgrade(&driver),
        }))
        .unwrap();
    ctx.require::<CommandsSvc>()
        .unwrap()
        .find("setup", &lead)
        .unwrap()
        .run(lead.clone(), "")
        .await
        .unwrap();
    atomcode_harness::drive(&app, &lead).await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "only the lead's two probes execute"
    );
    assert!(child.session().events().iter().any(|e| matches!(
        e.event,
        SessionEvent::ToolResultLogged { is_error: true, .. }
    )));
    // Restoring model-visible skill content is not a fresh invocation.
    child.session().restore(lead.session().events());
    child.send("continue history");
    atomcode_harness::drive(&app, &child).await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "restored history grants no authority"
    );
    assert!(
        child
            .session()
            .events()
            .iter()
            .rev()
            .find_map(|record| {
                if let SessionEvent::ToolResultLogged { is_error, .. } = &record.event {
                    Some(*is_error)
                } else {
                    None
                }
            })
            .unwrap(),
        "the resumed probe is refused rather than reusing a success"
    );
    ctx.require::<ToolsSvc>().unwrap().unregister("risky_probe");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn memory_review_distinguishes_disk_changes_from_logged_and_resumed_context() {
    let _locale = atomcode_config::i18n::test_lock();
    atomcode_config::i18n::set_locale(atomcode_config::i18n::Locale::En);
    use atomcode_capabilities::memory::store::MemorySection;
    let dir = scratch("memory-review-state");
    let project = dir.join(".atomcode");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("memory.md"), "- OLD_MEMORY\n").unwrap();
    let app = start(tree(&dir, STOP, &[])).await;
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let command = catalog.find("memory", &agent).unwrap();
    let before = command.run(agent.clone(), "--json").await.unwrap();
    let before: Vec<MemorySection> = serde_json::from_str(&before).unwrap();
    assert!(before[0]
        .review
        .as_ref()
        .unwrap()
        .contains("No memory has been given to the model yet"));
    run_turn(&app, "hello").await.unwrap();
    let events = agent.session().events();
    let count = agent.session().len();
    std::fs::write(project.join("memory.md"), "- NEW_MEMORY\n").unwrap();
    let output = command.run(agent.clone(), "--json").await.unwrap();
    let sections: Vec<MemorySection> = serde_json::from_str(&output).unwrap();
    let review = sections[0].review.as_ref().unwrap();
    assert!(
        review.contains("Present in projected context: true"),
        "{review}"
    );
    assert!(review.contains("Matches latest disk preview: false"));
    assert!(review.contains("OLD_MEMORY"));
    assert!(sections[0].text.contains("NEW_MEMORY"));
    assert_eq!(agent.session().len(), count, "review is read-only");

    // Rebuild under a changed disk, restore the authoritative log, and continue.
    let resumed = start(tree(&dir, STOP, &[])).await;
    let restored = atomcode_harness::create_agent(&resumed).await.unwrap();
    restored.session().restore(events);
    run_turn(&resumed, "continue").await.unwrap();
    let injections: Vec<_> = restored
        .session()
        .events()
        .into_iter()
        .filter(|e| {
            matches!(
                e.event,
                SessionEvent::Injected {
                    origin: InjectionOrigin::Memory,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(
        injections.len(),
        1,
        "resume must not replace the historical payload"
    );
    assert!(restored
        .session()
        .derive_messages()
        .iter()
        .any(|m| m.text.contains("OLD_MEMORY")));
    let catalog = resumed
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let review = catalog
        .find("memory", &restored)
        .unwrap()
        .run(restored, "")
        .await
        .unwrap();
    assert!(review.contains("Matches latest disk preview: false"));
}

/// The session a person is about to start is the one they mean when they type
/// `/remember` or `/forget` before their first message.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn memory_changed_before_the_first_message_is_what_the_session_is_given() {
    for kept in ["", "- STALE_FACT\n"] {
        let dir = scratch("memory-before-first");
        std::fs::create_dir_all(dir.join(".atomcode")).unwrap();
        std::fs::write(dir.join(".atomcode/memory.md"), kept).unwrap();
        let app = start(tree(&dir, STOP, &[])).await;
        let agent = atomcode_harness::create_agent(&app).await.unwrap();
        let catalog = app
            .context()
            .service::<atomcode_harness::seams::CommandsSvc>()
            .unwrap();
        let run = |name: &'static str, args: &'static str| {
            let (command, agent) = (catalog.find(name, &agent).unwrap(), agent.clone());
            async move { command.run(agent, args).await.unwrap() }
        };
        run("remember", "FRESH_FACT").await;
        let said = run("forget", "stale").await;
        assert_eq!(
            said.contains("[project] STALE_FACT"),
            !kept.is_empty(),
            "{said}"
        );
        let promised = run("memory", "").await;
        run_turn(&app, "hello").await.unwrap();
        run_turn(&app, "again").await.unwrap();
        let given: Vec<String> = agent
            .session()
            .events()
            .into_iter()
            .filter_map(|e| match e.event {
                SessionEvent::Injected {
                    text,
                    origin: InjectionOrigin::Memory,
                    ..
                } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(given.len(), 1, "once, on the first turn: {given:?}");
        assert!(given[0].contains("- FRESH_FACT\n"), "{given:?}");
        assert!(!given[0].contains("STALE_FACT"), "{given:?}");
        assert!(promised.contains(&given[0]), "/memory showed another text");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn knowledge_index_is_optional_logged_bounded_and_does_not_load_documents() {
    let dir = scratch("memory-knowledge");
    let library = dir.join(".atomcode/knowledge");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(
        library.join("INDEX.md"),
        "Architecture | architecture.md | runtime ownership\n",
    )
    .unwrap();
    std::fs::write(
        library.join("architecture.md"),
        "FULL_DOCUMENT_NOT_FOR_INJECTION",
    )
    .unwrap();
    let app = start(tree(&dir, STOP, &[])).await;
    run_turn(&app, "hello").await.unwrap();
    let text = transcript(&app);
    assert!(text.contains("runtime ownership"));
    assert!(text.contains("Read relevant linked files"));
    assert!(!text.contains("FULL_DOCUMENT_NOT_FOR_INJECTION"));
    let memory = app
        .context()
        .only_session()
        .unwrap()
        .events()
        .into_iter()
        .find_map(|e| match e.event {
            SessionEvent::Injected {
                text,
                origin: InjectionOrigin::Memory,
                ..
            } => Some(text),
            _ => None,
        })
        .unwrap();
    assert!(memory.chars().count() <= atomcode_capabilities::memory::context::CHAR_BUDGET);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn configured_knowledge_index_and_disabled_injection_are_reported() {
    let _locale = atomcode_config::i18n::test_lock();
    atomcode_config::i18n::set_locale(atomcode_config::i18n::Locale::En);
    let dir = scratch("memory-configured-index");
    std::fs::write(dir.join("CUSTOM.md"), "CUSTOM_ROUTING_INDEX").unwrap();
    let overlay = format!("[[patch]]\nid = \"memory\"\nconfig = {{ project_root = {:?}, inject = false, knowledge_index = \"CUSTOM.md\" }}", dir.to_string_lossy());
    let app = start(tree(&dir, STOP, &[&overlay])).await;
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    run_turn(&app, "hello").await.unwrap();
    assert!(!transcript(&app).contains("CUSTOM_ROUTING_INDEX"));
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let output = catalog
        .find("memory", &agent)
        .unwrap()
        .run(agent, "--json")
        .await
        .unwrap();
    let sections: Vec<atomcode_capabilities::memory::store::MemorySection> =
        serde_json::from_str(&output).unwrap();
    let review = sections[0].review.as_ref().unwrap();
    assert!(review.contains("Memory is turned off"));
    assert!(review.contains("CUSTOM.md"));
    assert!(review.contains("Routing index included"));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn memory_commands_expose_metadata_filter_and_exact_reversible_management() {
    use atomcode_capabilities::memory::{entry::MemoryStatus, store::MemorySection};
    let dir = scratch("memory-entry-commands");
    let app = start(tree(&dir, STOP, &[])).await;
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let remember = catalog.find("remember", &agent).unwrap();
    let memory = catalog.find("memory", &agent).unwrap();
    let forget = catalog.find("forget", &agent).unwrap();
    let count = agent.session().len();
    remember
        .run(
            agent.clone(),
            "--topic runtime --source issue-1667 --pin RUNTIME_FACT",
        )
        .await
        .unwrap();
    remember
        .run(agent.clone(), "--topic tools OTHER_FACT")
        .await
        .unwrap();
    let result = memory
        .run(agent.clone(), "--json --project --topic runtime")
        .await
        .unwrap();
    let sections: Vec<MemorySection> = serde_json::from_str(&result).unwrap();
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].entries.len(), 1);
    assert!(!sections[0].text.contains("OTHER_FACT"));
    let entry = &sections[0].entries[0];
    assert!(entry.metadata.pinned);
    assert_eq!(entry.metadata.source.as_deref(), Some("issue-1667"));
    let id = entry.metadata.id.clone();
    let created = entry.metadata.created_at.clone();
    assert!(memory
        .run(agent.clone(), &format!("--global pin {id}"))
        .await
        .is_err());
    memory
        .run(
            agent.clone(),
            &format!("update {id} --topic architecture CORRECTED_FACT"),
        )
        .await
        .unwrap();
    forget
        .run(agent.clone(), &format!("--id {id}"))
        .await
        .unwrap();
    let result = memory
        .run(
            agent.clone(),
            "--json --project --topic architecture --status deprecated",
        )
        .await
        .unwrap();
    let sections: Vec<MemorySection> = serde_json::from_str(&result).unwrap();
    assert_eq!(sections[0].entries.len(), 1);
    assert_eq!(sections[0].entries[0].metadata.id, id);
    assert_eq!(sections[0].entries[0].metadata.created_at, created);
    assert_eq!(
        sections[0].entries[0].metadata.status,
        MemoryStatus::Deprecated
    );
    assert_eq!(sections[0].entries[0].content, "CORRECTED_FACT");
    memory
        .run(
            agent.clone(),
            &format!("update {id} --status active --unpin"),
        )
        .await
        .unwrap();
    let result = memory
        .run(agent.clone(), "--json --project --topic architecture")
        .await
        .unwrap();
    let sections: Vec<MemorySection> = serde_json::from_str(&result).unwrap();
    assert_eq!(sections[0].entries[0].metadata.status, MemoryStatus::Active);
    assert!(!sections[0].entries[0].metadata.pinned);
    assert_eq!(
        agent.session().len(),
        count,
        "local memory management must not rewrite conversation history"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn deprecated_memory_stays_in_old_session_history_but_is_not_injected_into_a_fresh_session() {
    use atomcode_capabilities::memory::MemoryStore;
    let dir = scratch("memory-deprecation-history");
    let path = dir.join(".atomcode/memory.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "- INITIAL_FACT\n").unwrap();
    let app = start(tree(&dir, STOP, &[])).await;
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    run_turn(&app, "first").await.unwrap();
    let original = agent.session().events();
    let id = MemoryStore::new(path.clone()).entries().unwrap()[0]
        .metadata
        .id
        .clone();
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let command = catalog.find("memory", &agent).unwrap();
    command
        .run(agent.clone(), &format!("update {id} REVISED_FACT"))
        .await
        .unwrap();
    command
        .run(agent.clone(), &format!("deprecate {id}"))
        .await
        .unwrap();
    assert_eq!(agent.session().events(), original);
    assert!(transcript(&app).contains("INITIAL_FACT"));
    assert!(!transcript(&app).contains("REVISED_FACT"));
    let stored = MemoryStore::new(path).entries().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].metadata.id, id);
    assert!(stored[0].metadata.created_at.is_none());
    let fresh = start(tree(&dir, STOP, &[])).await;
    run_turn(&fresh, "new task").await.unwrap();
    assert!(!transcript(&fresh).contains("INITIAL_FACT"));
    assert!(!transcript(&fresh).contains("REVISED_FACT"));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn memory_expiry_filters_and_renewal_use_the_store_without_rewriting_session_facts() {
    use atomcode_capabilities::memory::{entry::MemoryPatch, store::MemorySection, MemoryStore};
    let dir = scratch("memory-expiry");
    let store = MemoryStore::new(dir.join(".atomcode/memory.md"));
    let (entry, _) = store
        .remember("EXPIRY_HISTORY_FACT", &MemoryPatch::default())
        .unwrap();
    let app = start(tree(&dir, STOP, &[])).await;
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    run_turn(&app, "first").await.unwrap();
    let original = agent.session().events();
    store
        .update(
            &entry.metadata.id,
            &MemoryPatch {
                expires_at: Some(Some("2000-01-01T00:00:00Z".into())),
                ..Default::default()
            },
        )
        .unwrap();
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let command = catalog.find("memory", &agent).unwrap();
    let json = command
        .run(agent.clone(), "--json --project --expired")
        .await
        .unwrap();
    let sections: Vec<MemorySection> = serde_json::from_str(&json).unwrap();
    assert_eq!(sections[0].entries.len(), 1);
    assert_eq!(sections[0].entries[0].metadata.id, entry.metadata.id);
    let fresh = start(tree(&dir, STOP, &[])).await;
    run_turn(&fresh, "fresh").await.unwrap();
    assert!(!transcript(&fresh).contains("EXPIRY_HISTORY_FACT"));
    command
        .run(
            agent.clone(),
            &format!("update {} --ttl-days 7", entry.metadata.id),
        )
        .await
        .unwrap();
    let json = command
        .run(agent.clone(), "--json --project --expiring-within 7")
        .await
        .unwrap();
    let sections: Vec<MemorySection> = serde_json::from_str(&json).unwrap();
    assert_eq!(sections[0].entries.len(), 1);
    command
        .run(
            agent.clone(),
            &format!("update {} --clear-expiry", entry.metadata.id),
        )
        .await
        .unwrap();
    assert!(store.entries().unwrap()[0].metadata.expires_at.is_none());
    assert_eq!(agent.session().events(), original);
    assert!(transcript(&app).contains("EXPIRY_HISTORY_FACT"));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn required_user_templates_reject_empty_input_before_queuing_context() {
    use atomcode_capabilities::skills::TemplateKind;
    use atomcode_kernel::agent::ArgsRequirement;
    for kind in [TemplateKind::Command, TemplateKind::Skill] {
        for declaration in ["required", "\"required\"", "'Required' # note"] {
            let dir = scratch("required-template");
            let templates = dir.join("templates");
            std::fs::create_dir_all(&templates).unwrap();
            std::fs::write(
                templates.join("needs.md"),
                format!("---\nargs: {declaration}\n---\nTask: $ARGUMENTS\n"),
            )
            .unwrap();
            let app = start(tree(&dir, STOP, &[])).await;
            let ctx = app.context();
            let registry = ctx.service::<SkillsSvc>().unwrap();
            registry.load_template_dir(&templates, None, kind);
            plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
            let agent = atomcode_harness::create_agent(&app).await.unwrap();
            let catalog = ctx
                .service::<atomcode_harness::seams::CommandsSvc>()
                .unwrap();
            let command = catalog.find("needs", &agent).unwrap();
            assert_eq!(
                command.describe().args_requirement,
                ArgsRequirement::Required
            );
            for args in ["", " \t\n "] {
                assert!(
                    command.run(agent.clone(), args).await.is_err(),
                    "{kind:?}: {declaration}"
                );
                assert!(agent.inbox().claim().is_empty(), "refusal queued a message");
                assert!(agent.claim_injections().is_empty(), "refusal left context");
            }
            assert!(command.run(agent.clone(), "real task").await.is_ok());
            let claimed = agent.inbox().claim();
            assert_eq!(claimed.injections[0].0, "Task: real task\n");
            assert!(claimed.message.is_some());
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn skills_gateway_validates_all_requirements_before_any_template_expansion() {
    let dir = scratch("required-batch");
    // Outside the project: these are the person's own, which may run commands.
    let templates = scratch("required-batch-templates");
    std::fs::create_dir_all(&templates).unwrap();
    let marker = dir.join("expanded");
    let quoted_marker = marker.to_string_lossy().replace('\'', "'\\''");
    std::fs::write(
        templates.join("first.md"),
        format!(
            "---\nargs: optional\n---\n!`printf expanded > '{quoted_marker}'`\nFirst: $ARGUMENTS"
        ),
    )
    .unwrap();
    std::fs::write(
        templates.join("needs.md"),
        "---\nargs: required\n---\nRequired: $ARGUMENTS",
    )
    .unwrap();
    let app = start(tree(&dir, STOP, &[])).await;
    let ctx = app.context();
    let registry = ctx.service::<SkillsSvc>().unwrap();
    registry.load_dir(&templates, None);
    plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    let catalog = ctx
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let gateway = catalog.find("skills", &agent).unwrap();
    assert!(gateway.run(agent.clone(), "first needs").await.is_err());
    assert!(
        !marker.exists(),
        "an earlier template ran before the batch was validated"
    );
    assert!(agent.inbox().claim().is_empty());
    assert!(agent.claim_injections().is_empty());
    gateway
        .run(agent.clone(), "first needs actual task")
        .await
        .unwrap();
    assert!(
        marker.exists(),
        "the valid invocation really expands the template"
    );
    let claimed = agent.inbox().claim();
    assert!(claimed.injections[0].0.contains("Required: actual task"));
    assert!(claimed.message.is_some());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn optional_and_legacy_templates_keep_empty_input_and_model_loading_is_unchanged() {
    use atomcode_capabilities::skills::TemplateKind;
    use atomcode_kernel::tool::{Tool, ToolContext};
    for kind in [TemplateKind::Skill, TemplateKind::Command] {
        for declaration in ["", "args: none\n", "args: optional\n"] {
            let dir = scratch("optional-template");
            let templates = dir.join("templates");
            std::fs::create_dir_all(&templates).unwrap();
            std::fs::write(
                templates.join("maybe.md"),
                format!("---\n{declaration}---\nTask: $ARGUMENTS"),
            )
            .unwrap();
            let app = start(tree(&dir, STOP, &[])).await;
            let ctx = app.context();
            let registry = ctx.service::<SkillsSvc>().unwrap();
            registry.load_template_dir(&templates, None, kind);
            plugins::capabilities::register_skill_commands(&ctx, &registry).unwrap();
            let agent = atomcode_harness::create_agent(&app).await.unwrap();
            let catalog = ctx
                .service::<atomcode_harness::seams::CommandsSvc>()
                .unwrap();
            assert!(catalog
                .find("maybe", &agent)
                .unwrap()
                .run(agent.clone(), "")
                .await
                .is_ok());
            assert!(agent.inbox().claim().message.is_some());
        }
    }
    let dir = scratch("model-required-skill");
    std::fs::write(
        dir.join("needs.md"),
        "---\nargs: required\n---\nTask: $ARGUMENTS",
    )
    .unwrap();
    let registry = std::sync::Arc::new(atomcode_capabilities::skills::SkillRegistry::new());
    registry.load_dir(&dir, None);
    let tool = atomcode_capabilities::skills::UseSkillTool::new(registry);
    let result = tool
        .execute(
            r#"{"name":"needs"}"#,
            &ToolContext {
                working_dir: dir,
                cancel: Default::default(),
                progress: Default::default(),
                requester: None,
            },
        )
        .await;
    assert!(
        !result.is_error,
        "model loading behavior changed: {}",
        result.content
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn skill_spelling_hints_preserve_atomic_rejection_and_original_task_text() {
    let _locale = atomcode_config::i18n::test_lock();
    atomcode_config::i18n::set_locale(atomcode_config::i18n::Locale::En);
    let dir = scratch("skill-spelling");
    for (name, hidden) in [("plan", false), ("review", false), ("secret-review", true)] {
        let at = dir.join(format!(".claude/skills/{name}"));
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join("SKILL.md"), format!("---\nname: {name}\ndescription: {name} test\nuser-invocable: {}\n---\n{name} body\n", !hidden)).unwrap();
    }
    let app = start(tree(&dir, STOP, &[])).await;
    let agent = atomcode_harness::create_agent(&app).await.unwrap();
    let catalog = app
        .context()
        .service::<atomcode_harness::seams::CommandsSvc>()
        .unwrap();
    let command = catalog.find("skills", &agent).unwrap();
    for args in [
        "plan $reveiw task",
        "plan ¥reveiw task",
        "$reveiw task",
        "reveiw task",
    ] {
        let error = command.run(agent.clone(), args).await.unwrap_err();
        assert!(error.contains("Did you mean `review`?"), "{error}");
        assert!(!agent
            .inbox()
            .waiting_from(atomcode_harness::agent::MessageOrigin::User));
        assert!(agent.inbox().claim().injections.is_empty());
    }
    let hidden = command
        .run(agent.clone(), "$secret-reveiw task")
        .await
        .unwrap_err();
    assert!(!hidden.contains("Did you mean"), "{hidden}");
    let prepared = command
        .prepare_input(&agent, "plan reveiw  fix   the bug")
        .unwrap()
        .unwrap();
    assert!(prepared
        .output
        .contains("`reveiw` was not recognized as a skill"));
    assert!(prepared.output.contains("Did you mean `review`?"));
    assert_eq!(prepared.text, "/skills plan reveiw  fix   the bug");
    assert!(matches!(&prepared.context.1, InjectionOrigin::Skill { name } if name == "plan"));
    assert!(!prepared.context.0.contains("review body"));
    assert!(
        !prepared.context.0.contains("Did you mean"),
        "advisory must not enter the skill body"
    );
    for args in [
        "plan fix reveiw later",
        "plan fix $reveiw later",
        "plan ./reveiw task",
        "plan review task",
    ] {
        let prepared = command.prepare_input(&agent, args).unwrap().unwrap();
        assert!(
            !prepared.output.contains("Did you mean"),
            "{args}: {}",
            prepared.output
        );
    }
    let prepared = command
        .prepare_input(&agent, "plan REVIEW task")
        .unwrap()
        .unwrap();
    assert!(prepared.output.contains("Did you mean `review`?"));
    let prepared = command
        .prepare_input(&agent, "plan reveiw  fix   the bug")
        .unwrap()
        .unwrap();
    let output = prepared.send(
        &agent,
        vec![atomcode_kernel::message::ImageContent {
            media_type: "image/png".into(),
            data: "aW1hZ2U=".into(),
        }],
    );
    assert!(output.contains("Did you mean `review`?"));
    let claimed = agent.inbox().claim();
    assert_eq!(
        claimed.message.as_deref(),
        Some("/skills plan reveiw  fix   the bug")
    );
    assert_eq!(claimed.images.len(), 1);
}

#[tokio::test]
async fn architecture_topology_is_absent_by_default_and_opt_in_does_not_require_a_graph() {
    let dir = scratch("ati-default");
    let base = start(tree(&dir, STOP, &[])).await;
    assert!(!base
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .names()
        .contains(&"repo_architecture".into()));
    assert!(!base
        .context()
        .service::<SystemPromptSvc>()
        .unwrap()
        .render()
        .contains("repo_architecture"));
    drop(base);
    let enabled = start(tree(
        &dir,
        STOP,
        &["[[patch]]\nid = \"architecture-topology\"\ndisabled = false\n"],
    ))
    .await;
    assert!(enabled
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .names()
        .contains(&"repo_architecture".into()));
    assert!(enabled
        .context()
        .service::<SystemPromptSvc>()
        .unwrap()
        .render()
        .contains("repo_architecture"));
    assert!(enabled
        .context()
        .service::<atomcode_harness::seams::CodeIndexSvc>()
        .is_none());
}

#[tokio::test]
async fn architecture_topology_executes_through_the_normal_tool_loop_and_can_be_disabled() {
    let dir = scratch("ati-tool");
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname='ati_fixture'\nversion='0.1.0'\n",
    )
    .unwrap();
    let enabled = "[[patch]]\nid = \"architecture-topology\"\ndisabled = false\n";
    let app = start(tree(
        &dir,
        &script_one("repo_architecture", r#"{ action = "overview" }"#),
        &[enabled],
    ))
    .await;
    run_turn(&app, "inspect architecture").await.unwrap();
    let log = transcript(&app);
    assert!(log.contains("ati_fixture"), "{log}");
    drop(app);
    let disabled = start(tree(
        &dir,
        STOP,
        &[
            enabled,
            "[[patch]]\nid = \"architecture-topology\"\ndisabled = true\n",
        ],
    ))
    .await;
    assert!(!disabled
        .context()
        .service::<ToolsSvc>()
        .unwrap()
        .names()
        .contains(&"repo_architecture".into()));
}
