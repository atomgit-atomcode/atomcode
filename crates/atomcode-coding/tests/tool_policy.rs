//! A product outside this workspace narrows the catalog of a coding tree.
//!
//! The mechanism is the harness's (`atomcode-harness/tests/tool_policy.rs`).
//! What this file pins is that it survives **this product's assembly**: coding
//! writes a long row list of its own, and a host's layer is the last one
//! applied, so the host's `tools` patch is not overwritten by anything coding
//! says about the same row. That is the whole of what a downstream product
//! needs in order to drop, replace or admit tools one at a time.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use atomcode_harness::plugins;
use atomcode_harness::seams::ToolsSvc;
use atomcode_plexus::{App, ConfigTree, Layer};

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

fn scratch(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("coding-policy-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The product's own tree, plus whatever a host appended last.
fn tree(root: &std::path::Path, host: &str) -> ConfigTree {
    let empty_home = root.join("__no_user_skills__");
    let _ = std::fs::create_dir_all(&empty_home);
    let scoped = format!(
        "[[patch]]\nid = \"trace\"\nconfig = {{ stream = false, tools = false, summary = false }}\n\n\
         [[patch]]\nid = \"fs\"\nconfig = {{ root = {root:?} }}\n\n\
         [[patch]]\nid = \"agent-loop\"\nconfig = {{ max_rounds = 20, working_dir = {root:?} }}\n\n\
         [[patch]]\nid = \"skills\"\nconfig = {{ project_root = {root:?}, home = {home:?} }}\n\n\
         [[patch]]\nid = \"memory\"\nconfig = {{ project_root = {root:?} }}\n\n\
         [[patch]]\nid = \"project-instructions\"\nconfig = {{ project_root = {root:?}, home = {home:?} }}\n\n\
         [[patch]]\nid = \"session-persistence-jsonl\"\nconfig = {{ root = {store:?} }}\n\n\
         [[patch]]\nid = \"llm\"\nname = \"llm-replay\"\nconfig = {{ script = [{{ text = \"ok\" }}] }}\n",
        root = root.to_string_lossy(),
        home = empty_home.to_string_lossy(),
        store = root.join("sessions").to_string_lossy(),
    );
    let overlay = atomcode_coding::on_harness::coding_overlay(
        root,
        &root.join("artifacts"),
        atomcode_coding::on_harness::Presence::Attended,
        "a-model",
    );
    let mut layers = vec![
        atomcode_coding::on_harness::base_layer(),
        Layer::from_toml(&overlay).unwrap(),
        Layer::from_toml(&scoped).unwrap(),
    ];
    if !host.is_empty() {
        // Where `HostState::extra_layers` lands: after everything this product
        // wrote (`on_harness.rs`, `mount_swappable`).
        layers.push(Layer::from_toml(host).unwrap());
    }
    ConfigTree::from_layers(layers).unwrap()
}

/// The product's tree over switches a host holds — `HostState.tool_switches`,
/// which is what the runtime fills from `CodingParts`.
async fn mounted_with(
    dir: &std::path::Path,
    switches: std::sync::Arc<atomcode_harness::seams::ToolSwitches>,
) -> App {
    let mut catalog = plugins::catalog();
    for plugin in atomcode_coding::on_harness::plugins() {
        catalog.register(plugin);
    }
    catalog.register(std::sync::Arc::new(
        atomcode_coding::on_harness::tools_host_row(switches),
    ));
    let mut tree = tree(dir, "");
    tree.apply(&Layer::from_toml("[[patch]]\nid = \"tools\"\nname = \"tools-host\"\n").unwrap())
        .unwrap();
    let mut app = App::new(catalog, tree);
    app.start().await.expect("must mount");
    app
}

async fn mounted(dir: &std::path::Path, host: &str) -> App {
    let mut catalog = plugins::catalog();
    for plugin in atomcode_coding::on_harness::plugins() {
        catalog.register(plugin);
    }
    let mut app = App::new(catalog, tree(dir, host));
    app.start().await.expect("must mount");
    app
}

fn names(app: &App) -> Vec<String> {
    app.context().service::<ToolsSvc>().unwrap().names()
}

#[tokio::test]
async fn a_host_drops_one_tool_out_of_a_coding_tree() {
    let dir = scratch("drop");
    let before = names(&mounted(&dir, "").await);
    assert!(
        before.contains(&"write_file".to_string()),
        "the product mounts it by default: {before:?}"
    );

    let dir = scratch("drop-after");
    let after = names(
        &mounted(
            &dir,
            "[[patch]]\nid = \"tools\"\nconfig = { exclude = [\"write_file\"] }\n",
        )
        .await,
    );
    assert!(
        !after.contains(&"write_file".to_string()),
        "the host's layer is the last one applied and must win: {after:?}"
    );
    assert!(
        after.contains(&"read_file".to_string()) && after.contains(&"edit_file".to_string()),
        "and it drops one tool, not the row: {after:?}"
    );
}

/// The tools this product builds itself — the runtime's, not a row's — are in
/// the same catalog and go by the same policy.
#[tokio::test]
async fn a_host_can_drop_a_tool_this_product_added() {
    let dir = scratch("product-tool");
    let before = names(&mounted(&dir, "").await);
    assert!(
        before.contains(&"use_skill".to_string()),
        "coding mounts the skill tools: {before:?}"
    );

    let dir = scratch("product-tool-after");
    let after = names(
        &mounted(
            &dir,
            "[[patch]]\nid = \"tools\"\nconfig = { exclude = [\"use_skill\", \"list_skills\"] }\n",
        )
        .await,
    );
    assert!(
        !after
            .iter()
            .any(|n| n.ends_with("skill") || n.ends_with("skills")),
        "both should be gone: {after:?}"
    );
}

/// The switch is the person's, and the tree is rebuilt for reasons that have
/// nothing to do with it — undo, restore, `/model`, a logout. A rebuilt tree
/// must not hand back the tools they turned off.
#[tokio::test]
async fn a_tool_turned_off_stays_off_when_the_tree_is_rebuilt() {
    let dir = scratch("rebuild");
    let switches = atomcode_harness::seams::ToolSwitches::new();

    let first = mounted_with(&dir, switches.clone()).await;
    let tools = first.context().service::<ToolsSvc>().unwrap();
    assert!(tools.names().contains(&"write_file".to_string()));
    assert_eq!(tools.turn_off("write_file"), vec!["write_file".to_string()]);
    drop(first);

    // What a rebuild is: a second App over the same session's switches.
    let second = mounted_with(&dir, switches).await;
    let names = names(&second);
    assert!(
        !names.contains(&"write_file".to_string()),
        "the rebuilt tree put back what the person turned off: {names:?}"
    );
    assert!(
        names.contains(&"read_file".to_string()),
        "and only that one: {names:?}"
    );
    assert_eq!(
        second.context().service::<ToolsSvc>().unwrap().held_back(),
        vec!["write_file".to_string()],
        "held, not gone — `/tools on` still brings it back"
    );
}

/// Turning a tool off takes the guidance that teaches it out of the prompt,
/// and putting it back restores that guidance — without touching the
/// guidance for the tools that stayed.
#[tokio::test]
async fn a_switched_off_tool_leaves_the_system_prompt_and_comes_back() {
    use atomcode_harness::seams::SystemPromptSvc;
    let dir = scratch("prompt-switch");
    let app = mounted(&dir, "").await;
    let tools = app.context().service::<ToolsSvc>().unwrap();
    let prompt = || app.context().service::<SystemPromptSvc>().unwrap().render();

    let before = prompt();
    assert!(before.contains("`ast_grep`"), "control: {before}");
    assert!(before.contains("`write_file`"), "control: {before}");
    assert!(before.contains("`grep`"), "control: {before}");

    tools.turn_off("ast_grep");
    tools.turn_off("write_file");
    let after = prompt();
    assert!(
        !after.contains("ast_grep"),
        "disabled ast_grep must leave the prompt:\n{after}"
    );
    assert!(
        !after.contains("`write_file`"),
        "disabled write_file must leave the prompt:\n{after}"
    );
    assert!(
        after.contains("`read_file`") && after.contains("`grep`"),
        "tools left on keep their guidance:\n{after}"
    );

    tools.turn_on("ast_grep");
    tools.turn_on("write_file");
    let back = prompt();
    assert!(
        back.contains("`ast_grep`") && back.contains("`write_file`"),
        "putting the tools back restores their guidance:\n{back}"
    );
}

/// A config-excluded tool is just as absent from the prompt as a switched-off
/// one: the row stayed mounted, but the tool never entered the catalog.
#[tokio::test]
async fn an_excluded_tool_leaves_the_system_prompt_too() {
    use atomcode_harness::seams::SystemPromptSvc;
    let dir = scratch("prompt-exclude");
    let app = mounted(
        &dir,
        "[[patch]]\nid = \"tools\"\nconfig = { exclude = [\"ast_grep\"] }\n",
    )
    .await;
    let prompt = app.context().service::<SystemPromptSvc>().unwrap().render();
    assert!(
        !prompt.contains("ast_grep"),
        "excluded ast_grep must not be described:\n{prompt}"
    );
    assert!(prompt.contains("`grep`"), "{prompt}");
}

/// Every built-in tool the prompt mentions can be turned off and on, and the
/// prompt follows: gone while off, and byte-identical to before once back.
#[tokio::test]
async fn every_builtin_tool_follows_its_switch_in_the_prompt() {
    use atomcode_harness::seams::SystemPromptSvc;
    let dir = scratch("prompt-every");
    let app = mounted(&dir, "").await;
    let tools = app.context().service::<ToolsSvc>().unwrap();
    let render = || app.context().service::<SystemPromptSvc>().unwrap().render();
    let before = render();
    for name in [
        "ast_grep",
        "write_file",
        "read_file",
        "edit_file",
        "list_directory",
        "grep",
        "glob",
        "bash",
        "bash_start",
        "bash_poll",
        "bash_kill",
        "todowrite",
        "memory",
        "task",
        "team",
        "recall",
        "list_sessions",
        "web_search",
        "web_fetch",
        "code_review",
        "ask_user",
        "use_skill",
        "list_skills",
        "list_symbols",
        "read_symbol",
        "find_references",
        "trace_callers",
        "blast_radius",
    ] {
        if !tools.names().contains(&name.to_string()) {
            continue;
        }
        tools.turn_off(name);
        let off = render();
        assert!(
            !mentions_identifier(&off, name),
            "`{name}` is off but the prompt still names it:\n{off}"
        );
        tools.turn_on(name);
    }
    assert_eq!(render(), before, "restoring every tool restores the prompt");
}

fn mentions_identifier(text: &str, name: &str) -> bool {
    let mut from = 0;
    while let Some(found) = text[from..].find(name) {
        let start = from + found;
        let end = start + name.len();
        let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if boundary(text[..start].chars().next_back()) && boundary(text[end..].chars().next()) {
            return true;
        }
        from = start + name.chars().next().map(char::len_utf8).unwrap_or(1);
    }
    false
}
