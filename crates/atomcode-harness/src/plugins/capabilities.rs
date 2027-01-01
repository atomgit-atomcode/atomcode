//! AtomCode's remaining production capabilities, each as a row.
//!
//! None of these is reimplemented — they are the same `atomcode-capabilities`
//! types the shipped agent uses. What changes is that each arrives through a
//! plugin that can be disabled, reconfigured, or replaced, and that takes its
//! tools *and* its prompt guidance with it when it goes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use atomcode_capabilities::codeintel::{
    BlastRadiusTool, CodeIndex, FileDependenciesTool, FindReferencesTool, ListSymbolsTool,
    ReadSymbolTool, TraceCalleesTool, TraceCallersTool, TraceChainTool,
};
use atomcode_capabilities::mcp::{McpRegistry, McpToolAdapter};
use atomcode_capabilities::memory::MemoryStore;
use atomcode_capabilities::skills::{
    standard_skill_dirs, ListSkillsTool, SkillRegistry, SkillRoots, UseSkillTool,
};
use atomcode_capabilities::tools::{WebFetchTool, WebSearchTool};
use atomcode_config::i18n::{t, Msg};
use atomcode_kernel::tool::Tool;
use atomcode_plexus::{Context, Plugin};
use serde::Deserialize;
use serde_json::Value;

use crate::events::{TurnStart, TurnStarted};
use crate::seams::{CodeIndexSvc, McpSvc, SessionSvc, SkillsSvc};
use crate::session::{retained_events, InjectionOrigin, LoggedEvent, SessionEvent};

use super::tools::{contribute_catalog_prompt, contribute_prompt, contribute_tool_prompt, mount};

fn parse<T: for<'de> Deserialize<'de> + Default>(config: &Value) -> Result<T, String> {
    if config.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))
}

// ---- skills -------------------------------------------------------------

fn auto_skills_enabled() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct SkillsRow {
    /// Extra directories to load skills from, on top of the standard ones.
    #[serde(default)]
    dirs: Vec<String>,
    #[serde(default = "auto_skills_enabled")]
    auto_load: bool,
    /// Project root the standard per-project skill directories resolve against.
    #[serde(default)]
    project_root: Option<String>,
    /// User home the standard per-user skill directories resolve against
    /// (`~/.claude/skills` and friends). Configurable so a deployment — or a
    /// test — can point the catalog somewhere other than the invoking user.
    #[serde(default)]
    home: Option<String>,
}

impl Default for SkillsRow {
    fn default() -> Self {
        Self {
            dirs: Vec::new(),
            auto_load: true,
            project_root: None,
            home: None,
        }
    }
}

/// `skills-advert`: the one sentence that tells the model skills exist.
///
/// Its own row rather than a paragraph inside [`SkillsPlugin`], because a
/// product that says something better — coding lists the whole catalog — has to
/// be able to turn this off, and the only honest way to turn a fragment off is
/// to not mount the row that writes it. Contributing under a shared id instead
/// made the override invisible in the row list and, worse, tied the two rows'
/// lifetimes together: whichever left first took the other's text with it
/// (`docs/adr/0019`, `atomcode-coding/tests/prompt_fragments.rs`).
pub struct SkillsAdvertPlugin;

#[async_trait]
impl Plugin for SkillsAdvertPlugin {
    fn name(&self) -> &'static str {
        "skills-advert"
    }
    fn uses(&self) -> &'static [&'static str] {
        &["skills", "system-prompt"]
    }
    fn description(&self) -> &'static str {
        "tell the model how many skills are installed and how to load one"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let Some(skills) = ctx.service::<SkillsSvc>() else {
            return Ok(());
        };
        // Only advertise skills when some exist: a catalog line promising
        // capabilities that resolve to nothing is worse than no line.
        let count = skills.len();
        if count > 0 {
            contribute_catalog_prompt(ctx, "skills-advert", 60, move |has| {
                let action = match (has("list_skills"),has("use_skill")) {
                    (true,true) => "Call `list_skills` to see them and `use_skill` to load one before doing work it covers.",
                    (true,false) => "Call `list_skills` to see them.",
                    (false,true) => "Call `use_skill` to load one before doing work it covers.",
                    _ => return None,
                };
                Some(format!("{count} skill(s) are available. {action}"))
            });
        }
        Ok(())
    }
}

pub struct SkillsPlugin;

#[async_trait]
impl Plugin for SkillsPlugin {
    fn name(&self) -> &'static str {
        "skills"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn uses(&self) -> &'static [&'static str] {
        // `use_skill` / `list_skills` hold the registry this row provides;
        // `commands` is where the `/skills` listing is registered.
        &["skills", "operations", "commands"]
    }
    fn provides(&self) -> &'static [&'static str] {
        &["skills"]
    }
    fn description(&self) -> &'static str {
        "markdown skill catalog + use_skill / list_skills"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: SkillsRow = parse(config)?;
        let project = row
            .project_root
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        // A named resolver, not a bare environment read: which directory a
        // person's skills live under is a decision, and it is made in
        // `model_source` beside the other ones about where things live.
        let home = row
            .home
            .map(PathBuf::from)
            .or_else(crate::model_source::user_home)
            .unwrap_or_else(|| PathBuf::from("."));
        let product = crate::product_dirs(ctx)?;
        let roots = SkillRoots {
            home: &home,
            project: &project,
            dirs: &product,
        };
        let mut dirs = standard_skill_dirs(roots);
        dirs.extend(row.dirs.iter().map(PathBuf::from));
        let registry = Arc::new(SkillRegistry::load_trusting(
            &dirs,
            &[],
            atomcode_capabilities::skills::SkillTrust::project(SkillRoots {
                // "." would name the project's own directories as the person's.
                home: if home == std::path::Path::new(".") {
                    product.user()
                } else {
                    &home
                },
                ..roots
            }),
        ));
        registry.set_native_roots(roots.native());
        let count = registry.len();

        let _ = ctx
            .provide::<SkillsSvc>(registry.clone())
            .map_err(|e| e.to_string())?;
        mount(
            ctx,
            vec![
                Arc::new(UseSkillTool::new(registry.clone())),
                Arc::new(ListSkillsTool::new(registry.clone())),
            ],
        )?;
        super::skill_auto_load::mount(ctx, registry.clone(), row.auto_load);
        // And a command, so a person can see what is installed without asking
        // the model to call a tool on their behalf
        // (`docs/plans/2026-09-18-tui-panels-and-commands-inventory.md` B1,
        // `docs/adr/0021` §10). The row that owns the capability registers it;
        // nothing in the screen knows this command exists.
        //
        // The same call a host's own skills row makes — a row that replaces this
        // one has to take over what it did, and this is where that is stated
        // once (`register_skill_commands`).
        register_skill_commands(ctx, &registry)?;
        crate::plugins::self_knowledge::describes(
            ctx,
            "skills",
            13,
            format!(
                "SKILLS — {count} loaded. Markdown files, read from the standard \
                 per-project and per-user skill directories plus anything the \
                 row's `dirs` config adds. To add one, drop a markdown file in \
                 a skill directory and restart; nothing needs recompiling. \
                 `list_skills` shows what is loaded now.{}",
                super::skill_auto_load::DESCRIPTION
            ),
        );
        Ok(())
    }
}

// ---- codeintel ----------------------------------------------------------

pub struct CodeIntelPlugin;

#[async_trait]
impl Plugin for CodeIntelPlugin {
    fn name(&self) -> &'static str {
        "codeintel"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    fn description(&self) -> &'static str {
        "stateless tree-sitter symbol tools (the symbol layer)"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        mount(
            ctx,
            vec![
                Arc::new(ListSymbolsTool) as Arc<dyn Tool>,
                Arc::new(ReadSymbolTool),
                Arc::new(FindReferencesTool),
            ],
        )?;
        contribute_catalog_prompt(ctx, "codeintel", 55, |has| {
            let read = match (has("list_symbols"), has("read_symbol")) {
                (true, true) => "`list_symbols` / `read_symbol`",
                (true, false) => "`list_symbols`",
                (false, true) => "`read_symbol`",
                _ if has("find_references") => {
                    return Some("Use `find_references` before changing something shared.".into())
                }
                _ => return None,
            };
            let check = if has("find_references") {
                ", and `find_references` before changing something shared"
            } else {
                ""
            };
            Some(format!(
                "Use {read} to read code by symbol instead of by line range{check}."
            ))
        });
        Ok(())
    }
}

/// The graph layer, split from the symbol layer because it has a different cost
/// profile: it builds and caches a whole-repo index, so a deployment that only
/// wants symbol reads should not pay for it.
pub struct CodeGraphPlugin;

#[async_trait]
impl Plugin for CodeGraphPlugin {
    fn name(&self) -> &'static str {
        "code-graph"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn uses(&self) -> &'static [&'static str] {
        // The graph tools hold the index this row provides.
        &["code-index"]
    }
    fn provides(&self) -> &'static [&'static str] {
        &["code-index"]
    }
    fn description(&self) -> &'static str {
        "cross-file call graph: references, call chains, blast radius"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        // One shared, lazily-built index behind a service: every graph tool
        // reads the same cache, and a different indexer could fill the slot.
        let index = Arc::new(CodeIndex::new(&*crate::product_dirs(ctx)?));
        let _ = ctx
            .provide::<CodeIndexSvc>(index.clone())
            .map_err(|e| e.to_string())?;
        mount(
            ctx,
            vec![
                Arc::new(TraceCallersTool::new(index.clone())) as Arc<dyn Tool>,
                Arc::new(TraceCalleesTool::new(index.clone())),
                Arc::new(TraceChainTool::new(index.clone())),
                Arc::new(BlastRadiusTool::new(index.clone())),
                Arc::new(FileDependenciesTool::new(index)),
            ],
        )?;
        contribute_catalog_prompt(ctx, "code-graph", 56, |has| {
            let inspect = match (has("trace_callers"), has("blast_radius")) {
                (true, true) => "`trace_callers` or `blast_radius`",
                (true, false) => "`trace_callers`",
                (false, true) => "`blast_radius`",
                _ => return None,
            };
            Some(format!(
                "Before changing a shared function, use {inspect} to see what depends on it."
            ))
        });
        Ok(())
    }
}

// ---- read-only architectural evidence (explicit opt-in) --------------------

pub struct ArchitectureTopologyPlugin;
#[async_trait]
impl Plugin for ArchitectureTopologyPlugin {
    fn name(&self) -> &'static str {
        "architecture-topology"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn uses(&self) -> &'static [&'static str] {
        &["code-index"]
    }
    fn description(&self) -> &'static str {
        "opt-in read-only architectural evidence and placement candidate retrieval"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        // No traversal at mount: only an explicit tool call reads the repo.
        let dirs = (*crate::product_dirs(ctx)?).clone();
        let index = ctx.service::<CodeIndexSvc>();
        mount(
            ctx,
            vec![Arc::new(
                atomcode_capabilities::codeintel::architecture::RepositoryArchitectureTool::new(
                    dirs, index,
                ),
            )],
        )?;
        contribute_tool_prompt(ctx,"architecture-topology",57,"repo_architecture",
            "For architectural planning or choosing a new file location, use `repo_architecture` for bounded evidence. Treat candidate rankings as retrieval hints, check applicable instructions and cited files, and report uncertainty rather than inventing module ownership.");
        Ok(())
    }
}

// ---- web ----------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
struct WebRow {
    /// Which search backend answers `web_search`. Unset falls back to the
    /// `ATOMCODE_WEB_SEARCH_PROVIDER` environment knob, and then to the tool's
    /// own default; an unknown name maps to that default rather than failing.
    #[serde(default)]
    provider: Option<String>,
}

/// `tool-web`, and `tool-web-keyed` when a host has an Exa key to give it.
///
/// The key is a field of the plugin instance, never row config: a config tree is
/// data that gets printed (`--dump-config` renders every row's config verbatim),
/// and a credential in it is a credential on somebody's screen. A host that holds
/// a key registers [`WebPlugin::with_api_key`] and swaps the row onto it; the
/// row keeps its id, so a `provider` patch still lands.
pub struct WebPlugin {
    api_key: Option<String>,
}

impl WebPlugin {
    /// The catalog's `tool-web`: the key, if any, comes from `EXA_API_KEY`.
    pub const fn new() -> Self {
        Self { api_key: None }
    }

    /// `tool-web-keyed`: a key the host read from somewhere a row cannot see.
    /// `EXA_API_KEY` still wins when it is set.
    pub fn with_api_key(api_key: String) -> Self {
        Self {
            api_key: Some(api_key),
        }
    }
}

#[async_trait]
impl Plugin for WebPlugin {
    fn name(&self) -> &'static str {
        if self.api_key.is_some() {
            "tool-web-keyed"
        } else {
            "tool-web"
        }
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    fn description(&self) -> &'static str {
        "web search and fetch"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: WebRow = parse(config)?;
        // Told the process is offline, this row mounts nothing. The tools
        // themselves do not refuse — they would try, fail, and tell the model
        // the internet is broken — and a persona that has already said there is
        // no public network while two tools sit in the catalog promising one is
        // worse than either. Same judgement the hand-written chain makes, at the
        // same place: whether to OFFER the capability.
        if atomcode_config::config::offline::is_offline_active() {
            return Ok(());
        }
        let provider = row
            .provider
            .clone()
            .filter(|p| !p.trim().is_empty())
            .or_else(crate::model_source::web_search_provider);
        let search = match &provider {
            Some(name) => WebSearchTool::with_provider_and_key(name, self.api_key.clone()),
            None => WebSearchTool::with_provider_and_key("auto", self.api_key.clone()),
        };
        mount(
            ctx,
            vec![Arc::new(search) as Arc<dyn Tool>, Arc::new(WebFetchTool)],
        )?;
        contribute_catalog_prompt(ctx, "tool-web", 61, |has| {
            let advice = match (has("web_search"), has("web_fetch")) {
                (true, true) => {
                    "`web_search` and `web_fetch` reach the public internet. Prefer them"
                }
                (true, false) => "`web_search` reaches the public internet. Prefer it",
                (false, true) => "`web_fetch` reaches the public internet. Prefer it",
                _ => return None,
            };
            Some(format!(
                "{advice} over guessing at an API you cannot read locally."
            ))
        });
        crate::plugins::self_knowledge::describes(
            ctx,
            "web",
            61,
            format!(
                "WEB — `web_search` and `web_fetch` reach the public internet. The search \
                 backend is {backend}; when nothing configured this \
                 row, the `ATOMCODE_WEB_SEARCH_PROVIDER` environment variable picks it, and \
                 an unknown name falls back to the default rather than failing. An Exa key \
                 comes from `EXA_API_KEY`, else from the host, else Exa runs keyless. \
                 When the process is in offline mode this row mounts nothing at all, so \
                 neither tool appears in the catalog.",
                backend = provider.as_deref().unwrap_or("the default"),
            ),
        );
        Ok(())
    }
}

// ---- review, as a capability of the agent --------------------------------

/// `/review` over a `code_review` tool, whoever mounted it.
///
/// Public for the same reason as [`register_skill_commands`]: a product that
/// mounts a reviewer — `atomcode-coding`'s `tool-code-review` row, or the
/// product's own `code_review` with its limits and provider slot — owns the
/// command as well; the mechanism does not know which reviewer it is. The
/// product once mounted the tool and not this, so on the product `/review`
/// did not exist.
pub fn register_review_command(ctx: &Context, tool: Arc<dyn Tool>) -> Result<(), String> {
    register_review_command_with_policy(ctx, tool, false)
}

/// Register the built-in slash command with an explicit inline execution
/// policy. Use this for tools whose command path must bypass model-oriented
/// delegation; generic third-party reviewer tools should use
/// [`register_review_command`] so their argument contract stays untouched.
pub fn register_review_command_inline(ctx: &Context, tool: Arc<dyn Tool>) -> Result<(), String> {
    register_review_command_with_policy(ctx, tool, true)
}

fn register_review_command_with_policy(
    ctx: &Context,
    tool: Arc<dyn Tool>,
    inline: bool,
) -> Result<(), String> {
    crate::commands::register(ctx, Arc::new(ReviewCommand(tool, inline)))
}

/// `review`: the reviewer over the current changes, run by a person.
///
/// The same tool the row mounted, with the same rules and the same provider
/// slot. What "the current changes" means — staged, a base, a range — is the
/// tool's own argument, passed through as typed.
struct ReviewCommand(Arc<dyn Tool>, bool);

#[async_trait]
impl crate::commands::CatalogCommand for ReviewCommand {
    fn describe(&self) -> atomcode_kernel::agent::CommandDescription {
        atomcode_kernel::agent::CommandDescription {
            name: "review".into(),
            // `[staged | <base>]` is a syntax, not a sentence: the same in
            // either language, so it is not in the table.
            usage: Some("[staged | <base>]".into()),
            summary: t(Msg::CmdCatalogReview).into_owned(),
            target: atomcode_kernel::agent::CommandTarget::Session,
            ..Default::default()
        }
    }

    async fn run(&self, agent: Arc<crate::agent::Agent>, args: &str) -> Result<String, String> {
        use atomcode_kernel::tool::ToolContext;
        // **The word, turned into the shape the tool parses.** `scope` is an
        // internally tagged enum (`#[serde(tag = "kind")]`), so a bare string
        // under that key cannot deserialize — `/review staged` and
        // `/review <base>` both failed outright, with only the bare form
        // working, while this command's own usage line advertised both.
        //
        // Written as the tool's `staged` / `base` fields rather than as a
        // `{"kind": …}` object: they are the documented compatibility form,
        // they are what older prompts already send, and they take a plain word
        // — which is what this argument is.
        let scope = args.trim();
        let mut call = serde_json::Map::new();
        match scope {
            "" => {}
            "staged" => {
                call.insert("staged".into(), serde_json::Value::Bool(true));
            }
            base => {
                call.insert("base".into(), serde_json::Value::String(base.to_string()));
            }
        }
        // The command is already the user's explicit review request. Mark it
        // internally so ReviewTool runs its read-only reviewer directly
        // instead of handing the task to a second agent that only calls this
        // same tool. This field is not part of the model-facing schema.
        if self.1 {
            call.insert("_inline_command".into(), serde_json::Value::Bool(true));
        }
        let result = self
            .0
            .execute(
                &serde_json::Value::Object(call).to_string(),
                &ToolContext {
                    working_dir: agent
                        .ctx()
                        .service::<crate::seams::FsSvc>()
                        .map(|fs| fs.root())
                        .unwrap_or_else(|| PathBuf::from(".")),
                    cancel: Default::default(),
                    progress: atomcode_kernel::tool::ProgressSink::noop(),
                    requester: None,
                },
            )
            .await;
        if result.is_error {
            return Err(result.content);
        }
        Ok(result.content)
    }
}

// ---- memory -------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct MemoryRow {
    #[serde(default)]
    project_root: Option<String>,
    /// Put memory in front of the model on the first turn. Off leaves the
    /// `memory` tool mounted — writing a memory and being shown the stored ones
    /// are separate decisions, and a host that turns off the second (a one-shot
    /// run that must not depend on someone's notes) still wants the first.
    #[serde(default = "yes")]
    inject: bool,
    /// The global tier's file. Defaults to `$ATOMCODE_HOME/memory.md`.
    ///
    /// A file rather than a home directory, and deliberately not called `home`:
    /// the `skills` row's `home` is the person's `$HOME`, while this file lives
    /// under AtomCode's own home. One word meaning two directories in two rows is
    /// how a product built on the harness ends up with its users' memory in the
    /// wrong place.
    #[serde(default)]
    global: Option<String>,
    /// Optional project knowledge routing index. Relative paths resolve from
    /// the project root; omission discovers <project dir>/knowledge/INDEX.md.
    #[serde(default)]
    knowledge_index: Option<String>,
}

impl Default for MemoryRow {
    fn default() -> Self {
        Self {
            project_root: None,
            inject: true,
            global: None,
            knowledge_index: None,
        }
    }
}

fn yes() -> bool {
    true
}

/// 把一份 skill 目录变成命令：`/skills`，以及每个可被调用的 skill 一条。
///
/// **一行一次，而不是每个装配各写一遍。** 这件事原本只住在 [`SkillsPlugin`] 里，
/// 而 coding 装配把那一行换成了自己的 `skills-host`——于是那套装配里一条 skill 命令
/// 都没有（`/setup` 因此回了 `NotFound`，任何人写在 `.atomcode/skills/` 里的 skill
/// 也一样进不了目录）。要换掉一行就得接过它该说的话；把一个机制留在某个具体行里，
/// 换行的人看不见它，只能靠踩一次才知道。
///
/// 两件事都在这里：`/skills`（人能看装了什么，不必让模型替他调工具）和
/// **每个 `user_invocable` 的 skill 一条**——`/init`、`/setup` 和任何人自己写的
/// 那条，都不必由这一行或屏幕知道它们的名字。
/// 同名的扁平 command 保留直接 `/name`，skill 保留限定名的菜单条目，
/// `/skills name` 和模型调用仍从 skill 索引取内容。重载时只刷新磁盘生成的
/// 条目，内建命令不受影响。
pub fn register_skill_commands(ctx: &Context, registry: &Arc<SkillRegistry>) -> Result<(), String> {
    let catalog = ctx
        .require::<crate::seams::CommandsSvc>()
        .map_err(|e| e.to_string())?;
    catalog.remove_skill_commands(registry);
    if !catalog.has("skills") {
        crate::commands::register(ctx, Arc::new(ListSkills(registry.clone())))?;
        let owned = catalog.clone();
        let registry = registry.clone();
        let _ = ctx.effect(move || owned.remove_skill_commands(&registry));
    }
    let commands = registry.slash_commands();
    for skill in registry.user_invocable() {
        // A cheap early skip when the name is already taken — a skill called
        // `compact` must not take the host's `/compact`. The catalog is the
        // real arbiter, not this line: `RunSkill::is_skill()` makes a skill
        // yield to a built-in of the same name in either registration order and
        // never error (see `CommandCatalog::register`), so a skill that raced
        // ahead of its built-in — the `/memory` case, where skills mount before
        // the memory row — is still evicted rather than crashing the tree. This
        // skip only saves registering-then-yielding when the built-in got there
        // first.
        let collision = commands.iter().any(|command| {
            bare_name(&command.name) == bare_name(&skill.name)
                && command.source_path != skill.source_path
        });
        // Keep a qualified alias for the skill in the frontend's skill menu;
        // the bare name belongs to its separate command even when hidden.
        let name = if collision {
            if skill.name.contains(':') {
                skill.name.clone()
            } else {
                format!("skills:{}", skill.name)
            }
        } else {
            bare_name(&skill.name)
        };
        if catalog_has(ctx, &name) {
            continue;
        }
        catalog.register(Arc::new(RunSkill {
            skill,
            name,
            command: false,
            registry: registry.clone(),
        }))?;
    }
    for command in commands
        .into_iter()
        .filter(|command| command.user_invocable)
    {
        let name = bare_name(&command.name);
        if !catalog_has(ctx, &name) {
            catalog.register(Arc::new(RunSkill {
                skill: command,
                name,
                command: true,
                registry: registry.clone(),
            }))?;
        }
    }
    Ok(())
}

/// The name a person types for a skill: `skills:init` is typed `/init`.
///
/// The namespace is how the registry keeps two skills of the same name apart;
/// it only needs to be typed when a skill's bare slash name belongs to a
/// separate command; `/skills` can still resolve the skill's bare name.
fn bare_name(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_string()
}

/// The custom or plugin command a message is, when the person typed one:
/// `/name args`, or `/plugin:name args`. For a front end that sends what was typed
/// as a message and keeps no catalog of its own; without this the model gets the
/// name of the command instead of what it says. `None` is an ordinary message.
///
/// Commands only: a skill the model can load for itself. The bare name goes to
/// whoever holds it in the catalog, so typing it means the same everywhere; the
/// qualified one also reaches a command whose bare name something else has.
pub fn typed_command(
    ctx: &Context,
    registry: &Arc<SkillRegistry>,
    text: &str,
) -> Option<(Arc<dyn crate::commands::CatalogCommand>, String)> {
    let typed = text.trim().strip_prefix('/')?;
    let (name, args) = match typed.split_once(char::is_whitespace) {
        Some((name, args)) => (name, args.trim()),
        None => (typed, ""),
    };
    let run = |skill: Arc<atomcode_capabilities::skills::Skill>| {
        let command: Arc<dyn crate::commands::CatalogCommand> = Arc::new(RunSkill {
            skill,
            name: name.to_string(),
            command: true,
            registry: registry.clone(),
        });
        (command, args.to_string())
    };
    let mut commands = registry.slash_commands();
    commands.retain(|command| command.user_invocable);
    if name.contains(':') {
        return commands.into_iter().find(|c| c.name == name).map(run);
    }
    let held = ctx
        .service::<crate::seams::CommandsSvc>()?
        .prompt_file(name)?;
    commands
        .into_iter()
        .find(|command| command.source_path == held)
        .map(run)
}

/// Whether the catalog already offers this name.
fn catalog_has(ctx: &Context, name: &str) -> bool {
    ctx.service::<crate::seams::CommandsSvc>()
        .is_some_and(|catalog| catalog.has(name))
}

/// One disk template, as a command a person runs.
///
/// Running it queues the person's compact invocation as their message and the
/// expanded skill as model-visible context. Both are logged, answerable and
/// undoable, while a front end never has to pretend the whole SKILL.md was typed.
struct RunSkill {
    skill: Arc<atomcode_capabilities::skills::Skill>,
    name: String,
    command: bool,
    registry: Arc<SkillRegistry>,
}

#[async_trait]
impl crate::commands::CatalogCommand for RunSkill {
    fn describe(&self) -> atomcode_kernel::agent::CommandDescription {
        atomcode_kernel::agent::CommandDescription {
            name: self.name.clone(),
            usage: Some(
                t(if self.command {
                    Msg::CmdCatalogPromptCommandUsage
                } else {
                    Msg::CmdCatalogSkillUsage
                })
                .into_owned(),
            ),
            summary: self.skill.summary(),
            target: atomcode_kernel::agent::CommandTarget::Session,
            args_requirement: self.skill.args_requirement,
            accepts_images: true,
        }
    }

    async fn run(&self, agent: Arc<crate::agent::Agent>, args: &str) -> Result<String, String> {
        Ok(self
            .prepare_input(&agent, args)?
            .expect("skill input")
            .send(&agent, Vec::new()))
    }

    fn prepare_input(
        &self,
        agent: &crate::agent::Agent,
        args: &str,
    ) -> Result<Option<crate::commands::PreparedCommandInput>, String> {
        // Validate user invocations before expanding templates or queuing context.
        // Both custom commands and user-invocable skills reach this owner through
        // the command catalog. Model-side `use_skill` has its own loading path.
        if let Some(error) = missing_required_arg(&self.name, args, self.skill.args_requirement) {
            return Err(error);
        }
        super::skill_permissions::rules(&self.skill)?;
        let text = self.skill.expand(args.trim(), agent.session_id());
        if text.trim().is_empty() {
            return Err(t(Msg::CmdSkillEmpty { name: &self.name }).into_owned());
        }
        let name = self.name.clone();
        Ok(Some(crate::commands::PreparedCommandInput {
            text: skill_invocation(&name, args),
            context: (
                text,
                InjectionOrigin::Skill {
                    name: if self.command {
                        format!("[command] {}", self.skill.name)
                    } else {
                        self.skill.name.clone()
                    },
                },
            ),
            output: t(Msg::CmdSkillStarted {
                names: &format!("`{name}`"),
            })
            .into_owned(),
        }))
    }

    // Generated from a SKILL.md on disk: it yields its name to any built-in of
    // the same name so a skill called `memory` cannot take `/memory` or break
    // the assembly. Still reachable through `use_skill`.
    fn is_skill(&self) -> bool {
        true
    }

    fn skill_registry(&self) -> Option<&Arc<SkillRegistry>> {
        Some(&self.registry)
    }

    fn prompt_file(&self) -> Option<&std::path::Path> {
        Some(&self.skill.source_path)
    }
}

/// Whether running `/name` with `args` as typed must be refused: the command
/// declared `args: required` and nothing was supplied. Shared by every entry
/// point that runs a disk skill as a slash command — the composer dispatches
/// into [`RunSkill::run`] and a driver sends `Invoke` straight at it, so the
/// check lives on the command itself, not on one front end.
fn missing_required_arg(
    name: &str,
    args: &str,
    requirement: atomcode_kernel::agent::ArgsRequirement,
) -> Option<String> {
    if requirement == atomcode_kernel::agent::ArgsRequirement::Required && args.trim().is_empty() {
        Some(t(Msg::CmdCustomArgRequired { name }).into_owned())
    } else {
        None
    }
}

/// History, not current authorization or a second session state owner. Retained
/// facts survive compaction but exclude conversation rewind and undone turns.
fn skill_history(events: &[LoggedEvent]) -> BTreeMap<String, BTreeSet<u64>> {
    let mut history: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    for entry in retained_events(events) {
        if let SessionEvent::Injected {
            turn,
            origin: InjectionOrigin::Skill { name },
            ..
        } = &entry.event
        {
            for name in name
                .split(" · ")
                .filter(|name| !name.starts_with("[command] "))
            {
                history.entry(name.to_string()).or_default().insert(*turn);
            }
        }
    }
    history
}

fn quoted_skill_names(names: &[String]) -> String {
    names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The leading run of skill names in `args`, and the rest as one task.
///
/// `known` answers "is this token the name of a skill", canonically — the
/// registry's own resolution, so `review` and `plugin:review` are one skill and
/// naming it twice loads it once.
///
/// The rule is a **prefix scan**: take tokens while each one names a skill, and
/// the first token that does not is where the task begins. So
/// `/skills plan review fix the auth bug` loads `plan` and `review` and gives
/// both "fix the auth bug".
///
/// The failure this shape has, and the reason the caller echoes what it loaded:
/// an unmarked misspelled second name is not an error, it becomes the first word
/// of the task. Nothing here can tell that apart from a task that happens to
/// start with a word — but a person reading "loaded: plan" when they asked for
/// two can.
///
/// Marked `$name`, `¥name` and `￥name` tokens in this leading run are explicit references:
/// unknown ones fail the entire preparation before anything can be queued.
/// After ordinary task text begins, markers in prose are left alone.
///
/// The task keeps its original spacing: it is prose being handed to a model,
/// and re-joining on single spaces would rewrite anything with alignment in it.
fn skills_and_task<'a>(
    args: &'a str,
    known: impl Fn(&str) -> Option<String>,
) -> Result<(Vec<String>, &'a str), String> {
    let mut canonical: Vec<String> = Vec::new();
    let mut rest = args.trim_start();
    loop {
        let token = match rest.split_whitespace().next() {
            Some(token) => token,
            None => break,
        };
        let explicit = atomcode_capabilities::skills::strip_skill_marker(token);
        let Some(name) = known(explicit.unwrap_or(token)) else {
            if let Some(name) = explicit {
                return Err(t(Msg::CmdSkillUnknownExplicit { name }).into_owned());
            }
            break;
        };
        if !canonical.contains(&name) {
            canonical.push(name);
        }
        rest = rest[token.len()..].trim_start();
    }
    Ok((canonical, rest))
}

/// `skills`: what is installed, and — given names — running them.
///
/// Bare, it is the catalog the row already holds, listed by name and by what
/// each is for. Not the tool: `list_skills` answers the *model*, and a person
/// asking "what do I have" should not have to spend a turn to find out.
///
/// With names, it loads them all into **one** turn. That is the only thing this
/// offers over `/&lt;name&gt;`, which is registered per skill and is the ordinary
/// way to run one: two skills that are meant to apply to the same task have to
/// arrive together, because sent as two turns the first has already been
/// answered before the second is read.
/// When a separate flat command shares the name, `/name` runs that command;
/// this gateway always loads the skill.
///
/// **It used to throw the argument away.** `/skills review my patch` listed
/// every skill and did nothing else — which reads, to the person who typed
/// it, exactly like having run something.
struct ListSkills(Arc<SkillRegistry>);

#[async_trait]
impl crate::commands::CatalogCommand for ListSkills {
    fn describe(&self) -> atomcode_kernel::agent::CommandDescription {
        atomcode_kernel::agent::CommandDescription {
            name: "skills".into(),
            usage: Some(t(Msg::CmdCatalogSkillsUsage).into_owned()),
            summary: t(Msg::CmdCatalogSkills).into_owned(),
            target: atomcode_kernel::agent::CommandTarget::Session,
            accepts_images: true,
            ..Default::default()
        }
    }

    async fn run(&self, agent: Arc<crate::agent::Agent>, args: &str) -> Result<String, String> {
        let args = args.trim();
        if !args.is_empty() && args != "--list" {
            return Ok(self.prepare_them(&agent, args)?.send(&agent, Vec::new()));
        }
        Ok(self.listing(&agent.session().events()))
    }
    fn prepare_input(
        &self,
        agent: &crate::agent::Agent,
        args: &str,
    ) -> Result<Option<crate::commands::PreparedCommandInput>, String> {
        if args.trim().is_empty() || args.trim() == "--list" {
            return Ok(None);
        }
        self.prepare_them(agent, args.trim()).map(Some)
    }
}

impl ListSkills {
    fn listing(&self, events: &[LoggedEvent]) -> String {
        let history = skill_history(events);
        let listed = self.0.all();
        let mut sections = Vec::new();
        if listed.is_empty() {
            sections.push(t(Msg::CmdCatalogSkillsEmpty).into_owned());
        } else {
            sections.push(
                listed
                    .into_iter()
                    .map(|skill| {
                        format!(
                            "{} · {}\n  {}{}",
                            skill.name,
                            skill.summary(),
                            skill.source_path.display(),
                            history
                                .get(&skill.name)
                                .and_then(|turns| turns.last().map(|turn| format!(
                                    "\n  {}",
                                    t(Msg::CmdSkillUsed {
                                        count: turns.len(),
                                        turn: *turn
                                    })
                                )))
                                .unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        let dirs = self.0.directories();
        if !dirs.is_empty() {
            sections.push(format!(
                "{}\n{}",
                t(Msg::CmdCatalogSkillDirs),
                dirs.iter()
                    .map(|path| format!("  {}", path.display()))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        let diagnostics = self.0.diagnostics();
        if !diagnostics.is_empty() {
            sections.push(format!(
                "{}\n{}",
                t(Msg::CmdCatalogSkillDiagnostics),
                diagnostics
                    .iter()
                    .map(|d| format!("  {}\n    {}", d.path.display(), d.reason))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        if !history.is_empty() {
            let used = history
                .iter()
                .filter_map(|(name, turns)| {
                    turns.last().map(|turn| {
                        format!(
                            "  {name} · {}",
                            t(Msg::CmdSkillUsed {
                                count: turns.len(),
                                turn: *turn
                            })
                        )
                    })
                })
                .collect::<Vec<_>>()
                .join("\n");
            sections.push(format!("{}\n{used}", t(Msg::CmdSkillsHistory)));
        }
        sections.push(t(Msg::CmdSkillsHelp).into_owned());
        sections.join("\n\n")
    }

    fn prepare_them(
        &self,
        agent: &crate::agent::Agent,
        args: &str,
    ) -> Result<crate::commands::PreparedCommandInput, String> {
        let boundary =
            atomcode_capabilities::skills::spelling::invocation_boundary(args, |token| {
                self.0.get(token).is_some_and(|skill| skill.user_invocable)
            });
        let available: Vec<_> = self
            .0
            .all()
            .into_iter()
            .filter(|skill| skill.user_invocable)
            .collect();
        let candidates = |word: &str| {
            atomcode_capabilities::skills::spelling::suggestions(
                word,
                available.iter().map(|skill| skill.name.as_str()),
            )
        };
        let append_suggestion = |error: String| {
            let suggested = boundary
                .as_ref()
                .map(|b| candidates(b.word))
                .unwrap_or_default();
            if suggested.is_empty() {
                error
            } else {
                let candidates = quoted_skill_names(&suggested);
                format!(
                    "{error}\n{}",
                    t(Msg::CmdSkillSpellingSuggestion {
                        candidates: &candidates
                    })
                )
            }
        };
        let (names, task) = skills_and_task(args, |token| {
            self.0
                .get(token)
                .filter(|skill| skill.user_invocable)
                .map(|skill| skill.name.clone())
        })
        .map_err(&append_suggestion)?;
        let Some(first) = args.split_whitespace().next() else {
            return Err(t(Msg::CmdSkillNameMissing).into_owned());
        };
        if names.is_empty() {
            return Err(append_suggestion(
                t(Msg::CmdSkillNotFound { name: first }).into_owned(),
            ));
        }
        // Each gets the same task: they are several ways of looking at one
        // thing, not a pipeline.
        let skills: Vec<_> = names.iter().filter_map(|name| self.0.get(name)).collect();
        let invocation = format!("skills {}", names.join(" "));
        for skill in &skills {
            if let Some(error) = missing_required_arg(&invocation, task, skill.args_requirement) {
                return Err(error);
            }
            super::skill_permissions::rules(skill)?;
        }
        let blocks: Vec<(String, String)> = skills
            .iter()
            .map(|skill| (skill.name.clone(), skill.expand(task, agent.session_id())))
            .filter(|(_, text)| !text.trim().is_empty())
            .collect();
        if blocks.is_empty() {
            return Err(t(Msg::CmdSkillEmpty {
                name: &names.join(" "),
            })
            .into_owned());
        }
        let spelling_notice = boundary.as_ref().and_then(|boundary| {
            let suggested = atomcode_capabilities::skills::spelling::task_candidates(
                boundary,
                available.iter().map(|skill| skill.name.as_str()),
            );
            if suggested.is_empty() {
                return None;
            }
            let candidates = quoted_skill_names(&suggested);
            Some(
                t(Msg::CmdSkillTaskSpelling {
                    word: boundary.word,
                    candidates: &candidates,
                })
                .into_owned(),
            )
        });
        // One turn, with a rule between them: sent as several the first would
        // be answered before the second was read.
        Ok(crate::commands::PreparedCommandInput {
            text: skill_invocation(&invocation, task),
            context: (
                blocks
                    .iter()
                    .map(|(_, text)| text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n---\n\n"),
                InjectionOrigin::Skill {
                    name: blocks
                        .iter()
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>()
                        .join(" · "),
                },
            ),
            output: {
                let output = t(Msg::CmdSkillStarted {
                    names: &names
                        .iter()
                        .map(|name| bare_name(name))
                        .collect::<Vec<_>>()
                        .join(" · "),
                })
                .into_owned();
                match spelling_notice {
                    Some(notice) => format!("{output}\n{notice}"),
                    None => output,
                }
            },
        })
    }
}

fn skill_invocation(name: &str, args: &str) -> String {
    let args = args.trim();
    if args.is_empty() {
        format!("/{name}")
    } else {
        format!("/{name} {args}")
    }
}

/// One of the memory actions, as a command a person runs.
///
/// Carried out by the `memory` tool the row already mounted: which tier a
/// remembered line goes in, and how a forget matches, are decisions that exist
/// once. A command that reimplemented them would agree with the tool until one
/// of the two changed.
struct MemoryCommand {
    name: &'static str,
    /// The table entries, not their words: `describe()` is read whenever a
    /// front end asks, and the language in force is the one at that moment.
    usage: Option<Msg<'static>>,
    summary: Msg<'static>,
    action: &'static str,
    project: PathBuf,
    /// Where the project tiers live (`<project dir>/memory.md`, `…/local/…`).
    dirs: atomcode_capabilities::ProductDirs,
    /// The global tier's file, as the row resolved it.
    ///
    /// Carried rather than looked up, for the same reason the tool takes one: a
    /// product that keeps its users' memory outside `$ATOMCODE_HOME` names the
    /// file on the row, and a command that went back to `MemoryStore::global()`
    /// would write somewhere else than the tool the model uses — the two doors
    /// onto one memory disagreeing about where it is.
    global: PathBuf,
    knowledge_index: PathBuf,
    inject: bool,
}

#[async_trait]
impl crate::commands::CatalogCommand for MemoryCommand {
    fn describe(&self) -> atomcode_kernel::agent::CommandDescription {
        atomcode_kernel::agent::CommandDescription {
            name: self.name.into(),
            usage: self.usage.map(|msg| t(msg).into_owned()),
            summary: t(self.summary).into_owned(),
            target: atomcode_kernel::agent::CommandTarget::Session,
            ..Default::default()
        }
    }

    async fn run(&self, agent: Arc<crate::agent::Agent>, args: &str) -> Result<String, String> {
        use atomcode_kernel::tool::ToolContext;
        let input = atomcode_capabilities::memory::input::parse(self.action, args)?;
        let sections = input.json;
        let scope = input.call.get("scope").and_then(serde_json::Value::as_str);
        let topic = input.call.get("topic").and_then(serde_json::Value::as_str);
        let status = input
            .call
            .get("status")
            .cloned()
            .map(serde_json::from_value::<atomcode_capabilities::memory::entry::MemoryStatus>)
            .transpose()
            .map_err(|e| e.to_string())?;
        let expired = input
            .call
            .get("expired")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let within = input
            .call
            .get("expiring_within_days")
            .and_then(serde_json::Value::as_u64)
            .map(|v| v as u32);
        let expiry_filtered = expired || within.is_some();
        if input.call["action"] == "list" {
            use atomcode_capabilities::memory::{context::MemoryContext, store::MemorySection};
            let project_dir = self.dirs.project(&self.project);
            let global = MemoryStore::new(self.global.clone());
            let project = MemoryStore::project(&project_dir);
            let local = MemoryStore::local(&project_dir);
            let name = self
                .project
                .file_name()
                .map(|s| s.to_string_lossy())
                .unwrap_or_else(|| "project".into());
            let preview =
                MemoryContext::load(&global, &project, &local, &name, &self.knowledge_index);
            let events = agent.session().events();
            let logged = events.iter().rev().find_map(|e| match &e.event {
                SessionEvent::Injected {
                    text,
                    origin: InjectionOrigin::Memory,
                    ..
                } => Some(text.as_str()),
                _ => None,
            });
            let mut review = t(Msg::MemoryReviewTitle).into_owned();
            match logged {
                Some(text) => {
                    let present = atomcode_kernel::session::derive_messages(&events)
                        .iter()
                        .any(|m| m.text == text);
                    review.push_str(&t(Msg::MemorySessionLogged {
                        present,
                        matches: text == preview.prompt,
                    }));
                    review.push_str(text);
                    review.push_str("\n\n");
                }
                None if !self.inject => review.push_str(&t(Msg::MemoryInjectionDisabled)),
                None if !events
                    .iter()
                    .any(|e| matches!(e.event, SessionEvent::TurnStart { .. })) =>
                {
                    review.push_str(&t(Msg::MemoryNotLoggedYet));
                    review.push_str(&preview.prompt);
                    review.push_str("\n\n");
                }
                None => review.push_str(&t(Msg::MemoryNotLogged)),
            }
            if topic.is_some() || status.is_some() || expiry_filtered {
                review.push_str(&t(Msg::MemoryFilteredDetails));
            }
            review.push_str(&preview.review_with_expiry(topic, status, expired, within));
            let stores = [
                ("project", &project),
                ("global", &global),
                ("local", &local),
            ];
            let mut output = stores
                .iter()
                .filter(|(name, _)| scope.is_none_or(|scope| scope == *name))
                .map(|(name, store)| {
                    let (entries, text) = match store.entries() {
                        Ok(entries) => {
                            let entries: Vec<_> = entries
                                .into_iter()
                                .filter(|entry| {
                                    entry.matches(topic, status)
                                        && entry.matches_expiry(
                                            preview.evaluated_at,
                                            expired,
                                            within,
                                        )
                                })
                                .collect();
                            let text = if topic.is_some() || status.is_some() || expiry_filtered {
                                entries.iter().map(|entry| entry.describe()).collect()
                            } else {
                                store.full_text().unwrap_or_else(|e| {
                                    t(Msg::MemoryReadFailed {
                                        error: &e.to_string(),
                                    })
                                    .into_owned()
                                })
                            };
                            (entries, text)
                        }
                        Err(e) => (
                            Vec::new(),
                            t(Msg::MemoryReadFailed {
                                error: &e.to_string(),
                            })
                            .into_owned(),
                        ),
                    };
                    MemorySection {
                        scope: (*name).into(),
                        path: store.path().into(),
                        text,
                        review: None,
                        entries,
                    }
                })
                .collect::<Vec<_>>();
            if sections {
                if let Some(first) = output.first_mut() {
                    first.review = Some(review);
                }
                return serde_json::to_string(&output).map_err(|e| e.to_string());
            }
            for section in output {
                review.push_str(&format!(
                    "\n## {} — {}\n\n{}\n",
                    section.scope,
                    section.path.display(),
                    section.text
                ));
            }
            return Ok(review);
        }
        let tool = atomcode_capabilities::tools::MemoryTool::new(self.dirs.clone())
            .with_global(self.global.clone());
        let call = &input.call;
        if let ("forget", Some(keyword)) = (
            call["action"].as_str().unwrap_or_default(),
            call["keyword"].as_str(),
        ) {
            return tool
                .forget(keyword, scope, &self.project)
                .map(|done| done.describe(keyword))
                .map_err(|failed| failed.describe());
        }
        let result = tool
            .execute(
                &call.to_string(),
                &ToolContext {
                    working_dir: self.project.clone(),
                    cancel: Default::default(),
                    progress: atomcode_kernel::tool::ProgressSink::noop(),
                    requester: None,
                },
            )
            .await;
        if result.is_error {
            return Err(result.content);
        }
        Ok(result.content)
    }
}

/// User memory, injected as a **logged fact** rather than a hidden prepend.
///
/// This row owns production injection through the existing session log. The
/// standalone kernel hook is not mounted here. Resume keeps the original fact;
/// /memory compares it with a newly derived disk preview without rewriting it.
pub struct MemoryPlugin;

#[async_trait]
impl Plugin for MemoryPlugin {
    fn name(&self) -> &'static str {
        "memory"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs"]
    }
    fn uses(&self) -> &'static [&'static str] {
        // The tool half is optional: a tree with no catalog still gets the
        // injection, which is the half that works with no model cooperation.
        // `commands` carries the three a person runs.
        &["tools", "operations", "commands"]
    }
    fn description(&self) -> &'static str {
        "inject memory.md on the first turn, and let the agent write it back"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: MemoryRow = parse(config)?;
        let project = row
            .project_root
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let project_name = project
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "project".into());
        // Resolved once, and handed to both halves: the injection that reads the
        // global tier and the tool that writes it must agree on which file it is.
        let dirs = (*crate::product_dirs(ctx)?).clone();
        let project_dir = dirs.project(&project);
        let global = row
            .global
            .map(PathBuf::from)
            .unwrap_or_else(|| MemoryStore::global(dirs.user()).path().to_path_buf());
        let knowledge_index = row
            .knowledge_index
            .map(PathBuf::from)
            .map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    project.join(path)
                }
            })
            .unwrap_or_else(|| project_dir.join("knowledge/INDEX.md"));
        // The write half. Until this the agent could read the user's memory but
        // never add to it, which made "remember that I prefer X" a request only
        // a human could carry out — in a system whose whole point is that the
        // agent carries things out.
        super::tools::mount_optional(
            ctx,
            vec![Arc::new(
                atomcode_capabilities::tools::MemoryTool::new(dirs.clone())
                    .with_global(global.clone()),
            )],
        )?;

        // The same three actions as commands a person runs. Through the tool
        // rather than beside it: what "remember" means — which tier it writes,
        // how it dedupes — is decided once, and a second implementation would
        // agree until one of them changed
        // (`docs/plans/2026-09-18-tui-panels-and-commands-inventory.md` B1).
        for command in [
            Arc::new(MemoryCommand {
                name: "memory",
                usage: Some(Msg::CmdCatalogMemoryUsage),
                summary: Msg::CmdCatalogMemory,
                action: "list",
                project: project.clone(),
                dirs: dirs.clone(),
                global: global.clone(),
                knowledge_index: knowledge_index.clone(),
                inject: row.inject,
            }) as Arc<dyn crate::commands::CatalogCommand>,
            Arc::new(MemoryCommand {
                name: "remember",
                usage: Some(Msg::CmdCatalogRememberUsage),
                summary: Msg::CmdCatalogRemember,
                action: "remember",
                project: project.clone(),
                dirs: dirs.clone(),
                global: global.clone(),
                knowledge_index: knowledge_index.clone(),
                inject: row.inject,
            }),
            Arc::new(MemoryCommand {
                name: "forget",
                usage: Some(Msg::CmdCatalogForgetUsage),
                summary: Msg::CmdCatalogForget,
                action: "forget",
                project: project.clone(),
                dirs: dirs.clone(),
                global: global.clone(),
                knowledge_index: knowledge_index.clone(),
                inject: row.inject,
            }),
        ] {
            crate::commands::register(ctx, command)?;
        }

        crate::plugins::self_knowledge::describes(
            ctx,
            "memory",
            11,
            format!(
                "MEMORY — three file-backed scopes:\n\
                 \u{20}\u{20}global   {}   (every project)\n\
                 \u{20}\u{20}project  {}   (this repo, committed)\n\
                 \u{20}\u{20}local    {}   (this repo on this machine only)\n\
                 First-turn injection enabled for new sessions: {}. \
                 Memory is what someone chose to state; for everything that was \
                 merely *said*, use `recall` instead. \
                 /memory shows latest disk selection separately from session-logged injection. \
                 /memory --topic TOPIC filters entries; /memory pin|unpin ID sets priority; \
                 /memory update ID [--topic TOPIC] [--status active|outdated|deprecated] [CONTENT] \
                 updates that scoped record; /forget --id ID deprecates it reversibly. \
                 /remember --ttl-days N CONTENT sets an optional expiry; /memory update ID --ttl-days N renews it, \
                 --clear-expiry removes it; /memory --expired or --expiring-within N lists affected entries. \
                 Expiry excludes entries from new session selection, retaining files and existing logged context. \
                 --global/--project/--local select a scope (project is the mutation default; \
                 /forget KEYWORD covers project and local, global only when named). \
                 Optional knowledge routing index: {}. When injection is enabled only its bounded index is included; \
                 read relevant linked files on demand with existing file/search tools. \
                 Missing index means no knowledge library; create it to opt in.",
                global.display(),
                MemoryStore::project(&project_dir).path().display(),
                MemoryStore::local(&project_dir).path().display(),
                row.inject,
                knowledge_index.display(),
            ),
        );

        if !row.inject {
            return Ok(());
        }

        let ctx = ctx.clone();
        let _ = ctx
            .clone()
            .on_emit::<TurnStart>(move |started: &TurnStarted| {
                let Some(session) = crate::agent::scoped(&ctx).service::<SessionSvc>() else {
                    return;
                };
                // Once, with the first message that gets into the conversation: a
                // resumed log already carries the injection, and adding one to a
                // conversation under way would break the cacheable prefix.
                let injected = session.read_events(|events| {
                    events.iter().any(|logged| {
                        matches!(
                            logged.event,
                            SessionEvent::Injected {
                                origin: InjectionOrigin::Memory,
                                ..
                            }
                        )
                    })
                });
                if injected || session.begun_before(started.turn) {
                    return;
                }
                // Read now and not at mount: a person may `/remember` or
                // `/forget` before saying anything, and means this session too.
                let memory = atomcode_capabilities::memory::context::MemoryContext::load(
                    &MemoryStore::new(global.clone()),
                    &MemoryStore::project(&project_dir),
                    &MemoryStore::local(&project_dir),
                    &project_name,
                    &knowledge_index,
                );
                if memory.prompt.is_empty() {
                    return;
                }
                crate::session::commit(
                    &ctx,
                    &session,
                    SessionEvent::Injected {
                        turn: started.turn,
                        text: memory.prompt,
                        origin: InjectionOrigin::Memory,
                    },
                );
            });
        Ok(())
    }
}

struct McpTurnFinish(Arc<McpRegistry>);
#[async_trait]
impl atomcode_plexus::Listener<crate::events::TurnFinishing> for McpTurnFinish {
    async fn call(&self, outcome: &crate::seams::TurnOutcome) -> Option<()> {
        let here = crate::agent::current()?;
        let session = here.service::<SessionSvc>()?;
        let (turn, _) = session.current_turn_start()?;
        if session.id() != outcome.session_id || turn != outcome.turn {
            return None;
        }
        self.0.finish_turn().await;
        Some(())
    }
}

/// Both the generic harness row and coding's replacement use this existing
/// awaited seam; no driver-owned or model-visible cleanup tool is added.
pub fn mount_mcp_turn_lifecycle(ctx: &Context, registry: Arc<McpRegistry>) {
    let _ = ctx.on_parallel::<crate::events::TurnFinishing>(Arc::new(McpTurnFinish(registry)));
}

// ---- mcp ----------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
struct McpRow {
    /// Project root whose `.mcp.json` / configured servers are loaded.
    #[serde(default)]
    project_root: Option<String>,
    /// How long to wait for the initial connections before mounting whatever
    /// answered. Servers that arrive later are simply not in this session's
    /// catalog — a slow server must not hold up a turn.
    #[serde(default = "default_connect_ms")]
    connect_timeout_ms: u64,
}

fn default_connect_ms() -> u64 {
    10_000
}

/// External MCP servers, discovered and mounted as ordinary tools.
///
/// This is the row that makes "plugins are compiled in" a smaller limitation
/// than it sounds: an MCP server is a process someone else wrote, in a language
/// this binary knows nothing about, and it arrives through the same tool catalog
/// as everything else.
pub struct McpPlugin;

#[async_trait]
impl Plugin for McpPlugin {
    fn name(&self) -> &'static str {
        "mcp"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn uses(&self) -> &'static [&'static str] {
        // Every mounted adapter calls back into the registry this row provides.
        &["mcp", "operations"]
    }
    fn provides(&self) -> &'static [&'static str] {
        &["mcp"]
    }
    fn description(&self) -> &'static str {
        "connect configured MCP servers and mount their tools"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: McpRow = parse(config)?;
        let project = row
            .project_root
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        let user_dir = crate::product_dirs(ctx)?.user().to_path_buf();
        let registry = Arc::new(McpRegistry::from_config(&project, &user_dir).await);
        registry
            .wait_for_initial_connections(std::time::Duration::from_millis(row.connect_timeout_ms))
            .await;

        mount_mcp_turn_lifecycle(ctx, registry.clone());
        let infos = registry.list_all_tools().await;
        let mut mounted = Vec::new();
        let mut adapters: Vec<Arc<dyn Tool>> = Vec::new();
        for info in infos {
            // A server that collides with an approved name fails closed rather
            // than shadowing it; skip that tool and keep the rest.
            match McpToolAdapter::new(registry.clone(), info) {
                Ok(adapter) => {
                    mounted.push(adapter.name().to_string());
                    adapters.push(Arc::new(adapter));
                }
                Err(reason) => eprintln!("mcp: skipping a tool: {reason}"),
            }
        }
        let _ = ctx
            .provide::<McpSvc>(registry.clone())
            .map_err(|e| e.to_string())?;
        if adapters.is_empty() {
            return Ok(());
        }
        mount(ctx, adapters)?;
        if let Some(instructions) = registry.instructions_for_mounted_tools(&mounted) {
            contribute_prompt(ctx, "mcp", 62, &instructions);
        }
        {
            crate::plugins::self_knowledge::describes(
                ctx,
                "mcp",
                14,
                "MCP — how third-party tools get in without recompiling. Each \
                 server is an entry on the `mcp` row's config (`command`/`args` \
                 for stdio, `url` for HTTP); its tools join the catalog under \
                 their own names and go through the same approval as everything \
                 else. This is the closest thing to installing a plugin at \
                 runtime; compiled rows require a build.",
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::skills_and_task;
    use super::RunSkill;
    use crate::commands::CatalogCommand;

    /// A `RunSkill` built from a disk skill carries the skill's declared
    /// `args_requirement` on its `CommandDescription`. This is the row's
    /// only duty: the front end reads `args_requirement` off the catalog
    /// description to route its Enter key, and this row is the only one that
    /// knows a skill's own declaration.
    #[test]
    fn skill_display_title_stays_out_of_the_command_identifier() {
        let mut command =
            runskill_with_requirement(atomcode_kernel::agent::ArgsRequirement::Unspecified);
        std::sync::Arc::make_mut(&mut command.skill).display_name = Some("玲珑打包技能".into());
        let described = command.describe();
        assert_eq!(described.name, "cmd");
        assert_eq!(described.summary, "玲珑打包技能 · a command");
    }

    fn runskill_with_requirement(requirement: atomcode_kernel::agent::ArgsRequirement) -> RunSkill {
        use atomcode_capabilities::skills::{Skill, SkillRegistry};
        use std::path::PathBuf;
        let skill = std::sync::Arc::new(Skill {
            name: "cmd".into(),
            display_name: None,
            description: "a command".into(),
            template: "body".into(),
            allowed_tools: vec![],
            user_invocable: true,
            auto_load: Default::default(),
            args_requirement: requirement,
            skill_dir: PathBuf::from("/sk"),
            source_path: PathBuf::from("/sk/SKILL.md"),
            content_hash: String::new(),
            authority: Default::default(),
        });
        RunSkill {
            skill,
            name: "cmd".into(),
            command: true,
            registry: std::sync::Arc::new(SkillRegistry::new()),
        }
    }

    #[test]
    fn runskill_describe_surfaces_required() {
        let desc =
            runskill_with_requirement(atomcode_kernel::agent::ArgsRequirement::Required).describe();
        assert_eq!(
            desc.args_requirement,
            atomcode_kernel::agent::ArgsRequirement::Required,
        );
    }

    #[test]
    fn runskill_describe_surfaces_optional() {
        let desc =
            runskill_with_requirement(atomcode_kernel::agent::ArgsRequirement::Optional).describe();
        assert_eq!(
            desc.args_requirement,
            atomcode_kernel::agent::ArgsRequirement::Optional,
        );
    }

    #[test]
    fn runskill_describe_surfaces_none() {
        let desc =
            runskill_with_requirement(atomcode_kernel::agent::ArgsRequirement::None).describe();
        assert_eq!(
            desc.args_requirement,
            atomcode_kernel::agent::ArgsRequirement::None,
        );
    }

    #[test]
    fn runskill_describe_surfaces_unspecified_for_legacy() {
        // A skill whose frontmatter has no `args:` field comes back as
        // `Unspecified` — the state that keeps legacy command behaviour
        // unchanged. Folding it into `Optional` would route every
        // pre-existing command to the completion path on the next front end
        // update, which is exactly the behaviour change the disk declaration
        // exists to avoid.
        let desc = runskill_with_requirement(atomcode_kernel::agent::ArgsRequirement::Unspecified)
            .describe();
        assert_eq!(
            desc.args_requirement,
            atomcode_kernel::agent::ArgsRequirement::Unspecified,
        );
    }

    #[test]
    fn missing_required_arg_refuses_only_required_bare() {
        use atomcode_kernel::agent::ArgsRequirement;
        let _locale = atomcode_config::i18n::test_lock();
        atomcode_config::i18n::set_locale(atomcode_config::i18n::Locale::En);
        // The matrix every entry point shares: only `Required` + a bare
        // argument refuses. `optional` / `none` / `unspecified` keep the
        // legacy dispatch, and a `required` command with an argument runs.
        let bare = [
            ArgsRequirement::Optional,
            ArgsRequirement::None,
            ArgsRequirement::Unspecified,
        ];
        for requirement in bare {
            assert_eq!(
                super::missing_required_arg("cmd", "", requirement),
                None,
                "{requirement:?} + bare must not refuse"
            );
            assert_eq!(
                super::missing_required_arg("cmd", "   ", requirement),
                None,
                "{requirement:?} + whitespace must not refuse"
            );
        }
        let err = super::missing_required_arg("cmd", "", ArgsRequirement::Required)
            .expect("required + bare must refuse");
        assert_eq!(err, "/cmd requires an argument. Usage: /cmd <your-input>");
        assert_eq!(
            super::missing_required_arg("cmd", "   ", ArgsRequirement::Required),
            Some("/cmd requires an argument. Usage: /cmd <your-input>".into()),
            "required + whitespace-only is still a bare dispatch"
        );
        assert_eq!(
            super::missing_required_arg("cmd", "hello", ArgsRequirement::Required),
            None,
            "required + a real argument runs"
        );
        assert_eq!(
            super::missing_required_arg("cmd", "hello world", ArgsRequirement::Required),
            None,
            "required + several arguments runs"
        );
    }

    #[test]
    fn skill_listing_keeps_loaded_paths_and_failures_even_without_loaded_skills() {
        let tmp = std::env::temp_dir().join(format!(
            "harness-skill-list-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&tmp).unwrap();
        std::fs::create_dir(tmp.as_path().join("sample")).unwrap();
        std::fs::write(
            tmp.as_path().join("sample").join("SKILL.md"),
            "---\nname: sample\ndescription: test\n---\nbody",
        )
        .unwrap();
        let registry =
            std::sync::Arc::new(atomcode_capabilities::skills::SkillRegistry::load(&[tmp
                .as_path()
                .to_path_buf()]));
        let command = super::ListSkills(registry.clone());
        let output = command.listing(&[]);
        assert!(output.contains("sample · test"));
        assert!(output.contains(
            &tmp.as_path()
                .join("sample")
                .join("SKILL.md")
                .display()
                .to_string()
        ));
        std::fs::write(
            tmp.as_path().join("sample").join("SKILL.md"),
            "---\nname: invalid.name\n---\nbody",
        )
        .unwrap();
        registry.reload_dirs(&[tmp.as_path().to_path_buf()], &[]);
        assert!(registry.is_empty());
        let output = command.listing(&[]);
        assert!(
            output.contains("SKILL.md"),
            "failures-only catalogs still have details"
        );
        assert!(output.contains("invalid"));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn marked_skill_prefix_is_validated_before_any_submission() {
        let _locale = atomcode_config::i18n::test_lock();
        atomcode_config::i18n::set_locale(atomcode_config::i18n::Locale::En);
        let known = |name: &str| match name {
            "plan" | "plugin:plan" => Some("plugin:plan".into()),
            "review" => Some("review".into()),
            _ => None,
        };
        let (names, task) =
            skills_and_task("$plan ¥review ￥plugin:plan fix  the bug", known).unwrap();
        assert_eq!(names, ["plugin:plan", "review"]);
        assert_eq!(task, "fix  the bug");
        for args in ["plan $typo task", "plan ￥typo task"] {
            let error = skills_and_task(args, known).unwrap_err();
            assert!(error.contains("typo") && error.contains("no skills were submitted"));
        }
        let (_, task) = skills_and_task("plan use $HOME and ￥100", known).unwrap();
        assert_eq!(task, "use $HOME and ￥100");
        assert!(skills_and_task("plan $ task", known).is_err());
    }

    #[test]
    fn skill_history_follows_retained_facts_not_compacted_context_or_commands() {
        use crate::session::{InjectionOrigin, RewindScope, SessionEvent, SessionLog};
        let log = SessionLog::new("history");
        log.append(SessionEvent::Injected {
            turn: 1,
            text: "first".into(),
            origin: InjectionOrigin::Skill {
                name: "plugin:plan · review · [command] custom".into(),
            },
        });
        log.append(SessionEvent::Injected {
            turn: 1,
            text: "again".into(),
            origin: InjectionOrigin::Skill {
                name: "review".into(),
            },
        });
        log.append(SessionEvent::Injected {
            turn: 1,
            text: "auto".into(),
            origin: InjectionOrigin::Reminder,
        });
        let second = log.append(SessionEvent::TurnStart { turn: 2 });
        log.append(SessionEvent::Injected {
            turn: 2,
            text: "second".into(),
            origin: InjectionOrigin::Skill {
                name: "plugin:plan".into(),
            },
        });
        log.append(SessionEvent::Compacted {
            turn: 2,
            through: second - 1,
            from: 0,
            summary: "compacted skill work".into(),
        });
        assert!(!log
            .derive_messages()
            .iter()
            .any(|message| message.text == "first"));
        let history = super::skill_history(&log.events());
        assert_eq!(history["plugin:plan"].len(), 2);
        assert_eq!(history["review"].len(), 1);
        assert_eq!(history.len(), 2);
        log.append(SessionEvent::Rewound {
            turn: 2,
            to: second,
            scope: RewindScope::Code,
        });
        assert_eq!(super::skill_history(&log.events())["plugin:plan"].len(), 2);
        log.append(SessionEvent::Rewound {
            turn: 2,
            to: second,
            scope: RewindScope::Conversation,
        });
        let restored = SessionLog::new("resumed");
        restored.restore(log.events());
        let history = super::skill_history(&restored.events());
        assert_eq!(
            history["plugin:plan"].iter().copied().collect::<Vec<_>>(),
            [1]
        );
        restored.append(SessionEvent::Interrupted {
            turn: 1,
            undone: true,
        });
        assert!(super::skill_history(&restored.events()).is_empty());
    }

    /// Where the names stop and the task starts.
    ///
    /// The prefix scan, judged without a registry: what counts as a skill is
    /// the closure's answer, so the rule itself is the whole subject. Three
    /// things it has to get right, and each one has a way of being wrong that
    /// nobody would see:
    ///
    /// - the task keeps its own spacing. It is prose on its way to a model,
    ///   and re-joining tokens on single spaces rewrites anything aligned;
    /// - naming a skill twice loads it once. Two copies of the same prompt in
    ///   one turn is not twice the instruction, it is a confusing one;
    /// - a word that is not a skill ends the run, **including the first**. A
    ///   scan that kept looking would find a skill name in the middle of a
    ///   sentence and load it.
    #[test]
    fn the_names_stop_at_the_first_word_that_is_not_one() {
        // What the registry does: a bare name and its qualified form are the
        // same skill, and `get` answers with the canonical one either way.
        let known = |token: &str| match token {
            "plan" | "review" => Some(format!("plugin:{token}")),
            "plugin:plan" | "plugin:review" => Some(token.to_string()),
            _ => None,
        };
        let (names, task) = skills_and_task("plan review fix the auth bug", known).unwrap();
        assert_eq!(names, vec!["plugin:plan", "plugin:review"]);
        assert_eq!(task, "fix the auth bug");

        // Spacing is the person's.
        let (_, task) = skills_and_task("plan   look   at   this", known).unwrap();
        assert_eq!(task, "look   at   this");

        // Canonically the same skill, named twice.
        let (names, task) = skills_and_task("plan plugin:plan go", known).unwrap();
        assert_eq!(names, vec!["plugin:plan"], "loaded once");
        assert_eq!(task, "go");

        // The first word already ends it.
        let (names, task) = skills_and_task("fix the plan", known).unwrap();
        assert!(names.is_empty());
        assert_eq!(task, "fix the plan", "and nothing was eaten off the front");

        // Names and nothing else is a run with an empty task, not an error:
        // a skill that needs no argument is the ordinary case.
        let (names, task) = skills_and_task("  plan  ", known).unwrap();
        assert_eq!(names, vec!["plugin:plan"]);
        assert_eq!(task, "");
    }
}
